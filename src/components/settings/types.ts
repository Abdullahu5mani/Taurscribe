/** Shared types for the Settings modal and its sub-components. */
import catalog from '../../data/modelCatalog.json';

export interface DownloadableModel {
    id: string;
    name: string;
    type: 'Whisper' | 'Granite' | 'LLM' | 'CoreML' | 'Qwen3' | 'Parakeet' | 'Speaker' | 'Audio';
    size: string;
    description: string;
    downloaded: boolean;
    verified?: boolean;
    macosOnly?: boolean;
    /** Hide unless running on Windows (e.g. NVIDIA CUDA-only download). */
    windowsOnly?: boolean;
    /**
     * Full-precision Whisper model whose download bundles the CoreML ANE
     * encoder (ggml-{stem}-encoder.mlmodelc) on Apple Silicon. The UI shows
     * an "⚡ ANE Accelerated" badge for these when running on Apple Silicon.
     */
    aneCapable?: boolean;
    /** Shown with a "Beta" badge: works, but still being evaluated. */
    beta?: boolean;
    /** No longer offered: shown only when downloaded, under "Older models", so it can be deleted. */
    retired?: boolean;
    /** The build for Apple Silicon Macs only. */
    appleSiliconOnly?: boolean;
    /** The build for every machine except Apple Silicon Macs. */
    notAppleSilicon?: boolean;
}

export interface DownloadProgress {
    bytes: number;
    total: number;
    status: string;
    current_file?: number;
    total_files?: number;
    error?: string;
}

/** Speaker recognition model (voiceprints / Speaker Vault). Must match model_registry.rs (checked by modelCatalog.test.ts). */
export const SPEAKER_MODEL_ID = 'speaker-campplus-en';

/** Speaker diarization model (who spoke when on the call). Must match model_registry.rs. */
export const DIARIZATION_MODEL_ID = 'diarization-nemotron3';

/**
 * The models Settings offers, in display order. The list lives in
 * src/data/modelCatalog.json so the Rust tests can check every entry against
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
    copySpeakerLabel: 'meeting_copy_speaker_label',
    matchThreshold: 'speaker_match_threshold',
    continueMinutes: 'meeting_continue_minutes',
    transcriptionModel: 'meeting_transcription_model',
    /** Read by the backend (diarization.rs, SEPARATE_OVERLAPS_KEY); on unless set to false. */
    separateOverlaps: 'meeting_separate_overlaps',
} as const;

export const DEFAULT_AUTORECORD_DELAY = 3;
export const DEFAULT_MATCH_THRESHOLD = 0.6;
/** Saved meetings are relabelled no looser than this (voice_bank.rs, SAVED_MEETING_MIN_THRESHOLD). */
export const SAVED_MEETING_MIN_THRESHOLD = 0.65;
export const DEFAULT_CONTINUE_MINUTES = 10;
