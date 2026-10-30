//! Mute / unmute system audio output during recording.
//!
//! - **Windows**: WASAPI — mutes every active render device.
//! - **macOS**: CoreAudio — restores the original output by its persistent UID.
//! - **Linux**: `pactl` (PulseAudio/PipeWire) with `amixer` (ALSA) fallback.
//!
//! Only what Taurscribe itself muted is ever restored. What was muted is written
//! to a marker file in the app data folder, so `unmute()` after a crash (it runs
//! at startup) restores exactly that and nothing else: a device the user had
//! muted stays muted, and an app launch never unmutes a muted computer.

use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// Serialises mute/unmute so a slow unmute cannot interleave with the next mute.
static LOCK: Mutex<()> = Mutex::new(());

/// What Taurscribe changed, and how to put it back.
#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
struct MutedByUs {
    /// Legacy macOS / Linux markers did not record which output was muted.
    #[serde(default)]
    system: bool,
    /// Linux: which tool muted it ("pactl" or "amixer").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    /// Devices we changed, identified by a persistent endpoint, UID, or sink name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    devices: Vec<MutedDevice>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct MutedDevice {
    id: String,
    /// Set when muting failed and the volume was lowered to 0 instead; the
    /// volume to restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_volume: Option<f32>,
}

impl MutedByUs {
    fn is_empty(&self) -> bool {
        !self.system && self.devices.is_empty()
    }
}

fn marker_path() -> Option<std::path::PathBuf> {
    crate::storage::app_data_root()
        .ok()
        .map(|d| d.join("audio-muted-by-taurscribe.json"))
}

fn load_marker() -> Option<MutedByUs> {
    let text = std::fs::read_to_string(marker_path()?).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_marker(state: &MutedByUs) {
    let Some(path) = marker_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(state) {
        if let Err(e) = std::fs::write(&path, json) {
            log::warn!("[AUDIO] Could not record mute state: {}", e);
        }
    }
}

fn clear_marker() {
    if let Some(path) = marker_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// Mutes system output for a recording. Outputs that are already muted are left
/// alone (and are not unmuted later).
pub fn mute() -> Result<(), String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // A previous mute that was never restored (e.g. two mutes in a row) is
    // still ours: keep its record so the later unmute restores it.
    let mut state = load_marker().unwrap_or_default();
    platform::mute(&mut state)?;
    if state.is_empty() {
        clear_marker();
    } else {
        save_marker(&state);
    }
    Ok(())
}

/// Restores whatever `mute()` changed. Does nothing when Taurscribe muted
/// nothing, so it is safe to call at startup, on exit and after every recording.
pub fn unmute() -> Result<(), String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut state) = load_marker() else {
        return Ok(());
    };
    let had_changes = !state.devices.is_empty();
    // Old macOS/Linux markers cannot identify the original output. Guessing
    // the current default could unmute a different, deliberately muted device.
    if state.system {
        log::warn!("[AUDIO] An old mute record has no device identity; restore the original output manually");
        state.system = false;
    }
    let result = platform::unmute(&mut state);
    if state.is_empty() {
        clear_marker();
    } else {
        // Keep only failed restorations so a disconnected output can be retried
        // after reconnecting. Never forget it just because a command failed.
        save_marker(&state);
    }
    if result.is_ok() && had_changes {
        log::info!("[AUDIO] System audio restored after recording");
    }
    result
}

// The identity is resolved once, before reading or changing mute state. The
// default may change between any of those operations.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn mute_output(
    state: &mut MutedByUs,
    id: String,
    is_muted: impl FnOnce(&str) -> Result<bool, String>,
    set_muted: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    if state.devices.iter().any(|d| d.id == id) || is_muted(&id)? {
        return Ok(());
    }
    set_muted(&id)?;
    state.devices.push(MutedDevice {
        id,
        previous_volume: None,
    });
    Ok(())
}

fn restore_outputs(
    state: &mut MutedByUs,
    mut restore: impl FnMut(&MutedDevice) -> Result<(), String>,
) -> Result<(), String> {
    let mut errors = Vec::new();
    state.devices.retain(|device| match restore(device) {
        Ok(()) => false,
        Err(error) => {
            errors.push(error);
            true
        }
    });
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

// ── Windows implementation ──────────────────────────────────────────────────

#[cfg(target_os = "windows")]
mod platform {
    use super::{MutedByUs, MutedDevice};
    use windows::core::{Error as WinError, PCWSTR};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{
        eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    /// Initialises COM for this call and uninitialises it on drop (only when this
    /// call was the one that initialised it).
    struct ComScope(bool);

    impl ComScope {
        fn enter() -> Result<Self, String> {
            const RPC_E_CHANGED_MODE: i32 = 0x80010106u32 as i32;
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_ok() {
                Ok(ComScope(true))
            } else if hr.0 == RPC_E_CHANGED_MODE {
                Ok(ComScope(false))
            } else {
                Err(format!("COM init failed: {}", WinError::from(hr)))
            }
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn enumerator() -> Result<IMMDeviceEnumerator, String> {
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("Failed to create device enumerator: {}", e))
    }

    fn device_id(device: &IMMDevice) -> Option<String> {
        unsafe {
            let raw = device.GetId().ok()?;
            let id = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const _));
            id
        }
    }

    pub fn mute(state: &mut MutedByUs) -> Result<(), String> {
        let _com = ComScope::enter()?;
        let enumerator = enumerator()?;
        unsafe {
            let collection = enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
                .map_err(|e| format!("Failed to list audio outputs: {}", e))?;
            let count = collection.GetCount().unwrap_or(0);
            for i in 0..count {
                let Ok(device) = collection.Item(i) else {
                    continue;
                };
                let Some(id) = device_id(&device) else {
                    continue;
                };
                if state.devices.iter().any(|d| d.id == id) {
                    continue; // already ours from an earlier mute
                }
                let Ok(volume) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) else {
                    continue;
                };
                match volume.GetMute() {
                    Ok(muted) if muted.as_bool() => continue, // the user's mute: leave it
                    Ok(_) => {}
                    Err(_) => continue,
                }
                if volume.SetMute(true, std::ptr::null()).is_ok() {
                    state.devices.push(MutedDevice {
                        id,
                        previous_volume: None,
                    });
                } else if let Ok(previous) = volume.GetMasterVolumeLevelScalar() {
                    if volume.SetMasterVolumeLevelScalar(0.0, std::ptr::null()).is_ok() {
                        state.devices.push(MutedDevice {
                            id,
                            previous_volume: Some(previous),
                        });
                    }
                }
            }
        }
        if !state.devices.is_empty() {
            log::info!(
                "[AUDIO] System audio muted for recording ({} device(s))",
                state.devices.len()
            );
        } else {
            log::info!("[AUDIO] System audio was already muted, skipping");
        }
        Ok(())
    }

    pub fn unmute(state: &mut MutedByUs) -> Result<(), String> {
        if state.devices.is_empty() {
            return Ok(());
        }
        let _com = ComScope::enter()?;
        let enumerator = enumerator()?;
        super::restore_outputs(state, |muted| {
            let wide: Vec<u16> = muted.id.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let device = enumerator
                    .GetDevice(PCWSTR(wide.as_ptr()))
                    .map_err(|e| format!("Muted output is unavailable: {e}"))?;
                let volume = device
                    .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                    .map_err(|e| format!("Cannot access muted output: {e}"))?;
                match muted.previous_volume {
                    Some(level) => volume.SetMasterVolumeLevelScalar(level, std::ptr::null()),
                    None => volume.SetMute(false, std::ptr::null()),
                }
                .map_err(|e| format!("Cannot restore muted output: {e}"))
            }
        })
    }
}

// ── macOS implementation (CoreAudio) ─────────────────────────────────────────

#[cfg(target_os = "macos")]
mod platform {
    use super::MutedByUs;
    use core_foundation::{
        base::TCFType,
        string::{CFString, CFStringRef},
    };
    use std::{ffi::c_void, mem::size_of, ptr};

    const SYSTEM: u32 = 1;
    const GLOBAL: u32 = u32::from_be_bytes(*b"glob");
    const OUTPUT: u32 = u32::from_be_bytes(*b"outp");

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
        fn AudioObjectSetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: u32,
            data: *const c_void,
        ) -> i32;
    }

    fn read<T: Copy>(
        object: u32,
        selector: [u8; 4],
        scope: u32,
        value: &mut T,
        qualifier: Option<&CFStringRef>,
    ) -> Result<(), String> {
        let address = Address {
            selector: u32::from_be_bytes(selector),
            scope,
            element: 0,
        };
        let mut size = size_of::<T>() as u32;
        let (qualifier_size, qualifier) = qualifier.map_or((0, ptr::null()), |q| {
            (size_of::<CFStringRef>() as u32, q as *const _ as *const c_void)
        });
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                &address,
                qualifier_size,
                qualifier,
                &mut size,
                value as *mut T as *mut c_void,
            )
        };
        if status == 0 && size == size_of::<T>() as u32 {
            Ok(())
        } else {
            Err(format!("Cannot read output audio property: {status}"))
        }
    }

    pub(super) fn default_output_uid() -> Result<String, String> {
        let mut device = 0u32;
        read(SYSTEM, *b"dOut", GLOBAL, &mut device, None)?;
        if device == 0 {
            return Err("No default output device".into());
        }
        let mut uid: CFStringRef = ptr::null();
        read(device, *b"uid ", GLOBAL, &mut uid, None)?;
        if uid.is_null() {
            return Err("Output has no persistent identity".into());
        }
        Ok(unsafe { CFString::wrap_under_create_rule(uid) }.to_string())
    }

    pub(super) fn device_for_uid(uid: &str) -> Result<u32, String> {
        let uid = CFString::new(uid);
        let mut device = 0u32;
        read(SYSTEM, *b"uidd", GLOBAL, &mut device, Some(&uid.as_concrete_TypeRef()))?;
        if device == 0 {
            Err("The muted output is disconnected".into())
        } else {
            Ok(device)
        }
    }

    fn is_muted(uid: &str) -> Result<bool, String> {
        let mut muted = 0u32;
        read(device_for_uid(uid)?, *b"mute", OUTPUT, &mut muted, None)?;
        Ok(muted != 0)
    }

    fn set_muted(uid: &str, muted: bool) -> Result<(), String> {
        let device = device_for_uid(uid)?;
        let address = Address {
            selector: u32::from_be_bytes(*b"mute"),
            scope: OUTPUT,
            element: 0,
        };
        let value = u32::from(muted);
        let status = unsafe {
            AudioObjectSetPropertyData(
                device,
                &address,
                0,
                ptr::null(),
                size_of::<u32>() as u32,
                &value as *const _ as *const c_void,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("Cannot change output mute state: {status}"))
        }
    }

    pub fn mute(state: &mut MutedByUs) -> Result<(), String> {
        super::mute_output(state, default_output_uid()?, is_muted, |id| set_muted(id, true))
    }

    pub fn unmute(state: &mut MutedByUs) -> Result<(), String> {
        super::restore_outputs(state, |device| set_muted(&device.id, false))
    }
}

// ── Linux implementation (PulseAudio/PipeWire → ALSA fallback) ─────────────────

#[cfg(target_os = "linux")]
use linux as platform;

// Compile the command construction in macOS/Windows tests too. The tests inject
// a runner; they never execute pactl/amixer or change the host's audio settings.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux {
    use super::MutedByUs;

    fn command(tool: &str, args: &[&str]) -> Result<String, String> {
        let output = std::process::Command::new(tool)
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("{tool} failed: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "{tool} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    pub fn mute(state: &mut MutedByUs) -> Result<(), String> {
        mute_with(state, &command)
    }
    pub fn unmute(state: &mut MutedByUs) -> Result<(), String> {
        unmute_with(state, &command)
    }

    pub(super) fn mute_with(
        state: &mut MutedByUs,
        run: &impl Fn(&str, &[&str]) -> Result<String, String>,
    ) -> Result<(), String> {
        let pending_tool = (!state.devices.is_empty()).then_some(state.tool.as_deref()).flatten();
        // Resolve a concrete sink once. @DEFAULT_SINK@ can refer to a different
        // output by the time the user stops recording.
        if pending_tool != Some("amixer") {
            match run("pactl", &["get-default-sink"]) {
                Ok(id) if !id.is_empty() && !id.starts_with('@') => {
                    state.tool = Some("pactl".into());
                    return super::mute_output(
                        state,
                        id,
                        |id| match run("pactl", &["get-sink-mute", id])?.split_whitespace().last() {
                            Some("yes" | "true") => Ok(true),
                            Some("no" | "false") => Ok(false),
                            _ => Err("Cannot determine output mute state".into()),
                        },
                        |id| run("pactl", &["set-sink-mute", id, "1"]).map(|_| ()),
                    );
                }
                Err(error) if pending_tool == Some("pactl") => return Err(error),
                _ if pending_tool == Some("pactl") => return Err("No concrete PulseAudio output".into()),
                _ => {}
            }
        }
        // amixer info prints the ALSA card ID, not just its current index.
        // Refuse to mutate an anonymous/default control we cannot restore.
        let info = run("amixer", &["-D", "default", "info"])?;
        let card = info
            .lines()
            .find(|line| line.starts_with("Card "))
            .and_then(|line| line.split('\'').nth(1))
            .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .ok_or("Cannot identify the default ALSA card")?;
        let id = format!("hw:{card}");
        state.tool = Some("amixer".into());
        super::mute_output(
            state,
            id,
            |id| {
                let output = run("amixer", &["-D", id, "get", "Master"])?;
                if output.contains("[off]") {
                    Ok(true)
                } else if output.contains("[on]") {
                    Ok(false)
                } else {
                    Err("Cannot determine ALSA output mute state".into())
                }
            },
            |id| run("amixer", &["-D", id, "set", "Master", "mute"]).map(|_| ()),
        )
    }

    pub(super) fn unmute_with(
        state: &mut MutedByUs,
        run: &impl Fn(&str, &[&str]) -> Result<String, String>,
    ) -> Result<(), String> {
        let tool = state.tool.clone();
        super::restore_outputs(state, |device| match tool.as_deref() {
            Some("pactl") => run("pactl", &["set-sink-mute", &device.id, "0"]).map(|_| ()),
            Some("amixer") => run("amixer", &["-D", &device.id, "set", "Master", "unmute"]).map(|_| ()),
            _ => Err("Mute record has no audio backend".into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn marker_round_trips_device_volumes() {
        let state = MutedByUs {
            system: false,
            tool: None,
            devices: vec![
                MutedDevice {
                    id: "{0.0.0}.{abc}".into(),
                    previous_volume: None,
                },
                MutedDevice {
                    id: "{0.0.0}.{def}".into(),
                    previous_volume: Some(0.4),
                },
            ],
        };
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<MutedByUs>(&json).unwrap(), state);
        assert!(MutedByUs::default().is_empty());
    }

    #[test]
    fn switching_outputs_restores_only_outputs_we_muted() {
        let muted = RefCell::new(std::collections::HashMap::from([
            ("speakers", false),
            ("headphones", true),
            ("usb", false),
        ]));
        let mut state = MutedByUs::default();
        for selected in ["speakers", "speakers", "headphones", "usb"] {
            mute_output(
                &mut state,
                selected.into(),
                |id| Ok(muted.borrow()[id]),
                |id| {
                    *muted.borrow_mut().get_mut(id).unwrap() = true;
                    Ok(())
                },
            )
            .unwrap();
        }
        // A crash/restart preserves the original identities, even if the
        // current output is now the user's deliberately muted headphones.
        let mut state: MutedByUs = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(state.devices.len(), 2);
        restore_outputs(&mut state, |device| {
            *muted.borrow_mut().get_mut(device.id.as_str()).unwrap() = false;
            Ok(())
        })
        .unwrap();
        assert!(state.is_empty());
        assert!(!muted.borrow()["speakers"]);
        assert!(!muted.borrow()["usb"]);
        assert!(muted.borrow()["headphones"]);
    }

    #[test]
    fn failed_restoration_keeps_only_the_device_that_needs_retrying() {
        let mut state = MutedByUs::default();
        for id in ["speakers", "disconnected"] {
            mute_output(&mut state, id.into(), |_| Ok(false), |_| Ok(())).unwrap();
        }
        assert!(restore_outputs(&mut state, |device| {
            if device.id == "disconnected" {
                Err("unplugged".into())
            } else {
                Ok(())
            }
        })
        .is_err());
        assert_eq!(
            state.devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            ["disconnected"]
        );
        // Do not later unmute a successfully restored output that the user
        // may have since muted again.
        restore_outputs(&mut state, |device| {
            assert_eq!(device.id, "disconnected");
            Ok(())
        })
        .unwrap();
        assert!(state.is_empty());
    }

    #[test]
    fn an_unknown_or_failed_mute_is_never_claimed_as_ours() {
        let mut state = MutedByUs::default();
        assert!(mute_output(
            &mut state,
            "speakers".into(),
            |_| Err("cannot read".into()),
            |_| { panic!("must not mutate an output whose previous state is unknown") }
        )
        .is_err());
        assert!(mute_output(
            &mut state,
            "speakers".into(),
            |_| Ok(false),
            |_| Err("cannot mute".into())
        )
        .is_err());
        assert!(state.is_empty());
    }

    #[test]
    fn linux_pulse_restores_the_named_sink_after_the_default_changes() {
        let calls = RefCell::new(Vec::new());
        let default_sink = RefCell::new("speaker_sink");
        let run = |tool: &str, args: &[&str]| {
            assert_eq!(tool, "pactl");
            calls.borrow_mut().push(args.join(" "));
            match args {
                ["get-default-sink"] => Ok(default_sink.borrow().to_string()),
                ["get-sink-mute", "speaker_sink"] => Ok("Mute: no".into()),
                ["set-sink-mute", "speaker_sink", "0" | "1"] => Ok(String::new()),
                _ => panic!("wrong output or command: {args:?}"),
            }
        };
        let mut state = MutedByUs::default();
        linux::mute_with(&mut state, &run).unwrap();
        *default_sink.borrow_mut() = "headphone_sink";
        linux::unmute_with(&mut state, &run).unwrap();
        assert_eq!(calls.borrow().last().unwrap(), "set-sink-mute speaker_sink 0");
        assert!(state.is_empty());
    }

    #[test]
    fn linux_alsa_restores_the_card_id_and_never_falls_back_on_restore_failure() {
        let restoring = RefCell::new(false);
        let fail_restore = RefCell::new(true);
        let run = |tool: &str, args: &[&str]| match (tool, args) {
            ("pactl", ["get-default-sink"]) if !*restoring.borrow() => Err("no PulseAudio".into()),
            ("amixer", ["-D", "default", "info"]) if !*restoring.borrow() => {
                Ok("Card default 'PCH'/'HDA Intel PCH'\n  Mixer name: 'Realtek'".into())
            }
            ("amixer", ["-D", "hw:PCH", "get", "Master"]) => Ok("Front Left: [on]".into()),
            ("amixer", ["-D", "hw:PCH", "set", "Master", "mute"]) => Ok(String::new()),
            ("amixer", ["-D", "hw:PCH", "set", "Master", "unmute"]) => {
                if *fail_restore.borrow() {
                    Err("disconnected".into())
                } else {
                    Ok(String::new())
                }
            }
            _ => panic!("must not change the current default or use a different tool: {tool} {args:?}"),
        };
        let mut state = MutedByUs::default();
        linux::mute_with(&mut state, &run).unwrap();
        *restoring.borrow_mut() = true;
        assert!(linux::unmute_with(&mut state, &run).is_err());
        assert_eq!(state.devices.len(), 1);
        *fail_restore.borrow_mut() = false;
        linux::unmute_with(&mut state, &run).unwrap();
        assert!(state.is_empty());
    }

    #[test]
    fn linux_failed_pulse_restore_does_not_unmute_an_unrelated_alsa_device() {
        let mut state = MutedByUs {
            tool: Some("pactl".into()),
            devices: vec![MutedDevice {
                id: "missing_sink".into(),
                previous_volume: None,
            }],
            ..Default::default()
        };
        assert!(linux::unmute_with(&mut state, &|tool, args| {
            assert_eq!(tool, "pactl");
            assert_eq!(args, ["set-sink-mute", "missing_sink", "0"]);
            Err("disconnected".into())
        })
        .is_err());
        assert_eq!(state.devices.len(), 1);
    }

    #[test]
    fn legacy_markers_never_restore_an_unidentified_output() {
        let mut state: MutedByUs = serde_json::from_str(r#"{"system":true,"tool":"pactl"}"#).unwrap();
        linux::unmute_with(&mut state, &|_, _| {
            panic!("an old marker cannot identify which output to restore")
        })
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires an available macOS output; reads identity only, never changes mute"]
    fn macos_default_output_identity_round_trips_without_changing_audio() {
        let uid = platform::default_output_uid().unwrap();
        assert!(!uid.is_empty());
        assert_ne!(platform::device_for_uid(&uid).unwrap(), 0);
        assert!(platform::device_for_uid("taurscribe-nonexistent-test-device").is_err());
    }
}
