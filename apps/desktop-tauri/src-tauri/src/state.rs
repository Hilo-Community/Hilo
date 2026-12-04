use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use host_core::{
    DiagnosticsSink, LanguageServices, LatestDiagnostics, WorkspaceTrustGate,
    WORKSPACE_TRUST_STORE_FILENAME,
};

use crate::bridge::DesktopBinaryEditorBridge;
use crate::workspace_scope::WorkspaceScope;

/// An ACP session and the trust gate of the workspace it was started in. Panel commands are
/// authorized against this gate, not the active workspace's, so a session keeps working for its
/// own project while another one is shown.
pub(crate) struct AgentEntry {
    pub(crate) gate: WorkspaceTrustGate,
    pub(crate) session: Arc<Mutex<judge_orchestrator::acp::AcpSessionSupervisor>>,
    /// The chat's persistent worktree slot, when the session belongs to a saved chat.
    pub(crate) slot: Option<String>,
}

/// A terminal and the root of the workspace it was opened in.
pub(crate) struct TerminalEntry {
    pub(crate) root: PathBuf,
    pub(crate) session: Arc<host_core::TerminalSession>,
}

/// State shared by every Tauri command.
pub(crate) struct DesktopAppState {
    pub(crate) bridge: Arc<Mutex<DesktopBinaryEditorBridge>>,
    pub(crate) agents: Mutex<HashMap<u32, AgentEntry>>,
    pub(crate) next_agent_id: AtomicU32,
    /// The sign-in page each agent's login printed, kept only when it is on a host reviewed for
    /// that agent. The webview never supplies the address that gets opened.
    pub(crate) login_urls: Mutex<HashMap<u32, String>>,
    /// The ACP agent registry of the Settings screen, opened on first use.
    pub(crate) agent_registry: Mutex<Option<Arc<agent_registry::AgentRegistry>>>,
    /// Shared durable task repository (`LOT-013` / `LOT 14-D`), opened on first use.
    pub(crate) agent_tasks: Mutex<Option<Arc<judge_orchestrator::TaskStateRepository>>>,
    /// Verified OS sandbox runner, self-tested once on first use.
    pub(crate) sandbox_runner: Mutex<Option<Arc<dyn sandbox_runner::SandboxRunner>>>,
    /// Serializes account resets against session startup/home provisioning.
    pub(crate) agent_account_lock: Mutex<()>,
    /// The shown workspace: root, trust gate, language servers, debug session and index, read
    /// together. Replaced as a whole when another folder is opened (see `load_workspace`).
    workspace: Mutex<Arc<WorkspaceScope>>,
    /// Serializes workspace switches; held for the whole switch, while `workspace` is held only
    /// to read or swap the scope.
    pub(crate) workspace_switch: Mutex<()>,
    /// Gates of workspaces that are not shown but still own an agent or a terminal, by canonical
    /// root. They stay open so those sessions keep working; switching back to the root reuses
    /// its gate (one gate, one trust state, per root), and a gate with no session left is closed.
    pub(crate) retained_gates: Mutex<HashMap<PathBuf, WorkspaceTrustGate>>,
    /// Where revision-tagged diagnostics go: recorded in `latest_diagnostics`, then sent to
    /// the UI (a Tauri event).
    pub(crate) diagnostics_sink: DiagnosticsSink,
    /// Each open document's diagnostics for its newest content, per tool: what the context
    /// MCP server publishes (`LocalMcpServer::publish_document_diagnostics`).
    pub(crate) latest_diagnostics: Arc<LatestDiagnostics>,
    /// Open terminals by id. Dropping one kills its shell and jobs.
    pub(crate) terminals: Mutex<HashMap<u32, TerminalEntry>>,
    pub(crate) next_terminal_id: AtomicU32,
    /// The loopback listener Claude Code's own status hooks call into, shared by every terminal
    /// session. Started lazily on first terminal open, not at app startup.
    pub(crate) agent_hook_server: Mutex<Option<Arc<host_core::AgentHookServer>>>,
    pub(crate) app_data_dir: PathBuf,
    /// Serializes index rebuilds: they all write the same SQLite file.
    pub(crate) index_build: Mutex<()>,
    /// Files with unsaved changes, as last reported by the UI (which also holds the edits of the
    /// projects that are not open in the editor). Closing the window asks first while it is > 0.
    pub(crate) unsaved_buffers: AtomicUsize,
    /// Set once the user has answered the close prompt, so the exit that follows goes through.
    pub(crate) exit_confirmed: AtomicBool,
    /// The main window can flush its session data before a normal exit.
    pub(crate) close_handler_ready: AtomicBool,
    /// Inline AI completion through the model gateway (strict local mode).
    pub(crate) completion: crate::commands::completion::CompletionState,
    /// The Judge: proposals being verified, reviews, planned accepts, stale ranges (`LOT-015`).
    pub(crate) judge: crate::commands::judge::JudgeState,
    /// `StaticPublishService` client (`LOT-017`): talks only to the Cloud Service's own
    /// `/v1/publish`/`/v1/rollback` endpoints, never to R2/Cloudflare/KMS directly. `None` until
    /// `HILO_CLOUD_SERVICE_URL` is configured — publishing then stays unavailable rather than
    /// falling back to anything local.
    pub(crate) publish_client: Mutex<Option<Arc<host_core::publish::PublishClient>>>,
}

impl DesktopAppState {
    pub(crate) fn new(
        bridge: DesktopBinaryEditorBridge,
        app_data_dir: PathBuf,
        diagnostics_sink: DiagnosticsSink,
    ) -> Self {
        let latest_diagnostics = Arc::new(LatestDiagnostics::new());
        let completion = crate::commands::completion::CompletionState::new(&app_data_dir);
        let judge = crate::commands::judge::JudgeState::new(
            &app_data_dir,
            &app_data_dir.join(WORKSPACE_TRUST_STORE_FILENAME),
        );
        Self {
            bridge: Arc::new(Mutex::new(bridge)),
            agents: Mutex::new(HashMap::new()),
            next_agent_id: AtomicU32::new(1),
            login_urls: Mutex::new(HashMap::new()),
            agent_registry: Mutex::new(None),
            agent_tasks: Mutex::new(None),
            sandbox_runner: Mutex::new(None),
            agent_account_lock: Mutex::new(()),
            workspace: Mutex::new(Arc::new(WorkspaceScope::empty())),
            workspace_switch: Mutex::new(()),
            retained_gates: Mutex::new(HashMap::new()),
            diagnostics_sink: {
                let latest = Arc::clone(&latest_diagnostics);
                Arc::new(move |batch| {
                    latest.record(batch.clone());
                    diagnostics_sink(batch);
                })
            },
            latest_diagnostics,
            terminals: Mutex::new(HashMap::new()),
            next_terminal_id: AtomicU32::new(1),
            agent_hook_server: Mutex::new(None),
            app_data_dir,
            index_build: Mutex::new(()),
            unsaved_buffers: AtomicUsize::new(0),
            exit_confirmed: AtomicBool::new(false),
            close_handler_ready: AtomicBool::new(false),
            completion,
            judge,
            publish_client: Mutex::new(None),
        }
    }

    /// Where the user's trust decisions are kept (survives restarts).
    pub(crate) fn trust_store_path(&self) -> PathBuf {
        self.app_data_dir.join(WORKSPACE_TRUST_STORE_FILENAME)
    }

    /// Where bounded, encrypted/0600 dormant `ProposedEdit` batches live (`LOT 14-D`).
    pub(crate) fn dormant_proposals_dir(&self) -> PathBuf {
        self.app_data_dir.join("dormant-proposals")
    }

    /// Shared `TaskStateRepository` for ACP sessions and post-crash intent reconciliation.
    pub(crate) fn task_repository(
        &self,
    ) -> Result<Arc<judge_orchestrator::TaskStateRepository>, String> {
        let mut slot = self
            .agent_tasks
            .lock()
            .map_err(|_| "agent task repository lock poisoned".to_string())?;
        if let Some(repo) = slot.as_ref() {
            return Ok(Arc::clone(repo));
        }
        let repo = Arc::new(
            judge_orchestrator::TaskStateRepository::open(self.app_data_dir.join("agent-tasks"))
                .map_err(|e| e.to_string())?,
        );
        *slot = Some(Arc::clone(&repo));
        Ok(repo)
    }

    /// The shared local listener Claude Code's own status hooks call into, started on first use.
    /// `None` only if binding the loopback port itself failed — every terminal then just keeps
    /// using screen-based busy/idle detection, as if hooks did not exist.
    pub(crate) fn agent_hook_server(&self) -> Option<Arc<host_core::AgentHookServer>> {
        let mut guard = self.agent_hook_server.lock().ok()?;
        if guard.is_none() {
            match host_core::AgentHookServer::start() {
                Ok(server) => *guard = Some(Arc::new(server)),
                Err(error) => {
                    tracing::warn!(%error, "failed to start the agent hook listener");
                    return None;
                }
            }
        }
        guard.clone()
    }

    /// Whether an agent or a terminal of the workspace at `root` is still registered.
    pub(crate) fn owns_sessions(&self, root: &Path) -> bool {
        let agents = self
            .agents
            .lock()
            .map(|agents| {
                agents
                    .values()
                    .any(|entry| entry.gate.workspace_root() == root)
            })
            .unwrap_or(false);
        agents
            || self
                .terminals
                .lock()
                .map(|terminals| terminals.values().any(|entry| entry.root == root))
                .unwrap_or(false)
    }

    /// The shown workspace. Read every part a command needs from this one scope, never from
    /// two calls: a switch in between would mix two workspaces.
    pub(crate) fn workspace(&self) -> Arc<WorkspaceScope> {
        Arc::clone(
            &self
                .workspace
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Shows `next` and returns the scope it replaces. Callers hold `workspace_switch`.
    pub(crate) fn replace_workspace(&self, next: WorkspaceScope) -> Arc<WorkspaceScope> {
        std::mem::replace(
            &mut *self
                .workspace
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Arc::new(next),
        )
    }

    /// Language servers of the shown workspace.
    pub(crate) fn language_services(&self) -> Option<Arc<LanguageServices>> {
        self.workspace().language_services().cloned()
    }

    /// Canonical root of the shown workspace.
    pub(crate) fn workspace_root(&self) -> Option<PathBuf> {
        self.workspace().root().map(Path::to_path_buf)
    }

    /// Trust gate of the shown workspace.
    pub(crate) fn trust_gate(&self) -> Option<WorkspaceTrustGate> {
        self.workspace().gate().cloned()
    }

    /// Whether closing the window or quitting must first ask the UI what to do with unsaved edits.
    pub(crate) fn close_needs_confirmation(&self) -> bool {
        !self.exit_confirmed.load(Ordering::SeqCst)
            && (self.close_handler_ready.load(Ordering::SeqCst)
                || self.unsaved_buffers.load(Ordering::SeqCst) > 0)
    }
}

#[cfg(test)]
pub(crate) fn test_state(data_dir: &std::path::Path) -> DesktopAppState {
    DesktopAppState::new(
        DesktopBinaryEditorBridge::with_journal(data_dir.join("documents.wal")).unwrap(),
        data_dir.to_path_buf(),
        Arc::new(|_| {}),
    )
}

/// Like `test_state`, collecting the diagnostics that would be sent to the UI. Only the Unix-only
/// language-server test uses it.
#[cfg(all(test, unix))]
pub(crate) fn test_state_collecting_diagnostics(
    data_dir: &std::path::Path,
) -> (
    DesktopAppState,
    std::sync::mpsc::Receiver<host_core::DocumentDiagnostics>,
) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let sender = Mutex::new(sender);
    let state = DesktopAppState::new(
        DesktopBinaryEditorBridge::with_journal(data_dir.join("documents.wal")).unwrap(),
        data_dir.to_path_buf(),
        Arc::new(move |batch| {
            if let Ok(sender) = sender.lock() {
                let _ = sender.send(batch);
            }
        }),
    );
    (state, receiver)
}
