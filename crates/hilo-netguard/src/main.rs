//! `hilo-netguard` service binary entry point.
//!
//! Runs under the Windows Service Control Manager (`LocalSystem`) with `PeerPolicy::ProductionSigned`
//! by default, or in foreground `--console` mode for elevated CI / diagnostics.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use hilo_netguard::protocol::DEFAULT_PIPE_NAME;
    use hilo_netguard::scm::{
        default_state_dir, ensure_windows_service_installed_and_running,
        run_foreground_watching_pid, run_windows_service,
    };
    use hilo_netguard::verify_peer::PeerPolicy;
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let mut console = false;
    let mut ensure_service = false;
    let mut requires_console = false;
    #[allow(unused_mut)]
    let mut watch_pid: Option<u32> = None;
    let mut pipe_name = DEFAULT_PIPE_NAME.to_string();
    let mut state_dir = default_state_dir();
    let mut peer_policy = PeerPolicy::ProductionSigned;

    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--console") => console = true,
            Some("--ensure-service") => ensure_service = true,
            Some("--pipe") => {
                let Some(val) = args.next().and_then(|v| v.into_string().ok()) else {
                    eprintln!("missing value after --pipe");
                    return std::process::ExitCode::from(2);
                };
                if !val.starts_with(r"\\.\pipe\hilo-netguard") {
                    eprintln!("pipe name must start with \\\\.\\pipe\\hilo-netguard");
                    return std::process::ExitCode::from(2);
                }
                pipe_name = val;
            }
            Some("--state-dir") => {
                let Some(val) = args.next() else {
                    eprintln!("missing value after --state-dir");
                    return std::process::ExitCode::from(2);
                };
                state_dir = PathBuf::from(val);
            }
            Some("--signed-executable") => {
                let Some(val) = args.next() else {
                    eprintln!("missing value after --signed-executable");
                    return std::process::ExitCode::from(2);
                };
                requires_console = true;
                peer_policy = PeerPolicy::SignedExecutable {
                    allowed_image_path: PathBuf::from(val),
                };
            }
            #[cfg(debug_assertions)]
            Some("--dev-pinned-executable") => {
                let Some(val) = args.next() else {
                    eprintln!("missing value after --dev-pinned-executable");
                    return std::process::ExitCode::from(2);
                };
                requires_console = true;
                peer_policy = PeerPolicy::PinnedExecutable {
                    allowed_image_path: PathBuf::from(val),
                };
            }
            #[cfg(debug_assertions)]
            Some("--watch-pid") => {
                let Some(val) = args
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    eprintln!("invalid or missing PID after --watch-pid");
                    return std::process::ExitCode::from(2);
                };
                requires_console = true;
                watch_pid = Some(val);
            }
            other => {
                eprintln!("unknown argument: {other:?}");
                return std::process::ExitCode::from(2);
            }
        }
    }

    if ensure_service {
        if console || requires_console {
            eprintln!("--ensure-service cannot be combined with foreground flags");
            return std::process::ExitCode::from(2);
        }
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                eprintln!("hilo-netguard current_exe error: {err}");
                return std::process::ExitCode::from(1);
            }
        };
        if let Err(err) = ensure_windows_service_installed_and_running(&exe) {
            eprintln!("hilo-netguard ensure-service error: {err}");
            return std::process::ExitCode::from(1);
        }
        return std::process::ExitCode::SUCCESS;
    }

    if requires_console && !console {
        eprintln!("foreground-only flags require --console");
        return std::process::ExitCode::from(2);
    }

    if console {
        if let Err(err) =
            run_foreground_watching_pid(&pipe_name, &state_dir, peer_policy, watch_pid)
        {
            eprintln!("hilo-netguard foreground error: {err}");
            return std::process::ExitCode::from(1);
        }
        std::process::ExitCode::SUCCESS
    } else {
        if let Err(err) = run_windows_service() {
            eprintln!("hilo-netguard SCM dispatch error: {err}");
            return std::process::ExitCode::from(1);
        }
        std::process::ExitCode::SUCCESS
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("hilo-netguard is a Windows-only WFP service");
    std::process::ExitCode::from(1)
}
