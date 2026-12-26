/** Shared types for the Settings modal and its sub-components. */
import catalog from '../models/modelCatalog.json';
import type { DownloadableModel } from '../shared/types/catalog';

export type { DownloadableModel, DownloadProgress } from '../shared/types/catalog';

/** Speaker recognition model (voiceprints / Speaker Vault). Must match model_registry.rs (checked by modelCatalog.test.ts). */
export const SPEAKER_MODEL_ID = 'speaker-campplus-en';

/** Speaker diarization model (who spoke when on the call). Must match model_registry.rs. */
export const DIARIZATION_MODEL_ID = 'diarization-nemotron3';

/**
 * The models Settings offers, in display order. The list lives in
 * src/models/modelCatalog.json so the Rust tests can check every entry against
 * the download registry (model_registry.rs) and its id constants.
 */
export const MODELS: DownloadableModel[] = (catalog as Omit<DownloadableModel, 'downloaded'>[])
    .map((model) => ({ ...model, downloaded: false }));

/** settings.json keys shared with useInitialLoad and MeetingBanner. */
export const MEETING_KEYS = {
    sourceMode: 'audio_source_mode',
    detection: 'meeting_detection_enabled',
    autoRecord: 'auto_record_meetings',
    autoRecordDelay: 'meeting_autorecord_delay',
    showBanner: 'meeting_show_banner',
    /** Read by the backend (call_alert.rs, CALL_ALERTS_KEY); on unless set to false. */
    callAlerts: 'meeting_call_alerts',
    copySpeakerLabel: 'meeting_copy_speaker_label',
    matchThreshold: 'speaker_match_threshold',
    continueMinutes: 'meeting_continue_minutes',
    /** The final transcript model; 'live' keeps the live transcript (capture_plan.rs). */
    transcriptionModel: 'meeting_transcription_model',
    /** The model a meeting's live transcript runs on (meetings/meetingLive.ts); unset = Cohere Transcribe 2 Nano. */
    liveModel: 'meeting_live_model',
    /** Websites whose mic use is never a call (read by meeting_ignore.rs too). */
    ignoredSites: 'meeting_ignored_sites',
    /** Read by the backend (diarization.rs, SEPARATE_OVERLAPS_KEY); on unless set to false. */
    separateOverlaps: 'meeting_separate_overlaps',
} as const;

export const DEFAULT_AUTORECORD_DELAY = 3;
export const DEFAULT_MATCH_THRESHOLD = 0.6;
/** Saved meetings are relabelled no looser than this (voice_bank.rs, SAVED_MEETING_MIN_THRESHOLD). */
export const SAVED_MEETING_MIN_THRESHOLD = 0.65;
export const DEFAULT_CONTINUE_MINUTES = 10;
