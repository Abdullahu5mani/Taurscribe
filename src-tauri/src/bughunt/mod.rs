/// The recording command and its parts, for checks that read the source.
const RECORDING_SOURCE: &str = concat!(
    include_str!("../dictation/commands/recording/start.rs"),
    include_str!("../dictation/commands/recording/microphone.rs"),
    include_str!("../dictation/commands/recording/live_transcriber.rs"),
    include_str!("../dictation/commands/recording/writer.rs"),
    include_str!("../dictation/commands/recording/teardown.rs"),
    include_str!("../dictation/commands/recording/paste.rs"),
    include_str!("../dictation/commands/recording/stop.rs"),
    include_str!("../dictation/commands/recording/final_pass.rs"),
    include_str!("../dictation/commands/recording/transcript_merge.rs"),
    include_str!("../dictation/commands/recording.rs"),
);
#[cfg(test)]
mod track_a;
#[cfg(test)]
mod track_b;
#[cfg(test)]
mod track_c;
#[cfg(test)]
mod track_d;
#[cfg(test)]
mod track_e;
