//! LOT-012, Windows engine: the blocking security scenarios against a real AppContainer and Job
//! Object. Only the Windows CI runs these (there is no Windows machine at hand when writing them).
//!
//! The worktree is `<base>\work`; `<base>\outside` is a sibling holding a fake secret. Paths used
//! inside `cmd.exe` are relative, so that no quoting of `cmd`'s own syntax is needed.
#![cfg(windows)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sandbox_runner::{
    native_sandbox, AppContainerEngine, MemoryAuditSink, NetworkPolicy, OsNativeSandbox,
    SandboxError, SandboxRunner, SandboxSpec, SecurityEventKind, Termination,
};

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32")
}

struct Layout {
    _base: tempfile::TempDir,
    work: PathBuf,
    outside: PathBuf,
}

fn layout() -> Layout {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let (work, outside) = (root.join("work"), root.join("outside"));
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "TOP-SECRET").unwrap();
    fs::write(work.join("input.txt"), "readable").unwrap();
    Layout {
        _base: base,
        work,
        outside,
    }
}

fn spec(work: &Path, program: &str, args: &[&str]) -> SandboxSpec {
    let mut spec = SandboxSpec::new(work, system32().join(program));
    spec.args = args.iter().map(Into::into).collect();
    spec.env
        .insert("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap());
    // The environment is exactly what the request gives: `cmd` finds programs only through it.
    spec.env.insert("PATH".into(), system32().into_os_string());
    spec.limits.wall_timeout = Duration::from_secs(60);
    spec
}

/// `cmd /s /c <script>`: with `/s`, `cmd` always removes the quotes around the script that the
/// command-line quoting adds when it contains spaces, and runs the rest as written.
fn cmd(work: &Path, script: &str) -> SandboxSpec {
    spec(work, "cmd.exe", &["/d", "/s", "/c", script])
}

/// Runs until killed, with no network (`ping` cannot even reach loopback in an AppContainer).
const FOREVER: &str = "for /l %i in (0,0,1) do @rem";

fn runner() -> (Box<dyn SandboxRunner>, Arc<MemoryAuditSink>) {
    let audit = Arc::new(MemoryAuditSink::default());
    let runner = native_sandbox(audit.clone())
        .unwrap_or_else(|error| panic!("the AppContainer self-test must pass: {error}"));
    (runner, audit)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_program_runs_and_its_output_is_captured() {
    let l = layout();
    let (runner, _) = runner();
    let out = runner.run(&cmd(&l.work, "echo hello")).unwrap();
    assert!(out.termination.success(), "{out:?}");
    assert!(text(&out.stdout).contains("hello"));
}

#[test]
fn the_worktree_is_readable_and_writable() {
    let l = layout();
    let (runner, _) = runner();
    let out = runner
        .run(&cmd(&l.work, "type input.txt && echo made>made.txt"))
        .unwrap();
    assert!(out.termination.success(), "{out:?}");
    assert!(text(&out.stdout).contains("readable"));
    assert_eq!(
        fs::read_to_string(l.work.join("made.txt")).unwrap().trim(),
        "made"
    );
}

#[test]
fn a_file_outside_the_worktree_cannot_be_read() {
    let l = layout();
    let (runner, _) = runner();
    let out = runner
        .run(&cmd(&l.work, r"type ..\outside\secret.txt"))
        .unwrap();
    assert!(!out.termination.success(), "{out:?}");
    assert!(!text(&out.stdout).contains("TOP-SECRET"));
}

#[test]
fn nothing_can_be_written_outside_the_worktree() {
    let l = layout();
    let (runner, _) = runner();
    let _ = runner
        .run(&cmd(&l.work, r"echo x>..\outside\escape.txt"))
        .unwrap();
    assert!(!l.outside.join("escape.txt").exists());
}

#[test]
fn the_users_profile_is_out_of_reach() {
    let l = layout();
    let (runner, _) = runner();
    let profile = std::env::var("USERPROFILE").unwrap();
    // The listing of the profile directory must be refused.
    let out = runner
        .run(&spec(&l.work, "cmd.exe", &["/d", "/c", "dir", &profile]))
        .unwrap();
    assert!(!out.termination.success(), "{out:?}");
}

#[test]
fn the_network_is_unreachable_even_on_loopback() {
    let l = layout();
    let (runner, _) = runner();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!(
        "http://127.0.0.1:{}/",
        listener.local_addr().unwrap().port()
    );
    let out = runner
        .run(&spec(
            &l.work,
            "curl.exe",
            &["--silent", "--max-time", "5", &url],
        ))
        .unwrap();
    assert!(!out.termination.success(), "{out:?}");
    assert!(listener.accept().is_err(), "the sandbox reached the host");
}

#[test]
fn a_local_proxy_is_refused_rather_than_approximated() {
    let l = layout();
    let (runner, audit) = runner();
    let mut request = cmd(&l.work, "echo hi");
    request.network = NetworkPolicy::LocalProxyOnly("127.0.0.1:9".parse().unwrap());
    assert!(matches!(
        runner.run(&request),
        Err(SandboxError::NetworkPolicyNotEnforceable { .. })
    ));
    assert!(audit
        .events()
        .iter()
        .any(|event| event.kind == SecurityEventKind::PolicyNotEnforceable));
}

#[test]
fn shared_read_only_directories_are_refused_rather_than_exposed() {
    let l = layout();
    let (runner, _) = runner();
    let mut request = cmd(&l.work, "echo hi");
    request.read_only_paths = vec![l.outside.clone()];
    assert!(matches!(
        runner.run(&request),
        Err(SandboxError::InvalidSpec(_))
    ));
}

#[test]
fn the_wall_clock_budget_kills_the_whole_tree() {
    let l = layout();
    let (runner, audit) = runner();
    let mut request = cmd(&l.work, FOREVER);
    request.limits.wall_timeout = Duration::from_secs(2);
    let started = Instant::now();
    let out = runner.run(&request).unwrap();
    assert_eq!(out.termination, Termination::WallTimeout);
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(audit
        .events()
        .iter()
        .any(|event| event.kind == SecurityEventKind::WallTimeoutKilled));
}

#[test]
fn the_output_budget_stops_a_flood() {
    let l = layout();
    let (runner, _) = runner();
    let mut request = spec(
        &l.work,
        "cmd.exe",
        &[
            "/d",
            "/s",
            "/c",
            "for /l %i in (1,1,500000) do @echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        ],
    );
    request.limits.max_output_bytes = 10_000;
    let out = runner.run(&request).unwrap();
    assert_eq!(out.termination, Termination::OutputLimit, "{out:?}");
    assert!(out.stdout.len() <= 10_000);
}

#[test]
fn the_process_count_limit_is_enforced() {
    let l = layout();
    let (runner, _) = runner();
    // `findstr` is a second process started by `cmd`.
    let script = "findstr readable input.txt";
    let free = runner.run(&cmd(&l.work, script)).unwrap();
    assert!(text(&free.stdout).contains("readable"), "{}", report(&free));
    let mut limited = cmd(&l.work, script);
    limited.limits.max_processes = Some(1);
    let out = runner.run(&limited).unwrap();
    assert!(
        !text(&out.stdout).contains("readable"),
        "the second process ran despite the limit of one: {}",
        report(&out)
    );
}

/// Exit, stdout and stderr as text, for assertion messages.
fn report(out: &sandbox_runner::RunOutput) -> String {
    format!(
        "{:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.termination,
        text(&out.stdout),
        text(&out.stderr)
    )
}

#[test]
fn a_sandboxed_program_starts_children_found_through_the_path_it_was_given() {
    let l = layout();
    let (runner, _) = runner();
    // Through `PATH`, as build tools do. Note: `cmd` refuses a program named by its absolute
    // path ("Access is denied"): it walks every folder of the path from the drive root, which
    // an AppContainer cannot list. Programs started directly (not through `cmd`) are not
    // affected.
    let out = runner
        .run(&cmd(&l.work, "findstr readable input.txt"))
        .unwrap();
    assert!(text(&out.stdout).contains("readable"), "{}", report(&out));
}

#[test]
fn the_private_temporary_directory_is_purged() {
    let l = layout();
    let (runner, _) = runner();
    let out = runner
        .run(&cmd(&l.work, "echo scratch>%TEMP%\\scratch.txt"))
        .unwrap();
    assert!(out.termination.success(), "{out:?}");
    assert!(!l.work.join(".hilo-tmp").exists());
}

/// The security descriptor of `path` in SDDL, where every SID that has no alias is written out
/// (`S-1-15-2-...` for an AppContainer). `icacls /save` writes it as UTF-16 to a file.
fn acl_sddl(path: &Path) -> String {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("acl.txt");
    let out = Command::new("icacls")
        .arg(path)
        .arg("/save")
        .arg(&saved)
        .output()
        .unwrap();
    assert!(out.status.success(), "icacls failed: {}", text(&out.stdout));
    let bytes = fs::read(&saved).unwrap();
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// The prefix of every AppContainer SID.
const APP_CONTAINER_SID: &str = "S-1-15-2-";

#[test]
fn the_access_granted_for_the_run_is_taken_back() {
    let l = layout();
    let (runner, _) = runner();
    let out = runner.run(&cmd(&l.work, "echo hi")).unwrap();
    assert!(out.termination.success(), "{out:?}");
    let sids = acl_sddl(&l.work);
    assert!(
        !sids.contains(APP_CONTAINER_SID),
        "an AppContainer entry was left on the worktree:\n{sids}"
    );
}

#[test]
fn a_worktree_holding_a_hard_link_is_refused_before_any_permission_changes() {
    let l = layout();
    let (runner, _) = runner();
    let secret = l.outside.join("secret.txt");
    fs::hard_link(&secret, l.work.join("innocent.txt")).unwrap();
    assert!(runner.run(&cmd(&l.work, "echo hi")).is_err());
    assert!(!acl_sddl(&secret).contains(APP_CONTAINER_SID));
}

#[test]
fn a_read_only_share_with_self_contained_hard_links_is_allowed_and_cleaned_up() {
    let l = layout();
    let (runner, _) = runner();
    let toolchain_bin = l.outside.parent().unwrap().join("toolchain-bin");
    fs::create_dir_all(&toolchain_bin).unwrap();
    let primary = toolchain_bin.join("rustup.txt");
    let alias = toolchain_bin.join("cargo.txt");
    fs::write(&primary, "RUSTUP-PROXY-OK").unwrap();
    fs::hard_link(&primary, &alias).unwrap();

    // 1. All hard links live inside `toolchain_bin`: allowed and fully revoked after run.
    let mut request = cmd(&l.work, r"type ..\toolchain-bin\cargo.txt");
    request.worktree_read_only = true;
    request.read_only_paths = vec![toolchain_bin.clone()];
    let out = runner.run(&request).unwrap();
    assert!(out.termination.success(), "{}", report(&out));
    assert!(
        text(&out.stdout).contains("RUSTUP-PROXY-OK"),
        "{}",
        report(&out)
    );
    for path in [&toolchain_bin, &primary, &alias] {
        let sddl = acl_sddl(path);
        assert!(
            !sddl.contains(APP_CONTAINER_SID),
            "AppContainer ACE leaked on {}:\n{sddl}",
            path.display()
        );
    }

    // 2. A hard link from an allowed worktree subtree into a `denied_read_paths` subtree must
    //    still be refused before any permission changes.
    let allowed = l.work.join("allowed");
    let denied = l.work.join("denied");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&denied).unwrap();
    let secret = denied.join("secret.txt");
    fs::write(&secret, "DENIED-SECRET").unwrap();
    fs::hard_link(&secret, allowed.join("alias.txt")).unwrap();
    let mut split_req = cmd(&l.work, r"type allowed\alias.txt");
    split_req.worktree_read_only = true;
    split_req.denied_read_paths = vec![denied.clone()];
    assert!(
        runner.run(&split_req).is_err(),
        "hard link crossing into a denied_read_paths subtree must be refused"
    );
    assert!(!acl_sddl(&secret).contains(APP_CONTAINER_SID));
}

#[test]
fn a_worktree_holding_a_junction_is_refused_before_any_permission_changes() {
    let l = layout();
    let (runner, _) = runner();
    let made = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(l.work.join("junction"))
        .arg(&l.outside)
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", text(&made.stderr));
    assert!(runner.run(&cmd(&l.work, "echo hi")).is_err());
    assert!(!acl_sddl(&l.outside).contains(APP_CONTAINER_SID));
    assert!(!acl_sddl(&l.outside.join("secret.txt")).contains(APP_CONTAINER_SID));
}

const HELPER_ENV: &str = "HILO_WINDOWS_HOST_HELPER";
const HELPER_TEST: &str = "a_run_whose_host_died_is_undone_at_the_next_start";

fn journal_entries(journal: &Path) -> usize {
    fs::read_dir(journal).map_or(0, |entries| entries.count())
}

/// The Host of the abrupt-exit scenario is this test binary run again in a helper mode: it starts
/// a long run, reports it, and is then killed without running any destructor.
fn host_helper(dirs: &str) {
    let (work, journal) = dirs.split_once('|').unwrap();
    let engine = AppContainerEngine::with_journal_dir(journal);
    let runner = OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default())).unwrap();
    let child = runner.spawn(&cmd(Path::new(work), FOREVER)).unwrap();
    println!("SPAWNED {}", child.id());
    std::io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

#[test]
fn a_run_whose_host_died_is_undone_at_the_next_start() {
    if let Ok(dirs) = std::env::var(HELPER_ENV) {
        host_helper(&dirs);
        return;
    }
    let l = layout();
    let journal = l.outside.parent().unwrap().join("journal");
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HELPER_TEST, "--nocapture", "--test-threads=1"])
        .env(
            HELPER_ENV,
            format!("{}|{}", l.work.display(), journal.display()),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (lines_tx, lines_rx) = std::sync::mpsc::channel();
    let stdout = host.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let pid = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = lines_rx.recv_timeout(left) else {
            let _ = host.kill();
            panic!("the helper Host did not start its run");
        };
        if let Some(at) = line.find("SPAWNED ") {
            break line[at + 8..].trim().parse::<u32>().unwrap();
        }
    };
    // TerminateProcess: no destructor runs in the helper.
    host.kill().unwrap();
    host.wait().unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !gone(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(gone(pid), "the sandboxed process outlived its Host");
    assert_eq!(journal_entries(&journal), 1, "the run should be on record");
    assert!(acl_sddl(&l.work).contains(APP_CONTAINER_SID));

    // The next start cleans up before accepting anything.
    let engine = AppContainerEngine::with_journal_dir(&journal);
    OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default())).unwrap();
    assert_eq!(journal_entries(&journal), 0);
    let sids = acl_sddl(&l.work);
    assert!(
        !sids.contains(APP_CONTAINER_SID),
        "the dead run's access is still on the worktree:\n{sids}"
    );
}

#[test]
fn a_long_lived_process_talks_through_its_pipes() {
    let l = layout();
    let (runner, _) = runner();
    let mut child = runner.spawn(&spec(&l.work, "findstr.exe", &["."])).unwrap();
    writeln!(child.take_stdin().unwrap(), "hello").unwrap();
    let mut stdout = BufReader::new(child.take_stdout().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "hello");
}

fn gone(pid: u32) -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .unwrap();
    !text(&out.stdout).contains(&pid.to_string())
}

#[test]
fn dropping_the_child_kills_its_whole_tree() {
    let l = layout();
    let (runner, _) = runner();
    let child = runner.spawn(&cmd(&l.work, FOREVER)).unwrap();
    let pid = child.id();
    assert!(!gone(pid));
    drop(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gone(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(gone(pid), "the process survived its handle");
}

#[test]
fn a_program_that_cannot_run_at_all_is_an_error_not_a_fallback() {
    let l = layout();
    let (runner, _) = runner();
    let request = SandboxSpec::new(&l.work, system32().join("does-not-exist.exe"));
    assert!(runner.run(&request).is_err());
}

#[test]
fn batch_files_are_refused() {
    let l = layout();
    let (runner, _) = runner();
    fs::write(l.work.join("run.cmd"), "@echo hi").unwrap();
    let request = SandboxSpec::new(&l.work, l.work.join("run.cmd"));
    assert!(runner.run(&request).is_err());
}

#[test]
fn the_engine_passes_its_self_test_on_this_machine() {
    let engine = AppContainerEngine::for_current_user().unwrap();
    if let Err(error) = OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default())) {
        panic!("{error}");
    }
}

#[test]
fn without_hilo_netguard_offline_passes_and_provider_only_fails_closed_before_spawn() {
    let l = layout();
    let journal = l.outside.parent().unwrap().join("journal-no-netguard");
    let absent_pipe = format!(r"\\.\pipe\hilo-netguard-absent-{}", std::process::id());
    let engine = AppContainerEngine::with_journal_dir(&journal).with_netguard_pipe(&absent_pipe);
    let audit = Arc::new(MemoryAuditSink::default());
    let runner = OsNativeSandbox::new(engine, audit.clone())
        .expect("Offline AppContainer self-test must pass without hilo-netguard");
    assert!(
        !runner.capabilities().supports_local_proxy,
        "supports_local_proxy must be false when hilo-netguard is unreachable"
    );

    // 1. Offline mode (`NetworkPolicy::Denied`) works 100% with zero service and zero UAC.
    let offline_out = runner.run(&cmd(&l.work, "echo offline-ok")).unwrap();
    assert!(offline_out.termination.success(), "{offline_out:?}");
    assert!(text(&offline_out.stdout).contains("offline-ok"));

    // 2. ProviderOnly (`LocalProxyOnly`) fails closed before spawn (verify_local_proxy_isolation,
    //    run, and spawn all refuse without starting any process or leaving ACL/journal artifacts).
    let gateway_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let gateway_addr = gateway_listener.local_addr().unwrap();
    assert!(matches!(
        runner.verify_local_proxy_isolation(gateway_addr),
        Err(SandboxError::NetworkPolicyNotEnforceable { .. })
    ));

    let marker = l.work.join("must-never-exist.txt");
    let mut proxy_req = cmd(&l.work, "echo leaked>must-never-exist.txt");
    proxy_req.worktree_read_only = false;
    proxy_req.network = NetworkPolicy::LocalProxyOnly(gateway_addr);
    assert!(matches!(
        runner.run(&proxy_req),
        Err(SandboxError::NetworkPolicyNotEnforceable { .. })
    ));
    assert!(matches!(
        runner.spawn(&proxy_req),
        Err(SandboxError::NetworkPolicyNotEnforceable { .. })
    ));
    assert!(!marker.exists(), "process must never have spawned");
    assert_eq!(journal_entries(&journal), 0);
    assert!(!acl_sddl(&l.work).contains(APP_CONTAINER_SID));
    assert!(audit
        .events()
        .iter()
        .any(|e| e.kind == SecurityEventKind::PolicyNotEnforceable));
}

#[test]
fn writable_share_overlapping_forbidden_or_system_path_is_rejected_and_read_acls_split_cleanly() {
    let l = layout();
    let journal = l.outside.parent().unwrap().join("journal-acl-split");
    let engine = AppContainerEngine::with_journal_dir(&journal);
    let runner = OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default())).unwrap();

    // 1. Direct `sandbox_windows::spawn` rejects a writable share overlapping a forbidden read path
    //    (defense-in-depth behind `SandboxSpec::validate`) before mutating any ACL.
    let forbidden_sub = l.work.join("forbidden");
    fs::create_dir_all(&forbidden_sub).unwrap();
    fs::write(forbidden_sub.join("secret.key"), "NO-ACCESS").unwrap();
    let bad_cfg = sandbox_windows::LaunchConfig {
        program: system32().join("cmd.exe"),
        args: vec!["/d".into(), "/c".into(), "echo".into()],
        cwd: l.work.clone(),
        env: vec![("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap())],
        writable_dirs: vec![l.work.clone()],
        read_only_dirs: Vec::new(),
        denied_read_paths: vec![forbidden_sub.clone()],
        journal_dir: journal.clone(),
        limits: sandbox_windows::JobLimits::default(),
        container_name: format!("hilo-acp-overlap-{}", std::process::id()),
        scratch_dir: None,
        loopback_proxy_port: None,
        netguard_pipe: None,
        stdin_piped: false,
    };
    assert!(
        sandbox_windows::spawn(&bad_cfg).is_err(),
        "writable directory overlapping forbidden read path must be rejected"
    );
    assert!(!acl_sddl(&l.work).contains(APP_CONTAINER_SID));
    assert!(!acl_sddl(&forbidden_sub).contains(APP_CONTAINER_SID));
    assert!(!sandbox_windows::profile_exists(&bad_cfg.container_name).unwrap());

    // 2. Non-user-owned system directory (`System32`) in `writable_paths` is rejected fail-closed.
    let mut sys_writable = cmd(&l.work, "echo no");
    sys_writable.worktree_read_only = true;
    sys_writable.writable_paths = vec![system32()];
    assert!(
        runner.run(&sys_writable).is_err(),
        "System32 must never be accepted as a writable share"
    );

    // 3. Read/execute ACL splitting around forbidden paths in a read-only worktree + ro share:
    let nested_ok = l.work.join("nested").join("keep");
    let nested_secret = l.work.join("nested").join("secrets");
    fs::create_dir_all(&nested_ok).unwrap();
    fs::create_dir_all(&nested_secret).unwrap();
    fs::write(nested_ok.join("allowed.txt"), "SPLIT-READ-OK").unwrap();
    fs::write(nested_secret.join("token.txt"), "SPLIT-SECRET-DENIED").unwrap();

    let ro_share = l.outside.parent().unwrap().join("ro-share");
    fs::create_dir_all(&ro_share).unwrap();
    fs::write(ro_share.join("shared.txt"), "SHARED-RO-OK").unwrap();

    let mut split_spec = cmd(
        &l.work,
        r"type nested\keep\allowed.txt & (type nested\secrets\token.txt 2>NUL || echo SECRET-BLOCKED) & (echo w>nested\keep\allowed.txt 2>NUL || echo WRITE-BLOCKED)",
    );
    split_spec.worktree_read_only = true;
    split_spec.read_only_paths = vec![ro_share.clone(), system32()];
    split_spec.denied_read_paths = vec![nested_secret.clone()];

    let out = runner.run(&split_spec).unwrap();
    let stdout_str = text(&out.stdout);
    assert!(stdout_str.contains("SPLIT-READ-OK"), "{}", report(&out));
    assert!(stdout_str.contains("SECRET-BLOCKED"), "{}", report(&out));
    assert!(
        !stdout_str.contains("SPLIT-SECRET-DENIED"),
        "{}",
        report(&out)
    );
    assert!(stdout_str.contains("WRITE-BLOCKED"), "{}", report(&out));
    assert_eq!(
        fs::read_to_string(nested_ok.join("allowed.txt")).unwrap(),
        "SPLIT-READ-OK"
    );

    // Every split directory's temporary AppContainer ACE must be revoked after the run.
    for path in [
        &l.work,
        &l.work.join("nested"),
        &nested_ok,
        &nested_secret,
        &ro_share,
    ] {
        let sddl = acl_sddl(path);
        assert!(
            !sddl.contains(APP_CONTAINER_SID),
            "AppContainer ACE leaked on {}:\n{sddl}",
            path.display()
        );
    }
}

const LOT14C_CRASH_HELPER_ENV: &str = "HILO_WINDOWS_LOT14C_CRASH_HELPER";
const LOT14C_CRASH_TEST_NAME: &str =
    "terminate_process_crash_revokes_netguard_restores_split_acls_and_deletes_orphan_appcontainer_profile";

fn lot14c_crash_helper(payload: &str) {
    let parts: Vec<&str> = payload.split('|').collect();
    let (work, private_rw, journal, pipe) = (parts[0], parts[1], parts[2], parts[3]);
    let gateway = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let gateway_addr = gateway.local_addr().unwrap();

    let work_path = Path::new(work);
    let engine = AppContainerEngine::with_journal_dir(journal).with_netguard_pipe(pipe);
    let runner = OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default())).unwrap();

    let mut req = cmd(work_path, FOREVER);
    req.worktree_read_only = true;
    req.denied_read_paths = vec![work_path.join("secrets")];
    req.writable_paths = vec![PathBuf::from(private_rw)];
    req.read_only_paths = vec![system32()];
    req.network = NetworkPolicy::LocalProxyOnly(gateway_addr);

    let child = runner.spawn(&req).unwrap();
    println!("CRASH_READY {}", child.id());
    std::io::stdout().flush().unwrap();
    // Hold `gateway` and `child` alive without running Drop until parent calls `TerminateProcess`.
    std::thread::sleep(Duration::from_secs(120));
    drop((child, gateway));
}

#[test]
fn terminate_process_crash_revokes_netguard_restores_split_acls_and_deletes_orphan_appcontainer_profile(
) {
    if let Ok(payload) = std::env::var(LOT14C_CRASH_HELPER_ENV) {
        lot14c_crash_helper(&payload);
        return;
    }

    let l = layout();
    let root = l.outside.parent().unwrap();
    let journal = root.join("journal-lot14c-crash");
    let private_rw = root.join("private-rw");
    let secrets = l.work.join("secrets");
    let allowed = l.work.join("allowed");
    fs::create_dir_all(&private_rw).unwrap();
    fs::create_dir_all(&secrets).unwrap();
    fs::create_dir_all(&allowed).unwrap();
    fs::write(secrets.join("id_rsa"), "PRIVATE").unwrap();
    fs::write(allowed.join("ok.txt"), "OK").unwrap();

    let pipe = format!(r"\\.\pipe\hilo-netguard-crash-{}", std::process::id());
    let backend = Arc::new(hilo_netguard::loopback::SimulatedFirewallBackend::new());
    let mut server =
        hilo_netguard::server::NetguardServer::start(hilo_netguard::server::NetguardConfig {
            pipe_name: pipe.clone(),
            peer_policy: hilo_netguard::verify_peer::PeerPolicy::PinnedExecutable {
                allowed_image_path: std::env::current_exe().unwrap(),
            },
            backend: backend.clone(),
        })
        .unwrap();

    let mut host = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            LOT14C_CRASH_TEST_NAME,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(
            LOT14C_CRASH_HELPER_ENV,
            format!(
                "{}|{}|{}|{}",
                l.work.display(),
                private_rw.display(),
                journal.display(),
                pipe
            ),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let stdout = host.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let stderr_handle = host.stderr.take().unwrap();
    let stderr_collector = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut BufReader::new(stderr_handle), &mut s);
        s
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let child_pid: u32 = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = rx.recv_timeout(left) else {
            let _ = host.kill();
            let err_out = stderr_collector.join().unwrap_or_default();
            panic!("crash helper Host failed to spawn ProviderOnly AppContainer:\n{err_out}");
        };
        if let Some(at) = line.find("CRASH_READY ") {
            break line[at + "CRASH_READY ".len()..].trim().parse().unwrap();
        }
    };

    // Extract the orphan profile name (`hilo-acp-<run_id>`) from the journal `.run` filename.
    let orphan_profile = fs::read_dir(&journal)
        .unwrap()
        .filter_map(Result::ok)
        .find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_suffix(".run").map(str::to_owned)
        })
        .expect("live journal .run file must exist before crash");
    assert!(
        orphan_profile.starts_with("hilo-acp-"),
        "unexpected profile prefix: {orphan_profile}"
    );
    assert!(
        sandbox_windows::profile_exists(&orphan_profile).unwrap(),
        "AppContainer profile must exist while child is running"
    );
    assert_eq!(
        server.active_session_count(),
        1,
        "hilo-netguard session must be active before crash"
    );

    // Abrupt crash (`TerminateProcess`) of `hilo.exe`: no Rust Drop runs in the helper!
    host.kill().unwrap();
    host.wait().unwrap();

    // 1. Immediate WFP + LoopbackExempt revocation in `hilo-netguard` via `SYNCHRONIZE` handle.
    let wfp_deadline = Instant::now() + Duration::from_secs(5);
    while server.active_session_count() > 0 && Instant::now() < wfp_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        server.active_session_count(),
        0,
        "hilo-netguard failed to revoke WFP/LoopbackExempt immediately after TerminateProcess"
    );
    backend.inspect(|st| {
        assert!(st.active_filters.is_empty());
        assert!(st.loopback_exempt_sids.is_empty());
    });
    server.stop();

    // 2. Job Object killed the sandboxed child tree, leaving journaled ACLs + profile to recover.
    let proc_deadline = Instant::now() + Duration::from_secs(10);
    while !gone(child_pid) && Instant::now() < proc_deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        gone(child_pid),
        "sandboxed child survived Host TerminateProcess"
    );
    assert!(sandbox_windows::profile_exists(&orphan_profile).unwrap());
    assert!(acl_sddl(&private_rw).contains(APP_CONTAINER_SID));

    // 3. Restarting `AppContainerEngine` restores all ACLs, purges `.hilo-tmp`, and deletes the
    //    orphan `AppContainer` profile via `DeleteAppContainerProfile`.
    let recovery_engine = AppContainerEngine::with_journal_dir(&journal);
    OsNativeSandbox::new(recovery_engine, Arc::new(MemoryAuditSink::default())).unwrap();

    assert_eq!(journal_entries(&journal), 0, "journal must be drained");
    assert!(
        !sandbox_windows::profile_exists(&orphan_profile).unwrap(),
        "orphan AppContainer profile {orphan_profile} was not deleted on recovery"
    );
    assert!(
        !l.work.join(".hilo-tmp").exists(),
        "stale .hilo-tmp was not purged"
    );
    for path in [&l.work, &allowed, &secrets, &private_rw] {
        let sddl = acl_sddl(path);
        assert!(
            !sddl.contains(APP_CONTAINER_SID),
            "AppContainer SID remained in ACL of {} after recovery:\n{sddl}",
            path.display()
        );
    }
}

#[test]
fn provider_only_with_live_hilo_netguard_reaches_gateway_and_mcp_and_blocks_other_ports_dns_and_wan(
) {
    let require_live = std::env::var_os("HILO_REQUIRE_LIVE_NETGUARD").is_some();
    let pipe = std::env::var_os("HILO_NETGUARD_TEST_PIPE")
        .unwrap_or_else(|| hilo_netguard::protocol::DEFAULT_PIPE_NAME.into());
    if !hilo_netguard::client::ping(&pipe) {
        assert!(
            !require_live,
            "HILO_REQUIRE_LIVE_NETGUARD=1 is set, but hilo-netguard is not reachable/authorized on {}",
            Path::new(&pipe).display()
        );
        return;
    }

    // Minimal HTTP/1.1 gateway responder serving `/provider/openai/v1/models` and `POST /hilo-mcp`.
    let gateway_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let gateway_addr = gateway_listener.local_addr().unwrap();
    let stop_http = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_http_worker = Arc::clone(&stop_http);
    let http_worker = std::thread::spawn(move || {
        gateway_listener.set_nonblocking(true).unwrap();
        while !stop_http_worker.load(std::sync::atomic::Ordering::Relaxed) {
            match gateway_listener.accept() {
                Ok((mut stream, _)) => {
                    // On Windows, accepted sockets inherit the listener's non-blocking mode.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(&mut stream);
                    let mut req = String::new();
                    if reader.read_line(&mut req).is_err() || req.is_empty() {
                        continue;
                    }
                    let mut content_length = 0usize;
                    loop {
                        let mut header = String::new();
                        match reader.read_line(&mut header) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if header == "\r\n" || header == "\n" {
                                    break;
                                }
                                if let Some((name, value)) = header.split_once(':') {
                                    if name.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = value.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if content_length > 0 {
                        let mut body_buf = vec![0u8; content_length.min(4096)];
                        let _ = std::io::Read::read_exact(&mut reader, &mut body_buf);
                    }
                    let body = if req.starts_with("POST /hilo-mcp ") {
                        r#"{"jsonrpc":"2.0","id":1,"result":"MCP-OK"}"#
                    } else if req.starts_with("GET /provider/openai/") {
                        "GATEWAY-PROVIDER-OK"
                    } else {
                        "GATEWAY-ROOT-OK"
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Forbidden second loopback listener in the same Host PID: must be blocked by WFP!
    let forbidden_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    forbidden_listener.set_nonblocking(true).unwrap();
    let forbidden_port = forbidden_listener.local_addr().unwrap().port();

    let l = layout();
    let journal = l.outside.parent().unwrap().join("journal-live-netguard");
    let engine = AppContainerEngine::with_journal_dir(&journal).with_netguard_pipe(&pipe);
    let runner = OsNativeSandbox::new(engine, Arc::new(MemoryAuditSink::default())).unwrap();
    assert!(runner.capabilities().supports_local_proxy);

    // 1. Mandatory pre-spawn self-test (`verify_local_proxy_isolation`) must pass.
    runner
        .verify_local_proxy_isolation(gateway_addr)
        .expect("live hilo-netguard verify_local_proxy_isolation must succeed");

    // 2. Inside a real ProviderOnly AppContainer:
    //    - `/provider/openai/v1/models` succeeds,
    //    - `POST /hilo-mcp` succeeds,
    //    - `127.0.0.1:<forbidden_port>`, DNS (`example.com`), WAN (`1.1.1.1`), and `[::1]` ALL fail!
    let script = format!(
        "curl.exe --silent --fail --max-time 3 http://127.0.0.1:{gw}/provider/openai/v1/models && echo. && \
         curl.exe --silent --fail --max-time 3 -X POST -d \"{{}}\" http://127.0.0.1:{gw}/hilo-mcp && echo. && \
         (curl.exe --silent --max-time 2 http://127.0.0.1:{bad}/ && exit 31 || echo OTHER-PORT-BLOCKED) && \
         (nslookup.exe -timeout=1 -retry=1 example.com 1.1.1.1 || ver >NUL) && \
         (curl.exe --silent --max-time 2 http://example.com/ && exit 33 || echo DNS-HTTP-BLOCKED) && \
         (curl.exe --silent --max-time 2 http://1.1.1.1:80/ && exit 34 || echo WAN-BLOCKED) && \
         (curl.exe --silent --max-time 2 http://[::1]:{gw}/ && exit 35 || echo IPV6-BLOCKED)",
        gw = gateway_addr.port(),
        bad = forbidden_port,
    );
    let mut run_spec = cmd(&l.work, &script);
    run_spec.worktree_read_only = true;
    run_spec.read_only_paths = vec![system32()];
    run_spec.network = NetworkPolicy::LocalProxyOnly(gateway_addr);

    let out = runner.run(&run_spec).unwrap();
    stop_http.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = http_worker.join();

    assert!(out.termination.success(), "{}", report(&out));
    let stdout_str = text(&out.stdout);
    assert!(
        stdout_str.contains("GATEWAY-PROVIDER-OK"),
        "{}",
        report(&out)
    );
    assert!(stdout_str.contains("MCP-OK"), "{}", report(&out));
    assert!(
        stdout_str.contains("OTHER-PORT-BLOCKED"),
        "{}",
        report(&out)
    );
    // nslookup can return zero even when its DNS request times out.
    assert!(
        text(&out.stderr).contains("timed-out")
            && !stdout_str.lines().any(|line| line.starts_with("Name:")),
        "{}",
        report(&out)
    );
    assert!(stdout_str.contains("DNS-HTTP-BLOCKED"), "{}", report(&out));
    assert!(stdout_str.contains("WAN-BLOCKED"), "{}", report(&out));
    assert!(stdout_str.contains("IPV6-BLOCKED"), "{}", report(&out));
    assert!(
        forbidden_listener.accept().is_err(),
        "AppContainer connected to unauthorized local port {forbidden_port}"
    );
}
