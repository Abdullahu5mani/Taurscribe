//! The microphone while recording: choosing it, its level, and switching when it goes quiet.

use super::*;
use crate::app::overlay::MicSilence;

/// How long a start waits for a running background chunk before opening the microphone.
pub(super) const START_CHUNK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A microphone stream to open: the device and the configuration (with its
/// native sample format) picked by `select_input_device`.
pub(crate) struct MicConfig {
    pub(crate) device: cpal::Device,
    pub(crate) config: cpal::StreamConfig,
    pub(crate) sample_format: cpal::SampleFormat,
}

/// The same microphone, but one whose stream reports being unplugged. On a Mac
/// cpal watches for that only on a device taken from the list, never on "the
/// default input": a recording on it went on in silence with nobody told.
pub(super) fn noticing_unplug(host: &cpal::Host, default: cpal::Device) -> cpal::Device {
    if !cfg!(target_os = "macos") {
        return default;
    }
    let (Ok(name), Ok(devices)) = (default.name(), host.devices()) else {
        return default;
    };
    let mut same = devices.filter(|d| d.name().is_ok_and(|n| n == name) && d.default_input_config().is_ok());
    match (same.next(), same.next()) {
        (Some(listed), None) => listed,
        // Two microphones share the name: only the system knows which is meant.
        _ => default,
    }
}

/// Picks the microphone: the one chosen in Settings, else (Linux with
/// PipeWire/Pulse) the virtual PCM, else the system default; then its default
/// configuration, or the first supported one in a sample format we convert.
pub(crate) fn select_input_device(app_handle: &AppHandle, state: &AudioState) -> Result<MicConfig, String> {
    let host = cpal::default_host();
    let preferred = state.selected_input_device.lock_or_recover().clone();

    let mut device_opt = None;
    let mut fallback_triggered = false;

    if let Some(ref name) = preferred {
        device_opt = host
            .input_devices()
            .ok()
            .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(name.as_str())));

        if device_opt.is_none() {
            log::info!(
                "[WARNING] Preferred input device '{}' not found, falling back to default",
                name
            );
            fallback_triggered = true;
        }
    }

    #[cfg(target_os = "linux")]
    {
        // On Linux, detect if PipeWire / PulseAudio is active
        let is_pipewire = std::env::var("PIPEWIRE_REMOTE").is_ok()
            || std::env::var("XDG_RUNTIME_DIR")
                .map(|p| {
                    std::path::Path::new(&p).join("pipewire-0").exists()
                        || std::path::Path::new(&p).join("pulse/native").exists()
                })
                .unwrap_or(false);

        // If no preferred device, or if preferred device is a raw hardware "hw:X,Y" PCM while PipeWire is active,
        // prioritize the virtual ALSA/PipeWire PCM ("default" or "pipewire") to eliminate EBUSY device lock contention.
        let prefer_virtual = device_opt.is_none()
            || (is_pipewire
                && preferred
                    .as_deref()
                    .map(|s| s.starts_with("hw:") || s.contains("hw:"))
                    .unwrap_or(false));

        if prefer_virtual {
            if let Ok(devices) = host.input_devices() {
                let dev_list: Vec<_> = devices.collect();
                if let Some(d) = dev_list.into_iter().find(|d| {
                    if let Ok(name) = d.name() {
                        name == "default" || name.to_lowercase().contains("pipewire") || name == "pulse"
                    } else {
                        false
                    }
                }) {
                    log::info!("[INFO] Linux PipeWire audio: Selected virtual PCM '{}' to eliminate EBUSY device lock contention", d.name().unwrap_or_default());
                    device_opt = Some(d);
                }
            }
        }
    }

    // A Bluetooth default (AirPods) takes about a second to start and drops
    // its playback to call quality, so unless it was picked, use the built-in mic.
    if device_opt.is_none() {
        if let Some(name) = crate::audio::mic_transport::built_in_instead_of_bluetooth() {
            device_opt = host
                .input_devices()
                .ok()
                .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(name.as_str())));
            if device_opt.is_some() {
                log::info!("[INFO] The default microphone is Bluetooth; using {name} instead (pick the headset in Settings to use it)");
            }
        }
    }

    if device_opt.is_none() {
        device_opt = host.default_input_device().map(|device| noticing_unplug(&host, device));
    }

    let mut device = device_opt.ok_or("No input device found. Check that a microphone is connected.")?;
    let mut device_name = device.name().unwrap_or_else(|_| "Unknown Device".to_string());
    // It gave nothing moments ago and another one was hearing the user.
    if let Some(working) = crate::audio::mic_rescue::instead_of(&device_name) {
        let found = host
            .input_devices()
            .ok()
            .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(working.as_str())));
        if let Some(found) = found {
            log::info!("[MIC] '{device_name}' was silent last time; starting on '{working}'");
            device = found;
            device_name = working;
        }
    }

    log::info!("[INFO] Using input device: {}", device_name);

    if fallback_triggered {
        let _ = app_handle.emit(crate::app::events::AUDIO_FALLBACK, device_name);
    }

    let supported = device
        .default_input_config()
        .or_else(|e| {
            log::info!(
                "[WARNING] default_input_config failed: {}, falling back to iterating supported configs",
                e
            );
            device
                .supported_input_configs()
                .map_err(|_err| cpal::DefaultStreamConfigError::DeviceNotAvailable)?
                .find(|c| crate::audio::mic_stream::is_supported_input_format(c.sample_format()))
                .map(|c| c.with_max_sample_rate())
                .ok_or(cpal::DefaultStreamConfigError::StreamTypeNotSupported)
        })
        .map_err(|e| {
            // macOS: permission denial often surfaces as a vague
            // CoreAudio error during config or stream creation.
            let msg = e.to_string();
            if msg.contains("permission") || msg.contains("denied") || msg.contains("not supported") {
                microphone_denied()
            } else {
                format!("Failed to get audio config: {}", msg)
            }
        })?;
    // Keep the device's sample format: the stream is opened in it (see
    // build_input_stream_f32), since many mics only deliver integers.
    let sample_format = supported.sample_format();
    let cfg: cpal::StreamConfig = supported.into();

    Ok(MicConfig {
        device,
        config: cfg,
        sample_format,
    })
}

/// Thread 3: emits the mic level every 50 ms. The capture callback only stores
/// the level (as f32 bits); emitting from the callback fails on Windows, where
/// the WASAPI callback runs on a COM apartment thread.
pub(super) fn spawn_level_thread(
    app: AppHandle,
    audio_level: Arc<AtomicU32>,
    heard: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut mic = MicWait::new(std::time::Instant::now());
        while !stop.load(Ordering::Relaxed) {
            // Parked rather than asleep, so Stop can wake it instead of waiting out the 50 ms.
            std::thread::park_timeout(std::time::Duration::from_millis(50));
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let sound = heard.load(Ordering::Relaxed);
            if let Some(silence) = mic.update(sound, std::time::Instant::now(), silent_because) {
                crate::app::overlay::set_mic_waiting(&app, silence);
            }
            let level = f32::from_bits(audio_level.swap(0, Ordering::Relaxed));
            let _ = app.emit(crate::app::events::AUDIO_LEVEL, level);
            crate::app::overlay::push_level(&app, level);
        }
        if mic.shown.is_some() {
            crate::app::overlay::set_mic_waiting(&app, None);
        }
    })
}

/// Why macOS would give an opened microphone only silence, if it is macOS: it
/// reports no error for either. Asks for a permission that was never answered
/// (an update can reset it); the dialog is macOS's own.
fn silent_because() -> Option<MicSilence> {
    if crate::app::own_file::replaced() {
        log::warn!(
            "[MIC] The app's file was replaced while it ran; macOS keeps the microphone silent until it reopens"
        );
        return Some(MicSilence::Reopen);
    }
    let permission = crate::app::commands::permissions::check_microphone_permission_blocking();
    let silence = silence_for_permission(&permission)?;
    log::warn!("[MIC] The microphone permission is {permission}");
    if silence == MicSilence::Asking {
        tauri::async_runtime::spawn(crate::app::commands::permissions::request_microphone_permission());
    }
    Some(silence)
}

pub(super) fn silence_for_permission(permission: &str) -> Option<MicSilence> {
    match permission {
        "undetermined" => Some(MicSilence::Asking),
        "denied" | "restricted" => Some(MicSilence::NotAllowed),
        _ => None,
    }
}

/// Says why an opened microphone stays silent. A Bluetooth headset switching
/// into call mode sends nothing for about a second; a working mic sends at
/// least its noise floor at once.
pub(super) struct MicWait {
    pub(super) opened: std::time::Instant,
    pub(super) heard: bool,
    pub(super) shown: Option<MicSilence>,
}

impl MicWait {
    /// Silence shorter than this isn't worth a label.
    pub(super) const GRACE: std::time::Duration = std::time::Duration::from_millis(250);
    /// No microphone takes this long to connect.
    pub(super) const TOO_LONG: std::time::Duration = std::time::Duration::from_secs(5);

    pub(super) fn new(opened: std::time::Instant) -> Self {
        Self {
            opened,
            heard: false,
            shown: None,
        }
    }

    /// What to show, when it changes. `because` is asked once, at the first label.
    pub(super) fn update(
        &mut self,
        heard: bool,
        now: std::time::Instant,
        because: impl FnOnce() -> Option<MicSilence>,
    ) -> Option<Option<MicSilence>> {
        if self.heard {
            return None;
        }
        let waited = now - self.opened;
        if heard {
            self.heard = true;
            log::info!(
                "[TIMING] first sound from the microphone after {} ms",
                waited.as_millis()
            );
            return self.shown.take().map(|_| None);
        }
        let next = match self.shown {
            None if waited >= Self::GRACE => because().unwrap_or(MicSilence::Connecting),
            Some(MicSilence::Connecting) if waited >= Self::TOO_LONG => MicSilence::NoSound,
            _ => return None,
        };
        self.shown = Some(next);
        Some(Some(next))
    }
}

/// Where the capture side sends audio, and the counters it updates.
#[derive(Clone)]
pub(super) struct CaptureSinks {
    pub(super) capture_loss: Arc<CaptureLoss>,
    pub(super) file_tx: crossbeam_channel::Sender<Vec<f32>>,
    pub(super) whisper_tx: crossbeam_channel::Sender<Vec<f32>>,
    pub(super) audio_level: Arc<AtomicU32>,
    /// Set by the first callback that carries any sound.
    pub(super) heard: Arc<AtomicBool>,
    /// What the microphone in use has given lately.
    pub(super) signal: Arc<crate::audio::mic_rescue::Signal>,
    pub(super) dropped_callbacks: Arc<AtomicU64>,
    pub(super) dropped_samples: Arc<AtomicU64>,
    /// Set at Stop: the stream may take a while to close, and audio after this
    /// point belongs to no recording.
    pub(super) stop: Arc<AtomicBool>,
}

/// Takes in one microphone's audio (interleaved, in the recording's format).
/// Never blocks: it `try_send`s raw audio to the WAV writer and a mono mix to
/// the transcriber.
pub(super) struct Intake {
    pub(super) app: AppHandle,
    pub(super) sinks: CaptureSinks,
    pub(super) channels: usize,
    pub(super) sample_rate: f32,
    pub(super) level_meter: LevelMeter,
    /// Set once another microphone took over: what this one still sends is dropped.
    pub(super) replaced: Arc<AtomicBool>,
}

impl Intake {
    pub(super) fn new(app: AppHandle, sinks: CaptureSinks, channels: usize, sample_rate: u32) -> Self {
        Self {
            app,
            sinks,
            channels: channels.max(1),
            sample_rate: sample_rate as f32,
            level_meter: LevelMeter::default(),
            replaced: Arc::default(),
        }
    }

    /// Mono audio from a microphone that took over a recording with more channels.
    pub(super) fn take_mono(&mut self, mono: &[f32]) {
        if self.channels == 1 {
            return self.take(mono);
        }
        let interleaved: Vec<f32> = mono
            .iter()
            .flat_map(|&s| std::iter::repeat_n(s, self.channels))
            .collect();
        self.take(&interleaved);
    }

    pub(super) fn take(&mut self, data: &[f32]) {
        if self.sinks.stop.load(Ordering::Relaxed) || self.replaced.load(Ordering::Relaxed) {
            return;
        }
        // File writer always gets raw (unprocessed) audio
        if self
            .sinks
            .capture_loss
            .send_file(&self.sinks.file_tx, data.to_vec(), self.channels)
        {
            let _ = self.app.emit(
                crate::app::events::RECORDING_AUDIO_DROPPED,
                "The disk fell behind and a moment of audio was lost. Recording continues; the recording will be kept.",
            );
        }

        let mono_data: Vec<f32> = if self.channels > 1 {
            data.chunks(self.channels)
                .map(|chunk| chunk.iter().sum::<f32>() / self.channels as f32)
                .collect()
        } else {
            data.to_vec()
        };

        // RNNoise + universal chain run in the transcriber thread (48 kHz → 16 kHz order).

        // Keep short syllables even when several callbacks arrive between
        // display frames. The emitter drains this peak every 50 ms.
        if !self.sinks.heard.load(Ordering::Relaxed) && mono_data.iter().any(|s| s.abs() > 1e-6) {
            self.sinks.heard.store(true, Ordering::Relaxed);
        }
        if !mono_data.is_empty() {
            let rms = (mono_data.iter().map(|&s| s * s).sum::<f32>() / mono_data.len() as f32).sqrt();
            let level = self.level_meter.level(rms, mono_data.len() as f32 / self.sample_rate);
            self.sinks.audio_level.fetch_max(level.to_bits(), Ordering::Relaxed);
            self.sinks.signal.observe(&mono_data, level, self.sample_rate);
        }

        let mono_len = mono_data.len();
        if self.sinks.whisper_tx.try_send(mono_data).is_err() {
            self.sinks
                .capture_loss
                .preview_frames
                .fetch_add(mono_len as u64, Ordering::Relaxed);
            let dropped = self.sinks.dropped_callbacks.fetch_add(1, Ordering::Relaxed) + 1;
            self.sinks.dropped_samples.fetch_add(mono_len as u64, Ordering::Relaxed);
            if dropped == 1 || dropped.is_multiple_of(100) {
                log::warn!(
                    "[AUDIO_DROP] Transcriber queue dropped {} callback(s); latest={} samples",
                    dropped,
                    mono_len
                );
            }
        }
    }
}

pub(super) fn microphone_denied() -> String {
    format!(
        "Microphone permission denied. Grant access in {}.",
        crate::app::commands::permissions::MICROPHONE_SETTINGS
    )
}

pub(super) fn permission_aware_stream_error(msg: String, what: &str) -> String {
    if msg.contains("permission") || msg.contains("denied") {
        microphone_denied()
    } else {
        format!("Failed to {} audio stream: {}", what, msg)
    }
}

/// Turns a block's RMS into the 0..1 level the waveform draws. Levels are in
/// decibels above the room's noise floor, so the bars rest flat while nobody
/// speaks: on a square-root scale a quiet room (RMS ~0.002) drew a third of
/// full height and the bars never settled.
pub(super) struct LevelMeter {
    /// The background noise level, in dBFS: follows quieter blocks at once and
    /// creeps up slowly, so speech never raises it but a noisier room does.
    pub(super) floor_db: f32,
}

impl Default for LevelMeter {
    fn default() -> Self {
        LevelMeter { floor_db: -50.0 }
    }
}

impl LevelMeter {
    /// Speech must clear the floor by this much to move the bars.
    pub(super) const GATE_DB: f32 = 8.0;
    /// Decibels above the gate that fill the bars.
    pub(super) const RANGE_DB: f32 = 30.0;
    /// How fast the floor rises (1 dB/s regardless of callback size): the gaps between words pull it back down long before speech
    /// could lift it.
    pub(super) const FLOOR_RISE_DB: f32 = 1.0;

    pub(super) fn level(&mut self, rms: f32, elapsed_secs: f32) -> f32 {
        let db = 20.0 * rms.max(1e-6).log10();
        self.floor_db = if db < self.floor_db {
            db
        } else {
            (self.floor_db + Self::FLOOR_RISE_DB * elapsed_secs).min(db)
        };
        // Never treat speech-loud audio as the floor, however long it lasts.
        self.floor_db = self.floor_db.clamp(-65.0, -35.0);
        ((db - (self.floor_db + Self::GATE_DB).max(-48.0)) / Self::RANGE_DB).clamp(0.0, 1.0)
    }
}

/// Opens and starts the microphone stream.
pub(super) fn start_mic_stream(
    app_handle: &AppHandle,
    mic: MicConfig,
    mut intake: Intake,
) -> Result<cpal::Stream, String> {
    let app_for_error = app_handle.clone();
    let replaced = intake.replaced.clone();
    let stream = crate::audio::mic_stream::build_input_stream_f32(
        &mic.device,
        &mic.config,
        mic.sample_format,
        move |data: &[f32]| {
            intake.take(data);
        },
        move |err| {
            log::error!("[ERROR] Audio input stream error: {}", err);
            if replaced.load(Ordering::Relaxed) {
                return;
            }
            let _ = app_for_error.emit(
                crate::app::events::AUDIO_DISCONNECTED,
                serde_json::json!({
                    "code": "audio_device_disconnected",
                    "message": err.to_string(),
                }),
            );
        },
    )
    .map_err(|e| permission_aware_stream_error(e.to_string(), "open"))?;

    stream
        .play()
        .map_err(|e| permission_aware_stream_error(e.to_string(), "start"))?;
    Ok(stream)
}

/// Watches a recording's microphone and, while it gives nothing, moves the
/// recording to the one that hears the user (see `mic_rescue`).
pub(super) struct MicRescue {
    pub(super) app: AppHandle,
    pub(super) state: AudioState,
    pub(super) microphone: String,
    pub(super) replaced: Arc<AtomicBool>,
    pub(super) sinks: CaptureSinks,
    pub(super) channels: usize,
    pub(super) sample_rate: u32,
    pub(super) dictation: bool,
}

impl MicRescue {
    pub(super) fn watch(mut self) {
        use crate::audio::mic_rescue::{Scan, Watch};
        let mut watch = Watch::new(&self.microphone, self.dictation);
        let mut scan: Option<Scan> = None;
        let mut gave_up = false;
        // The sinks hold senders the writer waits on: gone within one tick of Stop.
        while !self.sinks.stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if self.state.recording_paused.load(Ordering::Relaxed) {
                self.sinks.signal.restart();
                scan = None;
                continue;
            }
            let Some(need) = watch.need(&self.sinks.signal) else {
                scan = None;
                gave_up = false;
                continue;
            };
            if gave_up {
                continue;
            }
            let current = scan.get_or_insert_with(|| {
                log::info!(
                    "[MIC] '{}' gives nothing; listening on the other microphones",
                    self.microphone
                );
                Scan::start(&self.microphone, self.sample_rate)
            });
            if watch.wants_bluetooth(need, current.age()) {
                current.add_bluetooth();
            }
            let Some(chosen) = current.poll(need) else {
                if current.age() > Scan::GIVE_UP {
                    log::info!("[MIC] No other microphone hears anyone either");
                    (scan, gave_up) = (None, true);
                }
                continue;
            };
            scan = None;
            if !self.switch_to(chosen) {
                return;
            }
            watch = Watch::new(&self.microphone, self.dictation);
        }
    }

    /// Hands the recording to `chosen`. False when it has already ended.
    pub(super) fn switch_to(&mut self, chosen: crate::audio::mic_rescue::Chosen) -> bool {
        let name = chosen.name().to_string();
        let old = {
            let mut handle = self.state.recording_handle.lock_or_recover();
            let Some(recording) = handle
                .as_mut()
                .filter(|recording| Arc::ptr_eq(&recording.level_stop, &self.sinks.stop))
            else {
                return false;
            };
            self.replaced.store(true, Ordering::Relaxed);
            self.sinks.signal.restart();
            let mut intake = Intake::new(self.app.clone(), self.sinks.clone(), self.channels, self.sample_rate);
            self.replaced = intake.replaced.clone();
            recording
                .stream
                .replace(chosen.record_into(move |mono| intake.take_mono(mono)))
        };
        if let Some(old) = old {
            // A dead device can take long to close: nothing waits for it.
            std::thread::spawn(move || drop(old));
        }
        let from = std::mem::replace(&mut self.microphone, name);
        log::info!("[MIC] '{from}' was silent; now recording from '{}'", self.microphone);
        crate::audio::mic_rescue::remember(&from, &self.microphone);
        crate::app::overlay::mic_switched(&self.app, &from, &self.microphone);
        true
    }
}
