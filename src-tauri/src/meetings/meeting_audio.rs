//! Playback copy of a meeting recording: one small Opus-in-WebM file.
//!
//! The raw capture is a two-channel 48 kHz 16-bit WAV (~0.7 GB per hour). It is
//! only needed while the meeting is processed (diarization, transcription,
//! voice samples); afterwards the user just listens to it. This mixes the two
//! channels to mono, levelling each so a quiet caller is as audible as the local
//! mic, and encodes 32 kbps Opus (~14 MB per hour). The levelling never lifts a
//! channel's background noise above -50 dBFS: a quiet but noisy mic boosted to
//! speech level plays mostly hiss (16 kbps also cut everything above ~4 kHz).
//!
//! The mono mix is stored as two identical channels. A mono track played on a
//! surround output (Jump Desktop's 8-channel virtual device, for one) is routed
//! to the centre speaker only, and remote-desktop streams that carry just the
//! front pair play nothing. Opus codes identical channels almost for free.
//!
//! WebM rather than Ogg: every webview Taurscribe runs in plays WebM/Opus
//! (WebKit since macOS 13 / Safari 16, WebView2, WebKitGTK); Ogg only reached
//! Safari in 2025.

use std::path::{Path, PathBuf};

pub const PLAYBACK_BITRATE: i32 = 32_000;
/// The loudest a channel's background noise may be after levelling (-50 dBFS).
const NOISE_CEILING: f32 = 0.003_16;
const OPUS_RATE: u32 = 48_000;
/// The mono mix is written twice; see the module docs.
const PLAYBACK_CHANNELS: u8 = 2;
const FRAME_MS: u64 = 20;
const CLUSTER_MS: u64 = 5_000;

/// What processing measured on the raw channels before they were discarded.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct ProcessingDiagnostics {
    pub raw_channels: u16,
    pub raw_seconds: f64,
    pub raw_bytes: u64,
    pub channel_rms: Vec<f32>,
    /// Pearson correlation of mic vs call channel (1.0 = one signal recorded twice).
    pub channel_correlation: Option<f32>,
    pub playback_path: Option<String>,
    pub playback_bytes: u64,
}

static LAST: std::sync::Mutex<Option<ProcessingDiagnostics>> = std::sync::Mutex::new(None);

/// Diagnostics of the most recently processed meeting (exposed on /api/status).
/// Tests that compress audio hold this: `last_processing_diagnostics` is global,
/// so parallel tests would read each other's results.
#[cfg(test)]
pub(crate) static COMPRESS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn last_processing_diagnostics() -> Option<ProcessingDiagnostics> {
    LAST.lock().ok().and_then(|d| d.clone())
}

/// Writes `<wav stem>.webm` next to the WAV and returns its path. The WAV is
/// left in place; the caller removes it once the new file is recorded.
pub fn compress_for_playback(wav: &Path) -> Result<PathBuf, String> {
    compress_for_playback_to(wav, &wav.with_extension("webm"))
}

/// An explicit destination lets database conversions own their output until
/// their compare-and-swap commits, without overwriting another worker's file.
pub(crate) fn compress_for_playback_to(wav: &Path, out: &Path) -> Result<PathBuf, String> {
    encode_playback(wav, out, false)
}

/// `levelled`: the channels already hold a playback copy's mix, which is
/// averaged back as it is.
fn encode_playback(wav: &Path, out: &Path, levelled: bool) -> Result<PathBuf, String> {
    let (spec, gains, channel_rms, channel_correlation, frames) = measure_wav(wav)?;

    let mut diag = ProcessingDiagnostics {
        raw_channels: spec.channels,
        raw_seconds: frames as f64 / spec.sample_rate as f64,
        raw_bytes: std::fs::metadata(wav).map(|m| m.len()).unwrap_or(0),
        channel_rms,
        channel_correlation,
        ..Default::default()
    };

    let gains = (!levelled).then_some(gains);
    let bytes = encode_wav_stream(wav, gains.as_deref(), frames, spec)?;
    let temp = out.with_extension("webm.tmp");
    if let Err(error) = std::fs::write(&temp, &bytes).and_then(|()| std::fs::rename(&temp, out)) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("write {}: {}", out.display(), error));
    }

    diag.playback_path = Some(out.to_string_lossy().to_string());
    diag.playback_bytes = bytes.len() as u64;
    if let Ok(mut last) = LAST.lock() {
        *last = Some(diag);
    }
    Ok(out.to_path_buf())
}

/// Swaps a processed meeting's raw WAV for its playback copy; returns the path to
/// store. On failure the WAV is kept so the meeting stays playable.
pub fn keep_playback_copy(wav: &Path) -> PathBuf {
    swap_for_playback(wav, compress_for_playback(wav))
}

/// [`keep_playback_copy`] for audio that came from a playback copy (a trimmed
/// meeting). Levelling it a second time made it, and its noise, louder.
pub(crate) fn keep_levelled_playback_copy(wav: &Path) -> PathBuf {
    swap_for_playback(wav, encode_playback(wav, &wav.with_extension("webm"), true))
}

fn swap_for_playback(wav: &Path, playback: Result<PathBuf, String>) -> PathBuf {
    match playback {
        Ok(webm) => {
            let _ = std::fs::remove_file(wav);
            webm
        }
        Err(e) => {
            log::warn!("[WARN] Keeping the raw meeting WAV, playback copy failed: {}", e);
            wav.to_path_buf()
        }
    }
}

fn for_each_wav_frame(
    path: &Path,
    mut visit: impl FnMut(&[f32]) -> Result<(), String>,
) -> Result<(hound::WavSpec, u64), String> {
    let mut r = hound::WavReader::open(path).map_err(|e| format!("open {}: {}", path.display(), e))?;
    let spec = r.spec();
    if spec.channels == 0 || spec.sample_rate == 0 {
        return Err("WAV has an invalid channel count or sample rate".into());
    }
    let channels = spec.channels as usize;
    let expected_samples = r.len() as u64;
    let mut frame = vec![0.0f32; channels];
    let mut samples = 0u64;
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for sample in r.samples::<f32>() {
                let value = sample.map_err(|e| format!("Read {} sample {}: {e}", path.display(), samples))?;
                if !value.is_finite() {
                    return Err(format!("Non-finite audio sample in {}", path.display()));
                }
                frame[samples as usize % channels] = value;
                samples += 1;
                if (samples as usize).is_multiple_of(channels) {
                    visit(&frame)?;
                }
            }
        }
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample.max(1) - 1)) as f32;
            for sample in r.samples::<i32>() {
                let value = sample.map_err(|e| format!("Read {} sample {}: {e}", path.display(), samples))?;
                frame[samples as usize % channels] = value as f32 / max;
                samples += 1;
                if (samples as usize).is_multiple_of(channels) {
                    visit(&frame)?;
                }
            }
        }
    }
    if samples != expected_samples || !(samples as usize).is_multiple_of(channels) {
        return Err(format!("Incomplete WAV data in {}", path.display()));
    }
    Ok((spec, samples / channels as u64))
}

/// A WAV's format, per-channel gains, per-channel RMS, optional channel
/// correlation, and frame count.
type WavMeasure = (hound::WavSpec, Vec<f32>, Vec<f32>, Option<f32>, u64);

fn measure_wav(path: &Path) -> Result<WavMeasure, String> {
    let spec = hound::WavReader::open(path).map_err(|e| e.to_string())?.spec();
    let channels = spec.channels as usize;
    if channels == 0 || spec.sample_rate == 0 {
        return Err("WAV has an invalid channel count or sample rate".into());
    }
    let mut sum = vec![0.0f64; channels];
    let mut sum_sq = vec![0.0f64; channels];
    let mut window_sq = vec![0.0f64; channels];
    let mut levels = vec![Vec::<f32>::new(); channels];
    let mut cross = 0.0f64;
    let mut window_count = 0u64;
    let frame_samples = (spec.sample_rate / 50).max(1) as u64;
    let (_, frames) = for_each_wav_frame(path, |frame| {
        for (i, &value) in frame.iter().enumerate() {
            let v = value as f64;
            sum[i] += v;
            sum_sq[i] += v * v;
            window_sq[i] += v * v;
        }
        if channels >= 2 {
            cross += frame[0] as f64 * frame[1] as f64;
        }
        window_count += 1;
        if window_count == frame_samples {
            for i in 0..channels {
                levels[i].push((window_sq[i] / window_count as f64).sqrt() as f32);
                window_sq[i] = 0.0;
            }
            window_count = 0;
        }
        Ok(())
    })?;
    if window_count > 0 {
        for i in 0..channels {
            levels[i].push((window_sq[i] / window_count as f64).sqrt() as f32);
        }
    }
    let channel_rms = sum_sq
        .iter()
        .map(|v| (v / frames.max(1) as f64).sqrt() as f32)
        .collect();
    let correlation = if channels >= 2 && frames > 0 {
        let n = frames as f64;
        let covariance = cross - sum[0] * sum[1] / n;
        let a = sum_sq[0] - sum[0] * sum[0] / n;
        let b = sum_sq[1] - sum[1] * sum[1] / n;
        Some(if a > 0.0 && b > 0.0 {
            (covariance / (a * b).sqrt()) as f32
        } else {
            0.0
        })
    } else {
        None
    };
    let gains = levels
        .iter_mut()
        .map(|channel| {
            channel.sort_by(|a, b| a.total_cmp(b));
            level_gain(channel)
        })
        .collect();
    Ok((spec, gains, channel_rms, correlation, frames))
}

/// Gain for one channel from its sorted 20 ms levels: its speech (95th
/// percentile) to a common level, but never so much that its noise floor
/// (10th percentile) goes above `NOISE_CEILING`.
fn level_gain(sorted: &[f32]) -> f32 {
    let speech = sorted
        .get(sorted.len().saturating_sub(1) * 95 / 100)
        .copied()
        .unwrap_or(0.0);
    if speech < 1e-4 {
        return 1.0;
    }
    let gain = (0.08 / speech).clamp(0.25, 12.0);
    // A call channel is digitally silent between words: no floor, full boost.
    let floor = sorted.get(sorted.len().saturating_sub(1) / 10).copied().unwrap_or(0.0);
    if floor < 1e-5 {
        gain
    } else {
        gain.min((NOISE_CEILING / floor).max(1.0))
    }
}

/// Rounds off peaks above the knee so the mix never reaches full scale
/// (Opus overshoots a little past its input, which then clips on playback).
fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.7;
    const CEILING: f32 = 0.89; // -1 dBFS
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        x.signum() * (KNEE + (CEILING - KNEE) * ((a - KNEE) / (CEILING - KNEE)).tanh())
    }
}

// ── Opus + WebM ──────────────────────────────────────────────────────────────

/// Encodes a mono signal as 48 kHz Opus with the same samples in both channels.
struct PlaybackEncoder {
    enc: opus::Encoder,
    pre_skip: u16,
    frame: usize,
    pcm: Vec<f32>,
    buf: Vec<u8>,
    packets: Vec<Vec<u8>>,
}

impl PlaybackEncoder {
    fn new() -> Result<Self, String> {
        let mut enc = opus::Encoder::new(OPUS_RATE, opus::Channels::Stereo, opus::Application::Voip)
            .map_err(|e| format!("opus encoder: {}", e))?;
        enc.set_bitrate(opus::Bitrate::Bits(PLAYBACK_BITRATE))
            .map_err(|e| format!("opus bitrate: {}", e))?;
        let pre_skip = enc.get_lookahead().unwrap_or(312).max(0) as u16;
        let frame = (OPUS_RATE as u64 * FRAME_MS / 1000) as usize;
        Ok(Self {
            enc,
            pre_skip,
            frame,
            pcm: Vec::with_capacity(frame * 2),
            buf: vec![0u8; 4000],
            packets: Vec::new(),
        })
    }

    fn push(&mut self, sample: f32) -> Result<(), String> {
        self.pcm.push(sample);
        self.pcm.push(sample);
        if self.pcm.len() == self.frame * 2 {
            let n = self
                .enc
                .encode_float(&self.pcm, &mut self.buf)
                .map_err(|e| format!("opus encode: {e}"))?;
            self.packets.push(self.buf[..n].to_vec());
            self.pcm.clear();
        }
        Ok(())
    }

    /// Pads the tail the decoder drops as `pre_skip`, flushes, and wraps in WebM.
    fn finish(mut self, duration_ms: f64) -> Result<Vec<u8>, String> {
        for _ in 0..self.pre_skip {
            self.push(0.0)?;
        }
        if !self.pcm.is_empty() {
            self.pcm.resize(self.frame * 2, 0.0);
            let n = self
                .enc
                .encode_float(&self.pcm, &mut self.buf)
                .map_err(|e| format!("opus encode: {e}"))?;
            self.packets.push(self.buf[..n].to_vec());
        }
        Ok(webm(&self.packets, self.pre_skip, duration_ms, PLAYBACK_CHANNELS))
    }
}

/// With `gains`, the channels are levelled and mixed; without, averaged.
fn encode_wav_stream(
    path: &Path,
    gains: Option<&[f32]>,
    expected_frames: u64,
    expected_spec: hound::WavSpec,
) -> Result<Vec<u8>, String> {
    let rate = expected_spec.sample_rate;
    let mut encoder = PlaybackEncoder::new()?;
    let mut emit = |sample: f32| encoder.push(sample);
    let mut source_index = 0u64;
    let mut output_index = 0u64;
    let mut previous = 0.0f32;
    let target_len = expected_frames.saturating_mul(OPUS_RATE as u64) / rate as u64;
    let (observed_spec, observed_frames) = for_each_wav_frame(path, |channels| {
        let mixed = match gains {
            Some(gains) => soft_limit(channels.iter().zip(gains).map(|(v, gain)| v * gain).sum()),
            None => channels.iter().sum::<f32>() / channels.len() as f32,
        };
        if source_index == 0 {
            if target_len > 0 {
                emit(mixed)?;
                output_index = 1;
            }
        } else {
            while output_index < target_len
                && (output_index as f64 * rate as f64 / OPUS_RATE as f64) <= source_index as f64
            {
                let pos = output_index as f64 * rate as f64 / OPUS_RATE as f64;
                let t = (pos - (source_index - 1) as f64) as f32;
                emit(previous + (mixed - previous) * t)?;
                output_index += 1;
            }
        }
        previous = mixed;
        source_index += 1;
        Ok(())
    })?;
    if observed_frames != expected_frames
        || observed_spec.sample_rate != rate
        || observed_spec.channels != expected_spec.channels
    {
        return Err(format!("WAV changed during conversion: {}", path.display()));
    }
    while output_index < target_len {
        emit(previous)?;
        output_index += 1;
    }
    encoder.finish(target_len as f64 * 1000.0 / OPUS_RATE as f64)
}

// ── Mono → stereo upgrade of existing playback copies ───────────────────────

/// Playback copies carry one mix in both channels. Code that re-reads them
/// must not take the pair for a microphone and a caller track, so a stereo
/// signal whose channels match within lossy-coding noise comes back as mono.
/// A real two-track capture (different mic and caller audio) is returned as is.
pub fn collapse_duplicated_stereo(samples: Vec<f32>, channels: u32) -> (Vec<f32>, u32) {
    if channels != 2 || samples.is_empty() {
        return (samples, channels);
    }
    let (mut energy, mut diff) = (0f64, 0f64);
    for f in samples.chunks_exact(2) {
        energy += (f[0] as f64).powi(2) + (f[1] as f64).powi(2);
        diff += ((f[0] - f[1]) as f64).powi(2);
    }
    // Identical-channel Opus decodes within ~0.1% here; distinct tracks are far apart.
    if diff > energy * 1e-4 {
        return (samples, channels);
    }
    (samples.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5).collect(), 1)
}

/// What `read_webm_opus` found in a single-track Opus WebM.
struct OpusWebm<'a> {
    channels: u8,
    pre_skip: u16,
    duration_ms: Option<f64>,
    packets: Vec<&'a [u8]>,
}

fn read_vint(b: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || b.len() < len {
        return None;
    }
    let mut v = if keep_marker {
        first as u64
    } else {
        (first as u64) & (0xFF >> len)
    };
    for &x in &b[1..len] {
        v = (v << 8) | x as u64;
    }
    Some((v, len))
}

/// Walks the EBML elements Taurscribe writes. Returns None for anything it
/// does not fully understand (several tracks, laced blocks, another codec), so
/// such files are left untouched.
fn read_webm_opus(bytes: &[u8]) -> Option<OpusWebm<'_>> {
    const MASTERS: [u64; 6] = [0x18538067, 0x1549A966, 0x1654AE6B, 0xAE, 0x1F43B675, 0xA0];
    let mut found = OpusWebm {
        channels: 0,
        pre_skip: 0,
        duration_ms: None,
        packets: Vec::new(),
    };
    let (mut tracks, mut codec_ok, mut scale) = (0, false, 1_000_000u64);
    let mut duration = None;
    let mut stack: Vec<usize> = vec![bytes.len()];
    let mut pos = 0usize;
    while pos < bytes.len() {
        while stack.last().is_some_and(|&end| pos >= end) {
            stack.pop();
        }
        let end_parent = *stack.last().unwrap_or(&bytes.len());
        let (id, id_len) = read_vint(&bytes[pos..], true)?;
        let (size, size_len) = read_vint(&bytes[pos + id_len..], false)?;
        let body = pos + id_len + size_len;
        let unknown = size == (1u64 << (7 * size_len)) - 1;
        let end = if unknown {
            end_parent
        } else {
            body.checked_add(size as usize)?.min(end_parent)
        };
        if end > bytes.len() || body > end {
            return None;
        }
        let data = &bytes[body..end];
        if MASTERS.contains(&id) {
            if id == 0xAE {
                tracks += 1;
            }
            stack.push(end);
            pos = body;
            continue;
        }
        match id {
            0x86 => codec_ok = data == b"A_OPUS",
            0x2AD7B1 => scale = data.iter().fold(0u64, |v, &x| (v << 8) | x as u64),
            0x4489 => {
                duration = match data.len() {
                    4 => Some(f32::from_be_bytes(data.try_into().ok()?) as f64),
                    8 => Some(f64::from_be_bytes(data.try_into().ok()?)),
                    _ => None,
                }
            }
            0x63A2 => {
                if data.len() < 19 || &data[..8] != b"OpusHead" || data[18] != 0 {
                    return None;
                }
                found.channels = data[9];
                found.pre_skip = u16::from_le_bytes([data[10], data[11]]);
            }
            0xA3 | 0xA1 => {
                let (_, track_len) = read_vint(data, false)?;
                let flags = *data.get(track_len + 2)?;
                if flags & 0x06 != 0 {
                    return None; // laced
                }
                found.packets.push(&data[track_len + 3..]);
            }
            _ => {}
        }
        pos = end;
    }
    found.duration_ms = duration.map(|d| d * scale as f64 / 1_000_000.0);
    (tracks == 1 && codec_ok && found.channels > 0).then_some(found)
}

/// Re-encodes a mono playback copy as two identical channels, replacing the
/// file at the same path. Returns false when the file is already stereo or not
/// a WebM this code wrote.
pub fn upgrade_mono_playback(path: &Path) -> Result<bool, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {}", path.display(), e))?;
    let Some(src) = read_webm_opus(&bytes) else {
        return Ok(false);
    };
    if src.channels != 1 || src.packets.is_empty() {
        return Ok(false);
    }
    let mut dec = opus::Decoder::new(OPUS_RATE, opus::Channels::Mono).map_err(|e| format!("opus decoder: {e}"))?;
    let mut out = vec![0f32; 5760];
    let mut encoder = PlaybackEncoder::new()?;
    let mut skip = src.pre_skip as usize;
    let mut decoded = 0u64;
    for packet in &src.packets {
        let n = dec
            .decode_float(packet, &mut out, false)
            .map_err(|e| format!("opus decode: {e}"))?;
        for &sample in &out[..n] {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            encoder.push(sample)?;
            decoded += 1;
        }
    }
    let duration_ms = src.duration_ms.unwrap_or(decoded as f64 * 1000.0 / OPUS_RATE as f64);
    let webm = encoder.finish(duration_ms)?;
    let temp = path.with_extension(format!("{:032x}.stereo.tmp", rand::random::<u128>()));
    if let Err(error) = std::fs::write(&temp, &webm).and_then(|()| std::fs::rename(&temp, path)) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("replace {}: {}", path.display(), error));
    }
    Ok(true)
}

/// EBML variable-length size.
fn vint_size(n: u64) -> Vec<u8> {
    for len in 1..=8u32 {
        if n < (1u64 << (7 * len)) - 1 {
            let mut v = n | (1u64 << (7 * len));
            let mut out = vec![0u8; len as usize];
            for i in (0..len as usize).rev() {
                out[i] = (v & 0xFF) as u8;
                v >>= 8;
            }
            return out;
        }
    }
    unreachable!("EBML size too large")
}

fn id_bytes(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().position(|&x| x != 0).unwrap_or(3);
    b[skip..].to_vec()
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend(vint_size(body.len() as u64));
    out.extend_from_slice(body);
    out
}

fn uint(id: u32, v: u64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let skip = b.iter().position(|&x| x != 0).unwrap_or(7);
    el(id, &b[skip..])
}

/// Fixed 8-byte unsigned: keeps an element's size independent of its value.
fn uint8(id: u32, v: u64) -> Vec<u8> {
    el(id, &v.to_be_bytes())
}

fn float(id: u32, v: f64) -> Vec<u8> {
    el(id, &v.to_be_bytes())
}

fn string(id: u32, s: &str) -> Vec<u8> {
    el(id, s.as_bytes())
}

fn opus_head(pre_skip: u16, channels: u8) -> Vec<u8> {
    let mut h = b"OpusHead".to_vec();
    h.push(1); // version
    h.push(channels);
    h.extend(pre_skip.to_le_bytes());
    h.extend(OPUS_RATE.to_le_bytes());
    h.extend(0i16.to_le_bytes()); // output gain
    h.push(0); // mapping family
    h
}

fn webm(packets: &[Vec<u8>], pre_skip: u16, duration_ms: f64, channels: u8) -> Vec<u8> {
    let ebml_header = el(
        0x1A45DFA3,
        &[
            uint(0x4286, 1),
            uint(0x42F7, 1),
            uint(0x42F2, 4),
            uint(0x42F3, 8),
            string(0x4282, "webm"),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ]
        .concat(),
    );

    let info = el(
        0x1549A966,
        &[
            uint(0x2AD7B1, 1_000_000), // TimecodeScale: 1 ms
            float(0x4489, duration_ms),
            string(0x4D80, "Taurscribe"),
            string(0x5741, "Taurscribe"),
        ]
        .concat(),
    );

    let tracks = el(
        0x1654AE6B,
        &el(
            0xAE,
            &[
                uint(0xD7, 1),
                uint(0x73C5, 1),
                uint(0x83, 2), // audio
                string(0x86, "A_OPUS"),
                el(0x63A2, &opus_head(pre_skip, channels)),
                uint(0x56AA, pre_skip as u64 * 1_000_000_000 / OPUS_RATE as u64), // CodecDelay (ns)
                uint(0x56BB, 80_000_000),                                         // SeekPreRoll (ns)
                el(
                    0xE1,
                    &[float(0xB5, OPUS_RATE as f64), uint(0x9F, channels as u64)].concat(),
                ),
            ]
            .concat(),
        ),
    );

    // Clusters of CLUSTER_MS, each opening with a keyframe-flagged block.
    let per_cluster = (CLUSTER_MS / FRAME_MS) as usize;
    let clusters: Vec<(u64, Vec<u8>)> = packets
        .chunks(per_cluster)
        .enumerate()
        .map(|(ci, chunk)| {
            let t0 = ci as u64 * CLUSTER_MS;
            let mut body = uint(0xE7, t0);
            for (i, p) in chunk.iter().enumerate() {
                let rel = (i as u64 * FRAME_MS) as i16;
                let mut block = vec![0x81]; // track 1
                block.extend(rel.to_be_bytes());
                block.push(0x80); // keyframe (every Opus packet is independently decodable)
                block.extend_from_slice(p);
                body.extend(el(0xA3, &block));
            }
            (t0, el(0x1F43B675, &body))
        })
        .collect();

    // Cues sit before the clusters so a player can seek without scanning; their
    // positions use fixed-width numbers, so the cues' size is known up front.
    let cue_point = |t: u64, pos: u64| {
        el(
            0xBB,
            &[uint8(0xB3, t), el(0xB7, &[uint(0xF7, 1), uint8(0xF1, pos)].concat())].concat(),
        )
    };
    let cues_len = el(
        0x1C53BB6B,
        &clusters
            .iter()
            .map(|(t, _)| cue_point(*t, 0))
            .collect::<Vec<_>>()
            .concat(),
    )
    .len();
    let mut pos = (info.len() + tracks.len() + cues_len) as u64;
    let mut points = Vec::new();
    for (t, c) in &clusters {
        points.push(cue_point(*t, pos));
        pos += c.len() as u64;
    }
    let cues = el(0x1C53BB6B, &points.concat());
    debug_assert_eq!(cues.len(), cues_len);

    let mut segment_body = Vec::with_capacity(pos as usize + 64);
    segment_body.extend(info);
    segment_body.extend(tracks);
    segment_body.extend(cues);
    for (_, c) in clusters {
        segment_body.extend(c);
    }
    let mut out = ebml_header;
    out.extend(el(0x18538067, &segment_body));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ts_audio_{label}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn non_finite_audio_keeps_raw_and_existing_playback_without_temp_files() {
        let dir = scratch("nonfinite");
        for (i, invalid) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY].into_iter().enumerate() {
            let wav = dir.join(format!("invalid-{i}.wav"));
            let mut w = hound::WavWriter::create(
                &wav,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 48000,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .unwrap();
            w.write_sample(0.1f32).unwrap();
            w.write_sample(invalid).unwrap();
            w.finalize().unwrap();
            let original = std::fs::read(&wav).unwrap();
            std::fs::write(wav.with_extension("webm"), b"previous playback").unwrap();
            assert!(compress_for_playback(&wav).unwrap_err().contains("Non-finite"));
            assert_eq!(keep_playback_copy(&wav), wav);
            assert_eq!(std::fs::read(&wav).unwrap(), original);
            assert_eq!(std::fs::read(wav.with_extension("webm")).unwrap(), b"previous playback");
            assert!(!wav.with_extension("webm.tmp").exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_playback_commit_removes_temp_and_keeps_raw_pcm() {
        let dir = scratch("commit_failure");
        let wav = dir.join("recording.wav");
        let mut w = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..960 {
            w.write_sample(100i16).unwrap();
        }
        w.finalize().unwrap();
        let original = std::fs::read(&wav).unwrap();
        // A directory at the output path forces rename to fail on every platform.
        std::fs::create_dir(wav.with_extension("webm")).unwrap();
        assert_eq!(keep_playback_copy(&wav), wav);
        assert_eq!(std::fs::read(&wav).unwrap(), original);
        assert!(!wav.with_extension("webm.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn integer_wav_normalization_preserves_channel_order_across_bit_depths() {
        let dir = scratch("integer_frames");
        for bits in [8, 16, 24, 32] {
            let wav = dir.join(format!("{bits}.wav"));
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 16000,
                bits_per_sample: bits,
                sample_format: hound::SampleFormat::Int,
            };
            let quarter = (1i64 << (bits - 3)) as i32;
            let mut w = hound::WavWriter::create(&wav, spec).unwrap();
            for sample in [quarter, -quarter, 0, quarter * 2] {
                w.write_sample(sample).unwrap();
            }
            w.finalize().unwrap();
            let mut actual = Vec::new();
            let (found, frames) = for_each_wav_frame(&wav, |f| {
                actual.push(f.to_vec());
                Ok(())
            })
            .unwrap();
            assert_eq!(found, spec);
            assert_eq!(frames, 2);
            assert_eq!(actual, vec![vec![0.25, -0.25], vec![0.0, 0.5]]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_vint_sizes() {
        assert_eq!(vint_size(0), vec![0x80]);
        assert_eq!(vint_size(126), vec![0xFE]);
        assert_eq!(vint_size(127), vec![0x40, 0x7F]);
        assert_eq!(vint_size(1000), vec![0x43, 0xE8]);
    }

    #[test]
    fn test_playback_levels_quiet_caller() {
        let dir = std::env::temp_dir().join(format!("taurscribe_playback_levels_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("levels.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..48_000 * 10 {
            let tone = (i as f32 * 220.0 * std::f32::consts::TAU / 48_000.0).sin();
            writer
                .write_sample(if i < 48_000 * 5 { 0.3 * tone } else { 0.0 })
                .unwrap();
            // A quiet caller in half-second bursts over a faint (-70 dBFS) floor.
            let burst = (i / 24_000) % 2 == 0;
            let floor = 0.0003 * ((i as u64 * 7919 % 1000) as f32 / 500.0 - 1.0);
            writer
                .write_sample(if i >= 48_000 * 5 {
                    if burst {
                        0.01 * tone
                    } else {
                        floor
                    }
                } else {
                    0.0
                })
                .unwrap();
        }
        writer.finalize().unwrap();
        let webm = compress_for_playback(&wav).unwrap();
        if let Ok(decoded) = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&webm)
            .args(["-f", "f32le", "-ac", "1", "-ar", "48000", "pipe:1"])
            .output()
        {
            assert!(
                decoded.status.success(),
                "ffmpeg: {}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            let samples: Vec<f32> = decoded
                .stdout
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()))
                .collect();
            let rms = |region: &[f32]| (region.iter().map(|v| v * v).sum::<f32>() / region.len() as f32).sqrt();
            let mic = rms(&samples[48_000..48_000 * 4]);
            // One of the caller's bursts (6.0 to 6.5 s).
            let caller = rms(&samples[48_000 * 6 + 2_400..48_000 * 6 + 21_600]);
            assert!(
                (caller / mic) > 0.7 && (caller / mic) < 1.4,
                "caller {caller} vs mic {mic}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn levelling_does_not_lift_a_noisy_mic_into_hiss() {
        // Clean quiet channel: speech at -40 dBFS, silence between.
        let mut clean: Vec<f32> = (0..100).map(|i| if i % 2 == 0 { 0.01 } else { 0.0 }).collect();
        clean.sort_by(|a, b| a.total_cmp(b));
        assert!((level_gain(&clean) - 8.0).abs() < 0.01);
        // Same speech, but hiss at -45 dBFS between words: boosting it 8x would
        // put the hiss at -27 dBFS. It may not rise above -50 dBFS, so no boost.
        let mut noisy: Vec<f32> = (0..100).map(|i| if i % 2 == 0 { 0.01 } else { 0.0056 }).collect();
        noisy.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(level_gain(&noisy), 1.0);
        // A loud channel is still turned down whatever its noise.
        let mut loud: Vec<f32> = (0..100).map(|i| if i % 2 == 0 { 0.32 } else { 0.01 }).collect();
        loud.sort_by(|a, b| a.total_cmp(b));
        assert!((level_gain(&loud) - 0.25).abs() < 0.01);
        // The limiter stays below -1 dBFS however hot the mix.
        assert!(soft_limit(3.0) <= 0.89 && soft_limit(-3.0) >= -0.89);
        assert_eq!(soft_limit(0.5), 0.5);
    }

    #[test]
    fn test_compress_writes_small_webm() {
        let _serial = COMPRESS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("taurscribe_meeting_audio_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("meeting_test.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..48_000 * 10 {
            let t = i as f32 / 48_000.0;
            w.write_sample(0.2 * (t * 220.0 * std::f32::consts::TAU).sin()).unwrap();
            w.write_sample(0.02 * (t * 330.0 * std::f32::consts::TAU).sin())
                .unwrap();
        }
        w.finalize().unwrap();

        let out = compress_for_playback(&wav).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[..4], &[0x1A, 0x45, 0xDF, 0xA3]);
        assert!(bytes.windows(6).any(|w| w == b"A_OPUS"));
        if let Ok(probe) = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name",
                "-show_entries",
                "format=duration",
                "-of",
                "json",
            ])
            .arg(&out)
            .output()
        {
            assert!(
                probe.status.success(),
                "ffprobe: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            let metadata: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
            assert_eq!(metadata["streams"][0]["codec_name"], "opus");
            let duration: f64 = metadata["format"]["duration"].as_str().unwrap().parse().unwrap();
            assert!((duration - 10.0).abs() < 0.05, "duration {duration}");
        }
        let parsed = read_webm_opus(&bytes).expect("own WebM parses");
        assert_eq!(
            parsed.channels, 2,
            "playback copies must be stereo for surround outputs"
        );
        let raw = std::fs::metadata(&wav).unwrap().len();
        assert!(
            bytes.len() < 60_000 && (raw as usize) > bytes.len() * 50,
            "{} bytes from {}",
            bytes.len(),
            raw
        );
        let d = last_processing_diagnostics().unwrap();
        assert_eq!(d.raw_channels, 2);
        assert!((d.raw_seconds - 10.0).abs() < 0.01);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_wav_never_replaces_the_source() {
        let dir = std::env::temp_dir().join(format!("taurscribe_truncated_wav_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("truncated.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for _ in 0..960 {
            writer.write_sample(0.2f32).unwrap();
            writer.write_sample(0.1f32).unwrap();
        }
        writer.finalize().unwrap();
        let size = std::fs::metadata(&wav).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&wav)
            .unwrap()
            .set_len(size - 16)
            .unwrap();
        assert!(compress_for_playback(&wav).is_err());
        assert!(wav.exists());
        assert!(!wav.with_extension("webm").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A playback copy as builds before stereo wrote it: one Opus channel.
    fn legacy_mono_webm(samples: &[f32]) -> Vec<u8> {
        let mut enc = opus::Encoder::new(OPUS_RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
        enc.set_bitrate(opus::Bitrate::Bits(PLAYBACK_BITRATE)).unwrap();
        let pre_skip = enc.get_lookahead().unwrap() as u16;
        let frame = (OPUS_RATE as u64 * FRAME_MS / 1000) as usize;
        let mut padded = samples.to_vec();
        padded.extend(std::iter::repeat_n(0.0, pre_skip as usize));
        padded.resize(padded.len().div_ceil(frame) * frame, 0.0);
        let mut buf = vec![0u8; 4000];
        let packets: Vec<Vec<u8>> = padded
            .chunks(frame)
            .map(|c| {
                let n = enc.encode_float(c, &mut buf).unwrap();
                buf[..n].to_vec()
            })
            .collect();
        webm(&packets, pre_skip, samples.len() as f64 * 1000.0 / OPUS_RATE as f64, 1)
    }

    /// Decodes a playback WebM to (left, right), dropping `pre_skip`.
    fn decode_both(bytes: &[u8]) -> (u8, Vec<f32>, Vec<f32>, f64) {
        let w = read_webm_opus(bytes).expect("parses");
        let mut dec = opus::Decoder::new(OPUS_RATE, opus::Channels::Stereo).unwrap();
        let mut out = vec![0f32; 5760 * 2];
        let (mut l, mut r) = (Vec::new(), Vec::new());
        for p in &w.packets {
            let n = dec.decode_float(p, &mut out, false).unwrap();
            for f in out[..n * 2].chunks(2) {
                l.push(f[0]);
                r.push(f[1]);
            }
        }
        let skip = w.pre_skip as usize;
        (
            w.channels,
            l[skip..].to_vec(),
            r[skip..].to_vec(),
            w.duration_ms.unwrap(),
        )
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn mono_playback_copy_is_upgraded_to_identical_stereo_in_place() {
        let dir = scratch("upgrade_mono");
        let path = dir.join("meeting.webm");
        let tone: Vec<f32> = (0..OPUS_RATE * 3)
            .map(|i| 0.3 * (i as f32 / OPUS_RATE as f32 * 300.0 * std::f32::consts::TAU).sin())
            .collect();
        std::fs::write(&path, legacy_mono_webm(&tone)).unwrap();
        let (ch, before, _, dur_before) = decode_both(&std::fs::read(&path).unwrap());
        assert_eq!(ch, 1);

        assert!(upgrade_mono_playback(&path).unwrap());
        let (ch, left, right, dur_after) = decode_both(&std::fs::read(&path).unwrap());
        assert_eq!(ch, 2);
        assert!((dur_after - dur_before).abs() < 1.0, "{dur_before} -> {dur_after}");
        assert!(
            (rms(&left) - rms(&before)).abs() < 0.03,
            "level {} vs {}",
            rms(&left),
            rms(&before)
        );
        let diff: Vec<f32> = left.iter().zip(&right).map(|(a, b)| a - b).collect();
        assert!(rms(&diff) < 0.02 * rms(&left), "channels differ: {}", rms(&diff));
        assert!(
            left.len() >= tone.len() && left.len() < tone.len() + 2 * 960,
            "{} samples for {}",
            left.len(),
            tone.len()
        );

        // Already stereo: left alone, no stray temp files.
        let upgraded = std::fs::read(&path).unwrap();
        assert!(!upgrade_mono_playback(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), upgraded);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upgrade_leaves_files_it_does_not_understand() {
        let dir = scratch("upgrade_foreign");
        let path = dir.join("other.webm");
        std::fs::write(&path, b"not a webm at all").unwrap();
        assert!(!upgrade_mono_playback(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"not a webm at all");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicated_stereo_collapses_but_two_tracks_do_not() {
        let mono: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.05).sin() * 0.4).collect();
        let dup: Vec<f32> = mono.iter().flat_map(|&v| [v, v + v * 1e-3]).collect();
        let (out, ch) = collapse_duplicated_stereo(dup, 2);
        assert_eq!((ch, out.len()), (1, mono.len()));
        let call: Vec<f32> = mono
            .iter()
            .enumerate()
            .flat_map(|(i, &v)| [v, (i as f32 * 0.13).cos() * 0.2])
            .collect();
        let (out, ch) = collapse_duplicated_stereo(call.clone(), 2);
        assert_eq!((ch, out), (2, call));
    }
}
