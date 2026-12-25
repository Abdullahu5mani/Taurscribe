import type { EngineId } from "../shared/types/engine";

/**
 * One record per ASR engine: where its choice is stored, which download ids
 * belong to it, and the sentences the switch and the launch load already show.
 * Model lists and setters stay with the hook that owns them.
 */
export interface EngineRecord {
    id: EngineId;
    storeKey: "whisper_model" | "granite_model" | "cohere2_model";
    /** Download ids for this family start with this. Whisper's switch does not wait on downloads. */
    downloadPrefix: string;
    /** Header when an unnamed switch has to wait. Whisper has no such wait. */
    downloadingNotice?: string;
    loadingMessage: (displayName: string) => string;
    /** Header after a switch onto this engine. Callers pass both; a record uses the one its sentence shows. */
    switchedTo: (model: { displayName: string; modelId: string }) => string;
    /** Whisper, when its tab was already selected: the model changed, not the engine. */
    switchedModel?: (modelId: string) => string;
    loadError: (detail: unknown) => string;
    /** Sticky notice title. Without one, a failed load only sets the header. */
    loadErrorTitle?: string;
    runningOn: (device: string) => string;
    /** Whisper names the model while a GPU/CPU reload is in progress. */
    reloadingOn?: (displayName: string, device: string) => string;
    /** GPU/CPU reload clears a previous load error. */
    clearsNoticeOnReload: boolean;
    /** Logged when a second switch arrives while one is already running. */
    skipLog?: string;
    /**
     * Whether a GPU/CPU change has a model to reload.
     * `selected` — Whisper, only a chosen id.
     * `selected-or-list` — Granite, a chosen id or anything installed.
     * `list` — Cohere Transcribe, only when the installed list is non-empty.
     */
    reloadWhen: "selected" | "selected-or-list" | "list";
    launchLoading: (modelId: string) => string;
    launchLoaded: string;
    launchFailed: string;
}

export const ENGINES: Record<EngineId, EngineRecord> = {
    whisper: {
        id: "whisper",
        storeKey: "whisper_model",
        downloadPrefix: "whisper",
        loadingMessage: (name) => `Loading ${name}...`,
        switchedTo: (model) => `Switched to Whisper (${model.modelId})`,
        switchedModel: (modelId) => `Switched model to ${modelId}`,
        loadError: (detail) => `Error switching model: ${detail}`,
        loadErrorTitle: "Whisper failed to load",
        runningOn: (device) => `Whisper running on ${device}`,
        reloadingOn: (name, device) => `Reloading ${name} on ${device}...`,
        clearsNoticeOnReload: true,
        reloadWhen: "selected",
        launchLoading: () => "Loading Whisper...",
        launchLoaded: "Whisper model loaded",
        launchFailed: "Failed to auto-load Whisper",
    },
    granite: {
        id: "granite",
        storeKey: "granite_model",
        downloadPrefix: "granite",
        downloadingNotice: "Granite is still downloading — please wait",
        loadingMessage: (name) => `Loading ${name}...`,
        switchedTo: (model) => `Switched to ${model.displayName}`,
        loadError: (detail) => `Error switching to Granite: ${detail}`,
        loadErrorTitle: "Granite failed to load",
        runningOn: (device) => `Granite running on ${device}`,
        clearsNoticeOnReload: true,
        skipLog: "[LOADING] Skipping handleSwitchToGranite — already loading",
        reloadWhen: "selected-or-list",
        launchLoading: (modelId) => `Loading Granite (${modelId})...`,
        launchLoaded: "Granite model loaded",
        launchFailed: "Failed to auto-load Granite",
    },
    cohere2: {
        id: "cohere2",
        storeKey: "cohere2_model",
        downloadPrefix: "cohere-transcribe",
        downloadingNotice: "Cohere Transcribe is still downloading — please wait",
        loadingMessage: (name) => `Loading ${name}...`,
        switchedTo: (model) => `Switched to ${model.displayName}`,
        loadError: (detail) => `Error switching to Cohere Transcribe: ${detail}`,
        loadErrorTitle: "Cohere Transcribe failed to load",
        runningOn: (device) => `Cohere Transcribe running on ${device}`,
        clearsNoticeOnReload: true,
        reloadWhen: "list",
        launchLoading: (modelId) => `Loading Cohere Transcribe (${modelId})...`,
        launchLoaded: "Cohere Transcribe model loaded",
        launchFailed: "Failed to auto-load Cohere Transcribe",
    },
};
