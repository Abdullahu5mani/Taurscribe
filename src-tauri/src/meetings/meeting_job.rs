//! Scoped meeting cancellation. A late CLI disconnect cannot stop a newer job.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
pub const STOPPED: &str = "Meeting processing stopped";
static PROCESSING_BUSY: AtomicBool = AtomicBool::new(false);
static ACTIVE: Mutex<Option<(String, Arc<AtomicBool>)>> = Mutex::new(None);
/// Signalled when a job ends, leaves the queue or is cancelled, so a queued
/// meeting wakes then instead of checking 50 times a second (audit F27).
static TURN: std::sync::Condvar = std::sync::Condvar::new();
/// A queued meeting still looks again this often, in case a signal raced its wait.
const TURN_RECHECK: std::time::Duration = std::time::Duration::from_millis(250);
pub struct MeetingJob {
    pub id: String,
    pub cancel: Arc<AtomicBool>,
}
impl MeetingJob {
    pub fn begin(id: Option<String>) -> Result<Self, String> {
        // Recorded meetings already waiting keep their turn: an import or trim
        // may not jump ahead of them. Lock order: queue, then active.
        let queued = RECORDED_QUEUE.lock().map_err(|e| e.to_string())?;
        let mut active = ACTIVE.lock().map_err(|e| e.to_string())?;
        if !queued.is_empty() || active.is_some() || PROCESSING_BUSY.load(Ordering::Acquire) {
            return Err("Another meeting is still processing".into());
        }
        let job = Self {
            id: id.unwrap_or_else(|| format!("meeting-{:032x}", rand::random::<u128>())),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        PROCESSING_BUSY.store(true, Ordering::Release);
        *active = Some((job.id.clone(), job.cancel.clone()));
        Ok(job)
    }
}
// Recorded audio waits its turn instead of refusing a second Stop. Capture
// has already closed before waiting; only inference is serialized here.
static RECORDED_QUEUE: Mutex<std::collections::VecDeque<(String, Arc<AtomicBool>)>> =
    Mutex::new(std::collections::VecDeque::new());
pub struct QueuedMeetingJob {
    pub id: String,
    cancel: Arc<AtomicBool>,
}
impl QueuedMeetingJob {
    pub fn enqueue() -> Self {
        let job = Self {
            id: format!("meeting-{:032x}", rand::random::<u128>()),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        RECORDED_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((job.id.clone(), job.cancel.clone()));
        job
    }
    pub fn wait(self) -> Result<MeetingJob, String> {
        loop {
            check(&self.cancel)?;
            let first = RECORDED_QUEUE
                .lock()
                .map_err(|e| e.to_string())?
                .front()
                .is_some_and(|(id, _)| id == &self.id);
            let mut active = ACTIVE.lock().map_err(|e| e.to_string())?;
            if first && active.is_none() && !PROCESSING_BUSY.load(Ordering::Acquire) {
                let job = MeetingJob {
                    id: self.id.clone(),
                    cancel: self.cancel.clone(),
                };
                PROCESSING_BUSY.store(true, Ordering::Release);
                *active = Some((job.id.clone(), job.cancel.clone()));
                return Ok(job);
            }
            drop(TURN.wait_timeout(active, TURN_RECHECK).map_err(|e| e.to_string())?);
        }
    }
}
impl Drop for QueuedMeetingJob {
    fn drop(&mut self) {
        RECORDED_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(id, _)| id != &self.id);
        TURN.notify_all();
    }
}
impl Drop for MeetingJob {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            if active.as_ref().is_some_and(|(_, flag)| Arc::ptr_eq(flag, &self.cancel)) {
                *active = None;
            }
        }
        crate::app::memory::with_platform_pool(crate::meetings::speaker_embedding::release_speaker_session_if_idle);
        crate::app::memory::trim_process_memory();
        crate::app::memory::request_idle_reclaim();
        PROCESSING_BUSY.store(false, Ordering::Release);
        TURN.notify_all();
    }
}
fn cancel_owner(active: &Option<(String, Arc<AtomicBool>)>, id: Option<&str>) -> bool {
    if let Some((owner, flag)) = active {
        if id.is_none_or(|id| id == owner) {
            flag.store(true, Ordering::Relaxed);
            return true;
        }
    }
    false
}
/// Cancel one job by id, or with `None` every job: the active one and all
/// recorded meetings still waiting in the queue (app exit, "stop all").
pub fn cancel(id: Option<&str>) -> Result<bool, String> {
    let active = ACTIVE.lock().map_err(|e| e.to_string())?;
    let cancelled_active = cancel_owner(&active, id);
    if cancelled_active && id.is_some() {
        return Ok(true);
    }
    drop(active);
    let queued = RECORDED_QUEUE.lock().map_err(|e| e.to_string())?;
    let mut cancelled_queued = false;
    for (owner, flag) in queued.iter() {
        if id.is_none_or(|id| id == owner) {
            flag.store(true, Ordering::Relaxed);
            cancelled_queued = true;
            if id.is_some() {
                break;
            }
        }
    }
    drop(queued);
    if cancelled_queued {
        TURN.notify_all();
    }
    Ok(cancelled_active || cancelled_queued)
}
/// Atomically close the cancellation window before committing saved results.
pub fn finish(flag: &Arc<AtomicBool>) -> Result<(), String> {
    let mut active = ACTIVE.lock().map_err(|e| e.to_string())?;
    check(flag)?;
    if active.as_ref().is_some_and(|(_, current)| Arc::ptr_eq(current, flag)) {
        *active = None;
    }
    Ok(())
}
pub fn current_cancel() -> Option<Arc<AtomicBool>> {
    ACTIVE
        .lock()
        .ok()
        .and_then(|active| active.as_ref().map(|(_, flag)| flag.clone()))
}
pub fn check(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Relaxed) {
        Err(STOPPED.into())
    } else {
        Ok(())
    }
}
pub fn check_current() -> Result<(), String> {
    current_cancel().map_or(Ok(()), |flag| check(&flag))
}
/// Recorded meetings stopped and waiting for their turn to process.
pub fn recorded_jobs_waiting() -> bool {
    !RECORDED_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}
/// No meeting job is running, finishing, or waiting.
pub fn idle() -> bool {
    current_cancel().is_none() && !PROCESSING_BUSY.load(Ordering::Acquire) && !recorded_jobs_waiting()
}

/// Bridge the app flag to the native runtime, with a watcher that always joins.
pub struct NativeCancelWatch {
    pub token: transcribe_cpp::CancelToken,
    done: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl NativeCancelWatch {
    pub fn new(cancel: Arc<AtomicBool>) -> Self {
        let token = transcribe_cpp::CancelToken::new();
        let done = Arc::new(AtomicBool::new(false));
        let worker = {
            let token = token.clone();
            let done = done.clone();
            std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    if cancel.load(Ordering::Relaxed) {
                        token.cancel();
                        break;
                    }
                    std::thread::park_timeout(std::time::Duration::from_millis(20));
                }
            })
        };
        Self {
            token,
            done,
            worker: Some(worker),
        }
    }
}
impl Drop for NativeCancelWatch {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recorded_jobs_wait_in_stop_order_and_do_not_overlap_the_commit_window() {
        let first = MeetingJob::begin(Some("queue-test-first".into())).unwrap();
        let second = QueuedMeetingJob::enqueue();
        let third = QueuedMeetingJob::enqueue();
        let third_id = third.id.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let second_worker = std::thread::spawn(move || {
            let second = second.wait().unwrap();
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(second);
        });
        let third_worker = std::thread::spawn(move || third.wait().map(|_| ()));
        assert!(started_rx.recv_timeout(std::time::Duration::from_millis(40)).is_err());
        finish(&first.cancel).unwrap();
        // Saving and completion events still belong to the first worker.
        assert!(started_rx.recv_timeout(std::time::Duration::from_millis(40)).is_err());
        let ended = std::time::Instant::now();
        drop(first);
        started_rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        // Woken by the job ending, not by its next look (audit F27).
        assert!(ended.elapsed() < TURN_RECHECK, "{:?}", ended.elapsed());
        assert!(cancel(Some(&third_id)).unwrap());
        assert!(third_worker.join().unwrap().is_err());
        assert!(check_current().is_ok());
        release_tx.send(()).unwrap();
        second_worker.join().unwrap();
        assert!(!PROCESSING_BUSY.load(Ordering::Acquire));
        assert!(RECORDED_QUEUE.lock().unwrap().is_empty());
    }
    #[test]
    fn stale_disconnect_cannot_cancel_next_job() {
        let old = Arc::new(AtomicBool::new(false));
        let active = Some(("old".into(), old.clone()));
        assert!(cancel_owner(&active, Some("old")));
        assert!(check(&old).is_err());
        let next = Arc::new(AtomicBool::new(false));
        let active = Some(("next".into(), next.clone()));
        assert!(!cancel_owner(&active, Some("old")));
        assert!(check(&next).is_ok());
        assert!(cancel_owner(&active, None));
    }
}
