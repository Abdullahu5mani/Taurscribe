//! Transcribe a list of 16 kHz WAV files with the app's GGUF ASR, for the
//! speech-separation WER evaluation (mixture vs. each separated stream).
//!
//! usage: cargo run --release --example separation_asr_eval -- <model.gguf> <list.txt> <out.jsonl>
//! `list.txt` holds one WAV path per line; output is one JSON object per line.
fn main() {
    use std::io::Write;
    let a: Vec<String> = std::env::args().collect();
    assert!(
        a.len() == 4,
        "usage: separation_asr_eval <model.gguf> <list.txt> <out.jsonl>"
    );
    let mut asr = taurscribe_lib::speech::gguf_asr::GgufAsr::load(std::path::Path::new(&a[1])).unwrap();
    asr.transcribe(&vec![0.0; 16_000]).unwrap();
    let mut out = std::fs::File::create(&a[3]).unwrap();
    for path in std::fs::read_to_string(&a[2])
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let (pcm, rate) =
            taurscribe_lib::audio::audio_decode::decode_audio_mono_f32(std::path::Path::new(path)).unwrap();
        let pcm = taurscribe_lib::audio::audio_preprocess::resample_mono_to_16k(&pcm, rate).unwrap();
        let start = std::time::Instant::now();
        let text = asr.transcribe(&pcm).unwrap_or_default();
        let row = serde_json::json!({"path": path, "text": text, "seconds": start.elapsed().as_secs_f64()});
        writeln!(out, "{row}").unwrap();
    }
}
