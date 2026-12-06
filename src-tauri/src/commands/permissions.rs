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

// ── Remembered system-audio grant (macOS) ───────────────────────────────────
//
// meeting-record answers "is system audio allowed?" by building a throwaway tap
// and aggregate device, starting it and destroying it at once. It does that on
// the first check after every launch, which is right as the first meeting
// starts. On 2026-11-06 that teardown landed 1 ms after CoreAudio began starting
// the tap, with OBS and FineTune also tapping audio, and coreaudiod crashed:
// every app lost sound, the AirPods were re-routed and the meeting kept 4 s.
//
// So once a tap has worked, remember it for this exact build of the app (an
// unsigned rebuild is a new app to macOS and has to be allowed again) and skip
// the probe. A capture that fails to start forgets it, so a revoked grant is
// found by the next check.

/// Identity of the running build: a rebuild or update changes it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn build_identity() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(&exe).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("{}|{}|{}", exe.display(), meta.len(), modified))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn grant_marker() -> Option<std::path::PathBuf> {
    crate::storage::app_data_root()
        .ok()
        .map(|d| d.join("system-audio-granted"))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn remembered_grant_in(marker: &std::path::Path, identity: &str) -> bool {
    std::fs::read_to_string(marker).is_ok_and(|saved| saved.trim() == identity)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn remember_grant_in(marker: &std::path::Path, identity: &str) {
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(marker, identity) {
        log::warn!("[PERMISSIONS] Could not remember the system audio grant: {e}");
    }
}

/// A meeting tap started, so system audio is allowed for this build.
pub(crate) fn note_system_audio_works() {
    #[cfg(target_os = "macos")]
    if let (Some(marker), Some(id)) = (grant_marker(), build_identity()) {
        if !remembered_grant_in(&marker, &id) {
            remember_grant_in(&marker, &id);
        }
    }
}

/// A meeting tap failed to start: check properly next time.
pub(crate) fn forget_system_audio_grant() {
    #[cfg(target_os = "macos")]
    if let Some(marker) = grant_marker() {
        let _ = std::fs::remove_file(marker);
    }
}

/// After an update the remembered grant belongs to the old build, so the next
/// check has to build macOS's throwaway probe tap. Do that now, a few seconds
/// after launch while nothing is recording, rather than as the first meeting
/// starts. Only for someone who has recorded meetings before: anyone else is not
/// asked about system audio at launch.
pub(crate) fn recheck_system_audio_after_update(app: tauri::AppHandle) {
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    #[cfg(target_os = "macos")]
    if let (Some(marker), Some(id)) = (grant_marker(), build_identity()) {
        // Someone who has recorded meetings before (the record is new, so older
        // installs only have their recordings to show for it).
        let recorded_before = marker.exists()
            || marker.parent().is_some_and(|d| {
                std::fs::read_dir(d.join("meetings").join("audio")).is_ok_and(|mut files| files.next().is_some())
            });
        if recorded_before && !remembered_grant_in(&marker, &id) {
            std::thread::spawn(move || {
                use tauri::Manager;
                std::thread::sleep(std::time::Duration::from_secs(5));
                let state = app.state::<crate::state::AudioState>();
                if state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(true) {
                    return;
                }
                log::info!(
                    "[PERMISSIONS] Checking system audio for this build: {}",
                    system_audio_permission()
                );
            });
        }
    }
}

pub(crate) fn system_audio_permission() -> String {
    #[cfg(target_os = "macos")]
    {
        if !supports_audio_taps(&sysinfo::System::os_version().unwrap_or_default()) {
            return "unsupported".into();
        }
        if let (Some(marker), Some(id)) = (grant_marker(), build_identity()) {
            if remembered_grant_in(&marker, &id) {
                return "granted".into();
            }
        }
        let read = || -> String {
            match meeting_record::permissions::status(meeting_record::Permission::SystemAudio) {
                meeting_record::PermissionStatus::Granted => "granted",
                meeting_record::PermissionStatus::NotRequired => "not_required",
                meeting_record::PermissionStatus::Denied => "denied",
                meeting_record::PermissionStatus::Unknown => "undetermined",
            }
            .into()
        };
        // The library answers "unknown" if its probe has not finished within
        // 50 ms. A granted probe takes a little longer than that now (it waits
        // for the tap's first IO), so give it up to 1.5 s before saying
        // undetermined; a probe still blocked after that is a real prompt.
        let mut status = read();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while status == "undetermined" && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            status = read();
        }
        if status == "granted" {
            note_system_audio_works();
        }
        status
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
/// Blocks for up to 1.5 s on a system audio probe: call it off the async runtime.
pub(crate) fn require_meeting_permissions() -> Result<(), String> {
    let system_audio = system_audio_permission();
    match system_audio.as_str() {
        "granted" | "not_required" => {},
        "unsupported" => return Err("Meeting audio capture is unsupported on this OS. On Mac, update to macOS 14.2 or later.".into()),
        _ => return Err("System audio permission is not granted. Allow Taurscribe in System Settings → Privacy & Security → Screen & System Audio Recording, then quit and reopen Taurscribe.".into()),
    }
    match check_microphone_permission_blocking().as_str() {
        "granted" => Ok(()),
        _ => Err(
            "Microphone permission denied. Allow Taurscribe in System Settings → Privacy & Security → Microphone."
                .into(),
        ),
    }
}

#[tauri::command]
pub fn retry_meeting_audio_capture() -> Result<(), String> {
    crate::audio_dual_channel::request_system_audio_retry()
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

/// Requests macOS Accessibility trust. On first run, this can trigger the
/// system prompt. Returns the current trust state after requesting.
#[tauri::command]
pub fn request_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_accessibility_trusted(true)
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
        macos_input_monitoring_trusted(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Requests macOS Input Monitoring trust. On first run, this can trigger the
/// system prompt. Returns the current trust state after requesting.
#[tauri::command]
pub fn request_input_monitoring_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_input_monitoring_trusted(true)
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
/// refuses the current copy. Resetting Taurscribe's own entry removes that stale
/// switch; the request that follows adds this copy and shows the system prompt.
/// Only Taurscribe's entry is touched. Returns whether access is granted now.
#[tauri::command]
pub fn reset_macos_permission(kind: PermissionKind) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let service = match kind.as_str() {
            "accessibility" => "Accessibility",
            "input_monitoring" => "ListenEvent",
            _ => return Err(format!("Unknown permission: {}", kind.as_str())),
        };
        let bundle_id = macos_bundle_id();
        if let Err(e) = std::process::Command::new("/usr/bin/tccutil")
            .args(["reset", service, &bundle_id])
            .output()
        {
            log::warn!("[permissions] tccutil reset {service} failed: {e}");
        }
        let granted = if service == "Accessibility" {
            macos_accessibility_trusted(true)
        } else {
            macos_input_monitoring_trusted(true)
        };
        if !granted {
            open_macos_privacy_settings(if service == "Accessibility" {
                "Privacy_Accessibility"
            } else {
                "Privacy_ListenEvent"
            });
        }
        Ok(granted)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = kind;
        Ok(true)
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

/// Opens the macOS System Settings pane for Privacy & Security → Microphone.
#[tauri::command]
pub fn open_microphone_settings() {
    #[cfg(target_os = "macos")]
    {
        open_macos_privacy_settings("Privacy_Microphone");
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
///
/// Asking: `CGRequestListenEventAccess` alone often neither prompts nor puts
/// Taurscribe in System Settings → Input Monitoring (after a rebuild, or once
/// the one-time prompt was used), so the user had to add the app by hand.
/// IOKit's request is the documented Input Monitoring prompt, and trying to
/// open a listen-only keyboard tap makes macOS list the app either way, so the
/// user only has to turn its switch on.
#[cfg(target_os = "macos")]
fn macos_input_monitoring_trusted(prompt: bool) -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
        fn CGRequestListenEventAccess() -> bool;
    }
    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOHIDRequestAccess(request_type: u32) -> bool;
    }
    const IOHID_REQUEST_TYPE_LISTEN_EVENT: u32 = 1; // kIOHIDRequestTypeListenEvent

    unsafe {
        if !prompt {
            return CGPreflightListenEventAccess();
        }
        if CGRequestListenEventAccess() || IOHIDRequestAccess(IOHID_REQUEST_TYPE_LISTEN_EVENT) {
            return true;
        }
    }
    register_in_input_monitoring_list();
    unsafe { CGPreflightListenEventAccess() }
}

/// Tries to open a listen-only keyboard event tap and closes it at once. It
/// fails without access, but the attempt is what adds Taurscribe to the Input
/// Monitoring list in System Settings.
#[cfg(target_os = "macos")]
fn register_in_input_monitoring_list() {
    use std::ffi::c_void;
    type TapCallback = extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void;
    extern "C" fn pass_through(_proxy: *mut c_void, _kind: u32, event: *mut c_void, _info: *mut c_void) -> *mut c_void {
        event
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: TapCallback,
            user_info: *mut c_void,
        ) -> *mut c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFMachPortInvalidate(port: *mut c_void);
        fn CFRelease(object: *const c_void);
    }
    const SESSION_EVENT_TAP: u32 = 1; // kCGSessionEventTap
    const HEAD_INSERT: u32 = 0; // kCGHeadInsertEventTap
    const LISTEN_ONLY: u32 = 1; // kCGEventTapOptionListenOnly
    const KEY_DOWN_MASK: u64 = 1 << 10; // CGEventMaskBit(kCGEventKeyDown)
    unsafe {
        let tap = CGEventTapCreate(
            SESSION_EVENT_TAP,
            HEAD_INSERT,
            LISTEN_ONLY,
            KEY_DOWN_MASK,
            pass_through,
            std::ptr::null_mut(),
        );
        if !tap.is_null() {
            CFMachPortInvalidate(tap);
            CFRelease(tap);
        }
    }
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
    fn a_remembered_grant_belongs_to_one_build() {
        let dir = std::env::temp_dir().join(format!("ts-grant-{}", std::process::id()));
        let marker = dir.join("system-audio-granted");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!super::remembered_grant_in(&marker, "app|100|1"));
        super::remember_grant_in(&marker, "app|100|1");
        assert!(super::remembered_grant_in(&marker, "app|100|1"));
        // A rebuild (new size or time) has to be allowed again.
        assert!(!super::remembered_grant_in(&marker, "app|101|1"));
        assert!(!super::remembered_grant_in(&marker, "app|100|2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
