//! Main window and dictation overlay commands, plus opening app folders.
use tauri::Manager;

/// Shows the main window. Called by the frontend once it has finished its own
/// initialization so the user never sees a loading state when the window opens.
/// Set once the frontend has asked to show the window (see lib.rs's startup
/// fallback, which shows it anyway if the frontend never does).
pub static MAIN_WINDOW_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
pub fn show_main_window(app: tauri::AppHandle) {
    if !MAIN_WINDOW_REQUESTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        crate::startup_step("window shown");
    }
    if let Some(window) = app.get_webview_window("main") {
        // macOS: appear on all Spaces so the window can be focused from any Space.
        let _ = window.set_visible_on_all_workspaces(true);
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[tauri::command]
pub fn show_overlay(app: tauri::AppHandle) {
    crate::overlay::show(&app);
}

#[tauri::command]
pub fn hide_overlay(app: tauri::AppHandle) {
    crate::overlay::hide(&app);
}

#[tauri::command]
pub fn get_overlay_state() -> Option<crate::overlay::OverlayStatePayload> {
    crate::overlay::current_state()
}

/// Updates the overlay phase from the frontend.
/// macOS  → updates native NSPanel + egui context directly.
/// Win/Linux → emits "overlay-state" to the WebView overlay window.
// Each argument is a field of the IPC call from the frontend.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub fn set_overlay_state(
    app: tauri::AppHandle,
    phase: String,
    text: Option<String>,
    ms: Option<u64>,
    engine: Option<String>,
    profile: Option<String>,
    queued: Option<u32>,
    waiting: Option<u32>,
    words: Option<Vec<String>>,
) {
    // A few short terms: the overlay has room for little more.
    let words = words.map(|w| w.into_iter().take(4).map(|t| t.chars().take(40).collect()).collect());
    crate::overlay::set_state(
        &app,
        crate::overlay::OverlayStatePayload {
            phase,
            text,
            ms,
            engine,
            profile,
            queued,
            waiting,
            words,
        },
    );
}

/// Relaunches the application process. Used after the user grants a permission
/// that requires a restart (e.g. Accessibility on macOS) to take effect.
#[tauri::command]
pub fn relaunch_app(app: tauri::AppHandle) {
    app.restart();
}

/// Open one of the app's storage folders in the system file manager.
///
/// `folder` is one of: "models", "recordings", "meetings", "settings"
/// - "models"     → opens %LOCALAPPDATA%\Taurscribe\models\
/// - "recordings" → opens %LOCALAPPDATA%\Taurscribe\temp\
/// - "settings"   → reveals settings.json in its parent folder
#[tauri::command]
pub fn open_app_folder(app: tauri::AppHandle, folder: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;

    let base = crate::storage::app_data_root()?;

    let path = match folder.as_str() {
        "models" => crate::utils::get_models_dir()?,
        "recordings" => base.join("temp"),
        "meetings" => crate::commands::meetings::get_meetings_dir()?,
        "settings" => base.clone(), // open the parent directory; settings.json lives here
        "logs" => crate::log_file::dir()?,
        _ => return Err(format!("Unknown folder: {}", folder)),
    };

    // Ensure the directory exists before trying to open it.
    if !path.exists() {
        std::fs::create_dir_all(&path).map_err(|e| format!("Could not create directory {}: {}", path.display(), e))?;
    }

    app.opener()
        .open_path(path.to_string_lossy().as_ref(), None::<&str>)
        .map_err(|e| format!("Failed to open folder: {}", e))
}
