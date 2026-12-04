//! Synchronous Named Pipe client used by `sandbox-windows` (`hilo.exe`).
//!
//! Always opens the pipe with `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION` so the server can
//! verify the caller's PID and token identity without receiving impersonation privileges.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

use crate::protocol::{Request, Response, Status, RESPONSE_LEN};
use crate::win::wide_nul;

const CONNECT_RETRY_WINDOW: Duration = Duration::from_millis(1500);

fn open_pipe(pipe_path: &OsStr) -> io::Result<File> {
    let wide = wide_nul(pipe_path)?;
    let deadline = Instant::now() + CONNECT_RETRY_WINDOW;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
            .open(pipe_path)
        {
            Ok(file) => return Ok(file),
            Err(err)
                if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                // SAFETY: `wide` is a valid NUL-terminated pipe path.
                unsafe {
                    let _ = WaitNamedPipeW(wide.as_ptr(), 100);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// Sends one fixed 88-byte [`Request`] and decodes the 20-byte [`Response`].
pub fn rpc(pipe_path: &OsStr, request: &Request) -> io::Result<Response> {
    let frame = request
        .encode()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let mut pipe = open_pipe(pipe_path)?;
    pipe.write_all(&frame)?;
    pipe.flush()?;

    let mut reply_buf = [0u8; RESPONSE_LEN];
    pipe.read_exact(&mut reply_buf)?;
    Response::decode(&reply_buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// Returns `true` iff `hilo-netguard` is reachable at `pipe_path` and authorizes this process.
#[must_use]
pub fn ping(pipe_path: &OsStr) -> bool {
    matches!(
        rpc(pipe_path, &Request::Ping),
        Ok(Response {
            status: Status::Ok,
            ..
        })
    )
}

/// Active WFP + `LoopbackExempt` session guard owned by a running AppContainer. Dropping it
/// revokes the session via `CloseSession` before `DeleteAppContainerProfile`.
#[derive(Debug)]
pub struct NetguardSession {
    pipe_path: std::ffi::OsString,
    session_id: u64,
    closed: bool,
}

impl NetguardSession {
    /// Requests `hilo-netguard` to lock `sid_bytes` in dynamic WFP to `127.0.0.1:<port>` and
    /// add `sid_bytes` to `LoopbackExempt`. Fails closed before `CreateProcessW` on any error.
    pub fn open(pipe_path: &OsStr, sid_bytes: &[u8], port: u16) -> io::Result<Self> {
        let response = rpc(
            pipe_path,
            &Request::OpenAppContainerLoopback {
                port,
                sid: sid_bytes.to_vec(),
            },
        )?;
        match response.status {
            Status::Ok if response.session_id != 0 => Ok(Self {
                pipe_path: pipe_path.to_os_string(),
                session_id: response.session_id,
                closed: false,
            }),
            other => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "hilo-netguard refused loopback lock ({other:?}, win32={})",
                    response.win32_error
                ),
            )),
        }
    }

    #[must_use]
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Explicitly closes the session and returns whether `hilo-netguard` confirmed revocation.
    pub fn close(mut self) -> io::Result<()> {
        self.close_inner()
    }

    fn close_inner(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let resp = rpc(
            &self.pipe_path,
            &Request::CloseSession {
                session_id: self.session_id,
            },
        )?;
        if resp.status == Status::Ok || resp.status == Status::SessionNotFound {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "hilo-netguard CloseSession failed: {:?} (win32={})",
                resp.status, resp.win32_error
            )))
        }
    }
}

impl Drop for NetguardSession {
    fn drop(&mut self) {
        let _ = self.close_inner();
    }
}
