#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn sandbox(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "update-agents-windows-cli-{tag}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::create_dir_all(dir.join("home")).unwrap();
    fs::create_dir_all(dir.join("agents")).unwrap();
    fs::create_dir_all(dir.join("state")).unwrap();
    dir
}

fn write_stub(root: &Path) {
    let shim = root.join("bin").join("stub-agent.cmd");
    fs::write(
        &shim,
        "@echo off\r\n\
         if \"%1\"==\"--version\" (\r\n\
           echo stub-agent v1.0.0\r\n\
           exit /b 0\r\n\
         )\r\n\
         if \"%1\"==\"update\" (\r\n\
           echo stub-agent updated\r\n\
           exit /b 0\r\n\
         )\r\n\
         exit /b 0\r\n",
    )
    .unwrap();
}

fn write_descriptor(root: &Path, shim: &Path) {
    let program = shim.to_string_lossy().replace('\\', "\\\\");
    let body = format!(
        r#"{{"schema_version":1,"id":"stub-agent","label":"Stub Agent","installed":"{program}","update":{{"program":"{program}","args":["update"]}},"version":{{"program":"{program}","args":["--version"]}},"version_line":0,"resource":"stub-agent","failure_contains":[],"checks":[]}}"#
    );
    fs::write(root.join("agents").join("stub-agent.json"), body).unwrap();
}

fn command(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_update-agents"));
    // Hermetic environment on purpose: no SystemRoot, no ComSpec, no user
    // PATH. Batch dispatch must still work because the engine guarantees
    // SystemRoot for cmd.exe children itself (issue #65: a cleared
    // environment made cmd.exe exit 1 with no output at all).
    cmd.args(args)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env(
            "PATH",
            format!("{};C:\\Windows\\System32", root.join("bin").display()),
        )
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD");
    cmd
}

#[test]
fn native_windows_cli_runs_pathext_shim_end_to_end() {
    let root = sandbox("run");
    write_stub(&root);
    let shim = root.join("bin").join("stub-agent.cmd");
    write_descriptor(&root, &shim);

    let out = command(
        &root,
        &[
            "--plain",
            "--online",
            "--agents-dir",
            root.join("agents").to_str().unwrap(),
            "stub-agent",
        ],
    )
    .output()
    .expect("run update-agents");
    assert!(
        out.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("stub-agent: ok"), "{stdout}");

    let list = command(
        &root,
        &[
            "--list",
            "--agents-dir",
            root.join("agents").to_str().unwrap(),
        ],
    )
    .output()
    .expect("run --list");
    assert!(list.status.success());
    let listed = String::from_utf8_lossy(&list.stdout);
    assert!(listed.contains("stub-agent.cmd"), "{listed}");

    let _ = fs::remove_dir_all(root);
}
