//! The AppContainer profile of one run: created before it, deleted after it.

use std::ffi::{c_void, OsStr};
use std::fmt;
use std::io;
use std::ptr;
use std::sync::Arc;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile,
    DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{FreeSid, GetLengthSid, IsValidSid};
use windows_sys::Win32::System::Com::CoTaskMemFree;

use crate::win::wide_nul;

/// An AppContainer SID, freed with `FreeSid`.
pub(crate) struct Sid(*mut c_void);

// SAFETY: the SID is never modified after the API returned it, and `FreeSid` may be called from
// any thread, so sending the owning pointer to another thread is sound.
unsafe impl Send for Sid {}
// SAFETY: shared access only reads the immutable SID.
unsafe impl Sync for Sid {}

impl Sid {
    /// The SID of the profile `name`, computed from the name alone: it also works for a profile
    /// that was already deleted (to clean up after it).
    pub(crate) fn derive(name: &str) -> io::Result<Self> {
        let name = profile_name(name)?;
        let mut sid: *mut c_void = ptr::null_mut();
        // SAFETY: `name` is NUL-terminated and outlives the call; `sid` is a valid out-pointer.
        let result = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        Self::from_result(result, sid)
    }

    fn from_result(result: i32, sid: *mut c_void) -> io::Result<Self> {
        if result < 0 {
            // An `HRESULT`, which `from_raw_os_error` displays as such.
            return Err(io::Error::from_raw_os_error(result));
        }
        if sid.is_null() {
            return Err(io::Error::other("the AppContainer API returned no SID"));
        }
        Ok(Self(sid))
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    pub(crate) fn to_bytes(&self) -> io::Result<Vec<u8>> {
        // SAFETY: `self.0` was validated on creation by `CreateAppContainerProfile` or `Derive...`.
        if unsafe { IsValidSid(self.0) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AppContainer SID is invalid",
            ));
        }
        // SAFETY: `self.0` passed `IsValidSid`.
        let len = unsafe { GetLengthSid(self.0) } as usize;
        // SAFETY: `self.0` points to `len` immutable initialized bytes owned by `self`.
        let bytes = unsafe { std::slice::from_raw_parts(self.0.cast::<u8>(), len) };
        Ok(bytes.to_vec())
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `CreateAppContainerProfile` or
        // `DeriveAppContainerSidFromAppContainerName`, whose documentation names `FreeSid` as the
        // way to release it, and it is released exactly once, here.
        unsafe { FreeSid(self.0) };
    }
}

/// A profile name is 1 to 64 characters among letters, digits, `.`, `-` and `_`.
pub(crate) fn is_valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn profile_name(name: &str) -> io::Result<Vec<u16>> {
    if !is_valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid AppContainer profile name",
        ));
    }
    wide_nul(OsStr::new(name))
}

/// Deletes the profile `name`. Deleting a profile that does not exist is not an error.
pub(crate) fn delete_profile(name: &str) -> io::Result<()> {
    let name = profile_name(name)?;
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let result = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    Ok(())
}

/// Checks via `userenv.dll` (`GetAppContainerFolderPath`) whether the AppContainer profile `name`
/// currently exists for the calling user, without modifying or creating anything.
pub fn profile_exists(name: &str) -> io::Result<bool> {
    let sid = Sid::derive(name)?;
    let mut sid_str: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` is a valid AppContainer SID and `sid_str` is freed via `LocalFree`.
    if unsafe { ConvertSidToStringSidW(sid.as_ptr(), &mut sid_str) } == 0 {
        return Err(io::Error::last_os_error());
    }
    struct FreeLocal(*mut c_void);
    impl Drop for FreeLocal {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertSidToStringSidW`.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }
    let _sid_guard = FreeLocal(sid_str.cast());

    let mut folder_str: *mut u16 = ptr::null_mut();
    // SAFETY: `sid_str` is NUL-terminated and `folder_str` is freed via `CoTaskMemFree`.
    let hr = unsafe { GetAppContainerFolderPath(sid_str, &mut folder_str) };
    struct FreeCoTask(*mut c_void);
    impl Drop for FreeCoTask {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `GetAppContainerFolderPath`.
                unsafe {
                    CoTaskMemFree(self.0);
                }
            }
        }
    }
    let _folder_guard = FreeCoTask(folder_str.cast());

    if hr == 0 {
        Ok(!folder_str.is_null())
    } else {
        // `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)` (`0x80070002` == `-2147024894i32`) or
        // `ERROR_PATH_NOT_FOUND` (`0x80070003`) indicates the profile does not exist.
        let code = (hr as u32) & 0xFFFF;
        if (hr as u32 & 0xFFFF_0000) == 0x8007_0000 && (code == 2 || code == 3) {
            Ok(false)
        } else {
            Err(io::Error::from_raw_os_error(hr))
        }
    }
}

/// A per-run AppContainer profile with no capability. It is deleted by [`Container::delete`]
/// (the owner reports whether that worked); it is not deleted on drop.
pub(crate) struct Container {
    name: String,
    sid: Arc<Sid>,
}

impl fmt::Debug for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Container")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Container {
    /// Creates a profile holding no capability: no network, no access but what is granted to
    /// its SID. Fails if a profile of that name already exists.
    pub(crate) fn create(name: &str) -> io::Result<Self> {
        let wide = profile_name(name)?;
        let label = wide_nul(OsStr::new("Hilo sandbox"))?;
        let mut sid: *mut c_void = ptr::null_mut();
        // SAFETY: the name and the label (used as display name and description) are
        // NUL-terminated and outlive the call; no capability is requested (null list, count 0);
        // `sid` is a valid out-pointer.
        let result = unsafe {
            CreateAppContainerProfile(
                wide.as_ptr(),
                label.as_ptr(),
                label.as_ptr(),
                ptr::null(),
                0,
                &mut sid,
            )
        };
        Ok(Self {
            name: name.to_string(),
            sid: Arc::new(Sid::from_result(result, sid)?),
        })
    }

    pub(crate) fn sid(&self) -> &Arc<Sid> {
        &self.sid
    }

    pub(crate) fn delete(self) -> io::Result<()> {
        delete_profile(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid_name;

    #[test]
    fn profile_names_are_restricted() {
        assert!(is_valid_name("hilo-123-4-abc"));
        assert!(!is_valid_name(""));
        assert!(!is_valid_name("has space"));
        assert!(!is_valid_name(r"..\\escape"));
        assert!(!is_valid_name(&"a".repeat(65)));
    }
}
