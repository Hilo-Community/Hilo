//! The user's Rust toolchain, shared read-only, builds and tests a crate inside the real macOS
//! sandbox an agent runs in: read-only worktree, private writable home, no network. Skipped
//! where there is no cargo.
#![cfg(target_os = "macos")]

use std::{fs, path::PathBuf, sync::Arc};

use agent_registry::toolchains::{host_toolchains, CARGO_TARGET_DIR};
use sandbox_runner::{
    MemoryAuditSink, OsNativeSandbox, SandboxRunner, SandboxSpec, SeatbeltEngine,
};

#[test]
fn an_agent_runs_cargo_test_with_the_shared_toolchain_and_writes_only_its_private_home() {
    let toolchains = host_toolchains();
    if !toolchains.has_rust() {
        eprintln!("SKIPPED: no cargo in this user's CARGO_HOME");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let (worktree, private) = (dir.join("worktree"), dir.join("agent-home"));
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::create_dir_all(&private).unwrap();
    fs::write(
        worktree.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        worktree.join("src/lib.rs"),
        "#[test]\nfn sandboxed_test_runs() { assert_eq!(1 + 1, 2); }\n",
    )
    .unwrap();

    // A checked-in lockfile, as in a real worktree: cargo cannot write one there.
    let generated = std::process::Command::new(toolchains.path_dirs[0].join("cargo"))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&worktree)
        .status()
        .unwrap();
    assert!(generated.success());
    let mut spec = SandboxSpec::new(&worktree, "/bin/sh");
    spec.worktree_read_only = true;
    spec.writable_paths = vec![private.clone()];
    spec.read_only_paths = toolchains.read_only_paths.clone();
    spec.limits.wall_timeout = std::time::Duration::from_secs(300);
    let mut path: Vec<PathBuf> = toolchains.path_dirs.clone();
    path.extend(["/usr/bin", "/bin"].map(PathBuf::from));
    spec.env = toolchains.environment.clone();
    spec.env
        .insert("PATH".into(), std::env::join_paths(path).unwrap());
    spec.env
        .insert("HOME".into(), private.clone().into_os_string());
    spec.env.insert(
        CARGO_TARGET_DIR.into(),
        private.join("target").into_os_string(),
    );
    let cargo_home =
        PathBuf::from(&toolchains.environment[&std::ffi::OsString::from("CARGO_HOME")]);
    spec.args = vec![
        "-c".into(),
        // Then: the toolchain and the worktree stay unwritable.
        r#"cargo test 2>&1 || exit 10
touch "$1/bin/hilo-probe" 2>/dev/null && exit 12
touch hilo-probe 2>/dev/null && exit 13
exit 0"#
            .into(),
        "sh".into(),
        cargo_home.clone().into_os_string(),
    ];

    let engine = SeatbeltEngine::for_current_user().unwrap();
    let runner = OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default()))
        .expect("the Seatbelt self-test must pass");
    let output = runner.run(&spec).unwrap();
    let _ = fs::remove_file(cargo_home.join("bin/hilo-probe"));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.termination.success(),
        "{:?}\n{text}{}",
        output.termination,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("test sandboxed_test_runs ... ok"), "{text}");
    assert!(private.join("target/debug").is_dir());
    assert!(!worktree.join("target").exists());
    assert!(!worktree.join("hilo-probe").exists());
}
