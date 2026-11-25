import { useEffect, useRef, useState } from "react";
import type { MeetingInfo } from "../components/MeetingBanner";

/** A call's room: the Meet code, or its URL without query or fragment; "" without a URL. */
function room(m: MeetingInfo): string {
    if (m.platform === "meet") {
        const code = m.url.match(/meet\.google\.com\/(?:meet\/)?([a-z]{3}-[a-z]{4}-[a-z]{3})(?:[/?#]|$)/i)?.[1];
        if (code) return code.toLowerCase();
    }
    return m.url.split(/[?#]/)[0].replace(/\/$/, "");
}

/**
 * What identifies a call. Browser audio processes can restart during a call,
 * so a call with a room is known by its room, and only a call without one
 * (a desktop app) by its process.
 */
export function callIdentity(m: MeetingInfo): { key: string; byRoom: boolean } {
    const r = room(m);
    return r ? { key: `${m.platform}:room:${r}`, byRoom: true } : { key: `${m.platform}:pid:${m.pid}`, byRoom: false };
}

const GENERIC = new Set(["browser", "other", "unknown", ""]);

// Prefer the room identity over a PID when both observations have a URL. The
// same process seen for a moment as a generic browser call (its tab hidden
// while other tabs close) is still the same call.
export function sameCall(a: MeetingInfo | null, b: MeetingInfo | null): boolean {
    if (!a || !b) return false;
    if (a.platform !== b.platform) return a.pid === b.pid && (GENERIC.has(a.platform) || GENERIC.has(b.platform));
    const left = room(a), right = room(b);
    return left && right ? left === right : a.pid === b.pid;
}

/**
 * How long a recording keeps going after its call disappears before it stops
 * and saves itself: short, so it ends within ~5 s of leaving the call. A
 * browser restarting its audio mid-call can still look like an ending; the
 * call is then detected again and recorded, and recording the same call again
 * within the continuation window appends to the same meeting.
 */
export const CALL_END_AUTO_STOP_MS = 2_000;

/**
 * Recording ownership survives the call detector clearing its current result.
 *
 * When the recorded call is no longer detected, a countdown starts and the
 * recording stops by itself when it runs out (`onAutoStop`). The grace period
 * rides out a browser restarting its audio process mid-call; "Keep recording"
 * or the call coming back cancels it.
 */
export function useRecordingMeeting(
    activeMeeting: MeetingInfo | null,
    isRecordingCall: boolean,
    options: { onAutoStop?: () => void; graceMs?: number } = {},
) {
    const [session, setSession] = useState<{ meeting: MeetingInfo | null; continued: boolean } | null>(null);
    useEffect(() => {
        if (!isRecordingCall) {
            setSession(null);
        } else {
            setSession(current => {
                if (!current || (!current.meeting && activeMeeting)) return { meeting: activeMeeting, continued: false };
                if (current.continued && sameCall(current.meeting, activeMeeting)) return { ...current, continued: false };
                return current;
            });
        }
    }, [activeMeeting, isRecordingCall]);

    const recordedMeeting = isRecordingCall ? session?.meeting ?? activeMeeting : null;
    const callEnded = Boolean(isRecordingCall && recordedMeeting && !sameCall(recordedMeeting, activeMeeting));
    const needsDecision = callEnded && !session?.continued;

    const graceMs = options.graceMs ?? CALL_END_AUTO_STOP_MS;
    const onAutoStop = useRef(options.onAutoStop);
    onAutoStop.current = options.onAutoStop;
    const [secondsLeft, setSecondsLeft] = useState<number | null>(null);
    useEffect(() => {
        if (!needsDecision) { setSecondsLeft(null); return; }
        const end = Date.now() + graceMs;
        const tick = () => setSecondsLeft(Math.max(0, Math.ceil((end - Date.now()) / 1000)));
        tick();
        const ticker = setInterval(tick, 250);
        const stop = setTimeout(() => onAutoStop.current?.(), graceMs);
        return () => { clearInterval(ticker); clearTimeout(stop); };
    }, [needsDecision, graceMs]);

    return {
        meeting: recordedMeeting ?? activeMeeting,
        callEnded,
        needsDecision,
        /** Seconds until the recording stops by itself, while the call is gone. */
        autoStopIn: needsDecision ? secondsLeft : null,
        keepRecording: () => setSession(current => current ? { ...current, continued: true } : current),
    };
}
