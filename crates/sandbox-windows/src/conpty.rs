//! Isolated Windows `ConPTY` + `AppContainer` + `JobObject` launcher for one-shot interactive
//! CLI login flows (`LOT 14-E`).
//!
//! Strictly decoupled from [`crate::spawn`] (ACP stdio / `terminal/create`):
//! 1. **Zero user-token fallback**: the child process is unconditionally bound to a per-run
//!    zero-capability `AppContainer` SID (`PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`) and
//!    assigned while suspended to a kill-on-close `JobObject`.
//! 2. **Zero handle leakage to `conhost.exe` or the `AppContainer` child**:
//!    - Both `ConPTY` anonymous pipe pairs are created non-inheritable (`bInheritHandle = 0`),
//!      and `hilo.exe` closes the slave ends immediately after `CreatePseudoConsole`.
//!    - `CreateProcessW` uses `AttributeList::new(3)` combining `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`,
//!      `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`, and `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
//!      containing solely a 1-handle inert `\\.\NUL` sentinel closed immediately after spawn.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{
    LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenAppContainerSid, TokenIsAppContainer, SECURITY_ATTRIBUTES,
    SECURITY_CAPABILITIES, TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, OpenProcess, OpenProcessToken, ResumeThread, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    STARTUPINFOW,
};

use crate::process::{prepare_container, AttributeList, LaunchConfig, Process};
use crate::win::{check_bool, owned_handle};

/// Bounded buffer size on the non-inheritable anonymous pipes backing `ConPTY`.
const CONPTY_PIPE_BUFFER_BYTES: u32 = 64 * 1024;

/// Initial and resizable character-cell dimensions of a Windows `ConPTY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConPtySize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for ConPtySize {
    fn default() -> Self {
        Self {
            cols: 100,
            rows: 30,
        }
    }
}

impl ConPtySize {
    /// Converts `(cols, rows)` into a positive Win32 `COORD`, rejecting zero or `> i16::MAX`.
    pub fn to_coord(self) -> io::Result<COORD> {
        if self.cols == 0 || self.rows == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pseudoconsole dimensions must be non-zero",
            ));
        }
        let x = i16::try_from(self.cols).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pseudoconsole width exceeds i16::MAX",
            )
        })?;
        let y = i16::try_from(self.rows).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pseudoconsole height exceeds i16::MAX",
            )
        })?;
        Ok(COORD { X: x, Y: y })
    }
}

/// Thread-safe RAII owner of a Win32 `HPCON` (`CreatePseudoConsole` / `ResizePseudoConsole` /
/// `ClosePseudoConsole`), guaranteeing `ClosePseudoConsole` runs at most once and never races
/// with `resize`.
#[derive(Debug)]
pub struct PseudoConsole {
    inner: Mutex<Option<HPCON>>,
}

impl PseudoConsole {
    pub(crate) fn open(
        size: ConPtySize,
        pty_input: HANDLE,
        pty_output: HANDLE,
    ) -> io::Result<Self> {
        let coord = size.to_coord()?;
        let mut raw: HPCON = 0;
        // SAFETY: `pty_input` and `pty_output` are valid open pipe handles for the duration of
        // the call, and `raw` is a valid out-pointer.
        let hr = unsafe { CreatePseudoConsole(coord, pty_input, pty_output, 0, &mut raw) };
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        if raw == 0 {
            return Err(io::Error::other(
                "CreatePseudoConsole returned a null HPCON",
            ));
        }
        Ok(Self {
            inner: Mutex::new(Some(raw)),
        })
    }

    fn raw_handle(&self) -> io::Result<HPCON> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("pseudoconsole lock poisoned"))?;
        guard.ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "pseudoconsole is closed"))
    }

    /// Resizes the live pseudoconsole via `ResizePseudoConsole`.
    pub fn resize(&self, size: ConPtySize) -> io::Result<()> {
        let coord = size.to_coord()?;
        let guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("pseudoconsole lock poisoned"))?;
        let Some(hpc) = *guard else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "pseudoconsole is already closed",
            ));
        };
        // SAFETY: `hpc` remains open for the whole call while `guard` holds the lock.
        let hr = unsafe { ResizePseudoConsole(hpc, coord) };
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        Ok(())
    }

    /// Idempotently closes the pseudoconsole (`ClosePseudoConsole`), delivering EOF to readers.
    pub fn close(&self) {
        let hpc = match self.inner.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(hpc) = hpc {
            // SAFETY: `hpc` was returned by `CreatePseudoConsole` and `take()` guarantees
            // `ClosePseudoConsole` is called at most once across all threads and `Drop`.
            unsafe { ClosePseudoConsole(hpc) };
        }
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        self.close();
    }
}

/// Non-inheritable anonymous pipe pair (`(read_end, write_end)`). Neither handle can be
/// inherited by `conhost.exe` or any child process.
fn private_pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 0,
    };
    let (mut read, mut write) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: both out-pointers are valid and `attributes` outlives the call.
    check_bool(unsafe {
        CreatePipe(&mut read, &mut write, &attributes, CONPTY_PIPE_BUFFER_BYTES)
    })?;
    Ok((owned_handle(read)?, owned_handle(write)?))
}

/// Opens an inert read-only handle to `\\.\NUL` marked inheritable solely so that
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` enforces a non-empty explicit handle whitelist on
/// `CreateProcessW(..., bInheritHandles = 1, ...)`, blocking inheritance of every other handle
/// in `hilo.exe`. Closed in `hilo.exe` immediately after `CreateProcessW`.
fn inheritable_nul_sentinel() -> io::Result<OwnedHandle> {
    let file = OpenOptions::new().read(true).open(r"\\.\NUL")?;
    let handle = OwnedHandle::from(file);
    let raw = handle.as_raw_handle();
    // SAFETY: `raw` is a live open handle to `\\.\NUL` owned exclusively by `handle`.
    check_bool(unsafe { SetHandleInformation(raw, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    Ok(handle)
}

/// Type-level witness proving `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` was registered with an
/// explicit non-empty whitelist before `CreateProcessW(..., bInheritHandles = 1, ...)`.
struct ExplicitHandleWhitelist<'a> {
    _handles: &'a [HANDLE; 1],
}

/// Result of launching an interactive one-shot CLI inside `ConPTY` + `AppContainer` + `JobObject`.
#[derive(Debug)]
pub struct SpawnedConPty {
    /// Supervised `AppContainer` process tree bound to its `JobObject`, ACL journal, and SID.
    pub process: Process,
    /// Shared `HPCON` handle for resizing and deterministic EOF teardown.
    pub pty: Arc<PseudoConsole>,
    /// Host write end of the `ConPTY` input pipe (non-inheritable).
    pub stdin: File,
    /// Host read end of the `ConPTY` output pipe (non-inheritable).
    pub stdout: File,
}

/// Launches `config.program` inside a zero-capability `AppContainer`
/// (`PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`), attached to a fresh `ConPTY`
/// (`CreatePseudoConsole` + `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`), with a strict 1-handle
/// `\\.\NUL` whitelist (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), suspended assignment to `JobObject`
/// (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), and zero user-token fallback.
pub fn spawn_conpty(config: &LaunchConfig, size: ConPtySize) -> io::Result<SpawnedConPty> {
    let mut prepared = prepare_container(config)?;

    let (pty_in_read, host_in_write) = private_pipe()?;
    let (host_out_read, pty_out_write) = private_pipe()?;
    let pty = Arc::new(PseudoConsole::open(
        size,
        pty_in_read.as_raw_handle(),
        pty_out_write.as_raw_handle(),
    )?);
    let hpc_raw = pty.raw_handle()?;
    // Close slave ends in `hilo.exe` immediately; `conhost.exe` holds its own duplicated copies.
    drop(pty_in_read);
    drop(pty_out_write);

    let nul_sentinel = inheritable_nul_sentinel()?;
    let whitelist: [HANDLE; 1] = [nul_sentinel.as_raw_handle()];
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: prepared.sid.as_ptr(),
        Capabilities: ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };
    let mut attributes = AttributeList::new(3)?;
    // SAFETY: `hpc_raw` is owned by `pty`, which outlives `CreateProcessW`.
    unsafe { attributes.set_pseudoconsole(hpc_raw)? };
    // SAFETY: `capabilities` outlives `CreateProcessW` and references the live `AppContainer` SID.
    unsafe { attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)? };
    // SAFETY: `whitelist` is a local 1-handle array whose `nul_sentinel` handle stays live and
    // unmoved until after `CreateProcessW` returns; ONLY this inert `NUL` handle is inherited.
    unsafe { attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &whitelist)? };
    let _witness = ExplicitHandleWhitelist {
        _handles: &whitelist,
    };

    // `STARTF_USESTDHANDLES` with null standard handles forces `CreateProcessInternalW` + `ConDrv`
    // to bind the child's standard streams to `ConPTY` rather than copying the Host's std handles.
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: mem::size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: ptr::null_mut(),
            hStdOutput: ptr::null_mut(),
            hStdError: ptr::null_mut(),
            ..STARTUPINFOW::default()
        },
        lpAttributeList: attributes.as_mut_ptr(),
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: `program`, `cwd` and writable `command_line` are NUL-terminated; `environment` is
    // a complete double-NUL-terminated UTF-16 block (`CREATE_UNICODE_ENVIRONMENT`); `startup` is
    // a `STARTUPINFOEXW` (`EXTENDED_STARTUPINFO_PRESENT`) whose 3-attribute list (`PSEUDOCONSOLE`,
    // `SECURITY_CAPABILITIES`, `HANDLE_LIST`) outlives the call; `CREATE_SUSPENDED` prevents any
    // instruction from running before `JobObject` assignment.
    check_bool(unsafe {
        CreateProcessW(
            prepared.program.as_ptr(),
            prepared.command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            prepared.environment.as_ptr().cast(),
            prepared.cwd.as_ptr(),
            ptr::from_ref(&startup).cast::<STARTUPINFOW>(),
            &mut info,
        )
    })?;
    let handle = owned_handle(info.hProcess);
    let thread = owned_handle(info.hThread);
    // Drop the Host's copy of the `NUL` sentinel immediately after process creation.
    drop(nul_sentinel);

    let process =
        Process::new_supervised(handle?, info.dwProcessId, prepared.job, prepared.changes);
    // From here, any error drops `process`, killing the suspended child, revoking ACLs and
    // deleting the AppContainer profile.
    let thread = thread?;
    process.assign_to_job()?;
    let raw_thread = thread.as_raw_handle();
    // SAFETY: `raw_thread` is the live primary thread of the suspended `AppContainer` process.
    let prev_suspend_count = unsafe { ResumeThread(raw_thread) };
    if prev_suspend_count == u32::MAX {
        return Err(io::Error::last_os_error());
    }

    Ok(SpawnedConPty {
        process,
        pty,
        stdin: File::from(host_in_write),
        stdout: File::from(host_out_read),
    })
}

/// Marks `file`'s OS handle inheritable (`HANDLE_FLAG_INHERIT`) so security tests can plant an
/// inheritable Host canary handle and prove `spawn_conpty` never leaks it into `conhost.exe` or
/// the `AppContainer` child.
pub fn mark_handle_inheritable(file: &File) -> io::Result<()> {
    let raw = file.as_raw_handle();
    // SAFETY: `raw` is a live open handle borrowed from `file` for the duration of the call.
    check_bool(unsafe { SetHandleInformation(raw, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })
}

/// Queries the kernel access token of live process `pid` and returns `Ok(Some("S-1-15-2-..."))`
/// if and only if `TokenIsAppContainer != 0`, or `Ok(None)` if `pid` runs under a non-AppContainer
/// token (used by security tests to prove zero user-token fallback).
pub fn process_appcontainer_sid_string(pid: u32) -> io::Result<Option<String>> {
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` and `bInheritHandle = 0`
    // has no memory aliasing preconditions.
    let raw_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let proc = owned_handle(raw_proc)?;

    let mut raw_token: HANDLE = ptr::null_mut();
    let proc_handle = proc.as_raw_handle();
    // SAFETY: `proc_handle` is live for the call and `raw_token` is a valid out-pointer.
    check_bool(unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut raw_token) })?;
    let token = owned_handle(raw_token)?;
    let token_handle = token.as_raw_handle();

    let mut is_ac: u32 = 0;
    let mut ret_len: u32 = 0;
    // SAFETY: `token_handle` is live and `is_ac` provides `sizeof::<u32>()` writable bytes.
    check_bool(unsafe {
        GetTokenInformation(
            token_handle,
            TokenIsAppContainer,
            ptr::from_mut(&mut is_ac).cast::<c_void>(),
            mem::size_of::<u32>() as u32,
            &mut ret_len,
        )
    })?;
    if is_ac == 0 {
        return Ok(None);
    }

    let mut sid_len: u32 = 0;
    // SAFETY: querying required buffer size for `TokenAppContainerSid` with a null buffer.
    let _ = unsafe {
        GetTokenInformation(
            token_handle,
            TokenAppContainerSid,
            ptr::null_mut(),
            0,
            &mut sid_len,
        )
    };
    if (sid_len as usize) < mem::size_of::<TOKEN_APPCONTAINER_INFORMATION>() {
        return Err(io::Error::last_os_error());
    }
    let words = (sid_len as usize).div_ceil(mem::size_of::<u64>()).max(1);
    let mut buf = vec![0u64; words];
    // SAFETY: `buf` is 8-byte aligned and holds at least `sid_len` writable bytes.
    check_bool(unsafe {
        GetTokenInformation(
            token_handle,
            TokenAppContainerSid,
            buf.as_mut_ptr().cast::<c_void>(),
            sid_len,
            &mut sid_len,
        )
    })?;

    let info_ptr = buf.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>();
    // SAFETY: `GetTokenInformation` populated `TOKEN_APPCONTAINER_INFORMATION` at the start of `buf`.
    let info = unsafe { ptr::read_unaligned(info_ptr) };
    if info.TokenAppContainer.is_null() {
        return Ok(None);
    }

    let mut sid_wstr: *mut u16 = ptr::null_mut();
    // SAFETY: `info.TokenAppContainer` points into `buf` (still alive) and `sid_wstr` is freed via `LocalFree`.
    check_bool(unsafe { ConvertSidToStringSidW(info.TokenAppContainer, &mut sid_wstr) })?;
    struct FreeLocal(*mut c_void);
    impl Drop for FreeLocal {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertSidToStringSidW`.
                unsafe { LocalFree(self.0) };
            }
        }
    }
    let _guard = FreeLocal(sid_wstr.cast());
    if sid_wstr.is_null() {
        return Err(io::Error::other("ConvertSidToStringSidW returned null"));
    }

    let mut len = 0usize;
    loop {
        // SAFETY: `sid_wstr` is NUL-terminated and `len` has not yet passed the terminator.
        let unit_ptr = unsafe { sid_wstr.add(len) };
        // SAFETY: `unit_ptr` points inside the allocation owned by `_guard`.
        let unit = unsafe { *unit_ptr };
        if unit == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: `sid_wstr` points to `len` initialized UTF-16 code units owned by `_guard`.
    let units = unsafe { std::slice::from_raw_parts(sid_wstr, len) };
    Ok(Some(String::from_utf16_lossy(units)))
}
