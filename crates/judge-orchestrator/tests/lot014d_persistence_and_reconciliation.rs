//! LOT 14-D: Bounded encrypted/0600 `ProposedEdit` persistence, full-file BLAKE3 + Trust Gate
//! re-verification before `LOT-015` Judge submission, and `ToolBroker` `InFlight` reconciliation.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use host_core::{
    ropey::Rope, CheckpointManager, GatedCapability, HiloValidationState, TaskSpec, TaskState,
    ToolCall, ToolCapability, WorkspaceTrustGate,
};
use judge_orchestrator::{
    acp::{ProposedEdit, WorkspaceText},
    broker::{
        BrokerError, ExecutionError, ExecutionReport, ReconcileRequest, ToolBroker, ToolExecutor,
    },
    budget::BudgetUsage,
    judge::{apply_sequential, plan_accept, sequential_changes, JudgePipeline, VerificationPlan},
    persistence::{
        DormantProposalStore, PersistenceError, RestoredProposalState,
        MAX_WORKSPACE_PERSISTENCE_BYTES,
    },
    policy::{HostAuthority, PolicyEngine},
    DurableIntentState, IntentOutcome, ReconciliationResolution, TaskStateRepository,
};
use sandbox_runner::{native_sandbox, MemoryAuditSink, ResourceLimits};

struct LiveHostReader {
    files: Mutex<BTreeMap<String, String>>,
}

impl LiveHostReader {
    fn new(entries: &[(&str, &str)]) -> Self {
        Self {
            files: Mutex::new(
                entries
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect(),
            ),
        }
    }

    fn set(&self, path: &str, content: &str) {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_string(), content.to_string());
    }
}

impl WorkspaceText for LiveHostReader {
    fn text(&self, relative_path: &str) -> Result<String, String> {
        self.files
            .lock()
            .unwrap()
            .get(relative_path)
            .cloned()
            .ok_or_else(|| format!("missing {relative_path}"))
    }
}

fn build_judge_pipeline(
    workspace_root: &Path,
    data_dir: &Path,
    authority: Arc<HostAuthority>,
) -> JudgePipeline {
    let checkpoints =
        CheckpointManager::open_or_shadow(workspace_root, &data_dir.join("shadow-repos"))
            .expect("shadow checkpoint repository")
            .with_worktrees_dir(&data_dir.join("judge-worktrees"))
            .expect("judge worktrees dir");
    let runner =
        native_sandbox(Arc::new(MemoryAuditSink::default())).expect("native OS sandbox required");
    let plan = VerificationPlan {
        vitest: None,
        biome: None,
        typescript: None,
        full_suite: false,
        languages: Default::default(),
        read_only_paths: Vec::new(),
        limits: ResourceLimits::default(),
    };
    JudgePipeline::new(Arc::new(checkpoints), Arc::from(runner), authority, plan)
}

fn make_edit(id: &str, path: &str, old_text: &str, new_text: &str) -> ProposedEdit {
    ProposedEdit {
        id: id.into(),
        path: path.into(),
        base_content_hash: blake3::hash(old_text.as_bytes()).to_hex().to_string(),
        old_text: old_text.into(),
        new_text: new_text.into(),
    }
}

#[test]
fn abrupt_restart_restores_dormant_pending_enforces_at_rest_protection_and_trust_gate_then_judges()
{
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let other_workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();

    let base_code =
        "export function computeTotal(price: number, tax: number): number {\n  return price;\n}\n";
    let proposed_code =
        "export function computeTotal(price: number, tax: number): number {\n  return price + tax;\n}\n";
    std::fs::write(workspace.path().join("src/billing.ts"), base_code).unwrap();

    let store_base = data.path().join("dormant-proposals");
    assert_eq!(MAX_WORKSPACE_PERSISTENCE_BYTES, 16 * 1024 * 1024);

    // Phase 1: Agent records proposal before abrupt process stop.
    let store_file = {
        let store = DormantProposalStore::open(&store_base, workspace.path()).unwrap();
        let saved = store
            .save_dormant_set(
                "set-reboot-1",
                Some("chat-main".into()),
                "task-reboot-1",
                "codex",
                vec![make_edit(
                    "edit-1",
                    "src/billing.ts",
                    base_code,
                    proposed_code,
                )],
                1_000,
            )
            .unwrap();
        assert_eq!(saved.state, RestoredProposalState::DormantPending);
        store.file_path().to_path_buf()
    };

    // At-rest verification: HLPD header + OS protection (DPAPI on Windows, 0600 on Unix).
    let raw_bytes = std::fs::read(&store_file).unwrap();
    assert_eq!(&raw_bytes[0..4], b"HLPD");
    #[cfg(windows)]
    {
        assert_eq!(
            raw_bytes[6], 0x02,
            "Windows must use user-scoped DPAPI protection"
        );
        assert!(
            !raw_bytes
                .windows(b"return price + tax;".len())
                .any(|w| w == b"return price + tax;"),
            "DPAPI ciphertext on disk must never expose raw proposal source code"
        );
        // Transplanting the encrypted file into another workspace directory must fail DPAPI entropy check.
        let other_store = DormantProposalStore::open(&store_base, other_workspace.path()).unwrap();
        let other_path = other_store.file_path().to_path_buf();
        drop(other_store);
        std::fs::copy(&store_file, &other_path).unwrap();
        assert!(DormantProposalStore::open(&store_base, other_workspace.path()).is_err());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(raw_bytes[6], 0x01);
        let file_mode = std::fs::metadata(&store_file).unwrap().permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(store_file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        let _ = other_workspace;
    }

    // Phase 2: Host restarts. File on disk is untouched and proposal wakes up strictly DormantPending.
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("src/billing.ts")).unwrap(),
        base_code
    );
    let reopened = DormantProposalStore::open(&store_base, workspace.path()).unwrap();
    let listed = reopened.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, RestoredProposalState::DormantPending);

    // Barrier M4: Untrusted workspace MUST block Judge submission and keep proposal DormantPending.
    let gate = WorkspaceTrustGate::open(data.path().join("trust.json"), workspace.path()).unwrap();
    assert!(!gate.is_trusted());
    let reader = LiveHostReader::new(&[("src/billing.ts", base_code)]);
    let authority = Arc::new(HostAuthority::new().unwrap());
    let pipeline = build_judge_pipeline(workspace.path(), data.path(), Arc::clone(&authority));
    let allowed = vec![".".to_string()];
    let forbidden = vec![".git".to_string(), ".env".to_string()];

    let untrusted_err = reopened
        .verify_with_judge(
            "set-reboot-1",
            "review-untrusted",
            &gate,
            &reader,
            &allowed,
            &forbidden,
            &pipeline,
            &BTreeMap::new(),
            &[],
            2_000,
            &mut |_| {},
        )
        .expect_err("untrusted workspace must block restored proposal verification");
    assert!(
        matches!(untrusted_err, PersistenceError::UntrustedWorkspace(_)),
        "expected UntrustedWorkspace error, got {untrusted_err:?}"
    );
    assert_eq!(
        reopened.get("set-reboot-1").unwrap().state,
        RestoredProposalState::DormantPending
    );
    assert!(gate
        .authorize(GatedCapability::WorkspaceLocalBinary)
        .is_err());

    // User grants workspace trust and explicitly triggers Judge verification (LOT-015).
    gate.grant().unwrap();
    let (judged, outcome) = reopened
        .verify_with_judge(
            "set-reboot-1",
            "review-reboot-1",
            &gate,
            &reader,
            &allowed,
            &forbidden,
            &pipeline,
            &BTreeMap::new(),
            &[],
            3_000,
            &mut |_| {},
        )
        .expect("trusted matching proposal must pass through JudgePipeline");
    assert_eq!(outcome.verdict(), HiloValidationState::ReviewYellow);
    assert!(
        reopened.list().is_empty(),
        "dormant set is consumed once handed to the LOT-015 review queue"
    );
    // Still nothing written automatically before human Accept!
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("src/billing.ts")).unwrap(),
        base_code
    );

    // Human explicitly accepts via LOT-015 `plan_accept`.
    let live_rope = Rope::from_str(base_code);
    let plan = plan_accept(&authority, &judged, "src/billing.ts", &live_rope)
        .expect("human accept must plan cleanly");
    let applied = apply_sequential(&live_rope, &sequential_changes(&plan)).unwrap();
    assert_eq!(applied.to_string(), proposed_code);
}

#[test]
fn lost_unsaved_rope_buffer_or_disk_divergence_transitions_to_stale_base_mismatch_and_blocks_judge()
{
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();

    // Notice: the hunk at the bottom (`sub`) is IDENTICAL between disk_text and unsaved_rope_text!
    // Without the LOT 14-D full-file BLAKE3 guard, `SymbolSearchReplace` would silently compile and
    // apply the proposal on top of `disk_text`, losing the fact that the unsaved Rope base was lost.
    let disk_text = "export function header(): number {\n  return 1;\n}\n\nexport function sub(a: number, b: number): number {\n  return a + b;\n}\n";
    let unsaved_rope_text = "// unsaved Rope edit lost in crash\nexport function header(): number {\n  return 2;\n}\n\nexport function sub(a: number, b: number): number {\n  return a + b;\n}\n";
    let proposed_on_unsaved = "// unsaved Rope edit lost in crash\nexport function header(): number {\n  return 2;\n}\n\nexport function sub(a: number, b: number): number {\n  return a - b;\n}\n";
    std::fs::write(workspace.path().join("src/math.ts"), disk_text).unwrap();

    let store_base = data.path().join("dormant-proposals");
    {
        let store = DormantProposalStore::open(&store_base, workspace.path()).unwrap();
        store
            .save_dormant_set(
                "set-lost-rope",
                Some("chat-1".into()),
                "task-lost-rope",
                "codex",
                vec![make_edit(
                    "edit-sub",
                    "src/math.ts",
                    unsaved_rope_text,
                    proposed_on_unsaved,
                )],
                100,
            )
            .unwrap();
    }

    // Restart: unsaved Rope buffer was lost in the crash, so Host reader sees `disk_text`.
    let reopened = DormantProposalStore::open(&store_base, workspace.path()).unwrap();
    let gate = WorkspaceTrustGate::open(data.path().join("trust.json"), workspace.path()).unwrap();
    gate.grant().unwrap();
    let reader = LiveHostReader::new(&[("src/math.ts", disk_text)]);
    let authority = Arc::new(HostAuthority::new().unwrap());
    let pipeline = build_judge_pipeline(workspace.path(), data.path(), authority);
    let allowed = vec![".".to_string()];
    let forbidden = vec![".git".to_string()];

    // Barrier M1: BLAKE3 mismatch MUST transition to StaleBaseMismatch and refuse Judge evaluation.
    let err = reopened
        .verify_with_judge(
            "set-lost-rope",
            "review-should-not-exist",
            &gate,
            &reader,
            &allowed,
            &forbidden,
            &pipeline,
            &BTreeMap::new(),
            &[],
            200,
            &mut |_| {},
        )
        .expect_err("BLAKE3 base divergence must block Judge evaluation");
    assert!(
        matches!(err, PersistenceError::StaleBaseMismatch { .. }),
        "expected StaleBaseMismatch, got {err:?}"
    );

    let after = reopened.get("set-lost-rope").unwrap();
    assert_eq!(after.state, RestoredProposalState::StaleBaseMismatch);
    assert!(after.mismatch.is_some());

    // State persists across another restart and remains locked in StaleBaseMismatch even if
    // the buffer later changes back, until explicitly dismissed by the user.
    drop(reopened);
    let reopened_again = DormantProposalStore::open(&store_base, workspace.path()).unwrap();
    assert_eq!(
        reopened_again.get("set-lost-rope").unwrap().state,
        RestoredProposalState::StaleBaseMismatch
    );
    reader.set("src/math.ts", unsaved_rope_text);
    assert!(matches!(
        reopened_again.prepare_for_judge(
            "set-lost-rope",
            &gate,
            &reader,
            &allowed,
            &forbidden,
            300,
        ),
        Err(PersistenceError::StaleBaseMismatch { .. })
    ));
    assert_eq!(
        reopened_again.dismiss_set("set-lost-rope", 400).unwrap(),
        RestoredProposalState::Dismissed
    );
    assert!(reopened_again.list().is_empty());
}

#[test]
fn exceeding_disk_persistence_quota_is_rejected_without_corrupting_existing_store_file() {
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();
    std::fs::write(workspace.path().join("src/a.ts"), "const a = 1;\n").unwrap();

    let store_base = data.path().join("dormant-proposals");
    // Cap this workspace store to 4 KiB to deterministically exercise the exact quota boundary.
    let store = DormantProposalStore::open_with_quota(&store_base, workspace.path(), 4096).unwrap();
    store
        .save_dormant_set(
            "set-small",
            Some("chat-q".into()),
            "task-small",
            "codex",
            vec![make_edit(
                "e-small",
                "src/a.ts",
                "const a = 1;\n",
                "const a = 2;\n",
            )],
            10,
        )
        .unwrap();

    let store_path = store.file_path().to_path_buf();
    let intact_bytes = std::fs::read(&store_path).unwrap();
    assert!(intact_bytes.len() <= 4096);

    // Attempt to save a proposal batch that pushes the encrypted envelope past 4096 bytes.
    let large_new_text = format!("export const blob = {:?};\n", "x".repeat(8192));
    let err = store
        .save_dormant_set(
            "set-overflow",
            Some("chat-q".into()),
            "task-overflow",
            "codex",
            vec![make_edit(
                "e-big",
                "src/a.ts",
                "const a = 1;\n",
                &large_new_text,
            )],
            20,
        )
        .expect_err("write exceeding workspace quota must be rejected");
    assert!(
        matches!(err, PersistenceError::QuotaExceeded { .. }),
        "expected QuotaExceeded, got {err:?}"
    );

    // Existing file on disk must be byte-for-byte identical (zero partial write, zero corruption),
    // and no temporary file may remain behind.
    assert_eq!(std::fs::read(&store_path).unwrap(), intact_bytes);
    let entries: Vec<_> = std::fs::read_dir(store_path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["proposals.hpd".to_string()]);

    drop(store);
    let reopened =
        DormantProposalStore::open_with_quota(&store_base, workspace.path(), 4096).unwrap();
    let sets = reopened.list();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].set_id, "set-small");
}

struct CrashableExecutor {
    calls: AtomicUsize,
    crash_on_execute: bool,
    tokens_per_call: u64,
    cpu_ms_per_call: u64,
}

impl CrashableExecutor {
    fn new(crash_on_execute: bool, tokens_per_call: u64, cpu_ms_per_call: u64) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            crash_on_execute,
            tokens_per_call,
            cpu_ms_per_call,
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ToolExecutor for CrashableExecutor {
    fn estimate(&self, _spec: &TaskSpec, _call: &ToolCall) -> Result<BudgetUsage, ExecutionError> {
        Ok(BudgetUsage {
            tokens: self.tokens_per_call,
            cpu_ms: self.cpu_ms_per_call,
            tool_calls: 1,
            cost_usd_micros: 0,
        })
    }

    fn execute(
        &self,
        _spec: &TaskSpec,
        _call: &ToolCall,
        _reserved: BudgetUsage,
    ) -> Result<ExecutionReport, ExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            !self.crash_on_execute,
            "simulated abrupt crash while external tool call is InFlight"
        );
        Ok(ExecutionReport {
            outcome: IntentOutcome {
                succeeded: true,
                summary: "clean tool execution".into(),
            },
            actual: BudgetUsage {
                tokens: self.tokens_per_call,
                cpu_ms: self.cpu_ms_per_call,
                tool_calls: 1,
                cost_usd_micros: 0,
            },
            failure_signature: None,
        })
    }
}

#[test]
fn restart_closes_interrupted_codex_transfers_but_keeps_unknown_egress_for_review() {
    for keep_manual in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = common::spec();
        spec.policy.network_allowed = true;
        {
            let (repo, lease) = common::running(dir.path(), spec.clone());
            let repo = Arc::new(repo);
            let authority = Arc::new(HostAuthority::new().unwrap());
            let signed = authority.sign_task(spec).unwrap();
            let executor = Arc::new(CrashableExecutor::new(true, 0, 0));
            let broker = ToolBroker::new(
                Arc::clone(&repo),
                PolicyEngine::new(authority),
                executor,
                Arc::new(|| 10),
            );
            let destinations = [
                "POST https://chatgpt.com:443/backend-api/codex/responses",
                "POST https://auth.openai.com:443/oauth/token",
                "POST https://api.github.com:443/repos/example/example/releases",
            ];
            for (index, request) in destinations
                .iter()
                .take(2 + usize::from(keep_manual))
                .enumerate()
            {
                let mut call = common::call(
                    "network_egress",
                    ToolCapability::NetworkEgress,
                    &[("request", common::text(request))],
                );
                call.idempotency_key = format!("egress:1:{index}");
                let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    broker.execute(&lease, &signed, &call, &[], 10)
                }));
                assert!(crash.is_err());
            }
            if keep_manual {
                // Existing installations may already have flagged the intents for reconciliation.
                repo.transition(&lease, TaskState::NeedsReconciliation, "interrupted", 10)
                    .unwrap();
            }
        }

        for _ in 0..2 {
            let repo = TaskStateRepository::open(dir.path()).unwrap();
            let snap = repo.snapshot("task").unwrap();
            assert_eq!(snap.budget_spent.tool_calls, 2);
            assert_eq!(snap.pending_intents.len(), usize::from(keep_manual));
            assert!(!snap.resolved_intents["egress:1:0"].succeeded);
            assert!(!snap.resolved_intents["egress:1:1"].succeeded);
            assert_eq!(
                snap.durable_intents["egress:1:0"].reserved_budget,
                BudgetUsage::default()
            );
            assert!(snap.lease.is_none());
            if keep_manual {
                assert_eq!(snap.state, TaskState::NeedsReconciliation);
                assert_eq!(
                    repo.pending_reconciliations()[0].1.idempotency_key,
                    "egress:1:2"
                );
            } else {
                assert_eq!(snap.state, TaskState::Cancelled);
                assert!(repo.pending_reconciliations().is_empty());
            }
        }
    }
}

#[test]
fn in_flight_broker_intent_becomes_requires_reconciliation_never_auto_retries_and_releases_budget()
{
    // Part A: Crash -> RequiresReconciliation -> zero auto-retry (M2) -> ReconciledAborted releases full budget & lease (M3).
    let dir = tempfile::tempdir().unwrap();
    let mut task_spec = common::spec();
    task_spec.budget_limits.max_tokens = 100;
    task_spec.budget_limits.max_cpu_ms = 100;
    task_spec.budget_limits.max_tool_calls = 2;

    {
        let (repo, lease) = common::running(dir.path(), task_spec.clone());
        let repo = Arc::new(repo);
        let authority = Arc::new(HostAuthority::new().unwrap());
        let signed = authority.sign_task(task_spec.clone()).unwrap();
        let crashing_exec = Arc::new(CrashableExecutor::new(true, 60, 60));
        let broker = ToolBroker::new(
            Arc::clone(&repo),
            PolicyEngine::new(authority),
            Arc::clone(&crashing_exec) as Arc<dyn ToolExecutor>,
            Arc::new(|| 10),
        );
        let mut crashed_call = common::read();
        crashed_call.idempotency_key = "inflight-1".into();

        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            broker.execute(&lease, &signed, &crashed_call, &[], 10)
        }));
        assert!(crashed.is_err());
        assert_eq!(crashing_exec.call_count(), 1);
        // Before restart, the intent is recorded InFlight with its 60-token reservation on disk.
        let snap = repo.snapshot("task").unwrap();
        assert_eq!(
            snap.durable_intents["inflight-1"].state,
            DurableIntentState::InFlight
        );
        assert_eq!(
            snap.durable_intents["inflight-1"].reserved_budget.tokens,
            60
        );
    }

    // Host restarts: reopen repository and construct a fresh ToolBroker.
    let repo = Arc::new(TaskStateRepository::open(dir.path()).unwrap());
    let authority = Arc::new(HostAuthority::new().unwrap());
    let signed = authority.sign_task(task_spec.clone()).unwrap();
    let post_restart_exec = Arc::new(CrashableExecutor::new(false, 50, 50));
    let broker = ToolBroker::new(
        Arc::clone(&repo),
        PolicyEngine::new(Arc::clone(&authority)),
        Arc::clone(&post_restart_exec) as Arc<dyn ToolExecutor>,
        Arc::new(|| 20),
    );

    // Barrier M2: Zero automatic retry at startup; task is NeedsReconciliation and intent is RequiresReconciliation.
    assert_eq!(
        post_restart_exec.call_count(),
        0,
        "ToolBroker must NEVER automatically retry an InFlight intent on startup"
    );
    assert_eq!(broker.state("task"), Some(TaskState::NeedsReconciliation));
    let pending = broker.reconciliations();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, "task");
    assert_eq!(pending[0].1.idempotency_key, "inflight-1");
    assert_eq!(
        pending[0].1.state,
        DurableIntentState::RequiresReconciliation
    );
    assert_eq!(pending[0].1.reserved_budget.tokens, 60);

    // Explicit human reconciliation -> ReconciledAborted, resuming the task to `Running`.
    let aborted = broker
        .reconcile_intent(
            ReconcileRequest {
                task_id: "task",
                actor: "human-operator",
                idempotency_key: "inflight-1",
                resolution: ReconciliationResolution::ReconciledAborted,
                summary: "confirmed aborted after crash".into(),
                after_all_settled: Some(TaskState::Running),
            },
            25,
        )
        .unwrap();
    assert!(!aborted.succeeded);
    assert!(broker.reconciliations().is_empty());
    assert_eq!(post_restart_exec.call_count(), 0);

    let snap_after_abort = repo.snapshot("task").unwrap();
    assert_eq!(snap_after_abort.state, TaskState::Running);
    assert_eq!(
        snap_after_abort.lease, None,
        "reconciliation must release its lease cleanly"
    );
    assert_eq!(
        snap_after_abort.durable_intents["inflight-1"].state,
        DurableIntentState::ReconciledAborted
    );
    assert_eq!(snap_after_abort.budget_spent, BudgetUsage::default());

    // Barrier M3: Because the 60-token reservation and lease were released on ReconciledAborted,
    // a new worker can immediately acquire a lease at t=26 and spend the FULL 100-token budget
    // across two 50-token calls! If M3 leaks the 60-token reservation, the first call (60 + 50 > 100)
    // fails behaviorally with BudgetError::Exhausted.
    let fresh_lease = repo
        .acquire_lease(
            "task",
            "worker-after-reconcile",
            Duration::from_secs(30),
            26,
        )
        .expect("reconciliation lease must not block immediate worker takeover");
    for idx in 1..=2 {
        let mut next_call = common::read();
        next_call.idempotency_key = format!("fresh-{idx}");
        let out = broker
            .execute(&fresh_lease, &signed, &next_call, &[], 30 + idx)
            .expect(
                "full task budget must be available after ReconciledAborted released reservation",
            );
        assert!(out.succeeded);
    }
    assert_eq!(post_restart_exec.call_count(), 2);
    assert_eq!(repo.snapshot("task").unwrap().budget_spent.tokens, 100);
    assert_eq!(
        snap_after_abort.durable_intents["inflight-1"].reserved_budget,
        BudgetUsage::default()
    );

    // Part B: Symmetric check for `RequiresReconciliation -> ReconciledCompleted` (charges reserved budget & releases reservation).
    let dir_completed = tempfile::tempdir().unwrap();
    {
        let (repo_c, lease_c) = common::running(dir_completed.path(), task_spec.clone());
        let repo_c = Arc::new(repo_c);
        let auth_c = Arc::new(HostAuthority::new().unwrap());
        let signed_c = auth_c.sign_task(task_spec.clone()).unwrap();
        let exec_c = Arc::new(CrashableExecutor::new(true, 60, 60));
        let broker_c = ToolBroker::new(
            Arc::clone(&repo_c),
            PolicyEngine::new(auth_c),
            exec_c,
            Arc::new(|| 10),
        );
        let mut call_c = common::read();
        call_c.idempotency_key = "inflight-complete".into();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            broker_c.execute(&lease_c, &signed_c, &call_c, &[], 10)
        }));
    }
    let repo_c = Arc::new(TaskStateRepository::open(dir_completed.path()).unwrap());
    let auth_c = Arc::new(HostAuthority::new().unwrap());
    let signed_c = auth_c.sign_task(task_spec).unwrap();
    let exec_c = Arc::new(CrashableExecutor::new(false, 50, 50));
    let broker_c = ToolBroker::new(
        Arc::clone(&repo_c),
        PolicyEngine::new(auth_c),
        Arc::clone(&exec_c) as Arc<dyn ToolExecutor>,
        Arc::new(|| 20),
    );
    let completed = broker_c
        .reconcile_intent(
            ReconcileRequest {
                task_id: "task",
                actor: "human-operator",
                idempotency_key: "inflight-complete",
                resolution: ReconciliationResolution::ReconciledCompleted,
                summary: "confirmed completed externally".into(),
                after_all_settled: Some(TaskState::Running),
            },
            25,
        )
        .unwrap();
    assert!(completed.succeeded);
    let snap_c = repo_c.snapshot("task").unwrap();
    assert_eq!(
        snap_c.durable_intents["inflight-complete"].state,
        DurableIntentState::ReconciledCompleted
    );
    assert_eq!(
        snap_c.durable_intents["inflight-complete"].reserved_budget,
        BudgetUsage::default()
    );
    assert_eq!(snap_c.budget_spent.tokens, 60);
    // Only 40 tokens remain out of 100, so a 50-token call now exhausts budget as expected.
    let lease_c2 = repo_c
        .acquire_lease("task", "worker-2", Duration::from_secs(30), 26)
        .unwrap();
    let mut call_over = common::read();
    call_over.idempotency_key = "over-remaining".into();
    assert!(matches!(
        broker_c.execute(&lease_c2, &signed_c, &call_over, &[], 27),
        Err(BrokerError::Budget(
            judge_orchestrator::budget::BudgetError::Exhausted
        ))
    ));
}
