import { useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { pasteDictation, type ClipTicket, type DictationQueue } from "./dictationQueue";
import type { OverlaySession } from "./overlaySession";

/** How long a meeting dictation's result stays on the overlay. */
const MEETING_DICTATION_HIDE_MS = 1400;

export interface MeetingDictationController {
    /** Press while a meeting the hotkey did not start is recording. */
    press(): Promise<void>;
    /** Hold-to-talk release during that meeting. */
    release(): Promise<void>;
    /** Toggle during that meeting. */
    toggle(): Promise<void>;
    /** The meeting ended: drop an in-flight dictation and hide the overlay, without pasting. */
    meetingEnded(): void;
}

/**
 * Dictation into a recorded call. The call's capture supplies the microphone.
 * This is not the want-recording machine; the hotkey calls it only when a
 * press must not stop the meeting.
 */
export function createMeetingDictation(deps: {
    overlay: OverlaySession;
    queue?: DictationQueue;
    playError: () => void;
    setHeaderStatus: (msg: string, dur?: number) => void;
}): MeetingDictationController {
    /** A dictation into a recorded call is running. */
    let dictating = false;
    /** start_meeting_dictation was sent and hasn't replied yet. */
    let starting = false;
    /** Let go (or pressed again) while it was starting: stop it once it has. */
    let stopWanted = false;
    /** Moves on when a meeting ends: a start still in flight belongs to that meeting. */
    let generation = 0;
    /** Local paste chain when no shared DictationQueue was supplied directly. */
    let localPasteTurn: Promise<void> = Promise.resolve();

    const takePasteTicket = (): ClipTicket => {
        if (deps.queue) return deps.queue.joinUnlisted();
        const previous = localPasteTurn;
        let release = () => {};
        localPasteTurn = new Promise<void>((resolve) => { release = resolve; });
        let finished = false;
        return {
            turn: async () => {
                await previous;
                await deps.overlay.waitForPendingClips();
            },
            finish: () => {
                if (finished) return;
                finished = true;
                release();
            },
        };
    };

    const sayMeetingIsRecording = () => {
        deps.playError();
        deps.setHeaderStatus("A meeting is being recorded. Stop it in Meetings to dictate.", 4000);
    };

    const finish = async () => {
        dictating = false;
        void deps.overlay.feedback("transcribing");
        const clip = takePasteTicket();
        try {
            const text = (await invoke<string | null>("stop_meeting_dictation")) ?? "";
            if (!text.trim()) {
                void deps.overlay.feedback("nothing_heard", MEETING_DICTATION_HIDE_MS);
            } else {
                const pasteError = await pasteDictation(clip, text, () => false);
                void deps.overlay.feedback(
                    pasteError ? "paste_failed" : "done",
                    MEETING_DICTATION_HIDE_MS,
                );
            }
        } catch (e) {
            void deps.overlay.feedback("hidden");
            deps.setHeaderStatus(`Couldn't transcribe that dictation: ${String(e)}`, 5000);
        } finally {
            clip.finish();
        }
    };

    const start = async () => {
        if (starting || dictating) return;
        starting = true;
        stopWanted = false;
        const started = generation;
        try {
            await invoke("start_meeting_dictation");
        } catch {
            starting = false;
            sayMeetingIsRecording();
            return;
        }
        starting = false;
        if (started !== generation) {
            // The meeting ended while this started; the backend dropped it.
            invoke("cancel_meeting_dictation").catch(() => {});
            return;
        }
        dictating = true;
        deps.overlay.feedback("recording");
        if (stopWanted) {
            // A quick tap: the release came before the start replied.
            stopWanted = false;
            await finish();
        }
    };

    /** A release or press that ends the dictation, or will once it has started. */
    const end = async () => {
        if (dictating) await finish();
        else if (starting) stopWanted = true;
    };

    return {
        press: async () => {
            // Held again before a quick tap's start replied: keep it going.
            if (starting) stopWanted = false;
            else if (!dictating) await start();
        },
        release: () => end(),
        toggle: async () => {
            if (starting) {
                // Pressed again while it starts: each press flips what was asked for.
                stopWanted = !stopWanted;
            } else if (dictating) await finish();
            else await start();
        },
        meetingEnded: () => {
            generation += 1;
            stopWanted = false;
            if (!dictating) return;
            dictating = false;
            deps.overlay.feedback("hidden");
        },
    };
}

export function useMeetingDictation(deps: {
    overlay: OverlaySession;
    queue?: DictationQueue;
    playErrorRef: { readonly current: (() => void) | null | undefined };
    setHeaderStatusRef: { readonly current: ((message: string, durationMs?: number, isProcessing?: boolean) => void) | null | undefined };
}): MeetingDictationController {
    const ref = useRef<MeetingDictationController | null>(null);
    if (!ref.current) {
        const { overlay, queue, playErrorRef, setHeaderStatusRef } = deps;
        ref.current = createMeetingDictation({
            overlay,
            queue,
            playError: () => playErrorRef.current?.(),
            setHeaderStatus: (msg, dur) => setHeaderStatusRef.current?.(msg, dur),
        });
    }
    return ref.current;
}
