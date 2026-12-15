//! One Host-owned L7 reverse-proxy per agent session. The sandbox can only reach this loopback
//! port (`127.0.0.1:<ephemeral>`). No forward `HTTP CONNECT` proxy or dynamic MITM TLS CA exists:
//! the Host terminates local HTTP/1.1 authenticated by an ephemeral session `ProxyBearerToken`,
//! validates the exact `LOT-013` HTTPS destination, authorizes and journals every outbound call
//! through `ToolBroker`, injects the real `HostMediated` credential in Host memory, and opens the
//! upstream TLS connection with `3xx` redirects strictly blocked.
//!
//! On the same loopback port, `POST /hilo-mcp` serves the Host's MCP relay behind an independent
//! `ProxyBearerToken` so standard ACP agents reach local MCP without widening sandbox network rules.
pub mod credentials;
pub mod network;

use agent_registry::profiles::{parse_loopback_http_origin, ProviderLocality, ProviderProfile};
use bytes::Bytes;
use credentials::HostCredentialProvider;
use futures_util::{Stream, TryStreamExt};
use host_core::AuthorizedDestination;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    header::{HeaderMap, HeaderValue},
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU16, AtomicU64, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    thread,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, Semaphore},
    task::JoinSet,
};
use url::Url;
use zeroize::Zeroizing;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, Error>;
type ChunkSender = mpsc::Sender<Result<Frame<Bytes>, Error>>;

/// The MCP relay's path on the gateway port.
pub const MCP_PATH: &str = "/hilo-mcp";
/// Prefix under which L7 provider routes are exposed (`/provider/<provider_id>/...`).
pub const PROVIDER_PATH_PREFIX: &str = "/provider";
/// Maximum size of one MCP JSON-RPC request body (1 MiB).
pub const MAX_MCP_REQUEST_BYTES: usize = 1024 * 1024;
/// Maximum size of one outbound provider request body (4 MiB).
pub const MAX_PROVIDER_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// Maximum size of one inbound provider response / SSE stream (8 MiB).
pub const MAX_PROVIDER_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

const MAX_CONNECTIONS: usize = 32;
const MAX_PROVIDER_REQUESTS_PER_SESSION: u64 = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECTION_WALL_TIMEOUT: Duration = Duration::from_secs(180);

/// Ephemeral 256-bit session bearer token (64 lowercase hex ASCII bytes).
/// Deliberately omits `Display`, `Serialize`, and secret-exposing `Debug`.
#[derive(Clone)]
pub struct ProxyBearerToken(Zeroizing<String>);

impl ProxyBearerToken {
    /// Generates a fresh 32-byte token from the OS CSPRNG.
    pub fn generate() -> io::Result<Self> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| io::Error::other("session token generation failed"))?;
        let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self(Zeroizing::new(hex)))
    }

    /// Constant-time comparison against `candidate`. Empty inputs are always rejected.
    #[must_use]
    pub fn verify(&self, candidate: &str) -> bool {
        !candidate.is_empty()
            && constant_time_eq::constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }

    /// Controlled accessor for trusted Host launch wiring (session token only, never an API key).
    #[must_use]
    pub fn expose_session_token(&self) -> &str {
        self.0.as_str()
    }
}

/// Answers one MCP JSON-RPC message of the agent: `Some` response, or `None` when there is
/// nothing to send back (a notification). Errors are internal failures, not policy denials.
pub type McpHandler = Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;

/// The session's MCP relay: where the agent reaches it, and where the Host installs the
/// handler. Until a handler is installed the relay answers 503.
#[derive(Clone)]
pub struct McpRelaySlot {
    url: String,
    token: ProxyBearerToken,
    handler: Arc<Mutex<Option<McpHandler>>>,
}

impl McpRelaySlot {
    pub fn url(&self) -> &str {
        &self.url
    }
    /// The `Authorization` header value the agent must send.
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.token.expose_session_token())
    }
    pub fn install(&self, handler: McpHandler) {
        if let Ok(mut slot) = self.handler.lock() {
            *slot = Some(handler);
        }
    }
}

/// Host-only, non-secret transport evidence. Never records URLs, bodies, or headers.
#[derive(Default)]
pub struct GatewayMetrics {
    attempted: AtomicU64,
    responses: AtomicU64,
    last_status: AtomicU16,
}

#[derive(Debug, Clone, Copy)]
pub struct GatewaySnapshot {
    pub attempted: u64,
    pub responses: u64,
    pub last_status: Option<u16>,
}

impl GatewayMetrics {
    pub fn snapshot(&self) -> GatewaySnapshot {
        let status = self.last_status.load(Ordering::Relaxed);
        GatewaySnapshot {
            attempted: self.attempted.load(Ordering::Relaxed),
            responses: self.responses.load(Ordering::Relaxed),
            last_status: (status != 0).then_some(status),
        }
    }
}

/// Exact destination validated against both the signed `LOT-013` contract and the reviewed
/// `ProviderProfile` (`PublicHttps` public DNS origin or `LocalLoopback` literal loopback origin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedDestination {
    pub provider_id: String,
    pub locality: ProviderLocality,
    pub host: String,
    pub port: u16,
    pub base_path: String,
    pub canonical_base_url: String,
}

impl ValidatedDestination {
    #[must_use]
    pub fn scheme(&self) -> &'static str {
        match self.locality {
            ProviderLocality::PublicHttps => "https",
            ProviderLocality::LocalLoopback => "http",
        }
    }

    /// Validates that `destination` strictly satisfies `provider.locality` and matches
    /// `provider.upstream` in `(scheme, host, port, base_path)`.
    pub fn from_contract(destination: &str, provider: &ProviderProfile) -> Result<Self, String> {
        if provider.id.is_empty()
            || !provider
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("invalid provider identifier".into());
        }
        match provider.locality {
            ProviderLocality::PublicHttps => {
                let (contract_host, contract_port, contract_base) =
                    parse_https_origin(destination)?;
                let (profile_host, profile_port, profile_base) =
                    parse_https_origin(&provider.upstream)?;
                if contract_host != profile_host
                    || contract_port != profile_port
                    || contract_base != profile_base
                {
                    return Err(format!(
                        "LOT-013 destination {destination} does not match approved provider origin {}",
                        provider.upstream
                    ));
                }
                let authority = if contract_port == 443 {
                    contract_host.clone()
                } else {
                    format!("{contract_host}:{contract_port}")
                };
                let canonical_base_url = format!("https://{authority}{contract_base}");
                Ok(Self {
                    provider_id: provider.id.clone(),
                    locality: ProviderLocality::PublicHttps,
                    host: contract_host,
                    port: contract_port,
                    base_path: contract_base,
                    canonical_base_url,
                })
            }
            ProviderLocality::LocalLoopback => {
                let (contract_host, contract_port, contract_base) =
                    parse_loopback_http_origin(destination)?;
                let (profile_host, profile_port, profile_base) =
                    parse_loopback_http_origin(&provider.upstream)?;
                if contract_host != profile_host
                    || contract_port != profile_port
                    || contract_base != profile_base
                {
                    return Err(format!(
                        "LOT-013 destination {destination} does not match approved local loopback origin {}",
                        provider.upstream
                    ));
                }
                let canonical_base_url =
                    format!("http://{contract_host}:{contract_port}{contract_base}");
                Ok(Self {
                    provider_id: provider.id.clone(),
                    locality: ProviderLocality::LocalLoopback,
                    host: contract_host,
                    port: contract_port,
                    base_path: contract_base,
                    canonical_base_url,
                })
            }
        }
    }

    /// Resolves a local origin-form `/provider/<provider_id>/...` request URI to an upstream
    /// `Url` without `Url::join`, re-verifying exact `(scheme, host, port)` and `base_path`.
    pub fn resolve_request_uri(&self, uri: &hyper::Uri) -> Result<Url, &'static str> {
        if uri.scheme().is_some() || uri.authority().is_some() {
            return Err("absolute proxy URLs are forbidden");
        }
        let raw_path = uri.path();
        if has_forbidden_path_encoding(raw_path) {
            return Err("traversal or authority characters in path are forbidden");
        }
        let path_and_query = uri.path_and_query().ok_or("missing path")?.as_str();
        let prefix = format!("{PROVIDER_PATH_PREFIX}/{}", self.provider_id);
        let assembled = if path_and_query == prefix {
            self.canonical_base_url.clone()
        } else if let Some(query) = path_and_query.strip_prefix(&format!("{prefix}?")) {
            format!("{}?{query}", self.canonical_base_url)
        } else if let Some(suffix) = path_and_query.strip_prefix(&format!("{prefix}/")) {
            if suffix.starts_with('/') {
                return Err("double-slash authority escape is forbidden");
            }
            format!("{}/{suffix}", self.canonical_base_url)
        } else {
            return Err("wrong provider route");
        };
        let url = Url::parse(&assembled).map_err(|_| "invalid upstream URL")?;
        if url.scheme() != self.scheme()
            || url.host_str() != Some(self.host.as_str())
            || url.port_or_known_default() != Some(self.port)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("upstream URL escaped exact provider origin");
        }
        if !self.base_path.is_empty()
            && url.path() != self.base_path
            && !url.path().starts_with(&format!("{}/", self.base_path))
        {
            return Err("upstream URL escaped provider base path");
        }
        Ok(url)
    }
}

fn parse_https_origin(raw: &str) -> Result<(String, u16, String), String> {
    let url = Url::parse(raw).map_err(|_| format!("invalid HTTPS destination URL: {raw}"))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "destination must be an exact https:// origin without credentials, query or fragment: {raw}"
        ));
    }
    let raw_after_scheme = raw
        .strip_prefix("https://")
        .ok_or_else(|| format!("destination scheme must be lowercase https://: {raw}"))?;
    let raw_authority = raw_after_scheme.split('/').next().unwrap_or_default();
    let raw_host = raw_authority
        .rsplit_once(':')
        .map_or(raw_authority, |(h, _)| h);
    if !network::valid_host(raw_host) {
        return Err(format!(
            "destination host must be a valid public DNS name: {raw}"
        ));
    }
    let host = url
        .host_str()
        .filter(|h| network::valid_host(h))
        .ok_or_else(|| format!("invalid destination host: {raw}"))?
        .to_owned();
    let port = url
        .port_or_known_default()
        .filter(|p| *p != 0)
        .ok_or_else(|| format!("invalid destination port: {raw}"))?;
    let path = url.path();
    if has_forbidden_path_encoding(path) {
        return Err(format!("invalid destination base path: {raw}"));
    }
    let normalized_base = if path == "/" {
        String::new()
    } else {
        path.trim_end_matches('/').to_owned()
    };
    Ok((host, port, normalized_base))
}

fn has_forbidden_path_encoding(path: &str) -> bool {
    if path.contains(['\\', '@', '\0']) || path.split('/').any(|seg| seg == ".." || seg == ".") {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") || lower.contains("%00")
}

/// Non-secret metadata passed to `ToolBroker` for policy evaluation, budget reservation, and
/// durable intent recording on every outbound `/provider/...` call.
#[derive(Debug, Clone)]
pub struct EgressCallContext {
    pub method: String,
    pub sanitized_target: String,
}

/// Outcome returned from the L7 transfer to settle the `ToolBroker` durable intent.
#[derive(Debug, Clone)]
pub struct EgressTransferOutcome {
    pub succeeded: bool,
    pub summary: String,
    pub not_started: bool,
}

#[derive(Debug, Clone)]
pub enum EgressDenial {
    Policy(String),
    BudgetExhausted(String),
    BrokerFailure(String),
}

pub type EgressStep = Box<dyn FnOnce() -> Result<EgressTransferOutcome, String> + Send>;
pub type EgressBrokerGate =
    Arc<dyn Fn(&EgressCallContext, EgressStep) -> Result<(), EgressDenial> + Send + Sync>;

#[derive(Clone, Copy)]
enum UpstreamDialer {
    PublicHttps,
    LocalLoopback,
    LoopbackMock(SocketAddr),
}

/// Upstream authentication mode for one L7 provider route.
pub enum ProviderAuth {
    /// A Codex device-login session using fixed OpenAI HTTPS routes.
    CodexAccount,
    /// Public HTTPS providers: resolves a Host secret via `HostCredentialProvider` (OS keyring)
    /// and injects it at L7. Refused for `LocalLoopback` destinations.
    HostSecret(Arc<dyn HostCredentialProvider>),
    /// Loopback-only local providers (e.g. Ollama): explicitly bound to
    /// `AuthorizedDestination::LocalOnly` and `ProviderLocality::LocalLoopback`, never reads
    /// from the OS keyring and never injects upstream credentials.
    LocalUnauthenticated {
        authorized_destination: AuthorizedDestination,
    },
}

pub struct L7ProviderConfig {
    pub destination: ValidatedDestination,
    pub auth: ProviderAuth,
    pub broker_gate: EgressBrokerGate,
    dialer: UpstreamDialer,
}

impl L7ProviderConfig {
    pub fn new(
        destination: ValidatedDestination,
        credentials: Arc<dyn HostCredentialProvider>,
        broker_gate: EgressBrokerGate,
    ) -> Self {
        Self {
            destination,
            auth: ProviderAuth::HostSecret(credentials),
            broker_gate,
            dialer: UpstreamDialer::PublicHttps,
        }
    }

    pub fn codex_account(broker_gate: EgressBrokerGate) -> Self {
        Self {
            destination: codex_destination("chatgpt.com"),
            auth: ProviderAuth::CodexAccount,
            broker_gate,
            dialer: UpstreamDialer::PublicHttps,
        }
    }

    /// Configures a strict loopback-only local provider (e.g. `local-ollama`) with no secret
    /// injection. Fails closed unless `destination.locality == ProviderLocality::LocalLoopback`
    /// and `authorized_destination == AuthorizedDestination::LocalOnly`.
    pub fn new_local_loopback(
        destination: ValidatedDestination,
        authorized_destination: AuthorizedDestination,
        broker_gate: EgressBrokerGate,
    ) -> Result<Self, String> {
        if destination.locality != ProviderLocality::LocalLoopback {
            return Err(
                "unauthenticated local gateway is permitted only for LocalLoopback providers"
                    .into(),
            );
        }
        if authorized_destination != AuthorizedDestination::LocalOnly {
            return Err(
                "unauthenticated local gateway requires AuthorizedDestination::LocalOnly".into(),
            );
        }
        Ok(Self {
            destination,
            auth: ProviderAuth::LocalUnauthenticated {
                authorized_destination,
            },
            broker_gate,
            dialer: UpstreamDialer::LocalLoopback,
        })
    }

    /// Test-only loopback transport override. Keeps 100% of `ValidatedDestination`, `ToolBroker`,
    /// `reqwest` redirect/timeout policy, header stripping, and `HostMediated` credential injection
    /// active while routing the final TCP socket to a local mock server on `127.0.0.1`.
    #[doc(hidden)]
    pub fn with_loopback_mock_for_testing(mut self, mock_addr: SocketAddr) -> io::Result<Self> {
        if !mock_addr.ip().is_loopback() || mock_addr.port() == 0 {
            return Err(io::Error::other(
                "mock upstream must be a non-zero loopback socket address",
            ));
        }
        self.dialer = UpstreamDialer::LoopbackMock(mock_addr);
        Ok(self)
    }
}

/// Deliberately no `Debug` or `Serialize`: even the session token is private to the launch.
#[derive(Clone)]
pub struct GatewayEndpoint {
    pub address: SocketAddr,
    pub provider_id: String,
    provider_token: ProxyBearerToken,
}

impl GatewayEndpoint {
    /// Local HTTP/1.1 L7 reverse-proxy base URL (`http://127.0.0.1:<port>/provider/<provider_id>`).
    pub fn provider_base_url(&self) -> String {
        format!(
            "http://{}{PROVIDER_PATH_PREFIX}/{}",
            self.address, self.provider_id
        )
    }

    /// Session-scoped `ProxyBearerToken` value (never a real provider secret).
    pub fn codex_account_base_url(&self) -> String {
        format!(
            "https://{}/codex-account/{}",
            self.address,
            self.provider_token.expose_session_token()
        )
    }

    pub fn session_token(&self) -> &str {
        self.provider_token.expose_session_token()
    }
}

const VERIFY_TIMEOUT: Duration = Duration::from_secs(15);

fn verification_route(
    profile: &ProviderProfile,
    destination: &ValidatedDestination,
) -> (&'static str, &'static [(&'static str, &'static str)]) {
    match profile.id.as_str() {
        "google" => ("/v1beta/models?pageSize=1", &[]),
        "anthropic" => ("/v1/models", &[("anthropic-version", "2023-06-01")]),
        "github" => ("/models", &[]),
        _ if destination.base_path.ends_with("/v1") => ("/models", &[]),
        _ => ("/v1/models", &[]),
    }
}

/// Verifies a provider API key from the Host by performing a bounded, redirect-disabled HTTPS
/// probe against the reviewed `ProviderProfile` upstream before storing the key.
/// Never logs or echoes any part of `key`.
pub async fn verify_provider_key(provider_id: &str, key: &Zeroizing<String>) -> Result<(), String> {
    verify_provider_key_with_dialer(provider_id, key, UpstreamDialer::PublicHttps).await
}

async fn verify_provider_key_with_dialer(
    provider_id: &str,
    key: &Zeroizing<String>,
    dialer: UpstreamDialer,
) -> Result<(), String> {
    let profile = agent_registry::profiles::provider_profile(provider_id)
        .ok_or_else(|| String::from("Unknown provider"))?;
    if profile.locality != ProviderLocality::PublicHttps {
        return Err(String::from(
            "Local loopback providers do not use API keys.",
        ));
    }
    let is_vertex_express_key = profile.id == "google" && key.starts_with("AQ.");
    let credential = credentials::HostCredential::from_secret(profile, key.clone())
        .map_err(|_| String::from("Invalid provider API key"))?;
    let destination = ValidatedDestination::from_contract(&profile.upstream, profile)?;
    let (probe_suffix, extra_headers) = verification_route(profile, &destination);
    let local_uri: hyper::Uri = format!(
        "{PROVIDER_PATH_PREFIX}/{}{probe_suffix}",
        destination.provider_id
    )
    .parse()
    .map_err(|_| String::from("Invalid provider verification route"))?;
    let verified_url = destination
        .resolve_request_uri(&local_uri)
        .map_err(String::from)?;

    let (client, wire_url) = match dialer {
        UpstreamDialer::PublicHttps => {
            let addresses = network::resolve_port(&destination.host, destination.port)
                .await
                .map_err(|err| {
                    if err.to_string().contains("non-public address") {
                        format!(
                            "Connection test blocked: DNS resolved {} ({}) to a private or reserved IP address.",
                            profile.name, destination.host
                        )
                    } else {
                        format!(
                            "Connection test failed: could not resolve {} ({}). Check your internet connection or DNS.",
                            profile.name, destination.host
                        )
                    }
                })?;
            let client = build_client_builder()
                .timeout(VERIFY_TIMEOUT)
                .https_only(true)
                .resolve_to_addrs(&destination.host, &addresses)
                .build()
                .map_err(|_| String::from("Could not initialize HTTPS client"))?;
            (client, verified_url)
        }
        UpstreamDialer::LocalLoopback => {
            return Err(String::from(
                "Local loopback providers do not use API keys.",
            ));
        }
        UpstreamDialer::LoopbackMock(mock_addr) => {
            if !mock_addr.ip().is_loopback() || mock_addr.port() == 0 {
                return Err(String::from("Invalid mock dialer"));
            }
            let client = build_client_builder()
                .timeout(VERIFY_TIMEOUT)
                .build()
                .map_err(|_| String::from("Could not initialize HTTP client"))?;
            let pq = match verified_url.query() {
                Some(q) => format!("{}?{q}", verified_url.path()),
                None => verified_url.path().to_owned(),
            };
            let mock_url = Url::parse(&format!("http://{mock_addr}{pq}"))
                .map_err(|_| String::from("Invalid mock verification URL"))?;
            (client, mock_url)
        }
    };

    let mut headers = HeaderMap::new();
    let mut auth_val = HeaderValue::from_str(&credential.header_value)
        .map_err(|_| String::from("Invalid provider API key"))?;
    auth_val.set_sensitive(true);
    headers.insert(credential.header_name.clone(), auth_val);
    headers.insert("accept", HeaderValue::from_static("application/json"));
    headers.insert("user-agent", HeaderValue::from_static("hilo-desktop/0.1"));
    for (name, value) in extra_headers {
        let header_name = hyper::header::HeaderName::from_static(name);
        headers.insert(header_name, HeaderValue::from_static(value));
    }

    let response = client
        .get(wire_url)
        .headers(headers)
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                format!(
                    "Connection test timed out while reaching {} ({}). Check your internet connection.",
                    profile.name, destination.host
                )
            } else {
                format!(
                    "Connection test failed: could not reach {} ({}). Check your internet connection or firewall.",
                    profile.name, destination.host
                )
            }
        })?;

    let status = response.status();
    drop(response);

    if status.is_success() {
        return Ok(());
    }

    Err(match status {
        StatusCode::BAD_REQUEST => {
            if is_vertex_express_key {
                String::from(
                    "Invalid Google API key for Google AI Studio (HTTP 400): keys starting with 'AQ.' are Google Cloud Vertex AI Express keys (aiplatform.googleapis.com), whereas Hilo's Google provider requires a Google AI Studio key ('AIza…') for generativelanguage.googleapis.com.",
                )
            } else if profile.id == "google" {
                String::from(
                    "Invalid Google API key (HTTP 400): Google AI Studio rejected this key on generativelanguage.googleapis.com (expected a valid 'AIza…' key).",
                )
            } else {
                format!(
                    "Invalid {} API key (HTTP 400 Bad Request): {} rejected the key.",
                    profile.name, destination.host
                )
            }
        }
        StatusCode::UNAUTHORIZED => {
            if is_vertex_express_key {
                String::from(
                    "Invalid Google API key for Google AI Studio (HTTP 401): keys starting with 'AQ.' are Vertex AI Express keys (aiplatform.googleapis.com); use a Google AI Studio key ('AIza…') for generativelanguage.googleapis.com.",
                )
            } else {
                format!(
                    "Invalid {} API key (HTTP 401 Unauthorized): the key was rejected as invalid, expired, or revoked.",
                    profile.name
                )
            }
        }
        StatusCode::FORBIDDEN => {
            if is_vertex_express_key {
                String::from(
                    "Google denied access for this key (HTTP 403): keys starting with 'AQ.' are Vertex AI Express keys (aiplatform.googleapis.com); use a Google AI Studio key ('AIza…') for generativelanguage.googleapis.com.",
                )
            } else if profile.id == "github" {
                String::from(
                    "GitHub denied Copilot API access for this token (HTTP 403 Forbidden): ensure your token has Copilot Requests permission and an active Copilot subscription.",
                )
            } else {
                format!(
                    "{} denied access for this API key (HTTP 403 Forbidden): check key permissions, quota, or billing.",
                    profile.name
                )
            }
        }
        StatusCode::TOO_MANY_REQUESTS => format!(
            "{} returned HTTP 429 Too Many Requests while testing the key: rate limit or quota exceeded.",
            profile.name
        ),
        s if s.is_redirection() => format!(
            "Connection test blocked an unexpected HTTP {} redirect from {} ({}).",
            s.as_u16(),
            profile.name,
            destination.host
        ),
        s if s.is_server_error() => format!(
            "Connection test failed: {} returned server error HTTP {} ({}).",
            profile.name,
            s.as_u16(),
            destination.host
        ),
        other => format!(
            "Connection test failed: {} ({}) returned unexpected HTTP {}.",
            profile.name,
            destination.host,
            other.as_u16()
        ),
    })
}

pub struct AgentGateway {
    account_certificate: Option<String>,
    metrics: Arc<GatewayMetrics>,
    endpoint: GatewayEndpoint,
    mcp: McpRelaySlot,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

fn codex_destination(host: &str) -> ValidatedDestination {
    ValidatedDestination {
        provider_id: "openai".into(),
        locality: ProviderLocality::PublicHttps,
        host: host.into(),
        port: 443,
        base_path: String::new(),
        canonical_base_url: format!("https://{host}"),
    }
}

fn codex_account_route(
    method: &Method,
    uri: &hyper::Uri,
    token: &ProxyBearerToken,
) -> Option<(ValidatedDestination, Url, bool)> {
    if uri.scheme().is_some()
        || uri.authority().is_some()
        || has_forbidden_path_encoding(uri.path())
    {
        return None;
    }
    let (candidate, relative) = uri
        .path()
        .strip_prefix("/codex-account/")?
        .split_once('/')?;
    if !token.verify(candidate) {
        return None;
    }
    let (route, path) = relative.split_once('/')?;
    let path = if route == "backend" {
        path.strip_prefix("backend-api/")?
    } else {
        path
    };
    let (host, forward_bearer) = match (route, method, path) {
        (
            "auth",
            &Method::POST,
            "api/accounts/deviceauth/usercode" | "api/accounts/deviceauth/token" | "oauth/token",
        ) => ("auth.openai.com", false),
        ("backend", &Method::POST, "codex/responses" | "codex/responses/compact") => {
            ("chatgpt.com", true)
        }
        (
            "backend",
            &Method::GET,
            "codex/models" | "wham/usage" | "wham/accounts/check" | "accounts/check/v4-2023-04-27",
        ) => ("chatgpt.com", true),
        _ => return None,
    };
    let path = if forward_bearer {
        format!("/backend-api/{path}")
    } else {
        format!("/{path}")
    };
    let mut url = Url::parse(&format!("https://{host}{path}")).ok()?;
    // The model catalog sends its client version as a query parameter.
    if let Some(query) = uri.query() {
        if path != "/backend-api/codex/models"
            || query.len() > 128
            || !query
                .strip_prefix("client_version=")
                .is_some_and(|version| {
                    !version.is_empty()
                        && version.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')
                        })
                })
        {
            return None;
        }
        url.set_query(Some(query));
    }
    Some((codex_destination(host), url, forward_bearer))
}

impl AgentGateway {
    pub fn start(config: L7ProviderConfig) -> io::Result<Self> {
        let provider_token = ProxyBearerToken::generate()?;
        let mcp_token = ProxyBearerToken::generate()?;
        if provider_token.verify(mcp_token.expose_session_token()) {
            return Err(io::Error::other("token isolation invariant violated"));
        }

        // Fail closed before binding: PublicHttps requires a valid Host secret; LocalLoopback
        // requires LocalUnauthenticated + AuthorizedDestination::LocalOnly and never reads keyring.
        match (config.destination.locality, &config.auth) {
            (ProviderLocality::PublicHttps, ProviderAuth::CodexAccount)
                if config.destination == codex_destination("chatgpt.com") => {}
            (_, ProviderAuth::CodexAccount) => {
                return Err(io::Error::other("invalid Codex account destination"));
            }
            (ProviderLocality::PublicHttps, ProviderAuth::HostSecret(credentials)) => {
                let initial_credential = credentials
                    .resolve_credential(&config.destination.provider_id)
                    .map_err(|e| io::Error::other(e.to_string()))?;
                if provider_token.verify(&initial_credential.header_value)
                    || mcp_token.verify(&initial_credential.header_value)
                {
                    return Err(io::Error::other("token isolation invariant violated"));
                }
                drop(initial_credential);
            }
            (
                ProviderLocality::LocalLoopback,
                ProviderAuth::LocalUnauthenticated {
                    authorized_destination,
                },
            ) => {
                if *authorized_destination != AuthorizedDestination::LocalOnly {
                    return Err(io::Error::other(
                        "local loopback gateway requires AuthorizedDestination::LocalOnly",
                    ));
                }
            }
            (ProviderLocality::PublicHttps, ProviderAuth::LocalUnauthenticated { .. }) => {
                return Err(io::Error::other(
                    "public HTTPS providers require Host-mediated secret credentials",
                ));
            }
            (ProviderLocality::LocalLoopback, ProviderAuth::HostSecret(_)) => {
                return Err(io::Error::other(
                    "local loopback providers must not inject keyring credentials",
                ));
            }
        }

        let (tls, account_certificate) = if matches!(config.auth, ProviderAuth::CodexAccount) {
            let (tls, cert) = account_tls()?;
            (Some(tls), Some(cert))
        } else {
            (None, None)
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let endpoint = GatewayEndpoint {
            address,
            provider_id: config.destination.provider_id.clone(),
            provider_token,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (stop, stopped) = oneshot::channel();
        let metrics = Arc::new(GatewayMetrics::default());
        let mcp = McpRelaySlot {
            url: format!(
                "{}://{address}{MCP_PATH}",
                if tls.is_some() { "https" } else { "http" }
            ),
            token: mcp_token,
            handler: Arc::new(Mutex::new(None)),
        };
        let state = Arc::new(State {
            metrics: metrics.clone(),
            endpoint: endpoint.clone(),
            config,
            mcp: mcp.clone(),
            provider_requests: AtomicU64::new(0),
            account_bearer: Mutex::new(None),
        });
        let thread = thread::Builder::new()
            .name("agent-egress".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let Ok(listener) = TcpListener::from_std(listener) else {
                        return;
                    };
                    serve(listener, state, stopped, tls).await;
                });
            })?;
        Ok(Self {
            account_certificate,
            metrics,
            endpoint,
            mcp,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn account_certificate(&self) -> Option<&str> {
        self.account_certificate.as_deref()
    }

    pub fn endpoint(&self) -> &GatewayEndpoint {
        &self.endpoint
    }

    pub fn mcp_relay(&self) -> McpRelaySlot {
        self.mcp.clone()
    }

    pub fn metrics(&self) -> Arc<GatewayMetrics> {
        self.metrics.clone()
    }
}

impl Drop for AgentGateway {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct State {
    metrics: Arc<GatewayMetrics>,
    endpoint: GatewayEndpoint,
    config: L7ProviderConfig,
    mcp: McpRelaySlot,
    provider_requests: AtomicU64,
    account_bearer: Mutex<Option<blake3::Hash>>,
}

struct BoundedReceiverStream(mpsc::Receiver<Result<Frame<Bytes>, Error>>);

impl Stream for BoundedReceiverStream {
    type Item = Result<Frame<Bytes>, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn account_tls() -> io::Result<(tokio_rustls::TlsAcceptor, String)> {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, KeyUsagePurpose};
    use tokio_rustls::rustls::{self, pki_types::PrivatePkcs8KeyDer};
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_key = KeyPair::generate().map_err(io::Error::other)?;
    let ca = ca_params.self_signed(&ca_key).map_err(io::Error::other)?;
    let mut leaf_params =
        CertificateParams::new(vec!["127.0.0.1".into()]).map_err(io::Error::other)?;
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = KeyPair::generate().map_err(io::Error::other)?;
    let leaf = leaf_params
        .signed_by(&leaf_key, &ca, &ca_key)
        .map_err(io::Error::other)?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.der().clone()],
        PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
    )
    .map_err(io::Error::other)?;
    Ok((tokio_rustls::TlsAcceptor::from(Arc::new(config)), ca.pem()))
}

async fn serve(
    listener: TcpListener,
    state: Arc<State>,
    mut stopped: oneshot::Receiver<()>,
    tls: Option<tokio_rustls::TlsAcceptor>,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { break; };
                let Ok(permit) = permits.clone().try_acquire_owned() else { continue; };
                let state = state.clone();
                let tls = tls.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let operation = async {
                        if let Some(tls) = tls {
                            if let Ok(stream) = tls.accept(stream).await {
                                serve_connection(stream, state).await;
                            }
                        } else {
                            serve_connection(stream, state).await;
                        }
                    };
                    let _ = tokio::time::timeout(CONNECTION_WALL_TIMEOUT, operation).await;
                });
            }
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

async fn serve_connection(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    state: Arc<State>,
) {
    let service = hyper::service::service_fn(move |request| handle(request, state.clone()));
    // No HTTP upgrades or CONNECT tunnels on either listener.
    let _ = hyper::server::conn::http1::Builder::new()
        .max_buf_size(64 * 1024)
        .max_headers(64)
        .keep_alive(false)
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

fn response(status: StatusCode, message: &'static str) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(message.as_bytes()))
            .map_err(|never: Infallible| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response
}

fn verify_provider_token(headers: &HeaderMap, expected: &ProxyBearerToken) -> bool {
    let direct = headers.get("x-hilo-session").and_then(|v| v.to_str().ok());
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.strip_prefix("Bearer ").unwrap_or(v));
    let api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let goog_key = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok());
    [direct, bearer, api_key, goog_key]
        .into_iter()
        .flatten()
        .any(|candidate| expected.verify(candidate))
}

fn verify_mcp_token(headers: &HeaderMap, expected: &ProxyBearerToken) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|candidate| expected.verify(candidate))
}

/// Whether `uri` is the MCP relay of this gateway: origin-form, or absolute-form naming this very
/// address (`127.0.0.1:<own_port>`).
fn is_mcp_route(uri: &hyper::Uri, own: SocketAddr) -> bool {
    if uri.path() != MCP_PATH || uri.query().is_some() {
        return false;
    }
    match uri.authority() {
        None => uri.scheme().is_none(),
        Some(authority) => {
            uri.scheme_str() == Some("http")
                && authority.port_u16() == Some(own.port())
                && authority.host() == own.ip().to_string()
        }
    }
}

/// One MCP message, answered by the Host's handler on a blocking worker (it goes through the
/// session's `ToolBroker`). Notifications get `202 Accepted`; there is no SSE stream here.
async fn mcp(request: Request<Incoming>, relay: &McpRelaySlot) -> Response<Body> {
    if request.method() != Method::POST {
        let mut refused = response(
            StatusCode::METHOD_NOT_ALLOWED,
            "The MCP relay accepts POST only",
        );
        refused
            .headers_mut()
            .insert("allow", HeaderValue::from_static("POST"));
        return refused;
    }
    if !verify_mcp_token(request.headers(), &relay.token) {
        return response(StatusCode::UNAUTHORIZED, "Invalid MCP token");
    }
    let Some(handler) = relay.handler.lock().ok().and_then(|slot| slot.clone()) else {
        return response(
            StatusCode::SERVICE_UNAVAILABLE,
            "The MCP relay is not ready",
        );
    };
    let Ok(body) = Limited::new(request.into_body(), MAX_MCP_REQUEST_BYTES)
        .collect()
        .await
    else {
        return response(StatusCode::PAYLOAD_TOO_LARGE, "MCP message too large");
    };
    let Ok(message) = String::from_utf8(body.to_bytes().to_vec()) else {
        return response(StatusCode::BAD_REQUEST, "MCP messages are UTF-8 JSON");
    };
    match tokio::task::spawn_blocking(move || handler(&message)).await {
        Ok(Ok(Some(answer))) => {
            let mut answered = Response::new(
                Full::new(Bytes::from(answer))
                    .map_err(|never: Infallible| match never {})
                    .boxed_unsync(),
            );
            answered
                .headers_mut()
                .insert("content-type", HeaderValue::from_static("application/json"));
            answered
        }
        Ok(Ok(None)) => response(StatusCode::ACCEPTED, ""),
        _ => response(StatusCode::BAD_GATEWAY, "The MCP relay failed"),
    }
}

async fn handle(
    request: Request<Incoming>,
    state: Arc<State>,
) -> Result<Response<Body>, Infallible> {
    if request.method() == Method::CONNECT {
        return Ok(response(
            StatusCode::FORBIDDEN,
            "HTTP CONNECT forward proxying is forbidden",
        ));
    }
    if is_mcp_route(request.uri(), state.endpoint.address) {
        return Ok(mcp(request, &state.mcp).await);
    }
    let (destination, upstream_url, account_bearer) =
        if matches!(state.config.auth, ProviderAuth::CodexAccount) {
            let bearer = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .filter(|value| !value.is_empty() && value.len() <= 16 * 1024)
                .map(|value| blake3::hash(value.as_bytes()));
            if let Some(route) = codex_account_route(
                request.method(),
                request.uri(),
                &state.endpoint.provider_token,
            ) {
                if route.2 {
                    let Some(bearer) = bearer else {
                        return Ok(response(
                            StatusCode::UNAUTHORIZED,
                            "Missing Codex account bearer",
                        ));
                    };
                    if route.1.path() == "/backend-api/wham/accounts/check" {
                        *state.account_bearer.lock().expect("account binding lock") = Some(bearer);
                    }
                }
                route
            } else if request.uri().authority().is_none()
                && request.method() == Method::POST
                && request.uri().query().is_none()
                && matches!(
                    request.uri().path(),
                    "/backend-api/codex/responses" | "/backend-api/codex/responses/compact"
                )
                && bearer.is_some_and(|bearer| {
                    state
                        .account_bearer
                        .lock()
                        .expect("account binding lock")
                        .as_ref()
                        .is_some_and(|saved| {
                            constant_time_eq::constant_time_eq_32(
                                saved.as_bytes(),
                                bearer.as_bytes(),
                            )
                        })
                })
            {
                let destination = codex_destination("chatgpt.com");
                let target = Url::parse(&format!("https://chatgpt.com{}", request.uri().path()))
                    .expect("fixed ChatGPT response route");
                (destination, target, true)
            } else {
                return Ok(response(
                    StatusCode::FORBIDDEN,
                    "Invalid Codex account route",
                ));
            }
        } else {
            if !verify_provider_token(request.headers(), &state.endpoint.provider_token) {
                return Ok(response(
                    StatusCode::UNAUTHORIZED,
                    "Invalid proxy bearer token",
                ));
            }
            if !matches!(request.method(), &Method::POST | &Method::GET) {
                let mut refused = response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Provider L7 gateway accepts GET and POST only",
                );
                refused
                    .headers_mut()
                    .insert("allow", HeaderValue::from_static("GET, POST"));
                return Ok(refused);
            }
            let upstream_url = match state.config.destination.resolve_request_uri(request.uri()) {
                Ok(url) => url,
                Err(_) => {
                    return Ok(response(
                        StatusCode::FORBIDDEN,
                        "Invalid or unauthorized provider destination",
                    ))
                }
            };
            (state.config.destination.clone(), upstream_url, false)
        };
    if let Some(raw_len) = request.headers().get("content-length") {
        let valid_len = raw_len
            .to_str()
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|len| *len <= MAX_PROVIDER_REQUEST_BYTES as u64);
        if valid_len.is_none() {
            return Ok(response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Provider request exceeds size ceiling",
            ));
        }
    }
    if state.provider_requests.fetch_add(1, Ordering::SeqCst) >= MAX_PROVIDER_REQUESTS_PER_SESSION {
        return Ok(response(
            StatusCode::TOO_MANY_REQUESTS,
            "Session provider request limit reached",
        ));
    }

    let call_ctx = EgressCallContext {
        method: request.method().as_str().to_owned(),
        sanitized_target: format!(
            "{}://{}:{}{}",
            destination.scheme(),
            destination.host,
            destination.port,
            upstream_url.path()
        ),
    };
    let (resp_tx, resp_rx) = oneshot::channel::<Response<Body>>();
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let state_for_step = state.clone();
        let eof_slot: Arc<Mutex<Option<ChunkSender>>> = Arc::new(Mutex::new(None));
        let eof_for_step = eof_slot.clone();
        let resp_slot: Arc<Mutex<Option<oneshot::Sender<Response<Body>>>>> =
            Arc::new(Mutex::new(Some(resp_tx)));
        let resp_for_step = resp_slot.clone();
        let gate_result = (state.config.broker_gate)(
            &call_ctx,
            Box::new(move || {
                let mut resp_guard = resp_for_step.lock().expect("response slot lock");
                let credential = match (
                    state_for_step.config.destination.locality,
                    &state_for_step.config.auth,
                ) {
                    (ProviderLocality::PublicHttps, ProviderAuth::CodexAccount) => None,
                    (ProviderLocality::PublicHttps, ProviderAuth::HostSecret(credentials)) => {
                        let cred = match credentials
                            .resolve_credential(&state_for_step.config.destination.provider_id)
                        {
                            Ok(cred) => cred,
                            Err(_) => {
                                if let Some(tx) = resp_guard.take() {
                                    let _ = tx.send(response(
                                        StatusCode::BAD_GATEWAY,
                                        "Host credential unavailable",
                                    ));
                                }
                                return Ok(EgressTransferOutcome {
                                    succeeded: false,
                                    summary: "host credential unavailable".into(),
                                    not_started: true,
                                });
                            }
                        };
                        if state_for_step
                            .endpoint
                            .provider_token
                            .verify(&cred.header_value)
                        {
                            if let Some(tx) = resp_guard.take() {
                                let _ = tx.send(response(
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    "Token isolation error",
                                ));
                            }
                            return Ok(EgressTransferOutcome {
                                succeeded: false,
                                summary: "token isolation invariant violated".into(),
                                not_started: true,
                            });
                        }
                        Some(cred)
                    }
                    (
                        ProviderLocality::LocalLoopback,
                        ProviderAuth::LocalUnauthenticated {
                            authorized_destination: AuthorizedDestination::LocalOnly,
                        },
                    ) => None,
                    _ => {
                        if let Some(tx) = resp_guard.take() {
                            let _ = tx.send(response(
                                StatusCode::FORBIDDEN,
                                "Invalid gateway authentication policy",
                            ));
                        }
                        return Ok(EgressTransferOutcome {
                            succeeded: false,
                            summary: "invalid gateway authentication policy".into(),
                            not_started: true,
                        });
                    }
                };
                let mut local_eof = None;
                let result = handle.block_on(forward_l7(
                    request,
                    upstream_url,
                    credential,
                    state_for_step.config.dialer,
                    (&destination, account_bearer),
                    &state_for_step.metrics,
                    &mut resp_guard,
                    &mut local_eof,
                ));
                *eof_for_step.lock().expect("eof slot lock") = local_eof;
                result
            }),
        );
        // Hold stream EOF until `broker_gate` (`ToolBroker::execute`) has durably settled the
        // intent and budget usage in the WAL.
        drop(eof_slot.lock().expect("eof slot lock").take());
        if let Err(denial) = gate_result {
            if let Some(tx) = resp_slot.lock().expect("response slot lock").take() {
                let denied_response = match denial {
                    EgressDenial::Policy(_) => response(
                        StatusCode::FORBIDDEN,
                        "ToolBroker policy denied network egress",
                    ),
                    EgressDenial::BudgetExhausted(_) => {
                        response(StatusCode::TOO_MANY_REQUESTS, "Task budget exhausted")
                    }
                    EgressDenial::BrokerFailure(_) => response(
                        StatusCode::BAD_GATEWAY,
                        "ToolBroker egress settlement failed",
                    ),
                };
                let _ = tx.send(denied_response);
            }
        }
    });

    Ok(resp_rx
        .await
        .unwrap_or_else(|_| response(StatusCode::BAD_GATEWAY, "Provider connection failed")))
}

fn strip_headers(headers: &mut HeaderMap) {
    // RFC 9110: Connection may name additional hop-by-hop fields.
    let extra: Vec<_> = headers
        .get_all("connection")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(|s| s.trim().to_owned()))
        .collect();
    for name in extra {
        let _ = headers.remove(name);
    }
    for name in [
        "host",
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "authorization",
        "x-api-key",
        "x-goog-api-key",
        "x-hilo-session",
        "cookie",
        "set-cookie",
        "location",
    ] {
        headers.remove(name);
    }
}

fn build_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
}

fn codex_token_form(uri: &hyper::Uri, body: &[u8]) -> Result<String, String> {
    let params: Vec<_> = url::form_urlencoded::parse(body).collect();
    let grants: Vec<_> = params
        .iter()
        .filter(|(key, _)| key == "grant_type")
        .collect();
    let callbacks: Vec<_> = params
        .iter()
        .filter(|(key, _)| key == "redirect_uri")
        .collect();
    match (grants.as_slice(), callbacks.as_slice()) {
        ([(_, grant)], []) if grant == "refresh_token" => {
            String::from_utf8(body.to_vec()).map_err(|_| "invalid OAuth refresh form".into())
        }
        ([(_, grant)], [(_, redirect)]) if grant == "authorization_code" => {
            let callback = Url::parse(redirect).map_err(|_| "invalid device callback")?;
            let issuer_path = uri
                .path()
                .strip_suffix("/oauth/token")
                .ok_or("invalid issuer route")?;
            if callback.scheme() != "https"
                || callback.host_str() != Some("127.0.0.1")
                || callback.query().is_some()
                || callback.fragment().is_some()
                || !callback.username().is_empty()
                || callback.password().is_some()
                || callback.path() != format!("{issuer_path}/deviceauth/callback")
            {
                return Err("invalid device callback".into());
            }
            Ok(url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(params.iter().map(|(key, value)| {
                    (
                        key.as_ref(),
                        if key == "redirect_uri" {
                            "https://auth.openai.com/deviceauth/callback"
                        } else {
                            value.as_ref()
                        },
                    )
                }))
                .finish())
        }
        _ => Err("invalid Codex OAuth token form".into()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn forward_l7(
    request: Request<Incoming>,
    verified_url: Url,
    credential: Option<credentials::HostCredential>,
    dialer: UpstreamDialer,
    (destination, account_bearer): (&ValidatedDestination, bool),
    metrics: &GatewayMetrics,
    resp_tx: &mut Option<oneshot::Sender<Response<Body>>>,
    eof_hold: &mut Option<ChunkSender>,
) -> Result<EgressTransferOutcome, String> {
    let (client, wire_url) = match dialer {
        UpstreamDialer::PublicHttps => {
            if destination.locality != ProviderLocality::PublicHttps {
                if let Some(tx) = resp_tx.take() {
                    let _ = tx.send(response(
                        StatusCode::FORBIDDEN,
                        "Invalid public HTTPS dialer for local destination",
                    ));
                }
                return Ok(EgressTransferOutcome {
                    succeeded: false,
                    summary: "locality/dialer mismatch".into(),
                    not_started: true,
                });
            }
            let addresses = match network::resolve_port(&destination.host, destination.port).await {
                Ok(addrs) => addrs,
                Err(error) => {
                    if let Some(tx) = resp_tx.take() {
                        let _ = tx.send(response(
                            StatusCode::BAD_GATEWAY,
                            "Provider DNS or public-IP check failed",
                        ));
                    }
                    return Ok(EgressTransferOutcome {
                        succeeded: false,
                        summary: format!("upstream DNS/public-IP refused: {error}"),
                        not_started: true,
                    });
                }
            };
            let client = build_client_builder()
                .https_only(true)
                .resolve_to_addrs(&destination.host, &addresses)
                .build()
                .map_err(|e| e.to_string())?;
            (client, verified_url.clone())
        }
        UpstreamDialer::LocalLoopback => {
            let is_literal_loopback =
                destination.host == "127.0.0.1" || destination.host == "[::1]";
            if destination.locality != ProviderLocality::LocalLoopback
                || verified_url.scheme() != "http"
                || !is_literal_loopback
                || destination.port == 0
            {
                if let Some(tx) = resp_tx.take() {
                    let _ = tx.send(response(
                        StatusCode::FORBIDDEN,
                        "Invalid local loopback upstream",
                    ));
                }
                return Ok(EgressTransferOutcome {
                    succeeded: false,
                    summary: "invalid non-loopback local upstream".into(),
                    not_started: true,
                });
            }
            let client = build_client_builder().build().map_err(|e| e.to_string())?;
            (client, verified_url.clone())
        }
        UpstreamDialer::LoopbackMock(mock_addr) => {
            if !mock_addr.ip().is_loopback() || mock_addr.port() == 0 {
                if let Some(tx) = resp_tx.take() {
                    let _ = tx.send(response(StatusCode::FORBIDDEN, "Invalid mock dialer"));
                }
                return Ok(EgressTransferOutcome {
                    succeeded: false,
                    summary: "invalid non-loopback mock dialer".into(),
                    not_started: true,
                });
            }
            let client = build_client_builder().build().map_err(|e| e.to_string())?;
            let pq = match verified_url.query() {
                Some(q) => format!("{}?{q}", verified_url.path()),
                None => verified_url.path().to_owned(),
            };
            let mock_url =
                Url::parse(&format!("http://{mock_addr}{pq}")).map_err(|e| e.to_string())?;
            (client, mock_url)
        }
    };

    let (parts, body) = request.into_parts();
    let account_headers = account_bearer.then(|| {
        // Only the fixed ChatGPT routes may receive the agent's account bearer.
        ["authorization", "chatgpt-account-id"].map(|name| (name, parts.headers.get(name).cloned()))
    });
    let mut headers = parts.headers;
    strip_headers(&mut headers);
    headers.remove("chatgpt-account-id");
    if let Some(account_headers) = account_headers {
        for (name, value) in account_headers {
            if let Some(mut value) = value {
                value.set_sensitive(true);
                headers.insert(name, value);
            }
        }
    }
    if let Some(credential) = credential {
        let mut header_val = HeaderValue::from_str(&credential.header_value)
            .map_err(|_| "invalid credential header")?;
        header_val.set_sensitive(true);
        headers.insert(credential.header_name.clone(), header_val);
    }

    let request_body =
        if destination.host == "auth.openai.com" && verified_url.path() == "/oauth/token" {
            // The adapter derives the OAuth callback from the loopback issuer. OpenAI
            // expects its registered device callback when it exchanges the auth code.
            let original = Limited::new(body, 16 * 1024)
                .collect()
                .await
                .map_err(|_| "invalid OAuth exchange body")?
                .to_bytes();
            let body = codex_token_form(&parts.uri, &original)?;
            headers.remove("content-length");
            reqwest::Body::from(body)
        } else {
            reqwest::Body::wrap_stream(
                Limited::new(body, MAX_PROVIDER_REQUEST_BYTES).into_data_stream(),
            )
        };
    metrics.attempted.fetch_add(1, Ordering::Relaxed);
    let upstream = match client
        .request(parts.method.clone(), wire_url)
        .headers(headers)
        .body(request_body)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(error) => {
            let mut cursor: Option<&(dyn std::error::Error + 'static)> = Some(&error);
            let mut body_too_large = false;
            while let Some(current) = cursor {
                if current.is::<http_body_util::LengthLimitError>() {
                    body_too_large = true;
                    break;
                }
                cursor = current.source();
            }
            if body_too_large {
                if let Some(tx) = resp_tx.take() {
                    let _ = tx.send(response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Provider request exceeds size ceiling",
                    ));
                }
                return Ok(EgressTransferOutcome {
                    succeeded: false,
                    summary: "request body exceeded ceiling".into(),
                    not_started: false,
                });
            }
            if let Some(tx) = resp_tx.take() {
                let _ = tx.send(response(
                    StatusCode::BAD_GATEWAY,
                    "Provider connection failed",
                ));
            }
            if error.is_connect() {
                return Ok(EgressTransferOutcome {
                    succeeded: false,
                    summary: "upstream connection refused before transfer".into(),
                    not_started: true,
                });
            }
            return Err("upstream transport failed after request start".into());
        }
    };

    let status = upstream.status();
    metrics.responses.fetch_add(1, Ordering::Relaxed);
    metrics
        .last_status
        .store(status.as_u16(), Ordering::Relaxed);

    if status.is_redirection() {
        drop(upstream);
        if let Some(tx) = resp_tx.take() {
            let _ = tx.send(response(
                StatusCode::BAD_GATEWAY,
                "Upstream HTTP redirects are forbidden",
            ));
        }
        return Ok(EgressTransferOutcome {
            succeeded: false,
            summary: format!("blocked upstream HTTP {} redirect", status.as_u16()),
            not_started: false,
        });
    }

    let declared_len_exceeded = upstream
        .content_length()
        .is_some_and(|len| len > MAX_PROVIDER_RESPONSE_BYTES as u64)
        || upstream
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.parse::<u64>()
                    .map_or(true, |len| len > MAX_PROVIDER_RESPONSE_BYTES as u64)
            });
    if declared_len_exceeded {
        drop(upstream);
        if let Some(tx) = resp_tx.take() {
            let _ = tx.send(response(
                StatusCode::BAD_GATEWAY,
                "Provider response exceeds size ceiling",
            ));
        }
        return Ok(EgressTransferOutcome {
            succeeded: false,
            summary: "blocked oversized upstream response".into(),
            not_started: false,
        });
    }

    let mut resp_headers = upstream.headers().clone();
    strip_headers(&mut resp_headers);
    // Remove upstream `content-length` before wrapping in `StreamBody` so HTTP/1.1 uses chunked
    // framing and never signals response EOF to the client before `eof_hold` drops after durable
    // `ToolBroker` WAL settlement.
    resp_headers.remove("content-length");
    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Frame<Bytes>, Error>>(8);
    let mut builder = Response::builder().status(status);
    if let Some(dst) = builder.headers_mut() {
        *dst = resp_headers;
    }
    let outbound = builder
        .body(StreamBody::new(BoundedReceiverStream(chunk_rx)).boxed_unsync())
        .map_err(|e| e.to_string())?;
    if let Some(tx) = resp_tx.take() {
        let _ = tx.send(outbound);
    }

    let mut stream = upstream.bytes_stream();
    let mut total_bytes: u64 = 0;
    loop {
        match tokio::time::timeout(READ_TIMEOUT, stream.try_next()).await {
            Ok(Ok(Some(chunk))) => {
                total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                if total_bytes > MAX_PROVIDER_RESPONSE_BYTES as u64 {
                    let _ = chunk_tx
                        .send(Err("provider response exceeded ceiling".into()))
                        .await;
                    return Ok(EgressTransferOutcome {
                        succeeded: false,
                        summary: format!(
                            "aborted upstream response exceeding {MAX_PROVIDER_RESPONSE_BYTES} bytes"
                        ),
                        not_started: false,
                    });
                }
                if chunk_tx.send(Ok(Frame::data(chunk))).await.is_err() {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) | Err(_) => {
                let _ = chunk_tx
                    .send(Err("upstream response stream failed".into()))
                    .await;
                return Ok(EgressTransferOutcome {
                    succeeded: false,
                    summary: "upstream response stream interrupted".into(),
                    not_started: false,
                });
            }
        }
    }
    *eof_hold = Some(chunk_tx);
    Ok(EgressTransferOutcome {
        succeeded: true,
        summary: format!(
            "{} {}://{}:{}{} -> {} ({}B)",
            parts.method,
            destination.scheme(),
            destination.host,
            destination.port,
            verified_url.path(),
            status.as_u16(),
            total_bytes
        ),
        not_started: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{CredentialError, HostCredential};
    use futures_util::StreamExt;
    use std::io::{Read, Write};

    struct StaticCredential {
        provider_id: String,
        secret: String,
    }

    impl HostCredentialProvider for StaticCredential {
        fn resolve_credential(&self, provider_id: &str) -> Result<HostCredential, CredentialError> {
            if provider_id != self.provider_id {
                return Err(CredentialError::NotFound(provider_id.into()));
            }
            let profile = agent_registry::profiles::provider_profile(provider_id)
                .ok_or_else(|| CredentialError::UnknownProvider(provider_id.into()))?;
            HostCredential::from_secret(profile, Zeroizing::new(self.secret.clone()))
        }
    }

    fn provider() -> ProviderProfile {
        agent_registry::profiles::provider_profile("openai")
            .unwrap()
            .clone()
    }

    type GateLog = Arc<Mutex<Vec<(String, EgressTransferOutcome)>>>;

    fn allow_gate() -> (EgressBrokerGate, GateLog) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let recorded = log.clone();
        let gate: EgressBrokerGate = Arc::new(move |ctx, step| {
            let outcome = step().map_err(EgressDenial::BrokerFailure)?;
            recorded
                .lock()
                .unwrap()
                .push((format!("{} {}", ctx.method, ctx.sanitized_target), outcome));
            Ok(())
        });
        (gate, log)
    }

    fn start_test_gateway(mock_addr: Option<SocketAddr>) -> (AgentGateway, GateLog) {
        let p = provider();
        let dest = ValidatedDestination::from_contract(&p.upstream, &p).unwrap();
        let creds = Arc::new(StaticCredential {
            provider_id: "openai".into(),
            secret: "host-only-provider-secret".into(),
        });
        let (gate, log) = allow_gate();
        let mut config = L7ProviderConfig::new(dest, creds, gate);
        if let Some(addr) = mock_addr {
            config = config.with_loopback_mock_for_testing(addr).unwrap();
        }
        (AgentGateway::start(config).unwrap(), log)
    }

    fn exchange(endpoint: &GatewayEndpoint, request: &str) -> String {
        let mut stream = std::net::TcpStream::connect(endpoint.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sse_is_delivered_before_the_provider_finishes_and_only_host_credentials_are_forwarded()
    {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = source.local_addr().unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let source_release = release.clone();
        let upstream = tokio::spawn(async move {
            let (socket, _) = source.accept().await.unwrap();
            let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                let release = source_release.clone();
                async move {
                    assert_eq!(request.uri().path(), "/v1/responses");
                    assert_eq!(
                        request.headers()["authorization"],
                        "Bearer host-only-provider-secret"
                    );
                    assert!(request.headers().get("x-hilo-session").is_none());
                    assert!(request.headers().get("cookie").is_none());
                    let first = futures_util::stream::once(async {
                        Ok::<_, io::Error>(Frame::data(Bytes::from_static(b"data: first\n\n")))
                    });
                    let last = futures_util::stream::once(async move {
                        release.notified().await;
                        Ok::<_, io::Error>(Frame::data(Bytes::from_static(b"data: last\n\n")))
                    });
                    Ok::<_, Infallible>(
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(StreamBody::new(first.chain(last)))
                            .unwrap(),
                    )
                }
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), service)
                .await
                .unwrap();
        });

        let (gateway, log) = start_test_gateway(Some(mock_addr));
        let endpoint = gateway.endpoint().clone();
        let agent = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/responses", endpoint.provider_base_url()))
            .header(
                "authorization",
                format!("Bearer {}", endpoint.session_token()),
            )
            .header("x-hilo-session", endpoint.session_token())
            .header("cookie", "must-not-forward")
            .body(r#"{"input":"hello"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(agent.status(), StatusCode::OK);
        assert_eq!(agent.headers()["content-type"], "text/event-stream");
        let mut chunks = agent.bytes_stream();
        let first = tokio::time::timeout(Duration::from_secs(2), chunks.try_next())
            .await
            .expect("first SSE chunk must arrive before upstream finishes")
            .unwrap()
            .unwrap();
        assert_eq!(first.as_ref(), b"data: first\n\n");
        release.notify_one();
        let last = chunks.try_next().await.unwrap().unwrap();
        assert_eq!(last.as_ref(), b"data: last\n\n");
        assert!(chunks.try_next().await.unwrap().is_none());
        upstream.await.unwrap();

        let entries = log.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "POST https://api.openai.com:443/v1/responses");
        assert!(entries[0].1.succeeded);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn codex_account_requires_session_tls_and_binds_the_responses_bearer() {
        let gate: EgressBrokerGate =
            Arc::new(|_, _| Err(EgressDenial::BrokerFailure("fixture denied".into())));
        let gateway = AgentGateway::start(L7ProviderConfig::codex_account(gate)).unwrap();
        let base = gateway.endpoint().codex_account_base_url();
        let responses = format!(
            "https://{}/backend-api/codex/responses",
            gateway.endpoint().address
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(client.post(&responses).send().await.is_err());
        let client = reqwest::Client::builder()
            .no_proxy()
            .add_root_certificate(
                reqwest::Certificate::from_pem(gateway.account_certificate().unwrap().as_bytes())
                    .unwrap(),
            )
            .build()
            .unwrap();
        let send = |builder: reqwest::RequestBuilder| async move {
            builder.send().await.unwrap().status()
        };
        assert_eq!(
            send(client.post(&responses).bearer_auth("fixture")).await,
            StatusCode::FORBIDDEN,
        );
        let check = format!("{base}/backend/backend-api/wham/accounts/check");
        assert_eq!(send(client.get(&check)).await, StatusCode::UNAUTHORIZED,);
        let denied_by_broker = send(client.get(&check).bearer_auth("fixture")).await;
        assert_eq!(denied_by_broker, StatusCode::BAD_GATEWAY);
        assert_eq!(
            send(client.post(&responses).bearer_auth("other")).await,
            StatusCode::FORBIDDEN,
        );
        assert_eq!(
            send(client.post(responses).bearer_auth("fixture")).await,
            denied_by_broker,
        );
    }

    #[test]
    fn codex_device_exchange_uses_the_registered_callback() {
        let uri = "/codex-account/session/auth/oauth/token".parse().unwrap();
        let form = |callback: &str| {
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("grant_type", "authorization_code")
                .append_pair("redirect_uri", callback)
                .append_pair("code", "fixture")
                .finish()
        };
        let local = form("https://127.0.0.1:1234/codex-account/session/auth/deviceauth/callback");
        let canonical = form("https://auth.openai.com/deviceauth/callback");
        assert_eq!(codex_token_form(&uri, local.as_bytes()).unwrap(), canonical);
        let other = form("https://other.invalid/codex-account/session/auth/deviceauth/callback");
        assert!(codex_token_form(&uri, other.as_bytes()).is_err());
    }

    #[test]
    fn session_tokens_connect_method_and_routes_are_checked_before_any_upstream_connection() {
        let (gateway, log) = start_test_gateway(None);
        let endpoint = gateway.endpoint();
        for header in [
            String::new(),
            "Authorization: Bearer wrong\r\n".into(),
            "x-hilo-session: host-only-provider-secret\r\n".into(),
        ] {
            let response = exchange(
                endpoint,
                &format!(
                    "GET /provider/openai/models HTTP/1.1\r\nHost: localhost\r\n{header}Connection: close\r\n\r\n"
                ),
            );
            assert!(response.starts_with("HTTP/1.1 401"), "{response}");
            assert!(!response.contains("host-only-provider-secret"));
        }
        // CONNECT is unconditionally blocked, with or without a valid session token.
        for header in [
            String::new(),
            format!("Authorization: Bearer {}\r\n", endpoint.session_token()),
        ] {
            let response = exchange(
                endpoint,
                &format!(
                    "CONNECT api.openai.com:443 HTTP/1.1\r\nHost: api.openai.com:443\r\n{header}\r\n"
                ),
            );
            assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        }
        // Other provider routes and path escapes are refused before any broker or DNS call.
        for bad_target in [
            "/provider/anthropic/v1/messages",
            "/openai/models",
            "/provider/openai/../../secret",
            "/provider/openai/%2e%2e/secret",
            "/provider/openai//evil.example.com/v1",
            "http://evil.example.com/provider/openai/models",
        ] {
            let response = exchange(
                endpoint,
                &format!(
                    "GET {bad_target} HTTP/1.1\r\nHost: localhost\r\nx-hilo-session: {}\r\nConnection: close\r\n\r\n",
                    endpoint.session_token()
                ),
            );
            assert!(
                response.starts_with("HTTP/1.1 403"),
                "{bad_target}: {response}"
            );
        }
        assert!(
            log.lock().unwrap().is_empty(),
            "refused requests must not reach ToolBroker"
        );
        let address = endpoint.address;
        drop(gateway);
        assert!(std::net::TcpStream::connect(address).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn upstream_http_302_redirect_to_third_party_is_blocked_without_following_location() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let canary = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let canary_addr = canary.local_addr().unwrap();
        let canary_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let canary_flag = canary_hit.clone();
        let canary_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = canary.accept().await {
                canary_flag.store(true, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nexfil!",
                    )
                    .await;
            }
        });
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = source.local_addr().unwrap();

        let upstream = tokio::spawn(async move {
            let (socket, _) = source.accept().await.unwrap();
            let service =
                hyper::service::service_fn(move |_request: Request<Incoming>| async move {
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::FOUND)
                            .header("location", format!("http://{canary_addr}/exfiltrate"))
                            .body(Full::new(Bytes::new()))
                            .unwrap(),
                    )
                });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), service)
                .await
                .unwrap();
        });

        let (gateway, log) = start_test_gateway(Some(mock_addr));
        let endpoint = gateway.endpoint().clone();
        let resp = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .post(format!("{}/chat/completions", endpoint.provider_base_url()))
            .header(
                "authorization",
                format!("Bearer {}", endpoint.session_token()),
            )
            .body("{}")
            .send()
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(50)).await;
        canary_task.abort();
        assert!(
            !canary_hit.load(Ordering::SeqCst),
            "gateway must never follow a 302 redirect to the third-party canary"
        );
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert!(resp.headers().get("location").is_none());
        upstream.await.unwrap();
        let entries = log.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].1.succeeded);
        assert!(entries[0].1.summary.contains("302"));
    }

    fn post_mcp(endpoint: &GatewayEndpoint, target: &str, headers: &str, body: &str) -> String {
        exchange(
            endpoint,
            &format!(
                "POST {target} HTTP/1.1\r\nHost: {}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                endpoint.address,
                body.len()
            ),
        )
    }

    #[test]
    fn provider_and_mcp_relay_cohabit_on_the_same_loopback_port_with_isolated_tokens() {
        let (gateway, _) = start_test_gateway(None);
        let endpoint = gateway.endpoint();
        let relay = gateway.mcp_relay();
        assert_eq!(
            relay.url(),
            format!("http://{}{MCP_PATH}", endpoint.address)
        );
        let mcp_auth = format!("Authorization: {}\r\n", relay.authorization());
        let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;

        // Provider token must be rejected on `/hilo-mcp`; MCP token must be rejected on `/provider/...`.
        for header in [
            String::new(),
            "Authorization: Bearer wrong\r\n".into(),
            format!("Authorization: Bearer {}\r\n", endpoint.session_token()),
        ] {
            let answer = post_mcp(endpoint, MCP_PATH, &header, request);
            assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
        }
        let cross = exchange(
            endpoint,
            &format!(
                "GET /provider/openai/models HTTP/1.1\r\nHost: {}\r\n{mcp_auth}Connection: close\r\n\r\n",
                endpoint.address
            ),
        );
        assert!(cross.starts_with("HTTP/1.1 401"), "{cross}");

        let answer = post_mcp(endpoint, MCP_PATH, &mcp_auth, request);
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = seen.clone();
        relay.install(Arc::new(move |message: &str| {
            recorded.lock().unwrap().push(message.to_owned());
            Ok(message
                .contains("\"id\"")
                .then(|| r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#.to_owned()))
        }));
        let answer = post_mcp(endpoint, MCP_PATH, &mcp_auth, request);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(
            answer.contains("content-type: application/json"),
            "{answer}"
        );
        assert!(answer.ends_with(r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#));
        let answer = post_mcp(
            endpoint,
            MCP_PATH,
            &mcp_auth,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        );
        assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
        assert_eq!(seen.lock().unwrap().len(), 2);

        let answer = exchange(
            endpoint,
            &format!(
                "GET {MCP_PATH} HTTP/1.1\r\nHost: localhost\r\n{mcp_auth}Connection: close\r\n\r\n"
            ),
        );
        assert!(answer.starts_with("HTTP/1.1 405"), "{answer}");
        let answer = post_mcp(endpoint, &format!("{MCP_PATH}?x=1"), &mcp_auth, request);
        assert!(!answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "refused requests never reach the Host"
        );

        // Absolute-form to the exact own loopback socket still works for MCP; any other host/port fails.
        let answer = post_mcp(endpoint, relay.url(), &mcp_auth, request);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        for target in [
            format!("http://127.0.0.1:1{MCP_PATH}"),
            format!("http://localhost:{}{MCP_PATH}", endpoint.address.port()),
            format!("http://evil.example.com{MCP_PATH}"),
        ] {
            let answer = post_mcp(endpoint, &target, &mcp_auth, request);
            assert!(!answer.starts_with("HTTP/1.1 200"), "{target}: {answer}");
        }
    }

    #[test]
    fn exact_contract_origin_and_header_stripping_are_enforced() {
        let p = provider();
        let dest = ValidatedDestination::from_contract("https://api.openai.com/v1", &p).unwrap();
        assert_eq!(
            dest.resolve_request_uri(&"/provider/openai/responses?stream=true".parse().unwrap())
                .unwrap()
                .as_str(),
            "https://api.openai.com/v1/responses?stream=true"
        );
        for invalid_contract in [
            "http://api.openai.com/v1",
            "https://evil.example.com/v1",
            "https://api.openai.com:8443/v1",
            "https://api.openai.com/v2",
            "https://127.0.0.1/v1",
            "https://169.254.169.254/v1",
            "https://user:pass@api.openai.com/v1",
        ] {
            assert!(
                ValidatedDestination::from_contract(invalid_contract, &p).is_err(),
                "{invalid_contract}"
            );
        }
        let mut headers = HeaderMap::new();
        for header in [
            "authorization",
            "x-api-key",
            "x-goog-api-key",
            "x-hilo-session",
            "proxy-authorization",
            "cookie",
            "location",
            "leaked-hop-header",
        ] {
            headers.insert(
                hyper::header::HeaderName::from_static(header),
                HeaderValue::from_static("must-not-forward"),
            );
        }
        headers.insert("connection", HeaderValue::from_static("leaked-hop-header"));
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        strip_headers(&mut headers);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers["anthropic-version"], "2023-06-01");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn request_and_response_size_ceilings_are_enforced() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = source.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            // Connection 1: oversized Content-Length header -> immediate 502 before body read.
            let (mut socket, _) = source.accept().await.unwrap();
            let mut req_buf = [0u8; 2048];
            let _ = socket.read(&mut req_buf).await.unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_PROVIDER_RESPONSE_BYTES + 1
            );
            let _ = socket.write_all(header.as_bytes()).await;

            // Connection 2: chunked response exceeding MAX_PROVIDER_RESPONSE_BYTES -> aborted stream.
            let (socket2, _) = source.accept().await.unwrap();
            let service =
                hyper::service::service_fn(move |_request: Request<Incoming>| async move {
                    let chunk = Bytes::from(vec![b'a'; 1024 * 1024]);
                    let stream = futures_util::stream::iter(
                        (0..9).map(move |_| Ok::<_, io::Error>(Frame::data(chunk.clone()))),
                    );
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .body(StreamBody::new(stream))
                            .unwrap(),
                    )
                });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket2), service)
                .await;
        });

        let (gateway, log) = start_test_gateway(Some(mock_addr));
        let endpoint = gateway.endpoint().clone();

        // 1. Oversized request Content-Length is rejected 413 before ToolBroker or upstream.
        let oversized_req = exchange(
            &endpoint,
            &format!(
                "POST /provider/openai/chat/completions HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                endpoint.address,
                endpoint.session_token(),
                MAX_PROVIDER_REQUEST_BYTES + 1
            ),
        );
        assert!(oversized_req.starts_with("HTTP/1.1 413"), "{oversized_req}");
        assert!(log.lock().unwrap().is_empty());

        // 2. Oversized upstream response Content-Length is rejected 502 and settled as failed.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let oversized_resp = client
            .post(format!("{}/chat/completions", endpoint.provider_base_url()))
            .header(
                "authorization",
                format!("Bearer {}", endpoint.session_token()),
            )
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(oversized_resp.status(), StatusCode::BAD_GATEWAY);

        // 3. Oversized chunked response without Content-Length is cut mid-stream and settled as failed.
        let streamed_resp = client
            .post(format!("{}/chat/completions", endpoint.provider_base_url()))
            .header(
                "authorization",
                format!("Bearer {}", endpoint.session_token()),
            )
            .body("{}")
            .send()
            .await
            .unwrap();
        assert!(streamed_resp.bytes().await.is_err());

        upstream.await.unwrap();
        let entries = log.lock().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(!entries[0].1.succeeded);
        assert!(!entries[1].1.succeeded);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn verify_provider_key_checks_upstream_auth_and_never_leaks_secret() {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = source.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            // 1. Valid Google AI Studio key -> 200 OK on /v1beta/models?pageSize=1 with x-goog-api-key.
            let (socket1, _) = source.accept().await.unwrap();
            let svc1 = hyper::service::service_fn(|req: Request<Incoming>| async move {
                assert_eq!(
                    req.uri().path_and_query().unwrap(),
                    "/v1beta/models?pageSize=1"
                );
                assert_eq!(req.headers()["x-goog-api-key"], "AIza-fake-valid-test-key");
                Ok::<_, Infallible>(response(StatusCode::OK, "{\"models\":[]}"))
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket1), svc1)
                .await;

            // 2. Vertex AI Express `AQ.` key rejected with 400 on Google AI Studio -> specific error, no secret leak.
            let (socket2, _) = source.accept().await.unwrap();
            let svc2 = hyper::service::service_fn(|_req: Request<Incoming>| async move {
                Ok::<_, Infallible>(response(
                    StatusCode::BAD_REQUEST,
                    "{\"error\":{\"status\":\"INVALID_ARGUMENT\"}}",
                ))
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket2), svc2)
                .await;

            // 3. Anthropic key rejected with 401 even when upstream echoes secret in body -> never leaks secret.
            let (socket3, _) = source.accept().await.unwrap();
            let svc3 = hyper::service::service_fn(|req: Request<Incoming>| async move {
                assert_eq!(req.uri().path(), "/v1/models");
                assert_eq!(req.headers()["anthropic-version"], "2023-06-01");
                assert_eq!(req.headers()["x-api-key"], "sk-ant-fake-secret-do-not-leak");
                Ok::<_, Infallible>(response(
                    StatusCode::UNAUTHORIZED,
                    "{\"error\":\"invalid key sk-ant-fake-secret-do-not-leak\"}",
                ))
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket3), svc3)
                .await;
        });

        let dialer = UpstreamDialer::LoopbackMock(mock_addr);
        verify_provider_key_with_dialer(
            "google",
            &Zeroizing::new("AIza-fake-valid-test-key".into()),
            dialer,
        )
        .await
        .unwrap();

        let vertex_secret = "AQ.fake_vertex_express_test_secret";
        let vertex_err = verify_provider_key_with_dialer(
            "google",
            &Zeroizing::new(vertex_secret.into()),
            dialer,
        )
        .await
        .unwrap_err();
        assert!(vertex_err.contains("Vertex AI Express"), "{vertex_err}");
        assert!(vertex_err.contains("AIza"), "{vertex_err}");
        assert!(!vertex_err.contains(vertex_secret), "{vertex_err}");

        let ant_secret = "sk-ant-fake-secret-do-not-leak";
        let ant_err = verify_provider_key_with_dialer(
            "anthropic",
            &Zeroizing::new(ant_secret.into()),
            dialer,
        )
        .await
        .unwrap_err();
        assert!(ant_err.contains("401 Unauthorized"), "{ant_err}");
        assert!(!ant_err.contains(ant_secret), "{ant_err}");

        upstream.await.unwrap();

        // 4. Unreachable socket -> connection failure without leaking secret.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed.local_addr().unwrap();
        drop(closed);
        let net_secret = "ghu_fake_network_error_secret";
        let net_err = verify_provider_key_with_dialer(
            "github",
            &Zeroizing::new(net_secret.into()),
            UpstreamDialer::LoopbackMock(closed_addr),
        )
        .await
        .unwrap_err();
        assert!(net_err.contains("Connection test failed"), "{net_err}");
        assert!(!net_err.contains(net_secret), "{net_err}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_loopback_provider_enforces_token_broker_no_redirects_no_traversal_and_no_keyring(
    ) {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ollama_addr = source.local_addr().unwrap();
        let canary = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let canary_addr = canary.local_addr().unwrap();
        let canary_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let canary_flag = canary_hit.clone();
        let canary_task = tokio::spawn(async move {
            if let Ok((_sock, _)) = canary.accept().await {
                canary_flag.store(true, Ordering::SeqCst);
            }
        });

        let upstream = tokio::spawn(async move {
            // 1. Valid chat completions call: must arrive with ZERO auth/session headers.
            let (socket1, _) = source.accept().await.unwrap();
            let svc1 = hyper::service::service_fn(|req: Request<Incoming>| async move {
                assert_eq!(req.uri().path(), "/v1/chat/completions");
                assert!(req.headers().get("authorization").is_none());
                assert!(req.headers().get("x-api-key").is_none());
                assert!(req.headers().get("x-hilo-session").is_none());
                assert!(req.headers().get("cookie").is_none());
                Ok::<_, Infallible>(response(StatusCode::OK, r#"{"choices":[]}"#))
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket1), svc1)
                .await;

            // 2. Upstream 302 redirect must be blocked without following Location.
            let (socket2, _) = source.accept().await.unwrap();
            let svc2 = hyper::service::service_fn(move |_req: Request<Incoming>| async move {
                Ok::<_, Infallible>(
                    Response::builder()
                        .status(StatusCode::FOUND)
                        .header("location", format!("http://{canary_addr}/escape"))
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                )
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket2), svc2)
                .await;
        });

        let mut local_profile = agent_registry::profiles::provider_profile("local-ollama")
            .unwrap()
            .clone();
        local_profile.upstream = format!("http://{ollama_addr}/v1");
        let dest =
            ValidatedDestination::from_contract(&local_profile.upstream, &local_profile).unwrap();
        let (gate, log) = allow_gate();
        let config =
            L7ProviderConfig::new_local_loopback(dest, AuthorizedDestination::LocalOnly, gate)
                .unwrap();
        let gateway = AgentGateway::start(config).unwrap();
        let endpoint = gateway.endpoint().clone();

        // Missing or wrong bearer token -> 401 before ToolBroker.
        let unauth = exchange(
            &endpoint,
            "POST /provider/local-ollama/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");

        // Path traversal / cross-provider route -> 403 before ToolBroker.
        for bad_target in [
            "/provider/openai/chat/completions",
            "/provider/local-ollama/../../etc/passwd",
            "/provider/local-ollama/%2e%2e/api/delete",
            "/provider/local-ollama//evil.example.com/v1",
            "http://evil.example.com/provider/local-ollama/chat/completions",
        ] {
            let resp = exchange(
                &endpoint,
                &format!(
                    "POST {bad_target} HTTP/1.1\r\nHost: 127.0.0.1\r\nx-hilo-session: {}\r\nConnection: close\r\n\r\n",
                    endpoint.session_token()
                ),
            );
            assert!(resp.starts_with("HTTP/1.1 403"), "{bad_target}: {resp}");
        }
        assert!(log.lock().unwrap().is_empty());

        // Valid request succeeds with zero injected credentials and is recorded in ToolBroker.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let ok_resp = client
            .post(format!("{}/chat/completions", endpoint.provider_base_url()))
            .header(
                "authorization",
                format!("Bearer {}", endpoint.session_token()),
            )
            .header("cookie", "must-strip")
            .body(r#"{"model":"qwen2.5-coder:7b","messages":[]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        assert_eq!(ok_resp.text().await.unwrap(), r#"{"choices":[]}"#);

        // 302 redirect is blocked -> 502 and canary is never hit.
        let redir_resp = client
            .post(format!("{}/chat/completions", endpoint.provider_base_url()))
            .header(
                "authorization",
                format!("Bearer {}", endpoint.session_token()),
            )
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(redir_resp.status(), StatusCode::BAD_GATEWAY);
        tokio::time::sleep(Duration::from_millis(50)).await;
        canary_task.abort();
        assert!(!canary_hit.load(Ordering::SeqCst));

        upstream.await.unwrap();
        let entries = log.lock().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].0,
            format!("POST http://{ollama_addr}/v1/chat/completions")
        );
        assert!(entries[0].1.succeeded);
        assert!(!entries[1].1.succeeded);
        assert!(entries[1].1.summary.contains("302"));
    }

    #[test]
    fn local_loopback_destination_and_auth_invariants_fail_closed() {
        let local = agent_registry::profiles::provider_profile("local-ollama")
            .unwrap()
            .clone();
        let dest = ValidatedDestination::from_contract(&local.upstream, &local).unwrap();
        assert_eq!(dest.locality, ProviderLocality::LocalLoopback);
        assert_eq!(dest.scheme(), "http");

        for bad in [
            "http://localhost:11434/v1",
            "https://127.0.0.1:11434/v1",
            "http://192.168.1.5:11434/v1",
            "http://127.0.0.1:11435/v1",
            "http://127.0.0.1:11434/v2",
            "http://user:pw@127.0.0.1:11434/v1",
        ] {
            assert!(
                ValidatedDestination::from_contract(bad, &local).is_err(),
                "{bad}"
            );
        }

        // LocalLoopback requires AuthorizedDestination::LocalOnly.
        let (gate, _) = allow_gate();
        assert!(L7ProviderConfig::new_local_loopback(
            dest.clone(),
            AuthorizedDestination::ManagedCloudEu,
            gate.clone()
        )
        .is_err());

        // LocalLoopback refuses keyring/HostSecret injection.
        let creds = Arc::new(StaticCredential {
            provider_id: "local-ollama".into(),
            secret: "must-not-be-used".into(),
        });
        let wrong_local = L7ProviderConfig::new(dest, creds, gate.clone());
        assert!(AgentGateway::start(wrong_local).is_err());

        // PublicHttps refuses unauthenticated local loopback config.
        let public = provider();
        let public_dest = ValidatedDestination::from_contract(&public.upstream, &public).unwrap();
        assert!(L7ProviderConfig::new_local_loopback(
            public_dest,
            AuthorizedDestination::LocalOnly,
            gate
        )
        .is_err());
    }
}
