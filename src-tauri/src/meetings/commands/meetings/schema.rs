use crate::app::error::{AppError, AppResult};
use chrono::Utc;
use rusqlite::{params, Connection};
use std::path::PathBuf;

fn get_db_path() -> AppResult<PathBuf> {
    let base = crate::library::storage::app_data_root()?;
    if let Err(e) = std::fs::create_dir_all(&base) {
        return Err(format!("Failed to create Taurscribe data directory: {}", e).into());
    }
    Ok(base.join("transcript_history.db"))
}

pub fn get_meetings_dir() -> AppResult<PathBuf> {
    let dir = crate::library::storage::resolve_dir(crate::library::storage::Area::Recordings)?;
    let _ = std::fs::create_dir_all(dir.join("audio"));
    let _ = std::fs::create_dir_all(dir.join("snippets"));
    Ok(dir)
}

/// Runs one `ALTER TABLE … ADD COLUMN`. True when the column was added, false
/// when an earlier version already added it. Any other failure (a busy or full
/// disk, say) is an error, so the schema isn't stamped as upgraded without it.
pub(crate) fn add_column(conn: &Connection, sql: &str) -> AppResult<bool> {
    match conn.execute(sql, []) {
        Ok(_) => Ok(true),
        Err(e) if e.to_string().contains("duplicate column name") => Ok(false),
        Err(e) => Err(format!("Failed to upgrade the meetings database ({sql}): {e}").into()),
    }
}

pub fn ensure_meetings_schema(conn: &Connection) -> AppResult<()> {
    crate::library::commands::library::ensure_bookmark_schema(conn)?;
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

    super::super::align::ensure_schema(conn)?;
    add_column(conn, "ALTER TABLE meetings ADD COLUMN transcription_model TEXT")?;
    // Incremental column migrations for existing databases
    add_column(conn, "ALTER TABLE meeting_turns ADD COLUMN candidate_snippets TEXT")?;
    add_column(
        conn,
        "ALTER TABLE meeting_turns ADD COLUMN current_snippet_idx INTEGER DEFAULT 0",
    )?;
    add_column(conn, "ALTER TABLE speaker_vault ADD COLUMN embedding_json TEXT")?;
    add_column(conn, "ALTER TABLE speaker_vault ADD COLUMN candidate_snippets TEXT")?;
    // Number of meetings a vault person appeared in (sample_count = voice clips averaged).
    add_column(
        conn,
        "ALTER TABLE speaker_vault ADD COLUMN meeting_count INTEGER NOT NULL DEFAULT 0",
    )?;
    // Recordings joined into this meeting (restarting the same call continues it).
    add_column(conn, "ALTER TABLE meetings ADD COLUMN parts INTEGER NOT NULL DEFAULT 1")?;
    add_column(conn, "ALTER TABLE meetings ADD COLUMN recording_sources TEXT")?;
    // The computer that recorded it (sync folder device id); NULL = this computer.
    add_column(conn, "ALTER TABLE meetings ADD COLUMN origin_device TEXT")?;
    // File names of the untrimmed recordings a trim set aside.
    add_column(conn, "ALTER TABLE meetings ADD COLUMN trimmed_originals TEXT")?;
    // Archived meetings leave the list but keep everything, including the recording.
    add_column(
        conn,
        "ALTER TABLE meetings ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
    )?;
    // Older versions did not track review saves. Mark their existing meetings
    // reviewed, preserving metadata rather than risking loss of edits that cannot
    // be distinguished from generated notes. The column's default stays 0 so
    // meetings saved from now on start unreviewed; only the rows present when
    // the column is first added are marked.
    if add_column(
        conn,
        "ALTER TABLE meetings ADD COLUMN reviewed INTEGER NOT NULL DEFAULT 0",
    )? {
        conn.execute("UPDATE meetings SET reviewed = 1", [])
            .map_err(|e| format!("Failed to migrate meeting reviews: {}", e))?;
    }

    super::super::voice_bank::ensure_voice_bank_schema(conn)
}

pub fn open_connection() -> AppResult<Connection> {
    crate::library::db::open_app_db(&get_db_path()?).map_err(AppError::from)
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

/// Whether `name` is a recorded call's working copy as `process_meeting_at`
/// names it: `meeting_<millis>_<32 hex>.wav`. Older or other files never match.
pub(crate) fn is_meeting_working_copy_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("meeting_").and_then(|r| r.strip_suffix(".wav")) else {
        return false;
    };
    let Some((millis, hex)) = rest.split_once('_') else {
        return false;
    };
    !millis.is_empty()
        && millis.bytes().all(|b| b.is_ascii_digit())
        && hex.len() == 32
        && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether any meeting's audio is a file called `name`, wherever the stored
/// path says it lives (a storage move can leave a stale folder in the row).
fn audio_name_is_referenced(conn: &Connection, name: &str) -> AppResult<bool> {
    let suffix_slash = format!("/{name}");
    let suffix_backslash = format!("\\{name}");
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE audio_path = ?1 \
         OR substr(audio_path, -length(?2)) = ?2 OR substr(audio_path, -length(?3)) = ?3)",
        params![name, suffix_slash, suffix_backslash],
        |r| r.get(0),
    )
    .map_err(AppError::from)
}

/// Working copies of recorded calls left when the app quit while the call was
/// still being processed (the copy is only deleted by the processing job
/// itself). Removes only files named exactly as those copies are, that no
/// meeting refers to by name, and untouched for `min_age`. The caller must
/// make sure no meeting job is running. Returns bytes freed.
pub fn remove_orphaned_meeting_audio(
    conn: &Connection,
    audio_dir: &std::path::Path,
    min_age: std::time::Duration,
) -> u64 {
    let Ok(entries) = std::fs::read_dir(audio_dir) else {
        return 0;
    };
    let mut freed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_meeting_working_copy_name(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let idle = meta.modified().ok().and_then(|m| m.elapsed().ok()).unwrap_or_default();
        if idle < min_age {
            continue;
        }
        // Any doubt (a database error) keeps the file.
        if audio_name_is_referenced(conn, &name).unwrap_or(true) {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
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
        let Ok(mut sources) = serde_json::from_str::<Vec<crate::meetings::recording_import::RecordingSource>>(&json)
        else {
            continue;
        };
        if sources.is_empty() || sources.iter().any(|s| s.recorded_start.is_some()) {
            continue;
        }
        let mut earliest: Option<chrono::DateTime<Utc>> = None;
        for source in &mut sources {
            let Some((date, how)) =
                crate::meetings::recording_import::filename_date(std::path::Path::new(&source.name))
            else {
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
        match crate::meetings::meeting_audio::upgrade_mono_playback(path) {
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
    crate::library::storage::app_data_root()
        .ok()
        .map(|root| root.join("migrations").join(name))
}

/// Keep the WAV until the new path has been committed to SQLite. A failed
/// conversion or DB update leaves the original meeting playable and retryable.
pub fn convert_meeting_audio(conn: &Connection, id: i64, wav: &std::path::Path) -> AppResult<()> {
    // Startup migration can overlap a recording's completion. Each attempt
    // owns its output so losing the DB race can only delete its own file.
    let destination = wav.with_extension(format!("{:032x}.webm", rand::random::<u128>()));
    let webm = crate::meetings::meeting_audio::compress_for_playback_to(wav, &destination)?;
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
