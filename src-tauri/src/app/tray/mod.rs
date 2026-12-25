#[cfg(target_os = "macos")]
mod app_icon;
mod icons;
mod status;
pub use icons::{
    reconcile_model_loaded_tray, setup_tray, update_tray_icon, update_tray_icon_with_meeting, update_tray_menu,
    update_tray_model_item,
};
#[cfg(target_os = "macos")]
pub use status::mark_shortcut_blocked;
pub use status::mark_shortcut_ready;
pub use status::refresh_app_badge;
pub use status::set as set_status;
pub use status::{is_recording, set_meeting as set_status_meeting};

/// Looks up a call's app and icon ahead of drawing it (macOS), so the main
/// thread drawing the tray finds them cached. Call off the main thread.
pub fn warm_meeting_icon(process: Option<&str>, pid: Option<u32>) {
    #[cfg(target_os = "macos")]
    let _ = app_icon::meeting_app_icon(process, pid, status::Dot::Green);
    #[cfg(not(target_os = "macos"))]
    let _ = (process, pid);
}

/// Redraws the tooltip and menu from what the tray already shows (after a
/// notice such as low memory comes or goes).
pub fn refresh(app: &tauri::AppHandle) {
    use tauri::Manager;
    let _ = status::render(app);
    let loaded = app
        .try_state::<crate::app::state::AudioState>()
        .is_some_and(|s| s.model_loaded.load(std::sync::atomic::Ordering::Relaxed));
    let meeting = status::current_meeting_full();
    let info = meeting.as_ref().map(|(p, _, pid)| (p.as_str(), pid.unwrap_or(0)));
    update_tray_menu(app, loaded, info, status::is_recording());
}
