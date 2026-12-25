//! Opening the app's SQLite database (`transcript_history.db`, which holds
//! dictation history and meetings).
//!
//! Every connection gets a busy timeout, so a write from one command waits for
//! another instead of failing with "database is locked", and the file uses WAL
//! so readers never block the writer. The schema setup (about twenty
//! `CREATE ... IF NOT EXISTS` statements and column migrations) used to run on
//! every open; it now runs only when the database's `user_version` differs
//! from [`SCHEMA_STAMP`], a hash of the schema source files taken at build
//! time. Any edit to one of them re-runs the whole setup once on the next
//! launch, and a fresh or recreated database (version 0) always gets it. It is
//! a build stamp, not a migration number: the setup itself must stay safe to
//! run on any older database.
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;

const fn fnv1a(bytes: &[u8], mut hash: u32) -> u32 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

/// Changes whenever any schema code changes. Kept
/// positive and non-zero: `user_version` is a signed 32-bit integer and 0
/// means "never set up".
pub(crate) const SCHEMA_STAMP: i32 = {
    // Every file whose code creates or alters a table in this database.
    let mut hash = 0x811c_9dc5;
    hash = fnv1a(include_bytes!("commands/history.rs"), hash);
    hash = fnv1a(include_bytes!("../meetings/commands/meetings/schema.rs"), hash);
    hash = fnv1a(include_bytes!("../meetings/commands/meetings/persist.rs"), hash);
    hash = fnv1a(include_bytes!("../meetings/commands/meetings/query.rs"), hash);
    hash = fnv1a(include_bytes!("../meetings/commands/meetings/vault.rs"), hash);
    hash = fnv1a(include_bytes!("commands/library.rs"), hash);
    hash = fnv1a(include_bytes!("../meetings/commands/align.rs"), hash);
    hash = fnv1a(include_bytes!("../meetings/commands/voice_bank.rs"), hash);
    ((hash & 0x7fff_ffff) | 1) as i32
};

/// How long a statement waits for another connection's write to finish.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Busy timeout, WAL and `synchronous=NORMAL` (safe with WAL: a power loss
/// can only lose the last transactions, never corrupt the file).
pub(crate) fn configure(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("Could not set the database busy timeout: {e}"))?;
    // In-memory databases report "memory" and stay that way; that is fine.
    // Switching a new file to WAL while another connection opens it can fail
    // with "locked" at once instead of waiting out the busy timeout, so retry.
    let started = std::time::Instant::now();
    loop {
        match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
            Ok(_) => break,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) && started.elapsed() < BUSY_TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("Could not enable the database journal: {e}")),
        }
    }
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| format!("Could not set database durability: {e}"))
}

/// Makes `LIKE` on this connection ignore case in every alphabet. SQLite's own
/// folds A-Z only, so searching "école" missed "École".
pub(crate) fn fold_case_in_search(conn: &Connection) -> Result<(), String> {
    use rusqlite::functions::{Context, FunctionFlags};
    use rusqlite::types::ValueRef;
    fn like(ctx: &mut Context<'_>) -> rusqlite::Result<Option<bool>> {
        // `text LIKE pattern ESCAPE escape` calls like(pattern, text, escape).
        let text = match ctx.get_raw(1) {
            ValueRef::Null => return Ok(None),
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes),
            ValueRef::Integer(n) => n.to_string().into(),
            ValueRef::Real(n) => n.to_string().into(),
        };
        if matches!(ctx.get_raw(0), ValueRef::Null) {
            return Ok(None);
        }
        // Built once per query, not once per row.
        let regex = ctx.get_or_create_aux(0, |pattern| -> Result<_, Box<dyn std::error::Error + Send + Sync>> {
            let escape = if ctx.len() > 2 {
                ctx.get::<String>(2)?.chars().next()
            } else {
                None
            };
            Ok(regex::Regex::new(&like_regex(pattern.as_str()?, escape))?)
        })?;
        Ok(Some(regex.is_match(&text)))
    }
    for arguments in [2, 3] {
        conn.create_scalar_function(
            "like",
            arguments,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS,
            like,
        )
        .map_err(|e| format!("Could not set up search: {e}"))?;
    }
    Ok(())
}

/// A LIKE pattern as a regular expression: `%` is any text, `_` one character,
/// and `escape` makes either of them literal.
fn like_regex(pattern: &str, escape: Option<char>) -> String {
    let mut regex = String::from("(?is)^");
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            c if Some(c) == escape => {
                regex.extend(chars.next().map(|next| regex::escape(next.encode_utf8(&mut [0; 4]))))
            }
            '%' => regex.push_str(".*"),
            '_' => regex.push('.'),
            c => regex.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    regex.push('$');
    // "%word%", what every search sends, is a plain search for the word.
    match regex.strip_prefix("(?is)^.*").and_then(|r| r.strip_suffix(".*$")) {
        Some(word) => format!("(?is){word}"),
        None => regex,
    }
}

/// Opens the app database at `path`, configured, with the history and meetings
/// schema set up if this build has not set it up yet.
pub(crate) fn open_app_db(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| format!("Failed to open the database at {}: {e}", path.display()))?;
    configure(&conn)?;
    fold_case_in_search(&conn)?;
    ensure_schema(&conn)?;
    Ok(conn)
}

/// Runs both schema setups unless `user_version` already records this build's.
pub(crate) fn ensure_schema(conn: &Connection) -> Result<(), String> {
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| format!("Could not read the database version: {e}"))?;
    if version == SCHEMA_STAMP {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Could not begin database schema setup: {e}"))?;
    let version: i32 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| format!("Could not read the database version: {e}"))?;
    if version == SCHEMA_STAMP {
        return Ok(());
    }
    crate::library::commands::history::init_history_schema_in_tx(&tx)?;
    crate::meetings::commands::meetings::ensure_meetings_schema(&tx)?;
    tx.pragma_update(None, "user_version", SCHEMA_STAMP)
        .map_err(|e| format!("Could not record the database version: {e}"))?;
    tx.commit()
        .map_err(|e| format!("Could not commit database schema setup: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(conn: &Connection) -> Vec<String> {
        conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn search_ignores_case_in_every_alphabet() {
        let conn = Connection::open_in_memory().unwrap();
        fold_case_in_search(&conn).unwrap();
        let like = |text: Option<&str>, pattern: &str| -> Option<bool> {
            conn.query_row("SELECT ?1 LIKE ?2 ESCAPE '\\'", rusqlite::params![text, pattern], |r| {
                r.get(0)
            })
            .unwrap()
        };
        for (text, pattern, expected) in [
            ("Rendez-vous à l'École", "%école%", true),
            ("ПРИВЕТ, мир", "%привет%", true),
            ("Straße", "%STRAßE%", true),
            ("Budget review", "%BUDGET%", true),
            ("école", "%ecole%", false),
            // As SQLite's own does it.
            ("100% done", "%100\\%%", true),
            ("1000 done", "%100\\%%", false),
            ("a_b", "%a\\_b%", true),
            ("axb", "%a\\_b%", false),
            ("axb", "a_b", true),
            ("line one\nline two", "%one%two%", true),
            ("a.c", "%.%", true),
            ("abc", "%.%", false),
            ("abc", "%", true),
            ("abc", "%%", true),
            ("", "", true),
            ("abc", "ab", false),
            ("abc", "ab%", true),
            ("c:\\x", "%c:\\\\x%", true),
        ] {
            assert_eq!(like(Some(text), pattern), Some(expected), "{text:?} LIKE {pattern:?}");
        }
        assert_eq!(like(None, "%a%"), None);
        // Each row gets its own answer, and numbers read as text.
        let hits: Vec<String> = conn
            .prepare("SELECT column1 FROM (VALUES ('Élan'), ('plan'), ('ÉTÉ'), (125)) WHERE column1 LIKE '%É%' OR column1 LIKE '1_5'")
            .unwrap()
            .query_map([], |r| Ok(format!("{:?}", r.get_ref(0)?.data_type())))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(hits, ["Text", "Text", "Integer"]);
    }

    #[test]
    fn a_new_database_gets_both_schemas_and_this_builds_stamp() {
        let dir = std::env::temp_dir().join(format!("taurscribe-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fresh.db");
        let _ = std::fs::remove_file(&path);
        let conn = open_app_db(&path).unwrap();
        let names = tables(&conn);
        assert!(names.iter().any(|t| t == "transcriptions"), "{names:?}");
        assert!(names.iter().any(|t| t == "meetings"), "{names:?}");
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_STAMP);
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_db(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("taurscribe-db-{name}-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript_history.db");
        (dir, path)
    }

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        conn.prepare(&format!("PRAGMA table_info({table})"))
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn every_connection_waits_for_writers_and_uses_normal_durability() {
        let (dir, path) = temp_db("pragmas");
        let conn = open_app_db(&path).unwrap();
        let timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!(timeout, 5000);
        // 1 = NORMAL.
        let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 1);
        // A second connection (another command) gets the same settings, and
        // reads while the first holds a write transaction (WAL).
        let other = open_app_db(&path).unwrap();
        let timeout: i64 = other.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!(timeout, 5000);
        conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used) VALUES('2026-11-01T00:00:00Z','pending','whisper',0);").unwrap();
        let visible: i64 = other
            .query_row("SELECT count(*) FROM transcriptions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(visible, 0, "a reader sees the last commit, not the open write");
        conn.execute_batch("COMMIT").unwrap();
        let visible: i64 = other
            .query_row("SELECT count(*) FROM transcriptions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(visible, 1);
        drop((conn, other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_again_with_this_builds_stamp_skips_the_setup() {
        let (dir, path) = temp_db("stamp");
        drop(open_app_db(&path).unwrap());
        // Remove something the setup would recreate: a reopen must not run it.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE meeting_tags").unwrap();
        drop(conn);
        let conn = open_app_db(&path).unwrap();
        assert!(!tables(&conn).iter().any(|t| t == "meeting_tags"));
        // A different stamp (another build) runs it once more.
        conn.pragma_update(None, "user_version", SCHEMA_STAMP.wrapping_add(2))
            .unwrap();
        drop(conn);
        let conn = open_app_db(&path).unwrap();
        assert!(tables(&conn).iter().any(|t| t == "meeting_tags"));
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_database_from_the_october_23_build_upgrades_and_keeps_its_data() {
        let (dir, path) = temp_db("upgrade");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(include_str!("../../tests/fixtures/db/history-2026-10-23.sql"))
            .unwrap();
        let version: i32 = old.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, 0);
        drop(old);

        let conn = open_app_db(&path).unwrap();
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_STAMP);
        let names = tables(&conn);
        for table in [
            "meeting_bookmarks",
            "meeting_word_timings",
            "meeting_tags",
            "speaker_vault",
        ] {
            assert!(names.iter().any(|t| t == table), "{table} missing: {names:?}");
        }
        assert!(columns(&conn, "meetings").iter().any(|c| c == "origin_device"));

        // The old rows are all still there and read through today's code.
        let dictations: Vec<(i64, String)> = conn
            .prepare("SELECT id, transcript FROM transcriptions ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(dictations.len(), 3);
        assert_eq!(dictations[0].1, "Send the release notes to Priya before Friday.");
        let meetings =
            crate::meetings::commands::meetings::list_meetings_in(&conn, None, None, None, None, None).unwrap();
        assert_eq!(meetings.len(), 1);
        assert_eq!(
            (meetings[0].title.as_str(), meetings[0].platform.as_str()),
            ("Budget sync", "zoom")
        );
        let turns = crate::meetings::commands::meetings::stored_turns(&conn, 1).unwrap();
        assert_eq!(turns.len(), 2);
        let sam: (String, i64) = conn
            .query_row(
                "SELECT name, meeting_count FROM speaker_vault WHERE id='sam'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(sam, ("Sam".into(), 1));
        // New rows can be written next to the old ones.
        conn.execute(
            "INSERT INTO meeting_bookmarks(id,meeting_id,at_ms,label,created_at) VALUES('b1',1,2000,'Decision','')",
            [],
        )
        .unwrap();
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_meeting_removes_its_bookmarks_and_word_timings_only() {
        let conn = crate::app::test_support::app_db();
        conn.execute_batch(
            "INSERT INTO meetings (id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category) VALUES
               (1,'call_1','Deleted','zoom','','','2026-10-22T15:00:00+00:00',7000,'','General'),
               (2,'call_2','Kept','meet','','','2026-10-24T10:00:00+00:00',1000,'','General');
             INSERT INTO meeting_turns (id,meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text) VALUES
               (1,1,'sam','Sam',0,4000,1,'The budget is final.'),
               (2,1,'speaker_you','You',4500,7000,0,'I will send it today.'),
               (3,2,'sam','Sam',0,900,1,'Other meeting.');
             INSERT INTO meeting_bookmarks(id,meeting_id,at_ms,label,created_at) VALUES('b1',1,2000,'Decision',''),('b2',2,100,'Kept','');
             INSERT INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words) VALUES
               (1,'The budget is final.',0,4000,'k','en','[]'),(3,'Other meeting.',0,900,'k','en','[]');",
        )
        .unwrap();
        crate::meetings::commands::meetings::delete_meeting_internal(&conn, 1).unwrap();
        let ids = |sql: &str| -> Vec<String> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |r| r.get::<_, rusqlite::types::Value>(0))
                .unwrap()
                .map(|v| format!("{:?}", v.unwrap()))
                .collect()
        };
        assert_eq!(ids("SELECT id FROM meeting_bookmarks"), ["Text(\"b2\")"]);
        assert_eq!(ids("SELECT turn_id FROM meeting_word_timings"), ["Integer(3)"]);
        assert_eq!(ids("SELECT id FROM meeting_turns"), ["Integer(3)"]);
        assert_eq!(ids("SELECT id FROM meetings"), ["Integer(2)"]);
    }

    #[test]
    fn the_schema_runs_again_when_the_stamp_differs() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
        ensure_schema(&conn).unwrap();
        assert!(tables(&conn).iter().any(|t| t == "transcriptions"));
        // With the stamp in place a dropped table is not recreated: the setup is skipped.
        conn.execute_batch("DROP TABLE transcriptions").unwrap();
        ensure_schema(&conn).unwrap();
        assert!(!tables(&conn).iter().any(|t| t == "transcriptions"));
    }

    fn open_app_db_concurrently(path: &Path, threads: usize) {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let path = path.to_path_buf();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let conn = open_app_db(&path).unwrap();
                    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
                    assert_eq!(version, SCHEMA_STAMP);
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
    }

    #[test]
    fn concurrent_opens_serialize_fresh_and_upgrade_schema_setup() {
        // 1. Fresh database opened concurrently by 6 threads.
        let (fresh_dir, fresh_path) = temp_db("concurrent-fresh");
        open_app_db_concurrently(&fresh_path, 6);
        let fresh = open_app_db(&fresh_path).unwrap();
        let fresh_tables = tables(&fresh);
        assert!(fresh_tables.iter().any(|t| t == "transcriptions"));
        assert!(fresh_tables.iter().any(|t| t == "meetings"));
        drop(fresh);
        let _ = std::fs::remove_dir_all(&fresh_dir);

        // 2. Upgrading the October 23 fixture with a NULL-clip_path vault embedding
        //    and a pre-reviewed meetings table must run atomically without duplicating
        //    voiceprints or skipping the reviewed backfill.
        let (upg_dir, upg_path) = temp_db("concurrent-upgrade");
        {
            let old = Connection::open(&upg_path).unwrap();
            old.execute_batch(include_str!("../../tests/fixtures/db/history-2026-10-23.sql"))
                .unwrap();
            old.execute_batch(
                "ALTER TABLE meetings DROP COLUMN reviewed;
                 DELETE FROM speaker_voiceprints;
                 UPDATE speaker_vault SET embedding_json = '[0.25, 0.75]', snippet_path = NULL WHERE id = 'sam';",
            )
            .unwrap();
        }
        open_app_db_concurrently(&upg_path, 6);
        let conn = open_app_db(&upg_path).unwrap();
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_STAMP);
        let reviewed: i64 = conn
            .query_row("SELECT reviewed FROM meetings WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(reviewed, 1, "pre-upgrade meetings must be marked reviewed");
        let voiceprints: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM speaker_voiceprints WHERE person_id = 'sam'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(voiceprints, 1, "NULL clip_path voiceprint must not be duplicated");
        drop(conn);
        let _ = std::fs::remove_dir_all(&upg_dir);
    }
}
