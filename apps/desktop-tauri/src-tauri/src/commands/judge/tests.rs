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
const PROPOSED: &str = "export function add(a: number, b: number): number {\n  return b + a;\n}\n";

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
    let gate = state.trust_gate().unwrap();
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
            terminal_patch: false,
            applied_on_disk: false,
            gate,
            change,
            steps: Vec::new(),
            status: ReviewStatus::Pending,
            stopped: None,
            preview: None,
            invalidated: false,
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
            shift +=
                change.insert.encode_utf16().count() as i64 - i64::from(change.to - change.from);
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
        terminal_patch: false,
        applied_on_disk: false,
        gate: first.gate.clone(),
        change,
        steps: Vec::new(),
        status: ReviewStatus::Pending,
        stopped: None,
        preview: None,
        invalidated: false,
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
        &setup.state.workspace_root().unwrap(),
        Some("chat-1".into()),
        Some(copy.path().into()),
    );
    assert_eq!(view(), PROPOSED);
    assert_eq!(
        pending_text(&setup.state, 11, "src/a.ts").as_deref(),
        Some(PROPOSED)
    );
    // Another chat still sees the workspace file.
    register_agent_chat(
        &setup.state,
        12,
        &setup.state.workspace_root().unwrap(),
        Some("chat-2".into()),
        None,
    );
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
            terminal_patch: false,
            applied_on_disk: false,
            gate: first.gate.clone(),
            change,
            steps: Vec::new(),
            status: ReviewStatus::Pending,
            stopped: None,
            preview: None,
            invalidated: false,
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
    let other = setup();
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
        let mut foreign = other_chat_review(&other, &theirs);
        foreign.change.files[0].base_text = base.clone();
        foreign.change.review_id = "foreign".into();
        inner.reviews.insert("foreign".into(), foreign);
        inner.reviews.insert("review-2".into(), review);
        rebase_others(&setup.state, &mut inner, "review-1", "src/a.ts", &accepted)
    };
    assert_eq!(updated.len(), 1);
    assert_eq!(
        setup.state.judge.lock().unwrap().reviews["foreign"]
            .change
            .files[0]
            .base_text,
        base
    );
    assert_eq!(updated[0].verdict, HiloValidationState::StaleOrange);
    assert!(updated[0].symbol_anchors["src/a.ts"].contains("add"));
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
    assert!(apply_transaction(&setup.state, &payload(base_revision, &tampered, agent())).is_err());
    assert_eq!(text(&setup.state), BASE);
    assert!(apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).is_err());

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

#[test]
fn a_pending_review_can_be_accepted_after_reopening_the_same_trusted_workspace() {
    let setup = setup();
    let state = &setup.state;
    let root = state.workspace_root().unwrap();
    let original_gate = state.trust_gate().unwrap();
    let other = tempfile::tempdir().unwrap();
    let accept = || plan_accept_into(state, "review-1", "src/a.ts", "src/a.ts", 1);
    let AcceptResponse::Apply {
        changes,
        base_revision,
        ..
    } = accept().unwrap()
    else {
        panic!("no conflict expected");
    };

    load_workspace(state, other.path().to_str().unwrap()).unwrap();
    assert!(accept().is_err());
    assert!(apply_transaction(state, &payload(base_revision, &changes, agent())).is_err());
    assert_eq!(text(state), BASE);
    assert!(!original_gate.is_trusted());

    load_workspace(state, root.to_str().unwrap()).unwrap();
    let AcceptResponse::Apply {
        changes,
        base_revision,
        ..
    } = accept().unwrap()
    else {
        panic!("no conflict expected");
    };
    apply_transaction(state, &payload(base_revision, &changes, agent())).unwrap();
    assert_eq!(text(state), PROPOSED);
}

#[test]
fn publishing_requires_accepted_saved_and_unchanged_judge_content() {
    let setup = setup();
    let state = &setup.state;
    let root = state.workspace_root().unwrap();
    assert!(publish_evidence(state, &root).is_err());
    let AcceptResponse::Apply {
        changes,
        base_revision,
        ..
    } = plan_accept_into(state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap()
    else {
        panic!()
    };
    apply_transaction(state, &payload(base_revision, &changes, agent())).unwrap();
    assert!(publish_evidence(state, &root).is_err());
    crate::commands::documents::save_document(state, "src/a.ts", 1).unwrap();
    assert_eq!(publish_evidence(state, &root).unwrap().task_id, "task-1");
    std::fs::write(root.join("src/a.ts"), BASE).unwrap();
    assert!(publish_evidence(state, &root).is_err());
}

#[test]
fn conflicting_acceptance_revokes_existing_plans_and_prevents_reusing_green_evidence() {
    let setup = setup();
    let peer = other_chat_review(&setup, PROPOSED);
    setup
        .state
        .judge
        .lock()
        .unwrap()
        .reviews
        .insert("review-2".into(), peer);
    let plan = || plan_accept_into(&setup.state, "review-2", "src/a.ts", "src/a.ts", 1).unwrap();
    let AcceptResponse::Apply {
        base_revision,
        changes,
        state,
        ..
    } = plan()
    else {
        panic!("expected an initial plan");
    };
    assert_eq!(state, HiloValidationState::ValidatedGreen);
    {
        let mut inner = setup.state.judge.lock().unwrap();
        let updates = rebase_others(
            &setup.state,
            &mut inner,
            "review-1",
            "src/a.ts",
            "unrelated replacement\n",
        );
        assert_eq!(updates[0].verdict, HiloValidationState::StaleOrange);
        assert!(inner.accepts.is_empty());
    }
    assert!(apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).is_err());
    // Even if the editor is back at its original text the old signature is insufficient.
    let AcceptResponse::Apply { state, .. } = plan() else {
        panic!("expected a new plan");
    };
    assert_eq!(state, HiloValidationState::StaleOrange);
    apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).unwrap();
    assert!(setup.state.judge.lock().unwrap().accepted_builds.is_empty());
}

#[test]
fn terminal_applied_on_disk_review_accepts_clean_stale_tab_and_post_turn_disk_format_but_protects_unsaved_user_edits(
) {
    // 1. Clean open tab still holding an intermediate clean snapshot while disk has `PROPOSED`.
    {
        let setup = setup();
        let root = setup.state.workspace_root().unwrap();
        let intermediate = "// earlier clean snapshot\n";
        std::fs::write(root.join("src/a.ts"), intermediate).unwrap();
        setup
            .state
            .bridge
            .lock()
            .unwrap()
            .open_document_with_editor_text_binary(
                "src/a.ts",
                1,
                root.join("src/a.ts"),
                intermediate,
            )
            .unwrap();
        // Terminal agent subsequently wrote `PROPOSED` directly onto disk.
        std::fs::write(root.join("src/a.ts"), PROPOSED).unwrap();
        setup
            .state
            .judge
            .lock()
            .unwrap()
            .reviews
            .get_mut("review-1")
            .unwrap()
            .applied_on_disk = true;

        let AcceptResponse::Apply {
            base_revision,
            changes,
            state,
            ..
        } = plan_accept_into(&setup.state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap()
        else {
            panic!("clean open tab must sync to disk PROPOSED without false user conflict");
        };
        assert_eq!(state, HiloValidationState::ValidatedGreen);
        apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).unwrap();
        assert_eq!(text(&setup.state), PROPOSED);
        assert!(!setup
            .state
            .bridge
            .lock()
            .unwrap()
            .document_service()
            .session("src/a.ts", 1)
            .unwrap()
            .has_unsaved_changes());
    }

    // 2. Subsequent terminal command (e.g. formatter) modified disk after `PROPOSED` was snapshotted,
    // while the user still has zero unsaved edits: accepts cleanly as StaleOrange (never ValidatedGreen).
    {
        let setup = setup();
        let root = setup.state.workspace_root().unwrap();
        let formatted =
            "export function add(a: number, b: number): number {\n    return b + a;\n}\n";
        std::fs::write(root.join("src/a.ts"), formatted).unwrap();
        setup
            .state
            .judge
            .lock()
            .unwrap()
            .reviews
            .get_mut("review-1")
            .unwrap()
            .applied_on_disk = true;

        let AcceptResponse::Apply {
            base_revision,
            changes,
            state,
            ..
        } = plan_accept_into(&setup.state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap()
        else {
            panic!("post-turn disk format with clean editor must accept without false conflict");
        };
        assert_eq!(state, HiloValidationState::StaleOrange);
        apply_transaction(&setup.state, &payload(base_revision, &changes, agent())).unwrap();
        assert_eq!(text(&setup.state), formatted);
        assert!(setup.state.judge.lock().unwrap().accepted_builds.is_empty());
    }

    // 3. Genuine unsaved user edit in CodeMirror (`TransactionOrigin::User`) still returns Conflict.
    {
        let setup = setup();
        let root = setup.state.workspace_root().unwrap();
        std::fs::write(root.join("src/a.ts"), PROPOSED).unwrap();
        setup
            .state
            .judge
            .lock()
            .unwrap()
            .reviews
            .get_mut("review-1")
            .unwrap()
            .applied_on_disk = true;

        let start = BASE.find("a + b").unwrap() as u32;
        apply_transaction(
            &setup.state,
            &payload(
                0,
                &[EditorChange {
                    from: start,
                    to: start + 5,
                    insert: "a + b + 0".into(),
                }],
                TransactionOrigin::User,
            ),
        )
        .unwrap();

        let response =
            plan_accept_into(&setup.state, "review-1", "src/a.ts", "src/a.ts", 1).unwrap();
        assert!(matches!(response, AcceptResponse::Conflict { .. }));
    }
}
