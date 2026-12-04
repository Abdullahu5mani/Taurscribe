use crate::diarization::DiarizedTurn;
use crate::error::{AppError, AppResult};
use crate::meeting_summary::extract_summary_metadata;
use chrono::Utc;
use rusqlite::{params, Connection};

use super::schema::open_connection;
use super::vault::{record_vault_appearance, recount_speakers, speaker_model_installed};

pub(super) const TURN_COLUMNS: &str = "id, speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path, candidate_snippets, COALESCE(current_snippet_idx, 0)";

pub(super) struct TurnRow {
    pub id: i64,
    pub speaker_id: String,
    pub speaker_name: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub channel: i64,
    pub text: String,
    pub snippet_path: Option<String>,
    pub candidate_snippets: Option<String>,
    pub current_snippet_idx: i64,
}

pub(super) fn read_turn(row: &rusqlite::Row<'_>) -> rusqlite::Result<TurnRow> {
    Ok(TurnRow {
        id: row.get(0)?,
        speaker_id: row.get(1)?,
        speaker_name: row.get(2)?,
        start_ms: row.get(3)?,
        end_ms: row.get(4)?,
        channel: row.get(5)?,
        text: row.get(6)?,
        snippet_path: row.get(7)?,
        candidate_snippets: row.get(8)?,
        current_snippet_idx: row.get(9)?,
    })
}

pub(super) struct MeetingHeader {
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
    pub summary: Option<String>,
    pub action_items: Option<String>,
    pub category: String,
    pub speaker_count: i64,
    pub transcription_model: Option<String>,
    pub recording_sources: Option<String>,
    pub reviewed: bool,
    pub origin_device: Option<String>,
}

pub(super) fn read_meeting_header(conn: &Connection, meeting_id: i64) -> rusqlite::Result<MeetingHeader> {
    let mut header = conn.query_row(
        "SELECT id, session_id, title, platform, app_name, url, created_at, \
                duration_ms, audio_path, transcript_raw, summary, action_items, \
                category, speaker_count, transcription_model, recording_sources, reviewed \
         FROM meetings WHERE id = ?1",
        params![meeting_id],
        |row| {
            Ok(MeetingHeader {
                id: row.get(0)?,
                session_id: row.get(1)?,
                title: row.get(2)?,
                platform: row.get(3)?,
                app_name: row.get(4)?,
                url: row.get(5)?,
                created_at: row.get(6)?,
                duration_ms: row.get(7)?,
                audio_path: row.get(8)?,
                transcript_raw: row.get(9)?,
                summary: row.get(10)?,
                action_items: row.get(11)?,
                category: row.get(12)?,
                speaker_count: row.get(13)?,
                transcription_model: row.get(14)?,
                recording_sources: row.get(15)?,
                reviewed: row.get(16)?,
                origin_device: None,
            })
        },
    )?;
    header.origin_device = conn
        .query_row(
            "SELECT origin_device FROM meetings WHERE id = ?1",
            [meeting_id],
            |row| row.get(0),
        )
        .unwrap_or(None);
    Ok(header)
}

enum ClearChild {
    Turns(rusqlite::Error),
    Merges(rusqlite::Error),
}

fn clear_meeting_children(tx: &Connection, meeting_id: i64) -> Result<(), ClearChild> {
    tx.execute("DELETE FROM meeting_turns WHERE meeting_id = ?1", params![meeting_id])
        .map_err(ClearChild::Turns)?;
    tx.execute(
        "DELETE FROM meeting_speaker_merges WHERE meeting_id = ?1",
        params![meeting_id],
    )
    .map_err(ClearChild::Merges)?;
    Ok(())
}

// ── Meeting Insertion & Turn Processing ────────────────────────────────────

pub(crate) fn insert_turns(tx: &Connection, meeting_id: i64, turns: &[DiarizedTurn]) -> AppResult<()> {
    for t in turns {
        let cand_json = serde_json::to_string(&t.candidate_snippets).unwrap_or_default();
        tx.execute(
            r#"
            INSERT INTO meeting_turns (
                meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path,
                candidate_snippets, current_snippet_idx
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                meeting_id,
                t.speaker_id,
                t.speaker_name,
                t.start_ms as i64,
                t.end_ms as i64,
                t.channel as i64,
                t.text,
                t.snippet_path,
                cand_json,
                t.current_snippet_idx as i64,
            ],
        )
        .map_err(|e| format!("Failed to insert turn: {}", e))?;
    }
    Ok(())
}

/// Vault: only callers the diarizer linked to an enrolled person (their turns
/// carry that person's vault id) update the vault, once per meeting. People in
/// `already_counted` were counted for this meeting before (a continued call).
fn record_vault_appearances(
    tx: &Connection,
    meeting_id: i64,
    turns: &[DiarizedTurn],
    already_counted: &std::collections::HashSet<String>,
) -> AppResult<()> {
    let mut seen = std::collections::HashSet::new();
    for t in turns.iter().filter(|t| t.channel == 1 && speaker_model_installed()) {
        if already_counted.contains(&t.speaker_id) || !seen.insert(t.speaker_id.clone()) {
            continue;
        }
        let enrolled: bool = tx
            .query_row(
                "SELECT 1 FROM speaker_vault WHERE id = ?1",
                params![t.speaker_id],
                |_| Ok(true),
            )
            .unwrap_or(false);
        if enrolled {
            let cand_json = serde_json::to_string(&t.candidate_snippets).ok();
            record_vault_appearance(
                tx,
                &t.speaker_id,
                t.snippet_path.as_deref(),
                cand_json.as_deref(),
                Some(meeting_id),
                true,
            )?;
        }
    }
    Ok(())
}

/// A saved meeting's turns as (speaker_id, speaker_name, start_ms, end_ms, channel,
/// snippet_path, candidate_snippets JSON).
pub type StoredTurn = (String, String, i64, i64, i64, Option<String>, Option<String>);

pub fn stored_turns(conn: &Connection, meeting_id: i64) -> AppResult<Vec<StoredTurn>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TURN_COLUMNS} FROM meeting_turns WHERE meeting_id = ?1 ORDER BY start_ms"
    ))?;
    let turns = stmt
        .query_map(params![meeting_id], read_turn)?
        .map(|row| {
            row.map(|turn| {
                (
                    turn.speaker_id,
                    turn.speaker_name,
                    turn.start_ms,
                    turn.end_ms,
                    turn.channel,
                    turn.snippet_path,
                    turn.candidate_snippets,
                )
            })
        })
        .collect::<rusqlite::Result<_>>()?;
    Ok(turns)
}

/// Replaces a meeting's recording with a longer one that continues it (the user
/// stopped and restarted recording the same call): new audio, duration,
/// transcript and turns; one more part. The old turns' clips and the old audio
/// file are deleted. Vault people already counted for this meeting are not
/// counted again.
pub fn replace_meeting_content(
    conn: &Connection,
    meeting_id: i64,
    duration_ms: i64,
    audio_path: Option<&str>,
    transcript_raw: &str,
    turns: &[DiarizedTurn],
) -> AppResult<()> {
    let vault_audio = retained_vault_audio(conn)?;
    let old_turns = stored_turns(conn, meeting_id)?;
    let opened = read_meeting_header(conn, meeting_id)
        .map_err(|e| format!("Meeting {meeting_id} not found: {e}"))?;
    let old_audio = opened.audio_path;
    let title = opened.title;

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Failed to begin meeting transaction: {}", e))?;
    let saved = read_meeting_header(&tx, meeting_id)
        .map_err(|e| format!("Failed to read meeting review: {e}"))?;
    let mut summary_output = extract_summary_metadata(turns, &title);
    let (reviewed, previous_duration, category, summary, actions) = (
        saved.reviewed,
        saved.duration_ms,
        saved.category,
        saved.summary,
        saved.action_items,
    );
    // Preserve accepted/user-edited actions independently of summary review state.
    summary_output.action_items = serde_json::from_str(actions.as_deref().unwrap_or("[]"))
        .map_err(|e| format!("Invalid saved meeting action items: {e}"))?;
    if reviewed {
        summary_output.category = category;
        summary_output.summary = serde_json::from_str(summary.as_deref().unwrap_or("[]"))
            .map_err(|e| format!("Invalid saved meeting summary: {e}"))?;
        // Only suggest notes from the appended recording. Re-extracting the old
        // speech would bring back deleted tasks or replace reviewed assignments.
        let appended: Vec<_> = turns
            .iter()
            .filter(|t| t.start_ms >= previous_duration.max(0) as u64)
            .cloned()
            .collect();
        if !appended.is_empty() {
            let additions = extract_summary_metadata(&appended, &title);
            for point in additions.summary {
                if !summary_output.summary.contains(&point) {
                    summary_output.summary.push(point);
                }
            }
        }
    }
    let mut speaker_ids: Vec<&str> = turns.iter().map(|t| t.speaker_id.as_str()).collect();
    speaker_ids.sort();
    speaker_ids.dedup();
    tx.execute(
        r#"
        UPDATE meetings SET duration_ms = ?2, audio_path = ?3, transcript_raw = ?4, summary = ?5,
            action_items = ?6, category = ?7, speaker_count = ?8, parts = parts + 1,
            -- New audio was just recorded for it: show it in the list again.
            archived = 0
        WHERE id = ?1
        "#,
        params![
            meeting_id,
            duration_ms,
            audio_path,
            transcript_raw,
            serde_json::to_string(&summary_output.summary).unwrap_or_default(),
            serde_json::to_string(&summary_output.action_items).unwrap_or_default(),
            summary_output.category,
            speaker_ids.len().max(1) as i64,
        ],
    )
    .map_err(|e| format!("Failed to update meeting: {}", e))?;
    // The old turns are gone, so their merges can no longer be undone.
    clear_meeting_children(&tx, meeting_id).map_err(|error| match error {
        ClearChild::Turns(e) => format!("Failed to clear meeting turns: {e}"),
        ClearChild::Merges(e) => format!("Failed to clear speaker merges: {e}"),
    })?;
    insert_turns(&tx, meeting_id, turns)?;
    super::super::meeting_actions::reanchor_actions(&tx, meeting_id, &mut summary_output.action_items)?;
    tx.execute(
        "UPDATE meetings SET action_items=?1 WHERE id=?2",
        params![serde_json::to_string(&summary_output.action_items)?, meeting_id],
    )?;
    let counted: std::collections::HashSet<String> = old_turns.iter().map(|t| t.0.clone()).collect();
    record_vault_appearances(&tx, meeting_id, turns, &counted)?;
    tx.commit().map_err(|e| format!("Failed to commit meeting: {}", e))?;

    // Files the old version used and neither the new one nor the vault uses.
    let mut keep: std::collections::HashSet<String> = turns
        .iter()
        .flat_map(|t| t.snippet_path.iter().chain(t.candidate_snippets.iter()).cloned())
        .collect();
    keep.extend(vault_audio);
    protect_voice_companions(&mut keep);
    for (_, _, _, _, _, snip, cands) in &old_turns {
        let mut paths: Vec<String> = cands
            .as_deref()
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        paths.extend(snip.clone());
        for p in paths.into_iter().filter(|p| !keep.contains(p)) {
            remove_unused_speaker_clip(&p, &keep);
        }
    }
    if let Some(old) = old_audio.filter(|a| Some(a.as_str()) != audio_path) {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// A finished meeting to save. `title`, `platform` and `transcript_raw` are
/// required in practice; the rest defaults to empty.
#[derive(Default, Clone, Copy)]
pub struct NewMeeting<'a> {
    pub title: &'a str,
    pub platform: &'a str,
    pub app_name: &'a str,
    pub url: &'a str,
    pub duration_ms: i64,
    pub audio_path: Option<&'a str>,
    pub transcript_raw: &'a str,
    pub turns: &'a [DiarizedTurn],
    /// An import's original recordings, in timeline order.
    pub sources: &'a [crate::recording_import::RecordingSource],
    /// When the recording began, for a meeting without import sources.
    /// Unset means now.
    pub started_at: Option<chrono::DateTime<Utc>>,
    /// Stored as the meeting's session id. Unset generates a new `call_…` id.
    pub session_id: Option<&'a str>,
}

/// When a recording began: the file was last written as it ended, so its
/// modification time less its length. Now less its length if the time can't be read.
pub fn recording_started(path: &std::path::Path, duration_ms: i64) -> chrono::DateTime<Utc> {
    let ended: chrono::DateTime<Utc> = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(Into::into)
        .unwrap_or_else(|_| Utc::now());
    ended - chrono::Duration::milliseconds(duration_ms.max(0))
}

/// Saves the meeting, its turns and sources in one transaction; returns its id.
pub fn insert_meeting(conn: &Connection, meeting: &NewMeeting) -> AppResult<i64> {
    let NewMeeting {
        title,
        platform,
        app_name,
        url,
        duration_ms,
        audio_path,
        transcript_raw,
        turns,
        sources,
        started_at,
        session_id,
    } = *meeting;
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Failed to begin meeting transaction: {}", e))?;
    // Random suffix: two meetings saved within the same millisecond must not collide.
    let session_id = session_id.map(str::to_string).unwrap_or_else(|| {
        format!(
            "call_{}_{}_{:06x}",
            Utc::now().timestamp_millis(),
            std::process::id(),
            rand::random::<u32>() & 0xff_ffff
        )
    });
    let created_at = sources
        .iter()
        .filter_map(|s| s.recorded_start.as_deref())
        .filter_map(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .min()
        .map(|d| d.with_timezone(&Utc))
        .or(started_at)
        .unwrap_or_else(Utc::now)
        .to_rfc3339();

    // Generate heuristics summary & action items
    let summary_output = extract_summary_metadata(turns, title);
    let summary_json = serde_json::to_string(&summary_output.summary).unwrap_or_default();
    let actions_json = serde_json::to_string(&summary_output.action_items).unwrap_or_default();

    let mut speaker_ids: Vec<String> = turns.iter().map(|t| t.speaker_id.clone()).collect();
    speaker_ids.sort();
    speaker_ids.dedup();
    let speaker_count = speaker_ids.len().max(1) as i64;

    tx.execute(
        r#"
        INSERT INTO meetings (
            session_id, title, platform, app_name, url, created_at, duration_ms,
            audio_path, transcript_raw, summary, action_items, category, speaker_count,
            reviewed
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0)
        "#,
        params![
            session_id,
            title,
            platform,
            app_name,
            url,
            created_at,
            duration_ms,
            audio_path,
            transcript_raw,
            summary_json,
            actions_json,
            summary_output.category,
            speaker_count,
        ],
    )
    .map_err(|e| format!("Failed to insert meeting: {}", e))?;

    let meeting_id = tx.last_insert_rowid();
    if !sources.is_empty() {
        let json = serde_json::to_string(sources)?;
        tx.execute(
            "UPDATE meetings SET recording_sources = ?1, parts = ?2 WHERE id = ?3",
            params![json, sources.len() as i64, meeting_id],
        )?;
    }

    insert_turns(&tx, meeting_id, turns)?;
    record_vault_appearances(&tx, meeting_id, turns, &std::collections::HashSet::new())?;

    tx.commit().map_err(|e| format!("Failed to commit meeting: {}", e))?;
    Ok(meeting_id)
}

#[tauri::command]
pub async fn delete_meeting(meeting_id: i64) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        delete_meeting_internal(&conn, meeting_id)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))??;
    // Other computers remove it on their next pass.
    crate::meeting_sync::request_sync();
    Ok(())
}

/// Both primary previews and independently enrolled samples own their audio.
/// Candidates can share a voice companion, so protect companions separately.
fn retained_vault_audio(conn: &Connection) -> AppResult<std::collections::HashSet<String>> {
    let mut keep = std::collections::HashSet::new();
    let mut stmt = conn.prepare("SELECT snippet_path, candidate_snippets FROM speaker_vault")?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    for row in rows {
        let (selected, candidates) = row?;
        keep.extend(selected);
        if let Some(json) = candidates {
            keep.extend(
                serde_json::from_str::<Vec<String>>(&json).map_err(|e| format!("Invalid vault sample paths: {e}"))?,
            );
        }
    }
    let mut stmt = conn.prepare("SELECT clip_path FROM speaker_voiceprints WHERE clip_path IS NOT NULL")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for row in rows {
        keep.insert(row?);
    }
    protect_voice_companions(&mut keep);
    Ok(keep)
}

fn protect_voice_companions(paths: &mut std::collections::HashSet<String>) {
    let companions: Vec<_> = paths
        .iter()
        .map(|p| crate::diarization::voice_sample_path(p).to_string_lossy().into_owned())
        .collect();
    paths.extend(companions);
}

fn remove_unused_speaker_clip(path: &str, keep: &std::collections::HashSet<String>) {
    let companion = crate::diarization::voice_sample_path(path);
    if !keep.contains(companion.to_string_lossy().as_ref()) {
        let _ = std::fs::remove_file(companion);
    }
    if !keep.contains(path) {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn delete_meeting_internal(conn: &Connection, meeting_id: i64) -> AppResult<()> {
    // Collect paths first, but only remove files after the database rows
    // are gone. Vault profiles may still use clips from this meeting.
    let audio_path: Option<String> = conn
        .query_row(
            "SELECT audio_path FROM meetings WHERE id = ?1",
            params![meeting_id],
            |row| row.get(0),
        )
        .ok();

    let mut stmt = conn.prepare("SELECT snippet_path, candidate_snippets FROM meeting_turns WHERE meeting_id = ?1")?;
    let snippets = stmt.query_map(params![meeting_id], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut meeting_clips = std::collections::HashSet::new();
    for row in snippets {
        let (selected, candidates) = row?;
        if let Some(path) = selected {
            meeting_clips.insert(path);
        }
        if let Some(json) = candidates {
            meeting_clips.extend(serde_json::from_str::<Vec<String>>(&json).unwrap_or_default());
        }
    }
    drop(stmt);

    let vault_clips = retained_vault_audio(conn)?;

    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM meeting_word_timings WHERE turn_id IN (SELECT id FROM meeting_turns WHERE meeting_id=?1)",
        [meeting_id],
    )?;
    clear_meeting_children(&tx, meeting_id).map_err(|error| match error {
        ClearChild::Turns(e) => format!("Failed to delete turns: {e}"),
        ClearChild::Merges(e) => format!("Failed to delete speaker merges: {e}"),
    })?;
    tx.execute(
        "DELETE FROM meeting_bookmarks WHERE meeting_id = ?1",
        params![meeting_id],
    )?;
    tx.execute("DELETE FROM meetings WHERE id = ?1", params![meeting_id])
        .map_err(|e| format!("Failed to delete meeting: {}", e))?;
    tx.commit()
        .map_err(|e| format!("Failed to commit meeting deletion: {}", e))?;

    if let Some(path) = audio_path {
        let _ = std::fs::remove_file(path);
    }
    crate::meeting_continuation::forget_meeting(meeting_id);
    for path in meeting_clips {
        remove_unused_speaker_clip(&path, &vault_clips);
    }

    Ok(())
}

pub(crate) fn save_transcription_model(conn: &Connection, meeting_id: i64, model: Option<&str>) -> AppResult<()> {
    conn.execute(
        "UPDATE meetings SET transcription_model=?1 WHERE id=?2",
        params![model, meeting_id],
    )?;
    Ok(())
}

pub(crate) fn turn_revision(conn: &Connection, meeting_id: i64) -> AppResult<String> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TURN_COLUMNS} FROM meeting_turns WHERE meeting_id=?1 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![meeting_id], |row| {
        let turn = read_turn(row)?;
        Ok((
            turn.id,
            turn.speaker_id,
            turn.speaker_name,
            turn.start_ms,
            turn.end_ms,
            turn.channel,
            turn.text,
            turn.snippet_path,
            turn.candidate_snippets,
            turn.current_snippet_idx,
        ))
    })?;
    serde_json::to_string(&rows.collect::<Result<Vec<_>, _>>()?).map_err(AppError::from)
}

/// Commit re-separation only after all decoding succeeded. Existing manual
/// merges are obsolete once turns are replaced; vault identities stay untouched.
pub(crate) fn replace_separated_turns(
    conn: &Connection,
    meeting_id: i64,
    turns: &[DiarizedTurn],
    expected_revision: &str,
) -> AppResult<()> {
    if turns.is_empty() || turns.iter().all(|t| t.text.trim().is_empty()) {
        return Err("No speech was recovered; existing transcript is unchanged".into());
    }
    let tx = conn.unchecked_transaction()?;
    if turn_revision(&tx, meeting_id)? != expected_revision {
        return Err(
            "The meeting was edited during processing; existing changes were kept. Try re-separating again.".into(),
        );
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE id=?1)",
        params![meeting_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err("Meeting was deleted during processing".into());
    }
    clear_meeting_children(&tx, meeting_id).map_err(|error| match error {
        ClearChild::Turns(e) | ClearChild::Merges(e) => e,
    })?;
    insert_turns(&tx, meeting_id, turns)?;
    let transcript = turns
        .iter()
        .map(|t| t.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    tx.execute(
        "UPDATE meetings SET transcript_raw=?2 WHERE id=?1",
        params![meeting_id, transcript],
    )?;
    recount_speakers(&tx, meeting_id)?;
    tx.commit().map_err(AppError::from)
}
