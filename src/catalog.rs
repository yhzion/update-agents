//! Data-driven tool catalogue.
//!
//! Every agent is described by a JSON descriptor in an `agents.d` directory;
//! supporting a new CLI requires only a new descriptor file, never a code
//! change. Built-in descriptors load from
//! `$XDG_DATA_HOME/update-agents/agents.d` (fallback
//! `~/.local/share/update-agents/agents.d`); user descriptors load from
//! `$XDG_CONFIG_HOME/update-agents/agents.d` (fallback
//! `~/.config/update-agents/agents.d`). An explicit directory replaces both.
//!
//! Loading is strict and fails closed: malformed JSON, unknown fields,
//! duplicate or unsafe ids, and invalid safety checks abort startup before
//! anything executes. Missing executables mark a tool `skipped` (the engine
//! records it and attempts nothing); failed read-only safety checks mark it
//! `blocked` instead of silently attempting an update.

use std::collections::HashMap;
use std::env;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(all(unix, not(target_os = "macos")))]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::model::{CommandSpec, Preflight, ToolSpec};

/// Only descriptors written for this schema version load; anything else must
/// fail loudly instead of being misinterpreted.
const SUPPORTED_SCHEMA: u32 = 1;
const MAX_ID_LEN: usize = 64;
/// Upper bound for version_line so a typo cannot seek absurd depths.
const MAX_VERSION_LINE: usize = 10_000;
const GIT_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const GIT_CHECK_POLL: Duration = Duration::from_millis(10);
const GIT_STDOUT_CAP: usize = 64 * 1024;
const GIT_STDERR_CAP: usize = 4 * 1024;
#[cfg(all(unix, not(target_os = "macos")))]
const CMDLINE_CAP: usize = 64 * 1024;
/// Bound for the whole `ps` process table on macOS. Real tables run to a few
/// hundred KiB; a table larger than this is reported as truncated and the
/// check fails closed instead of silently scanning a prefix.
#[cfg(any(target_os = "macos", test))]
const PS_OUTPUT_CAP: usize = 16 * 1024 * 1024;
#[cfg(target_os = "macos")]
const PS_STDERR_CAP: usize = 4 * 1024;
/// Longest fragment of command output quoted inside a reason string.
const REASON_CAP: usize = 240;

/// Load the catalogue. `None` reads the built-in directory (required) plus
/// the optional user directory; `Some(dir)` reads exactly that directory and
/// requires it to exist. Fails closed on any malformed descriptor.
pub fn load(directory: Option<&Path>) -> io::Result<Vec<ToolSpec>> {
    match directory {
        Some(dir) => load_from(Some(dir), None),
        None => {
            let builtin = builtin_dir()?;
            let user = user_dir()?;
            load_from(Some(builtin.as_path()), Some(user.as_path()))
        }
    }
}

fn load_from(builtin: Option<&Path>, user: Option<&Path>) -> io::Result<Vec<ToolSpec>> {
    let mut specs = Vec::new();
    let mut seen: HashMap<String, PathBuf> = HashMap::new();
    if let Some(dir) = builtin {
        load_dir(dir, true, &mut specs, &mut seen)?;
    }
    if let Some(dir) = user {
        load_dir(dir, false, &mut specs, &mut seen)?;
    }
    Ok(specs)
}

/// Built-in descriptor directory: `$XDG_DATA_HOME/update-agents/agents.d`,
/// falling back to `~/.local/share/update-agents/agents.d` when the env var
/// is unset, empty or relative (same resolution as the `--help` PATHS text).
fn builtin_dir() -> io::Result<PathBuf> {
    base_dir("XDG_DATA_HOME", ".local/share")
}

/// User descriptor directory: `$XDG_CONFIG_HOME/update-agents/agents.d`,
/// falling back to `~/.config/update-agents/agents.d` under the same rules.
fn user_dir() -> io::Result<PathBuf> {
    base_dir("XDG_CONFIG_HOME", ".config")
}

/// Shared XDG base-directory resolution. Delegates to the crate-root
/// `xdg_dir` so the catalogue defaults always match the documented PATHS;
/// its error is the meaningful "HOME is not set to an absolute path".
fn base_dir(var: &str, fallback: &str) -> io::Result<PathBuf> {
    crate::xdg_dir(var, fallback)
        .map(|dir| dir.join("update-agents").join("agents.d"))
        .map_err(invalid)
}

/// Read every `*.json` in `dir`, sorted by file name. The built-in directory
/// is required; the user directory may be missing or empty.
fn load_dir(
    dir: &Path,
    required: bool,
    specs: &mut Vec<ToolSpec>,
    seen: &mut HashMap<String, PathBuf>,
) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if required {
                return Err(io::Error::new(
                    e.kind(),
                    format!("agent directory not found: {} ({e})", dir.display()),
                ));
            }
            return Ok(());
        }
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("cannot read agent directory {}: {e}", dir.display()),
            ));
        }
    };

    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot read agent directory {}: {e}", dir.display()),
            )
        })?;
        let path = entry.path();
        if is_descriptor_file(&path) {
            files.push(path);
        }
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    for path in files {
        let spec = read_spec(&path)?;
        if let Some(first) = seen.get(&spec.id) {
            return Err(invalid(format!(
                "duplicate agent id '{}': defined in both {} and {}",
                spec.id,
                first.display(),
                path.display()
            )));
        }
        seen.insert(spec.id.clone(), path);
        specs.push(spec);
    }
    Ok(())
}

fn is_descriptor_file(path: &Path) -> bool {
    path.extension() == Some(OsStr::new("json"))
        && fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

fn read_spec(path: &Path) -> io::Result<ToolSpec> {
    let text = fs::read_to_string(path)
        .map_err(|e| invalid(format!("cannot read {}: {e}", path.display())))?;
    let def: AgentDef = serde_json::from_str(&text)
        .map_err(|e| invalid(format!("cannot parse {}: {e}", path.display())))?;
    build_spec(def).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentDef {
    schema_version: u32,
    id: String,
    label: String,
    installed: String,
    update: CommandDef,
    #[serde(default)]
    version: Option<CommandDef>,
    #[serde(default)]
    version_line: Option<usize>,
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    failure_contains: Vec<String>,
    #[serde(default)]
    checks: Vec<CheckDef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandDef {
    program: String,
    #[serde(default)]
    args: Vec<String>,
}

/// Safety check as written in a descriptor. Parsed as a flat struct so
/// unknown fields are rejected reliably, then validated per kind.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckDef {
    kind: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default, rename = "cmdline_contains")]
    cmdline_contains: Option<Vec<String>>,
}

/// Validated safety check, ready to evaluate.
enum Check {
    GitClean { path: PathBuf },
    ProcessAbsent { cmdline_contains: Vec<String> },
}

fn build_spec(def: AgentDef) -> io::Result<ToolSpec> {
    if def.schema_version != SUPPORTED_SCHEMA {
        return Err(invalid(format!(
            "unsupported schema_version {} (expected {SUPPORTED_SCHEMA})",
            def.schema_version
        )));
    }
    validate_id(&def.id)?;
    if def.label.trim().is_empty() {
        return Err(invalid("label must be non-empty"));
    }
    if def.installed.is_empty() || def.installed.contains('\0') {
        return Err(invalid(
            "installed must be a non-empty executable name or path",
        ));
    }
    validate_command(&def.update, "update")?;
    if let Some(version) = &def.version {
        validate_command(version, "version")?;
    }
    let version_line = def.version_line.unwrap_or(0);
    if version_line > MAX_VERSION_LINE {
        return Err(invalid(format!(
            "version_line {version_line} exceeds {MAX_VERSION_LINE}"
        )));
    }
    let resource = def.resource.unwrap_or_else(|| def.id.clone());
    if resource.trim().is_empty() {
        return Err(invalid("resource must be non-empty"));
    }
    validate_literals(&def.failure_contains, "failure_contains")?;
    // The engine's marker scan (scan_log_for_markers) fails verification for
    // any failure_contains marker longer than its private MAX_MARKER_BYTES;
    // reject over-long markers here so a bad descriptor is a load-time
    // config error instead of a runtime failed verification.
    if let Some(marker) = def.failure_contains.iter().find(|m| m.len() > 4096) {
        return Err(invalid(format!(
            "failure_contains entry is {} bytes; the limit is 4096 (engine MAX_MARKER_BYTES)",
            marker.len()
        )));
    }
    let checks: Vec<Check> = def
        .checks
        .iter()
        .map(parse_check)
        .collect::<io::Result<Vec<_>>>()?;

    // Absence is a skipped state, never an install prompt. Resolution errors
    // above are definition bugs and abort loading instead. The first missing
    // executable names the reason; later gaps cannot override it.
    let mut preflight = Preflight::Ready;

    if resolve_program(&def.installed)?.is_none() {
        preflight = Preflight::Skipped(not_found_reason("executable", &def.installed));
    }

    let update_resolved = resolve_program(&def.update.program)?;
    if update_resolved.is_none() && matches!(preflight, Preflight::Ready) {
        preflight = Preflight::Skipped(not_found_reason("update program", &def.update.program));
    }

    let version_resolved = match &def.version {
        Some(version) => {
            let resolved = resolve_program(&version.program)?;
            if resolved.is_none() && matches!(preflight, Preflight::Ready) {
                preflight =
                    Preflight::Skipped(not_found_reason("version program", &version.program));
            }
            resolved
        }
        None => None,
    };

    // Read-only safety checks run only when every executable resolves: a
    // tool that cannot run cannot be made unsafe by a dirty worktree or a
    // live process. Any inability to establish safety blocks it.
    if matches!(preflight, Preflight::Ready) {
        for check in &checks {
            if let Some(reason) = evaluate_check(check) {
                preflight = Preflight::Blocked(reason);
                break;
            }
        }
    }

    let update_program = program_string(&update_resolved, &def.update.program);
    let version = def.version.map(|version| CommandSpec {
        program: program_string(&version_resolved, &version.program),
        args: version.args,
    });

    Ok(ToolSpec {
        id: def.id,
        label: def.label,
        update: CommandSpec {
            program: update_program,
            args: def.update.args,
        },
        version,
        resource,
        version_line,
        failure_contains: def.failure_contains,
        preflight,
    })
}

fn validate_id(id: &str) -> io::Result<()> {
    let bad = || {
        invalid(format!(
            "invalid agent id '{id}': use 1-{MAX_ID_LEN} ASCII chars [A-Za-z0-9._-] starting with a letter or digit"
        ))
    };
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(bad());
    }
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return Err(bad()),
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err(bad());
    }
    Ok(())
}

fn validate_command(cmd: &CommandDef, role: &str) -> io::Result<()> {
    if cmd.program.is_empty() || cmd.program.contains('\0') {
        return Err(invalid(format!(
            "{role} program must be a non-empty executable name or absolute path"
        )));
    }
    for arg in &cmd.args {
        if arg.is_empty() || arg.contains('\0') {
            return Err(invalid(format!(
                "{role} arguments must be non-empty and free of NUL bytes"
            )));
        }
    }
    Ok(())
}

fn validate_literals(list: &[String], field: &str) -> io::Result<()> {
    for item in list {
        // An empty literal would match any output and flip successes to
        // failures, so it is rejected outright.
        if item.is_empty() || item.contains('\0') {
            return Err(invalid(format!(
                "{field} entries must be non-empty and free of NUL bytes"
            )));
        }
    }
    Ok(())
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Expand a leading `~`, `~/` or `$HOME/` in a path value. Nothing else is
/// expanded: descriptor fields never get shell-style substitution.
fn expand_home(value: &str) -> Option<PathBuf> {
    let home = env::var_os("HOME").filter(|h| !h.is_empty())?;
    let home = PathBuf::from(home);
    if value == "~" || value == "$HOME" {
        return Some(home);
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    if let Some(rest) = value.strip_prefix("$HOME/") {
        return Some(home.join(rest));
    }
    None
}

/// Directories searched for bare program names: PATH first, then the known
/// version-manager bin dirs that are commonly absent from non-login PATH.
pub(crate) fn program_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path).filter(|d| !d.as_os_str().is_empty()));
    }
    if let Some(home) = env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".grok/bin"));
        dirs.push(home.join(".bun/bin"));
    }
    // Keep the first occurrence of each directory: PATH often contains the
    // same bin dir more than once, and the child PATH must stay compact.
    let mut unique = Vec::with_capacity(dirs.len());
    for dir in dirs {
        if !unique.iter().any(|seen| seen == &dir) {
            unique.push(dir);
        }
    }
    unique
}

/// PATH value for updater children. Preflight resolves bare programs through
/// `program_search_dirs`; the child must search the same directories, or a
/// descriptor can be `ready` and still fail when its updater invokes a bare
/// helper (for example `env`, npm shebangs, or a vendor launcher).
pub(crate) fn child_path() -> Option<OsString> {
    let dirs = program_search_dirs();
    if dirs.is_empty() {
        return None;
    }
    env::join_paths(dirs).ok()
}

/// Executable in the sense of `access(2)` with `X_OK`, which is what the
/// engine's spawn will be held to: the permission class of the current
/// user decides, not "any exec bit is set". A file that is executable only
/// for another class resolves here and then fails to start, so it is not
/// reported as found. Directories are searchable, never runnable, so they
/// never qualify.
#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(md) if md.is_file() => {}
        _ => return false,
    }
    match CString::new(path.as_os_str().as_bytes()) {
        // A path with an interior NUL cannot name a file.
        Ok(path) => unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 },
        Err(_) => false,
    }
}

#[cfg(windows)]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|md| md.is_file())
}

/// Resolve a program reference to an absolute, non-canonicalized path.
/// Path-like values (~, $HOME, absolute) are used as authored; bare names are
/// looked up in PATH and the known bin dirs. Symlink paths are kept as-is so
/// in-place upgrades keep working through the same symlink. `Ok(None)` means
/// "not found"; `Err` marks the definition itself invalid.
#[cfg(unix)]
fn resolve_program(value: &str) -> io::Result<Option<PathBuf>> {
    let has_path_separator = value.contains('/') || (cfg!(windows) && value.contains('\\'));
    if has_path_separator {
        let path = match expand_home(value) {
            Some(path) => path,
            None => PathBuf::from(value),
        };
        if !path.is_absolute() {
            return Err(invalid(format!(
                "program '{value}' looks like a path but is not absolute; use ~, $HOME or an absolute path"
            )));
        }
        return Ok(if is_executable_file(&path) {
            Some(path)
        } else {
            None
        });
    }
    for dir in program_search_dirs() {
        let candidate = dir.join(value);
        if is_executable_file(&candidate) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

#[cfg(windows)]
fn windows_program_extensions() -> Vec<String> {
    let mut extensions: Vec<String> = env::var("PATHEXT")
        .unwrap_or_default()
        .split(';')
        .filter(|part| !part.trim().is_empty())
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    if extensions.is_empty() {
        extensions = [".com", ".exe", ".bat", ".cmd"]
            .into_iter()
            .map(str::to_string)
            .collect();
    }
    for required in [".exe", ".cmd", ".bat"] {
        if !extensions.iter().any(|ext| ext == required) {
            extensions.push(required.to_string());
        }
    }
    extensions
}

#[cfg(windows)]
fn windows_program_candidates(base: &Path) -> Vec<PathBuf> {
    if base.extension().is_some() {
        return vec![base.to_path_buf()];
    }
    let base_os = base.as_os_str().to_os_string();
    windows_program_extensions()
        .into_iter()
        .map(|extension| {
            let mut candidate = base_os.clone();
            candidate.push(extension);
            PathBuf::from(candidate)
        })
        .collect()
}

#[cfg(windows)]
fn windows_find_in_dir(dir: &Path, value: &str) -> Option<PathBuf> {
    let base = dir.join(value);
    windows_program_candidates(&base)
        .into_iter()
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(windows)]
fn resolve_program(value: &str) -> io::Result<Option<PathBuf>> {
    let has_path_separator = value.contains('/') || value.contains('\\');
    if has_path_separator {
        let path = match expand_home(value) {
            Some(path) => path,
            None => PathBuf::from(value),
        };
        if !path.is_absolute() {
            return Err(invalid(format!(
                "program '{value}' looks like a path but is not absolute; use ~, $HOME or an absolute path"
            )));
        }
        if path.extension().is_some() {
            return Ok(if is_executable_file(&path) {
                Some(path)
            } else {
                None
            });
        }
        return Ok(windows_program_candidates(&path)
            .into_iter()
            .find(|candidate| is_executable_file(candidate)));
    }
    for dir in program_search_dirs() {
        if let Some(candidate) = windows_find_in_dir(&dir, value) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn program_string(resolved: &Option<PathBuf>, original: &str) -> String {
    match resolved {
        Some(path) => path.to_string_lossy().into_owned(),
        None => original.to_string(),
    }
}

fn not_found_reason(what: &str, name: &str) -> String {
    format!("{what} '{name}' not found in PATH or ~/.local/bin, ~/.grok/bin, ~/.bun/bin")
}

fn parse_check(def: &CheckDef) -> io::Result<Check> {
    match def.kind.as_str() {
        "git_clean" => {
            if def.cmdline_contains.is_some() {
                return Err(invalid("git_clean check must not set cmdline_contains"));
            }
            let raw = match def.path.as_deref() {
                Some(path) if !path.trim().is_empty() => path,
                _ => return Err(invalid("git_clean check requires a non-empty 'path'")),
            };
            if raw.contains('\0') {
                return Err(invalid("git_clean path must be free of NUL bytes"));
            }
            let path = match expand_home(raw) {
                Some(path) => path,
                None => PathBuf::from(raw),
            };
            if !path.is_absolute() {
                return Err(invalid(format!(
                    "git_clean path '{raw}' must start with ~, $HOME or be absolute"
                )));
            }
            Ok(Check::GitClean { path })
        }
        "process_absent" => {
            if def.path.is_some() {
                return Err(invalid("process_absent check must not set 'path'"));
            }
            let patterns = match def.cmdline_contains.as_deref() {
                Some(patterns) => patterns,
                None => return Err(invalid("process_absent check requires 'cmdline_contains'")),
            };
            if patterns.is_empty() {
                return Err(invalid(
                    "process_absent check requires at least one cmdline_contains entry",
                ));
            }
            validate_literals(patterns, "cmdline_contains")?;
            Ok(Check::ProcessAbsent {
                cmdline_contains: patterns.to_vec(),
            })
        }
        other => Err(invalid(format!("unknown safety check kind '{other}'"))),
    }
}

fn evaluate_check(check: &Check) -> Option<String> {
    match check {
        Check::GitClean { path } => check_git_clean(path),
        Check::ProcessAbsent { cmdline_contains } => check_process_absent(cmdline_contains),
    }
}

/// `git status --porcelain` (untracked included) on the descriptor's
/// worktree must produce no output. `--no-optional-locks` keeps the check
/// free of index writes. Any failure to establish cleanliness blocks.
fn check_git_clean(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return Some(format!(
            "git_clean: {} does not exist or is not a directory",
            path.display()
        ));
    }
    let git = match resolve_program("git") {
        Ok(Some(git)) => git,
        Ok(None) => return Some("git_clean: git executable not found".to_string()),
        Err(e) => return Some(format!("git_clean: {e}")),
    };
    let mut child = match Command::new(&git)
        .args(["--no-optional-locks", "-C"])
        .arg(path)
        .args(["status", "--porcelain"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Some(format!("git_clean: cannot run git: {e}")),
    };

    let stdout = bounded_read(child.stdout.take(), GIT_STDOUT_CAP);
    let stderr = bounded_read(child.stderr.take(), GIT_STDERR_CAP);

    let deadline = Instant::now() + GIT_CHECK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("git status timed out".to_string());
            }
            Ok(None) => thread::sleep(GIT_CHECK_POLL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("cannot wait for git: {e}"));
            }
        }
    };

    let out = match join_bytes(stdout, deadline, "git status output") {
        Ok(bytes) => bytes,
        Err(reason) => return Some(format!("git_clean: {reason}")),
    };

    match status {
        Err(reason) => Some(format!("git_clean: {reason}")),
        Ok(status) if !status.success() => {
            let detail = join_bytes(stderr, deadline, "git status errors")
                .ok()
                .map(|bytes| one_line(&bytes))
                .unwrap_or_default();
            if detail.is_empty() {
                Some(format!(
                    "git_clean: git status failed with {}",
                    exit_text(status.code())
                ))
            } else {
                Some(format!(
                    "git_clean: git status failed with {}: {detail}",
                    exit_text(status.code())
                ))
            }
        }
        Ok(_) if out.is_empty() => None,
        Ok(_) => Some(format!(
            "git_clean: {} has uncommitted changes ({})",
            path.display(),
            one_line(&out)
        )),
    }
}

/// Own-user processes whose full command line contains every listed literal
/// mark the tool unsafe. Failure to inspect the process table, or to read the
/// command line of an own-user process, fails closed. The blocked reason
/// names the PID and the configured patterns but never the command line
/// itself: arguments can embed API keys or other private launch details.
#[cfg(target_os = "macos")]
fn check_process_absent(patterns: &[String]) -> Option<String> {
    check_process_absent_ps(patterns)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn check_process_absent(patterns: &[String]) -> Option<String> {
    check_process_absent_procfs(patterns)
}

#[cfg(windows)]
fn check_process_absent(_patterns: &[String]) -> Option<String> {
    Some("process_absent: process inspection is not implemented on Windows".to_string())
}

/// macOS has no `/proc`; the process table comes from
/// `ps -axww -o pid=,uid=,command=` (`ww`: never clip command lines to a
/// terminal width). Output lines look like `  1234   501 /bin/launchd ...`:
/// a right-aligned pid and uid followed by the full command line, separated
/// by runs of padding spaces. Lines without two numeric fields cannot name
/// an own process and are skipped; spawn, wait, read and truncation failures
/// fail closed, like the Linux `/proc` path.
#[cfg(target_os = "macos")]
fn check_process_absent_ps(patterns: &[String]) -> Option<String> {
    let mut child = match Command::new("ps")
        .args(["-axww", "-o", "pid=,uid=,command="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Some(format!("process_absent: cannot run ps: {e}")),
    };

    let stdout = bounded_read(child.stdout.take(), PS_OUTPUT_CAP);
    let stderr = bounded_read(child.stderr.take(), PS_STDERR_CAP);

    let deadline = Instant::now() + GIT_CHECK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("ps timed out".to_string());
            }
            Ok(None) => thread::sleep(GIT_CHECK_POLL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("cannot wait for ps: {e}"));
            }
        }
    };

    let out = match join_captured(stdout, deadline, "ps output") {
        Ok(captured) => captured,
        Err(reason) => return Some(format!("process_absent: {reason}")),
    };

    let status = match status {
        Err(reason) => return Some(format!("process_absent: {reason}")),
        Ok(status) => status,
    };
    if !status.success() {
        let detail = join_bytes(stderr, deadline, "ps errors")
            .ok()
            .map(|bytes| one_line(&bytes))
            .unwrap_or_default();
        return Some(if detail.is_empty() {
            format!(
                "process_absent: ps failed with {}",
                exit_text(status.code())
            )
        } else {
            format!(
                "process_absent: ps failed with {}: {detail}",
                exit_text(status.code())
            )
        });
    }

    let own_uid = unsafe { libc::getuid() };
    scan_ps_table(&out.bytes, out.truncated, own_uid, patterns)
}

/// One `ps -o pid=,uid=,command=` line split into pid, uid and the command
/// line. Columns are right-aligned, so any run of whitespace separates the
/// fields. `None` means the line is not a process line; a command of `None`
/// means the line names a process but carries no command text.
#[cfg(any(target_os = "macos", test))]
fn parse_ps_line(line: &str) -> Option<(u32, u32, Option<&str>)> {
    let rest = line.trim_start();
    let (pid, rest) = rest.split_once(char::is_whitespace)?;
    let pid: u32 = pid.parse().ok()?;
    let rest = rest.trim_start();
    let (uid, cmdline) = match rest.split_once(char::is_whitespace) {
        Some((uid, cmdline)) => (uid, Some(cmdline.trim_start())),
        None => (rest, None),
    };
    let uid: u32 = uid.parse().ok()?;
    Some((pid, uid, cmdline.filter(|c| !c.is_empty())))
}

/// Scans a captured `ps` table for an own-user process whose command line
/// contains every pattern. A truncated table cannot prove absence, and an
/// own process line without command text cannot be inspected: both fail
/// closed.
#[cfg(any(target_os = "macos", test))]
fn scan_ps_table(out: &[u8], truncated: bool, own_uid: u32, patterns: &[String]) -> Option<String> {
    if truncated {
        return Some(format!(
            "process_absent: process table truncated at {PS_OUTPUT_CAP} bytes"
        ));
    }
    for line in String::from_utf8_lossy(out).lines() {
        // Not a process line: skip rather than fail on unrelated text.
        let Some((pid, uid, cmdline)) = parse_ps_line(line) else {
            continue;
        };
        if uid != own_uid {
            continue;
        }
        let Some(cmdline) = cmdline else {
            return Some(format!(
                "process_absent: cannot read command line of own process {pid}"
            ));
        };
        if patterns
            .iter()
            .all(|pattern| cmdline.contains(pattern.as_str()))
        {
            return Some(format!(
                "process_absent: live process {pid} matches [{}]",
                patterns.join(", ")
            ));
        }
    }
    None
}

/// Linux implementation: `/proc/<pid>/cmdline` walk.
#[cfg(all(unix, not(target_os = "macos")))]
fn check_process_absent_procfs(patterns: &[String]) -> Option<String> {
    let own_uid = match fs::metadata("/proc/self") {
        Ok(md) => md.uid(),
        Err(e) => return Some(format!("process_absent: cannot identify own user: {e}")),
    };
    let entries = match fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(e) => return Some(format!("process_absent: cannot inspect /proc: {e}")),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let pid: u32 = match entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        {
            Some(pid) => pid,
            None => continue,
        };
        let dir = entry.path();
        let uid = match fs::metadata(&dir) {
            Ok(md) => md.uid(),
            // Another user's process (hidepid) or one that just exited.
            Err(_) => continue,
        };
        if uid != own_uid {
            continue;
        }
        let cmdline = match read_cmdline(&dir) {
            Ok(cmdline) => cmdline,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue, // exited meanwhile
            Err(e) => {
                return Some(format!(
                    "process_absent: cannot read cmdline of own process {pid}: {e}"
                ));
            }
        };
        if cmdline.joined.is_empty() {
            continue; // kernel thread or zombie
        }
        if patterns
            .iter()
            .all(|pattern| cmdline.joined.contains(pattern.as_str()))
        {
            return Some(format!(
                "process_absent: live process {pid} matches [{}]",
                patterns.join(", ")
            ));
        }
        if cmdline.truncated {
            // The pattern may sit past the cap: a retained prefix cannot prove
            // absence, so fail closed instead of reporting the tool safe.
            return Some(format!(
                "process_absent: command line of own process {pid} truncated at {CMDLINE_CAP} bytes"
            ));
        }
    }
    None
}

/// A command line rendered for pattern matching, plus whether the read
/// stopped at `CMDLINE_CAP` with bytes still unread.
#[cfg(all(unix, not(target_os = "macos")))]
struct Cmdline {
    joined: String,
    truncated: bool,
}

/// /proc/<pid>/cmdline is NUL-separated argv; render args space-joined so
/// configured literals match within a single argument. Reads at most
/// `CMDLINE_CAP` bytes and reports only then-truncation: a command line that
/// ends exactly at the cap is complete.
#[cfg(all(unix, not(target_os = "macos")))]
fn read_cmdline(dir: &Path) -> io::Result<Cmdline> {
    let mut file = fs::File::open(dir.join("cmdline"))?;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        match file.read(&mut chunk)? {
            0 => break,
            n => {
                let retain = CMDLINE_CAP.saturating_sub(buf.len());
                if retain < n {
                    // Bytes past the cap exist, so the retained prefix is not
                    // the whole command line. Stop reading the rest.
                    truncated = true;
                    buf.extend_from_slice(&chunk[..retain]);
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
    }
    let args: Vec<String> = buf
        .split(|&byte| byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    Ok(Cmdline {
        joined: args.join(" "),
        truncated,
    })
}

/// Bytes drained from a pipe, plus whether anything past the cap was
/// discarded.
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Drain a pipe on a helper thread, retaining at most `cap` bytes so a huge
/// output can never balloon memory or deadlock the writer. Discarding bytes
/// past the cap is reported through `Captured::truncated`. The result goes
/// through a channel rather than the thread's handle so the caller can wait
/// with a deadline: a grandchild that inherited the pipe keeps it open
/// forever, and a plain `join()` would hang the loader with it.
fn bounded_read<R>(stream: Option<R>, cap: usize) -> Receiver<io::Result<Captured>>
where
    R: Read + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    // The handle is dropped on purpose: the reader is awaited through `rx`
    // with a deadline, and is left to finish on its own past that.
    thread::spawn(move || {
        let _ = tx.send(drain(stream, cap));
    });
    rx
}

/// Read `stream` to EOF, keeping at most `cap` bytes.
fn drain<R>(stream: Option<R>, cap: usize) -> io::Result<Captured>
where
    R: Read,
{
    let mut captured = Captured {
        bytes: Vec::new(),
        truncated: false,
    };
    let mut stream = match stream {
        Some(stream) => stream,
        None => return Ok(captured),
    };
    captured.bytes.reserve(8192.min(cap));
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(captured),
            Ok(n) => {
                let retain = cap.saturating_sub(captured.bytes.len());
                if n > retain {
                    captured.truncated = true;
                }
                if retain > 0 {
                    captured.bytes.extend_from_slice(&chunk[..n.min(retain)]);
                }
                // Keep draining past the cap so the writer never blocks.
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Wait for a reader's result until `deadline`. A reader still draining by
/// then is abandoned: it keeps draining in the background, and the check
/// fails closed instead of hanging.
fn join_captured(
    reader: Receiver<io::Result<Captured>>,
    deadline: Instant,
    what: &str,
) -> Result<Captured, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(format!("{what} reader timed out"));
    }
    match reader.recv_timeout(remaining) {
        Ok(Ok(captured)) => Ok(captured),
        Ok(Err(e)) => Err(format!("cannot read {what}: {e}")),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("{what} reader timed out")),
        // The reader thread panicked before sending.
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(format!("{what} reader failed")),
    }
}

fn join_bytes(
    reader: Receiver<io::Result<Captured>>,
    deadline: Instant,
    what: &str,
) -> Result<Vec<u8>, String> {
    join_captured(reader, deadline, what).map(|captured| captured.bytes)
}

fn exit_text(code: Option<i32>) -> String {
    match code {
        Some(code) => format!("exit status {code}"),
        None => "a signal".to_string(),
    }
}

/// First line of raw output, lossy, control-free, bounded - for reason
/// strings shown in the UI.
fn one_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut line = String::new();
    for c in text.chars() {
        if c == '\n' || c == '\r' {
            if !line.is_empty() {
                break;
            }
            continue;
        }
        if c.is_control() {
            line.push(' ');
        } else {
            line.push(c);
        }
    }
    line.trim().chars().take(REASON_CAP).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    /// `process_absent` scans the machine-wide process table, so a live probe
    /// spawned by one test is visible to every other. Serialize the tests that
    /// depend on that shared state.
    #[cfg(unix)]
    static PROCESS_TABLE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(unix)]
    fn lock_process_table() -> std::sync::MutexGuard<'static, ()> {
        PROCESS_TABLE.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> io::Result<TempDir> {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let dir = env::temp_dir().join(format!(
                "update-agents-catalog-{tag}-{}-{n}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir)?;
            Ok(TempDir(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(dir: &Path, name: &str, content: &str) {
        fs::write(dir.join(name), content).expect("write test file");
    }

    /// A real executable file the loader can stat; never executed.
    fn fake_exe(dir: &Path, name: &str) -> String {
        let path = dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        });
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write test exe");
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod test exe");
        path.to_str().expect("utf8 temp path").to_string()
    }

    fn descriptor_json(id: &str, program: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "id": id,
            "label": format!("Label {id}"),
            "installed": program,
            "update": {"program": program, "args": ["update"]},
            "version": {"program": program, "args": ["--version"]},
            "version_line": 0,
            "resource": format!("res-{id}"),
            "failure_contains": [],
            "checks": []
        })
    }

    #[test]
    fn adding_a_descriptor_file_extends_the_catalogue() {
        let dir = TempDir::new("extend").expect("temp dir");
        let exe = fake_exe(dir.path(), "tool-bin");

        let specs = load(Some(dir.path())).expect("empty explicit dir loads");
        assert!(specs.is_empty());

        write_file(
            dir.path(),
            "b.json",
            &descriptor_json("beta", &exe).to_string(),
        );
        let specs = load(Some(dir.path())).expect("one descriptor loads");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].id, "beta");

        // A new file extends the catalogue with zero code changes.
        write_file(
            dir.path(),
            "a.json",
            &descriptor_json("alpha", &exe).to_string(),
        );
        let specs = load(Some(dir.path())).expect("two descriptors load");
        let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["alpha", "beta"],
            "descriptors load in sorted file order"
        );
    }

    #[test]
    fn malformed_json_fails_closed() {
        let dir = TempDir::new("malformed").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        write_file(
            dir.path(),
            "ok.json",
            &descriptor_json("ok", &exe).to_string(),
        );
        write_file(dir.path(), "broken.json", "{ not json");
        assert!(
            load(Some(dir.path())).is_err(),
            "one malformed descriptor must abort loading"
        );
    }

    #[test]
    fn unknown_fields_fail_closed() {
        let dir = TempDir::new("unknown-field").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("x", &exe);
        def["surprise"] = serde_json::json!(1);
        write_file(dir.path(), "x.json", &def.to_string());
        assert!(
            load(Some(dir.path())).is_err(),
            "unknown fields must be rejected"
        );
    }

    #[test]
    fn unknown_check_kind_fails_closed() {
        let dir = TempDir::new("check-kind").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("y", &exe);
        def["checks"] = serde_json::json!([{"kind": "martian", "path": "/tmp"}]);
        write_file(dir.path(), "y.json", &def.to_string());
        assert!(load(Some(dir.path())).is_err());
    }

    #[test]
    fn check_field_mismatch_fails_closed() {
        let dir = TempDir::new("check-fields").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("z", &exe);
        def["checks"] =
            serde_json::json!([{"kind": "git_clean", "path": "/tmp", "cmdline_contains": ["x"]}]);
        write_file(dir.path(), "z.json", &def.to_string());
        assert!(load(Some(dir.path())).is_err());
    }

    #[test]
    fn duplicate_ids_fail_closed() {
        let dir = TempDir::new("dup").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        write_file(
            dir.path(),
            "a.json",
            &descriptor_json("dup", &exe).to_string(),
        );
        write_file(
            dir.path(),
            "b.json",
            &descriptor_json("dup", &exe).to_string(),
        );
        assert!(
            load(Some(dir.path())).is_err(),
            "duplicate ids must abort loading"
        );
    }

    #[test]
    fn unsafe_ids_fail_closed() {
        let exe_dir = TempDir::new("unsafe-id-exe").expect("temp dir");
        let exe = fake_exe(exe_dir.path(), "bin");
        for id in ["../escape", "has space", ""] {
            let dir = TempDir::new("unsafe-id").expect("temp dir");
            write_file(dir.path(), "x.json", &descriptor_json(id, &exe).to_string());
            assert!(
                load(Some(dir.path())).is_err(),
                "id '{id}' must be rejected"
            );
        }
    }

    /// Reason string of a skipped preflight; panics on any other kind.
    fn skipped_reason(spec: &ToolSpec) -> &str {
        match &spec.preflight {
            Preflight::Skipped(reason) => reason,
            other => panic!("expected a skipped preflight, got {other:?}"),
        }
    }

    /// Reason string of a blocked preflight; panics on any other kind.
    fn blocked_reason(spec: &ToolSpec) -> &str {
        match &spec.preflight {
            Preflight::Blocked(reason) => reason,
            other => panic!("expected a blocked preflight, got {other:?}"),
        }
    }

    #[test]
    fn missing_installed_marks_skipped() {
        let dir = TempDir::new("not-installed").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("ghost", &exe);
        def["installed"] = serde_json::json!("update-agents-missing-binary-9d4e1f");
        write_file(dir.path(), "ghost.json", &def.to_string());
        let specs = load(Some(dir.path())).expect("loading succeeds; the tool is skipped");
        assert_eq!(specs.len(), 1);
        let reason = skipped_reason(&specs[0]);
        assert!(
            reason.contains("update-agents-missing-binary-9d4e1f"),
            "reason: {reason}"
        );
    }

    #[test]
    fn missing_program_marks_skipped() {
        let dir = TempDir::new("no-program").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("h", &exe);
        def["update"] =
            serde_json::json!({"program": "update-agents-missing-cmd-7c2b90", "args": ["update"]});
        write_file(dir.path(), "h.json", &def.to_string());
        let specs = load(Some(dir.path())).expect("loading succeeds; the tool is skipped");
        let reason = skipped_reason(&specs[0]);
        assert!(
            reason.contains("update-agents-missing-cmd-7c2b90"),
            "reason: {reason}"
        );
    }

    #[test]
    fn git_clean_on_missing_path_blocks() {
        let dir = TempDir::new("git-clean").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let missing = dir.path().join("no-such-repo");
        let mut def = descriptor_json("g", &exe);
        def["checks"] =
            serde_json::json!([{"kind": "git_clean", "path": missing.to_str().expect("utf8")}]);
        write_file(dir.path(), "g.json", &def.to_string());
        let specs = load(Some(dir.path())).expect("load");
        let reason = blocked_reason(&specs[0]);
        assert!(reason.contains("git_clean"), "reason: {reason}");
    }

    #[test]
    #[cfg(unix)]
    fn process_absent_without_match_is_safe() {
        let _process_table = lock_process_table();
        let dir = TempDir::new("proc").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("p", &exe);
        def["checks"] = serde_json::json!([
            {"kind": "process_absent", "cmdline_contains": ["update-agents-catalog-probe-3f81c9"]}
        ]);
        write_file(dir.path(), "p.json", &def.to_string());
        let specs = load(Some(dir.path())).expect("load");
        assert!(
            matches!(specs[0].preflight, Preflight::Ready),
            "no matching process must not block"
        );
    }

    /// A command line longer than `CMDLINE_CAP` cannot be inspected in full,
    /// so a pattern that appears only past the cap must still block. Before
    /// #46 the retained prefix was matched and the check reported ready.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn process_absent_fails_closed_when_cmdline_exceeds_the_cap() {
        let _process_table = lock_process_table();
        const EARLY: &str = "update-agents-catalog-early-6c1f0a";
        const LATE: &str = "update-agents-catalog-late-6c1f0a";

        /// Reaps the probe on drop so a failed assertion cannot leak a
        /// spinning shell child.
        struct ProbeChild(std::process::Child);
        impl Drop for ProbeChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let padding = "p".repeat(CMDLINE_CAP + 4096);
        let child = ProbeChild(
            Command::new("/bin/sh")
                .args(["-c", "while :; do sleep 1; done", EARLY, &padding, LATE])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn probe child"),
        );
        let pid = child.0.id();

        // Both markers must be visible in /proc/<pid>/cmdline before matching,
        // so the assertions cannot race the fork/exec pair.
        let cmdline = PathBuf::from(format!("/proc/{pid}/cmdline"));
        let published = |bytes: &[u8]| {
            [EARLY.as_bytes(), LATE.as_bytes()]
                .iter()
                .all(|marker| bytes.windows(marker.len()).any(|window| window == *marker))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read(&cmdline).is_ok_and(|bytes| published(&bytes)) {
            assert!(
                Instant::now() < deadline,
                "probe child never published argv"
            );
            thread::sleep(Duration::from_millis(10));
        }

        let early = check_process_absent(&[EARLY.to_string()]).expect("early pattern blocks");
        assert!(
            early.contains(&format!("live process {pid}")),
            "reason: {early}"
        );

        let late = check_process_absent(&[LATE.to_string()])
            .expect("a pattern past the cap must fail closed");
        assert!(
            late.contains("truncated") && late.contains(&format!("own process {pid}")),
            "reason: {late}"
        );
    }

    /// A missing executable is a skip, not a block: safety checks are not
    /// evaluated for a tool that could not run anyway, so a failing check
    /// must not turn the skip into a blocked status.
    #[test]
    fn missing_executable_is_skipped_even_with_failing_check() {
        let dir = TempDir::new("skip-beats-check").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let missing = dir.path().join("no-such-repo");
        let mut def = descriptor_json("ghost", &exe);
        def["installed"] = serde_json::json!("update-agents-missing-binary-5a7c22");
        def["checks"] =
            serde_json::json!([{"kind": "git_clean", "path": missing.to_str().expect("utf8")}]);
        write_file(dir.path(), "ghost.json", &def.to_string());
        let specs = load(Some(dir.path())).expect("load");
        let reason = skipped_reason(&specs[0]);
        assert!(
            reason.contains("update-agents-missing-binary-5a7c22"),
            "reason: {reason}"
        );
    }

    #[test]
    fn wrong_schema_version_fails_closed() {
        let dir = TempDir::new("schema").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("s", &exe);
        def["schema_version"] = serde_json::json!(2);
        write_file(dir.path(), "s.json", &def.to_string());
        assert!(load(Some(dir.path())).is_err());
    }

    #[test]
    fn empty_failure_literal_fails_closed() {
        let dir = TempDir::new("empty-literal").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let mut def = descriptor_json("e", &exe);
        def["failure_contains"] = serde_json::json!([""]);
        write_file(dir.path(), "e.json", &def.to_string());
        assert!(
            load(Some(dir.path())).is_err(),
            "an empty literal would match any output"
        );
    }

    #[test]
    fn failure_contains_marker_length_boundary() {
        let dir = TempDir::new("marker-length").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");

        // Exactly at the engine's MAX_MARKER_BYTES cap the marker stays
        // live, so the descriptor must load.
        let mut def = descriptor_json("edge", &exe);
        def["failure_contains"] = serde_json::json!(["x".repeat(4096)]);
        write_file(dir.path(), "edge.json", &def.to_string());
        let specs = load(Some(dir.path())).expect("4096-byte marker loads");
        assert_eq!(specs[0].failure_contains, vec!["x".repeat(4096)]);

        // One byte over: the engine would fail verification at runtime, so
        // loading must already reject the descriptor.
        let mut def = descriptor_json("over", &exe);
        def["failure_contains"] = serde_json::json!(["x".repeat(4097)]);
        write_file(dir.path(), "over.json", &def.to_string());
        let err = load(Some(dir.path())).expect_err("4097-byte marker must fail to load");
        assert!(
            err.to_string().contains("4096"),
            "reason should cite the limit: {err}"
        );
    }

    #[test]
    fn missing_explicit_directory_fails() {
        let dir = TempDir::new("missing-dir").expect("temp dir");
        let absent = dir.path().join("agents.d");
        assert!(load(Some(absent.as_path())).is_err());
    }

    #[test]
    fn user_descriptors_merge_and_duplicates_fail_closed() {
        let builtin = TempDir::new("builtin").expect("temp dir");
        let user = TempDir::new("user").expect("temp dir");
        let exe = fake_exe(builtin.path(), "bin");
        write_file(
            builtin.path(),
            "a.json",
            &descriptor_json("alpha", &exe).to_string(),
        );
        write_file(
            user.path(),
            "b.json",
            &descriptor_json("beta", &exe).to_string(),
        );
        let specs = load_from(Some(builtin.path()), Some(user.path())).expect("merged load");
        let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "beta"]);

        write_file(
            user.path(),
            "a2.json",
            &descriptor_json("alpha", &exe).to_string(),
        );
        assert!(
            load_from(Some(builtin.path()), Some(user.path())).is_err(),
            "a user id colliding with a builtin id must fail closed"
        );
    }

    #[test]
    fn missing_user_directory_is_allowed() {
        let builtin = TempDir::new("builtin-only").expect("temp dir");
        let exe = fake_exe(builtin.path(), "bin");
        write_file(
            builtin.path(),
            "a.json",
            &descriptor_json("alpha", &exe).to_string(),
        );
        let absent = builtin.path().join("no-such-user-dir");
        let specs = load_from(Some(builtin.path()), Some(absent.as_path()))
            .expect("missing user dir is allowed");
        assert_eq!(specs.len(), 1);
    }

    /// `ps` right-aligns its numeric columns, so the padding between them is
    /// a run of spaces. A split that treats every space as a separator reads
    /// an empty uid and skips the line, which made every check pass (#2).
    #[test]
    fn ps_line_parsing_tolerates_padded_columns() {
        // The exact shape reported in #2.
        assert_eq!(
            parse_ps_line("    133          0 launchd"),
            Some((133, 0, Some("launchd")))
        );
        // Inner whitespace of the command line is preserved verbatim.
        assert_eq!(
            parse_ps_line("  1234   501 /bin/sh -c 'echo  two  spaces'"),
            Some((1234, 501, Some("/bin/sh -c 'echo  two  spaces'")))
        );
        // Not process lines.
        assert_eq!(parse_ps_line(""), None);
        assert_eq!(parse_ps_line("   "), None);
        assert_eq!(parse_ps_line("PID UID COMMAND"), None);
        assert_eq!(parse_ps_line("  12 abc /bin/ls"), None);
        // A process line that carries no command text.
        assert_eq!(parse_ps_line("  12   501"), Some((12, 501, None)));
        assert_eq!(parse_ps_line("  12   501   "), Some((12, 501, None)));
    }

    #[test]
    fn ps_table_scan_matches_own_process_only() {
        let patterns = vec!["opencodex".to_string(), "start".to_string()];
        let table =
            "    1      0 launchd\n  222      0 sudo opencodex start\n  333    501 /bin/zsh\n";
        // Another user's matching process is not ours.
        assert_eq!(scan_ps_table(table.as_bytes(), false, 501, &patterns), None);
        let reason = scan_ps_table(table.as_bytes(), false, 0, &patterns)
            .expect("a matching own process blocks");
        assert!(
            reason.contains("live process 222 matches [opencodex, start]"),
            "reason: {reason}"
        );
    }

    #[test]
    fn ps_table_scan_fails_closed_on_truncation_or_missing_command() {
        let patterns = vec!["never-matches".to_string()];
        let table = b"    1      0 launchd\n";
        // A truncated table cannot prove absence, even with no match in the
        // retained prefix.
        let reason = scan_ps_table(table, true, 501, &patterns).expect("a truncated table blocks");
        assert!(
            reason.contains("process table truncated"),
            "reason: {reason}"
        );
        // An own process without command text cannot be inspected.
        let reason = scan_ps_table(b"  444   501\n", false, 501, &patterns)
            .expect("an own process without a command line blocks");
        assert!(
            reason.contains("cannot read command line of own process 444"),
            "reason: {reason}"
        );
        // Another user's blank line is not ours to inspect.
        assert_eq!(scan_ps_table(b"  444     0\n", false, 501, &patterns), None);
    }

    #[test]
    fn bounded_read_reports_truncation() {
        let deadline = || Instant::now() + Duration::from_secs(5);
        let captured = join_captured(
            bounded_read(Some(io::Cursor::new(vec![b'x'; 100])), 40),
            deadline(),
            "stream",
        )
        .expect("read succeeds");
        assert!(captured.truncated, "bytes past the cap were discarded");
        assert_eq!(captured.bytes.len(), 40);

        // Exactly at the cap is complete, not truncated.
        let captured = join_captured(
            bounded_read(Some(io::Cursor::new(vec![b'x'; 100])), 100),
            deadline(),
            "stream",
        )
        .expect("read succeeds");
        assert!(!captured.truncated);
        assert_eq!(captured.bytes.len(), 100);

        // Output far larger than the read chunk is drained without
        // ballooning the buffer, and the writer is never blocked.
        let captured = join_captured(
            bounded_read(Some(io::Cursor::new(vec![b'y'; 200_000])), 1000),
            deadline(),
            "stream",
        )
        .expect("read succeeds");
        assert!(captured.truncated);
        assert_eq!(captured.bytes.len(), 1000);

        // A missing pipe reads as empty output.
        let captured = join_captured(bounded_read(None::<io::Empty>, 16), deadline(), "stream")
            .expect("no stream is not an error");
        assert!(!captured.truncated);
        assert!(captured.bytes.is_empty());
    }

    /// A descriptor whose only check looks for `token` in a command line.
    #[cfg(unix)]
    fn write_process_absent_spec(dir: &Path, exe: &str, token: &str) {
        let mut def = descriptor_json("live", exe);
        def["checks"] =
            serde_json::json!([{"kind": "process_absent", "cmdline_contains": [token]}]);
        write_file(dir, "live.json", &def.to_string());
    }

    /// Spawns `/bin/sh -c "sleep 20; sleep 20 # <token>"`, so the token sits
    /// in the shell's own argv. Two commands keep the shell alive as the
    /// parent; a single one would be exec'd away and the token with it.
    #[cfg(unix)]
    fn spawn_live_probe(token: &str) -> std::process::Child {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 20; sleep 20 # {token}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn probe")
    }

    #[test]
    #[cfg(unix)]
    fn process_absent_blocks_on_live_matching_process() {
        let _process_table = lock_process_table();
        let dir = TempDir::new("proc-live").expect("temp dir");
        let exe = fake_exe(dir.path(), "bin");
        let token = format!(
            "update-agents-catalog-live-probe-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        write_process_absent_spec(dir.path(), &exe, &token);

        // Before the probe exists nothing matches, so the tool is ready.
        let specs = load(Some(dir.path())).expect("load");
        assert!(
            matches!(specs[0].preflight, Preflight::Ready),
            "no matching process must not block: {:?}",
            specs[0].preflight
        );

        let mut child = spawn_live_probe(&token);
        // `spawn` returns once the shell has exec'd, so its argv is already
        // in the process table; retry only against scheduler jitter.
        let mut reason = None;
        for _ in 0..20 {
            let specs = load(Some(dir.path())).expect("load");
            if let Preflight::Blocked(found) = &specs[0].preflight {
                reason = Some(found.clone());
                break;
            }
            assert!(
                child.try_wait().expect("probe alive").is_none(),
                "probe exited before the catalogue saw it"
            );
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        let reason = reason.expect("a live matching process must block");
        assert!(
            reason.contains("live process") && reason.contains(&token),
            "reason must name the live process: {reason}"
        );
    }

    /// Execute permission is judged for the current user, the way
    /// `access(X_OK)` and a later `spawn` judge it, not by "some exec bit
    /// is set" (#14). The owner of a `0o010` file cannot run it.
    #[test]
    #[cfg(unix)]
    fn exec_bit_of_another_permission_class_is_not_executable() {
        let dir = TempDir::new("exec-class").expect("temp dir");
        let path = dir.path().join("tool");
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write test exe");

        // Only "others" may execute: not the owner.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o010)).expect("chmod 0o010");
        assert!(
            !is_executable_file(&path),
            "an exec bit outside the caller's permission class must not count"
        );
        assert!(
            matches!(
                resolve_program(path.to_str().expect("utf8 temp path")),
                Ok(None)
            ),
            "such a file must be reported as not found"
        );

        // The owner's own exec bit counts.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o100)).expect("chmod 0o100");
        assert!(is_executable_file(&path));

        // A directory is searchable, which `access(X_OK)` reports as true,
        // but it is not a program.
        assert!(!is_executable_file(dir.path()));
    }

    /// `join_captured` gives up on a reader that is still blocked at the
    /// deadline instead of hanging, and reports it as a failure (#14).
    #[test]
    #[cfg(unix)]
    fn join_captured_abandons_a_reader_past_its_deadline() {
        // A socket pair with the peer kept open never reaches EOF.
        let (reader, peer) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        let started = Instant::now();
        let result = join_captured(
            bounded_read(Some(reader), 64),
            started + Duration::from_millis(150),
            "held pipe",
        );
        match result {
            Err(reason) => assert!(
                reason.contains("held pipe reader timed out"),
                "reason: {reason}"
            ),
            Ok(_) => panic!("a held pipe must hit the deadline, got a result"),
        }
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(5),
            "join must stop at the deadline, waited {waited:?}"
        );
        // Release the abandoned reader so its thread exits with the test.
        drop(peer);
    }

    /// A reader that finishes in time still delivers its bytes through the
    /// channel.
    #[test]
    fn join_captured_delivers_finished_readers() {
        let captured = join_captured(
            bounded_read(Some(io::Cursor::new(b"payload".to_vec())), 64),
            Instant::now() + Duration::from_secs(5),
            "stream",
        )
        .expect("a finished reader delivers");
        assert_eq!(captured.bytes, b"payload");
        assert!(!captured.truncated);
    }

    /// The real shape of #14: `git` (here `/bin/sh`) exits, but a grandchild
    /// it spawned inherited the piped stdout and stays alive. The child is
    /// reaped, the pipe never reaches EOF, and the reader join must still
    /// return at its deadline instead of hanging the loader forever.
    #[test]
    #[cfg(unix)]
    fn reader_join_survives_a_grandchild_holding_the_pipe() {
        let dir = TempDir::new("held-pipe").expect("temp dir");
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!("sleep 30 &\necho $! > '{}'\n", pid_file.display());
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            // The grandchild inherits stdout and outlives the shell.
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn shell");
        let stdout = bounded_read(child.stdout.take(), GIT_STDOUT_CAP);
        let stderr = bounded_read(child.stderr.take(), GIT_STDERR_CAP);

        let started = Instant::now();
        let status = child.wait().expect("shell exits at once");
        assert!(status.success(), "shell status: {status}");
        let grandchild: i32 = fs::read_to_string(&pid_file)
            .expect("grandchild pid file")
            .trim()
            .parse()
            .expect("grandchild pid");
        let deadline = started + Duration::from_millis(300);
        let reason = match join_bytes(stdout, deadline, "git status output") {
            Err(reason) => reason,
            Ok(bytes) => panic!(
                "a held pipe must hit the deadline, got {} bytes",
                bytes.len()
            ),
        };
        assert_eq!(reason, "git status output reader timed out");
        // The second reader is past the same deadline already.
        let reason =
            join_bytes(stderr, deadline, "git status errors").expect_err("stderr is held open too");
        assert_eq!(reason, "git status errors reader timed out");
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(5),
            "both joins must stop at the deadline, waited {waited:?}"
        );

        // Release the abandoned readers by ending exactly this grandchild,
        // so their threads exit with the test.
        unsafe { libc::kill(grandchild, libc::SIGKILL) };
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn pathext_finds_cmd_and_bat_shims() {
        let dir = env::temp_dir().join(format!("update-agents-pathext-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("npm.cmd"), "@echo off\r\n").unwrap();
        fs::write(dir.join("bun.bat"), "@echo off\r\n").unwrap();
        fs::write(dir.join("tool.exe"), b"").unwrap();

        assert_eq!(
            windows_find_in_dir(&dir, "npm")
                .unwrap()
                .file_name()
                .unwrap(),
            "npm.cmd"
        );
        assert_eq!(
            windows_find_in_dir(&dir, "bun")
                .unwrap()
                .file_name()
                .unwrap(),
            "bun.bat"
        );
        assert_eq!(
            windows_find_in_dir(&dir, "tool")
                .unwrap()
                .file_name()
                .unwrap(),
            "tool.exe"
        );
        assert_eq!(
            windows_find_in_dir(&dir, "npm")
                .unwrap()
                .extension()
                .unwrap(),
            "cmd"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
