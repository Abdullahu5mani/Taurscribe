//! Keeping a call recording only if someone else talked.
//!
//! Joining a Discord voice channel or a Slack huddle turns on your
//! microphone, which is what marks the call, so auto-record starts the moment
//! you join, even alone. When auto-record starts one of these it arms this:
//! the whole call is recorded as usual from the start, while the call's
//! channel is listened to for another voice. If you stop before anyone else
//! spoke, the recording is thrown away.
use crate::app::lock::Recover as _;
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(test)]
const RATE: usize = 48_000;
/// RNNoise frames are 10 ms.
const FRAME: usize = 480;
/// Speech in this many of the last `WINDOW` frames means someone is talking:
/// 0.8 s in 3 s. Discord's join and leave chimes are tones under a second and
/// score low as speech.
const NEEDED: usize = 80;
const WINDOW: usize = 300;

/// Set by auto-record just before it starts a call; taken by that start.
/// Timed so a request whose start never reached `begin` can't arm a later,
/// unrelated recording.
static REQUESTED: Mutex<Option<Instant>> = Mutex::new(None);
/// How long a request waits for its start to reach `begin`.
const REQUEST_TTL: Duration = Duration::from_secs(10);
/// The current recording is waiting (armed and nobody heard yet).
static WAITING: AtomicBool = AtomicBool::new(false);
/// The current recording was armed (so a stop while waiting saves nothing).
static ARMED: AtomicBool = AtomicBool::new(false);
/// The call channel delivered sound and its capture has not failed, so silence
/// from the others means they never talked.
static HEARD_CHANNEL: AtomicBool = AtomicBool::new(false);
static CAPTURE_FAILED: AtomicBool = AtomicBool::new(false);
static ARMED_PLATFORM: Mutex<String> = Mutex::new(String::new());

/// Auto-record asks for the next call recording to wait for others.
#[tauri::command]
pub fn request_meeting_wait_for_others() {
    *REQUESTED.lock_or_recover() = Some(Instant::now());
}

/// A start failed before it could take the request.
pub fn clear_request() {
    REQUESTED.lock_or_recover().take();
}

/// Whether the call being recorded is still waiting for someone else to talk.
#[tauri::command]
pub fn get_meeting_waiting() -> bool {
    WAITING.load(Ordering::Acquire)
}

/// Platforms where joining alone looks like a call.
pub fn waits_for_others(platform: &str) -> bool {
    crate::meetings::meeting_detector::waits_for_others(platform)
}

/// Called when a recording starts: arms waiting if auto-record asked for it
/// and the call is on a platform that needs it. Any start clears the request.
pub fn begin(platform: Option<&str>, is_call: bool) -> bool {
    let requested = REQUESTED
        .lock_or_recover()
        .take()
        .is_some_and(|at| at.elapsed() <= REQUEST_TTL);
    let arm = requested && is_call && platform.is_some_and(waits_for_others);
    ARMED.store(arm, Ordering::Release);
    WAITING.store(arm, Ordering::Release);
    HEARD_CHANNEL.store(false, Ordering::Release);
    CAPTURE_FAILED.store(false, Ordering::Release);
    *ARMED_PLATFORM.lock_or_recover() = if arm {
        platform.unwrap_or_default().to_string()
    } else {
        String::new()
    };
    arm
}

pub fn is_waiting() -> bool {
    WAITING.load(Ordering::Acquire)
}

/// Someone else was heard: the recording is kept from here on.
fn heard() {
    WAITING.store(false, Ordering::Release);
}

/// The call's capture gave up: whether anyone talked can't be known.
pub fn capture_failed() {
    CAPTURE_FAILED.store(true, Ordering::Release);
}

/// At stop: true when this recording waited and nobody else ever talked, so
/// it must not be saved. A call channel that never had a sound, or a capture
/// that failed, is kept. Clears the state for the next recording.
pub fn finish() -> bool {
    let waited = ARMED.swap(false, Ordering::AcqRel) && WAITING.swap(false, Ordering::AcqRel);
    ARMED_PLATFORM.lock_or_recover().clear();
    let channel_worked = HEARD_CHANNEL.load(Ordering::Acquire) && !CAPTURE_FAILED.load(Ordering::Acquire);
    waited && channel_worked
}

/// Notifies the app that waiting changed.
pub fn emit(app: &tauri::AppHandle) {
    use tauri::Emitter as _;
    let _ = app.emit(crate::app::events::MEETING_WAITING, is_waiting());
}

/// The capture's side: listens to the call channel for someone else talking.
pub struct Gate {
    detector: CallerSpeech,
}

impl Gate {
    pub fn new() -> Self {
        Self {
            detector: CallerSpeech::new(),
        }
    }

    /// Takes one [mic, call] interleaved chunk. True (once) when someone else
    /// is heard; from then on the recording is kept.
    pub fn listen(&mut self, interleaved: &[f32]) -> bool {
        let call: Vec<f32> = interleaved.iter().skip(1).step_by(2).copied().collect();
        if crate::audio::audio_dual_channel::has_sound(&call) {
            HEARD_CHANNEL.store(true, Ordering::Release);
        }
        let talking = self.detector.push(&call);
        if talking {
            heard();
        }
        talking
    }
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

/// Streaming speech detector for the call channel (48 kHz mono).
struct CallerSpeech {
    state: Box<DenoiseState<'static>>,
    pending: Vec<f32>,
    recent: VecDeque<bool>,
    speech_in_window: usize,
}

impl CallerSpeech {
    fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            pending: Vec::with_capacity(FRAME),
            recent: VecDeque::with_capacity(WINDOW),
            speech_in_window: 0,
        }
    }

    /// True once enough of the recent audio is speech.
    fn push(&mut self, samples: &[f32]) -> bool {
        let mut output = [0.0f32; FRAME];
        for &s in samples {
            self.pending.push(if s.is_finite() {
                s.clamp(-1.0, 1.0) * 32768.0
            } else {
                0.0
            });
            if self.pending.len() < FRAME {
                continue;
            }
            let mut frame = [0.0f32; FRAME];
            frame.copy_from_slice(&self.pending);
            self.pending.clear();
            let loud = frame.iter().map(|x| x * x).sum::<f32>() / FRAME as f32 > 30.0 * 30.0;
            let speech = loud && self.state.process_frame(&mut output, &frame) >= 0.5;
            self.recent.push_back(speech);
            self.speech_in_window += speech as usize;
            if self.recent.len() > WINDOW && self.recent.pop_front() == Some(true) {
                self.speech_in_window -= 1;
            }
            if self.speech_in_window >= NEEDED {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jfk_48k() -> Vec<f32> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let (pcm, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&path).unwrap();
        crate::audio::audio_preprocess::resample_mono_ratio(&pcm, rate, 48_000).unwrap()
    }

    /// [mic, call] interleaved chunks of 20 ms.
    fn chunks(mic: &[f32], call: &[f32]) -> Vec<Vec<f32>> {
        let n = mic.len().min(call.len()) / 960 * 960;
        (0..n)
            .step_by(960)
            .map(|at| (at..at + 960).flat_map(|i| [mic[i], call[i]]).collect())
            .collect()
    }

    /// The waiting state is process-wide; tests that arm it or hear a caller
    /// take turns, or a caller heard in one would end another's wait.
    static SHARED_STATE: Mutex<()> = Mutex::new(());

    fn tone(seconds: f32, hz: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| 0.3 * (i as f32 * hz * std::f32::consts::TAU / RATE as f32).sin())
            .collect()
    }

    /// The call channel carries something: the join chime.
    fn chime_on_the_call() {
        let chime = tone(0.3, 880.0);
        let mut gate = Gate::new();
        for chunk in chunks(&vec![0.0; chime.len()], &chime) {
            assert!(!gate.listen(&chunk));
        }
    }

    #[test]
    fn a_call_whose_capture_gave_up_is_not_thrown_away() {
        let _turn = SHARED_STATE.lock_or_recover();
        request_meeting_wait_for_others();
        assert!(begin(Some("discord"), true));
        chime_on_the_call();
        capture_failed();
        assert!(!finish());
        // The next call starts clean.
        request_meeting_wait_for_others();
        assert!(begin(Some("discord"), true));
        chime_on_the_call();
        assert!(finish(), "nobody spoke: save nothing");
    }

    #[test]
    fn only_the_platforms_that_need_it_wait_and_only_when_auto_record_asked() {
        let _turn = SHARED_STATE.lock_or_recover();
        assert!(!begin(Some("discord"), true), "not requested");
        request_meeting_wait_for_others();
        assert!(!begin(Some("zoom"), true));
        assert!(!begin(Some("discord"), true), "a start takes the request");
        request_meeting_wait_for_others();
        assert!(!begin(Some("discord"), false), "in person");
        request_meeting_wait_for_others();
        assert!(begin(Some("slack"), true));
        chime_on_the_call();
        assert!(finish());
        request_meeting_wait_for_others();
        assert!(begin(Some("discord"), true));
        assert!(is_waiting());
        chime_on_the_call();
        assert!(finish(), "nobody spoke: save nothing");
        assert!(!finish());
    }

    #[test]
    fn a_call_whose_audio_never_came_through_is_not_thrown_away() {
        let _turn = SHARED_STATE.lock_or_recover();
        request_meeting_wait_for_others();
        assert!(begin(Some("discord"), true));
        let mut gate = Gate::new();
        let speech = jfk_48k();
        // You talk; the call channel delivers only zeros.
        for chunk in chunks(&speech, &vec![0.0; speech.len()]) {
            gate.listen(&chunk);
        }
        assert!(!finish(), "a failed capture was taken for an empty call");
    }

    #[test]
    fn your_own_voice_and_a_chime_dont_count_but_a_caller_does() {
        let _turn = SHARED_STATE.lock_or_recover();
        let mut gate = Gate::new();
        let speech = jfk_48k();
        let quiet = vec![0.0f32; speech.len()];
        // You talking alone in the channel: the call channel is silent.
        assert!(!chunks(&speech, &quiet).iter().any(|c| gate.listen(c)));
        // The join chime on the call channel.
        let chime = [tone(0.3, 880.0), tone(0.3, 660.0)].concat();
        assert!(
            !chunks(&vec![0.0; chime.len()], &chime).iter().any(|c| gate.listen(c)),
            "a chime is not a caller"
        );
        // Someone else talks.
        assert!(
            chunks(&quiet, &speech).iter().any(|c| gate.listen(c)),
            "a caller is heard"
        );
    }

    #[test]
    fn once_someone_else_talks_the_recording_is_kept() {
        let _turn = SHARED_STATE.lock_or_recover();
        request_meeting_wait_for_others();
        assert!(begin(Some("discord"), true));
        assert!(is_waiting() && get_meeting_waiting());
        let mut gate = Gate::new();
        let speech = jfk_48k();
        let heard = chunks(&vec![0.0; speech.len()], &speech).iter().any(|c| gate.listen(c));
        assert!(heard);
        assert!(!is_waiting(), "no longer waiting once a caller is heard");
        assert!(!finish(), "someone talked: the recording is saved");
        // The next recording starts clean: not armed, not waiting.
        assert!(!begin(Some("discord"), true));
        assert!(!is_waiting() && !finish());
    }

    #[test]
    fn a_request_left_by_a_failed_start_does_not_arm_a_later_recording() {
        let _turn = SHARED_STATE.lock_or_recover();
        request_meeting_wait_for_others();
        clear_request();
        assert!(!begin(Some("discord"), true), "the failed start cleared it");
        // A request whose start never reached `begin` expires.
        let stale = Instant::now().checked_sub(REQUEST_TTL + Duration::from_secs(1));
        if let Some(stale) = stale {
            *REQUESTED.lock_or_recover() = Some(stale);
            assert!(!begin(Some("discord"), true), "a stale request is ignored");
            assert!(!is_waiting() && !finish());
        }
        request_meeting_wait_for_others();
        assert!(begin(Some("discord"), true), "a fresh request still arms");
        chime_on_the_call();
        assert!(finish());
    }

    #[test]
    fn hearing_a_caller_takes_most_of_a_second_of_their_speech() {
        // 0.8 s of speech within 3 s: a half-second remark followed by silence
        // isn't enough, but the same caller talking on is.
        let speech = jfk_48k();
        let silent = |n: usize| vec![0.0f32; n];
        let start = RATE;
        let mut brief = speech[start..start + RATE / 2].to_vec();
        brief.extend(silent(3 * RATE));
        let _turn = SHARED_STATE.lock_or_recover();
        let mut gate = Gate::new();
        assert!(!chunks(&silent(brief.len()), &brief).iter().any(|c| gate.listen(c)));
        let longer = &speech[start..start + 4 * RATE];
        let mut gate = Gate::new();
        assert!(chunks(&silent(longer.len()), longer).iter().any(|c| gate.listen(c)));
        // Garbage samples are not speech and don't panic.
        let junk = vec![f32::NAN; 3 * RATE];
        let mut gate = Gate::new();
        assert!(!chunks(&junk, &junk).iter().any(|c| gate.listen(c)));
        let _ = finish();
    }
}
