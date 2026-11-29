//! `hilo-netguard`: minimal Windows Filtering Platform (WFP) micro-service for LOT 14-C.
//!
//! Locks a zero-capability `AppContainer` (`hilo-acp-*`) exclusively to one caller-owned
//! `127.0.0.1:<port>` gateway listener while blocking every other local port, IPv6, UDP, DNS,
//! LAN and Internet endpoint at the kernel ALE layer (`FWPM_SESSION_FLAG_DYNAMIC`), strictly
//! before `NetworkIsolationSetAppContainerConfig` and before `CreateProcessW`.
//!
//! Zero HTTP/JSON parsers, zero access to worktrees or credentials.

#[forbid(unsafe_code)]
pub mod protocol;

#[cfg(windows)]
pub mod client;
#[cfg(windows)]
pub mod launcher;
#[cfg(windows)]
pub mod loopback;
#[cfg(windows)]
pub mod scm;
#[cfg(windows)]
pub mod server;
#[cfg(windows)]
pub mod tcp_owner;
#[cfg(windows)]
pub mod verify_peer;
#[cfg(windows)]
pub mod wfp;
#[cfg(windows)]
pub(crate) mod win;
#[cfg(windows)]
pub use win::OwnedSid;
