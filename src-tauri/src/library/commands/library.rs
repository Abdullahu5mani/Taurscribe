//! Local library search, durable meeting bookmarks and portable audio excerpts.
use crate::app::error::{AppError, AppResult};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKind {
    Dictation,
    File,
    Meeting,
}

impl LibraryKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dictation => "dictation",
            Self::File => "file",
            Self::Meeting => "meeting",
        }
    }
}

impl From<&str> for LibraryKind {
    fn from(value: &str) -> Self {
        match value {
            "file" => Self::File,
            "meeting" => Self::Meeting,
            _ => Self::Dictation,
        }
    }
}

fn library_kind<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<LibraryKind>, D::Error> {
    match Option::<String>::deserialize(deserializer)?.as_deref() {
        None | Some("") | Some("all") => Ok(None),
        Some("dictation") => Ok(Some(LibraryKind::Dictation)),
        Some("file") => Ok(Some(LibraryKind::File)),
        Some("meeting") => Ok(Some(LibraryKind::Meeting)),
        _ => Err(serde::de::Error::custom("Unknown library type")),
    }
}

#[derive(Default, Deserialize)]
pub struct LibraryQuery {
    #[serde(default)]
    pub text: String,
    #[serde(default, deserialize_with = "library_kind")]
    pub kind: Option<LibraryKind>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub speaker: Option<String>,
}
#[derive(Serialize, Debug)]
pub struct LibraryHit {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub text: String,
    pub created_at: String,
    pub speaker: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}
pub(crate) fn literal_pattern(s: &str) -> String {
    format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}
/// Bound IPC output even when a file contains hours of speech. Locate using
/// Unicode lowercase text, then map its byte offset back to original characters.
fn matching_passage(text: &str, query: &str) -> String {
    const LENGTH: usize = 500;
    let offset = text.to_lowercase().find(&query.trim().to_lowercase()).unwrap_or(0);
    let mut folded_bytes = 0;
    let at = text
        .chars()
        .take_while(|c| {
            let before = folded_bytes;
            folded_bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            before < offset
        })
        .count();
    let start = at.saturating_sub(100);
    let mut chars = text.chars().skip(start);
    let excerpt: String = chars.by_ref().take(LENGTH).collect();
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        excerpt,
        if chars.next().is_some() { "…" } else { "" }
    )
}

pub(crate) fn search(conn: &Connection, query: &LibraryQuery) -> AppResult<Vec<LibraryHit>> {
    if query.text.len() > 1000 || query.speaker.as_ref().is_some_and(|s| s.len() > 240) {
        return Err("Search is too long".into());
    }
    let kind = query.kind.map(LibraryKind::as_str);
    for date in [&query.from, &query.to].into_iter().flatten() {
        chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| "Invalid search date")?;
    }
    if query.from.as_ref().zip(query.to.as_ref()).is_some_and(|(a, b)| a > b) {
        return Err("Start date must precede end date".into());
    }
    let pattern = literal_pattern(query.text.trim());
    let speaker = query
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(literal_pattern);
    let mut stmt = conn.prepare(r#"
        SELECT id, kind, title, text, created_at, speaker, start_ms, end_ms FROM (
          SELECT h.id, COALESCE(h.kind, CASE WHEN h.audio_source IS NULL OR h.audio_source='microphone' THEN 'dictation' ELSE 'file' END) kind,
            CASE WHEN h.kind='file' OR (h.audio_source IS NOT NULL AND h.audio_source!='microphone') THEN COALESCE(h.display_name,h.source_path,h.audio_source,'Imported file') ELSE 'Dictation' END title, h.transcript text, h.created_at, NULL speaker, NULL start_ms, NULL end_ms
          FROM transcriptions h WHERE (h.transcript LIKE ?1 ESCAPE '\' OR h.display_name LIKE ?1 ESCAPE '\' OR (h.audio_source != 'microphone' AND h.audio_source LIKE ?1 ESCAPE '\') OR h.source_path LIKE ?1 ESCAPE '\') AND ?5 IS NULL
          UNION ALL
          SELECT m.id, 'meeting', m.title, t.text, m.created_at, t.speaker_name, t.start_ms, t.end_ms
          FROM meetings m JOIN meeting_turns t ON t.meeting_id=m.id
          WHERE t.text LIKE ?1 ESCAPE '\' AND (?5 IS NULL OR t.speaker_name LIKE ?5 ESCAPE '\')
          UNION ALL
          -- Only the title matches: one result, at the first line.
          SELECT m.id, 'meeting', m.title, t.text, m.created_at, t.speaker_name, t.start_ms, t.end_ms
          FROM meetings m JOIN meeting_turns t ON t.id=(SELECT f.id FROM meeting_turns f WHERE f.meeting_id=m.id
              AND (?5 IS NULL OR f.speaker_name LIKE ?5 ESCAPE '\') ORDER BY f.start_ms, f.id LIMIT 1)
          WHERE m.title LIKE ?1 ESCAPE '\' AND NOT EXISTS(SELECT 1 FROM meeting_turns x WHERE x.meeting_id=m.id
              AND x.text LIKE ?1 ESCAPE '\' AND (?5 IS NULL OR x.speaker_name LIKE ?5 ESCAPE '\'))
          UNION ALL
          SELECT m.id, 'meeting', m.title, m.transcript_raw, m.created_at, NULL, NULL, NULL
          FROM meetings m WHERE NOT EXISTS(SELECT 1 FROM meeting_turns t WHERE t.meeting_id=m.id)
            AND (m.transcript_raw LIKE ?1 ESCAPE '\' OR m.title LIKE ?1 ESCAPE '\') AND ?5 IS NULL
        ) WHERE (?2 IS NULL OR kind=?2) AND (?3 IS NULL OR date(created_at,'localtime') >= ?3)
          AND (?4 IS NULL OR date(created_at,'localtime') <= ?4)
        ORDER BY julianday(created_at) DESC, id DESC, start_ms ASC LIMIT 100
    "#)?;
    let hits = stmt.query_map(params![pattern, kind, query.from, query.to, speaker], |r| {
        Ok(LibraryHit {
            id: r.get(0)?,
            kind: r.get(1)?,
            title: r.get(2)?,
            text: matching_passage(&r.get::<_, String>(3)?, &query.text),
            created_at: r.get(4)?,
            speaker: r.get(5)?,
            start_ms: r.get(6)?,
            end_ms: r.get(7)?,
        })
    })?;
    hits.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
}
#[tauri::command]
pub async fn search_library(query: LibraryQuery) -> AppResult<Vec<LibraryHit>> {
    tauri::async_runtime::spawn_blocking(move || {
        // The shared opener sets up both schemas (once per build).
        search(&super::history::ensure_history_db()?, &query)
    })
    .await?
}

pub fn ensure_bookmark_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meeting_bookmarks (
      id TEXT PRIMARY KEY, meeting_id INTEGER REFERENCES meetings(id) ON DELETE CASCADE,
      recording_path TEXT, at_ms INTEGER NOT NULL, label TEXT NOT NULL, created_at TEXT NOT NULL
    ); CREATE INDEX IF NOT EXISTS idx_bookmarks_meeting ON meeting_bookmarks(meeting_id,at_ms);
    CREATE INDEX IF NOT EXISTS idx_bookmarks_capture ON meeting_bookmarks(recording_path);",
    )
    .map_err(AppError::from)
}
#[derive(Debug, Serialize)]
pub struct MeetingBookmark {
    pub id: String,
    pub at_ms: i64,
    pub label: String,
}
pub(crate) fn insert_bookmark(
    conn: &Connection,
    meeting: Option<i64>,
    recording: Option<&str>,
    at: i64,
    label: &str,
) -> AppResult<MeetingBookmark> {
    if at < 0 || label.chars().count() > 240 || (meeting.is_none() && recording.is_none()) {
        return Err("Invalid bookmark".into());
    }
    if let Some(id) = meeting {
        let duration: i64 = conn
            .query_row("SELECT duration_ms FROM meetings WHERE id=?1", [id], |r| r.get(0))
            .map_err(|_| "Meeting not found")?;
        if at > duration {
            return Err("Bookmark is past the end of this meeting".into());
        }
    }
    let bookmark = MeetingBookmark {
        id: format!("{:032x}", rand::random::<u128>()),
        at_ms: at,
        label: label.trim().to_string(),
    };
    conn.execute(
        "INSERT INTO meeting_bookmarks(id,meeting_id,recording_path,at_ms,label,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            bookmark.id,
            meeting,
            recording,
            at,
            bookmark.label,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(bookmark)
}
/// Attaches only this capture's marks. Retrying is idempotent; continuation marks
/// are offset into the combined recording, and retained after process restarts.
pub(crate) fn attach_recording_bookmarks(
    conn: &Connection,
    recording: &str,
    meeting: i64,
    captured_ms: i64,
) -> AppResult<()> {
    ensure_bookmark_schema(conn)?;
    let duration: i64 = conn.query_row("SELECT duration_ms FROM meetings WHERE id=?1", [meeting], |r| r.get(0))?;
    let offset = (duration - captured_ms).max(0);
    conn.execute("UPDATE meeting_bookmarks SET meeting_id=?1, recording_path=NULL, at_ms=MIN(?4,?3+at_ms) WHERE recording_path=?2 AND meeting_id IS NULL",
      params![meeting,recording,offset,duration]).map_err(|e|e.to_string())?;
    Ok(())
}
fn add_recording_bookmark_in<T>(
    handle: &std::sync::Mutex<Option<T>>,
    path: &std::sync::Mutex<Option<String>>,
    is_meeting: impl FnOnce(&T) -> bool,
    open_connection: impl FnOnce() -> AppResult<Connection>,
    at_ms: i64,
    label: &str,
) -> AppResult<MeetingBookmark> {
    // Snapshot the active recording path under the lock, then release both
    // guards before touching SQLite so Stop never waits on DB I/O behind
    // `recording_handle`.
    let recording_path = {
        let recording = handle.lock()?;
        if !recording.as_ref().is_some_and(is_meeting) {
            return Err("No meeting is recording".into());
        }
        path.lock()?.clone().ok_or("Recording path unavailable")?
    };
    let conn = open_connection()?;
    insert_bookmark(&conn, None, Some(&recording_path), at_ms, label)
}
#[tauri::command]
pub async fn add_recording_bookmark(
    state: tauri::State<'_, crate::app::state::AudioState>,
    at_ms: i64,
    label: String,
) -> AppResult<MeetingBookmark> {
    let handle = state.recording_handle.clone();
    let path = state.last_recording_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        add_recording_bookmark_in(
            handle.as_ref(),
            path.as_ref(),
            |r| r.mode.is_meeting(),
            crate::meetings::commands::meetings::open_connection,
            at_ms,
            &label,
        )
    })
    .await?
}
#[tauri::command]
pub async fn add_meeting_bookmark(meeting_id: i64, at_ms: i64, label: String) -> AppResult<MeetingBookmark> {
    tauri::async_runtime::spawn_blocking(move || {
        insert_bookmark(
            &crate::meetings::commands::meetings::open_connection()?,
            Some(meeting_id),
            None,
            at_ms,
            &label,
        )
    })
    .await?
}
#[tauri::command]
pub async fn list_meeting_bookmarks(meeting_id: i64) -> AppResult<Vec<MeetingBookmark>> {
    tauri::async_runtime::spawn_blocking(move || {
        list_bookmarks(&crate::meetings::commands::meetings::open_connection()?, meeting_id)
    })
    .await?
}
#[tauri::command]
pub async fn delete_meeting_bookmark(id: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        delete_bookmark(&crate::meetings::commands::meetings::open_connection()?, &id)
    })
    .await?
}

/// A meeting's bookmarks in time order.
pub(crate) fn list_bookmarks(conn: &Connection, meeting_id: i64) -> AppResult<Vec<MeetingBookmark>> {
    let mut stmt =
        conn.prepare("SELECT id,at_ms,label FROM meeting_bookmarks WHERE meeting_id=?1 ORDER BY at_ms,id")?;
    let rows = stmt.query_map([meeting_id], |r| {
        Ok(MeetingBookmark {
            id: r.get(0)?,
            at_ms: r.get(1)?,
            label: r.get(2)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
}

fn delete_bookmark(conn: &Connection, id: &str) -> AppResult<()> {
    conn.execute("DELETE FROM meeting_bookmarks WHERE id=?1", [id])?;
    Ok(())
}

fn timestamp(ms: i64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}
fn export_excerpt(
    conn: &Connection,
    meeting: i64,
    start: i64,
    end: i64,
    path: &Path,
    my_name: Option<&str>,
) -> AppResult<()> {
    use std::io::Write;
    let (title, date, duration, audio): (String, String, i64, Option<String>) = conn.query_row(
        "SELECT title,created_at,duration_ms,audio_path FROM meetings WHERE id=?1",
        [meeting],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if start < 0 || end <= start || end > duration {
        return Err("Choose a valid excerpt within the meeting".into());
    }
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_none_or(|s| !s.eq_ignore_ascii_case("zip"))
    {
        return Err("Excerpt filename must end in .zip".into());
    }
    let audio = audio.ok_or("This meeting has no audio")?;
    if path
        .canonicalize()
        .ok()
        .zip(Path::new(&audio).canonicalize().ok())
        .is_some_and(|(a, b)| a == b)
    {
        return Err("Cannot overwrite meeting audio".into());
    }
    let parent = path.parent().ok_or("Choose an export folder")?;
    let token = format!("{:032x}", rand::random::<u128>());
    let wav = parent.join(format!(".taurscribe-{token}.wav"));
    let archive = parent.join(format!(".taurscribe-{token}.zip"));
    let result = (|| {
        crate::audio::audio_decode::write_audio_excerpt(Path::new(&audio), &wav, start as u64, end as u64)?;
        let mut notes = format!(
            "# {title}\n\nRecorded: {}\n\nExcerpt: {} – {}\n\nTimestamps below refer to the full recording.\n\n",
            crate::meetings::commands::meetings::local_date(&date),
            timestamp(start),
            timestamp(end)
        );
        let mut stmt=conn.prepare("SELECT speaker_name,start_ms,end_ms,text FROM meeting_turns WHERE meeting_id=?1 AND end_ms>?2 AND start_ms<?3 ORDER BY start_ms,id").map_err(|e|e.to_string())?;
        let turns = stmt.query_map(params![meeting, start, end], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for turn in turns {
            let (mut speaker, s, e, text) = turn?;
            // Turns are stored as "You"; the reader should see your name, as the screen does.
            if let Some(name) = my_name.map(str::trim).filter(|n| !n.is_empty()) {
                if speaker.trim().eq_ignore_ascii_case("you") {
                    speaker = name.to_string();
                }
            }
            notes.push_str(&format!("[{} – {}] {speaker}\n{text}\n\n", timestamp(s), timestamp(e)));
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&archive)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("audio.wav", options)?;
        std::io::copy(&mut std::fs::File::open(&wav)?, &mut zip)?;
        zip.start_file("transcript.md", options)?;
        zip.write_all(notes.as_bytes())?;
        zip.finish()?.sync_all()?;
        // Save dialog confirms replacement of this single destination file.
        std::fs::rename(&archive, path).map_err(|e| format!("Could not save excerpt: {e}"))?;
        Ok(())
    })();
    let _ = std::fs::remove_file(wav);
    let _ = std::fs::remove_file(archive);
    result
}
#[tauri::command]
pub async fn export_meeting_excerpt(
    meeting_id: i64,
    start_ms: i64,
    end_ms: i64,
    path: String,
    my_name: Option<String>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        export_excerpt(
            &crate::meetings::commands::meetings::open_connection()?,
            meeting_id,
            start_ms,
            end_ms,
            Path::new(&path),
            my_name.as_deref(),
        )
    })
    .await?
}

/// The longest single passage the clip tools export. Even a long monologue is
/// well under this; it keeps a clip's audio and video small enough to hold in
/// memory.
const CLIP_MAX_MS: i64 = 15 * 60_000;

/// The meeting's audio file, once the clip range is checked against it.
fn clip_audio_source(conn: &Connection, meeting: i64, start: i64, end: i64) -> AppResult<String> {
    let (duration, audio): (i64, Option<String>) = conn.query_row(
        "SELECT duration_ms,audio_path FROM meetings WHERE id=?1",
        [meeting],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if start < 0 || end <= start || end > duration {
        return Err("Choose a passage within the meeting".into());
    }
    if end - start > CLIP_MAX_MS {
        return Err("Clips can be at most 15 minutes long".into());
    }
    Ok(audio.ok_or("This meeting has no audio")?)
}

/// Checks the save-dialog path ends in `extension` and isn't the meeting's own audio.
fn clip_destination(path: &Path, extension: &str, audio: Option<&str>) -> AppResult<()> {
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_none_or(|s| !s.eq_ignore_ascii_case(extension))
    {
        return Err(format!("Clip filename must end in .{extension}").into());
    }
    if let Some(audio) = audio {
        if path
            .canonicalize()
            .ok()
            .zip(Path::new(audio).canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
        {
            return Err("Cannot overwrite meeting audio".into());
        }
    }
    Ok(())
}

/// Writes through a hidden file beside `path`, then renames it into place, so
/// a failure never leaves half a file where the user chose to save.
fn save_beside(path: &Path, write: impl FnOnce(&Path) -> AppResult<()>) -> AppResult<()> {
    let parent = path.parent().ok_or("Choose an export folder")?;
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("tmp");
    let temp = parent.join(format!(".taurscribe-{:032x}.{ext}", rand::random::<u128>()));
    let result = write(&temp).and_then(|()| {
        // The save dialog already confirmed replacing this one file.
        std::fs::rename(&temp, path).map_err(|e| format!("Could not save clip: {e}").into())
    });
    let _ = std::fs::remove_file(&temp);
    result
}

/// Writes the passage as mono 16-bit WAV. Meeting recordings put the user's
/// mic on the left and everyone else on the right, which sounds lopsided in a
/// shared clip, so the channels are summed (and scaled down only if that would
/// clip).
fn write_mono_clip(audio: &str, start: i64, end: i64, destination: &Path) -> AppResult<()> {
    let excerpt = std::env::temp_dir().join(format!("taurscribe-clip-{:032x}.wav", rand::random::<u128>()));
    let result = (|| -> AppResult<()> {
        crate::audio::audio_decode::write_audio_excerpt(Path::new(audio), &excerpt, start as u64, end as u64)?;
        let mut reader = hound::WavReader::open(&excerpt).map_err(|e| e.to_string())?;
        let spec = reader.spec();
        let channels = spec.channels.max(1) as usize;
        let samples = reader
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let mixed: Vec<f32> = samples
            .chunks(channels)
            .map(|frame| frame.iter().map(|&v| v as f32).sum())
            .collect();
        let peak = mixed.iter().fold(0f32, |m, v| m.max(v.abs()));
        let scale = if peak > i16::MAX as f32 {
            i16::MAX as f32 / peak
        } else {
            1.0
        };
        let mut writer = hound::WavWriter::new(
            std::io::BufWriter::new(
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(destination)?,
            ),
            hound::WavSpec { channels: 1, ..spec },
        )
        .map_err(|e| e.to_string())?;
        for v in mixed {
            writer
                .write_sample((v * scale).round() as i16)
                .map_err(|e| e.to_string())?;
        }
        writer.finalize().map_err(|e| e.to_string())?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&excerpt);
    result
}

fn export_clip_audio(conn: &Connection, meeting: i64, start: i64, end: i64, path: &Path) -> AppResult<()> {
    let audio = clip_audio_source(conn, meeting, start, end)?;
    clip_destination(path, "wav", Some(&audio))?;
    save_beside(path, |temp| write_mono_clip(&audio, start, end, temp))
}

/// Saves one passage's audio as a WAV file.
#[tauri::command]
pub async fn export_meeting_clip_audio(meeting_id: i64, start_ms: i64, end_ms: i64, path: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        export_clip_audio(
            &crate::meetings::commands::meetings::open_connection()?,
            meeting_id,
            start_ms,
            end_ms,
            Path::new(&path),
        )
    })
    .await?
}

fn clip_wav_bytes(conn: &Connection, meeting: i64, start: i64, end: i64) -> AppResult<Vec<u8>> {
    let audio = clip_audio_source(conn, meeting, start, end)?;
    let temp = std::env::temp_dir().join(format!("taurscribe-clip-{:032x}.wav", rand::random::<u128>()));
    let result = write_mono_clip(&audio, start, end, &temp).and_then(|()| Ok(std::fs::read(&temp)?));
    let _ = std::fs::remove_file(&temp);
    result
}

/// One passage's audio as WAV bytes, for the video clip renderer.
#[tauri::command]
pub async fn meeting_clip_audio(meeting_id: i64, start_ms: i64, end_ms: i64) -> AppResult<tauri::ipc::Response> {
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        clip_wav_bytes(
            &crate::meetings::commands::meetings::open_connection()?,
            meeting_id,
            start_ms,
            end_ms,
        )
    })
    .await??;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Header carrying the save path for `save_meeting_clip_video`, hex-encoded
/// UTF-8 (headers are ASCII; paths may not be).
const CLIP_PATH_HEADER: &str = "x-clip-path";

fn decode_hex_path(hex: &str) -> Option<String> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

fn save_clip_video(bytes: &[u8], path: &Path) -> AppResult<()> {
    clip_destination(path, "mp4", None)?;
    // An MP4 starts with its `ftyp` box.
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return Err("The video clip wasn't rendered correctly".into());
    }
    save_beside(path, |temp| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(bytes)?;
                f.sync_all()
            })?;
        Ok(())
    })
}

/// Saves a video clip rendered in the app window. The MP4 is the raw request
/// body; the path is in the `x-clip-path` header.
#[tauri::command]
pub async fn save_meeting_clip_video(request: tauri::ipc::Request<'_>) -> AppResult<()> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("The video clip wasn't sent as a file".into());
    };
    let path = request
        .headers()
        .get(CLIP_PATH_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(decode_hex_path)
        .ok_or("Choose where to save the clip")?;
    save_clip_video(bytes, Path::new(&path))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Connection {
        crate::app::test_support::app_db()
    }
    #[test]
    fn bookmarks_are_listed_in_time_order_and_deleted_one_at_a_time() {
        let c = db();
        let id = meeting(&c, None);
        let late = insert_bookmark(&c, Some(id), None, 900, "Decision").unwrap();
        let early = insert_bookmark(&c, Some(id), None, 100, "Intro").unwrap();
        let listed: Vec<_> = list_bookmarks(&c, id)
            .unwrap()
            .into_iter()
            .map(|b| (b.at_ms, b.label))
            .collect();
        assert_eq!(listed, [(100, "Intro".to_string()), (900, "Decision".to_string())]);
        delete_bookmark(&c, &early.id).unwrap();
        assert_eq!(
            list_bookmarks(&c, id)
                .unwrap()
                .iter()
                .map(|b| b.id.clone())
                .collect::<Vec<_>>(),
            [late.id]
        );
        // Past the end of the meeting, negative, or for a missing meeting: refused.
        assert!(insert_bookmark(&c, Some(id), None, 5_000, "late").is_err());
        assert!(insert_bookmark(&c, Some(id), None, -1, "neg").is_err());
        assert!(insert_bookmark(&c, Some(id + 99), None, 10, "gone").is_err());
    }

    fn meeting(c: &Connection, audio: Option<&str>) -> i64 {
        c.execute("INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category) VALUES('test','Budget review','Test','Test','','2026-10-25T12:00:00Z',1000,?1,'budget 20%_done','Test')",[audio]).unwrap();
        let id = c.last_insert_rowid();
        c.execute("INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text) VALUES(?1,'sam','Sam',200,700,0,'budget 20%_done')",[id]).unwrap();
        id
    }
    #[test]
    fn library_search_preserves_passage_time_and_applies_all_filters_before_limit() {
        let c = db();
        let id = meeting(&c, None);
        c.execute("INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used,kind) VALUES('2026-10-24T12:00:00Z','budget 20%_done','test',0,'dictation'),('2026-10-25T12:00:00Z','budget 20 percent','test',0,'file')",[]).unwrap();
        let mut q = LibraryQuery {
            text: "budget".into(),
            ..Default::default()
        };
        assert_eq!(search(&c, &q).unwrap().len(), 3);
        q.speaker = Some("sam".into());
        let hits = search(&c, &q).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, id);
        assert_eq!(hits[0].start_ms, Some(200));
        assert_eq!(hits[0].end_ms, Some(700));
        q.from = Some("2026-10-26".into());
        assert!(search(&c, &q).unwrap().is_empty());
        q.from = None;
        q.kind = Some("dictation".into());
        assert!(search(&c, &q).unwrap().is_empty());
        q.speaker = None;
        assert_eq!(search(&c, &q).unwrap().len(), 1);
        q.kind = None;
        q.text = "%_".into();
        assert_eq!(search(&c, &q).unwrap().len(), 2);
        q.text = "' OR 1=1 --".into();
        assert!(search(&c, &q).unwrap().is_empty());
        q.from = Some("invalid".into());
        assert!(search(&c, &q).is_err());
    }
    fn dictation(c: &Connection, at: &str, text: &str, source: &str) {
        crate::library::commands::history::insert_history(
            c,
            &crate::library::commands::history::NewHistoryRow {
                created_at: at,
                transcript: text,
                engine: "whisper",
                audio_source: Some(source),
                ..Default::default()
            },
        )
        .unwrap();
    }
    fn words(text: &str) -> LibraryQuery {
        LibraryQuery {
            text: text.into(),
            ..Default::default()
        }
    }
    #[test]
    fn searching_a_word_finds_only_dictations_that_say_it() {
        let c = crate::app::test_support::app_db();
        dictation(&c, "2026-12-01T10:00:00Z", "Call me on my phone tomorrow", "microphone");
        dictation(&c, "2026-12-02T10:00:00Z", "Buy milk and eggs", "microphone");
        dictation(&c, "2026-12-03T10:00:00Z", "The invoice is due", "microphone");
        for word in ["phone", "one", "crop", "mic"] {
            let wrong: Vec<String> = search(&c, &words(word))
                .unwrap()
                .into_iter()
                .map(|h| h.text)
                .filter(|t| !t.to_lowercase().contains(word))
                .collect();
            assert!(wrong.is_empty(), "searching \"{word}\" returned {wrong:?}");
        }
        // An imported file is still found by its file name.
        dictation(&c, "2026-12-04T10:00:00Z", "Welcome to the lecture", "biology.mp3");
        let found = search(&c, &words("biology")).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "biology.mp3");
    }
    #[test]
    fn a_title_match_does_not_hide_every_other_result() {
        let c = crate::app::test_support::app_db();
        let meeting = |session: &str, title: &str, at: &str| -> i64 {
            c.execute(
                "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category) VALUES(?1,?2,'Zoom','Zoom','',?3,600000,'x','General')",
                params![session, title, at],
            )
            .unwrap();
            c.last_insert_rowid()
        };
        let turn = |m: i64, at: i64, speaker: &str, text: &str| {
            c.execute(
                "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text) VALUES(?1,?3,?3,?2,?2+900,0,?4)",
                params![m, at, speaker, text],
            )
            .unwrap();
        };
        // A long call whose title has the word, and nobody says it.
        let weekly = meeting("a", "Weekly budget", "2026-12-20T10:00:00Z");
        for i in 0..120 {
            turn(weekly, i * 1000, if i < 60 { "You" } else { "Sam" }, "Let us move on");
        }
        let older = meeting("b", "Planning", "2026-11-20T10:00:00Z");
        turn(older, 0, "You", "The budget is four hundred thousand");
        dictation(&c, "2026-11-01T10:00:00Z", "Send the budget to Priya", "microphone");
        let hits = search(&c, &words("budget")).unwrap();
        assert_eq!(hits.len(), 3, "one for the title, and every line that says it");
        assert_eq!((hits[0].id, hits[0].title.as_str()), (weekly, "Weekly budget"));
        assert_eq!(hits[0].start_ms, Some(0));
        // The speaker filter still applies to a title match.
        let mut by_sam = words("budget");
        by_sam.speaker = Some("Sam".into());
        let hits = search(&c, &by_sam).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            (hits[0].speaker.as_deref(), hits[0].start_ms),
            (Some("Sam"), Some(60_000))
        );
    }
    #[test]
    fn bookmarks_attach_once_with_continuation_offset_and_do_not_cross_sessions() {
        let c = db();
        let id = meeting(&c, None);
        let a = insert_bookmark(&c, None, Some("capture-a"), 200, "Decision").unwrap();
        insert_bookmark(&c, None, Some("capture-b"), 100, "").unwrap();
        attach_recording_bookmarks(&c, "capture-a", id, 500).unwrap();
        attach_recording_bookmarks(&c, "capture-a", id, 500).unwrap();
        let at: i64 = c
            .query_row("SELECT at_ms FROM meeting_bookmarks WHERE id=?1", [a.id], |r| r.get(0))
            .unwrap();
        assert_eq!(at, 700);
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM meeting_bookmarks WHERE meeting_id IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert!(insert_bookmark(&c, Some(id), None, 1001, "").is_err());
        assert!(insert_bookmark(&c, Some(999), None, 0, "").is_err());
        assert!(insert_bookmark(&c, None, None, 0, "").is_err());
        assert!(insert_bookmark(&c, Some(id), None, -1, "").is_err());
    }
    fn fixture_audio(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("source.wav");
        let mut w = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 2,
                sample_rate: 1000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..1000i16 {
            w.write_sample(i).unwrap();
            w.write_sample(-i).unwrap();
        }
        w.finalize().unwrap();
        path
    }
    #[test]
    fn excerpt_contains_exact_stereo_frames_and_speaker_timestamp_transcript() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("taurscribe-excerpt-test-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let source = fixture_audio(&dir);
        let c = db();
        let id = meeting(&c, source.to_str());
        let output = dir.join("excerpt.zip");
        export_excerpt(&c, id, 200, 700, &output, None).unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(output).unwrap()).unwrap();
        let mut bytes = Vec::new();
        zip.by_name("audio.wav").unwrap().read_to_end(&mut bytes).unwrap();
        let mut audio = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(audio.spec().channels, 2);
        assert_eq!(audio.duration(), 500);
        let samples = audio.samples::<i16>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!((samples[0] - 200).abs() <= 1);
        assert!((samples[1] + 200).abs() <= 1);
        assert!((samples[998] - 699).abs() <= 1);
        let mut note = String::new();
        zip.by_name("transcript.md").unwrap().read_to_string(&mut note).unwrap();
        assert!(note.contains("Sam"));
        assert!(note.contains("00:00:00.200"));
        assert!(note.contains("budget 20%_done"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        drop(zip);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn an_excerpt_names_you_the_way_the_screen_does() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("taurscribe-excerpt-name-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let source = fixture_audio(&dir);
        let c = db();
        let id = meeting(&c, source.to_str());
        c.execute("UPDATE meeting_turns SET speaker_name='You'", []).unwrap();
        for (name, line) in [
            (Some("Abdullah"), "] Abdullah\n"),
            (Some("  "), "] You\n"),
            (None, "] You\n"),
        ] {
            let output = dir.join("excerpt.zip");
            export_excerpt(&c, id, 200, 700, &output, name).unwrap();
            let mut zip = zip::ZipArchive::new(std::fs::File::open(&output).unwrap()).unwrap();
            let mut note = String::new();
            zip.by_name("transcript.md").unwrap().read_to_string(&mut note).unwrap();
            assert!(note.contains(line), "{name:?}: {note}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn failed_excerpt_preserves_destination_and_cleans_temporary_files() {
        let dir = std::env::temp_dir().join(format!("taurscribe-excerpt-failure-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let source = fixture_audio(&dir);
        let c = db();
        let id = meeting(&c, source.to_str());
        c.execute("UPDATE meetings SET duration_ms=3000", []).unwrap();
        let output = dir.join("saved.zip");
        std::fs::write(&output, b"keep me").unwrap();
        assert!(export_excerpt(&c, id, 800, 2000, &output, None).is_err());
        assert_eq!(std::fs::read(&output).unwrap(), b"keep me");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert!(export_excerpt(&c, id, -1, 10, &output, None).is_err());
        assert!(export_excerpt(&c, id, 10, 10, &output, None).is_err());
        assert!(export_excerpt(&c, id, 0, 100, &source, None).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_passage_clip_saves_exactly_its_audio_as_wav() {
        let dir = std::env::temp_dir().join(format!("taurscribe-clip-test-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        // Mic on the left, the other side on the right, as meetings record.
        let source = dir.join("source.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 1000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&source, spec).unwrap();
        for i in 0..1000i16 {
            w.write_sample(i * 10).unwrap();
            w.write_sample(if i < 500 { 0 } else { 30_000 }).unwrap();
        }
        w.finalize().unwrap();
        let c = db();
        let id = meeting(&c, source.to_str());
        let output = dir.join("Sam at 0-00.wav");
        std::fs::write(&output, b"old").unwrap();
        export_clip_audio(&c, id, 200, 700, &output).unwrap();
        let mut audio = hound::WavReader::open(&output).unwrap();
        assert_eq!(audio.spec().channels, 1);
        assert_eq!(audio.duration(), 500);
        let samples = audio.samples::<i16>().collect::<Result<Vec<_>, _>>().unwrap();
        // Both channels are summed, so left-only speech isn't halved; where the
        // sum would clip (6990 + 30000 at the end), the whole clip is scaled to fit.
        let scale = i16::MAX as f32 / 36_990.0;
        assert_eq!(*samples.iter().max().unwrap(), i16::MAX);
        assert!((samples[0] as f32 - 2000.0 * scale).abs() <= 10.0);
        assert!((samples[299] as f32 - 4990.0 * scale).abs() <= 10.0);
        // Same bytes for the video renderer.
        let bytes = clip_wav_bytes(&c, id, 200, 700).unwrap();
        assert_eq!(bytes, std::fs::read(&output).unwrap());
        // Only the source and the clip are left.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert!(export_clip_audio(&c, id, 200, 700, &dir.join("clip.mp3")).is_err());
        assert!(export_clip_audio(&c, id, 0, 100, &source).is_err());
        assert!(export_clip_audio(&c, id, 700, 200, &output).is_err());
        assert!(export_clip_audio(&c, id, 0, 2000, &output).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_clip_may_be_up_to_15_minutes_and_no_longer() {
        let c = db();
        let id = meeting(&c, Some("/recordings/long.wav"));
        c.execute("UPDATE meetings SET duration_ms=3600000 WHERE id=?1", [id])
            .unwrap();
        // Exactly 15 minutes reaches the audio file; one millisecond more does not.
        assert_eq!(
            clip_audio_source(&c, id, 60_000, 60_000 + 15 * 60_000).unwrap(),
            "/recordings/long.wav"
        );
        let err = clip_audio_source(&c, id, 60_000, 60_001 + 15 * 60_000).unwrap_err();
        assert!(err.to_string().contains("at most 15 minutes"), "{err}");
        // A clip of a meeting without audio says so, after the range checks.
        c.execute(
            "UPDATE meetings SET audio_path=NULL, duration_ms=1000 WHERE id=?1",
            [id],
        )
        .unwrap();
        let silent = id;
        assert!(clip_audio_source(&c, silent, 200, 700)
            .unwrap_err()
            .to_string()
            .contains("no audio"));
        assert!(clip_audio_source(&c, silent, 200, 1001)
            .unwrap_err()
            .to_string()
            .contains("within the meeting"));
    }

    #[test]
    fn a_video_clip_is_saved_only_when_it_is_an_mp4() {
        let dir = std::env::temp_dir().join(format!("taurscribe-clip-video-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("clip.mp4");
        let mp4 = [&[0, 0, 0, 0x18][..], b"ftypisom", &[0; 12]].concat();
        save_clip_video(&mp4, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), mp4);
        assert!(save_clip_video(b"not a video at all", &dir.join("bad.mp4")).is_err());
        assert!(save_clip_video(&mp4, &dir.join("clip.mov")).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn clip_paths_round_trip_through_hex() {
        let path = "/Users/sam/Café clips/Sam — 1:02.mp4";
        let hex: String = path.bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(decode_hex_path(&hex).as_deref(), Some(path));
        assert_eq!(decode_hex_path("abc"), None);
        assert_eq!(decode_hex_path("zz"), None);
        assert_eq!(decode_hex_path("c3"), None);
    }
    #[test]
    fn search_passages_are_bounded_and_keep_unicode_matches_in_view() {
        let text = format!("{}Marker{}", "İ👩🏽‍💻 ".repeat(1000), " tail".repeat(1000));
        let excerpt = matching_passage(&text, "marker");
        assert!(excerpt.contains("Marker"));
        assert!(excerpt.starts_with('…'));
        assert!(excerpt.ends_with('…'));
        assert!(excerpt.chars().count() <= 502);
        assert_eq!(matching_passage("Small transcript", "missing"), "Small transcript");
    }

    #[test]
    fn live_bookmark_snapshots_path_and_releases_recording_handle_before_db_io() {
        use crate::audio::mic_stream::CaptureMode;
        use std::sync::{mpsc, Arc, Mutex};

        let dir = std::env::temp_dir().join(format!("taurscribe-bookmark-lock-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let db_path = dir.join("meetings.db");

        // Hold a real SQLite write lock so the bookmark insert blocks in DB I/O.
        let holder = crate::library::db::open_app_db(&db_path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();

        let handle = Arc::new(Mutex::new(Some(CaptureMode::Call)));
        let path = Arc::new(Mutex::new(Some("capture-live.wav".to_string())));
        let (entered_tx, entered_rx) = mpsc::channel();

        let worker_handle = handle.clone();
        let worker_path = path.clone();
        let worker_db = db_path.clone();
        let worker = std::thread::spawn(move || {
            add_recording_bookmark_in(
                worker_handle.as_ref(),
                worker_path.as_ref(),
                |mode| mode.is_meeting(),
                || {
                    entered_tx.send(()).unwrap();
                    crate::library::db::open_app_db(&worker_db).map_err(AppError::from)
                },
                450,
                "Action item",
            )
        });

        entered_rx.recv().unwrap();
        // Stop must be able to take `recording_handle` immediately while DB I/O is blocked.
        let taken = handle
            .try_lock()
            .expect("recording_handle must be released before DB I/O")
            .take();
        assert_eq!(taken, Some(CaptureMode::Call));
        assert!(
            path.try_lock().is_ok(),
            "last_recording_path must be released before DB I/O"
        );

        holder.execute_batch("COMMIT").unwrap();
        let bookmark = worker.join().unwrap().unwrap();
        assert_eq!(bookmark.at_ms, 450);
        assert_eq!(bookmark.label, "Action item");

        // The in-flight bookmark still attaches cleanly when Stop persists the meeting.
        let meeting_id = meeting(&holder, None);
        attach_recording_bookmarks(&holder, "capture-live.wav", meeting_id, 1000).unwrap();
        let attached = list_bookmarks(&holder, meeting_id).unwrap();
        assert_eq!(attached.len(), 1);
        assert_eq!(attached[0].id, bookmark.id);
        assert_eq!(attached[0].at_ms, 450);

        // Non-meeting, idle, and missing-path cases fail before touching SQLite.
        let dictation = Mutex::new(Some(CaptureMode::Dictation));
        assert_eq!(
            add_recording_bookmark_in(
                &dictation,
                path.as_ref(),
                |mode| mode.is_meeting(),
                || panic!("open_connection must not be called for dictation"),
                10,
                "ignored",
            )
            .unwrap_err(),
            "No meeting is recording"
        );
        let idle: Mutex<Option<CaptureMode>> = Mutex::new(None);
        assert_eq!(
            add_recording_bookmark_in(
                &idle,
                path.as_ref(),
                |mode| mode.is_meeting(),
                || panic!("open_connection must not be called when idle"),
                10,
                "ignored",
            )
            .unwrap_err(),
            "No meeting is recording"
        );
        let active = Mutex::new(Some(CaptureMode::InPerson));
        let no_path: Mutex<Option<String>> = Mutex::new(None);
        assert_eq!(
            add_recording_bookmark_in(
                &active,
                &no_path,
                |mode| mode.is_meeting(),
                || panic!("open_connection must not be called without a recording path"),
                10,
                "ignored",
            )
            .unwrap_err(),
            "Recording path unavailable"
        );

        drop(holder);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
