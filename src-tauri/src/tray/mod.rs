#[cfg(target_os = "macos")]
mod app_icon;
mod icons;
mod status;
pub use icons::{
    reconcile_model_loaded_tray, setup_tray, update_tray_icon, update_tray_icon_with_meeting, update_tray_menu,
    update_tray_model_item,
};
pub use status::set as set_status;

/// Redraws the tooltip and menu from what the tray already shows (after a
/// notice such as low memory comes or goes).
pub fn refresh(app: &tauri::AppHandle) {
    use tauri::Manager;
    let _ = status::render(app);
    let loaded = app
        .try_state::<crate::state::AudioState>()
        .is_some_and(|s| s.model_loaded.load(std::sync::atomic::Ordering::Relaxed));
    let meeting = status::current_meeting_full();
    let info = meeting.as_ref().map(|(p, _, pid)| (p.as_str(), pid.unwrap_or(0)));
    update_tray_menu(app, loaded, info, status::is_recording());
}
