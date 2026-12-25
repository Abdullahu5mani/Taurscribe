use crate::app::error::{AppError, AppResult};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn get_history_db_path() -> AppResult<PathBuf> {
    let base = crate::library::storage::app_data_root()?;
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

/// A history-list filter. `dictation` and `file` are the kinds the app writes.
/// Any other string still filters by exact equality, which returns no rows.
#[derive(Debug, Clone)]
pub enum HistoryKind {
    Dictation,
    File,
    Other(String),
}

impl HistoryKind {
    fn as_filter(&self) -> &str {
        match self {
            Self::Dictation => "dictation",
            Self::File => "file",
            Self::Other(value) => value,
        }
    }
}

impl<'de> Deserialize<'de> for HistoryKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "dictation" => Self::Dictation,
            "file" => Self::File,
            _ => Self::Other(value),
        })
    }
}

pub(crate) fn ensure_history_db() -> AppResult<Connection> {
    crate::library::db::open_app_db(&get_history_db_path()?).map_err(AppError::from)
}

#[cfg(test)]
pub(crate) fn init_history_schema(conn: &Connection) -> AppResult<()> {
    // The dictation feed and Files panel can initialize separate connections
    // together. Serialize schema inspection/migration and publish it atomically.
    let transaction = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed to begin history migration: {e}"))?;
    init_history_schema_in_tx(&transaction)?;
    transaction
        .commit()
        .map_err(|e| format!("Failed to commit history migration: {e}"))
        .map_err(AppError::from)
}

pub(crate) fn init_history_schema_in_tx(conn: &Connection) -> AppResult<()> {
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
            job_id              TEXT,
            archived            INTEGER NOT NULL DEFAULT 0,
            original_transcript TEXT,
            cleaned_transcript  TEXT,
            review_audio_path   TEXT,
            profile_name        TEXT,
            display_name        TEXT,
            sync_id             TEXT,
            origin_device       TEXT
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

    // Migrate existing DBs that predate newer columns. Check pragma_table_info
    // once so repeat initialization is harmless while real migration failures
    // are propagated instead of stamping user_version over a broken schema.
    let existing_columns: std::collections::HashSet<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('transcriptions')")
            .map_err(|e| format!("Failed to inspect history schema: {e}"))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| format!("Failed to inspect history schema: {e}"))?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| format!("Failed to inspect history schema: {e}"))?
    };
    // `kind` = "dictation" (microphone) or "file" (dropped audio file); rows
    // from before the column existed are backfilled from audio_source below.
    // `archived` hides entries from the feed while keeping text and audio.
    // `sync_id` / `origin_device` identify entries across synced computers.
    for (column, definition) in [
        ("processing_time_ms", "INTEGER"),
        ("model_id", "TEXT"),
        ("audio_source", "TEXT"),
        ("kind", "TEXT"),
        ("archived", "INTEGER NOT NULL DEFAULT 0"),
        ("source_path", "TEXT"),
        ("import_method", "TEXT"),
        ("job_id", "TEXT"),
        ("original_transcript", "TEXT"),
        ("cleaned_transcript", "TEXT"),
        ("review_audio_path", "TEXT"),
        ("profile_name", "TEXT"),
        ("display_name", "TEXT"),
        ("sync_id", "TEXT"),
        ("origin_device", "TEXT"),
    ] {
        if !existing_columns.contains(column) {
            conn.execute(
                &format!("ALTER TABLE transcriptions ADD COLUMN {column} {definition}"),
                [],
            )
            .map_err(|e| format!("Failed to migrate history {column}: {e}"))?;
        }
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_transcriptions_job_id ON transcriptions(job_id);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_transcriptions_sync_id ON transcriptions(sync_id);",
    )
    .map_err(|e| format!("Failed to index history job identity: {e}"))?;
    conn.execute(
        &format!("UPDATE transcriptions SET kind = {KIND_FROM_SOURCE_SQL} WHERE kind IS NULL"),
        [],
    )
    .map_err(|e| format!("Failed to backfill history kind: {e}"))?;
    Ok(())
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
    /// Archived: kept, but shown only in the Archived view.
    pub archived: bool,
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
    let copied = (|| -> AppResult<PathBuf> {
        let dir = crate::meetings::commands::meetings::get_meetings_dir()?.join("audio");
        std::fs::create_dir_all(&dir)?;
        let copy = dir.join(format!("dictation_{:032x}.wav", rand::random::<u128>()));
        if let Err(error) = std::fs::copy(recording, &copy) {
            let _ = std::fs::remove_file(&copy);
            return Err(format!("Could not keep dictation audio: {error}").into());
        }
        Ok(copy)
    })();
    // The text matters more than the review copy: with the recordings drive
    // missing or full, the dictation is still saved, just without its audio.
    let copy = match copied {
        Ok(copy) => copy,
        Err(error) => {
            log::warn!("[HISTORY] Saving the dictation without its review audio: {error}");
            return record_dictation(transcript, engine, duration_ms, processing_time_ms, model_id);
        }
    };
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

pub(crate) fn revise_history(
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

/// The recording a history entry can be transcribed from again: a dictation's
/// kept copy, or an imported file's source.
pub(crate) fn history_audio(conn: &Connection, id: i64) -> AppResult<String> {
    use rusqlite::OptionalExtension;
    let (review, kind, source): (Option<String>, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT review_audio_path, kind, source_path FROM transcriptions WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or("Transcript no longer exists")?;
    review
        .or(source.filter(|_| kind.as_deref() == Some("file")))
        .ok_or_else(|| "This entry has no saved recording to transcribe again.".into())
}

/// Replaces an entry's text with a fresh transcription of its recording. The
/// new text becomes the original version; the older cleanup no longer applies.
pub(crate) fn replace_with_retranscription(
    conn: &Connection,
    id: i64,
    transcript: &str,
    engine: &str,
    model_id: Option<&str>,
    processing_time_ms: i64,
) -> AppResult<()> {
    let changed = conn.execute(
        "UPDATE transcriptions SET transcript=?2, original_transcript=?2, cleaned_transcript=NULL, grammar_llm_used=0, \
         engine=?3, model_id=?4, processing_time_ms=?5 WHERE id=?1",
        params![id, transcript, engine, model_id, processing_time_ms],
    )?;
    if changed == 0 {
        return Err("Transcript no longer exists".into());
    }
    Ok(())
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

/// Archives a dictation or file transcript (hidden from its list, nothing
/// deleted) or brings it back.
#[tauri::command]
pub async fn set_transcript_archived(id: i64, archived: bool) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || set_transcript_archived_in(&ensure_history_db()?, id, archived))
        .await??;
    crate::library::meeting_sync::request_sync();
    Ok(())
}

pub(crate) fn set_transcript_archived_in(conn: &Connection, id: i64, archived: bool) -> AppResult<()> {
    let changed = conn.execute(
        "UPDATE transcriptions SET archived=?2 WHERE id=?1",
        params![id, archived as i64],
    )?;
    if changed != 1 {
        return Err("This entry no longer exists".into());
    }
    Ok(())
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
#[tauri::command]
pub async fn list_transcript_history(
    limit: Option<u32>,
    offset: Option<u32>,
    kind: Option<HistoryKind>,
    archived: Option<bool>,
) -> AppResult<Vec<TranscriptRecord>> {
    let kind = kind.map(|value| value.as_filter().to_string());
    tauri::async_runtime::spawn_blocking(move || list_transcript_history_blocking(limit, offset, kind, archived))
        .await
        .map_err(|e| format!("list_transcript_history task failed: {}", e))?
}

fn list_transcript_history_blocking(
    limit: Option<u32>,
    offset: Option<u32>,
    kind: Option<String>,
    archived: Option<bool>,
) -> AppResult<Vec<TranscriptRecord>> {
    let conn = ensure_history_db()?;
    let limit = limit.unwrap_or(50) as i64;
    let offset = offset.unwrap_or(0) as i64;
    let filter = HistoryFilter {
        kind: kind.as_deref(),
        id: None,
        archived: Some(archived.unwrap_or(false)),
    };
    query_history_filtered(&conn, limit, offset, filter)
}

/// `kind` ("dictation" / "file") filters before the limit, so a page of one
/// kind isn't emptied by newer rows of the other.
#[cfg(test)]
fn query_history(conn: &Connection, limit: i64, offset: i64, kind: Option<&str>) -> AppResult<Vec<TranscriptRecord>> {
    query_history_where(conn, limit, offset, kind, None)
}

/// Archived and unarchived rows alike.
pub(crate) fn query_history_where(
    conn: &Connection,
    limit: i64,
    offset: i64,
    kind: Option<&str>,
    id: Option<i64>,
) -> AppResult<Vec<TranscriptRecord>> {
    query_history_filtered(
        conn,
        limit,
        offset,
        HistoryFilter {
            kind,
            id,
            archived: None,
        },
    )
}

/// `archived`: Some(false) = the feed, Some(true) = the Archived view, None = both.
/// The newest dictation's text (not files or archived ones), for the tray's
/// "Copy Last Transcript" when a paste didn't land.
pub(crate) fn latest_dictation_text(conn: &Connection) -> AppResult<Option<String>> {
    let filter = HistoryFilter {
        kind: Some("dictation"),
        id: None,
        archived: Some(false),
    };
    Ok(query_history_filtered(conn, 1, 0, filter)?
        .into_iter()
        .next()
        .map(|record| record.transcript)
        .filter(|text| !text.trim().is_empty()))
}

pub(crate) struct HistoryFilter<'a> {
    pub kind: Option<&'a str>,
    pub id: Option<i64>,
    pub archived: Option<bool>,
}

pub(crate) fn query_history_filtered(
    conn: &Connection,
    limit: i64,
    offset: i64,
    filter: HistoryFilter,
) -> AppResult<Vec<TranscriptRecord>> {
    let HistoryFilter { kind, id, archived } = filter;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT id, created_at, transcript, engine, duration_ms, grammar_llm_used, processing_time_ms, model_id, audio_source, kind, source_path, import_method, original_transcript, cleaned_transcript, review_audio_path, profile_name, job_id, display_name, origin_device, archived
             FROM transcriptions
             WHERE (?3 IS NULL OR COALESCE(kind, {KIND_FROM_SOURCE_SQL}) = ?3) AND (?4 IS NULL OR id=?4)
               AND (?5 IS NULL OR archived=?5)
             ORDER BY julianday(created_at) DESC, id DESC
             LIMIT ?1 OFFSET ?2"
        ))
        .map_err(|e| {
            log::warn!("[HISTORY] Failed to prepare history query: {}", e);
            format!("Failed to prepare history query: {}", e)
        })?;

    let rows = stmt
        .query_map(params![limit, offset, kind, id, archived.map(i64::from)], |row| {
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
                archived: row.get::<_, i64>(19)? != 0,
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
#[tauri::command]
pub async fn delete_transcript_history(id: i64) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || delete_transcript_history_blocking(id))
        .await
        .map_err(|e| format!("delete_transcript_history task failed: {}", e))?
}

pub(crate) fn delete_history_entry(
    conn: &Connection,
    id: i64,
    audio_root: impl FnOnce() -> AppResult<PathBuf>,
) -> AppResult<()> {
    delete_history_entry_if(conn, id, audio_root, |_| Ok(true)).map(|_| ())
}

/// Deletes the entry only when `keep_going` (run first, inside the same write
/// transaction) says so; returns whether it was deleted.
pub(crate) fn delete_history_entry_if(
    conn: &Connection,
    id: i64,
    audio_root: impl FnOnce() -> AppResult<PathBuf>,
    keep_going: impl FnOnce(&Connection) -> AppResult<bool>,
) -> AppResult<bool> {
    use rusqlite::OptionalExtension;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !keep_going(&tx)? {
        return Ok(false);
    }
    let audio: Option<String> = tx
        .query_row("SELECT review_audio_path FROM transcriptions WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    tx.execute("DELETE FROM transcriptions WHERE id=?1", [id])?;
    tx.commit().map_err(AppError::from)?;

    if let Some(audio) = audio {
        let path = PathBuf::from(audio);
        let owned = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("dictation_"))
            .is_some_and(|s| s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()));
        if owned {
            match audio_root() {
                Ok(root)
                    if root
                        .canonicalize()
                        .ok()
                        .is_some_and(|r| path.parent().and_then(|p| p.canonicalize().ok()).as_ref() == Some(&r)) =>
                {
                    if let Err(e) = std::fs::remove_file(&path) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            log::warn!(
                                "[HISTORY] Deleted transcript #{id}, but could not remove its review audio {}: {e}",
                                path.display()
                            );
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!(
                        "[HISTORY] Deleted transcript #{id}, but could not resolve audio folder to remove {}: {e}",
                        path.display()
                    );
                }
            }
        }
    }
    Ok(true)
}

fn delete_transcript_history_blocking(id: i64) -> AppResult<()> {
    let conn = ensure_history_db()?;
    delete_history_entry(&conn, id, || {
        Ok(crate::meetings::commands::meetings::get_meetings_dir()?.join("audio"))
    })?;
    // Other computers remove it on their next pass.
    crate::library::meeting_sync::request_sync();
    Ok(())
}

#[cfg(test)]
mod tests;
