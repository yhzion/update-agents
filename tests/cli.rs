#![cfg(unix)]

//! End-to-end checks for the CLI contract: child PATH, closed stdout,
//! background exit codes, quiet success, and `--if-idle`.
//!
//! Each test owns a private HOME/XDG_STATE_HOME and a private `--agents-dir`;
//! none of them read the operator's real catalogue or state.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static SEQ: AtomicU32 = AtomicU32::new(0);

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "update-agents-cli-{tag}-{}-{nanos}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("create sandbox");
        fs::create_dir_all(root.join("home")).expect("create sandbox home");
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn agents(&self) -> PathBuf {
        self.root.join("agents")
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn descriptor(&self, id: &str, installed: &str, update: &str) {
        fs::create_dir_all(self.agents()).expect("create agents dir");
        let body = format!(
            r#"{{"schema_version":1,"id":"{id}","label":"{id}","installed":"{installed}","update":{update},"version_line":0,"resource":"{id}","failure_contains":[],"checks":[]}}"#
        );
        fs::write(self.agents().join(format!("{id}.json")), body).expect("write descriptor");
    }

    fn binary(&self, args: &[&str], path: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_update-agents"));
        cmd.args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", path)
            .env("XDG_STATE_HOME", self.state());
        cmd
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn helper_exe(sandbox: &Sandbox) {
    let bin = sandbox.home().join(".local/bin");
    fs::create_dir_all(&bin).expect("create helper bin");
    let helper = bin.join("helper");
    fs::write(&helper, "#!/bin/sh\necho helper 1.0\n").expect("write helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod helper");
}

fn run(mut cmd: Command) -> Output {
    cmd.output().expect("run update-agents")
}

#[test]
fn child_path_includes_preflight_search_dirs() {
    let sandbox = Sandbox::new("path");
    helper_exe(&sandbox);
    sandbox.descriptor(
        "helper",
        "helper",
        r#"{"program":"env","args":["HELPER_TEST=1","helper","--version"]}"#,
    );

    let output = run(sandbox.binary(
        &[
            "--plain",
            "--quiet",
            "--online",
            "--agents-dir",
            sandbox.agents().to_str().unwrap(),
            "helper",
        ],
        "/usr/bin:/bin",
    ));
    assert!(
        output.status.success(),
        "helper update failed: status={:?} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "--quiet success must not print: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );

    let report = find_report(&sandbox.state()).expect("run report exists");
    assert!(
        report.contains(r#""status": "succeeded""#),
        "the helper update must run under the child PATH: {report}"
    );
}

#[test]
fn closed_stdout_does_not_panic() {
    let sandbox = Sandbox::new("sigpipe");
    sandbox.descriptor("safe", "/bin/true", r#"{"program":"/bin/true"}"#);

    let mut child = sandbox
        .binary(
            &[
                "--list",
                "--online",
                "--agents-dir",
                sandbox.agents().to_str().unwrap(),
            ],
            "/usr/bin:/bin",
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn --list");
    // Close the read end before the catalogue output is written.
    drop(child.stdout.take());
    let output = child.wait_with_output().expect("wait --list");
    assert!(
        output.status.success(),
        "a closed consumer must not panic: {:?} {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn background_usage_error_keeps_exit_code_two() {
    let sandbox = Sandbox::new("bgexit");
    sandbox.descriptor("safe", "/bin/true", r#"{"program":"/bin/true"}"#);

    let output = run(sandbox.binary(
        &[
            "--bg",
            "--online",
            "--agents-dir",
            sandbox.agents().to_str().unwrap(),
            "bogus",
        ],
        "/usr/bin:/bin",
    ));
    assert_eq!(
        output.status.code(),
        Some(2),
        "background usage errors must keep the documented exit code; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let rejected = run(sandbox.binary(&["--bg", "--online", "--if-idle"], "/usr/bin:/bin"));
    assert_eq!(
        rejected.status.code(),
        Some(2),
        "--if-idle must be rejected with --bg"
    );
}

#[test]
fn if_idle_exits_zero_when_the_lock_is_held() {
    let sandbox = Sandbox::new("ifidle");
    sandbox.descriptor("safe", "/bin/true", r#"{"program":"/bin/true"}"#);

    let state_dir = sandbox.state().join("update-agents");
    fs::create_dir_all(&state_dir).expect("create state dir");
    let lock_path = state_dir.join("update-agents.lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .expect("open lock");
    let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "test must hold the lock");

    let output = run(sandbox.binary(
        &[
            "--plain",
            "--quiet",
            "--if-idle",
            "--online",
            "--agents-dir",
            sandbox.agents().to_str().unwrap(),
        ],
        "/usr/bin:/bin",
    ));
    assert!(
        output.status.success(),
        "--if-idle must skip a held lock: status={:?} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "--quiet --if-idle skip must not print: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !state_dir.join("runs").exists(),
        "a skipped run must not create a run directory"
    );
}

#[test]
fn report_write_failure_exits_one_without_hanging() {
    let sandbox = Sandbox::new("reportfail");
    sandbox.descriptor(
        "slow",
        "/bin/sh",
        r#"{"program":"/bin/sh","args":["-c","sleep 1"]}"#,
    );
    let mut child = sandbox
        .binary(
            &[
                "--plain",
                "--online",
                "--quiet",
                "--agents-dir",
                sandbox.agents().to_str().unwrap(),
                "slow",
            ],
            "/usr/bin:/bin",
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn run");

    let runs = sandbox.state().join("update-agents/runs");
    let deadline = Instant::now() + Duration::from_secs(5);
    let run_dir = loop {
        if let Some(dir) = first_run_dir(&runs) {
            break dir;
        }
        assert!(Instant::now() < deadline, "run directory was never created");
        std::thread::sleep(Duration::from_millis(20));
    };
    fs::create_dir(run_dir.join("report.json")).expect("pre-plant report directory");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => {
                let output = child.wait_with_output().expect("collect output");
                assert_eq!(
                    status.code(),
                    Some(1),
                    "a failed report must exit 1; stderr={}",
                    String::from_utf8_lossy(&output.stderr)
                );
                break;
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("report failure hung instead of exiting");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn first_run_dir(runs: &Path) -> Option<PathBuf> {
    fs::read_dir(runs)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
}

fn find_report(state_home: &Path) -> Option<String> {
    let runs = state_home.join("update-agents/runs");
    for entry in fs::read_dir(runs).ok()?.flatten() {
        let report = entry.path().join("report.json");
        if report.is_file() {
            return fs::read_to_string(report).ok();
        }
    }
    None
}
