//! Local runtime: a user-installed Ollama on a loopback port.
//!
//! The client ignores `HTTP(S)_PROXY` and follows no redirect, so a request for a local model
//! cannot be routed off the machine by the environment or by the server answering.
use crate::{
    gateway::{
        BackendOutput, BoxFuture, CancellationToken, ChatRequest, CompletionRequest, ModelBackend,
    },
    registry::{ModelEntry, ModelRegistry},
};
use host_core::{AuthorizedDestination, ModelProviderKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
use thiserror::Error;

/// Keep the model loaded between keystrokes: reloading it costs seconds.
const KEEP_ALIVE: &str = "30m";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Upper bound on a single NDJSON progress line from `/api/pull`.
pub const MAX_LINE_BYTES: usize = 64 * 1024;
const PULL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledModel {
    pub name: String,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaDaemonStatus {
    pub version: Option<String>,
    pub models: Vec<InstalledModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullProgress {
    pub status: String,
    pub digest: Option<String>,
    pub completed: Option<u64>,
    pub total: Option<u64>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OllamaError {
    #[error("Ollama is not running")]
    NotRunning,
    #[error("Ollama pull cancelled")]
    Cancelled,
    #[error("Ollama timed out while streaming")]
    Timeout,
    #[error("Ollama: {0}")]
    Api(String),
    #[error("Ollama answer is invalid: {0}")]
    Protocol(String),
    #[error("invalid local Ollama model entry: {0}")]
    InvalidEntry(String),
}

pub struct OllamaBackend {
    client: reqwest::Client,
}

fn client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(timeout)
        .build()
        .expect("HTTP client without TLS always builds")
}

fn streaming_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .build()
        .expect("HTTP client without TLS always builds")
}

fn validate_local_ollama_entry(entry: &ModelEntry) -> Result<(), OllamaError> {
    if entry.kind != ModelProviderKind::LocalOllama
        || entry.destination != AuthorizedDestination::LocalOnly
    {
        return Err(OllamaError::InvalidEntry(
            "only LocalOllama entries with LocalOnly destination are allowed".into(),
        ));
    }
    ModelRegistry::new(vec![entry.clone()])
        .map(|_| ())
        .map_err(|error| OllamaError::InvalidEntry(error.to_string()))
}

fn normalize_model_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_registry = trimmed
        .strip_prefix("registry.ollama.ai/library/")
        .or_else(|| trimmed.strip_prefix("library/"))
        .unwrap_or(trimmed);
    let last_segment = without_registry
        .rsplit('/')
        .next()
        .unwrap_or(without_registry);
    if last_segment.contains(':') {
        Some(without_registry.to_owned())
    } else {
        Some(format!("{without_registry}:latest"))
    }
}

/// Strict comparison of an installed Ollama model tag against an expected tag.
/// Distinguishes `qwen2.5-coder:1.5b` from `qwen2.5-coder:1.5b-base` while normalizing
/// Ollama's implicit `:latest` tag and `library/` / `registry.ollama.ai/library/` prefixes.
pub fn matches_model_tag(installed: &str, expected: &str) -> bool {
    match (
        normalize_model_tag(installed),
        normalize_model_tag(expected),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

impl OllamaBackend {
    pub fn new(timeout: Duration) -> Self {
        Self {
            client: client(timeout),
        }
    }
    async fn request(
        &self,
        entry: &ModelEntry,
        path: &str,
        body: Value,
        text_pointer: &str,
    ) -> Result<BackendOutput, String> {
        let response = self
            .client
            .post(format!("{}{path}", entry.endpoint.trim_end_matches('/')))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| "Ollama is not running".to_string())?;
        let value = read_json(response).await?;
        let count = |key: &str| {
            value[key]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
        };
        Ok(BackendOutput {
            text: value
                .pointer(text_pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            input_tokens: count("prompt_eval_count"),
            output_tokens: count("eval_count"),
        })
    }
}

impl Default for OllamaBackend {
    fn default() -> Self {
        Self::new(Duration::from_secs(20))
    }
}

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Ollama closed the connection".to_string())?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err("Ollama answer is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_json(response: reqwest::Response) -> Result<Value, String> {
    let status = response.status();
    let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES).await?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| "Ollama answer is not JSON".to_string())?;
    if !status.is_success() {
        let message = value["error"].as_str().unwrap_or("request failed");
        return Err(format!("Ollama: {message}"));
    }
    Ok(value)
}

impl ModelBackend for OllamaBackend {
    fn complete<'a>(
        &'a self,
        entry: &'a ModelEntry,
        request: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<BackendOutput, String>> {
        Box::pin(async move {
            // With `suffix`, Ollama applies the model's fill-in-the-middle template.
            let body = json!({
                "model": entry.model_name,
                "prompt": request.prefix,
                "suffix": request.suffix,
                "stream": false,
                "keep_alive": KEEP_ALIVE,
                "options": {
                    "num_predict": request.max_output_tokens,
                    "temperature": 0.2,
                    "top_p": 0.9,
                    "stop": request.stop,
                },
            });
            self.request(entry, "/api/generate", body, "/response")
                .await
        })
    }

    fn chat<'a>(
        &'a self,
        entry: &'a ModelEntry,
        request: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<BackendOutput, String>> {
        Box::pin(async move {
            let body = json!({
                "model": entry.model_name,
                "messages": request.messages,
                "stream": false,
                "keep_alive": KEEP_ALIVE,
                "options": { "num_predict": request.max_output_tokens },
            });
            self.request(entry, "/api/chat", body, "/message/content")
                .await
        })
    }
}

async fn fetch_tags(endpoint: &str) -> Option<Vec<InstalledModel>> {
    let response = client(Duration::from_secs(2))
        .get(format!("{}/api/tags", endpoint.trim_end_matches('/')))
        .send()
        .await
        .ok()?;
    let value = read_json(response).await.ok()?;
    let models = value.get("models")?.as_array()?;
    Some(
        models
            .iter()
            .filter_map(|model| {
                let name = model.get("name")?.as_str()?.to_owned();
                let size_bytes = model.get("size").and_then(Value::as_u64);
                Some(InstalledModel { name, size_bytes })
            })
            .collect(),
    )
}

async fn fetch_version(endpoint: &str) -> Option<String> {
    let response = client(Duration::from_secs(1))
        .get(format!("{}/api/version", endpoint.trim_end_matches('/')))
        .send()
        .await
        .ok()?;
    let value = read_json(response).await.ok()?;
    value
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// What a local Ollama offers right now: `None` when it is not running.
pub async fn installed_models(endpoint: &str) -> Option<Vec<String>> {
    fetch_tags(endpoint)
        .await
        .map(|models| models.into_iter().map(|model| model.name).collect())
}

/// Daemon status (installed models with sizes and optional version): `None` when Ollama is not running.
pub async fn daemon_status(endpoint: &str) -> Option<OllamaDaemonStatus> {
    let models = fetch_tags(endpoint).await?;
    let version = fetch_version(endpoint).await;
    Some(OllamaDaemonStatus { version, models })
}

fn parse_pull_line(raw: &[u8]) -> Result<Option<PullProgress>, OllamaError> {
    let trimmed = std::str::from_utf8(raw)
        .map_err(|_| OllamaError::Protocol("pull response line is not UTF-8".into()))?
        .trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|_| OllamaError::Protocol("pull response line is not JSON".into()))?;
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(OllamaError::Api(error.to_owned()));
    }
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let digest = value
        .get("digest")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let completed = value.get("completed").and_then(Value::as_u64);
    let total = value.get("total").and_then(Value::as_u64);
    if status.is_empty() && completed.is_none() && total.is_none() {
        return Ok(None);
    }
    Ok(Some(PullProgress {
        status,
        digest,
        completed,
        total,
    }))
}

/// Pulls a validated local Ollama model over loopback with streaming NDJSON progress and cancellation.
pub async fn pull_model<F>(
    entry: &ModelEntry,
    cancel: &CancellationToken,
    on_progress: F,
) -> Result<(), OllamaError>
where
    F: FnMut(PullProgress),
{
    pull_model_with_idle_timeout(entry, cancel, PULL_IDLE_TIMEOUT, on_progress).await
}

async fn pull_model_with_idle_timeout<F>(
    entry: &ModelEntry,
    cancel: &CancellationToken,
    idle_timeout: Duration,
    mut on_progress: F,
) -> Result<(), OllamaError>
where
    F: FnMut(PullProgress),
{
    validate_local_ollama_entry(entry)?;
    if cancel.is_cancelled() {
        return Err(OllamaError::Cancelled);
    }
    let body = json!({
        "model": entry.model_name,
        "stream": true,
    });
    let send_fut = streaming_client()
        .post(format!("{}/api/pull", entry.endpoint.trim_end_matches('/')))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send();

    let mut response = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(OllamaError::Cancelled),
        res = tokio::time::timeout(idle_timeout, send_fut) => {
            match res {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    if error.is_connect() {
                        return Err(OllamaError::NotRunning);
                    }
                    return Err(OllamaError::Api(error.to_string()));
                }
                Err(_) => return Err(OllamaError::Timeout),
            }
        }
    };

    let status = response.status();
    if !status.is_success() {
        let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES)
            .await
            .unwrap_or_default();
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(OllamaError::Api(message));
    }

    let mut buf: Vec<u8> = Vec::new();
    let mut saw_progress = false;
    loop {
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(OllamaError::Cancelled),
            res = tokio::time::timeout(idle_timeout, response.chunk()) => {
                match res {
                    Ok(Ok(chunk)) => chunk,
                    Ok(Err(_)) => return Err(OllamaError::Protocol("connection closed while pulling".into())),
                    Err(_) => return Err(OllamaError::Timeout),
                }
            }
        };
        let Some(bytes) = chunk else {
            break;
        };
        let mut slice = bytes.as_ref();
        while let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            let part = &slice[..pos];
            if buf.len().saturating_add(part.len()) > MAX_LINE_BYTES {
                return Err(OllamaError::Protocol(
                    "NDJSON line exceeds maximum size".into(),
                ));
            }
            buf.extend_from_slice(part);
            if let Some(progress) = parse_pull_line(&buf)? {
                saw_progress = true;
                on_progress(progress);
            }
            buf.clear();
            slice = &slice[pos + 1..];
        }
        if buf.len().saturating_add(slice.len()) > MAX_LINE_BYTES {
            return Err(OllamaError::Protocol(
                "NDJSON line exceeds maximum size".into(),
            ));
        }
        buf.extend_from_slice(slice);
    }

    if !buf.is_empty() {
        if let Some(progress) = parse_pull_line(&buf)? {
            saw_progress = true;
            on_progress(progress);
        }
    }
    if !saw_progress {
        return Err(OllamaError::Protocol("empty pull response".into()));
    }
    Ok(())
}

/// Removes a validated local Ollama model through `DELETE /api/delete` on loopback.
pub async fn delete_model(entry: &ModelEntry) -> Result<(), OllamaError> {
    validate_local_ollama_entry(entry)?;
    let body = json!({ "model": entry.model_name });
    let response = client(Duration::from_secs(10))
        .delete(format!(
            "{}/api/delete",
            entry.endpoint.trim_end_matches('/')
        ))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| {
            if error.is_connect() {
                OllamaError::NotRunning
            } else {
                OllamaError::Api(error.to_string())
            }
        })?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let bytes = read_bounded_bytes(response, MAX_RESPONSE_BYTES)
        .await
        .unwrap_or_default();
    let message = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("HTTP {status}"));
    Err(OllamaError::Api(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_tag_matching_is_strict_and_normalizes_defaults() {
        assert!(matches_model_tag(
            "qwen2.5-coder:1.5b",
            "qwen2.5-coder:1.5b"
        ));
        assert!(matches_model_tag(
            "qwen2.5-coder:1.5b-base",
            "qwen2.5-coder:1.5b-base"
        ));
        assert!(!matches_model_tag(
            "qwen2.5-coder:1.5b-base",
            "qwen2.5-coder:1.5b"
        ));
        assert!(!matches_model_tag(
            "qwen2.5-coder:1.5b",
            "qwen2.5-coder:1.5b-base"
        ));
        assert!(matches_model_tag("qwen2.5-coder:latest", "qwen2.5-coder"));
        assert!(matches_model_tag("qwen2.5-coder", "qwen2.5-coder:latest"));
        assert!(matches_model_tag(
            "library/qwen2.5-coder:1.5b",
            "qwen2.5-coder:1.5b"
        ));
        assert!(matches_model_tag(
            "registry.ollama.ai/library/qwen2.5-coder:1.5b",
            "qwen2.5-coder:1.5b"
        ));
        assert!(!matches_model_tag("", "qwen2.5-coder:1.5b"));
        assert!(!matches_model_tag("qwen2.5-coder:1.5b", ""));
    }

    #[tokio::test]
    async fn pull_and_delete_refuse_non_loopback_entries() {
        let mut bad = ModelRegistry::local_chat().entries()[0].clone();
        bad.endpoint = "http://localhost:11434".into();
        let err = pull_model(&bad, &CancellationToken::new(), |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, OllamaError::InvalidEntry(_)));
        let err = delete_model(&bad).await.unwrap_err();
        assert!(matches!(err, OllamaError::InvalidEntry(_)));
    }
}
