//! The reviews the user decides on: what the UI is sent, what survives a restart, and the
//! commands that read them.

use super::*;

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
    /// A direct-disk edit (from a terminal agent) was kept or rolled back; open tabs must reload.
    DiskFilesChanged {
        paths: Vec<String>,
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
    pub(super) review_id: String,
    pub(super) workspace_root: PathBuf,
    /// The chat whose agent proposed the change, when the agent ran in one.
    pub(super) chat_id: Option<String>,
    pub(super) terminal_patch: bool,
    pub(super) agent_id: u32,
    pub(super) symbol_anchors: BTreeMap<String, BTreeSet<String>>,
    pub(super) verdict: HiloValidationState,
    pub(super) attempts: u32,
    pub(super) status: ReviewStatus,
    /// Why the automatic corrections stopped, when they did.
    pub(super) stopped: Option<String>,
    pub(super) files: Vec<ReviewFile>,
    pub(super) steps: Vec<StepSummary>,
    pub(super) diagnostics: Vec<DiagnosticSummary>,
    /// What the changed components rendered (`LOT-016`): a static document for an iframe that
    /// runs no script.
    pub(super) preview: Option<PreviewSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StepSummary {
    pub(super) kind: StepKind,
    pub(super) passed: bool,
    pub(super) exit_code: i32,
    pub(super) duration_ms: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiagnosticSummary {
    pub(super) file_path: String,
    pub(super) line: u32,
    pub(super) column: u32,
    pub(super) source: host_core::DiagnosticSource,
    pub(super) code: String,
    pub(super) message: String,
}

/// A validation range of a document, as the editor draws it (1-based lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StateDecoration {
    pub(super) from_line: u32,
    pub(super) to_line: u32,
    pub(super) state: HiloValidationState,
    pub(super) snapshot_hash: String,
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
    pub(super) from: u32,
    pub(super) to: u32,
    pub(super) insert: String,
}

pub(super) struct Review {
    pub(super) agent_id: u32,
    /// The chat of the agent, kept across restarts: its pending files are what that chat's agent
    /// reads, and a newer proposal of the same chat replaces them.
    pub(super) chat: Option<String>,
    pub(super) terminal_patch: bool,
    /// Set when a terminal agent already wrote `proposed_text` onto disk (unlike a pasted patch).
    /// Accepting confirms and syncs the disk content; rejecting restores `base_text` on disk.
    pub(super) applied_on_disk: bool,
    pub(super) gate: WorkspaceTrustGate,
    pub(super) change: JudgedChange,
    pub(super) steps: Vec<StepReport>,
    pub(super) status: ReviewStatus,
    pub(super) stopped: Option<StopReason>,
    pub(super) preview: Option<PreviewSnapshot>,
    /// Files of the change already applied; the review closes once every file is.
    // A concurrent acceptance changed the inputs to this verification.
    pub(super) invalidated: bool,
    pub(super) accepted: BTreeSet<String>,
}

/// Only the pending diff survives a restart. Verification and agent session authority do not.
#[derive(Serialize, Deserialize)]
pub(super) struct SavedReview {
    pub(super) review_id: String,
    pub(super) workspace_root: PathBuf,
    #[serde(default)]
    pub(super) chat: Option<String>,
    #[serde(default)]
    pub(super) terminal_patch: bool,
    #[serde(default)]
    pub(super) applied_on_disk: bool,
    pub(super) files: Vec<ReviewFile>,
    pub(super) attempts: u32,
}

impl SavedReview {
    pub(super) fn restore(self, authority: &HostAuthority, trust_store: &Path) -> Option<Review> {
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
            terminal_patch: self.terminal_patch,
            applied_on_disk: self.applied_on_disk,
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
            invalidated: false,
            accepted: BTreeSet::new(),
        })
    }
}

impl Review {
    /// Reuse the Judge's AST anchors. An empty anchor represents a file-wide operation.
    fn symbol_anchors(&self) -> BTreeMap<String, BTreeSet<String>> {
        use host_core::ChangeOperation;
        let pending: BTreeSet<_> = self
            .change
            .files
            .iter()
            .filter(|file| !self.accepted.contains(&file.path))
            .map(|file| &file.path)
            .collect();
        let mut anchors = BTreeMap::<String, BTreeSet<String>>::new();
        for operation in &self.change.changeset.operations {
            let (path, symbol) = match operation {
                ChangeOperation::AstNodeReplace {
                    file_path,
                    symbol_fqn,
                    ..
                } => (file_path, symbol_fqn),
                ChangeOperation::SymbolSearchReplace {
                    file_path,
                    anchor_symbol,
                    ..
                } => (file_path, anchor_symbol),
            };
            if pending.contains(path) {
                anchors
                    .entry(path.clone())
                    .or_default()
                    .insert(symbol.clone());
            }
        }
        anchors
    }

    pub(super) fn summary(&self) -> ReviewSummary {
        let evidence = &self.change.evidence.evidence;
        ReviewSummary {
            review_id: self.change.review_id.clone(),
            workspace_root: self.gate.workspace_root().to_path_buf(),
            chat_id: self.chat.clone(),
            terminal_patch: self.terminal_patch,
            agent_id: self.agent_id,
            symbol_anchors: self.symbol_anchors(),
            verdict: if self.invalidated && evidence.verdict == HiloValidationState::ValidatedGreen
            {
                HiloValidationState::StaleOrange
            } else {
                evidence.verdict
            },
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
            preview: if self.invalidated {
                None
            } else {
                self.preview.clone()
            },
        }
    }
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
