//! Finds the microphone the user is talking into when the one in use gives
//! nothing: a headset left on the desk, a muted or dead input. The others are
//! opened for a moment, side by side, and the one that hears speech best takes
//! over, with the words it already heard.
use crate::app::lock::Recover as _;
use crate::audio::mic_stream::MicStream;
use crate::audio::mic_transport::{Mic, Transport};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How much of what a microphone hears is kept while listening, in seconds:
/// long enough to hold the words it was recognised by.
const KEEP_SECS: usize = 3;
/// After one microphone hears speech, the others get this long to hear it too:
/// the loudest is the one the user is talking into.
const COMPARE: Duration = Duration::from_millis(250);

/// How sure to be that a microphone hears the user, in 10 ms frames of
/// unbroken speech.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Need {
    /// The microphone in use gives nothing at all: a short word is enough.
    Word = 20,
    /// It gives room noise, so the user may only be thinking, with a
    /// television or somebody else talking nearby.
    Phrase = 45,
}

/// What the microphone in use has given, written by its audio callback.
pub(crate) struct Signal {
    epoch: Instant,
    /// Milliseconds after `epoch` of the last sample above digital silence.
    last_sound: AtomicU64,
    /// How long it has shown a level above the room's noise, in milliseconds.
    showing: AtomicU64,
    /// When this microphone started, in milliseconds after `epoch`.
    started: AtomicU64,
}

impl Default for Signal {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            last_sound: AtomicU64::new(0),
            showing: AtomicU64::new(0),
            started: AtomicU64::new(0),
        }
    }
}

impl Signal {
    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Takes one callback's audio and the level it drew.
    pub(crate) fn observe(&self, mono: &[f32], level: f32, sample_rate: f32) {
        if crate::audio::audio_dual_channel::has_sound(mono) {
            self.last_sound.store(self.now(), Ordering::Relaxed);
        }
        if level > 0.05 {
            let ms = mono.len() as f32 * 1000.0 / sample_rate.max(1.0);
            self.showing.fetch_add(ms.ceil() as u64, Ordering::Relaxed);
        }
    }

    /// Starts over: another microphone took over, or the recording was paused.
    pub(crate) fn restart(&self) {
        let now = self.now();
        self.started.store(now, Ordering::Relaxed);
        self.last_sound.store(now, Ordering::Relaxed);
        self.showing.store(0, Ordering::Relaxed);
    }

    fn snapshot(&self) -> Given {
        let now = self.now();
        let since = |at: &AtomicU64| Duration::from_millis(now.saturating_sub(at.load(Ordering::Relaxed)));
        Given {
            silent: since(&self.last_sound),
            open: since(&self.started),
            showed_input: self.showing.load(Ordering::Relaxed) >= 150,
        }
    }
}

/// A moment's reading of `Signal`.
#[derive(Clone, Copy, Debug)]
struct Given {
    /// How long it has sent nothing but digital silence, or nothing at all.
    silent: Duration,
    /// How long it has been the microphone in use.
    open: Duration,
    /// It has picked up something louder than the room.
    showed_input: bool,
}

/// Decides when the microphone in use needs help.
pub(crate) struct Watch {
    bluetooth: bool,
    dictation: bool,
}

impl Watch {
    pub(crate) fn new(microphone: &str, dictation: bool) -> Self {
        let bluetooth = crate::audio::mic_transport::microphones()
            .iter()
            .any(|mic| mic.name == microphone && mic.transport == Transport::Bluetooth);
        Self { bluetooth, dictation }
    }

    /// What another microphone must hear to take over, or None while the one
    /// in use is fine.
    pub(crate) fn need(&self, signal: &Signal) -> Option<Need> {
        self.judge(signal.snapshot())
    }

    fn judge(&self, given: Given) -> Option<Need> {
        // A working microphone sends its noise floor at once. A Bluetooth one
        // first spends a second or two switching to call mode, and noise
        // removers send pure silence between sentences.
        let patience = match (given.showed_input, self.bluetooth) {
            (true, _) => Duration::from_secs(3),
            (false, true) => Duration::from_millis(2500),
            (false, false) => Duration::from_millis(500),
        };
        if given.silent >= patience {
            return Some(Need::Word);
        }
        // It sends the room's noise but never a voice: maybe the wrong
        // microphone, far away or covered. A meeting may simply be quiet.
        let nobody = self.dictation && !given.showed_input && given.silent < patience;
        (nobody && given.open >= Duration::from_millis(2500)).then_some(Need::Phrase)
    }

    /// Bluetooth microphones are opened only when the one in use is dead and
    /// the others have had their chance.
    pub(crate) fn wants_bluetooth(&self, need: Need, scan_age: Duration) -> bool {
        need == Need::Word && scan_age >= Duration::from_millis(1500)
    }
}

type AudioSink = Box<dyn FnMut(&[f32]) + Send>;

/// Where a microphone's audio goes.
enum Tap {
    /// Kept here, newest `KEEP_SECS`.
    Listening(Vec<f32>),
    /// Straight to the recording it took over.
    Recording(AudioSink),
}

struct Listener {
    name: String,
    stream: MicStream,
    tap: Arc<Mutex<Tap>>,
}

/// A microphone chosen by a scan, still open, holding what it heard.
pub(crate) struct Chosen(Listener);

impl Chosen {
    pub(crate) fn name(&self) -> &str {
        &self.0.name
    }

    /// Sends what was heard to `sink`, then everything it hears from now on,
    /// with nothing lost or repeated in between. Returns its stream.
    pub(crate) fn record_into(self, mut sink: impl FnMut(&[f32]) + Send + 'static) -> MicStream {
        let mut tap = self.0.tap.lock_or_recover();
        if let Tap::Listening(heard) = &*tap {
            sink(heard);
        }
        *tap = Tap::Recording(Box::new(sink));
        drop(tap);
        self.0.stream
    }
}

/// The other microphones, opened and listening.
pub(crate) struct Scan {
    current: String,
    rate: u32,
    listeners: Arc<Mutex<Vec<Listener>>>,
    /// Dropped with the scan: a microphone still opening then closes itself.
    alive: Arc<()>,
    started: Instant,
    bluetooth: bool,
    first_heard: Option<Instant>,
}

impl Scan {
    /// A scan that found nobody by then: the user isn't talking.
    pub(crate) const GIVE_UP: Duration = Duration::from_secs(20);

    /// Opens every microphone worth trying except `current`, without waiting.
    /// What they hear is mono at `rate`.
    pub(crate) fn start(current: &str, rate: u32) -> Self {
        let scan = Self {
            current: current.to_string(),
            rate,
            listeners: Arc::default(),
            alive: Arc::new(()),
            started: Instant::now(),
            bluetooth: false,
            first_heard: None,
        };
        scan.open(|mic| mic.transport != Transport::Bluetooth);
        scan
    }

    /// Adds the Bluetooth microphones, once. Opening one drops its headphones
    /// to call quality, so they are tried only after the others.
    pub(crate) fn add_bluetooth(&mut self) {
        if !std::mem::replace(&mut self.bluetooth, true) {
            self.open(|mic| mic.transport == Transport::Bluetooth);
        }
    }

    pub(crate) fn age(&self) -> Duration {
        self.started.elapsed()
    }

    fn open(&self, wanted: impl Fn(&Mic) -> bool + Send + 'static) {
        let (current, rate) = (self.current.clone(), self.rate);
        let (listeners, alive) = (self.listeners.clone(), Arc::downgrade(&self.alive));
        std::thread::spawn(move || {
            // Listing devices talks to the sound system: never on the caller's thread.
            for mic in others(&current, crate::audio::mic_transport::microphones()) {
                if !wanted(&mic) {
                    continue;
                }
                let (listeners, alive) = (listeners.clone(), alive.clone());
                std::thread::spawn(move || match listen(&mic.name, rate) {
                    Ok(listener) => {
                        let mut listeners = listeners.lock_or_recover();
                        if alive.upgrade().is_some() {
                            listeners.push(listener);
                        }
                    }
                    Err(e) => log::info!("[MIC] '{}' could not be tried: {e}", mic.name),
                });
            }
        });
    }

    /// The microphone the user is talking into, once one clearly hears them.
    pub(crate) fn poll(&mut self, need: Need) -> Option<Chosen> {
        let heard: Vec<Heard> = {
            let listeners = self.listeners.lock_or_recover();
            let audio: Vec<Vec<f32>> = listeners
                .iter()
                .map(|listener| match &*listener.tap.lock_or_recover() {
                    Tap::Listening(heard) => heard.clone(),
                    Tap::Recording(_) => Vec::new(),
                })
                .collect();
            drop(listeners);
            audio.iter().map(|audio| Heard::of(audio, self.rate)).collect()
        };
        let best = loudest(&heard, need)?;
        if self.first_heard.get_or_insert_with(Instant::now).elapsed() < COMPARE {
            return None;
        }
        Some(Chosen(self.listeners.lock_or_recover().swap_remove(best)))
    }
}

/// What one microphone made of the last few seconds.
#[derive(Clone, Copy, Debug, Default)]
struct Heard {
    speech_frames: usize,
    loudness: f32,
}

impl Heard {
    fn of(audio: &[f32], rate: u32) -> Self {
        if !crate::audio::audio_dual_channel::has_sound(audio) {
            return Self::default();
        }
        let speech_frames =
            crate::dictation::dictation_speech::longest_speech(audio, rate, Need::Phrase as usize).unwrap_or(0);
        // The loudest tenth of a second: a mean would favour whichever
        // microphone happened to open last.
        let loudness = audio
            .chunks((rate as usize / 10).max(1))
            .map(|part| (part.iter().map(|s| s * s).sum::<f32>() / part.len() as f32).sqrt())
            .fold(0.0, f32::max);
        Self {
            speech_frames,
            loudness,
        }
    }
}

fn loudest(heard: &[Heard], need: Need) -> Option<usize> {
    heard
        .iter()
        .enumerate()
        .filter(|(_, h)| h.speech_frames >= need as usize)
        .max_by(|(_, a), (_, b)| a.loudness.total_cmp(&b.loudness))
        .map(|(index, _)| index)
}

/// The microphones worth trying in place of `current`. Not the inputs that
/// play back the computer's own sound (BlackHole, a call app's virtual device,
/// Stereo Mix), where a video would pass for the user talking, and not a
/// phone's microphone, which rings the phone to connect.
fn others(current: &str, mics: Vec<Mic>) -> Vec<Mic> {
    mics.into_iter()
        .filter(|mic| mic.name != current && (allowed_in_a_test(&mic.name) || !plays_back(mic)))
        .collect()
}

fn plays_back(mic: &Mic) -> bool {
    const LOOPBACKS: [&str; 12] = [
        "blackhole",
        "loopback",
        "soundflower",
        "stereo mix",
        "what u hear",
        "cable output",
        "voicemeeter",
        "steam streaming",
        "teams audio",
        "zoomaudio",
        "virtual audio",
        "aggregate",
    ];
    let name = mic.name.to_lowercase();
    LOOPBACKS.iter().any(|word| name.contains(word))
        || match mic.transport {
            Transport::Phone => true,
            // A remote desktop or noise remover hands over a real microphone,
            // and says so.
            Transport::Virtual => !name.contains("microphone"),
            _ => false,
        }
}

/// Live tests have only loopback devices to speak through. Debug builds only.
fn allowed_in_a_test(name: &str) -> bool {
    cfg!(debug_assertions) && std::env::var("TAURSCRIBE_TEST_MIC").is_ok_and(|wanted| wanted == name)
}

fn listen(name: &str, rate: u32) -> Result<Listener, String> {
    let tap = Arc::new(Mutex::new(Tap::Listening(Vec::new())));
    let (device_name, sink) = (name.to_string(), tap.clone());
    let stream = MicStream::open(move || {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let device = cpal::default_host()
            .input_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().ok().as_deref() == Some(device_name.as_str()))
            .ok_or("device not found")?;
        let supported = device.default_input_config().map_err(|e| e.to_string())?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let (channels, source_rate) = (config.channels as u32, config.sample_rate.0);
        let mut resampler = crate::audio::audio_dual_channel::MonoTrack::at(rate);
        let stream = crate::audio::mic_stream::build_input_stream_f32(
            &device,
            &config,
            format,
            move |data: &[f32]| {
                let mono = resampler.push(data, channels, source_rate as f64);
                match &mut *sink.lock_or_recover() {
                    Tap::Listening(heard) => {
                        heard.extend(mono);
                        let keep = KEEP_SECS * rate as usize;
                        if heard.len() > keep + rate as usize {
                            heard.drain(..heard.len() - keep);
                        }
                    }
                    Tap::Recording(record) if !mono.is_empty() => record(&mono),
                    Tap::Recording(_) => {}
                }
            },
            |e| log::warn!("[MIC] A microphone being tried stopped: {e}"),
        )
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(stream)
    })?;
    Ok(Listener {
        name: name.to_string(),
        stream,
        tap,
    })
}

/// The last silent microphone and the one that replaced it. The next dictation
/// starts on the one that worked, instead of losing its first words again.
struct Remembered {
    silent: String,
    working: String,
    /// Plugging anything in or out may have fixed it.
    mics: Vec<String>,
    at: Instant,
}
static REMEMBERED: Mutex<Option<Remembered>> = Mutex::new(None);
/// How long before the chosen microphone is tried again.
const REMEMBER_FOR: Duration = Duration::from_secs(10 * 60);

fn names() -> Vec<String> {
    crate::audio::mic_transport::microphones()
        .into_iter()
        .map(|mic| mic.name)
        .collect()
}

pub(crate) fn remember(silent: &str, working: &str) {
    *REMEMBERED.lock_or_recover() = Some(Remembered {
        silent: silent.into(),
        working: working.into(),
        mics: names(),
        at: Instant::now(),
    });
}

/// The microphone to use instead of `name`, if `name` was silent moments ago.
pub(crate) fn instead_of(name: &str) -> Option<String> {
    let mut remembered = REMEMBERED.lock_or_recover();
    let known = remembered.as_ref()?;
    if known.silent != name {
        return None;
    }
    if known.at.elapsed() > REMEMBER_FOR || known.mics != names() {
        *remembered = None;
        return None;
    }
    Some(known.working.clone())
}

/// The user picked a microphone in Settings: use exactly that one again.
pub(crate) fn forget() {
    *REMEMBERED.lock_or_recover() = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(name: &str, transport: Transport) -> Mic {
        Mic {
            name: name.into(),
            transport,
        }
    }

    #[test]
    fn only_microphones_a_person_can_talk_into_are_tried() {
        let mics = vec![
            mic("AirPods Pro", Transport::Bluetooth),
            mic("MacBook Pro Microphone", Transport::BuiltIn),
            mic("Blue Yeti", Transport::Other),
            mic("Jump Desktop Microphone", Transport::Virtual),
            mic("BlackHole 2ch", Transport::Virtual),
            mic("Microsoft Teams Audio", Transport::Virtual),
            mic("Some Mixer", Transport::Virtual),
            mic("iPhone Microphone", Transport::Phone),
            mic("CABLE Output (VB-Audio Virtual Cable)", Transport::Other),
            mic("Stereo Mix (Realtek)", Transport::Other),
        ];
        let tried: Vec<String> = others("AirPods Pro", mics).into_iter().map(|m| m.name).collect();
        assert_eq!(
            tried,
            ["MacBook Pro Microphone", "Blue Yeti", "Jump Desktop Microphone"]
        );
    }

    #[test]
    fn only_a_microphone_that_gives_nothing_is_replaced() {
        let ms = Duration::from_millis;
        let given = |silent, open, showed_input| Given {
            silent: ms(silent),
            open: ms(open),
            showed_input,
        };
        let wired = Watch {
            bluetooth: false,
            dictation: true,
        };
        let headset = Watch {
            bluetooth: true,
            dictation: true,
        };
        let meeting = Watch {
            bluetooth: false,
            dictation: false,
        };
        for (watch, silent, open, showed_input, wanted, why) in [
            (&wired, 300, 300, false, None, "still starting"),
            (&wired, 600, 600, false, Some(Need::Word), "dead"),
            (&headset, 600, 600, false, None, "still connecting"),
            (&headset, 2600, 2600, false, Some(Need::Word), "never connected"),
            (&wired, 0, 9000, true, None, "hears the user"),
            (&wired, 1000, 9000, true, None, "a noise remover's pause"),
            (&wired, 3100, 9000, true, Some(Need::Word), "went dead"),
            (&wired, 0, 2600, false, Some(Need::Phrase), "only room noise"),
            (&meeting, 0, 2600, false, None, "a quiet room is not a fault"),
        ] {
            assert_eq!(watch.judge(given(silent, open, showed_input)), wanted, "{why}");
        }
    }

    #[test]
    fn a_signal_tells_silence_noise_and_a_voice_apart() {
        let signal = Signal::default();
        signal.observe(&[0.0; 480], 0.0, 48_000.0);
        assert_eq!(signal.last_sound.load(Ordering::Relaxed), 0);
        assert!(!signal.snapshot().showed_input);
        for _ in 0..20 {
            signal.observe(&[0.1; 480], 0.5, 48_000.0);
        }
        assert!(signal.snapshot().showed_input);
        signal.restart();
        assert!(!signal.snapshot().showed_input);
    }

    #[test]
    fn the_loudest_microphone_that_hears_speech_wins() {
        let heard = |speech_frames, loudness| Heard {
            speech_frames,
            loudness,
        };
        // A loud fan is not the user, however loud.
        let mics = [heard(5, 0.9), heard(60, 0.05), heard(60, 0.2)];
        assert_eq!(loudest(&mics, Need::Word), Some(2));
        assert_eq!(loudest(&[heard(25, 0.3)], Need::Word), Some(0));
        assert_eq!(loudest(&[heard(25, 0.3)], Need::Phrase), None);
        assert_eq!(loudest(&[], Need::Word), None);
    }

    #[test]
    fn real_speech_is_heard_and_silence_or_noise_is_not() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&path).unwrap();
        let speech = Heard::of(&audio[..rate as usize * 3], rate);
        assert!(speech.speech_frames >= Need::Word as usize, "{speech:?}");
        assert_eq!(Heard::of(&vec![0.0; rate as usize], rate).speech_frames, 0);
        let mut x = 7u32;
        let noise: Vec<f32> = (0..rate * 2)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32 - 0.5) * 0.02
            })
            .collect();
        assert!(Heard::of(&noise, rate).speech_frames < Need::Word as usize);
    }
}
