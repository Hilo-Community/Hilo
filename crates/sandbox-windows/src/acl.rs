//! Granting an AppContainer access to a directory for one run, and taking it back.

use std::ffi::c_void;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{LocalFree, LUID};
use windows_sys::Win32::Security::Authorization::{
    AuthzAccessCheck, AuthzFreeContext, AuthzFreeResourceManager, AuthzInitializeContextFromToken,
    AuthzInitializeResourceManager, AuthzSetAppContainerInformation, GetNamedSecurityInfoW,
    SetEntriesInAclW, SetNamedSecurityInfoW, ACCESS_MODE, AUTHZ_ACCESS_REPLY,
    AUTHZ_ACCESS_REQUEST, AUTHZ_CLIENT_CONTEXT_HANDLE, AUTHZ_RESOURCE_MANAGER_HANDLE,
    AUTHZ_RM_FLAG_NO_AUDIT, DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE,
    REVOKE_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION,
    GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
    TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_EXECUTE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::container::Sid;
use crate::win::{check_bool, check_status, link_count, owned_handle, wide_nul};

/// Memory allocated by the security API, released with `LocalFree`.
struct LocalMemory(*mut c_void);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer was allocated by `GetNamedSecurityInfoW` or `SetEntriesInAclW`,
            // whose documentation names `LocalFree` as the way to release it, and it is
            // released exactly once, here.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// Adds (`GRANT_ACCESS`) or removes (`REVOKE_ACCESS`) the entry of `sid` in the DACL of the
/// directory `path` (NUL-terminated), inherited by everything it contains.
fn update_dacl(
    path: &mut [u16],
    sid: &Sid,
    mode: ACCESS_MODE,
    permissions: u32,
    inheritance: u32,
) -> io::Result<()> {
    let mut current: *mut ACL = ptr::null_mut();
    let mut descriptor: *mut c_void = ptr::null_mut();
    // SAFETY: `path` is NUL-terminated; only the DACL is requested (owner, group and SACL are
    // null); both out-pointers are valid. `current` points into `descriptor`, which stays
    // alive (`_descriptor`) until the end of this function.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut current,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    check_status(status)?;
    let _descriptor = LocalMemory(descriptor);

    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: mode,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            // With `TRUSTEE_IS_SID` this field holds a pointer to the SID, not a name.
            ptstrName: sid.as_ptr().cast(),
        },
    };
    let mut updated: *mut ACL = ptr::null_mut();
    // SAFETY: one valid entry whose SID outlives the call; `current` is the DACL read above
    // (null is accepted) and is still valid; `updated` is a valid out-pointer.
    let status = unsafe { SetEntriesInAclW(1, &entry, current, &mut updated) };
    check_status(status)?;
    let _updated = LocalMemory(updated.cast());

    // SAFETY: `path` is NUL-terminated (the API takes a mutable pointer but does not write
    // through it); `updated` is the valid DACL built above and outlives the call.
    let status = unsafe {
        SetNamedSecurityInfoW(
            path.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            updated,
            ptr::null(),
        )
    };
    check_status(status)
}

/// Refuses a directory tree that reaches outside itself. Granting access to a directory is
/// propagated to everything it contains, and a link would carry it to its target: a junction or
/// a symbolic link to another directory, or a hard link (a second name of a file that lives
/// elsewhere). Checking before granting keeps the change of permissions inside `dir`.
pub(crate) fn ensure_self_contained(dir: &Path) -> io::Result<()> {
    let refuse = |path: &Path, what: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is {what}: granting access to the worktree would reach outside it",
                path.display()
            ),
        ))
    };
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let meta = fs::symlink_metadata(&current)?;
        let kind = meta.file_type();
        // On Windows `is_symlink` is true for every name-surrogate reparse point: symbolic links
        // and junctions alike.
        if kind.is_symlink() {
            return refuse(&current, "a link");
        }
        if kind.is_dir() {
            for entry in fs::read_dir(&current)? {
                pending.push(entry?.path());
            }
        } else {
            // Read-attributes access is enough to count the names; sharing everything leaves the
            // file usable by others meanwhile.
            let file = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&current)?;
            if link_count(&file)? > 1 {
                return refuse(&current, "a hard link");
            }
        }
    }
    Ok(())
}

/// Access of one AppContainer to one directory, taken back by [`Grant::revoke`].
pub(crate) struct Grant {
    /// NUL-terminated.
    path: Vec<u16>,
    sid: Arc<Sid>,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field(
                "path",
                &String::from_utf16_lossy(&self.path[..self.path.len() - 1]),
            )
            .finish_non_exhaustive()
    }
}

impl Grant {
    /// Prepare the cleanup record before modifying an ACL. The caller must retain this
    /// record even if applying permissions fails partway through propagation.
    pub(crate) fn prepare(dir: &Path, sid: &Arc<Sid>) -> io::Result<Self> {
        ensure_self_contained(dir)?;
        Ok(Self {
            path: wide_nul(dir.as_os_str())?,
            sid: Arc::clone(sid),
        })
    }

    pub(crate) fn full_access(&mut self) -> io::Result<()> {
        update_dacl(
            &mut self.path,
            &self.sid,
            GRANT_ACCESS,
            FILE_ALL_ACCESS,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        )
    }

    /// Read and execute without permission to create, delete, change attributes or change ACLs.
    pub(crate) fn read_only(&mut self) -> io::Result<()> {
        update_dacl(
            &mut self.path,
            &self.sid,
            GRANT_ACCESS,
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        )
    }

    /// Grants the directory itself without granting its forbidden descendants.
    pub(crate) fn read_only_shallow(&mut self) -> io::Result<()> {
        update_dacl(
            &mut self.path,
            &self.sid,
            GRANT_ACCESS,
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            0,
        )
    }

    /// Deny content access for this run's SID, including descendants. The Host is unaffected.
    pub(crate) fn deny_read(&mut self) -> io::Result<()> {
        update_dacl(
            &mut self.path,
            &self.sid,
            DENY_ACCESS,
            FILE_READ_DATA | FILE_EXECUTE,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        )
    }

    /// Removes the access again.
    pub(crate) fn revoke(mut self) -> io::Result<()> {
        update_dacl(&mut self.path, &self.sid, REVOKE_ACCESS, 0, 0)
    }
}

/// Removes every entry of `sid` from the ACL of `dir`, for cleaning up after a run that could
/// not do it itself. A directory that no longer exists has nothing left to clean.
pub(crate) fn revoke_access(dir: &Path, sid: &Sid) -> io::Result<()> {
    let mut path = wide_nul(dir.as_os_str())?;
    match update_dacl(&mut path, sid, REVOKE_ACCESS, 0, 0) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

struct AuthzResourceManager(AUTHZ_RESOURCE_MANAGER_HANDLE);

impl Drop for AuthzResourceManager {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was returned by `AuthzInitializeResourceManager` and is freed once.
            unsafe { AuthzFreeResourceManager(self.0) };
        }
    }
}

struct AuthzClientContext(AUTHZ_CLIENT_CONTEXT_HANDLE);

impl Drop for AuthzClientContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was returned by `AuthzInitializeContextFromToken` and is freed once.
            unsafe { AuthzFreeContext(self.0) };
        }
    }
}

fn current_process_token() -> io::Result<std::os::windows::io::OwnedHandle> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the current process.
    let process = unsafe { GetCurrentProcess() };
    let mut raw = ptr::null_mut();
    // SAFETY: `process` is the current process pseudo-handle and `raw` is a valid out-pointer.
    check_bool(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) })?;
    owned_handle(raw)
}

/// Checks whether `dir` is owned by the current user's SID without modifying any ACL.
pub(crate) fn is_owned_by_current_user(dir: &Path) -> io::Result<bool> {
    let token = current_process_token()?;
    let mut needed = 0u32;
    // SAFETY: querying required buffer size with null output pointer.
    unsafe {
        GetTokenInformation(
            std::os::windows::io::AsRawHandle::as_raw_handle(&token),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed < std::mem::size_of::<TOKEN_USER>() as u32 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` has size `needed` as reported by `GetTokenInformation` and `token` is open.
    check_bool(unsafe {
        GetTokenInformation(
            std::os::windows::io::AsRawHandle::as_raw_handle(&token),
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    })?;
    // SAFETY: `GetTokenInformation(TokenUser)` filled `buf` with a valid `TOKEN_USER` struct.
    let user_sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };

    let wide = wide_nul(dir.as_os_str())?;
    let mut owner_sid: *mut c_void = ptr::null_mut();
    let mut descriptor: *mut c_void = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated; only `OWNER_SECURITY_INFORMATION` is read; out-pointers
    // are valid and `_descriptor` keeps `owner_sid` alive until return.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner_sid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    check_status(status)?;
    let _descriptor = LocalMemory(descriptor);
    if owner_sid.is_null() {
        return Ok(false);
    }
    // SAFETY: both `owner_sid` and `user_sid` point to valid SIDs kept alive by `_descriptor` and `buf`.
    Ok(unsafe { EqualSid(owner_sid, user_sid) } != 0)
}

/// Verifies in read-only mode (never calling `SetNamedSecurityInfoW`) that an AppContainer
/// running with `sid` and zero capabilities holds read/execute access on `dir`.
pub(crate) fn verify_appcontainer_read_execute(dir: &Path, sid: &Sid) -> io::Result<()> {
    let wide = wide_nul(dir.as_os_str())?;
    let mut descriptor: *mut c_void = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and out-pointer `descriptor` is valid; read-only query.
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    check_status(status)?;
    let _descriptor = LocalMemory(descriptor);

    let mut rm_handle: AUTHZ_RESOURCE_MANAGER_HANDLE = ptr::null_mut();
    // SAFETY: initializing an in-process non-auditing Authz resource manager into `rm_handle`.
    check_bool(unsafe {
        AuthzInitializeResourceManager(
            AUTHZ_RM_FLAG_NO_AUDIT,
            None,
            None,
            None,
            ptr::null(),
            &mut rm_handle,
        )
    })?;
    let rm = AuthzResourceManager(rm_handle);

    let token = current_process_token()?;
    let mut ctx_handle: AUTHZ_CLIENT_CONTEXT_HANDLE = ptr::null_mut();
    // SAFETY: `token` is a valid `TOKEN_QUERY` handle, `rm.0` is live, `ctx_handle` is valid.
    check_bool(unsafe {
        AuthzInitializeContextFromToken(
            0,
            std::os::windows::io::AsRawHandle::as_raw_handle(&token),
            rm.0,
            ptr::null(),
            LUID::default(),
            ptr::null(),
            &mut ctx_handle,
        )
    })?;
    let ctx = AuthzClientContext(ctx_handle);

    // SAFETY: `ctx.0` is live and `sid.as_ptr()` is a valid immutable AppContainer SID with 0 capabilities.
    check_bool(unsafe {
        AuthzSetAppContainerInformation(ctx.0, sid.as_ptr(), 0, ptr::null())
    })?;

    let desired = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    let request = AUTHZ_ACCESS_REQUEST {
        DesiredAccess: desired,
        ..Default::default()
    };
    let mut granted: u32 = 0;
    let mut error_code: u32 = 0;
    let mut reply = AUTHZ_ACCESS_REPLY {
        ResultListLength: 1,
        GrantedAccessMask: &mut granted,
        SaclEvaluationResults: ptr::null_mut(),
        Error: &mut error_code,
    };
    // SAFETY: `ctx.0` and `descriptor` are live; `request` and `reply` point to valid stack buffers.
    check_bool(unsafe {
        AuthzAccessCheck(
            0,
            ctx.0,
            &request,
            ptr::null_mut(),
            descriptor,
            ptr::null(),
            0,
            &mut reply,
            ptr::null_mut(),
        )
    })?;
    if error_code != 0 || (granted & desired) != desired {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "AppContainer SID lacks read/execute access to non-user-owned directory {}",
                dir.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn system32_is_not_user_owned_and_verifies_appcontainer_access_without_acl_mutation() {
        let sys_root = std::env::var_os("SystemRoot").expect("SystemRoot");
        let system32 = PathBuf::from(sys_root).join("System32");
        assert!(
            !is_owned_by_current_user(&system32).unwrap(),
            "System32 must not be treated as user-owned"
        );
        let sid = Sid::derive("hilo-acl-check-probe").unwrap();
        verify_appcontainer_read_execute(&system32, &sid).unwrap();
    }

    #[test]
    fn user_owned_temp_dir_without_appcontainer_grant_is_rejected_by_read_only_check() {
        struct Clean(std::path::PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!("hilo-acl-test-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        let _clean = Clean(path.clone());
        assert!(is_owned_by_current_user(&path).unwrap());
        let sid = Sid::derive("hilo-acl-check-denied").unwrap();
        let err = verify_appcontainer_read_execute(&path, &sid).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
