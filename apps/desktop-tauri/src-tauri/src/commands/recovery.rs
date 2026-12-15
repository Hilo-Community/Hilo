//! Tauri Host commands for `LOT 14-D`: dormant `ProposedEdit` recovery, BLAKE3/Trust verification
//! before `LOT-015` Judge submission, and explicit `ToolBroker` reconciliation.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use host_core::{
    HiloValidationState, TaskSpec, TaskState, ToolArgValue, ToolCall, WorkspaceTrustGate,
};
use judge_orchestrator::acp::{ProposedEdit, WorkspaceText, MAX_FILE_BYTES};
use judge_orchestrator::broker::{
    ExecutionError, ExecutionReport, ReconcileRequest, ToolBroker, ToolExecutor,
};
use judge_orchestrator::budget::BudgetUsage;
use judge_orchestrator::judge::{AstChangeSetCompiler, JudgeProgress, JudgedChange, ReviewFile};
use judge_orchestrator::persistence::{
    DormantProposalStore, PersistedProposalSet, PersistenceError, RestoredProposalState,
    StaleBaseMismatchInfo,
};
use judge_orchestrator::policy::{HostAuthority, PolicyEngine};
use judge_orchestrator::{DurableIntentState, IntentOutcome, ReconciliationResolution};
use sandbox_runner::PathGuard;
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::commands::agent::{session_start_now, FORBIDDEN_PATHS};
use crate::commands::judge::{
    impacted, live_session, pipeline, register_restored_review, workspace_texts, JudgeEvent,
    ProposalCycleMeta,
};
use crate::state::DesktopAppState;

/// Combined recovery view surfaced to an Agent Panel on startup or workspace switch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySnapshotDto {
    pub proposals: Vec<PersistedProposalSet>,
    pub intents: Vec<ReconcilableIntentDto>,
}

/// Summary of one `ToolBroker` intent stuck in `RequiresReconciliation` after an abrupt stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcilableIntentDto {
    pub task_id: String,
    pub idempotency_key: String,
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    pub state: DurableIntentState,
    pub reserved_tokens: u64,
    pub reserved_cost_usd_micros: u64,
    pub reserved_cpu_ms: u64,
    pub reserved_tool_calls: u64,
    pub recorded_at_ms: u64,
}

/// Outcome of an explicit user click on "Verify with Judge" for a restored proposal set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum VerifyProposalResultDto {
    ReviewReady {
        review_id: String,
        verdict: HiloValidationState,
    },
    StaleBaseMismatch {
        set_id: String,
        mismatch: StaleBaseMismatchInfo,
    },
}

struct HostWorkspaceReader;

impl HostWorkspaceReader {
    fn read_text(state: &DesktopAppState, root: &Path, relative: &str) -> Result<String, String> {
        let candidate = root.join(relative);
        let bridge = state.bridge.lock().map_err(|_| "document lock poisoned")?;
        if let Some((_, _, text)) = live_session(&bridge, root, relative) {
            if text.len() > MAX_FILE_BYTES {
                return Err("file size limit".into());
            }
            return Ok(text);
        }
        drop(bridge);
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(err) => return Err(err.to_string()),
        }
        let resolved =
            PathGuard::verify_within_worktree(root, &candidate).map_err(|e| e.to_string())?;
        let mut text = String::new();
        std::fs::File::open(resolved)
            .map_err(|e| e.to_string())?
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if text.len() > MAX_FILE_BYTES {
            return Err("file size limit".into());
        }
        Ok(text)
    }
}

struct ScopedWorkspaceReader<'a> {
    state: &'a DesktopAppState,
    root: PathBuf,
}

impl WorkspaceText for ScopedWorkspaceReader<'_> {
    fn text(&self, relative_path: &str) -> Result<String, String> {
        HostWorkspaceReader::read_text(self.state, &self.root, relative_path)
    }
}

struct NoopReconcileExecutor;

impl ToolExecutor for NoopReconcileExecutor {
    fn estimate(&self, _spec: &TaskSpec, _call: &ToolCall) -> Result<BudgetUsage, ExecutionError> {
        Err(ExecutionError::NotStarted(
            "reconciliation broker never estimates or runs tools".into(),
        ))
    }

    fn execute(
        &self,
        _spec: &TaskSpec,
        _call: &ToolCall,
        _reserved: BudgetUsage,
    ) -> Result<ExecutionReport, ExecutionError> {
        Err(ExecutionError::NotStarted(
            "reconciliation broker never executes tools".into(),
        ))
    }
}

pub(crate) fn persist_cycle_proposals(
    state: &DesktopAppState,
    meta: &ProposalCycleMeta,
    edits: Vec<ProposedEdit>,
) -> Result<(), PersistenceError> {
    if edits.is_empty() {
        return Ok(());
    }
    let store = DormantProposalStore::open(state.dormant_proposals_dir(), &meta.workspace_root)?;
    let _ = store.save_dormant_set(
        meta.set_id.clone(),
        meta.conversation_id.clone(),
        meta.task_id.clone(),
        meta.installed_agent_id.clone(),
        edits,
        session_start_now(),
    )?;
    Ok(())
}

pub(crate) fn clear_cycle_proposals(state: &DesktopAppState, meta: &ProposalCycleMeta) {
    if let Ok(store) =
        DormantProposalStore::open(state.dormant_proposals_dir(), &meta.workspace_root)
    {
        let _ = store.dismiss_set(&meta.set_id, session_start_now());
    }
}

fn resolve_workspace_gate(
    state: &DesktopAppState,
    expected_workspace: Option<&str>,
) -> Result<WorkspaceTrustGate, String> {
    let target = expected_workspace
        .map(|raw| {
            let path = Path::new(raw);
            if !path.is_absolute() {
                return Err("Workspace path must be absolute".to_string());
            }
            path.canonicalize()
                .map_err(|_| "Workspace path is unavailable".to_string())
        })
        .transpose()?;
    let active = state.trust_gate();
    let resolved = match target {
        None => active.clone(),
        Some(root) => match active.as_ref().filter(|g| g.workspace_root() == root) {
            Some(gate) => Some(gate.clone()),
            None => match state
                .retained_gates
                .lock()
                .map_err(|_| "retained gates lock poisoned".to_string())?
                .get(&root)
                .cloned()
            {
                Some(gate) => Some(gate),
                None => WorkspaceTrustGate::open(state.trust_store_path(), &root).ok(),
            },
        },
    };
    resolved.ok_or_else(|| "Open this chat's workspace first".to_string())
}

pub(crate) fn recovery_snapshot(
    state: &DesktopAppState,
    expected_workspace: Option<&str>,
    conversation_id: Option<&str>,
) -> Result<RecoverySnapshotDto, String> {
    let Ok(gate) = resolve_workspace_gate(state, expected_workspace) else {
        return Ok(RecoverySnapshotDto {
            proposals: Vec::new(),
            intents: Vec::new(),
        });
    };
    let root = gate.workspace_root().to_path_buf();
    let root_str = root.to_string_lossy().into_owned();
    let store = DormantProposalStore::open(state.dormant_proposals_dir(), &root)
        .map_err(|e| e.to_string())?;
    let proposals = store
        .list()
        .into_iter()
        .filter(
            |set| match (conversation_id, set.conversation_id.as_deref()) {
                (Some(expected), Some(saved)) => expected == saved,
                _ => true,
            },
        )
        .collect();

    let repo = state.task_repository()?;
    let intents = repo
        .pending_reconciliations()
        .into_iter()
        .filter(|(task_id, _)| {
            repo.snapshot(task_id)
                .is_some_and(|snap| snap.spec.workspace_id == root_str)
        })
        .map(|(task_id, intent)| ReconcilableIntentDto {
            task_id,
            idempotency_key: intent.idempotency_key,
            request: intent.call.as_ref().and_then(|call| {
                if call.tool_name != "network_egress"
                    || !call.idempotency_key.starts_with("egress:")
                {
                    return None;
                }
                match call.validated_args.get("request") {
                    Some(ToolArgValue::Text(request)) => Some(request.clone()),
                    _ => None,
                }
            }),
            tool_name: intent.tool_name,
            state: intent.state,
            reserved_tokens: intent.reserved_budget.tokens,
            reserved_cost_usd_micros: intent.reserved_budget.cost_usd_micros,
            reserved_cpu_ms: intent.reserved_budget.cpu_ms,
            reserved_tool_calls: intent.reserved_budget.tool_calls,
            recorded_at_ms: intent.recorded_at,
        })
        .collect();

    Ok(RecoverySnapshotDto { proposals, intents })
}

pub(crate) fn verify_restored_proposal(
    state: &DesktopAppState,
    set_id: &str,
    expected_workspace: Option<&str>,
) -> Result<VerifyProposalResultDto, String> {
    let gate = resolve_workspace_gate(state, expected_workspace)?;
    let root = gate.workspace_root().to_path_buf();
    let store = DormantProposalStore::open(state.dormant_proposals_dir(), &root)
        .map_err(|e| e.to_string())?;
    let reader = ScopedWorkspaceReader {
        state,
        root: root.clone(),
    };
    let allowed = vec![".".to_string()];
    let forbidden: Vec<String> = FORBIDDEN_PATHS.iter().map(|s| (*s).to_string()).collect();
    let now = session_start_now();

    let verified = match store.prepare_for_judge(set_id, &gate, &reader, &allowed, &forbidden, now)
    {
        Ok(verified) => verified,
        Err(PersistenceError::StaleBaseMismatch {
            path,
            expected,
            actual,
            reason,
        }) => {
            let mismatch =
                store
                    .get(set_id)
                    .and_then(|s| s.mismatch)
                    .unwrap_or(StaleBaseMismatchInfo {
                        path,
                        expected_blake3: expected,
                        actual_blake3: actual,
                        reason,
                    });
            return Ok(VerifyProposalResultDto::StaleBaseMismatch {
                set_id: set_id.to_string(),
                mismatch,
            });
        }
        Err(error) => return Err(error.to_string()),
    };

    let (_, buffers) = workspace_texts(state, &root, &verified.changeset().affected_files)?;
    let compiled = AstChangeSetCompiler::compile_changeset(verified.changeset(), |path| {
        verified
            .base_texts()
            .get(path)
            .map(|t| host_core::ropey::Rope::from_str(t))
    })
    .map_err(|e| format!("The restored proposal no longer applies: {e}"))?;
    let impacted_list = impacted(state, &compiled);
    let judge_pipeline = pipeline(state, &gate)?;
    let outcome = judge_pipeline
        .evaluate_changeset(&compiled, 1, &buffers, &impacted_list, &mut |progress| {
            if let JudgeProgress::FirstVerdict {
                state: verdict,
                elapsed,
            } = progress
            {
                let _ = (verdict, elapsed);
            }
        })
        .map_err(|e| format!("The Judge could not verify the restored proposal: {e}"))?;

    let review_id = format!("review-restored-{}-{now}", verified.set_id());
    let change = JudgedChange {
        review_id: review_id.clone(),
        changeset: verified.changeset().clone(),
        files: compiled
            .files
            .iter()
            .map(|file| ReviewFile::from_compiled(&verified.base_texts()[&file.file_path], file))
            .collect(),
        evidence: outcome.evidence.clone(),
        attempts: 1,
    };
    let summary = register_restored_review(state, gate, change, outcome.steps, outcome.preview)?;
    let _ = store.dismiss_set(set_id, now);
    let _ = JudgeEvent::ReviewReady {
        review: summary.clone(),
    };
    Ok(VerifyProposalResultDto::ReviewReady {
        review_id,
        verdict: outcome.evidence.evidence.verdict,
    })
}

pub(crate) fn dismiss_restored_proposal(
    state: &DesktopAppState,
    set_id: &str,
    expected_workspace: Option<&str>,
) -> Result<RestoredProposalState, String> {
    let gate = resolve_workspace_gate(state, expected_workspace)?;
    let store = DormantProposalStore::open(state.dormant_proposals_dir(), gate.workspace_root())
        .map_err(|e| e.to_string())?;
    store
        .dismiss_set(set_id, session_start_now())
        .map_err(|e| e.to_string())
}

pub(crate) fn reconcile_broker_intent(
    state: &DesktopAppState,
    task_id: &str,
    idempotency_key: &str,
    resolution: ReconciliationResolution,
    expected_workspace: Option<&str>,
) -> Result<IntentOutcome, String> {
    let gate = resolve_workspace_gate(state, expected_workspace)?;
    let root_str = gate.workspace_root().to_string_lossy().into_owned();
    let repo = state.task_repository()?;
    let snap = repo
        .snapshot(task_id)
        .ok_or_else(|| format!("Unknown task {task_id}"))?;
    if snap.spec.workspace_id != root_str {
        return Err("Task does not belong to the active workspace".into());
    }
    let authority = Arc::new(HostAuthority::new().map_err(|e| e.to_string())?);
    let broker = ToolBroker::new(
        repo,
        PolicyEngine::new(authority),
        Arc::new(NoopReconcileExecutor),
        Arc::new(session_start_now),
    );
    let summary = match resolution {
        ReconciliationResolution::ReconciledCompleted => {
            "User reconciled interrupted intent as completed".to_string()
        }
        ReconciliationResolution::ReconciledAborted => {
            "User reconciled interrupted intent as aborted; reserved budget released".to_string()
        }
    };
    broker
        .reconcile_intent(
            ReconcileRequest {
                task_id,
                actor: "host-reconcile",
                idempotency_key,
                resolution,
                summary,
                after_all_settled: Some(TaskState::Cancelled),
            },
            session_start_now(),
        )
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_recovery_snapshot_command(
    app: tauri::AppHandle,
    expected_workspace: Option<String>,
    conversation_id: Option<String>,
) -> Result<RecoverySnapshotDto, String> {
    tauri::async_runtime::spawn_blocking(move || {
        recovery_snapshot(
            &app.state::<DesktopAppState>(),
            expected_workspace.as_deref(),
            conversation_id.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn agent_restored_proposal_verify_command(
    app: tauri::AppHandle,
    set_id: String,
    expected_workspace: Option<String>,
) -> Result<VerifyProposalResultDto, String> {
    tauri::async_runtime::spawn_blocking(move || {
        verify_restored_proposal(
            &app.state::<DesktopAppState>(),
            &set_id,
            expected_workspace.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn agent_restored_proposal_dismiss_command(
    app: tauri::AppHandle,
    set_id: String,
    expected_workspace: Option<String>,
) -> Result<RestoredProposalState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        dismiss_restored_proposal(
            &app.state::<DesktopAppState>(),
            &set_id,
            expected_workspace.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn agent_broker_reconcile_command(
    app: tauri::AppHandle,
    task_id: String,
    idempotency_key: String,
    resolution: ReconciliationResolution,
    expected_workspace: Option<String>,
) -> Result<IntentOutcome, String> {
    tauri::async_runtime::spawn_blocking(move || {
        reconcile_broker_intent(
            &app.state::<DesktopAppState>(),
            &task_id,
            &idempotency_key,
            resolution,
            expected_workspace.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::judge::reviews;
    use crate::commands::workspace::load_workspace;
    use crate::state::test_state;

    const DISK_TEXT: &str =
        "export function greet(): string {\n  return \"disk\";\n}\n\nexport function calc(x: number): number {\n  return x + 1;\n}\n";
    const UNSAVED_ROPE_TEXT: &str =
        "// unsaved user header\nexport function greet(): string {\n  return \"disk\";\n}\n\nexport function calc(x: number): number {\n  return x + 1;\n}\n";
    const PROPOSED_NEW_TEXT: &str =
        "// unsaved user header\nexport function greet(): string {\n  return \"disk\";\n}\n\nexport function calc(x: number): number {\n  return x * 2;\n}\n";

    #[test]
    fn lost_unsaved_rope_buffer_after_crash_triggers_stale_base_mismatch_in_desktop_host() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("src")).unwrap();
        std::fs::write(workspace.path().join("src/calc.ts"), DISK_TEXT).unwrap();

        // Run 1: user has an unsaved Rope edit at the top; agent proposes an edit at the bottom.
        {
            let state = test_state(data.path());
            load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
            let gate = state.trust_gate().unwrap();
            gate.grant().unwrap();
            let root = gate.workspace_root().to_path_buf();
            state
                .bridge
                .lock()
                .unwrap()
                .open_document_with_editor_text_binary(
                    "src/calc.ts",
                    1,
                    root.join("src/calc.ts"),
                    UNSAVED_ROPE_TEXT,
                )
                .unwrap();
            persist_cycle_proposals(
                &state,
                &ProposalCycleMeta {
                    set_id: "set-crash-1".into(),
                    conversation_id: Some("chat-1".into()),
                    task_id: "acp-1".into(),
                    installed_agent_id: "codex".into(),
                    workspace_root: root,
                },
                vec![ProposedEdit {
                    id: "edit-1".into(),
                    path: "src/calc.ts".into(),
                    base_content_hash: blake3::hash(UNSAVED_ROPE_TEXT.as_bytes())
                        .to_hex()
                        .to_string(),
                    old_text: UNSAVED_ROPE_TEXT.into(),
                    new_text: PROPOSED_NEW_TEXT.into(),
                }],
            )
            .unwrap();
            // Simulate abrupt crash before WAL flush: drop state without flushing unsaved buffer to disk.
        }

        // Run 2: fresh DesktopAppState; disk still has DISK_TEXT (missing the unsaved header).
        let restarted = test_state(data.path());
        load_workspace(&restarted, workspace.path().to_str().unwrap()).unwrap();
        restarted.trust_gate().unwrap().grant().unwrap();

        let snap = recovery_snapshot(&restarted, None, Some("chat-1")).unwrap();
        assert_eq!(snap.proposals.len(), 1);
        assert_eq!(
            snap.proposals[0].state,
            RestoredProposalState::DormantPending
        );
        assert!(reviews(&restarted).unwrap().is_empty());

        let result = verify_restored_proposal(&restarted, "set-crash-1", None).unwrap();
        assert!(matches!(
            result,
            VerifyProposalResultDto::StaleBaseMismatch { .. }
        ));
        assert!(reviews(&restarted).unwrap().is_empty());

        let snap_after = recovery_snapshot(&restarted, None, Some("chat-1")).unwrap();
        assert_eq!(
            snap_after.proposals[0].state,
            RestoredProposalState::StaleBaseMismatch
        );

        assert_eq!(
            dismiss_restored_proposal(&restarted, "set-crash-1", None).unwrap(),
            RestoredProposalState::Dismissed
        );
        assert!(recovery_snapshot(&restarted, None, Some("chat-1"))
            .unwrap()
            .proposals
            .is_empty());
    }

    #[test]
    fn lazy_boot_recovery_snapshot_works_before_load_workspace_and_stays_fail_closed_when_untrusted(
    ) {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("src")).unwrap();
        std::fs::write(workspace.path().join("src/calc.ts"), DISK_TEXT).unwrap();
        let canonical = workspace.path().canonicalize().unwrap();

        {
            let state = test_state(data.path());
            persist_cycle_proposals(
                &state,
                &ProposalCycleMeta {
                    set_id: "set-lazy-1".into(),
                    conversation_id: Some("chat-lazy".into()),
                    task_id: "acp-lazy".into(),
                    installed_agent_id: "codex".into(),
                    workspace_root: canonical.clone(),
                },
                vec![ProposedEdit {
                    id: "edit-lazy".into(),
                    path: "src/calc.ts".into(),
                    base_content_hash: blake3::hash(DISK_TEXT.as_bytes()).to_hex().to_string(),
                    old_text: DISK_TEXT.into(),
                    new_text: PROPOSED_NEW_TEXT.into(),
                }],
            )
            .unwrap();
        }

        // Fresh state before `load_workspace` has populated `state.trust_gate`.
        let cold_boot = test_state(data.path());
        let ws_str = workspace.path().to_str().unwrap();
        let snap = recovery_snapshot(&cold_boot, Some(ws_str), Some("chat-lazy")).unwrap();
        assert_eq!(snap.proposals.len(), 1);
        assert_eq!(
            snap.proposals[0].state,
            RestoredProposalState::DormantPending
        );

        // Verification is still blocked fail-closed because the workspace has not been trusted.
        assert!(verify_restored_proposal(&cold_boot, "set-lazy-1", Some(ws_str)).is_err());
    }
}
