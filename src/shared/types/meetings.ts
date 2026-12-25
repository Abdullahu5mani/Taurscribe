export type ActionItemStatus = "todo" | "done" | "in_progress";

export interface ActionItemEvidence {
    model: string;
    turn_id: number;
    start_ms: number;
    quote: string;
    deadline: string | null;
    kind: string;
    needs_review: boolean;
    speaker?: string | null;
}

/**
 * Known statuses stay the three-value union. Anything else the backend sent
 * is kept, so the UI still shows it. A missing value stays "todo".
 */
export function parseActionItemStatus(value: unknown): ActionItemStatus | (string & {}) {
    if (value === "todo" || value === "done" || value === "in_progress") return value;
    return typeof value === "string" ? value : "todo";
}

export interface ActionItem {
    id: string;
    task: string;
    assignee: string;
    status: ActionItemStatus | (string & {});
    evidence?: ActionItemEvidence;
}

/** One word of a turn with an estimated time span. */
export interface TimedWord { text: string; start_ms: number; end_ms: number; refined?: boolean }

export interface DiarizedTurn {
    speaker_id: string;
    speaker_name: string;
    start_ms: number;
    end_ms: number;
    channel: number; // 0 = You, 1 = Remote Callers
    text: string;
    snippet_path?: string | null;
    candidate_snippets?: string[];
    current_snippet_idx?: number;
}

export interface MeetingSummaryRecord {
    id: number;
    session_id: string;
    title: string;
    platform: string;
    app_name: string;
    url: string;
    created_at: string;
    duration_ms: number;
    category: string;
    speaker_count: number;
    snippet_preview: string;
    action_item_count: number;
    has_audio: boolean;
    /** Had a recording whose file is now gone; the transcript is still there. */
    audio_missing?: boolean;
    /** With a search: when and by whom the words were first said, and the words around them. */
    match_ms?: number;
    match_text?: string;
    match_speaker?: string;
    /** The computer that recorded it (sync folder device id); null = this computer. */
    origin_device?: string | null;
    /** Kept, but listed only in the Archived view. */
    archived?: boolean;
}

export interface SpeakerMergeRecord {
    id: number;
    from_speaker_id: string;
    from_speaker_name: string;
    into_speaker_id: string;
    into_speaker_name: string;
    created_at: string;
}

export interface MeetingDetailRecord {
    word_timings?: { turn_id: number; words: TimedWord[] }[];
    turn_ids?: number[];
    transcription_model?: string | null;
    merges?: SpeakerMergeRecord[];
    recording_sources?: import("../../meetings/meetingImport").RecordingSource[];
    id: number;
    session_id: string;
    title: string;
    platform: string;
    app_name: string;
    url: string;
    created_at: string;
    duration_ms: number;
    audio_path?: string | null;
    transcript_raw: string;
    summary: string[];
    action_items: ActionItem[];
    category: string;
    speaker_count: number;
    turns: DiarizedTurn[];
    /** The recording file is gone (deleted or moved); the transcript is complete. */
    audio_missing?: boolean;
    /** Speaker clips whose files are gone (left out of `turns`). */
    clips_missing?: number;
    /** The computer that recorded it (sync folder device id); null = this computer. */
    origin_device?: string | null;
}

export interface SpeakerVaultRecord {
    id: string;
    name: string;
    created_at: string;
    /** Voice samples averaged into this person's voiceprint. */
    sample_count: number;
    /** Meetings this person appeared in. */
    meeting_count: number;
    last_seen: string;
    snippet_path?: string | null;
    candidate_snippets?: string[];
    /** The voice clip file is gone (recognition still works). */
    clip_missing?: boolean;
}

export interface PlatformCount {
    platform: string;
    /** Meetings in the library, not counting archived ones. */
    count: number;
    archived?: number;
    /** How long those in the library last in all. */
    total_ms?: number;
}


/** A past-meeting speaker who may be a vault person (`find_voice_samples`). */
export interface VoiceSampleSuggestion {
    meeting_id: number;
    meeting_title: string;
    created_at: string;
    speaker_id: string;
    speaker_name: string;
    clip_path: string | null;
    speech_ms: number;
    preview: string;
    similarity: number;
}

/** One stored voice sample of a vault person (`list_voiceprints`). */
export interface Voiceprint {
    id: number;
    clip_path: string | null;
    meeting_id: number | null;
    meeting_title: string | null;
    created_at: string;
}

/** "Is this Dana?" after a meeting (`suggest_speaker_names`). */
export interface SpeakerNameSuggestion {
    speaker_id: string;
    speaker_name: string;
    person_id: string;
    person_name: string;
    similarity: number;
    clip_path: string | null;
}
