//! Inline AI completion through the model gateway (LOT-014): strict local mode by default, no
//! account, no key. The text around the cursor is read from the Host's rope, never from the
//! webview, and every keystroke the Host receives cancels the call in flight.
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use host_core::{utf16_to_char_idx, Utf16CodeUnitOffset};
use model_gateway::{
    llama_cpp::{self, LlamaCppBackend},
    memory::{self, Recommendation},
    ollama::{self, InstalledModel, OllamaBackend, OllamaError},
    window::{context_bounds, MAX_OUTPUT_TOKENS},
    CancellationToken, ChatMessage, ChatRequest, ChatRole, CompletionRequest, GatewayError,
    ModelEntry, ModelGateway, ModelRegistry, PrivacyPolicy, TokenBudget, OLLAMA_DEFAULT_ENDPOINT,
};
use serde::{Deserialize, Serialize};
use tauri::{ipc::Channel, Emitter, Manager};

use crate::state::DesktopAppState;

const MAX_LINES: usize = 8;
/// Tokens a session of the app may spend on completions; generous for a local model, it
/// bounds a runaway loop rather than normal typing.
const SESSION_TOKEN_BUDGET: u64 = 50_000_000;
const SETTINGS_FILE: &str = "inline-completion.json";
/// Broadcast after local AI settings or Ollama model installation/removal changes.
pub const LOCAL_AI_CHANGED_EVENT: &str = "local-ai-changed";
/// Built-in Local ACP agent ID backed by the sandboxed `hilo-local-acp` adapter + `local-ollama`.
pub const LOCAL_ACP_AGENT_ID: &str = "local-ollama-acp";
pub const LOCAL_ACP_INSTALLATION_ID: &str = "local-ollama-acp@builtin";

const LOCAL_ACP_BIN_NAME: &str = if cfg!(windows) {
    "hilo-local-acp.exe"
} else {
    "hilo-local-acp"
};

/// Resolves the sibling `hilo-local-acp` adapter binary next to the running Host executable.
/// Never accepts a path from the webview or PATH.
pub(crate) fn local_acp_binary_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(LOCAL_ACP_BIN_NAME);
    candidate.is_file().then_some(candidate)
}

/// Checks whether the native OS sandbox can enforce `NetworkPolicy::LocalProxyOnly` for Local ACP.
pub(crate) fn local_acp_sandbox_status() -> (bool, String, bool) {
    #[cfg(windows)]
    {
        let netguard_ready =
            sandbox_runner::AppContainerEngine::for_current_user().is_ok_and(|engine| {
                sandbox_runner::OsSandboxEngine::capabilities(&engine).supports_local_proxy
            });
        if netguard_ready {
            (
                true,
                "Windows AppContainer + hilo-netguard loopback proxy isolation is ready.".into(),
                false,
            )
        } else {
            (
                false,
                "Windows sandbox network service (hilo-netguard) is not running: required for Local ACP loopback proxy isolation."
                    .into(),
                true,
            )
        }
    }
    #[cfg(not(windows))]
    {
        match sandbox_runner::native_sandbox(Arc::new(sandbox_runner::TracingAuditSink)) {
            Ok(runner) => {
                if runner.capabilities().supports_local_proxy {
                    (
                        true,
                        "OS sandbox loopback proxy isolation is ready.".into(),
                        false,
                    )
                } else {
                    (
                        false,
                        "The current OS sandbox backend does not support LocalProxyOnly loopback isolation."
                            .into(),
                        false,
                    )
                }
            }
            Err(error) => (false, format!("Sandbox unavailable: {error}"), false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionSettings {
    pub enabled: bool,
    /// `None`: the largest local model that fits in memory.
    pub model_id: Option<String>,
    /// `None`: the largest local chat model that fits in memory.
    #[serde(default)]
    pub chat_model_id: Option<String>,
    /// `None`: the largest local tool-calling ACP model that fits in memory.
    #[serde(default)]
    pub acp_model_id: Option<String>,
}

impl Default for CompletionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model_id: None,
            chat_model_id: None,
            acp_model_id: None,
        }
    }
}

struct PullSlotGuard {
    active_pulls: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
    model_id: String,
}

impl Drop for PullSlotGuard {
    fn drop(&mut self) {
        if let Ok(mut pulls) = self.active_pulls.lock() {
            pulls.remove(&self.model_id);
        }
    }
}

pub(crate) struct CompletionState {
    gateway: Arc<ModelGateway>,
    chat_gateway: ModelGateway,
    acp_registry: ModelRegistry,
    budget: Arc<TokenBudget>,
    settings: Mutex<CompletionSettings>,
    settings_path: PathBuf,
    /// The call in flight and its request number (at most one: a new one cancels the last).
    inflight: Mutex<Option<(u64, CancellationToken)>>,
    next_request: AtomicU64,
    native_chats: Mutex<BTreeMap<String, CancellationToken>>,
    active_pulls: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
}

fn local_gateway(registry: ModelRegistry, timeout: Duration) -> ModelGateway {
    use host_core::ModelProviderKind;
    ModelGateway::new(registry)
        .with_backend(
            ModelProviderKind::LocalOllama,
            Arc::new(OllamaBackend::new(timeout)),
        )
        .with_backend(
            ModelProviderKind::LocalLlamaCpp,
            Arc::new(LlamaCppBackend::new(timeout)),
        )
}

impl CompletionState {
    pub(crate) fn new(app_data_dir: &std::path::Path) -> Self {
        let settings_path = app_data_dir.join(SETTINGS_FILE);
        let settings = std::fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            gateway: Arc::new(local_gateway(
                llama_cpp::completion_registry(),
                Duration::from_secs(20),
            )),
            chat_gateway: local_gateway(llama_cpp::chat_registry(), Duration::from_secs(90)),
            acp_registry: ModelRegistry::local_acp(),
            budget: Arc::new(TokenBudget::new(SESSION_TOKEN_BUDGET)),
            settings: Mutex::new(settings),
            settings_path,
            inflight: Mutex::new(None),
            next_request: AtomicU64::new(0),
            native_chats: Mutex::new(BTreeMap::new()),
            active_pulls: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Called for every transaction the editor sends: the text the call was about is gone.
    pub(crate) fn cancel_inflight(&self) {
        if let Some((_, token)) = self.inflight.lock().ok().and_then(|mut slot| slot.take()) {
            token.cancel();
        }
    }

    fn settings(&self) -> CompletionSettings {
        self.settings
            .lock()
            .map(|settings| settings.clone())
            .unwrap_or_default()
    }

    /// The configured completion model, or the largest local one that fits in `available` memory.
    fn model_id_for_memory(&self, settings: &CompletionSettings, available: u64) -> Option<String> {
        settings.model_id.clone().or_else(|| {
            match memory::recommend(self.gateway.registry(), available) {
                Recommendation::Local { model_id } => Some(model_id),
                Recommendation::NotEnoughMemory { .. } => None,
            }
        })
    }

    /// The configured completion model, or the largest local one this machine can load now.
    fn model_id(&self, settings: &CompletionSettings) -> Option<String> {
        self.model_id_for_memory(settings, memory::available_memory())
    }

    /// The configured chat model, or the largest local chat model that fits in `available` memory.
    fn chat_model_id_for_memory(
        &self,
        settings: &CompletionSettings,
        available: u64,
    ) -> Option<String> {
        settings.chat_model_id.clone().or_else(|| {
            match memory::recommend(self.chat_gateway.registry(), available) {
                Recommendation::Local { model_id } => Some(model_id),
                Recommendation::NotEnoughMemory { .. } => None,
            }
        })
    }

    /// The configured local chat model, or the largest local one this machine can load now.
    fn chat_model_id(&self, settings: &CompletionSettings) -> Option<String> {
        self.chat_model_id_for_memory(settings, memory::available_memory())
    }

    /// The configured local ACP model, or the largest tool-calling model that fits in `available`
    /// memory (falling back to the first registered ACP model so Settings can still offer install).
    fn acp_model_id_for_memory(
        &self,
        settings: &CompletionSettings,
        available: u64,
    ) -> Option<String> {
        settings.acp_model_id.clone().or_else(|| {
            match memory::recommend(&self.acp_registry, available) {
                Recommendation::Local { model_id } => Some(model_id),
                Recommendation::NotEnoughMemory { .. } => None,
            }
        })
    }

    /// Returns `(default_ollama_tag, models_json)` for launching `hilo-local-acp`.
    pub(crate) fn acp_launch_models(&self) -> (String, String) {
        let settings = self.settings();
        let active_id = self
            .acp_model_id_for_memory(&settings, memory::available_memory())
            .or_else(|| self.acp_registry.entries().first().map(|e| e.id.clone()));
        let default_tag = active_id
            .as_deref()
            .and_then(|id| self.acp_registry.get(id))
            .map(|entry| entry.model_name.clone())
            .unwrap_or_else(|| "qwen2.5-coder:7b".into());
        let choices: Vec<serde_json::Value> = self
            .acp_registry
            .entries()
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "id": entry.model_name,
                    "name": entry.display_name,
                })
            })
            .collect();
        let models_json = serde_json::to_string(&choices).unwrap_or_else(|_| "[]".into());
        (default_tag, models_json)
    }

    /// Looks up a whitelisted local model across completion, chat, and local ACP registries.
    fn find_registered_model(&self, model_id: &str) -> Option<&ModelEntry> {
        self.gateway
            .registry()
            .get(model_id)
            .or_else(|| self.chat_gateway.registry().get(model_id))
            .or_else(|| self.acp_registry.get(model_id))
            .filter(|entry| entry.kind == host_core::ModelProviderKind::LocalOllama)
    }

    fn validate_and_save_settings(&self, settings: CompletionSettings) -> Result<(), String> {
        if let Some(id) = &settings.model_id {
            if self.gateway.registry().get(id).is_none() {
                return Err(format!("Unknown model {id}"));
            }
        }
        if let Some(id) = &settings.chat_model_id {
            if self.chat_gateway.registry().get(id).is_none() {
                return Err(format!("Unknown chat model {id}"));
            }
        }
        if let Some(id) = &settings.acp_model_id {
            if self.acp_registry.get(id).is_none() {
                return Err(format!("Unknown local ACP model {id}"));
            }
        }
        if !settings.enabled {
            self.cancel_inflight();
        }
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
        std::fs::write(&self.settings_path, bytes).map_err(|error| error.to_string())?;
        *self
            .settings
            .lock()
            .map_err(|_| "settings lock poisoned".to_string())? = settings;
        Ok(())
    }

    fn start_pull_slot(
        &self,
        model_id: &str,
    ) -> Result<(ModelEntry, CancellationToken, PullSlotGuard), String> {
        let entry = self
            .find_registered_model(model_id)
            .cloned()
            .ok_or_else(|| format!("Unknown model {model_id}"))?;
        let cancel = CancellationToken::new();
        {
            let mut pulls = self
                .active_pulls
                .lock()
                .map_err(|_| "active pulls lock poisoned".to_string())?;
            if pulls.contains_key(model_id) {
                return Err(format!("Model {model_id} is already being downloaded"));
            }
            pulls.insert(model_id.to_owned(), cancel.clone());
        }
        Ok((
            entry,
            cancel,
            PullSlotGuard {
                active_pulls: Arc::clone(&self.active_pulls),
                model_id: model_id.to_owned(),
            },
        ))
    }

    fn cancel_pull(&self, model_id: &str) -> Result<bool, String> {
        let pulls = self
            .active_pulls
            .lock()
            .map_err(|_| "active pulls lock poisoned".to_string())?;
        if let Some(token) = pulls.get(model_id) {
            token.cancel();
            return Ok(true);
        }
        Ok(false)
    }

    fn prepare_delete(&self, model_id: &str) -> Result<ModelEntry, String> {
        let entry = self
            .find_registered_model(model_id)
            .cloned()
            .ok_or_else(|| format!("Unknown model {model_id}"))?;
        let pulls = self
            .active_pulls
            .lock()
            .map_err(|_| "active pulls lock poisoned".to_string())?;
        if pulls.contains_key(model_id) {
            return Err(format!("Cannot remove {model_id} while it is downloading"));
        }
        Ok(entry)
    }

    fn active_pull_ids(&self) -> Vec<String> {
        self.active_pulls
            .lock()
            .map(|pulls| pulls.keys().cloned().collect())
            .unwrap_or_default()
    }
}

#[tauri::command]
pub async fn native_chat_command(
    app: tauri::AppHandle,
    request_id: String,
    messages: Vec<ChatMessage>,
) -> Result<String, String> {
    if request_id.is_empty()
        || request_id.len() > 64
        || messages.len() > 64
        || messages
            .iter()
            .map(|message| message.content.len())
            .sum::<usize>()
            > 256 * 1024
        || !messages.last().is_some_and(|message| {
            message.role == ChatRole::User && !message.content.trim().is_empty()
        })
    {
        return Err("Invalid native chat request".into());
    }
    let state = app.state::<DesktopAppState>();
    let model = &state.completion;
    let settings = model.settings();
    let Some(model_id) = model.chat_model_id(&settings) else {
        return Err("Not enough memory for the local chat model".into());
    };
    let max_output_tokens = model
        .chat_gateway
        .registry()
        .get(&model_id)
        .map_or(2_048, |entry| entry.capabilities.max_output_tokens);
    let cancel = CancellationToken::new();
    {
        let mut calls = model
            .native_chats
            .lock()
            .map_err(|_| "native chat lock poisoned")?;
        if calls.len() >= 16 || calls.contains_key(&request_id) {
            return Err("Native chat request already running or queue is full".into());
        }
        calls.insert(request_id.clone(), cancel.clone());
    }
    let request = ChatRequest {
        messages,
        max_output_tokens,
    };
    let reply = model
        .chat_gateway
        .chat(
            &model_id,
            &PrivacyPolicy::strict_local(),
            &model.budget,
            &request,
            &cancel,
        )
        .await;
    model
        .native_chats
        .lock()
        .map_err(|_| "native chat lock poisoned")?
        .remove(&request_id);
    reply
        .map(|completion| completion.text)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn cancel_native_chat_command(
    state: tauri::State<'_, DesktopAppState>,
    request_id: String,
) -> Result<(), String> {
    if let Some(token) = state
        .completion
        .native_chats
        .lock()
        .map_err(|_| "native chat lock poisoned")?
        .get(&request_id)
    {
        token.cancel();
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct InlineCompletionRequest {
    pub document_id: String,
    pub session_generation: u32,
    pub revision: u32,
    pub position_utf16: Utf16CodeUnitOffset,
}

#[derive(Debug, Serialize)]
pub struct InlineCompletionResponse {
    pub document_id: String,
    pub session_generation: u32,
    pub base_revision: u32,
    pub position_utf16: Utf16CodeUnitOffset,
    pub text: String,
    pub model_id: String,
    pub latency_ms: u32,
}

/// The editor may ask right after its last keystroke, whose transaction is still on its way.
const CATCH_UP_ATTEMPTS: u32 = 10;
const CATCH_UP_DELAY: Duration = Duration::from_millis(10);

enum Context {
    Ready(String, String),
    Behind,
    Gone,
}

/// The text around the cursor at exactly `revision`: `Behind` while the Host has not reached
/// it yet, `Gone` once it has moved past it.
fn context(state: &DesktopAppState, request: &InlineCompletionRequest) -> Result<Context, String> {
    let bridge = state
        .bridge
        .lock()
        .map_err(|_| "desktop document bridge lock poisoned".to_string())?;
    let session = bridge
        .document_service()
        .session(&request.document_id, request.session_generation)
        .map_err(|error| error.to_string())?;
    let revision = session.interactive_revision();
    if revision < request.revision {
        return Ok(Context::Behind);
    }
    if revision > request.revision {
        return Ok(Context::Gone);
    }
    let rope = session.rope();
    let cursor =
        utf16_to_char_idx(rope, request.position_utf16).map_err(|error| error.to_string())?;
    // Anchored window: the start does not move while typing, so Ollama reuses the prompt.
    let (start, end) = context_bounds(cursor, rope.len_chars());
    Ok(Context::Ready(
        rope.slice(start..cursor).to_string(),
        rope.slice(cursor..end).to_string(),
    ))
}

/// Keeps what reads as one suggestion: at most a few lines, no trailing blank space.
fn tidy(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').take(MAX_LINES).collect();
    lines.concat().trim_end().to_owned()
}

#[tauri::command]
pub async fn inline_completion_command(
    app: tauri::AppHandle,
    request: InlineCompletionRequest,
) -> Result<Option<InlineCompletionResponse>, String> {
    let state = app.state::<DesktopAppState>();
    let completion = &state.completion;
    let settings = completion.settings();
    if !settings.enabled {
        return Ok(None);
    }
    let Some(model_id) = completion.model_id(&settings) else {
        return Ok(None);
    };
    let mut attempt = 0;
    let (prefix, suffix) = loop {
        match context(&state, &request)? {
            Context::Ready(prefix, suffix) => break (prefix, suffix),
            Context::Behind if attempt + 1 < CATCH_UP_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(CATCH_UP_DELAY).await;
            }
            Context::Behind | Context::Gone => return Ok(None),
        }
    };
    let token = CancellationToken::new();
    let number = completion.next_request.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut slot) = completion.inflight.lock() {
        if let Some((_, previous)) = slot.replace((number, token.clone())) {
            previous.cancel();
        }
    }
    let asked = CompletionRequest {
        prefix,
        suffix,
        max_output_tokens: MAX_OUTPUT_TOKENS,
        stop: vec!["\n\n\n".into()],
    };
    // Only local runtimes are registered for completion, and the policy says so too: code
    // typed in the editor never leaves the machine through this path.
    let result = completion
        .gateway
        .complete(
            &model_id,
            &PrivacyPolicy::strict_local(),
            &completion.budget,
            &asked,
            &token,
        )
        .await;
    if let Ok(mut slot) = completion.inflight.lock() {
        // Clear only our own entry: a newer request may already have replaced it.
        if slot.as_ref().is_some_and(|(current, _)| *current == number) {
            slot.take();
        }
    }
    match result {
        Ok(done) => {
            let text = tidy(&done.text);
            Ok((!text.is_empty()).then_some(InlineCompletionResponse {
                document_id: request.document_id,
                session_generation: request.session_generation,
                base_revision: request.revision,
                position_utf16: request.position_utf16,
                text,
                model_id: done.model_id,
                latency_ms: done.usage.latency_ms,
            }))
        }
        Err(GatewayError::Cancelled) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    id: String,
    name: String,
    model_name: String,
    installed: bool,
    fits_in_memory: bool,
    size_bytes: Option<u64>,
    min_free_memory_bytes: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalChatStatus {
    selected_model: Option<String>,
    active_model: Option<String>,
    models: Vec<ModelOption>,
    install_hint: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAcpStatus {
    agent_id: String,
    selected_model: Option<String>,
    active_model: Option<String>,
    models: Vec<ModelOption>,
    install_hint: Option<String>,
    adapter_available: bool,
    sandbox_ready: bool,
    sandbox_detail: String,
    netguard_can_start: bool,
    ready: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineCompletionStatus {
    settings: CompletionSettings,
    /// The model completions use now, if any.
    active_model: Option<String>,
    ollama_running: bool,
    ollama_version: Option<String>,
    endpoint: String,
    models: Vec<ModelOption>,
    available_memory_bytes: u64,
    /// The command that installs the active model, when it is missing.
    install_hint: Option<String>,
    /// Independent status for Local Chat.
    chat: LocalChatStatus,
    /// Aggregated status for the sandboxed Local ACP agent over Ollama.
    local_acp: LocalAcpStatus,
    /// Model IDs currently being pulled.
    active_pulls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum OllamaPullEvent {
    #[serde(rename_all = "camelCase")]
    Progress {
        model_id: String,
        status: String,
        digest: Option<String>,
        completed: Option<u64>,
        total: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    Finished { model_id: String },
    #[serde(rename_all = "camelCase")]
    Cancelled { model_id: String },
    #[serde(rename_all = "camelCase")]
    Error { model_id: String, message: String },
}

fn find_installed<'a>(
    installed: Option<&'a [InstalledModel]>,
    expected_tag: &str,
) -> Option<&'a InstalledModel> {
    installed?
        .iter()
        .find(|model| ollama::matches_model_tag(&model.name, expected_tag))
}

fn build_model_options(
    registry: &ModelRegistry,
    installed: Option<&[InstalledModel]>,
    available: u64,
) -> Vec<ModelOption> {
    registry
        .entries()
        .iter()
        .map(|entry| {
            let matched = if entry.kind == host_core::ModelProviderKind::LocalOllama {
                find_installed(installed, &entry.model_name)
            } else {
                None
            };
            ModelOption {
                id: entry.id.clone(),
                name: entry.display_name.clone(),
                model_name: entry.model_name.clone(),
                installed: matched.is_some(),
                fits_in_memory: entry.min_free_memory_bytes <= available,
                size_bytes: matched.and_then(|model| model.size_bytes),
                min_free_memory_bytes: entry.min_free_memory_bytes,
            }
        })
        .collect()
}

fn build_install_hint(
    registry: &ModelRegistry,
    active_id: Option<&str>,
    installed: Option<&[InstalledModel]>,
) -> Option<String> {
    active_id
        .and_then(|id| registry.get(id))
        .filter(|entry| entry.kind == host_core::ModelProviderKind::LocalOllama)
        .filter(|entry| find_installed(installed, &entry.model_name).is_none())
        .map(|entry| format!("ollama pull {}", entry.model_name))
}

#[tauri::command]
pub async fn inline_completion_status_command(
    app: tauri::AppHandle,
) -> Result<InlineCompletionStatus, String> {
    let state = app.state::<DesktopAppState>();
    let completion = &state.completion;
    let settings = completion.settings();
    let available = tauri::async_runtime::spawn_blocking(memory::available_memory)
        .await
        .map_err(|error| error.to_string())?;
    let daemon = ollama::daemon_status(OLLAMA_DEFAULT_ENDPOINT).await;
    let installed_slice = daemon.as_ref().map(|status| status.models.as_slice());

    let completion_registry = completion.gateway.registry();
    let active = completion.model_id_for_memory(&settings, available);
    let completion_models = build_model_options(completion_registry, installed_slice, available);
    let install_hint = build_install_hint(completion_registry, active.as_deref(), installed_slice);

    let chat_registry = completion.chat_gateway.registry();
    let active_chat = completion.chat_model_id_for_memory(&settings, available);
    let chat_models = build_model_options(chat_registry, installed_slice, available);
    let chat_install_hint =
        build_install_hint(chat_registry, active_chat.as_deref(), installed_slice);

    let acp_registry = &completion.acp_registry;
    let active_acp = completion.acp_model_id_for_memory(&settings, available);
    let acp_models = build_model_options(acp_registry, installed_slice, available);
    let acp_install_hint = build_install_hint(acp_registry, active_acp.as_deref(), installed_slice);
    let active_acp_installed = active_acp
        .as_deref()
        .is_some_and(|id| acp_models.iter().any(|m| m.id == id && m.installed));
    let (adapter_available, (sandbox_ready, sandbox_detail, netguard_can_start)) =
        tauri::async_runtime::spawn_blocking(|| {
            (
                local_acp_binary_path().is_some(),
                local_acp_sandbox_status(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
    let ollama_running = daemon.is_some();

    Ok(InlineCompletionStatus {
        ollama_running,
        ollama_version: daemon.and_then(|status| status.version),
        endpoint: OLLAMA_DEFAULT_ENDPOINT.to_owned(),
        models: completion_models,
        active_model: active,
        available_memory_bytes: available,
        install_hint,
        chat: LocalChatStatus {
            selected_model: settings.chat_model_id.clone(),
            active_model: active_chat,
            models: chat_models,
            install_hint: chat_install_hint,
        },
        local_acp: LocalAcpStatus {
            agent_id: LOCAL_ACP_AGENT_ID.to_owned(),
            selected_model: settings.acp_model_id.clone(),
            active_model: active_acp,
            models: acp_models,
            install_hint: acp_install_hint,
            adapter_available,
            sandbox_ready,
            sandbox_detail,
            netguard_can_start,
            ready: ollama_running && active_acp_installed && adapter_available && sandbox_ready,
        },
        active_pulls: completion.active_pull_ids(),
        settings,
    })
}

#[tauri::command]
pub async fn set_inline_completion_settings_command(
    app: tauri::AppHandle,
    settings: CompletionSettings,
) -> Result<(), String> {
    let state = app.state::<DesktopAppState>();
    state.completion.validate_and_save_settings(settings)?;
    let _ = app.emit(LOCAL_AI_CHANGED_EVENT, ());
    Ok(())
}

#[tauri::command]
pub async fn ollama_pull_model_command(
    app: tauri::AppHandle,
    model_id: String,
    on_event: Channel<OllamaPullEvent>,
) -> Result<(), String> {
    let state = app.state::<DesktopAppState>();
    let (entry, cancel, guard) = state.completion.start_pull_slot(&model_id)?;
    let _ = app.emit(LOCAL_AI_CHANGED_EVENT, ());
    let id_for_progress = model_id.clone();
    let result = ollama::pull_model(&entry, &cancel, |progress| {
        let _ = on_event.send(OllamaPullEvent::Progress {
            model_id: id_for_progress.clone(),
            status: progress.status,
            digest: progress.digest,
            completed: progress.completed,
            total: progress.total,
        });
    })
    .await;
    drop(guard);
    match result {
        Ok(()) => {
            let _ = on_event.send(OllamaPullEvent::Finished { model_id });
            let _ = app.emit(LOCAL_AI_CHANGED_EVENT, ());
            Ok(())
        }
        Err(OllamaError::Cancelled) => {
            let _ = on_event.send(OllamaPullEvent::Cancelled { model_id });
            let _ = app.emit(LOCAL_AI_CHANGED_EVENT, ());
            Ok(())
        }
        Err(error) => {
            let message = error.to_string();
            let _ = on_event.send(OllamaPullEvent::Error {
                model_id,
                message: message.clone(),
            });
            let _ = app.emit(LOCAL_AI_CHANGED_EVENT, ());
            Err(message)
        }
    }
}

#[tauri::command]
pub fn ollama_cancel_pull_command(
    state: tauri::State<'_, DesktopAppState>,
    model_id: String,
) -> Result<(), String> {
    state.completion.cancel_pull(&model_id)?;
    Ok(())
}

#[tauri::command]
pub async fn ollama_delete_model_command(
    app: tauri::AppHandle,
    model_id: String,
) -> Result<(), String> {
    let state = app.state::<DesktopAppState>();
    let entry = state.completion.prepare_delete(&model_id)?;
    ollama::delete_model(&entry)
        .await
        .map_err(|error| error.to_string())?;
    let _ = app.emit(LOCAL_AI_CHANGED_EVENT, ());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn a_suggestion_is_a_few_lines_without_trailing_space() {
        assert_eq!(tidy("a + b\n\n  "), "a + b");
        assert_eq!(tidy(&"x\n".repeat(20)).lines().count(), MAX_LINES);
        assert_eq!(tidy("   \n"), "");
    }

    #[test]
    fn a_keystroke_cancels_the_call_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let state = CompletionState::new(dir.path());
        let token = CancellationToken::new();
        *state.inflight.lock().unwrap() = Some((0, token.clone()));
        state.cancel_inflight();
        assert!(token.is_cancelled());
        assert!(state.inflight.lock().unwrap().is_none());
    }

    #[test]
    fn settings_default_to_strict_local_completion_with_an_automatic_model() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            CompletionState::new(dir.path()).settings(),
            CompletionSettings {
                enabled: true,
                model_id: None,
                chat_model_id: None,
                acp_model_id: None,
            }
        );
    }

    #[test]
    fn legacy_settings_without_chat_model_id_deserialize_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            r#"{"enabled":false,"modelId":"ollama/qwen2.5-coder:1.5b-base"}"#,
        )
        .unwrap();
        let state = CompletionState::new(dir.path());
        assert_eq!(
            state.settings(),
            CompletionSettings {
                enabled: false,
                model_id: Some("ollama/qwen2.5-coder:1.5b-base".into()),
                chat_model_id: None,
                acp_model_id: None,
            }
        );
    }

    #[test]
    fn chat_model_resolution_uses_explicit_choice_or_memory_recommendation() {
        let dir = tempfile::tempdir().unwrap();
        let state = CompletionState::new(dir.path());
        let auto = CompletionSettings::default();
        assert_eq!(
            state.chat_model_id_for_memory(&auto, 16 * GIB).as_deref(),
            Some("ollama/qwen2.5-coder:7b")
        );
        assert_eq!(
            state.chat_model_id_for_memory(&auto, 3 * GIB).as_deref(),
            Some("ollama/qwen2.5-coder:1.5b")
        );
        assert_eq!(state.chat_model_id_for_memory(&auto, GIB), None);

        let manual = CompletionSettings {
            enabled: true,
            model_id: None,
            chat_model_id: Some("ollama/qwen2.5-coder:1.5b".into()),
            acp_model_id: None,
        };
        assert_eq!(
            state.chat_model_id_for_memory(&manual, 16 * GIB).as_deref(),
            Some("ollama/qwen2.5-coder:1.5b")
        );
    }

    #[test]
    fn acp_model_resolution_and_validation_enforce_local_acp_registry() {
        let dir = tempfile::tempdir().unwrap();
        let state = CompletionState::new(dir.path());
        let auto = CompletionSettings::default();
        assert!(state.acp_model_id_for_memory(&auto, 16 * GIB).is_some());
        assert_eq!(state.acp_model_id_for_memory(&auto, 2 * GIB), None);

        assert!(state
            .validate_and_save_settings(CompletionSettings {
                enabled: true,
                model_id: None,
                chat_model_id: None,
                acp_model_id: Some("ollama/qwen2.5-coder:1.5b-base".into()),
            })
            .is_err());
        assert!(state
            .validate_and_save_settings(CompletionSettings {
                enabled: true,
                model_id: None,
                chat_model_id: None,
                acp_model_id: Some("ollama/qwen3:8b".into()),
            })
            .is_ok());

        let (default_tag, models_json) = state.acp_launch_models();
        assert_eq!(default_tag, "qwen3:8b");
        assert!(models_json.contains("qwen2.5-coder:7b"));
        assert!(models_json.contains("qwen3:8b"));

        // Local ACP models are pullable/removable through the whitelisted commands.
        let (_entry, _token, guard) = state.start_pull_slot("ollama/qwen3:8b").unwrap();
        drop(guard);
        assert!(state.prepare_delete("ollama/qwen3:8b").is_ok());
    }

    #[test]
    fn llama_server_is_selectable_but_never_managed_by_ollama() {
        let dir = tempfile::tempdir().unwrap();
        let state = CompletionState::new(dir.path());
        let id = llama_cpp::SERVER_ID;
        state
            .validate_and_save_settings(CompletionSettings {
                enabled: true,
                model_id: Some(id.into()),
                chat_model_id: Some(id.into()),
                acp_model_id: None,
            })
            .unwrap();
        assert_eq!(
            state.model_id_for_memory(&state.settings(), 0).as_deref(),
            Some(id)
        );
        assert!(state.start_pull_slot(id).is_err());
        assert!(state.prepare_delete(id).is_err());
        assert!(build_install_hint(state.gateway.registry(), Some(id), None).is_none());
    }

    #[test]
    fn unknown_model_ids_are_rejected_for_settings_pull_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let state = CompletionState::new(dir.path());

        assert!(state
            .validate_and_save_settings(CompletionSettings {
                enabled: true,
                model_id: Some("ollama/evil:latest".into()),
                chat_model_id: None,
                acp_model_id: None,
            })
            .is_err());
        assert!(state
            .validate_and_save_settings(CompletionSettings {
                enabled: true,
                model_id: None,
                chat_model_id: Some("ollama/qwen2.5-coder:1.5b-base".into()),
                acp_model_id: None,
            })
            .is_err());
        assert!(state
            .validate_and_save_settings(CompletionSettings {
                enabled: true,
                model_id: Some("ollama/qwen2.5-coder:1.5b-base".into()),
                chat_model_id: Some("ollama/qwen2.5-coder:1.5b".into()),
                acp_model_id: Some("ollama/qwen2.5-coder:7b".into()),
            })
            .is_ok());

        assert!(state.start_pull_slot("ollama/unknown:1b").is_err());
        assert!(state.prepare_delete("ollama/unknown:1b").is_err());
    }

    #[test]
    fn pull_slots_reject_duplicates_block_delete_and_release_via_raii_guard() {
        let dir = tempfile::tempdir().unwrap();
        let state = CompletionState::new(dir.path());
        let id = "ollama/qwen2.5-coder:1.5b";

        {
            let (_entry, token, _guard) = state.start_pull_slot(id).unwrap();
            assert_eq!(state.active_pull_ids(), vec![id.to_owned()]);
            assert!(state.start_pull_slot(id).is_err());
            assert!(state.prepare_delete(id).is_err());
            assert!(state.cancel_pull(id).unwrap());
            assert!(token.is_cancelled());
        }

        // Guard dropped: slot is released and delete/re-pull are allowed again.
        assert!(state.active_pull_ids().is_empty());
        assert!(state.prepare_delete(id).is_ok());
        assert!(!state.cancel_pull(id).unwrap());
        let (_entry, _token, guard) = state.start_pull_slot(id).unwrap();
        drop(guard);
        assert!(state.active_pull_ids().is_empty());
    }

    #[test]
    fn status_helpers_distinguish_base_completion_and_chat_tags() {
        let installed = vec![InstalledModel {
            name: "qwen2.5-coder:1.5b-base".into(),
            size_bytes: Some(986_000_000),
        }];
        let completion_opts =
            build_model_options(&ModelRegistry::builtin(), Some(&installed), 4 * GIB);
        assert!(completion_opts
            .iter()
            .any(|m| m.id == "ollama/qwen2.5-coder:1.5b-base"
                && m.installed
                && m.size_bytes == Some(986_000_000)));
        assert_eq!(
            build_install_hint(
                &ModelRegistry::builtin(),
                Some("ollama/qwen2.5-coder:1.5b-base"),
                Some(&installed),
            ),
            None
        );

        let chat_opts =
            build_model_options(&ModelRegistry::local_chat(), Some(&installed), 4 * GIB);
        assert!(chat_opts
            .iter()
            .all(|m| !m.installed && m.size_bytes.is_none()));
        assert_eq!(
            build_install_hint(
                &ModelRegistry::local_chat(),
                Some("ollama/qwen2.5-coder:1.5b"),
                Some(&installed),
            )
            .as_deref(),
            Some("ollama pull qwen2.5-coder:1.5b")
        );
    }
}
