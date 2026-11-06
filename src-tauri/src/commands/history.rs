use crate::error::{AppError, AppResult};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn get_history_db_path() -> AppResult<PathBuf> {
    let base = crate::storage::app_data_root()?;
    if let Err(e) = std::fs::create_dir_all(&base) {
        return Err(format!("Failed to create Taurscribe data directory: {}", e).into());
    }
    Ok(base.join("transcript_history.db"))
}

/// SQL expression deriving `kind` from `audio_source` (used for backfill and by
/// the MCP server as a fallback for databases it cannot migrate).
pub const KIND_FROM_SOURCE_SQL: &str =
    "CASE WHEN audio_source IS NULL OR audio_source = 'microphone' THEN 'dictation' ELSE 'file' END";

fn kind_for_source(audio_source: Option<&str>) -> &'static str {
    match audio_source {
        None | Some("microphone") => "dictation",
        Some(_) => "file",
    }
}

pub(crate) fn ensure_history_db() -> AppResult<Connection> {
    crate::db::open_app_db(&get_history_db_path()?).map_err(AppError::from)
}

pub(crate) fn init_history_schema(conn: &Connection) -> AppResult<()> {
    // The dictation feed and Files panel can initialize separate connections
    // together. Serialize schema inspection/migration and publish it atomically.
    let transaction = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed to begin history migration: {e}"))?;
    let conn = &transaction;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS transcriptions (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            created_at          TEXT NOT NULL,
            transcript          TEXT NOT NULL,
            engine              TEXT NOT NULL,
            duration_ms         INTEGER,
            grammar_llm_used    INTEGER NOT NULL,
            processing_time_ms  INTEGER,
            model_id            TEXT,
            audio_source        TEXT,
            kind                TEXT,
            source_path         TEXT,
            import_method       TEXT,
            job_id              TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_transcriptions_created_at
            ON transcriptions(created_at DESC);
        -- The history page orders by this expression (stored times differ in
        -- offset and precision, so text order is wrong); indexing it lets a
        -- page read in order instead of sorting the whole table.
        CREATE INDEX IF NOT EXISTS idx_transcriptions_completed
            ON transcriptions(julianday(created_at) DESC, id DESC);
        "#,
    )
    .map_err(|e| {
        log::warn!("[HISTORY] Failed to initialize history DB: {}", e);
        format!("Failed to initialize history DB: {}", e)
    })?;

    // Migrate existing DBs that predate newer columns.
    let _ = conn.execute("ALTER TABLE transcriptions ADD COLUMN processing_time_ms INTEGER", []);
    let _ = conn.execute("ALTER TABLE transcriptions ADD COLUMN model_id TEXT", []);
    let _ = conn.execute("ALTER TABLE transcriptions ADD COLUMN audio_source TEXT", []);
    // `kind` = "dictation" (microphone) or "file" (dropped audio file). Rows from
    // before the column existed are backfilled from audio_source.
    let _ = conn.execute("ALTER TABLE transcriptions ADD COLUMN kind TEXT", []);
    // Check first so repeat initialization is harmless, while real migration
    // failures are reported instead of silently disabling file history.
    for column in [
        "source_path",
        "import_method",
        "job_id",
        "original_transcript",
        "cleaned_transcript",
        "review_audio_path",
        "profile_name",
        "display_name",
        // Sync folder: a stable id across computers, and the computer that made it.
        "sync_id",
        "origin_device",
    ] {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('transcriptions') WHERE name = ?1)",
                [column],
                |row| row.get(0),
            )
            .map_err(|e| format!("Failed to inspect history schema: {e}"))?;
        if !exists {
            conn.execute(&format!("ALTER TABLE transcriptions ADD COLUMN {column} TEXT"), [])
                .map_err(|e| format!("Failed to migrate history {column}: {e}"))?;
        }
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_transcriptions_job_id ON transcriptions(job_id);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_transcriptions_sync_id ON transcriptions(sync_id);",
    )
    .map_err(|e| format!("Failed to index history job identity: {e}"))?;
    let _ = conn.execute(
        &format!("UPDATE transcriptions SET kind = {KIND_FROM_SOURCE_SQL} WHERE kind IS NULL"),
        [],
    );

    transaction
        .commit()
        .map_err(|e| format!("Failed to commit history migration: {e}"))
        .map_err(AppError::from)
}

#[derive(Serialize)]
pub struct TranscriptRecord {
    pub id: i64,
    pub created_at: String,
    pub transcript: String,
    pub engine: String,
    pub duration_ms: Option<i64>,
    pub grammar_llm_used: bool,
    pub processing_time_ms: Option<i64>,
    pub model_id: Option<String>,
    pub audio_source: Option<String>,
    pub kind: String,
    pub source_path: Option<String>,
    pub import_method: Option<String>,
    pub original_transcript: Option<String>,
    pub cleaned_transcript: Option<String>,
    pub review_audio_path: Option<String>,
    pub profile_name: Option<String>,
    /// The Files job that saved this entry, so Files can show it once.
    pub job_id: Option<String>,
    pub display_name: Option<String>,
    /// The computer that made it (sync folder device id); None = this computer.
    pub origin_device: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileImportMethod {
    Drop,
    Picker,
    /// Moved from Meetings ("Move to Files"), e.g. after importing it there by mistake.
    Meeting,
}

impl FileImportMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Drop => "drop",
            Self::Picker => "picker",
            Self::Meeting => "meeting",
        }
    }
}

/// Saves a meeting's transcript as a Files entry for its original recording,
/// keeping the recording's date and the meeting's title. Returns the entry id.
/// `row.source_path` must be set: it names the Files entry.
pub(crate) fn save_file_transcript_from_meeting(conn: &Connection, row: NewHistoryRow, title: &str) -> AppResult<i64> {
    let transcript = row.transcript;
    let source_path = row.source_path.ok_or("The meeting has no original recording")?;
    if transcript.trim().is_empty() {
        return Err("This meeting has no transcript to move".into());
    }
    let name = std::path::Path::new(source_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let id = insert_history(
        conn,
        &NewHistoryRow {
            audio_source: name.as_deref(),
            import_method: Some(FileImportMethod::Meeting.as_str()),
            ..row
        },
    )?;
    conn.execute(
        "UPDATE transcriptions SET display_name=?2 WHERE id=?1",
        params![id, title],
    )?;
    Ok(id)
}

/// Save a single transcription entry to the history database.
///
/// `grammar_llm_used` indicates whether the FlowScribe grammar LLM processed this transcript.
///
/// macOS fix: Made async with spawn_blocking because SQLite I/O would otherwise
/// block the macOS AppKit main thread (Tauri 2 dispatches sync commands there).
// Each argument is a field of the IPC call from the frontend.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn save_transcript_history(
    transcript: String,
    engine: String,
    duration_ms: Option<i64>,
    grammar_llm_used: bool,
    processing_time_ms: Option<i64>,
    model_id: Option<String>,
    audio_source: Option<String>,
    source_path: Option<String>,
    import_method: Option<FileImportMethod>,
    completed_at: Option<String>,
    job_id: Option<String>,
    original_transcript: Option<String>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || -> AppResult<()> {
        // Don't persist empty transcripts.
        if transcript.trim().is_empty() {
            return Ok(());
        }

        let created_at = match completed_at {
            Some(value) => chrono::DateTime::parse_from_rfc3339(&value)
                .map_err(|e| format!("Invalid transcription completion time: {e}"))?
                .with_timezone(&Utc)
                .to_rfc3339(),
            None => Utc::now().to_rfc3339(),
        };
        let conn = ensure_history_db()?;
        let tx = rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
        let id = insert_history(
            &tx,
            &NewHistoryRow {
                created_at: &created_at,
                transcript: &transcript,
                engine: &engine,
                duration_ms,
                grammar_llm_used,
                processing_time_ms,
                model_id: model_id.as_deref(),
                audio_source: audio_source.as_deref(),
                source_path: source_path.as_deref(),
                import_method: import_method.map(FileImportMethod::as_str),
                job_id: job_id.as_deref(),
            },
        )?;
        if let Some(original) = original_transcript {
            tx.execute("UPDATE transcriptions SET original_transcript=?2, cleaned_transcript=CASE WHEN ?3 THEN transcript ELSE NULL END WHERE id=?1",params![id,original,grammar_llm_used]).map_err(|e|e.to_string())?;
        }
        tx.commit().map_err(AppError::from)
    })
    .await
    .map_err(|e| format!("save_transcript_history task failed: {}", e))?
}

/// Saves a finished dictation's transcript (as recognized, before the UI's
/// corrections) and returns its row id. `stop_recording` calls this before
/// deleting the recording, so the text is stored whatever happens next.
pub(crate) fn record_dictation(
    transcript: &str,
    engine: &str,
    duration_ms: Option<i64>,
    processing_time_ms: Option<i64>,
    model_id: Option<&str>,
) -> AppResult<i64> {
    let conn = ensure_history_db()?;
    insert_history(
        &conn,
        &NewHistoryRow {
            created_at: &Utc::now().to_rfc3339(),
            transcript,
            engine,
            duration_ms,
            processing_time_ms,
            model_id,
            audio_source: Some("microphone"),
            ..Default::default()
        },
    )
}

/// The review copy belongs to history, not to crash recovery's temporary capture.
pub(crate) fn record_dictation_with_audio(
    transcript: &str,
    engine: &str,
    duration_ms: Option<i64>,
    processing_time_ms: Option<i64>,
    model_id: Option<&str>,
    recording: Option<&str>,
) -> AppResult<i64> {
    let Some(recording) = recording else {
        return record_dictation(transcript, engine, duration_ms, processing_time_ms, model_id);
    };
    let dir = super::meetings::get_meetings_dir()?.join("audio");
    std::fs::create_dir_all(&dir)?;
    let copy = dir.join(format!("dictation_{:032x}.wav", rand::random::<u128>()));
    if let Err(error) = std::fs::copy(recording, &copy) {
        let _ = std::fs::remove_file(&copy);
        return Err(format!("Could not keep dictation audio: {error}").into());
    }
    let result = (|| {
        let mut conn = ensure_history_db()?;
        let tx = conn.transaction()?;
        let id = insert_history(
            &tx,
            &NewHistoryRow {
                created_at: &Utc::now().to_rfc3339(),
                transcript,
                engine,
                duration_ms,
                processing_time_ms,
                model_id,
                audio_source: Some("microphone"),
                ..Default::default()
            },
        )?;
        tx.execute(
            "UPDATE transcriptions SET review_audio_path=?2 WHERE id=?1",
            params![id, copy.to_string_lossy()],
        )?;
        tx.commit()?;
        Ok(id)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(copy);
    }
    result
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptRevision {
    Original,
    Cleaned,
    Edited,
}

pub(super) fn revise_history(
    conn: &Connection,
    id: i64,
    revision: TranscriptRevision,
    text: Option<String>,
) -> AppResult<String> {
    let value = match revision {
        TranscriptRevision::Original | TranscriptRevision::Cleaned => {
            let column = if matches!(revision, TranscriptRevision::Original) {
                "original_transcript"
            } else {
                "cleaned_transcript"
            };
            conn.query_row(&format!("SELECT {column} FROM transcriptions WHERE id=?1"), [id], |r| {
                r.get::<_, Option<String>>(0)
            })?
            .ok_or("This older entry has no saved version")?
        }
        TranscriptRevision::Edited => text.ok_or("Edited text is required")?,
    };
    if value.trim().is_empty() || value.len() > 2_000_000 {
        return Err("Enter a non-empty transcript under 2 MB".into());
    }
    let count = conn.execute(
        "UPDATE transcriptions SET transcript=?2 WHERE id=?1",
        params![id, value],
    )?;
    if count == 0 {
        return Err("Transcript no longer exists".into());
    }
    Ok(value)
}

#[tauri::command]
pub async fn revise_transcript_history(
    id: i64,
    revision: TranscriptRevision,
    text: Option<String>,
) -> AppResult<String> {
    tauri::async_runtime::spawn_blocking(move || revise_history(&ensure_history_db()?, id, revision, text)).await?
}

#[tauri::command]
pub async fn get_transcript_history(app: tauri::AppHandle, id: i64) -> AppResult<TranscriptRecord> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = ensure_history_db()?;
        // Reuse the row mapping without loading an unbounded history page.
        let mut rows = query_history_where(&conn, 1, 0, None, Some(id))?;
        let record = rows.pop().ok_or("Transcript no longer exists")?;
        if let Some(path) = record.review_audio_path.as_ref().or(record.source_path.as_ref()) {
            use tauri::Manager;
            app.asset_protocol_scope()
                .allow_file(path)
                .map_err(|e| format!("Could not enable recording playback: {e}"))?;
        }
        Ok(record)
    })
    .await?
}

#[tauri::command]
pub async fn set_transcript_profile(id: i64, name: String) -> AppResult<()> {
    if name.chars().count() > 60 {
        return Err("Profile name is too long".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        ensure_history_db()?.execute(
            "UPDATE transcriptions SET profile_name=?2 WHERE id=?1",
            params![id, name],
        )?;
        Ok(())
    })
    .await?
}

/// Replaces a dictation's text with what the UI finally produced (dictionary,
/// grammar correction, snippets) and records the total processing time.
#[tauri::command]
pub async fn update_transcript_history(
    id: i64,
    transcript: String,
    grammar_llm_used: bool,
    processing_time_ms: Option<i64>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let conn = ensure_history_db()?;
        update_history_row(&conn, id, &transcript, grammar_llm_used, processing_time_ms)
    })
    .await
    .map_err(|e| format!("update_transcript_history task failed: {}", e))?
}

fn update_history_row(
    conn: &Connection,
    id: i64,
    transcript: &str,
    grammar_llm_used: bool,
    processing_time_ms: Option<i64>,
) -> AppResult<()> {
    let changed = conn
        .execute(
            "UPDATE transcriptions SET original_transcript = COALESCE(original_transcript, transcript), cleaned_transcript = ?2, transcript = ?2, grammar_llm_used = ?3, processing_time_ms = COALESCE(?4, processing_time_ms) WHERE id = ?1",
            params![id, transcript, grammar_llm_used as i64, processing_time_ms],
        )
        .map_err(|e| format!("Failed to update history row: {}", e))?;
    if changed == 0 {
        return Err(format!("No transcript #{id} to update").into());
    }
    Ok(())
}

/// One history row to insert. Only `created_at`, `transcript` and `engine` are
/// required; everything else defaults to absent.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct NewHistoryRow<'a> {
    pub created_at: &'a str,
    pub transcript: &'a str,
    pub engine: &'a str,
    pub duration_ms: Option<i64>,
    pub grammar_llm_used: bool,
    pub processing_time_ms: Option<i64>,
    pub model_id: Option<&'a str>,
    /// "microphone", "meeting", "file" or "speak_to_edit"; decides the row's kind.
    pub audio_source: Option<&'a str>,
    /// A file transcript's original recording; makes the row a file entry.
    pub source_path: Option<&'a str>,
    pub import_method: Option<&'a str>,
    /// Retrying a completed file after a lost IPC reply must return its
    /// existing row. Different runs of the same file have different job IDs
    /// and remain separate.
    pub job_id: Option<&'a str>,
}

/// Inserts a row and returns its id (or the id already saved for `job_id`).
pub(crate) fn insert_history(conn: &Connection, row: &NewHistoryRow) -> AppResult<i64> {
    let NewHistoryRow {
        created_at,
        transcript,
        engine,
        duration_ms,
        grammar_llm_used,
        processing_time_ms,
        model_id,
        audio_source,
        source_path,
        import_method,
        job_id,
    } = *row;
    if job_id.is_some_and(|id| id.trim().is_empty()) {
        return Err("History job ID must not be empty".into());
    }
    let grammar_flag: i64 = if grammar_llm_used { 1 } else { 0 };

    log::info!(
        "[HISTORY] Saving transcript: engine={}, model={:?}, source={:?}, len={}, grammar_llm_used={}, processing_time_ms={:?}",
        engine,
        model_id,
        audio_source,
        transcript.len(),
        grammar_llm_used,
        processing_time_ms
    );

    let changed = conn.execute(
        "INSERT INTO transcriptions (created_at, transcript, engine, duration_ms, grammar_llm_used, processing_time_ms, model_id, audio_source, kind, source_path, import_method, job_id, original_transcript)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?2)
         ON CONFLICT(job_id) DO NOTHING",
        params![created_at, transcript, engine, duration_ms, grammar_flag, processing_time_ms, model_id, audio_source, if source_path.is_some() { "file" } else { kind_for_source(audio_source) }, source_path, import_method, job_id],
    )
    .map_err(|e| {
        log::warn!("[HISTORY] Failed to insert history row: {}", e);
        format!("Failed to insert history row: {}", e)
    })?;

    if changed == 0 {
        return conn
            .query_row("SELECT id FROM transcriptions WHERE job_id = ?1", [job_id], |row| {
                row.get(0)
            })
            .map_err(|e| format!("Failed to find previously saved history job: {e}").into());
    }
    Ok(conn.last_insert_rowid())
}

/// A library label only: never rename or move the original audio.
#[tauri::command]
pub async fn rename_file_transcript(id: Option<i64>, job_id: Option<String>, title: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        rename_file_title(&ensure_history_db()?, id, job_id.as_deref(), &title)
    })
    .await?
}

fn rename_file_title(conn: &Connection, id: Option<i64>, job_id: Option<&str>, title: &str) -> AppResult<()> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 || title.chars().any(char::is_control) {
        return Err("Use a title of 1–200 characters without control characters".into());
    }
    if id.is_some() == job_id.is_some() {
        return Err("Choose one file transcript".into());
    }
    let changed = conn.execute(
        "UPDATE transcriptions SET display_name=?1 WHERE kind='file' AND ((?2 IS NOT NULL AND id=?2) OR (?3 IS NOT NULL AND job_id=?3))",
        params![title, id, job_id],
    )?;
    if changed != 1 {
        return Err("File transcript not found".into());
    }
    Ok(())
}

/// List recent transcription history, newest first.
///
/// macOS fix: Async with spawn_blocking to avoid blocking the AppKit main thread.
#[tauri::command]
pub async fn list_transcript_history(
    limit: Option<u32>,
    offset: Option<u32>,
    kind: Option<String>,
) -> AppResult<Vec<TranscriptRecord>> {
    tauri::async_runtime::spawn_blocking(move || list_transcript_history_blocking(limit, offset, kind))
        .await
        .map_err(|e| format!("list_transcript_history task failed: {}", e))?
}

fn list_transcript_history_blocking(
    limit: Option<u32>,
    offset: Option<u32>,
    kind: Option<String>,
) -> AppResult<Vec<TranscriptRecord>> {
    let conn = ensure_history_db()?;
    let limit = limit.unwrap_or(50) as i64;
    let offset = offset.unwrap_or(0) as i64;
    let out = query_history(&conn, limit, offset, kind.as_deref())?;

    log::info!(
        "[HISTORY] list_transcript_history: limit={}, offset={}, rows={}",
        limit,
        offset,
        out.len()
    );

    Ok(out)
}

/// `kind` ("dictation" / "file") filters before the limit, so a page of one
/// kind isn't emptied by newer rows of the other.
fn query_history(conn: &Connection, limit: i64, offset: i64, kind: Option<&str>) -> AppResult<Vec<TranscriptRecord>> {
    query_history_where(conn, limit, offset, kind, None)
}

pub(super) fn query_history_where(
    conn: &Connection,
    limit: i64,
    offset: i64,
    kind: Option<&str>,
    id: Option<i64>,
) -> AppResult<Vec<TranscriptRecord>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT id, created_at, transcript, engine, duration_ms, grammar_llm_used, processing_time_ms, model_id, audio_source, kind, source_path, import_method, original_transcript, cleaned_transcript, review_audio_path, profile_name, job_id, display_name, origin_device
             FROM transcriptions
             WHERE (?3 IS NULL OR COALESCE(kind, {KIND_FROM_SOURCE_SQL}) = ?3) AND (?4 IS NULL OR id=?4)
             ORDER BY julianday(created_at) DESC, id DESC
             LIMIT ?1 OFFSET ?2"
        ))
        .map_err(|e| {
            log::warn!("[HISTORY] Failed to prepare history query: {}", e);
            format!("Failed to prepare history query: {}", e)
        })?;

    let rows = stmt
        .query_map(params![limit, offset, kind, id], |row| {
            let grammar_int: i64 = row.get(5)?;
            Ok(TranscriptRecord {
                id: row.get(0)?,
                created_at: row.get(1)?,
                transcript: row.get(2)?,
                engine: row.get(3)?,
                duration_ms: row.get(4)?,
                grammar_llm_used: grammar_int != 0,
                processing_time_ms: row.get(6)?,
                model_id: row.get(7)?,
                audio_source: row.get(8)?,
                kind: row.get::<_, Option<String>>(9)?.unwrap_or_else(|| "dictation".into()),
                source_path: row.get(10)?,
                import_method: row.get(11)?,
                original_transcript: row.get(12)?,
                cleaned_transcript: row.get(13)?,
                review_audio_path: row.get(14)?,
                profile_name: row.get(15)?,
                job_id: row.get(16)?,
                display_name: row.get(17)?,
                origin_device: row.get(18)?,
            })
        })
        .map_err(|e| {
            log::warn!("[HISTORY] Failed to query history rows: {}", e);
            format!("Failed to query history rows: {}", e)
        })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| {
            log::warn!("[HISTORY] Failed to read history row: {}", e);
            format!("Failed to read history row: {}", e)
        })?);
    }
    Ok(out)
}

/// Delete a single transcription entry by its primary key.
///
/// macOS fix: Async with spawn_blocking to avoid blocking the AppKit main thread.
#[tauri::command]
pub async fn delete_transcript_history(id: i64) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || delete_transcript_history_blocking(id))
        .await
        .map_err(|e| format!("delete_transcript_history task failed: {}", e))?
}

fn delete_transcript_history_blocking(id: i64) -> AppResult<()> {
    let conn = ensure_history_db()?;
    use rusqlite::OptionalExtension;
    let audio: Option<String> = conn
        .query_row("SELECT review_audio_path FROM transcriptions WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let tx = rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM transcriptions WHERE id=?1", [id])?;
    if let Some(audio) = audio {
        let path = PathBuf::from(audio);
        let root = super::meetings::get_meetings_dir()?.join("audio");
        let owned = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("dictation_"))
            .is_some_and(|s| s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()));
        if owned
            && root
                .canonicalize()
                .ok()
                .is_some_and(|root| path.parent().and_then(|p| p.canonicalize().ok()).as_ref() == Some(&root))
        {
            if let Err(e) = std::fs::remove_file(&path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(
                        format!("Could not delete this entry because its audio could not be removed: {e}").into(),
                    );
                }
            }
        }
    }
    tx.commit().map_err(AppError::from)?;
    // Other computers remove it on their next pass.
    crate::meeting_sync::request_sync();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_titles_persist_without_changing_sources_or_other_libraries() {
        let conn = Connection::open_in_memory().unwrap();
        init_history_schema(&conn).unwrap();
        let file = insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-10-26T12:00:00Z",
                transcript: "file words",
                engine: "granite",
                audio_source: Some("microphone"),
                source_path: Some("/imports/microphone"),
                import_method: Some("picker"),
                job_id: Some("file-job"),
                ..Default::default()
            },
        )
        .unwrap();
        let mic = insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-10-26T12:00:01Z",
                transcript: "mic words",
                engine: "granite",
                audio_source: Some("microphone"),
                ..Default::default()
            },
        )
        .unwrap();
        rename_file_title(&conn, Some(file), None, "Product review").unwrap();
        init_history_schema(&conn).unwrap();
        let files = query_history(&conn, 50, 0, Some("file")).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].display_name.as_deref(), Some("Product review"));
        assert_eq!(files[0].audio_source.as_deref(), Some("microphone"));
        assert_eq!(files[0].source_path.as_deref(), Some("/imports/microphone"));
        let dictations = query_history(&conn, 50, 0, Some("dictation")).unwrap();
        assert_eq!(dictations.len(), 1);
        assert_eq!(dictations[0].id, mic);
        assert!(rename_file_title(&conn, Some(mic), None, "Not a file").is_err());
        assert!(rename_file_title(&conn, None, Some("missing-job"), "Missing").is_err());
        assert!(rename_file_title(&conn, Some(file), None, "  ").is_err());
        rename_file_title(&conn, None, Some("file-job"), "Renamed again").unwrap();
        assert_eq!(
            query_history(&conn, 50, 0, Some("file")).unwrap()[0]
                .display_name
                .as_deref(),
            Some("Renamed again")
        );
    }

    #[test]
    fn review_preserves_both_versions_through_edits_and_restores() {
        let conn = mem_db();
        let id = insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-10-25",
                transcript: "buy apples oranges and spinach",
                engine: "qwen3",
                ..Default::default()
            },
        )
        .unwrap();
        update_history_row(&conn, id, "Buy apples.", true, None).unwrap();
        revise_history(
            &conn,
            id,
            TranscriptRevision::Edited,
            Some("Buy apples, oranges, and spinach.".into()),
        )
        .unwrap();
        let row = query_history(&conn, 1, 0, None).unwrap().remove(0);
        assert_eq!(
            row.original_transcript.as_deref(),
            Some("buy apples oranges and spinach")
        );
        assert_eq!(row.cleaned_transcript.as_deref(), Some("Buy apples."));
        assert_eq!(
            revise_history(&conn, id, TranscriptRevision::Original, None).unwrap(),
            "buy apples oranges and spinach"
        );
        assert_eq!(
            revise_history(&conn, id, TranscriptRevision::Cleaned, None).unwrap(),
            "Buy apples."
        );
        assert!(revise_history(&conn, id, TranscriptRevision::Edited, Some(" ".into())).is_err());
        assert!(revise_history(&conn, 999, TranscriptRevision::Original, None).is_err());
    }

    #[test]
    fn legacy_history_does_not_invent_a_pre_cleanup_version() {
        let conn = mem_db();
        conn.execute("INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used) VALUES('old','Already cleaned','whisper',1)", []).unwrap();
        assert!(query_history(&conn, 1, 0, None).unwrap()[0]
            .original_transcript
            .is_none());
        assert!(revise_history(&conn, 1, TranscriptRevision::Original, None).is_err());
    }

    fn mem_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init_history_schema(&conn).unwrap();
        conn
    }

    fn save_file_job(conn: &Connection, job_id: Option<&str>) -> AppResult<i64> {
        insert_history(
            conn,
            &NewHistoryRow {
                created_at: "2026-10-07T12:00:00.500+00:00",
                transcript: "synthetic transcript",
                engine: "granite",
                duration_ms: Some(1000),
                processing_time_ms: Some(250),
                model_id: Some("granite-test"),
                audio_source: Some("file"),
                source_path: Some("/synthetic/memo.wav"),
                import_method: Some("picker"),
                job_id,
                ..Default::default()
            },
        )
    }

    #[test]
    fn retry_after_a_lost_save_reply_keeps_one_history_row_and_original_metadata() {
        let conn = mem_db();
        let first = save_file_job(&conn, Some("same-run")).unwrap();
        let retry = insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-10-07T13:00:00+00:00",
                transcript: "changed retry",
                engine: "whisper",
                source_path: Some("/other.wav"),
                import_method: Some("drop"),
                job_id: Some("same-run"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(retry, first);
        let rows = query_history(&conn, 10, 0, Some("file")).unwrap();
        println!("[HISTORY_TEST] lost reply retry: {} row(s), id={first}", rows.len());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].transcript, "synthetic transcript");
        assert_eq!(rows[0].engine, "granite");
        assert_eq!(rows[0].created_at, "2026-10-07T12:00:00.500+00:00");
        assert_eq!(rows[0].source_path.as_deref(), Some("/synthetic/memo.wav"));
    }

    #[test]
    fn reruns_and_legacy_saves_remain_distinct_history_entries() {
        let conn = mem_db();
        let ids = [
            save_file_job(&conn, Some("first-run")).unwrap(),
            save_file_job(&conn, Some("second-run")).unwrap(),
            save_file_job(&conn, None).unwrap(),
            save_file_job(&conn, None).unwrap(),
        ];
        let distinct: std::collections::HashSet<_> = ids.into_iter().collect();
        assert_eq!(distinct.len(), 4);
        assert_eq!(query_history(&conn, 10, 0, Some("file")).unwrap().len(), 4);
    }

    #[test]
    fn failed_history_writes_do_not_consume_a_job_identity() {
        let conn = mem_db();
        conn.execute_batch("CREATE TRIGGER reject_save BEFORE INSERT ON transcriptions BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;").unwrap();
        assert!(save_file_job(&conn, Some("retry-after-failure")).is_err());
        assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 0);
        conn.execute_batch("DROP TRIGGER reject_save;").unwrap();
        save_file_job(&conn, Some("retry-after-failure")).unwrap();
        assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 1);
    }

    #[test]
    fn empty_history_job_ids_are_rejected_without_writing() {
        let conn = mem_db();
        for id in ["", " ", "\n"] {
            assert!(save_file_job(&conn, Some(id)).is_err());
        }
        assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 0);
    }

    #[test]
    fn job_identity_survives_reopening_and_concurrent_retries() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("taurscribe-history-retries-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("history.db");
        let first = {
            let conn = Connection::open(&path).unwrap();
            init_history_schema(&conn).unwrap();
            save_file_job(&conn, Some("persistent-run")).unwrap()
        };
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let conn = Connection::open(path).unwrap();
                    init_history_schema(&conn).unwrap();
                    barrier.wait();
                    let original = save_file_job(&conn, Some("persistent-run")).unwrap();
                    barrier.wait();
                    (original, save_file_job(&conn, Some("concurrent-new-run")).unwrap())
                })
            })
            .collect();
        let mut concurrent_id = None;
        for worker in workers {
            let (original, inserted) = worker.join().unwrap();
            assert_eq!(original, first);
            assert_ne!(inserted, first);
            assert_eq!(*concurrent_id.get_or_insert(inserted), inserted);
        }
        {
            let conn = Connection::open(&path).unwrap();
            assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 2);
            assert_ne!(save_file_job(&conn, Some("new-run")).unwrap(), first);
            assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 3);
            println!("[HISTORY_TEST] reopen plus concurrent retries and first inserts retained one row per run");
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_history_migration_preserves_old_rows_and_supports_retry_identity() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
            INSERT INTO transcriptions VALUES (1, '2026-01-01T12:00:00+00:00', 'old dictation', 'whisper', 100, 0);").unwrap();
        init_history_schema(&conn).unwrap();
        init_history_schema(&conn).unwrap();
        let first = save_file_job(&conn, Some("migrated-run")).unwrap();
        assert_eq!(save_file_job(&conn, Some("migrated-run")).unwrap(), first);
        let rows = query_history(&conn, 10, 0, None).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].transcript, "old dictation");
        assert_eq!(rows[1].kind, "dictation");
    }

    #[test]
    fn rows_from_the_same_second_come_back_newest_first() {
        let conn = mem_db();
        for text in ["first", "second", "third"] {
            insert_history(
                &conn,
                &NewHistoryRow {
                    created_at: "2026-09-27T10:00:00.5+00:00",
                    transcript: text,
                    engine: "whisper",
                    ..Default::default()
                },
            )
            .unwrap();
        }
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-09-26T10:00:00+00:00",
                transcript: "older",
                engine: "whisper",
                ..Default::default()
            },
        )
        .unwrap();
        let rows = query_history(&conn, 10, 0, None).unwrap();
        let texts: Vec<&str> = rows.iter().map(|r| r.transcript.as_str()).collect();
        assert_eq!(texts, ["third", "second", "first", "older"]);
        let page: Vec<String> = query_history(&conn, 2, 1, None)
            .unwrap()
            .into_iter()
            .map(|r| r.transcript)
            .collect();
        assert_eq!(page, ["second", "first"]);
    }

    #[test]
    fn completion_order_is_preserved_when_an_older_file_is_saved_later_in_the_same_second() {
        let conn = mem_db();
        // A retry of an older completed file can have a higher insertion id.
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-10-07T12:00:00.900+00:00",
                transcript: "newer completion",
                engine: "granite",
                audio_source: Some("newer.wav"),
                ..Default::default()
            },
        )
        .unwrap();
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-10-07T12:00:00.100+00:00",
                transcript: "older completion saved later",
                engine: "granite",
                audio_source: Some("older.wav"),
                ..Default::default()
            },
        )
        .unwrap();
        let rows = query_history(&conn, 2, 0, Some("file")).unwrap();
        println!(
            "[HISTORY_TEST] subsecond order: {:?}",
            rows.iter().map(|r| (&r.created_at, &r.transcript)).collect::<Vec<_>>()
        );
        assert_eq!(rows[0].transcript, "newer completion");
    }

    #[test]
    fn subsecond_history_pages_follow_completion_time_across_offsets_and_timezones() {
        let conn = mem_db();
        let mut expected = Vec::new();
        for i in 0..40 {
            let millis = (i * 137) % 1000;
            let stamp = if i % 2 == 0 {
                format!("2026-10-07T12:00:00.{millis:03}+00:00")
            } else {
                format!("2026-10-07T08:00:00.{millis:03}-04:00")
            };
            let id = insert_history(
                &conn,
                &NewHistoryRow {
                    created_at: &stamp,
                    transcript: &format!("synthetic row {i}"),
                    engine: "whisper",
                    ..Default::default()
                },
            )
            .unwrap();
            expected.push((
                chrono::DateTime::parse_from_rfc3339(&stamp).unwrap().timestamp_millis(),
                id,
            ));
        }
        expected.sort_by(|a, b| b.cmp(a));
        let mut actual = Vec::new();
        for offset in (0..40).step_by(7) {
            actual.extend(query_history(&conn, 7, offset, None).unwrap().iter().map(|row| row.id));
        }
        println!("[HISTORY_TEST] paged time order: {actual:?}");
        assert_eq!(actual, expected.iter().map(|(_, id)| *id).collect::<Vec<_>>());
    }

    #[test]
    fn kind_filter_applies_before_the_limit() {
        let conn = mem_db();
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-09-26T10:00:00+00:00",
                transcript: "dictated",
                engine: "whisper",
                ..Default::default()
            },
        )
        .unwrap();
        for i in 0..5 {
            insert_history(
                &conn,
                &NewHistoryRow {
                    created_at: &format!("2026-09-27T10:00:0{i}+00:00"),
                    transcript: "file",
                    engine: "whisper",
                    audio_source: Some("talk.mp3"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        // A row whose kind was never backfilled still counts by its source.
        conn.execute("INSERT INTO transcriptions (created_at, transcript, engine, grammar_llm_used) VALUES ('2026-09-25T10:00:00+00:00', 'legacy', 'whisper', 0)", []).unwrap();
        let dictations: Vec<String> = query_history(&conn, 2, 0, Some("dictation"))
            .unwrap()
            .into_iter()
            .map(|r| r.transcript)
            .collect();
        assert_eq!(dictations, ["dictated", "legacy"]);
        assert_eq!(query_history(&conn, 10, 0, Some("file")).unwrap().len(), 5);
        assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 7);
    }

    #[test]
    fn a_saved_dictation_is_updated_with_the_final_text() {
        let conn = mem_db();
        let id = insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-09-27T10:00:00+00:00",
                transcript: "raw words",
                engine: "granite",
                duration_ms: Some(2000),
                processing_time_ms: Some(150),
                audio_source: Some("microphone"),
                ..Default::default()
            },
        )
        .unwrap();
        update_history_row(&conn, id, "Raw words.", true, Some(900)).unwrap();
        let r = &query_history(&conn, 1, 0, None).unwrap()[0];
        assert_eq!(
            (r.id, r.transcript.as_str(), r.grammar_llm_used, r.processing_time_ms),
            (id, "Raw words.", true, Some(900))
        );
        // Without a new time the backend's measurement stays.
        update_history_row(&conn, id, "Raw words!", false, None).unwrap();
        assert_eq!(
            query_history(&conn, 1, 0, None).unwrap()[0].processing_time_ms,
            Some(900)
        );
        assert!(update_history_row(&conn, id + 1, "x", false, None).is_err());
    }

    #[test]
    fn inserted_rows_round_trip() {
        let conn = mem_db();
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-09-27T10:00:00+00:00",
                transcript: "hello",
                engine: "qwen3",
                duration_ms: Some(1200),
                grammar_llm_used: true,
                processing_time_ms: Some(300),
                model_id: Some("qwen3-asr-0.6b"),
                audio_source: Some("talk.mp3"),
                ..Default::default()
            },
        )
        .unwrap();
        let r = &query_history(&conn, 1, 0, None).unwrap()[0];
        assert_eq!(
            (r.engine.as_str(), r.duration_ms, r.grammar_llm_used),
            ("qwen3", Some(1200), true)
        );
        assert_eq!(
            (r.processing_time_ms, r.model_id.as_deref()),
            (Some(300), Some("qwen3-asr-0.6b"))
        );
        assert_eq!((r.audio_source.as_deref(), r.kind.as_str()), (Some("talk.mp3"), "file"));
    }

    #[test]
    fn schema_migrates_an_old_table_and_backfills_kind() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at TEXT NOT NULL, transcript TEXT NOT NULL,
               engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
             INSERT INTO transcriptions (created_at, transcript, engine, grammar_llm_used) VALUES ('2025-01-01T00:00:00+00:00', 'old', 'whisper', 0);",
        )
        .unwrap();
        init_history_schema(&conn).unwrap();
        init_history_schema(&conn).unwrap(); // idempotent
        let r = &query_history(&conn, 5, 0, None).unwrap()[0];
        assert_eq!(
            (r.transcript.as_str(), r.kind.as_str(), r.model_id.as_deref()),
            ("old", "dictation", None)
        );
        assert!(r.source_path.is_none());
        assert!(r.import_method.is_none());
    }

    #[test]
    fn file_history_survives_reopening_and_removing_original_audio() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("taurscribe-history-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let db = directory.join("history.db");
        let audio = directory.join("Example speech 音声.wav");
        std::fs::write(&audio, b"original audio stays here").unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            init_history_schema(&conn).unwrap();
            for method in ["drop", "picker"] {
                insert_history(
                    &conn,
                    &NewHistoryRow {
                        created_at: "2026-09-30T14:01:02+00:00",
                        transcript: "Saved words.\nSecond line.",
                        engine: "qwen3",
                        duration_ms: Some(5200),
                        processing_time_ms: Some(310),
                        model_id: Some("qwen3-asr-0.6b"),
                        audio_source: Some("Example speech 音声.wav"),
                        source_path: audio.to_str(),
                        import_method: Some(method),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        }
        assert_eq!(std::fs::read(&audio).unwrap(), b"original audio stays here");
        // History is useful after the user's original file has gone away.
        std::fs::remove_file(&audio).unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            init_history_schema(&conn).unwrap();
            let rows = query_history(&conn, 25, 0, Some("file")).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].import_method.as_deref(), Some("picker"));
            assert_eq!(rows[1].import_method.as_deref(), Some("drop"));
            for row in rows {
                assert_eq!(row.source_path.as_deref(), audio.to_str());
                assert_eq!(row.transcript, "Saved words.\nSecond line.");
                assert_eq!(row.created_at, "2026-09-30T14:01:02+00:00");
                assert_eq!(row.model_id.as_deref(), Some("qwen3-asr-0.6b"));
                assert_eq!(row.audio_source.as_deref(), Some("Example speech 音声.wav"));
                assert_eq!((row.duration_ms, row.processing_time_ms), (Some(5200), Some(310)));
            }
        }
        assert_eq!(
            std::fs::read_dir(&directory).unwrap().count(),
            1,
            "Only the transcript database is retained"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn upgrading_existing_file_history_preserves_unknown_source_details() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL, processing_time_ms INTEGER, model_id TEXT, audio_source TEXT, kind TEXT);
            INSERT INTO transcriptions VALUES (1, '2026-09-29T10:00:00+00:00', 'Existing file transcript', 'whisper', 1200, 0, 300, 'base.en', 'old.mp3', 'file');").unwrap();
        init_history_schema(&conn).unwrap();
        init_history_schema(&conn).unwrap();
        let row = &query_history(&conn, 25, 0, Some("file")).unwrap()[0];
        assert_eq!(row.id, 1);
        assert_eq!(row.transcript, "Existing file transcript");
        assert_eq!(row.audio_source.as_deref(), Some("old.mp3"));
        assert_eq!(row.model_id.as_deref(), Some("base.en"));
        assert!(row.source_path.is_none());
        assert!(row.import_method.is_none());
    }

    #[test]
    fn import_method_accepts_only_known_values() {
        assert!(matches!(
            serde_json::from_str::<FileImportMethod>("\"drop\"").unwrap(),
            FileImportMethod::Drop
        ));
        assert!(matches!(
            serde_json::from_str::<FileImportMethod>("\"picker\"").unwrap(),
            FileImportMethod::Picker
        ));
        assert!(serde_json::from_str::<FileImportMethod>("\"made_up\"").is_err());
    }

    #[test]
    fn concurrent_history_initialization_migrates_once_without_losing_rows() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("taurscribe-history-race-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("history.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
                INSERT INTO transcriptions VALUES (1, '2026-09-29T10:00:00+00:00', 'Keep existing words', 'whisper', NULL, 0);").unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let conn = Connection::open(path).unwrap();
                    barrier.wait();
                    init_history_schema(&conn).unwrap();
                    let rows = query_history(&conn, 25, 0, None).unwrap();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].transcript, "Keep existing words");
                    assert!(rows[0].source_path.is_none());
                    assert!(rows[0].import_method.is_none());
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn kind_backfill_matches_insert_rule() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, audio_source TEXT);
             INSERT INTO transcriptions (audio_source) VALUES (NULL), ('microphone'), ('talk.mp3');
             ALTER TABLE transcriptions ADD COLUMN kind TEXT;",
        )
        .unwrap();
        conn.execute(
            &format!("UPDATE transcriptions SET kind = {KIND_FROM_SOURCE_SQL} WHERE kind IS NULL"),
            [],
        )
        .unwrap();
        let rows: Vec<(Option<String>, String)> = conn
            .prepare("SELECT audio_source, kind FROM transcriptions ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (source, kind) in rows {
            assert_eq!(kind, kind_for_source(source.as_deref()));
        }
        assert_eq!(kind_for_source(Some("talk.mp3")), "file");
    }
}

#[cfg(test)]
mod query_plan_tests {
    use super::*;

    #[test]
    fn the_history_page_reads_in_index_order_without_sorting_the_table() {
        let conn = Connection::open_in_memory().unwrap();
        init_history_schema(&conn).unwrap();
        let plan: Vec<String> = conn
            .prepare("EXPLAIN QUERY PLAN SELECT id FROM transcriptions ORDER BY julianday(created_at) DESC, id DESC LIMIT 50")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(
            plan.iter().any(|step| step.contains("idx_transcriptions_completed")),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|step| step.contains("TEMP B-TREE")), "{plan:?}");
    }
}
