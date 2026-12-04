//! Client process verification on a connected Named Pipe handle:
//! 1. `GetNamedPipeClientProcessId`
//! 2. `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)` held across the session
//! 3. Non-AppContainer + at least Medium Integrity token check
//! 4. `QueryFullProcessImageNameW` + Authenticode `WinVerifyTrust` (`PeerPolicy`)

use std::ffi::{c_void, OsStr};
use std::mem;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BAD_PATHNAME, INVALID_HANDLE_VALUE, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows_sys::Win32::Security::WinTrust::{
    WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_DISABLE_MD2_MD4,
    WTD_REVOKE_NONE, WTD_SAFER_FLAG, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TokenIsAppContainer, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::SystemServices::SECURITY_MANDATORY_MEDIUM_RID;
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

use crate::win::{last_win32_error, owned_handle, wide_nul};

/// Policy governing which client executable may open loopback sessions through `hilo-netguard`.
#[derive(Debug, Clone)]
pub enum PeerPolicy {
    /// Production SCM policy: executable filename must be `hilo.exe` (case-insensitive, matching
    /// `apps/desktop-tauri/src-tauri` binary `Hilo.exe`), outside `%TEMP%` and UNC shares, with a
    /// valid Authenticode signature verified offline via `WinVerifyTrust`.
    ProductionSigned,
    /// Signed E2E test policy: exact canonical executable path + valid Authenticode signature.
    SignedExecutable { allowed_image_path: PathBuf },
    /// Local unprivileged test policy (never enabled under SCM): exact canonical executable path.
    PinnedExecutable { allowed_image_path: PathBuf },
}

/// Verified caller identity with a retained `SYNCHRONIZE` process handle preventing PID reuse.
#[derive(Debug)]
pub struct VerifiedClient {
    pub pid: u32,
    pub process_handle: OwnedHandle,
    pub image_path: PathBuf,
}

/// Returns `true` iff `process` has not exited yet (`WaitForSingleObject(0) == WAIT_TIMEOUT`).
#[must_use]
pub fn is_process_alive(process: &OwnedHandle) -> bool {
    // SAFETY: `process` is a valid open handle with `PROCESS_SYNCHRONIZE`.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

/// Verifies the client connected to `pipe_handle` and returns its retained `SYNCHRONIZE` handle.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn verify_named_pipe_client(
    pipe_handle: RawHandle,
    policy: &PeerPolicy,
) -> Result<VerifiedClient, WIN32_ERROR> {
    if pipe_handle.is_null() || pipe_handle == INVALID_HANDLE_VALUE {
        return Err(ERROR_ACCESS_DENIED);
    }
    let mut pid: u32 = 0;
    // SAFETY: `pipe_handle` is a live connected server pipe handle and `pid` is a valid out-ptr.
    if unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut pid) } == 0 {
        return Err(last_win32_error());
    }
    if pid == 0 || pid == 4 {
        return Err(ERROR_ACCESS_DENIED);
    }

    // Open immediately with `SYNCHRONIZE` so we bind all subsequent checks to this exact EPROCESS.
    // SAFETY: `pid` is non-zero; handle failure is checked immediately via `owned_handle`.
    let raw_proc = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    let process_handle = owned_handle(raw_proc).map_err(|_| last_win32_error())?;
    if !is_process_alive(&process_handle) {
        return Err(ERROR_ACCESS_DENIED);
    }

    verify_non_sandboxed_medium_token(&process_handle)?;
    let image_path = query_canonical_process_image(&process_handle)?;
    enforce_peer_policy(&image_path, policy)?;

    if !is_process_alive(&process_handle) {
        return Err(ERROR_ACCESS_DENIED);
    }
    Ok(VerifiedClient {
        pid,
        process_handle,
        image_path,
    })
}

fn verify_non_sandboxed_medium_token(process: &OwnedHandle) -> Result<(), WIN32_ERROR> {
    let mut raw_token: *mut c_void = ptr::null_mut();
    // SAFETY: `process` holds `PROCESS_QUERY_LIMITED_INFORMATION` and `raw_token` is valid.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(last_win32_error());
    }
    let token = owned_handle(raw_token).map_err(|_| last_win32_error())?;

    let mut is_app_container: u32 = 1;
    let mut returned: u32 = 0;
    // SAFETY: `token` is open with `TOKEN_QUERY`; `is_app_container` is 4 writable bytes.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIsAppContainer,
            ptr::from_mut(&mut is_app_container).cast(),
            mem::size_of::<u32>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(last_win32_error());
    }
    if is_app_container != 0 {
        return Err(ERROR_ACCESS_DENIED);
    }

    let mut needed: u32 = 0;
    // SAFETY: sizing query with null buffer.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed < mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 {
        return Err(ERROR_ACCESS_DENIED);
    }
    let words = (needed as usize).div_ceil(mem::size_of::<u64>()).max(1);
    let mut buf = vec![0u64; words];
    // SAFETY: `buf` is 8-byte aligned and has at least `needed` writable bytes.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(last_win32_error());
    }
    // SAFETY: `GetTokenInformation(TokenIntegrityLevel)` populated a valid `TOKEN_MANDATORY_LABEL` in 8-aligned `buf`.
    let label_sid = unsafe { (*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
    if label_sid.is_null() {
        return Err(ERROR_ACCESS_DENIED);
    }
    // SAFETY: `label_sid` is a valid SID inside `buf`; its last sub-authority is the integrity RID.
    let count_ptr = unsafe { GetSidSubAuthorityCount(label_sid) };
    // SAFETY: `count_ptr` points to a valid `u8` inside `label_sid`.
    let count = unsafe { ptr::read_unaligned(count_ptr) };
    if count == 0 {
        return Err(ERROR_ACCESS_DENIED);
    }
    // SAFETY: `count >= 1`, so `count - 1` is in bounds.
    let rid_ptr = unsafe { GetSidSubAuthority(label_sid, u32::from(count - 1)) };
    // SAFETY: `rid_ptr` points to 4 valid bytes inside `label_sid`.
    let integrity_rid = unsafe { ptr::read_unaligned(rid_ptr) };
    if integrity_rid < SECURITY_MANDATORY_MEDIUM_RID as u32 {
        return Err(ERROR_ACCESS_DENIED);
    }
    Ok(())
}

fn query_canonical_process_image(process: &OwnedHandle) -> Result<PathBuf, WIN32_ERROR> {
    let mut cap: u32 = 1024;
    let mut buf = vec![0u16; cap as usize];
    // SAFETY: `process` has `PROCESS_QUERY_LIMITED_INFORMATION`; `buf` has `cap` `u16` elements.
    if unsafe { QueryFullProcessImageNameW(process.as_raw_handle(), 0, buf.as_mut_ptr(), &mut cap) }
        == 0
    {
        return Err(last_win32_error());
    }
    let raw_path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..cap as usize]));
    // Reject remote UNC paths (`\\server\share\...`) before touching the filesystem.
    if raw_path.to_string_lossy().starts_with(r"\\")
        && !raw_path.to_string_lossy().starts_with(r"\\?\")
    {
        return Err(ERROR_BAD_PATHNAME);
    }
    std::fs::canonicalize(&raw_path).map_err(|_| ERROR_BAD_PATHNAME)
}

pub fn enforce_peer_policy(canonical_image: &Path, policy: &PeerPolicy) -> Result<(), WIN32_ERROR> {
    let text = canonical_image.to_string_lossy();
    if text.starts_with(r"\\?\UNC\") {
        return Err(ERROR_BAD_PATHNAME);
    }
    match policy {
        PeerPolicy::ProductionSigned => {
            let name_ok = canonical_image
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("hilo.exe"));
            if !name_ok {
                return Err(ERROR_ACCESS_DENIED);
            }
            if let Ok(temp) = std::env::temp_dir().canonicalize() {
                if canonical_image.starts_with(&temp) {
                    return Err(ERROR_ACCESS_DENIED);
                }
            }
            verify_authenticode_signature(canonical_image)
        }
        PeerPolicy::SignedExecutable { allowed_image_path } => {
            let expected =
                std::fs::canonicalize(allowed_image_path).map_err(|_| ERROR_BAD_PATHNAME)?;
            if canonical_image != expected {
                return Err(ERROR_ACCESS_DENIED);
            }
            verify_authenticode_signature(canonical_image)
        }
        PeerPolicy::PinnedExecutable { allowed_image_path } => {
            let expected =
                std::fs::canonicalize(allowed_image_path).map_err(|_| ERROR_BAD_PATHNAME)?;
            if canonical_image != expected {
                return Err(ERROR_ACCESS_DENIED);
            }
            Ok(())
        }
    }
}

/// Verifies the Authenticode signature of `executable` offline via `WinVerifyTrust` (never making
/// outbound network requests).
pub fn verify_authenticode_signature(executable: &Path) -> Result<(), WIN32_ERROR> {
    let wide = wide_nul(executable.as_os_str()).map_err(|_| ERROR_BAD_PATHNAME)?;
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: ptr::null_mut(),
        pgKnownSubject: ptr::null_mut(),
    };
    let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut data = WINTRUST_DATA {
        cbStruct: mem::size_of::<WINTRUST_DATA>() as u32,
        pPolicyCallbackData: ptr::null_mut(),
        pSIPClientData: ptr::null_mut(),
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        hWVTStateData: ptr::null_mut(),
        pwszURLReference: ptr::null_mut(),
        dwProvFlags: WTD_SAFER_FLAG | WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_DISABLE_MD2_MD4,
        dwUIContext: 0,
        pSignatureSettings: ptr::null_mut(),
    };

    struct CloseState<'a>(&'a mut GUID, &'a mut WINTRUST_DATA);
    impl Drop for CloseState<'_> {
        fn drop(&mut self) {
            self.1.dwStateAction = WTD_STATEACTION_CLOSE;
            // SAFETY: `self.0` and `self.1` are valid stack structs releasing `hWVTStateData`.
            unsafe {
                let _ = WinVerifyTrust(
                    INVALID_HANDLE_VALUE,
                    ptr::from_mut(self.0),
                    ptr::from_mut(self.1).cast(),
                );
            }
        }
    }

    // SAFETY: `INVALID_HANDLE_VALUE` suppresses UI; `action`, `data`, `file_info`, and `wide`
    // are valid initialized buffers outliving the call and `CloseState`.
    let status = unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            ptr::from_mut(&mut data).cast(),
        )
    };
    let _close = CloseState(&mut action, &mut data);
    if status == 0 {
        Ok(())
    } else {
        Err(status as u32)
    }
}
