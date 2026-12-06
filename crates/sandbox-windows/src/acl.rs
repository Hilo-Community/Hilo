//! Granting an AppContainer access to a directory for one run, and taking it back.

use std::collections::{hash_map::Entry, HashMap};
use std::ffi::c_void;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{LocalFree, LUID};
use windows_sys::Win32::Security::Authorization::{
    AuthzAccessCheck, AuthzFreeContext, AuthzFreeResourceManager, AuthzInitializeContextFromToken,
    AuthzInitializeResourceManager, AuthzSetAppContainerInformation, GetNamedSecurityInfoW,
    SetEntriesInAclW, SetNamedSecurityInfoW, ACCESS_MODE, AUTHZ_ACCESS_REPLY, AUTHZ_ACCESS_REQUEST,
    AUTHZ_CLIENT_CONTEXT_HANDLE, AUTHZ_RESOURCE_MANAGER_HANDLE, AUTHZ_RM_FLAG_NO_AUDIT,
    DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT,
    TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    DeleteAce, EqualSid, GetAce, GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE, ACE_HEADER,
    ACL, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, INHERITED_ACE,
    OWNER_SECURITY_INFORMATION, SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_EXECUTE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::container::Sid;
use crate::win::{
    check_bool, check_status, file_identity, link_count, owned_handle, wide_nul, FileIdentity,
};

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

/// Removes every explicit `ACCESS_ALLOWED_ACE` (type 0) and `ACCESS_DENIED_ACE` (type 1) for `sid`
/// from the DACL of `path` (`SetEntriesInAclW(REVOKE_ACCESS)` only removes allow ACEs and would
/// leave `DENY_ACCESS` entries behind).
fn remove_sid_entries(path: &mut [u16], sid: &Sid) -> io::Result<()> {
    const ACCESS_ALLOWED_ACE_TYPE_U8: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE_U8: u8 = 1;

    let mut current: *mut ACL = ptr::null_mut();
    let mut descriptor: *mut c_void = ptr::null_mut();
    // SAFETY: `path` is NUL-terminated; `current` points inside `descriptor` (`_descriptor`).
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
    if current.is_null() {
        return Ok(());
    }

    // Clone the DACL buffer into aligned mutable memory before mutating it with `DeleteAce`.
    // SAFETY: `current` is a valid `ACL` returned by `GetNamedSecurityInfoW`.
    let acl_header = unsafe { ptr::read_unaligned(current) };
    let acl_bytes = acl_header.AclSize as usize;
    if acl_bytes < std::mem::size_of::<ACL>() {
        return Ok(());
    }
    let words = acl_bytes.div_ceil(std::mem::size_of::<u64>()).max(1);
    let mut acl_copy = vec![0u64; words];
    // SAFETY: copying `acl_bytes` readable bytes from `current` into `acl_copy`.
    unsafe {
        ptr::copy_nonoverlapping(
            current.cast::<u8>(),
            acl_copy.as_mut_ptr().cast::<u8>(),
            acl_bytes,
        );
    }
    let editable_acl: *mut ACL = acl_copy.as_mut_ptr().cast();

    let mut removed_any = false;
    for idx in (0..u32::from(acl_header.AceCount)).rev() {
        let mut ace_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `editable_acl` is a valid mutable `ACL` and `idx < AceCount`.
        if unsafe { GetAce(editable_acl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            continue;
        }
        // SAFETY: `ace_ptr` points to a valid `ACE_HEADER` within `editable_acl`.
        let header = unsafe { ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
        if (u32::from(header.AceFlags) & INHERITED_ACE) != 0 {
            continue;
        }
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE_U8
            && header.AceType != ACCESS_DENIED_ACE_TYPE_U8
        {
            continue;
        }
        if (header.AceSize as usize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
            continue;
        }
        let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        // SAFETY: `header.AceSize >= sizeof(ACCESS_ALLOWED_ACE)`, so `SidStart` lies inside this ACE.
        let ace_sid = unsafe { ace_ptr.cast::<u8>().add(sid_offset) }.cast::<c_void>();
        // SAFETY: both `ace_sid` and `sid.as_ptr()` are valid SIDs.
        if unsafe { EqualSid(ace_sid, sid.as_ptr()) } != 0 {
            // SAFETY: removing explicit ACE `idx` from `editable_acl`.
            check_bool(unsafe { DeleteAce(editable_acl, idx) })?;
            removed_any = true;
        }
    }

    if !removed_any {
        return Ok(());
    }

    // SAFETY: `path` is NUL-terminated and `editable_acl` is a valid modified DACL in `acl_copy`.
    let status = unsafe {
        SetNamedSecurityInfoW(
            path.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            editable_acl,
            ptr::null(),
        )
    };
    check_status(status)
}

/// Refuses a directory tree that reaches outside itself. Granting access to a directory is
/// propagated to everything it contains, and a link would carry it to its target: a junction or
/// a symbolic link to another directory, or a hard link whose other names live outside `dir`.
/// Hard links whose every name (`nNumberOfLinks`) is accounted for inside `dir` (such as
/// rustup's proxies inside `~/.cargo/bin`) stay strictly inside `dir` and are allowed. Checking
/// before granting keeps the change of permissions inside `dir`.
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
    struct HardLinkGroup {
        first_path: PathBuf,
        expected_links: u32,
        seen_links: u32,
    }
    let mut hard_links: HashMap<FileIdentity, HardLinkGroup> = HashMap::new();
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
            // Read-attributes access is enough to count the names and query `FileIdInfo`; sharing
            // everything leaves the file usable by others meanwhile.
            let file = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&current)?;
            let links = link_count(&file)?;
            if links == 0 {
                return refuse(&current, "an unlinked file");
            }
            if links > 1 {
                let Ok(id) = file_identity(&file) else {
                    return refuse(&current, "a hard link");
                };
                match hard_links.entry(id) {
                    Entry::Vacant(slot) => {
                        slot.insert(HardLinkGroup {
                            first_path: current,
                            expected_links: links,
                            seen_links: 1,
                        });
                    }
                    Entry::Occupied(mut slot) => {
                        let group = slot.get_mut();
                        if group.expected_links != links {
                            return refuse(&current, "a hard link");
                        }
                        group.seen_links = group.seen_links.saturating_add(1);
                        if group.seen_links > group.expected_links {
                            return refuse(&current, "a hard link");
                        }
                    }
                }
            }
        }
    }
    for group in hard_links.into_values() {
        if group.seen_links != group.expected_links {
            return refuse(&group.first_path, "a hard link");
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
    /// Prepare the cleanup record before modifying an ACL. Refuses non-user-owned paths (system
    /// directories must never be passed to `SetNamedSecurityInfoW`) and directories/files
    /// containing links outside themselves.
    pub(crate) fn prepare(dir: &Path, sid: &Arc<Sid>) -> io::Result<Self> {
        ensure_self_contained(dir)?;
        if !is_owned_by_current_user(dir)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to modify ACL on non-user-owned path {}",
                    dir.display()
                ),
            ));
        }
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

    /// Removes the access (both allow and deny entries) again.
    pub(crate) fn revoke(mut self) -> io::Result<()> {
        remove_sid_entries(&mut self.path, &self.sid)
    }
}

/// Removes every entry of `sid` from the ACL of `dir`, for cleaning up after a run that could
/// not do it itself. A directory that no longer exists has nothing left to clean. Refuses to
/// follow reparse points or touch paths not owned by the current user.
pub(crate) fn revoke_access(dir: &Path, sid: &Sid) -> io::Result<()> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to revoke ACL across link/reparse point {}",
                dir.display()
            ),
        ));
    }
    if !is_owned_by_current_user(dir)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to modify ACL during crash recovery on non-user-owned path {}",
                dir.display()
            ),
        ));
    }
    let mut path = wide_nul(dir.as_os_str())?;
    match remove_sid_entries(&mut path, sid) {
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
    check_bool(unsafe { AuthzSetAppContainerInformation(ctx.0, sid.as_ptr(), 0, ptr::null()) })?;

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

    #[test]
    fn ensure_self_contained_allows_internal_hard_link_groups_and_refuses_external_hard_links() {
        struct Clean(PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let base = std::env::temp_dir().join(format!(
            "hilo-acl-hardlinks-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = base.join("bin");
        let outside = base.join("outside");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let _clean = Clean(base);

        let rustup = bin.join("rustup.exe");
        let cargo = bin.join("cargo.exe");
        let rustc = bin.join("rustc.exe");
        fs::write(&rustup, b"proxy").unwrap();
        fs::hard_link(&rustup, &cargo).unwrap();
        fs::hard_link(&rustup, &rustc).unwrap();

        // All 3 links live inside `bin`: granting access to `bin` stays strictly inside `bin`.
        ensure_self_contained(&bin).unwrap();

        // Checking a single file whose sibling links live outside it must still fail closed.
        let single_err = ensure_self_contained(&rustup).unwrap_err();
        assert_eq!(single_err.kind(), io::ErrorKind::InvalidInput);

        // Adding even one link outside `bin` causes `ensure_self_contained(&bin)` to fail closed.
        let escaped = outside.join("leak.exe");
        fs::hard_link(&rustup, &escaped).unwrap();
        let err = ensure_self_contained(&bin).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("is a hard link"), "{err}");

        // Removing the external link makes `bin` self-contained again.
        fs::remove_file(&escaped).unwrap();
        ensure_self_contained(&bin).unwrap();
    }
}
