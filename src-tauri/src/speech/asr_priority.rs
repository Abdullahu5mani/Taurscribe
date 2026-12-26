//! File inference yields to capture and its final pass at a chunk boundary,
//! and stops there while the user has paused file transcription.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

#[derive(Default)]
struct Activity {
    foreground: usize,
    /// Of `foreground`, the dictations: a meeting recording doesn't hold up
    /// an earlier meeting's transcription.
    dictations: usize,
    background: bool,
    /// Meeting pieces waiting for their turn. The next free turn is theirs:
    /// a file on the same device asks again the moment its chunk ends and
    /// would otherwise keep winning.
    meetings_waiting: usize,
    holds: Arc<Holds>,
}

/// What holds up work on every device, so all lanes (lanes.rs) share it.
#[derive(Default)]
struct Holds {
    /// "Pause all" in Files: no file starts its next chunk until resumed.
    user_paused: AtomicBool,
    /// A recording meeting has the computer at its limit (meeting_load.rs):
    /// files and earlier meetings' processing wait until it eases.
    pressure: AtomicBool,
}

impl Activity {
    fn file_must_wait(&self) -> bool {
        self.foreground > 0
            || self.background
            || self.meetings_waiting > 0
            || self.holds.user_paused.load(Ordering::Acquire)
            || self.holds.pressure.load(Ordering::Acquire)
    }
    /// A meeting's transcription is not a file: "Pause all" in Files leaves it running.
    fn meeting_must_wait(&self) -> bool {
        self.dictations > 0 || self.background || self.holds.pressure.load(Ordering::Acquire)
    }
}
#[derive(Default)]
pub(crate) struct Priority {
    activity: Mutex<Activity>,
    changed: Condvar,
}
static PRIORITY: OnceLock<Arc<Priority>> = OnceLock::new();
pub(crate) fn shared() -> &'static Arc<Priority> {
    PRIORITY.get_or_init(|| Arc::new(Priority::default()))
}

pub(crate) struct Foreground {
    priority: Arc<Priority>,
    dictation: bool,
}
pub(crate) struct Background {
    priority: Arc<Priority>,
}
impl Priority {
    /// Reserve before waiting, preventing the file from taking its next chunk.
    pub(crate) fn foreground(self: &Arc<Self>) -> Foreground {
        let mut activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        activity.foreground += 1;
        activity.dictations += 1;
        Foreground {
            priority: self.clone(),
            dictation: true,
        }
    }
    pub(crate) fn background(
        self: &Arc<Self>,
        while_waiting: impl FnMut() -> Result<(), String>,
    ) -> Result<Background, String> {
        self.take_turn(Activity::file_must_wait, while_waiting)
    }
    /// One chunk (or speaker turn) of a meeting's transcription. It waits while
    /// a dictation records or is finishing, so a stopped meeting being
    /// transcribed in the background never holds the speech model from it.
    pub(crate) fn meeting_chunk(
        self: &Arc<Self>,
        while_waiting: impl FnMut() -> Result<(), String>,
    ) -> Result<Background, String> {
        self.activity.lock().unwrap_or_else(|e| e.into_inner()).meetings_waiting += 1;
        let _waiting = MeetingWaiting(self);
        self.take_turn(Activity::meeting_must_wait, while_waiting)
    }
    fn take_turn(
        self: &Arc<Self>,
        must_wait: fn(&Activity) -> bool,
        mut while_waiting: impl FnMut() -> Result<(), String>,
    ) -> Result<Background, String> {
        let mut activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        while must_wait(&activity) {
            drop(activity);
            while_waiting()?;
            activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
            if must_wait(&activity) {
                activity = self
                    .changed
                    .wait_timeout(activity, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        activity.background = true;
        Ok(Background { priority: self.clone() })
    }
}
impl Priority {
    /// Pauses or resumes file transcription at the next chunk boundary.
    /// Recording is unaffected: it never waits on a paused file.
    pub(crate) fn set_user_paused(&self, paused: bool) {
        self.holds().user_paused.store(paused, Ordering::Release);
        self.wake_all();
    }

    /// Holds (or releases) background transcription while a meeting strains the computer.
    pub(crate) fn set_pressure(&self, on: bool) {
        if self.holds().pressure.swap(on, Ordering::AcqRel) != on {
            self.wake_all();
        }
    }

    /// A separate queue that the same pause and memory holds apply to.
    pub(crate) fn sharing_holds(&self) -> Self {
        Self {
            activity: Mutex::new(Activity {
                holds: self.holds(),
                ..Default::default()
            }),
            changed: Condvar::new(),
        }
    }

    fn holds(&self) -> Arc<Holds> {
        self.activity.lock().unwrap_or_else(|e| e.into_inner()).holds.clone()
    }

    pub(crate) fn wake(&self) {
        self.changed.notify_all();
    }

    fn wake_all(&self) {
        self.wake();
        crate::speech::lanes::wake();
    }

    pub(crate) fn user_paused(&self) -> bool {
        self.holds().user_paused.load(Ordering::Acquire)
    }
}

impl Foreground {
    /// This recording is a meeting: files still wait for it, an earlier
    /// meeting's transcription does not.
    pub(crate) fn mark_meeting(&mut self) {
        if std::mem::take(&mut self.dictation) {
            self.priority
                .activity
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dictations -= 1;
            self.priority.changed.notify_all();
        }
    }
    pub(crate) fn wait_for_file_chunk(&self) {
        let mut activity = self.priority.activity.lock().unwrap_or_else(|e| e.into_inner());
        while activity.background {
            activity = self.priority.changed.wait(activity).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Like `wait_for_file_chunk`, for at most `timeout`. True when no chunk
    /// is running. A recording's start uses this: a 3-minute chunk on a slow
    /// CPU kept the microphone from opening at all (audit F6).
    pub(crate) fn wait_for_file_chunk_for(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut activity = self.priority.activity.lock().unwrap_or_else(|e| e.into_inner());
        while activity.background {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            activity = self
                .priority
                .changed
                .wait_timeout(activity, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}
/// Counts a meeting piece as waiting until it has its turn or gives up.
struct MeetingWaiting<'a>(&'a Priority);
impl Drop for MeetingWaiting<'_> {
    fn drop(&mut self) {
        self.0
            .activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .meetings_waiting -= 1;
        self.0.changed.notify_all();
    }
}
impl Drop for Foreground {
    fn drop(&mut self) {
        let mut activity = self.priority.activity.lock().unwrap_or_else(|e| e.into_inner());
        activity.foreground -= 1;
        if self.dictation {
            activity.dictations -= 1;
        }
        drop(activity);
        self.priority.changed.notify_all();
    }
}
impl Drop for Background {
    fn drop(&mut self) {
        self.priority
            .activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .background = false;
        self.priority.changed.notify_all();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_start_waits_only_so_long_for_a_running_chunk() {
        let priority = Arc::new(Priority::default());
        let chunk = priority.background(|| Ok(())).unwrap();
        let capture = priority.foreground();
        let began = std::time::Instant::now();
        assert!(!capture.wait_for_file_chunk_for(Duration::from_millis(80)));
        assert!(began.elapsed() < Duration::from_secs(1));
        drop(chunk);
        assert!(capture.wait_for_file_chunk_for(Duration::from_millis(80)));
    }

    #[test]
    fn a_strained_meeting_holds_files_and_earlier_meetings() {
        let priority = Arc::new(Priority::default());
        priority.set_pressure(true);
        assert_eq!(
            priority.background(|| Err("held".into())).err().unwrap(),
            "held",
            "a file chunk waits"
        );
        assert_eq!(
            priority.meeting_chunk(|| Err("held".into())).err().unwrap(),
            "held",
            "an earlier meeting's processing waits"
        );
        priority.set_pressure(false);
        assert!(priority.meeting_chunk(|| panic!("should run")).is_ok());
    }

    #[test]
    fn recording_waits_for_chunk_then_keeps_file_paused_through_final_pass() {
        let priority = Arc::new(Priority::default());
        let chunk = priority.background(|| Ok(())).unwrap();
        let capture = priority.foreground();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            capture.wait_for_file_chunk();
            tx.send(capture).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(40)).is_err());
        drop(chunk);
        let final_pass = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        thread.join().unwrap();
        assert_eq!(
            priority
                .background(|| Err("cancelled while paused".into()))
                .err()
                .unwrap(),
            "cancelled while paused"
        );
        drop(final_pass);
        assert!(priority.background(|| panic!("file should resume")).is_ok());
    }
    #[test]
    fn a_user_pause_holds_files_but_not_recordings() {
        let priority = Arc::new(Priority::default());
        priority.set_user_paused(true);
        assert!(priority.user_paused());
        assert_eq!(
            priority.background(|| Err("still paused".into())).err().unwrap(),
            "still paused"
        );
        // A dictation records and finishes while files are paused.
        let recording = priority.foreground();
        recording.wait_for_file_chunk();
        drop(recording);
        let waiter = {
            let priority = priority.clone();
            std::thread::spawn(move || priority.background(|| Ok(())).is_ok())
        };
        std::thread::sleep(Duration::from_millis(60));
        assert!(!waiter.is_finished());
        priority.set_user_paused(false);
        assert!(waiter.join().unwrap());
    }
    #[test]
    fn detached_recording_worker_keeps_priority_and_releases_on_failure() {
        let priority = Arc::new(Priority::default());
        let recording = priority.foreground();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _recording = recording;
            rx.recv().unwrap();
        });
        assert!(priority.background(|| Err("paused".into())).is_err());
        tx.send(()).unwrap();
        worker.join().unwrap();
        assert!(priority.background(|| panic!("failure must release priority")).is_ok());
    }
    #[test]
    fn a_waiting_meeting_piece_goes_before_a_files_next_chunk() {
        let priority = Arc::new(Priority::default());
        let first = priority.background(|| Ok(())).unwrap();
        let meeting = {
            let priority = priority.clone();
            std::thread::spawn(move || drop(priority.meeting_chunk(|| Ok(())).unwrap()))
        };
        while priority.activity.lock().unwrap().meetings_waiting == 0 {
            std::thread::yield_now();
        }
        drop(first);
        // The file asks again at once, as its loop does.
        let next = priority.background(|| Ok(())).unwrap();
        meeting.join().unwrap();
        drop(next);
        // One that gives up no longer holds the file.
        let running = priority.background(|| Ok(())).unwrap();
        assert!(priority.meeting_chunk(|| Err("cancelled".into())).is_err());
        drop(running);
        assert!(priority.background(|| panic!("nothing is waiting")).is_ok());
    }
    #[test]
    fn a_meeting_waits_for_dictation_but_not_for_a_files_pause() {
        let priority = Arc::new(Priority::default());
        priority.set_user_paused(true);
        drop(
            priority
                .meeting_chunk(|| panic!("Pause all must not hold a meeting"))
                .unwrap(),
        );
        priority.set_user_paused(false);
        let dictation = priority.foreground();
        assert_eq!(
            priority.meeting_chunk(|| Err("waiting".into())).err().unwrap(),
            "waiting"
        );
        let waiter = {
            let priority = priority.clone();
            std::thread::spawn(move || priority.meeting_chunk(|| Ok(())).is_ok())
        };
        std::thread::sleep(Duration::from_millis(60));
        assert!(!waiter.is_finished());
        drop(dictation);
        assert!(waiter.join().unwrap());
        // A meeting recording holds files back, not an earlier meeting.
        let mut meeting = priority.foreground();
        meeting.mark_meeting();
        drop(
            priority
                .meeting_chunk(|| panic!("a meeting recording must not hold a meeting"))
                .unwrap(),
        );
        assert!(priority.background(|| Err("file waits".into())).is_err());
        drop(meeting);
        assert!(priority.background(|| panic!("file should run")).is_ok());
    }
}
