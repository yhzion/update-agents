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
# Platforms: Linux and macOS schedule through crontab. Native Windows uses
# scripts/install.ps1 with `schtasks`. Windows through WSL can use this POSIX
# installer inside WSL. Git Bash can install binary/catalogue only when its
# Unix tools are present; this script prints a `schtasks` hint on Git Bash.
set -eu

case "$(uname -s 2>/dev/null || echo unknown)" in
  MINGW*|MSYS*|CYGWIN*) platform=windows ;;
  Darwin) platform=macos ;;
  *) platform=linux ;;
esac

# One canonical binary: cargo installs into $CARGO_HOME/bin (the rustup
# default is ~/.cargo/bin). Everything else — PATH resolution and cron —
# points at that file, so self-update replaces the same bytes whichever
# name invoked it. A minimal cron or CI shell may not have cargo on PATH,
# so fall back to the rustup dir before giving up.
if command -v cargo >/dev/null 2>&1; then
  cargo_bin=cargo
elif [ -x "$HOME/.cargo/bin/cargo" ]; then
  cargo_bin="$HOME/.cargo/bin/cargo"
else
  echo "install.sh: cargo not found; install Rust or put ~/.cargo/bin on PATH" >&2
  exit 1
fi
"$cargo_bin" install --locked --path .
canonical="${CARGO_HOME:-$HOME/.cargo}/bin/update-agents"
if [ ! -x "$canonical" ]; then
  echo "install.sh: cargo install did not produce $canonical" >&2
  exit 1
fi

# ~/.local/bin usually precedes ~/.cargo/bin on PATH. Link it to the canonical
# binary, replacing a stale regular copy left by an older install, so both
# names run — and self-update replaces — the same file.
local_bin="$HOME/.local/bin/update-agents"
if [ "$local_bin" != "$canonical" ]; then
  mkdir -p "$HOME/.local/bin"
  if [ -d "$local_bin" ] && [ ! -L "$local_bin" ]; then
    echo "install.sh: $local_bin is a directory; move it aside" >&2
    exit 1
  fi
  rm -f "$local_bin"
  ln -s "$canonical" "$local_bin"
fi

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

# Cron: daily runs at 10:00, 12:00, 15:00, 18:00, in the foreground so cron
# sees the real exit code and mails failures. `--quiet --if-idle` keeps a
# successful run silent and lets a scheduled run that collides with a manual
# one exit 0 instead of failing on the run lock. The command line sets PATH
# explicitly because cron's default PATH (/usr/bin:/bin) misses
# version-manager and Homebrew bin dirs, and /bin/sh -c expansion resolves
# $HOME per user.
marker="# update-agents scheduled runs"
if [ -n "${CARGO_HOME:-}" ] && [ "${CARGO_HOME}" != "$HOME/.cargo" ]; then
  cron_dir="$(dirname "$canonical")"
  cron_bin="$canonical"
else
  # Keep $HOME literal in the crontab: it is expanded per user at run time,
  # so moving or renaming the home directory does not strand the entry.
  cron_dir='$HOME/.cargo/bin'
  cron_bin='$HOME/.cargo/bin/update-agents'
fi
entry="0 10,12,15,18 * * * PATH=\"\$HOME/.local/bin:$cron_dir:/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin\" $cron_bin --quiet --if-idle # update-agents scheduled runs"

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

echo "binary:    $canonical"
echo "link:      $local_bin -> $canonical"
echo "catalogue: $agents_dir"
if [ "$scheduled" = yes ]; then
  echo "cron:      daily runs at 10:00, 12:00, 15:00, 18:00 (foreground, --quiet --if-idle)"
  echo "verify:    crontab -l"
else
  echo "cron:      not registered (crontab is absent on this system)"
  if [ "$platform" = windows ]; then
    echo "schedule:  schtasks /Create /SC DAILY /ST 10:00 /TN update-agents /TR \"wsl.exe -e $canonical --quiet --if-idle\""
    echo "           repeat at 12:00, 15:00 and 18:00"
  else
    echo "schedule:  crontab -e, then add this line:"
    echo "           $entry"
  fi
fi
