//! Runs the overlap-aware meeting path on one meeting recording and writes
//! everything needed to score it against per-speaker references (for example
//! AMI's word-level transcripts) with `training/separation/score_ami_overlap.py`:
//! the diarizer's raw segments and tidy turns, and for each detected two-speaker
//! overlap, what today's pipeline gets (ASR on the mixture, given to the speaker
//! who owns that moment after tidying) and what each separated, voiceprint-
//! assigned stream says, with its loudness relative to the mixture so a silence
//! gate can be tuned offline. Nothing in the app is changed or written.
//!
//! usage: cargo run --release --example ami_overlap_eval -- \
//!          <audio> <granite.gguf> <campplus.onnx> <out.jsonl>
#[path = "overlap_common/loop.rs"]
mod overlap_loop;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    overlap_loop::run_jsonl(&a[1], &a[2], &a[3], &a[4]);
}
