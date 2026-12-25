//! Keeps a recording meeting from overloading the computer.
//!
//! On a fanless MacBook Air a long call (the browser's video plus the live
//! transcript) heats the chip until macOS slows it down: on Dec 16 the same
//! live pieces went from 0.44 s to over 1 s per second of audio, the live
//! transcript fell behind and dropped 189 s, and nothing said why.
//!
//! The watcher measures how long each live piece takes against its length,
//! plus the Mac's thermal state, and steps down in two stages:
//! - Strained: background work (files, an earlier meeting's processing) waits.
//! - Paused: the live transcript pauses (meeting_live). The recording carries
//!   on, and the full transcript is still made after the call.
//!
//! It resumes by itself once the computer has calmed down, waiting longer
//! after each pause. A pause or resume the user chose is never overridden.
//! Each change is logged once, shown in the tray, and sent to the window.
use crate::app::lock::Recover as _;
use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::AppHandle;

/// macOS's thermal state (`NSProcessInfo.thermalState`); Nominal elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    Nominal,
    Fair,
    Serious,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    Normal,
    Strained,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// Live pieces take longer to transcribe than they last.
    Behind,
    /// macOS reports the computer running hot.
    Hot,
}

/// Seconds of work per second of audio, smoothed. Starts as a healthy value.
const START_RATIO: f32 = 0.45;
const SMOOTHING: f32 = 0.3;
/// Above this the computer is struggling: background work waits.
const STRAINED_ABOVE: f32 = 0.75;
/// Back to normal only below this, so it doesn't flap at the boundary.
const NORMAL_BELOW: f32 = 0.6;
/// This many pieces in a row slower than real time pause the live transcript.
const SLOW_STREAK_TO_PAUSE: u32 = 4;
/// Shorter pieces say little about speed (start-up costs dominate).
const MIN_PIECE_SECONDS: f32 = 0.5;
/// The first pause lasts this long; each later one twice as long, up to MAX.
const FIRST_BACKOFF: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// After the user turns the live transcript back on, no automatic pause for this long.
const USER_OVERRIDE: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Watch {
    ratio: f32,
    slow_streak: u32,
    level: Level,
    reason: Option<Reason>,
    paused_at: Option<Instant>,
    backoff: Duration,
    no_auto_pause_until: Option<Instant>,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            ratio: START_RATIO,
            slow_streak: 0,
            level: Level::Normal,
            reason: None,
            paused_at: None,
            backoff: FIRST_BACKOFF,
            no_auto_pause_until: None,
        }
    }
}

/// What the caller must do after a reading: nothing, or move to a new level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Change {
    pub from: Level,
    pub to: Level,
    pub reason: Option<Reason>,
}

impl Watch {
    /// One live piece: `took` seconds of work for `audio` seconds of speech.
    pub(crate) fn piece(&mut self, audio: f32, took: f32, thermal: Thermal, now: Instant) -> Option<Change> {
        if self.level == Level::Paused || audio < MIN_PIECE_SECONDS {
            return self.tick(thermal, now);
        }
        let ratio = took / audio;
        self.ratio = SMOOTHING * ratio + (1.0 - SMOOTHING) * self.ratio;
        self.slow_streak = if ratio > 1.0 { self.slow_streak + 1 } else { 0 };
        self.decide(thermal, now, false)
    }

    /// The live transcript fell so far behind that it dropped audio.
    pub(crate) fn dropped(&mut self, thermal: Thermal, now: Instant) -> Option<Change> {
        if self.level == Level::Paused {
            return None;
        }
        self.decide(thermal, now, true)
    }

    /// A reading without a piece: the thermal state, or whether a pause is over.
    pub(crate) fn tick(&mut self, thermal: Thermal, now: Instant) -> Option<Change> {
        if self.level == Level::Paused {
            let over = self.paused_at.is_some_and(|at| now.duration_since(at) >= self.backoff);
            if over && thermal <= Thermal::Fair {
                let from = self.level;
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                self.paused_at = None;
                self.ratio = START_RATIO;
                self.slow_streak = 0;
                self.level = Level::Normal;
                self.reason = None;
                return Some(Change {
                    from,
                    to: Level::Normal,
                    reason: None,
                });
            }
            return None;
        }
        self.decide(thermal, now, false)
    }

    /// The user turned the live transcript back on while it was paused here.
    pub(crate) fn user_resumed(&mut self, now: Instant) -> Option<Change> {
        if self.level != Level::Paused {
            return None;
        }
        self.no_auto_pause_until = Some(now + USER_OVERRIDE);
        self.paused_at = None;
        self.ratio = START_RATIO;
        self.slow_streak = 0;
        self.level = Level::Strained;
        Some(Change {
            from: Level::Paused,
            to: Level::Strained,
            reason: self.reason,
        })
    }

    fn decide(&mut self, thermal: Thermal, now: Instant, dropped: bool) -> Option<Change> {
        let behind = dropped || self.slow_streak >= SLOW_STREAK_TO_PAUSE;
        let hot_pause = thermal == Thermal::Critical || (thermal == Thermal::Serious && self.ratio > STRAINED_ABOVE);
        let may_pause = self.no_auto_pause_until.is_none_or(|until| now >= until);
        let (to, reason) = if (behind || hot_pause) && may_pause {
            (
                Level::Paused,
                Some(if hot_pause { Reason::Hot } else { Reason::Behind }),
            )
        } else if self.ratio > STRAINED_ABOVE || behind {
            (Level::Strained, Some(Reason::Behind))
        } else if thermal >= Thermal::Serious || hot_pause {
            (Level::Strained, Some(Reason::Hot))
        } else if self.level == Level::Strained && (self.ratio >= NORMAL_BELOW || thermal > Thermal::Fair) {
            (Level::Strained, self.reason)
        } else {
            (Level::Normal, None)
        };
        if to == self.level {
            self.reason = reason.or(self.reason);
            return None;
        }
        let from = self.level;
        self.level = to;
        self.reason = reason;
        if to == Level::Paused {
            self.paused_at = Some(now);
            self.slow_streak = 0;
        }
        Some(Change { from, to, reason })
    }

    pub(crate) fn level(&self) -> Level {
        self.level
    }
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
/// Readings of the thermal state are cheap, but one a second is plenty.
static LAST_TICK: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(target_os = "macos")]
pub fn thermal() -> Thermal {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
    match NSProcessInfo::processInfo().thermalState() {
        NSProcessInfoThermalState::Critical => Thermal::Critical,
        NSProcessInfoThermalState::Serious => Thermal::Serious,
        NSProcessInfoThermalState::Fair => Thermal::Fair,
        _ => Thermal::Nominal,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn thermal() -> Thermal {
    Thermal::Nominal
}

/// A meeting started recording: watch it from a clean slate.
pub fn begin() {
    *WATCH.lock_or_recover() = Some(Watch::default());
    *LAST_TICK.lock_or_recover() = None;
}

/// The meeting stopped: let background work go and forget the readings.
pub fn end(app: &AppHandle) {
    let was = WATCH.lock_or_recover().take().map(|w| w.level());
    crate::speech::asr_priority::shared().set_pressure(false);
    if was.is_some_and(|level| level != Level::Normal) {
        log::info!("[LOAD] Meeting ended; background work may run again");
        crate::meetings::meeting_live::set_load(app, Level::Normal, None);
        crate::app::tray::refresh(app);
    }
}

/// The current level, for the tray.
pub fn level() -> Level {
    WATCH.lock_or_recover().as_ref().map(Watch::level).unwrap_or_default()
}

/// A line for the tray while the watcher has stepped in.
pub fn tray_note() -> Option<&'static str> {
    let watch = WATCH.lock_or_recover();
    let watch = watch.as_ref()?;
    note(watch.level, watch.reason)
}

fn note(level: Level, reason: Option<Reason>) -> Option<&'static str> {
    match (level, reason) {
        (Level::Normal, _) => None,
        (Level::Strained, Some(Reason::Hot)) => Some("Your computer is running hot · background work is on hold"),
        (Level::Strained, _) => Some("Your computer is busy · background work is on hold"),
        (Level::Paused, Some(Reason::Hot)) => {
            Some("Live transcript paused while your computer cools down · the full transcript is made after the call")
        }
        (Level::Paused, _) => {
            Some("Live transcript paused to keep your call smooth · the full transcript is made after the call")
        }
    }
}

fn apply(app: &AppHandle, change: Option<Change>) {
    let Some(Change { from, to, reason }) = change else {
        return;
    };
    let why = match reason {
        Some(Reason::Hot) => "the computer is running hot",
        Some(Reason::Behind) => "the live transcript can't keep up",
        None => "the computer has calmed down",
    };
    log::info!("[LOAD] {from:?} -> {to:?}: {why}");
    crate::speech::asr_priority::shared().set_pressure(to != Level::Normal);
    match (from, to) {
        (_, Level::Paused) => crate::meetings::meeting_live::auto_pause(app),
        (Level::Paused, _) => crate::meetings::meeting_live::auto_resume(app),
        _ => {}
    }
    crate::meetings::meeting_live::set_load(app, to, reason);
    crate::app::tray::refresh(app);
}

fn with_watch(f: impl FnOnce(&mut Watch, Instant) -> Option<Change>) -> Option<Change> {
    let mut guard = WATCH.lock_or_recover();
    let watch = guard.as_mut()?;
    f(watch, Instant::now())
}

/// One live piece of the meeting was transcribed.
pub fn piece(app: &AppHandle, audio_seconds: f32, took: Duration) {
    let thermal = thermal();
    let change = with_watch(|w, now| w.piece(audio_seconds, took.as_secs_f32(), thermal, now));
    apply(app, change);
}

/// The live transcript dropped audio to catch up.
pub fn dropped(app: &AppHandle) {
    let thermal = thermal();
    let change = with_watch(|w, now| w.dropped(thermal, now));
    apply(app, change);
}

/// Called as audio arrives, paused or not; checks at most once a second.
pub fn tick(app: &AppHandle) {
    let now = Instant::now();
    {
        let mut last = LAST_TICK.lock_or_recover();
        if last.is_some_and(|at| now.duration_since(at) < Duration::from_secs(1)) {
            return;
        }
        *last = Some(now);
    }
    let thermal = thermal();
    let change = with_watch(|w, now| w.tick(thermal, now));
    apply(app, change);
}

/// The user turned the live transcript back on during an automatic pause.
pub fn user_resumed(app: &AppHandle) {
    let change = with_watch(|w, now| w.user_resumed(now));
    if let Some(Change { to, reason, .. }) = change {
        log::info!("[LOAD] Live transcript turned back on by the user; no automatic pause for 5 minutes");
        crate::meetings::meeting_live::set_load(app, to, reason);
        crate::app::tray::refresh(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn the_tray_note_never_calls_a_windows_pc_a_mac() {
        for level in [Level::Strained, Level::Paused] {
            for reason in [None, Some(Reason::Hot), Some(Reason::Behind)] {
                assert!(!note(level, reason).unwrap().contains("Mac"), "{level:?} {reason:?}");
            }
        }
    }

    #[test]
    fn a_healthy_meeting_stays_normal() {
        let (mut w, t) = (Watch::default(), Instant::now());
        for i in 0..100 {
            assert_eq!(w.piece(3.0, 1.3, Thermal::Nominal, at(t, i)), None);
        }
        assert_eq!(w.level(), Level::Normal);
    }

    #[test]
    fn the_air_on_dec_16_is_paused_once_it_falls_behind() {
        // Pieces from 0.45 s to ~1.05 s of work per second of audio.
        let (mut w, t) = (Watch::default(), Instant::now());
        let mut changes = Vec::new();
        for (i, ratio) in [0.45, 0.6, 0.8, 0.9, 1.05, 1.1, 1.08, 1.2, 1.1].iter().enumerate() {
            if let Some(c) = w.piece(3.0, 3.0 * ratio, Thermal::Nominal, at(t, i as u64)) {
                changes.push(c.to);
            }
        }
        assert_eq!(changes, [Level::Strained, Level::Paused]);
    }

    #[test]
    fn a_single_slow_piece_does_not_pause() {
        let (mut w, t) = (Watch::default(), Instant::now());
        w.piece(3.0, 4.5, Thermal::Nominal, t);
        assert_ne!(w.level(), Level::Paused);
    }

    #[test]
    fn dropped_audio_pauses_at_once() {
        let (mut w, t) = (Watch::default(), Instant::now());
        let change = w.dropped(Thermal::Nominal, t).unwrap();
        assert_eq!((change.to, change.reason), (Level::Paused, Some(Reason::Behind)));
    }

    #[test]
    fn running_hot_holds_background_work_then_critical_pauses() {
        let (mut w, t) = (Watch::default(), Instant::now());
        assert_eq!(
            w.tick(Thermal::Serious, t).map(|c| (c.to, c.reason)),
            Some((Level::Strained, Some(Reason::Hot)))
        );
        assert_eq!(
            w.tick(Thermal::Critical, at(t, 1)).map(|c| (c.to, c.reason)),
            Some((Level::Paused, Some(Reason::Hot)))
        );
    }

    #[test]
    fn a_pause_ends_after_its_backoff_once_cool_and_each_lasts_longer() {
        let (mut w, t) = (Watch::default(), Instant::now());
        w.dropped(Thermal::Nominal, t);
        assert_eq!(w.tick(Thermal::Nominal, at(t, 59)), None);
        assert_eq!(w.tick(Thermal::Serious, at(t, 61)), None, "still hot");
        assert_eq!(w.tick(Thermal::Fair, at(t, 62)).map(|c| c.to), Some(Level::Normal));
        // The second pause waits twice as long.
        w.dropped(Thermal::Nominal, at(t, 100));
        assert_eq!(w.tick(Thermal::Nominal, at(t, 219)), None);
        assert_eq!(w.tick(Thermal::Nominal, at(t, 221)).map(|c| c.to), Some(Level::Normal));
    }

    #[test]
    fn strained_returns_to_normal_only_well_below_the_line() {
        let (mut w, t) = (Watch::default(), Instant::now());
        for i in 0..6 {
            w.piece(3.0, 2.7, Thermal::Nominal, at(t, i));
        }
        assert_eq!(w.level(), Level::Strained);
        w.piece(3.0, 2.0, Thermal::Nominal, at(t, 7));
        assert_eq!(w.level(), Level::Strained, "0.67 is not yet below 0.6");
        for i in 8..20 {
            w.piece(3.0, 1.0, Thermal::Nominal, at(t, i));
        }
        assert_eq!(w.level(), Level::Normal);
    }

    #[test]
    fn after_the_user_resumes_there_is_no_automatic_pause_for_a_while() {
        let (mut w, t) = (Watch::default(), Instant::now());
        w.dropped(Thermal::Nominal, t);
        assert_eq!(w.user_resumed(at(t, 10)).map(|c| c.to), Some(Level::Strained));
        assert_eq!(
            w.dropped(Thermal::Nominal, at(t, 20)).map(|c| c.to),
            None,
            "stays strained"
        );
        assert_eq!(w.level(), Level::Strained);
        assert_eq!(
            w.dropped(Thermal::Nominal, at(t, 320)).map(|c| c.to),
            Some(Level::Paused)
        );
    }

    #[test]
    fn short_pieces_are_not_measured() {
        let (mut w, t) = (Watch::default(), Instant::now());
        for i in 0..10 {
            w.piece(0.3, 1.0, Thermal::Nominal, at(t, i));
        }
        assert_eq!(w.level(), Level::Normal);
    }
}
