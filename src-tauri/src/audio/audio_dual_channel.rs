//! Dual-Channel Audio Capture Module for Taurscribe
//!
//! Captures user microphone on Channel 1 (Left) and system / meeting audio
//! on Channel 2 (Right), generating an interleaved stereo audio stream.
//!
//! Provides:
//! - 100% physical speaker isolation between user and remote participants
//! - Standard stereo WAV output
//! - Real-time mixed mono audio stream for live transcription models
//! - Real-time dual level telemetry for frontend visualization

use crate::app::lock::Recover as _;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crossbeam_channel::bounded;
use crossbeam_channel::Sender;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tauri::AppHandle;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use tauri::Emitter;

pub struct DualChannelCaptureHandle {
    pub stop_signal: Arc<AtomicBool>,
    pub capture_thread: std::thread::JoinHandle<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DualChannelTarget {
    System,
    Process(u32),
}

// ── macOS & Windows Implementation ──────────────────────────────────────────

/// How often the watchdog re-checks which of the meeting app's processes do audio.
const AUDIO_PROCESS_CHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// When to restart a broken meeting capture, and when to stop trying.
///
/// Audio devices take a few seconds to settle after AirPods switch into call
/// mode or coreaudiod restarts. Three restarts back to back all landed inside
/// that window on 2026-11-06 and ended the meeting after 4 seconds, and every
/// restart builds and destroys a tap, which is itself hard on coreaudiod. So
/// restarts wait 0, 1, 2, 4, then 8 s apart; the count resets once capture has
/// run cleanly for a while; and a microphone that will not come back no longer
/// ends a meeting whose call audio is still recording.
///
/// With no microphone left at all (the only one was unplugged), nothing opens,
/// since a capture asks for both tracks. After two such failures it opens
/// without the microphone, and looks for one every few seconds from then on.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
mod recovery {
    use std::time::{Duration, Instant};

    /// Restarts allowed before giving up, unless capture runs cleanly in between.
    pub const MAX_RESTARTS: u32 = 8;
    /// Restarts in a row that could not even open a capture.
    pub const MAX_FAILED_STARTS: u32 = 5;
    pub const MAX_DELAY: Duration = Duration::from_secs(8);
    /// Clean running time after which the restart count starts over.
    pub const HEALTHY_AFTER: Duration = Duration::from_secs(30);
    /// Failed starts after which a capture without the microphone is tried.
    pub const STARTS_WITH_MIC: u32 = 2;
    /// While recording without the microphone, how long until the first look for one, and at most.
    pub const MIC_CHECK: Duration = Duration::from_secs(5);
    pub const MAX_MIC_CHECK: Duration = Duration::from_secs(60);

    #[derive(Debug, PartialEq, Eq)]
    pub enum Step {
        /// Not yet: the devices may still be settling.
        Wait,
        /// Restart now; `to_system` after the first try (meeting-only taps can fail where all-system audio works).
        Restart { to_system: bool },
        /// Only the microphone is gone: keep recording the call without it.
        KeepWithoutMic,
        /// Nothing works: stop and save what was recorded.
        GiveUp,
    }

    /// What to do after a restart that could not open a capture.
    #[derive(Debug, PartialEq, Eq)]
    pub enum FailedStart {
        /// Try again after the next wait.
        Retry,
        /// Try now without the microphone: it may be the part that's gone.
        /// `last`: when that fails too, nothing is left to try.
        TryWithoutMic { last: bool },
        /// Nothing opens, not even the call audio alone.
        GiveUp,
    }

    #[derive(Default)]
    pub struct Recovery {
        delay: Duration,
        next_at: Option<Instant>,
        restarts: u32,
        failed_starts: u32,
        last_restart: Option<Instant>,
        mic_given_up: bool,
        /// Recording without the microphone since a restart with it kept failing.
        without_mic: bool,
        mic_check_at: Option<Instant>,
        mic_check_delay: Duration,
    }

    impl Recovery {
        pub fn mic_given_up(&self) -> bool {
            self.mic_given_up
        }

        /// Capture is fine right now.
        pub fn healthy(&mut self, now: Instant) {
            self.next_at = None;
            if self.last_restart.is_none_or(|t| now.duration_since(t) >= HEALTHY_AFTER) {
                self.restarts = 0;
                self.delay = Duration::ZERO;
            }
        }

        /// Something is broken; `mic_only` when the call audio is still arriving.
        pub fn problem(&mut self, now: Instant, mic_only: bool) -> Step {
            if mic_only && self.mic_given_up {
                // The call is recording as it should without the mic, so the
                // restart count can start over as on a healthy check.
                self.healthy(now);
                return Step::Wait;
            }
            let at = *self.next_at.get_or_insert(now + self.delay);
            if now < at {
                return Step::Wait;
            }
            self.next_at = None;
            if self.restarts >= MAX_RESTARTS {
                if mic_only {
                    self.mic_given_up = true;
                    // The mic used up the restarts; the call audio gets its own.
                    self.restarts = 0;
                    self.delay = Duration::ZERO;
                    self.last_restart = None;
                    return Step::KeepWithoutMic;
                }
                return Step::GiveUp;
            }
            self.restarts += 1;
            self.delay = if self.delay.is_zero() {
                Duration::from_secs(1)
            } else {
                (self.delay * 2).min(MAX_DELAY)
            };
            self.last_restart = Some(now);
            Step::Restart {
                to_system: self.restarts > 1,
            }
        }

        pub fn started(&mut self) {
            self.failed_starts = 0;
        }

        /// A restart could not open a capture.
        pub fn start_failed(&mut self) -> FailedStart {
            self.failed_starts += 1;
            let last = self.failed_starts >= MAX_FAILED_STARTS;
            if !self.without_mic && self.failed_starts >= STARTS_WITH_MIC {
                FailedStart::TryWithoutMic { last }
            } else if last {
                FailedStart::GiveUp
            } else {
                FailedStart::Retry
            }
        }

        /// Whether captures open without the microphone for now.
        pub fn without_mic(&self) -> bool {
            self.without_mic
        }

        /// A capture without the microphone opened: the call records again.
        pub fn opened_without_mic(&mut self, now: Instant) {
            *self = Self {
                without_mic: true,
                mic_check_delay: MIC_CHECK,
                mic_check_at: Some(now + MIC_CHECK),
                ..Self::default()
            };
        }

        /// Whether to look for a microphone now. Each look waits longer than
        /// the last: bringing one back restarts the call audio too.
        pub fn mic_check_due(&mut self, now: Instant) -> bool {
            if !self.without_mic || self.mic_check_at.is_none_or(|at| now < at) {
                return false;
            }
            self.mic_check_at = Some(now + self.mic_check_delay);
            true
        }

        /// A microphone was there but a capture with it didn't open.
        pub fn mic_check_failed(&mut self, now: Instant) {
            self.mic_check_delay = (self.mic_check_delay * 2).min(MAX_MIC_CHECK);
            self.mic_check_at = Some(now + self.mic_check_delay);
        }

        /// The capture has a microphone again.
        pub fn mic_returned(&mut self) {
            *self = Self::default();
        }
    }
}

/// The outermost `.app` bundle in an executable path, which an app and all of
/// its helpers share: `/Applications/Google Chrome.app/Contents/Frameworks/…/
/// Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper` →
/// `/Applications/Google Chrome.app`. Non-bundled executables use their own path.
pub(crate) fn app_bundle_path(exe: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for comp in exe.components() {
        out.push(comp);
        if comp.as_os_str().to_string_lossy().ends_with(".app") {
            return out;
        }
    }
    exe.to_path_buf()
}

/// Audio processes of the meeting app that are not yet part of the tap. The crate
/// fixes the tapped processes when capture starts; if the process that ends up
/// carrying the call was idle then (or the browser moves its audio to another
/// process later), the callers track would stay empty. A non-empty result means:
/// restart the tap so it picks the new process up.
pub(crate) fn untapped_meeting_audio_pids(
    tapped: &std::collections::HashSet<u32>,
    app: &std::path::Path,
    current: &[(u32, std::path::PathBuf)],
) -> Vec<u32> {
    current
        .iter()
        .filter(|(pid, path)| !tapped.contains(pid) && path.as_path() == app)
        .map(|(pid, _)| *pid)
        .collect()
}

/// What the current dual-channel capture is doing (exposed on /api/status).
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct CaptureDiagnostics {
    pub active: bool,
    pub target: String,
    pub watchdog_app: Option<String>,
    pub tapped_pids: Vec<u32>,
    pub tap_restarts: u32,
    pub fell_back_to_system: bool,
    pub dropped_file_seconds: f64,
    pub dropped_transcriber_seconds: f64,
    /// Silence put in for a track that stopped delivering (see fill_stalled_track).
    pub gap_filled_seconds: f64,
    pub call_audio_seen: bool,
    pub call_audio_warning: bool,
}

/// Only a never-heard track is suspect. Quiet participants after speech are
/// normal; zero-valued packets are distinct from a stopped native device.
#[derive(Default)]
struct CallAudioHealth {
    seen: bool,
    warned: bool,
}

/// Whether any sample is more than digital silence.
pub(crate) fn has_sound(frames: &[f32]) -> bool {
    frames.iter().any(|s| s.is_finite() && s.abs() > 0.000001)
}

/// Whether the user's own microphone is giving sound during a call.
#[derive(Default)]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
struct MicHealth {
    silent_samples: usize,
    warned: bool,
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
enum MicNews {
    Silent,
    Heard,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
impl MicHealth {
    /// A working microphone sends at least its noise floor, so this much pure
    /// silence means it is muted, switched off or broken.
    const LIMIT: usize = 48_000 * 10;

    fn observe(&mut self, frames: &[f32]) -> Option<MicNews> {
        if has_sound(frames) {
            self.silent_samples = 0;
            return std::mem::take(&mut self.warned).then_some(MicNews::Heard);
        }
        self.silent_samples += frames.len();
        if self.silent_samples < Self::LIMIT || self.warned {
            return None;
        }
        self.warned = true;
        Some(MicNews::Silent)
    }
}

impl CallAudioHealth {
    fn observe(&mut self, frames: &[f32]) -> bool {
        if has_sound(frames) {
            self.seen = true;
            return std::mem::take(&mut self.warned);
        }
        false
    }
    fn needs_warning(&mut self, elapsed: std::time::Duration) -> bool {
        if !self.seen && !self.warned && elapsed >= std::time::Duration::from_secs(15) {
            self.warned = true;
            true
        } else {
            false
        }
    }
    /// Whether a finished capture that never had a sound is worth a warning:
    /// after 15 s, or at any length when the recording waited for others.
    fn warns_at_stop(&self, elapsed: std::time::Duration, waiting: bool) -> bool {
        !self.seen && (waiting || elapsed >= std::time::Duration::from_secs(15))
    }
}

/// A track this far behind the other has stopped delivering (a stalled or
/// restarted tap), not jittered: arrival jitter is tens of milliseconds.
const MAX_TRACK_LAG: usize = 48_000; // 1 s @ 48 kHz

/// One channel's audio chunks from a capture rig.
#[cfg(any(target_os = "macos", target_os = "windows"))]
type ChunkReceiver = crossbeam_channel::Receiver<Vec<f32>>;

/// Arrival jitter between the two tracks: a smaller lead is not a late start.
const START_JITTER: usize = 4_800; // 100 ms @ 48 kHz

/// Puts a track's first `arriving` samples after a (re)start in step with the
/// other track: a microphone that opens later, or was unplugged for a moment,
/// otherwise sits that much too early for the rest of the call. Returns the
/// silence added.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
fn start_in_step(own: &mut VecDeque<f32>, other: &VecDeque<f32>, arriving: usize) -> usize {
    let late = other.len().saturating_sub(own.len() + arriving);
    if late <= START_JITTER {
        return 0;
    }
    own.extend(std::iter::repeat_n(0.0, late));
    late
}

/// When one track is more than MAX_TRACK_LAG behind the other, fills the gap
/// with silence so the other track is still recorded in step, and the backlog
/// can't grow without bound. Returns the samples filled.
fn fill_stalled_track(mic: &mut VecDeque<f32>, sys: &mut VecDeque<f32>) -> usize {
    let lag = mic.len().abs_diff(sys.len());
    if lag <= MAX_TRACK_LAG {
        return 0;
    }
    let behind = if mic.len() < sys.len() { mic } else { sys };
    behind.extend(std::iter::repeat_n(0.0, lag));
    lag
}

/// Pairs the tracks into the stereo file frames (mic left, call right) and the
/// mono mix the live transcriber gets.
fn interleave_and_mix(mic: &mut VecDeque<f32>, sys: &mut VecDeque<f32>, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut interleaved = Vec::with_capacity(frames * 2);
    let mut mono_mix = Vec::with_capacity(frames);
    for _ in 0..frames {
        let m = mic.pop_front().unwrap_or(0.0);
        let s = sys.pop_front().unwrap_or(0.0);
        interleaved.push(m);
        interleaved.push(s);
        mono_mix.push((m * 0.5) + (s * 0.5));
    }
    (interleaved, mono_mix)
}

/// Takes `frames` of each track, removes the callers' echo from the mic, and
/// pairs what comes out (see `interleave_and_mix`). The canceller holds back a
/// short lead, so early calls can return nothing; `flush` empties it on stop.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn cancel_echo_and_mix(
    aec: &mut crate::audio::echo_cancel::EchoCanceller,
    mic: &mut VecDeque<f32>,
    sys: &mut VecDeque<f32>,
    frames: usize,
    flush: bool,
) -> (Vec<f32>, Vec<f32>) {
    let take = |q: &mut VecDeque<f32>| (0..frames).map(|_| q.pop_front().unwrap_or(0.0)).collect::<Vec<f32>>();
    let (mic_in, sys_in) = (take(mic), take(sys));
    let (mut mic_out, mut sys_out) = aec.push(&mic_in, &sys_in);
    if flush {
        let (m, s) = aec.flush();
        mic_out.extend(m);
        sys_out.extend(s);
    }
    let n = mic_out.len();
    interleave_and_mix(&mut mic_out.into(), &mut sys_out.into(), n)
}

static DIAGNOSTICS: std::sync::Mutex<Option<CaptureDiagnostics>> = std::sync::Mutex::new(None);
static SYSTEM_AUDIO_RETRY: AtomicBool = AtomicBool::new(false);

pub fn request_system_audio_retry() -> Result<(), String> {
    if !capture_diagnostics().is_some_and(|d| d.active) {
        return Err("No meeting recording is active".into());
    }
    SYSTEM_AUDIO_RETRY.store(true, Ordering::Release);
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn emit_call_audio_status(app: &AppHandle, status: &str, message: &str) {
    log::info!("[CAPTURE] {status}: {message}");
    let _ = app.emit(
        crate::app::events::MEETING_AUDIO_STATUS,
        serde_json::json!({ "status": status, "message": message }),
    );
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn announce_mic_fallback(app: &AppHandle, fell_back: bool) {
    if !fell_back {
        return;
    }
    use cpal::traits::{DeviceTrait, HostTrait};
    let name = cpal::default_host()
        .default_input_device()
        .and_then(|device| device.name().ok())
        .unwrap_or_else(|| "the default microphone".to_string());
    log::warn!("[WARN] Meeting microphone fell back to {name}");
    let _ = app.emit(crate::app::events::AUDIO_FALLBACK, name);
}

/// Tells the user the call goes on without their voice.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn announce_mic_lost(app: &AppHandle, loss: &crate::audio::mic_stream::CaptureLoss) {
    loss.warn_meeting("Your microphone stopped; the other participants are still being recorded.".into());
    emit_call_audio_status(
        app,
        "mic_lost",
        "Your microphone stopped. Still recording the other participants.",
    );
}

/// Snapshot of the current (or last) dual-channel capture's diagnostics.
pub fn capture_diagnostics() -> Option<CaptureDiagnostics> {
    DIAGNOSTICS.lock().ok().and_then(|d| d.clone())
}

pub fn mark_system_fallback() {
    update_diagnostics(|d| d.fell_back_to_system = true);
}

fn update_diagnostics(f: impl FnOnce(&mut CaptureDiagnostics)) {
    if let Ok(mut guard) = DIAGNOSTICS.lock() {
        f(guard.get_or_insert_with(CaptureDiagnostics::default));
    }
}

/// Which microphone a capture opens.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mic<'a> {
    /// The system's default microphone.
    Default,
    /// The one chosen in Settings, else the default.
    Named(&'a str),
    /// None: only the call is recorded.
    Off,
}

/// Whether this computer has a microphone right now.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn microphone_present() -> bool {
    use cpal::traits::HostTrait;
    cpal::default_host().default_input_device().is_some()
}

/// One capture session plus the reader threads feeding its two tracks.
#[cfg(any(target_os = "macos", target_os = "windows"))]
struct CaptureRig {
    /// None in a rig that is closed or never opened.
    session: Option<Arc<meeting_record::CaptureSession>>,
    mic_rx: crossbeam_channel::Receiver<Vec<f32>>,
    sys_rx: crossbeam_channel::Receiver<Vec<f32>>,
    mic_thread: Option<std::thread::JoinHandle<()>>,
    sys_thread: Option<std::thread::JoinHandle<()>>,
    /// Stops a microphone opened through cpal (a mic other than the default).
    mic_stop: Arc<AtomicBool>,
    /// The microphone chosen in Settings could not be opened, so the default is in use.
    mic_fell_back: bool,
    /// Whether each track has delivered anything since this rig opened.
    mic_arrived: bool,
    sys_arrived: bool,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl CaptureRig {
    /// Nothing open: what is left while a rig is being replaced.
    fn closed() -> Self {
        Self {
            session: None,
            mic_rx: crossbeam_channel::never(),
            sys_rx: crossbeam_channel::never(),
            mic_thread: None,
            sys_thread: None,
            mic_stop: Arc::default(),
            mic_fell_back: false,
            mic_arrived: false,
            sys_arrived: false,
        }
    }

    /// Drain while joining so buffered audio is kept before the reader threads exit.
    fn shutdown(
        &mut self,
    ) -> (
        crossbeam_channel::Receiver<Vec<f32>>,
        crossbeam_channel::Receiver<Vec<f32>>,
    ) {
        self.stop();
        drain_capture_readers(
            &self.mic_rx,
            &self.sys_rx,
            self.mic_thread.take(),
            self.sys_thread.take(),
        )
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl CaptureRig {
    fn stop(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop();
        }
        self.mic_stop.store(true, Ordering::Relaxed);
    }
}

/// A rig that opened after everyone stopped waiting for it must not stay open.
#[cfg(any(target_os = "macos", target_os = "windows"))]
impl Drop for CaptureRig {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs `work` on its own thread and waits at most `limit` for it, or a second
/// once `stop` is set. The system's audio service can freeze, and then every
/// call into it hangs: the recording must still be able to end and be saved.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
fn within<T: Send + 'static>(
    limit: std::time::Duration,
    stop: &AtomicBool,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, result) = crossbeam_channel::bounded(0);
    std::thread::spawn(move || {
        // Nobody waiting any more: the value is dropped here.
        let _ = done.send(work());
    });
    let mut deadline = std::time::Instant::now() + limit;
    let mut stopping = false;
    loop {
        if !stopping && stop.load(Ordering::Relaxed) {
            stopping = true;
            deadline = deadline.min(std::time::Instant::now() + std::time::Duration::from_secs(1));
        }
        match result.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(value) => return Some(value),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return None,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if std::time::Instant::now() >= deadline => return None,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
        }
    }
}

const AUDIO_FROZEN: &str = "The computer's sound system isn't responding";
/// How long opening a capture may take. The first one may show a permission prompt.
#[cfg(any(target_os = "macos", target_os = "windows"))]
const FIRST_OPEN: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(any(target_os = "macos", target_os = "windows"))]
const REOPEN: std::time::Duration = std::time::Duration::from_secs(10);

/// The apps producing sound, looked up once a second on their own thread: the
/// lookup asks the audio service, which must not be able to stop the recording.
#[cfg(any(target_os = "macos", target_os = "windows"))]
struct AudioProcessWatch {
    latest: Arc<std::sync::Mutex<Vec<(u32, std::path::PathBuf)>>>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl AudioProcessWatch {
    fn start(mut sys: sysinfo::System) -> Self {
        let latest = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shared = Arc::downgrade(&latest);
        std::thread::spawn(move || {
            while let Some(latest) = shared.upgrade() {
                let now = current_audio_processes(&mut sys);
                *latest.lock_or_recover() = now;
                drop(latest);
                std::thread::sleep(AUDIO_PROCESS_CHECK);
            }
        });
        Self { latest }
    }

    fn now(&self) -> Vec<(u32, std::path::PathBuf)> {
        self.latest.lock_or_recover().clone()
    }
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
fn drain_capture_readers(
    mic: &crossbeam_channel::Receiver<Vec<f32>>,
    sys: &crossbeam_channel::Receiver<Vec<f32>>,
    mic_thread: Option<std::thread::JoinHandle<()>>,
    sys_thread: Option<std::thread::JoinHandle<()>>,
) -> (
    crossbeam_channel::Receiver<Vec<f32>>,
    crossbeam_channel::Receiver<Vec<f32>>,
) {
    let (mic_tx, mic_tail) = crossbeam_channel::unbounded();
    let (sys_tx, sys_tail) = crossbeam_channel::unbounded();
    let drain = || {
        for frames in mic.try_iter() {
            let _ = mic_tx.send(frames);
        }
        for frames in sys.try_iter() {
            let _ = sys_tx.send(frames);
        }
    };
    // A finished thread's channel is disconnected and answers at once: it is
    // swapped for one that never does, instead of being slept on (audit F27).
    let never = crossbeam_channel::never::<Vec<f32>>();
    let (mut mic_open, mut sys_open) = (true, true);
    while mic_thread.as_ref().is_some_and(|t| !t.is_finished()) || sys_thread.as_ref().is_some_and(|t| !t.is_finished())
    {
        drain();
        // Wake as soon as either capture thread hands over audio; otherwise
        // check every few milliseconds whether both have finished.
        crossbeam_channel::select! {
            recv(if mic_open { &mic } else { &never }) -> frames => match frames {
                Ok(frames) => { let _ = mic_tx.send(frames); }
                Err(_) => mic_open = false,
            },
            recv(if sys_open { &sys } else { &never }) -> frames => match frames {
                Ok(frames) => { let _ = sys_tx.send(frames); }
                Err(_) => sys_open = false,
            },
            default(std::time::Duration::from_millis(5)) => {}
        }
    }
    if let Some(thread) = mic_thread {
        let _ = thread.join();
    }
    if let Some(thread) = sys_thread {
        let _ = thread.join();
    }
    drain();
    (mic_tail, sys_tail)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn start_rig(
    target: DualChannelTarget,
    stop_signal: &Arc<AtomicBool>,
    mic: Mic<'_>,
    loss: Arc<crate::audio::mic_stream::CaptureLoss>,
) -> Result<CaptureRig, String> {
    use meeting_record::{capture, CaptureOptions, CaptureTarget, MicrophoneSource};

    let capture_target = match target {
        DualChannelTarget::System => CaptureTarget::System,
        DualChannelTarget::Process(pid) => CaptureTarget::Process { pid },
    };

    let (mic_tx, mic_rx) = bounded::<Vec<f32>>(256);
    let (sys_tx, sys_rx) = bounded::<Vec<f32>>(256);

    // meeting-record can only open the system default microphone, and moves
    // along when the system changes it. A mic chosen in Settings is captured
    // through cpal instead, also when it is the default right now.
    let mic_stop = Arc::new(AtomicBool::new(false));
    let mut mic_fell_back = false;
    let custom_mic = if let Mic::Named(name) = mic {
        match spawn_named_mic_capture(
            name,
            mic_tx.clone(),
            [stop_signal.clone(), mic_stop.clone()],
            loss.clone(),
        ) {
            Ok(handle) => Some(handle),
            Err(e) => {
                log::warn!("[WARN] Selected microphone '{name}' unavailable for the meeting ({e}); using the default");
                mic_fell_back = true;
                None
            }
        }
    } else {
        None
    };

    let session = capture::start(
        capture_target,
        CaptureOptions {
            mono: true,
            microphone: if custom_mic.is_some() || mic == Mic::Off {
                None
            } else {
                Some(MicrophoneSource::Default)
            },
        },
    )
    .map_err(|e| format!("Failed to initialize dual-channel audio capture: {}", e));
    let session = match session {
        Ok(s) => Arc::new(s),
        Err(e) => {
            mic_stop.store(true, Ordering::Relaxed);
            if let Some(h) = custom_mic {
                let _ = h.join();
            }
            return Err(e);
        }
    };

    log::info!(
        "[INFO] Dual-channel capture session initialized (target: {:?})",
        capture_target
    );

    let mic_thread = if let Some(handle) = custom_mic {
        Some(handle)
    } else if mic == Mic::Off {
        None
    } else {
        let session_mic = session.clone();
        let stop_mic = stop_signal.clone();
        let loss_mic = loss.clone();
        Some(std::thread::spawn(move || {
            crate::app::platform_tuning::apply_thread_performance_affinity();
            let mut mic_frames = 0usize;
            let mic_started = std::time::Instant::now();
            let mut to_48k = MonoTrack::new();
            if let Some(track) = session_mic.microphone() {
                log::info!(
                    "[INFO] Dual-channel mic track started: rate={:.1}Hz, channels={}",
                    track.sample_rate(),
                    track.channels()
                );
                while !stop_mic.load(Ordering::Relaxed) {
                    match track.recv() {
                        Some(chunk) => {
                            let mono_48k = to_48k.push(&chunk.frames, chunk.channels, chunk.sample_rate);
                            mic_frames += mono_48k.len();
                            if !send_track_frames(&mic_tx, mono_48k, std::slice::from_ref(&stop_mic), &loss_mic) {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                let tail = to_48k.finish();
                mic_frames += tail.len();
                if !tail.is_empty() {
                    send_track_frames(&mic_tx, tail, std::slice::from_ref(&stop_mic), &loss_mic);
                }
            }
            log::info!(
                "[CAPTURE] mic delivered {:.2}s of 48k samples over {:.2}s wall",
                mic_frames as f64 / 48_000.0,
                mic_started.elapsed().as_secs_f64()
            );
        }))
    };

    let session_sys = session.clone();
    let stop_sys = stop_signal.clone();
    let loss_sys = loss;
    let sys_thread = std::thread::spawn(move || {
        crate::app::platform_tuning::apply_thread_performance_affinity();
        let mut sys_frames = 0usize;
        let sys_started = std::time::Instant::now();
        let mut to_48k = MonoTrack::new();
        let track = session_sys.system_audio();
        log::info!(
            "[INFO] Dual-channel sys track started: rate={:.1}Hz, channels={}",
            track.sample_rate(),
            track.channels()
        );
        while !stop_sys.load(Ordering::Relaxed) {
            match track.recv() {
                Some(chunk) => {
                    let mono_48k = to_48k.push(&chunk.frames, chunk.channels, chunk.sample_rate);
                    sys_frames += mono_48k.len();
                    if !send_track_frames(&sys_tx, mono_48k, std::slice::from_ref(&stop_sys), &loss_sys) {
                        break;
                    }
                }
                None => break,
            }
        }
        let tail = to_48k.finish();
        sys_frames += tail.len();
        if !tail.is_empty() {
            send_track_frames(&sys_tx, tail, std::slice::from_ref(&stop_sys), &loss_sys);
        }
        log::info!(
            "[CAPTURE] callers delivered {:.2}s of 48k samples over {:.2}s wall",
            sys_frames as f64 / 48_000.0,
            sys_started.elapsed().as_secs_f64()
        );
    });

    Ok(CaptureRig {
        session: Some(session),
        mic_rx,
        sys_rx,
        mic_thread,
        sys_thread: Some(sys_thread),
        mic_stop,
        mic_fell_back,
        mic_arrived: false,
        sys_arrived: false,
    })
}

/// (pid, owning app bundle path) of every process currently producing output.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn current_audio_processes(sys: &mut sysinfo::System) -> Vec<(u32, std::path::PathBuf)> {
    let pids: Vec<u32> = meeting_record::meetings::audio_processes()
        .into_iter()
        .filter(|p| p.is_playing_audio)
        .map(|p| p.pid)
        .collect();
    pids.into_iter()
        .filter_map(|pid| app_path_of(sys, pid).map(|path| (pid, path)))
        .collect()
}

/// App bundle path of any process, whether or not it is doing audio.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn app_path_of(sys: &mut sysinfo::System, pid: u32) -> Option<std::path::PathBuf> {
    let spid = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    sys.process(spid).and_then(|p| p.exe()).map(app_bundle_path)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn start_dual_channel_capture(
    target: DualChannelTarget,
    file_tx: Sender<Vec<f32>>,
    whisper_tx: Sender<Vec<f32>>,
    app_handle: AppHandle,
    stop_signal: Arc<AtomicBool>,
    mic_device: Option<String>,
    loss: Arc<crate::audio::mic_stream::CaptureLoss>,
) -> Result<DualChannelCaptureHandle, String> {
    // Snapshot BEFORE opening the tap. Taking this afterwards could classify a
    // helper that started in between as already tapped and never recover it.
    let mut sys = sysinfo::System::new().map_err(|e| format!("Couldn't list running apps: {e}"))?;
    let snapshot = within(REOPEN, &stop_signal, move || {
        let meeting_app = match target {
            DualChannelTarget::Process(pid) => app_path_of(&mut sys, pid),
            DualChannelTarget::System => None,
        };
        let tapped: std::collections::HashSet<u32> = meeting_app
            .as_deref()
            .map(|app| {
                current_audio_processes(&mut sys)
                    .into_iter()
                    .filter(|(_, path)| path.as_path() == app)
                    .map(|(pid, _)| pid)
                    .collect()
            })
            .unwrap_or_default();
        (sys, meeting_app, tapped)
    });
    let (sys, meeting_app, initial_tapped) = snapshot.ok_or(AUDIO_FROZEN)?;
    SYSTEM_AUDIO_RETRY.store(false, Ordering::Release);
    let first = {
        let (stop, mic_device, loss) = (stop_signal.clone(), mic_device.clone(), loss.clone());
        within(FIRST_OPEN, &stop_signal, move || {
            let mic = mic_device.as_deref().map_or(Mic::Default, Mic::Named);
            start_rig(target, &stop, mic, loss)
        })
    };
    let rig = first.unwrap_or_else(|| Err(AUDIO_FROZEN.into()))?;
    announce_mic_fallback(&app_handle, rig.mic_fell_back);
    *DIAGNOSTICS.lock_or_recover() = Some(CaptureDiagnostics {
        active: true,
        target: format!("{:?}", target),
        watchdog_app: meeting_app.as_ref().map(|a| a.display().to_string()),
        tapped_pids: initial_tapped.iter().copied().collect(),
        ..Default::default()
    });

    let stop_combiner = stop_signal.clone();
    let stop_for_rig = stop_signal.clone();
    let capture_thread = std::thread::spawn(move || {
        crate::app::platform_tuning::apply_thread_performance_affinity();

        let mut rig = rig;
        let mut mic_deque: VecDeque<f32> = VecDeque::with_capacity(48000);
        let mut sys_deque: VecDeque<f32> = VecDeque::with_capacity(48000);

        // try_send never blocks this capture thread, so a full queue drops audio.
        // Count it (per queue) so a lagging transcriber or writer is visible.
        let mut dropped_transcriber_samples: u64 = 0;
        let mut dropped_file_samples: u64 = 0;
        let mut warned_drop = false;
        let mut gap_filled_samples: u64 = 0;
        let started = std::time::Instant::now();
        let mut call_health = CallAudioHealth::default();
        let mut mic_health = MicHealth::default();
        let audio_apps = meeting_app.as_ref().map(|_| AudioProcessWatch::start(sys));
        let mut current_target = target;
        let mut recovery = recovery::Recovery::default();
        let mut recovery_waiting = false;
        // A restart failed, so there is no live capture until the next one works.
        let mut rig_dead = false;
        let mut stalled = false;
        let mut session_failed = false;
        let mut interrupted_noted = false;
        let mut last_call_packet = std::time::Instant::now();
        let mut last_mic_packet = std::time::Instant::now();
        let mut last_health_check = std::time::Instant::now();

        // Callers-track watchdog (meeting-process captures only): the tap covers
        // the meeting app's processes that did audio at start; restart it when
        // another process of that app starts doing audio.
        let mut tapped = initial_tapped;
        let mut last_process_check = std::time::Instant::now();
        match (&meeting_app, target) {
            (Some(app), _) => log::info!(
                "[INFO] Callers track watchdog on {} (tapped pids {:?})",
                app.display(),
                tapped
            ),
            (None, DualChannelTarget::Process(pid)) => {
                log::info!(
                    "[INFO] Callers track watchdog off: cannot resolve the app of pid {}",
                    pid
                )
            }
            _ => {}
        }

        let mut last_level_emit = std::time::Instant::now();
        let mut mic_sum_sq = 0.0f32;
        let mut sys_sum_sq = 0.0f32;
        let mut level_samples = 0usize;

        const CHUNK_SIZE: usize = 960; // 20ms @ 48kHz
                                       // Without headphones the mic hears the callers too; take them back out.
        let mut aec = crate::audio::echo_cancel::EchoCanceller::new();
        // Auto-record on Discord or Slack records as usual but listens for
        // another voice; a call where nobody else spoke is not kept.
        let mut wait_gate = crate::meetings::meeting_wait::is_waiting().then(crate::meetings::meeting_wait::Gate::new);
        if wait_gate.is_some() {
            log::info!("[INFO] Call recording is kept only if another voice is heard");
        }

        while !stop_combiner.load(Ordering::Relaxed) {
            let mut got_anything = false;

            // Drain incoming microphone packets
            while let Ok(frames) = rig.mic_rx.try_recv() {
                got_anything = true;
                last_mic_packet = std::time::Instant::now();
                if !std::mem::replace(&mut rig.mic_arrived, true) {
                    start_in_step(&mut mic_deque, &sys_deque, frames.len());
                }
                match mic_health.observe(&frames) {
                    Some(MicNews::Silent) => emit_call_audio_status(
                        &app_handle,
                        "mic_silent",
                        "No sound is coming from your microphone. If you haven't muted it, check it or choose another one in Settings.",
                    ),
                    Some(MicNews::Heard) => {
                        emit_call_audio_status(&app_handle, "restored", "Your microphone is working again.")
                    }
                    None => {}
                }
                for s in frames {
                    mic_deque.push_back(s);
                    mic_sum_sq += s * s;
                }
            }

            // Drain incoming system audio packets
            while let Ok(frames) = rig.sys_rx.try_recv() {
                got_anything = true;
                if !frames.is_empty() {
                    if !std::mem::replace(&mut rig.sys_arrived, true) {
                        start_in_step(&mut sys_deque, &mic_deque, frames.len());
                    }
                    last_call_packet = std::time::Instant::now();
                    if recovery_waiting {
                        recovery_waiting = false;
                        emit_call_audio_status(&app_handle, "restored", "Meeting audio capture reconnected.");
                    }
                }
                if call_health.observe(&frames) {
                    emit_call_audio_status(&app_handle, "restored", "Call audio is coming through.");
                }
                for s in frames {
                    sys_deque.push_back(s);
                    sys_sum_sq += s * s;
                }
            }

            // Without a microphone every restart opens the call alone, until one is back.
            let wanted_mic = mic_device.as_deref().map_or(Mic::Default, Mic::Named);
            let mic = if recovery.without_mic() { Mic::Off } else { wanted_mic };

            if SYSTEM_AUDIO_RETRY.swap(false, Ordering::AcqRel) {
                let (mic_tail, sys_tail, restarted) = restart_rig(
                    &mut rig,
                    DualChannelTarget::System,
                    &stop_for_rig,
                    mic,
                    &app_handle,
                    loss.clone(),
                );
                mic_deque.extend(mic_tail.try_iter().flatten());
                sys_deque.extend(sys_tail.try_iter().flatten());
                rig_dead = restarted.is_err();
                current_target = DualChannelTarget::System;
                update_diagnostics(|d| {
                    d.fell_back_to_system = true;
                    d.target = "System".into();
                    d.tap_restarts += 1;
                });
                emit_call_audio_status(
                    &app_handle,
                    "fallback",
                    "Retrying with all system audio. Other apps' sounds may also be recorded.",
                );
                last_call_packet = std::time::Instant::now();
                last_mic_packet = last_call_packet;
            }

            if stop_combiner.load(Ordering::Relaxed) {
                break;
            }
            // Absence of packets while the call app has active output is a
            // stalled tap. Delivered silent packets are ordinary quiet time.
            // Both are only looked at once a second, so keep the last answer.
            if last_health_check.elapsed() >= AUDIO_PROCESS_CHECK {
                last_health_check = std::time::Instant::now();
                stalled = !rig_dead
                    && last_call_packet.elapsed() >= std::time::Duration::from_secs(5)
                    && meeting_app
                        .as_deref()
                        .zip(audio_apps.as_ref())
                        .is_some_and(|(app, apps)| apps.now().iter().any(|(_, path)| path.as_path() == app));
                session_failed = !rig_dead && rig.session.as_ref().is_some_and(|s| s.failure().is_some());
            }
            // An open microphone sends something all the time, even in a silent
            // room. Nothing at all means it, or the whole sound system, froze.
            let mic_frozen = last_mic_packet.elapsed() >= std::time::Duration::from_secs(5);
            let mic_down = rig_dead || rig.mic_thread.as_ref().is_some_and(|t| mic_frozen || t.is_finished());
            let sys_down = rig_dead || rig.sys_thread.as_ref().is_some_and(|t| t.is_finished());
            let now = std::time::Instant::now();

            if !(stalled || session_failed || mic_down || sys_down) {
                recovery.healthy(now);
            } else {
                // Call audio still arriving: only the microphone is gone.
                let mic_only = mic_down && !sys_down && !stalled && !session_failed;
                if !interrupted_noted && !(mic_only && recovery.mic_given_up()) {
                    interrupted_noted = true;
                    loss.warn_meeting("Meeting audio capture was interrupted; some audio may be missing.".into());
                    emit_call_audio_status(
                        &app_handle,
                        "recovering",
                        "Meeting audio capture was interrupted. Reconnecting…",
                    );
                }
                match recovery.problem(now, mic_only) {
                    recovery::Step::Wait => {}
                    recovery::Step::KeepWithoutMic => {
                        log::warn!("[WARN] Microphone did not come back; recording the call without it");
                        announce_mic_lost(&app_handle, &loss);
                    }
                    recovery::Step::GiveUp => {
                        crate::meetings::meeting_wait::capture_failed();
                        emit_call_audio_status(
                            &app_handle,
                            "failed",
                            "Meeting audio capture could not recover. The captured recording will be saved.",
                        );
                        let _ = app_handle.emit(crate::app::events::AUDIO_DISCONNECTED, serde_json::json!({ "code": "meeting_capture_lost", "message": "Meeting audio capture could not recover" }));
                        stop_combiner.store(true, Ordering::Relaxed);
                        break;
                    }
                    recovery::Step::Restart { to_system } => {
                        recovery_waiting = true;
                        let retry_target = if to_system {
                            DualChannelTarget::System
                        } else {
                            current_target
                        };
                        let (mic_tail, sys_tail, restarted) =
                            restart_rig(&mut rig, retry_target, &stop_for_rig, mic, &app_handle, loss.clone());
                        mic_deque.extend(mic_tail.try_iter().flatten());
                        sys_deque.extend(sys_tail.try_iter().flatten());
                        (stalled, session_failed) = (false, false);
                        last_call_packet = std::time::Instant::now();
                        last_mic_packet = last_call_packet;
                        match restarted {
                            Ok(()) => {
                                rig_dead = false;
                                interrupted_noted = false;
                                recovery.started();
                                current_target = if capture_diagnostics().is_some_and(|d| d.fell_back_to_system) {
                                    DualChannelTarget::System
                                } else {
                                    retry_target
                                };
                                update_diagnostics(|d| {
                                    d.tap_restarts += 1;
                                    d.target = format!("{:?}", current_target);
                                    d.fell_back_to_system |= current_target == DualChannelTarget::System;
                                });
                            }
                            Err(e) => {
                                rig_dead = true;
                                let give_up = match recovery.start_failed() {
                                    recovery::FailedStart::Retry => false,
                                    recovery::FailedStart::GiveUp => true,
                                    recovery::FailedStart::TryWithoutMic { last } => {
                                        let (_, _, alone) = restart_rig(
                                            &mut rig,
                                            retry_target,
                                            &stop_for_rig,
                                            Mic::Off,
                                            &app_handle,
                                            loss.clone(),
                                        );
                                        rig_dead = alone.is_err();
                                        last && rig_dead
                                    }
                                };
                                if !rig_dead {
                                    log::warn!("[WARN] No microphone opens ({e}); recording the call without it");
                                    recovery.opened_without_mic(std::time::Instant::now());
                                    interrupted_noted = false;
                                    last_call_packet = std::time::Instant::now();
                                    last_mic_packet = last_call_packet;
                                    current_target = if capture_diagnostics().is_some_and(|d| d.fell_back_to_system) {
                                        DualChannelTarget::System
                                    } else {
                                        retry_target
                                    };
                                    update_diagnostics(|d| {
                                        d.tap_restarts += 1;
                                        d.target = format!("{:?}", current_target);
                                    });
                                    // The status below is the news, not "reconnected".
                                    recovery_waiting = false;
                                    announce_mic_lost(&app_handle, &loss);
                                }
                                if give_up {
                                    crate::meetings::meeting_wait::capture_failed();
                                    loss.warn_meeting(format!("Meeting audio stopped and could not restart: {e}"));
                                    emit_call_audio_status(&app_handle, "failed", "Meeting audio capture could not recover. The captured recording will be saved.");
                                    let _ = app_handle.emit(crate::app::events::AUDIO_DISCONNECTED, serde_json::json!({
                                        "code": "meeting_capture_lost",
                                        "message": format!("meeting audio capture stopped and could not restart ({e})"),
                                    }));
                                    stop_combiner.store(true, Ordering::Relaxed);
                                    break;
                                }
                            }
                        }
                        if stop_combiner.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                }
            }

            if !rig_dead && recovery.mic_check_due(now) && microphone_present() {
                log::info!("[INFO] A microphone is back; adding it to the call recording");
                let (_, sys_tail, restarted) = restart_rig(
                    &mut rig,
                    current_target,
                    &stop_for_rig,
                    wanted_mic,
                    &app_handle,
                    loss.clone(),
                );
                sys_deque.extend(sys_tail.try_iter().flatten());
                last_call_packet = std::time::Instant::now();
                last_mic_packet = last_call_packet;
                match restarted {
                    Ok(()) => {
                        recovery.mic_returned();
                        emit_call_audio_status(&app_handle, "restored", "Your microphone is being recorded again.");
                    }
                    Err(e) => {
                        log::warn!("[WARN] That microphone didn't open ({e}); carrying on without it");
                        recovery.mic_check_failed(std::time::Instant::now());
                        let (_, _, alone) = restart_rig(
                            &mut rig,
                            current_target,
                            &stop_for_rig,
                            Mic::Off,
                            &app_handle,
                            loss.clone(),
                        );
                        // A failed restart is picked up by the recovery above on the next pass.
                        rig_dead = alone.is_err();
                    }
                }
                if capture_diagnostics().is_some_and(|d| d.fell_back_to_system) {
                    current_target = DualChannelTarget::System;
                }
            }

            if call_health.needs_warning(started.elapsed()) {
                emit_call_audio_status(&app_handle, "silent", "No sound from other participants has been captured yet. If someone is speaking, retry call audio or check System Audio Recording permission.");
            }

            if let (Some(app), DualChannelTarget::Process(pid), false) = (&meeting_app, current_target, rig_dead) {
                if last_process_check.elapsed() >= AUDIO_PROCESS_CHECK {
                    last_process_check = std::time::Instant::now();
                    let new_pids = untapped_meeting_audio_pids(
                        &tapped,
                        app,
                        &audio_apps.as_ref().map(AudioProcessWatch::now).unwrap_or_default(),
                    );
                    if !new_pids.is_empty() {
                        log::warn!(
                            "[WARN] Meeting app started audio in process(es) {:?} outside the callers tap; restarting the tap",
                            new_pids
                        );
                        let (old_mic_rx, old_sys_rx, restarted) = restart_rig(
                            &mut rig,
                            DualChannelTarget::Process(pid),
                            &stop_for_rig,
                            mic,
                            &app_handle,
                            loss.clone(),
                        );
                        // A failed restart is picked up by the recovery above on the next pass.
                        rig_dead = restarted.is_err();
                        // Keep whatever the old session had already delivered.
                        while let Ok(frames) = old_mic_rx.try_recv() {
                            mic_deque.extend(frames);
                        }
                        while let Ok(frames) = old_sys_rx.try_recv() {
                            call_health.observe(&frames);
                            sys_deque.extend(frames);
                        }
                        last_call_packet = std::time::Instant::now();
                        last_mic_packet = last_call_packet;
                        // Keep the pre-start snapshot; a helper starting during
                        // restart must remain eligible for the next check.
                        tapped.extend(new_pids);
                        let pids: Vec<u32> = tapped.iter().copied().collect();
                        update_diagnostics(|d| {
                            d.tap_restarts += 1;
                            d.tapped_pids = pids;
                        });
                        if capture_diagnostics().is_some_and(|d| d.fell_back_to_system) {
                            current_target = DualChannelTarget::System;
                        }
                    }
                }
            }

            // Arrival jitter is not missing audio. Padding the shorter queue on
            // every poll accumulated silence repeatedly and made a 38-second
            // meeting play back as ~57 seconds. Pair only frames that both tracks
            // actually delivered; pad a final unmatched tail once on stop below.
            // Only a track that has stopped delivering for a second is filled.
            let filled = fill_stalled_track(&mut mic_deque, &mut sys_deque);
            if filled > 0 {
                if gap_filled_samples == 0 {
                    log::warn!(
                        "[WARN] A dual-channel track stopped delivering audio; recording silence for it meanwhile"
                    );
                }
                loss.gap_frames.fetch_add(filled as u64, Ordering::Relaxed);
                gap_filled_samples += filled as u64;
            }

            // Interleave available matching frames in steady 20ms chunks
            let available = mic_deque.len().min(sys_deque.len());
            if available >= CHUNK_SIZE {
                let chunks_to_process = available / CHUNK_SIZE;
                for _ in 0..chunks_to_process {
                    let (interleaved, mono_mix) =
                        cancel_echo_and_mix(&mut aec, &mut mic_deque, &mut sys_deque, CHUNK_SIZE, false);
                    let frames = mono_mix.len();
                    if frames == 0 {
                        continue;
                    }
                    level_samples += frames;

                    // A dictation during the call takes the mic channel too.
                    crate::meetings::meeting_dictation::feed_stereo(&interleaved);
                    if wait_gate.as_mut().is_some_and(|gate| gate.listen(&interleaved)) {
                        log::info!("[INFO] Another voice on the call; the recording will be kept");
                        wait_gate = None;
                        crate::meetings::meeting_wait::emit(&app_handle);
                    }
                    let frames = mono_mix.len() as u64;
                    let before = loss.file_frames.load(Ordering::Relaxed);
                    if loss.send_file(&file_tx, interleaved, 2) {
                        let _ = app_handle.emit(crate::app::events::RECORDING_AUDIO_DROPPED, "The disk fell behind and a moment of meeting audio was lost. Recording continues; the recording will be kept.");
                    }
                    dropped_file_samples += loss.file_frames.load(Ordering::Relaxed) - before;
                    if whisper_tx.try_send(mono_mix).is_err() {
                        loss.preview_frames.fetch_add(frames, Ordering::Relaxed);
                        dropped_transcriber_samples += frames;
                    }
                    if !warned_drop && (dropped_file_samples > 0 || dropped_transcriber_samples > 0) {
                        warned_drop = true;
                        log::warn!(
                            "[WARN] Dual-channel capture is dropping audio: {} (queue full)",
                            if dropped_file_samples > 0 {
                                "recording file"
                            } else {
                                "live transcriber"
                            }
                        );
                    }
                }
            }

            // Emit dual-channel level indicators to UI (~20 updates/sec)
            if last_level_emit.elapsed() >= std::time::Duration::from_millis(50) {
                update_diagnostics(|d| {
                    d.call_audio_seen = call_health.seen;
                    d.call_audio_warning = call_health.warned;
                });
                if level_samples > 0 {
                    let mic_rms = (mic_sum_sq / level_samples as f32).sqrt().min(1.0);
                    let sys_rms = (sys_sum_sq / level_samples as f32).sqrt().min(1.0);

                    let _ = app_handle.emit(
                        crate::app::events::DUAL_AUDIO_LEVELS,
                        serde_json::json!({
                            "mic": mic_rms,
                            "system": sys_rms
                        }),
                    );
                }
                mic_sum_sq = 0.0;
                sys_sum_sq = 0.0;
                level_samples = 0;
                last_level_emit = std::time::Instant::now();
            }

            if !got_anything || mic_deque.len() < CHUNK_SIZE || sys_deque.len() < CHUNK_SIZE {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        // Stopped while the call audio was not coming through.
        if rig_dead || stalled {
            crate::meetings::meeting_wait::capture_failed();
        }

        // On stop: close session to unblock reader threads
        let mut closing = std::mem::replace(&mut rig, CaptureRig::closed());
        let tail = within(std::time::Duration::from_secs(5), &AtomicBool::new(false), move || {
            closing.shutdown()
        });
        if tail.is_none() {
            log::warn!("[WARN] {AUDIO_FROZEN}; saving the recording without its last moment");
        }

        // Drain any remaining buffered frames
        if let Some((mic_rx, sys_rx)) = tail {
            while let Ok(frames) = mic_rx.try_recv() {
                mic_deque.extend(frames);
            }
            while let Ok(frames) = sys_rx.try_recv() {
                call_health.observe(&frames);
                sys_deque.extend(frames);
            }
        }
        if call_health.warns_at_stop(started.elapsed(), wait_gate.is_some()) {
            loss.warn_meeting("No sound was captured from other participants. They may have been silent; verify call audio before relying on this recording.".into());
        }

        // The tail goes to the live transcriber as well as the file.
        let remaining = mic_deque.len().max(sys_deque.len());
        let (interleaved, mono_mix) = cancel_echo_and_mix(&mut aec, &mut mic_deque, &mut sys_deque, remaining, true);
        let remaining = mono_mix.len();
        if remaining > 0 {
            let before = loss.file_frames.load(Ordering::Relaxed);
            if loss.send_file(&file_tx, interleaved, 2) {
                let _ = app_handle.emit(
                    crate::app::events::RECORDING_AUDIO_DROPPED,
                    "The last moment of the meeting audio could not be saved; the recording will be kept.",
                );
            }
            dropped_file_samples += loss.file_frames.load(Ordering::Relaxed) - before;
            if whisper_tx.try_send(mono_mix).is_err() {
                loss.preview_frames.fetch_add(remaining as u64, Ordering::Relaxed);
                dropped_transcriber_samples += remaining as u64;
            }
        }

        let secs = |n: u64| n as f64 / 48_000.0;
        update_diagnostics(|d| {
            d.active = false;
            d.call_audio_seen = call_health.seen;
            d.call_audio_warning = !call_health.seen;
            d.dropped_file_seconds = secs(dropped_file_samples);
            d.dropped_transcriber_seconds = secs(dropped_transcriber_samples);
            d.gap_filled_seconds = secs(gap_filled_samples);
        });
        if dropped_file_samples > 0 || dropped_transcriber_samples > 0 {
            log::warn!(
                "[WARN] Dual-channel audio dropped: {:.1}s from the recording file, {:.1}s from the live transcriber",
                secs(dropped_file_samples),
                secs(dropped_transcriber_samples)
            );
        } else {
            log::info!("[INFO] Dual-channel capture: no audio dropped");
        }
        log::info!("[INFO] Dual-channel capture thread cleanly terminated");
    });

    Ok(DualChannelCaptureHandle {
        stop_signal,
        capture_thread,
    })
}

/// Replaces `rig` with a fresh session on `target` and returns the old session's
/// receivers (already shut down) so their buffered audio can be kept. The crate
/// resolves a process target's audio processes when a session starts, so a restart
/// is how newly active processes get included. If the new session cannot start,
/// falls back to system audio, and failing that leaves the callers track silent.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn restart_rig(
    rig: &mut CaptureRig,
    target: DualChannelTarget,
    stop_signal: &Arc<AtomicBool>,
    mic: Mic<'_>,
    app: &AppHandle,
    loss: Arc<crate::audio::mic_stream::CaptureLoss>,
) -> (ChunkReceiver, ChunkReceiver, Result<(), String>) {
    // The crate allows one capture session at a time: stop before starting anew.
    // A cpal microphone has to be released too before the new rig reopens it.
    let mut old = std::mem::replace(rig, CaptureRig::closed());
    let work = {
        let (stop_signal, app) = (stop_signal.clone(), app.clone());
        let off = mic == Mic::Off;
        let named = match mic {
            Mic::Named(name) => Some(name.to_string()),
            _ => None,
        };
        move || {
            let mic = match named.as_deref() {
                _ if off => Mic::Off,
                Some(name) => Mic::Named(name),
                None => Mic::Default,
            };
            let tail = old.shutdown();
            let fresh = start_rig(target, &stop_signal, mic, loss.clone()).or_else(|e| {
                if target == DualChannelTarget::System {
                    return Err(e);
                }
                log::warn!(
                    "[WARN] Restarting the meeting tap failed ({}); falling back to system audio",
                    e
                );
                update_diagnostics(|d| d.fell_back_to_system = true);
                emit_call_audio_status(
                    &app,
                    "fallback",
                    "Using all system audio because meeting-only capture failed. Other apps' sounds may also be recorded.",
                );
                start_rig(DualChannelTarget::System, &stop_signal, mic, loss.clone())
            });
            (tail, fresh)
        }
    };
    let Some((tail, fresh)) = within(REOPEN, stop_signal, work) else {
        log::warn!("[WARN] {AUDIO_FROZEN}; could not restart the call capture");
        let nothing = crossbeam_channel::never;
        return (nothing(), nothing(), Err(AUDIO_FROZEN.into()));
    };
    match fresh {
        Ok(new_rig) => {
            let fell_back = new_rig.mic_fell_back;
            *rig = new_rig;
            announce_mic_fallback(app, fell_back);
            (tail.0, tail.1, Ok(()))
        }
        // The old rig is shut down and stays that way; the caller decides
        // whether to try again later or give up.
        Err(e) => {
            log::warn!("[WARN] Could not restart dual-channel capture: {e}");
            (tail.0, tail.1, Err(e))
        }
    }
}

/// Captures the input device named `name` through cpal on its own thread,
/// sending mono 48 kHz chunks to `tx` until either `stops` flag is set.
/// Returns an error when the device is missing or cannot be opened.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn spawn_named_mic_capture(
    name: &str,
    tx: Sender<Vec<f32>>,
    stops: [Arc<AtomicBool>; 2],
    loss: Arc<crate::audio::mic_stream::CaptureLoss>,
) -> Result<std::thread::JoinHandle<()>, String> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    if !host
        .input_devices()
        .map_err(|e| e.to_string())?
        .any(|d| d.name().ok().as_deref() == Some(name))
    {
        return Err("device not found".into());
    }

    // cpal streams are not Send on macOS: open and own it on the capture thread.
    let name = name.to_string();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let handle = std::thread::spawn(move || {
        use cpal::traits::StreamTrait;
        let opened = (|| -> Result<_, String> {
            let device = cpal::default_host()
                .input_devices()
                .map_err(|e| e.to_string())?
                .find(|d| d.name().ok().as_deref() == Some(name.as_str()))
                .ok_or("device not found")?;
            let supported = device.default_input_config().map_err(|e| e.to_string())?;
            let format = supported.sample_format();
            let config: cpal::StreamConfig = supported.into();
            let (channels, rate) = (config.channels as u32, config.sample_rate.0);
            let to_48k = std::sync::Arc::new(std::sync::Mutex::new(MonoTrack::new()));
            let callback_resampler = to_48k.clone();
            let callback_tx = tx.clone();
            let callback_stops = stops.clone();
            let callback_loss = loss.clone();
            let failed = Arc::new(AtomicBool::new(false));
            let error_flag = failed.clone();
            let stream = crate::audio::mic_stream::build_input_stream_f32(
                &device,
                &config,
                format,
                move |data: &[f32]| {
                    let out =
                        callback_resampler
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(data, channels, rate as f64);
                    if !out.is_empty() {
                        send_track_frames(&callback_tx, out, &callback_stops, &callback_loss);
                    }
                },
                move |e| {
                    log::error!("[ERROR] Meeting microphone stream error: {e}");
                    error_flag.store(true, Ordering::Relaxed);
                },
            )
            .map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;
            log::info!(
                "[INFO] Dual-channel mic track: '{}' via cpal ({} ch, {} Hz, {:?})",
                name,
                channels,
                rate,
                format
            );
            Ok((stream, to_48k, tx, stops, loss, failed))
        })();
        match opened {
            Ok((stream, to_48k, tx, stops, loss, failed)) => {
                let _ = ready_tx.send(Ok(()));
                // A stream error has to end this thread. The capture loop treats a
                // finished microphone thread as a dropped device and reopens it.
                while !failed.load(Ordering::Relaxed) && !stops.iter().any(|s| s.load(Ordering::Relaxed)) {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                drop(stream);
                let tail = to_48k.lock().unwrap_or_else(|e| e.into_inner()).finish();
                if !tail.is_empty() {
                    send_track_frames(&tx, tail, &stops, &loss);
                }
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        }
    });
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(e)
        }
        Err(_) => Err("microphone thread exited".into()),
    }
}

/// Sends a track chunk without blocking the capture thread. Returns `false`
/// when the receiver is gone so a reader loop can exit.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
fn send_track_frames(
    tx: &Sender<Vec<f32>>,
    frames: Vec<f32>,
    stops: &[Arc<AtomicBool>],
    loss: &crate::audio::mic_stream::CaptureLoss,
) -> bool {
    // Full queues always lose requested audio. A send after intentional
    // Stop can meet a closed receiver; that is outside the capture window.
    match tx.try_send(frames) {
        Ok(()) => true,
        Err(crossbeam_channel::TrySendError::Full(frames)) => {
            loss.input_frames.fetch_add(frames.len() as u64, Ordering::Relaxed);
            true
        }
        Err(crossbeam_channel::TrySendError::Disconnected(frames)) => {
            if !stops.iter().any(|s| s.load(Ordering::Relaxed)) {
                loss.input_frames.fetch_add(frames.len() as u64, Ordering::Relaxed);
            }
            false
        }
    }
}

/// One track's audio as mono at one rate (48 kHz for a call), through a single resampler for the whole
/// stream. Resampling each chunk on its own rounds every chunk's length, and
/// the mic and callers tracks drift apart over a long meeting.
pub(crate) struct MonoTrack {
    target: u32,
    rate: u32,
    resampler: Option<crate::audio::audio_preprocess::StreamingResampler>,
}

impl MonoTrack {
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", test)), allow(dead_code))]
    fn new() -> Self {
        Self::at(48_000)
    }

    pub(crate) fn at(target: u32) -> Self {
        Self {
            target,
            rate: 0,
            resampler: None,
        }
    }

    pub(crate) fn push(&mut self, frames: &[f32], channels: u32, sample_rate: f64) -> Vec<f32> {
        let mono = crate::audio::audio_preprocess::downmix_interleaved_to_mono(frames, channels as usize);
        let rate = sample_rate.round() as u32;
        if rate < 1000 {
            return mono;
        }
        let mut out = Vec::new();
        // Created from the first chunk's rate, and again if the device changes it.
        if self.resampler.is_none() || self.rate != rate {
            // Flush what the old resampler still holds: the tracks are paired by
            // sample count, so dropping it would shift this track for good.
            if let Some(mut old) = self.resampler.take() {
                out = old.finish().unwrap_or_default();
            }
            // 1024-frame blocks keep the added latency around 20 ms.
            match crate::audio::audio_preprocess::StreamingResampler::with_target(rate, self.target, 1024) {
                Ok(r) => {
                    self.resampler = Some(r);
                    self.rate = rate;
                }
                Err(e) => {
                    log::error!("[ERROR] Meeting audio resampler: {}", e);
                    out.extend(mono);
                    return out;
                }
            }
        }
        match self.resampler.as_mut().unwrap().push(&mono) {
            Ok(resampled) => out.extend(resampled),
            Err(e) => log::error!("[ERROR] Meeting audio resample failed: {}", e),
        }
        out
    }

    /// The last incomplete block. Dropping the resampler instead loses up to
    /// 1024 source frames, and the mic and callers can lose different amounts.
    fn finish(&mut self) -> Vec<f32> {
        match self.resampler.take() {
            Some(mut resampler) => resampler.finish().unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

// ── Linux Fallback Implementation ───────────────────────────────────────────

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn start_dual_channel_capture(
    _target: DualChannelTarget,
    _file_tx: Sender<Vec<f32>>,
    _whisper_tx: Sender<Vec<f32>>,
    _app_handle: AppHandle,
    _stop_signal: Arc<AtomicBool>,
    _mic_device: Option<String>,
    _loss: Arc<crate::audio::mic_stream::CaptureLoss>,
) -> Result<DualChannelCaptureHandle, String> {
    Err("Dual-channel meeting audio capture is not supported on Linux".into())
}

#[cfg(test)]
mod track_tests {
    use super::*;

    #[test]
    fn a_microphone_that_starts_late_stays_in_step() {
        // Unplugged for 0.8 s while the call went on.
        let mut mic = VecDeque::from(vec![0.5; 100]);
        let sys = VecDeque::from(vec![0.1; 38_980]);
        assert_eq!(start_in_step(&mut mic, &sys, 480), 38_400);
        assert_eq!(mic.len() + 480, sys.len());
        // Ordinary jitter is left alone.
        let mut mic = VecDeque::new();
        assert_eq!(start_in_step(&mut mic, &VecDeque::from(vec![0.1; 2_000]), 480), 0);
        assert!(mic.is_empty());
    }

    #[test]
    fn a_microphone_that_sends_only_silence_is_reported_once() {
        let mut health = MicHealth::default();
        let second = vec![0.0; 48_000];
        for _ in 0..9 {
            assert_eq!(health.observe(&second), None);
        }
        assert_eq!(health.observe(&second), Some(MicNews::Silent));
        assert_eq!(health.observe(&second), None);
        assert_eq!(health.observe(&[0.001; 480]), Some(MicNews::Heard));
        assert_eq!(health.observe(&[0.001; 480]), None);
    }

    #[test]
    fn a_frozen_sound_system_is_not_waited_for() {
        let started = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let running = AtomicBool::new(false);
        assert_eq!(within(ms(5_000), &running, || 7), Some(7));
        assert_eq!(within(ms(100), &running, move || std::thread::sleep(ms(4_000))), None);
        // Once the user stops, a long limit no longer applies.
        let stopped = AtomicBool::new(true);
        assert_eq!(
            within(ms(60_000), &stopped, move || std::thread::sleep(ms(4_000))),
            None
        );
        assert!(started.elapsed() < ms(3_000));
    }

    fn deque(n: usize, v: f32) -> VecDeque<f32> {
        std::iter::repeat_n(v, n).collect()
    }

    mod restart_policy {
        use super::super::recovery::{
            FailedStart, Recovery, Step, HEALTHY_AFTER, MAX_FAILED_STARTS, MAX_MIC_CHECK, MAX_RESTARTS, MIC_CHECK,
            STARTS_WITH_MIC,
        };
        use std::time::{Duration, Instant};

        /// Steps the policy at `now` until it does something other than wait.
        fn next(r: &mut Recovery, now: &mut Instant, mic_only: bool) -> (Step, Duration) {
            let from = *now;
            loop {
                let step = r.problem(*now, mic_only);
                if step != Step::Wait {
                    return (step, now.duration_since(from));
                }
                *now += Duration::from_millis(100);
            }
        }

        #[test]
        fn restarts_wait_longer_each_time_instead_of_three_in_a_row() {
            let mut r = Recovery::default();
            let mut now = Instant::now();
            let mut waits = vec![];
            for _ in 0..6 {
                let (step, waited) = next(&mut r, &mut now, false);
                assert!(matches!(step, Step::Restart { .. }));
                waits.push(waited.as_secs());
            }
            assert_eq!(waits, vec![0, 1, 2, 4, 8, 8]);
        }

        #[test]
        fn the_first_restart_keeps_the_meeting_tap_and_later_ones_use_system_audio() {
            let mut r = Recovery::default();
            let mut now = Instant::now();
            assert_eq!(next(&mut r, &mut now, false).0, Step::Restart { to_system: false });
            assert_eq!(next(&mut r, &mut now, false).0, Step::Restart { to_system: true });
        }

        #[test]
        fn it_gives_up_only_after_the_restarts_run_out() {
            let mut r = Recovery::default();
            let mut now = Instant::now();
            for _ in 0..MAX_RESTARTS {
                assert!(matches!(next(&mut r, &mut now, false).0, Step::Restart { .. }));
            }
            assert_eq!(next(&mut r, &mut now, false).0, Step::GiveUp);
        }

        #[test]
        fn a_missing_mic_never_ends_a_meeting_whose_call_audio_still_records() {
            let mut r = Recovery::default();
            let mut now = Instant::now();
            for _ in 0..MAX_RESTARTS {
                assert!(matches!(next(&mut r, &mut now, true).0, Step::Restart { .. }));
            }
            assert_eq!(next(&mut r, &mut now, true).0, Step::KeepWithoutMic);
            assert!(r.mic_given_up());
            // From then on it just keeps recording, no more restarts for the mic.
            for _ in 0..50 {
                now += Duration::from_secs(1);
                assert_eq!(r.problem(now, true), Step::Wait);
            }
        }

        #[test]
        fn after_the_mic_is_given_up_a_call_audio_stall_still_gets_restarts() {
            let mut r = Recovery::default();
            let mut now = Instant::now();
            for _ in 0..MAX_RESTARTS {
                next(&mut r, &mut now, true);
            }
            assert_eq!(next(&mut r, &mut now, true).0, Step::KeepWithoutMic);
            for _ in 0..5 {
                now += Duration::from_secs(1);
                assert_eq!(r.problem(now, true), Step::Wait);
            }
            assert_eq!(
                next(&mut r, &mut now, false),
                (Step::Restart { to_system: false }, Duration::ZERO)
            );
            // Recording without the mic for a while counts as running cleanly.
            for _ in 1..MAX_RESTARTS {
                next(&mut r, &mut now, false);
            }
            now += HEALTHY_AFTER;
            assert_eq!(r.problem(now, true), Step::Wait);
            assert!(matches!(next(&mut r, &mut now, false).0, Step::Restart { .. }));
        }

        #[test]
        fn running_cleanly_for_a_while_starts_the_count_over() {
            let mut r = Recovery::default();
            let mut now = Instant::now();
            for _ in 0..4 {
                next(&mut r, &mut now, false);
            }
            // A blip right after a restart does not reset anything.
            now += Duration::from_secs(1);
            r.healthy(now);
            assert_eq!(next(&mut r, &mut now, false).1, Duration::from_secs(8));
            now += HEALTHY_AFTER;
            r.healthy(now);
            assert_eq!(
                next(&mut r, &mut now, false),
                (Step::Restart { to_system: false }, Duration::ZERO)
            );
        }

        #[test]
        fn repeated_failures_to_open_a_capture_give_up() {
            // Failing with the microphone and without it, every time.
            let mut r = Recovery::default();
            for n in 1..=MAX_FAILED_STARTS {
                let expected = if n < STARTS_WITH_MIC {
                    FailedStart::Retry
                } else {
                    FailedStart::TryWithoutMic {
                        last: n == MAX_FAILED_STARTS,
                    }
                };
                assert_eq!(r.start_failed(), expected, "failure {n}");
            }
            let mut r = Recovery::default();
            for _ in 1..MAX_FAILED_STARTS {
                r.start_failed();
            }
            r.started();
            assert_eq!(r.start_failed(), FailedStart::Retry);
        }

        /// Unplugging the only microphone ended the meeting after 15 s of
        /// failed restarts, though the call itself could still be recorded.
        #[test]
        fn losing_the_only_microphone_keeps_recording_the_call() {
            let mut r = Recovery::default();
            let t0 = Instant::now();
            let mut now = t0;
            // Both tracks look dead: a capture with a microphone doesn't open.
            loop {
                assert!(matches!(next(&mut r, &mut now, false).0, Step::Restart { .. }));
                if let FailedStart::TryWithoutMic { last } = r.start_failed() {
                    assert!(!last);
                    break;
                }
            }
            assert!(now - t0 <= Duration::from_secs(2), "took {:?}", now - t0);
            r.opened_without_mic(now);
            assert!(r.without_mic());
            // The call alone is healthy. A microphone is looked for every few seconds.
            r.healthy(now);
            assert!(!r.mic_check_due(now));
            now += MIC_CHECK;
            assert!(r.mic_check_due(now));
            assert!(!r.mic_check_due(now), "once per wait");
            now += MIC_CHECK;
            assert!(r.mic_check_due(now), "still none: same wait");
            // One that doesn't open is tried less and less often.
            for _ in 0..10 {
                r.mic_check_failed(now);
            }
            assert!(!r.mic_check_due(now + MAX_MIC_CHECK - Duration::from_secs(1)));
            assert!(r.mic_check_due(now + MAX_MIC_CHECK));
            r.mic_returned();
            assert!(!r.without_mic());
            assert!(!r.mic_check_due(now + MAX_MIC_CHECK * 2));
        }

        #[test]
        fn without_a_microphone_a_call_audio_failure_can_still_give_up() {
            let mut r = Recovery::default();
            r.opened_without_mic(Instant::now());
            for _ in 1..MAX_FAILED_STARTS {
                assert_eq!(r.start_failed(), FailedStart::Retry);
            }
            assert_eq!(r.start_failed(), FailedStart::GiveUp);
        }
    }

    #[test]
    fn jitter_is_left_alone() {
        let (mut mic, mut sys) = (deque(48_000, 0.1), deque(1_000, 0.2));
        assert_eq!(fill_stalled_track(&mut mic, &mut sys), 0);
        assert_eq!((mic.len(), sys.len()), (48_000, 1_000));
    }

    #[test]
    fn a_stalled_track_is_filled_so_the_other_keeps_recording() {
        let (mut mic, mut sys) = (deque(60_000, 0.1), deque(1_000, 0.2));
        assert_eq!(fill_stalled_track(&mut mic, &mut sys), 59_000);
        assert_eq!(sys.len(), 60_000);
        // The call audio that did arrive stays first; silence follows it.
        assert_eq!((sys[999], sys[1_000]), (0.2, 0.0));
        let (file, mono) = interleave_and_mix(&mut mic, &mut sys, 60_000);
        assert_eq!((file.len(), mono.len()), (120_000, 60_000));
        assert_eq!((file[2 * 1_000], file[2 * 1_000 + 1]), (0.1, 0.0));
    }

    #[test]
    fn the_tail_is_mixed_for_the_live_transcriber_too() {
        let (mut mic, mut sys) = (deque(959, 0.4), deque(900, 0.2));
        let (file, mono) = interleave_and_mix(&mut mic, &mut sys, 959);
        assert_eq!((file.len(), mono.len()), (1_918, 959));
        assert!((mono[0] - 0.3).abs() < 1e-6);
        assert!((mono[958] - 0.2).abs() < 1e-6);
    }
}

#[cfg(test)]
mod tests {
    use super::{app_bundle_path, untapped_meeting_audio_pids};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    #[test]
    fn late_mic_callback_after_stop_is_not_loss_but_full_queues_still_are() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let stops = [
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ];
        let loss = crate::audio::mic_stream::CaptureLoss::default();
        assert!(super::send_track_frames(&tx, vec![0.1; 1024], &stops, &loss));
        assert!(super::send_track_frames(&tx, vec![0.2; 1024], &stops, &loss));
        assert_eq!(rx.recv().unwrap(), vec![0.1; 1024]);
        assert_eq!(loss.input_frames.load(std::sync::atomic::Ordering::Relaxed), 1024);
        drop(rx);
        assert!(!super::send_track_frames(&tx, vec![0.3; 1024], &stops, &loss));
        assert_eq!(loss.input_frames.load(std::sync::atomic::Ordering::Relaxed), 2048);
        stops[0].store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!super::send_track_frames(&tx, vec![0.4; 1024], &stops, &loss));
        assert_eq!(loss.input_frames.load(std::sync::atomic::Ordering::Relaxed), 2048);
    }

    #[test]
    fn zero_packets_warn_once_and_quiet_speech_clears_the_warning() {
        let mut health = super::CallAudioHealth::default();
        assert!(!health.observe(&[0.0, f32::NAN]));
        assert!(!health.needs_warning(std::time::Duration::from_secs(14)));
        assert!(health.needs_warning(std::time::Duration::from_secs(15)));
        assert!(!health.needs_warning(std::time::Duration::from_secs(30)));
        assert!(health.observe(&[0.00001]));
        assert!(health.seen);
        assert!(!health.needs_warning(std::time::Duration::from_secs(600)));
        assert!(!health.observe(&[0.0]));
    }

    #[test]
    fn a_silent_call_that_waited_for_others_is_warned_about_however_short() {
        let mut health = super::CallAudioHealth::default();
        let short = std::time::Duration::from_secs(5);
        assert!(health.warns_at_stop(short, true));
        assert!(!health.warns_at_stop(short, false));
        assert!(health.warns_at_stop(std::time::Duration::from_secs(15), false));
        health.observe(&[0.00001]);
        assert!(!health.warns_at_stop(short, true));
    }

    #[test]
    fn caller_warning_does_not_change_the_recorded_samples() {
        let mut mic = vec![0.1, 0.2, 0.3].into();
        let mut sys = vec![0.0, 0.0, 0.0].into();
        let (stereo, _) = super::interleave_and_mix(&mut mic, &mut sys, 3);
        assert_eq!(stereo, vec![0.1, 0.0, 0.2, 0.0, 0.3, 0.0]);
    }

    #[test]
    fn shutdown_drains_full_queues_before_join_and_preserves_the_tail() {
        let (mic_tx, mic_rx) = crossbeam_channel::bounded(2);
        let (sys_tx, sys_rx) = crossbeam_channel::bounded(2);
        for n in 0..2 {
            mic_tx.send(vec![n as f32]).unwrap();
            sys_tx.send(vec![10.0 + n as f32]).unwrap();
        }
        let mic = std::thread::spawn(move || mic_tx.send(vec![2.0]).unwrap());
        let sys = std::thread::spawn(move || sys_tx.send(vec![12.0]).unwrap());
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mic, sys) = super::drain_capture_readers(&mic_rx, &sys_rx, Some(mic), Some(sys));
            done.send((
                mic.iter().flatten().collect::<Vec<_>>(),
                sys.iter().flatten().collect::<Vec<_>>(),
            ))
            .unwrap();
        });
        let (mic, sys) = result
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("full queues must not deadlock shutdown");
        assert_eq!(mic, vec![0.0, 1.0, 2.0]);
        assert_eq!(sys, vec![10.0, 11.0, 12.0]);
    }

    #[test]
    fn full_track_queues_drop_and_count_loss_instead_of_blocking_readers() {
        let (mic_tx, _mic_rx) = crossbeam_channel::bounded(2);
        let (sys_tx, _sys_rx) = crossbeam_channel::bounded(2);
        for n in 0..2 {
            mic_tx.send(vec![n as f32; 480]).unwrap();
            sys_tx.send(vec![10.0 + n as f32; 480]).unwrap();
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let loss = std::sync::Arc::new(crate::audio::mic_stream::CaptureLoss::default());
        let (done, result) = std::sync::mpsc::channel();
        let mic_stop = stop.clone();
        let mic_loss = loss.clone();
        let sys_stop = stop.clone();
        let sys_loss = loss.clone();
        std::thread::spawn(move || {
            let mic_ok = super::send_track_frames(&mic_tx, vec![2.0; 480], std::slice::from_ref(&mic_stop), &mic_loss);
            let sys_ok = super::send_track_frames(&sys_tx, vec![12.0; 960], std::slice::from_ref(&sys_stop), &sys_loss);
            done.send((mic_ok, sys_ok)).unwrap();
        });
        let (mic_ok, sys_ok) = result
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("full track queues must not block capture readers");
        assert!(mic_ok && sys_ok);
        assert_eq!(loss.input_frames.load(std::sync::atomic::Ordering::Relaxed), 480 + 960);
    }

    #[test]
    fn app_bundle_path_groups_an_app_with_its_helpers() {
        let chrome = PathBuf::from("/Applications/Google Chrome.app");
        assert_eq!(
            app_bundle_path(Path::new(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
            )),
            chrome
        );
        assert_eq!(
            app_bundle_path(Path::new(
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/1/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper"
            )),
            chrome
        );
        assert_eq!(
            app_bundle_path(Path::new("/usr/bin/afplay")),
            PathBuf::from("/usr/bin/afplay")
        );
    }

    #[test]
    fn watchdog_flags_only_new_processes_of_the_meeting_app() {
        let chrome = PathBuf::from("/Applications/Google Chrome.app");
        let tapped: HashSet<u32> = [100].into_iter().collect();
        let current = vec![
            (100, chrome.clone()),                             // already tapped
            (200, chrome.clone()),                             // new Chrome audio -> restart
            (300, PathBuf::from("/Applications/Spotify.app")), // other app -> ignored
        ];
        assert_eq!(untapped_meeting_audio_pids(&tapped, &chrome, &current), vec![200]);
    }

    #[test]
    fn watchdog_is_quiet_when_nothing_new_is_playing() {
        let chrome = PathBuf::from("/Applications/Google Chrome.app");
        let tapped: HashSet<u32> = [100, 200].into_iter().collect();
        let current = vec![(200, chrome.clone())];
        assert!(untapped_meeting_audio_pids(&tapped, &chrome, &current).is_empty());
    }

    #[test]
    fn missing_selected_microphone_is_an_error_not_a_silent_track() {
        use std::sync::{atomic::AtomicBool, Arc};
        let (tx, _rx) = crossbeam_channel::bounded(4);
        let stops = [Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))];
        // start_rig falls back to the default microphone on this error.
        assert!(super::spawn_named_mic_capture(
            "Taurscribe test mic that does not exist",
            tx,
            stops,
            Arc::new(crate::audio::mic_stream::CaptureLoss::default())
        )
        .is_err());
    }

    #[test]
    fn mono_48k_downmixes_and_keeps_the_stream_length() {
        let mut t = super::MonoTrack::new();
        let mono_48k = t.push(&[0.2, 0.4, 0.6, 0.8], 2, 48000.0); // 2 stereo frames, no resampling
        assert_eq!(mono_48k.len(), 2);
        assert!((mono_48k[0] - 0.3).abs() < 1e-5);
        assert!((mono_48k[1] - 0.7).abs() < 1e-5);

        // 44.1 kHz in 512-frame chunks: resampled per chunk this lost 0.28 samples
        // every time (about 2 230 over these 8 000 chunks). One resampler only lags
        // by what is still buffered: less than one 1024-frame block (1 115 samples).
        let mut t = super::MonoTrack::new();
        let chunk = vec![0.5f32; 512];
        let out: usize = (0..8000).map(|_| t.push(&chunk, 1, 44100.0).len()).sum();
        let exact = 8000.0 * 512.0 * 48000.0 / 44100.0;
        assert!(
            out as f64 <= exact + 1.0 && out as f64 >= exact - 1115.0,
            "{out} vs {exact}"
        );

        // A rate change flushes what the old resampler held instead of dropping it.
        let mut t = super::MonoTrack::new();
        assert!(
            t.push(&vec![0.5f32; 700], 1, 44100.0).is_empty(),
            "less than one block is buffered"
        );
        let after_switch = t.push(&vec![0.5f32; 480], 1, 48000.0);
        assert_eq!(
            after_switch.len(),
            762 + 480,
            "700 frames at 44.1 kHz = 762 at 48 kHz, then 480 as-is"
        );
    }

    #[test]
    fn stopping_returns_audio_the_resampler_was_still_holding() {
        let mut t = super::MonoTrack::new();
        assert!(t.push(&vec![0.5f32; 700], 1, 44100.0).is_empty());
        assert_eq!(t.finish().len(), 762);
        assert!(t.finish().is_empty());
    }
}
