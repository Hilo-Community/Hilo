//! Shared low-level Win32 wrappers and AppContainer SID validation.

use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_INVALID_SID, INVALID_HANDLE_VALUE, WIN32_ERROR,
};
use windows_sys::Win32::Security::{
    CopySid, EqualSid, GetLengthSid, GetSidIdentifierAuthority, GetSidSubAuthority,
    GetSidSubAuthorityCount, IsValidSid, SECURITY_APP_PACKAGE_AUTHORITY, SECURITY_MAX_SID_SIZE,
};

use crate::protocol::{MAX_SID_BYTES, MIN_SID_BYTES};

/// Base RID for AppContainer package SIDs (`S-1-15-2-...`).
const APP_PACKAGE_BASE_RID: u32 = 2;
/// Real Windows AppContainer package SIDs (`S-1-15-2-<8 SHA-256 RIDs>`) have 9 sub-authorities
/// (13 for child containers), and test package SIDs may use 8; built-in wildcard SIDs `S-1-15-2-1`
/// (`ALL APPLICATION PACKAGES`) and `S-1-15-2-2` (`ALL RESTRICTED APPLICATION PACKAGES`) have 2
/// and MUST NEVER be exempted.
const MIN_SPECIFIC_PACKAGE_SUBAUTH_COUNT: u8 = 8;
const MAX_SPECIFIC_PACKAGE_SUBAUTH_COUNT: u8 = 13;

/// Memory allocated by Win32 security APIs (`ConvertStringSecurityDescriptorToSecurityDescriptorW`),
/// released via `LocalFree`.
pub(crate) struct LocalMemory(pub(crate) *mut c_void);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a Win32 API that documents `LocalFree` and is freed once.
            unsafe { LocalFree(self.0) };
        }
    }
}

pub(crate) fn wide_nul(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "string contains an embedded NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

pub(crate) fn check_bool(ok: BOOL) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn last_win32_error() -> u32 {
    io::Error::last_os_error()
        .raw_os_error()
        .map_or(1, |code| code as u32)
}

pub(crate) fn owned_handle(raw: *mut c_void) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a freshly created, uniquely owned Win32 handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// Aligned 68-byte buffer holding a validated Win32 `SID`.
#[repr(C, align(8))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OwnedSid {
    bytes: [u8; MAX_SID_BYTES],
    len: usize,
}

impl OwnedSid {
    /// Validates that `raw` is a well-formed, specific per-profile AppContainer package SID
    /// (`S-1-15-2-<7 RIDs>`), never a wildcard capability or `ALL APPLICATION PACKAGES` SID.
    pub fn from_specific_appcontainer_bytes(raw: &[u8]) -> Result<Self, WIN32_ERROR> {
        if !(MIN_SID_BYTES..=MAX_SID_BYTES).contains(&raw.len()) {
            return Err(ERROR_INVALID_SID);
        }
        // Copy into `Self` (`#[repr(C, align(8))]`) before passing to Win32 SID functions.
        let mut candidate = Self {
            bytes: [0u8; MAX_SID_BYTES],
            len: raw.len(),
        };
        candidate.bytes[..raw.len()].copy_from_slice(raw);
        let psid: *mut c_void = candidate.bytes.as_mut_ptr().cast();

        // Check header sub-authority count before `IsValidSid` so Win32 never reads past `raw.len()`.
        let sub_count = candidate.bytes[1] as usize;
        let expected_len = 8usize.saturating_add(sub_count.saturating_mul(4));
        if expected_len != raw.len() || expected_len > SECURITY_MAX_SID_SIZE as usize {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: `psid` is 8-aligned and its declared `SubAuthorityCount` fits strictly within `raw.len()`.
        if unsafe { IsValidSid(psid) } == 0 {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: `psid` was just verified by `IsValidSid`.
        let win_len = unsafe { GetLengthSid(psid) } as usize;
        if win_len != raw.len() {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: `psid` is a valid SID.
        let authority_ptr = unsafe { GetSidIdentifierAuthority(psid) };
        // SAFETY: `authority_ptr` points to 6 valid bytes inside `psid`.
        let authority = unsafe { ptr::read_unaligned(authority_ptr) };
        if authority.Value != SECURITY_APP_PACKAGE_AUTHORITY.Value {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: `psid` is a valid SID.
        let count_ptr = unsafe { GetSidSubAuthorityCount(psid) };
        // SAFETY: `count_ptr` points to a valid `u8` inside `psid`.
        let count = unsafe { ptr::read_unaligned(count_ptr) };
        if !(MIN_SPECIFIC_PACKAGE_SUBAUTH_COUNT..=MAX_SPECIFIC_PACKAGE_SUBAUTH_COUNT)
            .contains(&count)
        {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: `count == 8 >= 1`, so index 0 is valid.
        let base_rid_ptr = unsafe { GetSidSubAuthority(psid, 0) };
        // SAFETY: `base_rid_ptr` points to 4 valid bytes inside `psid`.
        let base_rid = unsafe { ptr::read_unaligned(base_rid_ptr) };
        if base_rid != APP_PACKAGE_BASE_RID {
            return Err(ERROR_INVALID_SID);
        }
        Ok(candidate)
    }

    /// Copies an arbitrary valid Win32 `PSID` (such as from `NetworkIsolationGetAppContainerConfig`)
    /// into aligned owned bytes.
    ///
    /// # Safety
    /// `psid` must point to a valid Win32 `SID` for the duration of the call.
    pub unsafe fn from_raw_psid(psid: *mut c_void) -> Result<Self, WIN32_ERROR> {
        if psid.is_null() {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: caller guarantees `psid` points to a readable SID.
        if unsafe { IsValidSid(psid) } == 0 {
            return Err(ERROR_INVALID_SID);
        }
        // SAFETY: `psid` passed `IsValidSid`.
        let len = unsafe { GetLengthSid(psid) } as usize;
        if !(MIN_SID_BYTES..=MAX_SID_BYTES).contains(&len) {
            return Err(ERROR_INVALID_SID);
        }
        let mut candidate = Self {
            bytes: [0u8; MAX_SID_BYTES],
            len,
        };
        // SAFETY: `candidate.bytes` is 8-aligned with `MAX_SID_BYTES >= len` writable bytes.
        if unsafe { CopySid(len as u32, candidate.bytes.as_mut_ptr().cast(), psid) } == 0 {
            return Err(ERROR_INVALID_SID);
        }
        Ok(candidate)
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    #[must_use]
    pub fn as_psid(&self) -> *mut c_void {
        self.bytes.as_ptr().cast_mut().cast()
    }

    #[must_use]
    pub fn to_fixed_record(self) -> [u8; MAX_SID_BYTES] {
        self.bytes
    }

    pub fn from_fixed_record(record: &[u8; MAX_SID_BYTES]) -> Result<Self, WIN32_ERROR> {
        let sub_count = record[1] as usize;
        let len = 8usize.saturating_add(sub_count.saturating_mul(4));
        if !(MIN_SID_BYTES..=MAX_SID_BYTES).contains(&len) {
            return Err(ERROR_INVALID_SID);
        }
        Self::from_specific_appcontainer_bytes(&record[..len])
    }

    /// # Safety
    /// `other_psid` must be null or point to readable SID memory for the duration of the call.
    #[must_use]
    pub(crate) unsafe fn equals_raw(&self, other_psid: *mut c_void) -> bool {
        if other_psid.is_null() {
            return false;
        }
        // SAFETY: caller guarantees `other_psid` points to readable memory; `IsValidSid` checks structure.
        let valid = unsafe { IsValidSid(other_psid) };
        if valid == 0 {
            return false;
        }
        // SAFETY: both `self.as_psid()` and `other_psid` are valid SIDs.
        unsafe { EqualSid(self.as_psid(), other_psid) != 0 }
    }
}
