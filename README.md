<h1 align="center">update-agents</h1>

<p align="center">
  Update your AI coding agents in parallel, from one terminal dashboard.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.1.9-06B6D4" alt="Version 0.1.9">
  <img src="https://img.shields.io/badge/Rust-2024-DEA584?logo=rust" alt="Rust edition 2024">
  <img src="https://img.shields.io/badge/TUI-Ratatui-06B6D4" alt="Ratatui terminal interface">
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-4B5563" alt="Linux, macOS, and Windows">
</p>

<p align="center">
  <img src="docs/assets/readme-hero.webp" alt="Concept illustration of a terminal coordinating parallel agent updates, with cyan task lanes and connected software modules" width="100%">
</p>

<p align="center"><sub>AI-generated concept illustration, not a screenshot of the terminal interface.</sub></p>

`update-agents` runs the update commands for your installed AI coding CLIs and
keeps their status, versions, and logs in one place. Use the interactive TUI,
plain terminal output, or a detached background run. New agents are added with
JSON descriptors, not Rust code.

## At a glance

| Capability | Behavior |
|---|---|
| Live dashboard | Follow each agent's status, elapsed time, version information, and recent log activity |
| Parallel updates | Bound concurrency with `--jobs`; agents sharing a resource run one at a time |
| Selective runs | Update every catalogue entry or pass only the agent IDs you need |
| Read-only preview | Inspect resolved commands and preflight status with `--list` or `--dry-run` |
| Not-detected tools | Executables missing from the search path stay out of the list, never fail the run, and are recorded in the report |
| Background mode | Detach with `--bg` and receive the PID, report path, and session log path |
| Run records | Save a structured `report.json`, updater output, and version-probe logs |
| Extensible catalogue | Add a JSON file with commands, a resource group, and optional safety checks |
| Self-update | Check GitHub releases and replace the binary in place with `update-agents self-update` |

> [!IMPORTANT]
> Running without IDs attempts to update every ready agent in the loaded
> catalogue. Preview with `--list` first. Descriptors execute real commands with
> your user permissions; review them before use.

## How it works

```text
JSON agent descriptors
    |
    v
Validate catalogue and check executable availability
    |
    v
Apply configured read-only safety checks
    |
    v
Bounded worker pool + shared-resource serialization
    |
    +--> Before version --> Update command --> After version on success
    |
    v
TUI or plain status output + per-agent logs + report.json
```

The default worker limit is the available CPU count, capped at the number of
selected agents. A resource group stays locked across the version probes and
update command, so tools sharing a package manager do not update concurrently
when their descriptors use the same resource.

## Requirements

- Linux or macOS. Process inspection uses `/proc` on Linux and `ps` on macOS;
  execution relies on Unix process groups, signals, and file locking.
- Native Windows. Process trees use Job Objects, cancellation uses console
  events, locking uses `LockFileEx`, executable shims honor `PATHEXT`, and
  `scripts/install.ps1` registers `schtasks`. Windows through WSL is also
  supported. Git Bash can run prebuilt binaries and install catalogue files,
  but `scripts/install.ps1` is the native Windows installer.
- A Rust toolchain with Cargo and edition 2024 support to build from source.
- The coding CLIs you want to update, already installed and configured.
- Any updater dependencies required by their descriptors, such as `npm`, `bun`,
  or `uv`, plus network access when the updater needs it.
- Network access at startup for a foreground update run. Without it the program
  prints one line (`no network access; exiting without updates`), exits 0, and
  starts nothing: the probe is at most two short TCP connects, no DNS, no HTTP,
  no child processes. `--list`/`--dry-run` read local files only and skip the
  probe. A background launcher probes once and its child skips the probe.
  `--online` skips the gate for proxy-only or filtered networks. `--help` and
  `--version` stay available offline.
- An interactive terminal for the TUI. Non-terminal input or output, or
  `TERM=dumb`, selects plain mode automatically.

The bundled commands assume the installation methods listed below. OpenCode
Native v2 runs `opencode upgrade`, which auto-detects the installation method;
Bun is not required. Vibe and mini-SWE-agent use uv, and Cline, Crush, and
dsh use npm.
Review or adapt the catalogue if your tools were installed differently. A tool
installed through Homebrew is best updated with `brew upgrade <formula>`:
several vendor updaters replace the Homebrew copy in place, which leaves brew's
metadata stale until the next `brew upgrade` reconciles it.

## Build and install

For a one-step setup — the binary, bundled catalogue, and daily cron runs at
10:00, 12:00, 15:00, and 18:00:

```bash
./scripts/install.sh
```

On native Windows PowerShell:

```powershell
.\scripts\install.ps1
```

`scripts/install.ps1` installs `update-agents.exe` under `$CARGO_HOME\bin`
(`~\.cargo\bin` by default), creates `~\.local\bin\update-agents.cmd`, installs
the bundled catalogue, and registers four daily `schtasks` entries. It uses
`%XDG_DATA_HOME%` when set to an absolute path, falling back to
`~\.local\share`. On Unix, `scripts/install.sh` uses cron.

The script installs one canonical binary at `$CARGO_HOME/bin/update-agents`
(`~/.cargo/bin` by default) and links `~/.local/bin/update-agents` to it,
replacing a stale regular copy from an older install. It replaces any
previously installed update-agents cron lines and leaves the rest of the
crontab untouched. Scheduled runs execute the canonical path in the
foreground with `--quiet --if-idle`: a successful run prints nothing, and a
scheduled run that collides with one already holding the run lock exits 0
instead of failing. Cron skips scheduled times when the machine is off or
asleep; missed runs are not replayed. Inspect or remove the entries with
`crontab -l` / `crontab -e`.

Clone the repository and install the binary:

```bash
git clone https://github.com/yhzion/update-agents.git
cd update-agents
cargo install --locked --path .
```

The canonical binary lives in Cargo's binary directory, normally
`~/.cargo/bin`, which must be on `PATH`; the installer also links
`~/.local/bin/update-agents` to it. Install the bundled catalogue separately;
`cargo install` installs only the binary:

```bash
case "${XDG_DATA_HOME:-}" in
  /*) data_home="$XDG_DATA_HOME" ;;
  *)  data_home="$HOME/.local/share" ;;
esac

install -d "$data_home/update-agents/agents.d"
install -m 644 agents.d/*.json "$data_home/update-agents/agents.d/"

update-agents --list
```

To inspect the checkout without installing either the binary or catalogue:

```bash
cargo run --locked -- --agents-dir ./agents.d --list
```

## Updating update-agents

Releases ship prebuilt binaries for macOS (arm64, x86_64), Linux (x86_64,
aarch64), and Windows (x86_64 MSVC). Update in place:

```bash
update-agents self-update
```

It downloads the asset for your OS/architecture, verifies its SHA-256 against
the release's `sha256sums.txt`, and atomically replaces the running
executable. The running path is canonicalized first, so invoking the
`~/.local/bin` symlink still replaces the canonical file every other name —
cron included — executes. `self-update` replaces only the binary; rerun
`scripts/install.sh` to refresh the bundled catalogue after descriptor changes.
Interactive dashboard runs also check for a newer release once a day and ask
`Update now? [y/N]`; `--plain` and background runs print a one-line notice
instead. The check is best-effort and never blocks or fails a run.

If the binary came from a Homebrew formula, self-update replaces the file brew
symlinks to, and the formula database catches up on the next
`brew upgrade update-agents`; run that command instead of self-update to stay
purely brew-managed.

## Usage

```bash
# Inspect commands and preflight status without running updates
update-agents --list

# Update all catalogue agents in the interactive dashboard
update-agents

# Update only selected agents
update-agents claude codex omp

# Limit parallel work and set the per-update timeout
update-agents --jobs 4 --timeout 600

# Skip the offline network gate (for a proxy-only network)
update-agents --online

# Use non-interactive status output
update-agents --plain pi omp

# Run in the background; print PID, report, and session log paths
update-agents --bg --jobs 4

# Use only the descriptors in a specific directory
update-agents --agents-dir ./agents.d --dry-run

# Replace this binary with the latest GitHub release
update-agents self-update
```

`--timeout` applies to each update command and defaults to 600 seconds. Version
probes have a separate 15-second limit. `--bg` always uses plain output and
cannot be combined with `--list` or `--dry-run`. Its launcher acknowledges
startup, not eventual update success; inspect the report for the final result.
Background completion also sends a best-effort notification when invoked from
tmux.

### Dashboard controls

| Key | Action while updates are running |
|---|---|
| `j` / `k` or arrow keys | Select an agent |
| `Enter` / `l` | Toggle the selected agent's log detail |
| `Page Up` / `Page Down` | Scroll the log detail, or page through the agent list |
| `?` | Toggle help |
| `q` / `Esc` | Request cancellation with confirmation |
| `Ctrl-C` | Cancel immediately |

After every job reaches a terminal state, the dashboard exits after five
seconds, or immediately on any key. The final summary and log paths remain in
the terminal. Plain and background runs do not wait for this countdown.

## Bundled agents

These are the commands in [`agents.d/`](agents.d/), not a promise that every
upstream installation supports the same update mechanism. `--list` shows the
resolved executable paths and preflight state on your machine.

| ID | Agent | Update command |
|---|---|---|
| `agent` | Cursor Agent | `agent update` |
| `agy` | AGY | `agy update` |
| `amp` | Amp | `amp update` |
| `claude` | Claude Code | `claude update` |
| `cline` | Cline | `npm install -g cline@latest` |
| `codex` | Codex CLI | `codex update` |
| `crush` | Crush | `npm install -g @charmland/crush@latest` |
| `dcode` | Deep Agents Code | `dcode update` |
| `droid` | Factory Droid | `droid update` |
| `dsh` | DeepSeek Harness | `npm install -g @deepseek-ai/dsh@latest` |
| `goose` | Goose | `goose update` |
| `grok` | Grok CLI | `grok update` |
| `mini` | mini-SWE-agent | `uv tool upgrade mini-swe-agent` |
| `muse` | Muse Code | `env MUSE_SYNC_UPDATE=1 muse --version` |
| `omp` | OMP | `omp update` |
| `opencode` | OpenCode | `opencode upgrade` |
| `vibe` | Vibe | `uv tool upgrade mistral-vibe` |

Installation caveats for some of these:

- `droid`: npm builds ship with auto-update disabled at build time, and
  `droid update` exists only in the standalone install. Use the standalone
  installer if you want this tool to keep droid current.
- `cline`, `crush`, and `dsh`: the npm global prefix may resolve through an nvm
  version directory. Switching node versions moves the global install, so the
  path resolved from cron may differ from your login shell. Point the cron
  `PATH` at the active node version, or install these globally outside nvm.
- `vibe`: the bundled descriptor runs `uv tool upgrade mistral-vibe` instead
  of `vibe update`, which asks for interactive confirmation. This matches a
  uv tool install; run `uv tool dir` to locate the tool directory on your
  platform.
- `mini`: mini-SWE-agent 3.1.0 has no `--version` option, so the descriptor
  reads stdout line 0 of `mini --help` (`This is mini-swe-agent version
  3.1.0.`). Updates run `uv tool upgrade mini-swe-agent`.

### OpenCode Native v2 platforms

OpenCode Native v2 itself ships native Linux, macOS, and Windows builds. The
`opencode` descriptor keeps one cross-platform contract: run `opencode upgrade`
for the resolved `opencode` executable and probe `opencode --version`. It does
not force Bun, npm, or another package manager; OpenCode tries to auto-detect
supported installation methods for the current platform. Bun is not required.
The descriptor's `npm-global` resource names a concurrency group; it does not
choose an installation method.

If automatic method detection fails, run `opencode upgrade --method <method>`
with a method listed by `opencode upgrade --help`. Use a custom `--agents-dir`
catalogue when you need extra `update.args`; the bundled descriptor remains
method-neutral so it works across installations. This agent updates OpenCode
itself, not the separate upstream `opencode-native` terminal-client preview.

On native Windows, a standalone `opencode.exe` starts without extra tools, but
its curl upgrade path needs Git Bash: without Git for Windows or an
`OPENCODE_GIT_BASH_PATH` override, `opencode upgrade` exits 1 with
`Git Bash is required to update OpenCode`. That is OpenCode's own installer
requirement, separate from the Git Bash-only limits of `update-agents` itself.

| Host OS | `update-agents` scope | OpenCode update path |
|---|---|---|
| Linux | Full Linux support | `opencode upgrade` in the shell where `opencode` is installed |
| macOS | Full macOS support | `opencode upgrade` in the shell where `opencode` is installed |
| Windows | Full native Windows and WSL support; Git Bash has narrower installer/runtime coverage | On native Windows run `opencode upgrade`; OpenCode's curl updater needs Git Bash or `OPENCODE_GIT_BASH_PATH`. In WSL run `opencode upgrade` inside WSL. |

### Add or customize an agent

The default catalogue combines two directories:

| Directory | Purpose |
|---|---|
| `~/.local/share/update-agents/agents.d` | Required bundled catalogue |
| `~/.config/update-agents/agents.d` | Optional additional user descriptors |

Absolute `XDG_DATA_HOME` and `XDG_CONFIG_HOME` values replace the corresponding
base directories; empty or relative values fall back to the paths above.
`--agents-dir DIR` replaces both catalogues rather than merging with them.
Duplicate IDs are rejected, so user descriptors are additive, not overrides.
To customize an existing agent, edit its installed descriptor or use a separate
catalogue with `--agents-dir`.

For a CLI named `my-agent` that supports `update` and `--version`, an additional
`my-agent.json` can contain:

```json
{
  "schema_version": 1,
  "id": "my-agent",
  "label": "My Agent",
  "installed": "my-agent",
  "update": { "program": "my-agent", "args": ["update"] },
  "version": { "program": "my-agent", "args": ["--version"] },
  "version_line": 0,
  "resource": "my-agent",
  "failure_contains": [],
  "checks": []
}
```

- `installed` identifies the executable that must already exist. Missing
  installed, updater, or configured version executables produce a
  not-detected job (recorded as `skipped` in the report).
- `version` is optional. `version_line` selects a zero-based nonempty line of its
  output and defaults to `0`.
- `resource` defaults to the agent ID. Use a shared value, such as `npm-global`,
  when several agents must not update concurrently.
- `failure_contains` holds case-sensitive output markers that make a job fail
  even if its updater exits successfully.
- `checks` accepts `git_clean` with a `path`, or `process_absent` with
  `cmdline_contains` literals. A failed or unverifiable check blocks the agent.

Programs and arguments are passed directly, without an implicit shell. Malformed
JSON, unsupported schema versions, unknown fields, and duplicate IDs abort
startup before any update command runs. See `update-agents --help` for the
schema and safety-check examples.

## Execution and safety

- **No automatic installation:** executables that are
  not detected are left out of the run list. The runner does not install
  missing agents or updater dependencies.
- **One run per state directory:** a file lock prevents overlapping runs using
  the same state directory and stays held while workers are active.
- **Bounded cancellation:** timeouts and cancellation send `SIGTERM` to each
  active command's process group, then escalate to `SIGKILL` if needed.
- **Non-interactive children:** updater stdin is closed, output goes directly
  to log files, and commands start in `$HOME` rather than your project directory.
- **Opt-in safety checks:** the runner supports worktree and process gates, but
  the bundled descriptors currently use empty `checks` arrays. It does not
  automatically detect every running agent session or unsafe installation.
- **Not a sandbox:** descriptors and upstream updaters run with your permissions.
  Update commands can modify installed tools; cancellation does not roll back
  changes already made. Review logs before sharing them, as upstream output may
  contain sensitive information.

## Reports and exit codes

Each run writes under:

```text
~/.local/state/update-agents/runs/<time>-<pid>/
```

An absolute `XDG_STATE_HOME` overrides `~/.local/state`. The run directory
contains `report.json`, `<agent-id>.log` for executed updates, and
`<agent-id>.before.log` / `<agent-id>.after.log` when those version probes run.
Background runs also capture terminal output in `session.log`.

The report records counts and per-agent status, commands, before/after version
text, exit code, elapsed time, messages, and log paths,
including not-detected (recorded as `skipped`) and blocked agents. A
successful update status reflects the updater's exit result and configured
failure markers, not a guarantee that its version changed.

| Exit code | Meaning |
|---|---|
| `0` | Every selected agent succeeded or was not detected |
| `1` | An update failed, timed out, or was cancelled; also used for startup I/O and lock failures |
| `2` | Invalid arguments, unknown agent IDs, or a catalogue error; no updates ran |
| `3` | No updates failed, but at least one agent was blocked |

## Development

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

The implementation is split by responsibility:

| Path | Responsibility |
|---|---|
| [`src/main.rs`](src/main.rs) | CLI options, catalogue selection, run lock, background mode, and exit codes |
| [`src/catalog.rs`](src/catalog.rs) | Descriptor validation, executable resolution, and preflight checks |
| [`src/engine.rs`](src/engine.rs) | Scheduling, process management, log capture, and JSON reports |
| [`src/ui.rs`](src/ui.rs) | Live Ratatui dashboard and keyboard controls |
| [`src/model.rs`](src/model.rs) | Shared command, job, and run-state types |
| [`agents.d/`](agents.d/) | Bundled agent descriptors |
