#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
use super::model_path;
use super::{renumber_raw, tidy_turns_with_order, SpeakerTurn};

/// `diarize_and_refine_16k_with_raw` through a given app executable's worker, for the
/// memory probe (a test binary cannot be its own worker).
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn diarize_and_refine_with_worker(
    executable: &std::path::Path,
    pcm: &[f32],
    split: bool,
    expected: Option<usize>,
) -> Result<Vec<SpeakerTurn>, String> {
    let path = model_path().ok_or("diarization model not installed")?;
    isolated_diarization(&path, pcm, executable, Some(refine_arg(split, expected))).map(|(turns, _, _)| turns)
}

/// The worker argument asking it to refine its turns: `refine:<split 0|1>:<expected, 0 = unknown>`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn refine_arg(split: bool, expected: Option<usize>) -> String {
    format!("refine:{}:{}", split as u8, expected.unwrap_or(0))
}

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), test))]
pub(super) fn parse_refine_arg(arg: &str) -> Option<(bool, Option<usize>)> {
    let mut parts = arg.strip_prefix("refine:")?.split(':');
    let split = match parts.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let expected: usize = parts.next()?.parse().ok()?;
    parts
        .next()
        .is_none()
        .then_some((split, (expected > 0).then_some(expected)))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run_model_in_process(path: &std::path::Path, pcm: &[f32]) -> Result<(Vec<SpeakerTurn>, String), String> {
    // A packaged app must use its own kernels, never a developer's MLX cache.
    // Keep non-code resources outside Contents/MacOS so bundle signatures are
    // portable across copies that do not preserve extended attributes.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(bin) = exe.parent().filter(|p| p.file_name().is_some_and(|n| n == "MacOS")) {
        let kernels = bin
            .parent()
            .ok_or("Invalid application bundle")?
            .join("Resources/mlx.metallib");
        if !kernels.is_file() {
            return Err(format!("Packaged MLX GPU kernels are missing: {}", kernels.display()));
        }
        mlx_rs::metal::set_metallib_path(kernels.to_str().ok_or("Invalid MLX kernel path")?)
            .map_err(|e| format!("Could not select packaged MLX kernels: {e}"))?;
    }
    let result = crate::app::memory::with_platform_pool(|| {
        let model = crate::meetings::nemotron_diar_mlx::NemotronDiarMlx::load(path)?;
        Ok((model.diarize(pcm)?, "MLX".to_string()))
    });
    // Drop weights before draining MLX's allocator cache, also on failure.
    let _ = mlx_rs::memory::clear_cache();
    result
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn run_model(path: &std::path::Path, pcm: &[f32]) -> Result<(Vec<SpeakerTurn>, String), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Standalone library tests/examples have their own main, without our worker
    // entry point. The desktop binary always isolates this large runtime.
    if !exe
        .file_stem()
        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("taurscribe"))
    {
        return run_model_in_process(path, pcm);
    }
    isolated_diarization(path, pcm, &exe, None).map(|(turns, _, backend)| (turns, backend))
}

/// What the worker writes: its turns (refined when asked to refine, else the
/// model's segments) and the model's raw segments numbered like
/// [`diarize_16k_with_raw`] does.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct WorkerOutput {
    turns: Vec<SpeakerTurn>,
    raw: Vec<SpeakerTurn>,
}

/// Samples per write or read of the worker's audio file (1 MiB).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) const BLOCK_SAMPLES: usize = 1 << 18;

/// Writes the audio for the worker as little-endian f32, a block at a time.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn write_pcm(path: &std::path::Path, pcm: &[f32]) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(BLOCK_SAMPLES * 4);
    for block in pcm.chunks(BLOCK_SAMPLES) {
        crate::meetings::meeting_job::check_current()?;
        bytes.clear();
        bytes.extend(block.iter().flat_map(|s| s.to_le_bytes()));
        file.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Reads what `write_pcm` wrote, rejecting a torn file or a non-finite sample.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn read_pcm(path: &std::path::Path) -> Result<Vec<f32>, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let total = usize::try_from(file.metadata().map_err(|e| e.to_string())?.len()).map_err(|e| e.to_string())?;
    if total % 4 != 0 {
        return Err("Invalid speaker audio sample alignment".into());
    }
    let mut pcm = Vec::with_capacity(total / 4);
    let mut block = vec![0u8; BLOCK_SAMPLES * 4];
    let mut left = total;
    while left > 0 {
        let chunk = &mut block[..left.min(BLOCK_SAMPLES * 4)];
        file.read_exact(chunk).map_err(|e| e.to_string())?;
        for frame in chunk.chunks_exact(4) {
            let sample = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
            if !sample.is_finite() {
                return Err("Invalid speaker audio sample".into());
            }
            pcm.push(sample);
        }
        left -= chunk.len();
    }
    Ok(pcm)
}

/// Runs the model in a one-shot worker. With `refine`, the worker also tidies
/// the turns and refines them with voiceprints, and returns the final turns.
/// Also returns the raw segments (see [`WorkerOutput`]).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn isolated_diarization(
    path: &std::path::Path,
    pcm: &[f32],
    executable: &std::path::Path,
    refine: Option<String>,
) -> Result<(Vec<SpeakerTurn>, Vec<SpeakerTurn>, String), String> {
    use std::{
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    struct Worker(std::process::Child);
    impl Drop for Worker {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = std::env::temp_dir().join(format!("taurscribe-diarization-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let scratch = Scratch(dir);
    std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let input = scratch.0.join("audio.f32");
    let output = scratch.0.join("turns.json");
    write_pcm(&input, pcm)?;
    let log = scratch.0.join("worker.log");
    let mut command = Command::new(executable);
    command.arg("--_diarization-worker").arg(path).arg(&input).arg(&output);
    if let Some(refine) = &refine {
        command.arg(refine);
    }
    let mut worker = Worker(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).map_err(|e| e.to_string())?)
            .spawn()
            .map_err(|e| format!("Could not start speaker separation: {e}"))?,
    );
    let started = std::time::Instant::now();
    loop {
        crate::meetings::meeting_job::check_current()?;
        if let Some(status) = worker.0.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                use std::io::Read;
                let mut detail = String::new();
                if let Ok(file) = std::fs::File::open(&log) {
                    let _ = file.take(4096).read_to_string(&mut detail);
                }
                return Err(format!(
                    "Speaker separation worker stopped ({status}): {}",
                    detail.trim()
                ));
            }
            break;
        }
        if started.elapsed() > std::time::Duration::from_secs(3600) {
            return Err("Speaker separation timed out".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let WorkerOutput { turns, raw } =
        serde_json::from_slice(&std::fs::read(&output).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    Ok((turns, raw, "MLX".into()))
}

/// Internal one-shot worker: never starts Tauri, a window, or a tray instance.
pub fn run_worker(args: &[String]) -> Result<(), String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        if args.len() != 3 && args.len() != 4 {
            return Err("Invalid diarization worker arguments".into());
        }
        let refine = match args.get(3) {
            Some(arg) => Some(parse_refine_arg(arg).ok_or("Invalid diarization worker refine argument")?),
            None => None,
        };
        // Never registers with LaunchServices, so it can't appear in the Dock.
        // TransformProcessType(background) did register it: as the bundle's
        // Foreground app for ~30 ms before the change, an icon flashing in the
        // Dock on every meeting. Nothing else in the worker checks in.
        let pcm = read_pcm(std::path::Path::new(&args[1]))?;
        let (model_turns, _) = run_model_in_process(std::path::Path::new(&args[0]), &pcm)?;
        let (tidy, order) = tidy_turns_with_order(model_turns.clone());
        let raw = renumber_raw(model_turns.clone(), &order);
        let turns = match refine {
            Some((split, expected)) => {
                if tidy.is_empty() {
                    tidy
                } else {
                    crate::meetings::diarization::refine_with_voiceprints(tidy, &pcm, split, expected)
                }
            }
            None => model_turns,
        };
        let output = WorkerOutput { turns, raw };
        std::fs::write(&args[2], serde_json::to_vec(&output).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = args;
        Err("This diarization worker is only used on Apple Silicon".into())
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub(super) fn run_model(path: &std::path::Path, pcm: &[f32]) -> Result<(Vec<SpeakerTurn>, String), String> {
    let model = transcribe_cpp::Model::load_with(path, &transcribe_cpp::ModelOptions::default())
        .map_err(|e| format!("load {}: {e}", path.display()))?;
    let backend = model.backend();
    let mut session = model.diarize_session().map_err(|e| format!("session: {e}"))?;
    let watch =
        crate::meetings::meeting_job::current_cancel().map(crate::meetings::meeting_job::NativeCancelWatch::new);
    if let Some(watch) = watch.as_ref() {
        session.set_cancel_token(&watch.token);
    }
    crate::meetings::meeting_job::check_current()?;
    // Default preset = NVIDIA's offline configuration (30.4 s lookahead), the
    // most accurate one; the recording is complete, so latency does not matter.
    let segments = session
        .run(pcm, &transcribe_cpp::DiarizeOptions::default())
        .map_err(|e| format!("diarize: {e}"))?;
    let turns = segments
        .iter()
        .filter(|s| s.speaker_id > 0 && s.t1_ms > s.t0_ms)
        .map(|s| SpeakerTurn {
            start_ms: s.t0_ms.max(0) as u64,
            end_ms: s.t1_ms.max(0) as u64,
            speaker: (s.speaker_id - 1) as usize,
        })
        .collect();
    Ok((turns, backend))
}
