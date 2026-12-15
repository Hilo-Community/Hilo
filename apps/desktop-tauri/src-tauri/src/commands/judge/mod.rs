//! The Judge on the desktop (`LOT-015`).
//!
//! An ACP agent's file writes are proposals (`LOT-014`). When its turn ends, the Host turns the
//! proposals into a `ChangeSet`, compiles it against the live ropes and verifies the result in
//! the OS sandbox. A `🔴` result goes back to the agent (at most twice); the final result waits
//! for the user's review: Accept, Reject or Request Adjustment.
//!
//! Accepting never lets the webview write what it wants: the Host plans the exact edits, the
//! editor dispatches them as an agent transaction, and `authorize_transaction` refuses any
//! agent transaction that does not produce exactly the planned content.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use host_core::{
    ropey::Rope, CheckpointManager, DocumentService, EditorTransaction, HiloValidationState,
    TransactionOrigin, Utf16Span, WorkspaceTrustGate,
};
use judge_orchestrator::acp::ProposedEdit;
use judge_orchestrator::judge::*;
use judge_orchestrator::policy::HostAuthority;
use sandbox_runner::ResourceLimits;
use serde::{Deserialize, Serialize};

use crate::bridge::DesktopBinaryEditorBridge;
use crate::state::DesktopAppState;

mod accept;
mod agent_view;
mod evaluate;
mod patch;
mod reject;
mod review;
mod states;
#[cfg(test)]
mod tests;

pub(crate) use accept::*;
pub(crate) use agent_view::*;
pub(crate) use evaluate::*;
pub(crate) use patch::{review_terminal_disk_diffs, review_terminal_patch};
pub(crate) use reject::*;
pub(crate) use review::*;
pub(crate) use states::*;

/// Event carrying a `JudgeEvent` to the UI.
pub(crate) const JUDGE_EVENT: &str = "hilo-judge";
/// Longest a verification step may run.
const STEP_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) type JudgeSink = Arc<dyn Fn(JudgeEvent) + Send + Sync>;

/// Metadata binding an agent's in-progress proposal cycle to bounded on-disk recovery (`LOT 14-D`).
#[derive(Debug, Clone)]
pub(crate) struct ProposalCycleMeta {
    pub(crate) set_id: String,
    pub(crate) conversation_id: Option<String>,
    pub(crate) task_id: String,
    pub(crate) installed_agent_id: String,
    pub(crate) workspace_root: std::path::PathBuf,
}

/// Proposals of an agent since its last verification, and its correction loop.
#[derive(Default)]
struct Cycle {
    workspace_root: Option<PathBuf>,
    /// The chat the agent runs in (its pending changes are that chat's).
    chat: Option<String>,
    /// The agent's copy of the project. It reads files there, so the Host writes the chat's
    /// pending version of each file into it: the agent builds on its own unaccepted work.
    worktree: Option<PathBuf>,
    proposals: BTreeMap<String, ProposedEdit>,
    meta: Option<ProposalCycleMeta>,
    pending: bool,
    evaluating: bool,
    correction: CorrectionLoop,
    runs: u32,
}

/// An accept the Host planned: the only agent transaction it will apply to that document.
struct PendingAccept {
    review_id: String,
    path: String,
    base_revision: u32,
    plan: AcceptPlan,
}

/// The evidence a document's ranges were last verified with, for re-verification.
struct StaleDocument {
    gate: WorkspaceTrustGate,
    path: String,
}

#[derive(Default)]
struct Inner {
    accepted_builds: HashMap<PathBuf, judge_orchestrator::policy::SignedEvidence>,
    cycles: HashMap<u32, Cycle>,
    reviews: BTreeMap<String, Review>,
    accepts: HashMap<(String, u32), PendingAccept>,
    stale: HashMap<(String, u32), StaleDocument>,
    reverifier: StaleReverifier,
    next_id: u64,
}

pub(crate) struct JudgeState {
    authority: Arc<HostAuthority>,
    review_directory: PathBuf,
    inner: Mutex<Inner>,
    wake: Condvar,
    sink: Mutex<Option<JudgeSink>>,
}

impl JudgeState {
    pub(crate) fn new(app_data: &Path, trust_store: &Path) -> Self {
        let authority = Arc::new(HostAuthority::new().expect("Host entropy is required"));
        let review_directory = app_data.join("judge-reviews-v1");
        let mut inner = Inner::default();
        if let Ok(entries) = std::fs::read_dir(&review_directory) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let saved = std::fs::File::open(entry.path())
                    .ok()
                    .and_then(|file| serde_json::from_reader::<_, SavedReview>(file).ok());
                if let Some(review) = saved.and_then(|saved| saved.restore(&authority, trust_store))
                {
                    inner
                        .reviews
                        .insert(review.change.review_id.clone(), review);
                } else {
                    tracing::warn!("could not restore a pending Judge review");
                }
            }
        }
        Self {
            authority,
            review_directory,
            inner: Mutex::new(inner),
            wake: Condvar::new(),
            sink: Mutex::new(None),
        }
    }

    fn review_path(&self, review_id: &str) -> PathBuf {
        self.review_directory.join(format!(
            "{}.json",
            blake3::hash(review_id.as_bytes()).to_hex()
        ))
    }

    fn persist_review(&self, review: &Review) -> Result<(), String> {
        let summary = review.summary();
        let saved = SavedReview {
            review_id: summary.review_id,
            workspace_root: summary.workspace_root,
            chat: summary.chat_id,
            terminal_patch: summary.terminal_patch,
            applied_on_disk: review.applied_on_disk,
            files: summary.files,
            attempts: summary.attempts,
        };
        std::fs::create_dir_all(&self.review_directory).map_err(|error| error.to_string())?;
        let target = self.review_path(&saved.review_id);
        let temporary = target.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut out = std::fs::File::create(&temporary).map_err(|error| error.to_string())?;
            serde_json::to_writer(&mut out, &saved).map_err(|error| error.to_string())?;
            out.flush()
                .and_then(|()| out.sync_all())
                .map_err(|error| error.to_string())?;
        }
        std::fs::rename(&temporary, &target).map_err(|error| error.to_string())
    }

    fn remove_saved_review(&self, review_id: &str) -> Result<(), String> {
        match std::fs::remove_file(self.review_path(review_id)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub(crate) fn authority(&self) -> Arc<HostAuthority> {
        Arc::clone(&self.authority)
    }

    pub(crate) fn set_sink(&self, sink: JudgeSink) {
        if let Ok(mut slot) = self.sink.lock() {
            *slot = Some(sink);
        }
    }

    fn emit(&self, event: JudgeEvent) {
        let sink = self.sink.lock().ok().and_then(|sink| sink.clone());
        if let Some(sink) = sink {
            sink(event);
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>, String> {
        self.inner
            .lock()
            .map_err(|_| "judge lock poisoned".to_string())
    }
}

async fn on_worker<T: Send + 'static>(
    app: tauri::AppHandle,
    work: impl FnOnce(&DesktopAppState) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || work(&app.state::<DesktopAppState>()))
        .await
        .map_err(|error| format!("Judge task failed: {error}"))?
}

#[tauri::command]
pub async fn judge_reviews_command(app: tauri::AppHandle) -> Result<Vec<ReviewSummary>, String> {
    on_worker(app, reviews).await
}

#[tauri::command]
pub async fn judge_review_command(
    app: tauri::AppHandle,
    review_id: String,
) -> Result<ReviewSummary, String> {
    on_worker(app, move |state| review(state, &review_id)).await
}

/// `[✓ Accept]` for one file, open in the editor as `(document_id, session_generation)`.
#[tauri::command]
pub async fn judge_accept_command(
    app: tauri::AppHandle,
    review_id: String,
    path: String,
    document_id: String,
    session_generation: u32,
) -> Result<AcceptResponse, String> {
    on_worker(app, move |state| {
        plan_accept_into(state, &review_id, &path, &document_id, session_generation)
    })
    .await
}

/// `[✕ Reject]`: nothing is applied.
#[tauri::command]
pub async fn judge_reject_command(app: tauri::AppHandle, review_id: String) -> Result<(), String> {
    on_worker(app, move |state| reject(state, &review_id)).await
}

/// `✕` on one file of a review.
#[tauri::command]
pub async fn judge_reject_file_command(
    app: tauri::AppHandle,
    review_id: String,
    path: String,
) -> Result<(), String> {
    on_worker(app, move |state| reject_file(state, &review_id, &path)).await
}

/// `[Request Adjustment]`: the user's words and the evidence go to the agent.
#[tauri::command]
pub async fn judge_adjust_command(
    app: tauri::AppHandle,
    review_id: String,
    note: String,
) -> Result<(), String> {
    on_worker(app, move |state| {
        request_adjustment(state, &review_id, &note, &|agent_id, text| {
            crate::commands::agent::prompt_agent(state, agent_id, text)
        })
    })
    .await
}

#[tauri::command]
pub async fn judge_document_states_command(
    app: tauri::AppHandle,
    document_id: String,
    session_generation: u32,
) -> Result<Vec<StateDecoration>, String> {
    on_worker(app, move |state| {
        document_states(state, &document_id, session_generation)
    })
    .await
}

/// Only a fully accepted review signed in this process can authorize publishing.
pub(crate) fn publish_evidence(
    state: &DesktopAppState,
    root: &Path,
) -> Result<host_core::contracts::Evidence, String> {
    let signed = state
        .judge
        .lock()?
        .accepted_builds
        .get(root)
        .cloned()
        .ok_or("Accept a green Judge review for this workspace before publishing.")?;
    let paths: Vec<_> = signed
        .evidence
        .artifacts
        .iter()
        .filter(|a| a.kind == host_core::TESTED_FILE_ARTIFACT_KIND)
        .map(|a| a.name.clone())
        .collect();
    if paths.is_empty() || !state.judge.authority.verify_evidence(&signed) {
        return Err("Judge validation is invalid.".into());
    }
    let (texts, buffers) = workspace_texts(state, root, &paths)?;
    if !buffers.is_empty() {
        return Err("Save your changes before publishing.".into());
    }
    for path in paths {
        let file = root
            .join(&path)
            .canonicalize()
            .map_err(|_| format!("Missing reviewed file: {path}"))?;
        if !file.starts_with(root) {
            return Err("Reviewed file outside workspace.".into());
        }
        let disk = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        if texts.get(&path) != Some(&disk)
            || !signed
                .evidence
                .satisfies_validated_green_for_file(&path, &blake3::hash(disk.as_bytes()).to_hex())
        {
            return Err(format!(
                "Validation is stale for {path}. Run the Judge again."
            ));
        }
    }
    Ok(signed.evidence)
}
