//! Fixed-size, zero-allocation binary wire protocol for `\\.\pipe\hilo-netguard-v1`.
//!
//! No JSON, no HTTP, no variable-length framing:
//! - Every client message is exactly [`REQUEST_LEN`] (88) bytes.
//! - Every server reply is exactly [`RESPONSE_LEN`] (20) bytes.
//! - Non-zero reserved or trailing padding bytes are rejected immediately.

/// Canonical Named Pipe endpoint served by `hilo-netguard.exe`.
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\hilo-netguard-v1";

/// Prefix shared by every Hilo ACP AppContainer profile (`hilo-acp-<run_id>`).
pub const HILO_ACP_PROFILE_PREFIX: &str = "hilo-acp-";

/// Protocol magic (`"HNG1"`).
pub const MAGIC: [u8; 4] = *b"HNG1";

/// Wire protocol version.
pub const VERSION: u8 = 1;

/// Exact byte length of every serialized [`Request`].
pub const REQUEST_LEN: usize = 88;

/// Exact byte length of every serialized [`Response`].
pub const RESPONSE_LEN: usize = 20;

/// Minimum valid binary Win32 SID size (`Revision` + `SubAuthorityCount` + 6-byte authority).
pub const MIN_SID_BYTES: usize = 8;

/// Maximum binary Win32 SID size (`SECURITY_MAX_SID_SIZE` = 68 bytes).
pub const MAX_SID_BYTES: usize = 68;

const OP_OPEN_LOOPBACK: u8 = 0x01;
const OP_CLOSE_SESSION: u8 = 0x02;
const OP_PING: u8 = 0x03;

/// Fixed-format request sent by `hilo.exe` (`sandbox-windows`) to `hilo-netguard`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Lock `sid` in WFP to `TCP 127.0.0.1:<port>` + `BLOCK` all else, then enable `LoopbackExempt`.
    OpenAppContainerLoopback {
        port: u16,
        /// Exact raw Win32 SID bytes (`MIN_SID_BYTES..=MAX_SID_BYTES`).
        sid: Vec<u8>,
    },
    /// Revoke `LoopbackExempt` and delete dynamic WFP filters for `session_id`.
    CloseSession { session_id: u64 },
    /// Lightweight liveness probe used before advertising `supports_local_proxy`.
    Ping,
}

/// Wire decode failure on a [`Request`] or [`Response`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    WrongLength,
    BadMagic,
    UnsupportedVersion,
    UnknownOpcode,
    NonZeroReserved,
    InvalidPort,
    InvalidSessionId,
    InvalidSidLength,
    NonZeroSidPadding,
    UnknownStatus,
}

impl core::fmt::Display for WireError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let msg = match self {
            Self::WrongLength => "frame has unexpected byte length",
            Self::BadMagic => "frame magic mismatch",
            Self::UnsupportedVersion => "unsupported protocol version",
            Self::UnknownOpcode => "unknown request opcode",
            Self::NonZeroReserved => "reserved bytes must be zero",
            Self::InvalidPort => "invalid port field for opcode",
            Self::InvalidSessionId => "invalid session_id field for opcode",
            Self::InvalidSidLength => "SID length out of bounds",
            Self::NonZeroSidPadding => "trailing SID padding bytes must be zero",
            Self::UnknownStatus => "unknown response status code",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for WireError {}

impl Request {
    /// Encodes `self` into an exact 88-byte frame.
    pub fn encode(&self) -> Result<[u8; REQUEST_LEN], WireError> {
        let mut buf = [0u8; REQUEST_LEN];
        buf[0..4].copy_from_slice(&MAGIC);
        buf[4] = VERSION;
        match self {
            Self::OpenAppContainerLoopback { port, sid } => {
                if *port == 0 {
                    return Err(WireError::InvalidPort);
                }
                if !(MIN_SID_BYTES..=MAX_SID_BYTES).contains(&sid.len()) {
                    return Err(WireError::InvalidSidLength);
                }
                buf[5] = OP_OPEN_LOOPBACK;
                buf[6..8].copy_from_slice(&port.to_le_bytes());
                buf[16] = sid.len() as u8;
                buf[20..20 + sid.len()].copy_from_slice(sid);
            }
            Self::CloseSession { session_id } => {
                if *session_id == 0 {
                    return Err(WireError::InvalidSessionId);
                }
                buf[5] = OP_CLOSE_SESSION;
                buf[8..16].copy_from_slice(&session_id.to_le_bytes());
            }
            Self::Ping => {
                buf[5] = OP_PING;
            }
        }
        Ok(buf)
    }

    /// Strictly validates and decodes an 88-byte request slice.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() != REQUEST_LEN {
            return Err(WireError::WrongLength);
        }
        if bytes[0..4] != MAGIC {
            return Err(WireError::BadMagic);
        }
        if bytes[4] != VERSION {
            return Err(WireError::UnsupportedVersion);
        }
        let opcode = bytes[5];
        let port = u16::from_le_bytes([bytes[6], bytes[7]]);
        let session_id = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        let sid_len = bytes[16] as usize;
        if bytes[17..20] != [0, 0, 0] {
            return Err(WireError::NonZeroReserved);
        }
        match opcode {
            OP_OPEN_LOOPBACK => {
                if port == 0 {
                    return Err(WireError::InvalidPort);
                }
                if session_id != 0 {
                    return Err(WireError::InvalidSessionId);
                }
                if !(MIN_SID_BYTES..=MAX_SID_BYTES).contains(&sid_len) {
                    return Err(WireError::InvalidSidLength);
                }
                if bytes[20 + sid_len..REQUEST_LEN].iter().any(|&b| b != 0) {
                    return Err(WireError::NonZeroSidPadding);
                }
                Ok(Self::OpenAppContainerLoopback {
                    port,
                    sid: bytes[20..20 + sid_len].to_vec(),
                })
            }
            OP_CLOSE_SESSION => {
                if port != 0 {
                    return Err(WireError::InvalidPort);
                }
                if session_id == 0 {
                    return Err(WireError::InvalidSessionId);
                }
                if sid_len != 0 {
                    return Err(WireError::InvalidSidLength);
                }
                if bytes[20..REQUEST_LEN].iter().any(|&b| b != 0) {
                    return Err(WireError::NonZeroSidPadding);
                }
                Ok(Self::CloseSession { session_id })
            }
            OP_PING => {
                if port != 0 {
                    return Err(WireError::InvalidPort);
                }
                if session_id != 0 {
                    return Err(WireError::InvalidSessionId);
                }
                if sid_len != 0 {
                    return Err(WireError::InvalidSidLength);
                }
                if bytes[20..REQUEST_LEN].iter().any(|&b| b != 0) {
                    return Err(WireError::NonZeroSidPadding);
                }
                Ok(Self::Ping)
            }
            _ => Err(WireError::UnknownOpcode),
        }
    }
}

/// Deterministic status code returned in [`Response`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    BadRequest = 1,
    UnauthorizedClient = 2,
    PortNotOwnedByCaller = 3,
    InvalidSid = 4,
    WfpError = 5,
    LoopbackExemptError = 6,
    SessionNotFound = 7,
    ResourceExhausted = 8,
}

impl Status {
    fn from_u8(code: u8) -> Result<Self, WireError> {
        match code {
            0 => Ok(Self::Ok),
            1 => Ok(Self::BadRequest),
            2 => Ok(Self::UnauthorizedClient),
            3 => Ok(Self::PortNotOwnedByCaller),
            4 => Ok(Self::InvalidSid),
            5 => Ok(Self::WfpError),
            6 => Ok(Self::LoopbackExemptError),
            7 => Ok(Self::SessionNotFound),
            8 => Ok(Self::ResourceExhausted),
            _ => Err(WireError::UnknownStatus),
        }
    }
}

/// Fixed 20-byte reply from `hilo-netguard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Response {
    pub status: Status,
    pub session_id: u64,
    pub win32_error: u32,
}

impl Response {
    #[must_use]
    pub const fn ok(session_id: u64) -> Self {
        Self {
            status: Status::Ok,
            session_id,
            win32_error: 0,
        }
    }

    #[must_use]
    pub const fn err(status: Status, win32_error: u32) -> Self {
        Self {
            status,
            session_id: 0,
            win32_error,
        }
    }

    #[must_use]
    pub fn encode(&self) -> [u8; RESPONSE_LEN] {
        let mut buf = [0u8; RESPONSE_LEN];
        buf[0..4].copy_from_slice(&MAGIC);
        buf[4] = VERSION;
        buf[5] = self.status as u8;
        // bytes[6..8] = 0 (reserved)
        buf[8..16].copy_from_slice(&self.session_id.to_le_bytes());
        buf[16..20].copy_from_slice(&self.win32_error.to_le_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() != RESPONSE_LEN {
            return Err(WireError::WrongLength);
        }
        if bytes[0..4] != MAGIC {
            return Err(WireError::BadMagic);
        }
        if bytes[4] != VERSION {
            return Err(WireError::UnsupportedVersion);
        }
        let status = Status::from_u8(bytes[5])?;
        if bytes[6..8] != [0, 0] {
            return Err(WireError::NonZeroReserved);
        }
        let session_id = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        let win32_error = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        Ok(Self {
            status,
            session_id,
            win32_error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_appcontainer_sid() -> Vec<u8> {
        // Revision=1, SubAuthorityCount=8, Authority=[0,0,0,0,0,15], SubAuth[0]=2, SubAuth[1..8]=1..=7
        let mut sid = vec![1u8, 8, 0, 0, 0, 0, 0, 15];
        sid.extend_from_slice(&2u32.to_le_bytes());
        for i in 1u32..=7 {
            sid.extend_from_slice(&i.to_le_bytes());
        }
        assert_eq!(sid.len(), 40);
        sid
    }

    #[test]
    fn roundtrip_open_close_and_ping_frames() {
        let sid = sample_appcontainer_sid();
        for req in [
            Request::OpenAppContainerLoopback {
                port: 43127,
                sid: sid.clone(),
            },
            Request::CloseSession { session_id: 99 },
            Request::Ping,
        ] {
            let encoded = req.encode().unwrap();
            assert_eq!(encoded.len(), REQUEST_LEN);
            assert_eq!(Request::decode(&encoded).unwrap(), req);
        }

        for resp in [
            Response::ok(42),
            Response::err(Status::PortNotOwnedByCaller, 5),
        ] {
            let encoded = resp.encode();
            assert_eq!(encoded.len(), RESPONSE_LEN);
            assert_eq!(Response::decode(&encoded).unwrap(), resp);
        }
    }

    #[test]
    fn rejects_malformed_padded_or_ambiguous_frames() {
        assert_eq!(Request::decode(&[0u8; 87]), Err(WireError::WrongLength));
        let mut ping = Request::Ping.encode().unwrap();
        ping[18] = 1;
        assert_eq!(Request::decode(&ping), Err(WireError::NonZeroReserved));

        let mut open = Request::OpenAppContainerLoopback {
            port: 8080,
            sid: sample_appcontainer_sid(),
        }
        .encode()
        .unwrap();
        open[87] = 0xFF;
        assert_eq!(Request::decode(&open), Err(WireError::NonZeroSidPadding));

        assert_eq!(
            Request::OpenAppContainerLoopback {
                port: 0,
                sid: sample_appcontainer_sid()
            }
            .encode(),
            Err(WireError::InvalidPort)
        );
        assert_eq!(
            Request::CloseSession { session_id: 0 }.encode(),
            Err(WireError::InvalidSessionId)
        );
    }
}
