//! Sandboxed ACP v1 JSON-RPC stdio adapter for local Ollama via Hilo's L7 `AgentGateway`.
//!
//! Speaks ACP v1 over newline-delimited JSON-RPC on stdio (`initialize`, `authenticate`,
//! `session/new`, `session/set_config_option`, `session/set_model`, `session/prompt`,
//! `session/cancel`), calls `/provider/local-ollama/v1/chat/completions` through the Host's
//! loopback `AgentGateway` using only the ephemeral session `ProxyBearerToken`, and routes tool
//! invocations to `/hilo-mcp` (`ToolBroker`) and ACP `fs/*` (Judge proposals).
pub mod client;

use client::{
    build_http_client, stream_chat_completion, validate_loopback_http_url, ChatCompletionRequest,
    GatewayConfig, McpEndpoint, McpHttpClient, McpToolDef,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, Mutex as AsyncMutex},
};
use tokio_util::sync::CancellationToken;

const MAX_INCOMING_LINE_BYTES: usize = 1024 * 1024;
const MAX_TOOL_ROUNDS: usize = 12;
const MAX_TOOL_RESULT_BYTES: usize = 64 * 1024;
const MAX_HISTORY_MESSAGES: usize = 64;
const DEFAULT_MODEL: &str = "qwen2.5-coder:7b";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct AdapterConfig {
    pub gateway_base_url: Option<String>,
    pub gateway_token: Option<String>,
    pub default_model: String,
    pub available_models: Vec<ModelChoice>,
}

impl AdapterConfig {
    pub fn from_env() -> Self {
        let gateway_base_url = std::env::var("HILO_LOCAL_ACP_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let gateway_token = std::env::var("HILO_LOCAL_ACP_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let default_model = std::env::var("HILO_LOCAL_ACP_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
        let mut available_models: Vec<ModelChoice> = std::env::var("HILO_LOCAL_ACP_MODELS")
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        if !available_models.iter().any(|m| m.id == default_model) {
            available_models.insert(
                0,
                ModelChoice {
                    id: default_model.clone(),
                    name: default_model.clone(),
                },
            );
        }
        Self {
            gateway_base_url,
            gateway_token,
            default_model,
            available_models,
        }
    }
}

struct SessionState {
    session_id: String,
    cwd: String,
    model: String,
    mcp: Option<McpHttpClient>,
    mcp_tools: Option<Vec<McpToolDef>>,
    history: Vec<Value>,
}

impl SessionState {
    fn new(session_id: String, cwd: String, model: String, mcp: Option<McpHttpClient>) -> Self {
        Self {
            session_id,
            cwd,
            model,
            mcp,
            mcp_tools: None,
            history: Vec::new(),
        }
    }
}

struct WireWriter<W> {
    writer: AsyncMutex<W>,
    next_id: AtomicU64,
    pending_host_replies: Mutex<BTreeMap<u64, oneshot::Sender<Value>>>,
}

impl<W: AsyncWrite + Unpin> WireWriter<W> {
    fn new(writer: W) -> Self {
        Self {
            writer: AsyncMutex::new(writer),
            next_id: AtomicU64::new(1000),
            pending_host_replies: Mutex::new(BTreeMap::new()),
        }
    }

    async fn send_raw(&self, value: &Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let mut guard = self.writer.lock().await;
        guard
            .write_all(&line)
            .await
            .map_err(|e| format!("stdout write failed: {e}"))?;
        guard
            .flush()
            .await
            .map_err(|e| format!("stdout flush failed: {e}"))?;
        Ok(())
    }

    async fn reply_ok(&self, id: &Value, result: Value) -> Result<(), String> {
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        }))
        .await
    }

    async fn reply_err(&self, id: &Value, code: i64, message: &str) -> Result<(), String> {
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }))
        .await
    }

    async fn notify_update(&self, session_id: &str, update: Value) -> Result<(), String> {
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": update
            }
        }))
        .await
    }

    /// Sends an adapter-initiated ACP request (`fs/read_text_file`, `fs/write_text_file`) to the
    /// Host and waits for its JSON-RPC response, aborting promptly if `cancel` triggers.
    async fn call_host(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .pending_host_replies
                .lock()
                .map_err(|_| "pending replies lock poisoned".to_owned())?;
            pending.insert(id, tx);
        }
        if let Err(error) = self
            .send_raw(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }))
            .await
        {
            if let Ok(mut pending) = self.pending_host_replies.lock() {
                pending.remove(&id);
            }
            return Err(error);
        }

        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                if let Ok(mut pending) = self.pending_host_replies.lock() {
                    pending.remove(&id);
                }
                return Err("cancelled".into());
            }
            res = rx => res.map_err(|_| "Host closed connection before answering request".to_owned())?,
        };
        if let Some(err) = response.get("error") {
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Host denied request");
            return Err(message.to_owned());
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    fn resolve_host_reply(&self, message: Value) -> bool {
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            return false;
        };
        let sender = self
            .pending_host_replies
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&id));
        if let Some(tx) = sender {
            let _ = tx.send(message);
            true
        } else {
            false
        }
    }
}

fn config_options_json(available: &[ModelChoice], current: &str) -> Value {
    let options: Vec<Value> = available
        .iter()
        .map(|choice| {
            json!({
                "value": choice.id,
                "name": choice.name
            })
        })
        .collect();
    json!([{
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": current,
        "options": options
    }])
}

fn builtin_fs_tools() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file in the project workspace through Hilo's Host file boundary.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path relative to the workspace root" },
                        "line": { "type": "integer", "description": "Optional 1-based starting line" },
                        "limit": { "type": "integer", "description": "Optional maximum number of lines" }
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Propose writing complete file contents through Hilo's Judge (the user reviews and approves every change before it is applied).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path relative to the workspace root" },
                        "content": { "type": "string", "description": "Complete proposed file text" }
                    },
                    "required": ["path", "content"]
                }
            }
        }),
    ]
}

fn mcp_tools_to_openai(mcp_tools: &[McpToolDef]) -> Vec<Value> {
    mcp_tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema
                }
            })
        })
        .collect()
}

fn resolve_acp_path(cwd: &str, raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() {
        trimmed.to_owned()
    } else {
        Path::new(cwd)
            .join(candidate)
            .to_string_lossy()
            .into_owned()
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let end = (0..=max_bytes)
        .rfind(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    format!("{}… [truncated]", &text[..end])
}

fn extract_mcp_endpoint(params: &Value) -> Option<McpEndpoint> {
    let servers = params.get("mcpServers")?.as_array()?;
    for server in servers {
        if server.get("type").and_then(Value::as_str) != Some("http") {
            continue;
        }
        let url = server.get("url").and_then(Value::as_str)?;
        if validate_loopback_http_url(url).is_err() {
            continue;
        }
        let authorization = server
            .get("headers")
            .and_then(Value::as_array)
            .and_then(|headers| {
                headers.iter().find_map(|h| {
                    let name = h.get("name").and_then(Value::as_str)?;
                    if name.eq_ignore_ascii_case("authorization") {
                        h.get("value").and_then(Value::as_str).map(str::to_owned)
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default();
        if !authorization.is_empty() {
            return Some(McpEndpoint {
                url: url.to_owned(),
                authorization,
            });
        }
    }
    None
}

fn extract_prompt_text(params: &Value) -> String {
    let Some(blocks) = params.get("prompt").and_then(Value::as_array) else {
        return String::new();
    };
    blocks
        .iter()
        .filter_map(|block| {
            if block.get("type").and_then(Value::as_str) == Some("text") {
                block.get("text").and_then(Value::as_str)
            } else {
                None
            }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "read_file"
        | "search_codebase"
        | "get_symbol_definition"
        | "get_impact_graph"
        | "get_diagnostics"
        | "build_context_bundle" => "read",
        "write_file" | "propose_edit" => "edit",
        _ => "other",
    }
}

fn system_prompt(cwd: &str, has_mcp: bool) -> String {
    let mut text = format!(
        "You are a local coding agent running inside Hilo's read-only sandbox (workspace: {cwd}).\n\
         - Use `read_file` to inspect files before editing.\n\
         - Use `write_file` (or `propose_edit` when available) to propose edits: Hilo shows every change as a Judge diff proposal for the user to review."
    );
    if has_mcp {
        text.push_str(
            "\n- You also have access to Hilo's local MCP index tools (`search_codebase`, `get_symbol_definition`, `get_impact_graph`, `get_diagnostics`, `build_context_bundle`, `propose_edit`).",
        );
    }
    text
}

/// Runs the local ACP adapter over standard input and standard output.
pub async fn run_stdio(config: AdapterConfig) -> Result<(), String> {
    // Use a dedicated blocking thread for stdin because Windows pipe stdin does not always
    // play nicely with async readiness polling when combined with stdout writes.
    let (line_tx, mut line_rx) = mpsc::channel::<Result<Option<String>, String>>(64);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = std::io::BufReader::new(stdin.lock());
        loop {
            let mut buf = Vec::new();
            match read_bounded_line_sync(&mut reader, &mut buf, MAX_INCOMING_LINE_BYTES) {
                Ok(0) => {
                    let _ = line_tx.blocking_send(Ok(None));
                    break;
                }
                Ok(_) => match String::from_utf8(buf) {
                    Ok(line) => {
                        if line_tx.blocking_send(Ok(Some(line))).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = line_tx.blocking_send(Err("stdin contained invalid UTF-8".into()));
                        break;
                    }
                },
                Err(error) => {
                    let _ = line_tx.blocking_send(Err(error));
                    break;
                }
            }
        }
    });

    let stdout = tokio::io::stdout();
    run_adapter_from_lines(&mut line_rx, stdout, config).await
}

fn read_bounded_line_sync(
    reader: &mut impl std::io::BufRead,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<usize, String> {
    out.clear();
    loop {
        let available = reader
            .fill_buf()
            .map_err(|e| format!("stdin read failed: {e}"))?;
        if available.is_empty() {
            return Ok(out.len());
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |pos| pos + 1);
        if out.len() + take > limit {
            return Err("incoming JSON-RPC line exceeded size limit".into());
        }
        out.extend_from_slice(&available[..take]);
        reader.consume(take);
        if out.last() == Some(&b'\n') {
            return Ok(out.len());
        }
    }
}

/// Runs the local ACP adapter over arbitrary async streams (used by deterministic tests).
pub async fn run_adapter<R, W>(input: R, output: W, config: AdapterConfig) -> Result<(), String>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (line_tx, mut line_rx) = mpsc::channel::<Result<Option<String>, String>>(64);
    tokio::spawn(async move {
        let mut reader = BufReader::new(input);
        loop {
            let mut buf = Vec::new();
            match read_bounded_line_async(&mut reader, &mut buf, MAX_INCOMING_LINE_BYTES).await {
                Ok(0) => {
                    let _ = line_tx.send(Ok(None)).await;
                    break;
                }
                Ok(_) => match String::from_utf8(buf) {
                    Ok(line) => {
                        if line_tx.send(Ok(Some(line))).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = line_tx
                            .send(Err("input contained invalid UTF-8".into()))
                            .await;
                        break;
                    }
                },
                Err(error) => {
                    let _ = line_tx.send(Err(error)).await;
                    break;
                }
            }
        }
    });
    run_adapter_from_lines(&mut line_rx, output, config).await
}

async fn read_bounded_line_async<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<usize, String> {
    out.clear();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("input read failed: {e}"))?;
        if available.is_empty() {
            return Ok(out.len());
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |pos| pos + 1);
        if out.len() + take > limit {
            return Err("incoming JSON-RPC line exceeded size limit".into());
        }
        out.extend_from_slice(&available[..take]);
        reader.consume(take);
        if out.last() == Some(&b'\n') {
            return Ok(out.len());
        }
    }
}

async fn run_adapter_from_lines<W>(
    line_rx: &mut mpsc::Receiver<Result<Option<String>, String>>,
    output: W,
    config: AdapterConfig,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let wire = Arc::new(WireWriter::new(output));
    let http_client = build_http_client()?;
    let active_cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));

    // Split incoming messages into:
    // - Host replies to our `fs/*` requests (routed immediately to waiting oneshot senders)
    // - `session/cancel` notifications (immediately cancel active turn)
    // - Ordered Host requests processed sequentially by the session loop
    let (request_tx, mut request_rx) = mpsc::channel::<Value>(64);
    let wire_for_dispatch = Arc::clone(&wire);
    let cancel_for_dispatch = Arc::clone(&active_cancel);

    let state_task = tokio::spawn(async move {
        let mut gateway = match (&config.gateway_base_url, &config.gateway_token) {
            (Some(base_url), Some(session_token)) => Some(GatewayConfig {
                base_url: base_url.clone(),
                session_token: session_token.clone(),
            }),
            _ => None,
        };
        let available_models = config.available_models.clone();
        let default_model = config.default_model.clone();
        let mut session_counter: u64 = 0;
        let mut session: Option<SessionState> = None;

        while let Some(message) = request_rx.recv().await {
            let Some(method) = message.get("method").and_then(Value::as_str) else {
                continue;
            };
            let id = message.get("id").cloned();
            let params = message.get("params").cloned().unwrap_or(Value::Null);

            match method {
                "initialize" => {
                    if let Some(id) = id {
                        let _ = wire
                            .reply_ok(
                                &id,
                                json!({
                                    "protocolVersion": 1,
                                    "agentInfo": {
                                        "name": "hilo-local-acp",
                                        "version": env!("CARGO_PKG_VERSION")
                                    },
                                    "agentCapabilities": {
                                        "mcpCapabilities": { "http": true }
                                    },
                                    "authMethods": [{
                                        "id": "hilo-gateway",
                                        "name": "Hilo Local Ollama Gateway",
                                        "_meta": {
                                            "gateway": { "protocol": "openai" }
                                        }
                                    }]
                                }),
                            )
                            .await;
                    }
                }
                "authenticate" => {
                    let gw_meta = &params["_meta"]["gateway"];
                    if let Some(base_url) = gw_meta.get("baseUrl").and_then(Value::as_str) {
                        if let Err(err) = validate_loopback_http_url(base_url) {
                            if let Some(id) = id {
                                let _ = wire.reply_err(&id, -32602, &err).await;
                            }
                            continue;
                        }
                        let token = gw_meta
                            .get("headers")
                            .and_then(Value::as_object)
                            .and_then(|headers| {
                                headers
                                    .get("x-hilo-session")
                                    .and_then(Value::as_str)
                                    .or_else(|| {
                                        headers
                                            .get("authorization")
                                            .and_then(Value::as_str)
                                            .map(|v| v.strip_prefix("Bearer ").unwrap_or(v))
                                    })
                            })
                            .map(str::to_owned)
                            .or_else(|| config.gateway_token.clone())
                            .unwrap_or_default();
                        if token.is_empty() {
                            if let Some(id) = id {
                                let _ = wire
                                    .reply_err(&id, -32602, "missing gateway session token")
                                    .await;
                            }
                            continue;
                        }
                        gateway = Some(GatewayConfig {
                            base_url: base_url.to_owned(),
                            session_token: token,
                        });
                    }
                    if let Some(id) = id {
                        let _ = wire.reply_ok(&id, json!({})).await;
                    }
                }
                "session/new" => {
                    let Some(id) = id else { continue };
                    let cwd = params
                        .get("cwd")
                        .and_then(Value::as_str)
                        .unwrap_or(".")
                        .to_owned();
                    let mcp = extract_mcp_endpoint(&params)
                        .and_then(|endpoint| McpHttpClient::new(endpoint).ok());
                    session_counter += 1;
                    let session_id = format!("local-acp-{session_counter}");
                    let model = default_model.clone();
                    session = Some(SessionState::new(
                        session_id.clone(),
                        cwd,
                        model.clone(),
                        mcp,
                    ));
                    let _ = wire
                        .reply_ok(
                            &id,
                            json!({
                                "sessionId": session_id,
                                "configOptions": config_options_json(&available_models, &model)
                            }),
                        )
                        .await;
                }
                "session/set_config_option" => {
                    let Some(id) = id else { continue };
                    let Some(sess) = session.as_mut() else {
                        let _ = wire.reply_err(&id, -32002, "no active session").await;
                        continue;
                    };
                    let config_id = params.get("configId").and_then(Value::as_str).unwrap_or("");
                    let value = params.get("value").and_then(Value::as_str).unwrap_or("");
                    if config_id == "model"
                        && available_models.iter().any(|choice| choice.id == value)
                    {
                        sess.model = value.to_owned();
                        let _ = wire
                            .reply_ok(
                                &id,
                                json!({
                                    "configOptions": config_options_json(&available_models, &sess.model)
                                }),
                            )
                            .await;
                    } else {
                        let _ = wire
                            .reply_err(&id, -32602, "unsupported model or option value")
                            .await;
                    }
                }
                "session/set_model" => {
                    let Some(id) = id else { continue };
                    let Some(sess) = session.as_mut() else {
                        let _ = wire.reply_err(&id, -32002, "no active session").await;
                        continue;
                    };
                    let model_id = params.get("modelId").and_then(Value::as_str).unwrap_or("");
                    if available_models.iter().any(|choice| choice.id == model_id) {
                        sess.model = model_id.to_owned();
                        let _ = wire.reply_ok(&id, json!({})).await;
                    } else {
                        let _ = wire.reply_err(&id, -32602, "unsupported model").await;
                    }
                }
                "session/prompt" => {
                    let Some(id) = id else { continue };
                    let Some(sess) = session.as_mut() else {
                        let _ = wire.reply_err(&id, -32002, "no active session").await;
                        continue;
                    };
                    let Some(gw) = gateway.as_ref() else {
                        let _ = wire
                            .reply_err(&id, -32000, "local Ollama gateway is not configured")
                            .await;
                        continue;
                    };
                    let prompt_text = extract_prompt_text(&params);
                    let turn_cancel = CancellationToken::new();
                    if let Ok(mut slot) = active_cancel.lock() {
                        *slot = Some(turn_cancel.clone());
                    }
                    let outcome =
                        handle_prompt(&http_client, &wire, gw, sess, prompt_text, &turn_cancel)
                            .await;
                    if let Ok(mut slot) = active_cancel.lock() {
                        slot.take();
                    }
                    match outcome {
                        Ok(stop_reason) => {
                            let _ = wire
                                .reply_ok(&id, json!({ "stopReason": stop_reason }))
                                .await;
                        }
                        Err(err) => {
                            let _ = wire.reply_err(&id, -32000, &err).await;
                        }
                    }
                }
                _ => {
                    if let Some(id) = id {
                        let _ = wire
                            .reply_err(&id, -32601, &format!("unsupported method: {method}"))
                            .await;
                    }
                }
            }
        }
    });

    while let Some(item) = line_rx.recv().await {
        match item {
            Ok(None) => break,
            Ok(Some(line)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let message: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => return Err(format!("invalid JSON-RPC message: {e}")),
                };
                if message.get("method").is_none() {
                    let _ = wire_for_dispatch.resolve_host_reply(message);
                    continue;
                }
                if message.get("method").and_then(Value::as_str) == Some("session/cancel") {
                    if let Ok(guard) = cancel_for_dispatch.lock() {
                        if let Some(token) = guard.as_ref() {
                            token.cancel();
                        }
                    }
                    continue;
                }
                if request_tx.send(message).await.is_err() {
                    break;
                }
            }
            Err(error) => return Err(error),
        }
    }

    drop(request_tx);
    let _ = tokio::time::timeout(Duration::from_secs(5), state_task).await;
    Ok(())
}

async fn handle_prompt<W: AsyncWrite + Unpin + Send + 'static>(
    http_client: &reqwest::Client,
    wire: &Arc<WireWriter<W>>,
    gateway: &GatewayConfig,
    session: &mut SessionState,
    prompt_text: String,
    cancel: &CancellationToken,
) -> Result<&'static str, String> {
    if prompt_text.trim().is_empty() {
        return Ok("end_turn");
    }

    // Lazily discover tools from `/hilo-mcp` once per session.
    if session.mcp_tools.is_none() {
        let discovered = if let Some(mcp) = session.mcp.as_mut() {
            match mcp.discover_tools(http_client, cancel).await {
                Ok(tools) => tools,
                Err(_) if cancel.is_cancelled() => return Ok("cancelled"),
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };
        session.mcp_tools = Some(discovered);
    }

    let mcp_tools = session.mcp_tools.clone().unwrap_or_default();
    let mcp_tool_names: BTreeSet<String> = mcp_tools.iter().map(|t| t.name.clone()).collect();
    let mut openai_tools = builtin_fs_tools();
    openai_tools.extend(mcp_tools_to_openai(&mcp_tools));

    if session.history.is_empty() {
        session.history.push(json!({
            "role": "system",
            "content": system_prompt(&session.cwd, !mcp_tools.is_empty())
        }));
    }
    session.history.push(json!({
        "role": "user",
        "content": prompt_text
    }));
    trim_history(&mut session.history);

    for _round in 0..MAX_TOOL_ROUNDS {
        if cancel.is_cancelled() {
            return Ok("cancelled");
        }

        let session_id = session.session_id.clone();

        // Stream chunks live through a bounded channel so we can flush ACP updates promptly.
        let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<(bool, String)>();
        let wire_for_chunks = Arc::clone(wire);
        let sid_for_chunks = session_id.clone();
        let flush_task = tokio::spawn(async move {
            while let Some((is_thought, text)) = chunk_rx.recv().await {
                let kind = if is_thought {
                    "agent_thought_chunk"
                } else {
                    "agent_message_chunk"
                };
                let _ = wire_for_chunks
                    .notify_update(
                        &sid_for_chunks,
                        json!({
                            "sessionUpdate": kind,
                            "content": { "type": "text", "text": text }
                        }),
                    )
                    .await;
            }
        });

        let req = ChatCompletionRequest {
            model: &session.model,
            messages: &session.history,
            tools: &openai_tools,
        };
        let turn = stream_chat_completion(
            http_client,
            gateway,
            &req,
            cancel,
            |text| {
                let _ = chunk_tx.send((false, text.to_owned()));
            },
            |thought| {
                let _ = chunk_tx.send((true, thought.to_owned()));
            },
        )
        .await;
        drop(chunk_tx);
        let _ = flush_task.await;

        let turn = turn?;
        if turn.cancelled || cancel.is_cancelled() {
            return Ok("cancelled");
        }

        if turn.tool_calls.is_empty() {
            session.history.push(json!({
                "role": "assistant",
                "content": turn.content
            }));
            trim_history(&mut session.history);
            return Ok("end_turn");
        }

        let assistant_tool_calls: Vec<Value> = turn
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments
                    }
                })
            })
            .collect();
        session.history.push(json!({
            "role": "assistant",
            "content": turn.content,
            "tool_calls": assistant_tool_calls
        }));

        for call in &turn.tool_calls {
            if cancel.is_cancelled() {
                return Ok("cancelled");
            }
            let _ = wire
                .notify_update(
                    &session.session_id,
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": call.id,
                        "kind": tool_kind(&call.name),
                        "title": call.name,
                        "status": "in_progress"
                    }),
                )
                .await;

            let parsed_args: Value =
                serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));

            let (output_text, failed) = execute_tool_call(
                http_client,
                wire,
                session,
                &mcp_tool_names,
                &call.name,
                parsed_args,
                cancel,
            )
            .await;

            if cancel.is_cancelled() {
                let _ = wire
                    .notify_update(
                        &session.session_id,
                        json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": call.id,
                            "status": "failed"
                        }),
                    )
                    .await;
                return Ok("cancelled");
            }

            let _ = wire
                .notify_update(
                    &session.session_id,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call.id,
                        "status": if failed { "failed" } else { "completed" }
                    }),
                )
                .await;

            session.history.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "content": truncate_utf8(&output_text, MAX_TOOL_RESULT_BYTES)
            }));
        }
        trim_history(&mut session.history);
    }

    Ok("max_turn_requests")
}

async fn execute_tool_call<W: AsyncWrite + Unpin>(
    http_client: &reqwest::Client,
    wire: &Arc<WireWriter<W>>,
    session: &SessionState,
    mcp_tool_names: &BTreeSet<String>,
    name: &str,
    args: Value,
    cancel: &CancellationToken,
) -> (String, bool) {
    match name {
        "read_file" => {
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ("Missing required `path` argument".into(), true);
            };
            let mut params = json!({
                "sessionId": session.session_id,
                "path": resolve_acp_path(&session.cwd, path)
            });
            if let Some(line) = args.get("line").and_then(Value::as_u64) {
                params["line"] = json!(line);
            }
            if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
                params["limit"] = json!(limit);
            }
            match wire.call_host("fs/read_text_file", params, cancel).await {
                Ok(result) => (
                    result
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    false,
                ),
                Err(error) => (format!("read_file error: {error}"), true),
            }
        }
        "write_file" => {
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ("Missing required `path` argument".into(), true);
            };
            let Some(content) = args.get("content").and_then(Value::as_str) else {
                return ("Missing required `content` argument".into(), true);
            };
            let params = json!({
                "sessionId": session.session_id,
                "path": resolve_acp_path(&session.cwd, path),
                "content": content
            });
            match wire.call_host("fs/write_text_file", params, cancel).await {
                Ok(_) => (
                    format!("Proposed edit for {path} submitted to Hilo Judge for review."),
                    false,
                ),
                Err(error) => (format!("write_file error: {error}"), true),
            }
        }
        other if mcp_tool_names.contains(other) => {
            let Some(mcp) = session.mcp.as_ref() else {
                return ("Hilo MCP relay is unavailable".into(), true);
            };
            match mcp.call_tool(http_client, other, args, cancel).await {
                Ok((text, is_error)) => (text, is_error),
                Err(error) => (format!("MCP tool error: {error}"), true),
            }
        }
        other => (format!("Unknown tool: {other}"), true),
    }
}

fn trim_history(history: &mut Vec<Value>) {
    if history.len() <= MAX_HISTORY_MESSAGES {
        return;
    }
    let excess = history.len() - MAX_HISTORY_MESSAGES;
    // Keep index 0 (the system prompt) intact.
    if history.len() > 1 + excess {
        history.drain(1..1 + excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full, StreamBody};
    use hyper::{
        body::{Frame, Incoming},
        Request, Response, StatusCode,
    };
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use tokio::net::TcpListener;

    async fn write_json(writer: &mut (impl AsyncWrite + Unpin), value: &Value) {
        let mut bytes = serde_json::to_vec(value).unwrap();
        bytes.push(b'\n');
        writer.write_all(&bytes).await.unwrap();
        writer.flush().await.unwrap();
    }

    async fn read_json(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("timed out waiting for adapter message")
            .unwrap();
        assert!(n > 0, "adapter closed stream unexpectedly");
        serde_json::from_str(line.trim()).unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn full_acp_handshake_tool_calling_fs_and_mcp_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let chat_turn = Arc::new(AtomicU64::new(0));
        let turn_counter = Arc::clone(&chat_turn);
        let mcp_calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let mcp_log = Arc::clone(&mcp_calls);

        let server = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let turn_counter = Arc::clone(&turn_counter);
                let mcp_log = Arc::clone(&mcp_log);
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                        let turn_counter = Arc::clone(&turn_counter);
                        let mcp_log = Arc::clone(&mcp_log);
                        async move {
                            let path = req.uri().path().to_owned();
                            let auth = req
                                .headers()
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_owned();
                            let body_bytes = req.into_body().collect().await.unwrap().to_bytes();
                            let body: Value =
                                serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);

                            if path == "/hilo-mcp" {
                                assert_eq!(auth, "Bearer mcp-session-token");
                                let method = body["method"].as_str().unwrap_or("");
                                mcp_log.lock().unwrap().push(method.to_owned());
                                let reply = match method {
                                    "initialize" => json!({
                                        "jsonrpc": "2.0",
                                        "id": body["id"],
                                        "result": {"protocolVersion": "2024-11-05"}
                                    }),
                                    "notifications/initialized" => {
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::ACCEPTED)
                                                .body(Full::new(Bytes::new()))
                                                .unwrap(),
                                        );
                                    }
                                    "tools/list" => json!({
                                        "jsonrpc": "2.0",
                                        "id": body["id"],
                                        "result": {
                                            "tools": [{
                                                "name": "search_codebase",
                                                "description": "Search workspace",
                                                "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}}
                                            }]
                                        }
                                    }),
                                    "tools/call" => {
                                        assert_eq!(body["params"]["name"], "search_codebase");
                                        json!({
                                            "jsonrpc": "2.0",
                                            "id": body["id"],
                                            "result": {
                                                "content": [{"type": "text", "text": "src/lib.rs:1: fn hello()"}],
                                                "isError": false
                                            }
                                        })
                                    }
                                    _ => json!({"jsonrpc": "2.0", "id": body["id"], "result": {}}),
                                };
                                return Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from(reply.to_string())))
                                        .unwrap(),
                                );
                            }

                            assert_eq!(path, "/provider/local-ollama/chat/completions");
                            assert_eq!(auth, "Bearer gw-session-token");
                            assert_eq!(body["model"], "qwen3:8b");
                            let step = turn_counter.fetch_add(1, Ordering::SeqCst);
                            let sse = if step == 0 {
                                // First turn: request search_codebase (MCP), read_file (fs/read), and write_file (fs/write)
                                let chunk = json!({
                                    "choices": [{
                                        "delta": {
                                            "tool_calls": [
                                                {
                                                    "index": 0,
                                                    "id": "call_mcp_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": "search_codebase",
                                                        "arguments": "{\"query\":\"hello\"}"
                                                    }
                                                },
                                                {
                                                    "index": 1,
                                                    "id": "call_read_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": "read_file",
                                                        "arguments": "{\"path\":\"src/lib.rs\"}"
                                                    }
                                                },
                                                {
                                                    "index": 2,
                                                    "id": "call_write_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": "write_file",
                                                        "arguments": "{\"path\":\"src/lib.rs\",\"content\":\"fn hello() { 42 }\"}"
                                                    }
                                                }
                                            ]
                                        }
                                    }]
                                });
                                format!("data: {chunk}\n\ndata: [DONE]\n\n")
                            } else {
                                // Second turn: final streamed answer
                                let c1 = json!({"choices":[{"delta":{"content":"Updated "}}]});
                                let c2 = json!({"choices":[{"delta":{"content":"src/lib.rs."}}]});
                                format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n")
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .body(Full::new(Bytes::from(sse)))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(socket), svc)
                        .await;
                });
            }
        });

        let (mut host_to_adapter, adapter_in) = tokio::io::duplex(64 * 1024);
        let (adapter_out, host_from_adapter) = tokio::io::duplex(64 * 1024);
        let mut host_reader = BufReader::new(host_from_adapter);

        let config = AdapterConfig {
            gateway_base_url: None,
            gateway_token: None,
            default_model: "qwen2.5-coder:7b".into(),
            available_models: vec![
                ModelChoice {
                    id: "qwen2.5-coder:7b".into(),
                    name: "Qwen2.5-Coder 7B".into(),
                },
                ModelChoice {
                    id: "qwen3:8b".into(),
                    name: "Qwen3 8B".into(),
                },
            ],
        };
        let adapter_task = tokio::spawn(async move {
            run_adapter(BufReader::new(adapter_in), adapter_out, config).await
        });

        // 1. initialize
        write_json(
            &mut host_to_adapter,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}),
        )
        .await;
        let init_resp = read_json(&mut host_reader).await;
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["protocolVersion"], 1);
        assert_eq!(
            init_resp["result"]["agentCapabilities"]["mcpCapabilities"]["http"],
            true
        );

        // 2. authenticate with gateway metadata
        write_json(
            &mut host_to_adapter,
            &json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"authenticate",
                "params":{
                    "methodId":"hilo-gateway",
                    "_meta":{
                        "gateway":{
                            "baseUrl": format!("http://{addr}/provider/local-ollama"),
                            "headers": {"x-hilo-session": "gw-session-token"}
                        }
                    }
                }
            }),
        )
        .await;
        let auth_resp = read_json(&mut host_reader).await;
        assert_eq!(auth_resp["id"], 2);
        assert!(auth_resp.get("error").is_none());

        // 3. session/new with HTTP MCP relay
        write_json(
            &mut host_to_adapter,
            &json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"session/new",
                "params":{
                    "cwd":"/workspace",
                    "mcpServers":[{
                        "type":"http",
                        "name":"hilo",
                        "url": format!("http://{addr}/hilo-mcp"),
                        "headers":[{"name":"Authorization","value":"Bearer mcp-session-token"}]
                    }]
                }
            }),
        )
        .await;
        let new_resp = read_json(&mut host_reader).await;
        assert_eq!(new_resp["id"], 3);
        let session_id = new_resp["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(
            new_resp["result"]["configOptions"][0]["currentValue"],
            "qwen2.5-coder:7b"
        );

        // 4. Switch model via session/set_config_option
        write_json(
            &mut host_to_adapter,
            &json!({
                "jsonrpc":"2.0",
                "id":4,
                "method":"session/set_config_option",
                "params":{"sessionId":session_id,"configId":"model","value":"qwen3:8b"}
            }),
        )
        .await;
        let opt_resp = read_json(&mut host_reader).await;
        assert_eq!(
            opt_resp["result"]["configOptions"][0]["currentValue"],
            "qwen3:8b"
        );

        // 5. session/prompt -> expect MCP call, fs/read_text_file, fs/write_text_file, then streamed text
        write_json(
            &mut host_to_adapter,
            &json!({
                "jsonrpc":"2.0",
                "id":5,
                "method":"session/prompt",
                "params":{"sessionId":session_id,"prompt":[{"type":"text","text":"Update hello"}]}
            }),
        )
        .await;

        let mut saw_read = false;
        let mut saw_write = false;
        let mut assistant_text = String::new();
        loop {
            let msg = read_json(&mut host_reader).await;
            if msg.get("id") == Some(&json!(5)) {
                assert_eq!(msg["result"]["stopReason"], "end_turn");
                break;
            }
            match msg.get("method").and_then(Value::as_str) {
                Some("fs/read_text_file") => {
                    saw_read = true;
                    assert_eq!(msg["params"]["sessionId"], session_id);
                    write_json(
                        &mut host_to_adapter,
                        &json!({"jsonrpc":"2.0","id":msg["id"],"result":{"content":"fn hello() {}"}}),
                    )
                    .await;
                }
                Some("fs/write_text_file") => {
                    saw_write = true;
                    assert_eq!(msg["params"]["sessionId"], session_id);
                    assert_eq!(msg["params"]["content"], "fn hello() { 42 }");
                    write_json(
                        &mut host_to_adapter,
                        &json!({"jsonrpc":"2.0","id":msg["id"],"result":{}}),
                    )
                    .await;
                }
                Some("session/update") => {
                    assert_eq!(msg["params"]["sessionId"], session_id);
                    let update = &msg["params"]["update"];
                    if update["sessionUpdate"] == "agent_message_chunk" {
                        assistant_text.push_str(update["content"]["text"].as_str().unwrap_or(""));
                    }
                }
                other => panic!("unexpected adapter message: {other:?} ({msg})"),
            }
        }

        assert!(saw_read);
        assert!(saw_write);
        assert_eq!(assistant_text, "Updated src/lib.rs.");
        let mcp_methods = mcp_calls.lock().unwrap().clone();
        assert!(mcp_methods.contains(&"tools/list".to_owned()));
        assert!(mcp_methods.contains(&"tools/call".to_owned()));

        drop(host_to_adapter);
        adapter_task.await.unwrap().unwrap();
        server.abort();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn session_cancel_aborts_inflight_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let started_srv = Arc::clone(&started);

        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let svc = hyper::service::service_fn(move |_req: Request<Incoming>| {
                let started_srv = Arc::clone(&started_srv);
                async move {
                    let first = futures_util::stream::once(async move {
                        started_srv.notify_one();
                        Ok::<_, std::io::Error>(Frame::data(Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"content\":\"Start\"}}]}\n\n",
                        )))
                    });
                    let stall = futures_util::stream::once(async move {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        Ok::<_, std::io::Error>(Frame::data(Bytes::from_static(
                            b"data: [DONE]\n\n",
                        )))
                    });
                    use futures_util::StreamExt;
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(StreamBody::new(first.chain(stall)))
                            .unwrap(),
                    )
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), svc)
                .await;
        });

        let (mut host_to_adapter, adapter_in) = tokio::io::duplex(64 * 1024);
        let (adapter_out, host_from_adapter) = tokio::io::duplex(64 * 1024);
        let mut host_reader = BufReader::new(host_from_adapter);

        let config = AdapterConfig {
            gateway_base_url: Some(format!("http://{addr}/provider/local-ollama")),
            gateway_token: Some("tok".into()),
            default_model: "qwen2.5-coder:7b".into(),
            available_models: vec![ModelChoice {
                id: "qwen2.5-coder:7b".into(),
                name: "Qwen2.5-Coder 7B".into(),
            }],
        };
        let adapter_task = tokio::spawn(async move {
            run_adapter(BufReader::new(adapter_in), adapter_out, config).await
        });

        write_json(
            &mut host_to_adapter,
            &json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/ws","mcpServers":[]}}),
        )
        .await;
        let new_resp = read_json(&mut host_reader).await;
        let session_id = new_resp["result"]["sessionId"].as_str().unwrap().to_owned();

        write_json(
            &mut host_to_adapter,
            &json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"session/prompt",
                "params":{"sessionId":session_id,"prompt":[{"type":"text","text":"Long task"}]}
            }),
        )
        .await;

        tokio::time::timeout(Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        write_json(
            &mut host_to_adapter,
            &json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}),
        )
        .await;

        loop {
            let msg = read_json(&mut host_reader).await;
            if msg.get("id") == Some(&json!(2)) {
                assert_eq!(msg["result"]["stopReason"], "cancelled");
                break;
            }
        }

        drop(host_to_adapter);
        adapter_task.await.unwrap().unwrap();
        server.abort();
    }

    #[test]
    fn non_loopback_gateway_urls_are_rejected() {
        for bad in [
            "https://api.openai.com/v1",
            "http://localhost:11434/v1",
            "http://192.168.1.5:11434/v1",
            "https://127.0.0.1:11434/v1",
            "http://user:pass@127.0.0.1:11434/v1",
        ] {
            assert!(validate_loopback_http_url(bad).is_err(), "{bad}");
        }
        assert!(validate_loopback_http_url("http://127.0.0.1:11434/provider/local-ollama").is_ok());
        assert!(validate_loopback_http_url("http://[::1]:11434/provider/local-ollama").is_ok());
    }
}
