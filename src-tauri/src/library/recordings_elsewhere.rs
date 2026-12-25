//! Recordings in use outside the current recordings folder. Changing the folder
//! without moving the files leaves the earlier ones where they are.
use crate::app::error::AppResult;
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Where meetings, their speakers and people keep recordings and clips.
const AUDIO_COLUMNS: [(&str, &str); 7] = [
    ("meetings", "audio_path"),
    ("meeting_turns", "snippet_path"),
    ("meeting_turns", "candidate_snippets"),
    ("speaker_vault", "snippet_path"),
    ("speaker_vault", "candidate_snippets"),
    ("speaker_voiceprints", "clip_path"),
    ("transcriptions", "review_audio_path"),
];

/// Every recording and clip `conn` uses that exists outside `root`, with the
/// voice sample kept beside a clip.
pub(crate) fn recordings_outside(conn: &Connection, root: &Path) -> AppResult<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    for (table, column) in AUDIO_COLUMNS {
        let known: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !known {
            continue;
        }
        let values: Vec<String> = conn
            .prepare(&format!(
                "SELECT DISTINCT {column} FROM {table} WHERE {column} IS NOT NULL AND {column}<>''"
            ))?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for value in values {
            let paths = serde_json::from_str::<Vec<String>>(&value).unwrap_or_else(|_| vec![value]);
            for path in paths.into_iter().map(PathBuf::from) {
                if !path.is_absolute() || path.starts_with(root) || found.contains(&path) || !path.is_file() {
                    continue;
                }
                let voice = crate::meetings::diarization::voice_sample_path(&path.to_string_lossy());
                if voice != path && voice.is_file() {
                    found.insert(voice);
                }
                found.insert(path);
            }
        }
    }
    Ok(found)
}

/// Lets the window play recordings left in an earlier folder: it may only open
/// the current one, so they showed as missing after a restart.
pub(crate) fn allow_playback(app: &tauri::AppHandle, root: &Path) {
    use tauri::Manager;
    let outside =
        match crate::meetings::commands::meetings::open_connection().and_then(|conn| recordings_outside(&conn, root)) {
            Ok(outside) => outside,
            Err(e) => {
                log::warn!("[STORAGE] Could not look for recordings in an earlier folder: {e}");
                return;
            }
        };
    let scope = app.asset_protocol_scope();
    for (path, folder) in playback_scope(&outside) {
        let allowed = if folder {
            scope.allow_directory(&path, false)
        } else {
            scope.allow_file(&path)
        };
        if let Err(e) = allowed {
            log::warn!("[STORAGE] Could not allow {} for playback: {e}", path.display());
        }
    }
}

/// What to allow for `files`: the app's own `audio` and `snippets` folders as a
/// whole (`true`), any other place one file at a time.
fn playback_scope(files: &BTreeSet<PathBuf>) -> BTreeSet<(PathBuf, bool)> {
    files
        .iter()
        .map(|file| match file.parent() {
            Some(dir) if dir.file_name().is_some_and(|n| n == "audio" || n == "snippets") => (dir.to_path_buf(), true),
            _ => (file.clone(), false),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recordings_left_in_an_earlier_folder_can_be_played() {
        let dir = std::env::temp_dir().join(format!("taurscribe-elsewhere-{:016x}", rand::random::<u64>()));
        let (old, new) = (dir.join("old"), dir.join("new"));
        for folder in [
            old.join("audio"),
            old.join("snippets"),
            new.join("audio"),
            dir.join("desk"),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let file = |path: PathBuf| {
            std::fs::write(&path, b"audio").unwrap();
            path
        };
        let kept = file(old.join("audio/meeting_1.webm"));
        let clip = file(old.join("snippets/a.webm"));
        let own = file(dir.join("desk/call.wav"));
        file(new.join("audio/meeting_2.webm"));
        let conn = crate::app::test_support::meetings_db();
        let add = |id: i64, audio: &Path| {
            conn.execute(
                "INSERT INTO meetings (id,session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category) VALUES (?1,'s-'||?1,'m','x','x','','2026-12-21T00:00:00Z',1,?2,'','General')",
                rusqlite::params![id, audio.to_string_lossy()],
            )
            .unwrap();
        };
        add(1, &kept);
        add(2, &new.join("audio/meeting_2.webm"));
        add(3, &own);
        add(4, &old.join("audio/deleted.webm"));
        conn.execute(
            "INSERT INTO meeting_turns (meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text,candidate_snippets) VALUES (1,'a','A',0,1,1,'hi',?1)",
            [serde_json::to_string(&[clip.to_string_lossy()]).unwrap()],
        )
        .unwrap();
        let outside = recordings_outside(&conn, &new).unwrap();
        assert_eq!(outside, BTreeSet::from([kept, clip, own.clone()]));
        assert_eq!(
            playback_scope(&outside),
            BTreeSet::from([(old.join("audio"), true), (old.join("snippets"), true), (own, false)])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
