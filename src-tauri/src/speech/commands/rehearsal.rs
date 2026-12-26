//! Settings → Models, "Try every arrangement": plays a mock meeting in real
//! time, dictates over it and transcribes a file, once for each way of sharing
//! that work between this computer's chips, and reports how each one did.
//!
//! It runs in a child process on speech built into the app: no microphone is
//! opened, and nothing is saved or pasted. The work queues as it does in the
//! app (asr_priority.rs, lanes.rs), so what waits for what is the real thing.
use super::benchmark::{median, run_in_child, test_clip, while_models_are_free};
use crate::app::error::{AppError, AppResult};
use crate::app::state::AudioState;
use crate::app::types::{ASREngine, CommandResult};
use crate::speech::asr_priority::Priority;
use crate::speech::gguf_asr::GgufAsrManager;
use crate::speech::gpu;
use crate::speech::whisper::WhisperManager;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{Emitter, State};

const RATE: f32 = 16_000.0;
/// How long the mock meeting talks in each arrangement.
const MEETING: Duration = Duration::from_secs(15);
/// When the dictations over it end (each is the whole 11 s clip).
const DICTATIONS: [f32; 3] = [4.0, 8.5, 13.0];
/// Repeats of the clip in the finished meeting (about a minute).
const FINAL_CLIPS: usize = 6;
/// Slower than this, a chip can't write live text and isn't tried for anything beside dictation.
const LEAST_REALTIME: f32 = 3.0;
/// The fastest chips tried; more would take too long and rarely matter.
const MOST_CHIPS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chip {
    pub device_id: String,
    pub name: String,
    /// Seconds of speech per second, working alone.
    pub realtime: f32,
    pub load_s: f32,
    /// Why it wasn't tried, e.g. no room for the model.
    pub error: Option<String>,
}

/// One arrangement and how it did.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Arrangement {
    pub dictation: String,
    pub live: String,
    pub files: String,
    /// From the end of a dictation to its text.
    pub dictation_wait_s: f32,
    pub worst_dictation_wait_s: f32,
    /// How far live meeting text ran behind the speech.
    pub live_behind_s: f32,
    pub worst_live_behind_s: f32,
    /// Seconds of file transcribed per second (0: it waited for the meeting to end).
    pub file_realtime: f32,
}

/// The finished meeting's transcript on one chip, while you dictate again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FinalRun {
    pub device_id: String,
    pub seconds: f32,
    pub dictation_wait_s: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rehearsal {
    pub engine: ASREngine,
    pub model: String,
    /// Fastest first; dictation runs on the first.
    pub chips: Vec<Chip>,
    pub arrangements: Vec<Arrangement>,
    pub finals: Vec<FinalRun>,
    pub final_audio_s: f32,
    #[serde(default)]
    pub restore_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Job {
    engine: ASREngine,
    model: String,
    /// (id, name)
    devices: Vec<(String, String)>,
}

/// What the rehearsal is doing, shown on the board as it happens.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Step {
    step: usize,
    steps: usize,
    /// "alone", "together" or "final".
    stage: String,
    dictation: String,
    live: String,
    files: String,
}

/// One chip's copy of the model and its queue, as a lane has.
struct Slot {
    id: String,
    engine: ASREngine,
    whisper: Mutex<WhisperManager>,
    gguf: Mutex<GgufAsrManager>,
    queue: Arc<Priority>,
}

impl Slot {
    fn load(id: &str, engine: ASREngine, model: &str) -> AppResult<Self> {
        let mut whisper = WhisperManager::new();
        let mut gguf = match engine {
            ASREngine::Granite => GgufAsrManager::granite(),
            _ => GgufAsrManager::cohere(),
        };
        let cpu = id == gpu::CPU_DEVICE;
        if engine == ASREngine::Whisper {
            whisper.pin_to(id);
            whisper.initialize(Some(model), cpu)?;
        } else {
            gguf.pin_to(id);
            gguf.initialize(Some(model), cpu)?;
        }
        Ok(Self {
            id: id.to_string(),
            engine,
            whisper: Mutex::new(whisper),
            gguf: Mutex::new(gguf),
            queue: Arc::new(Priority::default()),
        })
    }

    fn hear(&self, audio: &[f32]) -> AppResult<()> {
        if self.engine == ASREngine::Whisper {
            let mut whisper = self.whisper.lock()?;
            whisper.clear_context();
            whisper.transcribe_chunk(audio, 16_000)?;
        } else {
            self.gguf.lock()?.transcribe_audio_data(audio, None)?;
        }
        Ok(())
    }

    /// A dictation that just ended: ahead of everything else on its chip.
    fn dictate(&self, clip: &[f32]) -> AppResult<f32> {
        let ended = Instant::now();
        let first = self.queue.foreground();
        first.wait_for_file_chunk();
        self.hear(clip)?;
        Ok(ended.elapsed().as_secs_f32())
    }

    fn meeting_piece(&self, audio: &[f32]) -> AppResult<()> {
        let _turn = self.queue.meeting_chunk(|| Ok(()))?;
        self.hear(audio)
    }
}

/// Live and file placements to try, dictation being on the first (fastest) chip.
fn arrangements(chips: &[Chip]) -> Vec<(usize, usize)> {
    (0..chips.len())
        .flat_map(|live| (0..chips.len()).map(move |files| (live, files)))
        .collect()
}

fn worst(values: &[f32]) -> f32 {
    values.iter().copied().fold(0.0, f32::max)
}

fn sleep_until(at: Instant) {
    std::thread::sleep(at.saturating_duration_since(Instant::now()));
}

/// The meeting talks, you dictate over it, and a file is transcribed.
fn together(main: &Slot, live: &Slot, files: &Slot, clip: &[f32]) -> AppResult<Arrangement> {
    // Whisper's live text comes in 6 s pieces; the others cut at pauses.
    let pieces: Vec<&[f32]> = clip
        .chunks(
            clip.len()
                .div_ceil(if live.engine == ASREngine::Whisper { 2 } else { 4 }),
        )
        .collect();
    let mut recording = main.queue.foreground();
    recording.mark_meeting(); // Files on dictation's chip wait for the meeting, as in the app.
    let begin = Instant::now();
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let meeting = scope.spawn(|| -> AppResult<Vec<f32>> {
            let (mut behind, mut said) = (Vec::new(), Duration::ZERO);
            for piece in pieces.iter().cycle() {
                said += Duration::from_secs_f32(piece.len() as f32 / RATE);
                if said > MEETING {
                    break;
                }
                sleep_until(begin + said);
                live.meeting_piece(piece)?;
                behind.push((begin.elapsed().saturating_sub(said)).as_secs_f32());
            }
            Ok(behind)
        });
        let file = scope.spawn(|| -> AppResult<f32> {
            let mut done = 0.0;
            let mut last = Duration::ZERO;
            while !over.load(Ordering::Acquire) {
                let turn = files.queue.background(|| {
                    if over.load(Ordering::Acquire) {
                        Err("over".into())
                    } else {
                        Ok(())
                    }
                });
                let Ok(_turn) = turn else { break };
                files.hear(clip)?;
                done += clip.len() as f32 / RATE;
                last = begin.elapsed();
            }
            Ok(if done > 0.0 { done / last.as_secs_f32() } else { 0.0 })
        });
        let dictations = scope.spawn(|| -> AppResult<Vec<f32>> {
            let mut waits = Vec::new();
            for at in DICTATIONS {
                sleep_until(begin + Duration::from_secs_f32(at));
                waits.push(main.dictate(clip)?);
            }
            Ok(waits)
        });
        let crashed = |_| AppError::from("The test stopped unexpectedly");
        let waits = dictations.join().map_err(crashed);
        let behind = meeting.join().map_err(crashed);
        over.store(true, Ordering::Release);
        let file_realtime = file.join().map_err(crashed)??;
        let (waits, behind) = (waits??, behind??);
        Ok(Arrangement {
            dictation: main.id.clone(),
            live: live.id.clone(),
            files: files.id.clone(),
            dictation_wait_s: median(waits.iter().copied()),
            worst_dictation_wait_s: worst(&waits),
            live_behind_s: median(behind.iter().copied()),
            worst_live_behind_s: worst(&behind),
            file_realtime,
        })
    })
}

/// The meeting ended: its whole transcript is made while you dictate again.
fn finish_meeting(main: &Slot, last: &Slot, clip: &[f32]) -> AppResult<FinalRun> {
    let begin = Instant::now();
    std::thread::scope(|scope| {
        let transcript = scope.spawn(|| -> AppResult<f32> {
            for _ in 0..FINAL_CLIPS {
                last.meeting_piece(clip)?;
            }
            Ok(begin.elapsed().as_secs_f32())
        });
        std::thread::sleep(Duration::from_millis(100));
        let wait = main.dictate(clip);
        let seconds = transcript
            .join()
            .map_err(|_| AppError::from("The test stopped unexpectedly"))??;
        Ok(FinalRun {
            device_id: last.id.clone(),
            seconds,
            dictation_wait_s: wait?,
        })
    })
}

fn rehearse(job: &Job, mut progress: impl FnMut(&Step)) -> AppResult<Rehearsal> {
    let clip = test_clip()?;
    let clip_s = clip.len() as f32 / RATE;
    let count = job.devices.len().min(MOST_CHIPS);
    let mut step = Step {
        steps: job.devices.len() + count * count + count,
        stage: "alone".into(),
        ..Default::default()
    };
    let mut ready: Vec<(Chip, Option<Slot>)> = Vec::new();
    for (id, name) in &job.devices {
        step.step += 1;
        step.dictation = id.clone();
        progress(&step);
        let started = Instant::now();
        let mut chip = Chip {
            device_id: id.clone(),
            name: name.clone(),
            realtime: 0.0,
            load_s: 0.0,
            error: None,
        };
        let measured = Slot::load(id, job.engine, &job.model).and_then(|slot| {
            chip.load_s = started.elapsed().as_secs_f32();
            slot.hear(&clip)?; // The first run also sets the chip up.
            let mut times = Vec::new();
            for _ in 0..3 {
                let started = Instant::now();
                slot.hear(&clip)?;
                times.push(started.elapsed().as_secs_f32());
            }
            chip.realtime = clip_s / median(times.into_iter()).max(0.001);
            Ok(slot)
        });
        let slot = match measured {
            Ok(slot) => Some(slot),
            Err(error) => {
                chip.error = Some(String::from(error));
                None
            }
        };
        ready.push((chip, slot));
    }
    ready.sort_by(|a, b| b.0.realtime.total_cmp(&a.0.realtime));
    let mut slots = Vec::new();
    let mut chips = Vec::new();
    for (chip, slot) in ready {
        // The fastest always counts: with one slow chip there is nothing to share.
        if let Some(slot) =
            slot.filter(|_| slots.is_empty() || (chip.realtime >= LEAST_REALTIME && slots.len() < MOST_CHIPS))
        {
            slots.push(slot);
        }
        chips.push(chip);
    }
    let Some(main) = slots.first() else {
        let why = chips.iter().find_map(|c| c.error.clone());
        return Err(why
            .unwrap_or_else(|| "No chip could run the speech model".into())
            .into());
    };
    let tried = &chips[..slots.len()];
    step.dictation = main.id.clone();
    step.steps = job.devices.len() + slots.len() * slots.len() + slots.len();
    let mut results = Vec::new();
    for (live, files) in arrangements(tried) {
        step.step += 1;
        step.stage = "together".into();
        step.live = slots[live].id.clone();
        step.files = slots[files].id.clone();
        progress(&step);
        results.push(together(main, &slots[live], &slots[files], &clip)?);
    }
    let mut finals = Vec::new();
    for slot in &slots {
        step.step += 1;
        step.stage = "final".into();
        step.live = slot.id.clone();
        step.files = String::new();
        progress(&step);
        finals.push(finish_meeting(main, slot, &clip)?);
    }
    Ok(Rehearsal {
        engine: job.engine,
        model: job.model.clone(),
        chips,
        arrangements: results,
        finals,
        final_audio_s: clip_s * FINAL_CLIPS as f32,
        restore_error: None,
    })
}

/// Private child entry point (`--_rehearsal-worker`, see main.rs).
pub fn run_rehearsal_worker(args: &[String]) -> AppResult<()> {
    let [job, result, progress] = args else {
        return Err("Invalid rehearsal worker arguments".into());
    };
    let job: Job = serde_json::from_slice(&std::fs::read(job)?)?;
    let report = rehearse(&job, |step| {
        let _ = serde_json::to_vec(step).map(|text| std::fs::write(progress, text));
    })
    .map_err(String::from);
    std::fs::write(result, serde_json::to_vec(&report)?).map_err(AppError::from)
}

static STOP: AtomicBool = AtomicBool::new(false);

/// Stops a running rehearsal; its command then returns a "cancelled" error.
#[tauri::command]
pub fn stop_chip_rehearsal() {
    STOP.store(true, Ordering::Release);
}

#[tauri::command]
pub async fn rehearse_chips(
    state: State<'_, AudioState>,
    app: tauri::AppHandle,
) -> AppResult<CommandResult<Rehearsal>> {
    STOP.store(false, Ordering::Release); // Before the models unload: a Stop pressed then still counts.
                                          // One entry per chip: a card reached through two drivers is still one card.
    let mut devices: Vec<(String, String)> = Vec::new();
    for device in gpu::compute_devices().into_iter().filter(|d| d.usable) {
        if !devices.iter().any(|(_, name)| *name == device.name) {
            devices.push((device.id, device.name));
        }
    }
    let progress_app = app.clone();
    let ran = while_models_are_free(&state, &app, move |engine, model| {
        let job = Job { engine, model, devices };
        let result: Result<Rehearsal, String> = run_in_child(
            "--_rehearsal-worker",
            &job,
            &std::env::current_exe()?,
            Duration::from_secs(15 * 60),
            Some(&STOP),
            &mut |text| {
                if let Ok(step) = serde_json::from_str::<Step>(text) {
                    let _ = progress_app.emit(crate::app::events::CHIP_REHEARSAL_PROGRESS, step);
                }
            },
        )?;
        Ok(result?)
    })
    .await?;
    Ok(match (ran.data, ran.error) {
        (Some((mut report, restore_error)), _) => {
            report.restore_error = restore_error;
            CommandResult::ok(report)
        }
        (None, Some(error)) => CommandResult::err(&error.code, &error.message),
        (None, None) => CommandResult::err("failed", "The test failed"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(id: &str) -> Chip {
        Chip {
            device_id: id.into(),
            name: id.into(),
            realtime: 50.0,
            load_s: 0.5,
            error: None,
        }
    }

    #[test]
    fn every_way_of_sharing_is_tried_once() {
        assert_eq!(arrangements(&[chip("a")]), [(0, 0)]);
        let three = arrangements(&[chip("a"), chip("b"), chip("c")]);
        assert_eq!(three.len(), 9);
        assert!(three.contains(&(0, 0)) && three.contains(&(1, 2)) && three.contains(&(2, 1)));
    }

    #[test]
    fn the_last_dictation_ends_inside_the_meeting() {
        assert!(DICTATIONS.iter().all(|at| *at < MEETING.as_secs_f32()));
    }

    /// `TAURSCRIBE_TEST_MODELS=<models folder> cargo test --lib a_real_rehearsal -- --ignored --nocapture`
    #[cfg(unix)]
    #[test]
    #[ignore = "Needs a downloaded Cohere model; takes minutes"]
    fn a_real_rehearsal() {
        let models = std::env::var("TAURSCRIBE_TEST_MODELS").expect("--models");
        let root = crate::library::storage::app_data_root().unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let _ = std::os::unix::fs::symlink(models, root.join("models"));
        let devices = gpu::compute_devices()
            .into_iter()
            .filter(|d| d.usable)
            .map(|d| (d.id, d.name))
            .collect();
        let job = Job {
            engine: ASREngine::Cohere,
            model: std::env::var("TAURSCRIBE_LANE_MODEL").unwrap_or("cohere-transcribe-2.0-nano".into()),
            devices,
        };
        let report = rehearse(&job, |step| println!("{step:?}")).unwrap();
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        assert!(!report.arrangements.is_empty() && !report.finals.is_empty());
    }
}
