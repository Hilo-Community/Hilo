//! Closing the window or quitting the app after the UI has saved its state.
//!
//! The UI reports how many files have unsaved changes (it also holds the edits of projects that
//! are not open in the editor). Closing the window, or quitting with Cmd/Ctrl+Q, is then held back
//! and the UI is asked what to do; once it answers, it calls `confirm_exit_command`.

use std::sync::atomic::Ordering;

use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

use crate::state::DesktopAppState;

/// Event sent to the UI when a close or quit is waiting for it to save its state.
pub(crate) const CLOSE_REQUESTED_EVENT: &str = "hilo-close-requested";

#[tauri::command]
pub fn report_unsaved_buffers_command(state: State<'_, DesktopAppState>, count: usize) {
    state.unsaved_buffers.store(count, Ordering::SeqCst);
}

#[tauri::command]
pub fn register_close_handler_command(state: State<'_, DesktopAppState>) {
    state.close_handler_ready.store(true, Ordering::SeqCst);
}

/// The UI has finished saving state: let the exit through.
#[tauri::command]
pub fn confirm_exit_command(app: AppHandle, state: State<'_, DesktopAppState>) {
    state.exit_confirmed.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// Serialize background creation and clicks without blocking the native event loop.
#[derive(Default)]
pub(crate) struct SettingsWindow(tokio::sync::Mutex<SettingsLoad>);

#[derive(Default)]
struct SettingsLoad {
    ready: bool,
    requested: Option<&'static str>,
}

#[tauri::command]
pub async fn open_settings_window_command(
    app: AppHandle,
    section: Option<String>,
) -> Result<(), String> {
    let section = match section.as_deref() {
        Some("appearance") => "appearance",
        Some("agents") => "agents",
        Some("code") => "code",
        Some("terminal") => "terminal",
        Some("shortcuts") => "shortcuts",
        Some("source-control") => "source-control",
        Some("cloud") => "cloud",
        Some("external-agents") => "external-agents",
        _ => "general",
    };
    prepare_settings(&app, Some(section)).await
}

#[tauri::command]
pub async fn settings_ready_command(app: AppHandle) -> Result<(), String> {
    let state = app.state::<SettingsWindow>();
    let mut load = state.0.lock().await;
    load.ready = true;
    if let Some(section) = load.requested.take() {
        if let Some(window) = app.get_webview_window("settings") {
            show_settings(&window, section)?;
        }
    }
    Ok(())
}

fn show_settings(window: &tauri::WebviewWindow, section: &str) -> Result<(), String> {
    window
        .emit_to("settings", "settings-reopened", section)
        .map_err(|error| error.to_string())?;
    window.show().map_err(|error| error.to_string())?;
    window.unminimize().map_err(|error| error.to_string())?;
    window.set_focus().map_err(|error| error.to_string())
}

pub(crate) async fn prepare_settings(
    app: &AppHandle,
    open: Option<&'static str>,
) -> Result<(), String> {
    let state = app.state::<SettingsWindow>();
    let mut load = state.0.lock().await;
    if app.get_webview_window("main").is_none() {
        return Ok(());
    }
    if let Some(window) = app.get_webview_window("settings") {
        if let Some(section) = open {
            if load.ready {
                return show_settings(&window, section);
            }
            load.requested = Some(section);
        }
        return Ok(());
    }
    *load = SettingsLoad {
        ready: false,
        requested: open,
    };
    let builder = WebviewWindowBuilder::new(
        app,
        "settings",
        WebviewUrl::App("index.html?view=settings".into()),
    )
    .title("Settings — Hilo")
    .inner_size(1060.0, 760.0)
    .min_inner_size(640.0, 480.0)
    .resizable(true)
    // Stay hidden until the page has mounted and an open was requested.
    .focused(false)
    .visible(false)
    .center();
    // macOS: no header band; the traffic lights float over the page (see settings-window.ts).
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);
    let window = builder.build().map_err(|error| error.to_string())?;
    if app.get_webview_window("main").is_none() {
        let _ = window.destroy();
    }
    Ok(())
}

/// Asks the UI to confirm a close that has just been held back.
pub(crate) fn request_close_confirmation(app: &AppHandle) {
    let _ = app.emit_to("main", CLOSE_REQUESTED_EVENT, ());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_state;

    #[test]
    fn closing_before_the_handler_registers_is_held_back_for_unsaved_changes() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        // Nothing unsaved (also the state before the UI has reported anything): close freely.
        assert!(!state.close_needs_confirmation());

        state.unsaved_buffers.store(2, Ordering::SeqCst);
        assert!(state.close_needs_confirmation());

        // Saved or discarded meanwhile: the UI reports 0 and nothing is held back.
        state.unsaved_buffers.store(0, Ordering::SeqCst);
        assert!(!state.close_needs_confirmation());
    }

    #[test]
    fn closing_waits_for_the_registered_handler_even_with_no_unsaved_files() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        state.close_handler_ready.store(true, Ordering::SeqCst);
        assert!(state.close_needs_confirmation());
        state.exit_confirmed.store(true, Ordering::SeqCst);
        assert!(!state.close_needs_confirmation());
    }

    #[test]
    fn once_the_user_has_answered_the_exit_goes_through() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path());
        state.unsaved_buffers.store(3, Ordering::SeqCst);
        assert!(state.close_needs_confirmation());

        // "Don't save": the UI confirms the exit, which must not be held back again.
        state.exit_confirmed.store(true, Ordering::SeqCst);
        assert!(!state.close_needs_confirmation());
    }
}
