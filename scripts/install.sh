#!/bin/sh
# One-step setup for update-agents: build and install the binary as a global
# command, install the bundled catalogue, and register the daily cron runs
# (10:00, 12:00, 15:00, 18:00).
#
# Cron semantics match "run while the computer is on": a time missed because
# the machine was off or asleep is skipped, not replayed. Re-running this
# script is safe: existing update-agents cron lines (matched by the
# `# update-agents scheduled runs` tail marker) are removed and re-added,
# other crontab entries are kept.
#
# Platforms: Linux and macOS schedule through crontab. Windows has no cron,
# so WSL (a Linux userland) is the supported Windows path and Git Bash only
# gets the binary and catalogue; the script prints a `schtasks` line for
# Windows and skips scheduling elsewhere when `crontab` is missing.
set -eu

case "$(uname -s 2>/dev/null || echo unknown)" in
  MINGW*|MSYS*|CYGWIN*) platform=windows ;;
  Darwin) platform=macos ;;
  *) platform=linux ;;
esac

# Global command: cargo installs to ~/.cargo/bin, which rustup setups
# normally already have on PATH. A minimal cron or CI shell may not, so fall
# back to the rustup dir before giving up.
if command -v cargo >/dev/null 2>&1; then
  cargo_bin=cargo
elif [ -x "$HOME/.cargo/bin/cargo" ]; then
  cargo_bin="$HOME/.cargo/bin/cargo"
else
  echo "install.sh: cargo not found; install Rust or put ~/.cargo/bin on PATH" >&2
  exit 1
fi
"$cargo_bin" install --locked --path .

# Bundled catalogue, at the built-in directory the program reads.
case "${XDG_DATA_HOME:-}" in
  /*) data_home="$XDG_DATA_HOME" ;;
  *)  data_home="$HOME/.local/share" ;;
esac
# Drop stale bundled descriptors first: a renamed file that keeps its id
# would otherwise load twice and fail the whole catalogue (duplicate id).
# This directory is program-owned; user customizations live under ~/.config.
agents_dir="$data_home/update-agents/agents.d"
# Stage the bundled files first: when the data directory is a symlink back
# into this checkout, deleting stale files also empties the source glob.
staged="$(mktemp -d)"
trap 'rm -rf "$staged"' EXIT
cp agents.d/*.json "$staged/"
if [ -d "$agents_dir" ]; then
  rm -f "$agents_dir"/*.json
fi
mkdir -p "$agents_dir"
install -m 644 "$staged"/*.json "$agents_dir/"

# Cron: daily runs at 10:00, 12:00, 15:00, 18:00. The command line sets PATH
# explicitly because cron's default PATH (/usr/bin:/bin) misses
# version-manager and Homebrew bin dirs, and /bin/sh -c expansion resolves
# $HOME per user. `--plain` keeps the run in the foreground, so cron sees
# the real exit code and mails any failure output; `--bg` would return 0 on
# the launcher's startup acknowledgement and hide the failure.
marker="# update-agents scheduled runs"
entry='0 10,12,15,18 * * * PATH="$HOME/.local/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin" $HOME/.cargo/bin/update-agents --plain # update-agents scheduled runs'

# Scheduled lines written by this script end in the marker, and the marker
# alone on its own line was the older shape. Installations made before the
# marker moved onto the entry line also have a bare `update-agents --bg`
# line: drop that legacy shape too, but only when the line is this script's
# own schedule form (the fixed slot list and PATH prefix) so an unrelated
# user entry that merely mentions the binary survives.
legacy_entry='^0 10,12,15,18 \* \* \* PATH=.*\$HOME/\.cargo/bin/update-agents --bg$'
scheduled=no
# Scheduling needs crontab. Git Bash and bare WSL images have none; the
# install still succeeds and the summary prints a manual schedule line.
if command -v crontab >/dev/null 2>&1; then
  tmp="$(mktemp)"
  # Read the current crontab. "no crontab" is the normal empty case; any other
  # failure must abort BEFORE we write anything back, otherwise installing the
  # (filtered) list would wipe the user's other cron entries.
  if ! crontab_out="$(crontab -l 2>/tmp/update-agents.crontab.err.$$)"; then
    if grep -q "no crontab" /tmp/update-agents.crontab.err.$$; then
      crontab_out=""
    else
      echo "install.sh: cannot read the current crontab; aborting without changes:" >&2
      cat /tmp/update-agents.crontab.err.$$ >&2
      case "$(cat /tmp/update-agents.crontab.err.$$ 2>/dev/null)" in
        *"Permission denied"*)
          echo "hint: a sandboxed shell runs with no_new_privs, which voids crontab's setgid group on the spool; retry with: bash scripts/install.sh" >&2
          ;;
      esac
      rm -f /tmp/update-agents.crontab.err.$$ "$tmp"
      exit 1
    fi
    rm -f /tmp/update-agents.crontab.err.$$
  fi
  printf '%s\n' "$crontab_out" \
    | grep -v "$marker" \
    | grep -v "$legacy_entry" > "$tmp" || true
  printf '%s\n' "$entry" >> "$tmp"
  crontab "$tmp"
  rm -f "$tmp"
  scheduled=yes
fi

echo "installed: $(command -v update-agents || echo "$HOME/.cargo/bin/update-agents")"
echo "catalogue: $agents_dir"
if [ "$scheduled" = yes ]; then
  echo "cron:      daily runs at 10:00, 12:00, 15:00, 18:00 (foreground, --plain)"
  echo "verify:    crontab -l"
else
  echo "cron:      not registered (crontab is absent on this system)"
  if [ "$platform" = windows ]; then
    echo 'schedule:  schtasks /Create /SC DAILY /ST 10:00 /TN update-agents /TR "wsl.exe -e <linux-home>/.local/bin/update-agents --plain"'
    echo "           repeat at 12:00, 15:00 and 18:00, replacing <linux-home>"
  else
    echo "schedule:  crontab -e, then add this line:"
    echo "           $entry"
  fi
fi
