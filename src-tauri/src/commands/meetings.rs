use crate::diarization::DiarizedTurn;
use crate::error::{AppError, AppResult};
use crate::lock::Recover as _;
use crate::meeting_detector::{MeetingDetectionStatus, MeetingInfo};
use crate::meeting_summary::{extract_summary_metadata, ActionItem};
use crate::state::AudioState;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, State};

// ── Database Access & Tables ────────────────────────────────────────────────

fn get_db_path() -> AppResult<PathBuf> {
    let base = crate::storage::app_data_root()?;
    if let Err(e) = std::fs::create_dir_all(&base) {
        return Err(format!("Failed to create Taurscribe data directory: {}", e).into());
    }
    Ok(base.join("transcript_history.db"))
}

pub fn get_meetings_dir() -> AppResult<PathBuf> {
    let dir = crate::storage::resolve_dir(crate::storage::Area::Recordings)?;
    let _ = std::fs::create_dir_all(dir.join("audio"));
    let _ = std::fs::create_dir_all(dir.join("snippets"));
    Ok(dir)
}

pub fn ensure_meetings_schema(conn: &Connection) -> AppResult<()> {
    super::library::ensure_bookmark_schema(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS meetings (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id          TEXT UNIQUE NOT NULL,
            title               TEXT NOT NULL,
            platform            TEXT NOT NULL,
            app_name            TEXT NOT NULL,
            url                 TEXT NOT NULL,
            created_at          TEXT NOT NULL,
            duration_ms         INTEGER NOT NULL,
            audio_path          TEXT,
            transcript_raw      TEXT NOT NULL,
            summary             TEXT,
            action_items        TEXT,
            category            TEXT NOT NULL,
            speaker_count       INTEGER NOT NULL DEFAULT 1,
            reviewed            INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS meeting_tags (
            meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            tag TEXT NOT NULL,
            PRIMARY KEY(meeting_id, tag)
        );

        CREATE INDEX IF NOT EXISTS idx_meetings_created_at
            ON meetings(created_at DESC);

        CREATE TABLE IF NOT EXISTS meeting_turns (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            meeting_id          INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            speaker_id          TEXT NOT NULL,
            speaker_name        TEXT NOT NULL,
            start_ms            INTEGER NOT NULL,
            end_ms              INTEGER NOT NULL,
            channel             INTEGER NOT NULL,
            text                TEXT NOT NULL,
            snippet_path        TEXT,
            candidate_snippets  TEXT,
            current_snippet_idx INTEGER DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_meeting_turns_meeting_id
            ON meeting_turns(meeting_id, start_ms ASC);

        CREATE TABLE IF NOT EXISTS speaker_vault (
            id                  TEXT PRIMARY KEY,
            name                TEXT NOT NULL,
            created_at          TEXT NOT NULL,
            sample_count        INTEGER NOT NULL DEFAULT 1,
            last_seen           TEXT NOT NULL,
            snippet_path        TEXT,
            features_json       TEXT,
            embedding_json      TEXT,
            candidate_snippets  TEXT
        );

        -- Speakers the user merged in a meeting ("these two are one person"),
        -- newest last. Each row keeps what the merged turns were before, so
        -- the merge can be undone exactly.
        CREATE TABLE IF NOT EXISTS meeting_speaker_merges (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            meeting_id          INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            from_speaker_id     TEXT NOT NULL,
            from_speaker_name   TEXT NOT NULL,
            into_speaker_id     TEXT NOT NULL,
            into_speaker_name   TEXT NOT NULL,
            turns_json          TEXT NOT NULL,
            created_at          TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_meeting_speaker_merges_meeting_id
            ON meeting_speaker_merges(meeting_id, id);

        -- The user's own voiceprint, for telling "You" apart in in-person
        -- meetings (one microphone). Never part of the speaker vault.
        CREATE TABLE IF NOT EXISTS my_voice (
            id                  INTEGER PRIMARY KEY CHECK (id = 1),
            embedding_json      TEXT NOT NULL,
            speech_seconds      REAL NOT NULL,
            created_at          TEXT NOT NULL
        );
        "#,
    )
    .map_err(|e| format!("Failed to initialize meetings schema: {}", e))?;

    super::align::ensure_schema(conn)?;
    let _ = conn.execute("ALTER TABLE meetings ADD COLUMN transcription_model TEXT", []);
    // Incremental column migrations for existing databases
    let _ = conn.execute("ALTER TABLE meeting_turns ADD COLUMN candidate_snippets TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE meeting_turns ADD COLUMN current_snippet_idx INTEGER DEFAULT 0",
        [],
    );
    let _ = conn.execute("ALTER TABLE speaker_vault ADD COLUMN embedding_json TEXT", []);
    let _ = conn.execute("ALTER TABLE speaker_vault ADD COLUMN candidate_snippets TEXT", []);
    // Number of meetings a vault person appeared in (sample_count = voice clips averaged).
    let _ = conn.execute(
        "ALTER TABLE speaker_vault ADD COLUMN meeting_count INTEGER NOT NULL DEFAULT 0",
        [],
    );
    // Recordings joined into this meeting (restarting the same call continues it).
    let _ = conn.execute("ALTER TABLE meetings ADD COLUMN parts INTEGER NOT NULL DEFAULT 1", []);
    let _ = conn.execute("ALTER TABLE meetings ADD COLUMN recording_sources TEXT", []);
    // The computer that recorded it (sync folder device id); NULL = this computer.
    let _ = conn.execute("ALTER TABLE meetings ADD COLUMN origin_device TEXT", []);
    // Older versions did not track review saves. Mark their existing meetings
    // reviewed, preserving metadata rather than risking loss of edits that cannot
    // be distinguished from generated notes. The column's default stays 0 so
    // meetings saved from now on start unreviewed; only the rows present when
    // the column is first added are marked.
    if conn
        .execute(
            "ALTER TABLE meetings ADD COLUMN reviewed INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .is_ok()
    {
        conn.execute("UPDATE meetings SET reviewed = 1", [])
            .map_err(|e| format!("Failed to migrate meeting reviews: {}", e))?;
    }

    super::voice_bank::ensure_voice_bank_schema(conn)
}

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
    let voice = crate::diarization::voice_sample_path(snippet_path);
    crate::speaker_embedding::embedding_from_wav(&voice.to_string_lossy())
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
    crate::speaker_embedding::get_speaker_engine()
        .lock()
        .map(|e| e.uses_neural_model())
        .unwrap_or(false)
}

fn new_vault_id() -> String {
    format!("person_{}_{:04x}", Utc::now().timestamp_millis(), rand::random::<u16>())
}

/// Adds one meeting's voice sample to an existing vault person.
fn record_vault_appearance(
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
        super::voice_bank::add_voiceprint(conn, vault_id, new, snippet, meeting_id)?;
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

pub fn load_vault_embeddings_internal(
    conn: &Connection,
) -> AppResult<Vec<crate::speaker_embedding::VaultSpeakerEmbedding>> {
    let mut stmt = conn.prepare(
        r#"
            SELECT id, name, embedding_json, snippet_path
            FROM speaker_vault
            WHERE embedding_json IS NOT NULL AND embedding_json != ''
            "#,
    )?;

    let rows = stmt.query_map([], |row| {
        let id: String = row.get(0)?;
        let name: String = row.get(1)?;
        let emb_str: String = row.get(2)?;
        let snippet_path: Option<String> = row.get(3)?;
        let embedding: Vec<f32> = serde_json::from_str(&emb_str).unwrap_or_default();
        Ok(crate::speaker_embedding::VaultSpeakerEmbedding {
            speaker_id: id,
            display_name: name,
            embedding,
            snippet_path,
        })
    })?;

    let mut list = Vec::new();
    for entry in rows.flatten() {
        if !entry.embedding.is_empty() {
            list.push(entry);
        }
    }
    Ok(list)
}

pub fn open_connection() -> AppResult<Connection> {
    crate::db::open_app_db(&get_db_path()?).map_err(AppError::from)
}

/// Meetings saved before playback copies existed still point at their raw WAV
/// (~1.4 GB/hour). Converts each to the small Opus copy and repoints the row.
/// Returns how many were converted.
pub fn compress_legacy_meeting_audio(conn: &Connection) -> usize {
    let rows: Vec<(i64, String)> = conn
        .prepare("SELECT id, audio_path FROM meetings WHERE lower(audio_path) LIKE '%.wav'")
        .and_then(|mut stmt| {
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map(|it| it.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    let mut converted = 0;
    for (id, wav) in rows {
        let wav_path = std::path::Path::new(&wav);
        if !wav_path.exists() {
            continue;
        }
        if convert_meeting_audio(conn, id, wav_path).is_ok() {
            converted += 1;
        }
    }
    converted
}

fn audio_is_referenced(conn: &Connection, path: &std::path::Path) -> AppResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE audio_path = ?1)",
        params![path.to_string_lossy()],
        |r| r.get(0),
    )
    .map_err(AppError::from)
}

/// An import first joins its recordings into one working WAV (about 1 GB an
/// hour). When the import fails or is stopped nothing uses that copy, as the
/// original files are untouched. Deletes it unless a meeting already points at
/// it. Returns whether it was removed.
pub(crate) fn remove_unused_import_audio(conn: &Connection, wav: &std::path::Path) -> bool {
    if !wav.is_file() || audio_is_referenced(conn, wav).unwrap_or(true) {
        return false;
    }
    std::fs::remove_file(wav).is_ok()
}

/// Working copies left by an import the app never got to clean up (a crash or
/// force quit). Only `import_*.wav` files no meeting refers to, untouched for
/// `min_age`, so a running import's copy is never taken. Returns bytes freed.
pub fn remove_orphaned_import_audio(
    conn: &Connection,
    audio_dir: &std::path::Path,
    min_age: std::time::Duration,
) -> u64 {
    let Ok(entries) = std::fs::read_dir(audio_dir) else {
        return 0;
    };
    let mut freed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("import_") || !name.to_ascii_lowercase().ends_with(".wav") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let idle = meta.modified().ok().and_then(|m| m.elapsed().ok()).unwrap_or_default();
        if idle < min_age {
            continue;
        }
        if remove_unused_import_audio(conn, &path) {
            freed += meta.len();
        }
    }
    freed
}

/// Imports made before file-name dates were read were dated by import time.
/// For meetings whose recordings carry no date at all, take the date from the
/// file names (e.g. "70-2026-09-14-11-02-30.mp3"). Only fills missing dates:
/// a meeting with any embedded or already-filled date is left alone.
pub(crate) fn redate_meetings_from_file_names(conn: &Connection) -> usize {
    let rows: Vec<(i64, String)> = match conn.prepare("SELECT id, recording_sources FROM meetings WHERE recording_sources IS NOT NULL AND recording_sources != '[]'")
        .and_then(|mut stmt| stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>())
    {
        Ok(rows) => rows,
        Err(_) => return 0,
    };
    let mut fixed = 0;
    for (id, json) in rows {
        let Ok(mut sources) = serde_json::from_str::<Vec<crate::recording_import::RecordingSource>>(&json) else {
            continue;
        };
        if sources.is_empty() || sources.iter().any(|s| s.recorded_start.is_some()) {
            continue;
        }
        let mut earliest: Option<chrono::DateTime<Utc>> = None;
        for source in &mut sources {
            let Some((date, how)) = crate::recording_import::filename_date(std::path::Path::new(&source.name)) else {
                continue;
            };
            source.recorded_start = Some(date.to_rfc3339());
            source.recorded_end = date
                .checked_add_signed(chrono::Duration::milliseconds(source.duration_ms as i64))
                .map(|d| d.to_rfc3339());
            source.timestamp_source = Some(how);
            earliest = Some(earliest.map_or(date, |e| e.min(date)));
        }
        let Some(earliest) = earliest else { continue };
        let Ok(json) = serde_json::to_string(&sources) else {
            continue;
        };
        if conn
            .execute(
                "UPDATE meetings SET created_at = ?1, recording_sources = ?2 WHERE id = ?3",
                params![earliest.to_rfc3339(), json, id],
            )
            .unwrap_or(0)
            == 1
        {
            fixed += 1;
        }
    }
    fixed
}

/// Playback copies made before they were stereo play only on the centre
/// channel of surround outputs (silent over Jump Desktop). Rewrites each one in
/// place, so stored paths stay valid. A file that cannot be replaced now (open
/// in a player on Windows) is retried on the next launch.
/// Returns how many copies were upgraded, or `None` if any could not be
/// checked (so the pass runs again next launch).
pub fn upgrade_mono_meeting_playback(conn: &Connection) -> Option<usize> {
    let paths: Vec<String> = conn
        .prepare("SELECT audio_path FROM meetings WHERE lower(audio_path) LIKE '%.webm'")
        .and_then(|mut stmt| {
            stmt.query_map([], |r| r.get(0))
                .map(|it| it.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    let mut upgraded = 0;
    let mut complete = true;
    for path in paths {
        let path = std::path::Path::new(&path);
        if !path.is_file() {
            continue;
        }
        match crate::meeting_audio::upgrade_mono_playback(path) {
            Ok(true) => upgraded += 1,
            Ok(false) => {}
            Err(e) => {
                complete = false;
                log::warn!("[WARN] Could not make meeting playback stereo: {e}");
            }
        }
    }
    complete.then_some(upgraded)
}

/// Marker for one-time startup migrations, in the app's data folder: present
/// once the migration has finished for every existing meeting.
pub fn migration_done_marker(name: &str) -> Option<std::path::PathBuf> {
    crate::storage::app_data_root()
        .ok()
        .map(|root| root.join("migrations").join(name))
}

/// Keep the WAV until the new path has been committed to SQLite. A failed
/// conversion or DB update leaves the original meeting playable and retryable.
pub fn convert_meeting_audio(conn: &Connection, id: i64, wav: &std::path::Path) -> AppResult<()> {
    // Startup migration can overlap a recording's completion. Each attempt
    // owns its output so losing the DB race can only delete its own file.
    let destination = wav.with_extension(format!("{:032x}.webm", rand::random::<u128>()));
    let webm = crate::meeting_audio::compress_for_playback_to(wav, &destination)?;
    let updated = conn
        .execute(
            "UPDATE meetings SET audio_path = ?1 WHERE id = ?2 AND audio_path = ?3",
            params![webm.to_string_lossy(), id, wav.to_string_lossy()],
        )
        .map_err(|e| format!("Failed to update meeting audio path: {}", e))
        .and_then(|changed| {
            if changed == 1 {
                Ok(())
            } else {
                Err("Meeting audio path changed before conversion".into())
            }
        });
    if let Err(error) = updated {
        let _ = std::fs::remove_file(&webm);
        return Err(error.into());
    }
    if let Err(e) = std::fs::remove_file(wav) {
        log::warn!("[WARN] Could not remove old meeting WAV {}: {}", wav.display(), e);
    }
    Ok(())
}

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
    /// The computer that recorded it (sync folder device id); None = this computer.
    #[serde(default)]
    pub origin_device: Option<String>,
}

/// About 50 characters either side of the first case-insensitive match.
fn match_excerpt(text: &str, needle: &str) -> String {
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
    pub word_timings: Vec<super::align::TurnWordTiming>,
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
    pub recording_sources: Vec<crate::recording_import::RecordingSource>,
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
fn file_exists(path: &Option<String>) -> bool {
    path.as_deref().is_some_and(|p| std::path::Path::new(p).exists())
}

/// Drops clips whose files are gone from a turn (or vault person); returns how
/// many were dropped. The selected clip falls back to the first one left.
fn drop_missing_clips(snippet: &mut Option<String>, candidates: &mut Vec<String>, idx: Option<&mut usize>) -> usize {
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

pub fn stored_turns(conn: &Connection, meeting_id: i64) -> Vec<StoredTurn> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT speaker_id, speaker_name, start_ms, end_ms, channel, snippet_path, candidate_snippets \
         FROM meeting_turns WHERE meeting_id = ?1 ORDER BY start_ms",
    ) else {
        return Vec::new();
    };
    stmt.query_map(params![meeting_id], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
        ))
    })
    .map(|rows| rows.filter_map(Result::ok).collect())
    .unwrap_or_default()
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
    let old_turns = stored_turns(conn, meeting_id);
    let old_audio: Option<String> = conn
        .query_row(
            "SELECT audio_path FROM meetings WHERE id = ?1",
            params![meeting_id],
            |r| r.get(0),
        )
        .map_err(|e| format!("Meeting {meeting_id} not found: {e}"))?;
    let title: String = conn
        .query_row("SELECT title FROM meetings WHERE id = ?1", params![meeting_id], |r| {
            r.get(0)
        })
        .unwrap_or_default();

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Failed to begin meeting transaction: {}", e))?;
    let mut summary_output = extract_summary_metadata(turns, &title);
    let (reviewed, previous_duration, category, summary, actions): (bool, i64, String, Option<String>, Option<String>) =
        tx.query_row(
            "SELECT reviewed, duration_ms, category, summary, action_items FROM meetings WHERE id = ?1",
            [meeting_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|e| format!("Failed to read meeting review: {e}"))?;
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
            action_items = ?6, category = ?7, speaker_count = ?8, parts = parts + 1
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
    tx.execute("DELETE FROM meeting_turns WHERE meeting_id = ?1", params![meeting_id])
        .map_err(|e| format!("Failed to clear meeting turns: {}", e))?;
    // The old turns are gone, so their merges can no longer be undone.
    tx.execute(
        "DELETE FROM meeting_speaker_merges WHERE meeting_id = ?1",
        params![meeting_id],
    )
    .map_err(|e| format!("Failed to clear speaker merges: {}", e))?;
    insert_turns(&tx, meeting_id, turns)?;
    super::meeting_actions::reanchor_actions(&tx, meeting_id, &mut summary_output.action_items)?;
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
    } = *meeting;
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Failed to begin meeting transaction: {}", e))?;
    // Random suffix: two meetings saved within the same millisecond must not collide.
    let session_id = format!(
        "call_{}_{}_{:06x}",
        Utc::now().timestamp_millis(),
        std::process::id(),
        rand::random::<u32>() & 0xff_ffff
    );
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformCount {
    pub platform: String,
    pub count: i64,
}

// ── Tauri Commands ──────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_meeting_platform_counts() -> AppResult<Vec<PlatformCount>> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = open_connection()?;
        let mut stmt = conn
            .prepare("SELECT platform, COUNT(*) FROM meetings GROUP BY platform ORDER BY COUNT(*) DESC")
            .map_err(|e| format!("Failed to prepare platform counts query: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok(PlatformCount {
                    platform: row.get(0)?,
                    count: row.get(1)?,
                })
            })
            .map_err(|e| format!("Failed to execute query: {}", e))?;

        let mut counts = Vec::new();
        for item in rows.flatten() {
            counts.push(item);
        }
        Ok(counts)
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
) -> AppResult<Vec<MeetingSummaryRecord>> {
    tauri::async_runtime::spawn_blocking(move || {
        list_meetings_in(&open_connection()?, search, category, platform, limit, offset)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

pub(crate) fn list_meetings_in(
    conn: &Connection,
    search: Option<String>,
    category: Option<String>,
    platform: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> AppResult<Vec<MeetingSummaryRecord>> {
    let limit_val = limit.unwrap_or(50) as i64;
    let offset_val = offset.unwrap_or(0) as i64;

    let mut query = "SELECT id, session_id, title, platform, app_name, url, created_at, duration_ms, category, speaker_count, substr(transcript_raw, 1, 141), action_items, audio_path, origin_device FROM meetings WHERE 1=1".to_string();
    let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if let Some(ref cat) = category {
        if !cat.trim().is_empty() && cat.to_lowercase() != "all" {
            query.push_str(" AND category = ?");
            param_values.push(Box::new(cat.clone()));
        }
    }

    if let Some(ref plat) = platform {
        if !plat.trim().is_empty() && plat.to_lowercase() != "all" {
            query.push_str(" AND LOWER(platform) = LOWER(?)");
            param_values.push(Box::new(plat.trim().to_string()));
        }
    }

    if let Some(ref s) = search {
        if !s.trim().is_empty() {
            query.push_str(" AND (title LIKE ? ESCAPE '\\' OR transcript_raw LIKE ? ESCAPE '\\' OR EXISTS (SELECT 1 FROM meeting_tags WHERE meeting_tags.meeting_id = meetings.id AND tag LIKE ? ESCAPE '\\'))");
            // "100%" or "file_name" are text to find, not LIKE wildcards.
            let pattern = format!(
                "%{}%",
                s.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
            );
            param_values.push(Box::new(pattern.clone()));
            param_values.push(Box::new(pattern.clone()));
            param_values.push(Box::new(pattern));
        }
    }

    query.push_str(" ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?");
    param_values.push(Box::new(limit_val));
    param_values.push(Box::new(offset_val));

    let mut stmt = conn
        .prepare(&query)
        .map_err(|e| format!("Failed to prepare query: {}", e))?;

    let params_refs: Vec<&dyn rusqlite::ToSql> = param_values.iter().map(|b| b.as_ref()).collect();

    let rows = stmt
        .query_map(params_refs.as_slice(), |row| {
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
                origin_device,
                match_ms: None,
                match_text: None,
                match_speaker: None,
            })
        })
        .map_err(|e| format!("Query failed: {}", e))?;

    let mut records = Vec::new();
    for rec in rows.flatten() {
        records.push(rec);
    }

    if let Some(needle) = search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let pattern = format!(
            "%{}%",
            needle.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
        );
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
        if let Err(error) = super::voice_bank::label_known_speakers_in(&conn, Some(meeting_id)) {
            log::warn!("Could not refresh saved speaker identities: {error}");
        }

        let mut stmt = conn
            .prepare(
                r#"
                SELECT id, session_id, title, platform, app_name, url, created_at,
                       duration_ms, audio_path, transcript_raw, summary, action_items,
                       category, speaker_count, transcription_model, recording_sources
                FROM meetings WHERE id = ?1
                "#,
            )
            .map_err(|e| format!("Query error: {}", e))?;

        let meeting = stmt
            .query_row(params![meeting_id], |row| {
                let id: i64 = row.get(0)?;
                let session_id: String = row.get(1)?;
                let title: String = row.get(2)?;
                let platform: String = row.get(3)?;
                let app_name: String = row.get(4)?;
                let url: String = row.get(5)?;
                let created_at: String = row.get(6)?;
                let duration_ms: i64 = row.get(7)?;
                let audio_path: Option<String> = row.get(8)?;
                let transcript_raw: String = row.get(9)?;
                let summary_raw: Option<String> = row.get(10)?;
                let actions_raw: Option<String> = row.get(11)?;
                let category: String = row.get(12)?;
                let speaker_count: i64 = row.get(13)?;
                let transcription_model: Option<String> = row.get(14)?;
                let recording_sources: Option<String> = row.get(15)?;

                let summary = summary_raw
                    .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                    .unwrap_or_default();
                let action_items = actions_raw
                    .and_then(|a| serde_json::from_str::<Vec<ActionItem>>(&a).ok())
                    .unwrap_or_default();

                Ok((
                    id,
                    session_id,
                    title,
                    platform,
                    app_name,
                    url,
                    created_at,
                    duration_ms,
                    audio_path,
                    transcript_raw,
                    summary,
                    action_items,
                    category,
                    speaker_count,
                    transcription_model,
                    recording_sources,
                ))
            })
            .map_err(|e| format!("Meeting not found: {}", e))?;

        // Query conversational turns
        let mut turn_stmt = conn
            .prepare(
                r#"
                SELECT speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path,
                       candidate_snippets, current_snippet_idx, id
                FROM meeting_turns WHERE meeting_id = ?1 ORDER BY start_ms ASC, id ASC
                "#,
            )
            .map_err(|e| format!("Turn query error: {}", e))?;

        let turn_rows = turn_stmt
            .query_map(params![meeting_id], |row| {
                let cand_str: Option<String> = row.get(7)?;
                let cand_vec: Vec<String> = cand_str.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
                let cur_idx: i64 = row.get(8).unwrap_or(0);

                Ok((
                    row.get::<_, i64>(9)?,
                    DiarizedTurn {
                        speaker_id: row.get(0)?,
                        speaker_name: row.get(1)?,
                        start_ms: row.get::<_, i64>(2)? as u64,
                        end_ms: row.get::<_, i64>(3)? as u64,
                        channel: row.get::<_, i64>(4)? as u8,
                        text: row.get(5)?,
                        snippet_path: row.get(6)?,
                        candidate_snippets: cand_vec,
                        current_snippet_idx: cur_idx.max(0) as usize,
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
        let audio_missing = meeting.8.is_some() && !file_exists(&meeting.8);
        if audio_missing || clips_missing > 0 {
            log::info!(
                "[MEETINGS] Meeting #{}: audio missing={audio_missing}, {clips_missing} speaker clip(s) missing",
                meeting.0
            );
        }

        let origin_device: Option<String> = conn
            .query_row("SELECT origin_device FROM meetings WHERE id = ?1", [meeting_id], |r| {
                r.get(0)
            })
            .unwrap_or(None);
        Ok(MeetingDetailRecord {
            origin_device,
            word_timings: super::align::load_timings(&conn, meeting_id, meeting.8.as_deref())?,
            turn_ids,
            transcription_model: meeting.14,
            id: meeting.0,
            session_id: meeting.1,
            title: meeting.2,
            platform: meeting.3,
            app_name: meeting.4,
            url: meeting.5,
            created_at: meeting.6,
            duration_ms: meeting.7,
            audio_path: meeting.8,
            transcript_raw: meeting.9,
            summary: meeting.10,
            action_items: meeting.11,
            category: meeting.12,
            speaker_count: meeting.13,
            turns,
            recording_sources: meeting
                .15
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
    speaker_id: String,
    new_name: String,
}

#[tauri::command]
pub async fn update_meeting_title(meeting_id: i64, title: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || update_meeting_title_in(&open_connection()?, meeting_id, &title))
        .await?
}

fn update_meeting_title_in(conn: &Connection, meeting_id: i64, title: &str) -> AppResult<()> {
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
            if let Err(error) = super::voice_bank::label_known_speakers_in(&conn, Some(meeting_id)) {
                log::warn!("Could not refresh this meeting's speaker identities: {error}");
            }
        }
        Ok::<_, String>(!speaker_renames.is_empty())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
    .map(|renamed| {
        if renamed {
            super::voice_bank::relabel_all_meetings_in_background();
        }
    })
    .map_err(AppError::from)
}

fn save_meeting_review_internal(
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
    for rename in speaker_renames {
        let name = rename.new_name.trim();
        if name.is_empty() {
            return Err("Speaker name cannot be empty".into());
        }
        rename_speaker_internal(&tx, meeting_id, &rename.speaker_id, name, true)?;
    }
    let changed = tx.execute(
        "UPDATE meetings SET title = ?1, category = ?2, summary = ?3, action_items = ?4, reviewed = 1 WHERE id = ?5",
        params![title, category, sum_json, act_json, meeting_id],
    ).map_err(|e| format!("Failed to update meeting: {}", e))?;
    if changed == 0 {
        return Err("Meeting no longer exists".into());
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
    let (title, created_at, duration_ms, transcript, model, sources): (String, String, i64, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT title, created_at, duration_ms, transcript_raw, transcription_model, recording_sources FROM meetings WHERE id = ?1",
            params![meeting_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .map_err(|_| "Meeting no longer exists".to_string())?;
    let sources: Vec<crate::recording_import::RecordingSource> = sources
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
    let engine = super::meeting_import::engine_for_model(model.as_deref(), crate::types::ASREngine::Whisper).id();
    let file_id = super::history::save_file_transcript_from_meeting(
        conn,
        super::history::NewHistoryRow {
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
    tx.execute("DELETE FROM meeting_turns WHERE meeting_id = ?1", params![meeting_id])
        .map_err(|e| format!("Failed to delete turns: {}", e))?;
    tx.execute(
        "DELETE FROM meeting_speaker_merges WHERE meeting_id = ?1",
        params![meeting_id],
    )
    .map_err(|e| format!("Failed to delete speaker merges: {}", e))?;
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
    super::voice_bank::relabel_all_meetings_in_background();
    Ok(())
}

fn rename_vault_speaker_internal(conn: &Connection, speaker_id: &str, name: &str) -> AppResult<()> {
    let tx = conn.unchecked_transaction()?;
    rename_vault_speaker_in(&tx, speaker_id, name)?;
    tx.commit().map_err(AppError::from)
}

fn rename_vault_speaker_in(conn: &Connection, speaker_id: &str, name: &str) -> AppResult<()> {
    // Two people with one name can't be told apart, and naming a caller links
    // them to the person with that name: refuse instead of making a twin.
    let taken: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_vault WHERE lower(name) = lower(?1) AND id != ?2)",
        params![name, speaker_id],
        |r| r.get(0),
    )?;
    if taken {
        return Err(format!(
            "Someone else in the Speaker Vault is already called \"{name}\". Choose a different name."
        )
        .into());
    }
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
        let mut stmt = conn.prepare("SELECT id, turns_json FROM meeting_speaker_merges WHERE from_speaker_id = ?1")?;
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

fn assign_meeting_turns_internal(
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
    tx.commit().map_err(AppError::from)
}

pub(crate) fn save_transcription_model(conn: &Connection, meeting_id: i64, model: Option<&str>) -> AppResult<()> {
    conn.execute(
        "UPDATE meetings SET transcription_model=?1 WHERE id=?2",
        params![model, meeting_id],
    )?;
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
            if let Err(error) = super::voice_bank::label_known_speakers_in(&conn, Some(meeting_id)) {
                log::warn!("Could not refresh this meeting's speaker identities: {error}");
            }
        }
        Ok::<_, String>(())
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))??;
    if update_vault {
        super::voice_bank::relabel_all_meetings_in_background();
    }
    Ok(())
}

/// Renames a speaker in one meeting and, with `update_vault`, links them to a
/// vault person:
///
///   * already a vault person (voice matched)  -> renames that person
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
    // Review saves already own a transaction; standalone renames need the same
    // all-or-nothing behavior for local turns, vault identity and linked turns.
    if conn.is_autocommit() {
        let tx = conn.unchecked_transaction()?;
        rename_speaker_internal(&tx, meeting_id, speaker_id, new_name, update_vault)?;
        return tx.commit().map_err(AppError::from);
    }
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("Speaker name cannot be empty".into());
    }
    let changed = conn
        .execute(
            "UPDATE meeting_turns SET speaker_name = ?1 WHERE meeting_id = ?2 AND speaker_id = ?3",
            params![new_name, meeting_id, speaker_id],
        )
        .map_err(|e| format!("Failed to rename speaker: {}", e))?;
    if changed == 0 {
        return Err("That speaker is no longer in this meeting".into());
    }

    if !update_vault {
        return Ok(());
    }
    let is_person: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_vault WHERE id=?1)",
        params![speaker_id],
        |r| r.get(0),
    )?;
    if is_person {
        return rename_vault_speaker_in(conn, speaker_id, new_name);
    }
    // Voiceprints need the speaker recognition model (Settings → Models); without
    // it the rename applies to this meeting only.
    if !speaker_model_installed() {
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
            params![meeting_id, speaker_id],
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
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM speaker_vault WHERE lower(name) = lower(?1) ORDER BY last_seen DESC, id LIMIT 1",
            params![new_name],
            |row| row.get(0),
        )
        .ok();
    let person_id = match existing {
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
                super::voice_bank::add_voiceprint(conn, &id, emb, snippet.as_deref(), Some(meeting_id))?;
            }
            id
        }
    };
    conn.execute(
        "UPDATE meeting_turns SET speaker_id = ?1 WHERE meeting_id = ?2 AND speaker_id = ?3",
        params![person_id, meeting_id, speaker_id],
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
}

/// Merges the user can undo in a meeting, newest first.
fn speaker_merges(conn: &Connection, meeting_id: i64) -> AppResult<Vec<SpeakerMergeRecord>> {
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
    let moved: Vec<MergedTurn> = {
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
        super::voice_bank::forget_person_in(&conn, &speaker_id);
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
fn cycle_speaker_turn_snippet_in(conn: &Connection, meeting_id: i64, speaker_id: &str) -> AppResult<(String, usize)> {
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
fn next_existing_snippet(candidates: &[String], current: Option<&str>) -> Option<(String, usize)> {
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
fn cycle_vault_snippet_in(conn: &Connection, speaker_id: &str) -> AppResult<(String, usize)> {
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

#[tauri::command]
pub async fn export_meeting_notes(meeting_id: i64, format: String) -> AppResult<String> {
    let detail = get_meeting_detail(meeting_id).await?;
    render_meeting_notes(&detail, &format)
}

/// Writes a meeting's notes to `path`, the file chosen in the Save dialog.
/// (The webview cannot download a generated file itself on macOS.)
#[tauri::command]
pub async fn save_meeting_notes(meeting_id: i64, format: String, path: String) -> AppResult<()> {
    let detail = get_meeting_detail(meeting_id).await?;
    let notes = render_meeting_notes(&detail, &format)?;
    write_notes(Path::new(&path), &notes)
}

fn write_notes(path: &Path, notes: &str) -> AppResult<()> {
    std::fs::write(path, notes)
        .map_err(|e| format!("Couldn't write {}: {}", path.display(), e))
        .map_err(AppError::from)
}

/// " (@name)" for an action item's assignee, nothing when it has none.
fn assignee_suffix(assignee: &str, markdown: bool) -> String {
    match assignee.trim() {
        "" => String::new(),
        name if markdown => format!(" — *Assignee: @{name}*"),
        name => format!(" (@{name})"),
    }
}

/// A meeting's notes as JSON, plain text or Markdown (the default).
fn render_meeting_notes(detail: &MeetingDetailRecord, format: &str) -> AppResult<String> {
    let stamp = |ms: u64| format!("{:02}:{:02}", ms / 60000, (ms % 60000) / 1000);
    match format.to_lowercase().as_str() {
        "json" => serde_json::to_string_pretty(detail).map_err(AppError::from),
        "txt" | "text" => {
            let mut out = format!(
                "TITLE: {}\nCATEGORY: {}\nDATE: {}\n\n",
                detail.title, detail.category, detail.created_at
            );
            out.push_str("SUMMARY:\n");
            for s in &detail.summary {
                out.push_str(&format!("• {}\n", s));
            }
            out.push_str("\nACTION ITEMS:\n");
            for a in &detail.action_items {
                out.push_str(&format!(
                    "[{}] {}{}\n",
                    if a.status == "done" { "X" } else { " " },
                    a.task,
                    assignee_suffix(&a.assignee, false)
                ));
            }
            out.push_str("\nTRANSCRIPT:\n");
            for t in &detail.turns {
                out.push_str(&format!("[{}] {}: {}\n", stamp(t.start_ms), t.speaker_name, t.text));
            }
            Ok(out)
        }
        _ => {
            let mut md = format!(
                "# {}\n\n**Category**: `{}` • **Date**: {}\n\n",
                detail.title, detail.category, detail.created_at
            );
            md.push_str("## 📋 Executive Summary\n\n");
            for s in &detail.summary {
                md.push_str(&format!("- {}\n", s));
            }
            md.push_str("\n## ✅ Action Items\n\n");
            for a in &detail.action_items {
                md.push_str(&format!(
                    "- [{}] **{}**{}\n",
                    if a.status == "done" { "x" } else { " " },
                    a.task,
                    assignee_suffix(&a.assignee, true)
                ));
            }
            md.push_str("\n## 🎙️ Diarized Transcript\n\n");
            for t in &detail.turns {
                md.push_str(&format!("**{} {}**: {}\n\n", stamp(t.start_ms), t.speaker_name, t.text));
            }
            Ok(md)
        }
    }
}

// ── Meeting Detector Wrapper Commands ───────────────────────────────────────

#[tauri::command]
pub async fn scan_active_meetings(state: State<'_, AudioState>) -> AppResult<Vec<MeetingInfo>> {
    // Scanning blocks (browser accessibility walk, osascript): keep it off the
    // async runtime's workers.
    let detector = state.meeting_detector.clone();
    tauri::async_runtime::spawn_blocking(move || detector.scan())
        .await
        .map_err(|e| format!("scan_active_meetings task failed: {e}"))
        .map_err(AppError::from)
}

#[tauri::command]
pub async fn get_meeting_detection_status(state: State<'_, AudioState>) -> AppResult<MeetingDetectionStatus> {
    Ok(state.meeting_detector.get_status())
}

#[tauri::command]
pub async fn start_meeting_detection(app: AppHandle, state: State<'_, AudioState>) -> AppResult<()> {
    state.meeting_detector.start_watching(app).map_err(AppError::from)
}

#[tauri::command]
pub async fn stop_meeting_detection(state: State<'_, AudioState>) -> AppResult<()> {
    state.meeting_detector.stop_watching();
    Ok(())
}

#[tauri::command]
pub async fn set_audio_source_mode(mode: String, state: State<'_, AudioState>) -> AppResult<()> {
    let source = crate::types::CallAudioSource::parse(&mode);
    *state.audio_source_mode.lock_or_recover() = source;
    log::info!("[INFO] Audio source mode set to: {}", source.as_str());
    Ok(())
}

#[tauri::command]
pub async fn get_audio_source_mode(state: State<'_, AudioState>) -> AppResult<String> {
    Ok(state.audio_source_mode.lock_or_recover().as_str().to_string())
}

#[tauri::command]
pub async fn set_auto_record_meetings(enabled: bool, app: AppHandle, state: State<'_, AudioState>) -> AppResult<()> {
    if state.auto_record_meetings.swap(enabled, Ordering::SeqCst) != enabled {
        let _ = app.emit(crate::events::AUTO_RECORD_MEETINGS_CHANGED, enabled);
    }
    log::info!("[INFO] Auto-record meetings set to: {}", enabled);
    Ok(())
}

#[tauri::command]
pub async fn get_auto_record_meetings(state: State<'_, AudioState>) -> AppResult<bool> {
    Ok(state.auto_record_meetings.load(Ordering::SeqCst))
}

/// Minutes after stopping in which recording the same call again continues the
/// meeting (0 = always save a new meeting).
#[tauri::command]
pub fn get_meeting_continue_minutes() -> u64 {
    crate::meeting_continuation::window_minutes()
}

#[tauri::command]
pub fn set_meeting_continue_minutes(minutes: u64) -> u64 {
    crate::meeting_continuation::set_window_minutes(minutes)
}

/// Cosine threshold for recognising Speaker Vault people in new meetings.
#[tauri::command]
pub fn get_speaker_match_threshold() -> f32 {
    crate::speaker_embedding::match_threshold()
}

/// Returns the threshold actually applied (clamped).
#[tauri::command]
pub fn set_speaker_match_threshold(value: f32) -> f32 {
    crate::speaker_embedding::set_match_threshold(value)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod vault_and_export_tests;

pub(crate) fn turn_revision(conn: &Connection, meeting_id: i64) -> AppResult<String> {
    let mut stmt = conn.prepare("SELECT id,speaker_id,speaker_name,start_ms,end_ms,channel,text,snippet_path,candidate_snippets,COALESCE(current_snippet_idx,0) FROM meeting_turns WHERE meeting_id=?1 ORDER BY id")?;
    let rows = stmt.query_map(params![meeting_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, i64>(9)?,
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
    tx.execute("DELETE FROM meeting_turns WHERE meeting_id=?1", params![meeting_id])?;
    tx.execute(
        "DELETE FROM meeting_speaker_merges WHERE meeting_id=?1",
        params![meeting_id],
    )?;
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

#[cfg(test)]
mod reseparation_tests;

#[derive(Debug, Serialize)]
pub struct DuplicateMeetingGroup {
    pub kind: String,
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

fn duplicate_meetings_in(conn: &Connection) -> AppResult<MeetingDuplicateReport> {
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
            kind: "identical_recording".into(),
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
                    kind: "matching_transcript".into(),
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

#[cfg(test)]
mod duplicate_check_tests;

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

fn save_tags_in(conn: &Connection, meeting_id: i64, tags: Vec<String>) -> AppResult<Vec<String>> {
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

#[cfg(test)]
mod history_persistence_tests;

#[cfg(test)]
mod meeting_list_tests;

#[cfg(test)]
mod manual_passage_tests;

#[cfg(test)]
mod audit_retention_tests;
