import { useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { pasteDictation, type ClipTicket, type DictationQueue } from "./dictationQueue";
import type { OverlaySession } from "./overlaySession";
import { applyDictionary, applySnippets, type DictEntry, type SnippetEntry } from "./usePersonalization";
import { log } from "../utils/log";
import type { AppProfile } from "../utils/appProfiles";
import { cleanupRequest, NO_TARGET, readDictationTarget, type DictationTarget } from "../utils/dictationOutcome";

/** How long a meeting dictation's result stays on the overlay. */
const MEETING_DICTATION_HIDE_MS = 1400;

export interface MeetingDictationController {
    /** Press while a meeting the hotkey did not start is recording. */
    press(): Promise<void>;
    /** Hold-to-talk release during that meeting. */
    release(): Promise<void>;
    /** Toggle during that meeting. */
    toggle(): Promise<void>;
    /** Escape: drop the dictation being spoken, without pasting or saving it. */
    cancel(): void;
    /** The meeting ended: drop an in-flight dictation and hide the overlay, without pasting. */
    meetingEnded(): void;
}

/** What `stop_meeting_dictation` returns: the words heard, and the history row holding them. */
interface HeardText { text: string; history_id: number | null }

/** The same finishing steps as any dictation. */
export interface MeetingDictationText {
    dictionary: () => DictEntry[];
    snippets: () => SnippetEntry[];
    /** The clean-up style, or null while FlowScribe is off. */
    cleanup: () => string | null;
    profiles?: () => AppProfile[];
    onSaved?: () => void;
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
    text?: MeetingDictationText;
}): MeetingDictationController {
    /** Replacements, then clean-up, then snippets, as for any dictation; history keeps the result. */
    const finalText = async (heard: HeardText, into: DictationTarget): Promise<string> => {
        if (!deps.text || !heard.text.trim()) return heard.text;
        let text = applyDictionary(heard.text, deps.text.dictionary());
        const cleanup = cleanupRequest(text, deps.text.cleanup(), into);
        let cleaned = false;
        if (cleanup) {
            try {
                text = await invoke<string>("correct_text", cleanup);
                cleaned = true;
            } catch (e) {
                log.warn("Meeting dictation: cleanup failed, using the words as heard:", e);
            }
        }
        text = applySnippets(text, deps.text.snippets());
        if (heard.history_id != null) {
            if (text !== heard.text || cleaned) {
                await invoke("update_transcript_history", { id: heard.history_id, transcript: text, grammarLlmUsed: cleaned, processingTimeMs: null })
                    .catch(e => log.warn("Meeting dictation: the final text was not saved to history:", e));
            }
            if (into.profile) {
                await invoke("set_transcript_profile", { id: heard.history_id, name: into.profile.name })
                    .catch(e => log.warn("Meeting dictation: the profile label was not saved:", e));
            }
            deps.text.onSaved?.();
        }
        return text;
    };
    /** A dictation into a recorded call is running. */
    let dictating = false;
    /** Dictations whose text is still being made; the overlay shows "transcribing". */
    let finishing = 0;
    /** start_meeting_dictation was sent and hasn't replied yet. */
    let starting = false;
    /** Let go (or pressed again) while it was starting: stop it once it has. */
    let stopWanted = false;
    /** Moves on when a meeting ends: a start still in flight belongs to that meeting. */
    let generation = 0;
    /** The app the running dictation goes into, read as it starts. */
    let target: Promise<DictationTarget> = Promise.resolve(NO_TARGET);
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
        const started = generation;
        const reading = target;
        finishing += 1;
        void deps.overlay.feedback("transcribing");
        const clip = takePasteTicket();
        try {
            const into = await reading;
            const vocabulary = into.profile?.vocabulary;
            const heard = await invoke<HeardText | null>("stop_meeting_dictation", vocabulary?.length ? { vocabulary } : undefined);
            const text = heard ? await finalText(heard, into) : "";
            // The meeting ended meanwhile (meetingEnded hid the overlay): the
            // overlay and focus may belong to a newer dictation.
            if (started !== generation) return;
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
            if (started !== generation) return;
            void deps.overlay.feedback("hidden");
            deps.setHeaderStatus(`Couldn't transcribe that dictation: ${String(e)}`, 5000);
        } finally {
            finishing -= 1;
            clip.finish();
        }
    };

    const start = async () => {
        if (starting || dictating) return;
        starting = true;
        stopWanted = false;
        const started = generation;
        try {
            const capturing = invoke("start_meeting_dictation");
            // Asked after the capture, so it can't cost the first word.
            target = readDictationTarget(deps.text?.profiles?.() ?? []);
            await capturing;
        } catch {
            starting = false;
            // The meeting ended meanwhile: the overlay may belong to a newer dictation.
            if (started !== generation) return;
            sayMeetingIsRecording();
            // The window may be closed: say it in the overlay too.
            void deps.overlay.feedback("start_failed", MEETING_DICTATION_HIDE_MS);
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
        cancel: () => {
            if (!dictating) return;
            dictating = false;
            invoke("cancel_meeting_dictation").catch(e => log.warn("Meeting dictation: cancel failed:", e));
            void deps.overlay.feedback("cancelled", MEETING_DICTATION_HIDE_MS);
        },
        meetingEnded: () => {
            generation += 1;
            stopWanted = false;
            if (!dictating && finishing === 0) return;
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
    text?: MeetingDictationText;
}): MeetingDictationController {
    const ref = useRef<MeetingDictationController | null>(null);
    if (!ref.current) {
        const { overlay, queue, playErrorRef, setHeaderStatusRef, text } = deps;
        ref.current = createMeetingDictation({
            overlay,
            queue,
            playError: () => playErrorRef.current?.(),
            setHeaderStatus: (msg, dur) => setHeaderStatusRef.current?.(msg, dur),
            text,
        });
    }
    return ref.current;
}
