//! Audio input devices and muting other apps' audio while recording.
use crate::lock::Recover as _;
use cpal::traits::{DeviceTrait, HostTrait};

/// Returns the names of all available audio input devices on this machine.
/// Sorts audio devices to prioritize virtual ALSA/PipeWire PCMs ("default", "sysdefault", "pipewire", "pulse")
/// over raw hardware handles ("hw:X,Y").
pub fn sort_audio_devices_by_priority(devices: &mut [String]) {
    devices.sort_by(|a, b| {
        let priority = |name: &str| {
            let n = name.to_lowercase();
            if n == "default" || n == "sysdefault" {
                0
            } else if n.contains("pipewire") {
                1
            } else if n.contains("pulse") {
                2
            } else if n.contains("hw:") {
                4
            } else {
                3
            }
        };
        priority(a).cmp(&priority(b))
    });
}

/// Lists available microphone devices.
///
/// macOS fix: Async with spawn_blocking because cpal device enumeration
/// touches CoreAudio, which can block and freeze the AppKit main thread.
#[tauri::command]
pub async fn list_input_devices() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(|| {
        let host = cpal::default_host();
        #[allow(unused_mut)]
        let mut list: Vec<String> = host
            .input_devices()
            .map(|devices| devices.filter_map(|d| d.name().ok()).collect())
            .unwrap_or_default();

        #[cfg(target_os = "linux")]
        {
            sort_audio_devices_by_priority(&mut list);
        }

        list
    })
    .await
    .unwrap_or_default()
}

/// Returns the name of the microphone that will actually be used for the next recording.
/// If the user has selected a specific device, returns that; otherwise returns the system default.
#[tauri::command]
pub async fn get_active_input_device(state: tauri::State<'_, crate::state::AudioState>) -> Result<String, String> {
    let preferred = state.selected_input_device.lock_or_recover().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        use cpal::traits::{DeviceTrait, HostTrait};
        let host = cpal::default_host();
        if let Some(name) = preferred {
            // Verify the preferred device still exists
            if let Ok(devices) = host.input_devices() {
                if devices
                    .into_iter()
                    .any(|d| d.name().ok().as_deref() == Some(name.as_str()))
                {
                    return Ok(name);
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            // On Linux, prioritize virtual PCM "default" or "pipewire" to avoid EBUSY contention
            if let Ok(devices) = host.input_devices() {
                for d in devices {
                    if let Ok(name) = d.name() {
                        if name == "default" || name.to_lowercase().contains("pipewire") || name == "pulse" {
                            return Ok(name);
                        }
                    }
                }
            }
        }

        // Fall back to system default
        host.default_input_device()
            .and_then(|d| d.name().ok())
            .ok_or_else(|| "No microphone found".to_string())
    })
    .await
    .map_err(|e| format!("{}", e))?
}

// ── System audio mute / unmute ────────────────────────────────────────────────

/// macOS fix: Async with spawn_blocking — system audio control
/// may involve CoreAudio calls that block.
#[tauri::command]
pub async fn mute_system_audio() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(crate::system_audio::mute)
        .await
        .map_err(|e| format!("mute_system_audio task failed: {}", e))?
}

/// macOS fix: Async with spawn_blocking — system audio control
/// may involve CoreAudio calls that block.
#[tauri::command]
pub async fn unmute_system_audio() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(crate::system_audio::unmute)
        .await
        .map_err(|e| format!("unmute_system_audio task failed: {}", e))?
}

#[cfg(test)]
mod tests {
    use super::sort_audio_devices_by_priority;

    fn sorted(devices: &[&str]) -> Vec<String> {
        let mut list: Vec<String> = devices.iter().map(|d| d.to_string()).collect();
        sort_audio_devices_by_priority(&mut list);
        list
    }

    #[test]
    fn empty_and_single_device_lists_are_left_alone() {
        assert!(sorted(&[]).is_empty());
        assert_eq!(sorted(&["hw:0,0"]), ["hw:0,0"]);
        assert_eq!(sorted(&["External USB Mic"]), ["External USB Mic"]);
    }

    #[test]
    fn system_defaults_come_first_and_raw_hardware_last_ignoring_case() {
        let list = sorted(&[
            "HW:1,0",
            "DEFAULT",
            "PipeWire-Output",
            "pulse",
            "hw:0,0",
            "SysDefault",
            "USB Mic",
        ]);
        assert!(
            list[..2]
                .iter()
                .all(|d| matches!(d.to_lowercase().as_str(), "default" | "sysdefault")),
            "{list:?}"
        );
        assert!(
            list[5..].iter().all(|d| d.to_lowercase().starts_with("hw:")),
            "{list:?}"
        );
    }

    #[test]
    fn unusual_names_do_not_break_the_order() {
        let list = sorted(&[
            "hw:0,0",
            "",
            "   ",
            "🎙️ Studio Microphone",
            "麦克风 输入",
            "\0\n\t",
            "pipewire-stream",
            "sysdefault",
        ]);
        assert_eq!(list[0], "sysdefault");
        assert_eq!(list[1], "pipewire-stream");
        assert_eq!(list.last().map(String::as_str), Some("hw:0,0"));
    }

    #[test]
    fn devices_of_equal_priority_keep_their_order() {
        let list = sorted(&["Alpha", "Beta", "Gamma", "hw:3,0", "hw:1,0", "hw:2,0"]);
        assert_eq!(list, ["Alpha", "Beta", "Gamma", "hw:3,0", "hw:1,0", "hw:2,0"]);
    }
}
