//! From an agent's proposals to a verified review: collecting them during its turn, then
//! compiling and verifying the change when the turn ends (with up to two corrections).

use super::*;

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
pub(super) fn supersede(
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
            || review.gate.workspace_root() != new_review.gate.workspace_root()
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

pub(super) fn evaluate(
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
        crate::commands::agent::session_start_now()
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
        terminal_patch: false,
        applied_on_disk: false,
        gate: gate.clone(),
        change,
        steps: outcome.steps,
        status: ReviewStatus::Pending,
        stopped,
        preview: outcome.preview,
        invalidated: false,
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
        terminal_patch: false,
        applied_on_disk: false,
        gate,
        change,
        steps,
        status: ReviewStatus::Pending,
        stopped: None,
        preview,
        invalidated: false,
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
pub(super) type Texts = BTreeMap<String, String>;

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
    let workspace = state.workspace();
    let engine = workspace.context_engine();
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
