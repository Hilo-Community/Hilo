//! Bounded loopback-only HTTP clients for the Host's L7 `AgentGateway`:
//! - OpenAI-compatible `/provider/local-ollama/v1/chat/completions` (SSE streaming + tool calls)
//! - Host MCP relay (`POST /hilo-mcp`)
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(120);
const MCP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SSE_LINE_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_TOOLS: usize = 64;

#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub base_url: String,
    pub session_token: String,
}

#[derive(Debug, Clone)]
pub struct McpEndpoint {
    pub url: String,
    pub authorization: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_object_schema", rename = "inputSchema")]
    pub input_schema: Value,
}

fn default_object_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallInvocation {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    pub content: String,
    pub tool_calls: Vec<ToolCallInvocation>,
    pub cancelled: bool,
}

/// Validates that `raw` is a plain `http://` URL targeting a literal loopback IP (`127.0.0.1`
/// or `[::1]`) with a non-zero port and no embedded credentials.
pub fn validate_loopback_http_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| format!("invalid gateway URL: {raw}"))?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(format!("gateway URL must be plain http:// loopback: {raw}"));
    }
    let is_loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        _ => false,
    };
    if !is_loopback || url.port().map_or(true, |p| p == 0) {
        return Err(format!(
            "gateway URL must target a literal loopback IP and port: {raw}"
        ));
    }
    Ok(url)
}

pub fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(|err| format!("failed to build loopback HTTP client: {err}"))
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn consume_sse_data(
    data: &str,
    content: &mut String,
    tool_calls: &mut BTreeMap<u64, PartialToolCall>,
    on_text: &mut impl FnMut(&str),
    on_thought: &mut impl FnMut(&str),
) -> Result<bool, String> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    if trimmed == "[DONE]" {
        return Ok(true);
    }
    let payload: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid SSE JSON chunk: {e}"))?;
    if let Some(err) = payload.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("upstream model error");
        return Err(format!("Ollama error: {msg}"));
    }
    let Some(choice) = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return Ok(false);
    };
    let delta = choice.get("delta").or_else(|| choice.get("message"));
    if let Some(delta) = delta {
        if let Some(thought) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
        {
            if !thought.is_empty() {
                on_thought(thought);
            }
        }
        if let Some(chunk) = delta.get("content").and_then(Value::as_str) {
            if !chunk.is_empty() {
                content.push_str(chunk);
                on_text(chunk);
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for (pos, call) in calls.iter().enumerate() {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(pos as u64);
                let entry = tool_calls.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        entry.id = id.to_owned();
                    }
                }
                if let Some(func) = call.get("function") {
                    if let Some(name) = func.get("name").and_then(Value::as_str) {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                        entry.arguments.push_str(args);
                    } else if let Some(args_obj) = func.get("arguments").filter(|v| v.is_object()) {
                        entry.arguments = args_obj.to_string();
                    }
                }
            }
        }
    }
    Ok(false)
}

fn finalize_tool_calls(map: BTreeMap<u64, PartialToolCall>) -> Vec<ToolCallInvocation> {
    map.into_iter()
        .filter_map(|(idx, call)| {
            if call.name.trim().is_empty() {
                return None;
            }
            let id = if call.id.is_empty() {
                format!("call_{idx}")
            } else {
                call.id
            };
            let arguments = if call.arguments.trim().is_empty() {
                "{}".to_owned()
            } else {
                call.arguments
            };
            Some(ToolCallInvocation {
                id,
                name: call.name,
                arguments,
            })
        })
        .collect()
}

pub struct ChatCompletionRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [Value],
    pub tools: &'a [Value],
}

/// Streams one OpenAI-compatible `POST {base_url}/chat/completions` turn through `AgentGateway`.
pub async fn stream_chat_completion(
    client: &reqwest::Client,
    gateway: &GatewayConfig,
    request: &ChatCompletionRequest<'_>,
    cancel: &CancellationToken,
    mut on_text: impl FnMut(&str),
    mut on_thought: impl FnMut(&str),
) -> Result<AssistantTurn, String> {
    let base = validate_loopback_http_url(&gateway.base_url)?;
    let endpoint = format!("{}/chat/completions", base.as_str().trim_end_matches('/'));
    let mut body = json!({
        "model": request.model,
        "messages": request.messages,
        "stream": true,
    });
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.to_vec());
    }

    let send_future = client
        .post(&endpoint)
        .header("authorization", format!("Bearer {}", gateway.session_token))
        .header("x-hilo-session", &gateway.session_token)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream, application/json")
        .body(body.to_string())
        .send();

    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Ok(AssistantTurn { cancelled: true, ..Default::default() });
        }
        res = send_future => {
            res.map_err(|err| format!("failed to reach local Ollama gateway: {err}"))?
        }
    };

    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !status.is_success() {
        let err_bytes = response.bytes().await.unwrap_or_default();
        let preview = String::from_utf8_lossy(&err_bytes[..err_bytes.len().min(512)]);
        let message = serde_json::from_slice::<Value>(&err_bytes)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| {
                        e.get("message")
                            .and_then(Value::as_str)
                            .or_else(|| e.as_str())
                    })
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| preview.trim().to_owned());
        return Err(format!(
            "Local Ollama returned HTTP {}: {}",
            status.as_u16(),
            if message.is_empty() {
                "request failed"
            } else {
                &message
            }
        ));
    }

    let mut content = String::new();
    let mut tool_calls = BTreeMap::<u64, PartialToolCall>::new();

    if content_type.contains("application/json") {
        let bytes = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Ok(AssistantTurn { cancelled: true, ..Default::default() });
            }
            res = response.bytes() => res.map_err(|e| format!("failed reading response: {e}"))?,
        };
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err("upstream response exceeded size ceiling".into());
        }
        let text = String::from_utf8(bytes.to_vec())
            .map_err(|_| "upstream response was not valid UTF-8".to_owned())?;
        consume_sse_data(
            &text,
            &mut content,
            &mut tool_calls,
            &mut on_text,
            &mut on_thought,
        )?;
        return Ok(AssistantTurn {
            content,
            tool_calls: finalize_tool_calls(tool_calls),
            cancelled: false,
        });
    }

    let mut stream = response.bytes_stream();
    let mut buffer = Vec::<u8>::new();
    let mut total_bytes: usize = 0;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Ok(AssistantTurn {
                    content,
                    tool_calls: Vec::new(),
                    cancelled: true,
                });
            }
            next = stream.try_next() => {
                next.map_err(|err| format!("stream error from local Ollama: {err}"))?
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_RESPONSE_BYTES {
            return Err("upstream SSE stream exceeded size ceiling".into());
        }
        buffer.extend_from_slice(&chunk);
        while let Some(newline_pos) = buffer.iter().position(|b| *b == b'\n') {
            if newline_pos > MAX_SSE_LINE_BYTES {
                return Err("SSE line exceeded size ceiling".into());
            }
            let line_bytes: Vec<u8> = buffer.drain(..=newline_pos).collect();
            let line = String::from_utf8(line_bytes)
                .map_err(|_| "SSE line was not valid UTF-8".to_owned())?;
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if let Some(data) = trimmed.strip_prefix("data:") {
                if consume_sse_data(
                    data,
                    &mut content,
                    &mut tool_calls,
                    &mut on_text,
                    &mut on_thought,
                )? {
                    return Ok(AssistantTurn {
                        content,
                        tool_calls: finalize_tool_calls(tool_calls),
                        cancelled: false,
                    });
                }
            }
        }
        if buffer.len() > MAX_SSE_LINE_BYTES {
            return Err("unterminated SSE line exceeded size ceiling".into());
        }
    }
    if !buffer.is_empty() {
        let trailing = String::from_utf8(buffer)
            .map_err(|_| "trailing SSE line was not valid UTF-8".to_owned())?;
        if let Some(data) = trailing.trim().strip_prefix("data:") {
            let _ = consume_sse_data(
                data,
                &mut content,
                &mut tool_calls,
                &mut on_text,
                &mut on_thought,
            )?;
        }
    }

    Ok(AssistantTurn {
        content,
        tool_calls: finalize_tool_calls(tool_calls),
        cancelled: false,
    })
}

pub struct McpHttpClient {
    endpoint: McpEndpoint,
    next_id: AtomicU64,
    initialized: bool,
}

impl McpHttpClient {
    pub fn new(endpoint: McpEndpoint) -> Result<Self, String> {
        validate_loopback_http_url(&endpoint.url)?;
        Ok(Self {
            endpoint,
            next_id: AtomicU64::new(1),
            initialized: false,
        })
    }

    async fn post_jsonrpc(
        &self,
        client: &reqwest::Client,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, String> {
        let send_fut = client
            .post(&self.endpoint.url)
            .timeout(MCP_TIMEOUT)
            .header("authorization", &self.endpoint.authorization)
            .header("content-type", "application/json")
            .body(payload.to_string())
            .send();

        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("cancelled".into()),
            res = send_fut => res.map_err(|e| format!("MCP relay error: {e}"))?,
        };
        let status = response.status();
        if status.as_u16() == 202 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(format!("MCP relay returned HTTP {}", status.as_u16()));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("MCP relay read error: {e}"))?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err("MCP relay response exceeded ceiling".into());
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("invalid MCP JSON: {e}"))?;
        Ok(Some(value))
    }

    pub async fn discover_tools(
        &mut self,
        client: &reqwest::Client,
        cancel: &CancellationToken,
    ) -> Result<Vec<McpToolDef>, String> {
        if !self.initialized {
            let init_id = self.next_id.fetch_add(1, Ordering::SeqCst);
            let _ = self
                .post_jsonrpc(
                    client,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_id,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": {},
                            "clientInfo": { "name": "hilo-local-acp", "version": "0.1.0" }
                        }
                    }),
                    cancel,
                )
                .await?;
            let _ = self
                .post_jsonrpc(
                    client,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/initialized"
                    }),
                    cancel,
                )
                .await?;
            self.initialized = true;
        }
        let list_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let Some(reply) = self
            .post_jsonrpc(
                client,
                &json!({
                    "jsonrpc": "2.0",
                    "id": list_id,
                    "method": "tools/list",
                    "params": {}
                }),
                cancel,
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        if let Some(err) = reply.get("error") {
            return Err(format!("MCP tools/list failed: {err}"));
        }
        let raw_tools = reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut parsed = Vec::new();
        for item in raw_tools.into_iter().take(MAX_MCP_TOOLS) {
            if let Ok(def) = serde_json::from_value::<McpToolDef>(item) {
                if !def.name.is_empty() {
                    parsed.push(def);
                }
            }
        }
        Ok(parsed)
    }

    pub async fn call_tool(
        &self,
        client: &reqwest::Client,
        name: &str,
        arguments: Value,
        cancel: &CancellationToken,
    ) -> Result<(String, bool), String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let Some(reply) = self
            .post_jsonrpc(
                client,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": {
                        "name": name,
                        "arguments": arguments
                    }
                }),
                cancel,
            )
            .await?
        else {
            return Err("MCP tools/call returned no response".into());
        };
        if let Some(err) = reply.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP tool call denied");
            return Ok((msg.to_owned(), true));
        }
        let result = &reply["result"];
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| result.to_string());
        Ok((text, is_error))
    }
}
