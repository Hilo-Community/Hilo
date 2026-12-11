//! Accepting a file: the Host plans the exact edits, and only an agent transaction producing
//! exactly that content is allowed through (see `authorize_transaction`).

use super::*;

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
        active_gate = state.trust_gate();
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
            review.accepted.insert(path.clone());
            closed = review.accepted.len() == review.change.files.len();
        }
        rebased = rebase_others(state, &mut inner, &review_id, &path, &current);
        path_for_views = path;
        let saved = if closed {
            if let Some(review) = inner.reviews.remove(&review_id) {
                let root = review.gate.workspace_root().to_path_buf();
                let evidence = &review.change.evidence.evidence;
                let mut tested = evidence
                    .artifacts
                    .iter()
                    .filter(|a| a.kind == host_core::TESTED_FILE_ARTIFACT_KIND);
                if evidence.verdict == HiloValidationState::ValidatedGreen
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
pub(super) fn rebase_others(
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
