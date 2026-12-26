import { invoke } from "@tauri-apps/api/core";
import { settingsStore } from "../settings/store";
import { MEETING_KEYS } from "../settings/types";

/** Settings › Meetings › "Transcribe calls live while recording" (default on). */
export const MEETING_LIVE_KEY = "meeting_live_transcript";

export async function loadMeetingLiveDefault(): Promise<boolean> {
    let on = true;
    try { on = (await (await settingsStore()).get<boolean>(MEETING_LIVE_KEY)) ?? true; } catch { /* default */ }
    await invoke("set_meeting_live_default", { on }).catch(() => {});
    return on;
}

export async function setMeetingLiveDefault(on: boolean) {
    await invoke("set_meeting_live_default", { on });
    const store = await settingsStore();
    await store.set(MEETING_LIVE_KEY, on);
    await store.save();
}

/** settings.json key for the model a meeting's live transcript runs on (unset = Cohere Transcribe 2 Nano). */
export const MEETING_LIVE_MODEL_KEY = MEETING_KEYS.liveModel;

let liveModel: Promise<string | null> | null = null;

/** The saved live transcript model, read from settings once and cached. */
export function loadMeetingLiveModel(): Promise<string | null> {
    liveModel ??= settingsStore()
        .then(store => store.get<string>(MEETING_LIVE_MODEL_KEY))
        .then(id => id ?? null)
        .catch(() => null);
    return liveModel;
}

/** Saves the live transcript model; the next meeting starts on it. */
export async function setMeetingLiveModel(modelId: string | null) {
    liveModel = Promise.resolve(modelId);
    const store = await settingsStore();
    await store.set(MEETING_LIVE_MODEL_KEY, modelId);
    await store.save();
}

/** Forgets the cached live model (tests). */
export function resetMeetingLiveModel() {
    liveModel = null;
}
