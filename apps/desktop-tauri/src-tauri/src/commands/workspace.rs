//! Opening a workspace folder and reading its files, always inside the authorized root.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use tauri::Manager;

use crate::state::DesktopAppState;
use crate::workspace_scope::{RetiredWorkspace, WorkspaceScope};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileNode {
    path: String,
    name: String,
    depth: usize,
    is_directory: bool,
}

fn collect_workspace_nodes(
    root: &Path,
    current: &Path,
    depth: usize,
    nodes: &mut Vec<WorkspaceFileNode>,
) -> Result<(), String> {
    if nodes.len() >= 50_000 {
        return Ok(());
    }
    let mut entries = std::fs::read_dir(current)
        .map_err(|error| format!("Failed to read {}: {error}", current.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Failed to enumerate {}: {error}", current.display()))?;
    // Folders first, then files; each group alphabetical without regard to case (as in the
    // usual editors), with the original name as the tie-break so the order is stable.
    entries.sort_by_cached_key(|entry| {
        let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let name = entry.file_name().to_string_lossy().into_owned();
        (!is_directory, name.to_lowercase(), name)
    });

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(name.as_str(), ".git" | "node_modules" | "target" | "dist") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))?;
        let relative = path
            .strip_prefix(root)
            .map_err(|_| "Workspace path escaped its authorized root".to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        nodes.push(WorkspaceFileNode {
            path: relative,
            name,
            depth,
            is_directory: file_type.is_dir(),
        });
        if file_type.is_dir() {
            collect_workspace_nodes(root, &path, depth + 1, nodes)?;
        }
        if nodes.len() >= 50_000 {
            break;
        }
    }
    Ok(())
}

/// Walking a large project must not run on the main thread: on macOS that thread presents the
/// window's frames, so the whole UI would freeze until the walk ends.
#[tauri::command]
pub async fn load_workspace_command(
    app: tauri::AppHandle,
    root: String,
) -> Result<Vec<WorkspaceFileNode>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        load_workspace(&app.state::<DesktopAppState>(), &root)
    })
    .await
    .map_err(|error| format!("Workspace loading task failed: {error}"))?
}

pub(crate) fn load_workspace(
    state: &DesktopAppState,
    root: &str,
) -> Result<Vec<WorkspaceFileNode>, String> {
    let canonical = PathBuf::from(root)
        .canonicalize()
        .map_err(|error| format!("Failed to open workspace: {error}"))?;
    if !canonical.is_dir() {
        return Err("Selected workspace is not a directory".to_string());
    }
    let mut nodes = Vec::new();
    collect_workspace_nodes(&canonical, &canonical, 0, &mut nodes)?;
    // One switch at a time. The scope itself is swapped in a single step below, so a command
    // sees either the previous workspace in full or the new one in full, never a mix.
    let _switch = state
        .workspace_switch
        .lock()
        .map_err(|_| "workspace switch lock poisoned".to_string())?;
    let previous = state.workspace();
    // The previous workspace's gate is closed first: anything still holding it (a language
    // server supervisor, a pending trust prompt) can no longer launch a process. The exception is
    // a workspace that still owns an agent or a terminal: those keep running for their own
    // project, so its gate is retained (open) until they end or the project is removed. The new
    // workspace starts from its persisted decision, untrusted by default, unless its own gate is
    // one that was retained: then that same gate (and trust state) is reused.
    let mut retained = state
        .retained_gates
        .lock()
        .map_err(|_| "retained gates lock poisoned".to_string())?;
    if let Some(previous_gate) = previous.gate() {
        if state.owns_sessions(previous_gate.workspace_root()) {
            retained.insert(
                previous_gate.workspace_root().to_path_buf(),
                previous_gate.clone(),
            );
        } else {
            previous_gate.close();
        }
    }
    retained.retain(|root, gate| {
        let still_owns_sessions = state.owns_sessions(root);
        if !still_owns_sessions {
            gate.close();
        }
        still_owns_sessions
    });
    let gate = retained.remove(&canonical).or_else(|| {
        host_core::WorkspaceTrustGate::open(state.trust_store_path(), &canonical)
            .map_err(|error| tracing::warn!(%error, "workspace stays untrusted"))
            .ok()
    });
    drop(retained);
    // The new workspace gets its own language servers, idle until it is trusted, and starts
    // without an index (it is built in the background).
    state.replace_workspace(WorkspaceScope::open(
        canonical,
        gate,
        &state.diagnostics_sink,
    ));
    // Agents and terminals stay with their own workspace (see above). Debugging and the language
    // servers follow the shown one, so the program being debugged ends here. Retiring only takes
    // them out; ending them waits for each (up to 500 ms per server), so that runs on its own
    // thread and the switch does not wait for it.
    let retired = previous.retire();
    state.latest_diagnostics.clear();
    if !retired.is_empty() {
        retire_previous_workspace(retired);
    }
    Ok(nodes)
}

/// Stops the agents and terminals of the workspace at `root` and closes its retained gate (the
/// user removed that project). Sessions of other workspaces are not touched.
/// Ends the previous workspace's debug session and language servers on a thread of their own.
/// Should that thread not start, they are ended here and now, so no process is left behind.
fn retire_previous_workspace(retired: RetiredWorkspace) {
    let slot = Arc::new(Mutex::new(Some(retired)));
    let end = |slot: &Mutex<Option<RetiredWorkspace>>| {
        let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(retired) = taken {
            retired.end();
        }
    };
    let on_thread = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("hilo-retire-workspace".into())
        .spawn(move || end(&on_thread));
    if let Err(error) = spawned {
        tracing::warn!(%error, "no thread for the previous workspace's servers, stopping them here");
        end(&slot);
    }
}

pub(crate) fn close_workspace_sessions(state: &DesktopAppState, root: &str) -> Result<(), String> {
    // A folder that was deleted can no longer be canonicalized; its sessions were registered
    // under the root as it was then, which is the path the UI still has.
    let root = PathBuf::from(root)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(root));
    crate::commands::agent::close_agents_of(state, &root);
    crate::commands::terminal::close_terminals_of(state, &root);
    if let Some(gate) = state
        .retained_gates
        .lock()
        .map_err(|_| "retained gates lock poisoned".to_string())?
        .remove(&root)
    {
        gate.close();
    }
    Ok(())
}

#[tauri::command]
pub async fn close_workspace_sessions_command(
    app: tauri::AppHandle,
    root: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        close_workspace_sessions(&app.state::<DesktopAppState>(), &root)
    })
    .await
    .map_err(|error| format!("Closing the project's sessions failed: {error}"))?
}

fn authorized_workspace_file(
    state: &tauri::State<'_, DesktopAppState>,
    relative_path: &str,
) -> Result<PathBuf, String> {
    let root = state
        .workspace_root()
        .ok_or_else(|| "No workspace has been selected".to_string())?;
    resolve_authorized_workspace_file(&root, relative_path)
}

pub(crate) fn resolve_authorized_workspace_file(
    root: &Path,
    relative_path: &str,
) -> Result<PathBuf, String> {
    let canonical = root
        .join(relative_path)
        .canonicalize()
        .map_err(|error| format!("Failed to resolve workspace file: {error}"))?;
    if !canonical.starts_with(root) || !canonical.is_file() {
        return Err("Workspace file is outside the authorized root".to_string());
    }
    Ok(canonical)
}

// Keep small documents on the low-overhead path. Larger ones cross IPC as raw
// chunks, without JSON escaping. The webview still needs a complete editable buffer.
const INLINE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
const CHUNK_BYTES: usize = 256 * 1024;

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(crate) enum FileContents {
    Inline(String),
    Streamed { bytes: u64 },
}

#[tauri::command]
pub async fn read_workspace_file_command(
    app: tauri::AppHandle,
    relative_path: String,
    chunks: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<FileContents, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = authorized_workspace_file(&app.state::<DesktopAppState>(), &relative_path)?;
        let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        read_contents(file, |data| {
            chunks
                .send(tauri::ipc::InvokeResponseBody::Raw(data))
                .map_err(|error| error.to_string())
        })
    })
    .await
    .map_err(|error| format!("File read task failed: {error}"))?
}

fn read_contents(
    file: std::fs::File,
    mut send: impl FnMut(Vec<u8>) -> Result<(), String>,
) -> Result<FileContents, String> {
    use std::io::Read;
    let bytes = file.metadata().map_err(|error| error.to_string())?.len();
    if bytes > MAX_DOCUMENT_BYTES {
        return Err("The editor supports files up to 64 MiB".into());
    }
    let mut reader = file.take(bytes + 1);
    let result = if bytes <= INLINE_BYTES {
        let mut text = String::new();
        reader
            .read_to_string(&mut text)
            .map_err(|error| error.to_string())?;
        if text.len() as u64 != bytes {
            return Err("File size changed during read".into());
        }
        FileContents::Inline(text)
    } else {
        let mut remaining = bytes;
        while remaining != 0 {
            let size = remaining.min(CHUNK_BYTES as u64) as usize;
            let mut chunk = vec![0; size];
            reader
                .read_exact(&mut chunk)
                .map_err(|error| error.to_string())?;
            send(chunk)?;
            remaining -= size as u64;
        }
        if reader.read(&mut [0]).map_err(|error| error.to_string())? != 0 {
            return Err("File size changed during read".into());
        }
        FileContents::Streamed { bytes }
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::context_index::ensure_context_engine;
    use crate::state::test_state;

    #[test]
    fn large_workspace_files_use_bounded_blocks_and_stop_on_disconnect() {
        let file = tempfile::tempfile().unwrap();
        let size = 20 * 1024 * 1024 + 3;
        file.set_len(size).unwrap();
        let mut total = 0;
        let result = read_contents(file, |data| {
            assert!(data.len() <= CHUNK_BYTES);
            total += data.len() as u64;
            Ok(())
        })
        .unwrap();
        assert!(matches!(result, FileContents::Streamed { bytes } if bytes == size));
        assert_eq!(total, size);
        let file = tempfile::tempfile().unwrap();
        file.set_len(size).unwrap();
        assert!(read_contents(file, |_| Err("closed".into())).is_err());
    }

    #[test]
    fn opening_a_workspace_lists_it_and_builds_its_search_index() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir(workspace.path().join("src")).unwrap();
        std::fs::write(
            workspace.path().join("src/main.ts"),
            "export const ready = true;\n",
        )
        .unwrap();
        let state = test_state(data.path());

        let nodes = load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        assert_eq!(
            nodes
                .iter()
                .map(|node| node.path.as_str())
                .collect::<Vec<_>>(),
            ["src", "src/main.ts"]
        );
        assert_eq!(
            state.workspace_root().as_deref(),
            Some(workspace.path().canonicalize().unwrap().as_path())
        );
        assert!(ensure_context_engine(&state));
        assert!(state.workspace().context_engine().is_some());
    }

    #[test]
    fn a_workspace_without_sessions_closes_its_gate_when_another_is_shown() {
        let data = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let state = test_state(data.path());

        load_workspace(&state, first.path().to_str().unwrap()).unwrap();
        let gate = state.trust_gate().unwrap();
        gate.grant().unwrap();
        assert_eq!(gate.state(), host_core::WorkspaceTrustState::Trusted);

        // Nothing runs in it: it is closed exactly as before, and nothing is retained.
        load_workspace(&state, second.path().to_str().unwrap()).unwrap();
        assert_eq!(gate.state(), host_core::WorkspaceTrustState::Untrusted);
        assert!(state.retained_gates.lock().unwrap().is_empty());
        // Coming back opens a fresh gate that starts from the persisted decision.
        load_workspace(&state, first.path().to_str().unwrap()).unwrap();
        let reopened = state.trust_gate().unwrap();
        assert_eq!(reopened.state(), host_core::WorkspaceTrustState::Trusted);
    }

    #[test]
    fn the_tree_lists_folders_first_then_files_alphabetically_ignoring_case() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        for dir in ["zeta", "Apps", "crates", ".github"] {
            std::fs::create_dir(workspace.path().join(dir)).unwrap();
        }
        for file in ["README.md", "biome.json", "AGENTS.md", ".gitignore"] {
            std::fs::write(workspace.path().join(file), "x\n").unwrap();
        }
        std::fs::write(workspace.path().join("Apps/main.ts"), "x\n").unwrap();
        let state = test_state(data.path());

        let nodes = load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        assert_eq!(
            nodes
                .iter()
                .map(|node| node.path.as_str())
                .collect::<Vec<_>>(),
            [
                ".github",
                "Apps",
                "Apps/main.ts",
                "crates",
                "zeta",
                ".gitignore",
                "AGENTS.md",
                "biome.json",
                "README.md"
            ]
        );
    }

    #[test]
    fn workspace_file_resolution_rejects_parent_and_symlink_escapes() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("inside.ts"), "export const inside = true;\n").unwrap();
        std::fs::write(parent.path().join("outside.ts"), "secret\n").unwrap();
        let root = root.canonicalize().unwrap();

        assert_eq!(
            resolve_authorized_workspace_file(&root, "inside.ts").unwrap(),
            root.join("inside.ts")
        );
        assert!(resolve_authorized_workspace_file(&root, "../outside.ts").is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(parent.path().join("outside.ts"), root.join("link.ts"))
                .unwrap();
            assert!(resolve_authorized_workspace_file(&root, "link.ts").is_err());
        }
    }
}
