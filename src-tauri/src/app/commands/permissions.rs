//! Meeting capture has a separate macOS permission from microphone capture.

use serde::Deserialize;

/// macOS privacy entries this command resets. Any other name still succeeds off
/// macOS, and on macOS it returns the same unknown-permission error.
#[derive(Debug, Clone)]
pub enum PermissionKind {
    Accessibility,
    InputMonitoring,
    Other(String),
}

impl PermissionKind {
    fn as_str(&self) -> &str {
        match self {
            Self::Accessibility => "accessibility",
            Self::InputMonitoring => "input_monitoring",
            Self::Other(value) => value,
        }
    }
}

impl<'de> Deserialize<'de> for PermissionKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let kind = String::deserialize(deserializer)?;
        Ok(match kind.as_str() {
            "accessibility" => Self::Accessibility,
            "input_monitoring" => Self::InputMonitoring,
            _ => Self::Other(kind),
        })
    }
}

#[derive(serde::Serialize)]
pub struct MeetingPermissions {
    pub microphone: String,
    pub system_audio: String,
}

#[cfg(any(target_os = "macos", test))]
fn supports_audio_taps(version: &str) -> bool {
    let mut parts = version.trim().split('.');
    match (
        parts.next().and_then(|p| p.parse::<u32>().ok()),
        parts.next().and_then(|p| p.parse::<u32>().ok()),
    ) {
        (Some(major), minor) => major > 14 || (major == 14 && minor.unwrap_or(0) >= 2),
        _ => false,
    }
}

/// An update can be a new app to macOS, which then asks about system audio
/// again. Ask a few seconds after launch while nothing is recording, rather than
/// as the first meeting starts. Only for someone who has recorded meetings
/// before: anyone else is not asked about system audio at launch.
pub(crate) fn recheck_system_audio_after_update(app: tauri::AppHandle) {
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    #[cfg(target_os = "macos")]
    if crate::library::storage::app_data_root().is_ok_and(|d| {
        std::fs::read_dir(d.join("meetings").join("audio")).is_ok_and(|mut files| files.next().is_some())
    }) {
        std::thread::spawn(move || {
            use tauri::Manager;
            std::thread::sleep(std::time::Duration::from_secs(5));
            let state = app.state::<crate::app::state::AudioState>();
            if state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(true) {
                return;
            }
            let status = system_audio_permission();
            log::info!("[PERMISSIONS] System audio for this build: {status}");
            if status == "undetermined" {
                let _ = meeting_record::permissions::request(meeting_record::Permission::SystemAudio);
            }
        });
    }
}

pub(crate) fn system_audio_permission() -> String {
    #[cfg(target_os = "macos")]
    {
        if !supports_audio_taps(&sysinfo::System::os_version().unwrap_or_default()) {
            return "unsupported".into();
        }
        match meeting_record::permissions::status(meeting_record::Permission::SystemAudio) {
            meeting_record::PermissionStatus::Granted => "granted",
            meeting_record::PermissionStatus::NotRequired => "not_required",
            meeting_record::PermissionStatus::Denied => "denied",
            meeting_record::PermissionStatus::Unknown => "undetermined",
        }
        .into()
    }
    #[cfg(target_os = "windows")]
    {
        "not_required".into()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "unsupported".into()
    }
}

#[tauri::command]
pub async fn check_meeting_permissions() -> Result<MeetingPermissions, String> {
    tauri::async_runtime::spawn_blocking(|| MeetingPermissions {
        microphone: check_microphone_permission_blocking(),
        system_audio: system_audio_permission(),
    })
    .await
    .map_err(|e| format!("Could not check meeting permissions: {e}"))
}

#[tauri::command]
pub async fn request_system_audio_permission() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        #[cfg(target_os = "macos")]
        if system_audio_permission() == "undetermined" {
            meeting_record::permissions::request(meeting_record::Permission::SystemAudio)
                .map_err(|e| format!("Could not request system audio permission: {e}"))?;
        }
        Ok(system_audio_permission())
    })
    .await
    .map_err(|e| format!("System audio permission request failed: {e}"))?
}

#[tauri::command]
pub fn open_system_audio_settings() {
    #[cfg(target_os = "macos")]
    open_macos_privacy_settings("Privacy_ScreenCapture");
}

/// Backstop for CLI, tray, and other starts that bypass the UI preflight. Run
/// before creating the WAV or opening either track; never substitute mic-only.
/// Asks macOS, which can block briefly: call it off the async runtime.
pub(crate) fn require_meeting_permissions() -> Result<(), String> {
    let system_audio = system_audio_permission();
    match system_audio.as_str() {
        "granted" | "not_required" => {},
        "unsupported" => return Err("Meeting audio capture is unsupported on this OS. On Mac, update to macOS 14.2 or later.".into()),
        _ => return Err("System audio permission is not granted. Allow Taurscribe in System Settings → Privacy & Security → Screen & System Audio Recording, then quit and reopen Taurscribe.".into()),
    }
    match check_microphone_permission_blocking().as_str() {
        "granted" => Ok(()),
        _ => Err(format!(
            "Microphone permission denied. Allow Taurscribe in {MICROPHONE_SETTINGS}."
        )),
    }
}

#[tauri::command]
pub fn retry_meeting_audio_capture() -> Result<(), String> {
    crate::audio::audio_dual_channel::request_system_audio_retry()
}

// ── Microphone permission check ───────────────────────────────────────────────

/// Read macOS authorization without opening a microphone or showing a dialog.
#[tauri::command]
pub async fn check_microphone_permission() -> String {
    tauri::async_runtime::spawn_blocking(check_microphone_permission_blocking)
        .await
        .unwrap_or_else(|_| "error".to_string())
}

#[cfg(any(target_os = "macos", test))]
fn microphone_authorization_name(status: i32) -> &'static str {
    match status {
        0 => "undetermined",
        1 => "restricted",
        2 => "denied",
        3 => "granted",
        _ => "error",
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn check_microphone_permission_blocking() -> String {
    extern "C" {
        fn taurscribe_microphone_authorization() -> i32;
    }
    microphone_authorization_name(unsafe { taurscribe_microphone_authorization() }).into()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn check_microphone_permission_blocking() -> String {
    "granted".into()
}

/// Ask AVFoundation directly. This does not depend on the selected device,
/// its sample format, or successfully constructing a recording stream.
#[tauri::command]
pub async fn request_microphone_permission() -> String {
    tauri::async_runtime::spawn_blocking(|| {
        #[cfg(target_os = "macos")]
        {
            extern "C" {
                fn taurscribe_request_microphone_authorization() -> i32;
            }
            microphone_authorization_name(unsafe { taurscribe_request_microphone_authorization() }).to_string()
        }
        #[cfg(not(target_os = "macos"))]
        {
            "granted".to_string()
        }
    })
    .await
    .unwrap_or_else(|_| "error".into())
}

#[cfg(test)]
mod microphone_permission_tests {
    #[test]
    fn native_authorization_states_do_not_confuse_errors_with_missing_consent() {
        for (raw, expected) in [
            (0, "undetermined"),
            (1, "restricted"),
            (2, "denied"),
            (3, "granted"),
            (-1, "error"),
            (9, "error"),
        ] {
            assert_eq!(super::microphone_authorization_name(raw), expected);
        }
    }
}

// ── Accessibility / Input Monitoring permission ───────────────────────────────

/// Returns true if this process is trusted for Accessibility (and therefore
/// Input Monitoring) on macOS. On all other platforms returns true immediately.
#[tauri::command]
pub fn check_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_accessibility_trusted(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Returns true if this process is trusted for Input Monitoring on macOS.
/// On all other platforms returns true immediately.
#[tauri::command]
pub fn check_input_monitoring_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_input_monitoring_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Clears a stale macOS grant for this app and asks again for the running copy.
///
/// Builds that are not signed with a stable certificate get a new identity each
/// time, so System Settings can show Taurscribe switched on while macOS still
/// refuses the current copy. Resetting Taurscribe's own entries removes that
/// stale switch; the request that follows adds this copy to the list.
///
/// Both kinds lead to the Accessibility switch: macOS counts it as permission to
/// see key presses too, and while it is off it refuses a separate Input
/// Monitoring request without showing anything.
/// Only Taurscribe's entries are touched. Returns whether access is granted now.
#[tauri::command]
pub async fn reset_macos_permission(kind: PermissionKind) -> Result<bool, String> {
    // tccutil and the permission check wait on macOS: not on the UI thread (audit F22).
    tauri::async_runtime::spawn_blocking(move || reset_macos_permission_blocking(kind))
        .await
        .map_err(|e| e.to_string())?
}

fn reset_macos_permission_blocking(kind: PermissionKind) -> Result<bool, String> {
    let shortcut = match kind.as_str() {
        "accessibility" => false,
        "input_monitoring" => true,
        _ => return Err(format!("Unknown permission: {}", kind.as_str())),
    };
    #[cfg(target_os = "macos")]
    {
        reset_macos_grant("ListenEvent");
        if !macos_accessibility_trusted(false) {
            reset_macos_grant("Accessibility");
            ask_in_new_process();
            open_macos_privacy_settings("Privacy_Accessibility");
        }
        Ok(if shortcut {
            macos_input_monitoring_trusted()
        } else {
            macos_accessibility_trusted(false)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = shortcut;
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
fn reset_macos_grant(service: &str) {
    if let Err(e) = std::process::Command::new("/usr/bin/tccutil")
        .args(["reset", service, &macos_bundle_id()])
        .output()
    {
        log::warn!("[permissions] tccutil reset {service} failed: {e}");
    }
}

/// Internal argument: a short-lived copy of the app that only asks macOS.
#[cfg(target_os = "macos")]
pub const ASK_FLAG: &str = "--_ask-permission";

/// Runs in that copy: puts the app in the Accessibility list.
#[cfg(target_os = "macos")]
pub fn run_ask() {
    macos_accessibility_trusted(true);
}

/// Asks from a fresh copy of the app. macOS answers a process that was once
/// refused from memory: no question, and nothing in the list to switch on.
#[cfg(target_os = "macos")]
fn ask_in_new_process() {
    let asked = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(ASK_FLAG).status());
    if let Err(e) = asked {
        log::warn!("[permissions] Could not ask for Accessibility: {e}");
    }
}

/// The running bundle's identifier ("taurscribe" unless it was changed).
#[cfg(target_os = "macos")]
fn macos_bundle_id() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(|c| c.join("Info.plist")))
        .and_then(|plist| std::fs::read_to_string(plist).ok())
        .and_then(|text| {
            let after = text.split("<key>CFBundleIdentifier</key>").nth(1)?;
            let value = after.split("<string>").nth(1)?.split("</string>").next()?;
            Some(value.trim().to_string())
        })
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .unwrap_or_else(|| "taurscribe".into())
}

/// Opens the macOS System Settings pane for Privacy & Security → Accessibility
/// so the user can grant permission without hunting for it. No-op on other OSes.
#[tauri::command]
pub fn open_accessibility_settings() {
    #[cfg(target_os = "macos")]
    {
        open_macos_privacy_settings("Privacy_Accessibility");
    }
}

/// Opens the macOS System Settings pane for Privacy & Security → Input Monitoring.
#[tauri::command]
pub fn open_input_monitoring_settings() {
    #[cfg(target_os = "macos")]
    {
        open_macos_privacy_settings("Privacy_ListenEvent");
    }
}

/// Where people switch the microphone on for Taurscribe.
#[cfg(target_os = "windows")]
pub(crate) const MICROPHONE_SETTINGS: &str = "Settings → Privacy & security → Microphone";
#[cfg(not(target_os = "windows"))]
pub(crate) const MICROPHONE_SETTINGS: &str = "System Settings → Privacy & Security → Microphone";

/// Opens the system's microphone privacy page. No-op on Linux, which has none.
#[tauri::command]
pub fn open_microphone_settings() {
    #[cfg(target_os = "macos")]
    open_macos_privacy_settings("Privacy_Microphone");
    #[cfg(target_os = "windows")]
    if let Err(e) = std::process::Command::new("explorer")
        .arg("ms-settings:privacy-microphone")
        .spawn()
    {
        log::warn!("[PERMISSIONS] Could not open the microphone settings: {e}");
    }
}

/// Shared Accessibility trust check used by the commands.
#[cfg(target_os = "macos")]
fn macos_accessibility_trusted(prompt: bool) -> bool {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;

    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: core_foundation::base::CFTypeRef) -> bool;
    }

    let key = CFString::new("AXTrustedCheckOptionPrompt");
    let value = if prompt {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);

    unsafe { AXIsProcessTrustedWithOptions(options.as_CFTypeRef()) }
}

/// Shared Input Monitoring trust check used by the commands.
#[cfg(target_os = "macos")]
fn macos_input_monitoring_trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
    }
    unsafe { CGPreflightListenEventAccess() }
}

#[cfg(target_os = "macos")]
pub(crate) fn open_macos_privacy_settings(anchor: &str) {
    let _ = std::process::Command::new("open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{}",
            anchor
        ))
        .spawn();
}

#[cfg(test)]
mod tests {
    #[test]
    fn audio_taps_require_macos_14_2() {
        for v in ["13.6", "14.0", "14.1.9", "", "unknown"] {
            assert!(!super::supports_audio_taps(v), "{v}");
        }
        for v in ["14.2", "14.7.1", "15.0", "26.0", " 26.1\n"] {
            assert!(super::supports_audio_taps(v), "{v}");
        }
    }
}
