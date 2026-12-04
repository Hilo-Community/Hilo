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

/// Event carrying a `JudgeEvent` to the UI.
pub(crate) const JUDGE_EVENT: &str = "hilo-judge";
/// Longest a verification step may run.
const STEP_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) type JudgeSink = Arc<dyn Fn(JudgeEvent) + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum JudgeEvent {
    Verifying {
        agent_id: u32,
        attempt: u32,
    },
    FirstVerdict {
        agent_id: u32,
        attempt: u32,
        state: HiloValidationState,
        elapsed_ms: u64,
    },
    /// A `🔴` result was sent back to the agent.
    Retrying {
        agent_id: u32,
        attempt: u32,
    },
    ReviewReady {
        review: ReviewSummary,
    },
    ReviewClosed {
        review_id: String,
        status: ReviewStatus,
    },
    Error {
        agent_id: u32,
        reason: String,
    },
    /// The validation ranges of a document changed (accepted change, re-verification).
    States {
        document_id: String,
        session_generation: u32,
        content_hash: String,
        decorations: Vec<StateDecoration>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum ReviewStatus {
    Pending,
    Accepted,
    Rejected,
    Adjusting,
    /// A newer proposal of the same chat took over every file still pending.
    Superseded,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewSummary {
    review_id: String,
    workspace_root: PathBuf,
    /// The chat whose agent proposed the change, when the agent ran in one.
    chat_id: Option<String>,
    agent_id: u32,
    verdict: HiloValidationState,
    attempts: u32,
    status: ReviewStatus,
    /// Why the automatic corrections stopped, when they did.
    stopped: Option<String>,
    files: Vec<ReviewFile>,
    steps: Vec<StepSummary>,
    diagnostics: Vec<DiagnosticSummary>,
    /// What the changed components rendered (`LOT-016`): a static document for an iframe that
    /// runs no script.
    preview: Option<PreviewSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StepSummary {
    kind: StepKind,
    passed: bool,
    exit_code: i32,
    duration_ms: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticSummary {
    file_path: String,
    line: u32,
    column: u32,
    source: host_core::DiagnosticSource,
    code: String,
    message: String,
}

/// A validation range of a document, as the editor draws it (1-based lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StateDecoration {
    from_line: u32,
    to_line: u32,
    state: HiloValidationState,
    snapshot_hash: String,
}

/// What the editor must dispatch to accept a file, or the conflict to show instead.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum AcceptResponse {
    Apply {
        task_id: String,
        base_revision: u32,
        /// UTF-16 offsets of the current text, ascending (CodeMirror's `changes`).
        changes: Vec<EditorChange>,
        state: HiloValidationState,
    },
    Conflict {
        path: String,
        reason: String,
        base_text: String,
        current_text: String,
        proposed_text: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct EditorChange {
    from: u32,
    to: u32,
    insert: String,
}

struct Review {
    agent_id: u32,
    /// The chat of the agent, kept across restarts: its pending files are what that chat's agent
    /// reads, and a newer proposal of the same chat replaces them.
    chat: Option<String>,
    gate: WorkspaceTrustGate,
    change: JudgedChange,
    steps: Vec<StepReport>,
    status: ReviewStatus,
    stopped: Option<StopReason>,
    preview: Option<PreviewSnapshot>,
    /// Files of the change already applied; the review closes once every file is.
    accepted: BTreeSet<String>,
}

/// Only the pending diff survives a restart. Verification and agent session authority do not.
#[derive(Serialize, Deserialize)]
struct SavedReview {
    review_id: String,
    workspace_root: PathBuf,
    #[serde(default)]
    chat: Option<String>,
    files: Vec<ReviewFile>,
    attempts: u32,
}

impl SavedReview {
    fn restore(self, authority: &HostAuthority, trust_store: &Path) -> Option<Review> {
        let gate = WorkspaceTrustGate::open(trust_store, &self.workspace_root).ok()?;
        if self.files.iter().any(|file| {
            file.path.is_empty()
                || file.path.contains(['\\', ':'])
                || Path::new(&file.path)
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
        }) {
            return None;
        }
        let proposals = self
            .files
            .iter()
            .map(|file| FileProposal {
                path: file.path.clone(),
                old_text: file.base_text.clone(),
                new_text: file.proposed_text.clone(),
            })
            .collect::<Vec<_>>();
        let changeset = changeset_from_proposals(&self.review_id, &self.review_id, 0, &proposals)?;
        // A local cache cannot attest that tests were run. Recover the proposal for manual review.
        let evidence = authority
            .sign_evidence(host_core::Evidence {
                schema_version: host_core::CONTRACT_SCHEMA_VERSION,
                evidence_id: self.review_id.clone(),
                task_id: changeset.task_id.clone(),
                tested_snapshot_hash: String::new(),
                checkpoint_ref: String::new(),
                commands: vec![],
                diagnostics: Default::default(),
                preview_report: host_core::PreviewRuntimeReport {
                    inspected_url: String::new(),
                    console_error_count: 0,
                    uncaught_exception_count: 0,
                    failed_network_request_count: 0,
                    crashed: false,
                    dom_snapshot_hash: None,
                },
                artifacts: vec![],
                verdict: HiloValidationState::ReviewYellow,
            })
            .ok()?;
        Some(Review {
            agent_id: 0,
            chat: self.chat,
            gate,
            change: JudgedChange {
                review_id: self.review_id,
                changeset,
                files: self.files,
                evidence,
                attempts: self.attempts,
            },
            steps: vec![],
            status: ReviewStatus::Pending,
            stopped: None,
            preview: None,
            accepted: BTreeSet::new(),
        })
    }
}

impl Review {
    fn summary(&self) -> ReviewSummary {
        let evidence = &self.change.evidence.evidence;
        ReviewSummary {
            review_id: self.change.review_id.clone(),
            workspace_root: self.gate.workspace_root().to_path_buf(),
            chat_id: self.chat.clone(),
            agent_id: self.agent_id,
            verdict: evidence.verdict,
            attempts: self.change.attempts,
            status: self.status,
            stopped: self.stopped.map(|reason| format!("{reason:?}")),
            files: self
                .change
                .files
                .iter()
                .filter(|file| !self.accepted.contains(&file.path))
                .cloned()
                .collect(),
            steps: self
                .steps
                .iter()
                .map(|step| StepSummary {
                    kind: step.kind,
                    passed: step.passed,
                    exit_code: step.record.exit_code,
                    duration_ms: step.record.duration_ms,
                })
                .collect(),
            diagnostics: evidence
                .diagnostics
                .items
                .iter()
                .map(|item| DiagnosticSummary {
                    file_path: item.file_path.clone(),
                    line: item.line_col.line + 1,
                    column: item.line_col.col_utf16 + 1,
                    source: item.source,
                    code: item.code.clone(),
                    message: item.message.clone(),
                })
                .collect(),
            preview: self.preview.clone(),
        }
    }
}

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

/// Binds `agent_id` to its durable proposal recovery metadata (`LOT 14-D`).
pub(crate) fn register_agent_cycle(
    state: &DesktopAppState,
    agent_id: u32,
    meta: ProposalCycleMeta,
) {
    if let Ok(mut inner) = state.judge.lock() {
        inner.cycles.entry(agent_id).or_default().meta = Some(meta);
    }
}

/// The chat an agent session runs in and its copy of the project. A chat restored in a new
/// session finds its pending changes in that copy, as it left them.
pub(crate) fn register_agent_chat(
    state: &DesktopAppState,
    agent_id: u32,
    chat: Option<String>,
    worktree: Option<PathBuf>,
) {
    let views: Vec<(String, String)> = {
        let Ok(mut inner) = state.judge.lock() else {
            return;
        };
        let cycle = inner.cycles.entry(agent_id).or_default();
        cycle.chat = chat.clone();
        cycle.worktree = worktree.clone();
        let mut views = BTreeMap::new();
        for review in inner.reviews.values() {
            if review.status != ReviewStatus::Pending
                || !owned_by(review, agent_id, chat.as_deref())
            {
                continue;
            }
            for file in &review.change.files {
                if !review.accepted.contains(&file.path) {
                    // Later reviews come last in the map: the newest version wins.
                    views.insert(file.path.clone(), file.proposed_text.clone());
                }
            }
        }
        views.into_iter().collect()
    };
    if let Some(worktree) = worktree {
        for (path, text) in views {
            write_view(&worktree, &path, &text);
        }
    }
}

/// Writes what the agent should see of `path` into its copy of the project. Only an existing
/// file inside that copy is replaced; anything else is left alone.
fn write_view(worktree: &Path, path: &str, text: &str) {
    let Ok(target) =
        sandbox_runner::PathGuard::verify_within_worktree(worktree, &worktree.join(path))
    else {
        tracing::warn!(path, "a pending file is outside the agent's worktree");
        return;
    };
    if !target.is_file() || std::fs::read_to_string(&target).is_ok_and(|now| now == text) {
        return;
    }
    if let Err(error) = std::fs::write(&target, text) {
        tracing::warn!(%error, path, "could not show a pending file to the agent");
    }
}

/// After `real` files changed state (accepted, rejected, rebased): each agent session's copy
/// shows its chat's pending version of them, else the workspace text in `real`.
fn refresh_views(state: &DesktopAppState, real: &BTreeMap<String, String>) {
    let writes: Vec<(PathBuf, String, String)> = {
        let Ok(inner) = state.judge.lock() else {
            return;
        };
        let mut writes = Vec::new();
        for (agent_id, cycle) in &inner.cycles {
            let Some(worktree) = &cycle.worktree else {
                continue;
            };
            for (path, text) in real {
                let view = cycle
                    .proposals
                    .get(path)
                    .map(|edit| edit.new_text.clone())
                    .or_else(|| {
                        pending_file(&inner, *agent_id, cycle.chat.as_deref(), path)
                            .map(|file| file.proposed_text.clone())
                    })
                    .unwrap_or_else(|| text.clone());
                writes.push((worktree.clone(), path.clone(), view));
            }
        }
        writes
    };
    for (worktree, path, text) in writes {
        write_view(&worktree, &path, &text);
    }
}

/// `refresh_views` for files of the workspace at `root`, read as the agent would (open document
/// first, else disk). Must not be called with the document lock held.
fn refresh_views_from_workspace(state: &DesktopAppState, root: &Path, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    match workspace_texts(state, root, &paths) {
        Ok((texts, _)) => refresh_views(state, &texts),
        Err(error) => tracing::warn!(%error, "could not refresh the agents' view of a file"),
    }
}

/// Whether a pending review belongs to the chat (or, outside a chat, to the agent session).
fn owned_by(review: &Review, agent_id: u32, chat: Option<&str>) -> bool {
    match chat {
        Some(chat) => review.chat.as_deref() == Some(chat),
        None => agent_id != 0 && review.agent_id == agent_id,
    }
}

/// The latest pending file `path` of the chat (or agent): what the agent sees in place of the
/// workspace file until the user accepts or rejects it.
fn pending_file<'a>(
    inner: &'a Inner,
    agent_id: u32,
    chat: Option<&str>,
    path: &str,
) -> Option<&'a ReviewFile> {
    inner
        .reviews
        .values()
        .rev()
        .filter(|review| review.status == ReviewStatus::Pending && owned_by(review, agent_id, chat))
        .filter(|review| !review.accepted.contains(path))
        .find_map(|review| review.change.files.iter().find(|file| file.path == path))
}

/// The text the agent of `agent_id` reads for `path`: its own proposal of this turn, else its
/// chat's pending change, else `None` (the workspace file).
pub(crate) fn pending_text(state: &DesktopAppState, agent_id: u32, path: &str) -> Option<String> {
    let inner = state.judge.lock().ok()?;
    let cycle = inner.cycles.get(&agent_id)?;
    if let Some(edit) = cycle.proposals.get(path) {
        return Some(edit.new_text.clone());
    }
    pending_file(&inner, agent_id, cycle.chat.as_deref(), path)
        .map(|file| file.proposed_text.clone())
}

/// An agent wrote a file: keep its latest proposal per path until the turn ends, and persist the
/// dormant batch atomically under the workspace quota (`LOT 14-D`). The agent read its pending
/// version of the file, so the proposal is rebased on what that version replaced: the change shown
/// is always the whole one, from the workspace file.
pub(crate) fn record_proposal(state: &DesktopAppState, agent_id: u32, edit: &ProposedEdit) {
    let (view, persisted) = if let Ok(mut inner) = state.judge.lock() {
        let chat = inner
            .cycles
            .get(&agent_id)
            .and_then(|cycle| cycle.chat.clone());
        let origin = match inner
            .cycles
            .get(&agent_id)
            .and_then(|cycle| cycle.proposals.get(&edit.path))
        {
            Some(earlier) => Some(earlier.old_text.clone()),
            None => pending_file(&inner, agent_id, chat.as_deref(), &edit.path)
                .filter(|file| file.proposed_text == edit.old_text)
                .map(|file| file.base_text.clone()),
        };
        let mut edit = edit.clone();
        if let Some(origin) = origin {
            edit.base_content_hash = blake3::hash(origin.as_bytes()).to_hex().to_string();
            edit.old_text = origin;
        }
        let cycle = inner.cycles.entry(agent_id).or_default();
        let view = cycle
            .worktree
            .clone()
            .map(|worktree| (worktree, edit.new_text.clone()));
        cycle.proposals.insert(edit.path.clone(), edit);
        cycle.pending = true;
        let persisted = cycle
            .meta
            .clone()
            .map(|meta| (meta, cycle.proposals.values().cloned().collect::<Vec<_>>()));
        (view, persisted)
    } else {
        (None, None)
    };
    if let Some((worktree, text)) = view {
        write_view(&worktree, &edit.path, &text);
    }
    if let Some((meta, edits)) = persisted {
        if let Err(error) = crate::commands::recovery::persist_cycle_proposals(state, &meta, edits)
        {
            tracing::warn!(%error, agent_id, "could not persist dormant proposal batch");
        }
    }
}

/// A new review of a chat takes over its files from the chat's older pending reviews: one
/// pending change per file and chat. Returns the updated older reviews and the closed ones.
fn supersede(
    state: &DesktopAppState,
    inner: &mut Inner,
    new_review: &Review,
) -> (Vec<ReviewSummary>, Vec<(String, ReviewStatus)>) {
    let paths: BTreeSet<&str> = new_review
        .change
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    let mut updated = Vec::new();
    let mut closed = Vec::new();
    for (id, review) in inner.reviews.iter_mut() {
        if review.status != ReviewStatus::Pending
            || !owned_by(review, new_review.agent_id, new_review.chat.as_deref())
        {
            continue;
        }
        let before = review.change.files.len();
        let accepted = &review.accepted;
        review
            .change
            .files
            .retain(|file| accepted.contains(&file.path) || !paths.contains(file.path.as_str()));
        if review.change.files.len() == before {
            continue;
        }
        if review.accepted.len() == review.change.files.len() {
            let status = if review.accepted.is_empty() {
                ReviewStatus::Superseded
            } else {
                ReviewStatus::Accepted
            };
            closed.push((id.clone(), status));
        } else {
            if let Err(error) = state.judge.persist_review(review) {
                tracing::warn!(%error, "could not update a superseded Judge review on disk");
            }
            updated.push(review.summary());
        }
    }
    for (id, _) in &closed {
        inner.reviews.remove(id);
        if let Err(error) = state.judge.remove_saved_review(id) {
            tracing::warn!(%error, "could not remove a superseded Judge review");
        }
    }
    (updated, closed)
}

/// Whether an agent's turn ended with proposals the Judge has not verified yet.
pub(crate) fn take_pending_turn(state: &DesktopAppState, agent_id: u32) -> bool {
    let Ok(mut inner) = state.judge.lock() else {
        return false;
    };
    match inner.cycles.get_mut(&agent_id) {
        Some(cycle) if cycle.pending && !cycle.evaluating => {
            cycle.pending = false;
            cycle.evaluating = true;
            true
        }
        _ => false,
    }
}

pub(crate) fn forget_agent(state: &DesktopAppState, agent_id: u32) {
    if let Ok(mut inner) = state.judge.lock() {
        inner.cycles.remove(&agent_id);
    }
}

/// Verifies the proposals of `agent_id`'s last turn, and either sends the failure back to the
/// agent or makes the result a review. `prompt` reaches the agent.
pub(crate) fn evaluate_turn(
    state: &DesktopAppState,
    agent_id: u32,
    gate: &WorkspaceTrustGate,
    prompt: &dyn Fn(String) -> Result<(), String>,
) {
    let result = evaluate(state, agent_id, gate, prompt);
    let again = state.judge.lock().is_ok_and(|mut inner| {
        let cycle = inner.cycles.entry(agent_id).or_default();
        cycle.evaluating = false;
        std::mem::take(&mut cycle.pending)
    });
    if let Err(reason) = result {
        state.judge.emit(JudgeEvent::Error { agent_id, reason });
    }
    if again && take_pending_turn(state, agent_id) {
        evaluate_turn(state, agent_id, gate, prompt);
    }
}

fn evaluate(
    state: &DesktopAppState,
    agent_id: u32,
    gate: &WorkspaceTrustGate,
    prompt: &dyn Fn(String) -> Result<(), String>,
) -> Result<(), String> {
    let root = gate.workspace_root().to_path_buf();
    let (proposals, attempt, run) = {
        let mut inner = state.judge.lock()?;
        let cycle = inner.cycles.entry(agent_id).or_default();
        cycle.runs += 1;
        (
            cycle.proposals.values().cloned().collect::<Vec<_>>(),
            cycle.correction.attempt(),
            cycle.runs,
        )
    };
    if proposals.is_empty() {
        return Ok(());
    }
    let task_id = format!(
        "judge-{}-{agent_id}-{run}",
        super::agent::session_start_now()
    );
    let file_proposals: Vec<FileProposal> = proposals
        .iter()
        .map(|edit| FileProposal {
            path: edit.path.clone(),
            old_text: edit.old_text.clone(),
            new_text: edit.new_text.clone(),
        })
        .collect();
    let Some(changeset) = changeset_from_proposals(&task_id, &task_id, 0, &file_proposals) else {
        return Ok(());
    };
    let (texts, buffers) = workspace_texts(state, &root, &changeset.affected_files)?;
    let review_id = format!("review-{task_id}");
    let compiled = match AstChangeSetCompiler::compile_changeset(&changeset, |path| {
        texts.get(path).map(|text| Rope::from_str(text))
    }) {
        Ok(compiled) => compiled,
        // The user edited what the agent changed: nothing to verify, show it for review.
        Err(error) => return Err(format!("The proposed change no longer applies: {error}")),
    };
    state
        .judge
        .emit(JudgeEvent::Verifying { agent_id, attempt });
    let pipeline = pipeline(state, gate)?;
    let impacted = impacted(state, &compiled);
    let outcome = pipeline
        .evaluate_changeset(&compiled, attempt, &buffers, &impacted, &mut |progress| {
            if let JudgeProgress::FirstVerdict {
                state: verdict,
                elapsed,
            } = progress
            {
                state.judge.emit(JudgeEvent::FirstVerdict {
                    agent_id,
                    attempt,
                    state: verdict,
                    elapsed_ms: elapsed.as_millis() as u64,
                });
            }
        })
        .map_err(|error| format!("The Judge could not verify the change: {error}"))?;
    let decision = {
        let mut inner = state.judge.lock()?;
        inner
            .cycles
            .entry(agent_id)
            .or_default()
            .correction
            .record(&outcome)
    };
    let stopped = match decision {
        CorrectionDecision::Retry {
            next_attempt,
            feedback,
        } => {
            prompt(feedback)?;
            state.judge.emit(JudgeEvent::Retrying {
                agent_id,
                attempt: next_attempt,
            });
            return Ok(());
        }
        CorrectionDecision::Stop(reason) => Some(reason),
        CorrectionDecision::AwaitReview => None,
    };
    let change = JudgedChange {
        review_id: review_id.clone(),
        changeset,
        files: compiled
            .files
            .iter()
            .map(|file| ReviewFile::from_compiled(&texts[&file.file_path], file))
            .collect(),
        evidence: outcome.evidence,
        attempts: attempt,
    };
    let chat = state
        .judge
        .lock()?
        .cycles
        .get(&agent_id)
        .and_then(|cycle| cycle.chat.clone());
    let review = Review {
        agent_id,
        chat,
        gate: gate.clone(),
        change,
        steps: outcome.steps,
        status: ReviewStatus::Pending,
        stopped,
        preview: outcome.preview,
        accepted: BTreeSet::new(),
    };
    let summary = review.summary();
    let (updated, closed, cleared_meta) = {
        let mut inner = state.judge.lock()?;
        state.judge.persist_review(&review)?;
        // The next turn of this agent starts a new change.
        let meta = inner.cycles.get_mut(&agent_id).and_then(|cycle| {
            cycle.proposals.clear();
            cycle.correction = CorrectionLoop::new();
            cycle.meta.clone()
        });
        let (updated, closed) = supersede(state, &mut inner, &review);
        inner.reviews.insert(review_id, review);
        (updated, closed, meta)
    };
    if let Some(meta) = cleared_meta {
        crate::commands::recovery::clear_cycle_proposals(state, &meta);
    }
    for (review_id, status) in closed {
        state
            .judge
            .emit(JudgeEvent::ReviewClosed { review_id, status });
    }
    for review in updated {
        state.judge.emit(JudgeEvent::ReviewReady { review });
    }
    state
        .judge
        .emit(JudgeEvent::ReviewReady { review: summary });
    Ok(())
}

/// Registers a [`JudgedChange`] verified from a restored `DormantPending` proposal batch and
/// announces it to the UI so the user can `[✓ Accept]` or `[✕ Reject]` it (`LOT 14-D`).
pub(crate) fn register_restored_review(
    state: &DesktopAppState,
    gate: WorkspaceTrustGate,
    change: JudgedChange,
    steps: Vec<StepReport>,
    preview: Option<PreviewSnapshot>,
) -> Result<ReviewSummary, String> {
    let review_id = change.review_id.clone();
    let review = Review {
        agent_id: 0,
        chat: None,
        gate,
        change,
        steps,
        status: ReviewStatus::Pending,
        stopped: None,
        preview,
        accepted: BTreeSet::new(),
    };
    let summary = review.summary();
    state.judge.lock()?.reviews.insert(review_id, review);
    state.judge.emit(JudgeEvent::ReviewReady {
        review: summary.clone(),
    });
    Ok(summary)
}

/// Texts by workspace-relative path.
type Texts = BTreeMap<String, String>;

/// Current text of each affected file (live rope, else disk), and the unsaved buffers of the
/// workspace.
pub(crate) fn workspace_texts(
    state: &DesktopAppState,
    root: &Path,
    paths: &[String],
) -> Result<(Texts, Texts), String> {
    let bridge = state.bridge.lock().map_err(|_| "document lock poisoned")?;
    let mut buffers = BTreeMap::new();
    for session in bridge.document_service().sessions() {
        let Some(relative) = session
            .disk_path()
            .and_then(|path| path.strip_prefix(root).ok())
        else {
            continue;
        };
        if session.has_unsaved_changes() {
            buffers.insert(
                relative.to_string_lossy().replace('\\', "/"),
                session.text(),
            );
        }
    }
    let mut texts = BTreeMap::new();
    for path in paths {
        let text = match live_session(&bridge, root, path) {
            Some((_, _, text)) => text,
            None => match std::fs::read_to_string(root.join(path)) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => return Err(format!("{path}: {error}")),
            },
        };
        texts.insert(path.clone(), text);
    }
    Ok((texts, buffers))
}

/// The newest open session of `path`: its id, generation and text.
pub(crate) fn live_session(
    bridge: &DesktopBinaryEditorBridge,
    root: &Path,
    path: &str,
) -> Option<(String, u32, String)> {
    let target = root.join(path);
    bridge
        .document_service()
        .sessions()
        .filter(|session| session.disk_path() == Some(target.as_path()))
        .max_by_key(|session| session.session_generation())
        .map(|session| {
            (
                session.document_id().to_string(),
                session.session_generation(),
                session.text(),
            )
        })
}

pub(crate) fn pipeline(
    state: &DesktopAppState,
    gate: &WorkspaceTrustGate,
) -> Result<JudgePipeline, String> {
    let root = gate.workspace_root();
    let checkpoints =
        CheckpointManager::open_or_shadow(root, &state.app_data_dir.join("shadow-repos"))
            .map_err(|e| e.to_string())?
            .with_worktrees_dir(&state.app_data_dir.join("judge-worktrees"))
            .map_err(|e| e.to_string())?;
    let limits = ResourceLimits {
        wall_timeout: STEP_TIMEOUT,
        ..ResourceLimits::default()
    };
    // Without Node.js or the workspace's tools, only the installed compilers of other
    // languages check the change (they read code, never run the repository's).
    let plan = NodeToolchain::from_path()
        .and_then(|toolchain| node_verification_plan(gate, &toolchain, limits))
        .unwrap_or_else(|| VerificationPlan {
            languages: language_plan(gate),
            limits,
            ..VerificationPlan::default()
        });
    Ok(JudgePipeline::new(
        Arc::new(checkpoints),
        crate::commands::agent::shared_sandbox_runner(state)?,
        Arc::clone(&state.judge.authority),
        plan,
    ))
}

/// Impacted tests from the workspace index, when it is built.
pub(crate) fn impacted(state: &DesktopAppState, compiled: &CompiledChangeSet) -> Vec<String> {
    let Ok(engine) = state.context_engine.lock() else {
        return Vec::new();
    };
    let Some(engine) = engine.as_ref() else {
        return Vec::new();
    };
    let files: Vec<_> = compiled
        .files
        .iter()
        .map(|file| {
            (
                file.file_path.as_str(),
                file.result_text.as_str(),
                file.result_spans(),
            )
        })
        .collect();
    impacted_tests(engine.impact_analyzer(), &files)
}

pub(crate) fn review(state: &DesktopAppState, review_id: &str) -> Result<ReviewSummary, String> {
    let inner = state.judge.lock()?;
    inner
        .reviews
        .get(review_id)
        .map(Review::summary)
        .ok_or_else(|| "This review is closed".to_string())
}

pub(crate) fn reviews(state: &DesktopAppState) -> Result<Vec<ReviewSummary>, String> {
    let inner = state.judge.lock()?;
    Ok(inner
        .reviews
        .values()
        .filter(|review| review.status == ReviewStatus::Pending)
        .map(Review::summary)
        .collect())
}

/// Plans accepting `path` of a review into the open document `(document_id, generation)`.
pub(crate) fn plan_accept_into(
    state: &DesktopAppState,
    review_id: &str,
    path: &str,
    document_id: &str,
    session_generation: u32,
) -> Result<AcceptResponse, String> {
    let bridge = state.bridge.lock().map_err(|_| "document lock poisoned")?;
    let mut inner = state.judge.lock()?;
    let review = inner
        .reviews
        .get(review_id)
        .filter(|review| review.status == ReviewStatus::Pending)
        .ok_or("This review is closed")?;
    if review.accepted.contains(path) {
        return Err("This file is already accepted".into());
    }
    let active_gate;
    let gate = if review.agent_id == 0 {
        active_gate = state
            .trust_gate
            .lock()
            .map_err(|_| "workspace trust lock poisoned")?
            .clone();
        active_gate
            .as_ref()
            .filter(|gate| gate.workspace_root() == review.gate.workspace_root())
            .ok_or("Open the reviewed workspace before accepting the change")?
    } else {
        &review.gate
    };
    gate.authorize(host_core::GatedCapability::WorkspaceLocalBinary)
        .map_err(|e| e.to_string())?;
    let root = review.gate.workspace_root();
    let session = bridge
        .document_service()
        .session(document_id, session_generation)
        .map_err(|e| e.to_string())?;
    if session.disk_path() != Some(root.join(path).as_path()) {
        return Err("The open document is not the reviewed file".into());
    }
    let base_text = review
        .change
        .files
        .iter()
        .find(|file| file.path == path)
        .map(|file| file.base_text.clone())
        .ok_or("This file is not part of the review")?;
    match plan_accept(&state.judge.authority, &review.change, path, session.rope()) {
        Ok(plan) => {
            let state_after = plan
                .ranges
                .first()
                .map_or(HiloValidationState::ReviewYellow, |(_, state)| *state);
            let response = AcceptResponse::Apply {
                task_id: review.change.changeset.task_id.clone(),
                base_revision: session.interactive_revision(),
                changes: plan
                    .changes
                    .iter()
                    .map(|change| EditorChange {
                        from: change.range_utf16.start.as_u32(),
                        to: change.range_utf16.end.as_u32(),
                        insert: change.inserted_text.clone(),
                    })
                    .collect(),
                state: state_after,
            };
            inner.accepts.insert(
                (document_id.to_string(), session_generation),
                PendingAccept {
                    review_id: review_id.to_string(),
                    path: path.to_string(),
                    base_revision: session.interactive_revision(),
                    plan,
                },
            );
            Ok(response)
        }
        Err(AcceptRefusal::Conflict {
            path,
            reason,
            current_text,
            proposed_text,
        }) => Ok(AcceptResponse::Conflict {
            path,
            reason,
            base_text,
            current_text,
            proposed_text,
        }),
        Err(refusal) => Err(refusal.to_string()),
    }
}

/// Checks a transaction before host-core applies it. A user's keystroke passes. An agent
/// transaction passes only if it is the planned accept of this document, from the exact
/// revision it was planned on, producing exactly the planned content.
pub(crate) fn authorize_transaction(
    state: &DesktopAppState,
    documents: &DocumentService,
    tx: &EditorTransaction,
) -> Result<Option<(String, String, AcceptPlan)>, String> {
    let TransactionOrigin::Agent { task_id } = &tx.origin else {
        return Ok(None);
    };
    let mut inner = state.judge.lock()?;
    let key = (tx.document_id.clone(), tx.session_generation);
    let refused = || "An agent edit is applied only through an accepted Judge review".to_string();
    let pending = inner.accepts.remove(&key).ok_or_else(refused)?;
    let review_matches = inner.reviews.get(&pending.review_id).is_some_and(|review| {
        review.status == ReviewStatus::Pending && &review.change.changeset.task_id == task_id
    });
    let session = documents
        .session(&tx.document_id, tx.session_generation)
        .map_err(|e| e.to_string())?;
    if !review_matches
        || tx.base_revision != pending.base_revision
        || session.interactive_revision() != pending.base_revision
        || !matches_plan(&pending.plan, session.rope(), &tx.changes)
    {
        return Err(refused());
    }
    Ok(Some((pending.review_id, pending.path, pending.plan)))
}

/// After host-core applied `tx`: an accepted change records its ranges and closes its review
/// once every file is in; a user edit that made ranges stale schedules a re-verification.
pub(crate) fn after_transaction(
    state: &DesktopAppState,
    documents: &mut DocumentService,
    tx: &EditorTransaction,
    accepted: Option<(String, String, AcceptPlan)>,
) {
    let key = (tx.document_id.clone(), tx.session_generation);
    let Ok(session) = documents.session_mut(&tx.document_id, tx.session_generation) else {
        return;
    };
    let Some((review_id, path, plan)) = accepted else {
        let stale = session
            .validation_ranges()
            .iter()
            .any(|range| range.state == HiloValidationState::StaleOrange);
        if stale {
            if let Ok(mut inner) = state.judge.lock() {
                if inner.stale.contains_key(&key) {
                    inner.reverifier.note_edit(&tx.document_id, Instant::now());
                    drop(inner);
                    state.judge.wake.notify_all();
                }
            }
        }
        return;
    };
    // The new ranges replace the ones they overlap; the others were moved by host-core.
    let mut ranges: Vec<(Utf16Span, HiloValidationState)> = session
        .validation_ranges()
        .iter()
        .filter(|range| {
            !plan.ranges.iter().any(|(span, _)| {
                range.span_utf16.start < span.end && span.start < range.span_utf16.end
            })
        })
        .map(|range| (range.span_utf16, range.state))
        .collect();
    ranges.extend(plan.ranges.iter().copied());
    ranges.sort_by_key(|(span, _)| span.start);
    let _ = session.set_validation_ranges(ranges);
    let stale = plan
        .ranges
        .iter()
        .any(|(_, state)| *state == HiloValidationState::StaleOrange);
    let decorations = decorations(session);
    let content_hash = session.content_blake3_hash().to_string();
    let current = session.text();
    let mut rebased = Vec::new();
    let mut path_for_views = String::new();
    let mut closed = false;
    if let Ok(mut inner) = state.judge.lock() {
        let gate = inner
            .reviews
            .get(&review_id)
            .map(|review| review.gate.clone());
        if let Some(gate) = gate {
            inner.stale.insert(
                key,
                StaleDocument {
                    gate,
                    path: path.clone(),
                },
            );
            if stale {
                inner.reverifier.verify_now(&tx.document_id, Instant::now());
            }
        }
        if let Some(review) = inner.reviews.get_mut(&review_id) {
            review.accepted.insert(path.clone());
            closed = review.accepted.len() == review.change.files.len();
        }
        rebased = rebase_others(state, &mut inner, &review_id, &path, &current);
        path_for_views = path;
        let saved = if closed {
            inner.reviews.remove(&review_id);
            state.judge.remove_saved_review(&review_id)
        } else if let Some(review) = inner.reviews.get(&review_id) {
            state.judge.persist_review(review)
        } else {
            Ok(())
        };
        if let Err(error) = saved {
            tracing::warn!(%error, "could not update the pending Judge review on disk");
        }
    }
    state.judge.wake.notify_all();
    state.judge.emit(JudgeEvent::States {
        document_id: tx.document_id.clone(),
        session_generation: tx.session_generation,
        content_hash,
        decorations,
    });
    if closed {
        state.judge.emit(JudgeEvent::ReviewClosed {
            review_id,
            status: ReviewStatus::Accepted,
        });
    }
    for review in rebased {
        state.judge.emit(JudgeEvent::ReviewReady { review });
    }
    // The document lock is held here: the accepted text is known, no need to read it again.
    refresh_views(state, &BTreeMap::from([(path_for_views, current)]));
}

/// The other pending changes to `path` (another chat's, or an older one), redrawn on the text
/// the user just accepted: their diff shows what accepting them would now do. One that no longer
/// applies keeps its diff, and accepting it reports the conflict.
fn rebase_others(
    state: &DesktopAppState,
    inner: &mut Inner,
    except: &str,
    path: &str,
    current: &str,
) -> Vec<ReviewSummary> {
    let mut updated = Vec::new();
    for (id, review) in inner.reviews.iter_mut() {
        if id == except || review.status != ReviewStatus::Pending || review.accepted.contains(path)
        {
            continue;
        }
        let Some(file) = review
            .change
            .files
            .iter_mut()
            .find(|file| file.path == path)
        else {
            continue;
        };
        if file.base_text == current {
            continue;
        }
        let proposal = FileProposal {
            path: path.to_string(),
            old_text: file.base_text.clone(),
            new_text: file.proposed_text.clone(),
        };
        let Some(changeset) = changeset_from_proposals(id, id, 0, &[proposal]) else {
            continue;
        };
        let compiled = AstChangeSetCompiler::compile_changeset(&changeset, |candidate| {
            (candidate == path).then(|| Rope::from_str(current))
        });
        let Ok(compiled) = compiled else {
            continue;
        };
        let Some(result) = compiled.files.first() else {
            continue;
        };
        *file = ReviewFile::from_compiled(current, result);
        if let Err(error) = state.judge.persist_review(review) {
            tracing::warn!(%error, "could not update a rebased Judge review on disk");
        }
        updated.push(review.summary());
    }
    updated
}

pub(crate) fn reject(state: &DesktopAppState, review_id: &str) -> Result<(), String> {
    let (root, paths) = {
        let mut inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get(review_id)
            .ok_or("This review is closed")?;
        let root = review.gate.workspace_root().to_path_buf();
        let paths = pending_paths(review);
        state.judge.remove_saved_review(review_id)?;
        inner.reviews.remove(review_id);
        (root, paths)
    };
    state.judge.emit(JudgeEvent::ReviewClosed {
        review_id: review_id.to_string(),
        status: ReviewStatus::Rejected,
    });
    refresh_views_from_workspace(state, &root, paths);
    Ok(())
}

/// The files of a review not accepted yet.
fn pending_paths(review: &Review) -> Vec<String> {
    review
        .change
        .files
        .iter()
        .filter(|file| !review.accepted.contains(&file.path))
        .map(|file| file.path.clone())
        .collect()
}

/// `✕` on one file: nothing of it is applied and it leaves the review. The review closes once
/// every file left in it is accepted (Accepted if any was, Rejected otherwise).
pub(crate) fn reject_file(
    state: &DesktopAppState,
    review_id: &str,
    path: &str,
) -> Result<(), String> {
    let root = state
        .judge
        .lock()?
        .reviews
        .get(review_id)
        .map(|review| review.gate.workspace_root().to_path_buf());
    let closed = {
        let mut inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get_mut(review_id)
            .filter(|review| review.status == ReviewStatus::Pending)
            .ok_or("This review is closed")?;
        if review.accepted.contains(path) {
            return Err("This file is already accepted".into());
        }
        let before = review.change.files.len();
        review.change.files.retain(|file| file.path != path);
        if review.change.files.len() == before {
            return Err("This file is not part of the review".into());
        }
        if review.accepted.len() == review.change.files.len() {
            let status = if review.accepted.is_empty() {
                ReviewStatus::Rejected
            } else {
                ReviewStatus::Accepted
            };
            inner.reviews.remove(review_id);
            state.judge.remove_saved_review(review_id)?;
            Some(status)
        } else {
            state.judge.persist_review(review)?;
            None
        }
    };
    if let Some(status) = closed {
        state.judge.emit(JudgeEvent::ReviewClosed {
            review_id: review_id.to_string(),
            status,
        });
    }
    if let Some(root) = root {
        refresh_views_from_workspace(state, &root, vec![path.to_string()]);
    }
    Ok(())
}

/// Sends the user's request and the evidence to the agent; its next turn is a new change.
pub(crate) fn request_adjustment(
    state: &DesktopAppState,
    review_id: &str,
    note: &str,
    prompt: &dyn Fn(u32, String) -> Result<(), String>,
) -> Result<(), String> {
    if note.trim().is_empty() || note.len() > 8 * 1024 {
        return Err("Describe the adjustment (8 KiB at most)".into());
    }
    let (agent_id, text) = {
        let inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get(review_id)
            .ok_or("This review is closed")?;
        if review.agent_id == 0 {
            return Err(
                "The original agent session ended. Ask for the adjustment in the chat.".into(),
            );
        }
        (review.agent_id, adjustment_prompt(note, &review.change))
    };
    prompt(agent_id, text)?;
    let closed = {
        let mut inner = state.judge.lock()?;
        state.judge.remove_saved_review(review_id)?;
        inner.reviews.remove(review_id).map(|review| {
            (
                review.gate.workspace_root().to_path_buf(),
                pending_paths(&review),
            )
        })
    };
    state.judge.emit(JudgeEvent::ReviewClosed {
        review_id: review_id.to_string(),
        status: ReviewStatus::Adjusting,
    });
    if let Some((root, paths)) = closed {
        refresh_views_from_workspace(state, &root, paths);
    }
    Ok(())
}

pub(crate) fn decorations(session: &host_core::DocumentSession) -> Vec<StateDecoration> {
    let rope = session.rope();
    session
        .validation_ranges()
        .iter()
        .map(|range| {
            let line = |offset: u32| {
                let offset = (offset as usize).min(rope.len_bytes());
                rope.byte_to_line(offset) as u32 + 1
            };
            let end = range
                .span_utf8
                .end
                .as_u32()
                .saturating_sub(1)
                .max(range.span_utf8.start.as_u32());
            StateDecoration {
                from_line: line(range.span_utf8.start.as_u32()),
                to_line: line(end),
                state: range.state,
                snapshot_hash: session.content_blake3_hash().to_string(),
            }
        })
        .collect()
}

pub(crate) fn document_states(
    state: &DesktopAppState,
    document_id: &str,
    session_generation: u32,
) -> Result<Vec<StateDecoration>, String> {
    let bridge = state.bridge.lock().map_err(|_| "document lock poisoned")?;
    let session = bridge
        .document_service()
        .session(document_id, session_generation)
        .map_err(|e| e.to_string())?;
    Ok(decorations(session))
}

/// A save verifies the stale ranges of the document at once.
pub(crate) fn document_saved(state: &DesktopAppState, document_id: &str) {
    if let Ok(mut inner) = state.judge.lock() {
        inner.reverifier.note_save(document_id, Instant::now());
    }
    state.judge.wake.notify_all();
}

/// Verifies the stale documents whose idle time ran out. Returns when the next one is due.
pub(crate) fn reverify_due(state: &DesktopAppState, now: Instant) -> Option<Instant> {
    let due = state.judge.lock().ok()?.reverifier.take_due(now);
    for document_id in due {
        let targets: Vec<(u32, WorkspaceTrustGate, String)> = state
            .judge
            .lock()
            .map(|inner| {
                inner
                    .stale
                    .iter()
                    .filter(|((id, _), _)| *id == document_id)
                    .map(|((_, generation), stale)| {
                        (*generation, stale.gate.clone(), stale.path.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (generation, gate, path) in targets {
            if let Err(error) = reverify(state, &document_id, generation, &gate, &path) {
                tracing::warn!(%error, document_id, "re-verification failed");
            }
        }
    }
    state.judge.lock().ok()?.reverifier.next_due()
}

fn reverify(
    state: &DesktopAppState,
    document_id: &str,
    generation: u32,
    gate: &WorkspaceTrustGate,
    path: &str,
) -> Result<(), String> {
    let root = gate.workspace_root().to_path_buf();
    let (text, spans, hash) = {
        let bridge = state.bridge.lock().map_err(|_| "document lock poisoned")?;
        let session = bridge
            .document_service()
            .session(document_id, generation)
            .map_err(|e| e.to_string())?;
        let spans: Vec<_> = session
            .validation_ranges()
            .iter()
            .filter(|range| range.state == HiloValidationState::StaleOrange)
            .map(|range| range.span_utf8)
            .collect();
        if spans.is_empty() {
            return Ok(());
        }
        (
            session.text(),
            spans,
            session.content_blake3_hash().to_string(),
        )
    };
    let (_, mut buffers) = workspace_texts(state, &root, &[])?;
    buffers.remove(path);
    let impacted = state
        .context_engine
        .lock()
        .ok()
        .and_then(|engine| {
            engine.as_ref().map(|engine| {
                impacted_tests(
                    engine.impact_analyzer(),
                    &[(path, text.as_str(), spans.clone())],
                )
            })
        })
        .unwrap_or_default();
    let run = {
        let mut inner = state.judge.lock()?;
        inner.next_id += 1;
        inner.next_id
    };
    let checkpoint_task = format!("reverify-{}-{run}", super::agent::session_start_now());
    let files = BTreeMap::from([(path.to_string(), text)]);
    let outcome = pipeline(state, gate)?
        .evaluate(
            &Verification {
                checkpoint_task: &checkpoint_task,
                task_id: &checkpoint_task,
                files: &files,
                buffers: &buffers,
                impacted_tests: &impacted,
            },
            &mut |_| {},
        )
        .map_err(|e| e.to_string())?;
    let mut bridge = state.bridge.lock().map_err(|_| "document lock poisoned")?;
    let session = bridge
        .documents_mut()
        .session_mut(document_id, generation)
        .map_err(|e| e.to_string())?;
    // Dropped if the document changed while the Judge ran: the ranges stay stale.
    let Some(ranges) = reverified_ranges(
        session.validation_ranges(),
        &outcome.evidence.evidence,
        path,
        &hash,
    )
    .filter(|_| session.content_blake3_hash() == hash) else {
        return Ok(());
    };
    session
        .set_validation_ranges(ranges)
        .map_err(|e| e.to_string())?;
    let decorations = decorations(session);
    drop(bridge);
    state.judge.emit(JudgeEvent::States {
        document_id: document_id.to_string(),
        session_generation: generation,
        content_hash: hash,
        decorations,
    });
    Ok(())
}

/// Runs the re-verifications as they fall due, for the life of the app.
pub(crate) fn reverify_loop(state: &DesktopAppState) {
    loop {
        reverify_due(state, Instant::now());
        let Ok(inner) = state.judge.inner.lock() else {
            return;
        };
        // Read under the lock that every `note_*` takes: a wake-up cannot be missed.
        let wait = inner
            .reverifier
            .next_due()
            .map_or(Duration::from_secs(3600), |at| {
                at.saturating_duration_since(Instant::now())
            });
        let _ = state.judge.wake.wait_timeout(inner, wait);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::documents::apply_transaction;
    use crate::commands::workspace::load_workspace;
    use crate::state::test_state;
    use host_core::{
        encode_editor_transaction_ipc, EditorSelection, Evidence, EvidenceArtifact,
        ExecutedCommandRecord, PreviewRuntimeReport, QualityDiagnosticsSummary, TextChange,
        Utf16CodeUnitOffset, CONTRACT_SCHEMA_VERSION, TESTED_FILE_ARTIFACT_KIND,
    };

    const BASE: &str = "export function add(a: number, b: number): number {\n  return a + b;\n}\n";
    const PROPOSED: &str =
        "export function add(a: number, b: number): number {\n  return b + a;\n}\n";

    struct Setup {
        _dirs: (tempfile::TempDir, tempfile::TempDir),
        state: DesktopAppState,
        events: Arc<Mutex<Vec<JudgeEvent>>>,
    }

    /// A trusted workspace with `src/a.ts` open in the editor and a pending review of a change
    /// to it, verified `🟢` (the evidence is signed by this Host, as the pipeline signs it).
    fn setup() -> Setup {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("src")).unwrap();
        std::fs::write(workspace.path().join("src/a.ts"), BASE).unwrap();
        let state = test_state(data.path());
        load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        let gate = state.trust_gate.lock().unwrap().clone().unwrap();
        gate.grant().unwrap();
        let root = gate.workspace_root().to_path_buf();
        state
            .bridge
            .lock()
            .unwrap()
            .open_document_with_editor_text_binary("src/a.ts", 1, root.join("src/a.ts"), BASE)
            .unwrap();
        let changeset = changeset_from_proposals(
            "task-1",
            "task-1",
            0,
            &[FileProposal {
                path: "src/a.ts".into(),
                old_text: BASE.into(),
                new_text: PROPOSED.into(),
            }],
        )
        .unwrap();
        let compiled =
            AstChangeSetCompiler::compile_changeset(&changeset, |_| Some(Rope::from_str(BASE)))
                .unwrap();
        let digest = compiled.files[0].result_content_hash.clone();
        let evidence = Evidence {
            schema_version: CONTRACT_SCHEMA_VERSION,
            evidence_id: "e".into(),
            task_id: "task-1".into(),
            tested_snapshot_hash: digest.clone(),
            checkpoint_ref: "refs/hilo/checkpoints/task-1.1/1".into(),
            commands: vec![ExecutedCommandRecord {
                command: "node".into(),
                args: vec![],
                exit_code: 0,
                duration_ms: 1,
                impacted_tests_only: true,
            }],
            diagnostics: QualityDiagnosticsSummary::default(),
            preview_report: PreviewRuntimeReport {
                inspected_url: String::new(),
                console_error_count: 0,
                uncaught_exception_count: 0,
                failed_network_request_count: 0,
                crashed: false,
                dom_snapshot_hash: None,
            },
            artifacts: vec![EvidenceArtifact {
                name: "src/a.ts".into(),
                kind: TESTED_FILE_ARTIFACT_KIND.into(),
                digest_blake3: digest,
                byte_size: PROPOSED.len() as u32,
            }],
            verdict: HiloValidationState::ValidatedGreen,
        };
        let change = JudgedChange {
            review_id: "review-1".into(),
            changeset,
            files: vec![ReviewFile::from_compiled(BASE, &compiled.files[0])],
            evidence: state.judge.authority.sign_evidence(evidence).unwrap(),
            attempts: 1,
        };
        state.judge.lock().unwrap().reviews.insert(
            "review-1".into(),
            Review {
                agent_id: 7,
                chat: Some("chat-1".into()),
                gate,
                change,
                steps: Vec::new(),
                status: ReviewStatus::Pending,
                stopped: None,
                preview: None,
                accepted: BTreeSet::new(),
            },
        );
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        state
            .judge
            .set_sink(Arc::new(move |event| sink.lock().unwrap().push(event)));
        Setup {
            _dirs: (data, workspace),
            state,
            events,
        }
    }

    fn payload(base_revision: u32, changes: &[EditorChange], origin: TransactionOrigin) -> Vec<u8> {
        // CodeMirror's changes are in the coordinates of the text before the transaction;
        // host-core applies them one after another (the editor converts them the same way).
        let mut shift: i64 = 0;
        let changes = changes
            .iter()
            .map(|change| {
                let at = |offset: u32| Utf16CodeUnitOffset::new((i64::from(offset) + shift) as u32);
                let next = TextChange {
                    range_utf16: Utf16Span::new(at(change.from), at(change.to)),
                    range_utf8: None,
                    inserted_text: change.insert.clone(),
                };
                shift += change.insert.encode_utf16().count() as i64
                    - i64::from(change.to - change.from);
                next
            })
            .collect();
        encode_editor_transaction_ipc(&EditorTransaction {
            schema_version: CONTRACT_SCHEMA_VERSION,
            document_id: "src/a.ts".into(),
            session_generation: 1,
            base_revision,
            op_id: format!("op-{base_revision}"),
            changes,
            selection: EditorSelection::default(),
            origin,
            ime_composing: false,
        })
        .unwrap()
    }

    fn text(state: &DesktopAppState) -> String {
        state
            .bridge
            .lock()
            .unwrap()
            .document_service()
            .session("src/a.ts", 1)
            .unwrap()
            .text()
    }

    fn agent() -> TransactionOrigin {
        TransactionOrigin::Agent {
            task_id: "task-1".into(),
        }
    }

    #[test]
    fn pending_files_survive_restart_and_keep_manual_review_status() {
        let setup = setup();
        let data = setup._dirs.0.path();
        let workspace = setup._dirs.1.path();
        {
            let mut inner = setup.state.judge.lock().unwrap();
            let review = inner.reviews.get_mut("review-1").unwrap();
            let mut accepted = review.change.files[0].clone();
            accepted.path = "src/b.ts".into();
            review.accepted.insert(accepted.path.clone());
            review.change.files.push(accepted);
            setup.state.judge.persist_review(review).unwrap();
        }

        let restored = test_state(data);
        load_workspace(&restored, workspace.to_str().unwrap()).unwrap();
        let root = workspace.canonicalize().unwrap();
        restored
            .bridge
            .lock()
            .unwrap()
            .open_document_with_editor_text_binary("src/a.ts", 1, root.join("src/a.ts"), BASE)
            .unwrap();
        let summaries = reviews(&restored).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].files.len(), 1);
        assert_eq!(summaries[0].files[0].proposed_text, PROPOSED);
        assert_eq!(summaries[0].verdict, HiloValidationState::ReviewYellow);
        assert!(matches!(
            plan_accept_into(&restored, "review-1", "src/a.ts", "src/a.ts", 1).unwrap(),
            AcceptResponse::Apply {
                state: HiloValidationState::ReviewYellow,
                ..
            }
        ));
        assert!(
            request_adjustment(&restored, "review-1", "adjust", &|_, _| {
                panic!("a restored review must not target a reused agent ID")
            })
            .is_err()
        );
        reject(&restored, "review-1").unwrap();
        assert!(reviews(&test_state(data)).unwrap().is_empty());
    }

    /// The edit the agent of `agent_id` would send after reading `old_text`.
    fn edit(old_text: &str, new_text: &str) -> ProposedEdit {
        ProposedEdit {
            id: "call".into(),
            path: "src/a.ts".into(),
            base_content_hash: blake3::hash(old_text.as_bytes()).to_hex().to_string(),
            old_text: old_text.into(),
            new_text: new_text.into(),
        }
    }

    fn other_chat_review(setup: &Setup, proposed: &str) -> Review {
        let inner = setup.state.judge.lock().unwrap();
        let first = &inner.reviews["review-1"];
        let mut change = first.change.clone();
        change.review_id = "review-2".into();
        change.files[0].proposed_text = proposed.into();
        Review {
            agent_id: 9,
            chat: Some("chat-2".into()),
            gate: first.gate.clone(),
            change,
            steps: Vec::new(),
            status: ReviewStatus::Pending,
            stopped: None,
            preview: None,
            accepted: BTreeSet::new(),
        }
    }

    #[test]
    fn a_chat_agent_reads_and_builds_on_its_pending_change_until_it_is_rejected() {
        let setup = setup();
        let copy = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(copy.path().join("src")).unwrap();
        std::fs::write(copy.path().join("src/a.ts"), BASE).unwrap();
        let view = || std::fs::read_to_string(copy.path().join("src/a.ts")).unwrap();

        // A new session of the chat finds its pending change in its copy of the project.
        register_agent_chat(
            &setup.state,
            11,
            Some("chat-1".into()),
            Some(copy.path().into()),
        );
        assert_eq!(view(), PROPOSED);
        assert_eq!(
            pending_text(&setup.state, 11, "src/a.ts").as_deref(),
            Some(PROPOSED)
        );
        // Another chat still sees the workspace file.
        register_agent_chat(&setup.state, 12, Some("chat-2".into()), None);
        assert_eq!(pending_text(&setup.state, 12, "src/a.ts"), None);

        // Building on it: the proposal is the whole change from the workspace file.
        let next = PROPOSED.replace("function add", "function sum");
        record_proposal(&setup.state, 11, &edit(PROPOSED, &next));
        {
            let inner = setup.state.judge.lock().unwrap();
            let recorded = &inner.cycles[&11].proposals["src/a.ts"];
            assert_eq!(recorded.old_text, BASE);
            assert_eq!(recorded.new_text, next);
        }
        assert_eq!(view(), next);
        assert_eq!(
            pending_text(&setup.state, 11, "src/a.ts").as_deref(),
            Some(next.as_str())
        );

        // Once its turn is reviewed, the new change takes the file over: one row per file.
        let newer = {
            let mut inner = setup.state.judge.lock().unwrap();
            inner.cycles.get_mut(&11).unwrap().proposals.clear();
            let first = &inner.reviews["review-1"];
            let mut change = first.change.clone();
            change.review_id = "review-3".into();
            change.files[0].proposed_text = next.clone();
            Review {
                agent_id: 11,
                chat: Some("chat-1".into()),
                gate: first.gate.clone(),
                change,
                steps: Vec::new(),
                status: ReviewStatus::Pending,
                stopped: None,
                preview: None,
                accepted: BTreeSet::new(),
            }
        };
        let (updated, closed) = {
            let mut inner = setup.state.judge.lock().unwrap();
            let result = supersede(&setup.state, &mut inner, &newer);
            inner.reviews.insert("review-3".into(), newer);
            result
        };
        assert!(updated.is_empty());
        assert_eq!(
            closed,
            vec![("review-1".to_string(), ReviewStatus::Superseded)]
        );

        // Rejected: the agent's copy goes back to the workspace text.
        reject(&setup.state, "review-3").unwrap();
        assert_eq!(view(), BASE);
        assert_eq!(pending_text(&setup.state, 11, "src/a.ts"), None);
    }

    #[test]
    fn another_chats_change_is_redrawn_on_the_text_the_user_accepted() {
        let setup = setup();
        // Two changes far apart in the same file: the user accepts one, the other is rebased.
        let filler: String = (0..8).map(|i| format!("const c{i} = {i};\n")).collect();
        let base = format!("{BASE}{filler}export const last = 1;\n");
        let accepted = base.replace("a + b", "b + a");
        let theirs = base.replace("last = 1", "last = 2");
        let mut review = other_chat_review(&setup, &theirs);
        review.change.files[0].base_text = base.clone();
        let updated = {
            let mut inner = setup.state.judge.lock().unwrap();
            inner.reviews.insert("review-2".into(), review);
            rebase_others(&setup.state, &mut inner, "review-1", "src/a.ts", &accepted)
        };
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].files[0].base_text, accepted);
        assert_eq!(
            updated[0].files[0].proposed_text,
            accepted.replace("last = 1", "last = 2")
        );
        assert_eq!(updated[0].chat_id.as_deref(), Some("chat-2"));
        // A change that no longer applies keeps its diff (accepting it reports the conflict).
        let unchanged = {
            let mut inner = setup.state.judge.lock().unwrap();
            rebase_others(
                &setup.state,
                &mut inner,
                "review-1",
                "src/a.ts",
                "nothing alike\n",
            )
        };
        assert!(unchanged.is_empty());
    }

    #[test]
    fn rejecting_one_file_keeps_the_others_and_the_last_decision_closes_the_review() {
        let setup = setup();
        {
            let mut inner = setup.state.judge.lock().unwrap();
            let review = inner.reviews.get_mut("review-1").unwrap();
            let mut other = review.change.files[0].clone();
            other.path = "src/b.ts".into();
            review.accepted.insert(other.path.clone());
            review.change.files.push(other);
        }
        assert!(reject_file(&setup.state, "review-1", "src/b.ts").is_err());
        assert!(reject_file(&setup.state, "review-1", "src/missing.ts").is_err());
        reject_file(&setup.state, "review-1", "src/a.ts").unwrap();
        assert!(setup.state.judge.lock().unwrap().reviews.is_empty());
        let events = setup.events.lock().unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            JudgeEvent::ReviewClosed {
                status: ReviewStatus::Accepted,
                ..
            }
        )));
        drop(events);
        assert!(reject_file(&setup.state, "review-1", "src/a.ts").is_err());
    }

    #[test]
    fn an_agent_edit_without_an_accepted_review_never_reaches_the_document() {
        let setup = setup();
        let forged = [EditorChange {
            from: 0,
            to: 0,
            insert: "// injected\n".into(),
        }];
        let error = apply_transaction(&setup.state, &payload(0, &forged, agent())).unwrap_err();
        assert!(error.contains("accepted Judge review"), "{error}");
        assert_eq!(text(&setup.state), BASE);
    }

    #[test]
    fn an_accept_applies_only_the_planned_content_and_marks_it_validated() {
        let setup = setup();
        let AcceptResponse::Apply {
            changes,
            base_revision,
            state: planned,
            ..
        } = plan_accept_into(&setup.state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap()
        else {
            panic!("no conflict expected")
        };
        assert_eq!(planned, HiloValidationState::ValidatedGreen);

        // The webview changing what it was told to dispatch is refused, and spends the plan.
        let mut tampered = changes.clone();
        tampered[0].insert.push_str("// extra\n");
        assert!(
            apply_transaction(&setup.state, &payload(base_revision, &tampered, agent())).is_err()
        );
        assert_eq!(text(&setup.state), BASE);
        assert!(
            apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).is_err()
        );

        let AcceptResponse::Apply {
            changes,
            base_revision,
            ..
        } = plan_accept_into(&setup.state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap()
        else {
            panic!()
        };
        apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).unwrap();
        assert_eq!(text(&setup.state), PROPOSED);
        let states = document_states(&setup.state, "src/a.ts", 1).unwrap();
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].state, HiloValidationState::ValidatedGreen);
        assert_eq!((states[0].from_line, states[0].to_line), (1, 3));
        assert!(
            review(&setup.state, "review-1").is_err(),
            "the review is closed"
        );
        let events = setup.events.lock().unwrap();
        assert!(events
            .iter()
            .any(|event| matches!(event, JudgeEvent::States { .. })));
        assert!(events.iter().any(|event| matches!(
            event,
            JudgeEvent::ReviewClosed {
                status: ReviewStatus::Accepted,
                ..
            }
        )));
    }

    #[test]
    fn a_user_edit_of_the_target_turns_the_accept_into_a_conflict() {
        let setup = setup();
        let start = BASE.find("a + b").unwrap() as u32;
        let user = [EditorChange {
            from: start,
            to: start + 5,
            insert: "a + b + 0".into(),
        }];
        apply_transaction(&setup.state, &payload(0, &user, TransactionOrigin::User)).unwrap();
        let edited = text(&setup.state);
        match plan_accept_into(&setup.state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap() {
            AcceptResponse::Conflict {
                base_text,
                current_text,
                proposed_text,
                ..
            } => {
                assert_eq!(base_text, BASE);
                assert_eq!(current_text, edited);
                assert_eq!(proposed_text, PROPOSED);
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert_eq!(text(&setup.state), edited);
        // A review stays open after a conflict: the user can still reject it or ask again.
        assert!(review(&setup.state, "review-1").is_ok());
        reject(&setup.state, "review-1").unwrap();
        assert!(review(&setup.state, "review-1").is_err());
    }
}
