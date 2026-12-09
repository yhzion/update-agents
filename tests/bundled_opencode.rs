use serde_json::Value;
use std::fs;
use std::path::PathBuf;

#[test]
fn opencode_native_v2_uses_builtin_upgrade_without_bun_lockin() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let descriptor_path = root.join("agents.d").join("opencode.json");
    let raw = fs::read_to_string(&descriptor_path).expect("read OpenCode descriptor");
    let descriptor: Value = serde_json::from_str(&raw).expect("parse OpenCode descriptor");

    assert_eq!(descriptor["schema_version"], 1);
    assert_eq!(descriptor["id"], "opencode");
    assert_eq!(descriptor["label"], "OpenCode");
    assert_eq!(descriptor["installed"], "opencode");
    assert_eq!(descriptor["update"]["program"], "opencode");
    assert_eq!(descriptor["update"]["args"], serde_json::json!(["upgrade"]));
    assert_eq!(descriptor["version"]["program"], "opencode");
    assert_eq!(
        descriptor["version"]["args"],
        serde_json::json!(["--version"])
    );
    assert_eq!(descriptor["version_line"], 0);
    assert_eq!(descriptor["resource"], "npm-global");
    assert!(!raw.contains("bun-global"));
    assert!(!raw.contains("--method"));
}

#[test]
fn opencode_native_v2_documents_each_platform_boundary() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let readme_raw = fs::read_to_string(root.join("README.md")).expect("read README");
    let readme = readme_raw.split_whitespace().collect::<Vec<_>>().join(" ");

    assert!(readme.contains("### OpenCode Native v2 platforms"));
    assert!(
        readme.contains("OpenCode Native v2 itself ships native Linux, macOS, and Windows builds.")
    );
    assert!(readme.contains("Bun is not required."));
    assert!(readme.contains("The descriptor's `npm-global` resource names a concurrency group; it does not choose an installation method."));
    assert!(
        readme.contains(
            "If automatic method detection fails, run `opencode upgrade --method <method>`"
        )
    );
    assert!(
        readme.contains("not the separate upstream `opencode-native` terminal-client preview.")
    );
    assert!(readme.contains("| Linux |"));
    assert!(readme.contains("| macOS |"));
    assert!(readme.contains("| Windows |"));
    assert!(readme.contains("WSL has full support; Git Bash gets only binary/catalogue; native Windows is not an `update-agents` target"));
    assert!(readme.contains(
        "without Git for Windows or an `OPENCODE_GIT_BASH_PATH` override, `opencode upgrade` exits 1 with `Git Bash is required to update OpenCode`"
    ));
    assert!(readme.contains(
        "when Git Bash or `OPENCODE_GIT_BASH_PATH` is available, but it is not driven by `update-agents`"
    ));
}
