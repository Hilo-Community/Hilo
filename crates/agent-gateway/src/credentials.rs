//! Keys never cross the Host boundary. No file, environment or in-memory fallback keystore.
use agent_registry::profiles::{provider_profile, ProviderProfile};
use hyper::header::{HeaderName, HeaderValue};
use std::fmt;
use zeroize::Zeroizing;

const SERVICE: &str = "dev.hilo.desktop.provider-api-key";
const MAX_SECRET_BYTES: usize = 8192;

/// Upstream provider authentication material resolved strictly in trusted Host memory.
/// Deliberately omits `Clone`, `Debug`, `Display`, and `Serialize` so secrets cannot leak.
pub struct HostCredential {
    pub header_name: HeaderName,
    pub header_value: Zeroizing<String>,
}

impl HostCredential {
    /// Validates and builds the HTTP authentication header for `profile` from a raw secret.
    pub fn from_secret(
        profile: &ProviderProfile,
        secret: Zeroizing<String>,
    ) -> Result<Self, CredentialError> {
        validate_secret(&secret)?;
        let header_name = HeaderName::try_from(&profile.key_header)
            .map_err(|_| CredentialError::InvalidSecret("invalid provider key header name"))?;
        let combined = Zeroizing::new(format!("{}{}", profile.key_prefix, secret.as_str()));
        if combined.is_empty() {
            return Err(CredentialError::InvalidSecret(
                "provider credential header value is empty",
            ));
        }
        let checked = HeaderValue::from_str(&combined).map_err(|_| {
            CredentialError::InvalidSecret("invalid provider credential characters")
        })?;
        drop(checked);
        Ok(Self {
            header_name,
            header_value: combined,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    UnknownProvider(String),
    NotFound(String),
    InvalidSecret(&'static str),
    StoreUnavailable(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProvider(id) => write!(f, "unknown provider {id}"),
            Self::NotFound(id) => write!(f, "no Host credential stored for provider {id}"),
            Self::InvalidSecret(reason) => write!(f, "invalid provider credential: {reason}"),
            Self::StoreUnavailable(reason) => {
                write!(f, "Host credential store unavailable: {reason}")
            }
        }
    }
}

impl std::error::Error for CredentialError {}

/// Host-side vault / OS keychain abstraction for `HostMediated` provider authentication.
/// Secrets resolved here are injected at L7 by `AgentGateway` and never cross into sandboxes.
pub trait HostCredentialProvider: Send + Sync {
    fn resolve_credential(&self, provider_id: &str) -> Result<HostCredential, CredentialError>;
}

/// Production credential provider backed by the OS native keychain
/// (Apple Keychain, Linux Secret Service, Windows Credential Manager).
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringCredentialProvider;

impl HostCredentialProvider for KeyringCredentialProvider {
    fn resolve_credential(&self, provider_id: &str) -> Result<HostCredential, CredentialError> {
        let profile = provider_profile(provider_id)
            .ok_or_else(|| CredentialError::UnknownProvider(provider_id.into()))?;
        let secret = match entry(provider_id)
            .map_err(CredentialError::StoreUnavailable)?
            .get_password()
        {
            Ok(key) => Zeroizing::new(key),
            Err(keyring::Error::NoEntry) => {
                return Err(CredentialError::NotFound(provider_id.into()))
            }
            Err(_) => {
                return Err(CredentialError::StoreUnavailable(
                    "could not read key from OS credential store".into(),
                ))
            }
        };
        HostCredential::from_secret(profile, secret)
    }
}

fn validate_secret(key: &str) -> Result<(), CredentialError> {
    if key.is_empty() || key.len() > MAX_SECRET_BYTES || key.contains(['\r', '\n', '\0']) {
        return Err(CredentialError::InvalidSecret(
            "secret must be 1..=8192 bytes without control line breaks or NUL",
        ));
    }
    Ok(())
}

fn entry(provider: &str) -> Result<keyring::Entry, String> {
    if provider_profile(provider).is_none() {
        return Err("Unknown provider".into());
    }
    keyring::Entry::new(SERVICE, provider).map_err(|_| "OS credential store is unavailable".into())
}

pub fn store_key(provider: &str, key: Zeroizing<String>) -> Result<(), String> {
    validate_secret(&key).map_err(|_| String::from("Invalid provider API key"))?;
    entry(provider)?
        .set_password(&key)
        .map_err(|_| "Could not save key in OS credential store".into())
}

pub fn read_key(provider: &str) -> Result<Option<Zeroizing<String>>, String> {
    match entry(provider)?.get_password() {
        Ok(key) => Ok(Some(Zeroizing::new(key))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("Could not read key from OS credential store".into()),
    }
}

pub fn remove_key(provider: &str) -> Result<(), String> {
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("Could not remove key from OS credential store".into()),
    }
}
