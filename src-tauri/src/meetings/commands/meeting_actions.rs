use crate::app::error::{AppError, AppResult};
use crate::app::state::AudioState;
use crate::meetings::action_extraction::{self, DraftResult, SourceTurn};
use crate::meetings::meeting_summary::ActionItem;
use serde::{Deserialize, Serialize};

/// Status written onto one action item. Anything else is rejected with the
/// same message the status check already returns.
#[derive(Debug, Clone, Copy)]
pub enum ActionItemStatus {
    Todo,
    Done,
    InProgress,
}

impl ActionItemStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::Done => "done",
            Self::InProgress => "in_progress",
        }
    }
}

impl<'de> Deserialize<'de> for ActionItemStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let status = String::deserialize(deserializer)?;
        match status.as_str() {
            "todo" => Ok(Self::Todo),
            "done" => Ok(Self::Done),
            "in_progress" => Ok(Self::InProgress),
            _ => Err(serde::de::Error::custom(format!("Unknown status: {status}"))),
        }
    }
}
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tauri::{Emitter, State};
static ACTIVE: Mutex<Option<String>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
static PENDING_CANCEL: Mutex<Vec<String>> = Mutex::new(Vec::new());
struct ActiveJob;
impl Drop for ActiveJob {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            *active = None;
        }
    }
}
#[derive(Serialize)]
pub struct ActionModelStatus {
    downloaded: bool,
    download_url: &'static str,
    model_id: &'static str,
}
/// Taurscribe Actions needs about 3 GB. On Macs and PCs with 16 GB or less, drop the
/// speech model first (as idle auto-unload does) instead of holding both.
fn make_room(app: &tauri::AppHandle, state: &AudioState, operation: &crate::app::state::ModelOperationGuard) {
    let Ok(mut sys) = sysinfo::System::new() else {
        return;
    };
    sys.refresh_memory();
    let total = sys.total_memory();
    if total == 0 || total > 16 * 1024 * 1024 * 1024 {
        return;
    }
    let mut unloaded = state.unload_all_loaded_asr_exclusive(operation).unwrap_or_default();
    if let Ok(mut llm) = state.llm.lock() {
        if llm.take().is_some() {
            unloaded.push("flowscribe");
        }
    }
    if unloaded.is_empty() {
        return;
    }
    crate::app::memory::trim_process_memory();
    crate::app::tray::reconcile_model_loaded_tray(app, state);
    let _ = app.emit(crate::app::events::MODEL_UNLOADED, ());
    let _ = app.emit(
        crate::app::events::MODEL_AUTO_UNLOADED,
        serde_json::json!({ "timeout_seconds": 0, "unloaded_engines": unloaded, "reason": "nuextract" }),
    );
    log::warn!("[Actions] Unloaded {unloaded:?} to make room");
}
/// What happened to Taurscribe Actions work when a recording asked it to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Yield {
    /// Nothing was running.
    Idle,
    /// It stopped and let go of the recorder and the models.
    Stopped,
    /// Still running when the wait ran out (audit F4: this used to count as stopped).
    StillRunning,
}

/// A recording comes before Taurscribe Actions work (action items, a suggested name,
/// a summary): stops it and waits up to `timeout` for it to let go of the
/// recorder and the models. The meeting's saved items are kept; the drafting
/// can be run again from the meeting.
pub fn yield_to_recording(timeout: std::time::Duration) -> Yield {
    if !ACTIVE.lock().map(|a| a.is_some()).unwrap_or(false) {
        return Yield::Idle;
    }
    CANCEL.store(true, Ordering::Release);
    log::warn!("[Actions] Stopping for a recording");
    let until = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < until {
        if !ACTIVE.lock().map(|a| a.is_some()).unwrap_or(false) {
            // Its recorder and model guards drop right after.
            std::thread::sleep(std::time::Duration::from_millis(50));
            return Yield::Stopped;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    log::warn!("[Actions] Still running after {timeout:?}; the recording can't start yet");
    Yield::StillRunning
}

#[tauri::command]
pub async fn get_meeting_action_model_status() -> ActionModelStatus {
    // Off the UI thread: it looks on disk (audit F22).
    tauri::async_runtime::spawn_blocking(|| ActionModelStatus {
        downloaded: action_extraction::installed_model().is_ok(),
        download_url: action_extraction::MODEL_URL,
        model_id: action_extraction::MODEL_ID,
    })
    .await
    .unwrap_or(ActionModelStatus {
        downloaded: false,
        download_url: action_extraction::MODEL_URL,
        model_id: action_extraction::MODEL_ID,
    })
}
#[tauri::command]
pub fn cancel_meeting_action_generation(request_id: String) -> AppResult<()> {
    let active = ACTIVE.lock()?;
    if active.as_deref() == Some(&request_id) {
        CANCEL.store(true, Ordering::Release);
    } else {
        let mut pending = PENDING_CANCEL.lock()?;
        if pending.len() >= 64 {
            pending.remove(0);
        }
        pending.push(request_id);
    }
    Ok(())
}
fn sources(conn: &rusqlite::Connection, meeting_id: i64) -> AppResult<Vec<SourceTurn>> {
    let mut stmt = conn.prepare(
        "SELECT id, speaker_name, start_ms, text FROM meeting_turns WHERE meeting_id=?1 ORDER BY start_ms,id",
    )?;
    let result = stmt
        .query_map([meeting_id], |r| {
            Ok(SourceTurn {
                id: r.get(0)?,
                speaker: r.get(1)?,
                start_ms: r.get(2)?,
                text: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(result)
}
struct NuExtractErrors {
    invalid_request: &'static str,
    busy: &'static str,
    cancelled: &'static str,
}

fn load_turns(conn: &rusqlite::Connection, meeting_id: i64, empty_error: &str) -> AppResult<Vec<SourceTurn>> {
    let turns = sources(conn, meeting_id)?;
    if turns.is_empty() {
        return Err(empty_error.into());
    }
    Ok(turns)
}

async fn run_nuextract<P, T>(
    app: &tauri::AppHandle,
    state: &AudioState,
    request_id: String,
    errors: NuExtractErrors,
    load: impl FnOnce(&rusqlite::Connection) -> AppResult<P> + Send + 'static,
    infer: impl FnOnce(P) -> AppResult<T> + Send + 'static,
) -> AppResult<T>
where
    T: Send + 'static,
{
    if request_id.is_empty() || request_id.len() > 128 {
        return Err(errors.invalid_request.into());
    }
    let transition = state.begin_recording_transition()?;
    let operation = state.begin_exclusive_model_operation()?;
    {
        let mut active = ACTIVE.lock()?;
        if active.is_some() {
            return Err(errors.busy.into());
        }
        let mut pending = PENDING_CANCEL.lock()?;
        if let Some(index) = pending.iter().position(|id| id == &request_id) {
            pending.remove(index);
            return Err(errors.cancelled.into());
        }
        CANCEL.store(false, Ordering::Release);
        *active = Some(request_id);
    }
    let job = ActiveJob;
    let (room_app, room_state) = (app.clone(), state.clone());
    tauri::async_runtime::spawn_blocking(move || {
        let (_job, _transition, _operation) = (job, transition, operation);
        // Dropping GBs of speech model weights, off the async worker (audit F22).
        make_room(&room_app, &room_state, &_operation);
        let input = {
            let conn = super::meetings::open_connection()?;
            load(&conn)?
        }; // Never hold a database lock during inference.
        infer(input)
    })
    .await?
}

#[tauri::command]
pub async fn generate_meeting_action_items(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
    meeting_id: i64,
    request_id: String,
    use_gpu: Option<bool>,
    include: Option<action_extraction::Include>,
) -> AppResult<DraftResult> {
    let progress_app = app.clone();
    let progress_id = request_id.clone();
    run_nuextract(
        &app,
        &state,
        request_id,
        NuExtractErrors {
            invalid_request: "Invalid generation request",
            busy: "Action-item generation is already running",
            cancelled: "Action-item generation cancelled",
        },
        move |conn| {
            let date: String = conn.query_row("SELECT created_at FROM meetings WHERE id=?1", [meeting_id], |r| {
                r.get(0)
            })?;
            let turns = load_turns(
                conn,
                meeting_id,
                "This meeting has no transcript to extract actions from",
            )?;
            Ok((date, turns))
        },
        move |(date, turns)| {
            Ok(action_extraction::extract(
                meeting_id,
                &date,
                &turns,
                include.unwrap_or_default(),
                use_gpu.unwrap_or(true),
                &CANCEL,
                |passage, total| {
                    let _ = progress_app.emit(
                        crate::app::events::MEETING_ACTION_PROGRESS,
                        serde_json::json!({"request_id":progress_id,"passage":passage,"total":total}),
                    );
                },
            )?)
        },
    )
    .await
}
/// Suggest a name for a meeting with Taurscribe Actions. The caller decides whether to use it.
#[tauri::command]
pub async fn suggest_meeting_title(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
    meeting_id: i64,
    request_id: String,
    use_gpu: Option<bool>,
) -> AppResult<String> {
    run_nuextract(
        &app,
        &state,
        request_id,
        NuExtractErrors {
            invalid_request: "Invalid suggestion request",
            busy: "Taurscribe Actions is busy with another request",
            cancelled: "Name suggestion cancelled.",
        },
        move |conn| load_turns(conn, meeting_id, "This meeting has no transcript to name it from"),
        move |turns| {
            Ok(action_extraction::suggest_title(
                &turns,
                use_gpu.unwrap_or(true),
                &CANCEL,
            )?)
        },
    )
    .await
}
/// Write a short summary of a meeting with Taurscribe Actions. The caller decides whether to save it.
#[tauri::command]
pub async fn summarize_meeting(
    app: tauri::AppHandle,
    state: State<'_, AudioState>,
    meeting_id: i64,
    request_id: String,
    use_gpu: Option<bool>,
) -> AppResult<Vec<String>> {
    run_nuextract(
        &app,
        &state,
        request_id,
        NuExtractErrors {
            invalid_request: "Invalid summary request",
            busy: "Taurscribe Actions is busy with another request",
            cancelled: "Summary cancelled.",
        },
        move |conn| load_turns(conn, meeting_id, "This meeting has no transcript to summarise"),
        move |turns| Ok(action_extraction::summarize(&turns, use_gpu.unwrap_or(true), &CANCEL)?),
    )
    .await
}

pub(crate) fn save_summary_in(conn: &rusqlite::Connection, meeting_id: i64, summary: &[String]) -> AppResult<()> {
    if summary.len() > 20 || summary.iter().any(|p| p.trim().is_empty() || p.len() > 2000) {
        return Err("A summary point is empty or too long".into());
    }
    let changed = conn.execute(
        "UPDATE meetings SET summary = ?1 WHERE id = ?2",
        rusqlite::params![serde_json::to_string(summary)?, meeting_id],
    )?;
    if changed == 0 {
        Err("That meeting no longer exists".into())
    } else {
        Ok(())
    }
}

/// Replace only the summary points; title, notes and action items are untouched.
#[tauri::command]
pub async fn save_meeting_summary(meeting_id: i64, summary: Vec<String>) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        save_summary_in(&super::meetings::open_connection()?, meeting_id, &summary)
    })
    .await?
}

/// Recording continuation replaces turn rows. Keep accepted evidence anchored to the
/// matching passage, and flag citations whose transcript has changed.
pub(crate) fn reanchor_actions(conn: &rusqlite::Connection, id: i64, items: &mut [ActionItem]) -> AppResult<()> {
    let turns = sources(conn, id)?;
    for item in items {
        if let Some(e) = &mut item.evidence {
            if let Some(t) = turns.iter().find(|t| {
                !e.quote.trim().is_empty()
                    && t.start_ms == e.start_ms
                    && normalize(&t.text).contains(&normalize(&e.quote))
            }) {
                e.turn_id = t.id;
            } else {
                e.needs_review = true;
            }
        }
    }
    Ok(())
}
/// Only update the action list, with optimistic concurrency. Never replace edited notes/title.
pub(crate) fn save_actions(
    conn: &mut rusqlite::Connection,
    id: i64,
    expected: &[ActionItem],
    items: &[ActionItem],
) -> AppResult<()> {
    if items.len() > 500
        || items.iter().any(|a| {
            a.task.trim().is_empty()
                || a.task.len() > 2000
                || a.assignee.len() > 200
                || !matches!(a.status.as_str(), "todo" | "done" | "in_progress")
        })
    {
        return Err("Action items contain invalid or oversized fields".into());
    }
    let mut ids = std::collections::HashSet::new();
    if items.iter().any(|a| a.id.is_empty() || !ids.insert(&a.id)) {
        return Err("Action item IDs must be unique".into());
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let old: Option<String> = tx.query_row("SELECT action_items FROM meetings WHERE id=?1", [id], |r| r.get(0))?;
    let old: Vec<ActionItem> = serde_json::from_str(old.as_deref().unwrap_or("[]"))?;
    if old != expected {
        return Err("Action items changed while you were reviewing. Reload this meeting before saving.".into());
    }
    let turns = sources(&tx, id)?;
    for item in items {
        if let Some(e) = &item.evidence {
            if old.iter().any(|a| a.id == item.id && a.evidence == item.evidence) {
                continue;
            }
            if e.quote.is_empty()
                || e.quote.len() > 2000
                || e.deadline.as_ref().is_some_and(|d| d.len() > 200)
                || !turns.iter().any(|t| {
                    t.id == e.turn_id
                        && !e.quote.trim().is_empty()
                        && t.start_ms == e.start_ms
                        && normalize(&t.text).contains(&normalize(&e.quote))
                })
            {
                return Err("The supporting transcript changed. Generate new drafts before saving.".into());
            }
        }
    }
    let json = serde_json::to_string(items)?;
    tx.execute(
        "UPDATE meetings SET action_items=?1 WHERE id=?2",
        rusqlite::params![json, id],
    )?;
    tx.commit().map_err(AppError::from)
}
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
#[tauri::command]
pub async fn save_meeting_action_items(
    meeting_id: i64,
    expected_action_items: Vec<ActionItem>,
    action_items: Vec<ActionItem>,
) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        save_actions(
            &mut super::meetings::open_connection()?,
            meeting_id,
            &expected_action_items,
            &action_items,
        )
    })
    .await?
}

/// An action item that is yours, with the meeting it came from.
#[derive(Serialize)]
pub struct OwedItem {
    pub meeting_id: i64,
    pub meeting_title: String,
    pub meeting_created_at: String,
    pub item: ActionItem,
}

/// `my_name` is "Your name" from Settings: items assigned to it count as yours too.
pub(crate) fn my_action_items_in(conn: &rusqlite::Connection, my_name: Option<&str>) -> AppResult<Vec<OwedItem>> {
    let my_name = my_name.map(str::trim).filter(|n| !n.is_empty()).map(str::to_lowercase);
    let mut stmt = conn
        .prepare("SELECT id, title, created_at, action_items FROM meetings WHERE action_items IS NOT NULL AND action_items != '[]' ORDER BY created_at DESC, id DESC")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (meeting_id, meeting_title, meeting_created_at, json) = row?;
        let Ok(items) = serde_json::from_str::<Vec<ActionItem>>(json.as_deref().unwrap_or("[]")) else {
            continue;
        };
        for item in items {
            let who = item.assignee.trim();
            if who.eq_ignore_ascii_case("you") || my_name.as_deref().is_some_and(|n| who.to_lowercase() == n) {
                out.push(OwedItem {
                    meeting_id,
                    meeting_title: meeting_title.clone(),
                    meeting_created_at: meeting_created_at.clone(),
                    item,
                });
            }
        }
    }
    Ok(out)
}

/// Every action item assigned to "You" (or your name), newest meeting first.
#[tauri::command]
pub async fn list_my_action_items(my_name: Option<String>) -> AppResult<Vec<OwedItem>> {
    tauri::async_runtime::spawn_blocking(move || {
        my_action_items_in(&super::meetings::open_connection()?, my_name.as_deref())
    })
    .await?
}

pub(crate) fn set_action_item_status_in(
    conn: &mut rusqlite::Connection,
    meeting_id: i64,
    item_id: &str,
    status: &str,
) -> AppResult<()> {
    if !matches!(status, "todo" | "done" | "in_progress") {
        return Err(format!("Unknown status: {status}").into());
    }
    let tx = conn.transaction()?;
    let json: Option<String> = tx
        .query_row("SELECT action_items FROM meetings WHERE id = ?1", [meeting_id], |r| {
            r.get(0)
        })
        .map_err(|_| "That meeting no longer exists".to_string())?;
    let mut items: Vec<ActionItem> = serde_json::from_str(json.as_deref().unwrap_or("[]"))?;
    let item = items
        .iter_mut()
        .find(|a| a.id == item_id)
        .ok_or("That action item was removed from its meeting")?;
    item.status = status.into();
    tx.execute(
        "UPDATE meetings SET action_items = ?1 WHERE id = ?2",
        rusqlite::params![serde_json::to_string(&items)?, meeting_id],
    )?;
    tx.commit().map_err(AppError::from)
}

/// Tick one action item done (or not) without touching the rest of the meeting.
#[tauri::command]
pub async fn set_action_item_status(meeting_id: i64, item_id: String, status: ActionItemStatus) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        set_action_item_status_in(
            &mut super::meetings::open_connection()?,
            meeting_id,
            &item_id,
            status.as_str(),
        )
    })
    .await?
}

#[cfg(test)]
mod tests {
    /// Both yield tests use the global ACTIVE slot.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_recording_stops_nuextract_and_waits_for_it_to_let_go() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use super::{ActiveJob, ACTIVE, CANCEL};
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        // Nothing running: nothing to wait for.
        assert_eq!(super::yield_to_recording(Duration::from_secs(1)), super::Yield::Idle);
        *ACTIVE.lock().unwrap() = Some("draft".into());
        CANCEL.store(false, Ordering::Release);
        let worker = std::thread::spawn(|| {
            let job = ActiveJob;
            while !CANCEL.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(job);
        });
        let began = Instant::now();
        assert_eq!(super::yield_to_recording(Duration::from_secs(5)), super::Yield::Stopped);
        assert!(ACTIVE.lock().unwrap().is_none());
        assert!(began.elapsed() < Duration::from_secs(2));
        worker.join().unwrap();
    }

    #[test]
    fn nuextract_that_wont_let_go_is_reported_not_counted_as_stopped() {
        // Audit F4: a job stuck in its model load ignored the stop and the
        // recording then failed with an unrelated "starting or finishing".
        use super::{ActiveJob, ACTIVE};
        use std::time::Duration;
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *ACTIVE.lock().unwrap() = Some("stuck".into());
        let job = ActiveJob;
        assert_eq!(
            super::yield_to_recording(Duration::from_millis(60)),
            super::Yield::StillRunning
        );
        drop(job);
        assert!(ACTIVE.lock().unwrap().is_none());
    }

    #[test]
    fn my_items_come_from_every_meeting_and_one_can_be_ticked() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(r#"CREATE TABLE meetings(id INTEGER PRIMARY KEY,title TEXT,created_at TEXT,action_items TEXT);
            INSERT INTO meetings VALUES(1,'Older','2026-09-01T00:00:00Z','[{"id":"a","task":"Send deck","assignee":"You","status":"todo"},{"id":"b","task":"Book room","assignee":"Sam","status":"todo"}]');
            INSERT INTO meetings VALUES(2,'Newer','2026-10-01T00:00:00Z','[{"id":"c","task":"Call bank","assignee":"you","status":"done"}]');
            INSERT INTO meetings VALUES(3,'Empty','2026-11-01T00:00:00Z','[]');"#).unwrap();
        let mine = my_action_items_in(&conn, None).unwrap();
        assert_eq!(
            mine.iter()
                .map(|o| (o.meeting_id, o.item.id.as_str()))
                .collect::<Vec<_>>(),
            vec![(2, "c"), (1, "a")]
        );
        set_action_item_status_in(&mut conn, 1, "a", "done").unwrap();
        let json: String = conn
            .query_row("SELECT action_items FROM meetings WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert!(
            json.contains(r#""id":"a","task":"Send deck","assignee":"You","status":"done""#)
                && json.contains(r#""id":"b""#)
        );
        assert!(set_action_item_status_in(&mut conn, 1, "zzz", "done").is_err());
        assert!(set_action_item_status_in(&mut conn, 1, "a", "deleted").is_err());
    }
    #[test]
    fn saving_a_summary_changes_nothing_else() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meetings(id INTEGER PRIMARY KEY,title TEXT,summary TEXT,action_items TEXT);INSERT INTO meetings VALUES(1,'Kept','[]','[{\"id\":\"a\"}]');").unwrap();
        save_summary_in(&conn, 1, &["Sam will send the deck.".into()]).unwrap();
        let (title, summary, actions): (String, String, String) = conn
            .query_row(
                "SELECT title, summary, action_items FROM meetings WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (title.as_str(), summary.as_str(), actions.as_str()),
            ("Kept", r#"["Sam will send the deck."]"#, r#"[{"id":"a"}]"#)
        );
        assert!(save_summary_in(&conn, 1, &["  ".into()]).is_err());
        assert!(save_summary_in(&conn, 9, &["Fine point here.".into()]).is_err());
    }

    use super::*;
    #[test]
    fn accepting_drafts_preserves_notes_and_rejects_stale_updates() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meetings(id INTEGER PRIMARY KEY,title TEXT,summary TEXT,action_items TEXT,reviewed INTEGER);CREATE TABLE meeting_turns(id INTEGER,meeting_id INTEGER,speaker_name TEXT,start_ms INTEGER,text TEXT);INSERT INTO meetings VALUES(1,'User title','User notes','[]',1);").unwrap();
        let item = ActionItem {
            id: "a".into(),
            task: "Send proposal".into(),
            assignee: "Sam".into(),
            status: "done".into(),
            evidence: None,
        };
        save_actions(&mut conn, 1, &[], std::slice::from_ref(&item)).unwrap();
        assert!(save_actions(&mut conn, 1, &[], &[]).is_err());
        let state: (String, String, i32) = conn
            .query_row("SELECT title,summary,reviewed FROM meetings WHERE id=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(state, ("User title".into(), "User notes".into(), 1));
        assert!(save_actions(&mut conn, 1, std::slice::from_ref(&item), &[item.clone(), item.clone()]).is_err());
    }
    #[test]
    fn continuation_reanchors_evidence_and_flags_changed_sources() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meeting_turns(id INTEGER,meeting_id INTEGER,speaker_name TEXT,start_ms INTEGER,text TEXT);INSERT INTO meeting_turns VALUES(19,1,'Sam',500,'I will send the proposal.');").unwrap();
        let mut items:Vec<ActionItem>=serde_json::from_str(r#"[{"id":"a","task":"Send proposal","assignee":"Sam","status":"done","evidence":{"model":"nuextract3-4b-q4","turn_id":9,"start_ms":500,"quote":"I will send the proposal.","deadline":null,"kind":"committed","needs_review":false}}]"#).unwrap();
        reanchor_actions(&conn, 1, &mut items).unwrap();
        assert_eq!(items[0].evidence.as_ref().unwrap().turn_id, 19);
        assert_eq!(items[0].status, "done");
        conn.execute("UPDATE meeting_turns SET text='Different corrected text'", [])
            .unwrap();
        reanchor_actions(&conn, 1, &mut items).unwrap();
        assert!(items[0].evidence.as_ref().unwrap().needs_review);
    }

    #[test]
    fn accepted_items_are_kept_after_their_source_changes_and_new_drafts_still_need_their_source() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meetings(id INTEGER PRIMARY KEY,action_items TEXT);CREATE TABLE meeting_turns(id INTEGER,meeting_id INTEGER,speaker_name TEXT,start_ms INTEGER,text TEXT);INSERT INTO meetings VALUES(1,'[]');INSERT INTO meeting_turns VALUES(9,1,'Sam',500,'I will send the  proposal tomorrow.'),(10,1,'Ana',900,'I can book the room.');").unwrap();
        let item = |id: &str, turn: i64, start: i64, quote: &str| -> ActionItem {
            serde_json::from_value(serde_json::json!({"id":id,"task":format!("Task {id}"),"assignee":"Sam","status":"todo",
                "evidence":{"model":"nuextract3-4b-q4","turn_id":turn,"start_ms":start,"quote":quote,"deadline":null,"kind":"committed","needs_review":true}}))
            .unwrap()
        };
        // Whitespace in the transcript does not stop a quote matching.
        let accepted = item("a", 9, 500, "I will send the proposal");
        save_actions(&mut conn, 1, &[], std::slice::from_ref(&accepted)).unwrap();
        // The transcript is corrected after the item was accepted.
        conn.execute("UPDATE meeting_turns SET text='Corrected text' WHERE id=9", [])
            .unwrap();
        let mut done = accepted.clone();
        done.status = "done".into();
        // Ticking the accepted item (same evidence) still saves; a new draft cited correctly is added with it.
        let fresh = item("b", 10, 900, "book the room");
        save_actions(
            &mut conn,
            1,
            std::slice::from_ref(&accepted),
            &[done.clone(), fresh.clone()],
        )
        .unwrap();
        let saved: Vec<ActionItem> = serde_json::from_str(
            &conn
                .query_row("SELECT action_items FROM meetings WHERE id=1", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
        )
        .unwrap();
        assert_eq!(saved, vec![done.clone(), fresh.clone()]);
        // Changing the accepted item's evidence makes it new: its source must hold the quote again.
        let moved = item("a", 9, 500, "I will send the proposal tomorrow");
        assert!(save_actions(&mut conn, 1, &saved, &[moved, fresh.clone()]).is_err());
        // A draft whose start time does not match its passage is refused too.
        assert!(save_actions(
            &mut conn,
            1,
            &saved,
            &[done.clone(), item("c", 10, 901, "book the room")]
        )
        .is_err());
        // Saving against an outdated copy is refused whatever it holds.
        assert!(save_actions(&mut conn, 1, std::slice::from_ref(&accepted), &[done]).is_err());
    }

    #[test]
    fn invalid_action_lists_are_refused_before_anything_is_read() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meetings(id INTEGER PRIMARY KEY,action_items TEXT);CREATE TABLE meeting_turns(id INTEGER,meeting_id INTEGER,speaker_name TEXT,start_ms INTEGER,text TEXT);INSERT INTO meetings VALUES(1,'[]');").unwrap();
        let plain = |id: &str, task: &str, status: &str| ActionItem {
            id: id.into(),
            task: task.into(),
            assignee: "Sam".into(),
            status: status.into(),
            evidence: None,
        };
        assert!(save_actions(&mut conn, 1, &[], &[plain("a", "  ", "todo")]).is_err());
        assert!(save_actions(&mut conn, 1, &[], &[plain("a", "Send it", "archived")]).is_err());
        assert!(save_actions(&mut conn, 1, &[], &[plain("", "Send it", "todo")]).is_err());
        assert!(save_actions(&mut conn, 1, &[], &[plain("a", &"x".repeat(2001), "todo")]).is_err());
        assert!(save_actions(&mut conn, 1, &[], &[plain("a", "Send it", "in_progress")]).is_ok());
    }

    #[test]
    fn edited_or_deleted_source_cannot_be_accepted() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meetings(id INTEGER PRIMARY KEY,action_items TEXT);CREATE TABLE meeting_turns(id INTEGER,meeting_id INTEGER,speaker_name TEXT,start_ms INTEGER,text TEXT);INSERT INTO meetings VALUES(1,'[]');INSERT INTO meeting_turns VALUES(9,1,'Sam',500,'Updated transcript');").unwrap();
        let item:ActionItem=serde_json::from_str(r#"{"id":"a","task":"Send proposal","assignee":"Sam","status":"todo","evidence":{"model":"nuextract3-4b-q4","turn_id":9,"start_ms":500,"quote":"Old source text","deadline":null,"kind":"requested","needs_review":false}}"#).unwrap();
        assert!(save_actions(&mut conn, 1, &[], &[item]).is_err());
        assert_eq!(
            conn.query_row("SELECT action_items FROM meetings", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "[]"
        );
    }

    #[test]
    fn items_assigned_to_your_name_are_yours_too() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(r#"CREATE TABLE meetings(id INTEGER PRIMARY KEY,title TEXT,created_at TEXT,action_items TEXT);
            INSERT INTO meetings VALUES(1,'Sync','2026-11-17T00:00:00Z','[{"id":"a","task":"Send deck","assignee":"Abdullah","status":"todo"},{"id":"b","task":"Book room","assignee":"you","status":"todo"},{"id":"c","task":"Review","assignee":"Grace","status":"todo"}]');"#).unwrap();
        let tasks = |name| {
            my_action_items_in(&conn, name)
                .unwrap()
                .into_iter()
                .map(|o| o.item.task)
                .collect::<Vec<_>>()
        };
        assert_eq!(tasks(None), ["Book room"]);
        assert_eq!(tasks(Some(" abdullah ")), ["Send deck", "Book room"]);
        assert_eq!(tasks(Some("")), ["Book room"]);
    }
}
