import { invoke } from "@tauri-apps/api/core";
import type { MeetingInfo } from "../components/MeetingHeaderPill";
import { log } from "./log";

/** The call the tray names when a state is set without one. */
let currentActiveMeeting: MeetingInfo | null = null;

/** Tray states; the processing ones say what is being processed. */
export type TrayState =
  | "ready" | "recording" | "paused" | "loading_model" | "downloading"
  | "processing_speech" | "processing_meeting" | "processing_file" | "grammar"
  | "done" | "nothing_heard" | "paste_failed" | "error" | "mic_blocked" | "cancelled";

/** Sets the tray icon. `detail` shows in its tooltip (and, for errors, the tray menu).
 *  Short-lived states (done, nothing heard, errors…) return to idle on their own. */
export const setTrayState = async (
  newState: TrayState,
  meetingOverride?: MeetingInfo | null,
  detail?: string,
) => {
  try {
    const meeting = meetingOverride !== undefined ? meetingOverride : currentActiveMeeting;
    await invoke("set_tray_state", {
      newState,
      meetingPlatform: meeting?.platform || null,
      meetingProcess: meeting?.app_name || null,
      meetingPid: meeting?.pid || null,
      detail: detail ?? null,
    });
  } catch (e) {
    log.error("Failed to set tray state:", e);
  }
};

export function setTrayMeeting(meeting: MeetingInfo | null) {
  currentActiveMeeting = meeting;
}
