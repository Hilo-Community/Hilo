//! Hardened Named Pipe server (`\\.\pipe\hilo-netguard-v1`) + `SYNCHRONIZE` PID crash watcher.

use std::collections::BTreeMap;
use std::ffi::{c_void, OsStr};
use std::io;
use std::mem;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcessToken, SetEvent, WaitForMultipleObjects, INFINITE,
};

use crate::loopback::{BackendError, BackendLease, FirewallBackend};
use crate::protocol::{Request, Response, Status, DEFAULT_PIPE_NAME, REQUEST_LEN, RESPONSE_LEN};
use crate::tcp_owner::verify_loopback_listener_owned_by_pid;
use crate::verify_peer::{verify_named_pipe_client, PeerPolicy};
use crate::win::{check_bool, last_win32_error, owned_handle, wide_nul, LocalMemory, OwnedSid};

/// Maximum concurrent sessions across all `hilo.exe` instances.
pub const MAX_ACTIVE_SESSIONS: usize = 64;
const PIPE_WORKER_COUNT: usize = 4;
const PIPE_BUFFER_BYTES: u32 = 256;

/// Client read/write rights on the Named Pipe explicitly OMITTING `0x0004`
/// (`FILE_APPEND_DATA == FILE_CREATE_PIPE_INSTANCE`) so unprivileged callers can never spawn a
/// rogue secondary pipe instance.
pub const PIPE_CLIENT_ACCESS_MASK_HEX: &str = "0x12019b";

/// Builds the hardened SDDL string for the `hilo-netguard` Named Pipe:
/// - Explicit `DENY` for all AppContainers (`AC`, `S-1-15-2-2`) and Anonymous (`AN`)
/// - `GA` for `LocalSystem` (`SY`), `Administrators` (`BA`), and the server's own SID (`owner_sid`)
/// - Read/write without `FILE_CREATE_PIPE_INSTANCE` (`0x12019b`) for `Authenticated Users` (`AU`)
pub fn pipe_sddl_for_server_sid(server_user_sid: &str) -> String {
    let extra_owner = if server_user_sid.eq_ignore_ascii_case("S-1-5-18") {
        String::new()
    } else {
        format!("(A;;GA;;;{server_user_sid})")
    };
    format!(
        "D:P(D;;GA;;;AC)(D;;GA;;;S-1-15-2-2)(D;;GA;;;AN)(A;;GA;;;SY)(A;;GA;;;BA){extra_owner}(A;;{PIPE_CLIENT_ACCESS_MASK_HEX};;;AU)"
    )
}

fn current_process_sid_string() -> io::Result<String> {
    // SAFETY: `GetCurrentProcess` returns the pseudo-handle for this process.
    let proc_handle = unsafe { GetCurrentProcess() };
    let mut raw_token: *mut c_void = ptr::null_mut();
    // SAFETY: `proc_handle` is valid and `raw_token` is a valid out-pointer.
    check_bool(unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut raw_token) })?;
    let token = owned_handle(raw_token)?;

    let mut needed: u32 = 0;
    // SAFETY: sizing query with null output pointer.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if (needed as usize) < mem::size_of::<TOKEN_USER>() {
        return Err(io::Error::last_os_error());
    }
    let words = (needed as usize).div_ceil(mem::size_of::<u64>()).max(1);
    let mut buf = vec![0u64; words];
    // SAFETY: `buf` is 8-byte aligned and has at least `needed` writable bytes.
    check_bool(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    })?;
    // SAFETY: `buf` is 8-aligned and holds a valid `TOKEN_USER`.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut str_ptr: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` is valid inside `buf` and `str_ptr` is freed via `LocalFree`.
    check_bool(unsafe { ConvertSidToStringSidW(sid, &mut str_ptr) })?;
    let _free = LocalMemory(str_ptr.cast());
    let mut len = 0usize;
    while len < 256 {
        // SAFETY: `ConvertSidToStringSidW` returned a NUL-terminated UTF-16 buffer.
        let ch_ptr = unsafe { str_ptr.add(len) };
        // SAFETY: `ch_ptr` points at or before the terminating NUL of `str_ptr`.
        if unsafe { *ch_ptr } == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: `str_ptr` has `len` valid `u16` elements.
    let slice = unsafe { std::slice::from_raw_parts(str_ptr, len) };
    Ok(String::from_utf16_lossy(slice))
}

struct ActiveSession {
    owner_pid: u32,
    lease: BackendLease,
}

struct ServerShared {
    pipe_name: String,
    peer_policy: PeerPolicy,
    backend: Arc<dyn FirewallBackend>,
    stop: AtomicBool,
    stop_event: OwnedHandle,
    next_session_id: AtomicU64,
    sessions: Mutex<BTreeMap<u64, ActiveSession>>,
    watched_pids: Mutex<Vec<u32>>,
}

impl ServerShared {
    fn handle_frame(self: &Arc<Self>, pipe: HANDLE, frame: &[u8]) -> Response {
        let verified = match verify_named_pipe_client(pipe, &self.peer_policy) {
            Ok(client) => client,
            Err(win32) => return Response::err(Status::UnauthorizedClient, win32),
        };

        let request = match Request::decode(frame) {
            Ok(req) => req,
            Err(_) => return Response::err(Status::BadRequest, 0),
        };

        match request {
            Request::Ping => Response::ok(0),
            Request::OpenAppContainerLoopback { port, sid } => {
                let owned_sid = match OwnedSid::from_specific_appcontainer_bytes(&sid) {
                    Ok(s) => s,
                    Err(win32) => return Response::err(Status::InvalidSid, win32),
                };

                if let Err(win32) = verify_loopback_listener_owned_by_pid(
                    port,
                    verified.pid,
                    &verified.process_handle,
                ) {
                    return Response::err(Status::PortNotOwnedByCaller, win32);
                }

                {
                    let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if sessions.len() >= MAX_ACTIVE_SESSIONS {
                        return Response::err(Status::ResourceExhausted, 0);
                    }
                }

                let lease = match self.backend.lock_and_enable_loopback(owned_sid, port) {
                    Ok(lease) => lease,
                    Err(BackendError::Wfp(err)) => return Response::err(Status::WfpError, err),
                    Err(BackendError::LoopbackExempt(err)) => {
                        return Response::err(Status::LoopbackExemptError, err)
                    }
                };

                let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
                {
                    let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    sessions.insert(
                        session_id,
                        ActiveSession {
                            owner_pid: verified.pid,
                            lease,
                        },
                    );
                }
                self.ensure_pid_watcher(verified.pid, verified.process_handle);
                Response::ok(session_id)
            }
            Request::CloseSession { session_id } => {
                let removed = {
                    let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    match sessions.get(&session_id) {
                        Some(entry) if entry.owner_pid != verified.pid => {
                            return Response::err(Status::UnauthorizedClient, 5);
                        }
                        Some(_) => sessions.remove(&session_id),
                        None => None,
                    }
                };
                let Some(active) = removed else {
                    return Response::err(Status::SessionNotFound, 0);
                };
                match self.backend.revoke(&active.lease) {
                    Ok(()) => Response::ok(0),
                    Err(BackendError::Wfp(err)) => Response::err(Status::WfpError, err),
                    Err(BackendError::LoopbackExempt(err)) => {
                        Response::err(Status::LoopbackExemptError, err)
                    }
                }
            }
        }
    }

    fn ensure_pid_watcher(self: &Arc<Self>, pid: u32, process_handle: OwnedHandle) {
        {
            let mut watched = self.watched_pids.lock().unwrap_or_else(|e| e.into_inner());
            if watched.contains(&pid) {
                return;
            }
            watched.push(pid);
        }
        let shared = Arc::clone(self);
        thread::spawn(move || {
            let handles: [HANDLE; 2] = [
                process_handle.as_raw_handle(),
                shared.stop_event.as_raw_handle(),
            ];
            // SAFETY: both `process_handle` (`SYNCHRONIZE`) and `shared.stop_event` stay alive
            // for the entire `WaitForMultipleObjects` call.
            let waited = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
            if waited == WAIT_OBJECT_0 {
                // Calling `hilo.exe` exited or crashed (`TerminateProcess`): immediately revoke
                // every WFP rule and LoopbackExempt entry owned by `pid`.
                shared.revoke_all_for_pid(pid);
            }
            let mut watched = shared
                .watched_pids
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            watched.retain(|&p| p != pid);
        });
    }

    fn revoke_all_for_pid(&self, pid: u32) {
        let drained: Vec<ActiveSession> = {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<u64> = sessions
                .iter()
                .filter_map(|(&id, s)| (s.owner_pid == pid).then_some(id))
                .collect();
            ids.into_iter()
                .filter_map(|id| sessions.remove(&id))
                .collect()
        };
        for session in drained {
            let _ = self.backend.revoke(&session.lease);
        }
    }

    fn revoke_all(&self) {
        let drained: Vec<ActiveSession> = {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *sessions).into_values().collect()
        };
        for session in drained {
            let _ = self.backend.revoke(&session.lease);
        }
    }
}

/// Configuration for [`NetguardServer`].
pub struct NetguardConfig {
    pub pipe_name: String,
    pub peer_policy: PeerPolicy,
    pub backend: Arc<dyn FirewallBackend>,
}

impl NetguardConfig {
    #[must_use]
    pub fn production(backend: Arc<dyn FirewallBackend>) -> Self {
        Self {
            pipe_name: DEFAULT_PIPE_NAME.to_string(),
            peer_policy: PeerPolicy::ProductionSigned,
            backend,
        }
    }
}

/// Running Named Pipe server instance; stopping or dropping it cleanly shuts down all workers
/// and revokes every remaining WFP / `LoopbackExempt` lease.
pub struct NetguardServer {
    shared: Arc<ServerShared>,
    workers: Vec<JoinHandle<()>>,
}

impl NetguardServer {
    pub fn start(config: NetguardConfig) -> io::Result<Self> {
        let sid_str = current_process_sid_string()?;
        let sddl = wide_nul(OsStr::new(&pipe_sddl_for_server_sid(&sid_str)))?;
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated UTF-16; `sd` is freed via `LocalFree` (`_sd_guard`).
        check_bool(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        })?;
        let _sd_guard = LocalMemory(sd);

        let sa = SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let wide_pipe = wide_nul(OsStr::new(&config.pipe_name))?;

        let mut pipe_handles = Vec::with_capacity(PIPE_WORKER_COUNT);
        for index in 0..PIPE_WORKER_COUNT {
            let mut open_mode = PIPE_ACCESS_DUPLEX;
            if index == 0 {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE | WRITE_DAC | WRITE_OWNER;
            }
            // SAFETY: `wide_pipe` and `sa` (`_sd_guard`) are valid for the duration of the call.
            let raw_pipe = unsafe {
                CreateNamedPipeW(
                    wide_pipe.as_ptr(),
                    open_mode,
                    PIPE_TYPE_MESSAGE
                        | PIPE_READMODE_MESSAGE
                        | PIPE_WAIT
                        | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_WORKER_COUNT as u32,
                    PIPE_BUFFER_BYTES,
                    PIPE_BUFFER_BYTES,
                    2_000,
                    &sa,
                )
            };
            pipe_handles.push(owned_handle(raw_pipe)?);
        }

        // Manual-reset stop event signalled when the server shuts down.
        // SAFETY: anonymous manual-reset event (`bManualReset = 1, bInitialState = 0`).
        let stop_event = owned_handle(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })?;

        let shared = Arc::new(ServerShared {
            pipe_name: config.pipe_name,
            peer_policy: config.peer_policy,
            backend: config.backend,
            stop: AtomicBool::new(false),
            stop_event,
            next_session_id: AtomicU64::new(1),
            sessions: Mutex::new(BTreeMap::new()),
            watched_pids: Mutex::new(Vec::new()),
        });

        let mut workers = Vec::with_capacity(pipe_handles.len());
        for pipe in pipe_handles {
            let worker_shared = Arc::clone(&shared);
            workers.push(thread::spawn(move || worker_loop(pipe, &worker_shared)));
        }

        Ok(Self { shared, workers })
    }

    #[must_use]
    pub fn pipe_name(&self) -> &str {
        &self.shared.pipe_name
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn stop(&mut self) {
        if self.shared.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // SAFETY: `self.shared.stop_event` is a live manual-reset event handle.
        unsafe {
            let _ = SetEvent(self.shared.stop_event.as_raw_handle());
        }
        // Wake each blocking `ConnectNamedPipe` worker cleanly.
        for _ in 0..self.workers.len() {
            let _ = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
                .open(&self.shared.pipe_name);
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
        self.shared.revoke_all();
    }
}

impl Drop for NetguardServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(pipe: OwnedHandle, shared: &Arc<ServerShared>) {
    let raw = pipe.as_raw_handle();
    while !shared.stop.load(Ordering::SeqCst) {
        // SAFETY: `raw` is a valid server Named Pipe handle owned exclusively by this thread.
        let connected = unsafe { ConnectNamedPipe(raw, ptr::null_mut()) };
        if connected == 0 {
            let err = last_win32_error();
            if err != ERROR_PIPE_CONNECTED {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                continue;
            }
        }
        if shared.stop.load(Ordering::SeqCst) {
            // SAFETY: disconnecting before exit.
            unsafe {
                let _ = DisconnectNamedPipe(raw);
            }
            break;
        }

        let mut req_buf = [0u8; REQUEST_LEN + 1];
        let mut bytes_read: u32 = 0;
        // Read up to `REQUEST_LEN + 1` in message mode so oversized messages are caught (`!= 88`).
        // SAFETY: `raw` is connected and `req_buf` has `REQUEST_LEN + 1` writable bytes.
        let read_ok = unsafe {
            ReadFile(
                raw,
                req_buf.as_mut_ptr().cast(),
                (REQUEST_LEN + 1) as u32,
                &mut bytes_read,
                ptr::null_mut(),
            )
        };
        if read_ok != 0 && bytes_read > 0 {
            let reply = shared.handle_frame(raw, &req_buf[..bytes_read as usize]);
            let encoded = reply.encode();
            let mut written: u32 = 0;
            // SAFETY: `raw` is connected and `encoded` is `RESPONSE_LEN` readable bytes.
            let _ = unsafe {
                WriteFile(
                    raw,
                    encoded.as_ptr().cast(),
                    RESPONSE_LEN as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            // SAFETY: flushing reply before disconnecting client.
            let _ = unsafe { FlushFileBuffers(raw) };
        } else {
            let err = last_win32_error();
            let _ = err == ERROR_BROKEN_PIPE || err == ERROR_NO_DATA;
        }

        // SAFETY: disconnecting current client so the pipe instance can accept the next RPC.
        unsafe {
            let _ = DisconnectNamedPipe(raw);
        }
    }
}
