//! Rejecting a review or one of its files, and sending a review back to the agent for an
//! adjustment.

use super::*;

pub(crate) fn reject(state: &DesktopAppState, review_id: &str) -> Result<(), String> {
    let (root, paths) = {
        let mut inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get(review_id)
            .ok_or("This review is closed")?;
        let root = review.gate.workspace_root().to_path_buf();
        let paths = pending_paths(review);
        state.judge.remove_saved_review(review_id)?;
        inner.reviews.remove(review_id);
        (root, paths)
    };
    state.judge.emit(JudgeEvent::ReviewClosed {
        review_id: review_id.to_string(),
        status: ReviewStatus::Rejected,
    });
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
    let root = state
        .judge
        .lock()?
        .reviews
        .get(review_id)
        .map(|review| review.gate.workspace_root().to_path_buf());
    let closed = {
        let mut inner = state.judge.lock()?;
        let review = inner
            .reviews
            .get_mut(review_id)
            .filter(|review| review.status == ReviewStatus::Pending)
            .ok_or("This review is closed")?;
        if review.accepted.contains(path) {
            return Err("This file is already accepted".into());
        }
        let before = review.change.files.len();
        review.change.files.retain(|file| file.path != path);
        if review.change.files.len() == before {
            return Err("This file is not part of the review".into());
        }
        if review.accepted.len() == review.change.files.len() {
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
        }
    };
    if let Some(status) = closed {
        state.judge.emit(JudgeEvent::ReviewClosed {
            review_id: review_id.to_string(),
            status,
        });
    }
    if let Some(root) = root {
        refresh_views_from_workspace(state, &root, vec![path.to_string()]);
    }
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
