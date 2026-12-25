use crate::app::error::{AppError, AppResult};
use crate::meetings::diarization::DiarizedTurn;
use crate::meetings::meeting_summary::ActionItem;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use super::persist::{delete_meeting_internal, read_meeting_header, read_turn, SPEAKER_COUNT_SQL, TURN_COLUMNS};
use super::schema::open_connection;
use super::vault::{drop_missing_clips, file_exists, rename_speakers_internal, speaker_merges, SpeakerMergeRecord};

// ── Data Transfer Objects ───────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingSummaryRecord {
    pub id: i64,
    pub session_id: String,
    pub title: String,
    pub platform: String,
    pub app_name: String,
    pub url: String,
    pub created_at: String,
    pub duration_ms: i64,
    pub category: String,
    pub speaker_count: i64,
    pub snippet_preview: String,
    pub action_item_count: usize,
    pub has_audio: bool,
    /// Had a recording whose file is now gone.
    #[serde(default)]
    pub audio_missing: bool,
    /// With a search: where the words were first said, and the words around them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_speaker: Option<String>,
    /// Archived: kept, but shown only in the Archived view.
    #[serde(default)]
    pub archived: bool,
    /// The computer that recorded it (sync folder device id); None = this computer.
    #[serde(default)]
    pub origin_device: Option<String>,
}

/// About 50 characters either side of the first case-insensitive match.
pub(crate) fn match_excerpt(text: &str, needle: &str) -> String {
    let lower = text.to_lowercase();
    let needle = needle.to_lowercase();
    let chars: Vec<char> = text.chars().collect();
    let Some(byte) = lower.find(&needle) else {
        return chars.iter().take(110).collect();
    };
    // Lower-casing can change length for a few letters; never index past the text.
    let at = lower[..byte].chars().count().min(chars.len());
    let start = at.saturating_sub(50);
    let end = (at + needle.chars().count() + 50).min(chars.len());
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        chars[start..end].iter().collect::<String>().trim(),
        if end < chars.len() { "…" } else { "" }
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingDetailRecord {
    #[serde(default)]
    pub word_timings: Vec<super::super::align::TurnWordTiming>,
    #[serde(default)]
    pub transcription_model: Option<String>,
    #[serde(default)]
    pub turn_ids: Vec<i64>,
    pub id: i64,
    pub session_id: String,
    pub title: String,
    pub platform: String,
    pub app_name: String,
    pub url: String,
    pub created_at: String,
    pub duration_ms: i64,
    pub audio_path: Option<String>,
    pub transcript_raw: String,
    pub summary: Vec<String>,
    pub action_items: Vec<ActionItem>,
    pub category: String,
    pub speaker_count: i64,
    pub turns: Vec<DiarizedTurn>,
    #[serde(default)]
    pub recording_sources: Vec<crate::meetings::recording_import::RecordingSource>,
    /// The meeting has an audio path but the file is gone (deleted or moved).
    /// The transcript is still complete.
    #[serde(default)]
    pub audio_missing: bool,
    /// Speaker clips that are gone; they are left out of `turns`.
    #[serde(default)]
    pub clips_missing: usize,
    /// Speaker merges the user can undo, newest first.
    #[serde(default)]
    pub merges: Vec<SpeakerMergeRecord>,
    /// The computer that recorded it (sync folder device id); None = this computer.
    #[serde(default)]
    pub origin_device: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformCount {
    pub platform: String,
    /// Meetings in the library, not counting archived ones.
    pub count: i64,
    pub archived: i64,
    /// How long those in the library last in all.
    pub total_ms: i64,
}

pub(crate) fn platform_counts(conn: &rusqlite::Connection) -> AppResult<Vec<PlatformCount>> {
    let mut stmt = conn
        .prepare(
            "SELECT platform, SUM(COALESCE(archived, 0) = 0), SUM(COALESCE(archived, 0) != 0), \
             SUM(CASE WHEN COALESCE(archived, 0) = 0 THEN duration_ms ELSE 0 END) \
             FROM meetings GROUP BY platform ORDER BY COUNT(*) DESC",
        )
        .map_err(|e| format!("Failed to prepare platform counts query: {}", e))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(PlatformCount {
                platform: row.get(0)?,
                count: row.get(1)?,
                archived: row.get(2)?,
                total_ms: row.get(3)?,
            })
        })
        .map_err(|e| format!("Failed to execute query: {}", e))?;
    Ok(rows.flatten().collect())
}

// ── Tauri Commands ──────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_meeting_platform_counts() -> AppResult<Vec<PlatformCount>> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        platform_counts(&conn)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

#[tauri::command]
pub async fn list_meetings(
    search: Option<String>,
    category: Option<String>,
    platform: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
    archived: Option<bool>,
) -> AppResult<Vec<MeetingSummaryRecord>> {
    tauri::async_runtime::spawn_blocking(move || {
        let filter = MeetingFilter {
            search,
            category,
            platform,
            archived: Some(archived.unwrap_or(false)),
        };
        list_meetings_where(&open_connection()?, filter, limit, offset)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Every meeting, archived or not, matching the search and filters.
#[cfg(test)]
pub(crate) fn list_meetings_in(
    conn: &Connection,
    search: Option<String>,
    category: Option<String>,
    platform: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> AppResult<Vec<MeetingSummaryRecord>> {
    list_meetings_where(
        conn,
        MeetingFilter {
            search,
            category,
            platform,
            archived: None,
        },
        limit,
        offset,
    )
}

/// What the meeting list shows. `archived`: Some(false) = the main list,
/// Some(true) = the Archived view, None = both.
pub(crate) struct MeetingFilter {
    pub search: Option<String>,
    pub category: Option<String>,
    pub platform: Option<String>,
    pub archived: Option<bool>,
}

pub(crate) fn list_meetings_where(
    conn: &Connection,
    filter: MeetingFilter,
    limit: Option<u32>,
    offset: Option<u32>,
) -> AppResult<Vec<MeetingSummaryRecord>> {
    let MeetingFilter {
        search,
        category,
        platform,
        archived,
    } = filter;
    let limit_val = limit.unwrap_or(50) as i64;
    let offset_val = offset.unwrap_or(0) as i64;
    let category = category.filter(|cat| !cat.trim().is_empty() && cat.to_lowercase() != "all");
    let platform = platform
        .filter(|plat| !plat.trim().is_empty() && plat.to_lowercase() != "all")
        .map(|plat| plat.trim().to_string());
    let pattern = search.as_ref().and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| crate::library::commands::library::literal_pattern(trimmed))
    });
    let archived_flag = archived.map(|value| value as i64);

    let query = format!("SELECT id, session_id, title, platform, app_name, url, created_at, duration_ms, category, {SPEAKER_COUNT_SQL}, substr(transcript_raw, 1, 141), action_items, audio_path, origin_device, archived FROM meetings \
        WHERE (?1 IS NULL OR archived = ?1) \
          AND (?2 IS NULL OR category = ?2) \
          AND (?3 IS NULL OR LOWER(platform) = LOWER(?3)) \
          AND (?4 IS NULL OR title LIKE ?4 ESCAPE '\\' OR transcript_raw LIKE ?4 ESCAPE '\\' OR EXISTS (SELECT 1 FROM meeting_tags WHERE meeting_tags.meeting_id = meetings.id AND tag LIKE ?4 ESCAPE '\\')) \
        ORDER BY created_at DESC, id DESC LIMIT ?5 OFFSET ?6");

    let mut stmt = conn
        .prepare(&query)
        .map_err(|e| format!("Failed to prepare query: {}", e))?;

    let rows = stmt
        .query_map(
            params![archived_flag, category, platform, pattern, limit_val, offset_val],
            |row| {
                let id: i64 = row.get(0)?;
                let session_id: String = row.get(1)?;
                let title: String = row.get(2)?;
                let platform: String = row.get(3)?;
                let app_name: String = row.get(4)?;
                let url: String = row.get(5)?;
                let created_at: String = row.get(6)?;
                let duration_ms: i64 = row.get(7)?;
                let cat: String = row.get(8)?;
                let speaker_count: i64 = row.get(9)?;
                let raw_text: String = row.get(10)?;
                let actions_raw: Option<String> = row.get(11)?;
                let audio_path: Option<String> = row.get(12)?;
                let origin_device: Option<String> = row.get(13)?;
                let archived = row.get::<_, i64>(14)? != 0;

                let action_count = actions_raw
                    .and_then(|a| serde_json::from_str::<Vec<ActionItem>>(&a).ok())
                    .map(|v| v.len())
                    .unwrap_or(0);

                // Cut on a character boundary (byte slicing panicked on accents/emoji).
                let preview = if raw_text.chars().count() > 140 {
                    format!("{}...", raw_text.chars().take(137).collect::<String>())
                } else {
                    raw_text
                };

                let has_audio = file_exists(&audio_path);
                let audio_missing = audio_path.is_some() && !has_audio;

                Ok(MeetingSummaryRecord {
                    id,
                    session_id,
                    title,
                    platform,
                    app_name,
                    url,
                    created_at,
                    duration_ms,
                    category: cat,
                    speaker_count,
                    snippet_preview: preview,
                    action_item_count: action_count,
                    has_audio,
                    audio_missing,
                    archived,
                    origin_device,
                    match_ms: None,
                    match_text: None,
                    match_speaker: None,
                })
            },
        )
        .map_err(|e| format!("Query failed: {}", e))?;

    let mut records = Vec::new();
    for rec in rows.flatten() {
        records.push(rec);
    }

    if let Some(needle) = search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // "100%" or "file_name" are text to find, not LIKE wildcards.
        let pattern = crate::library::commands::library::literal_pattern(needle);
        if let Ok(mut first) = conn.prepare("SELECT start_ms, speaker_name, text FROM meeting_turns WHERE meeting_id = ?1 AND text LIKE ?2 ESCAPE '\\' ORDER BY start_ms, id LIMIT 1") {
            for rec in &mut records {
                if let Ok((ms, speaker, text)) = first.query_row(params![rec.id, pattern], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                    rec.match_ms = Some(ms);
                    rec.match_text = Some(match_excerpt(&text, needle));
                    rec.match_speaker = Some(speaker);
                }
            }
        }
    }

    Ok(records)
}

#[tauri::command]
pub async fn get_meeting_detail(meeting_id: i64) -> AppResult<MeetingDetailRecord> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        if let Err(error) = super::super::voice_bank::label_known_speakers_in(&conn, Some(meeting_id)) {
            log::warn!("Could not refresh saved speaker identities: {error}");
        }

        let meeting = read_meeting_header(&conn, meeting_id).map_err(|e| match e {
            rusqlite::Error::SqliteFailure(_, _) => format!("Query error: {e}"),
            other => format!("Meeting not found: {other}"),
        })?;
        let summary = meeting
            .summary
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default();
        let action_items = meeting
            .action_items
            .and_then(|a| serde_json::from_str::<Vec<ActionItem>>(&a).ok())
            .unwrap_or_default();

        let mut turn_stmt = conn
            .prepare(&format!(
                "SELECT {TURN_COLUMNS} FROM meeting_turns WHERE meeting_id = ?1 ORDER BY start_ms ASC, id ASC"
            ))
            .map_err(|e| format!("Turn query error: {}", e))?;

        let turn_rows = turn_stmt
            .query_map(params![meeting_id], |row| {
                let turn = read_turn(row)?;
                let cand_vec: Vec<String> = turn
                    .candidate_snippets
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                Ok((
                    turn.id,
                    DiarizedTurn {
                        speaker_id: turn.speaker_id,
                        speaker_name: turn.speaker_name,
                        start_ms: turn.start_ms as u64,
                        end_ms: turn.end_ms as u64,
                        channel: turn.channel as u8,
                        text: turn.text,
                        snippet_path: turn.snippet_path,
                        candidate_snippets: cand_vec,
                        current_snippet_idx: turn.current_snippet_idx.max(0) as usize,
                    },
                ))
            })
            .map_err(|e| format!("Failed to read turns: {}", e))?;

        let mut turns = Vec::new();
        let mut turn_ids = Vec::new();
        let mut clips_missing = 0;
        for (id, mut turn) in turn_rows.flatten() {
            turn_ids.push(id);
            clips_missing += drop_missing_clips(
                &mut turn.snippet_path,
                &mut turn.candidate_snippets,
                Some(&mut turn.current_snippet_idx),
            );
            turns.push(turn);
        }
        let audio_missing = meeting.audio_path.is_some() && !file_exists(&meeting.audio_path);
        if audio_missing || clips_missing > 0 {
            log::info!(
                "[MEETINGS] Meeting #{}: audio missing={audio_missing}, {clips_missing} speaker clip(s) missing",
                meeting.id
            );
        }

        Ok(MeetingDetailRecord {
            origin_device: meeting.origin_device,
            word_timings: super::super::align::load_timings(&conn, meeting_id, meeting.audio_path.as_deref())?,
            turn_ids,
            transcription_model: meeting.transcription_model,
            id: meeting.id,
            session_id: meeting.session_id,
            title: meeting.title,
            platform: meeting.platform,
            app_name: meeting.app_name,
            url: meeting.url,
            created_at: meeting.created_at,
            duration_ms: meeting.duration_ms,
            audio_path: meeting.audio_path,
            transcript_raw: meeting.transcript_raw,
            summary,
            action_items,
            category: meeting.category,
            speaker_count: meeting.speaker_count,
            turns,
            recording_sources: meeting
                .recording_sources
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            audio_missing,
            clips_missing,
            merges: speaker_merges(&conn, meeting_id)?,
        })
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

#[tauri::command]
pub async fn update_meeting(
    meeting_id: i64,
    title: String,
    category: String,
    summary: Vec<String>,
    action_items: Vec<ActionItem>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        let sum_json = serde_json::to_string(&summary).unwrap_or_default();
        let act_json = serde_json::to_string(&action_items).unwrap_or_default();

        conn.execute(
            r#"
            UPDATE meetings
            SET title = ?1, category = ?2, summary = ?3, action_items = ?4, reviewed = 1
            WHERE id = ?5
            "#,
            params![title, category, sum_json, act_json, meeting_id],
        )
        .map_err(|e| format!("Failed to update meeting: {}", e))?;

        Ok(())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerRename {
    pub(super) speaker_id: String,
    pub(super) new_name: String,
}

/// Archives a meeting (hidden from the list, nothing deleted) or brings it back.
#[tauri::command]
pub async fn set_meeting_archived(meeting_id: i64, archived: bool) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || set_meeting_archived_in(&open_connection()?, meeting_id, archived))
        .await??;
    crate::library::meeting_sync::request_sync();
    Ok(())
}

pub(crate) fn set_meeting_archived_in(conn: &Connection, meeting_id: i64, archived: bool) -> AppResult<()> {
    let changed = conn.execute(
        "UPDATE meetings SET archived=?1 WHERE id=?2",
        params![archived as i64, meeting_id],
    )?;
    if changed != 1 {
        return Err("Meeting no longer exists".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn update_meeting_title(meeting_id: i64, title: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || update_meeting_title_in(&open_connection()?, meeting_id, &title))
        .await?
}

pub(crate) fn update_meeting_title_in(conn: &Connection, meeting_id: i64, title: &str) -> AppResult<()> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Meeting title cannot be empty".into());
    }
    let changed = conn.execute("UPDATE meetings SET title=?1 WHERE id=?2", params![title, meeting_id])?;
    if changed != 1 {
        return Err("Meeting no longer exists".into());
    }
    Ok(())
}

/// Save a completed meeting review as one database change. A failed speaker
/// rename or meeting update rolls back every edit in this review.
#[tauri::command]
pub async fn save_meeting_review(
    meeting_id: i64,
    title: String,
    category: String,
    summary: Vec<String>,
    action_items: Vec<ActionItem>,
    speaker_renames: Vec<SpeakerRename>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        save_meeting_review_internal(
            &conn,
            meeting_id,
            &title,
            &category,
            &summary,
            &action_items,
            &speaker_renames,
        )?;
        if !speaker_renames.is_empty() {
            if let Err(error) = super::super::voice_bank::label_known_speakers_in(&conn, Some(meeting_id)) {
                log::warn!("Could not refresh this meeting's speaker identities: {error}");
            }
        }
        Ok::<_, String>(!speaker_renames.is_empty())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
    .map(|renamed| {
        if renamed {
            super::super::voice_bank::relabel_all_meetings_in_background();
        }
    })
    .map_err(AppError::from)
}

pub(crate) fn save_meeting_review_internal(
    conn: &Connection,
    meeting_id: i64,
    title: &str,
    category: &str,
    summary: &[String],
    action_items: &[ActionItem],
    speaker_renames: &[SpeakerRename],
) -> AppResult<()> {
    let sum_json = serde_json::to_string(summary)?;
    let act_json = serde_json::to_string(action_items)?;
    let tx = conn.unchecked_transaction()?;
    let changed = tx.execute(
        "UPDATE meetings SET title = ?1, category = ?2, summary = ?3, action_items = ?4, reviewed = 1 WHERE id = ?5",
        params![title, category, sum_json, act_json, meeting_id],
    ).map_err(|e| format!("Failed to update meeting: {}", e))?;
    if changed == 0 {
        return Err("Meeting no longer exists".into());
    }
    // After the notes are saved, so that the new names reach them too.
    if !speaker_renames.is_empty() {
        let renames: Vec<(&str, &str)> = speaker_renames
            .iter()
            .map(|r| (r.speaker_id.as_str(), r.new_name.as_str()))
            .collect();
        rename_speakers_internal(&tx, meeting_id, &renames, true)?;
    }
    tx.commit()
        .map_err(|e| format!("Failed to save meeting review: {}", e))
        .map_err(AppError::from)
}

/// Moves a meeting imported from one recording to Files (for an import made in
/// Meetings by mistake): its transcript becomes a Files entry for the original
/// file, then the meeting and its copies are removed. The original recording is
/// untouched. Recorded calls have no original outside the app, so they cannot move.
#[tauri::command]
pub async fn move_meeting_to_files(meeting_id: i64) -> AppResult<i64> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        move_meeting_to_files_internal(&conn, meeting_id)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

pub(crate) fn move_meeting_to_files_internal(conn: &Connection, meeting_id: i64) -> AppResult<i64> {
    let meeting = read_meeting_header(conn, meeting_id).map_err(|_| "Meeting no longer exists".to_string())?;
    let (title, created_at, duration_ms, transcript, model, sources) = (
        meeting.title,
        meeting.created_at,
        meeting.duration_ms,
        meeting.transcript_raw,
        meeting.transcription_model,
        meeting.recording_sources,
    );
    let sources: Vec<crate::meetings::recording_import::RecordingSource> = sources
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| format!("Invalid recording sources: {e}"))?
        .unwrap_or_default();
    let [source] = sources.as_slice() else {
        return Err("Only a meeting imported from one recording can move to Files".into());
    };
    if !std::path::Path::new(&source.path).is_file() {
        return Err(format!(
            "The original recording is no longer at {}; the meeting was kept",
            source.path
        )
        .into());
    }
    let engine =
        super::super::meeting_import::engine_for_model(model.as_deref(), crate::app::types::ASREngine::Whisper).id();
    let file_id = crate::library::commands::history::save_file_transcript_from_meeting(
        conn,
        crate::library::commands::history::NewHistoryRow {
            created_at: &created_at,
            transcript: &transcript,
            engine,
            duration_ms: Some(duration_ms),
            model_id: model.as_deref(),
            source_path: Some(&source.path),
            ..Default::default()
        },
        &title,
    )?;
    if let Err(error) = delete_meeting_internal(conn, meeting_id) {
        let _ = conn.execute("DELETE FROM transcriptions WHERE id = ?1", params![file_id]);
        return Err(format!("Could not remove the meeting: {error}. Nothing was moved.").into());
    }
    Ok(file_id)
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateKind {
    IdenticalRecording,
    MatchingTranscript,
}

impl PartialEq<&str> for DuplicateKind {
    fn eq(&self, other: &&str) -> bool {
        matches!(
            (self, *other),
            (Self::IdenticalRecording, "identical_recording") | (Self::MatchingTranscript, "matching_transcript")
        )
    }
}

#[derive(Debug, Serialize)]
pub struct DuplicateMeetingGroup {
    pub kind: DuplicateKind,
    pub meeting_ids: Vec<i64>,
}
#[derive(Debug, Serialize)]
pub struct MeetingDuplicateReport {
    pub groups: Vec<DuplicateMeetingGroup>,
    pub checked_meetings: usize,
    pub unavailable_audio: usize,
}

/// Read-only: identical stored recordings are certain; matching substantial
/// transcripts are only candidates (different encodings or repeated content).
#[tauri::command]
pub async fn check_duplicate_meetings() -> AppResult<MeetingDuplicateReport> {
    tauri::async_runtime::spawn_blocking(|| duplicate_meetings_in(&open_connection()?))
        .await
        .map_err(|e| format!("Duplicate check failed: {e}"))?
}

pub(crate) fn duplicate_meetings_in(conn: &Connection) -> AppResult<MeetingDuplicateReport> {
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeMap, io::Read};
    let records = {
        let mut statement =
            conn.prepare("SELECT id, audio_path, transcript_raw, duration_ms FROM meetings ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut audio_groups = BTreeMap::<String, Vec<i64>>::new();
    let mut text_groups = BTreeMap::<String, Vec<(i64, i64)>>::new();
    let mut unavailable_audio = 0;
    for (id, path, transcript, duration) in &records {
        if let Some(path) = path {
            let hash = (|| -> std::io::Result<String> {
                let mut file = std::fs::File::open(path)?;
                let before = file.metadata()?;
                let mut hash = Sha256::new();
                let mut buffer = [0u8; 64 * 1024];
                loop {
                    let n = file.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buffer[..n]);
                }
                let after = file.metadata()?;
                if before.len() != after.len() || before.modified()? != after.modified()? || after.len() == 0 {
                    return Err(std::io::Error::other("Recording changed or is empty"));
                }
                Ok(hex::encode(hash.finalize()))
            })();
            match hash {
                Ok(key) => audio_groups.entry(key).or_default().push(*id),
                Err(_) => unavailable_audio += 1,
            }
        } else {
            unavailable_audio += 1;
        }
        let normalized = transcript
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if normalized.chars().count() >= 80 {
            text_groups
                .entry(hex::encode(Sha256::digest(normalized.as_bytes())))
                .or_default()
                .push((*id, *duration));
        }
    }
    let mut groups: Vec<_> = audio_groups
        .into_values()
        .filter(|ids| ids.len() > 1)
        .map(|meeting_ids| DuplicateMeetingGroup {
            kind: DuplicateKind::IdenticalRecording,
            meeting_ids,
        })
        .collect();
    for candidates in text_groups.into_values() {
        // Require duration agreement as well as text; exact audio groups already
        // cover the strongest match and should not be shown twice.
        let mut remaining = candidates;
        while let Some((id, duration)) = remaining.pop() {
            let mut ids = vec![id];
            remaining.retain(|(other, time)| {
                if (time - duration).abs() <= (duration.abs() / 100).max(1000) {
                    ids.push(*other);
                    false
                } else {
                    true
                }
            });
            if ids.len() > 1
                && !groups
                    .iter()
                    .any(|group| ids.iter().all(|id| group.meeting_ids.contains(id)))
            {
                ids.sort_unstable();
                groups.push(DuplicateMeetingGroup {
                    kind: DuplicateKind::MatchingTranscript,
                    meeting_ids: ids,
                });
            }
        }
    }
    Ok(MeetingDuplicateReport {
        groups,
        checked_meetings: records.len(),
        unavailable_audio,
    })
}

#[tauri::command]
pub async fn get_meeting_tags(meeting_id: i64) -> AppResult<Vec<String>> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        let mut statement =
            conn.prepare("SELECT tag FROM meeting_tags WHERE meeting_id=?1 ORDER BY tag COLLATE NOCASE")?;
        let rows = statement.query_map([meeting_id], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
    })
    .await?
}

pub(crate) fn save_tags_in(conn: &Connection, meeting_id: i64, tags: Vec<String>) -> AppResult<Vec<String>> {
    let mut normalized = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for tag in tags {
        let tag = tag.split_whitespace().collect::<Vec<_>>().join(" ");
        if tag.is_empty() {
            continue;
        }
        if tag.chars().count() > 40 || tag.contains(',') || tag.chars().any(char::is_control) {
            return Err("Tags must be at most 40 characters, without commas or control characters".into());
        }
        if seen.insert(tag.to_lowercase()) {
            normalized.push(tag);
        }
    }
    if normalized.len() > 10 {
        return Err("Use at most 10 tags per meeting".into());
    }
    let tx = conn.unchecked_transaction()?;
    let exists = tx.query_row("SELECT COUNT(*) FROM meetings WHERE id=?1", [meeting_id], |row| {
        row.get::<_, i64>(0)
    })?;
    if exists == 0 {
        return Err("Meeting no longer exists".into());
    }
    tx.execute("DELETE FROM meeting_tags WHERE meeting_id=?1", [meeting_id])?;
    for tag in &normalized {
        tx.execute(
            "INSERT INTO meeting_tags(meeting_id,tag) VALUES (?1,?2)",
            params![meeting_id, tag],
        )?;
    }
    tx.commit()?;
    Ok(normalized)
}

#[tauri::command]
pub async fn set_meeting_tags(meeting_id: i64, tags: Vec<String>) -> AppResult<Vec<String>> {
    tauri::async_runtime::spawn_blocking(move || save_tags_in(&open_connection()?, meeting_id, tags)).await?
}
