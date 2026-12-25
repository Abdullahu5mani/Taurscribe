//! Where live transcription cuts the incoming audio. Granite and Cohere get
//! pieces that end at a pause in speech. Models lose words from pieces cut out
//! of continuous speech and do best on pieces that start and end quietly
//! (measured November 2026 on LibriSpeech recordings: Granite 3.1% word errors
//! with these rules against 3.4% with fixed 6 s pieces; Parakeet, which Cohere
//! replaced, 7.9% against 45%).

/// A piece is at least this long before a pause may end it.
pub const MIN_PIECE_SECS: usize = 3;
/// A piece without a pause ends here, at its quietest moment.
pub const MAX_PIECE_SECS: usize = 20;
/// A pause is this many quiet 20 ms frames in a row (240 ms).
const PAUSE_FRAMES: usize = 12;

/// Where the next live piece ends in `buffer` (sampled at `rate`), or `None`
/// to wait for more audio. The cut falls in the middle of the first pause
/// after `MIN_PIECE_SECS`; with no pause by `MAX_PIECE_SECS`, at the quietest
/// 20 ms of the last second before it.
pub fn piece_end(buffer: &[f32], rate: u32) -> Option<usize> {
    let frame = (rate as usize / 50).max(1);
    let min = MIN_PIECE_SECS * rate as usize;
    let max = MAX_PIECE_SECS * rate as usize;
    if buffer.len() < min {
        return None;
    }
    let rms: Vec<f32> = buffer[..buffer.len().min(max)]
        .chunks_exact(frame)
        .map(|f| (f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).sqrt())
        .collect();
    let threshold = quiet_threshold(&rms);
    let mut quiet = 0;
    for (i, &level) in rms.iter().enumerate() {
        quiet = if level < threshold { quiet + 1 } else { 0 };
        let end = (i + 1) * frame;
        if quiet >= PAUSE_FRAMES && end >= min {
            return Some(end - quiet * frame / 2);
        }
    }
    (buffer.len() >= max).then(|| quietest_before(buffer, max, rate))
}

/// Quiet relative to this audio: well above its noise floor, well below its
/// loud speech (the rule `diarization::adaptive_speech_threshold` uses), and
/// never above a quarter of the loud speech, so steady talk has no pause.
fn quiet_threshold(rms: &[f32]) -> f32 {
    let mut sorted = rms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f32| sorted[((sorted.len() - 1) as f32 * p) as usize];
    (pct(0.2) * 4.0).max(pct(0.95) * 0.08).min(pct(0.95) * 0.25).max(1e-4)
}

/// The quietest 20 ms in the second before `end`.
fn quietest_before(buffer: &[f32], end: usize, rate: u32) -> usize {
    let window = (rate as usize / 50).max(1);
    let mut best = (f32::INFINITY, end);
    let mut at = end.saturating_sub(rate as usize);
    while at + window <= end {
        let energy: f32 = buffer[at..at + window].iter().map(|s| s * s).sum();
        if energy < best.0 {
            best = (energy, at + window / 2);
        }
        at += window / 2;
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(secs: f32) -> Vec<f32> {
        (0..(secs * 16_000.0) as usize)
            .map(|i| ((i % 40) as f32 - 20.0) / 80.0)
            .collect()
    }

    #[test]
    fn a_piece_ends_in_the_first_pause_after_three_seconds() {
        let mut audio = speech(1.0);
        audio.extend(vec![0.0; 8000]); // a pause before 3 s does not end it
        audio.extend(speech(3.0));
        let pause_at = audio.len();
        audio.extend(vec![0.0; 8000]);
        audio.extend(speech(2.0));
        let end = piece_end(&audio, 16_000).expect("a pause after 3 s");
        assert!(
            end > pause_at && end < pause_at + 8000,
            "cut at {end}, pause from {pause_at}"
        );
    }

    #[test]
    fn short_audio_waits_and_speech_without_pauses_is_cut_by_twenty_seconds() {
        assert_eq!(piece_end(&speech(2.5), 16_000), None);
        assert_eq!(piece_end(&speech(10.0), 16_000), None);
        let end = piece_end(&speech(25.0), 16_000).expect("cut by 20 s");
        assert!((19 * 16_000..=20 * 16_000).contains(&end), "cut at {end}");
    }

    #[test]
    fn without_a_pause_the_cut_falls_at_the_quietest_moment_of_the_last_second() {
        // 25 s of talk with only a 100 ms dip at 19.4 s: too short to be a
        // pause, so nothing ends the piece before 20 s, where the dip is the
        // quietest place to cut.
        let mut audio = speech(19.4);
        let dip = audio.len();
        audio.extend(vec![0.0; 1600]);
        audio.extend(speech(5.5));
        let end = piece_end(&audio, 16_000).expect("cut by 20 s");
        assert!((dip..dip + 1600).contains(&end), "cut at {end}, dip at {dip}");
    }

    #[test]
    fn a_pause_is_judged_against_this_audios_own_loudness() {
        // Quiet speech with a background hiss: a pause in it is still a pause.
        let quiet: Vec<f32> = speech(4.0).iter().map(|s| s * 0.05).collect();
        let hiss = |n: usize| {
            (0..n)
                .map(|i| if i % 2 == 0 { 2e-4 } else { -2e-4 })
                .collect::<Vec<f32>>()
        };
        let mut audio = quiet.clone();
        let pause_at = audio.len();
        audio.extend(hiss(8000));
        audio.extend(quiet);
        let end = piece_end(&audio, 16_000).expect("a pause after 3 s");
        assert!(
            end > pause_at && end < pause_at + 8000,
            "cut at {end}, pause from {pause_at}"
        );
        // An empty buffer just waits.
        assert_eq!(piece_end(&[], 16_000), None);
    }
}
