//! Rejecting a review or one of its files, and sending a review back to the agent for an
//! adjustment.

use super::*;

fn restore_disk_file(
    gate: &WorkspaceTrustGate,
    file: &ReviewFile,
) -> Result<bool, String> {
    gate.authorize(host_core::GatedCapability::WorkspaceLocalBinary)
        .map_err(|error| error.to_string())?;
    let root = gate.workspace_root();
    if file.path.split('/').any(|part| {
        crate::commands::agent::FORBIDDEN_PATHS
            .iter()
            .any(|forbidden| part.eq_ignore_ascii_case(forbidden))
    }) {
        return Ok(false);
    }
    let candidate = root.join(&file.path);
    // Only revert when the disk still holds the agent's exact `proposed_text`, so a later user
    // edit on disk is never overwritten silently.
    if file.base_text.is_empty() && !file.proposed_text.is_empty() {
        let resolved =
            sandbox_runner::PathGuard::verify_within_worktree(root, &candidate).map_err(|e| e.to_string())?;
        if resolved == candidate
            && std::fs::read_to_string(&candidate).is_ok_and(|now| now == file.proposed_text)
        {
            let _ = std::fs::remove_file(&candidate);
            return Ok(true);
        }
        return Ok(false);
    }
    let Some(parent) = candidate.parent() else {
        return Ok(false);
    };
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let resolved_parent =
        sandbox_runner::PathGuard::verify_within_worktree(root, parent).map_err(|e| e.to_string())?;
    if resolved_parent != parent {
        return Ok(false);
    }
    let matches_agent_output = match std::fs::read_to_string(&candidate) {
        Ok(now) => now == file.proposed_text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => file.proposed_text.is_empty(),
        Err(_) => false,
    };
    if !matches_agent_output {
        return Ok(false);
    }
    std::fs::write(&candidate, &file.base_text).map_err(|e| e.to_string())?;
    Ok(true)
}

pub(crate) fn reject(state: &DesktopAppState, review_id: &str) -> Result<(), String> {
    let (gate, applied_on_disk, pending_files, root, paths) = {
        let mut inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get(review_id)
            .ok_or("This review is closed")?;
        let root = review.gate.workspace_root().to_path_buf();
        let gate = review.gate.clone();
        let applied_on_disk = review.applied_on_disk;
        let pending_files: Vec<ReviewFile> = review
            .change
            .files
            .iter()
            .filter(|file| !review.accepted.contains(&file.path))
            .cloned()
            .collect();
        let paths = pending_paths(review);
        state.judge.remove_saved_review(review_id)?;
        inner.reviews.remove(review_id);
        (gate, applied_on_disk, pending_files, root, paths)
    };
    let mut restored_paths = Vec::new();
    if applied_on_disk {
        for file in &pending_files {
            if restore_disk_file(&gate, file).unwrap_or(false) {
                restored_paths.push(file.path.clone());
            }
        }
    }
    state.judge.emit(JudgeEvent::ReviewClosed {
        review_id: review_id.to_string(),
        status: ReviewStatus::Rejected,
    });
    if !restored_paths.is_empty() {
        state.judge.emit(JudgeEvent::DiskFilesChanged {
            paths: restored_paths,
        });
    }
    refresh_views_from_workspace(state, &root, paths);
    Ok(())
}

/// The files of a review not accepted yet.
pub(super) fn pending_paths(review: &Review) -> Vec<String> {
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
    let (gate, applied_on_disk, rejected_file, closed) = {
        let mut inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get_mut(review_id)
            .filter(|review| review.status == ReviewStatus::Pending)
            .ok_or("This review is closed")?;
        if review.accepted.contains(path) {
            return Err("This file is already accepted".into());
        }
        let gate = review.gate.clone();
        let applied_on_disk = review.applied_on_disk;
        let rejected_file = review
            .change
            .files
            .iter()
            .find(|file| file.path == path)
            .cloned()
            .ok_or("This file is not part of the review")?;
        review.change.files.retain(|file| file.path != path);
        let closed = if review.accepted.len() == review.change.files.len() {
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
        };
        (gate, applied_on_disk, rejected_file, closed)
    };
    let root = gate.workspace_root().to_path_buf();
    let restored = applied_on_disk && restore_disk_file(&gate, &rejected_file).unwrap_or(false);
    if let Some(status) = closed {
        state.judge.emit(JudgeEvent::ReviewClosed {
            review_id: review_id.to_string(),
            status,
        });
    }
    if restored {
        state.judge.emit(JudgeEvent::DiskFilesChanged {
            paths: vec![path.to_string()],
        });
    }
    refresh_views_from_workspace(state, &root, vec![path.to_string()]);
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
