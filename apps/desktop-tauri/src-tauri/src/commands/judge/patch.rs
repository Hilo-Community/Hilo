use std::io::Read;

use host_core::{patch::apply_text_patch, GatedCapability};
use sandbox_runner::PathGuard;

use super::*;

pub(crate) fn review_terminal_patch(
    state: &DesktopAppState,
    gate: &WorkspaceTrustGate,
    patch: &str,
) -> Result<(), String> {
    let authorize = || {
        gate.authorize(GatedCapability::WorkspaceLocalBinary)
            .map_err(|error| error.to_string())
    };
    authorize()?;
    let root = gate.workspace_root();
    let (mut texts, buffers) = workspace_texts(state, root, &[])?;
    let proposals: Vec<_> = apply_text_patch(patch, |path| read_base(root, path, &buffers))?
        .into_iter()
        .map(|file| {
            texts.insert(file.path.clone(), file.before.clone());
            FileProposal {
                path: file.path,
                old_text: file.before,
                new_text: file.after,
            }
        })
        .collect();
    evaluate_and_register_terminal_proposals(state, gate, proposals, &texts, &buffers, false)
}

/// Automatically evaluates files edited on disk by a terminal agent (`Claude Code`, `Codex`, etc.)
/// during its turn and registers them as a pending review in the Changes panel.
pub(crate) fn review_terminal_disk_diffs(
    state: &DesktopAppState,
    gate: &WorkspaceTrustGate,
    diffs: Vec<host_core::WorkspaceTextDiff>,
) -> Result<(), String> {
    let authorize = || {
        gate.authorize(GatedCapability::WorkspaceLocalBinary)
            .map_err(|error| error.to_string())
    };
    authorize()?;
    let root = gate.workspace_root();
    let (_, buffers) = workspace_texts(state, root, &[])?;
    let pending_bases: BTreeMap<String, String> = state
        .judge
        .lock()
        .map(|inner| {
            let mut bases = BTreeMap::new();
            for review in inner.reviews.values() {
                if review.status == ReviewStatus::Pending
                    && review.applied_on_disk
                    && review.gate.workspace_root() == root
                {
                    for file in &review.change.files {
                        if !review.accepted.contains(&file.path) {
                            bases
                                .entry(file.path.clone())
                                .or_insert_with(|| file.base_text.clone());
                        }
                    }
                }
            }
            bases
        })
        .unwrap_or_default();
    let mut texts = BTreeMap::new();
    let mut proposals = Vec::new();
    let mut reverted_to_base = BTreeSet::new();
    for file in diffs {
        if file.path.split('/').any(|part| {
            crate::commands::agent::FORBIDDEN_PATHS
                .iter()
                .any(|forbidden| part.eq_ignore_ascii_case(forbidden))
        }) {
            continue;
        }
        let before = pending_bases
            .get(&file.path)
            .cloned()
            .unwrap_or(file.before);
        if before == file.after {
            if pending_bases.contains_key(&file.path) {
                reverted_to_base.insert(file.path);
            }
            continue;
        }
        texts.insert(file.path.clone(), before.clone());
        proposals.push(FileProposal {
            path: file.path,
            old_text: before,
            new_text: file.after,
        });
    }
    if !reverted_to_base.is_empty() {
        let (updated, closed) = {
            let mut inner = state.judge.lock()?;
            drop_reverted_terminal_files(state, &mut inner, root, &reverted_to_base)
        };
        for (closed_id, status) in closed {
            state.judge.emit(JudgeEvent::ReviewClosed {
                review_id: closed_id,
                status,
            });
        }
        for updated_review in updated {
            state.judge.emit(JudgeEvent::ReviewReady {
                review: updated_review,
            });
        }
        state.judge.emit(JudgeEvent::DiskFilesChanged {
            paths: reverted_to_base.into_iter().collect(),
        });
    }
    if proposals.is_empty() {
        return Ok(());
    }
    evaluate_and_register_terminal_proposals(state, gate, proposals, &texts, &buffers, true)
}

/// Removes files from pending `applied_on_disk` reviews when a subsequent terminal turn restored
/// their on-disk content back to `base_text`.
fn drop_reverted_terminal_files(
    state: &DesktopAppState,
    inner: &mut Inner,
    root: &Path,
    reverted_paths: &BTreeSet<String>,
) -> (Vec<ReviewSummary>, Vec<(String, ReviewStatus)>) {
    let mut updated = Vec::new();
    let mut closed = Vec::new();
    for (id, review) in inner.reviews.iter_mut() {
        if review.status != ReviewStatus::Pending
            || !review.applied_on_disk
            || review.gate.workspace_root() != root
        {
            continue;
        }
        let before = review.change.files.len();
        let accepted = &review.accepted;
        review.change.files.retain(|file| {
            accepted.contains(&file.path) || !reverted_paths.contains(file.path.as_str())
        });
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
                tracing::warn!(%error, "could not update reverted terminal review");
            }
            updated.push(review.summary());
        }
    }
    for (id, _) in &closed {
        inner.reviews.remove(id);
        let _ = state.judge.remove_saved_review(id);
    }
    (updated, closed)
}

fn provisional_evidence(
    authority: &HostAuthority,
    task_id: &str,
    compiled: &CompiledChangeSet,
) -> Result<judge_orchestrator::policy::SignedEvidence, String> {
    let artifacts = compiled
        .files
        .iter()
        .map(|file| host_core::EvidenceArtifact {
            name: file.file_path.clone(),
            kind: host_core::TESTED_FILE_ARTIFACT_KIND.into(),
            digest_blake3: file.result_content_hash.clone(),
            byte_size: file.result_text.len() as u32,
        })
        .collect();
    authority
        .sign_evidence(host_core::Evidence {
            schema_version: host_core::CONTRACT_SCHEMA_VERSION,
            evidence_id: format!("provisional-{task_id}"),
            task_id: task_id.to_string(),
            tested_snapshot_hash: compiled.result_digest.clone(),
            checkpoint_ref: String::new(),
            commands: Vec::new(),
            diagnostics: host_core::QualityDiagnosticsSummary::default(),
            preview_report: host_core::PreviewRuntimeReport {
                inspected_url: String::new(),
                console_error_count: 0,
                uncaught_exception_count: 0,
                failed_network_request_count: 0,
                crashed: false,
                dom_snapshot_hash: None,
            },
            artifacts,
            verdict: HiloValidationState::ReviewYellow,
        })
        .map_err(|error| error.to_string())
}

fn evaluate_and_register_terminal_proposals(
    state: &DesktopAppState,
    gate: &WorkspaceTrustGate,
    proposals: Vec<FileProposal>,
    texts: &Texts,
    buffers: &Texts,
    applied_on_disk: bool,
) -> Result<(), String> {
    let authorize = || {
        gate.authorize(GatedCapability::WorkspaceLocalBinary)
            .map_err(|error| error.to_string())
    };
    let run = {
        let mut inner = state.judge.lock()?;
        inner.next_id += 1;
        inner.next_id
    };
    let task_id = format!(
        "terminal-{}-{run}",
        crate::commands::agent::session_start_now()
    );
    let changeset = changeset_from_proposals(&task_id, &task_id, 0, &proposals)
        .ok_or("The patch has no text changes")?;
    let compiled = AstChangeSetCompiler::compile_changeset(&changeset, |path| {
        texts.get(path).map(|text| Rope::from_str(text))
    })
    .map_err(|error| error.to_string())?;
    authorize()?;
    let review_id = format!("review-{task_id}");

    // For automatic terminal agent turns, publish the review immediately in `Changes` as
    // `ReviewYellow` (< 50 ms) so the diff, Accept and Reject buttons appear right away without
    // blocking on a multi-minute worktree + full test suite run.
    if applied_on_disk {
        let provisional = provisional_evidence(&state.judge.authority, &task_id, &compiled)?;
        let initial_review = Review {
            agent_id: 0,
            chat: None,
            terminal_patch: true,
            applied_on_disk: true,
            gate: gate.clone(),
            change: JudgedChange {
                review_id: review_id.clone(),
                changeset: changeset.clone(),
                files: compiled
                    .files
                    .iter()
                    .map(|file| ReviewFile::from_compiled(&texts[&file.file_path], file))
                    .collect(),
                evidence: provisional,
                attempts: 1,
            },
            steps: Vec::new(),
            status: ReviewStatus::Pending,
            stopped: None,
            preview: None,
            invalidated: false,
            accepted: BTreeSet::new(),
        };
        let initial_summary = initial_review.summary();
        let (updated, closed) = {
            let mut inner = state.judge.lock()?;
            state.judge.persist_review(&initial_review)?;
            let result = supersede_terminal_disk_reviews(state, &mut inner, &initial_review);
            inner.reviews.insert(review_id.clone(), initial_review);
            result
        };
        for (closed_id, status) in closed {
            state.judge.emit(JudgeEvent::ReviewClosed {
                review_id: closed_id,
                status,
            });
        }
        for updated_review in updated {
            state.judge.emit(JudgeEvent::ReviewReady {
                review: updated_review,
            });
        }
        state.judge.emit(JudgeEvent::ReviewReady {
            review: initial_summary,
        });
        state.judge.emit(JudgeEvent::DiskFilesChanged {
            paths: proposals.iter().map(|p| p.path.clone()).collect(),
        });
    }

    let agent_id = 0;
    state.judge.emit(JudgeEvent::Verifying {
        agent_id,
        attempt: 1,
    });
    let outcome = match pipeline(state, gate).and_then(|judge_pipeline| {
        judge_pipeline
            .evaluate_changeset(
                &compiled,
                1,
                buffers,
                &impacted(state, &compiled),
                &mut |progress| {
                    if let JudgeProgress::FirstVerdict {
                        state: verdict,
                        elapsed,
                    } = progress
                    {
                        state.judge.emit(JudgeEvent::FirstVerdict {
                            agent_id,
                            attempt: 1,
                            state: verdict,
                            elapsed_ms: elapsed.as_millis() as u64,
                        });
                    }
                },
            )
            .map_err(|error| format!("The Judge could not verify the patch: {error}"))
    }) {
        Ok(outcome) => outcome,
        Err(error) if applied_on_disk => {
            tracing::warn!(%error, "terminal review stays at ReviewYellow without full pipeline");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    authorize()?;

    if applied_on_disk {
        // Upgrade the already-visible review in place only if the user has not already closed or
        // superseded it while the Judge was running.
        let upgraded_summary = {
            let mut inner = state.judge.lock()?;
            if let Some(existing) = inner
                .reviews
                .get_mut(&review_id)
                .filter(|r| r.status == ReviewStatus::Pending)
            {
                existing.change.evidence = outcome.evidence;
                existing.steps = outcome.steps;
                existing.preview = outcome.preview;
                state.judge.persist_review(existing)?;
                Some(existing.summary())
            } else {
                None
            }
        };
        if let Some(summary) = upgraded_summary {
            state
                .judge
                .emit(JudgeEvent::ReviewReady { review: summary });
        }
        return Ok(());
    }

    let review = Review {
        agent_id: 0,
        chat: None,
        terminal_patch: true,
        applied_on_disk,
        gate: gate.clone(),
        change: JudgedChange {
            review_id: review_id.clone(),
            changeset,
            files: compiled
                .files
                .iter()
                .map(|file| ReviewFile::from_compiled(&texts[&file.file_path], file))
                .collect(),
            evidence: outcome.evidence,
            attempts: 1,
        },
        steps: outcome.steps,
        status: ReviewStatus::Pending,
        stopped: None,
        preview: outcome.preview,
        invalidated: false,
        accepted: BTreeSet::new(),
    };
    let summary = review.summary();
    state.judge.persist_review(&review)?;
    state.judge.lock()?.reviews.insert(review_id, review);
    state
        .judge
        .emit(JudgeEvent::ReviewReady { review: summary });
    Ok(())
}

/// If a terminal agent edits a file again before the previous terminal review was decided, fold
/// onto the original pre-agent `base_text` and supersede the older file entry so the user sees one
/// clean review per file.
fn supersede_terminal_disk_reviews(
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
            || !review.applied_on_disk
            || review.gate.workspace_root() != new_review.gate.workspace_root()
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
                tracing::warn!(%error, "could not update superseded terminal review");
            }
            updated.push(review.summary());
        }
    }
    for (id, _) in &closed {
        inner.reviews.remove(id);
        let _ = state.judge.remove_saved_review(id);
    }
    (updated, closed)
}

fn read_base(root: &Path, path: &str, buffers: &Texts) -> Result<String, String> {
    if path.split('/').any(|part| {
        crate::commands::agent::FORBIDDEN_PATHS
            .iter()
            .any(|forbidden| part.eq_ignore_ascii_case(forbidden))
    }) {
        return Err(format!("{path}: the workspace policy protects this path"));
    }
    let candidate = root.join(path);
    let resolved =
        PathGuard::verify_within_worktree(root, &candidate).map_err(|error| error.to_string())?;
    if resolved != candidate {
        return Err(format!("{path}: the patch targets a symbolic link"));
    }
    match std::fs::symlink_metadata(&candidate) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(format!("{path}: expected a regular file")),
        Err(error) => return Err(format!("{path}: {error}")),
    }
    let max = judge_orchestrator::acp::MAX_FILE_BYTES;
    if let Some(text) = buffers.get(path) {
        return if text.len() <= max {
            Ok(text.clone())
        } else {
            Err(format!("{path}: file size limit"))
        };
    }
    let mut text = String::new();
    std::fs::File::open(&candidate)
        .and_then(|file| file.take(max as u64 + 1).read_to_string(&mut text))
        .map_err(|error| format!("{path}: {error}"))?;
    if text.len() > max {
        return Err(format!("{path}: file size limit"));
    }
    Ok(text)
}
