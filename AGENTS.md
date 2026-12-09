# Project workflow (issue-driven)

Every change to this repository runs through GitHub issues. Small single-unit
fixes get one issue; a batch of changes gets an epic issue with native
sub-issues, one leaf per independently shippable unit, and the work proceeds as
an autonomous stamp rally (#도장깨기): claim a leaf, implement, gate, review,
merge, close, next. Never commit work that has no issue to attach to.

## Labels

| Label | Meaning |
|---|---|
| `epic` | Tracking issue; body lists the leaf set and acceptance |
| `leaf` | Individually shippable child of an epic |
| `status:ready` | Unclaimed leaf; pickable |
| `status:claimed` | Owned; the owner and worktree go in a comment |
| `status:in-review` | Implementation done, awaiting an independent review |
| `status:blocked` | Waiting on a dependency, failure, or external decision |
| `status:approval` | Needs an explicit user decision before proceeding |
| `status:done` | Verified; close or merge now |
| `severity:p1..p3` | p1 crash/silent loss/safety gate, p2 wrong behavior with workaround, p3 hygiene |

A leaf moves `ready` → `claimed` → (`blocked` | `in-review`) → `done`. Other
agents monitor the label transitions, so set them immediately and state the
reason for every `blocked` and `approval`. `epic` closes only when all leaves
close.

## Loop after any update

1. Pick the `status:ready` leaf with the highest severity and lowest PR number.
2. Run the full gate: `cargo fmt --all -- --check`,
   `cargo clippy --all-targets --locked -- -D warnings`,
   `cargo test --locked`, `cargo build --release --locked`.
3. Install to the workstation: `scripts/install.sh`, then confirm
   `cmp target/release/update-agents ~/.cargo/bin/update-agents` and that
   `~/.local/bin/update-agents` is still a symlink to the canonical binary,
   and smoke the global command (`--version`, `--list`). Never `install` a
   second copy over `~/.local/bin/update-agents`: that replaces the symlink
   with a regular file and splits the path self-update replaces.
4. Rehearse the TUI from a tmux PTY with stub descriptors in a temporary
   `--agents-dir` and isolated `XDG_STATE_HOME`.
5. Commit with the issue reference, push, watch the CI run to green.

## Platform care

Linux, macOS, and native Windows are supported directly (macOS gets `ps`-based
process inspection; Windows uses Job Objects, `LockFileEx`, console events,
`PATHEXT`, `schtasks`, and rename-aside self-update). Windows through WSL is
also supported. Git Bash can run prebuilt binaries and install catalogue files
but has narrower installer/runtime coverage. Keep `scripts/install.sh` POSIX
`sh`, keep `scripts/install.ps1` PowerShell-compatible, keep Homebrew bin dirs
(`/opt/homebrew/bin`, `/usr/local/bin`) on the cron PATH, and never assume
`/proc` outside Linux, `ps` outside macOS, or Unix file permissions/signals
outside Unix. Tools that may be installed via Homebrew need their README
caveat; a vendored updater that blindly re-installs into a package-manager
prefix must be checked against a brew install.

CI runs on the workstation `update-agents-ws` runner and the Mac
`update-agents-mac` runner (systemd user unit and launchd agent). Both must be
online before a push; never let one matrix leg fall back to a hosted image
without the comment swap.

## Browser checks

When a change needs a browser, drive it over the Mac tunnel with the ego-lite
space browser (`ego-browser`), not a VM-local Chromium.
