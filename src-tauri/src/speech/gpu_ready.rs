//! "Keep GPU ready while recording" (Settings → Models).
//!
//! A GPU that idles for ~2 s drops to its power-saving clocks, and only climbs
//! back after a few hundred milliseconds of sustained work. Someone dictating
//! leaves it idle while they talk, so the transcription after Stop ran on a
//! slow GPU: on an RTX 4070 laptop, Granite took ~315 ms instead of ~80 ms and
//! a 1.7B decoder model ~800 ms instead of ~590 ms. Short runs over silence
//! while recording keep the clocks up. They drew ~4 W more with Granite and
//! ~20 W more with the 1.7B model on that laptop, so it is a setting, off
//! unless chosen.

use std::time::{Duration, Instant};

/// Settings key (settings.json): keep the GPU at speed while recording.
pub const SETTING: &str = "keep_gpu_ready";

/// How long the GPU may idle before the next run starts.
pub const INTERVAL: Duration = Duration::from_millis(200);

/// GPU time each run aims for. With `INTERVAL` the GPU is busy ~40% of the
/// time: on an RTX 4070 laptop that held Granite at its warm speed (lighter
/// duty only got it halfway). Stop cancels a run in progress.
const TARGET: Duration = Duration::from_millis(150);

/// Whether the setting is on.
pub fn enabled() -> bool {
    crate::app::settings_file::read_settings()
        .and_then(|v| v.get(SETTING).and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// Paces keep-ready runs and sizes each to take about `TARGET`.
pub struct KeepReady {
    /// Seconds of silence per run: grows while the GPU speeds up.
    seconds: f32,
    last_work: Instant,
    interval: Duration,
    target: Duration,
}

impl Default for KeepReady {
    fn default() -> Self {
        Self::tuned(INTERVAL, TARGET)
    }
}

impl KeepReady {
    /// Runs every `interval` of idle, each aiming for `target` of GPU time.
    pub fn tuned(interval: Duration, target: Duration) -> Self {
        Self {
            seconds: 1.0,
            last_work: Instant::now(),
            interval,
            target,
        }
    }

    /// True when the GPU has had nothing to do for the interval.
    pub fn due(&self) -> bool {
        self.last_work.elapsed() >= self.interval
    }

    /// Notes real work on the GPU (a live chunk), which keeps it ready too.
    pub fn worked(&mut self) {
        self.last_work = Instant::now();
    }

    /// Runs `run(seconds)` once and sizes the next run from how long it took.
    pub fn run(&mut self, run: impl FnOnce(f32) -> Result<(), String>) {
        let started = Instant::now();
        self.seconds = match run(self.seconds) {
            Ok(()) => next_seconds(self.seconds, started.elapsed(), self.target),
            // Too long for this model, or not loaded yet: try a shorter run next.
            Err(_) => (self.seconds / 2.0).max(1.0),
        };
        self.last_work = Instant::now();
    }

    /// Keeps the GPU ready for `duration` (the speed test's stand-in for
    /// someone talking), returning how many runs that took.
    pub fn hold(&mut self, duration: Duration, mut run: impl FnMut(f32) -> Result<(), String>) -> usize {
        let until = Instant::now() + duration;
        let mut runs = 0;
        while Instant::now() < until {
            let wait = self.interval.saturating_sub(self.last_work.elapsed());
            std::thread::sleep(wait.min(until.saturating_duration_since(Instant::now())));
            if Instant::now() >= until {
                break;
            }
            self.run(&mut run);
            runs += 1;
        }
        runs
    }
}

/// Scales the run length toward `target`, at most doubling or halving per run.
fn next_seconds(seconds: f32, took: Duration, target: Duration) -> f32 {
    let ratio = target.as_secs_f32() / took.as_secs_f32().max(0.001);
    (seconds * ratio.clamp(0.5, 2.0)).clamp(1.0, 30.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_length_moves_toward_the_target_within_bounds() {
        let target = Duration::from_millis(60);
        assert_eq!(next_seconds(1.0, Duration::from_millis(30), target), 2.0);
        assert_eq!(next_seconds(4.0, Duration::from_millis(240), target), 2.0);
        assert_eq!(next_seconds(1.0, Duration::from_millis(500), target), 1.0);
        assert_eq!(next_seconds(20.0, Duration::from_millis(1), target), 30.0);
        assert!((next_seconds(3.0, Duration::from_millis(60), target) - 3.0).abs() < 1e-4);
    }

    #[test]
    fn hold_runs_about_once_per_interval_and_reports_failures_as_runs() {
        let mut keep = KeepReady::default();
        let mut seen = Vec::new();
        let runs = keep.hold(Duration::from_millis(1100), |s| {
            seen.push(s);
            Err("no model".into())
        });
        assert!((3..=5).contains(&runs), "{runs}");
        assert!(seen.iter().all(|s| *s == 1.0), "failed runs never grow: {seen:?}");
    }

    #[test]
    fn a_failed_run_halves_the_next_one() {
        let mut keep = KeepReady::tuned(Duration::ZERO, Duration::from_millis(60));
        keep.seconds = 16.0;
        keep.run(|_| Err("too long".into()));
        assert_eq!(keep.seconds, 8.0);
    }
}
