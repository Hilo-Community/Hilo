//! Native Windows integration tests for `hilo-netguard`:
//! - Binary Named Pipe IPC + hardened DACL (`0x12019b` without `FILE_CREATE_PIPE_INSTANCE`)
//! - `GetNamedPipeClientProcessId` + `GetExtendedTcpTable` caller port ownership enforcement (M2)
//! - Dynamic WFP (`FWPM_SESSION_FLAG_DYNAMIC`) + default `BLOCK` + single-port `PERMIT` arbitration (M1, M4)
//! - Immediate `SYNCHRONIZE` revocation when the calling `hilo.exe` process dies (`TerminateProcess`)
//! - Live kernel WFP + `LoopbackExempt` + startup `hilo-acp-*` orphan purge when elevated (`CI`)
#![cfg(windows)]

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hilo_netguard::client::{ping, rpc, NetguardSession};
use hilo_netguard::launcher::{
    ensure_running_for_current_process, plain_drive_path, validate_local_executable_path,
    validate_pipe_argument,
};
use hilo_netguard::loopback::{RealFirewallBackend, SimulatedFirewallBackend};
use hilo_netguard::protocol::{Request, Status};
use hilo_netguard::scm::ensure_windows_service_installed_and_running;
use hilo_netguard::server::{
    pipe_sddl_for_server_sid, NetguardConfig, NetguardServer, PIPE_CLIENT_ACCESS_MASK_HEX,
};
use hilo_netguard::verify_peer::PeerPolicy;
use hilo_netguard::wfp::{
    build_dynamic_session_config, build_session_filter_specs, evaluate_outbound_connect,
    OutboundFlow, OutboundTarget, WFP_LOOPBACK_IPV4_HOST_ORDER,
};
use hilo_netguard::OwnedSid;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::FWPM_SESSION_FLAG_DYNAMIC;
use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, IPPROTO_UDP};

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_test_pipe() -> String {
    format!(
        r"\\.\pipe\hilo-netguard-test-{}-{}",
        std::process::id(),
        PIPE_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn sample_specific_appcontainer_sid(tag: u32) -> Vec<u8> {
    // S-1-15-2-<tag>-2-3-4-5-6-7 (Revision=1, SubAuthorityCount=8, Authority=[0,0,0,0,0,15])
    let mut sid = vec![1u8, 8, 0, 0, 0, 0, 0, 15];
    sid.extend_from_slice(&2u32.to_le_bytes());
    sid.extend_from_slice(&tag.to_le_bytes());
    for sub in 2u32..=7 {
        sid.extend_from_slice(&sub.to_le_bytes());
    }
    sid
}

fn wildcard_all_app_packages_sid() -> Vec<u8> {
    // S-1-15-2-1 (`ALL APPLICATION PACKAGES`, SubAuthorityCount=2) — MUST NEVER be accepted!
    let mut sid = vec![1u8, 2, 0, 0, 0, 0, 0, 15];
    sid.extend_from_slice(&2u32.to_le_bytes());
    sid.extend_from_slice(&1u32.to_le_bytes());
    sid
}

fn start_pinned_test_server() -> (NetguardServer, Arc<SimulatedFirewallBackend>, String) {
    let pipe = unique_test_pipe();
    let backend = Arc::new(SimulatedFirewallBackend::new());
    let server = NetguardServer::start(NetguardConfig {
        pipe_name: pipe.clone(),
        peer_policy: PeerPolicy::PinnedExecutable {
            allowed_image_path: std::env::current_exe().unwrap(),
        },
        backend: backend.clone(),
    })
    .expect("Named Pipe server must start");
    (server, backend, pipe)
}

#[test]
fn wfp_dynamic_session_and_filter_arbitration_permit_only_exact_gateway_port() {
    let mut display = [0u16; 4];
    let session = build_dynamic_session_config(display.as_mut_ptr());
    assert_ne!(
        session.flags & FWPM_SESSION_FLAG_DYNAMIC,
        0,
        "WFP session MUST set FWPM_SESSION_FLAG_DYNAMIC so kernel revokes filters on service death"
    );

    let sid =
        OwnedSid::from_specific_appcontainer_bytes(&sample_specific_appcontainer_sid(101)).unwrap();
    let gateway_port = 43120u16;
    let other_local_port = 43121u16;
    let rules = build_session_filter_specs(sid, gateway_port);

    // 1. Exact gateway TCP 127.0.0.1:<gateway_port> with LoopbackExempt -> PERMITTED.
    assert!(
        evaluate_outbound_connect(
            &rules,
            true,
            &OutboundFlow {
                sid,
                protocol: IPPROTO_TCP as u8,
                target: OutboundTarget::Ipv4 {
                    host_order_addr: WFP_LOOPBACK_IPV4_HOST_ORDER,
                },
                remote_port: gateway_port,
            }
        ),
        "AppContainer must reach 127.0.0.1:<gateway_port>"
    );

    // 2. Any other local port `127.0.0.1:<other_local_port>` -> BLOCKED despite LoopbackExempt!
    //    (Catches Mutation M1: omitting the default WFP BLOCK filter!)
    assert!(
        !evaluate_outbound_connect(
            &rules,
            true,
            &OutboundFlow {
                sid,
                protocol: IPPROTO_TCP as u8,
                target: OutboundTarget::Ipv4 {
                    host_order_addr: WFP_LOOPBACK_IPV4_HOST_ORDER,
                },
                remote_port: other_local_port,
            }
        ),
        "other loopback port 127.0.0.1:{other_local_port} MUST be blocked by WFP even with LoopbackExempt"
    );

    // 3. UDP on gateway port, local DNS (127.0.0.1:53), external DNS (1.1.1.1:53), LAN/WAN, and IPv6 [::1].
    for forbidden in [
        OutboundFlow {
            sid,
            protocol: IPPROTO_UDP as u8,
            target: OutboundTarget::Ipv4 {
                host_order_addr: WFP_LOOPBACK_IPV4_HOST_ORDER,
            },
            remote_port: gateway_port,
        },
        OutboundFlow {
            sid,
            protocol: IPPROTO_UDP as u8,
            target: OutboundTarget::Ipv4 {
                host_order_addr: WFP_LOOPBACK_IPV4_HOST_ORDER,
            },
            remote_port: 53,
        },
        OutboundFlow {
            sid,
            protocol: IPPROTO_UDP as u8,
            target: OutboundTarget::Ipv4 {
                host_order_addr: 0x0101_0101,
            },
            remote_port: 53,
        },
        OutboundFlow {
            sid,
            protocol: IPPROTO_TCP as u8,
            target: OutboundTarget::Ipv4 {
                host_order_addr: 0x0101_0101,
            },
            remote_port: 443,
        },
        OutboundFlow {
            sid,
            protocol: IPPROTO_TCP as u8,
            target: OutboundTarget::Ipv6 { is_loopback: true },
            remote_port: gateway_port,
        },
    ] {
        assert!(
            !evaluate_outbound_connect(&rules, true, &forbidden),
            "forbidden flow escaped WFP rules: {forbidden:?}"
        );
    }
}

#[test]
fn pipe_dacl_omits_create_pipe_instance_for_authenticated_users_and_denies_appcontainers() {
    let sddl = pipe_sddl_for_server_sid("S-1-5-18");
    assert!(sddl.contains("(D;;GA;;;AC)"));
    assert!(sddl.contains("(D;;GA;;;S-1-15-2-2)"));
    assert!(sddl.contains("(D;;GA;;;AN)"));
    let mask = u32::from_str_radix(PIPE_CLIENT_ACCESS_MASK_HEX.trim_start_matches("0x"), 16)
        .expect("hex mask");
    assert_eq!(
        mask & 0x0004,
        0,
        "client mask MUST NOT include FILE_CREATE_PIPE_INSTANCE (0x0004)"
    );
}

#[test]
fn rejects_unsigned_caller_under_production_policy_and_wildcard_sids() {
    // 1. ProductionSigned rejects this unsigned test binary via WinVerifyTrust.
    let pipe = unique_test_pipe();
    let backend = Arc::new(SimulatedFirewallBackend::new());
    let mut prod_server = NetguardServer::start(NetguardConfig {
        pipe_name: pipe.clone(),
        peer_policy: PeerPolicy::ProductionSigned,
        backend,
    })
    .unwrap();
    assert!(!ping(OsStr::new(&pipe)));
    let resp = rpc(
        OsStr::new(&pipe),
        &Request::OpenAppContainerLoopback {
            port: 12345,
            sid: sample_specific_appcontainer_sid(1),
        },
    )
    .unwrap();
    assert_eq!(resp.status, Status::UnauthorizedClient);
    prod_server.stop();

    // 2. Wildcard `ALL APPLICATION PACKAGES` SID (`S-1-15-2-1`) is rejected with `InvalidSid`.
    let (mut server, _, test_pipe) = start_pinned_test_server();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let bad_sid_resp = rpc(
        OsStr::new(&test_pipe),
        &Request::OpenAppContainerLoopback {
            port,
            sid: wildcard_all_app_packages_sid(),
        },
    )
    .unwrap();
    assert_eq!(bad_sid_resp.status, Status::InvalidSid);
    server.stop();
}

const HELPER_OTHER_PID_LISTENER_ENV: &str = "HILO_NETGUARD_OTHER_PID_LISTENER";

#[test]
fn rejects_port_owned_by_another_pid_or_unbound_or_inaddr_any() {
    if std::env::var_os(HELPER_OTHER_PID_LISTENER_ENV).is_some() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        println!("FOREIGN_PORT {}", listener.local_addr().unwrap().port());
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let (mut server, backend, pipe) = start_pinned_test_server();
    let sid = sample_specific_appcontainer_sid(202);

    // Spawn a separate process that owns its own `127.0.0.1:<foreign_port>` TCP listener.
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "rejects_port_owned_by_another_pid_or_unbound_or_inaddr_any",
            "--nocapture",
        ])
        .env(HELPER_OTHER_PID_LISTENER_ENV, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let foreign_port: u16 = loop {
        line.clear();
        assert!(
            reader.read_line(&mut line).unwrap() > 0,
            "helper exited early"
        );
        if let Some(rest) = line.trim().strip_prefix("FOREIGN_PORT ") {
            break rest.parse().unwrap();
        }
    };

    // Requesting `foreign_port` from OUR PID must fail with `PortNotOwnedByCaller`!
    // (Directly catches Mutation M2: removing `GetExtendedTcpTable` caller PID ownership check!)
    let foreign_resp = rpc(
        OsStr::new(&pipe),
        &Request::OpenAppContainerLoopback {
            port: foreign_port,
            sid: sid.clone(),
        },
    )
    .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(
        foreign_resp.status,
        Status::PortNotOwnedByCaller,
        "hilo-netguard MUST reject opening a port owned by a different PID"
    );
    assert_eq!(server.active_session_count(), 0);

    // Requesting a `0.0.0.0:<port>` (`INADDR_ANY`) listener owned by our PID must also be rejected!
    let any_listener = TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let any_port = any_listener.local_addr().unwrap().port();
    let any_resp = rpc(
        OsStr::new(&pipe),
        &Request::OpenAppContainerLoopback {
            port: any_port,
            sid: sid.clone(),
        },
    )
    .unwrap();
    assert_eq!(any_resp.status, Status::PortNotOwnedByCaller);
    drop(any_listener);

    // Positive control: a `127.0.0.1:<own_port>` listener owned by our exact PID succeeds,
    // commits WFP rules BEFORE LoopbackExempt, and revokes in reverse order on close.
    let own_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let own_port = own_listener.local_addr().unwrap().port();
    let session = NetguardSession::open(OsStr::new(&pipe), &sid, own_port)
        .expect("caller-owned 127.0.0.1 listener must be accepted");
    assert_eq!(server.active_session_count(), 1);
    backend.inspect(|st| {
        assert_eq!(
            st.event_log.as_slice(),
            ["wfp_filters_committed", "loopback_exempt_enabled"],
            "WFP filters MUST be committed strictly before LoopbackExempt"
        );
        assert_eq!(st.active_filters.len(), 5);
        assert_eq!(st.loopback_exempt_sids.len(), 1);
    });
    session.close().unwrap();
    assert_eq!(server.active_session_count(), 0);
    backend.inspect(|st| {
        assert_eq!(
            st.event_log.as_slice(),
            [
                "wfp_filters_committed",
                "loopback_exempt_enabled",
                "loopback_exempt_removed",
                "wfp_filters_removed"
            ],
            "LoopbackExempt MUST be revoked before removing WFP BLOCK rules"
        );
        assert!(st.active_filters.is_empty());
        assert!(st.loopback_exempt_sids.is_empty());
    });
    server.stop();
}

const HELPER_CRASH_CLIENT_PIPE_ENV: &str = "HILO_NETGUARD_CRASH_CLIENT_PIPE";

#[test]
fn terminate_process_on_client_immediately_revokes_wfp_and_loopback_exempt_via_synchronize() {
    if let Ok(pipe) = std::env::var(HELPER_CRASH_CLIENT_PIPE_ENV) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let sid = sample_specific_appcontainer_sid(303);
        // Intentionally leak `NetguardSession` via `mem::forget` and sleep until `TerminateProcess`.
        let session = NetguardSession::open(OsStr::new(&pipe), &sid, port).unwrap();
        let id = session.session_id();
        std::mem::forget(session);
        println!("CLIENT_LOCKED {id}");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(120));
        return;
    }

    let (mut server, backend, pipe) = start_pinned_test_server();
    let mut client = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "terminate_process_on_client_immediately_revokes_wfp_and_loopback_exempt_via_synchronize",
            "--nocapture",
        ])
        .env(HELPER_CRASH_CLIENT_PIPE_ENV, &pipe)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut reader = BufReader::new(client.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line.trim().starts_with("CLIENT_LOCKED ") {
            break;
        }
    }
    assert_eq!(server.active_session_count(), 1);
    backend.inspect(|st| {
        assert_eq!(st.active_filters.len(), 5);
        assert_eq!(st.loopback_exempt_sids.len(), 1);
    });

    // Simulate hard crash (`TerminateProcess`) of `hilo.exe` without `CloseSession`.
    client.kill().unwrap();
    client.wait().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while server.active_session_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        server.active_session_count(),
        0,
        "SYNCHRONIZE watcher must revoke session immediately upon client TerminateProcess"
    );
    backend.inspect(|st| {
        assert!(
            st.active_filters.is_empty(),
            "WFP filters leaked after crash"
        );
        assert!(
            st.loopback_exempt_sids.is_empty(),
            "LoopbackExempt SID leaked after crash"
        );
    });
    server.stop();
}

#[test]
fn real_wfp_backend_purges_orphan_sids_on_startup_when_elevated() {
    let require_elevated = std::env::var_os("HILO_REQUIRE_LIVE_NETGUARD").is_some();
    let state_dir = tempfile::tempdir().unwrap();
    let orphan_sid =
        OwnedSid::from_specific_appcontainer_bytes(&sample_specific_appcontainer_sid(909)).unwrap();

    // Seed an orphan `active_sids.bin` record simulating an abrupt host/power failure.
    let active_file = state_dir.path().join("active_sids.bin");
    std::fs::write(&active_file, orphan_sid.to_fixed_record()).unwrap();

    match RealFirewallBackend::open(state_dir.path()) {
        Ok(backend) => {
            assert_eq!(
                std::fs::metadata(&active_file).unwrap().len(),
                0,
                "RealFirewallBackend::open must purge orphan active_sids.bin on startup"
            );
            assert!(
                !hilo_netguard::loopback::is_sid_loopback_exempt(&orphan_sid).unwrap(),
                "orphan SID must not remain in LoopbackExempt"
            );
            drop(backend);
        }
        Err(err) => {
            assert!(
                !require_elevated,
                "RealFirewallBackend::open MUST succeed when HILO_REQUIRE_LIVE_NETGUARD=1: {err:?}"
            );
        }
    }
}

#[test]
fn launcher_enforces_path_pipe_and_authenticode_scm_guards_without_uac_when_ready() {
    // 1. When the Named Pipe already responds and authorizes this process, `ensure_running_for_current_process`
    //    returns `Ok(())` immediately without prompting UAC.
    let (mut server, _, pipe) = start_pinned_test_server();
    ensure_running_for_current_process(OsStr::new(&pipe))
        .expect("already-reachable pipe must short-circuit without UAC");
    server.stop();

    // 2. Verbatim `\\?\X:\` drive paths are normalized while UNC/pipe paths stay untouched.
    assert_eq!(
        plain_drive_path(std::path::Path::new(r"\\?\C:\Program Files\Hilo\Hilo.exe")),
        std::path::Path::new(r"C:\Program Files\Hilo\Hilo.exe")
    );
    assert_eq!(
        plain_drive_path(std::path::Path::new(r"\\?\UNC\server\share\Hilo.exe")),
        std::path::Path::new(r"\\?\UNC\server\share\Hilo.exe")
    );

    // 3. `validate_pipe_argument` rejects wrong prefixes and command-line separator characters.
    assert!(validate_pipe_argument(OsStr::new(r"\\.\pipe\hilo-netguard-v1")).is_ok());
    for invalid in [
        r"\\.\pipe\other-service",
        "\\\\.\\pipe\\hilo-netguard-v1\" --evil",
        r"\\.\pipe\hilo-netguard v1",
    ] {
        assert!(
            validate_pipe_argument(OsStr::new(invalid)).is_err(),
            "must reject invalid pipe argument: {invalid}"
        );
    }

    // 4. `validate_local_executable_path` rejects `%TEMP%`, UNC paths, and mismatched binary names.
    let temp_fake = std::env::temp_dir().join("hilo-netguard.exe");
    std::fs::write(&temp_fake, b"not-a-real-binary").unwrap();
    let temp_err = validate_local_executable_path(&temp_fake, "hilo-netguard.exe").unwrap_err();
    let _ = std::fs::remove_file(&temp_fake);
    assert!(temp_err.contains("temporary directory"), "{temp_err}");
    assert!(validate_local_executable_path(
        std::path::Path::new(r"\\server\share\hilo-netguard.exe"),
        "hilo-netguard.exe"
    )
    .is_err());
    let current = std::env::current_exe().unwrap();
    assert!(validate_local_executable_path(&current, "hilo-netguard.exe").is_err());

    // 5. `ensure_windows_service_installed_and_running` refuses an unsigned executable fail-closed
    //    before touching Windows SCM, even if located outside `%TEMP%`.
    let bin_exe = std::path::PathBuf::from(env!("CARGO_BIN_EXE_hilo-netguard"));
    let scm_err = ensure_windows_service_installed_and_running(&bin_exe)
        .expect_err("unsigned hilo-netguard.exe must NEVER be registered with Windows SCM");
    assert!(
        scm_err.contains("WinVerifyTrust"),
        "expected WinVerifyTrust refusal, got: {scm_err}"
    );

    // 6. CLI flags reject combining `--ensure-service` with `--console` and reject foreground-only
    //    flags without `--console`.
    let bad_combo = Command::new(&bin_exe)
        .args(["--ensure-service", "--console"])
        .output()
        .unwrap();
    assert_eq!(bad_combo.status.code(), Some(2));
    #[cfg(debug_assertions)]
    {
        let missing_console = Command::new(&bin_exe)
            .args(["--dev-pinned-executable", current.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(missing_console.status.code(), Some(2));
    }
}
