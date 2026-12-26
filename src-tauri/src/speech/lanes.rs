//! Running files and meetings on a different chip from dictation, at the same time.
//!
//! Dictation uses the app's main speech models (`AudioState`). Settings can put
//! live meeting text, the final meeting transcript or files on another device:
//! that device then gets a lane, with its own models and its own queue, so its
//! work never waits for dictation or holds it up. A job set to "same", or to
//! the device dictation already uses, shares the main models as before. So does
//! one whose device can't fit the model.
use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::ASREngine;
use crate::speech::asr_priority::{self, Priority};
use crate::speech::gguf_asr::GgufAsrManager;
use crate::speech::gpu::{Target, CPU_DEVICE};
use crate::speech::whisper::WhisperManager;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An unused lane gives its memory back after this long.
pub(crate) const IDLE_UNLOAD: Duration = Duration::from_secs(120);

type Whisper = Arc<Mutex<WhisperManager>>;
type Gguf = Arc<Mutex<GgufAsrManager>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Job {
    LiveMeeting,
    FinalMeeting,
    Files,
}

impl Job {
    /// settings.json key: "same", "cpu" or a device id (see `gpu::compute_devices`).
    fn setting(self) -> &'static str {
        match self {
            Job::LiveMeeting => "live_meeting_device",
            Job::FinalMeeting => "final_meeting_device",
            Job::Files => "files_device",
        }
    }
}

struct Lane {
    device: String,
    /// On the processor or integrated graphics, whose models sit in RAM.
    in_ram: bool,
    whisper: Whisper,
    granite: Gguf,
    cohere: Gguf,
    priority: Arc<Priority>,
    /// Jobs using the lane, and when the last one left.
    users: Mutex<(usize, Instant)>,
}

static LANES: Mutex<Vec<Arc<Lane>>> = Mutex::new(Vec::new());

impl Lane {
    fn new(device: &str) -> Self {
        let pinned = |mut manager: GgufAsrManager| {
            manager.pin_to(device);
            Arc::new(Mutex::new(manager))
        };
        let mut whisper = WhisperManager::new();
        whisper.pin_to(device);
        Self {
            device: device.to_string(),
            in_ram: !Target::resolve_for(false, Some(device)).has_own_memory(),
            whisper: Arc::new(Mutex::new(whisper)),
            granite: pinned(GgufAsrManager::granite()),
            cohere: pinned(GgufAsrManager::cohere()),
            priority: Arc::new(asr_priority::shared().sharing_holds()),
            users: Mutex::new((0, Instant::now())),
        }
    }

    fn unload(&self) {
        let mut whisper = self.whisper.lock_or_recover();
        if whisper.get_current_model().is_some() {
            whisper.unload();
        }
        for manager in [&self.granite, &self.cohere] {
            let mut manager = manager.lock_or_recover();
            if manager.get_status().loaded {
                manager.unload();
            }
        }
    }

    fn loaded(&self) -> bool {
        self.whisper.lock_or_recover().get_current_model().is_some()
            || self.granite.lock_or_recover().get_status().loaded
            || self.cohere.lock_or_recover().get_status().loaded
    }
}

/// A job's hold on a lane: its models stay loaded until this is dropped.
pub(crate) struct LaneUse(Arc<Lane>);

impl Drop for LaneUse {
    fn drop(&mut self) {
        let mut users = self.0.users.lock_or_recover();
        *users = (users.0 - 1, Instant::now());
    }
}

impl LaneUse {
    pub(crate) fn whisper(&self) -> Whisper {
        self.0.whisper.clone()
    }

    pub(crate) fn gguf(&self, engine: ASREngine) -> Option<Gguf> {
        match engine {
            ASREngine::Whisper => None,
            ASREngine::Granite => Some(self.0.granite.clone()),
            ASREngine::Cohere => Some(self.0.cohere.clone()),
        }
    }

    /// True once the computer runs short of RAM and this lane's models are
    /// in it: its job should go back to dictation's models.
    pub(crate) fn should_leave(&self) -> bool {
        self.0.in_ram && crate::app::low_memory::is_low_now()
    }

    /// Loads `model_id` here if it isn't the loaded one. One model per lane.
    fn load(&self, engine: ASREngine, model_id: Option<&str>) -> Result<(), String> {
        let _turn = self.0.priority.meeting_chunk(|| Ok(()))?;
        if engine != ASREngine::Whisper {
            self.0.whisper.lock_or_recover().unload();
        }
        for other in [ASREngine::Granite, ASREngine::Cohere] {
            if let Some(manager) = self.gguf(other).filter(|_| other != engine) {
                manager.lock_or_recover().unload();
            }
        }
        crate::meetings::commands::meeting_import::load_import_engine(
            engine,
            &self.0.whisper,
            self.gguf(engine).as_ref(),
            model_id,
            self.0.device == CPU_DEVICE,
        )
    }
}

/// The device a job was given, or None when it runs with dictation.
fn separate_device(choice: Option<&str>, main: &str, resolve: impl Fn(&str) -> String) -> Option<String> {
    let choice = choice.filter(|c| !c.is_empty() && *c != "same")?;
    let device = resolve(choice);
    // The same card through another driver (CUDA and Vulkan) is still one card.
    let chip = |id: &str| id.split_once(':').map_or(id, |(_, name)| name).to_string();
    (chip(&device) != chip(main)).then_some(device)
}

fn device_for(job: Job) -> Option<String> {
    // Macs have one graphics chip sharing one memory: nothing to split.
    if cfg!(target_os = "macos") {
        return None;
    }
    let settings = crate::app::settings_file::read_settings()?;
    let text = |key: &str| settings.get(key).and_then(|v| v.as_str());
    let main = Target::resolve(text("asr_backend") == Some("cpu")).effective_key();
    separate_device(text(job.setting()), &main, |id| {
        Target::resolve_for(false, Some(id)).effective_key()
    })
}

fn join(device: &str) -> LaneUse {
    let mut lanes = LANES.lock_or_recover();
    let lane = match lanes.iter().find(|l| l.device == device) {
        Some(lane) => lane.clone(),
        None => {
            let lane = Arc::new(Lane::new(device));
            lanes.push(lane.clone());
            lane
        }
    };
    lane.users.lock_or_recover().0 += 1;
    LaneUse(lane)
}

/// The job's own lane with `model_id` loaded, or None to use the main models:
/// the job isn't set to another device, or that device can't load the model.
pub(crate) fn open(job: Job, engine: ASREngine, model_id: Option<&str>) -> Option<Arc<LaneUse>> {
    let device = device_for(job)?;
    let lane = join(&device);
    if lane.should_leave() {
        log::warn!("[LANES] Memory is low; {job:?} shares dictation's model");
        return None;
    }
    match lane.load(engine, model_id) {
        Ok(()) => {
            log::info!("[LANES] {job:?} runs on {device}, beside dictation");
            Some(Arc::new(lane))
        }
        Err(error) => {
            log::warn!("[LANES] {job:?} can't use {device}; sharing dictation's model instead: {error}");
            None
        }
    }
}

/// Whether a job is set to run away from dictation (its lane may not be loaded).
pub(crate) fn is_separate(job: Job) -> bool {
    device_for(job).is_some()
}

/// The queue for work on these models (a manager of any engine): the lane's
/// own, or dictation's.
pub(crate) fn priority_of<T>(models: &Arc<Mutex<T>>) -> Arc<Priority> {
    let wanted = Arc::as_ptr(models).cast::<()>();
    LANES
        .lock_or_recover()
        .iter()
        .find(|lane| {
            [
                Arc::as_ptr(&lane.whisper).cast::<()>(),
                Arc::as_ptr(&lane.granite).cast(),
                Arc::as_ptr(&lane.cohere).cast(),
            ]
            .contains(&wanted)
        })
        .map_or_else(|| asr_priority::shared().clone(), |lane| lane.priority.clone())
}

/// Whether these are a lane's models rather than dictation's.
pub(crate) fn is_lane(whisper: &Whisper) -> bool {
    !Arc::ptr_eq(&priority_of(whisper), asr_priority::shared())
}

/// Wakes every lane's queue after a pause or a memory hold changed.
pub(crate) fn wake() {
    for lane in LANES.lock_or_recover().iter() {
        lane.priority.wake();
    }
}

/// Frees lanes nobody has used for `idle`. A lane in use is left alone.
pub(crate) fn unload_idle(idle: Duration) {
    // Held throughout, so no job can join a lane while its models go.
    let lanes = LANES.lock_or_recover();
    for lane in lanes.iter() {
        let (users, since) = *lane.users.lock_or_recover();
        if users == 0 && since.elapsed() >= idle && lane.loaded() {
            log::info!("[LANES] Freeing the unused models on {}", lane.device);
            lane.unload();
        }
    }
}

/// The model the main models have loaded for `engine`.
pub(crate) fn main_model(state: &AudioState, engine: ASREngine) -> Option<String> {
    match engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).filter(|s| s.loaded).and_then(|s| s.model_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_gets_its_own_lane_only_on_another_device() {
        let same = |id: &str| id.to_string();
        assert_eq!(separate_device(None, "cuda:a", same), None);
        assert_eq!(separate_device(Some("same"), "cuda:a", same), None);
        assert_eq!(separate_device(Some("cuda:a"), "cuda:a", same), None);
        assert_eq!(separate_device(Some("cpu"), "cuda:a", same), Some("cpu".into()));
        // A card that is gone resolves to the best one, which dictation uses.
        assert_eq!(
            separate_device(Some("vulkan:gone"), "cuda:a", |_| "cuda:a".into()),
            None
        );
    }

    /// Computers we don't own: what each job runs on, from the hardware alone.
    #[test]
    fn jobs_land_where_simulated_computers_allow() {
        // (hardware present, best first; dictation's device; the job's choice; its own device)
        type Case<'a> = (&'a str, &'a [&'a str], &'a str, &'a str, Option<&'a str>);
        let cases: &[Case] = &[
            (
                "NVIDIA laptop, files on the AMD chip",
                &["cuda:rtx", "vulkan:780m"],
                "cuda:rtx",
                "vulkan:780m",
                Some("vulkan:780m"),
            ),
            (
                "NVIDIA laptop, meetings on the processor",
                &["cuda:rtx", "vulkan:780m"],
                "cuda:rtx",
                "cpu",
                Some("cpu"),
            ),
            (
                "the NVIDIA card was removed",
                &["vulkan:780m"],
                "vulkan:780m",
                "cuda:rtx",
                None,
            ),
            (
                "a new card replaced the old one",
                &["cuda:new"],
                "cuda:new",
                "cuda:old",
                None,
            ),
            (
                "Intel laptop, files on the processor",
                &["vulkan:iris"],
                "vulkan:iris",
                "cpu",
                Some("cpu"),
            ),
            (
                "the same card through another driver",
                &["cuda:rtx", "vulkan:rtx"],
                "cuda:rtx",
                "vulkan:rtx",
                None,
            ),
            ("no graphics at all", &[], "cpu", "cuda:rtx", None),
            (
                "dictation on the processor, files on the card",
                &["cuda:rtx"],
                "cpu",
                "cuda:rtx",
                Some("cuda:rtx"),
            ),
        ];
        for (computer, gpus, main, choice, expected) in cases {
            let resolve = |id: &str| match id {
                "cpu" => "cpu".to_string(),
                id if gpus.contains(&id) => id.to_string(),
                _ => gpus.first().unwrap_or(&"cpu").to_string(),
            };
            assert_eq!(
                separate_device(Some(choice), main, resolve).as_deref(),
                *expected,
                "{computer}"
            );
        }
    }

    #[test]
    fn a_lane_works_while_dictation_records() {
        let lane = join("test:beside");
        let main: Whisper = Arc::new(Mutex::new(WhisperManager::new()));
        let own = priority_of(&lane.whisper());
        assert!(!Arc::ptr_eq(&own, &priority_of(&main)));
        let _dictation = asr_priority::shared().foreground();
        assert!(own.background(|| Err("held up by dictation".into())).is_ok());
    }

    #[test]
    fn jobs_on_one_device_take_turns_and_keep_the_lane() {
        let first = join("test:shared");
        let second = join("test:shared");
        assert!(Arc::ptr_eq(&first.0, &second.0));
        let turn = first.0.priority.background(|| Ok(())).unwrap();
        assert!(second.0.priority.meeting_chunk(|| Err("busy".into())).is_err());
        drop(turn);
        drop(first);
        assert_eq!(second.0.users.lock_or_recover().0, 1);
    }

    /// Real models on every device of this computer, one beside the other:
    /// `cargo test --lib two_devices_work_at_once -- --ignored --nocapture`.
    /// TAURSCRIBE_LANE_MODEL picks the model (Cohere Nano by default).
    #[test]
    #[ignore = "Needs a downloaded Cohere model and a second device"]
    fn two_devices_work_at_once() {
        let model = std::env::var("TAURSCRIBE_LANE_MODEL").unwrap_or("cohere-transcribe-2.0-nano".into());
        let engine = crate::meetings::commands::meeting_import::engine_for_model(Some(&model), ASREngine::Cohere);
        let clip = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let clip = std::env::var("TAURSCRIBE_LANE_CLIP").map_or(clip, Into::into);
        let audio = Arc::new(crate::audio::audio_decode::decode_audio_mono_16k(&clip).unwrap());
        let ram = || {
            let pid = sysinfo::get_current_pid().unwrap();
            let mut sys = sysinfo::System::new().unwrap();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
            sys.process(pid).map_or(0, |p| p.memory()) as i64 / 1_048_576
        };
        let card = |id: &str| {
            Target::resolve_for(false, Some(id))
                .card_memory()
                .map_or(0, |(free, _)| free as i64 / 1_048_576)
        };
        let devices: Vec<_> = crate::speech::gpu::compute_devices()
            .into_iter()
            .filter(|d| d.usable)
            .collect();
        println!(
            "DEVICES {:?}",
            devices.iter().map(|d| (&d.id, d.kind)).collect::<Vec<_>>()
        );
        let mut lanes = Vec::new();
        for device in &devices {
            let (ram_before, card_before) = (ram(), card(&device.id));
            let lane = join(&device.id);
            match lane.load(engine, Some(&model)) {
                Ok(()) => println!(
                    "LOADED {} [{}] RAM +{} MB, card -{} MB",
                    device.id,
                    device.kind,
                    ram() - ram_before,
                    card_before - card(&device.id)
                ),
                Err(e) => {
                    println!("REFUSED {} [{}]: {e}", device.id, device.kind);
                    continue;
                }
            }
            lanes.push((device.id.clone(), lane));
        }
        let run = |lane: &LaneUse, times: usize| {
            let manager = lane.gguf(engine).unwrap();
            let began = Instant::now();
            for _ in 0..times {
                let text = manager
                    .lock_or_recover()
                    .transcribe_chunk(&audio, 16_000, None)
                    .unwrap();
                assert!(text.to_lowercase().contains("country"), "{text}");
            }
            began.elapsed().as_secs_f64() / times as f64
        };
        let (first, others) = lanes.split_first().expect("no device could load the model");
        let alone = run(&first.1, 5);
        println!("ALONE {} {:.3} s", first.0, alone);
        for (id, lane) in others {
            let side_alone = run(lane, 2);
            let stop = std::sync::atomic::AtomicBool::new(false);
            let (beside, side) = std::thread::scope(|scope| {
                let side = scope.spawn(|| {
                    let mut times = Vec::new();
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) || times.is_empty() {
                        times.push(run(lane, 1));
                    }
                    times.iter().sum::<f64>() / times.len() as f64
                });
                std::thread::sleep(Duration::from_millis(200));
                let beside = run(&first.1, 8);
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                (beside, side.join().unwrap())
            });
            println!(
                "TOGETHER {}: {beside:.3} s (alone {alone:.3}); {id}: {side:.3} s (alone {side_alone:.3})",
                first.0
            );
        }
        let ram_loaded = ram();
        drop(lanes);
        unload_idle(Duration::ZERO);
        println!("FREED RAM {} MB", ram_loaded - ram());
    }
}
