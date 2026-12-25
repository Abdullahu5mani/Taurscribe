use super::*;
use std::path::Path;

thread_local! {
    /// Every score, to see how far the two cases are apart.
    pub(super) static SCORES: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 48 kHz mono speech.
fn speech(path: &Path) -> Vec<f32> {
    let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(path).unwrap();
    crate::audio::audio_preprocess::resample_mono_ratio(&audio, rate, 48_000).unwrap()
}

fn jfk() -> Vec<f32> {
    speech(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav"))
}

/// Two different stretches of speech at once, as when both sides talk.
fn both_talk() -> (Vec<f32>, Vec<f32>) {
    let all = jfk();
    let half = all.len() / 2;
    (all[..half].repeat(3), all[half..half * 2].repeat(3))
}

/// The callers through a loudspeaker: late, quiet, and smeared by the room.
fn in_the_room(callers: &[f32], delay: usize, gain: f32) -> Vec<f32> {
    let taps = [
        (0, 1.0),
        (310, 0.6),
        (977, -0.45),
        (2_011, 0.35),
        (3_733, -0.25),
        (6_007, 0.15),
    ];
    (0..callers.len())
        .map(|i| {
            taps.iter()
                .filter_map(|(late, share)| i.checked_sub(delay + late).map(|at| callers[at] * share))
                .sum::<f32>()
                * gain
        })
        .collect()
}

/// (seconds until decided there is no echo, share of blocks after 4 s judged as echo)
fn judged(mic: &[f32], sys: &[f32]) -> (Option<f32>, f32) {
    let mut presence = EchoPresence::new();
    let (mut first, mut echo, mut total) = (None, 0, 0);
    for (i, (m, s)) in mic.chunks(960).zip(sys.chunks(960)).enumerate() {
        presence.listen(m, s);
        let at = i as f32 * 0.02;
        if !presence.heard() && first.is_none() {
            first = Some(at);
        }
        if at > 4.0 {
            total += 1;
            echo += presence.heard() as usize;
        }
    }
    let mut scores = SCORES.take();
    scores.sort_by(f32::total_cmp);
    if let (Some(low), Some(high)) = (scores.first(), scores.last()) {
        println!("scores {low:.1} to {high:.1}, median {:.1}", scores[scores.len() / 2]);
    }
    (first, echo as f32 / total.max(1) as f32)
}

#[test]
fn two_people_talking_at_once_are_not_an_echo() {
    let (mic, sys) = both_talk();
    let (first, echo) = judged(&mic, &sys);
    assert!(first.is_some_and(|at| at < 2.0), "never decided: {first:?}");
    assert!(echo < 0.1, "called an echo {echo}");
}

#[test]
fn the_callers_through_a_speaker_are_an_echo() {
    let (near, sys) = both_talk();
    for (delay, gain) in [(1_440, 0.5), (4_800, 0.1), (14_400, 0.3)] {
        let echo = in_the_room(&sys, delay, gain);
        assert_eq!(judged(&echo, &sys).0, None, "alone, delay {delay} gain {gain}");
        let both: Vec<f32> = echo.iter().zip(&near).map(|(e, n)| e + n * 0.3).collect();
        let (_, share) = judged(&both, &sys);
        println!("both talking, delay {delay} gain {gain}: echo {share}");
        assert!(share > 0.9, "while both talk, delay {delay} gain {gain}: {share}");
    }
}

/// `TAURSCRIBE_ECHO_NEAR` and `_FAR`: two recordings of different people.
#[test]
#[ignore = "needs two speech recordings"]
fn measure_on_recordings() {
    let read = |name| speech(Path::new(&std::env::var(name).unwrap()));
    let (near, far) = (read("TAURSCRIBE_ECHO_NEAR"), read("TAURSCRIBE_ECHO_FAR"));
    let n = near.len().min(far.len());
    let (near, far) = (&near[..n], &far[..n]);
    println!("no echo: {:?}", judged(near, far));
    for delay in [0, 1_440, 4_800, 14_400] {
        for gain in [0.5, 0.1, 0.03, 0.01] {
            let echo = in_the_room(far, delay, gain);
            let both: Vec<f32> = echo.iter().zip(near).map(|(e, n)| e + n).collect();
            println!(
                "delay {delay} gain {gain}: alone {:?}, both {:?}",
                judged(&echo, far),
                judged(&both, far)
            );
        }
    }
}
