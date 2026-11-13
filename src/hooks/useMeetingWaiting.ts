import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

/** Platforms where joining alone looks like a call, so auto-record keeps the call only if someone else talks (meeting_wait.rs). */
export const waitsForOthers = (platform: string | null | undefined) => ["discord", "slack"].includes((platform ?? "").toLowerCase());

/** Shown while nobody else has talked on a call that's being recorded. */
export const WAITING_TEXT = "Recording · kept once someone else talks";

/** Whether the call being recorded is still waiting for someone else to talk. */
/** Asks again whenever `recording` changes, in case the event came before this mounted. */
export function useMeetingWaiting(recording = false): boolean {
    const [waiting, setWaiting] = useState(false);
    useEffect(() => {
        let disposed = false;
        invoke<boolean>("get_meeting_waiting").then(w => { if (!disposed) setWaiting(!!w); }).catch(() => {});
        const off = listen<boolean>(EVENTS.meetingWaiting, e => setWaiting(!!e.payload));
        return () => { disposed = true; off.then(f => f()); };
    }, [recording]);
    return waiting;
}
