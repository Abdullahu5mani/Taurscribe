//! Adding a meeting from a transcript made elsewhere (Otter.ai, Zoom, Teams,
//! Google Meet exports, or pasted text). There is no audio: the meeting is
//! its turns, summary and action items. The file is read here because the
//! webview has no file-system access.
use crate::app::error::AppResult;
use crate::meetings::transcript_import::{parse_transcript, speaker_names, ParsedTranscript};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;
use tauri::{AppHandle, Emitter};

pub const PLATFORM: &str = "Imported transcript";
const DEFAULT_TITLE: &str = "Imported meeting";
/// Far past any meeting transcript; stops a wrong pick (a video) being read whole.
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// What a transcript holds, shown before it is imported.
#[derive(Debug, Serialize, PartialEq)]
pub struct TranscriptPreview {
    pub format: &'static str,
    pub speakers: Vec<String>,
    pub turns: usize,
    pub words: usize,
    pub duration_ms: u64,
    /// The file's name without its extension, for the title.
    pub file_name: Option<String>,
    /// When the meeting probably began (RFC 3339): the file's modification
    /// time less the transcript's length.
    pub started_at: Option<String>,
}

/// The text of a transcript file. Teams and some Windows tools write UTF-16.
pub(crate) fn read_transcript_file(path: &Path) -> AppResult<String> {
    use std::io::Read;
    let could_not = |e: std::io::Error| format!("Could not read {}: {e}", path.display());
    let file = std::fs::File::open(path).map_err(could_not)?;
    // A pipe or a device (/dev/zero) would never end or never fit.
    let meta = file.metadata().map_err(could_not)?;
    if !meta.is_file() {
        return Err("That isn't a transcript file. Choose a .txt, .vtt or .srt file.".into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(TOO_LARGE.into());
    }
    // Read no more than the limit, even if the file grows while it's read.
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(could_not)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(TOO_LARGE.into());
    }
    decode_text(&bytes)
}

const TOO_LARGE: &str = "That file is too large to be a transcript (over 20 MB)";

fn decode_text(bytes: &[u8]) -> AppResult<String> {
    let utf16 = |little: bool| {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| {
                if little {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let text = match bytes {
        [0xFF, 0xFE, ..] => utf16(true),
        [0xFE, 0xFF, ..] => utf16(false),
        [b'P', b'K', 3, 4, ..] => {
            return Err(
                "Word and other document files can't be read. Save or export the transcript as .txt, .vtt or .srt."
                    .into(),
            )
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    if text.contains('\0') {
        return Err("That file isn't a text transcript. Choose a .txt, .vtt or .srt file.".into());
    }
    Ok(text)
}

/// The pasted text, or else the file's.
fn source_text(text: Option<String>, path: Option<&str>) -> AppResult<String> {
    match (text.filter(|t| !t.trim().is_empty()), path) {
        (Some(text), _) if text.len() as u64 > MAX_FILE_BYTES => {
            Err("That's too much text to be a transcript (over 20 MB)".into())
        }
        (Some(text), _) => Ok(text),
        (None, Some(path)) => read_transcript_file(Path::new(path)),
        (None, None) => Err("Paste a transcript or choose a transcript file".into()),
    }
}

fn file_stem(path: Option<&str>) -> Option<String> {
    path.and_then(|p| Path::new(p).file_stem())
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn preview(parsed: &ParsedTranscript, path: Option<&str>) -> TranscriptPreview {
    TranscriptPreview {
        format: parsed.format.label(),
        speakers: speaker_names(&parsed.turns),
        turns: parsed.turns.len(),
        words: parsed.turns.iter().map(|t| t.text.split_whitespace().count()).sum(),
        duration_ms: parsed.duration_ms,
        file_name: file_stem(path),
        started_at: path
            .map(|p| super::meetings::recording_started(Path::new(p), parsed.duration_ms as i64).to_rfc3339()),
    }
}

/// Saves a parsed transcript as a meeting with no audio; returns its id.
pub(crate) fn save_transcript_meeting(
    conn: &Connection,
    parsed: &ParsedTranscript,
    title: &str,
    started_at: Option<DateTime<Utc>>,
) -> AppResult<i64> {
    let transcript = parsed
        .turns
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    super::meetings::insert_meeting(
        conn,
        &super::meetings::NewMeeting {
            title,
            platform: PLATFORM,
            app_name: "Taurscribe",
            duration_ms: parsed.duration_ms as i64,
            audio_path: None,
            transcript_raw: &transcript,
            turns: &parsed.turns,
            started_at,
            ..Default::default()
        },
    )
}

fn parse_started_at(value: Option<&str>) -> AppResult<Option<DateTime<Utc>>> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| {
            DateTime::parse_from_rfc3339(v)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| format!("\"{v}\" isn't a valid date and time").into())
        })
        .transpose()
}

/// Reads a pasted transcript or a transcript file and says what was found.
#[tauri::command]
pub async fn preview_meeting_transcript(text: Option<String>, path: Option<String>) -> AppResult<TranscriptPreview> {
    tauri::async_runtime::spawn_blocking(move || {
        let parsed = parse_transcript(&source_text(text, path.as_deref())?)?;
        Ok(preview(&parsed, path.as_deref()))
    })
    .await
    .map_err(|e| format!("Reading the transcript failed: {e}"))?
}

/// Saves a transcript as a new meeting; returns its id. Pasted `text` wins
/// over `path`. The title defaults to the file's name; the start time to the
/// file's (less the meeting's length), or now for pasted text.
#[tauri::command]
pub async fn import_meeting_transcript(
    app: AppHandle,
    text: Option<String>,
    path: Option<String>,
    title: Option<String>,
    started_at: Option<String>,
) -> AppResult<i64> {
    if crate::library::storage::move_in_progress() {
        return Err("Wait for the storage folder move to finish".into());
    }
    let started_at = parse_started_at(started_at.as_deref())?;
    let id = tauri::async_runtime::spawn_blocking(move || {
        let parsed = parse_transcript(&source_text(text, path.as_deref())?)?;
        let title = title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .or_else(|| file_stem(path.as_deref()))
            .unwrap_or_else(|| DEFAULT_TITLE.to_string());
        let started_at = started_at.or_else(|| {
            path.as_deref()
                .map(|p| super::meetings::recording_started(Path::new(p), parsed.duration_ms as i64))
        });
        let conn = super::meetings::open_connection()?;
        save_transcript_meeting(&conn, &parsed, &title, started_at)
    })
    .await
    .map_err(|e| format!("Importing the transcript failed: {e}"))??;
    crate::library::meeting_sync::request_sync();
    // The meetings list reloads on this, as after a recording import.
    let _ = app.emit(
        crate::app::events::MEETING_PROCESSING_COMPLETE,
        serde_json::json!({"meeting_id": id, "imported": true}),
    );
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_a_meeting_without_audio() {
        let conn = crate::app::test_support::meetings_db();
        let parsed =
            parse_transcript("Alice: We will ship on Friday.\nBob: I'll send the notes to Priya.\nAlice: Thanks.\n")
                .unwrap();
        let start = DateTime::parse_from_rfc3339("2026-12-01T15:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let id = save_transcript_meeting(&conn, &parsed, "Planning", Some(start)).unwrap();
        let (title, platform, created, audio, speakers, duration, raw): (String, String, String, Option<String>, i64, i64, String) = conn
            .query_row(
                "SELECT title, platform, created_at, audio_path, speaker_count, duration_ms, transcript_raw FROM meetings WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .unwrap();
        assert_eq!((title.as_str(), platform.as_str()), ("Planning", PLATFORM));
        assert!(created.starts_with("2026-12-01T15:00:00"), "{created}");
        assert_eq!(audio, None);
        assert_eq!(speakers, 2);
        assert_eq!(duration as u64, parsed.duration_ms);
        assert!(raw.starts_with("We will ship on Friday."));
        let turns: i64 = conn
            .query_row("SELECT COUNT(*) FROM meeting_turns WHERE meeting_id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(turns, 3);
    }

    #[test]
    fn decodes_utf16_and_refuses_binary_files() {
        let mut le = vec![0xFF, 0xFE];
        le.extend("Ann: hi".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_text(&le).unwrap(), "Ann: hi");
        let mut be = vec![0xFE, 0xFF];
        be.extend("Ann: hi".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(decode_text(&be).unwrap(), "Ann: hi");
        assert!(decode_text(b"PK\x03\x04rest").unwrap_err().to_string().contains(".txt"));
        assert!(decode_text(b"\x00\x01\x02").is_err());
        assert_eq!(decode_text("caf\u{e9}".as_bytes()).unwrap(), "caf\u{e9}");
    }

    #[test]
    fn pasted_text_wins_and_titles_come_from_the_file_name() {
        assert_eq!(
            source_text(Some("Ann: hi".into()), Some("/nope.txt")).unwrap(),
            "Ann: hi"
        );
        assert!(source_text(Some("  ".into()), None).is_err());
        assert_eq!(
            file_stem(Some("/x/Weekly sync 2026-12-01.vtt")).as_deref(),
            Some("Weekly sync 2026-12-01")
        );
        assert!(parse_started_at(Some("yesterday")).is_err());
        assert_eq!(parse_started_at(Some("")).unwrap(), None);
        assert!(parse_started_at(Some("2026-12-01T10:00:00-05:00")).unwrap().is_some());
    }

    #[test]
    fn previews_a_file() {
        let dir = std::env::temp_dir().join(format!("ts-transcript-import-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Team call.vtt");
        std::fs::write(
            &path,
            "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\n<v Ann>Hello\n\n00:00:02.000 --> 00:00:04.000\n<v Ben>Hi Ann\n",
        )
        .unwrap();
        let path = path.to_string_lossy().to_string();
        let parsed = parse_transcript(&source_text(None, Some(&path)).unwrap()).unwrap();
        let shown = preview(&parsed, Some(&path));
        assert_eq!(shown.format, "WebVTT captions");
        assert_eq!(shown.speakers, vec!["Ann", "Ben"]);
        assert_eq!((shown.turns, shown.words, shown.duration_ms), (2, 3, 4_000));
        assert_eq!(shown.file_name.as_deref(), Some("Team call"));
        assert!(shown.started_at.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
