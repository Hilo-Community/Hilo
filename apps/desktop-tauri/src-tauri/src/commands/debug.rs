//! JavaScript debugging (`LOT-010`): one session at a time, with vscode-js-debug's DAP server.
//! Events reach the UI over a binary Tauri `Channel` as JSON frames, at most one every 16 ms.
//!
//! The adapter is never downloaded by the app. It is looked up, in order, at
//! `$HILO_JS_DEBUG` (path to `dapDebugServer.js`), in the app data folder under
//! `tools/js-debug/<version>/`, and, in development builds, in the repository's `tools/`
//! folder filled by `pnpm fetch:js-debug`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use host_core::{DebugCommand, DebugEventSink, DebugLaunch, DebugSession, ExceptionBreakpoints};
use serde::Deserialize;
use serde_json::Value;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::Manager;

use crate::commands::workspace::resolve_authorized_workspace_file;
use crate::state::DesktopAppState;

const JS_DEBUG_VERSION: &str = "v1.140.0";
const DAP_SERVER: &str = "js-debug/src/dapDebugServer.js";

pub(crate) fn locate_js_debug(app_data_dir: &Path) -> Option<PathBuf> {
    let from_env = std::env::var_os("HILO_JS_DEBUG").map(PathBuf::from);
    let installed = app_data_dir
        .join("tools/js-debug")
        .join(JS_DEBUG_VERSION)
        .join(DAP_SERVER);
    #[cfg(debug_assertions)]
    let repository = Some(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tools/js-debug")
            .join(JS_DEBUG_VERSION)
            .join(DAP_SERVER),
    );
    #[cfg(not(debug_assertions))]
    let repository: Option<PathBuf> = None;
    from_env
        .into_iter()
        .chain([installed])
        .chain(repository)
        .find(|path| path.is_file())
}

/// `node` from `PATH`, then the usual install locations (apps started from the Dock get a
/// minimal `PATH` on macOS).
pub(crate) fn locate_node() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from))
        .map(|dir| dir.join("node"))
        .find(|candidate| candidate.is_file())
}

/// What the UI asks to debug (paths are relative to the workspace).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DebugTarget {
    /// A JavaScript or TypeScript file, run with `node`.
    #[serde(rename_all = "camelCase")]
    File {
        path: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// A script of a `package.json`, run with `npm run`.
    #[serde(rename_all = "camelCase")]
    NpmScript { package: String, script: String },
}

const TYPESCRIPT: [&str; 3] = ["ts", "mts", "cts"];
const NEEDS_TSX: [&str; 2] = ["tsx", "jsx"];

/// `node` options a file needs: `tsx` when the project has it (any TypeScript or JSX), else
/// Node's own type stripping for plain TypeScript. JSX without `tsx` cannot run.
fn runtime_args(root: &Path, program: &Path) -> Result<Vec<String>, String> {
    let extension = program
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let typescript = TYPESCRIPT.contains(&extension.as_str());
    let jsx = NEEDS_TSX.contains(&extension.as_str());
    if !typescript && !jsx {
        return Ok(Vec::new());
    }
    if root.join("node_modules/tsx/package.json").is_file() {
        return Ok(vec!["--import".into(), "tsx".into()]);
    }
    if typescript {
        return Ok(vec!["--experimental-strip-types".into()]);
    }
    Err(format!(
        ".{extension} files need `tsx` in the project to be debugged (npm install -D tsx)"
    ))
}

/// The script must exist in that `package.json`.
fn has_script(package: &Path, script: &str) -> Result<bool, String> {
    let text = std::fs::read_to_string(package).map_err(|error| error.to_string())?;
    let json: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    Ok(json
        .get("scripts")
        .and_then(|scripts| scripts.get(script))
        .is_some_and(Value::is_string))
}

pub(crate) fn start_debugging(
    state: &DesktopAppState,
    target: &DebugTarget,
    breakpoints: &[(String, Vec<u32>)],
    exceptions: ExceptionBreakpoints,
    sink: DebugEventSink,
) -> Result<(), String> {
    // The session belongs to this scope: if another workspace is opened while the adapter
    // starts, it is stopped instead of being kept for the new one.
    let workspace = state.workspace();
    if let Some(previous) = workspace.take_debug_session() {
        previous.stop();
    }
    let gate = workspace
        .gate()
        .cloned()
        .ok_or_else(|| "No workspace is open".to_string())?;
    let root = gate.workspace_root().to_path_buf();
    let launch = match target {
        DebugTarget::File { path, args } => {
            let program = resolve_authorized_workspace_file(&root, path)?;
            DebugLaunch {
                runtime_args: runtime_args(&root, &program)?,
                program,
                args: args.clone(),
                npm_script: None,
                exceptions,
            }
        }
        DebugTarget::NpmScript { package, script } => {
            let program = resolve_authorized_workspace_file(&root, package)?;
            if program.file_name().and_then(|name| name.to_str()) != Some("package.json") {
                return Err("npm scripts come from a package.json".into());
            }
            if !has_script(&program, script)? {
                return Err(format!("package.json has no `{script}` script"));
            }
            DebugLaunch {
                program,
                npm_script: Some(script.clone()),
                exceptions,
                ..DebugLaunch::default()
            }
        }
    };
    let breakpoints: BTreeMap<PathBuf, Vec<u32>> = breakpoints
        .iter()
        .filter_map(|(path, lines)| {
            resolve_authorized_workspace_file(&root, path)
                .ok()
                .map(|path| (path, lines.clone()))
        })
        .collect();
    let server = locate_js_debug(&state.app_data_dir).ok_or_else(|| {
        "The JavaScript debug adapter is not installed (run `pnpm fetch:js-debug`)".to_string()
    })?;
    let node = locate_node().ok_or_else(|| "Node.js was not found".to_string())?;
    let session = DebugSession::launch(&gate, &node, &server, &launch, breakpoints, sink)
        .map_err(|error| error.to_string())?;
    workspace.install_debug_session(session)
}

fn session(state: &DesktopAppState) -> Result<Arc<DebugSession>, String> {
    state
        .workspace()
        .debug_session()
        .ok_or_else(|| "Nothing is being debugged".to_string())
}

/// Ends the session, the debuggee and the adapter.
pub(crate) fn stop_debugging(state: &DesktopAppState) {
    if let Some(session) = state.workspace().take_debug_session() {
        session.stop();
    }
}

#[tauri::command]
pub async fn debug_start_command(
    app: tauri::AppHandle,
    target: DebugTarget,
    breakpoints: Vec<(String, Vec<u32>)>,
    exceptions: Option<ExceptionBreakpoints>,
    events: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let sink: DebugEventSink = Arc::new(move |frame| {
            if let Ok(bytes) = serde_json::to_vec(&frame) {
                let _ = events.send(InvokeResponseBody::Raw(bytes));
            }
        });
        start_debugging(
            &app.state::<DesktopAppState>(),
            &target,
            &breakpoints,
            exceptions.unwrap_or_default(),
            sink,
        )
    })
    .await
    .map_err(|error| format!("Debug task failed: {error}"))?
}

#[tauri::command]
pub async fn debug_request_command(
    app: tauri::AppHandle,
    command: DebugCommand,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        session(&app.state::<DesktopAppState>())?
            .request(&command)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("Debug task failed: {error}"))?
}

#[tauri::command]
pub async fn debug_set_breakpoints_command(
    app: tauri::AppHandle,
    path: String,
    lines: Vec<u32>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        // Session and root from one scope: the breakpoint is resolved in the debugged workspace.
        let workspace = state.workspace();
        let Some(session) = workspace.debug_session() else {
            return Ok(Value::Null); // sent with the next launch
        };
        let root = workspace
            .root()
            .ok_or_else(|| "No workspace is open".to_string())?;
        let path = resolve_authorized_workspace_file(root, &path)?;
        session
            .set_breakpoints(&path, lines)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("Debug task failed: {error}"))?
}

#[tauri::command]
pub async fn debug_set_exception_breakpoints_command(
    app: tauri::AppHandle,
    exceptions: ExceptionBreakpoints,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Ok(session) = session(&app.state::<DesktopAppState>()) else {
            return Ok(Value::Null); // sent with the next launch
        };
        session
            .set_exception_breakpoints(exceptions)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("Debug task failed: {error}"))?
}

#[tauri::command]
pub async fn debug_stop_command(app: tauri::AppHandle) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        stop_debugging(&app.state::<DesktopAppState>());
    })
    .await;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::commands::trust::apply_trust_decision;
    use crate::commands::workspace::load_workspace;
    use crate::state::test_state;

    #[test]
    fn typescript_uses_tsx_when_installed_and_type_stripping_otherwise() {
        let root = tempfile::tempdir().unwrap();
        let file = |name: &str| root.path().join(name);
        assert!(runtime_args(root.path(), &file("a.js")).unwrap().is_empty());
        assert_eq!(
            runtime_args(root.path(), &file("a.ts")).unwrap(),
            ["--experimental-strip-types"]
        );
        assert!(runtime_args(root.path(), &file("a.tsx")).is_err());
        std::fs::create_dir_all(root.path().join("node_modules/tsx")).unwrap();
        std::fs::write(root.path().join("node_modules/tsx/package.json"), "{}").unwrap();
        assert_eq!(
            runtime_args(root.path(), &file("a.tsx")).unwrap(),
            ["--import", "tsx"]
        );
    }

    #[test]
    fn only_scripts_of_the_package_json_can_be_debugged() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("package.json");
        std::fs::write(&package, r#"{"scripts":{"dev":"node index.js"}}"#).unwrap();
        assert!(has_script(&package, "dev").unwrap());
        assert!(!has_script(&package, "build").unwrap());
    }

    /// Through the desktop shell, with the real adapter (`pnpm fetch:js-debug`) and Node.
    #[test]
    fn debugging_needs_trust_stops_at_breakpoints_and_ends_with_the_workspace() {
        assert!(
            locate_js_debug(Path::new("/nonexistent")).is_some(),
            "the real js-debug adapter is required: run `pnpm fetch:js-debug`"
        );
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("app.js"),
            "let total = 0;\nfor (let i = 0; i < 3; i++) {\n  total += i;\n}\nconsole.log(total);\n",
        )
        .unwrap();
        let state = test_state(data.path());
        load_workspace(&state, workspace.path().to_str().unwrap()).unwrap();
        let (sender, frames) = std::sync::mpsc::channel::<Vec<host_core::DebugEvent>>();
        let sender = std::sync::Mutex::new(sender);
        let sink: DebugEventSink = Arc::new(move |frame| {
            let _ = sender.lock().unwrap().send(frame);
        });
        let breakpoints = vec![("app.js".to_string(), vec![3])];
        let file = |path: &str| DebugTarget::File {
            path: path.into(),
            args: Vec::new(),
        };
        let none = ExceptionBreakpoints::default();

        // Untrusted: refused, nothing started. A path outside the workspace is refused too.
        assert!(
            start_debugging(&state, &file("app.js"), &breakpoints, none, sink.clone()).is_err()
        );
        let gate = state.trust_gate().unwrap();
        apply_trust_decision(&gate, true).unwrap();
        assert!(
            start_debugging(&state, &file("../app.js"), &breakpoints, none, sink.clone()).is_err()
        );
        assert_eq!(gate.spawned_process_count(), 0);

        start_debugging(&state, &file("app.js"), &breakpoints, none, sink).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let stopped = loop {
            let left = deadline
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or_default();
            let frame = frames.recv_timeout(left).expect("debug events");
            if let Some(event) = frame.into_iter().find(|event| event.event == "stopped") {
                break event;
            }
        };
        let thread_id = stopped.body["threadId"].as_i64().unwrap();
        let stack = session(&state)
            .unwrap()
            .request(&DebugCommand::StackTrace { thread_id })
            .unwrap();
        assert_eq!(stack["stackFrames"][0]["line"], 3);

        let running = session(&state).unwrap();
        load_workspace(&state, other.path().to_str().unwrap()).unwrap();
        assert!(session(&state).is_err());
        // The switch does not wait for it: the adapter ends on its own thread, soon after.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while running.is_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(!running.is_running());
    }
}
