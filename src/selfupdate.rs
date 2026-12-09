//! Version notice and self-update from GitHub release assets.
//!
//! The release workflow attaches raw `update-agents-<target>` binaries plus a
//! `sha256sums.txt`. `self-update` downloads the asset matching the running
//! OS/arch, verifies its SHA-256, and atomically renames it over the current
//! executable (the running inode stays mapped, so the swap is safe on Unix).
//!
//! Startup checks are best-effort and cached once per day: no curl, no
//! network, or an unwritable state directory never blocks or fails a run.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const LATEST_URL: &str = "https://api.github.com/repos/yhzion/update-agents/releases/latest";
const CHECK_FILE: &str = "update-check.json";
const CHECK_TTL_SECS: u64 = 24 * 60 * 60;
const CURL_TIMEOUT_SECS: &str = "8";
const DOWNLOAD_TIMEOUT_SECS: &str = "120";
/// Cap for trusting a downloaded binary's `--version` before killing it.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// Parsed `major.minor.patch` release version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Version {
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("package version is valid")
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text
            .strip_prefix('v')
            .or_else(|| text.strip_prefix('V'))
            .unwrap_or(text);
        // Drop any pre-release or build metadata suffix (`-rc.1`, `+meta`).
        let core = text.split(['-', '+']).next().unwrap_or(text);
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Outcome of the startup check: whether this process performed a self-update
/// and must therefore not start any update work.
pub enum Startup {
    Continue,
    Updated,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    checked_at: u64,
    latest: String,
    /// Tag the user has seen and settled: updated to it, or explicitly
    /// declined it. A notice merely printed, or an update attempt that
    /// failed, leaves this untouched so the version is raised again.
    acknowledged_version: String,
}

/// Startup notice, then an interactive y/N self-update when requested. The
/// check itself is cached for a day. A version is acknowledged only by a
/// successful update or an explicit decline; a failed attempt keeps raising
/// the same tag until one of those happens or a newer release appears.
pub fn startup_check(interactive: bool) -> Startup {
    let Ok(state) = crate::state_dir() else {
        return Startup::Continue;
    };
    let current = Version::current();
    let mut cache = load_cache(&state);
    let now = now_secs();

    let tag = if !cache.latest.is_empty() && now.saturating_sub(cache.checked_at) < CHECK_TTL_SECS {
        cache.latest.clone()
    } else {
        match latest_tag() {
            Ok(tag) => {
                cache.checked_at = now;
                cache.latest = tag.clone();
                tag
            }
            // Best-effort: offline or curl-less machines stay silent.
            Err(_) => return Startup::Continue,
        }
    };

    let newer = Version::parse(&tag).is_some_and(|latest| latest > current);
    if !newer || cache.acknowledged_version == tag {
        save_cache(&state, &cache);
        return Startup::Continue;
    }
    // `checked_at`/`latest` were refreshed above; persist that alone here so
    // an early return below still leaves a correct cache. `acknowledged_version`
    // is written only after the outcome is known (see the branches below).
    save_cache(&state, &cache);

    if !interactive {
        let _ = writeln!(
            io::stdout(),
            "update-agents: {tag} is available (you have {current}); update with `update-agents self-update`."
        );
        return Startup::Continue;
    }

    let _ = write!(
        io::stdout(),
        "update-agents: {tag} is available (you have {current}). Update now? [y/N] "
    );
    let _ = io::stdout().flush();
    let mut answer = String::new();
    let _ = io::stdin().read_line(&mut answer);
    let yes = matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    if !yes {
        let _ = writeln!(
            io::stdout(),
            "update-agents: keeping {current}; update later with `update-agents self-update`."
        );
        // Explicit decline: this tag is settled until a newer one appears.
        cache.acknowledged_version = tag.clone();
        save_cache(&state, &cache);
        return Startup::Continue;
    }
    match run_self_update() {
        Ok(()) => {
            // Acknowledged only now that the replacement actually succeeded.
            cache.acknowledged_version = tag.clone();
            save_cache(&state, &cache);
            let _ = writeln!(
                io::stdout(),
                "update-agents: updated to {tag}; the next run uses the new version."
            );
            Startup::Updated
        }
        // A failed attempt acknowledges nothing: the next run raises the
        // same tag again.
        Err(e) => {
            let _ = writeln!(io::stderr(), "update-agents: self-update failed: {e}");
            Startup::Continue
        }
    }
}

/// `update-agents self-update`: fetch the latest release and replace this
/// executable. Always fresh, never cached.
pub fn run_self_update() -> Result<(), String> {
    let release = fetch_latest()?;
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or("release metadata has no tag_name")?
        .to_string();
    let latest =
        Version::parse(&tag).ok_or_else(|| format!("release tag '{tag}' is not a version"))?;
    let current = Version::current();
    if latest <= current {
        let _ = writeln!(
            io::stdout(),
            "update-agents: already up to date (v{current})"
        );
        return Ok(());
    }
    install_asset(&release, &tag, &latest)
}

fn install_asset(release: &Value, tag: &str, latest: &Version) -> Result<(), String> {
    let target = target_triple().ok_or_else(|| {
        format!(
            "no prebuilt binary for {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let executable_suffix = if cfg!(windows) { ".exe" } else { "" };
    let asset = format!("update-agents-{target}{executable_suffix}");
    let url = asset_url(release, &asset)
        .ok_or_else(|| format!("release {tag} has no asset named {asset}"))?;
    let sums_url = asset_url(release, "sha256sums.txt")
        .ok_or_else(|| format!("release {tag} has no sha256sums.txt"))?;
    let sums = curl_text(&sums_url)?;
    let expected = checksum_for(&sums, &asset)
        .ok_or_else(|| format!("sha256sums.txt has no entry for {asset}"))?;

    let exe =
        std::env::current_exe().map_err(|e| format!("cannot locate current executable: {e}"))?;
    let exe = resolve_install_path(&exe)?;
    let dir = install_directory(&exe)?;
    let tmp = create_staging_file(dir)?;

    if let Err(e) = curl_file(&url, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let result = (|| -> Result<(), String> {
        let actual = sha256_file(&tmp)?;
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!(
                "checksum mismatch for {asset} (expected {}, got {actual})",
                expected.trim()
            ));
        }
        crate::platform::set_executable_permissions(&tmp)
            .map_err(|e| format!("cannot mark {} executable: {e}", tmp.display()))?;
        replace_executable(&exe, &tmp)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    } else {
        let _ = writeln!(
            io::stdout(),
            "update-agents: installed v{latest} at {}",
            exe.display()
        );
    }
    result
}

/// Swap `staged` over `exe`, guarded by a backup and by running the new
/// binary before trusting it.
///
/// The staged binary must pass `--version` first, so an asset that cannot
/// run on this machine (a newer glibc floor, a wrong wrapper) never replaces
/// a working install. The current executable is copied to `<exe>.bak`
/// before the rename; if the new binary fails its own `--version` check the
/// backup is restored, which keeps `self-update` — the only in-band recovery
/// path — alive. On success the backup is removed. `staged` is consumed.
#[cfg(unix)]
fn replace_executable(exe: &Path, staged: &Path) -> Result<(), String> {
    verify_binary(staged).map_err(|e| format!("refusing to install staged binary: {e}"))?;

    let backup = backup_path(exe);
    fs::copy(exe, &backup).map_err(|e| format!("cannot back up {}: {e}", exe.display()))?;

    if let Err(e) = fs::rename(staged, exe) {
        let _ = fs::remove_file(&backup);
        return Err(format!("cannot replace {}: {e}", exe.display()));
    }

    if let Err(e) = verify_binary(exe) {
        return match fs::rename(&backup, exe) {
            Ok(()) => Err(format!(
                "new binary failed to run ({e}); restored the previous binary"
            )),
            Err(restore) => Err(format!(
                "new binary failed to run ({e}) and the automatic restore failed too \
                 ({restore}); copy {} back over {}",
                backup.display(),
                exe.display()
            )),
        };
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

/// Windows cannot replace a loaded `.exe` in place. Move the running binary
/// aside, move the verified staged binary into its name, verify, and restore
/// the original by rename if verification fails.
#[cfg(windows)]
fn replace_executable(exe: &Path, staged: &Path) -> Result<(), String> {
    verify_binary(staged).map_err(|e| format!("refusing to install staged binary: {e}"))?;

    let backup = backup_path(exe);
    let _ = fs::remove_file(&backup);
    fs::rename(exe, &backup).map_err(|e| format!("cannot back up {}: {e}", exe.display()))?;

    if let Err(e) = fs::rename(staged, exe) {
        let _ = fs::rename(&backup, exe);
        return Err(format!("cannot replace {}: {e}", exe.display()));
    }

    if let Err(e) = verify_binary(exe) {
        let _ = fs::remove_file(exe);
        return match fs::rename(&backup, exe) {
            Ok(()) => Err(format!(
                "new binary failed to run ({e}); restored the previous binary"
            )),
            Err(restore) => Err(format!(
                "new binary failed to run ({e}) and the automatic restore failed too \
                 ({restore}); copy {} back over {}",
                backup.display(),
                exe.display()
            )),
        };
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

/// Run `<path> --version` and require a clean exit within a bounded time.
///
/// A downloaded binary can hang: a broken wrapper may wait on a terminal that
/// never appears, and a stuck loader never returns. `self-update` must not
/// wedge on that, so the child gets at most five seconds; stdin, stdout and
/// stderr are all null so unbounded output cannot fill a pipe either.
///
/// A just-written file can briefly answer `ETXTBSY` when another thread
/// forks in the window where its write descriptor is still shared into the
/// child; the file is closed by every exec but the snapshot lags. Retrying
/// only that errno is enough — the descriptor is gone within milliseconds.
fn verify_binary(path: &Path) -> Result<(), String> {
    verify_binary_with_timeout(path, VERIFY_TIMEOUT)
}

/// `verify_binary` with an explicit deadline, so tests need not wait 5 s.
fn verify_binary_with_timeout(path: &Path, timeout: Duration) -> Result<(), String> {
    let mut child =
        spawn_version(path).map_err(|e| format!("cannot execute {}: {e}", path.display()))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!("{} --version failed with {status}", path.display()));
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} --version did not exit within {} ms",
                    path.display(),
                    timeout.as_millis()
                ));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot wait for {}: {e}", path.display()));
            }
        }
    }
}

#[cfg(unix)]
fn spawn_version(path: &Path) -> std::io::Result<std::process::Child> {
    const ATTEMPTS: u32 = 20;
    let mut attempt = 0;
    loop {
        match Command::new(path)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempt < ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

#[cfg(windows)]
fn spawn_version(path: &Path) -> std::io::Result<std::process::Child> {
    Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// `<exe>.bak` sits beside the executable so restoring is a same-directory
/// rename, which cannot fail across file systems.
fn backup_path(exe: &Path) -> PathBuf {
    let mut path = exe.as_os_str().to_os_string();
    path.push(".bak");
    PathBuf::from(path)
}

/// Create the exclusive, private file the download is written into.
///
/// `create_new` never follows or reuses anything already at the path, so a
/// pre-planted symlink in a group-writable install directory (or leftover
/// debris from an earlier crash) makes the update fail instead of
/// redirecting the write or chmod. The random suffix also keeps old debris
/// from blocking every later attempt. The file stays at 0o600 until its
/// checksum matches.
fn create_staging_file(dir: &Path) -> Result<PathBuf, String> {
    for attempt in 0..8 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let executable_suffix = if cfg!(windows) { ".exe" } else { "" };
        let path = dir.join(format!(
            ".update-agents.{}.{nanos}.{attempt}.tmp{executable_suffix}",
            std::process::id()
        ));
        match crate::platform::private_open_create(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "cannot create staging file {}: {e}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "cannot create a unique staging file in {}",
        dir.display()
    ))
}

/// The file this executable really is, with every symlink component
/// resolved. A failure aborts the replacement: renaming onto the unresolved
/// path could replace the symlink (or write through it) instead of the
/// installed binary.
fn resolve_install_path(exe: &Path) -> Result<PathBuf, String> {
    fs::canonicalize(exe).map_err(|e| format!("cannot resolve {}: {e}", exe.display()))
}

/// Directory that holds the installed binary; the staged download and the
/// `.bak` backup live beside it so the final rename stays atomic.
fn install_directory(exe: &Path) -> Result<&Path, String> {
    exe.parent()
        .ok_or_else(|| format!("cannot determine install directory of {}", exe.display()))
}

fn target_triple() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        _ => return None,
    })
}

fn fetch_latest() -> Result<Value, String> {
    let body = curl_text(LATEST_URL)?;
    serde_json::from_str(&body).map_err(|e| format!("cannot parse release metadata: {e}"))
}

fn latest_tag() -> Result<String, String> {
    fetch_latest()?
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "release metadata has no tag_name".to_string())
}

fn asset_url(release: &Value, name: &str) -> Option<String> {
    release
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|a| a.get("browser_download_url").and_then(Value::as_str))
        .map(str::to_string)
}

fn checksum_for<'a>(sums: &'a str, asset: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let hash = fields.next()?;
        let name = fields.next()?.trim_start_matches('*');
        (name == asset).then_some(hash)
    })
}

fn curl_text(url: &str) -> Result<String, String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            CURL_TIMEOUT_SECS,
            "-H",
            "Accept: application/vnd.github+json",
            url,
        ])
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("curl failed for {url} (status {})", out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| "curl output is not UTF-8".to_string())
}

fn curl_file(url: &str, path: &Path) -> Result<(), String> {
    let status = Command::new("curl")
        .args(["-fsSL", "--max-time", DOWNLOAD_TIMEOUT_SECS, "-o"])
        .arg(path)
        .arg(url)
        .status()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !status.success() {
        return Err(format!("download failed for {url} (status {status})"));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn cache_path(state: &Path) -> PathBuf {
    state.join(CHECK_FILE)
}

fn load_cache(state: &Path) -> Cache {
    fs::read_to_string(cache_path(state))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_cache(state: &Path, cache: &Cache) {
    let Ok(text) = serde_json::to_string(cache) else {
        return;
    };
    let _ = fs::create_dir_all(state);
    let _ = fs::write(cache_path(state), text);
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders_release_tags() {
        assert_eq!(
            Version::parse("v0.1.2"),
            Some(Version {
                major: 0,
                minor: 1,
                patch: 2
            })
        );
        assert_eq!(
            Version::parse("1.2"),
            Some(Version {
                major: 1,
                minor: 2,
                patch: 0
            })
        );
        assert_eq!(
            Version::parse("v2.0.0-rc.1+meta"),
            Some(Version {
                major: 2,
                minor: 0,
                patch: 0
            })
        );
        assert!(Version::parse("not-a-version").is_none());
        assert!(Version::parse("v0.1.10").unwrap() > Version::parse("v0.1.9").unwrap());
        assert!(Version::parse("v0.10.0").unwrap() > Version::parse("v0.2.0").unwrap());
    }

    #[test]
    fn finds_checksum_with_and_without_star() {
        let sums = "abc123  update-agents-x86_64-unknown-linux-gnu\n\
                    def456 *update-agents-aarch64-apple-darwin\n";
        assert_eq!(
            checksum_for(sums, "update-agents-x86_64-unknown-linux-gnu"),
            Some("abc123")
        );
        assert_eq!(
            checksum_for(sums, "update-agents-aarch64-apple-darwin"),
            Some("def456")
        );
        assert_eq!(checksum_for(sums, "missing"), None);
    }

    /// Unique scratch directory for tests that touch the file system.
    #[cfg(unix)]
    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "update-agents-selfupdate-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    #[cfg(unix)]
    fn install_path_resolves_symlinks_and_rejects_missing_files() {
        let dir = scratch("resolve");
        let real = dir.join("update-agents");
        fs::write(&real, "#!/bin/sh\nexit 0\n").expect("write real binary");
        let link = dir.join("update-agents-link");
        std::os::unix::fs::symlink(&real, &link).expect("create symlink");

        // Replacing through the link path would touch the link, not the
        // binary, so the resolved target is what the updater must use.
        assert_eq!(
            resolve_install_path(&link).expect("resolve link"),
            fs::canonicalize(&real).expect("canonical real")
        );
        // A path that cannot be resolved aborts instead of falling back to
        // the unresolved (possibly symlinked) path.
        assert!(resolve_install_path(&dir.join("missing")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn staging_file_is_exclusive_private_and_fresh() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch("staging");
        let first = create_staging_file(&dir).expect("create staging file");
        let meta = fs::metadata(&first).expect("stat staging file");
        assert!(meta.is_file(), "staging path must be a regular file");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(first.parent(), Some(dir.as_path()));

        // Each call gets a fresh file: debris from an earlier run must not
        // block the update, and an existing path is never reused.
        let second = create_staging_file(&dir).expect("second staging file");
        assert_ne!(first, second);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Write an executable shell stub; `body` runs when invoked.
    #[cfg(unix)]
    fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod stub");
        path
    }

    #[test]
    #[cfg(unix)]
    fn verify_binary_requires_a_clean_version_exit() {
        let dir = scratch("verify");
        assert!(verify_binary(&stub(&dir, "good", "exit 0")).is_ok());
        let err = verify_binary(&stub(&dir, "bad", "exit 3")).expect_err("nonzero must fail");
        assert!(err.contains("--version failed"), "{err}");
        assert!(verify_binary(&dir.join("missing")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    #[cfg(unix)]
    fn verify_binary_gives_up_when_the_binary_hangs() {
        let dir = scratch("verify-timeout");
        let slow = stub(&dir, "slow", "sleep 20");
        let started = Instant::now();
        let err = verify_binary_with_timeout(&slow, Duration::from_millis(500))
            .expect_err("a hanging --version must fail");
        assert!(err.contains("did not exit within"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timed out only after {:?}",
            started.elapsed()
        );
        assert!(verify_binary(&stub(&dir, "fast", "exit 0")).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn verify_binary_retries_while_a_writer_is_still_attached() {
        let dir = scratch("busy");
        let path = stub(&dir, "busy", "exit 0");
        let held = fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("hold a writer");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(held);
        });
        assert!(verify_binary(&path).is_ok());
        release.join().expect("release writer");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn replace_executable_keeps_the_old_binary_when_the_staged_one_is_broken() {
        let dir = scratch("replace-reject");
        let exe = stub(&dir, "update-agents", "exit 0");
        let before = fs::read(&exe).expect("read exe");
        let staged = stub(&dir, "staged", "exit 4");

        let err = replace_executable(&exe, &staged).expect_err("broken staged binary must fail");
        assert!(err.contains("refusing"), "{err}");
        assert_eq!(fs::read(&exe).expect("read exe"), before);
        assert!(!backup_path(&exe).exists(), "no backup after a refusal");
        assert!(staged.exists(), "rejected staged file is not consumed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn replace_executable_installs_a_verified_binary_and_drops_the_backup() {
        let dir = scratch("replace-ok");
        let exe = stub(&dir, "update-agents", "exit 0");
        let staged = stub(&dir, "staged", "echo v2");

        replace_executable(&exe, &staged).expect("verified swap");
        let installed = fs::read_to_string(&exe).expect("read exe");
        assert!(installed.contains("echo v2"), "{installed}");
        assert!(!backup_path(&exe).exists(), "backup removed on success");
        assert!(!staged.exists(), "staged file was renamed into place");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn replace_executable_restores_the_backup_when_the_new_binary_fails() {
        let dir = scratch("replace-restore");
        let exe = stub(&dir, "update-agents", "exit 0");
        let before = fs::read(&exe).expect("read exe");
        // Passes `--version` once (the pre-swap check) and fails afterwards
        // (the post-swap check), which is the case the backup exists for.
        let flag = dir.join("ran");
        let staged = stub(
            &dir,
            "staged",
            &format!(
                "[ -f {flag} ] && exit 6\ntouch {flag}",
                flag = flag.display()
            ),
        );

        let err = replace_executable(&exe, &staged).expect_err("post-swap failure must error");
        assert!(err.contains("restored the previous binary"), "{err}");
        assert_eq!(fs::read(&exe).expect("read exe"), before);
        assert!(
            !backup_path(&exe).exists(),
            "backup consumed by the restore"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn replace_executable_renames_running_binary_and_restores_on_failure() {
        let dir = std::env::temp_dir().join(format!(
            "update-agents-windows-replace-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("update-agents.exe");
        let staged = dir.join("staged.exe");
        let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("debug")
            .join("update-agents.exe");
        let source = if built.is_file() {
            built
        } else {
            std::env::current_exe().unwrap()
        };
        fs::copy(&source, &exe).unwrap();
        fs::copy(&source, &staged).unwrap();

        replace_executable(&exe, &staged).expect("replace verified exe");
        verify_binary(&exe).expect("installed exe runs");
        assert!(!backup_path(&exe).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
