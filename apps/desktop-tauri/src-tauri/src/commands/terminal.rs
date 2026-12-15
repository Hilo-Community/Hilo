//! Integrated terminals: shells on pseudo-terminals in the open (trusted) workspace, streamed
//! to xterm.js over a binary Tauri `Channel` in frames of at most one every 16 ms.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use host_core::{
    TerminalAgentStatus, TerminalEvent, TerminalLaunch, TerminalSession, TerminalSink,
    TerminalSize, TerminalStatusSink,
};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::Manager;

use crate::state::{DesktopAppState, TerminalEntry};

/// Starts a terminal; `output` receives raw frames, then one empty message when the shell
/// exits (a real frame always holds at least one byte). `status_sink`, when given, reports a
/// known agent CLI running in the terminal's foreground (Unix only).
#[cfg(test)]
pub(crate) fn open_terminal(
    state: &DesktopAppState,
    size: TerminalSize,
    sink: TerminalSink,
    status_sink: Option<TerminalStatusSink>,
) -> Result<u32, String> {
    open_terminal_with_input_hook(state, size, sink, status_sink, None)
}

fn open_terminal_with_input_hook(
    state: &DesktopAppState,
    size: TerminalSize,
    sink: TerminalSink,
    status_sink: Option<TerminalStatusSink>,
    on_line_submitted: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<u32, String> {
    let gate = state
        .trust_gate()
        .ok_or_else(|| "No workspace is open".to_string())?;
    let session = TerminalSession::spawn(
        &gate,
        &TerminalLaunch::default(),
        size,
        sink,
        status_sink,
        state.agent_hook_server(),
    )
    .map_err(|error| error.to_string())?;
    let id = state.next_terminal_id.fetch_add(1, Ordering::SeqCst);
    state
        .terminals
        .lock()
        .map_err(|_| "terminals lock poisoned".to_string())?
        .insert(
            id,
            TerminalEntry {
                root: gate.workspace_root().to_path_buf(),
                session: Arc::new(session),
                on_line_submitted,
            },
        );
    Ok(id)
}

fn terminal(state: &DesktopAppState, id: u32) -> Result<Arc<TerminalSession>, String> {
    state
        .terminals
        .lock()
        .map_err(|_| "terminals lock poisoned".to_string())?
        .get(&id)
        .map(|entry| Arc::clone(&entry.session))
        .ok_or_else(|| "This terminal is closed".to_string())
}

/// Kills the terminals opened in the workspace at `root` (it was removed, or its trust revoked);
/// the other workspaces' terminals keep running.
pub(crate) fn close_terminals_of(state: &DesktopAppState, root: &std::path::Path) {
    let sessions: Vec<_> = state
        .terminals
        .lock()
        .map(|mut terminals| {
            let ids: Vec<u32> = terminals
                .iter()
                .filter(|(_, entry)| entry.root == root)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| terminals.remove(&id))
                .map(|entry| entry.session)
                .collect()
        })
        .unwrap_or_default();
    for session in sessions {
        session.kill();
    }
}

struct TerminalAutoJudge {
    checkpoints: host_core::CheckpointManager,
    baseline_task: Option<(String, u32)>,
    turn_seq: u64,
}

impl TerminalAutoJudge {
    fn open(app_data_dir: &std::path::Path, workspace_root: &std::path::Path) -> Option<Self> {
        let checkpoints = host_core::CheckpointManager::open_or_shadow(
            workspace_root,
            &app_data_dir.join("shadow-repos"),
        )
        .ok()?;
        let mut tracker = Self {
            checkpoints,
            baseline_task: None,
            turn_seq: 0,
        };
        tracker.refresh_baseline(0);
        Some(tracker)
    }

    fn refresh_baseline(&mut self, terminal_id: u32) {
        if let Some((old_task, _)) = self.baseline_task.take() {
            let _ = self.checkpoints.discard_task(&old_task);
        }
        self.turn_seq += 1;
        let task_id = format!(
            "term-{terminal_id}-{}-{}",
            crate::commands::agent::session_start_now(),
            self.turn_seq
        );
        if let Ok(cp) =
            self.checkpoints
                .create_checkpoint(&task_id, host_core::CheckpointKind::BeforeAgent, &[])
        {
            self.baseline_task = Some((task_id, cp.seq));
        }
    }

    fn begin_turn(&mut self, terminal_id: u32) {
        if self.baseline_task.is_none() {
            self.refresh_baseline(terminal_id);
        }
    }

    fn finish_turn(&mut self, terminal_id: u32) -> Vec<host_core::WorkspaceTextDiff> {
        let Some((task_id, seq)) = self.baseline_task.take() else {
            self.refresh_baseline(terminal_id);
            return Vec::new();
        };
        let diffs = self
            .checkpoints
            .diff_workspace_since(
                &task_id,
                seq,
                &[],
                judge_orchestrator::acp::MAX_FILE_BYTES,
            )
            .unwrap_or_default();
        let _ = self.checkpoints.discard_task(&task_id);
        // Advance the baseline immediately so the next turn starts from a settled pre-turn state.
        self.refresh_baseline(terminal_id);
        diffs
    }
}

impl Drop for TerminalAutoJudge {
    fn drop(&mut self) {
        if let Some((old_task, _)) = self.baseline_task.take() {
            let _ = self.checkpoints.discard_task(&old_task);
        }
    }
}

#[tauri::command]
pub async fn terminal_open_command(
    app: tauri::AppHandle,
    cols: u16,
    rows: u16,
    output: Channel<InvokeResponseBody>,
    agent_status: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let gate = state
            .trust_gate()
            .ok_or_else(|| "No workspace is open".to_string())?;
        let terminal_id_slot = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let auto_judge = Arc::new(std::sync::Mutex::new((
            false,
            false,
            TerminalAutoJudge::open(&state.app_data_dir, gate.workspace_root()),
        )));
        let sink: TerminalSink = Arc::new(move |event| {
            let bytes = match event {
                TerminalEvent::Output(bytes) => bytes,
                TerminalEvent::Exited => Vec::new(),
            };
            let _ = output.send(InvokeResponseBody::Raw(bytes));
        });
        let app_for_judge = app.clone();
        let gate_for_judge = gate.clone();
        let slot_for_judge = Arc::clone(&terminal_id_slot);
        let auto_for_judge = Arc::clone(&auto_judge);
        let status_sink: TerminalStatusSink = Arc::new(move |status: TerminalAgentStatus| {
            let payload = serde_json::json!({
                "agentId": status.agent_id,
                "busy": status.busy,
                "title": status.title,
            })
            .to_string();
            let _ = agent_status.send(InvokeResponseBody::Json(payload));

            let has_agent = status.agent_id.is_some();
            let is_busy = has_agent && status.busy;
            let mut finished_diffs = Vec::new();
            if let Ok(mut guard) = auto_for_judge.lock() {
                let was_busy = guard.0;
                guard.0 = is_busy;
                guard.1 = has_agent;
                if let Some(tracker) = guard.2.as_mut() {
                    let tid = slot_for_judge.load(Ordering::SeqCst);
                    if !was_busy && is_busy {
                        tracker.begin_turn(tid);
                    } else if was_busy && !is_busy {
                        finished_diffs = tracker.finish_turn(tid);
                    }
                }
            }
            if !finished_diffs.is_empty() {
                let app_bg = app_for_judge.clone();
                let gate_bg = gate_for_judge.clone();
                std::thread::spawn(move || {
                    let state = app_bg.state::<DesktopAppState>();
                    if let Err(error) = crate::commands::judge::review_terminal_disk_diffs(
                        &state,
                        &gate_bg,
                        finished_diffs,
                    ) {
                        tracing::warn!(%error, "automatic terminal Judge review skipped");
                    }
                });
            }
        });
        let slot_for_input = Arc::clone(&terminal_id_slot);
        let auto_for_input = Arc::clone(&auto_judge);
        let on_line_submitted: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let tid = slot_for_input.load(Ordering::SeqCst);
            let should_snapshot = auto_for_input
                .lock()
                .map(|guard| {
                    let (is_busy, has_agent, tracker) = &*guard;
                    !*is_busy && *has_agent && tracker.as_ref().is_some_and(|t| t.baseline_task.is_none())
                })
                .unwrap_or(false);
            if should_snapshot {
                let auto_bg = Arc::clone(&auto_for_input);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = auto_bg.lock() {
                        if !guard.0 {
                            if let Some(tracker) = guard.2.as_mut() {
                                if tracker.baseline_task.is_none() {
                                    tracker.refresh_baseline(tid);
                                }
                            }
                        }
                    }
                });
            }
        });
        let id = open_terminal_with_input_hook(
            &state,
            TerminalSize { cols, rows },
            sink,
            Some(status_sink),
            Some(on_line_submitted),
        )?;
        terminal_id_slot.store(id, Ordering::SeqCst);
        Ok(id)
    })
    .await
    .map_err(|error| format!("Terminal task failed: {error}"))?
}

#[tauri::command]
pub fn terminal_write_command(
    state: tauri::State<'_, DesktopAppState>,
    id: u32,
    data: String,
) -> Result<(), String> {
    if data.as_bytes().iter().any(|b| matches!(b, b'\r' | b'\n')) {
        let hook = state
            .terminals
            .lock()
            .ok()
            .and_then(|t| t.get(&id).and_then(|e| e.on_line_submitted.clone()));
        if let Some(hook) = hook {
            hook();
        }
    }
    terminal(&state, id)?
        .write(data.as_bytes())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn terminal_resize_command(
    state: tauri::State<'_, DesktopAppState>,
    id: u32,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    terminal(&state, id)?
        .resize(TerminalSize { cols, rows })
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn terminal_review_patch_command(
    app: tauri::AppHandle,
    id: u32,
    patch: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let root = state
            .terminals
            .lock()
            .map_err(|_| "terminals lock poisoned")?
            .get(&id)
            .ok_or("This terminal is closed")?
            .root
            .clone();
        let gate = state
            .trust_gate()
            .filter(|gate| gate.workspace_root() == root)
            .ok_or("Open this terminal's workspace to review its patch")?;
        crate::commands::judge::review_terminal_patch(&state, &gate, &patch)
    })
    .await
    .map_err(|error| format!("Terminal patch review failed: {error}"))?
}

#[tauri::command]
pub fn terminal_close_command(state: tauri::State<'_, DesktopAppState>, id: u32) {
    let session = state
        .terminals
        .lock()
        .ok()
        .and_then(|mut terminals| terminals.remove(&id));
    if let Some(entry) = session {
        entry.session.kill();
    }
}

/// Real shells: they need process supervision (Unix process groups + watchdog, or Windows Job Objects).
#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use crate::commands::trust::{apply_trust_decision, revoke_workspace_trust};
    use crate::commands::workspace::load_workspace;
    use crate::state::test_state;

    #[test]
    fn terminals_need_trust_and_belong_to_their_workspace() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        let size = TerminalSize { cols: 80, rows: 24 };
        // No workspace, then an untrusted one: refused.
        assert!(open_terminal(&state, size, Arc::new(|_| {}), None).is_err());
        load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        assert!(open_terminal(&state, size, Arc::new(|_| {}), None).is_err());

        let gate = state.trust_gate().unwrap();
        apply_trust_decision(&gate, true).unwrap();
        let first = open_terminal(&state, size, Arc::new(|_| {}), None).unwrap();
        let shell = terminal(&state, first).unwrap();
        // Revoking trust kills it.
        revoke_workspace_trust(&state).unwrap();
        assert!(terminal(&state, first).is_err());
        assert!(shell.has_exited());

        apply_trust_decision(&gate, true).unwrap();
        let second = open_terminal(&state, size, Arc::new(|_| {}), None).unwrap();
        let shell = terminal(&state, second).unwrap();
        // Showing another project does not: the shell stays with its own workspace.
        load_workspace(&state, other.path().to_str().unwrap()).unwrap();
        assert!(terminal(&state, second).is_ok());
        assert!(!shell.has_exited());
        assert_eq!(gate.state(), host_core::WorkspaceTrustState::Trusted);
        // The shown project has its own, untrusted gate: nothing starts there.
        assert!(open_terminal(&state, size, Arc::new(|_| {}), None).is_err());
        // Revoking trust of the shown project leaves the other project's shell alone.
        revoke_workspace_trust(&state).unwrap();
        assert!(terminal(&state, second).is_ok());
        assert!(!shell.has_exited());

        // Going back reuses the same gate, still trusted, and the shell is still there.
        load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        let shown = state.trust_gate().unwrap();
        assert_eq!(shown.workspace_root(), gate.workspace_root());
        assert_eq!(shown.state(), host_core::WorkspaceTrustState::Trusted);
        assert!(!shell.has_exited());
        assert!(state.retained_gates.lock().unwrap().is_empty());

        // Removing the project ends its shell; leaving it for another project would not.
        load_workspace(&state, other.path().to_str().unwrap()).unwrap();
        assert!(terminal(&state, second).is_ok());
        crate::commands::workspace::close_workspace_sessions(
            &state,
            workspace.path().to_str().unwrap(),
        )
        .unwrap();
        assert!(terminal(&state, second).is_err());
        assert!(shell.has_exited());
        assert!(state.retained_gates.lock().unwrap().is_empty());
        assert_eq!(gate.state(), host_core::WorkspaceTrustState::Untrusted);
    }

    #[test]
    fn revoking_trust_ends_only_the_shells_of_that_workspace() {
        let data = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        let size = TerminalSize { cols: 80, rows: 24 };
        load_workspace(&state, first.path().to_str().unwrap()).unwrap();
        let first_gate = state.trust_gate().unwrap();
        apply_trust_decision(&first_gate, true).unwrap();
        let in_first = open_terminal(&state, size, Arc::new(|_| {}), None).unwrap();
        load_workspace(&state, second.path().to_str().unwrap()).unwrap();
        let second_gate = state.trust_gate().unwrap();
        apply_trust_decision(&second_gate, true).unwrap();
        let in_second = open_terminal(&state, size, Arc::new(|_| {}), None).unwrap();

        revoke_workspace_trust(&state).unwrap();
        assert!(terminal(&state, in_second).is_err());
        assert!(terminal(&state, in_first).is_ok());
        close_terminals_of(&state, first_gate.workspace_root());
        assert!(terminal(&state, in_first).is_err());
    }
}

/// Without process supervision a terminal is refused, even in a trusted folder (fail closed).
#[cfg(all(test, not(any(unix, windows))))]
mod unsupported_platform_tests {
    use super::*;
    use crate::commands::trust::apply_trust_decision;
    use crate::commands::workspace::load_workspace;
    use crate::state::test_state;

    #[test]
    fn a_trusted_workspace_still_gets_no_unsupervised_terminal() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        let gate = state.trust_gate().unwrap();
        apply_trust_decision(&gate, true).unwrap();
        let size = TerminalSize { cols: 80, rows: 24 };
        assert!(open_terminal(&state, size, Arc::new(|_| {}), None).is_err());
    }
}
