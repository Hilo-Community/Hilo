//! Windows Service Control Manager (`SCM`) integration for `HiloNetguard`.

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{NO_ERROR, WAIT_OBJECT_0};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForSingleObject, INFINITE,
};

use crate::loopback::{BackendError, RealFirewallBackend};
use crate::server::{NetguardConfig, NetguardServer};
use crate::verify_peer::PeerPolicy;
use crate::win::{check_bool, owned_handle, wide_nul};

pub const SERVICE_NAME: &str = "HiloNetguard";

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
    let backend = Arc::new(RealFirewallBackend::open(state_dir).map_err(format_backend_err)?);
    let mut server = NetguardServer::start(NetguardConfig {
        pipe_name: pipe_name.to_string(),
        peer_policy,
        backend,
    })
    .map_err(|e| format!("failed to start Named Pipe server on {pipe_name}: {e}"))?;

    // Wait until stdin closes or the process receives termination.
    let mut byte = [0u8; 1];
    let _ = std::io::Read::read(&mut std::io::stdin(), &mut byte);
    server.stop();
    Ok(())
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
