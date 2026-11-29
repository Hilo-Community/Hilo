//! Windows Service Control Manager (`SCM`) integration for `HiloNetguard`.

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, NO_ERROR, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, CreateServiceW, OpenSCManagerW, OpenServiceW,
    QueryServiceStatus, RegisterServiceCtrlHandlerExW, SetServiceStatus,
    StartServiceCtrlDispatcherW, StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_CREATE_SERVICE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CHANGE_CONFIG,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE,
    SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenProcess, SetEvent, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};

use crate::launcher::validate_local_executable_path;
use crate::loopback::{BackendError, RealFirewallBackend};
use crate::server::{NetguardConfig, NetguardServer};
use crate::verify_peer::{is_process_alive, verify_authenticode_signature, PeerPolicy};
use crate::win::{check_bool, last_win32_error, owned_handle, wide_nul};

pub const SERVICE_NAME: &str = "HiloNetguard";
const SERVICE_DISPLAY_NAME: &str = "Hilo Sandbox Network Guard";

struct ServiceContext {
    status_handle: SERVICE_STATUS_HANDLE,
    stop_event: OwnedHandle,
}

pub fn default_state_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Hilo").join("netguard")
}

/// Dispatches `HiloNetguard` under the Windows Service Control Manager (`LocalSystem`), strictly
/// enforcing [`PeerPolicy::ProductionSigned`].
pub fn run_windows_service() -> io::Result<()> {
    let mut name = wide_nul(OsStr::new(SERVICE_NAME))?;
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: `table` is terminated by a null entry and `name` outlives `StartServiceCtrlDispatcherW`.
    check_bool(unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) })
}

/// Runs `hilo-netguard` in foreground mode (used by elevated CI / administrative diagnostics).
pub fn run_foreground(
    pipe_name: &str,
    state_dir: &Path,
    peer_policy: PeerPolicy,
) -> Result<(), String> {
    run_foreground_watching_pid(pipe_name, state_dir, peer_policy, None)
}

/// Runs `hilo-netguard` in foreground mode, optionally bound to the lifetime of `watch_pid`.
pub fn run_foreground_watching_pid(
    pipe_name: &str,
    state_dir: &Path,
    peer_policy: PeerPolicy,
    watch_pid: Option<u32>,
) -> Result<(), String> {
    let watched_process = match watch_pid {
        Some(0 | 4) => return Err("refusing to watch invalid system PID".into()),
        Some(pid) => {
            // SAFETY: `pid` is non-zero; handle validity is checked immediately via `owned_handle`.
            let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            let handle = owned_handle(raw)
                .map_err(|e| format!("could not open watched Host process {pid}: {e}"))?;
            if !is_process_alive(&handle) {
                return Err(format!("watched Host process {pid} already exited"));
            }
            Some(handle)
        }
        None => None,
    };

    let backend = Arc::new(RealFirewallBackend::open(state_dir).map_err(format_backend_err)?);
    let mut server = NetguardServer::start(NetguardConfig {
        pipe_name: pipe_name.to_string(),
        peer_policy,
        backend,
    })
    .map_err(|e| format!("failed to start Named Pipe server on {pipe_name}: {e}"))?;

    if let Some(handle) = watched_process {
        let raw = handle.as_raw_handle();
        // SAFETY: `handle` is open with `PROCESS_SYNCHRONIZE` for the duration of this wait.
        let _ = unsafe { WaitForSingleObject(raw, INFINITE) };
    } else {
        // Wait until stdin closes or the process receives termination.
        let mut byte = [0u8; 1];
        let _ = std::io::Read::read(&mut std::io::stdin(), &mut byte);
    }
    server.stop();
    Ok(())
}

struct ScHandle(SC_HANDLE);

impl ScHandle {
    fn open(raw: SC_HANDLE, context: &str) -> Result<Self, String> {
        if raw.is_null() {
            Err(format!("{context} failed (win32={})", last_win32_error()))
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a valid open SCM/service handle owned uniquely by `Self`.
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

/// Installs (or updates) and starts the `HiloNetguard` Windows SCM service (`LocalSystem`).
/// Strictly requires `service_exe` to carry a valid offline Authenticode signature so an
/// unsigned executable can never be registered as a `LocalSystem` service.
pub fn ensure_windows_service_installed_and_running(service_exe: &Path) -> Result<(), String> {
    let (canonical, plain) = validate_local_executable_path(service_exe, "hilo-netguard.exe")?;
    verify_authenticode_signature(&canonical).map_err(|code| {
        format!(
            "refusing to register unsigned hilo-netguard.exe under Windows SCM (WinVerifyTrust=0x{code:08x})"
        )
    })?;

    let quoted_bin = format!("\"{}\"", plain.display());
    let wide_bin = wide_nul(OsStr::new(&quoted_bin)).map_err(|e| e.to_string())?;
    let wide_name = wide_nul(OsStr::new(SERVICE_NAME)).map_err(|e| e.to_string())?;
    let wide_display = wide_nul(OsStr::new(SERVICE_DISPLAY_NAME)).map_err(|e| e.to_string())?;

    // SAFETY: null machine/database opens the local `SERVICES_ACTIVE_DATABASE`.
    let raw_scm = unsafe {
        OpenSCManagerW(
            ptr::null(),
            ptr::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
        )
    };
    let scm = ScHandle::open(raw_scm, "OpenSCManagerW")?;

    // SAFETY: `scm.0` is valid and `wide_name` is NUL-terminated UTF-16.
    let raw_existing = unsafe {
        OpenServiceW(
            scm.0,
            wide_name.as_ptr(),
            SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS | SERVICE_START,
        )
    };
    let service = if !raw_existing.is_null() {
        let svc = ScHandle(raw_existing);
        // SAFETY: `svc.0` is open with `SERVICE_CHANGE_CONFIG` and `wide_bin`/`wide_display` are NUL-terminated.
        let changed = unsafe {
            ChangeServiceConfigW(
                svc.0,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                wide_bin.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                wide_display.as_ptr(),
            )
        };
        if changed == 0 {
            return Err(format!(
                "ChangeServiceConfigW failed (win32={})",
                last_win32_error()
            ));
        }
        svc
    } else {
        let err = last_win32_error();
        if err != ERROR_SERVICE_DOES_NOT_EXIST {
            return Err(format!("OpenServiceW failed (win32={err})"));
        }
        // SAFETY: `scm.0` has `SC_MANAGER_CREATE_SERVICE`; all string pointers are NUL-terminated.
        let raw_created = unsafe {
            CreateServiceW(
                scm.0,
                wide_name.as_ptr(),
                wide_display.as_ptr(),
                SERVICE_QUERY_STATUS | SERVICE_START,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                wide_bin.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
            )
        };
        let _ = SERVICE_NO_CHANGE;
        ScHandle::open(raw_created, "CreateServiceW")?
    };

    // SAFETY: `service.0` has `SERVICE_START`; zero service args passed.
    let started = unsafe { StartServiceW(service.0, 0, ptr::null()) };
    if started == 0 {
        let err = last_win32_error();
        if err != ERROR_SERVICE_ALREADY_RUNNING {
            return Err(format!("StartServiceW failed (win32={err})"));
        }
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut status: SERVICE_STATUS = SERVICE_STATUS {
            dwServiceType: 0,
            dwCurrentState: 0,
            dwControlsAccepted: 0,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: 0,
        };
        // SAFETY: `service.0` has `SERVICE_QUERY_STATUS` and `status` is valid stack memory.
        let queried = unsafe { QueryServiceStatus(service.0, &mut status) };
        if queried == 0 {
            return Err(format!(
                "QueryServiceStatus failed (win32={})",
                last_win32_error()
            ));
        }
        if status.dwCurrentState == SERVICE_RUNNING {
            return Ok(());
        }
        if status.dwCurrentState == SERVICE_STOPPED && status.dwWin32ExitCode != 0 {
            return Err(format!(
                "HiloNetguard service stopped during startup (win32={})",
                status.dwWin32ExitCode
            ));
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for HiloNetguard service to reach RUNNING state".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn format_backend_err(err: BackendError) -> String {
    match err {
        BackendError::Wfp(code) => format!("WFP initialization failed (win32=0x{code:08x})"),
        BackendError::LoopbackExempt(code) => {
            format!("LoopbackExempt initialization failed (win32=0x{code:08x})")
        }
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let Ok(stop_event) =
        // SAFETY: creating an anonymous manual-reset event (`bManualReset = 1`).
        owned_handle(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })
    else {
        return;
    };
    let Ok(name) = wide_nul(OsStr::new(SERVICE_NAME)) else {
        return;
    };
    let mut ctx = Box::new(ServiceContext {
        status_handle: ptr::null_mut(),
        stop_event,
    });
    let ctx_ptr: *mut ServiceContext = &mut *ctx;
    // SAFETY: `name` is NUL-terminated and `ctx_ptr` remains valid for the entire `service_main`.
    let status_handle = unsafe {
        RegisterServiceCtrlHandlerExW(
            name.as_ptr(),
            Some(service_ctrl_handler),
            ctx_ptr.cast::<c_void>(),
        )
    };
    if status_handle.is_null() {
        return;
    }
    ctx.status_handle = status_handle;
    report_status(status_handle, SERVICE_START_PENDING, 0, 15_000);

    let state_dir = default_state_dir();
    let backend = match RealFirewallBackend::open(&state_dir) {
        Ok(b) => Arc::new(b),
        Err(BackendError::Wfp(code) | BackendError::LoopbackExempt(code)) => {
            report_status(status_handle, SERVICE_STOPPED, code, 0);
            return;
        }
    };

    let mut server = match NetguardServer::start(NetguardConfig::production(backend)) {
        Ok(s) => s,
        Err(err) => {
            report_status(
                status_handle,
                SERVICE_STOPPED,
                err.raw_os_error().unwrap_or(1) as u32,
                0,
            );
            return;
        }
    };

    report_status(status_handle, SERVICE_RUNNING, 0, 0);
    // SAFETY: `ctx.stop_event` is open until `service_main` returns.
    let _ = unsafe { WaitForSingleObject(ctx.stop_event.as_raw_handle(), INFINITE) };
    let _ = WAIT_OBJECT_0;

    report_status(status_handle, SERVICE_STOP_PENDING, 0, 5_000);
    server.stop();
    report_status(status_handle, SERVICE_STOPPED, 0, 0);
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    context: *mut c_void,
) -> u32 {
    if context.is_null() {
        return NO_ERROR;
    }
    // SAFETY: `context` is `ctx_ptr` allocated in `service_main` and outlives all handler calls.
    let ctx = unsafe { &*(context.cast::<ServiceContext>()) };
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            // SAFETY: `ctx.stop_event` is a valid manual-reset event handle.
            unsafe {
                let _ = SetEvent(ctx.stop_event.as_raw_handle());
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => NO_ERROR,
    }
}

fn report_status(
    handle: SERVICE_STATUS_HANDLE,
    current_state: u32,
    win32_exit_code: u32,
    wait_hint: u32,
) {
    let controls = if current_state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: current_state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: win32_exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint,
    };
    // SAFETY: `handle` came from `RegisterServiceCtrlHandlerExW` and `status` is valid on stack.
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }
}
