//! Settings: the ACP agent registry. The webview asks; the Host checks the request against the
//! registry (offered, installable here, exact version), downloads, verifies and installs.
use std::sync::Arc;

use agent_registry::{AgentRegistry, InstalledAgent, Listing};
use tauri::{Emitter, Manager};

use crate::state::DesktopAppState;

/// Emitted when an install starts; the payload is the agent id.
const INSTALL_CONFIRMED_EVENT: &str = "agent-registry-install-confirmed";

/// Where the registry keeps its catalog cache, installation list and agent folders.
const REGISTRY_DIR: &str = "agent-registry";

/// The registry, opened the first time Settings needs it.
pub(super) fn registry(state: &DesktopAppState) -> Result<Arc<AgentRegistry>, String> {
    let mut slot = state
        .agent_registry
        .lock()
        .map_err(|_| "registry lock poisoned")?;
    if let Some(registry) = slot.as_ref() {
        return Ok(Arc::clone(registry));
    }
    let opened = Arc::new(
        AgentRegistry::open(state.app_data_dir.join(REGISTRY_DIR)).map_err(|e| e.to_string())?,
    );
    *slot = Some(Arc::clone(&opened));
    Ok(opened)
}

#[tauri::command]
pub async fn agent_registry_list_command(
    app: tauri::AppHandle,
    refresh: bool,
) -> Result<Listing, String> {
    tauri::async_runtime::spawn_blocking(move || {
        registry(&app.state::<DesktopAppState>())?
            .listing(refresh)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Installs `agent_id` at exactly `version`, the one the user saw. Always `Some` now that there
/// is no confirmation dialog; the `Option` stays so the webview contract does not change.
#[tauri::command]
pub async fn agent_registry_install_command(
    app: tauri::AppHandle,
    agent_id: String,
    version: String,
) -> Result<Option<InstalledAgent>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let registry = registry(&app.state::<DesktopAppState>())?;
        // Refused here if the agent is hidden, blocked on this computer or its version changed.
        registry
            .plan(&agent_id, &version)
            .map_err(|e| e.to_string())?;
        // Tells Settings the download has started.
        let _ = app.emit(INSTALL_CONFIRMED_EVENT, &agent_id);
        let installed = registry
            .install(&agent_id, &version)
            .map_err(|e| e.to_string())?;
        let _ = app.emit("agent-registry-changed", ());
        Ok(Some(installed))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn agent_registry_uninstall_command(
    app: tauri::AppHandle,
    installation_id: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        registry(&app.state::<DesktopAppState>())?
            .uninstall(&installation_id)
            .map_err(|e| e.to_string())?;
        let _ = app.emit("agent-registry-changed", ());
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Settings requests a panel; only the main window owns the chat stores and editor.
#[tauri::command]
pub fn agent_registry_open_command(app: tauri::AppHandle, agent_id: String) -> Result<(), String> {
    let installed = if agent_id == crate::commands::completion::LOCAL_ACP_AGENT_ID {
        if crate::commands::completion::local_acp_binary_path().is_none() {
            return Err(
                "Local ACP adapter binary (hilo-local-acp) is not available next to Hilo.".into(),
            );
        }
        InstalledAgent {
            id: crate::commands::completion::LOCAL_ACP_INSTALLATION_ID.into(),
            agent_id: crate::commands::completion::LOCAL_ACP_AGENT_ID.into(),
            name: "Local ACP (Ollama)".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            distribution: "builtin".into(),
            connection_state: agent_registry::accounts::AcpConnectionState::Disconnected,
            connection_detail: None,
        }
    } else {
        registry(&app.state::<DesktopAppState>())?
            .listing(false)
            .map_err(|e| e.to_string())?
            .installed
            .into_iter()
            .find(|agent| agent.agent_id == agent_id)
            .ok_or("The agent is no longer installed")?
    };
    let main = app
        .get_webview_window("main")
        .ok_or("Main window is unavailable")?;
    main.show().map_err(|e| e.to_string())?;
    main.unminimize().map_err(|e| e.to_string())?;
    main.set_focus().map_err(|e| e.to_string())?;
    app.emit_to("main", "agent-open-requested", installed)
        .map_err(|e| e.to_string())
}

#[cfg(unix)]
fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && path
            .metadata()
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &std::path::Path) -> bool {
    path.is_file()
}

pub(crate) fn scan_local_acp_binaries_in_dirs(dirs: &[std::path::PathBuf]) -> Vec<String> {
    const BINARY_MAP: &[(&str, &str)] = &[
        ("claude", "claude-acp"),
        ("claude-agent-acp", "claude-acp"),
        ("codex", "codex-acp"),
        ("codex-acp", "codex-acp"),
        ("agy", "antigravity-acp"),
        ("antigravity", "antigravity-acp"),
        ("github-copilot-cli", "github-copilot-cli"),
        ("copilot", "github-copilot-cli"),
        ("opencode", "opencode"),
        ("droid", "factory-droid"),
        ("kimi", "kimi-code"),
        ("kimi-code", "kimi-code"),
        ("qwen", "qwen-code"),
        ("cline", "cline"),
        ("grok", "grok-build"),
        ("vibe", "mistral-vibe"),
        ("kilo", "kilo"),
        ("kilocode", "kilo"),
        ("kiro", "kiro"),
        ("kiro-cli", "kiro"),
    ];

    let mut found = std::collections::BTreeSet::new();
    for &(binary, agent_id) in BINARY_MAP {
        for dir in dirs {
            let candidate = dir.join(binary);
            if is_executable_file(&candidate) {
                found.insert(agent_id.to_string());
                break;
            }
            #[cfg(windows)]
            for ext in ["exe", "cmd", "bat"] {
                if is_executable_file(&dir.join(format!("{binary}.{ext}"))) {
                    found.insert(agent_id.to_string());
                    break;
                }
            }
        }
    }
    found.into_iter().collect()
}

/// Detects ACP agents already installed in Hilo's registry or present as local CLI binaries,
/// without touching OS Keychain or macOS TCC-protected folders (`Desktop`, `Documents`, `Downloads`).
#[tauri::command]
pub async fn detect_local_acp_agents_command(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut detected = std::collections::BTreeSet::new();

        let installations_path = app
            .state::<DesktopAppState>()
            .app_data_dir
            .join(REGISTRY_DIR)
            .join("installations.json");
        if let Ok(bytes) = std::fs::read(&installations_path) {
            if let Ok(serde_json::Value::Array(items)) = serde_json::from_slice(&bytes) {
                for item in items {
                    if let Some(id) = item.get("agentId").and_then(|v| v.as_str()) {
                        if !id.is_empty() {
                            detected.insert(id.to_string());
                        }
                    }
                }
            }
        }

        let mut search_dirs: Vec<std::path::PathBuf> = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            for rel in [
                ".local/bin",
                ".npm-global/bin",
                ".opencode/bin",
                ".cargo/bin",
                ".bun/bin",
                ".volta/bin",
                "Library/pnpm",
                "bin",
            ] {
                search_dirs.push(home.join(rel));
            }
        }
        for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
            search_dirs.push(std::path::PathBuf::from(sys));
        }

        for id in scan_local_acp_binaries_in_dirs(&search_dirs) {
            detected.insert(id);
        }

        Ok(detected.into_iter().collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_opens_once_inside_the_app_data_folder() {
        let data = tempfile::tempdir().unwrap();
        let state = crate::state::test_state(data.path());
        let first = registry(&state).unwrap();
        let second = registry(&state).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(data.path().join(REGISTRY_DIR).join("packages").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn scan_local_acp_binaries_maps_executable_clis_to_acp_agent_ids() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for bin in ["claude", "codex", "agy"] {
            let file = dir.path().join(bin);
            std::fs::write(&file, "#!/bin/sh\n").unwrap();
            let mut perms = std::fs::metadata(&file).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&file, perms).unwrap();
        }
        let detected = scan_local_acp_binaries_in_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(
            detected,
            vec![
                "antigravity-acp".to_string(),
                "claude-acp".to_string(),
                "codex-acp".to_string()
            ]
        );
    }
}
