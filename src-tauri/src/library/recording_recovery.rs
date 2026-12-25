//! Keeps a meeting recording readable if the app quits while it is still capturing.
//!
//! The WAV header stores the audio length, and that length is only filled in when
//! the writer finishes or checkpoints. A force-quit used to leave hours of audio
//! on disk with a header that said the file was empty. Capture now checkpoints
//! while recording, and startup imports any meeting file that was still open.

use crate::meetings::diarization::DiarizedTurn;
use rusqlite::OptionalExtension as _;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MIN_RECOVERED_MS: u64 = 1_000;
const RECOVERED_NOTE: &str = "Taurscribe quit while this meeting was still recording. The audio was saved. Choose Re-transcribe to add a transcript.";

/// The same for a recording whose processing was stopped or failed.
const UNPROCESSED_NOTE: &str = "This meeting's processing didn't finish, so it has no transcript yet. The audio was saved. Choose Re-transcribe to add one.";

/// What a recording without a transcript is saved with.
struct Unfinished<'a> {
    note: &'a str,
    /// Its own title, when the app still knows it.
    title: Option<&'a str>,
}

/// Sibling of `meeting_….wav` that exists only while that recording is open.
pub fn open_marker(wav: &Path) -> PathBuf {
    let mut name = wav.file_name().unwrap_or_default().to_os_string();
    name.push(".open");
    wav.with_file_name(name)
}

pub fn mark_recording_open(wav: &Path) -> Result<(), String> {
    mark_recording_kind(wav, "open")
}

/// Recordings this process is still capturing. Startup recovery runs on a
/// background thread, and a meeting that starts meanwhile looks exactly like
/// one interrupted by a quit (an open marker, a header behind its audio, or
/// nothing on disk yet behind the write buffer): recovery must leave it alone.
static LIVE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
    std::sync::LazyLock::new(Default::default);

fn live() -> std::sync::MutexGuard<'static, std::collections::HashSet<PathBuf>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn is_live(wav: &Path) -> bool {
    live().contains(wav)
}

/// Whether `wav` is still capturing, and whether it has an open marker, read
/// together under `LIVE`. `clear_recording_open` changes both under the same
/// lock, so a recording that finishes meanwhile is never seen as unregistered
/// but still marked.
fn live_and_marked(wav: &Path) -> (bool, bool) {
    let live = live();
    (live.contains(wav), open_marker(wav).exists())
}

/// The call a recording is of, kept beside it so that a meeting recovered
/// after a quit still has its app and title.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecordedCall {
    pub platform: String,
    pub app_name: String,
    pub title: String,
}

/// What an open marker says: the recording's kind and, on the next line, its call.
fn read_marker(wav: &Path) -> (String, Option<RecordedCall>) {
    let marker = std::fs::read_to_string(open_marker(wav)).unwrap_or_default();
    let (kind, call) = marker.split_once('\n').unwrap_or((&marker, ""));
    (kind.trim().to_string(), serde_json::from_str(call).ok())
}

/// Adds the call to a recording's marker. Best effort: without it a recovered
/// meeting only has a plainer name.
pub fn note_recorded_call(wav: &Path, call: &RecordedCall) {
    let marker = open_marker(wav);
    let (kind, _) = read_marker(wav);
    if kind.is_empty() {
        return;
    }
    let Ok(call) = serde_json::to_string(call) else { return };
    // Replaced in one step: a half-written marker would lose the kind too.
    let draft = marker.with_extension("open-draft");
    let written = std::fs::write(&draft, format!("{kind}\n{call}")).and_then(|()| std::fs::rename(&draft, &marker));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&draft);
        log::warn!("[WARN] Could not note the call of {}: {e}", wav.display());
    }
}

/// `kind` is `call`, `in_person`, or the older `open` marker that does not say which.
pub fn mark_recording_kind(wav: &Path, kind: &str) -> Result<(), String> {
    let body = match kind {
        "open" | "call" | "in_person" => kind,
        other => return Err(format!("Unknown recording kind {other}")),
    };
    // Registered before the marker exists, so a marker recovery can see always
    // belongs to a registered recording while this process captures it.
    live().insert(wav.to_path_buf());
    std::fs::write(open_marker(wav), body).map_err(|e| {
        live().remove(wav);
        format!("Could not mark {} for recovery: {e}", wav.display())
    })
}

pub fn clear_recording_open(wav: &Path) {
    let mut live = live();
    let _ = std::fs::remove_file(open_marker(wav));
    live.remove(wav);
}

pub fn discard_recording_files(wav: &Path) {
    let _ = std::fs::remove_file(wav);
    clear_recording_open(wav);
}

/// Two seconds of audio, in samples (every channel counts).
pub fn should_checkpoint(channels: u16, sample_rate: u32, samples_since: u64) -> bool {
    let per_two_seconds = u64::from(sample_rate.max(1)) * u64::from(channels.max(1)) * 2;
    samples_since >= per_two_seconds
}

/// Makes `path` readable when its header length does not match the bytes on disk.
/// Returns whether the header was rewritten.
pub fn repair_wav_header(path: &Path) -> Result<bool, String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    if len < 12 {
        return Err(format!("{} is too small to be a recording", path.display()));
    }
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff).map_err(|e| e.to_string())?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(format!("{} is not a WAV recording", path.display()));
    }

    let mut pos = 12u64;
    let mut block_align = 1u64;
    loop {
        if pos + 8 > len {
            return Err(format!("{} has no audio data chunk", path.display()));
        }
        file.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
        let mut id = [0u8; 4];
        let mut size_buf = [0u8; 4];
        file.read_exact(&mut id).map_err(|e| e.to_string())?;
        file.read_exact(&mut size_buf).map_err(|e| e.to_string())?;
        let size = u32::from_le_bytes(size_buf) as u64;
        if &id == b"fmt " {
            let mut fmt = vec![0u8; size.min(32) as usize];
            file.read_exact(&mut fmt).map_err(|e| e.to_string())?;
            if fmt.len() >= 14 {
                block_align = u16::from_le_bytes([fmt[12], fmt[13]]) as u64;
            }
        }
        if &id == b"data" {
            let align = block_align.max(1);
            let available = len.saturating_sub(pos + 8);
            let mut aligned = available - (available % align);
            // The RIFF size (pos + aligned) must fit in a u32 too.
            aligned = aligned.min((u32::MAX as u64).saturating_sub(pos));
            aligned -= aligned % align;
            // A finished file's declared length matches the bytes on disk
            // (apart from a single padding byte). A quit leaves 0, or the
            // length from the last checkpoint, while later audio is already there.
            let consistent = size <= available && available - size < align;
            if consistent {
                return Ok(false);
            }
            let riff_size = pos + 8 + aligned - 8;
            if riff_size > u32::MAX as u64 {
                return Err(format!("{} is larger than a WAV header can describe", path.display()));
            }
            file.seek(SeekFrom::Start(4)).map_err(|e| e.to_string())?;
            file.write_all(&(riff_size as u32).to_le_bytes())
                .map_err(|e| e.to_string())?;
            file.seek(SeekFrom::Start(pos + 4)).map_err(|e| e.to_string())?;
            file.write_all(&(aligned as u32).to_le_bytes())
                .map_err(|e| e.to_string())?;
            file.set_len(pos + 8 + aligned).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            return Ok(true);
        }
        if size == 0 {
            return Err(format!("{} has a truncated WAV header", path.display()));
        }
        pos += 8 + size + (size % 2);
    }
}

/// Imports meeting captures left open by a quit. A recording that was saved or
/// discarded has no open marker and a header that matches its audio, so it is
/// left alone. Returns how many meetings were created.
pub fn recover_interrupted_meetings(
    temp_dir: &Path,
    meetings_dir: &Path,
    conn: &rusqlite::Connection,
) -> Result<usize, String> {
    let entries =
        std::fs::read_dir(temp_dir).map_err(|e| format!("Could not read recordings in {}: {e}", temp_dir.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        paths.push(entry.map_err(|e| e.to_string())?.path());
    }
    let mut recovered = 0;
    for path in paths {
        let quit = Unfinished {
            note: RECOVERED_NOTE,
            title: None,
        };
        match recover_one(&path, meetings_dir, conn, &quit) {
            Ok(Some(_)) => recovered += 1,
            Ok(None) => {}
            Err(e) => log::warn!("Left interrupted recording {} in place: {e}", path.display()),
        }
    }
    Ok(recovered)
}

/// Saves a finished recording whose processing was stopped or failed as a
/// meeting without a transcript; returns its id. On failure the recording stays
/// where it is and the next start tries again.
pub(crate) fn keep_unprocessed(wav: &Path, title: Option<&str>) -> Option<i64> {
    let meetings = crate::meetings::commands::meetings::get_meetings_dir().ok()?;
    let conn = crate::meetings::commands::meetings::open_connection().ok()?;
    keep_unprocessed_in(wav, title, &meetings, &conn)
}

fn keep_unprocessed_in(
    wav: &Path,
    title: Option<&str>,
    meetings_dir: &Path,
    conn: &rusqlite::Connection,
) -> Option<i64> {
    // Its capture has ended; only being registered as live kept recovery off it.
    live().remove(wav);
    let why = Unfinished {
        note: UNPROCESSED_NOTE,
        title: title.map(str::trim).filter(|t| !t.is_empty()),
    };
    match recover_one(wav, meetings_dir, conn, &why) {
        Ok(id) => id,
        Err(e) => {
            log::warn!("Left unprocessed recording {} in place: {e}", wav.display());
            None
        }
    }
}

pub fn recover_from_app_dirs() -> Result<usize, String> {
    let temp = crate::app::utils::get_recordings_dir()?;
    let meetings = crate::meetings::commands::meetings::get_meetings_dir()?;
    let conn = crate::meetings::commands::meetings::open_connection()?;
    recover_interrupted_meetings(&temp, &meetings, &conn)
}

/// Returns the id of the meeting made from it, if one was.
fn recover_one(
    path: &Path,
    meetings_dir: &Path,
    conn: &rusqlite::Connection,
    why: &Unfinished,
) -> Result<Option<i64>, String> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
        return Ok(None);
    };
    if let Some(wav_name) = name.strip_suffix(".open") {
        if name.ends_with(".wav.open")
            && !path.with_file_name(wav_name).exists()
            && !is_live(&path.with_file_name(wav_name))
        {
            let _ = std::fs::remove_file(path);
        }
        return Ok(None);
    }
    if !name.starts_with("meeting_") || !name.ends_with(".wav") {
        return Ok(None);
    }

    let (live, marked) = live_and_marked(path);
    if live {
        return Ok(None);
    }
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let repaired = match repair_wav_header(path) {
        Ok(repaired) => repaired,
        Err(_) if marked && len < 44 => {
            discard_recording_files(path);
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if !marked && !repaired {
        return Ok(None);
    }

    let duration_ms = match wav_duration_ms(path) {
        Ok(ms) => ms,
        Err(error) => return Err(format!("Could not time {}: {error}", path.display())),
    };
    if duration_ms < MIN_RECOVERED_MS {
        discard_recording_files(path);
        log::info!(
            "Discarded a {duration_ms} ms interrupted meeting recording {}",
            path.display()
        );
        return Ok(None);
    }

    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name.as_str());
    let session_id = format!("recovered_{stem}");
    let audio_dir = meetings_dir.join("audio");
    let dest = audio_dir.join(format!("recovered_{name}"));
    let already_saved = conn
        .query_row::<i64, _, _>(
            "SELECT id FROM meetings WHERE session_id=?1 OR audio_path=?2 LIMIT 1",
            rusqlite::params![session_id, dest.to_string_lossy()],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Could not check whether {} was already recovered: {e}", path.display()))?;
    if let Some(id) = already_saved {
        crate::library::commands::library::attach_recording_bookmarks(
            conn,
            &path.to_string_lossy(),
            id,
            duration_ms as i64,
        )?;
        discard_recording_files(path);
        return Ok(None);
    }

    let channels = hound::WavReader::open(path).map(|r| r.spec().channels).unwrap_or(1);
    let (kind, call) = read_marker(path);
    let call = call.filter(|call| !call.platform.is_empty());
    let platform = match &call {
        Some(call) => call.platform.as_str(),
        None => recovered_platform(&kind, channels),
    };
    // Filed under when the recording began, not when it was recovered.
    let started_at = crate::meetings::commands::meetings::recording_started(path, duration_ms as i64);
    let local: chrono::DateTime<chrono::Local> = started_at.into();
    let title = why.title.map_or_else(
        || match call.as_ref().map(|call| call.title.trim()) {
            Some(title) if !title.is_empty() => format!("{title} (recovered)"),
            _ => format!("Recovered meeting on {}", local.format("%b %-d, %Y")),
        },
        str::to_string,
    );
    let app_name = match &call {
        Some(call) if !call.app_name.is_empty() => call.app_name.as_str(),
        _ => "Taurscribe",
    };
    std::fs::create_dir_all(&audio_dir).map_err(|e| e.to_string())?;
    std::fs::copy(path, &dest).map_err(|e| format!("Could not keep recovered audio: {e}"))?;
    let turns = vec![DiarizedTurn {
        speaker_id: "recovered".into(),
        speaker_name: "Recording".into(),
        start_ms: 0,
        end_ms: duration_ms,
        channel: 0,
        text: why.note.into(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }];
    let saved = crate::meetings::commands::meetings::insert_meeting(
        conn,
        &crate::meetings::commands::meetings::NewMeeting {
            title: &title,
            platform,
            app_name,
            duration_ms: duration_ms as i64,
            audio_path: Some(&dest.to_string_lossy()),
            transcript_raw: why.note,
            turns: &turns,
            started_at: Some(started_at),
            session_id: Some(&session_id),
            ..Default::default()
        },
    );
    let id = match saved {
        Ok(id) => id,
        Err(e) => {
            let _ = std::fs::remove_file(&dest);
            return Err(e.into());
        }
    };
    crate::library::commands::library::attach_recording_bookmarks(
        conn,
        &path.to_string_lossy(),
        id,
        duration_ms as i64,
    )?;
    discard_recording_files(path);
    log::info!("Recovered interrupted meeting recording {name} as meeting #{id}");
    Ok(Some(id))
}

fn wav_duration_ms(path: &Path) -> Result<u64, String> {
    let reader = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let rate = reader.spec().sample_rate.max(1) as u64;
    Ok(reader.duration() as u64 * 1000 / rate)
}

fn recovered_platform(kind: &str, channels: u16) -> &'static str {
    crate::dictation::commands::recording::capture_plan::recovered_platform(kind, channels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> hound::WavSpec {
        hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        }
    }

    fn write_meeting(path: &Path, frames: usize) {
        let mut writer = hound::WavWriter::create(path, spec()).unwrap();
        for _ in 0..frames * 2 {
            writer.write_sample(0.05).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn zero_data_length(path: &Path) {
        let bytes = std::fs::read(path).unwrap();
        let mut pos = 12usize;
        let mut patched = bytes.clone();
        while pos + 8 <= patched.len() {
            let size = u32::from_le_bytes(patched[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if &patched[pos..pos + 4] == b"data" {
                patched[4..8].copy_from_slice(&0u32.to_le_bytes());
                patched[pos + 4..pos + 8].copy_from_slice(&0u32.to_le_bytes());
                std::fs::write(path, patched).unwrap();
                return;
            }
            if size == 0 {
                break;
            }
            pos += 8 + size + (size % 2);
        }
        panic!("recording has no data chunk");
    }

    #[test]
    fn checkpoint_threshold_is_two_seconds_and_a_flush_is_readable_before_finish() {
        assert!(!should_checkpoint(2, 48_000, 192_000 - 1));
        assert!(should_checkpoint(2, 48_000, 192_000));
        let path = std::env::temp_dir().join(format!("taurscribe-checkpoint-{}.wav", std::process::id()));
        let mut writer = hound::WavWriter::create(&path, spec()).unwrap();
        for _ in 0..960 {
            writer.write_sample(0.2).unwrap();
        }
        writer.flush().unwrap();
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 480);
        for _ in 0..960 {
            writer.write_sample(0.3).unwrap();
        }
        assert_eq!(
            hound::WavReader::open(&path).unwrap().duration(),
            480,
            "audio past the last checkpoint stays invisible"
        );
        writer.flush().unwrap();
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 960);
        writer.finalize().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_quit_leaves_audio_bytes_with_a_zero_length_header_and_repair_restores_them() {
        let path = std::env::temp_dir().join(format!("taurscribe-repair-{}.wav", std::process::id()));
        write_meeting(&path, 2_400);
        let duration = hound::WavReader::open(&path).unwrap().duration();
        zero_data_length(&path);
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 0);
        assert!(repair_wav_header(&path).unwrap());
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), duration);
        assert!(!repair_wav_header(&path).unwrap());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_open_meeting_is_imported_once_and_a_finished_file_is_not() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(meetings.join("audio")).unwrap();
        let conn = crate::app::test_support::meetings_db();

        let finished = temp.join("meeting_finished.wav");
        write_meeting(&finished, 48_000);
        let open = temp.join("meeting_open.wav");
        write_meeting(&open, 48_000);
        std::fs::write(open_marker(&open), b"open").unwrap(); // left by an earlier run
        let short = temp.join("meeting_short.wav");
        write_meeting(&short, 480);
        std::fs::write(open_marker(&short), b"open").unwrap();

        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 1);
        assert!(
            finished.exists(),
            "a finished recording without an open marker stays where it is"
        );
        assert!(!open.exists());
        assert!(!open_marker(&open).exists());
        assert!(!short.exists());
        let (count, text, audio): (i64, String, String) = conn
            .query_row("SELECT COUNT(*), transcript_raw, audio_path FROM meetings", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!(count, 1);
        assert!(text.contains("quit while this meeting"));
        assert!(Path::new(&audio).exists());

        std::fs::copy(&audio, &open).unwrap();
        std::fs::write(open_marker(&open), b"open").unwrap(); // left by an earlier run
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 0);
        assert_eq!(
            conn.query_row::<i64, _, _>("SELECT COUNT(*) FROM meetings", [], |row| row.get(0))
                .unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn audio_past_a_zero_header_is_recovered_even_without_the_open_marker() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-header-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_crashed.wav");
        write_meeting(&path, 48_000);
        zero_data_length(&path);
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 1);
        assert!(!path.exists());
        let duration: i64 = conn
            .query_row("SELECT duration_ms FROM meetings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(duration, 1_000);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_recovered_call_keeps_its_app_and_title() {
        let root = std::env::temp_dir().join(format!("taurscribe-recover-call-{:x}", rand::random::<u64>()));
        let (temp, meetings) = (root.join("temp"), root.join("meetings"));
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_named.wav");
        write_meeting(&path, 48_000);
        std::fs::write(open_marker(&path), b"call").unwrap(); // left by an earlier run
        note_recorded_call(
            &path,
            &RecordedCall {
                platform: "meet".into(),
                app_name: "Google Chrome".into(),
                title: "Weekly sync".into(),
            },
        );
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 1);
        let saved: (String, String, String) = conn
            .query_row("SELECT title, platform, app_name FROM meetings", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!(
            saved,
            ("Weekly sync (recovered)".into(), "meet".into(), "Google Chrome".into())
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stereo_room_recording_is_not_recovered_as_a_call() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-room-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_room.wav");
        write_meeting(&path, 48_000);
        std::fs::write(open_marker(&path), b"in_person").unwrap();
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 1);
        let platform: String = conn
            .query_row("SELECT platform FROM meetings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(platform, "In person");
        let call = temp.join("meeting_call.wav");
        write_meeting(&call, 48_000);
        std::fs::write(open_marker(&call), b"call").unwrap();
        let room_mono = temp.join("meeting_room_mono.wav");
        let mut mono = hound::WavWriter::create(&room_mono, hound::WavSpec { channels: 1, ..spec() }).unwrap();
        for _ in 0..48_000 {
            mono.write_sample(0.05).unwrap();
        }
        mono.finalize().unwrap();
        std::fs::write(open_marker(&room_mono), b"open").unwrap();
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 2);
        let mut platforms: Vec<String> = conn
            .prepare("SELECT platform FROM meetings ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        platforms.sort();
        assert_eq!(
            platforms,
            vec![
                "Direct Audio".to_string(),
                "In person".to_string(),
                "In person".to_string()
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Helper: `recovered_platform`. A quit still files an in-person recording
    /// as "In person" and a call as "Direct Audio". An older marker that does
    /// not say which uses the channel count.
    #[test]
    fn recovered_platform_labels_in_person_versus_direct_audio() {
        let in_person = crate::dictation::commands::recording::IN_PERSON_PLATFORM;
        assert_eq!(recovered_platform("in_person", 1), in_person);
        assert_eq!(recovered_platform("in_person", 2), in_person);
        assert_eq!(recovered_platform("call", 1), "Direct Audio");
        assert_eq!(recovered_platform("call", 2), "Direct Audio");
        assert_eq!(recovered_platform("open", 1), in_person);
        assert_eq!(recovered_platform("open", 2), "Direct Audio");
        assert_eq!(recovered_platform("", 1), in_person);
        assert_eq!(recovered_platform("", 2), "Direct Audio");
    }

    #[test]
    fn an_open_recording_that_cannot_be_read_is_kept() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-unreadable-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_torn.wav");
        // A long WAV whose channel count is zero. The header length matches the
        // bytes, so repair leaves it alone, and a reader cannot time it.
        let payload = vec![0u8; 48_000 * 4];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36u32 + payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&payload);
        std::fs::write(&path, bytes).unwrap();
        std::fs::write(open_marker(&path), b"open").unwrap();
        let _ = recover_interrupted_meetings(&temp, &meetings, &conn);
        assert!(path.exists(), "an unreadable interrupted recording must stay on disk");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_damaged_recording_with_audio_behind_it_is_kept() {
        let root = std::env::temp_dir().join(format!("taurscribe-recover-damaged-{:016x}", rand::random::<u64>()));
        let (temp, meetings) = (root.join("temp"), root.join("meetings"));
        std::fs::create_dir_all(&temp).unwrap();
        // A power cut can leave the header unwritten with the audio there.
        let path = temp.join("meeting_blank.wav");
        std::fs::write(&path, vec![0u8; 48_000]).unwrap();
        std::fs::write(open_marker(&path), b"open").unwrap();
        // A marked file too short to hold any audio is the one that goes.
        let stub = temp.join("meeting_stub.wav");
        std::fs::write(&stub, b"RIFF").unwrap();
        std::fs::write(open_marker(&stub), b"open").unwrap();
        let _ = recover_interrupted_meetings(&temp, &meetings, &crate::app::test_support::meetings_db());
        assert!(path.exists(), "a file with audio in it must stay on disk");
        assert!(!stub.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_recording_that_is_still_capturing_is_never_recovered() {
        // Startup recovery runs on a background thread. A meeting recording that
        // starts meanwhile (auto-record, the CLI) must not be imported or deleted.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-live-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        // Created like recording.rs does: buffered, so nothing is on disk yet.
        let just_started = temp.join("meeting_just_started.wav");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&just_started)
            .unwrap();
        let mut fresh = hound::WavWriter::new(std::io::BufWriter::new(file), spec()).unwrap();
        mark_recording_kind(&just_started, "call").unwrap();
        // One that has been capturing for a while: its header lags the audio.
        let capturing = temp.join("meeting_capturing.wav");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&capturing)
            .unwrap();
        let mut writer = hound::WavWriter::new(std::io::BufWriter::new(file), spec()).unwrap();
        mark_recording_kind(&capturing, "call").unwrap();
        for _ in 0..96_000 {
            writer.write_sample(0.05).unwrap();
        }
        writer.flush().unwrap();
        for _ in 0..96_000 {
            writer.write_sample(0.05).unwrap();
        }

        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 0);
        assert!(
            just_started.exists() && open_marker(&just_started).exists(),
            "a new recording was deleted"
        );
        assert!(
            capturing.exists() && open_marker(&capturing).exists(),
            "a live recording was imported"
        );
        assert_eq!(
            conn.query_row::<i64, _, _>("SELECT COUNT(*) FROM meetings", [], |row| row.get(0))
                .unwrap(),
            0
        );

        for _ in 0..2 {
            fresh.write_sample(0.0).unwrap();
        }
        fresh.finalize().unwrap();
        writer.finalize().unwrap();
        clear_recording_open(&just_started);
        clear_recording_open(&capturing);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_meeting_whose_processing_was_stopped_is_in_the_library_at_once() {
        use crate::app::lock::Recover as _;
        let _guard = crate::app::test_profile::app_db_lock().lock_or_recover();
        let root = std::env::temp_dir().join(format!("taurscribe-stopped-{}", rand::random::<u64>()));
        let (temp, meetings) = (root.join("temp"), root.join("meetings"));
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_1.wav");
        mark_recording_kind(&path, "call").unwrap();
        write_meeting(&path, 48_000 * 5);
        // Still registered by its capture, so recovery leaves it until a restart.
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 0);
        let id = keep_unprocessed_in(&path, Some("Weekly sync"), &meetings, &conn).unwrap();
        let (title, audio, transcript): (String, String, String) = conn
            .query_row(
                "SELECT title, audio_path, transcript_raw FROM meetings WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(title, "Weekly sync");
        assert!(Path::new(&audio).is_file() && !path.exists());
        assert!(transcript.contains("Re-transcribe"));
        // The next start finds nothing left to recover.
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recording_that_finishes_during_recovery_is_left_alone() {
        // Startup recovery can scan while a meeting is finishing. Its marker
        // and live entry go away together, so recovery never sees a finished
        // file that is still marked and imports it as interrupted.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-finishing-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let wav = temp.join("meeting_finishing.wav");
        write_meeting(&wav, 48_000);
        for _ in 0..200 {
            mark_recording_kind(&wav, "call").unwrap();
            let finishing = wav.clone();
            let finish = std::thread::spawn(move || clear_recording_open(&finishing));
            assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 0);
            finish.join().unwrap();
            assert!(wav.exists(), "a finished recording was deleted by recovery");
        }
        assert_eq!(
            conn.query_row::<i64, _, _>("SELECT COUNT(*) FROM meetings", [], |row| row.get(0))
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_meeting_saved_before_a_quit_is_not_imported_again() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-twice-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(meetings.join("audio")).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_saved.wav");
        write_meeting(&path, 48_000);
        std::fs::write(open_marker(&path), b"call").unwrap();
        // The insert committed and the copy was kept, then the process died
        // before the recovery id was stored and before the temp file was removed.
        let dest = meetings.join("audio").join("recovered_meeting_saved.wav");
        std::fs::copy(&path, &dest).unwrap();
        crate::meetings::commands::meetings::insert_meeting(
            &conn,
            &crate::meetings::commands::meetings::NewMeeting {
                title: "Recovered meeting",
                platform: "Direct Audio",
                app_name: "Taurscribe",
                duration_ms: 1_000,
                audio_path: Some(&dest.to_string_lossy()),
                transcript_raw: "already saved",
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 0);
        assert_eq!(
            conn.query_row::<i64, _, _>("SELECT COUNT(*) FROM meetings", [], |row| row.get(0))
                .unwrap(),
            1
        );
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_recovered_meeting_is_saved_with_its_recovery_id() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-id-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        let path = temp.join("meeting_marked.wav");
        write_meeting(&path, 48_000);
        std::fs::write(open_marker(&path), b"call").unwrap();
        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 1);
        let session: String = conn
            .query_row("SELECT session_id FROM meetings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(session, "recovered_meeting_marked");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_duplicate_check_keeps_the_recording_and_saves_nothing() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-dbfail-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        // The lookup by recovery id cannot run against this table.
        conn.execute_batch("ALTER TABLE meetings RENAME COLUMN session_id TO renamed_session_id")
            .unwrap();
        let path = temp.join("meeting_unchecked.wav");
        write_meeting(&path, 48_000);
        std::fs::write(open_marker(&path), b"call").unwrap();
        let quit = Unfinished {
            note: RECOVERED_NOTE,
            title: None,
        };
        let error = recover_one(&path, &meetings, &conn, &quit).unwrap_err();
        assert!(error.contains("already recovered"), "{error}");
        assert!(path.exists() && open_marker(&path).exists());
        assert!(!meetings.join("audio").join("recovered_meeting_unchecked.wav").exists());
        assert_eq!(
            conn.query_row::<i64, _, _>("SELECT COUNT(*) FROM meetings", [], |row| row.get(0))
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_recovered_meeting_is_filed_under_when_it_began_not_when_it_was_found() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taurscribe-recover-date-{nonce}"));
        let temp = root.join("temp");
        let meetings = root.join("meetings");
        std::fs::create_dir_all(&temp).unwrap();
        let conn = crate::app::test_support::meetings_db();
        // Ten seconds recorded, last written three days ago, then the app quit.
        let wav = temp.join("meeting_dated.wav");
        write_meeting(&wav, 10 * 48_000);
        std::fs::write(open_marker(&wav), b"call").unwrap();
        let ended = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
        std::fs::File::options()
            .write(true)
            .open(&wav)
            .unwrap()
            .set_modified(ended)
            .unwrap();

        assert_eq!(recover_interrupted_meetings(&temp, &meetings, &conn).unwrap(), 1);
        let (title, created): (String, String) = conn
            .query_row("SELECT title, created_at FROM meetings", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let created = chrono::DateTime::parse_from_rfc3339(&created)
            .unwrap()
            .with_timezone(&chrono::Utc);
        let began = chrono::DateTime::<chrono::Utc>::from(ended) - chrono::Duration::seconds(10);
        assert!(
            (created - began).num_milliseconds().abs() < 1000,
            "filed at {created}, began {began}"
        );
        let day = chrono::DateTime::<chrono::Local>::from(began)
            .format("%b %-d, %Y")
            .to_string();
        assert_eq!(title, format!("Recovered meeting on {day}"));
        let _ = std::fs::remove_dir_all(root);
    }
}
