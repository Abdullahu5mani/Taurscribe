//! Word timing refinement with Taurscribe's bundled boundary model
//! (`crate::speech::tick`). Runs in-process on every platform; audio and
//! text never leave the device and nothing is downloaded.
use crate::app::error::{AppError, AppResult};
use crate::speech::tick::{Audio, Refiner};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tauri::Emitter;

static ACTIVE: Mutex<Option<String>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// The model is trained on English speech only so far.
const LANGUAGES: &[&str] = &["en"];

#[derive(Serialize, Deserialize)]
struct Config {
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}
fn enabled_by_default() -> bool {
    true
}
impl Default for Config {
    fn default() -> Self {
        Self { enabled: true }
    }
}
#[derive(Serialize)]
pub struct AlignStatus {
    supported: bool,
    enabled: bool,
    downloaded: bool,
    model_bytes: usize,
    languages: &'static [&'static str],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlignedWord {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default)]
    pub refined: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnWordTiming {
    pub turn_id: i64,
    pub words: Vec<AlignedWord>,
}
/// A proposed word range in seconds, before the safety checks in `checked_words`.
#[derive(Clone)]
pub struct ProposedWord {
    pub text: String,
    pub start: f64,
    pub end: f64,
    pub refined: bool,
}
pub struct ProposedTurn {
    pub turn_id: i64,
    pub words: Vec<ProposedWord>,
}
struct Job;
impl Job {
    fn begin(id: &str) -> AppResult<Self> {
        if id.is_empty() || id.len() > 120 {
            return Err("Invalid alignment request".into());
        }
        let mut active = ACTIVE.lock()?;
        if active.is_some() {
            return Err("Word timing is already being prepared".into());
        }
        CANCEL.store(false, Ordering::SeqCst);
        *active = Some(id.into());
        Ok(Self)
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            *active = None;
        }
    }
}
fn root() -> AppResult<PathBuf> {
    Ok(crate::library::storage::app_data_root()?.join("align"))
}
fn config() -> Config {
    root()
        .ok()
        .and_then(|r| std::fs::read(r.join("settings.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
fn check_enabled() -> AppResult<()> {
    if !config().enabled {
        return Err("Turn on word timing refinement in Settings → Meetings first".into());
    }
    Ok(())
}
/// Removes the audio copies a quit left behind while word timing was being
/// prepared. A running job is using its copy, so nothing is touched then.
pub(crate) fn remove_stale_work() {
    let Ok(active) = ACTIVE.lock() else { return };
    if active.is_none() {
        if let Ok(root) = root() {
            let _ = std::fs::remove_dir_all(root.join("work"));
        }
    }
}
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> AppResult<Self> {
        let dir = root()?.join("work").join(format!("{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self(dir))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// The recording as 16 kHz mono f32 in a private scratch file, so a long
/// meeting is never held in memory; turns read only the windows they need.
struct FileAudio {
    file: std::fs::File,
    samples: i64,
}
impl Audio for FileAudio {
    fn read(&mut self, start: i64, out: &mut [f32]) -> Result<(), String> {
        out.fill(0.0);
        let (a, b) = (start.max(0), (start + out.len() as i64).min(self.samples));
        if b <= a {
            return Ok(());
        }
        let mut bytes = vec![0u8; (b - a) as usize * 4];
        self.file
            .seek(SeekFrom::Start(a as u64 * 4))
            .map_err(|e| e.to_string())?;
        self.file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        for (o, c) in out[(a - start) as usize..].iter_mut().zip(bytes.chunks_exact(4)) {
            *o = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        }
        Ok(())
    }
}
/// Decodes and resamples the recording packet by packet into `path`.
fn write_pcm_16k(audio: &Path, path: &Path) -> AppResult<FileAudio> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut resampler: Option<crate::audio::audio_preprocess::StreamingResampler> = None;
    let mut samples = 0i64;
    let mut put = |file: &mut std::io::BufWriter<std::fs::File>, part: Vec<f32>| -> Result<(), String> {
        samples += part.len() as i64;
        for value in part {
            file.write_all(&value.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    crate::audio::audio_decode::decode_audio_mono_stream_strict(audio, |part, rate, _, _| {
        if CANCEL.load(Ordering::SeqCst) {
            return Err("Word timing canceled".into());
        }
        if resampler.is_none() {
            resampler = Some(crate::audio::audio_preprocess::StreamingResampler::new(rate)?);
        }
        let out = resampler.as_mut().ok_or("Resampler unavailable")?.push(part)?;
        put(&mut file, out)
    })?;
    if let Some(mut resampler) = resampler {
        put(&mut file, resampler.finish()?)?;
    }
    file.flush()?;
    drop(file);
    Ok(FileAudio {
        file: std::fs::File::open(path)?,
        samples,
    })
}

#[tauri::command]
pub async fn get_align_status() -> AppResult<AlignStatus> {
    Ok(AlignStatus {
        supported: true,
        enabled: config().enabled,
        downloaded: true,
        model_bytes: crate::speech::tick::MODEL_BYTES,
        languages: LANGUAGES,
    })
}
#[tauri::command]
pub async fn set_align_enabled(app: tauri::AppHandle, enabled: bool) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = root()?;
        std::fs::create_dir_all(&root)?;
        let tmp = root.join(format!(".settings-{:032x}", rand::random::<u128>()));
        let result = (|| {
            std::fs::write(&tmp, serde_json::to_vec(&Config { enabled })?)?;
            std::fs::rename(&tmp, root.join("settings.json")).map_err(AppError::from)
        })();
        let _ = std::fs::remove_file(tmp);
        if !enabled {
            CANCEL.store(true, Ordering::SeqCst);
        }
        if result.is_ok() {
            let _ = app.emit(crate::app::events::ALIGN_STATUS_CHANGED, ());
        }
        result
    })
    .await?
}
#[tauri::command]
pub fn cancel_align_word_timing(request_id: String) {
    if let Ok(active) = ACTIVE.lock() {
        if active.as_deref() == Some(&request_id) {
            CANCEL.store(true, Ordering::SeqCst);
        }
    }
}

pub fn ensure_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meeting_word_timings (
        turn_id INTEGER PRIMARY KEY, text TEXT NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL,
        audio_key TEXT NOT NULL, language TEXT NOT NULL, words TEXT NOT NULL
    ); CREATE TRIGGER IF NOT EXISTS remove_turn_word_timings AFTER DELETE ON meeting_turns
       BEGIN DELETE FROM meeting_word_timings WHERE turn_id=OLD.id; END;",
    )
    .map_err(AppError::from)
}
pub(crate) fn audio_key(path: &str) -> AppResult<String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Recording unavailable: {e}"))?;
    let time = meta.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    Ok(format!("{path}:{}:{time}", meta.len()))
}
pub fn load_timings(conn: &Connection, meeting: i64, audio: Option<&str>) -> AppResult<Vec<TurnWordTiming>> {
    let Some(key) = audio.and_then(|path| audio_key(path).ok()) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare("SELECT t.id,a.words FROM meeting_turns t JOIN meeting_word_timings a ON a.turn_id=t.id
        WHERE t.meeting_id=?1 AND a.text=t.text AND a.start_ms=t.start_ms AND a.end_ms=t.end_ms AND a.audio_key=?2 ORDER BY t.start_ms,t.id")?;
    let rows = stmt.query_map(params![meeting, key], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (turn_id, json) = row?;
        // A corrupt optional cache must never hide an otherwise intact meeting.
        if let Ok(words) = serde_json::from_str(&json) {
            out.push(TurnWordTiming { turn_id, words });
        }
    }
    Ok(out)
}
#[derive(Clone)]
pub struct InputTurn {
    pub id: i64,
    pub text: String,
    pub start: u64,
    pub end: u64,
}
pub fn seeds(turn: &InputTurn) -> ProposedTurn {
    let tokens: Vec<_> = turn.text.split_whitespace().collect();
    let weight: usize = tokens.iter().map(|s| s.chars().count() + 1).sum();
    let mut at = turn.start as f64 / 1000.0;
    let span = (turn.end - turn.start) as f64 / 1000.0;
    let words = tokens
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let end = if i + 1 == tokens.len() {
                turn.end as f64 / 1000.0
            } else {
                at + span * (text.chars().count() + 1) as f64 / weight as f64
            };
            let word = ProposedWord {
                text: (*text).into(),
                start: at,
                end,
                refined: false,
            };
            at = end;
            word
        })
        .collect();
    ProposedTurn {
        turn_id: turn.id,
        words,
    }
}
fn checked_words(turn: &InputTurn, result: &ProposedTurn) -> AppResult<Vec<AlignedWord>> {
    let original = seeds(turn);
    if result.turn_id != turn.id || result.words.len() != original.words.len() {
        return Err("Word timing changed the transcript".into());
    }
    let mut end = turn.start;
    let words: Vec<AlignedWord> = result
        .words
        .iter()
        .zip(&original.words)
        .map(|(word, seed)| {
            if word.text != seed.text || !word.start.is_finite() || !word.end.is_finite() {
                return Err("Invalid word timing result".into());
            }
            let s = (word.start.max(0.0) * 1000.0).round() as u64;
            let e = (word.end.max(0.0) * 1000.0).round() as u64;
            // Unsafe corrections keep the proposed range. Neither a model nor a
            // damaged cache may move words outside the source turn or out of order.
            let safe = s >= end && e > s && s >= turn.start && e <= turn.end;
            let (s, e, refined) = if safe {
                (s, e, word.refined)
            } else {
                let s = ((seed.start * 1000.0).round() as u64).max(end).min(turn.end);
                let e = ((seed.end * 1000.0).round() as u64).max(s).min(turn.end);
                (s, e, false)
            };
            end = e;
            Ok(AlignedWord {
                text: word.text.clone(),
                start_ms: s,
                end_ms: e,
                refined,
            })
        })
        .collect::<Result<_, String>>()?;
    if words.iter().all(|w| w.end_ms > w.start_ms) {
        return Ok(words);
    }
    // An overlong earlier correction can leave no room for a later estimate.
    // Fall back for the whole turn so the UI never reports discarded refinements.
    let estimates: Vec<AlignedWord> = original
        .words
        .iter()
        .map(|w| AlignedWord {
            text: w.text.clone(),
            start_ms: (w.start * 1000.0).round() as u64,
            end_ms: (w.end * 1000.0).round() as u64,
            refined: false,
        })
        .collect();
    if estimates.iter().any(|w| w.end_ms <= w.start_ms) {
        return Err("Transcript turn is too short for word timing".into());
    }
    Ok(estimates)
}

/// Refined words for one turn; the estimates (unrefined) when the model cannot
/// place them. `checked_words` keeps every word inside its turn and in order.
fn refine_turn(refiner: &mut Refiner, audio: &mut dyn Audio, turn: &InputTurn) -> AppResult<Vec<AlignedWord>> {
    let tokens: Vec<&str> = turn.text.split_whitespace().collect();
    let proposed = match refiner.refine_turn(audio, turn.start, turn.end, &tokens) {
        Ok(Some(words)) => ProposedTurn {
            turn_id: turn.id,
            words: tokens
                .iter()
                .zip(words)
                .map(|(text, w)| ProposedWord {
                    text: (*text).into(),
                    start: w.start_ms as f64 / 1000.0,
                    end: w.end_ms as f64 / 1000.0,
                    refined: w.refined,
                })
                .collect(),
        },
        Ok(None) => seeds(turn),
        Err(e) => {
            log::warn!("Word timing kept estimates for turn {}: {e}", turn.id);
            seeds(turn)
        }
    };
    checked_words(turn, &proposed)
}

#[tauri::command]
pub async fn refine_meeting_word_timing(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::app::state::AudioState>,
    meeting_id: i64,
    language: String,
    request_id: String,
) -> AppResult<Vec<TurnWordTiming>> {
    check_enabled()?;
    if !LANGUAGES.contains(&language.as_str()) {
        return Err("Word timing refinement supports English for now".into());
    }
    let job = Job::begin(&request_id)?;
    // Storage moves and a recording must not replace the audio while it is snapshotted.
    let transition = state.begin_recording_transition()?;
    let operation = state.begin_model_operation()?;
    if state.recording_handle.lock()?.is_some() || crate::files::commands::file_transcription::file_job_active() {
        return Err("Wait for recording or transcription to finish before refining word timing".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _job=job;
        check_enabled()?;
        let conn=super::meetings::open_connection()?;
        let audio:String=conn.query_row("SELECT audio_path FROM meetings WHERE id=?1",[meeting_id],|r|r.get(0)).map_err(|_|"This meeting has no recording")?;
        let key=audio_key(&audio)?;
        let mut stmt=conn.prepare("SELECT id,text,start_ms,end_ms FROM meeting_turns WHERE meeting_id=?1 ORDER BY start_ms,id").map_err(|e|e.to_string())?;
        let turns=stmt.query_map([meeting_id],|r|Ok(InputTurn{id:r.get(0)?,text:r.get(1)?,start:r.get(2)?,end:r.get(3)?})).map_err(|e|e.to_string())?.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?;
        drop(stmt);
        if turns.is_empty() {return Err("This meeting has no timed transcript turns".into());}
        if turns.iter().any(|t|t.end<=t.start) {return Err("This meeting has invalid turn times".into());}
        // Hold the gates only for the snapshot; the checks before commit catch later changes.
        drop((transition,operation));
        let progress=|stage:String| {let _=app.emit(crate::app::events::ALIGN_WORD_TIMING_PROGRESS,serde_json::json!({"meeting_id":meeting_id,"request_id":request_id,"stage":stage}));};
        progress("Preparing audio".into());
        let scratch=Scratch::new()?;
        let mut pcm=write_pcm_16k(Path::new(&audio),&scratch.0.join("audio.f32"))?;
        let mut refiner=Refiner::load()?;
        let mut timings=Vec::with_capacity(turns.len());
        let mut reported=std::time::Instant::now();
        for (i,turn) in turns.iter().enumerate() {
            if CANCEL.load(Ordering::SeqCst) {return Err("Word timing canceled".into());}
            if i==0 || reported.elapsed().as_millis()>=500 {
                progress(format!("Refining word timing {}/{}",i+1,turns.len()));
                reported=std::time::Instant::now();
            }
            timings.push(TurnWordTiming{turn_id:turn.id,words:refine_turn(&mut refiner,&mut pcm,turn)?});
        }
        if CANCEL.load(Ordering::SeqCst) {return Err("Word timing canceled".into());}
        if audio_key(&audio)?!=key {return Err("The recording changed during refinement; retry with the current recording".into());}
        let tx=conn.unchecked_transaction().map_err(|e|e.to_string())?;
        let current_audio:Option<String>=tx.query_row("SELECT audio_path FROM meetings WHERE id=?1",[meeting_id],|r|r.get(0)).ok().flatten();
        if current_audio.as_deref()!=Some(audio.as_str()) {return Err("The recording changed during refinement; retry with the current recording".into());}
        for (turn,timing) in turns.iter().zip(&timings) {
            let current:Option<(String,u64,u64)>=tx.query_row("SELECT text,start_ms,end_ms FROM meeting_turns WHERE id=?1 AND meeting_id=?2",params![turn.id,meeting_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).ok();
            if current!=Some((turn.text.clone(),turn.start,turn.end)) {return Err("The transcript changed during refinement; retry with the current transcript".into());}
            tx.execute("INSERT OR REPLACE INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![turn.id,turn.text,turn.start,turn.end,key,language,serde_json::to_string(&timing.words).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?;
        }
        tx.commit().map_err(|e|e.to_string())?;
        Ok(timings)
    }).await.map_err(|e|e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn turn() -> InputTurn {
        InputTurn {
            id: 1,
            text: "Hello, world!".into(),
            start: 1000,
            end: 3000,
        }
    }
    #[test]
    fn refinement_preserves_exact_words_and_safe_ranges() {
        let turn = turn();
        let result = ProposedTurn {
            turn_id: 1,
            words: vec![
                ProposedWord {
                    text: "Hello,".into(),
                    start: 1.1,
                    end: 1.5,
                    refined: true,
                },
                ProposedWord {
                    text: "world!".into(),
                    start: 2.1,
                    end: 2.7,
                    refined: true,
                },
            ],
        };
        let words = checked_words(&turn, &result).unwrap();
        assert_eq!(
            words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            ["Hello,", "world!"]
        );
        assert_eq!(words[0].start_ms, 1100);
        assert_eq!(words[1].end_ms, 2700);
        assert!(words.iter().all(|w| w.refined));
    }
    #[test]
    fn invalid_model_corrections_keep_estimates_and_changed_text_is_rejected() {
        let turn = turn();
        let original = seeds(&turn);
        let mut bad = seeds(&turn);
        bad.words[0].start = -4.0;
        bad.words[0].end = 50.0;
        bad.words[0].refined = true;
        let result = checked_words(&turn, &bad).unwrap();
        assert_eq!(result[0].start_ms, (original.words[0].start * 1000.0) as u64);
        assert!(!result[0].refined);
        bad.words[0].text = "Invented".into();
        assert!(checked_words(&turn, &bad).is_err());
        bad = seeds(&turn);
        bad.words[0].end = f64::NAN;
        assert!(checked_words(&turn, &bad).is_err());
        bad = seeds(&turn);
        bad.words.pop();
        assert!(checked_words(&turn, &bad).is_err());
    }
    #[test]
    fn timing_cache_rejects_changed_audio_text_and_turn_ranges_and_cleans_deletes() {
        let dir = std::env::temp_dir().join(format!("align-cache-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.wav");
        std::fs::write(&path, b"first").unwrap();
        let audio = path.to_str().unwrap();
        let key = audio_key(audio).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meeting_turns(id INTEGER PRIMARY KEY,meeting_id INTEGER,text TEXT,start_ms INTEGER,end_ms INTEGER);INSERT INTO meeting_turns VALUES(1,1,'Hello, world!',1000,3000);").unwrap();
        ensure_schema(&conn).unwrap();
        let turn = turn();
        let words = checked_words(&turn, &seeds(&turn)).unwrap();
        conn.execute(
            "INSERT INTO meeting_word_timings VALUES(1,?1,1000,3000,?2,'en',?3)",
            params![turn.text, key, serde_json::to_string(&words).unwrap()],
        )
        .unwrap();
        assert_eq!(load_timings(&conn, 1, Some(audio)).unwrap().len(), 1);
        conn.execute("UPDATE meeting_turns SET text='Edited'", []).unwrap();
        assert!(load_timings(&conn, 1, Some(audio)).unwrap().is_empty());
        conn.execute("UPDATE meeting_turns SET text='Hello, world!',end_ms=4000", [])
            .unwrap();
        assert!(load_timings(&conn, 1, Some(audio)).unwrap().is_empty());
        conn.execute("UPDATE meeting_turns SET end_ms=3000", []).unwrap();
        std::fs::write(&path, b"a different recording").unwrap();
        assert!(load_timings(&conn, 1, Some(audio)).unwrap().is_empty());
        conn.execute(
            "UPDATE meeting_word_timings SET audio_key=?1,words='broken json'",
            [audio_key(audio).unwrap()],
        )
        .unwrap();
        assert!(load_timings(&conn, 1, Some(audio)).unwrap().is_empty());
        conn.execute("DELETE FROM meeting_turns", []).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM meeting_word_timings", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_correction_consuming_the_turn_cannot_produce_zero_length_words() {
        let input = turn();
        let mut result = seeds(&input);
        result.words[0].end = 3.0;
        result.words[0].refined = true;
        let words = checked_words(&input, &result).unwrap();
        assert!(words.iter().all(|w| w.end_ms > w.start_ms && !w.refined));
        assert_eq!(words[0].end_ms, 2000);
    }
    /// Only one job can be active in the process, so tests that start one take turns.
    static JOB_TESTS: Mutex<()> = Mutex::new(());
    #[test]
    fn word_timing_audio_left_by_a_quit_is_removed_at_the_next_launch() {
        let _turn = JOB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let scratch = Scratch::new().unwrap();
        let copy = scratch.0.join("audio.f32");
        drop(write_pcm_16k(&sample, &copy).unwrap());
        // The app quit mid-job, so nothing cleaned up.
        std::mem::forget(scratch);

        let job = Job::begin("still-running").unwrap();
        remove_stale_work();
        assert!(copy.exists(), "the copy a running job reads was removed");
        drop(job);

        crate::start_meeting_maintenance();
        let started = std::time::Instant::now();
        while copy.exists() && started.elapsed() < std::time::Duration::from_secs(60) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            !copy.exists(),
            "the recording's copy is still on disk after the next launch"
        );
    }
    #[test]
    fn cancellation_only_targets_the_current_job() {
        let _turn = JOB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let job = Job::begin("current-job").unwrap();
        cancel_align_word_timing("previous-job".into());
        assert!(!CANCEL.load(Ordering::SeqCst));
        assert!(Job::begin("duplicate-job").is_err());
        cancel_align_word_timing("current-job".into());
        assert!(CANCEL.load(Ordering::SeqCst));
        drop(job);
        let next = Job::begin("next-job").unwrap();
        cancel_align_word_timing("current-job".into());
        assert!(!CANCEL.load(Ordering::SeqCst));
        drop(next);
    }
    /// Word times of the JFK sample from the 91 MB wav2vec2 aligner the app
    /// used before Tick, an independent rough reference for the bundled model.
    const JFK_REFERENCE_MS: &[(u64, u64)] = &[
        (420, 500),
        (640, 800),
        (1040, 1180),
        (1340, 1600),
        (1700, 2180),
        (3520, 3640),
        (4020, 4300),
        (5400, 5560),
        (5640, 5820),
        (5940, 6360),
        (6460, 6600),
        (6680, 6800),
        (6960, 7080),
        (7140, 7320),
        (7440, 7960),
        (8620, 8780),
        (8880, 9020),
        (9220, 9340),
        (9420, 9520),
        (9680, 9780),
        (9840, 9980),
        (10060, 10400),
    ];
    const JFK: &str =
        "And so my fellow Americans, ask not what your country can do for you, ask what you can do for your country.";
    #[test]
    fn bundled_model_refines_a_real_clip() {
        // Converting the clip obeys the cancel switch the job tests press.
        let _turn = JOB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("align-jfk-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let mut pcm = write_pcm_16k(&path, &dir.join("jfk.f32")).unwrap();
        let input = InputTurn {
            id: 1,
            text: JFK.into(),
            start: 0,
            end: (pcm.samples * 1000 / 16_000) as u64,
        };
        let mut refiner = Refiner::load().unwrap();
        let words = refine_turn(&mut refiner, &mut pcm, &input).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(words.len(), 22);
        assert!(words.iter().filter(|w| w.refined).count() >= 18, "{words:?}");
        assert!(words.iter().all(|w| w.start_ms < w.end_ms && w.end_ms <= input.end));
        assert!(words.windows(2).all(|w| w[0].end_ms <= w[1].start_ms));
        // The two pauses ("…Americans, | ask not…" and "…for you, | ask what…") are found;
        // the proportional estimates have none.
        assert!(words[5].start_ms >= words[4].end_ms + 500, "{words:?}");
        assert!(words[14].start_ms >= words[13].end_ms + 300, "{words:?}");
        // Whisper starts its second segment, "ask what you can do…", at 8.0 s.
        assert!((7_800..=8_400).contains(&words[14].start_ms), "{words:?}");
        assert!((3_000..=3_700).contains(&words[5].start_ms), "{words:?}");
        let estimates = checked_words(&input, &seeds(&input)).unwrap();
        let median_start_gap = |ws: &[AlignedWord]| {
            let mut e: Vec<u64> = ws
                .iter()
                .zip(JFK_REFERENCE_MS)
                .map(|(w, r)| w.start_ms.abs_diff(r.0))
                .collect();
            e.sort_unstable();
            e[e.len() / 2]
        };
        let (refined, estimated) = (median_start_gap(&words), median_start_gap(&estimates));
        eprintln!("JFK median word-start distance to wav2vec2: refined {refined} ms, estimates {estimated} ms");
        assert!(
            refined <= 120 && refined * 2 < estimated,
            "refined {refined} ms vs estimates {estimated} ms"
        );
    }
    struct BrokenAudio;
    impl Audio for BrokenAudio {
        fn read(&mut self, _: i64, _: &mut [f32]) -> Result<(), String> {
            Err("disk error".into())
        }
    }
    #[test]
    fn turns_the_model_cannot_place_keep_their_estimates() {
        let mut refiner = Refiner::load().unwrap();
        let estimates = |t: &InputTurn| checked_words(t, &seeds(t)).unwrap();
        let tiny = InputTurn {
            id: 2,
            text: "one two three".into(),
            start: 1000,
            end: 1040,
        };
        let silence = vec![0f32; 32_000];
        let got = refine_turn(&mut refiner, &mut silence.as_slice(), &tiny).unwrap();
        assert_eq!(
            serde_json::to_string(&got).unwrap(),
            serde_json::to_string(&estimates(&tiny)).unwrap()
        );
        let input = turn();
        let got = refine_turn(&mut refiner, &mut BrokenAudio, &input).unwrap();
        assert!(got.iter().all(|w| !w.refined));
        assert_eq!(
            serde_json::to_string(&got).unwrap(),
            serde_json::to_string(&estimates(&input)).unwrap()
        );
    }
    #[test]
    fn raw_seed_timing_is_bounded_and_does_not_change_punctuation() {
        let turn = turn();
        let words = seeds(&turn);
        assert_eq!(words.words[0].text, "Hello,");
        assert_eq!(words.words.last().unwrap().end, 3.0);
        let got = checked_words(&turn, &words).unwrap();
        assert!(got.iter().all(|w| !w.refined));
    }
}
