import { Store } from "@tauri-apps/plugin-store";
import { MEETING_KEYS } from "./types";

/** The settings file the frontend and the Rust backend share. */
export const SETTINGS_FILE = "settings.json";

/**
 * Every key the app keeps in settings.json. New keys go here first: a test
 * (tests/frontend/settings/settingsKeys.test.ts) fails when the code reads or writes a
 * literal key that is not listed.
 */
export const SETTING_KEYS = [
    "active_engine", "app_profiles", "asr_backend", "auto_update", "auto_unload_timeout_secs", "close_behavior",
    "cohere2_model", "compute_device", "context_bias_enabled", "custom_dictionary", "custom_vocabulary", "enable_denoise", "files_device", "final_meeting_device",
    "enable_grammar_lm", "enable_overlay", "granite_model", "hotkey_binding", "input_device",
    "keep_gpu_ready", "live_meeting_device", "llm_backend", "llm_compute_device", "load_model_on_launch", "smaller_model_when_low", "mcp_enabled",
    "meeting_history_limit", "mute_background_audio", "onboarding_use_case", "setup_complete",
    "show_tray_icon", "snippets", "sound_muted", "sound_volume", "speech_benchmark", "start_hidden", "transcription_style",
    "whisper_language", "whisper_model",
    // Retired, still read once to migrate older settings.
    "cohere_model", "onboarding_uses", "parakeet_model", "qwen3_model",
    ...Object.values(MEETING_KEYS),
] as const;
export type SettingKey = (typeof SETTING_KEYS)[number];

let cached: { load: typeof Store.load; store: Promise<Store> } | null = null;

/**
 * The settings store, loaded once and shared: each `Store.load` is a round
 * trip to the backend. (The cache follows `Store.load` itself, so tests that
 * replace the store module get their own.)
 */
export function settingsStore(): Promise<Store> {
    if (!cached || cached.load !== Store.load) {
        const load = Store.load;
        const store = load(SETTINGS_FILE).catch((error) => {
            if (cached?.store === store) cached = null;
            throw error;
        });
        cached = { load, store };
    }
    return cached.store;
}

/** Forgets the loaded store, so the next `settingsStore()` loads again (tests). */
export function resetSettingsStore() {
    cached = null;
}
