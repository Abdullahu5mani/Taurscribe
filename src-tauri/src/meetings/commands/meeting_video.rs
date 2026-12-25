//! Exact-file asset access for videos the user already imported into a meeting.
use crate::meetings::recording_import::RecordingSource;
use rusqlite::Connection;
use tauri::Manager;

fn video_sources(conn: &Connection, meeting_id: i64) -> Result<Vec<RecordingSource>, String> {
    let json: Option<String> = conn
        .query_row(
            "SELECT recording_sources FROM meetings WHERE id=?1",
            [meeting_id],
            |r| r.get(0),
        )
        .map_err(|_| "Meeting not found")?;
    let sources: Vec<RecordingSource> = json
        .map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(|_| "Invalid recording sources")?
        .unwrap_or_default();
    Ok(sources
        .into_iter()
        .filter(|source| {
            let path = std::path::Path::new(&source.path);
            path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ["mp4", "mov", "mkv", "webm"].contains(&ext.to_ascii_lowercase().as_str()))
        })
        .collect())
}
#[tauri::command]
pub async fn get_meeting_video_sources(app: tauri::AppHandle, meeting_id: i64) -> Result<Vec<RecordingSource>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let sources = video_sources(&super::meetings::open_connection()?, meeting_id)?;
        for source in &sources {
            app.asset_protocol_scope()
                .allow_file(&source.path)
                .map_err(|e| format!("Could not enable local video playback: {e}"))?;
        }
        Ok(sources)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn videos_are_limited_to_existing_imported_files_and_keep_join_offsets() {
        let dir = std::env::temp_dir().join(format!("taurscribe-video-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = |name: &str, offset| RecordingSource {
            path: dir.join(name).to_string_lossy().into_owned(),
            name: name.into(),
            duration_ms: 5000,
            offset_ms: offset,
            recorded_start: None,
            recorded_end: None,
            timestamp_source: None,
            file_created_at: None,
            file_modified_at: None,
        };
        let sources = vec![
            source("first.MP4", 3000),
            source("audio.wav", 0),
            source("missing.mov", 8000),
        ];
        std::fs::write(&sources[0].path, b"fixture").unwrap();
        std::fs::write(&sources[1].path, b"fixture").unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meetings(id INTEGER PRIMARY KEY,recording_sources TEXT)")
            .unwrap();
        conn.execute(
            "INSERT INTO meetings VALUES(1,?1)",
            [serde_json::to_string(&sources).unwrap()],
        )
        .unwrap();
        let videos = video_sources(&conn, 1).unwrap();
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].offset_ms, 3000);
        assert_eq!(videos[0].path, sources[0].path);
        assert!(video_sources(&conn, 999).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
