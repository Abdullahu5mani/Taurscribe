//! Gets the graphics card back after its driver was reset.
//!
//! A driver that hangs is restarted by Windows, and every program using the
//! card loses its connection. ggml opens the card once per process and can't
//! reopen it, so from then on each model load fails as if the card were full
//! until Taurscribe restarts. Models run on the processor meanwhile
//! (gguf_asr.rs); once the app is out of use it reopens itself.
use std::sync::atomic::{AtomicBool, Ordering};

/// The card refused a model it has plenty of room for.
static LOST: AtomicBool = AtomicBool::new(false);

/// Room a model needs on the card beyond its file, to run.
const WORK_ROOM: u64 = 1024 * 1024 * 1024;

/// `card` is the card's (free, total) memory after it refused a model.
fn looks_lost(card: Option<(u64, u64)>, model_bytes: u64) -> bool {
    card.is_some_and(|(free, _)| free >= model_bytes.saturating_add(WORK_ROOM))
}

/// Call when the card refused a model and the processor took it.
pub(crate) fn card_refused(card: Option<(u64, u64)>, model_bytes: u64) {
    if looks_lost(card, model_bytes) {
        log::warn!("[GPU] The card has room but refuses models: its driver was probably reset");
        LOST.store(true, Ordering::Relaxed);
    }
}

/// Whether the app will reopen itself to get the card back.
pub(crate) fn will_reopen() -> bool {
    cfg!(target_os = "windows") && LOST.load(Ordering::Relaxed)
}

#[cfg(any(target_os = "windows", test))]
mod reopen {
    use std::time::Duration;

    /// Nothing dictated or transcribed for this long.
    const QUIET: Duration = Duration::from_secs(120);
    /// A card that is still refused after reopening isn't tried again and again.
    const OPEN_FOR: Duration = Duration::from_secs(30 * 60);

    pub(super) fn may_reopen(lost: bool, busy: bool, window_open: bool, quiet: Duration, open_for: Duration) -> bool {
        lost && !busy && !window_open && quiet >= QUIET && open_for >= OPEN_FOR
    }

    #[cfg(target_os = "windows")]
    const REOPENED: &str = "TAURSCRIBE_REOPENED_FOR_CARD";

    /// At launch: whether the app just reopened itself, from the tray.
    #[cfg(target_os = "windows")]
    pub(crate) fn take_reopened() -> bool {
        let reopened = std::env::var_os(REOPENED).is_some();
        std::env::remove_var(REOPENED);
        reopened
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn start(app: tauri::AppHandle) {
        use std::sync::atomic::Ordering;
        use tauri::Manager;
        let opened = std::time::Instant::now();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(30));
            if !super::LOST.load(Ordering::Relaxed) {
                continue;
            }
            let state = app.state::<crate::app::state::AudioState>();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let quiet = now.saturating_sub(state.last_activity_timestamp.load(Ordering::Relaxed));
            let busy = state.engine_loading.load(Ordering::Relaxed) || crate::app::updater::busy_reason(&app).is_some();
            let window_open = app
                .get_webview_window("main")
                .is_some_and(|w| w.is_visible().unwrap_or(true) && !w.is_minimized().unwrap_or(false));
            if may_reopen(true, busy, window_open, Duration::from_secs(quiet), opened.elapsed()) {
                log::info!("[GPU] Reopening Taurscribe to get the graphics card back");
                std::env::set_var(REOPENED, "1");
                app.request_restart();
                return;
            }
        });
    }
}
#[cfg(target_os = "windows")]
pub(crate) use reopen::{start, take_reopened};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const GB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn only_a_card_with_room_to_spare_counts_as_lost() {
        // An RTX 4070 after a driver reset: 6 GB free, a 2.2 GB model refused.
        assert!(looks_lost(Some((6 * GB, 8 * GB)), 2_243_000_000));
        // Really full, or its memory isn't known.
        assert!(!looks_lost(Some((GB, 8 * GB)), 2_243_000_000));
        assert!(!looks_lost(Some((5 * GB / 2, 8 * GB)), 2_243_000_000));
        assert!(!looks_lost(None, 2_243_000_000));
    }

    #[test]
    fn the_app_only_reopens_when_nobody_would_notice() {
        use reopen::may_reopen;
        let (quiet, long) = (Duration::from_secs(120), Duration::from_secs(1800));
        assert!(may_reopen(true, false, false, quiet, long));
        assert!(!may_reopen(false, false, false, quiet, long));
        assert!(!may_reopen(true, true, false, quiet, long));
        assert!(!may_reopen(true, false, true, quiet, long));
        assert!(!may_reopen(true, false, false, Duration::from_secs(119), long));
        assert!(!may_reopen(true, false, false, quiet, Duration::from_secs(1799)));
    }
}
