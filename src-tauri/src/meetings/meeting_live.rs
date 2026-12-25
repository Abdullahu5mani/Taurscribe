//! The live transcript of a meeting while it records.
//!
//! A meeting's live transcriber (dictation/commands/recording.rs) transcribes the call as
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
use crate::app::lock::Recover as _;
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
    /// Paused by the load watcher (meeting_load.rs), not by the user.
    pub auto_paused: bool,
    /// The load watcher's level and why: "normal", "strained" or "paused".
    pub load: crate::meetings::meeting_load::Level,
    pub load_reason: Option<crate::meetings::meeting_load::Reason>,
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
    /// The processing job this recording's transcript will come from.
    job_id: Option<String>,
    /// Live transcripts of stopped meetings still being processed, by job.
    drafts: std::collections::VecDeque<(String, Vec<LivePiece>)>,
}

/// Stopped meetings whose live transcript is kept while they wait or process.
const MAX_DRAFTS: usize = 4;

/// Keeps the stopped recording's lines for its processing job.
fn keep_draft(s: &mut State) {
    let Some(id) = s.job_id.take() else { return };
    s.drafts.retain(|(job, _)| *job != id);
    if s.status.pieces.is_empty() {
        return;
    }
    s.drafts.push_back((id, s.status.pieces.clone()));
    while s.drafts.len() > MAX_DRAFTS {
        s.drafts.pop_front();
    }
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
    let _ = app.emit(crate::app::events::MEETING_LIVE_STATUS, status);
}

pub fn snapshot() -> LiveStatus {
    with(|s| s.status.clone())
}

/// A meeting recording started, writing to `wav`.
pub fn begin(app: &AppHandle, wav: PathBuf) {
    crate::meetings::meeting_load::begin();
    let paused = !LIVE_BY_DEFAULT.load(Ordering::Relaxed);
    with(|s| {
        s.generation += 1;
        s.catching_up = false;
        s.pending.clear();
        s.job_id = None;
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
    crate::meetings::meeting_dictation::cancel_meeting_dictation();
    with(|s| {
        s.generation += 1;
        s.catching_up = false;
        s.pending.clear();
        s.status.active = false;
        s.status.paused = false;
        s.status.catch_up_done_ms = None;
        s.status.catch_up_total_ms = None;
        s.status.auto_paused = false;
        s.skipped_from_ms = None;
        keep_draft(s);
    });
    emit_status(app);
    crate::meetings::meeting_load::end(app);
}

/// The recording that's stopping will be processed as `job_id`; its live
/// transcript stays readable until that finishes (`get_meeting_live_draft`).
pub fn assign_job(job_id: &str) {
    with(|s| {
        if s.status.active {
            s.job_id = Some(job_id.to_owned());
        }
    });
}

/// The job's final transcript is saved; its live draft is no longer needed.
pub fn forget_draft(job_id: &str) {
    with(|s| s.drafts.retain(|(job, _)| job != job_id));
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

/// A transcribed piece; kept in time order. Once the meeting has ended it
/// is dropped, and not sent to the window either.
pub fn add_piece(app: &AppHandle, piece: LivePiece) {
    let added = with(|s| insert_piece(s, &piece, None));
    if added {
        let _ = app.emit(crate::app::events::MEETING_LIVE_PIECE, piece);
    }
}

/// A catch-up's piece belongs to the recording that started the catch-up:
/// if that meeting ended, or the next one began, while it was transcribed,
/// it is dropped instead of landing in the wrong meeting.
fn add_piece_for_generation(app: &AppHandle, generation: u64, piece: LivePiece) {
    let added = with(|s| insert_piece(s, &piece, Some(generation)));
    if added {
        let _ = app.emit(crate::app::events::MEETING_LIVE_PIECE, piece);
    }
}

/// Inserts `piece` in time order while its meeting (`generation`, when given)
/// is the one recording. True when it was added, so it should be sent.
fn insert_piece(s: &mut State, piece: &LivePiece, generation: Option<u64>) -> bool {
    if piece.text.trim().is_empty() || !s.status.active || generation.is_some_and(|g| g != s.generation) {
        return false;
    }
    let at = s.status.pieces.partition_point(|p| p.start_ms <= piece.start_ms);
    s.status.pieces.insert(at, piece.clone());
    true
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
        crate::app::platform_tuning::keep_background_inference_at_speed();
        let state = app.state::<crate::app::state::AudioState>();
        // Keeps the engine loaded while catching up: no unload or model
        // switch takes it away mid-piece.
        let Ok(_model_operation) = state.begin_model_operation() else {
            // A model switch is under way: drop the queue (and the progress);
            // the full transcript after the call covers the gap.
            with(|s| {
                if s.generation == generation {
                    s.pending.clear();
                    next_catch_up(s, generation);
                }
            });
            emit_status(&app);
            return;
        };
        let engine = *state.active_engine.lock_or_recover();
        let gguf = state.gguf_manager(engine);
        // Stopped by this recording ending or pausing, not by the processing
        // job of an earlier meeting (`meeting_job::current_cancel`).
        let live = move || with(|s| s.generation == generation && s.status.active && !s.status.paused);
        let mut transcribe = crate::dictation::commands::recording::capture_plan::live_catch_up_transcriber(
            engine,
            &state.whisper,
            gguf.as_ref(),
            live,
        );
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
                    let start_ms = at + offset as u64 * 1000 / rate as u64;
                    if with(|s| catch_up_should_stop(s, generation, (start_ms, to_ms))) {
                        emit_status(&app);
                        return;
                    }
                    let rest = &audio[offset..];
                    // Cut at a pause like the live transcriber; the span's end closes the last piece.
                    let len = crate::speech::live_chunks::piece_end(rest, rate)
                        .unwrap_or(rest.len())
                        .max(1);
                    let piece = &rest[..len.min(rest.len())];
                    let end_ms = start_ms + piece.len() as u64 * 1000 / rate as u64;
                    match transcribe(piece, rate) {
                        Ok(text) => add_piece_for_generation(
                            &app,
                            generation,
                            LivePiece {
                                start_ms,
                                end_ms,
                                text: text.trim().to_string(),
                                catch_up: true,
                            },
                        ),
                        // Stopped while waiting its turn: the check above keeps this piece.
                        Err(_) if !live() => continue,
                        Err(_) => {}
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

/// Whether the catch-up of `generation` stops before the piece `rest` starts:
/// its recording changed or ended, or the live transcript was paused. A pause
/// keeps `rest` (to the stretch's end) queued first, for the catch-up the
/// next resume starts.
fn catch_up_should_stop(s: &mut State, generation: u64, rest: (u64, u64)) -> bool {
    if s.generation != generation || !s.status.active {
        return true;
    }
    if !s.status.paused {
        return false;
    }
    if rest.1 > rest.0 {
        s.pending.push_front(rest);
    }
    s.catching_up = false;
    s.status.catch_up_done_ms = None;
    s.status.catch_up_total_ms = None;
    true
}

/// Pause or resume the live transcript. Resuming catches up on what was skipped.
pub fn set_paused(app: &AppHandle, paused: bool) -> Result<LiveStatus, String> {
    let mut overrode_watcher = false;
    let start = with(|s| {
        if !s.status.active {
            return Err("No meeting is recording.".to_string());
        }
        let was = s.status.paused;
        // The user's choice from here on, even over an automatic pause.
        overrode_watcher = s.status.auto_paused && !paused;
        s.status.auto_paused = false;
        s.status.paused = paused;
        if paused || !was {
            return Ok(None);
        }
        Ok(skipped_stretch(s))
    })?;
    if let Some((generation, wav)) = start {
        catch_up(app.clone(), generation, wav);
    }
    if overrode_watcher {
        crate::meetings::meeting_load::user_resumed(app);
    }
    emit_status(app);
    Ok(snapshot())
}

/// The load watcher pauses the live transcript. A pause the user already
/// chose stays theirs (and the watcher won't resume it).
pub fn auto_pause(app: &AppHandle) {
    let changed = with(auto_pause_state);
    if changed {
        emit_status(app);
    }
}

/// The load watcher resumes what it paused. The skipped stretch is not caught
/// up: that would load the computer again right away, and the full
/// transcript after the call covers it. The user's "Transcribe now" still can.
pub fn auto_resume(app: &AppHandle) {
    let changed = with(auto_resume_state);
    if changed {
        emit_status(app);
    }
}

fn auto_pause_state(s: &mut State) -> bool {
    if !s.status.active || s.status.paused {
        return false;
    }
    s.status.paused = true;
    s.status.auto_paused = true;
    true
}

fn auto_resume_state(s: &mut State) -> bool {
    if !s.status.active || !s.status.auto_paused {
        return false;
    }
    s.status.paused = false;
    s.status.auto_paused = false;
    s.skipped_from_ms = None;
    true
}

/// The load watcher's level, shown with the live transcript.
pub fn set_load(
    app: &AppHandle,
    level: crate::meetings::meeting_load::Level,
    reason: Option<crate::meetings::meeting_load::Reason>,
) {
    with(|s| {
        s.status.load = level;
        s.status.load_reason = reason;
    });
    emit_status(app);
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

/// What was transcribed live during a stopped meeting that's still being
/// processed: rough, without speakers, but there to read right away.
#[tauri::command]
pub fn get_meeting_live_draft(job_id: String) -> Vec<LivePiece> {
    with(|s| {
        s.drafts
            .iter()
            .find(|(job, _)| *job == job_id)
            .map(|(_, pieces)| pieces.clone())
            .unwrap_or_default()
    })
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
    fn the_load_watcher_pauses_only_what_the_user_left_running() {
        let mut s = State::default();
        s.status.active = true;
        // The user's own pause stays theirs: the watcher neither takes it over nor ends it.
        s.status.paused = true;
        assert!(!auto_pause_state(&mut s));
        assert!(!auto_resume_state(&mut s));
        assert!(s.status.paused && !s.status.auto_paused);
        // Running: the watcher pauses it, and its resume skips the catch-up.
        s.status.paused = false;
        assert!(auto_pause_state(&mut s));
        assert!(s.status.paused && s.status.auto_paused);
        s.skipped_from_ms = Some(12_000);
        assert!(auto_resume_state(&mut s));
        assert!(!s.status.paused && !s.status.auto_paused);
        assert_eq!(
            s.skipped_from_ms, None,
            "the full transcript after the call covers the gap"
        );
        // Nothing to do once the meeting has stopped.
        s.status.active = false;
        assert!(!auto_pause_state(&mut s));
    }

    #[test]
    fn a_stopped_meetings_lines_stay_readable_until_its_job_finishes() {
        let piece = |start_ms, text: &str| LivePiece {
            start_ms,
            end_ms: start_ms + 1000,
            text: text.into(),
            catch_up: false,
        };
        let mut s = State::default();
        s.status.active = true;
        s.status.pieces = vec![piece(0, "hello"), piece(2000, "there")];
        s.job_id = Some("job-1".into());
        keep_draft(&mut s);
        assert_eq!(s.job_id, None);
        assert_eq!(s.drafts.len(), 1);
        assert_eq!(s.drafts[0].0, "job-1");
        assert_eq!(s.drafts[0].1.len(), 2);
        // Without a job (a discarded or dictation recording) nothing is kept.
        keep_draft(&mut s);
        assert_eq!(s.drafts.len(), 1);
        // Only the newest few are kept.
        for n in 2..=6 {
            s.job_id = Some(format!("job-{n}"));
            keep_draft(&mut s);
        }
        assert_eq!(s.drafts.len(), MAX_DRAFTS);
        assert_eq!(s.drafts.front().unwrap().0, "job-3");
        // Nothing said: no empty draft.
        s.status.pieces.clear();
        s.job_id = Some("job-7".into());
        keep_draft(&mut s);
        assert!(s.drafts.iter().all(|(job, _)| job != "job-7"));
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

    /// E-03: a piece from a catch-up of an earlier recording, or one that
    /// finishes after the meeting ended, is neither kept nor sent.
    #[test]
    fn stale_or_late_pieces_are_dropped_not_sent() {
        let piece = |start_ms, text: &str| LivePiece {
            start_ms,
            end_ms: start_ms + 500,
            text: text.into(),
            catch_up: true,
        };
        let mut s = State {
            generation: 7,
            ..Default::default()
        };
        // No meeting recording: nothing is added (so add_piece emits nothing).
        assert!(!insert_piece(&mut s, &piece(0, "early"), None));
        s.status.active = true;
        assert!(insert_piece(&mut s, &piece(2000, "live"), None));
        assert!(insert_piece(&mut s, &piece(1000, "caught up"), Some(7)));
        // Meeting 1 stopped and meeting 2 began mid-transcription.
        assert!(!insert_piece(&mut s, &piece(500, "meeting one"), Some(6)));
        assert!(
            !insert_piece(&mut s, &piece(600, "   "), Some(7)),
            "blank pieces are skipped"
        );
        let texts: Vec<_> = s.status.pieces.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts, ["caught up", "live"]);
        // After end(): even the current generation's late piece is dropped.
        s.status.active = false;
        assert!(!insert_piece(&mut s, &piece(3000, "late"), Some(7)));
        assert!(!insert_piece(&mut s, &piece(3000, "late"), None));
        assert_eq!(s.status.pieces.len(), 2);
    }

    /// E-03: a catch-up stops when the user pauses and keeps the rest queued
    /// for the next resume; it stops for good when its recording changes.
    #[test]
    fn a_pause_stops_the_catch_up_and_keeps_the_rest_for_the_next_resume() {
        let mut s = State {
            generation: 4,
            ..Default::default()
        };
        s.status.active = true;
        assert!(queue_catch_up(&mut s, 0, 60_000));
        assert!(!queue_catch_up(&mut s, 70_000, 80_000));
        assert_eq!(next_catch_up(&mut s, 4), Some((0, 60_000)));
        s.status.catch_up_done_ms = Some(20_000);
        s.status.catch_up_total_ms = Some(60_000);
        assert!(!catch_up_should_stop(&mut s, 4, (20_000, 60_000)), "running: carry on");
        s.status.paused = true;
        assert!(catch_up_should_stop(&mut s, 4, (20_000, 60_000)));
        assert!(!s.catching_up, "the next resume starts a catch-up again");
        assert_eq!((s.status.catch_up_done_ms, s.status.catch_up_total_ms), (None, None));
        assert_eq!(
            s.pending.iter().copied().collect::<Vec<_>>(),
            [(20_000, 60_000), (70_000, 80_000)]
        );
        // The resume queues its own stretch behind what was left.
        s.status.paused = false;
        assert!(queue_catch_up(&mut s, 90_000, 95_000));
        assert_eq!(next_catch_up(&mut s, 4), Some((20_000, 60_000)));
        // A later recording (or the meeting ending) stops it without requeuing.
        s.generation = 5;
        let pending = s.pending.len();
        assert!(catch_up_should_stop(&mut s, 4, (30_000, 60_000)));
        assert_eq!(s.pending.len(), pending);
        s.generation = 4;
        s.status.active = false;
        assert!(catch_up_should_stop(&mut s, 4, (30_000, 60_000)));
        assert_eq!(s.pending.len(), pending);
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
