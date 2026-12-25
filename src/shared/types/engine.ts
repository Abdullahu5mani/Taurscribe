/** ASR engines. Mirrors `ASREngine` in src-tauri/src/app/types.rs. */
export type EngineId = "whisper" | "granite" | "cohere2";

export const ENGINE_IDS: readonly EngineId[] = ["whisper", "granite", "cohere2"];

/** The short name each engine is shown by. */
export const ENGINE_LABEL: Record<EngineId, string> = {
    whisper: "Whisper",
    granite: "Granite",
    cohere2: "Cohere Transcribe",
};

/** What `get_*_status` returns. Whisper reports the loaded id from `get_current_model` instead. */
export interface EngineStatus {
    loaded: boolean;
    model_id?: string | null;
}

/** The Tauri command that loads each engine's model. */
export const LOAD_COMMAND: Record<EngineId, string> = {
    whisper: "switch_model",
    granite: "init_granite",
    cohere2: "init_cohere2",
};

/** The Tauri command that reports which model an engine has loaded. */
export const STATUS_COMMAND: Record<EngineId, string> = {
    whisper: "get_current_model",
    granite: "get_granite_status",
    cohere2: "get_cohere2_status",
};

/**
 * Engines Taurscribe no longer runs (Qwen3-ASR and Parakeet, replaced by
 * Cohere Transcribe). Old history rows can still name them, so they keep a
 * short label, but they are never selectable.
 */
export const RETIRED_ENGINE_LABEL: Record<string, string> = {
    qwen3: "Qwen3",
    parakeet: "Parakeet",
};

/** Cohere Transcribe's default and recommended model. */
export const COHERE2_DEFAULT_MODEL = "cohere-transcribe-2.0-nano";
