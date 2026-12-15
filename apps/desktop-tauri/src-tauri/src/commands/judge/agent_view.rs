//! What each agent session sees of the project: its chat's pending version of a file, written
//! into the agent's own copy, until the user accepts or rejects it.

use super::*;

/// Binds `agent_id` to its durable proposal recovery metadata (`LOT 14-D`).
pub(crate) fn register_agent_cycle(
    state: &DesktopAppState,
    agent_id: u32,
    meta: ProposalCycleMeta,
) {
    if let Ok(mut inner) = state.judge.lock() {
        inner.cycles.entry(agent_id).or_default().meta = Some(meta);
    }
}

/// The chat an agent session runs in and its copy of the project. A chat restored in a new
/// session finds its pending changes in that copy, as it left them.
pub(crate) fn register_agent_chat(
    state: &DesktopAppState,
    agent_id: u32,
    root: &Path,
    chat: Option<String>,
    worktree: Option<PathBuf>,
) {
    let views: Vec<(String, String)> = {
        let Ok(mut inner) = state.judge.lock() else {
            return;
        };
        let cycle = inner.cycles.entry(agent_id).or_default();
        cycle.workspace_root = Some(root.to_path_buf());
        cycle.chat = chat.clone();
        cycle.worktree = worktree.clone();
        let mut views = BTreeMap::new();
        for review in inner.reviews.values() {
            if review.status != ReviewStatus::Pending
                || review.gate.workspace_root() != root
                || !owned_by(review, agent_id, chat.as_deref())
            {
                continue;
            }
            for file in &review.change.files {
                if !review.accepted.contains(&file.path) {
                    // Later reviews come last in the map: the newest version wins.
                    views.insert(file.path.clone(), file.proposed_text.clone());
                }
            }
        }
        views.into_iter().collect()
    };
    if let Some(worktree) = worktree {
        for (path, text) in views {
            write_view(&worktree, &path, &text);
        }
    }
}

/// Writes what the agent should see of `path` into its copy of the project. Only an existing
/// file inside that copy is replaced; anything else is left alone.
pub(super) fn write_view(worktree: &Path, path: &str, text: &str) {
    let Ok(target) =
        sandbox_runner::PathGuard::verify_within_worktree(worktree, &worktree.join(path))
    else {
        tracing::warn!(path, "a pending file is outside the agent's worktree");
        return;
    };
    if !target.is_file() || std::fs::read_to_string(&target).is_ok_and(|now| now == text) {
        return;
    }
    if let Err(error) = std::fs::write(&target, text) {
        tracing::warn!(%error, path, "could not show a pending file to the agent");
    }
}

/// After `real` files changed state (accepted, rejected, rebased): each agent session's copy
/// shows its chat's pending version of them, else the workspace text in `real`.
pub(super) fn refresh_views(state: &DesktopAppState, root: &Path, real: &BTreeMap<String, String>) {
    let writes: Vec<(PathBuf, String, String)> = {
        let Ok(inner) = state.judge.lock() else {
            return;
        };
        let mut writes = Vec::new();
        for (agent_id, cycle) in &inner.cycles {
            if cycle.workspace_root.as_deref() != Some(root) {
                continue;
            }
            let Some(worktree) = &cycle.worktree else {
                continue;
            };
            for (path, text) in real {
                let view = cycle
                    .proposals
                    .get(path)
                    .map(|edit| edit.new_text.clone())
                    .or_else(|| {
                        pending_file(&inner, *agent_id, cycle.chat.as_deref(), path)
                            .map(|file| file.proposed_text.clone())
                    })
                    .unwrap_or_else(|| text.clone());
                writes.push((worktree.clone(), path.clone(), view));
            }
        }
        writes
    };
    for (worktree, path, text) in writes {
        write_view(&worktree, &path, &text);
    }
}

/// `refresh_views` for files of the workspace at `root`, read as the agent would (open document
/// first, else disk). Must not be called with the document lock held.
pub(super) fn refresh_views_from_workspace(
    state: &DesktopAppState,
    root: &Path,
    paths: Vec<String>,
) {
    if paths.is_empty() {
        return;
    }
    match workspace_texts(state, root, &paths) {
        Ok((texts, _)) => refresh_views(state, root, &texts),
        Err(error) => tracing::warn!(%error, "could not refresh the agents' view of a file"),
    }
}

/// Whether a pending review belongs to the chat (or, outside a chat, to the agent session).
pub(super) fn owned_by(review: &Review, agent_id: u32, chat: Option<&str>) -> bool {
    match chat {
        Some(chat) => review.chat.as_deref() == Some(chat),
        None => agent_id != 0 && review.agent_id == agent_id,
    }
}

/// The latest pending file `path` of the chat (or agent): what the agent sees in place of the
/// workspace file until the user accepts or rejects it.
pub(super) fn pending_file<'a>(
    inner: &'a Inner,
    agent_id: u32,
    chat: Option<&str>,
    path: &str,
) -> Option<&'a ReviewFile> {
    let root = inner.cycles.get(&agent_id)?.workspace_root.as_deref()?;
    inner
        .reviews
        .values()
        .rev()
        .filter(|review| review.gate.workspace_root() == root)
        .filter(|review| review.status == ReviewStatus::Pending && owned_by(review, agent_id, chat))
        .filter(|review| !review.accepted.contains(path))
        .find_map(|review| review.change.files.iter().find(|file| file.path == path))
}

/// The text the agent of `agent_id` reads for `path`: its own proposal of this turn, else its
/// chat's pending change, else `None` (the workspace file).
pub(crate) fn pending_text(state: &DesktopAppState, agent_id: u32, path: &str) -> Option<String> {
    let inner = state.judge.lock().ok()?;
    let cycle = inner.cycles.get(&agent_id)?;
    if let Some(edit) = cycle.proposals.get(path) {
        return Some(edit.new_text.clone());
    }
    pending_file(&inner, agent_id, cycle.chat.as_deref(), path)
        .map(|file| file.proposed_text.clone())
}
