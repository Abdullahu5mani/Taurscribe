//! Main window and dictation overlay commands, plus opening app folders.
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Manager;

/// Overlay phases the app already sends. Any other string is forwarded unchanged.
#[derive(Debug, Clone)]
pub enum OverlayPhase {
    Recording,
    Paused,
    Transcribing,
    Correcting,
    Done,
    TooShort,
    NothingHeard,
    PasteFailed,
    Cancelled,
    Hidden,
    NoModel,
    ModelLoading,
    Other(String),
}

impl OverlayPhase {
    fn as_wire(&self) -> &str {
        match self {
            Self::Recording => "recording",
            Self::Paused => "paused",
            Self::Transcribing => "transcribing",
            Self::Correcting => "correcting",
            Self::Done => "done",
            Self::TooShort => "too_short",
            Self::NothingHeard => "nothing_heard",
            Self::PasteFailed => "paste_failed",
            Self::Cancelled => "cancelled",
            Self::Hidden => "hidden",
            Self::NoModel => "no_model",
            Self::ModelLoading => "model_loading",
            Self::Other(value) => value,
        }
    }
}

impl<'de> Deserialize<'de> for OverlayPhase {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "recording" => Self::Recording,
            "paused" => Self::Paused,
            "transcribing" => Self::Transcribing,
            "correcting" => Self::Correcting,
            "done" => Self::Done,
            "too_short" => Self::TooShort,
            "nothing_heard" => Self::NothingHeard,
            "paste_failed" => Self::PasteFailed,
            "cancelled" => Self::Cancelled,
            "hidden" => Self::Hidden,
            "no_model" => Self::NoModel,
            "model_loading" => Self::ModelLoading,
            _ => Self::Other(value),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub enum AppFolder {
    Models,
    Recordings,
    Meetings,
    Settings,
    Logs,
}

impl<'de> Deserialize<'de> for AppFolder {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let folder = String::deserialize(deserializer)?;
        match folder.as_str() {
            "models" => Ok(Self::Models),
            "recordings" => Ok(Self::Recordings),
            "meetings" => Ok(Self::Meetings),
            "settings" => Ok(Self::Settings),
            "logs" => Ok(Self::Logs),
            _ => Err(serde::de::Error::custom(format!("Unknown folder: {folder}"))),
        }
    }
}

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
    }
    reveal_main_window(&app);
}

/// Whether the menu-bar icon is shown (Settings → General); kept in step by
/// `set_tray_icon_visible` and at startup.
pub static TRAY_ICON_SHOWN: AtomicBool = AtomicBool::new(true);
/// Whether Taurscribe currently has a Dock icon (macOS).
static DOCK_ICON_SHOWN: AtomicBool = AtomicBool::new(true);

/// macOS: gives Taurscribe a Dock icon or takes it away. With its window
/// closed to the menu bar it runs without one (an "accessory" app, as Handy
/// does): macOS then puts the dictation overlay over other apps' full-screen
/// Spaces more reliably. Without a menu-bar icon it keeps the Dock icon, the
/// only way back to the window. Elsewhere this does nothing.
pub fn set_dock_icon(app: &tauri::AppHandle, shown: bool) {
    let shown = shown || !TRAY_ICON_SHOWN.load(Ordering::Relaxed);
    if DOCK_ICON_SHOWN.swap(shown, Ordering::Relaxed) == shown {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let policy = if shown {
            tauri::ActivationPolicy::Regular
        } else {
            tauri::ActivationPolicy::Accessory
        };
        match app.set_activation_policy(policy) {
            Ok(()) => log::info!("[WINDOW] Dock icon {}", if shown { "shown" } else { "hidden" }),
            Err(e) => log::warn!("[WINDOW] Couldn't change the Dock icon: {e}"),
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Startup: whether Taurscribe already runs without a Dock icon (it launched
/// hidden, see lib.rs).
pub fn dock_icon_hidden_at_launch() {
    DOCK_ICON_SHOWN.store(false, Ordering::Relaxed);
}

/// Shows, restores and focuses the main window, with its Dock icon back.
/// Every way back to the window (tray click or menu, Dock, a second launch,
/// the startup fallback) comes through here, so this is where the frontend
/// learns the window is visible again (it set itself hidden on close).
pub fn reveal_main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    use tauri::Emitter;
    let window = app.get_webview_window("main")?;
    set_dock_icon(app, true);
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    let _ = window.emit(crate::events::WINDOW_RESTORED, ());
    Some(window)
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
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub fn set_overlay_state(
    app: tauri::AppHandle,
    phase: OverlayPhase,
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
            phase: phase.as_wire().to_string(),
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
#[tauri::command]
pub fn open_app_folder(app: tauri::AppHandle, folder: AppFolder) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;

    let base = crate::storage::app_data_root()?;

    let path = match folder {
        AppFolder::Models => crate::utils::get_models_dir()?,
        AppFolder::Recordings => base.join("temp"),
        AppFolder::Meetings => crate::commands::meetings::get_meetings_dir()?,
        AppFolder::Settings => base.clone(),
        AppFolder::Logs => crate::log_file::dir()?,
    };

    if !path.exists() {
        std::fs::create_dir_all(&path).map_err(|e| format!("Could not create directory {}: {}", path.display(), e))?;
    }

    app.opener()
        .open_path(path.to_string_lossy().as_ref(), None::<&str>)
        .map_err(|e| format!("Failed to open folder: {}", e))
}
