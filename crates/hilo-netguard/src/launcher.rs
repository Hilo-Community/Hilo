//! Host-side launcher for `hilo-netguard` via explicit Windows UAC consent (`ShellExecuteExW`).
//!
//! Security model:
//! - In signed builds (`WinVerifyTrust` succeeds on both `Hilo.exe` and sibling
//!   `hilo-netguard.exe`), requests UAC elevation to run `hilo-netguard.exe --ensure-service`,
//!   which registers/updates and starts the `HiloNetguard` SCM service (`LocalSystem`,
//!   `PeerPolicy::ProductionSigned`).
//! - In unsigned local debug builds (`#[cfg(debug_assertions)]` only), requests UAC elevation to
//!   start an ephemeral hidden `hilo-netguard.exe --console` instance pinned strictly to the
//!   current canonical `Hilo.exe` image (`PeerPolicy::PinnedExecutable`) and bound via
//!   `PROCESS_SYNCHRONIZE` (`--watch-pid`) so it exits and revokes WFP rules as soon as `Hilo.exe`
//!   terminates, never registering an unsigned executable with Windows SCM.
//! - Unsigned release builds (`#[cfg(not(debug_assertions))]`) fail closed unconditionally.

use std::ffi::OsStr;
use std::mem;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::client::{ping, rpc};
use crate::protocol::{Request, Response, Status, DEFAULT_PIPE_NAME};
use crate::verify_peer::verify_authenticode_signature;
use crate::win::{last_win32_error, owned_handle, wide_nul};

/// Selects the canonical Named Pipe endpoint for the current Host process:
/// - Release builds and Authenticode-signed executables always use [`DEFAULT_PIPE_NAME`].
/// - Unsigned debug builds (`#[cfg(debug_assertions)]`) also use [`DEFAULT_PIPE_NAME`] if it
///   already authorizes them, otherwise a per-process `\\.\pipe\hilo-netguard-dev-<pid>` endpoint
///   so local development never collides with a running `ProductionSigned` service.
#[must_use]
pub fn default_pipe_for_current_process() -> std::ffi::OsString {
    #[cfg(debug_assertions)]
    {
        if ping(OsStr::new(DEFAULT_PIPE_NAME)) {
            return std::ffi::OsString::from(DEFAULT_PIPE_NAME);
        }
        let is_signed = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .is_ok_and(|exe| verify_authenticode_signature(&exe).is_ok());
        if !is_signed {
            return std::ffi::OsString::from(format!(
                r"\\.\pipe\hilo-netguard-dev-{}",
                std::process::id()
            ));
        }
    }
    std::ffi::OsString::from(DEFAULT_PIPE_NAME)
}

/// Strips the verbatim `\\?\X:\` prefix from canonicalized local Windows drive paths so Win32
/// Shell (`ShellExecuteExW`) and SCM (`CreateServiceW`) accept them. UNC and device paths stay
/// untouched so caller validation rejects them.
#[must_use]
pub fn plain_drive_path(path: &Path) -> PathBuf {
    if let Some(rest) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// Validates a local executable path (`Hilo.exe` or `hilo-netguard.exe`): must exist on a local
/// drive (never UNC or `%TEMP%`), match `expected_file_name` case-insensitively, and contain no
/// characters that could break command-line quoting (`"`, control chars, NUL).
pub fn validate_local_executable_path(
    candidate: &Path,
    expected_file_name: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let raw_text = candidate.to_string_lossy();
    if raw_text.starts_with(r"\\") && !raw_text.starts_with(r"\\?\") {
        return Err(format!(
            "refusing network/UNC executable path: {}",
            candidate.display()
        ));
    }
    let canonical = std::fs::canonicalize(candidate).map_err(|e| {
        format!(
            "{expected_file_name} was not found at {}: {e}",
            candidate.display()
        )
    })?;
    let canon_text = canonical.to_string_lossy();
    if canon_text.starts_with(r"\\?\UNC\") {
        return Err(format!(
            "refusing UNC executable path: {}",
            canonical.display()
        ));
    }
    let matches_name = canonical
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case(expected_file_name));
    if !matches_name {
        return Err(format!(
            "unexpected executable name {} (expected {expected_file_name})",
            canonical.display()
        ));
    }
    if let Ok(temp) = std::env::temp_dir().canonicalize() {
        if canonical.starts_with(&temp) {
            return Err(format!(
                "refusing executable inside temporary directory: {}",
                canonical.display()
            ));
        }
    }
    let plain = plain_drive_path(&canonical);
    let plain_str = plain
        .to_str()
        .ok_or_else(|| format!("executable path is not valid UTF-8: {}", plain.display()))?;
    if plain_str.contains(['"', '\r', '\n', '\0']) {
        return Err("executable path contains invalid characters".into());
    }
    Ok((canonical, plain))
}

/// Validates the Named Pipe path before forwarding it on an elevated command line.
pub fn validate_pipe_argument(pipe_path: &OsStr) -> Result<String, String> {
    let text = pipe_path
        .to_str()
        .ok_or_else(|| String::from("Named Pipe path is not valid UTF-8"))?;
    if !text.starts_with(r"\\.\pipe\hilo-netguard") {
        return Err("Named Pipe path must start with \\\\.\\pipe\\hilo-netguard".into());
    }
    if text.contains(['"', ' ', '\t', '\r', '\n', '\0']) {
        return Err("Named Pipe path contains invalid characters".into());
    }
    Ok(text.to_string())
}

#[cfg(debug_assertions)]
pub(crate) fn format_dev_foreground_args(
    pipe_name: &str,
    plain_state_dir: &Path,
    plain_client_exe: &Path,
    client_pid: u32,
) -> Result<String, String> {
    let exe_str = plain_client_exe
        .to_str()
        .ok_or_else(|| String::from("client executable path is not valid UTF-8"))?;
    let state_str = plain_state_dir
        .to_str()
        .ok_or_else(|| String::from("state directory path is not valid UTF-8"))?;
    if exe_str.contains(['"', '\r', '\n', '\0']) || state_str.contains(['"', '\r', '\n', '\0']) {
        return Err("executable or state path contains invalid characters".into());
    }
    Ok(format!(
        "--console --pipe \"{pipe_name}\" --state-dir \"{state_str}\" --dev-pinned-executable \"{exe_str}\" --watch-pid {client_pid}"
    ))
}

#[cfg(debug_assertions)]
fn stage_dev_netguard_binary(
    source_exe: &Path,
    client_pid: u32,
) -> Result<(PathBuf, PathBuf), String> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| String::from("LOCALAPPDATA is not set"))?;
    let root = local_app_data.join("Hilo").join("netguard-dev");
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("could not create {}: {e}", root.display()))?;

    // Best-effort cleanup of unlocked staging folders left by earlier debug runs.
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy() != client_pid.to_string() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    let run_dir = root.join(client_pid.to_string());
    let state_dir = run_dir.join("state");
    std::fs::create_dir_all(&state_dir)
        .map_err(|e| format!("could not create {}: {e}", state_dir.display()))?;
    let staged_exe = run_dir.join("hilo-netguard.exe");
    std::fs::copy(source_exe, &staged_exe).map_err(|e| {
        format!(
            "could not stage {} to {}: {e}",
            source_exe.display(),
            staged_exe.display()
        )
    })?;
    let (_, plain_staged) = validate_local_executable_path(&staged_exe, "hilo-netguard.exe")?;
    let canon_state = std::fs::canonicalize(&state_dir)
        .map_err(|e| format!("could not canonicalize {}: {e}", state_dir.display()))?;
    Ok((plain_staged, plain_drive_path(&canon_state)))
}

fn spawn_elevated_uac(
    plain_executable: &Path,
    parameters: &str,
) -> Result<std::os::windows::io::OwnedHandle, String> {
    let wide_verb = wide_nul(OsStr::new("runas")).map_err(|e| e.to_string())?;
    let wide_file = wide_nul(plain_executable.as_os_str()).map_err(|e| e.to_string())?;
    let wide_params = wide_nul(OsStr::new(parameters)).map_err(|e| e.to_string())?;

    let mut info = SHELLEXECUTEINFOW {
        cbSize: mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: ptr::null_mut(),
        lpVerb: wide_verb.as_ptr(),
        lpFile: wide_file.as_ptr(),
        lpParameters: wide_params.as_ptr(),
        lpDirectory: ptr::null(),
        nShow: SW_HIDE,
        hInstApp: ptr::null_mut(),
        lpIDList: ptr::null_mut(),
        lpClass: ptr::null(),
        hkeyClass: ptr::null_mut(),
        dwHotKey: 0,
        Anonymous: unsafe {
            // SAFETY: `SHELLEXECUTEINFOW_0` is a plain handle union valid when zeroed.
            mem::zeroed()
        },
        hProcess: ptr::null_mut(),
    };

    // SAFETY: `info` and all NUL-terminated UTF-16 buffers outlive `ShellExecuteExW`.
    let launched = unsafe { ShellExecuteExW(&mut info) };
    if launched == 0 {
        let code = last_win32_error();
        if code == ERROR_CANCELLED {
            return Err(
                "Administrator authorization (UAC) was cancelled; hilo-netguard was not started."
                    .into(),
            );
        }
        return Err(format!(
            "Failed to launch elevated hilo-netguard (win32={code})"
        ));
    }
    owned_handle(info.hProcess)
        .map_err(|e| format!("Elevated hilo-netguard process handle unavailable: {e}"))
}

#[cfg(debug_assertions)]
fn process_exit_code_if_exited(process: &std::os::windows::io::OwnedHandle) -> Option<u32> {
    let raw = process.as_raw_handle();
    // SAFETY: `process` is a valid open process handle from `ShellExecuteExW`.
    let wait = unsafe { WaitForSingleObject(raw, 0) };
    if wait != WAIT_OBJECT_0 {
        return None;
    }
    let mut code: u32 = 1;
    // SAFETY: `raw` is valid and `code` is writable stack storage.
    let _ = unsafe { GetExitCodeProcess(raw, &mut code) };
    Some(code)
}

/// Ensures `hilo-netguard` is reachable at `pipe_path` and authorizes the current `Hilo.exe`
/// process, prompting the user via Windows UAC (`runas`) if needed.
pub fn ensure_running_for_current_process(pipe_path: &OsStr) -> Result<(), String> {
    if ping(pipe_path) {
        return Ok(());
    }

    let current_raw = std::env::current_exe()
        .map_err(|e| format!("Could not resolve current executable: {e}"))?;
    let (canon_client, plain_client) = validate_local_executable_path(&current_raw, "hilo.exe")?;
    let sibling_netguard = plain_client
        .parent()
        .ok_or_else(|| String::from("Current executable has no parent directory"))?
        .join("hilo-netguard.exe");
    let (canon_netguard, plain_netguard) =
        validate_local_executable_path(&sibling_netguard, "hilo-netguard.exe")?;

    let client_signed = verify_authenticode_signature(&canon_client).is_ok();
    let netguard_signed = verify_authenticode_signature(&canon_netguard).is_ok();

    if matches!(
        rpc(pipe_path, &Request::Ping),
        Ok(Response {
            status: Status::UnauthorizedClient,
            ..
        })
    ) && !client_signed
    {
        return Err(
            "hilo-netguard is already running with ProductionSigned policy and rejected this unsigned build. Stop the HiloNetguard Windows service first or run a signed Hilo.exe."
                .into(),
        );
    }

    if client_signed && netguard_signed {
        let helper = spawn_elevated_uac(&plain_netguard, "--ensure-service")?;
        let raw = helper.as_raw_handle();
        // SAFETY: `helper` is a valid process handle owned for the duration of this wait.
        let waited = unsafe { WaitForSingleObject(raw, 30_000) };
        if waited != WAIT_OBJECT_0 {
            return Err("Timed out waiting for HiloNetguard service startup.".into());
        }
        let mut exit_code: u32 = 1;
        // SAFETY: `raw` is valid and `exit_code` is writable stack storage.
        let _ = unsafe { GetExitCodeProcess(raw, &mut exit_code) };
        if exit_code != 0 {
            return Err(format!(
                "HiloNetguard service startup failed (exit code {exit_code})."
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if ping(pipe_path) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(75));
        }
        return Err(
            "HiloNetguard service started, but its Named Pipe did not authorize Hilo.exe.".into(),
        );
    }

    #[cfg(debug_assertions)]
    {
        let valid_pipe = validate_pipe_argument(pipe_path)?;
        let pid = std::process::id();
        let (staged_netguard, staged_state_dir) = stage_dev_netguard_binary(&plain_netguard, pid)?;
        let args = format_dev_foreground_args(&valid_pipe, &staged_state_dir, &plain_client, pid)?;
        let daemon = spawn_elevated_uac(&staged_netguard, &args)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if ping(pipe_path) {
                return Ok(());
            }
            if let Some(code) = process_exit_code_if_exited(&daemon) {
                return Err(format!(
                    "hilo-netguard exited during startup (exit code {code})."
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("Timed out waiting for hilo-netguard to become ready.".into())
    }

    #[cfg(not(debug_assertions))]
    {
        Err(
            "Cannot start hilo-netguard: Hilo.exe and hilo-netguard.exe must carry a valid Authenticode signature."
                .into(),
        )
    }
}
