//! Runs the overlap-aware meeting path (`overlap_separation`) on a recording
//! and prints, for each two-speaker overlap, what the meeting transcript gets
//! today (ASR on the mixture) and what each separated, voiceprint-assigned
//! stream says. Nothing is written; this is for judging the automatic path on
//! real meetings, which have no word-level references for overlaps.
//!
//! usage: cargo run --release --example overlap_meeting_probe -- \
//!          <audio> <granite.gguf> <campplus.onnx> [max_minutes]
#[path = "overlap_common/loop.rs"]
mod overlap_loop;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let minutes: f64 = a.get(4).map(|m| m.parse().unwrap()).unwrap_or(10.0);
    overlap_loop::run_stdout(&a[1], &a[2], &a[3], minutes);
}
