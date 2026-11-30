import type { FileImportMethod } from "../../types/fileHistory";

export interface FileItem {
    id: string;
    path: string;
    importMethod: FileImportMethod;
    completedAt?: string;
    name: string;
    engine: string;
    modelId?: string | null;
    status: "queued" | "processing" | "done" | "error" | "cancelled";
    progress: number;
    phase?: string;
    stepsStarted?: string[];
    stepsCompleted?: string[];
    backend?: string;
    transcribedAudioMs?: number;
    transcriptionTimeMs?: number;
    transcript: string;
    audioDurationMs?: number;
    processingTimeMs?: number;
    expanded: boolean;
    detailsExpanded?: boolean;
    error?: string;
    historyError?: string;
    historySaving?: boolean;
    cancelError?: string;
}

export interface FileTranscriptionResult {
    transcript: string;
    audio_duration_ms: number;
    processing_time_ms: number;
}

export interface ProgressPayload {
    path: string;
    job_id?: string | null;
    percent: number;
    status: string;
    steps_started?: string[];
    steps_completed?: string[];
    model_id?: string | null;
    backend?: string | null;
    error?: string;
    transcribed_audio_ms?: number | null;
    transcription_time_ms?: number | null;
}

export type Selection = { kind: "job"; id: string } | { kind: "history"; id: number };

export interface FileTranscriptionPanelProps {
    libraryRefreshKey?: number;
    activeEngine: string;
    asrBackend?: "gpu" | "cpu";
    currentModel?: string | null;
    currentGraniteModel?: string | null;
    currentCohere2Model?: string | null;
    isModelLoading?: boolean;
    isVoiceEnrolling?: boolean;
    isVisible?: boolean;
    onFileProcessingChange?: (processing: boolean) => void;
    /** Hands a recording to Meetings' import (transcribe, tell speakers apart, summarise). */
    onProcessAsMeeting?: (path: string, title: string) => void;
    /** Selects a saved transcript (from ⌘K search); `request` makes repeats count. */
    focusRequest?: { id: number; request: number } | null;
}
