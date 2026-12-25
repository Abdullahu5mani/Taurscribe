//! The app's short cues (recording started, pasted, error), played here
//! instead of in the WebView. A WebView `<audio>.play()` first asks macOS for
//! an audio session over a synchronous call; when the system audio service
//! (coreaudiod) hangs, that call never returns and the whole window freezes,
//! even dragging it. Here only the sound thread waits, and further cues are
//! dropped until it's free.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const REC_START: &[u8] = include_bytes!("../../../src/assets/sounds/recStart.wav");
const PASTE: &[u8] = include_bytes!("../../../src/assets/sounds/paste.wav");
const ERROR: &[u8] = include_bytes!("../../../src/assets/sounds/error.wav");

/// How long an output may take to start: a busy computer, or Bluetooth
/// headphones waking up, can need more than a second.
const START_WAIT: Duration = Duration::from_millis(1500);
/// How long `play_ui_sound` waits for a cue, which is longer than any cue takes.
const GIVE_UP: Duration = Duration::from_secs(4);

struct Cue {
    samples: &'static [f32],
    channels: usize,
    rate: u32,
    volume: f32,
    done: SyncSender<()>,
}

/// One decoded cue: interleaved samples, channels, rate.
pub(crate) fn decode(bytes: &[u8]) -> Result<(Vec<f32>, usize, u32), String> {
    let mut reader = hound::WavReader::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let spec = reader.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample.max(1) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / max))
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?
        }
    };
    Ok((samples, spec.channels.max(1) as usize, spec.sample_rate.max(1)))
}

/// Interleaved samples, channel count, sample rate.
type Decoded = (Vec<f32>, usize, u32);

fn cue(name: &str) -> Option<&'static Decoded> {
    static DECODED: OnceLock<[Option<Decoded>; 3]> = OnceLock::new();
    let all = DECODED.get_or_init(|| [decode(REC_START).ok(), decode(PASTE).ok(), decode(ERROR).ok()]);
    match name {
        "start" => all[0].as_ref(),
        "paste" => all[1].as_ref(),
        "error" => all[2].as_ref(),
        _ => None,
    }
}

/// The sample for output frame `frame`, channel `ch`, of a cue at another
/// rate and channel count (nearest source frame; these cues are short clicks).
pub(crate) fn sample_at(
    samples: &[f32],
    channels: usize,
    rate: u32,
    out_rate: u32,
    frame: usize,
    ch: usize,
) -> Option<f32> {
    let src = (frame as u64 * rate as u64 / out_rate.max(1) as u64) as usize;
    let base = src.checked_mul(channels)?;
    if base + channels > samples.len() {
        return None;
    }
    Some(samples[base + ch.min(channels - 1)])
}

fn play(cue: Cue) -> Result<(), String> {
    let device = cpal::default_host().default_output_device().ok_or("No sound output")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let out_channels = config.channels() as usize;
    let out_rate = config.sample_rate().0;
    let frames = cue.samples.len() / cue.channels * out_rate as usize / cue.rate as usize;
    let (finished, wait) = sync_channel::<()>(1);
    let mut frame = 0usize;
    let Cue {
        samples,
        channels,
        rate,
        volume,
        ..
    } = cue;
    let stream = build_output_stream_from_f32(&device, &config.config(), config.sample_format(), move |out| {
        for chunk in out.chunks_mut(out_channels) {
            for (ch, slot) in chunk.iter_mut().enumerate() {
                *slot = sample_at(samples, channels, rate, out_rate, frame, ch).unwrap_or(0.0) * volume;
            }
            frame += 1;
            if frame == frames {
                let _ = finished.try_send(());
            }
        }
    })?;
    stream.play().map_err(|e| e.to_string())?;
    let length = Duration::from_millis(frames as u64 * 1000 / out_rate.max(1) as u64);
    if wait.recv_timeout(START_WAIT + length).is_err() {
        return Err("the sound output didn't start in time".into());
    }
    // Let the device drain its last buffer.
    std::thread::sleep(Duration::from_millis(60));
    Ok(())
}

/// Opens an output stream in the device's own sample format, filled as f32.
/// Asking for f32 from an output whose configuration is integer-only fails.
fn build_output_stream_from_f32<F>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    mut fill: F,
) -> Result<cpal::Stream, String>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    use cpal::SampleFormat as S;
    let stream = match format {
        S::F32 => device.build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| fill(out),
            |e| log::warn!("[SOUND] Output error: {e}"),
            None,
        ),
        S::F64 => build_converted_output::<f64, _>(device, config, fill),
        S::I8 => build_converted_output::<i8, _>(device, config, fill),
        S::I16 => build_converted_output::<i16, _>(device, config, fill),
        S::I32 => build_converted_output::<i32, _>(device, config, fill),
        S::I64 => build_converted_output::<i64, _>(device, config, fill),
        S::U8 => build_converted_output::<u8, _>(device, config, fill),
        S::U16 => build_converted_output::<u16, _>(device, config, fill),
        S::U32 => build_converted_output::<u32, _>(device, config, fill),
        S::U64 => build_converted_output::<u64, _>(device, config, fill),
        other => return Err(format!("Unsupported output sample format {other:?}")),
    };
    stream.map_err(|e| e.to_string())
}

fn build_converted_output<T, F>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut fill: F,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let mut buf: Vec<f32> = Vec::new();
    device.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            buf.clear();
            buf.resize(out.len(), 0.0);
            fill(&mut buf);
            convert_from_f32(&buf, out);
        },
        |e| log::warn!("[SOUND] Output error: {e}"),
        None,
    )
}

fn convert_from_f32<T: cpal::FromSample<f32>>(src: &[f32], out: &mut [T]) {
    for (slot, &sample) in out.iter_mut().zip(src) {
        *slot = T::from_sample_(sample);
    }
}

fn queue() -> &'static Mutex<SyncSender<Cue>> {
    static QUEUE: OnceLock<Mutex<SyncSender<Cue>>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        // Room for one waiting cue: while the thread is stuck, more are dropped.
        let (tx, rx): (SyncSender<Cue>, Receiver<Cue>) = sync_channel(1);
        std::thread::Builder::new()
            .name("ui-sounds".into())
            .spawn(move || {
                for cue in rx {
                    let done = cue.done.clone();
                    if let Err(e) = play(cue) {
                        log::warn!("[SOUND] Couldn't play a cue: {e}");
                    }
                    let _ = done.try_send(());
                }
            })
            .ok();
        Mutex::new(tx)
    })
}

/// Plays a cue ("start", "paste" or "error") and returns once it has played,
/// or after `GIVE_UP` at most, so a stuck audio system never holds anyone up.
#[tauri::command]
pub async fn play_ui_sound(name: String, volume: f32) -> Result<(), String> {
    let Some((samples, channels, rate)) = cue(&name) else {
        return Err(format!("No such sound: {name}"));
    };
    let volume = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.7
    };
    let (done, finished) = sync_channel(1);
    let sent = queue().lock().map_err(|e| e.to_string())?.try_send(Cue {
        samples,
        channels: *channels,
        rate: *rate,
        volume,
        done,
    });
    if sent.is_err() {
        log::warn!("[SOUND] Skipped the {name} cue: the sound output is still busy with earlier ones");
        return Ok(());
    }
    let played = tauri::async_runtime::spawn_blocking(move || finished.recv_timeout(GIVE_UP)).await;
    if !matches!(played, Ok(Ok(()))) {
        log::warn!("[SOUND] The audio system didn't respond within {GIVE_UP:?}; the window carries on without the cue");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cue_decodes() {
        for name in ["start", "paste", "error"] {
            let (samples, channels, rate) = cue(name).expect(name);
            assert!(!samples.is_empty() && *channels >= 1 && *rate > 0, "{name}");
        }
        assert!(cue("nope").is_none());
    }

    #[test]
    fn a_cue_maps_onto_any_output_rate_and_channel_count() {
        // Stereo at 48 kHz: left 0.1, right 0.2 in every frame.
        let samples: Vec<f32> = (0..96).map(|i| if i % 2 == 0 { 0.1 } else { 0.2 }).collect();
        assert_eq!(sample_at(&samples, 2, 48_000, 48_000, 0, 1), Some(0.2));
        // A mono output takes the first channel; a 6-channel one repeats the last.
        assert_eq!(sample_at(&samples, 2, 48_000, 44_100, 10, 0), Some(0.1));
        assert_eq!(sample_at(&samples, 2, 48_000, 48_000, 3, 5), Some(0.2));
        // Past the end: silence.
        assert_eq!(sample_at(&samples, 2, 48_000, 48_000, 48, 0), None);
    }

    #[test]
    fn the_wait_for_a_cue_outlasts_a_slow_start() {
        for name in ["start", "paste", "error"] {
            let (samples, channels, rate) = cue(name).unwrap();
            let length = Duration::from_secs_f64((samples.len() / channels) as f64 / *rate as f64);
            assert!(START_WAIT + length < GIVE_UP, "{name}");
        }
    }

    /// Plays the paste cue silently on this computer's output.
    #[test]
    #[ignore = "Requires a sound output"]
    fn cues_play_on_the_real_output() {
        for _ in 0..20 {
            let (samples, channels, rate) = cue("paste").unwrap();
            let (done, _wait) = sync_channel(1);
            let began = std::time::Instant::now();
            let played = play(Cue {
                samples,
                channels: *channels,
                rate: *rate,
                volume: 0.0,
                done,
            });
            println!("CUE {:?} {played:?}", began.elapsed());
            assert!(played.is_ok());
        }
    }

    #[test]
    fn integer_only_outputs_get_converted_samples() {
        let mut i16s = [0i16; 3];
        convert_from_f32(&[1.0, 0.0, -1.0], &mut i16s);
        assert_eq!(i16s, [i16::MAX, 0, i16::MIN]);
        let mut u16s = [0u16; 2];
        convert_from_f32(&[0.0, 1.0], &mut u16s);
        assert_eq!(u16s[0], 32768, "silence is the midpoint");
        assert!(u16s[1] > 65_000);
    }
}
