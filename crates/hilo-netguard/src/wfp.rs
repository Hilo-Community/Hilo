//! Dynamic Windows Filtering Platform (WFP) engine (`FWPM_SESSION_FLAG_DYNAMIC`).
//!
//! Installs per-AppContainer-SID rules in a dedicated non-persistent sublayer before
//! `NetworkIsolationSetAppContainerConfig` and before `CreateProcessW`:
//! - High-weight `FWP_ACTION_PERMIT` (`weight = 1000`) on `ALE_AUTH_CONNECT_V4` for exact
//!   `(ALE_PACKAGE_ID == sid, IP_PROTOCOL == TCP (6), IP_REMOTE_ADDRESS == 127.0.0.1/32, IP_REMOTE_PORT == port)`.
//! - Lower-weight `FWP_ACTION_BLOCK` (`weight = 100`) on `ALE_AUTH_CONNECT_V4`, `ALE_AUTH_CONNECT_V6`,
//!   `ALE_AUTH_LISTEN_V4`, and `ALE_AUTH_LISTEN_V6` for `ALE_PACKAGE_ID == sid`.
//!
//! Note on WFP byte order: unlike Winsock / `IpHelper`, WFP filter conditions take IPv4 addresses
//! (`0x7F00_0001`) and TCP ports (`u16`) in **host byte order**.

use std::ffi::OsStr;
use std::ptr;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE, NO_ERROR, WIN32_ERROR};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FwpmEngineClose0, FwpmEngineOpen0, FwpmFilterAdd0, FwpmFilterDeleteById0, FwpmSubLayerAdd0,
    FwpmTransactionAbort0, FwpmTransactionBegin0, FwpmTransactionCommit0, FWPM_ACTION0,
    FWPM_CONDITION_ALE_PACKAGE_ID, FWPM_CONDITION_IP_PROTOCOL, FWPM_CONDITION_IP_REMOTE_ADDRESS,
    FWPM_CONDITION_IP_REMOTE_PORT, FWPM_DISPLAY_DATA0, FWPM_FILTER0, FWPM_FILTER_CONDITION0,
    FWPM_LAYER_ALE_AUTH_CONNECT_V4, FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_LAYER_ALE_AUTH_LISTEN_V4,
    FWPM_LAYER_ALE_AUTH_LISTEN_V6, FWPM_SESSION0, FWPM_SESSION_FLAG_DYNAMIC, FWPM_SUBLAYER0,
    FWP_ACTION_BLOCK, FWP_ACTION_PERMIT, FWP_CONDITION_VALUE0, FWP_CONDITION_VALUE0_0,
    FWP_MATCH_EQUAL, FWP_SID, FWP_UINT16, FWP_UINT64, FWP_UINT8, FWP_V4_ADDR_AND_MASK,
    FWP_V4_ADDR_MASK, FWP_VALUE0, FWP_VALUE0_0,
};
use windows_sys::Win32::Networking::WinSock::IPPROTO_TCP;
use windows_sys::Win32::System::Rpc::RPC_C_AUTHN_WINNT;

use crate::win::{wide_nul, OwnedSid};

/// Dedicated non-persistent WFP sublayer for `hilo-netguard`.
pub const HILO_NETGUARD_SUBLAYER_KEY: GUID =
    GUID::from_u128(0x9e714c14_5b0a_4f2d_9d3a_8c11e40114c0);

/// `127.0.0.1` in WFP host byte order.
pub const WFP_LOOPBACK_IPV4_HOST_ORDER: u32 = 0x7F00_0001;
/// `/32` exact IPv4 mask in WFP host byte order.
pub const WFP_EXACT_IPV4_MASK: u32 = 0xFFFF_FFFF;

pub const WEIGHT_BLOCK: u64 = 100;
pub const WEIGHT_PERMIT_GATEWAY: u64 = 1000;

/// FWP_E_ALREADY_EXISTS (`0x80320009`).
const FWP_E_ALREADY_EXISTS: u32 = 0x8032_0009;
/// FWP_E_FILTER_NOT_FOUND (`0x80320003`).
const FWP_E_FILTER_NOT_FOUND: u32 = 0x8032_0003;

/// Strongly-typed ALE layer targeted by a [`FilterRuleSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WfpLayer {
    AleAuthConnectV4,
    AleAuthConnectV6,
    AleAuthListenV4,
    AleAuthListenV6,
}

impl WfpLayer {
    #[must_use]
    pub const fn guid(self) -> GUID {
        match self {
            Self::AleAuthConnectV4 => FWPM_LAYER_ALE_AUTH_CONNECT_V4,
            Self::AleAuthConnectV6 => FWPM_LAYER_ALE_AUTH_CONNECT_V6,
            Self::AleAuthListenV4 => FWPM_LAYER_ALE_AUTH_LISTEN_V4,
            Self::AleAuthListenV6 => FWPM_LAYER_ALE_AUTH_LISTEN_V6,
        }
    }
}

/// Pure description of one WFP filter generated for an AppContainer session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterRuleSpec {
    pub layer: WfpLayer,
    pub weight: u64,
    pub permit: bool,
    pub sid: OwnedSid,
    /// When `Some((protocol, addr, mask, port))`, matches only that exact IPv4 endpoint.
    pub ipv4_endpoint: Option<(u8, u32, u32, u16)>,
}

/// Builds the mandatory dynamic `FWPM_SESSION0` descriptor (`FWPM_SESSION_FLAG_DYNAMIC`).
#[must_use]
pub fn build_dynamic_session_config(display_name_wide: *mut u16) -> FWPM_SESSION0 {
    FWPM_SESSION0 {
        displayData: FWPM_DISPLAY_DATA0 {
            name: display_name_wide,
            description: display_name_wide,
        },
        flags: FWPM_SESSION_FLAG_DYNAMIC,
        txnWaitTimeoutInMSec: 15_000,
        ..FWPM_SESSION0::default()
    }
}

/// Builds the complete ordered WFP rule set locking `sid` exclusively to `TCP 127.0.0.1:<port>`.
#[must_use]
pub fn build_session_filter_specs(sid: OwnedSid, port: u16) -> Vec<FilterRuleSpec> {
    vec![
        // 1. Default BLOCK for all outbound IPv4 traffic from this AppContainer SID.
        FilterRuleSpec {
            layer: WfpLayer::AleAuthConnectV4,
            weight: WEIGHT_BLOCK,
            permit: false,
            sid,
            ipv4_endpoint: None,
        },
        // 2. Unconditional BLOCK for all outbound IPv6 traffic (`[::1]`, mapped v4, DNSv6, WAN).
        FilterRuleSpec {
            layer: WfpLayer::AleAuthConnectV6,
            weight: WEIGHT_BLOCK,
            permit: false,
            sid,
            ipv4_endpoint: None,
        },
        // 3. BLOCK inbound/local TCP/UDP socket listen on IPv4 & IPv6 despite LoopbackExempt.
        FilterRuleSpec {
            layer: WfpLayer::AleAuthListenV4,
            weight: WEIGHT_BLOCK,
            permit: false,
            sid,
            ipv4_endpoint: None,
        },
        FilterRuleSpec {
            layer: WfpLayer::AleAuthListenV6,
            weight: WEIGHT_BLOCK,
            permit: false,
            sid,
            ipv4_endpoint: None,
        },
        // 4. Higher-weight PERMIT exclusively for TCP 127.0.0.1:<port>.
        FilterRuleSpec {
            layer: WfpLayer::AleAuthConnectV4,
            weight: WEIGHT_PERMIT_GATEWAY,
            permit: true,
            sid,
            ipv4_endpoint: Some((
                IPPROTO_TCP as u8,
                WFP_LOOPBACK_IPV4_HOST_ORDER,
                WFP_EXACT_IPV4_MASK,
                port,
            )),
        },
    ]
}

/// Remote target of a simulated outbound connection for WFP sublayer arbitration tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundTarget {
    Ipv4 { host_order_addr: u32 },
    Ipv6 { is_loopback: bool },
}

/// Outbound connection attempt classified against `MPSSVC` + `HILO_NETGUARD_SUBLAYER_KEY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboundFlow {
    pub sid: OwnedSid,
    pub protocol: u8,
    pub target: OutboundTarget,
    pub remote_port: u16,
}

/// Evaluates WFP multi-sublayer arbitration (`MPSSVC` zero-capability AppContainer sublayer +
/// `HILO_NETGUARD_SUBLAYER_KEY`) for an outbound connection attempt from `flow.sid`.
#[must_use]
pub fn evaluate_outbound_connect(
    netguard_rules: &[FilterRuleSpec],
    loopback_exempt: bool,
    flow: &OutboundFlow,
) -> bool {
    // Sublayer 1: Windows `FWPM_SUBLAYER_MPSSVC_APP_ISOLATION` for a 0-capability AppContainer.
    // Non-loopback is always blocked (no `internetClient` / `privateNetworkClientServer`);
    // loopback (`127.0.0.0/8` or `::1`) is permitted iff `sid` is in `LoopbackExempt`.
    let (is_ipv6, is_loopback) = match flow.target {
        OutboundTarget::Ipv4 { host_order_addr } => {
            (false, (host_order_addr & 0xFF00_0000) == 0x7F00_0000)
        }
        OutboundTarget::Ipv6 { is_loopback } => (true, is_loopback),
    };
    let mpssvc_permits = is_loopback && loopback_exempt;
    if !mpssvc_permits {
        return false;
    }

    // Sublayer 2: `HILO_NETGUARD_SUBLAYER_KEY` — highest-weight matching rule wins in-sublayer;
    // any hard `BLOCK` vetoes `MPSSVC`'s loopback `PERMIT`.
    let target_layer = if is_ipv6 {
        WfpLayer::AleAuthConnectV6
    } else {
        WfpLayer::AleAuthConnectV4
    };
    let best_match = netguard_rules
        .iter()
        .filter(|rule| {
            rule.layer == target_layer
                && rule.sid == flow.sid
                && match (rule.ipv4_endpoint, flow.target) {
                    (None, _) => true,
                    (Some((proto, addr, mask, port)), OutboundTarget::Ipv4 { host_order_addr }) => {
                        flow.protocol == proto
                            && (host_order_addr & mask) == (addr & mask)
                            && flow.remote_port == port
                    }
                    (Some(_), OutboundTarget::Ipv6 { .. }) => false,
                }
        })
        .max_by_key(|rule| rule.weight);

    match best_match {
        Some(rule) => rule.permit,
        // No matching filter in our sublayer -> passes to MPSSVC decision (`mpssvc_permits`).
        None => true,
    }
}

/// Live dynamic WFP engine handle (`FwpmEngineOpen0` -> `FwpmEngineClose0` on drop).
pub struct WfpEngine {
    handle: HANDLE,
    sublayer_key: GUID,
}

// SAFETY: WFP management engine handles are thread-safe RPC handles; callers serialize transactions.
unsafe impl Send for WfpEngine {}
// SAFETY: Shared references only pass through synchronized transaction methods.
unsafe impl Sync for WfpEngine {}

impl WfpEngine {
    pub fn open(sublayer_key: GUID) -> Result<Self, WIN32_ERROR> {
        let mut display_name = wide_nul(OsStr::new("Hilo NetGuard Dynamic WFP"))
            .map_err(|_| ERROR_INVALID_PARAMETER)?;
        let session = build_dynamic_session_config(display_name.as_mut_ptr());
        let mut handle: HANDLE = ptr::null_mut();
        // SAFETY: local BFE engine (`servername` null), `RPC_C_AUTHN_WINNT`, `session` and
        // `display_name` outlive `FwpmEngineOpen0`, `handle` is a valid out-pointer.
        let status = unsafe {
            FwpmEngineOpen0(
                ptr::null(),
                RPC_C_AUTHN_WINNT,
                ptr::null(),
                &session,
                &mut handle,
            )
        };
        if status != NO_ERROR {
            return Err(status);
        }
        let mut engine = Self {
            handle,
            sublayer_key,
        };
        engine.install_sublayer()?;
        Ok(engine)
    }

    fn install_sublayer(&mut self) -> Result<(), WIN32_ERROR> {
        if self.try_add_sublayer(self.sublayer_key)? {
            return Ok(());
        }
        // Another live dynamic WFP session already owns `self.sublayer_key`; allocate an isolated
        // dynamic sublayer GUID scoped to this process so filters belong to `self.handle`.
        let fallback = GUID::from_u128(
            0x9e714c14_5b0a_4f2d_9d3a_8c11e40114c0 ^ u128::from(std::process::id()),
        );
        self.sublayer_key = fallback;
        if self.try_add_sublayer(fallback)? {
            Ok(())
        } else {
            Err(FWP_E_ALREADY_EXISTS)
        }
    }

    fn try_add_sublayer(&self, key: GUID) -> Result<bool, WIN32_ERROR> {
        let mut name =
            wide_nul(OsStr::new("Hilo NetGuard Sublayer")).map_err(|_| ERROR_INVALID_PARAMETER)?;
        // SAFETY: `self.handle` is an open WFP engine handle.
        let begin = unsafe { FwpmTransactionBegin0(self.handle, 0) };
        if begin != NO_ERROR {
            return Err(begin);
        }
        let sublayer = FWPM_SUBLAYER0 {
            subLayerKey: key,
            displayData: FWPM_DISPLAY_DATA0 {
                name: name.as_mut_ptr(),
                description: name.as_mut_ptr(),
            },
            flags: 0, // Strictly non-persistent (tied to `FWPM_SESSION_FLAG_DYNAMIC`).
            providerKey: ptr::null_mut(),
            providerData: Default::default(),
            weight: 0xFFFE,
        };
        // SAFETY: `self.handle` is in an active transaction and `sublayer`/`name` outlive the call.
        let add = unsafe { FwpmSubLayerAdd0(self.handle, &sublayer, ptr::null_mut()) };
        if add == FWP_E_ALREADY_EXISTS {
            // SAFETY: aborting active transaction on `self.handle`.
            unsafe {
                let _ = FwpmTransactionAbort0(self.handle);
            }
            return Ok(false);
        }
        if add != NO_ERROR {
            // SAFETY: aborting active transaction on `self.handle`.
            unsafe {
                let _ = FwpmTransactionAbort0(self.handle);
            }
            return Err(add);
        }
        // SAFETY: committing active transaction on `self.handle`.
        let commit = unsafe { FwpmTransactionCommit0(self.handle) };
        if commit != NO_ERROR {
            // SAFETY: aborting failed commit on `self.handle`.
            unsafe {
                let _ = FwpmTransactionAbort0(self.handle);
            }
            return Err(commit);
        }
        Ok(true)
    }

    /// Atomically installs the complete rule set for `(sid, port)` inside one WFP transaction.
    pub fn add_session_filters(&self, sid: OwnedSid, port: u16) -> Result<Vec<u64>, WIN32_ERROR> {
        if port == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let specs = build_session_filter_specs(sid, port);
        let mut rule_name = wide_nul(OsStr::new("Hilo NetGuard AppContainer Rule"))
            .map_err(|_| ERROR_INVALID_PARAMETER)?;

        // SAFETY: `self.handle` is an open WFP engine handle.
        let begin = unsafe { FwpmTransactionBegin0(self.handle, 0) };
        if begin != NO_ERROR {
            return Err(begin);
        }

        let mut ids = Vec::with_capacity(specs.len());
        for spec in &specs {
            match self.add_single_filter(spec, rule_name.as_mut_ptr()) {
                Ok(id) => ids.push(id),
                Err(err) => {
                    // SAFETY: aborting active transaction rolls back every filter added so far.
                    unsafe {
                        let _ = FwpmTransactionAbort0(self.handle);
                    }
                    return Err(err);
                }
            }
        }

        // SAFETY: committing active transaction on `self.handle`.
        let commit = unsafe { FwpmTransactionCommit0(self.handle) };
        if commit != NO_ERROR {
            // SAFETY: aborting failed commit on `self.handle`.
            unsafe {
                let _ = FwpmTransactionAbort0(self.handle);
            }
            return Err(commit);
        }
        Ok(ids)
    }

    fn add_single_filter(
        &self,
        spec: &FilterRuleSpec,
        display_name: *mut u16,
    ) -> Result<u64, WIN32_ERROR> {
        let mut weight_val = spec.weight;
        let mut v4_mask = match spec.ipv4_endpoint {
            Some((_, addr, mask, _)) => FWP_V4_ADDR_AND_MASK { addr, mask },
            None => FWP_V4_ADDR_AND_MASK::default(),
        };
        let mut conditions = Vec::with_capacity(4);

        conditions.push(FWPM_FILTER_CONDITION0 {
            fieldKey: FWPM_CONDITION_ALE_PACKAGE_ID,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: FWP_CONDITION_VALUE0 {
                r#type: FWP_SID,
                Anonymous: FWP_CONDITION_VALUE0_0 {
                    sid: spec.sid.as_psid().cast(),
                },
            },
        });

        if let Some((proto, _, _, port)) = spec.ipv4_endpoint {
            conditions.push(FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_IP_PROTOCOL,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_UINT8,
                    Anonymous: FWP_CONDITION_VALUE0_0 { uint8: proto },
                },
            });
            conditions.push(FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_V4_ADDR_MASK,
                    Anonymous: FWP_CONDITION_VALUE0_0 {
                        v4AddrMask: &mut v4_mask,
                    },
                },
            });
            conditions.push(FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_IP_REMOTE_PORT,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_UINT16,
                    Anonymous: FWP_CONDITION_VALUE0_0 { uint16: port },
                },
            });
        }

        let filter = FWPM_FILTER0 {
            displayData: FWPM_DISPLAY_DATA0 {
                name: display_name,
                description: display_name,
            },
            flags: 0, // Non-persistent, hard action (no CLEAR_ACTION_RIGHT).
            layerKey: spec.layer.guid(),
            subLayerKey: self.sublayer_key,
            weight: FWP_VALUE0 {
                r#type: FWP_UINT64,
                Anonymous: FWP_VALUE0_0 {
                    uint64: &mut weight_val,
                },
            },
            numFilterConditions: conditions.len() as u32,
            filterCondition: conditions.as_mut_ptr(),
            action: FWPM_ACTION0 {
                r#type: if spec.permit {
                    FWP_ACTION_PERMIT
                } else {
                    FWP_ACTION_BLOCK
                },
                ..Default::default()
            },
            ..Default::default()
        };

        let mut filter_id: u64 = 0;
        // SAFETY: `self.handle` is in an active transaction; `filter`, `conditions`, `weight_val`,
        // `v4_mask`, and `spec.sid` all outlive `FwpmFilterAdd0`.
        let status =
            unsafe { FwpmFilterAdd0(self.handle, &filter, ptr::null_mut(), &mut filter_id) };
        if status != NO_ERROR {
            return Err(status);
        }
        Ok(filter_id)
    }

    /// Atomically removes a slice of WFP filter IDs. Missing IDs are treated as already removed.
    pub fn remove_session_filters(&self, ids: &[u64]) -> Result<(), WIN32_ERROR> {
        if ids.is_empty() {
            return Ok(());
        }
        // SAFETY: `self.handle` is an open WFP engine handle.
        let begin = unsafe { FwpmTransactionBegin0(self.handle, 0) };
        if begin != NO_ERROR {
            return Err(begin);
        }
        for &id in ids {
            // SAFETY: `self.handle` is in an active transaction.
            let del = unsafe { FwpmFilterDeleteById0(self.handle, id) };
            if del != NO_ERROR && del != FWP_E_FILTER_NOT_FOUND {
                // SAFETY: aborting transaction on error.
                unsafe {
                    let _ = FwpmTransactionAbort0(self.handle);
                }
                return Err(del);
            }
        }
        // SAFETY: committing filter deletion transaction.
        let commit = unsafe { FwpmTransactionCommit0(self.handle) };
        if commit != NO_ERROR {
            // SAFETY: aborting failed commit.
            unsafe {
                let _ = FwpmTransactionAbort0(self.handle);
            }
            return Err(commit);
        }
        Ok(())
    }
}

impl Drop for WfpEngine {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was opened by `FwpmEngineOpen0` and is closed once here;
            // because `FWPM_SESSION_FLAG_DYNAMIC` was set, closing revokes all remaining objects.
            unsafe {
                let _ = FwpmEngineClose0(self.handle);
            }
        }
    }
}
