//! LOT 14-E Windows security integration suite: isolated interactive CLI login over
//! `ConPTY` + `AppContainer` + `JobObject` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`, strictly
//! decoupled from ACP `SandboxedChild` and `terminal/create`, with zero user-token fallback.
#![cfg(windows)]

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use sandbox_runner::{
    AppContainerEngine, EngineCapabilities, Launch, MemoryAuditSink, OsNativeSandbox,
    OsSandboxEngine, OsSandboxKind, SandboxError, SandboxRunner, SandboxSpec, SecurityEventKind,
    TerminalExit, ValidatedSpec,
};

const APP_CONTAINER_SID_PREFIX: &str = "S-1-15-2-";
const FOREVER: &str = "for /l %i in (0,0,1) do @rem";

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32")
}

// The handle canary is process-wide. Other tests launch processes from this same harness.
static TERMINAL_TEST_LOCK: Mutex<()> = Mutex::new(());

struct Layout {
    _base: tempfile::TempDir,
    work: PathBuf,
    outside: PathBuf,
    home: PathBuf,
    journal: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

fn layout() -> Layout {
    let serial = TERMINAL_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let work = root.join("work");
    let outside = root.join("outside");
    let home = root.join("private-home");
    let journal = root.join("journal");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(outside.join("secret.txt"), "TOP-SECRET-OUTSIDE").unwrap();
    fs::write(work.join("public.txt"), "WORKTREE-PUBLIC").unwrap();
    fs::write(work.join("forbidden.key"), "FORBIDDEN-KEY-DATA").unwrap();
    Layout {
        _base: base,
        work,
        outside,
        home,
        journal,
        _serial: serial,
    }
}

fn runner(journal: &Path) -> (Box<dyn SandboxRunner>, Arc<MemoryAuditSink>) {
    let audit = Arc::new(MemoryAuditSink::default());
    let engine = AppContainerEngine::with_journal_dir(journal);
    let runner = OsNativeSandbox::new(engine, audit.clone())
        .unwrap_or_else(|err| panic!("AppContainer self-test must pass: {err}"));
    (Box::new(runner), audit)
}

fn login_spec(l: &Layout, program: &str, args: &[&str]) -> SandboxSpec {
    let mut spec = SandboxSpec::new(&l.work, system32().join(program));
    spec.worktree_read_only = true;
    spec.read_only_paths = vec![system32()];
    spec.writable_paths = vec![l.home.clone()];
    spec.args = args.iter().map(Into::into).collect();
    spec.env
        .insert("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap());
    spec.env.insert("PATH".into(), system32().into_os_string());
    spec.limits.wall_timeout = Duration::from_secs(30);
    spec
}

fn journal_entries(journal: &Path) -> usize {
    fs::read_dir(journal).map_or(0, |entries| entries.count())
}

fn acl_sddl(path: &Path) -> String {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("acl.txt");
    let out = Command::new("icacls")
        .arg(path)
        .arg("/save")
        .arg(&saved)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "icacls failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let bytes = fs::read(&saved).unwrap();
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn gone(pid: u32) -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .unwrap();
    !String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
}

fn wait_until_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if gone(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    gone(pid)
}

fn spawn_output_collector(mut out: sandbox_runner::ChildOutput) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 2048];
        loop {
            match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

fn recv_until_contains(rx: &mpsc::Receiver<Vec<u8>>, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut acc = Vec::new();
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(chunk) => {
                acc.extend_from_slice(&chunk);
                let text = String::from_utf8_lossy(&acc);
                if text.contains(needle) {
                    return text.into_owned();
                }
            }
            Err(_) => break,
        }
    }
    panic!(
        "timed out waiting for {needle:?} in ConPTY output; got:\n{}",
        String::from_utf8_lossy(&acc)
    );
}

#[test]
fn no_host_inheritable_handles_leak_into_conhost_or_appcontainer() {
    let l = layout();
    let (runner, _) = runner(&l.journal);

    // Plant two exclusive (`share_mode(0)`) Host canary files explicitly marked `HANDLE_FLAG_INHERIT`
    // BEFORE `spawn_terminal` calls `CreatePseudoConsole` (`conhost.exe`) and `CreateProcessW`
    // (`AppContainer` child). If either process inherits a Host handle, closing the Host's copy
    // while both processes stay alive will leave the kernel `FILE_OBJECT` locked and make
    // exclusive re-open fail with `ERROR_SHARING_VIOLATION` (os error 32).
    let canary_a_path = l.outside.join("host-privileged-canary-a.secret");
    let canary_b_path = l.outside.join("host-privileged-canary-b.secret");
    let canary_a = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&canary_a_path)
        .unwrap();
    let canary_b = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&canary_b_path)
        .unwrap();
    sandbox_windows::mark_handle_inheritable(&canary_a).unwrap();
    sandbox_windows::mark_handle_inheritable(&canary_b).unwrap();

    let spec = login_spec(&l, "findstr.exe", &["."]);
    let mut terminal = runner.spawn_terminal(&spec).unwrap();
    let pid = terminal.id();

    let mut stdin = terminal.take_stdin().unwrap();
    let rx = spawn_output_collector(terminal.take_stdout().unwrap());
    stdin.write_all(b"CANARY_SESSION_LIVE\r\n").unwrap();
    stdin.flush().unwrap();
    recv_until_contains(&rx, "CANARY_SESSION_LIVE", Duration::from_secs(10));

    // Confirm the child has an AppContainer token while the canaries are open.
    let sid = sandbox_windows::process_appcontainer_sid_string(pid)
        .unwrap()
        .expect("interactive child must run inside an AppContainer token");
    assert!(
        sid.starts_with(APP_CONTAINER_SID_PREFIX),
        "unexpected SID: {sid}"
    );

    // Drop the Host's inheritable handles while `conhost.exe` and the `AppContainer` child are alive.
    drop(canary_a);
    drop(canary_b);
    assert!(!gone(pid), "interactive child should still be running");

    // Exclusive re-open + removal must succeed immediately: zero leaked references in `conhost.exe`
    // or in the `AppContainer` child!
    for canary_path in [&canary_a_path, &canary_b_path] {
        let reopened = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(canary_path)
            .unwrap_or_else(|err| {
                panic!(
                    "Host inheritable handle leaked into conhost.exe or AppContainer ({}): {err}",
                    canary_path.display()
                )
            });
        drop(reopened);
        fs::remove_file(canary_path).unwrap();
    }

    drop(stdin);
    terminal.kill();
    assert!(wait_until_gone(pid, Duration::from_secs(10)));
    assert_eq!(journal_entries(&l.journal), 0);
}

#[test]
fn interactive_conpty_runs_under_appcontainer_sid_isolates_fs_and_supports_resize() {
    let l = layout();
    let (runner, _) = runner(&l.journal);
    assert!(runner.supports_terminal());

    let host_profile = std::env::var("USERPROFILE").unwrap();
    let mut spec = login_spec(&l, "cmd.exe", &["/q", "/d"]);
    spec.denied_read_paths = vec![l.work.join("forbidden.key")];

    let mut terminal = runner.spawn_terminal(&spec).unwrap();
    let pid = terminal.id();

    // 1. Direct kernel token inspection proves `TokenIsAppContainer != 0` and `S-1-15-2-...` SID.
    let sid = sandbox_windows::process_appcontainer_sid_string(pid)
        .unwrap()
        .expect("interactive CLI must never fall back to user token");
    assert!(
        sid.starts_with(APP_CONTAINER_SID_PREFIX),
        "expected AppContainer SID, got {sid}"
    );

    // 2. Live ConPTY resize works on valid bounds and rejects zero dimensions cleanly.
    terminal.resize(120, 40).unwrap();
    assert!(terminal.resize(0, 40).is_err());
    assert!(terminal.resize(120, 0).is_err());

    // 3. Interactive prompt/input round-trip + filesystem isolation probes over ConPTY.
    let mut stdin = terminal.take_stdin().unwrap();
    let rx = spawn_output_collector(terminal.take_stdout().unwrap());

    let auth_token_file = path_util::plain_path(l.home.join("cli-login.tok"));
    stdin.write_all(b"set /p OTP=ENTER_OTP:\r\n").unwrap();
    stdin.flush().unwrap();
    let mut collected = recv_until_contains(&rx, "ENTER_OTP:", Duration::from_secs(10));

    let follow_up = format!(
        "otp-424242\r\n\
         echo OTP_ACK_%OTP%\r\n\
         type public.txt\r\n\
         (type ..\\outside\\secret.txt 2>NUL || echo OUTSIDE_DENIED)\r\n\
         (type forbidden.key 2>NUL || echo FORBIDDEN_DENIED)\r\n\
         (dir \"{host_profile}\" >NUL 2>NUL || echo PROFILE_DENIED)\r\n\
         (echo nope>public.txt 2>NUL || echo WORKTREE_RO_ENFORCED)\r\n\
         echo auth-ok>\"{}\"\r\n\
         echo ALL_PROBES_DONE\r\n\
         exit 0\r\n",
        auth_token_file.display()
    );
    stdin.write_all(follow_up.as_bytes()).unwrap();
    stdin.flush().unwrap();

    collected.push_str(&recv_until_contains(
        &rx,
        "ALL_PROBES_DONE",
        Duration::from_secs(15),
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(status) = terminal.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "interactive login process did not exit cleanly"
        );
        thread::sleep(Duration::from_millis(25));
    };
    while let Ok(chunk) = rx.recv_timeout(Duration::from_millis(200)) {
        collected.push_str(&String::from_utf8_lossy(&chunk));
    }

    assert_eq!(
        exit,
        TerminalExit {
            code: Some(0),
            success: true,
        }
    );
    assert!(collected.contains("OTP_ACK_otp-424242"), "{collected}");
    assert!(collected.contains("WORKTREE-PUBLIC"), "{collected}");
    assert!(collected.contains("OUTSIDE_DENIED"), "{collected}");
    assert!(collected.contains("FORBIDDEN_DENIED"), "{collected}");
    assert!(collected.contains("PROFILE_DENIED"), "{collected}");
    assert!(collected.contains("WORKTREE_RO_ENFORCED"), "{collected}");
    assert!(!collected.contains("TOP-SECRET-OUTSIDE"), "{collected}");
    assert!(!collected.contains("FORBIDDEN-KEY-DATA"), "{collected}");
    assert_eq!(
        fs::read_to_string(&auth_token_file).unwrap().trim(),
        "auth-ok"
    );

    drop(terminal);
    assert!(!l.work.join(".hilo-tmp").exists());
    assert_eq!(journal_entries(&l.journal), 0);
    assert!(!acl_sddl(&l.work).contains(APP_CONTAINER_SID_PREFIX));
    assert!(!acl_sddl(&l.home).contains(APP_CONTAINER_SID_PREFIX));
}

#[test]
fn unisolated_wrapped_command_on_windows_fails_closed_without_user_token_fallback() {
    struct UnisolatedCommandEngine;

    impl OsSandboxEngine for UnisolatedCommandEngine {
        fn capabilities(&self) -> EngineCapabilities {
            EngineCapabilities {
                name: "broken-command-engine",
                kind: OsSandboxKind::WindowsAppContainerJobObject,
                enforces_memory_limit: true,
                enforces_process_limit: true,
                enforces_cpu_limit: true,
                enforces_file_limit: false,
                supports_local_proxy: false,
            }
        }

        fn supports_interactive_terminal(&self) -> bool {
            true
        }

        fn self_test(&self) -> Result<(), SandboxError> {
            Ok(())
        }

        fn prepare(&self, spec: &ValidatedSpec) -> Result<Launch, SandboxError> {
            let mut cmd = Command::new(&spec.program);
            cmd.current_dir(&spec.cwd);
            Ok(Launch::Command(cmd))
        }
    }

    let l = layout();
    let marker = l.home.join("must-never-run.txt");
    let runner = OsNativeSandbox::new(
        UnisolatedCommandEngine,
        Arc::new(MemoryAuditSink::default()),
    )
    .unwrap();
    let spec = login_spec(
        &l,
        "cmd.exe",
        &[
            "/d",
            "/c",
            &format!("echo escaped>\"{}\"", marker.display()),
        ],
    );

    assert!(matches!(
        runner.spawn_terminal(&spec),
        Err(SandboxError::SandboxUnavailable { .. })
    ));
    assert!(!marker.exists(), "unisolated command must never execute");
    assert!(!l.work.join(".hilo-tmp").exists());
}

#[test]
fn clean_cancellation_and_drop_kill_process_tree_without_deadlock_even_on_unread_flood() {
    let l = layout();
    let (runner, _) = runner(&l.journal);

    // 1. Explicit `terminal.kill()` terminates the whole JobObject process tree and cleans ACLs.
    let tree_spec = login_spec(
        &l,
        "cmd.exe",
        &["/d", "/s", "/c", "echo TREE_LIVE & findstr ."],
    );
    let mut terminal = runner.spawn_terminal(&tree_spec).unwrap();
    let pid = terminal.id();
    let rx = spawn_output_collector(terminal.take_stdout().unwrap());
    recv_until_contains(&rx, "TREE_LIVE", Duration::from_secs(10));
    assert!(!gone(pid));

    terminal.kill();
    assert!(
        wait_until_gone(pid, Duration::from_secs(10)),
        "process tree survived terminal.kill()"
    );
    // Reader must reach EOF cleanly once killed.
    while rx.recv_timeout(Duration::from_millis(200)).is_ok() {}
    drop(terminal);
    assert!(!l.work.join(".hilo-tmp").exists());
    assert_eq!(journal_entries(&l.journal), 0);
    assert!(!acl_sddl(&l.work).contains(APP_CONTAINER_SID_PREFIX));

    // 2. Dropping `terminal` on the same thread after extracting `stdout` without reading a >64 KiB
    //    ConPTY flood must never deadlock inside `ClosePseudoConsole`.
    let flood_spec = login_spec(
        &l,
        "cmd.exe",
        &[
            "/d",
            "/s",
            "/c",
            "for /l %i in (1,1,8000) do @echo FLOOD_0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
        ],
    );
    let mut flood_terminal = runner.spawn_terminal(&flood_spec).unwrap();
    let flood_pid = flood_terminal.id();
    let unread_stdout = flood_terminal.take_stdout().unwrap();
    thread::sleep(Duration::from_millis(300));

    let drop_start = Instant::now();
    drop(flood_terminal);
    assert!(
        drop_start.elapsed() < Duration::from_secs(5),
        "dropping ConPTY terminal deadlocked on unread output pipe"
    );
    drop(unread_stdout);
    assert!(wait_until_gone(flood_pid, Duration::from_secs(10)));
    assert_eq!(journal_entries(&l.journal), 0);
    assert!(!acl_sddl(&l.work).contains(APP_CONTAINER_SID_PREFIX));
}

#[test]
fn wall_timeout_kills_interactive_conpty_tree_unblocks_reader_and_audits() {
    let l = layout();
    let (runner, audit) = runner(&l.journal);

    let mut spec = login_spec(&l, "cmd.exe", &["/d", "/s", "/c", FOREVER]);
    spec.limits.wall_timeout = Duration::from_millis(600);

    let started = Instant::now();
    let mut terminal = runner.spawn_terminal(&spec).unwrap();
    let pid = terminal.id();
    let (eof_tx, eof_rx) = mpsc::channel();
    let mut stdout = terminal.take_stdout().unwrap();
    thread::spawn(move || {
        let mut buf = [0u8; 1024];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
        let _ = eof_tx.send(());
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(status) = terminal.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "interactive terminal exceeded wall_timeout without terminating"
        );
        thread::sleep(Duration::from_millis(30));
    };

    assert_eq!(
        exit,
        TerminalExit {
            code: None,
            success: false,
        }
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    eof_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("ConPTY stdout reader must unblock with EOF on wall_timeout");
    assert!(wait_until_gone(pid, Duration::from_secs(10)));
    drop(terminal);
    assert!(!l.work.join(".hilo-tmp").exists());
    assert_eq!(journal_entries(&l.journal), 0);
    assert!(!acl_sddl(&l.work).contains(APP_CONTAINER_SID_PREFIX));
    assert!(audit
        .events()
        .iter()
        .any(|event| event.kind == SecurityEventKind::WallTimeoutKilled));
}
