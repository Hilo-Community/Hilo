//! Accepting a file: the Host plans the exact edits, and only an agent transaction producing
//! exactly that content is allowed through (see `authorize_transaction`).

use super::*;

fn active_review_gate(
    state: &DesktopAppState,
    review: &Review,
) -> Result<WorkspaceTrustGate, String> {
    let gate = state
        .trust_gate()
        .filter(|gate| gate.workspace_root() == review.gate.workspace_root())
        .ok_or("Open the reviewed workspace before accepting the change")?;
    gate.authorize(host_core::GatedCapability::WorkspaceLocalBinary)
        .map_err(|error| error.to_string())?;
    Ok(gate)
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
    let gate = active_review_gate(state, review)?;
    let root = gate.workspace_root();
    let session = bridge
        .document_service()
        .session(document_id, session_generation)
        .map_err(|e| e.to_string())?;
    if session.disk_path() != Some(root.join(path).as_path()) {
        return Err("The open document is not the reviewed file".into());
    }
    let (base_text, proposed_text, applied_on_disk) = review
        .change
        .files
        .iter()
        .find(|file| file.path == path)
        .map(|file| {
            (
                file.base_text.clone(),
                file.proposed_text.clone(),
                review.applied_on_disk,
            )
        })
        .ok_or("This file is not part of the review")?;
    // When a terminal agent already wrote directly onto disk (`applied_on_disk`) and the user has
    // zero unsaved edits in CodeMirror (`!session.has_unsaved_changes()`), never report a false
    // user-edit conflict just because an open clean tab still cached an older snapshot or a later
    // terminal command (e.g. formatter) updated the file on disk.
    if applied_on_disk && !session.has_unsaved_changes() {
        let current_text = session.text();
        let disk_text = std::fs::read_to_string(root.join(path))
            .ok()
            .unwrap_or_else(|| proposed_text.clone());
        let end_utf8 = host_core::Utf8ByteOffset::new(session.rope().len_bytes() as u32);
        let end_utf16 = host_core::utf8_to_utf16(session.rope(), end_utf8)
            .map_err(|error| error.to_string())?;
        let replace_clean_buffer = |replacement: String| -> Vec<host_core::TextChange> {
            if current_text == replacement {
                Vec::new()
            } else {
                vec![host_core::TextChange {
                    range_utf16: Utf16Span::new(host_core::Utf16CodeUnitOffset::new(0), end_utf16),
                    range_utf8: Some(host_core::Utf8Span::new(
                        host_core::Utf8ByteOffset::new(0),
                        end_utf8,
                    )),
                    inserted_text: replacement,
                }]
            }
        };

        if disk_text == proposed_text {
            let base_rope = Rope::from_str(&base_text);
            if let Ok(mut plan) =
                plan_accept(&state.judge.authority, &review.change, path, &base_rope)
            {
                plan.base_content_hash = session.content_blake3_hash().to_string();
                plan.changes = replace_clean_buffer(proposed_text);
                if review.invalidated {
                    for (_, state) in &mut plan.ranges {
                        if *state == HiloValidationState::ValidatedGreen {
                            *state = HiloValidationState::StaleOrange;
                        }
                    }
                }
                let state_after = plan
                    .ranges
                    .first()
                    .map_or(HiloValidationState::ReviewYellow, |(_, state)| *state);
                let editor_changes = plan
                    .changes
                    .iter()
                    .map(|change| EditorChange {
                        from: change.range_utf16.start.as_u32(),
                        to: change.range_utf16.end.as_u32(),
                        insert: change.inserted_text.clone(),
                    })
                    .collect();
                let response = AcceptResponse::Apply {
                    task_id: review.change.changeset.task_id.clone(),
                    base_revision: session.interactive_revision(),
                    changes: editor_changes,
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
                return Ok(response);
            }
        } else {
            // Disk moved past `proposed_text` via another external/terminal write while the editor
            // remained clean: sync to `disk_text` and downgrade state (never grant ValidatedGreen
            // to unverified content, per AGENTS.md Rule 4).
            let state_after = match review.change.evidence.evidence.verdict {
                HiloValidationState::ValidatedGreen => HiloValidationState::StaleOrange,
                HiloValidationState::FailedRed => HiloValidationState::FailedRed,
                _ => HiloValidationState::ReviewYellow,
            };
            let target_rope = Rope::from_str(&disk_text);
            let result_content_hash = host_core::compute_rope_blake3_hex(&target_rope);
            let changes = replace_clean_buffer(disk_text);
            let editor_changes = changes
                .iter()
                .map(|change| EditorChange {
                    from: change.range_utf16.start.as_u32(),
                    to: change.range_utf16.end.as_u32(),
                    insert: change.inserted_text.clone(),
                })
                .collect();
            let plan = AcceptPlan {
                file_path: path.to_string(),
                base_content_hash: session.content_blake3_hash().to_string(),
                changes,
                result_content_hash,
                ranges: Vec::new(),
            };
            let response = AcceptResponse::Apply {
                task_id: review.change.changeset.task_id.clone(),
                base_revision: session.interactive_revision(),
                changes: editor_changes,
                state: state_after,
            };
            if let Some(rev) = inner.reviews.get_mut(review_id) {
                rev.invalidated = true;
            }
            inner.accepts.insert(
                (document_id.to_string(), session_generation),
                PendingAccept {
                    review_id: review_id.to_string(),
                    path: path.to_string(),
                    base_revision: session.interactive_revision(),
                    plan,
                },
            );
            return Ok(response);
        }
    }
    match plan_accept(&state.judge.authority, &review.change, path, session.rope()) {
        Ok(mut plan) => {
            if review.invalidated {
                for (_, state) in &mut plan.ranges {
                    if *state == HiloValidationState::ValidatedGreen {
                        *state = HiloValidationState::StaleOrange;
                    }
                }
            }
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
    let review = inner
        .reviews
        .get(&pending.review_id)
        .filter(|review| {
            review.status == ReviewStatus::Pending && &review.change.changeset.task_id == task_id
        })
        .ok_or_else(refused)?;
    let gate = active_review_gate(state, review)?;
    let session = documents
        .session(&tx.document_id, tx.session_generation)
        .map_err(|e| e.to_string())?;
    if session.disk_path() != Some(gate.workspace_root().join(&pending.path).as_path())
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
    let mut view_update = None;
    let mut disk_synced = false;
    let mut closed = false;
    if let Ok(mut inner) = state.judge.lock() {
        let gate = inner
            .reviews
            .get(&review_id)
            .and_then(|review| active_review_gate(state, review).ok());
        if let Some(gate) = gate {
            inner.accepted_builds.remove(gate.workspace_root());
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
            disk_synced = review.applied_on_disk;
            view_update = Some((review.gate.workspace_root().to_path_buf(), path.clone()));
            review.invalidated |= stale;
            review.accepted.insert(path.clone());
            closed = review.accepted.len() == review.change.files.len();
        }
        rebased = rebase_others(state, &mut inner, &review_id, &path, &current);
        let saved = if closed {
            if let Some(review) = inner.reviews.remove(&review_id) {
                let root = review.gate.workspace_root().to_path_buf();
                let evidence = &review.change.evidence.evidence;
                let mut tested = evidence
                    .artifacts
                    .iter()
                    .filter(|a| a.kind == host_core::TESTED_FILE_ARTIFACT_KIND);
                if !review.invalidated
                    && evidence.verdict == HiloValidationState::ValidatedGreen
                    && tested.clone().count() == review.accepted.len()
                    && tested.all(|a| review.accepted.contains(&a.name))
                {
                    inner.accepted_builds.insert(root, review.change.evidence);
                }
            }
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
    if disk_synced {
        let _ = documents.refresh_known_disk_hash(&tx.document_id, tx.session_generation);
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
    if let Some((root, path)) = view_update {
        refresh_views(state, &root, &BTreeMap::from([(path, current)]));
    }
}

/// The other pending changes to `path` (another chat's, or an older one), redrawn on the text
/// the user just accepted: their diff shows what accepting them would now do. One that no longer
/// applies keeps its diff, and accepting it reports the conflict.
pub(super) fn rebase_others(
    state: &DesktopAppState,
    inner: &mut Inner,
    except: &str,
    path: &str,
    current: &str,
) -> Vec<ReviewSummary> {
    let Some(source) = inner.reviews.get(except) else {
        return Vec::new();
    };
    let root = source.gate.workspace_root().to_path_buf();
    let mut updated = Vec::new();
    for (id, review) in inner.reviews.iter_mut() {
        if review.gate.workspace_root() != root
            || id == except
            || review.status != ReviewStatus::Pending
            || review.accepted.contains(path)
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
        let previously_invalid = review.invalidated;
        review.invalidated = true;
        inner.accepts.retain(|_, pending| pending.review_id != *id);
        if let Some(rebased) = rebase_file(id, file, current) {
            *file = rebased;
        } else if previously_invalid {
            continue;
        }
        if let Err(error) = state.judge.persist_review(review) {
            tracing::warn!(%error, "could not update a rebased Judge review on disk");
        }
        updated.push(review.summary());
    }
    updated
}

fn rebase_file(id: &str, file: &ReviewFile, current: &str) -> Option<ReviewFile> {
    let proposal = FileProposal {
        path: file.path.clone(),
        old_text: file.base_text.clone(),
        new_text: file.proposed_text.clone(),
    };
    let changeset = changeset_from_proposals(id, id, 0, &[proposal])?;
    let compiled = AstChangeSetCompiler::compile_changeset(&changeset, |candidate| {
        (candidate == file.path).then(|| Rope::from_str(current))
    })
    .ok()?;
    Some(ReviewFile::from_compiled(current, compiled.files.first()?))
}
