//! Reviewed, bundled agent knowledge. The ACP session layer never branches on agent names.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::OnceLock,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderLocality {
    #[default]
    PublicHttps,
    LocalLoopback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub upstream: String,
    pub key_header: String,
    pub key_prefix: String,
    /// Exact DNS names, never suffixes or wildcard patterns.
    pub account_hosts: Vec<String>,
    #[serde(default)]
    pub locality: ProviderLocality,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupFile {
    pub path: String,
    pub content: String,
}

/// A reviewed runtime needed by a particular adapter version on one platform.
/// Downloading and verification belong to the registry; session code sees only an env override.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeArtifact {
    pub id: String,
    pub adapter_version: String,
    pub version: String,
    pub target: String,
    pub url: String,
    pub sha512: String,
    pub program: String,
    pub variable: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentProfile {
    pub id: String,
    pub providers: Vec<String>,
    /// Environment variable -> subdirectory of the private home.
    pub home_variables: BTreeMap<String, String>,
    pub environment: BTreeMap<String, String>,
    pub setup: Vec<SetupFile>,
    /// Provider ID -> variable consumed by an agent without ACP gateway auth.
    pub base_url_variables: BTreeMap<String, Vec<String>>,
    pub token_variables: BTreeMap<String, Vec<String>>,
    /// Provider ID -> reviewed path suffix appended to the session gateway base URL.
    #[serde(default)]
    pub provider_base_url_suffixes: BTreeMap<String, String>,
    /// Provider ID -> reviewed non-secret environment variables set in Host-mediated mode.
    #[serde(default)]
    pub provider_environment: BTreeMap<String, BTreeMap<String, String>>,
    /// Preference order only: a method must also be advertised at runtime.
    pub account_methods: Vec<String>,
    /// macOS preference domains the agent must read to start (through `cfprefsd`, read-only,
    /// exact names); see `SandboxSpec::preference_domains`.
    #[serde(default)]
    pub preference_domains: Vec<String>,
    /// Loopback ports the agent's browser sign-in listens on (macOS). Without a Host that can
    /// open the page and allow the port, the agent is told not to use a browser at all.
    #[serde(default)]
    pub login_callback_ports: Vec<u16>,
    #[serde(default)]
    pub runtimes: Vec<RuntimeArtifact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profiles {
    providers: Vec<ProviderProfile>,
    agents: Vec<AgentProfile>,
}

fn profiles() -> &'static Profiles {
    static PROFILES: OnceLock<Profiles> = OnceLock::new();
    PROFILES.get_or_init(|| {
        serde_json::from_str(include_str!("profiles.json"))
            .expect("bundled agent profiles must be valid")
    })
}

pub fn provider_profile(id: &str) -> Option<&'static ProviderProfile> {
    profiles().providers.iter().find(|profile| profile.id == id)
}

/// Unknown agents get an empty profile and therefore no upstream or login hosts.
pub fn agent_profile(id: &str) -> AgentProfile {
    profiles()
        .agents
        .iter()
        .find(|profile| profile.id == id)
        .cloned()
        .unwrap_or_else(|| AgentProfile {
            id: id.into(),
            ..AgentProfile::default()
        })
}

pub fn provider_profiles() -> &'static [ProviderProfile] {
    &profiles().providers
}

fn has_forbidden_origin_path(path: &str) -> bool {
    if path.contains(['\\', '@', '?', '#', '\0'])
        || path.contains("//")
        || path.split('/').any(|seg| seg == ".." || seg == ".")
    {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") || lower.contains("%00")
}

fn valid_public_dns_host(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && !host.ends_with('.')
        && host.parse::<IpAddr>().is_err()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && ![
            ".localhost",
            ".local",
            ".internal",
            ".test",
            ".invalid",
            ".example",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

/// Parses a strict loopback HTTP origin (`http://127.0.0.1:<port>[/path]` or
/// `http://[::1]:<port>[/path]`). Rejects `https://`, `localhost`, non-loopback IPs,
/// credentials, queries, fragments, and path traversal.
pub fn parse_loopback_http_origin(raw: &str) -> Result<(String, u16, String), String> {
    if raw.contains(['?', '#', '@', '\\', '\0']) || raw.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Err(format!(
            "local loopback destination must not contain credentials, query, fragment, or control characters: {raw}"
        ));
    }
    let rest = raw.strip_prefix("http://").ok_or_else(|| {
        format!("local loopback destination must use lowercase http:// scheme: {raw}")
    })?;
    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (host, port_str) = if let Some(after_open) = authority.strip_prefix('[') {
        let (addr, tail) = after_open
            .split_once(']')
            .ok_or_else(|| format!("malformed IPv6 loopback authority: {raw}"))?;
        let ip = addr
            .parse::<Ipv6Addr>()
            .map_err(|_| format!("invalid IPv6 loopback literal: {raw}"))?;
        if ip != Ipv6Addr::LOCALHOST || addr != "::1" {
            return Err(format!("local loopback IPv6 host must be [::1]: {raw}"));
        }
        let port = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("local loopback destination requires an explicit port: {raw}"))?;
        ("[::1]".to_owned(), port)
    } else {
        let (addr, port) = authority
            .rsplit_once(':')
            .ok_or_else(|| format!("local loopback destination requires an explicit port: {raw}"))?;
        let ip = addr
            .parse::<Ipv4Addr>()
            .map_err(|_| format!("local loopback host must be a literal loopback IP (never localhost): {raw}"))?;
        if ip != Ipv4Addr::LOCALHOST || addr != "127.0.0.1" {
            return Err(format!("local loopback IPv4 host must be 127.0.0.1: {raw}"));
        }
        ("127.0.0.1".to_owned(), port)
    };
    let port: u16 = port_str
        .parse()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| format!("invalid local loopback port: {raw}"))?;
    if !raw_path.is_empty() && has_forbidden_origin_path(raw_path) {
        return Err(format!("invalid local loopback base path: {raw}"));
    }
    let normalized_base = if raw_path.is_empty() || raw_path == "/" {
        String::new()
    } else {
        raw_path.trim_end_matches('/').to_owned()
    };
    Ok((host, port, normalized_base))
}

/// Validates a `ProviderProfile` strictly according to its `ProviderLocality`.
pub fn validate_provider_profile(provider: &ProviderProfile) -> Result<(), String> {
    if provider.id.is_empty()
        || !provider
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!("invalid provider id: {}", provider.id));
    }
    match provider.locality {
        ProviderLocality::PublicHttps => {
            if !provider.upstream.starts_with("https://") {
                return Err(format!(
                    "public provider {} upstream must start with https://",
                    provider.id
                ));
            }
            if provider.upstream.contains(['?', '#', '@', '\\', '\0']) {
                return Err(format!(
                    "public provider {} upstream must not carry credentials, query, or fragment",
                    provider.id
                ));
            }
            let after_scheme = provider
                .upstream
                .strip_prefix("https://")
                .unwrap_or_default();
            let authority = after_scheme.split('/').next().unwrap_or_default();
            let host = authority
                .rsplit_once(':')
                .map_or(authority, |(h, _)| h);
            if !valid_public_dns_host(host) {
                return Err(format!(
                    "public provider {} upstream host must be a public DNS name",
                    provider.id
                ));
            }
            if provider.account_hosts.is_empty() {
                return Err(format!(
                    "public provider {} must list at least one account host",
                    provider.id
                ));
            }
            for host in &provider.account_hosts {
                if !valid_public_dns_host(host) {
                    return Err(format!(
                        "public provider {} has invalid account host {host}",
                        provider.id
                    ));
                }
            }
            if provider.key_header.is_empty() {
                return Err(format!(
                    "public provider {} must define keyHeader",
                    provider.id
                ));
            }
            Ok(())
        }
        ProviderLocality::LocalLoopback => {
            parse_loopback_http_origin(&provider.upstream)?;
            if !provider.account_hosts.is_empty() {
                return Err(format!(
                    "local loopback provider {} must not declare public accountHosts",
                    provider.id
                ));
            }
            if !provider.key_header.is_empty() || !provider.key_prefix.is_empty() {
                return Err(format!(
                    "local loopback provider {} must not configure secret injection headers",
                    provider.id
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeSet,
        path::{Component, Path},
    };

    #[test]
    fn unknown_agents_have_no_implicit_network_or_authentication() {
        let profile = agent_profile("unreviewed-agent");
        assert!(profile.providers.is_empty());
        assert!(profile.environment.is_empty());
        assert!(profile.account_methods.is_empty());
        assert!(profile.setup.is_empty());
    }

    #[test]
    fn bundled_profiles_reference_known_providers_and_contain_only_relative_setup() {
        let profiles = profiles();
        let mut ids = BTreeSet::new();
        for provider in &profiles.providers {
            assert!(ids.insert(&provider.id));
            validate_provider_profile(provider)
                .unwrap_or_else(|err| panic!("invalid provider {}: {err}", provider.id));
        }
        let local = provider_profile("local-ollama").expect("local-ollama provider must exist");
        assert_eq!(local.locality, ProviderLocality::LocalLoopback);
        assert_eq!(local.protocol, "openai");
        assert_eq!(local.upstream, "http://127.0.0.1:11434/v1");
        assert!(local.account_hosts.is_empty());
        ids.clear();
        for agent in &profiles.agents {
            assert!(ids.insert(&agent.id));
            for runtime in &agent.runtimes {
                assert!(runtime.url.starts_with("https://registry.npmjs.org/"));
                assert_eq!(runtime.sha512.len(), 128);
                assert!(runtime.sha512.bytes().all(|b| b.is_ascii_hexdigit()));
                assert!(crate::archive::safe_relative(&runtime.program).is_some());
                assert!(crate::archive::safe_relative(&runtime.id).is_some());
                assert!(runtime
                    .variable
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b == b'_'));
            }
            for provider in &agent.providers {
                assert!(provider_profile(provider).is_some());
            }
            assert!(agent.login_callback_ports.len() <= 4);
            assert!(agent.login_callback_ports.iter().all(|port| *port >= 1024));
            for domain in &agent.preference_domains {
                assert!(domain.contains('.'));
                assert!(domain.split('.').all(|label| !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')));
            }
            for path in agent
                .home_variables
                .values()
                .chain(agent.setup.iter().map(|file| &file.path))
            {
                assert!(!path.is_empty());
                assert!(Path::new(path)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))));
            }
            for provider in agent
                .base_url_variables
                .keys()
                .chain(agent.token_variables.keys())
                .chain(agent.provider_base_url_suffixes.keys())
                .chain(agent.provider_environment.keys())
            {
                assert!(agent.providers.contains(provider));
            }
            for suffix in agent.provider_base_url_suffixes.values() {
                assert!(
                    suffix.starts_with('/')
                        && !suffix.ends_with('/')
                        && !suffix.contains("//")
                        && !suffix.contains("..")
                        && !suffix.contains(['\\', '?', '#', '@', '\0'])
                );
            }
            for vars in agent.provider_environment.values() {
                for (key, value) in vars {
                    assert!(
                        !key.is_empty()
                            && key
                                .bytes()
                                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    );
                    assert!(!value.contains('\0'));
                }
            }
        }
    }

    #[test]
    fn provider_locality_validation_is_strictly_separated() {
        let mut public = provider_profile("openai").unwrap().clone();
        assert_eq!(public.locality, ProviderLocality::PublicHttps);
        assert!(validate_provider_profile(&public).is_ok());

        for bad_public in [
            "http://api.openai.com/v1",
            "https://127.0.0.1:11434/v1",
            "https://[::1]:11434/v1",
            "https://localhost/v1",
            "https://api.openai.com/v1?x=1",
            "https://user:pass@api.openai.com/v1",
        ] {
            public.upstream = bad_public.into();
            assert!(
                validate_provider_profile(&public).is_err(),
                "PublicHttps must refuse {bad_public}"
            );
        }

        let mut local = provider_profile("local-ollama").unwrap().clone();
        assert_eq!(local.locality, ProviderLocality::LocalLoopback);
        assert!(validate_provider_profile(&local).is_ok());

        local.upstream = "http://[::1]:11434/v1".into();
        assert!(validate_provider_profile(&local).is_ok());

        for bad_local in [
            "https://127.0.0.1:11434/v1",
            "http://localhost:11434/v1",
            "http://127.0.0.1/v1",
            "http://127.0.0.1:0/v1",
            "http://192.168.1.10:11434/v1",
            "http://10.0.0.1:11434/v1",
            "http://api.openai.com:443/v1",
            "http://user:pass@127.0.0.1:11434/v1",
            "http://127.0.0.1:11434/v1?foo=bar",
            "http://127.0.0.1:11434/v1#frag",
            "http://127.0.0.1:11434/v1/../secret",
        ] {
            local.upstream = bad_local.into();
            assert!(
                validate_provider_profile(&local).is_err(),
                "LocalLoopback must refuse {bad_local}"
            );
        }

        local.upstream = "http://127.0.0.1:11434/v1".into();
        local.account_hosts = vec!["example.com".into()];
        assert!(validate_provider_profile(&local).is_err());

        local.account_hosts.clear();
        local.key_header = "authorization".into();
        assert!(validate_provider_profile(&local).is_err());
    }
}
