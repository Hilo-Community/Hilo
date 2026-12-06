//! Validation states of open documents: the ranges the editor draws, and their re-verification
//! once an edit or a save made them stale.

use super::*;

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

pub(super) fn reverify(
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
        .workspace()
        .context_engine()
        .as_ref()
        .map(|engine| {
            impacted_tests(
                engine.impact_analyzer(),
                &[(path, text.as_str(), spans.clone())],
            )
        })
        .unwrap_or_default();
    let run = {
        let mut inner = state.judge.lock()?;
        inner.next_id += 1;
        inner.next_id
    };
    let checkpoint_task = format!(
        "reverify-{}-{run}",
        crate::commands::agent::session_start_now()
    );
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
