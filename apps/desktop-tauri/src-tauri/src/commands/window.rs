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
/// Event sent to the main window when first-run onboarding finishes.
pub(crate) const ONBOARDING_COMPLETED_EVENT: &str = "hilo-onboarding-completed";
const ONBOARDING_MARKER_FILE: &str = "onboarding_completed.json";

pub(crate) fn has_completed_onboarding(app_data_dir: &std::path::Path) -> bool {
    app_data_dir.join(ONBOARDING_MARKER_FILE).is_file()
}

pub(crate) fn mark_onboarding_completed(
    app_data_dir: &std::path::Path,
    preferences_json: &str,
) -> Result<(), String> {
    use std::io::Write;
    std::fs::create_dir_all(app_data_dir).map_err(|e| e.to_string())?;
    let payload = if preferences_json.trim().is_empty() {
        "{\"completed\":true}\n"
    } else {
        preferences_json
    };
    let tmp_path = app_data_dir.join("onboarding_completed.json.tmp");
    let final_path = app_data_dir.join(ONBOARDING_MARKER_FILE);
    {
        let mut file = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
        file.write_all(payload.as_bytes())
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp_path, &final_path).map_err(|e| e.to_string())
}

#[derive(Default)]
pub(crate) struct OnboardingCardBounds(std::sync::Mutex<Option<(f64, f64, f64, f64)>>);

/// Spawns the main Hilo cockpit window (hidden until its first frame finishes loading).
pub(crate) fn spawn_main_window(app: &AppHandle) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window("main") {
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(());
    }

    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Hilo")
        .inner_size(1440.0, 900.0)
        .min_inner_size(1024.0, 680.0)
        .resizable(true)
        .visible(false)
        .center();

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

/// Spawns the transparent, borderless full-screen first-run onboarding overlay window.
/// Stays hidden (`visible(false)`) until `onboarding_stage_ready_command` fires after a transparent paint,
/// preventing any opaque window flash on launch.
pub(crate) fn spawn_onboarding_window(app: &AppHandle) -> Result<(), String> {
    if app.get_webview_window("onboarding").is_some() {
        return Ok(());
    }

    let monitor = app
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| app.available_monitors().ok()?.into_iter().next());

    let (width, height, pos_x, pos_y) = if let Some(m) = monitor {
        let scale = m.scale_factor();
        let size = m.size().to_logical::<f64>(scale);
        let pos = m.position().to_logical::<f64>(scale);
        (size.width, size.height, pos.x, pos.y)
    } else {
        (1440.0, 900.0, 0.0, 0.0)
    };

    if let Some(bounds_state) = app.try_state::<OnboardingCardBounds>() {
        if let Ok(mut slot) = bounds_state.0.lock() {
            *slot = Some(((width - 840.0) / 2.0, (height - 530.0) / 2.0, 840.0, 530.0));
        }
    }

    let window = WebviewWindowBuilder::new(
        app,
        "onboarding",
        WebviewUrl::App("index.html?view=onboarding".into()),
    )
    .title("Welcome to Hilo")
    .inner_size(width, height)
    .position(pos_x, pos_y)
    .transparent(true)
    .decorations(false)
    .shadow(false)
    .resizable(false)
    .always_on_top(true)
    .visible(false)
    .focused(true)
    .build()
    .map_err(|error| error.to_string())?;

    let _ = window.set_ignore_cursor_events(false);

    let app_for_show = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if let Some(win) = app_for_show
            .get_webview_window("onboarding")
            .filter(|w| !w.is_visible().unwrap_or(true))
        {
            let _ = win.show();
            let _ = win.set_focus();
        }
    });

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut currently_ignoring = false;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(55)).await;
            let Some(win) = app_handle.get_webview_window("onboarding") else {
                break;
            };
            let rect = app_handle
                .try_state::<OnboardingCardBounds>()
                .and_then(|s| s.0.lock().ok().and_then(|g| *g));
            let Some((rx, ry, rw, rh)) = rect else {
                continue;
            };
            let (Ok(cursor), Ok(win_pos), Ok(scale)) = (
                win.cursor_position(),
                win.inner_position(),
                win.scale_factor(),
            ) else {
                continue;
            };
            let local_x = (cursor.x - f64::from(win_pos.x)) / scale;
            let local_y = (cursor.y - f64::from(win_pos.y)) / scale;
            let pad = 10.0;
            let inside_card = local_x >= rx - pad
                && local_x <= rx + rw + pad
                && local_y >= ry - pad
                && local_y <= ry + rh + pad;
            let should_ignore = !inside_card;
            if should_ignore != currently_ignoring
                && win.set_ignore_cursor_events(should_ignore).is_ok()
            {
                currently_ignoring = should_ignore;
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub fn onboarding_stage_ready_command(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("onboarding") {
        let _ = window.show();
        let _ = window.set_focus();
    }
    Ok(())
}

#[tauri::command]
pub fn report_onboarding_card_bounds_command(
    bounds: State<'_, OnboardingCardBounds>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    if width > 0.0 && height > 0.0 {
        if let Ok(mut slot) = bounds.0.lock() {
            *slot = Some((x, y, width, height));
        }
    }
}

#[tauri::command]
pub fn complete_first_run_onboarding_command(
    app: AppHandle,
    state: State<'_, DesktopAppState>,
    preferences_json: String,
) -> Result<(), String> {
    mark_onboarding_completed(&state.app_data_dir, &preferences_json)?;
    // Start the first post-onboarding session clean so no stale pre-install workspace cache
    // triggers unexpected OS folder permission, trust, or agent keychain dialogs on frame 1.
    let _ = std::fs::remove_file(state.app_data_dir.join("workspace_session_cache.bin"));
    spawn_main_window(&app)?;
    let _ = app.emit_to("main", ONBOARDING_COMPLETED_EVENT, &preferences_json);
    Ok(())
}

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

    #[test]
    fn onboarding_completion_marker_persists_inside_app_data_dir() {
        let data = tempfile::tempdir().unwrap();
        assert!(!has_completed_onboarding(data.path()));
        mark_onboarding_completed(data.path(), "{\"completed\":true,\"theme\":\"dark\"}").unwrap();
        assert!(has_completed_onboarding(data.path()));
    }
}
