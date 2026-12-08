//! The live transcript of a meeting while it records.
//!
//! A meeting's live transcriber (commands/recording.rs) transcribes the call as
//! it happens and reports each piece here with where it falls in the
//! recording. The user can pause that to save power (and start meetings paused,
//! Settings › Meetings): while paused the live transcriber skips the audio and
//! notes where it stopped. Resuming catches up: the skipped stretch is read
//! back from the recording file, which is written as it goes, and transcribed
//! piece by piece at background priority (a dictation still goes first) while
//! the live transcriber carries on from now.
//!
//! Pieces carry no speaker: the live audio is your mic and the call mixed.
//! Speakers are worked out when the meeting is processed after it ends.
use crate::lock::Recover as _;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct LivePiece {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    /// Transcribed by catch-up rather than as it was said.
    pub catch_up: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct LiveStatus {
    /// A meeting is recording.
    pub active: bool,
    pub paused: bool,
    /// How far the recording has got.
    pub position_ms: u64,
    /// Catch-up in progress: how much of `catch_up_total_ms` is done.
    pub catch_up_done_ms: Option<u64>,
    pub catch_up_total_ms: Option<u64>,
    pub pieces: Vec<LivePiece>,
}

#[derive(Default)]
struct State {
    status: LiveStatus,
    wav: Option<PathBuf>,
    /// Where the audio the live transcriber skipped while paused begins.
    skipped_from_ms: Option<u64>,
    /// Bumped per recording, so a catch-up from an earlier one stops.
    generation: u64,
    /// A catch-up is running; stretches skipped meanwhile wait in `pending`
    /// for it, so a pause and resume during one never starts a second.
    catching_up: bool,
    pending: std::collections::VecDeque<(u64, u64)>,
}

/// Queues the skipped stretch `[from, to)`. True when no catch-up is running,
/// so the caller starts one.
fn queue_catch_up(s: &mut State, from: u64, to: u64) -> bool {
    s.pending.push_back((from, to));
    !std::mem::replace(&mut s.catching_up, true)
}

/// The next stretch for the catch-up of `generation`, or None when it should
/// stop: nothing left (its progress is cleared), or the recording changed.
fn next_catch_up(s: &mut State, generation: u64) -> Option<(u64, u64)> {
    if s.generation != generation {
        return None;
    }
    let next = s.pending.pop_front();
    if next.is_none() {
        s.catching_up = false;
        s.status.catch_up_done_ms = None;
        s.status.catch_up_total_ms = None;
    }
    next
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Settings › Meetings › "Transcribe calls live while recording".
static LIVE_BY_DEFAULT: AtomicBool = AtomicBool::new(true);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = STATE.lock_or_recover();
    f(guard.get_or_insert_with(State::default))
}

/// State changes go out without the lines (those arrive one by one as
/// `MEETING_LIVE_PIECE`); `get_meeting_live_transcript` has everything.
fn emit_status(app: &AppHandle) {
    let status = LiveStatus {
        pieces: Vec::new(),
        ..snapshot()
    };
    let _ = app.emit(crate::events::MEETING_LIVE_STATUS, status);
}

pub fn snapshot() -> LiveStatus {
    with(|s| s.status.clone())
}

/// A meeting recording started, writing to `wav`.
pub fn begin(app: &AppHandle, wav: PathBuf) {
    let paused = !LIVE_BY_DEFAULT.load(Ordering::Relaxed);
    with(|s| {
        s.generation += 1;
        s.catching_up = false;
        s.pending.clear();
        s.wav = Some(wav);
        s.skipped_from_ms = paused.then_some(0);
        s.status = LiveStatus {
            active: true,
            paused,
            ..Default::default()
        };
    });
    emit_status(app);
}

/// The meeting stopped; its transcript is made from the whole recording now.
pub fn end(app: &AppHandle) {
    // A dictation can't outlive the call it was tapping.
    crate::meeting_dictation::cancel_meeting_dictation();
    with(|s| {
        s.generation += 1;
        s.catching_up = false;
        s.pending.clear();
        s.status.active = false;
        s.status.paused = false;
        s.status.catch_up_done_ms = None;
        s.status.catch_up_total_ms = None;
        s.skipped_from_ms = None;
    });
    emit_status(app);
}

/// Whether the live transcriber should skip audio now.
pub fn is_paused() -> bool {
    with(|s| s.status.active && s.status.paused)
}

/// The live transcriber skipped audio from `ms` on (first call wins).
pub fn note_skipped_from(ms: u64) {
    with(|s| {
        if s.skipped_from_ms.is_none() {
            s.skipped_from_ms = Some(ms);
        }
    });
}

/// How far the recording has got (the live transcriber reports it).
pub fn set_position(ms: u64) {
    with(|s| s.status.position_ms = ms);
}

/// A transcribed piece; kept in time order.
pub fn add_piece(app: &AppHandle, piece: LivePiece) {
    if piece.text.trim().is_empty() {
        return;
    }
    with(|s| {
        if !s.status.active {
            return;
        }
        let at = s.status.pieces.partition_point(|p| p.start_ms <= piece.start_ms);
        s.status.pieces.insert(at, piece.clone());
    });
    let _ = app.emit(crate::events::MEETING_LIVE_PIECE, piece);
}

fn set_progress(app: &AppHandle, generation: u64, done: Option<(u64, u64)>) {
    let changed = with(|s| {
        if s.generation != generation {
            return false;
        }
        s.status.catch_up_done_ms = done.map(|d| d.0);
        s.status.catch_up_total_ms = done.map(|d| d.1);
        true
    });
    if changed {
        emit_status(app);
    }
}

/// Reads `[from_ms, to_ms)` of the recording as mono (mic and call mixed).
fn read_mono(wav: &std::path::Path, from_ms: u64, to_ms: u64) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(wav).map_err(|e| format!("Couldn't read the recording: {e}"))?;
    let spec = reader.spec();
    let rate = spec.sample_rate;
    let channels = spec.channels.max(1) as usize;
    let available = reader.duration() as u64;
    let from = (from_ms * rate as u64 / 1000).min(available);
    let to = (to_ms * rate as u64 / 1000).min(available);
    reader.seek(from as u32).map_err(|e| e.to_string())?;
    let frames = (to - from) as usize;
    let mut mono = Vec::with_capacity(frames);
    let scale = match spec.sample_format {
        hound::SampleFormat::Int => 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32,
        hound::SampleFormat::Float => 1.0,
    };
    let mut frame = Vec::with_capacity(channels);
    let push = |v: f32, frame: &mut Vec<f32>, mono: &mut Vec<f32>| {
        frame.push(v);
        if frame.len() == channels {
            mono.push(frame.iter().sum::<f32>() / channels as f32);
            frame.clear();
        }
    };
    match spec.sample_format {
        hound::SampleFormat::Int => {
            for s in reader.samples::<i32>().take(frames * channels) {
                push(s.map_err(|e| e.to_string())? as f32 * scale, &mut frame, &mut mono);
            }
        }
        hound::SampleFormat::Float => {
            for s in reader.samples::<f32>().take(frames * channels) {
                push(s.map_err(|e| e.to_string())?, &mut frame, &mut mono);
            }
        }
    }
    Ok((mono, rate))
}

/// Transcribes the stretches the live transcriber skipped, in pieces, one
/// after another (see `queue_catch_up`).
fn catch_up(app: AppHandle, generation: u64, wav: PathBuf) {
    std::thread::spawn(move || {
        let state = app.state::<crate::state::AudioState>();
        let engine = *state.active_engine.lock_or_recover();
        let gguf = state.gguf_manager(engine);
        let Some(mut transcribe) =
            crate::commands::recording::meeting_turn_transcriber(engine, &state.whisper, gguf.as_ref())
        else {
            // Nothing can transcribe: drop the queue (and the progress).
            with(|s| {
                if s.generation == generation {
                    s.pending.clear();
                    next_catch_up(s, generation);
                }
            });
            emit_status(&app);
            return;
        };
        while let Some((from_ms, to_ms)) = with(|s| next_catch_up(s, generation)) {
            let total = to_ms.saturating_sub(from_ms);
            set_progress(&app, generation, Some((0, total)));
            // A few minutes at a time, so a long stretch never sits in memory whole.
            const SPAN_MS: u64 = 120_000;
            let mut at = from_ms;
            while at < to_ms {
                let span_end = (at + SPAN_MS).min(to_ms);
                let Ok((audio, rate)) = read_mono(&wav, at, span_end) else {
                    break;
                };
                if audio.is_empty() {
                    break;
                }
                let mut offset = 0usize;
                while offset < audio.len() {
                    if with(|s| s.generation != generation || !s.status.active) {
                        return;
                    }
                    let rest = &audio[offset..];
                    // Cut at a pause like the live transcriber; the span's end closes the last piece.
                    let len = crate::live_chunks::piece_end(rest, rate).unwrap_or(rest.len()).max(1);
                    let piece = &rest[..len.min(rest.len())];
                    let start_ms = at + offset as u64 * 1000 / rate as u64;
                    let end_ms = start_ms + piece.len() as u64 * 1000 / rate as u64;
                    if let Ok(text) = transcribe(piece, rate) {
                        add_piece(
                            &app,
                            LivePiece {
                                start_ms,
                                end_ms,
                                text: text.trim().to_string(),
                                catch_up: true,
                            },
                        );
                    }
                    offset += piece.len();
                    set_progress(&app, generation, Some((end_ms - from_ms, total)));
                }
                at = span_end;
            }
        }
        emit_status(&app);
    });
}

/// Pause or resume the live transcript. Resuming catches up on what was skipped.
pub fn set_paused(app: &AppHandle, paused: bool) -> Result<LiveStatus, String> {
    let start = with(|s| {
        if !s.status.active {
            return Err("No meeting is recording.".to_string());
        }
        let was = s.status.paused;
        s.status.paused = paused;
        if paused || !was {
            return Ok(None);
        }
        Ok(skipped_stretch(s))
    })?;
    if let Some((generation, wav)) = start {
        catch_up(app.clone(), generation, wav);
    }
    emit_status(app);
    Ok(snapshot())
}

/// Transcribes the stretch the live preview skipped while another
/// recording's final pass had the engine, as a resume does.
pub fn catch_up_skipped(app: &AppHandle) {
    let start = with(|s| {
        if !s.status.active || s.status.paused {
            return None;
        }
        skipped_stretch(s)
    });
    if let Some((generation, wav)) = start {
        catch_up(app.clone(), generation, wav);
        emit_status(app);
    }
}

/// Queues a catch-up from the noted skip to now; Some when one must start.
fn skipped_stretch(s: &mut State) -> Option<(u64, PathBuf)> {
    let from = s.skipped_from_ms.take().unwrap_or(s.status.position_ms);
    // The file is written about every two seconds; the live transcriber
    // picks up from now, so catch-up stops where the file is.
    let to = s.status.position_ms;
    let wav = s.wav.clone().filter(|_| to > from)?;
    queue_catch_up(s, from, to).then_some((s.generation, wav))
}

#[tauri::command]
pub fn get_meeting_live_transcript() -> LiveStatus {
    snapshot()
}

#[tauri::command]
pub fn set_meeting_live_paused(app: AppHandle, paused: bool) -> Result<LiveStatus, String> {
    set_paused(&app, paused)
}

/// Settings › Meetings: whether a new meeting transcribes live from the start.
#[tauri::command]
pub fn set_meeting_live_default(on: bool) {
    LIVE_BY_DEFAULT.store(on, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skipped_stretch_reads_back_as_mono_in_time() {
        let dir = std::env::temp_dir().join(format!("taurscribe-live-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("meeting.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 1000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..3000i32 {
            // Mic on the left, call on the right.
            w.write_sample((i * 10) as i16).unwrap();
            w.write_sample(1000i16).unwrap();
        }
        w.finalize().unwrap();
        let (mono, rate) = read_mono(&path, 1000, 1500).unwrap();
        assert_eq!(rate, 1000);
        assert_eq!(mono.len(), 500);
        let expect = (1000.0 * 10.0 + 1000.0) / 2.0 / 32768.0;
        assert!((mono[0] - expect).abs() < 1e-4, "{}", mono[0]);
        // Past the end of what's written: only what's there.
        assert_eq!(read_mono(&path, 2800, 9000).unwrap().0.len(), 200);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_resume_during_a_catch_up_queues_behind_it() {
        let mut s = State {
            generation: 3,
            ..Default::default()
        };
        assert!(queue_catch_up(&mut s, 0, 5000), "the first resume starts a catch-up");
        assert!(!queue_catch_up(&mut s, 8000, 9000), "a second resume waits for it");
        assert_eq!(next_catch_up(&mut s, 3), Some((0, 5000)));
        assert_eq!(next_catch_up(&mut s, 3), Some((8000, 9000)));
        s.status.catch_up_done_ms = Some(1000);
        s.status.catch_up_total_ms = Some(1000);
        assert_eq!(next_catch_up(&mut s, 3), None);
        assert!(!s.catching_up);
        assert_eq!((s.status.catch_up_done_ms, s.status.catch_up_total_ms), (None, None));
        // Done: the next resume starts one again.
        assert!(queue_catch_up(&mut s, 9000, 9500));
        // A catch-up from an earlier recording stops and leaves this one's queue.
        assert_eq!(next_catch_up(&mut s, 2), None);
        assert!(s.catching_up);
        assert_eq!(s.pending.len(), 1);
    }

    #[test]
    fn pieces_stay_in_time_order_and_pausing_needs_a_recording() {
        // Uses the shared state; one test owns it.
        *STATE.lock_or_recover() = None;
        assert!(!is_paused());
        with(|s| {
            s.status.active = true;
            s.status.paused = true;
        });
        assert!(is_paused());
        note_skipped_from(4000);
        note_skipped_from(9000);
        assert_eq!(with(|s| s.skipped_from_ms), Some(4000));
        with(|s| {
            for (start, text) in [(5000, "b"), (1000, "a"), (9000, "c")] {
                let piece = LivePiece {
                    start_ms: start,
                    end_ms: start + 500,
                    text: text.into(),
                    catch_up: false,
                };
                let at = s.status.pieces.partition_point(|p| p.start_ms <= piece.start_ms);
                s.status.pieces.insert(at, piece);
            }
        });
        let order: Vec<_> = snapshot().pieces.into_iter().map(|p| p.text).collect();
        assert_eq!(order, ["a", "b", "c"]);
        *STATE.lock_or_recover() = None;
    }
}
