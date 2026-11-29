//! `hilo-netguard` service binary entry point.
//!
//! Runs under the Windows Service Control Manager (`LocalSystem`) with `PeerPolicy::ProductionSigned`
//! by default, or in foreground `--console` mode for elevated CI / diagnostics.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use hilo_netguard::protocol::DEFAULT_PIPE_NAME;
    use hilo_netguard::scm::{default_state_dir, run_foreground, run_windows_service};
    use hilo_netguard::verify_peer::PeerPolicy;
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let mut console = false;
    let mut pipe_name = DEFAULT_PIPE_NAME.to_string();
    let mut state_dir = default_state_dir();
    let mut peer_policy = PeerPolicy::ProductionSigned;

    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--console") => console = true,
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
                peer_policy = PeerPolicy::SignedExecutable {
                    allowed_image_path: PathBuf::from(val),
                };
            }
            other => {
                eprintln!("unknown argument: {other:?}");
                return std::process::ExitCode::from(2);
            }
        }
    }

    if console {
        if let Err(err) = run_foreground(&pipe_name, &state_dir, peer_policy) {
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
