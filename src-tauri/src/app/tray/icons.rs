use crate::app::state::AudioState;
use crate::app::types::AppState;
use std::sync::atomic::Ordering;
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager};

/// Sets the tray to `state`, keeping the current call (if any).
pub fn update_tray_icon(app: &AppHandle, state: AppState) -> Result<(), String> {
    super::status::set_keeping_meeting(app, state)
}

/// Sets the tray to `state` for the given call (None = no call).
pub fn update_tray_icon_with_meeting(
    app: &AppHandle,
    state: AppState,
    meeting_platform: Option<&str>,
    meeting_process: Option<&str>,
    meeting_pid: Option<u32>,
) -> Result<(), String> {
    super::status::set(app, state, meeting_platform, meeting_process, meeting_pid, None)
}

/// Replaces the tray context menu: "Unload Model" when loaded, "Load Model" when a model
/// exists on disk for the active engine but is not loaded, or a disabled "No model found".
/// Keeps any detected call and recording state in the menu, and refreshes the idle
/// tooltip (set at startup, before a model has loaded).
pub fn update_tray_model_item(app: &AppHandle, loaded: bool) {
    let Some(state) = app.try_state::<AudioState>() else {
        return update_tray_menu(app, loaded, None, false);
    };
    let is_recording = state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
    let meeting = state.meeting_detector.get_status().active_meetings.into_iter().next();
    crate::meetings::meeting_ignore::set_tray_call(meeting.as_ref());
    update_tray_menu(
        app,
        loaded,
        meeting.as_ref().map(|m| (m.platform.as_str(), m.pid)),
        is_recording,
    );
    if !is_recording && meeting.is_none() {
        let _ = super::status::render(app);
    }
}

/// Replaces the tray context menu with meeting and recording metadata.
pub fn update_tray_menu(app: &AppHandle, loaded: bool, meeting_info: Option<(&str, u32)>, is_recording: bool) {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    let Some(tray) = app.tray_by_id("main-tray") else {
        return;
    };
    let state = app.state::<AudioState>();
    let has_downloaded = state.active_engine_has_downloaded_model();
    let (model_action_label, model_action_enabled) = if loaded {
        ("Unload Model", true)
    } else if has_downloaded {
        ("Load Model", true)
    } else {
        ("No model found", false)
    };

    let Ok(menu) = Menu::new(app) else {
        return;
    };

    // What went wrong, while an error-like state is showing; otherwise,
    // when not recording, whether the shortcut can be used yet.
    let status_line =
        super::status::menu_status_line().or_else(|| (!is_recording).then(|| super::status::menu_ready_line(app)));
    if let Some(line) = status_line {
        if let Ok(item) = MenuItem::with_id(app, "status_line", line, false, None::<&str>) {
            let _ = menu.append(&item);
        }
        if let Ok(sep) = PredefinedMenuItem::separator(app) {
            let _ = menu.append(&sep);
        }
    }

    // Memory is low (Windows): what's using it, until it frees up.
    if let Some(lines) = crate::app::low_memory::tray_notice() {
        for (i, line) in lines.into_iter().enumerate() {
            if let Ok(item) = MenuItem::with_id(app, format!("low_memory_{i}"), line, false, None::<&str>) {
                let _ = menu.append(&item);
            }
        }
        if let Ok(sep) = PredefinedMenuItem::separator(app) {
            let _ = menu.append(&sep);
        }
    }

    if let Some((plat, pid)) = meeting_info {
        let plat = super::status::platform_display_name(plat);
        let status_label = if is_recording && super::status::records_call(app) {
            format!("🔴 Recording: {} (PID {})", plat, pid)
        } else {
            format!("🟢 Active Call: {} (PID {})", plat, pid)
        };
        if let Ok(item) = MenuItem::with_id(app, "meeting_status", status_label, false, None::<&str>) {
            let _ = menu.append(&item);
        }
        if !is_recording {
            if let Ok(item) = MenuItem::with_id(
                app,
                "meeting_record",
                format!("Record {} Call", plat),
                true,
                None::<&str>,
            ) {
                let _ = menu.append(&item);
            }
        }
        // A website that holds the mic without being a call (dictating into
        // ChatGPT): never treat it as one again.
        if let Some(site) = crate::meetings::meeting_ignore::tray_site(pid) {
            if let Ok(item) = MenuItem::with_id(
                app,
                "meeting_ignore_site",
                format!("Ignore Meetings from {site}"),
                true,
                None::<&str>,
            ) {
                let _ = menu.append(&item);
            }
        }
        if let Ok(sep) = PredefinedMenuItem::separator(app) {
            let _ = menu.append(&sep);
        }
    }

    if let Ok(show_item) = MenuItem::with_id(app, "show", "Show Taurscribe", true, None::<&str>) {
        let _ = menu.append(&show_item);
    }
    if let Ok(copy_item) = MenuItem::with_id(app, COPY_LAST_ID, COPY_LAST_LABEL, true, None::<&str>) {
        let _ = menu.append(&copy_item);
    }
    if let Ok(unload_item) = MenuItem::with_id(app, "unload", model_action_label, model_action_enabled, None::<&str>) {
        let _ = menu.append(&unload_item);
    }
    // Separator above Exit, as in the startup menu (it used to trail after Exit).
    if let Ok(separator) = PredefinedMenuItem::separator(app) {
        let _ = menu.append(&separator);
    }
    if let Ok(quit_item) = MenuItem::with_id(app, "quit", "Exit", true, None::<&str>) {
        let _ = menu.append(&quit_item);
    }

    let _ = tray.set_menu(Some(menu));
}

/// After a failed load or switch, align `model_loaded` and tray with whichever engine
/// actually holds a model (possibly none). Avoids a stuck "loaded" UI when unload
/// succeeded but the new init failed.
pub fn reconcile_model_loaded_tray(app: &AppHandle, state: &AudioState) {
    // Snapshots, not engine locks: this runs from tray callbacks on the main thread.
    let loaded = state.any_asr_loaded();
    state.model_loaded.store(loaded, Ordering::Relaxed);
    update_tray_model_item(app, loaded);
}

/// Menu events arrive on the UI thread (AppKit's main thread on macOS):
/// slow work goes to its own thread.
fn off_menu_thread(work: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("tray-action".into())
        .spawn(work)
        .expect("create tray action thread")
}

fn do_unload(app: &AppHandle) {
    use tauri::Emitter;
    let state = app.state::<AudioState>();
    crate::app::low_memory::clear_deferred_load();

    // Guard: refuse to unload while loading is in progress
    if state.engine_loading.load(Ordering::Relaxed) {
        log::warn!("[TRAY] Unload requested while engine is loading — ignoring");
        return;
    }

    if let Err(e) = state.unload_all_loaded_asr() {
        log::warn!("[TRAY] Unload failed: {e}");
        return;
    }
    reconcile_model_loaded_tray(app, &state);
    let _ = app.emit(crate::app::events::MODEL_UNLOADED, ());
    let _ = crate::app::tray::update_tray_icon(app, AppState::Ready);
}

const COPY_LAST_ID: &str = "copy_last_transcript";
const COPY_LAST_LABEL: &str = "Copy Last Transcript";

/// Puts the newest dictation on the clipboard, for when its paste didn't land
/// (or went to the wrong window). Off the main thread: it reads the database.
fn copy_last_transcript(app: &tauri::AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let text = crate::library::commands::history::ensure_history_db()
            .and_then(|conn| crate::library::commands::history::latest_dictation_text(&conn));
        let (title, body) = match text {
            Ok(Some(text)) => {
                let _guard = crate::dictation::text_injection::CLIPBOARD_LOCK
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.clone())) {
                    Ok(()) => ("Last transcript copied".to_string(), copied_preview(&text)),
                    Err(e) => {
                        log::warn!("[TRAY] Couldn't copy the last transcript: {e}");
                        (
                            "Couldn't copy".to_string(),
                            "The clipboard isn't available right now. Try again.".to_string(),
                        )
                    }
                }
            }
            Ok(None) => (
                "Nothing to copy yet".to_string(),
                "Your dictations will show up here once you've made one.".to_string(),
            ),
            Err(e) => {
                log::warn!("[TRAY] Couldn't read the last transcript: {e}");
                (
                    "Couldn't copy".to_string(),
                    "Couldn't read your history. Open Taurscribe to copy it.".to_string(),
                )
            }
        };
        use tauri_plugin_notification::NotificationExt;
        let _ = app.notification().builder().title(&title).body(&body).show();
    });
}

/// The start of a copied transcript, for the notification ("Paste with Ctrl+V").
fn copied_preview(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = flat.chars().take(80).collect();
    let short = if flat.chars().count() > 80 {
        format!("{}…", short.trim_end())
    } else {
        short
    };
    let keys = if cfg!(target_os = "macos") { "Cmd+V" } else { "Ctrl+V" };
    format!("\u{201c}{short}\u{201d} Paste it with {keys}.")
}

/// Setup the system tray icon and menu (called from `setup()` closure)
pub fn setup_tray(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};

    super::status::warm_up();
    let starting = MenuItem::with_id(
        app,
        "status_line",
        "Starting… the shortcut isn't ready yet",
        false,
        None::<&str>,
    )?;
    let show_item = MenuItem::with_id(app, "show", "Show Taurscribe", true, None::<&str>)?;
    let copy_item = MenuItem::with_id(app, COPY_LAST_ID, COPY_LAST_LABEL, true, None::<&str>)?;
    let unload_item = MenuItem::with_id(app, "unload", "Unload Model", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Exit", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let top_separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[
            &starting,
            &top_separator,
            &show_item,
            &copy_item,
            &unload_item,
            &separator,
            &quit_item,
        ],
    )?;

    let builder = TrayIconBuilder::with_id("main-tray")
        .icon(tauri::include_image!("icons/tray/mac-loading-model.png"))
        .tooltip("Taurscribe — Starting… the shortcut isn't ready yet")
        .menu(&menu)
        .show_menu_on_left_click(false);

    let _tray = builder
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                crate::app::commands::window::reveal_main_window(app);
            }
            COPY_LAST_ID => copy_last_transcript(app),
            "unload" => {
                use crate::app::state::AudioState;
                // If model is loaded → unload it; otherwise open the window so
                // the user can click the Load Model button in the UI.
                let loaded = app.state::<AudioState>().model_loaded.load(Ordering::Relaxed);
                if loaded {
                    // Dropping several GB of weights (and waiting for an engine
                    // that's mid-transcription) froze the menu bar (audit F9).
                    let app = app.clone();
                    off_menu_thread(move || do_unload(&app));
                } else if let Some(window) = crate::app::commands::window::reveal_main_window(app) {
                    // "Load Model" loads (the window runs the same load as its
                    // Load button); it used to only open the window.
                    use tauri::Emitter;
                    let _ = window.emit(crate::app::events::TRAY_LOAD_MODEL, ());
                }
            }
            "meeting_record" => {
                use tauri::Emitter;
                if let Some(window) = crate::app::commands::window::reveal_main_window(app) {
                    let _ = window.emit(crate::app::events::START_MEETING_RECORDING, ());
                }
            }
            "meeting_ignore_site" => {
                use tauri::Emitter;
                // The window saves the list (settings.json is the frontend's)
                // and pushes it back, which ends the call.
                if let Some(site) = crate::meetings::meeting_ignore::tray_call_site() {
                    let _ = app.emit(crate::app::events::IGNORE_MEETING_SITE, site);
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            // Only open the window on left-click. Right-click is handled by
            // the context menu (.show_menu_on_left_click(false) already gates
            // menu display, but we must not intercept right-click here or
            // Windows never shows the menu).
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                // Also tells the frontend the window is back.
                crate::app::commands::window::reveal_main_window(tray.app_handle());
            }
        })
        .build(app)?;

    log::info!("[INFO] System tray icon created");
    Ok(())
}

#[cfg(test)]
mod copy_last_tests {
    #[test]
    fn tray_actions_run_off_the_menu_thread() {
        let caller = std::thread::current().id();
        let ran_on = super::off_menu_thread(|| {}).thread().id();
        assert_ne!(ran_on, caller);
    }

    use super::copied_preview;

    #[test]
    fn the_copied_notice_shows_the_start_of_the_text_and_how_to_paste() {
        let short = copied_preview("Hello  there\nworld");
        assert!(short.starts_with("\u{201c}Hello there world\u{201d}"), "{short}");
        assert!(short.contains("+V"));
        let long = copied_preview(&"word ".repeat(40));
        assert!(long.contains('\u{2026}'), "{long}");
        assert!(long.chars().count() < 120, "{long}");
    }
}
