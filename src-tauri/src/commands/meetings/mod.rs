//! Meetings: schema, saved calls, the speaker vault, notes, and detection.
//!
//! Command paths stay `commands::meetings::…`. The pieces share a connection;
//! they do not share control flow.

mod detect;
mod notes;
mod persist;
mod query;
mod schema;
mod vault;

pub use detect::*;
pub use notes::*;
pub use persist::*;
pub use query::*;
pub use schema::*;
pub use vault::*;

pub(crate) use persist::{
    delete_meeting_internal, insert_turns, replace_separated_turns, save_transcription_model,
    turn_revision,
};
pub(crate) use query::{
    list_meetings_where, move_meeting_to_files_internal, set_meeting_archived_in, MeetingFilter,
};
pub(crate) use schema::{redate_meetings_from_file_names, remove_unused_import_audio};
pub(crate) use vault::{
    average_embedding, merge_speakers_internal, recount_speakers, rename_speaker_internal,
    speaker_model_installed, undo_merge_internal,
};

#[cfg(test)]
pub(crate) use query::list_meetings_in;

#[cfg(test)]
use crate::diarization::DiarizedTurn;
#[cfg(test)]
use crate::meeting_summary::ActionItem;
#[cfg(test)]
use chrono::Utc;
#[cfg(test)]
use rusqlite::{params, Connection};
#[cfg(test)]
use std::path::{Path, PathBuf};

#[cfg(test)]
use notes::{render_meeting_notes, write_notes};
#[cfg(test)]
use query::{
    duplicate_meetings_in, match_excerpt, save_meeting_review_internal, save_tags_in,
    update_meeting_title_in,
};
#[cfg(test)]
use schema::is_meeting_working_copy_name;
#[cfg(test)]
use vault::{
    assign_meeting_turns_internal, cycle_speaker_turn_snippet_in, cycle_vault_snippet_in,
    drop_missing_clips, next_existing_snippet, rename_vault_speaker_internal, speaker_merges,
};

#[cfg(test)]
mod audio_migration_tests;
#[cfg(test)]
mod audit_retention_tests;
#[cfg(test)]
mod continuation_tests;
#[cfg(test)]
mod duplicate_check_tests;
#[cfg(test)]
mod history_persistence_tests;
#[cfg(test)]
mod manual_passage_tests;
#[cfg(test)]
mod meeting_list_tests;
#[cfg(test)]
mod merge_undo_tests;
#[cfg(test)]
mod reseparation_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vault_and_export_tests;
#[cfg(test)]
mod vault_enrollment_tests;
