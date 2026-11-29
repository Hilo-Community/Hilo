//! Transactional coordination of WFP filters + `NetworkIsolationSetAppContainerConfig`
//! (`LoopbackExempt`) + startup orphan purge (`hilo-acp-*`).

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{NO_ERROR, WIN32_ERROR};
use windows_sys::Win32::NetworkManagement::WindowsFirewall::{
    NetworkIsolationEnumAppContainers, NetworkIsolationFreeAppContainers,
    NetworkIsolationGetAppContainerConfig, NetworkIsolationSetAppContainerConfig,
    INET_FIREWALL_APP_CONTAINER,
};
use windows_sys::Win32::Security::SID_AND_ATTRIBUTES;
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapFree};

use crate::protocol::{HILO_ACP_PROFILE_PREFIX, MAX_SID_BYTES};
use crate::wfp::{
    build_dynamic_session_config, build_session_filter_specs, FilterRuleSpec, WfpEngine,
    HILO_NETGUARD_SUBLAYER_KEY,
};
use crate::win::OwnedSid;

const ACTIVE_SIDS_FILE: &str = "active_sids.bin";

/// Distinguishes WFP vs `LoopbackExempt` failures for exact [`crate::protocol::Status`] reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendError {
    Wfp(WIN32_ERROR),
    LoopbackExempt(WIN32_ERROR),
}

/// Handle to one active `(AppContainer SID, port)` kernel lock managed by a [`FirewallBackend`].
#[derive(Debug, Clone)]
pub struct BackendLease {
    pub sid: OwnedSid,
    pub port: u16,
    pub filter_ids: Vec<u64>,
}

/// Pluggable kernel enforcement backend (`RealFirewallBackend` in production / elevated CI;
/// `SimulatedFirewallBackend` for unprivileged local unit & Named Pipe tests).
pub trait FirewallBackend: Send + Sync {
    fn lock_and_enable_loopback(
        &self,
        sid: OwnedSid,
        port: u16,
    ) -> Result<BackendLease, BackendError>;

    fn revoke(&self, lease: &BackendLease) -> Result<(), BackendError>;
}

/// Global process-wide serialization for `NetworkIsolationGet/SetAppContainerConfig` (which
/// replaces the entire LoopbackExempt list atomically).
static LOOPBACK_EXEMPT_LOCK: Mutex<()> = Mutex::new(());

/// Production backend driving `WfpEngine` (`FWPM_SESSION_FLAG_DYNAMIC`) and Win32
/// `NetworkIsolationSetAppContainerConfig`.
pub struct RealFirewallBackend {
    wfp: WfpEngine,
    state_file: PathBuf,
    active_sids: Mutex<Vec<OwnedSid>>,
}

impl RealFirewallBackend {
    /// Opens the dynamic WFP engine and purges any orphan `hilo-acp-*` SIDs left in
    /// `LoopbackExempt` from an earlier crash or power loss.
    pub fn open(state_dir: &Path) -> Result<Self, BackendError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            BackendError::LoopbackExempt(e.raw_os_error().unwrap_or(1) as WIN32_ERROR)
        })?;
        let wfp = WfpEngine::open(HILO_NETGUARD_SUBLAYER_KEY).map_err(BackendError::Wfp)?;
        let state_file = state_dir.join(ACTIVE_SIDS_FILE);
        purge_orphan_hilo_sids(&state_file).map_err(BackendError::LoopbackExempt)?;
        Ok(Self {
            wfp,
            state_file,
            active_sids: Mutex::new(Vec::new()),
        })
    }
}

impl FirewallBackend for RealFirewallBackend {
    fn lock_and_enable_loopback(
        &self,
        sid: OwnedSid,
        port: u16,
    ) -> Result<BackendLease, BackendError> {
        // Step 1 (MANDATORY BEFORE LoopbackExempt): commit dynamic WFP BLOCK + PERMIT filters.
        let filter_ids = self
            .wfp
            .add_session_filters(sid, port)
            .map_err(BackendError::Wfp)?;

        // Step 2: persist binary SID record for post-crash orphan purge, then enable LoopbackExempt.
        let enable_result = (|| -> Result<(), WIN32_ERROR> {
            let mut active = self.active_sids.lock().unwrap_or_else(|e| e.into_inner());
            if !active.contains(&sid) {
                active.push(sid);
            }
            write_active_sid_records(&self.state_file, &active)?;
            add_sid_to_loopback_exempt(&sid)
        })();

        if let Err(err) = enable_result {
            let _ = self.wfp.remove_session_filters(&filter_ids);
            let mut active = self.active_sids.lock().unwrap_or_else(|e| e.into_inner());
            active.retain(|s| s != &sid);
            let _ = write_active_sid_records(&self.state_file, &active);
            return Err(BackendError::LoopbackExempt(err));
        }

        Ok(BackendLease {
            sid,
            port,
            filter_ids,
        })
    }

    fn revoke(&self, lease: &BackendLease) -> Result<(), BackendError> {
        // Reverse order: remove LoopbackExempt FIRST, then delete WFP filters, so there is never
        // a window where LoopbackExempt remains active without our WFP BLOCK rules.
        let exempt_res = remove_sids_from_loopback_exempt(&[lease.sid]);
        let wfp_res = self.wfp.remove_session_filters(&lease.filter_ids);
        {
            let mut active = self.active_sids.lock().unwrap_or_else(|e| e.into_inner());
            active.retain(|s| s != &lease.sid);
            let _ = write_active_sid_records(&self.state_file, &active);
        }
        exempt_res.map_err(BackendError::LoopbackExempt)?;
        wfp_res.map_err(BackendError::Wfp)
    }
}

/// Purges all orphan `hilo-acp-*` SIDs (discovered both via `NetworkIsolationEnumAppContainers`
/// and via `active_sids.bin`) from `NetworkIsolationSetAppContainerConfig` while preserving all
/// non-Hilo `LoopbackExempt` entries.
pub fn purge_orphan_hilo_sids(state_file: &Path) -> Result<usize, WIN32_ERROR> {
    let mut to_purge = read_active_sid_records(state_file);
    if let Ok(enumerated) = enumerate_hilo_acp_container_sids() {
        for sid in enumerated {
            if !to_purge.contains(&sid) {
                to_purge.push(sid);
            }
        }
    }
    let removed = if to_purge.is_empty() {
        0
    } else {
        remove_sids_from_loopback_exempt_count(&to_purge)?
    };
    write_active_sid_records(state_file, &[])?;
    Ok(removed)
}

fn enumerate_hilo_acp_container_sids() -> Result<Vec<OwnedSid>, WIN32_ERROR> {
    let mut count: u32 = 0;
    let mut ptr_containers: *mut INET_FIREWALL_APP_CONTAINER = ptr::null_mut();
    // SAFETY: `count` and `ptr_containers` are valid out-pointers; `flags = 0`.
    let status = unsafe { NetworkIsolationEnumAppContainers(0, &mut count, &mut ptr_containers) };
    if status != NO_ERROR {
        return Err(status);
    }
    struct FreeContainers(*mut INET_FIREWALL_APP_CONTAINER);
    impl Drop for FreeContainers {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `NetworkIsolationEnumAppContainers`.
                unsafe {
                    let _ = NetworkIsolationFreeAppContainers(self.0);
                }
            }
        }
    }
    let _guard = FreeContainers(ptr_containers);
    if count == 0 || ptr_containers.is_null() {
        return Ok(Vec::new());
    }

    // SAFETY: `ptr_containers` points to `count` valid `INET_FIREWALL_APP_CONTAINER` entries.
    let entries = unsafe { std::slice::from_raw_parts(ptr_containers, count as usize) };
    let mut sids = Vec::new();
    for entry in entries {
        if entry.appContainerName.is_null() || entry.appContainerSid.is_null() {
            continue;
        }
        // SAFETY: `appContainerName` is a NUL-terminated UTF-16 string inside `_guard`.
        let name = unsafe { pwstr_to_string(entry.appContainerName) };
        if name
            .to_ascii_lowercase()
            .starts_with(HILO_ACP_PROFILE_PREFIX)
        {
            // SAFETY: `appContainerSid` is a valid PSID inside `_guard`.
            if let Ok(sid) = unsafe { OwnedSid::from_raw_psid(entry.appContainerSid.cast()) } {
                if !sids.contains(&sid) {
                    sids.push(sid);
                }
            }
        }
    }
    Ok(sids)
}

/// # Safety
/// `ptr` must be a valid NUL-terminated UTF-16 pointer.
unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    while len < 1024 {
        // SAFETY: caller guarantees `ptr` is NUL-terminated; advancing within string.
        let ch_ptr = unsafe { ptr.add(len) };
        // SAFETY: `ch_ptr` points to a readable `u16` at or before the NUL terminator.
        if unsafe { *ch_ptr } == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: `ptr` has at least `len` readable `u16` elements.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf16_lossy(slice)
}

fn read_current_loopback_exempt_locked() -> Result<Vec<OwnedSid>, WIN32_ERROR> {
    let mut count: u32 = 0;
    let mut sids_ptr: *mut SID_AND_ATTRIBUTES = ptr::null_mut();
    // SAFETY: `count` and `sids_ptr` are valid out-pointers.
    let status = unsafe { NetworkIsolationGetAppContainerConfig(&mut count, &mut sids_ptr) };
    if status != NO_ERROR {
        return Err(status);
    }
    struct FreeConfig(*mut SID_AND_ATTRIBUTES, u32);
    impl Drop for FreeConfig {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: obtaining the process heap handle used by `NetworkIsolationGetAppContainerConfig`.
                let heap = unsafe { GetProcessHeap() };
                for idx in 0..self.1 as usize {
                    // SAFETY: `idx < self.1`, within the array returned by Win32.
                    let elem_ptr = unsafe { self.0.add(idx) };
                    // SAFETY: `elem_ptr` is a valid initialized `SID_AND_ATTRIBUTES`.
                    let sid = unsafe { (*elem_ptr).Sid };
                    if !sid.is_null() {
                        // SAFETY: freeing inner SID buffer from process heap once.
                        let _ = unsafe { HeapFree(heap, 0, sid) };
                    }
                }
                // SAFETY: freeing outer `SID_AND_ATTRIBUTES` array from process heap once.
                let _ = unsafe { HeapFree(heap, 0, self.0.cast()) };
            }
        }
    }
    let _guard = FreeConfig(sids_ptr, count);
    if count == 0 || sids_ptr.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `sids_ptr` points to `count` valid `SID_AND_ATTRIBUTES` items.
    let raw = unsafe { std::slice::from_raw_parts(sids_ptr, count as usize) };
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        // SAFETY: `item.Sid` is a valid PSID inside `_guard`.
        if let Ok(owned) = unsafe { OwnedSid::from_raw_psid(item.Sid) } {
            out.push(owned);
        }
    }
    Ok(out)
}

fn write_loopback_exempt_locked(sids: &[OwnedSid]) -> Result<(), WIN32_ERROR> {
    let attrs: Vec<SID_AND_ATTRIBUTES> = sids
        .iter()
        .map(|s| SID_AND_ATTRIBUTES {
            Sid: s.as_psid(),
            Attributes: 0,
        })
        .collect();
    let ptr = if attrs.is_empty() {
        ptr::null()
    } else {
        attrs.as_ptr()
    };
    // SAFETY: every `Sid` in `attrs` points into `sids`, which outlives this call.
    let status = unsafe { NetworkIsolationSetAppContainerConfig(attrs.len() as u32, ptr) };
    if status == NO_ERROR {
        Ok(())
    } else {
        Err(status)
    }
}

fn add_sid_to_loopback_exempt(sid: &OwnedSid) -> Result<(), WIN32_ERROR> {
    let _lock = LOOPBACK_EXEMPT_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut current = read_current_loopback_exempt_locked()?;
    if !current.iter().any(|existing| {
        // SAFETY: `sid.as_psid()` is a valid aligned SID owned by `sid`.
        unsafe { existing.equals_raw(sid.as_psid()) }
    }) {
        current.push(*sid);
        write_loopback_exempt_locked(&current)?;
    }
    Ok(())
}

fn remove_sids_from_loopback_exempt(to_remove: &[OwnedSid]) -> Result<(), WIN32_ERROR> {
    remove_sids_from_loopback_exempt_count(to_remove).map(|_| ())
}

fn remove_sids_from_loopback_exempt_count(to_remove: &[OwnedSid]) -> Result<usize, WIN32_ERROR> {
    let _lock = LOOPBACK_EXEMPT_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut current = read_current_loopback_exempt_locked()?;
    let before = current.len();
    current.retain(|existing| {
        !to_remove.iter().any(|rem| {
            // SAFETY: `rem.as_psid()` is a valid aligned SID owned by `rem`.
            unsafe { existing.equals_raw(rem.as_psid()) }
        })
    });
    let removed = before.saturating_sub(current.len());
    if removed > 0 {
        write_loopback_exempt_locked(&current)?;
    }
    Ok(removed)
}

/// Checks whether `sid` is currently listed in `NetworkIsolationGetAppContainerConfig`.
pub fn is_sid_loopback_exempt(sid: &OwnedSid) -> Result<bool, WIN32_ERROR> {
    let _lock = LOOPBACK_EXEMPT_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let current = read_current_loopback_exempt_locked()?;
    Ok(current.iter().any(|existing| {
        // SAFETY: `sid.as_psid()` is a valid aligned SID owned by `sid`.
        unsafe { existing.equals_raw(sid.as_psid()) }
    }))
}

fn read_active_sid_records(path: &Path) -> Vec<OwnedSid> {
    let Ok(mut file) = OpenOptions::new().read(true).open(path) else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for chunk in buf.chunks_exact(MAX_SID_BYTES) {
        let mut rec = [0u8; MAX_SID_BYTES];
        rec.copy_from_slice(chunk);
        if let Ok(sid) = OwnedSid::from_fixed_record(&rec) {
            if !out.contains(&sid) {
                out.push(sid);
            }
        }
    }
    out
}

fn write_active_sid_records(path: &Path, sids: &[OwnedSid]) -> Result<(), WIN32_ERROR> {
    let tmp = path.with_extension("bin.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| e.raw_os_error().unwrap_or(1) as WIN32_ERROR)?;
    for sid in sids {
        file.write_all(&sid.to_fixed_record())
            .map_err(|e| e.raw_os_error().unwrap_or(1) as WIN32_ERROR)?;
    }
    file.sync_all()
        .map_err(|e| e.raw_os_error().unwrap_or(1) as WIN32_ERROR)?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| e.raw_os_error().unwrap_or(1) as WIN32_ERROR)
}

/// Unprivileged-compatible backend used in unit / Named-Pipe tests: executes the exact production
/// `build_dynamic_session_config` and `build_session_filter_specs` builders and records ordered
/// operations so tests verify dynamic-session flags, WFP filter arbitration, and crash revocation.
#[derive(Default)]
pub struct SimulatedFirewallBackend {
    state: Mutex<SimulatedState>,
}

#[derive(Default)]
pub struct SimulatedState {
    pub session_flags: u32,
    pub next_filter_id: u64,
    pub active_filters: Vec<(u64, FilterRuleSpec)>,
    pub loopback_exempt_sids: Vec<OwnedSid>,
    pub event_log: Vec<&'static str>,
}

impl SimulatedFirewallBackend {
    #[must_use]
    pub fn new() -> Self {
        let mut name = [0u16; 4];
        let session = build_dynamic_session_config(name.as_mut_ptr());
        Self {
            state: Mutex::new(SimulatedState {
                session_flags: session.flags,
                next_filter_id: 1,
                ..SimulatedState::default()
            }),
        }
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&SimulatedState) -> R) -> R {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }
}

impl FirewallBackend for SimulatedFirewallBackend {
    fn lock_and_enable_loopback(
        &self,
        sid: OwnedSid,
        port: u16,
    ) -> Result<BackendLease, BackendError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if (guard.session_flags
            & windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::FWPM_SESSION_FLAG_DYNAMIC)
            == 0
        {
            return Err(BackendError::Wfp(1));
        }
        let specs = build_session_filter_specs(sid, port);
        let mut ids = Vec::with_capacity(specs.len());
        for spec in specs {
            let id = guard.next_filter_id;
            guard.next_filter_id += 1;
            guard.active_filters.push((id, spec));
            ids.push(id);
        }
        guard.event_log.push("wfp_filters_committed");
        if !guard.loopback_exempt_sids.contains(&sid) {
            guard.loopback_exempt_sids.push(sid);
        }
        guard.event_log.push("loopback_exempt_enabled");
        Ok(BackendLease {
            sid,
            port,
            filter_ids: ids,
        })
    }

    fn revoke(&self, lease: &BackendLease) -> Result<(), BackendError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.loopback_exempt_sids.retain(|s| s != &lease.sid);
        guard.event_log.push("loopback_exempt_removed");
        guard
            .active_filters
            .retain(|(id, _)| !lease.filter_ids.contains(id));
        guard.event_log.push("wfp_filters_removed");
        Ok(())
    }
}
