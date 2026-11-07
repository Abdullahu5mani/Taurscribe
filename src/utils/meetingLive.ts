import { invoke } from "@tauri-apps/api/core";
import { settingsStore } from "../settings";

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
