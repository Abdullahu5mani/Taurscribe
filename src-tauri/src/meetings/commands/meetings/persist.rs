use crate::app::error::{AppError, AppResult};
use crate::meetings::diarization::DiarizedTurn;
use crate::meetings::meeting_summary::extract_summary_metadata;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

use super::schema::open_connection;
use super::vault::{record_vault_appearance, recount_speakers, speaker_model_installed};

/// The meeting's speakers as its turns show them: "Background noise" (the
/// `background` speaker that merges put noise into) is not a person, as in the
/// detail view. Read this way, not from the stored column alone, so meetings
/// saved by older versions (or synced from one) show the same count in the list
/// and in the detail without a migration; a meeting without turns keeps its
/// stored count.
pub(super) const SPEAKER_COUNT_SQL: &str =
    "COALESCE((SELECT NULLIF(COUNT(DISTINCT t.speaker_id), 0) FROM meeting_turns t \
     WHERE t.meeting_id = meetings.id AND t.speaker_id != 'background'), speaker_count)";

/// The stored count for new turns: distinct speakers, without `background`.
fn real_speaker_count<'a>(speaker_ids: impl Iterator<Item = &'a str>) -> i64 {
    let mut ids: Vec<&str> = speaker_ids.filter(|id| *id != "background").collect();
    ids.sort_unstable();
    ids.dedup();
    ids.len().max(1) as i64
}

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
        &format!(
            "SELECT id, session_id, title, platform, app_name, url, created_at, \
                    duration_ms, audio_path, transcript_raw, summary, action_items, \
                    category, {SPEAKER_COUNT_SQL}, transcription_model, recording_sources, reviewed \
             FROM meetings WHERE id = ?1"
        ),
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

/// Saved turns as the note maker takes them (it reads who spoke and the text).
pub(super) fn spoken_turns(conn: &Connection, meeting_id: i64) -> AppResult<Vec<DiarizedTurn>> {
    let mut stmt = conn.prepare(
        "SELECT speaker_name, text FROM meeting_turns WHERE meeting_id=?1 AND speaker_id != 'background' ORDER BY start_ms",
    )?;
    let turns = stmt
        .query_map(params![meeting_id], |r| {
            Ok(DiarizedTurn {
                speaker_id: String::new(),
                speaker_name: r.get(0)?,
                start_ms: 0,
                end_ms: 0,
                channel: 0,
                text: r.get(1)?,
                snippet_path: None,
                candidate_snippets: Vec::new(),
                current_snippet_idx: 0,
            })
        })?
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
    let old_clips = meeting_clips(conn, meeting_id)?;
    let old_turns = stored_turns(conn, meeting_id)?;
    let opened = read_meeting_header(conn, meeting_id).map_err(|e| format!("Meeting {meeting_id} not found: {e}"))?;
    let old_audio = opened.audio_path;
    let title = opened.title;

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Failed to begin meeting transaction: {}", e))?;
    let saved = read_meeting_header(&tx, meeting_id).map_err(|e| format!("Failed to read meeting review: {e}"))?;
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
    let saved_summary: Vec<String> = serde_json::from_str(summary.as_deref().unwrap_or("[]"))
        .map_err(|e| format!("Invalid saved meeting summary: {e}"))?;
    // A summary the user saved without reviewing the meeting: it isn't the one
    // made automatically from what was said before.
    let kept_summary = !saved_summary.is_empty()
        && saved_summary != extract_summary_metadata(&spoken_turns(&tx, meeting_id)?, &title).summary;
    if reviewed {
        summary_output.category = category;
    }
    if reviewed || kept_summary {
        summary_output.summary = saved_summary;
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
    let speaker_count = real_speaker_count(turns.iter().map(|t| t.speaker_id.as_str()));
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
            speaker_count,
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

    // Files the old version used that nothing saved uses now.
    remove_unused_clips(conn, &old_clips);
    if let Some(old) = old_audio.filter(|a| Some(a.as_str()) != audio_path) {
        remove_owned_file(Path::new(&old));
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
    pub sources: &'a [crate::meetings::recording_import::RecordingSource],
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
/// The meeting's link as stored: only a web address (http or https) is kept,
/// since the meeting page opens it. Anything else (javascript:, file:, an OS
/// protocol handler) is dropped and the meeting is saved without a link.
pub fn web_link_or_empty(url: &str) -> &str {
    let trimmed = url.trim();
    let lower = trimmed.get(..8).unwrap_or(trimmed).to_ascii_lowercase();
    let web = lower.starts_with("https://") || lower.starts_with("http://");
    if web && !trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        trimmed
    } else {
        ""
    }
}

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

    let speaker_count = real_speaker_count(turns.iter().map(|t| t.speaker_id.as_str()));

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
            web_link_or_empty(url),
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
    crate::library::meeting_sync::request_sync();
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
        .map(|p| {
            crate::meetings::diarization::voice_sample_path(p)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    paths.extend(companions);
}

fn remove_unused_speaker_clip(path: &str, keep: &std::collections::HashSet<String>) {
    let companion = crate::meetings::diarization::voice_sample_path(path);
    if !keep.contains(companion.to_string_lossy().as_ref()) {
        remove_owned_file(&companion);
    }
    if !keep.contains(path) {
        remove_owned_file(Path::new(path));
    }
}

/// Folders whose files Taurscribe made and may delete: the recordings folder
/// in use and the default one. Tests also write under the temp folder.
fn owned_roots() -> Vec<PathBuf> {
    use crate::library::storage::{current_dir, default_dir, Area};
    #[allow(unused_mut)]
    let mut roots: Vec<PathBuf> = [current_dir(Area::Recordings), default_dir(Area::Recordings)]
        .into_iter()
        .flatten()
        .collect();
    #[cfg(test)]
    roots.push(
        TEST_ROOT
            .with(|root| root.borrow().clone())
            .unwrap_or_else(std::env::temp_dir),
    );
    roots
}

#[cfg(test)]
thread_local! {
    /// Stands in for the temp folder on this test's thread, so it can keep a
    /// file of its own outside Taurscribe's folders.
    pub(super) static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = Default::default();
}

/// True when `path` is a file inside one of `roots`. A path stored in the
/// database can come from a restored backup, so a meeting's recording or
/// clip is only deleted when it really is one of ours.
pub(crate) fn owned_by(path: &Path, roots: &[PathBuf]) -> bool {
    let Ok(file) = path.canonicalize() else {
        return false;
    };
    roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| file != root && file.starts_with(root))
}

pub(crate) fn remove_owned_file(path: &Path) {
    if owned_by(path, &owned_roots()) {
        let _ = std::fs::remove_file(path);
    } else if path.exists() {
        log::warn!(
            "[MEETINGS] Left {} in place: it is outside the recordings folder",
            path.display()
        );
    }
}

pub(crate) fn delete_meeting_internal(conn: &Connection, meeting_id: i64) -> AppResult<()> {
    delete_meeting_internal_if(conn, meeting_id, |_| Ok(true)).map(|_| ())
}

/// Deletes the meeting only when `keep_going` (run first, inside the same
/// write transaction) says so; returns whether it was deleted. Sync uses it
/// to check nothing was edited since its pass read the meeting.
pub(crate) fn delete_meeting_internal_if(
    conn: &Connection,
    meeting_id: i64,
    keep_going: impl FnOnce(&Connection) -> AppResult<bool>,
) -> AppResult<bool> {
    // Immediate: the check, the reads and the delete see one state of the meeting.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !keep_going(&tx)? {
        return Ok(false);
    }
    // Collect paths first, but only remove files after the database rows
    // are gone. Vault profiles may still use clips from this meeting.
    let (audio_path, originals): (Option<String>, Option<String>) = tx
        .query_row(
            "SELECT audio_path, trimmed_originals FROM meetings WHERE id = ?1",
            params![meeting_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    let clips = meeting_clips(&tx, meeting_id)?;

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
    // What stays in use, now that the meeting's own rows are gone.
    let keep = referenced_clips(&tx)?;
    tx.commit()
        .map_err(|e| format!("Failed to commit meeting deletion: {}", e))?;

    remove_trimmed_originals(audio_path.as_deref(), originals.as_deref());
    if let Some(path) = audio_path {
        remove_owned_file(Path::new(&path));
    }
    crate::meetings::meeting_continuation::forget_meeting(meeting_id);
    for path in clips.iter().chain(&stray_clips(&clips)) {
        remove_unused_speaker_clip(path, &keep);
    }

    Ok(true)
}

/// Notes the recording a trim is about to set aside, so that deleting the
/// meeting deletes it too.
pub(crate) fn remember_trimmed_original(conn: &Connection, meeting_id: i64, audio: &str) -> AppResult<()> {
    let Some(name) = Path::new(audio).file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    let saved: Option<String> = conn.query_row(
        "SELECT trimmed_originals FROM meetings WHERE id=?1",
        params![meeting_id],
        |r| r.get(0),
    )?;
    let mut names: Vec<String> = saved.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    names.push(name.to_string());
    conn.execute(
        "UPDATE meetings SET trimmed_originals=?2 WHERE id=?1",
        params![meeting_id, serde_json::to_string(&names)?],
    )?;
    Ok(())
}

/// A trim keeps the untrimmed recording in `before-trim` beside the meeting's
/// audio (or, if moving it there failed, where it was).
fn remove_trimmed_originals(audio_path: Option<&str>, names: Option<&str>) {
    let names: Vec<String> = names.and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
    let dirs = [
        audio_path.and_then(|p| Path::new(p).parent().map(Path::to_path_buf)),
        super::schema::get_meetings_dir().ok().map(|d| d.join("audio")),
    ];
    for dir in dirs.iter().flatten() {
        // Only ever a file name: a restored database can't point elsewhere.
        for name in names.iter().filter_map(|n| Path::new(n).file_name()) {
            remove_owned_file(&dir.join("before-trim").join(name));
            remove_owned_file(&dir.join(name));
        }
    }
}

fn turn_clips(conn: &Connection, meeting_id: Option<i64>) -> AppResult<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT snippet_path, candidate_snippets FROM meeting_turns WHERE ?1 IS NULL OR meeting_id = ?1")?;
    let rows = stmt.query_map(params![meeting_id], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut clips = Vec::new();
    for row in rows {
        let (selected, candidates) = row?;
        clips.extend(selected);
        if let Some(json) = candidates {
            clips.extend(serde_json::from_str::<Vec<String>>(&json).unwrap_or_default());
        }
    }
    Ok(clips)
}

/// The voice recordings a meeting's lines use, and those an undo would bring back.
pub(crate) fn meeting_clips(conn: &Connection, meeting_id: i64) -> AppResult<Vec<String>> {
    let mut clips = turn_clips(conn, Some(meeting_id))?;
    clips.extend(super::vault::merged_clips(conn, Some(meeting_id))?);
    clips.sort_unstable();
    clips.dedup();
    Ok(clips)
}

/// Every voice recording something saved still uses.
fn referenced_clips(conn: &Connection) -> AppResult<std::collections::HashSet<String>> {
    let mut keep = retained_vault_audio(conn)?;
    keep.extend(turn_clips(conn, None)?);
    keep.extend(super::vault::merged_clips(conn, None)?);
    protect_voice_companions(&mut keep);
    Ok(keep)
}

/// Deletes those of `clips` that nothing saved uses any more. Called after the
/// change that dropped them is saved, so a failure only leaves files behind.
pub(crate) fn remove_unused_clips(conn: &Connection, clips: &[String]) {
    if clips.is_empty() {
        return;
    }
    match referenced_clips(conn) {
        Ok(keep) => clips.iter().for_each(|path| remove_unused_speaker_clip(path, &keep)),
        Err(error) => log::warn!("[MEETINGS] Kept unused voice samples: {error}"),
    }
}

/// Other clips cut from the same recordings as `clips`
/// (`snippet_{stamp}_{speaker}.wav`): earlier versions could drop the last
/// mention of one without deleting the file.
fn stray_clips(clips: &[String]) -> Vec<String> {
    let recordings: std::collections::HashSet<(&Path, String)> = clips
        .iter()
        .filter_map(|clip| {
            let path = Path::new(clip);
            let rest = path.file_name()?.to_str()?.strip_prefix("snippet_")?;
            let stamp = rest.split('_').next()?;
            (!stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
                .then(|| Some((path.parent()?, format!("snippet_{stamp}_"))))?
        })
        .collect();
    let mut found = Vec::new();
    for (dir, prefix) in recordings {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().to_str().is_some_and(|n| n.starts_with(&prefix)) {
                found.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    found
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
    let old_clips = meeting_clips(&tx, meeting_id)?;
    let notes = super::speaker_notes::SpeakerNotes::read(&tx, meeting_id)?;
    clear_meeting_children(&tx, meeting_id).map_err(|error| match error {
        ClearChild::Turns(e) | ClearChild::Merges(e) => e,
    })?;
    insert_turns(&tx, meeting_id, turns)?;
    notes.remake_summary(&tx)?;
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
    tx.commit()?;
    remove_unused_clips(conn, &old_clips);
    Ok(())
}
