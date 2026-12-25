use crate::app::error::{AppError, AppResult};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::persist::{meeting_clips, remove_unused_clips};
use super::schema::open_connection;
use super::speaker_notes::{NotesChange, SpeakerNotes};

// ── Speaker vault helpers ───────────────────────────────────────────────────
//
// A vault entry is a real person with a permanent id. People enter the vault when
// the user names a caller; after that, the diarizer links callers whose voice
// matches (see diarization.rs) and each meeting refines the stored voiceprint.
// Per-meeting labels (speaker_remote_1, …) are never used as vault ids: they
// restart every meeting and would merge different people into one entry.

/// Voiceprint for a caller from their combined meeting speech (written by the
/// diarizer next to their playback clip), or None when there was too little.
fn embedding_from_wav(snippet_path: &str) -> Option<Vec<f32>> {
    let voice = crate::meetings::diarization::voice_sample_path(snippet_path);
    crate::meetings::speaker_embedding::embedding_from_wav(&voice.to_string_lossy())
}

/// Running mean of L2-normalised embeddings: `n` samples already averaged.
pub(crate) fn average_embedding(current: &[f32], n: i64, new: &[f32]) -> Vec<f32> {
    if current.len() != new.len() || current.is_empty() || n <= 0 {
        return new.to_vec();
    }
    let n = n as f32;
    let mut mean: Vec<f32> = current.iter().zip(new).map(|(c, x)| (c * n + x) / (n + 1.0)).collect();
    let norm = mean.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        mean.iter_mut().for_each(|v| *v /= norm);
    }
    mean
}

/// Whether the speaker recognition model is installed (the vault needs it).
pub(crate) fn speaker_model_installed() -> bool {
    if cfg!(test) {
        return std::env::var("TAURSCRIBE_TEST_NO_SPEAKER_MODEL").is_err();
    }
    crate::meetings::speaker_embedding::get_speaker_engine()
        .lock()
        .map(|e| e.uses_neural_model())
        .unwrap_or(false)
}

fn new_vault_id() -> String {
    format!("person_{}_{:04x}", Utc::now().timestamp_millis(), rand::random::<u16>())
}

/// Adds one meeting's voice sample to an existing vault person.
pub(super) fn record_vault_appearance(
    conn: &Connection,
    vault_id: &str,
    snippet: Option<&str>,
    candidates_json: Option<&str>,
    meeting_id: Option<i64>,
    new_meeting: bool,
) -> AppResult<()> {
    let now = Utc::now().to_rfc3339();
    let (emb_json, samples): (Option<String>, i64) = conn.query_row(
        "SELECT embedding_json, sample_count FROM speaker_vault WHERE id = ?1",
        params![vault_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let new_emb = snippet.and_then(embedding_from_wav);
    if let Some(new) = &new_emb {
        super::super::voice_bank::add_voiceprint(conn, vault_id, new, snippet, meeting_id)?;
    }
    let (emb_json, samples) = match (
        new_emb,
        emb_json.and_then(|j| serde_json::from_str::<Vec<f32>>(&j).ok()),
    ) {
        (Some(new), Some(cur)) => (Some(average_embedding(&cur, samples, &new)), samples + 1),
        (Some(new), None) => (Some(new), 1),
        (None, cur) => (cur, samples),
    };
    conn.execute(
        r#"
        UPDATE speaker_vault SET
            meeting_count = meeting_count + ?7,
            sample_count = ?2,
            last_seen = ?3,
            embedding_json = COALESCE(?4, embedding_json),
            snippet_path = COALESCE(snippet_path, ?5),
            candidate_snippets = COALESCE(candidate_snippets, ?6)
        WHERE id = ?1
        "#,
        params![
            vault_id,
            samples,
            now,
            emb_json.map(|e| serde_json::to_string(&e).unwrap_or_default()),
            snippet,
            candidates_json,
            i64::from(new_meeting)
        ],
    )?;
    Ok(())
}

/// One "these two speakers are the same person" merge in a meeting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeakerMergeRecord {
    pub id: i64,
    pub from_speaker_id: String,
    pub from_speaker_name: String,
    pub into_speaker_id: String,
    pub into_speaker_name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerVaultRecord {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub sample_count: i64,
    /// Meetings this person appeared in (shown as "calls").
    #[serde(default)]
    pub meeting_count: i64,
    pub last_seen: String,
    pub snippet_path: Option<String>,
    #[serde(default)]
    pub candidate_snippets: Vec<String>,
    /// The person's voice clip is gone (the voiceprint still works).
    #[serde(default)]
    pub clip_missing: bool,
}

/// Whether a stored file path still points at a file.
pub(super) fn file_exists(path: &Option<String>) -> bool {
    path.as_deref().is_some_and(|p| std::path::Path::new(p).exists())
}

/// Drops clips whose files are gone from a turn (or vault person); returns how
/// many were dropped. The selected clip falls back to the first one left.
pub(super) fn drop_missing_clips(
    snippet: &mut Option<String>,
    candidates: &mut Vec<String>,
    idx: Option<&mut usize>,
) -> usize {
    let before = candidates.len() + snippet.iter().filter(|p| !candidates.contains(p)).count();
    candidates.retain(|c| std::path::Path::new(c).exists());
    if !file_exists(snippet) {
        *snippet = candidates.first().cloned();
    }
    if let Some(i) = idx {
        *i = snippet
            .as_ref()
            .and_then(|s| candidates.iter().position(|c| c == s))
            .unwrap_or(0);
    }
    let after = candidates.len() + snippet.iter().filter(|p| !candidates.contains(p)).count();
    before.saturating_sub(after)
}

#[tauri::command]
pub async fn rename_vault_speaker(speaker_id: String, new_name: String) -> AppResult<()> {
    let name = new_name.trim().to_string();
    if name.is_empty() {
        return Err("Speaker name cannot be empty".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        rename_vault_speaker_internal(&conn, &speaker_id, &name)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))??;
    super::super::voice_bank::relabel_all_meetings_in_background();
    Ok(())
}

pub(crate) fn rename_vault_speaker_internal(conn: &Connection, speaker_id: &str, name: &str) -> AppResult<()> {
    let tx = conn.unchecked_transaction()?;
    let notes = read_notes_of(&tx, &meetings_with_person(&tx, speaker_id)?)?;
    rename_vault_speaker_rows(&tx, speaker_id, name)?;
    for meeting in notes {
        meeting.follow(&tx)?;
    }
    tx.commit().map_err(AppError::from)
}

fn vault_name(conn: &Connection, id: &str) -> AppResult<Option<String>> {
    conn.query_row("SELECT name FROM speaker_vault WHERE id=?1", params![id], |r| r.get(0))
        .optional()
        .map_err(AppError::from)
}

/// Another vault person already called `name`, when `speaker_id` isn't.
/// Capitals are ignored in every alphabet (SQLite's `lower` only knows A to Z).
/// The one heard most recently, when older data holds two.
fn someone_else_named(conn: &Connection, name: &str, speaker_id: &str) -> AppResult<Option<String>> {
    let wanted = name.to_lowercase();
    if vault_name(conn, speaker_id)?.is_some_and(|own| own.to_lowercase() == wanted) {
        return Ok(None);
    }
    let mut stmt = conn.prepare("SELECT id, name FROM speaker_vault WHERE id != ?1 ORDER BY last_seen DESC, id")?;
    let people = stmt.query_map(params![speaker_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for person in people {
        let (id, other) = person?;
        if other.to_lowercase() == wanted {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn meetings_with_person(conn: &Connection, id: &str) -> AppResult<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT meeting_id FROM meeting_turns WHERE speaker_id=?1 AND ?1 IN (SELECT id FROM speaker_vault)",
    )?;
    let rows = stmt.query_map(params![id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_notes_of(conn: &Connection, meetings: &[i64]) -> AppResult<Vec<SpeakerNotes>> {
    meetings.iter().map(|m| SpeakerNotes::read(conn, *m)).collect()
}

fn rename_vault_speaker_rows(conn: &Connection, speaker_id: &str, name: &str) -> AppResult<()> {
    // Two people with one name can't be told apart, and naming a caller links
    // them to the person with that name: refuse instead of making a twin.
    if someone_else_named(conn, name, speaker_id)?.is_some() {
        return Err(format!(
            "Someone else in the Speaker Vault is already called \"{name}\". Choose a different name."
        )
        .into());
    }
    let old_name = vault_name(conn, speaker_id)?;
    // A rename is not an appearance: last_seen stays when they were last heard.
    let changed = conn.execute(
        "UPDATE speaker_vault SET name = ?1 WHERE id = ?2",
        params![name, speaker_id],
    )?;
    if changed == 0 {
        return Err("Speaker not found in vault".into());
    }
    conn.execute(
        "UPDATE meeting_turns SET speaker_name = ?1 WHERE speaker_id = ?2",
        params![name, speaker_id],
    )?;
    // Undo snapshots also own display names. Update them in this transaction
    // so undo cannot resurrect a globally renamed person's old name. Preserve
    // meeting-only aliases unless the user explicitly renames the vault person.
    let snapshots = {
        let mut stmt = conn.prepare(
            "SELECT id, turns_json FROM meeting_speaker_merges WHERE from_speaker_id = ?1 OR into_speaker_id = ?1",
        )?;
        let rows = stmt.query_map([speaker_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (id, json) in snapshots {
        let mut turns: Vec<MergedTurn> =
            serde_json::from_str(&json).map_err(|e| format!("Merge record is damaged: {e}"))?;
        for turn in &mut turns {
            if turn.speaker_id == speaker_id {
                turn.speaker_name = name.to_string();
            }
            if let (Some(notes), Some(old)) = (turn.notes.as_mut(), old_name.as_deref()) {
                notes.rename(old, name);
            }
        }
        let json = serde_json::to_string(&turns)?;
        conn.execute(
            "UPDATE meeting_speaker_merges SET turns_json = ?1 WHERE id = ?2",
            params![json, id],
        )?;
    }
    conn.execute(
        "UPDATE meeting_speaker_merges SET from_speaker_name = ?1 WHERE from_speaker_id = ?2",
        params![name, speaker_id],
    )?;
    conn.execute(
        "UPDATE meeting_speaker_merges SET into_speaker_name = ?1 WHERE into_speaker_id = ?2",
        params![name, speaker_id],
    )?;
    Ok(())
}

/// Manual labels affect only the explicitly selected stored turns. They do not
/// enroll voiceprints or rewrite any other meeting.
#[tauri::command]
pub async fn assign_meeting_turns(
    meeting_id: i64,
    turn_ids: Vec<i64>,
    speaker_id: Option<String>,
    new_name: Option<String>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        assign_meeting_turns_internal(&conn, meeting_id, &turn_ids, speaker_id.as_deref(), new_name.as_deref())
    })
    .await?
}

pub(crate) fn assign_meeting_turns_internal(
    conn: &Connection,
    meeting_id: i64,
    turn_ids: &[i64],
    speaker_id: Option<&str>,
    new_name: Option<&str>,
) -> AppResult<()> {
    if turn_ids.is_empty() {
        return Err("Choose a transcript passage".into());
    }
    let tx = conn.unchecked_transaction()?;
    let notes = SpeakerNotes::read(&tx, meeting_id)?;
    let clips = meeting_clips(&tx, meeting_id)?;
    let (id, name): (String, String) = if let Some(id) = speaker_id {
        tx.query_row(
            "SELECT speaker_id, speaker_name FROM meeting_turns WHERE meeting_id=?1 AND speaker_id=?2 LIMIT 1",
            params![meeting_id, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| "That person is no longer in this meeting".to_string())?
    } else {
        let name = new_name.unwrap_or("").trim();
        if name.is_empty() || name.len() > 200 {
            return Err("Enter a person’s name (up to 200 bytes)".into());
        }
        (
            format!(
                "manual_{}_{:016x}",
                Utc::now().timestamp_millis(),
                rand::random::<u64>()
            ),
            name.into(),
        )
    };
    let mut affected = vec![id.clone()];
    for turn in turn_ids {
        let previous: String = tx
            .query_row(
                "SELECT speaker_id FROM meeting_turns WHERE meeting_id=?1 AND id=?2",
                params![meeting_id, turn],
                |r| r.get(0),
            )
            .map_err(|_| "This transcript changed. Reopen it and select the passage again".to_string())?;
        affected.push(previous);
        let changed = tx.execute(
            "UPDATE meeting_turns SET speaker_id=?1, speaker_name=?2 WHERE meeting_id=?3 AND id=?4",
            params![id, name, meeting_id, turn],
        )?;
        if changed != 1 {
            return Err("This transcript changed. Reopen it and select the passage again".into());
        }
    }
    // Old group previews may contain either person. Regenerate from the corrected
    // turn ranges rather than offering mislabeled samples. Vault samples are kept.
    for speaker in affected {
        tx.execute("UPDATE meeting_turns SET snippet_path=NULL, candidate_snippets=NULL, current_snippet_idx=0 WHERE meeting_id=?1 AND speaker_id=?2", params![meeting_id, speaker])?;
    }
    // Merge undo snapshots predate these corrections and must not overwrite them.
    tx.execute("DELETE FROM meeting_speaker_merges WHERE meeting_id=?1", [meeting_id])?;
    recount_speakers(&tx, meeting_id)?;
    notes.follow(&tx)?;
    tx.commit()?;
    remove_unused_clips(conn, &clips);
    Ok(())
}

#[tauri::command]
pub async fn rename_speaker(
    meeting_id: i64,
    speaker_id: String,
    new_name: String,
    update_vault: bool,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        rename_speaker_internal(&conn, meeting_id, &speaker_id, &new_name, update_vault)?;
        if update_vault {
            // This meeting now; every other meeting in the background. That pass
            // analyses a clip per unnamed speaker in the whole library (hundreds
            // after a big import), and the save looked ignored while it ran.
            if let Err(error) = super::super::voice_bank::label_known_speakers_in(&conn, Some(meeting_id)) {
                log::warn!("Could not refresh this meeting's speaker identities: {error}");
            }
        }
        Ok::<_, String>(())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))??;
    if update_vault {
        super::super::voice_bank::relabel_all_meetings_in_background();
    }
    Ok(())
}

/// Renames a speaker in one meeting and, with `update_vault`, links them to a
/// vault person:
///
///   * already a vault person (voice matched)  -> renames that person, unless
///     the name is someone else's in the vault: then they were taken for the
///     wrong person, and this meeting's speaker becomes that other one
///   * a per-meeting caller, name already in vault -> links to that person
///   * a per-meeting caller, new name              -> enrolls a new person
///
/// The local user ("You", mic channel) is never enrolled as a voiceprint.
pub(crate) fn rename_speaker_internal(
    conn: &Connection,
    meeting_id: i64,
    speaker_id: &str,
    new_name: &str,
    update_vault: bool,
) -> AppResult<()> {
    rename_speakers_internal(conn, meeting_id, &[(speaker_id, new_name)], update_vault)
}

/// Renames saved together (the review window has a box per speaker), each read
/// against who the speakers were before any of them, so two can trade names.
pub(super) fn rename_speakers_internal(
    conn: &Connection,
    meeting_id: i64,
    renames: &[(&str, &str)],
    update_vault: bool,
) -> AppResult<()> {
    // Review saves already own a transaction; standalone renames need the same
    // all-or-nothing behavior for local turns, vault identity and linked turns.
    if conn.is_autocommit() {
        let tx = conn.unchecked_transaction()?;
        rename_speakers_internal(&tx, meeting_id, renames, update_vault)?;
        return tx.commit().map_err(AppError::from);
    }
    let mut meetings = vec![meeting_id];
    if update_vault {
        for (speaker_id, _) in renames {
            meetings.extend(meetings_with_person(conn, speaker_id)?);
        }
    }
    meetings.sort_unstable();
    meetings.dedup();
    let notes = read_notes_of(conn, &meetings)?;
    rename_rows(conn, meeting_id, renames, update_vault)?;
    for meeting in notes {
        meeting.follow(conn)?;
    }
    Ok(())
}

struct Rename<'a> {
    speaker_id: &'a str,
    /// The speaker id their lines are under while the names change.
    turns: String,
    name: &'a str,
    /// Already a vault person.
    person: bool,
    /// Taken for the wrong vault person.
    wrong_match: bool,
}

fn rename_rows(conn: &Connection, meeting_id: i64, renames: &[(&str, &str)], update_vault: bool) -> AppResult<()> {
    // Vault people whose name some other speaker here is being given.
    let mut claimed = std::collections::HashSet::new();
    for (speaker_id, name) in renames {
        if name.trim().is_empty() {
            return Err("Speaker name cannot be empty".into());
        }
        if update_vault {
            claimed.extend(someone_else_named(conn, name.trim(), speaker_id)?);
        }
    }
    let mut plan = Vec::new();
    for &(speaker_id, name) in renames {
        let name = name.trim();
        let own = if update_vault {
            vault_name(conn, speaker_id)?
        } else {
            None
        };
        // A person was taken for the wrong one when the new name is someone
        // else's, or theirs is going to another speaker.
        let wrong_match = match &own {
            Some(own) if own.to_lowercase() != name.to_lowercase() => {
                claimed.contains(speaker_id) || someone_else_named(conn, name, speaker_id)?.is_some()
            }
            _ => false,
        };
        plan.push(Rename {
            speaker_id,
            turns: if wrong_match {
                format!("renaming_{speaker_id}")
            } else {
                speaker_id.to_string()
            },
            name,
            person: own.is_some(),
            wrong_match,
        });
    }
    // Their lines wait aside, so that two speakers trading names are never one
    // speaker in between.
    for rename in plan.iter().filter(|r| r.wrong_match) {
        super::super::voice_bank::forget_wrong_match(conn, rename.speaker_id, meeting_id)?;
        conn.execute(
            "UPDATE meeting_turns SET speaker_id = ?1 WHERE meeting_id = ?2 AND speaker_id = ?3",
            params![rename.turns, meeting_id, rename.speaker_id],
        )?;
    }
    for rename in &plan {
        let changed = conn
            .execute(
                "UPDATE meeting_turns SET speaker_name = ?1 WHERE meeting_id = ?2 AND speaker_id = ?3",
                params![rename.name, meeting_id, rename.turns],
            )
            .map_err(|e| format!("Failed to rename speaker: {}", e))?;
        if changed == 0 {
            return Err("That speaker is no longer in this meeting".into());
        }
    }
    if !update_vault {
        return Ok(());
    }
    for rename in &plan {
        if rename.person && !rename.wrong_match {
            // Another of these renames may have just enrolled the name.
            if someone_else_named(conn, rename.name, rename.speaker_id)?.is_none() {
                rename_vault_speaker_rows(conn, rename.speaker_id, rename.name)?;
                continue;
            }
            super::super::voice_bank::forget_wrong_match(conn, rename.speaker_id, meeting_id)?;
        }
        link_speaker(conn, meeting_id, rename)?;
    }
    for rename in plan.iter().filter(|r| r.wrong_match) {
        conn.execute(
            "UPDATE meeting_turns SET speaker_id = ?1 WHERE meeting_id = ?2 AND speaker_id = ?3",
            params![rename.speaker_id, meeting_id, rename.turns],
        )?;
    }
    Ok(())
}

/// Makes a meeting's speaker the vault person with their new name, enrolling
/// one when there is nobody of that name.
fn link_speaker(conn: &Connection, meeting_id: i64, rename: &Rename) -> AppResult<()> {
    let (turns, new_name) = (rename.turns.as_str(), rename.name);
    // Voiceprints need the speaker recognition model (Settings → Models); without
    // it the rename applies to this meeting only.
    if !rename.person && !speaker_model_installed() {
        return Ok(());
    }

    // Channel, preferred clip and clip candidates of this speaker in this meeting.
    let info: Option<(i64, Option<String>, Option<String>)> = conn
        .query_row(
            r#"
            SELECT channel, snippet_path, candidate_snippets FROM meeting_turns
            WHERE meeting_id = ?1 AND speaker_id = ?2
            ORDER BY (snippet_path IS NULL), start_ms LIMIT 1
            "#,
            params![meeting_id, turns],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok();
    let Some((channel, snippet, candidates)) = info else {
        return Ok(());
    };
    if channel == 0 {
        return Ok(()); // "You": not a caller voiceprint
    }

    let now = Utc::now().to_rfc3339();
    // A per-meeting caller: link to an existing person with that name, or enroll.
    let person_id = match someone_else_named(conn, new_name, rename.speaker_id)? {
        Some(id) => {
            let already_present: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM meeting_turns WHERE meeting_id=?1 AND speaker_id=?2)",
                params![meeting_id, id],
                |r| r.get(0),
            )?;
            record_vault_appearance(
                conn,
                &id,
                snippet.as_deref(),
                candidates.as_deref(),
                Some(meeting_id),
                !already_present,
            )?;
            id
        }
        None => {
            let id = new_vault_id();
            let emb = snippet.as_deref().and_then(embedding_from_wav);
            let emb_json = emb.as_ref().map(|e| serde_json::to_string(e).unwrap_or_default());
            conn.execute(
                r#"
                INSERT INTO speaker_vault
                    (id, name, created_at, sample_count, meeting_count, last_seen, snippet_path, candidate_snippets, embedding_json)
                VALUES (?1, ?2, ?3, ?4, 1, ?3, ?5, ?6, ?7)
                "#,
                params![id, new_name, now, if emb_json.is_some() { 1 } else { 0 }, snippet, candidates, emb_json],
            )
            .map_err(|e| format!("Failed to enroll speaker: {}", e))?;
            if let Some(emb) = &emb {
                super::super::voice_bank::add_voiceprint(conn, &id, emb, snippet.as_deref(), Some(meeting_id))?;
            }
            id
        }
    };
    conn.execute(
        "UPDATE meeting_turns SET speaker_id = ?1, speaker_name = (SELECT name FROM speaker_vault WHERE id = ?1) \
         WHERE meeting_id = ?2 AND speaker_id = ?3",
        params![person_id, meeting_id, turns],
    )
    .map_err(|e| format!("Failed to link speaker to vault: {}", e))?;
    recount_speakers(conn, meeting_id)?;
    Ok(())
}

// ── Speaker merges ──────────────────────────────────────────────────────────
//
// The separator can hear one person as two speakers. Merging moves every turn
// of one speaker to another in this meeting; the turns' previous speaker, name,
// channel and clips are kept in meeting_speaker_merges so the merge can be
// undone. Merges are undone newest first: a later merge may have moved the
// same turns again.

/// A merged turn as it was before the merge.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct MergedTurn {
    turn_id: i64,
    speaker_id: String,
    speaker_name: String,
    channel: i64,
    snippet_path: Option<String>,
    candidate_snippets: Option<String>,
    current_snippet_idx: i64,
    /// On the first turn only: what the merge did to the summary and actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notes: Option<NotesChange>,
}

/// The voice clips that undoing a meeting's merges (or every meeting's) would
/// bring back.
pub(super) fn merged_clips(conn: &Connection, meeting_id: Option<i64>) -> AppResult<Vec<String>> {
    let mut stmt = conn.prepare("SELECT turns_json FROM meeting_speaker_merges WHERE ?1 IS NULL OR meeting_id = ?1")?;
    let rows = stmt.query_map(params![meeting_id], |r| r.get::<_, String>(0))?;
    let mut clips = Vec::new();
    for json in rows {
        // A damaged record can't be undone, so it holds on to nothing.
        for turn in serde_json::from_str::<Vec<MergedTurn>>(&json?).unwrap_or_default() {
            clips.extend(turn.snippet_path);
            if let Some(candidates) = turn.candidate_snippets {
                clips.extend(serde_json::from_str::<Vec<String>>(&candidates).unwrap_or_default());
            }
        }
    }
    Ok(clips)
}

/// Merges the user can undo in a meeting, newest first.
pub(super) fn speaker_merges(conn: &Connection, meeting_id: i64) -> AppResult<Vec<SpeakerMergeRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, from_speaker_id, from_speaker_name, into_speaker_id, into_speaker_name, created_at \
             FROM meeting_speaker_merges WHERE meeting_id = ?1 ORDER BY id DESC",
    )?;
    let rows = stmt.query_map(params![meeting_id], |r| {
        Ok(SpeakerMergeRecord {
            id: r.get(0)?,
            from_speaker_id: r.get(1)?,
            from_speaker_name: r.get(2)?,
            into_speaker_id: r.get(3)?,
            into_speaker_name: r.get(4)?,
            created_at: r.get(5)?,
        })
    })?;
    rows.collect::<Result<_, _>>().map_err(AppError::from)
}

pub(crate) fn recount_speakers(conn: &Connection, meeting_id: i64) -> AppResult<()> {
    conn.execute(
        "UPDATE meetings SET speaker_count = (SELECT COUNT(DISTINCT speaker_id) FROM meeting_turns WHERE meeting_id = ?1 AND speaker_id != 'background') WHERE id = ?1",
        params![meeting_id],
    )
    .map(|_| ())
    .map_err(|e| format!("Failed to recount speakers: {}", e)).map_err(AppError::from)
}

#[tauri::command]
pub async fn merge_meeting_speakers(
    meeting_id: i64,
    from_speaker_id: String,
    into_speaker_id: String,
) -> AppResult<SpeakerMergeRecord> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        merge_speakers_internal(&conn, meeting_id, &from_speaker_id, &into_speaker_id)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Moves every turn of `from` to `into` (name, channel and clip included).
pub(crate) fn merge_speakers_internal(
    conn: &Connection,
    meeting_id: i64,
    from: &str,
    into: &str,
) -> AppResult<SpeakerMergeRecord> {
    if from == into {
        return Err("Pick two different speakers to merge".into());
    }
    let tx = conn.unchecked_transaction()?;
    let target: (String, i64, Option<String>, Option<String>, i64) = if into == "background" {
        ("Background".into(), 1, None, None, 0)
    } else {
        tx
        .query_row(
            "SELECT speaker_name, channel, snippet_path, candidate_snippets, COALESCE(current_snippet_idx, 0) FROM meeting_turns \
             WHERE meeting_id = ?1 AND speaker_id = ?2 ORDER BY (snippet_path IS NULL), start_ms LIMIT 1",
            params![meeting_id, into],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|_| "That speaker is no longer in this meeting".to_string())?
    };
    let notes = SpeakerNotes::read(&tx, meeting_id)?;
    let mut moved: Vec<MergedTurn> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, speaker_id, speaker_name, channel, snippet_path, candidate_snippets, COALESCE(current_snippet_idx, 0) \
                 FROM meeting_turns WHERE meeting_id = ?1 AND speaker_id = ?2 ORDER BY start_ms",
            )
            ?;
        let rows = stmt.query_map(params![meeting_id, from], |r| {
            Ok(MergedTurn {
                turn_id: r.get(0)?,
                speaker_id: r.get(1)?,
                speaker_name: r.get(2)?,
                channel: r.get(3)?,
                snippet_path: r.get(4)?,
                candidate_snippets: r.get(5)?,
                current_snippet_idx: r.get(6)?,
                notes: None,
            })
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let Some(first) = moved.first() else {
        return Err("That speaker is no longer in this meeting".into());
    };
    let from_name = first.speaker_name.clone();
    let turns_json = serde_json::to_string(&moved)?;
    let created_at = Utc::now().to_rfc3339();

    tx.execute(
        "INSERT INTO meeting_speaker_merges (meeting_id, from_speaker_id, from_speaker_name, into_speaker_id, into_speaker_name, turns_json, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![meeting_id, from, from_name, into, target.0, turns_json, created_at],
    )
    .map_err(|e| format!("Failed to record merge: {}", e))?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "UPDATE meeting_turns SET speaker_id = ?1, speaker_name = ?2, channel = ?3, snippet_path = ?4, candidate_snippets = ?5, current_snippet_idx = ?6 \
         WHERE meeting_id = ?7 AND speaker_id = ?8",
        params![into, target.0, target.1, target.2, target.3, target.4, meeting_id, from],
    )
    .map_err(|e| format!("Failed to merge speakers: {}", e))?;
    recount_speakers(&tx, meeting_id)?;
    let change = notes.follow(&tx)?;
    if let Some(first) = moved.first_mut().filter(|_| !change.is_empty()) {
        first.notes = Some(change);
        tx.execute(
            "UPDATE meeting_speaker_merges SET turns_json = ?1 WHERE id = ?2",
            params![serde_json::to_string(&moved)?, id],
        )?;
    }
    tx.commit().map_err(|e| format!("Failed to save merge: {}", e))?;
    Ok(SpeakerMergeRecord {
        id,
        from_speaker_id: from.to_string(),
        from_speaker_name: from_name,
        into_speaker_id: into.to_string(),
        into_speaker_name: target.0,
        created_at,
    })
}

#[tauri::command]
pub async fn undo_meeting_speaker_merge(meeting_id: i64, merge_id: i64) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        undo_merge_internal(&conn, meeting_id, merge_id)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Puts the turns of the newest merge back as they were.
pub(crate) fn undo_merge_internal(conn: &Connection, meeting_id: i64, merge_id: i64) -> AppResult<()> {
    let tx = conn.unchecked_transaction()?;
    let newest: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, turns_json FROM meeting_speaker_merges WHERE meeting_id = ?1 ORDER BY id DESC LIMIT 1",
            params![meeting_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((newest_id, turns_json)) = newest else {
        return Err("Nothing to undo in this meeting".into());
    };
    if newest_id != merge_id {
        return Err("Undo the later merges first".into());
    }
    let turns: Vec<MergedTurn> =
        serde_json::from_str(&turns_json).map_err(|e| format!("Merge record is damaged: {}", e))?;
    let notes = SpeakerNotes::read(&tx, meeting_id)?;
    for t in &turns {
        tx.execute(
            "UPDATE meeting_turns SET speaker_id = ?1, speaker_name = ?2, channel = ?3, snippet_path = ?4, candidate_snippets = ?5, current_snippet_idx = ?6 \
             WHERE id = ?7 AND meeting_id = ?8",
            params![t.speaker_id, t.speaker_name, t.channel, t.snippet_path, t.candidate_snippets, t.current_snippet_idx, t.turn_id, meeting_id],
        )
        .map_err(|e| format!("Failed to undo merge: {}", e))?;
    }
    tx.execute("DELETE FROM meeting_speaker_merges WHERE id = ?1", params![merge_id])
        .map_err(|e| format!("Failed to undo merge: {}", e))?;
    recount_speakers(&tx, meeting_id)?;
    let change = turns.first().and_then(|t| t.notes.clone()).unwrap_or_default();
    notes.undo(&tx, &change)?;
    tx.commit()
        .map_err(|e| format!("Failed to undo merge: {}", e))
        .map_err(AppError::from)
}

#[tauri::command]
pub async fn list_speaker_vault() -> AppResult<Vec<SpeakerVaultRecord>> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        let mut stmt = conn.prepare(
            r#"
                SELECT id, name, created_at, sample_count, last_seen, snippet_path, candidate_snippets, meeting_count
                FROM speaker_vault ORDER BY last_seen DESC
                "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let cand_str: Option<String> = row.get(6)?;
            let candidate_snippets: Vec<String> =
                cand_str.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();

            let mut snippet_path: Option<String> = row.get(5)?;
            let mut candidate_snippets = candidate_snippets;
            let had_clip = snippet_path.is_some() || !candidate_snippets.is_empty();
            drop_missing_clips(&mut snippet_path, &mut candidate_snippets, None);
            Ok(SpeakerVaultRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at: row.get(2)?,
                sample_count: row.get(3)?,
                last_seen: row.get(4)?,
                clip_missing: had_clip && snippet_path.is_none(),
                snippet_path,
                candidate_snippets,
                meeting_count: row.get(7)?,
            })
        })?;

        let mut results = Vec::new();
        for rec in rows.flatten() {
            results.push(rec);
        }
        Ok(results)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

#[tauri::command]
pub async fn delete_speaker_from_vault(speaker_id: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        conn.execute("DELETE FROM speaker_vault WHERE id = ?1", params![speaker_id])
            .map_err(|e| format!("Failed to delete speaker: {}", e))?;
        super::super::voice_bank::forget_person_in(&conn, &speaker_id);
        Ok(())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

#[tauri::command]
pub async fn cycle_speaker_turn_snippet(meeting_id: i64, speaker_id: String) -> AppResult<(String, usize)> {
    tauri::async_runtime::spawn_blocking(move || {
        cycle_speaker_turn_snippet_in(&open_connection()?, meeting_id, &speaker_id)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// Shows the speaker's next voice sample (whose file still exists) on all
/// their turns in the meeting, and in the Speaker Vault.
pub(crate) fn cycle_speaker_turn_snippet_in(
    conn: &Connection,
    meeting_id: i64,
    speaker_id: &str,
) -> AppResult<(String, usize)> {
    // Get candidate snippets and current idx for this speaker in this meeting
    let mut stmt = conn.prepare(
        r#"
            SELECT candidate_snippets, current_snippet_idx
            FROM meeting_turns
            WHERE meeting_id = ?1 AND speaker_id = ?2 AND candidate_snippets IS NOT NULL AND candidate_snippets != ''
            LIMIT 1
            "#,
    )?;

    let (cand_str, cur_idx): (String, i64) = stmt
        .query_row(params![meeting_id, speaker_id], |row| {
            Ok((row.get(0)?, row.get(1).unwrap_or(0)))
        })
        .map_err(|e| format!("No candidate snippets found for speaker: {}", e))?;

    let candidates: Vec<String> =
        serde_json::from_str(&cand_str).map_err(|e| format!("Failed to parse candidate snippets: {}", e))?;

    let current = candidates.get(cur_idx.max(0) as usize).map(String::as_str);
    let (next_path, next_idx) = next_existing_snippet(&candidates, current)
        .ok_or_else(|| "No other voice samples are available for this speaker".to_string())?;

    // Update all turns for this speaker in this meeting
    conn.execute(
        r#"
        UPDATE meeting_turns
        SET snippet_path = ?1, current_snippet_idx = ?2
        WHERE meeting_id = ?3 AND speaker_id = ?4
        "#,
        params![next_path, next_idx as i64, meeting_id, speaker_id],
    )
    .map_err(|e| format!("Failed to update meeting turns: {}", e))?;

    // The chosen clip only changes what is shown/played for this person; the
    // voiceprint stays the average of all their samples.
    let _ = conn.execute(
        "UPDATE speaker_vault SET snippet_path = ?1 WHERE id = ?2",
        params![next_path, speaker_id],
    );

    Ok((next_path, next_idx))
}

/// The next voice sample after `current` in `candidates` whose file still
/// exists (clips can be deleted from disk). None when no other one is left.
pub(crate) fn next_existing_snippet(candidates: &[String], current: Option<&str>) -> Option<(String, usize)> {
    let start = current
        .and_then(|path| candidates.iter().position(|c| c == path))
        .map(|i| i + 1)
        .unwrap_or(0);
    (0..candidates.len())
        .map(|step| (start + step) % candidates.len())
        .find(|&i| Some(candidates[i].as_str()) != current && Path::new(&candidates[i]).exists())
        .map(|i| (candidates[i].clone(), i))
}

/// Shows the next stored voice sample for a Speaker Vault person.
pub(crate) fn cycle_vault_snippet_in(conn: &Connection, speaker_id: &str) -> AppResult<(String, usize)> {
    let (cand_str, cur_snippet): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT candidate_snippets, snippet_path FROM speaker_vault WHERE id = ?1",
            params![speaker_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| format!("Speaker not found in vault: {}", e))?;

    let candidates: Vec<String> = cand_str.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let (next_path, next_idx) = next_existing_snippet(&candidates, cur_snippet.as_deref())
        .ok_or_else(|| "No other voice samples are available for this person".to_string())?;

    // Display/playback clip only; the voiceprint stays the averaged embedding.
    conn.execute(
        "UPDATE speaker_vault SET snippet_path = ?1 WHERE id = ?2",
        params![next_path, speaker_id],
    )
    .map_err(|e| format!("Failed to update vault snippet: {}", e))?;
    Ok((next_path, next_idx))
}

#[tauri::command]
pub async fn cycle_vault_speaker_snippet(speaker_id: String) -> AppResult<(String, usize)> {
    tauri::async_runtime::spawn_blocking(move || cycle_vault_snippet_in(&open_connection()?, &speaker_id))
        .await
        .map_err(|e| format!("Task failed: {}", e))?
}
