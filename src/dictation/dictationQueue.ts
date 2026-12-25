import { invoke } from "@tauri-apps/api/core";
import type { CommandResult } from "../shared/types/session";
import { log } from "../shared/log";

export interface ClipTicket {
    turn(): Promise<void>;
    finish(): void;
}

/** A meeting never enters the paste queue. */
const EMPTY_CLIP: ClipTicket = { turn: async () => { }, finish: () => { } };

export interface QueueBlockers {
    isRecordingRef: { readonly current: boolean };
    meetingSessionRef: { readonly current: boolean };
    startingRef: { readonly current: boolean };
    /** Null until the backend's "recording started" event arrives for this start. */
    startEventGenerationRef: { readonly current: number | null };
}

/**
 * Spoken-order paste. A newer non-meeting recording, including a start whose
 * event has not arrived, holds earlier clips. Each clip pastes after the one
 * before it.
 */
export class DictationQueue {
    private pending = 0;
    private waitingCount = 0;
    private pasteTurn: Promise<void> = Promise.resolve();

    constructor(private deps: {
        blockers: QueueBlockers;
        onCounts: (pending: number, waiting: number) => void;
        onChanged: () => void;
    }) {}

    pendingCount() { return this.pending; }

    /** Earlier dictations not yet pasted, as the overlay counts them. */
    queued() {
        return Math.max(0, this.pending - (this.deps.blockers.isRecordingRef.current ? 0 : 1));
    }

    /** Of `queued`, those already transcribed and waiting to paste. */
    waitingShown() { return Math.min(this.waitingCount, this.queued()); }

    ignore(): ClipTicket { return EMPTY_CLIP; }

    join(): ClipTicket {
        return this.enqueueClip(true);
    }

    /** Joins spoken-order paste without counting toward overlay clip totals (meeting dictation). */
    joinUnlisted(): ClipTicket {
        return this.enqueueClip(false);
    }

    private enqueueClip(counted: boolean): ClipTicket {
        const previous = this.pasteTurn;
        let release = () => { };
        this.pasteTurn = new Promise<void>((resolve) => { release = resolve; });
        if (counted) {
            this.pending += 1;
            this.deps.onCounts(this.pending, this.waitingCount);
        }
        let finished = false;
        let waiting = false;
        const setWaiting = (value: boolean) => {
            if (!counted || waiting === value || (value && finished)) return;
            waiting = value;
            this.waitingCount += value ? 1 : -1;
            this.deps.onCounts(this.pending, this.waitingCount);
            this.deps.onChanged();
        };
        const blocked = () =>
            (this.deps.blockers.isRecordingRef.current && !this.deps.blockers.meetingSessionRef.current) ||
            (this.deps.blockers.startingRef.current && this.deps.blockers.startEventGenerationRef.current === null);
        // Called once the clip has its text. Counts as waiting to paste only
        // while something holds it: an earlier paste or a newer recording.
        const turn = async () => {
            let earlierPasted = false;
            void previous.then(() => { earlierPasted = true; });
            await Promise.resolve();
            if (!earlierPasted || blocked()) setWaiting(true);
            await previous;
            // A backend-confirmed Start may still be awaiting its command
            // reply after Stop. It no longer owns a pending capture, so it
            // must not prevent the stopped clip from finishing its paste.
            while (blocked()) {
                setWaiting(true);
                await new Promise((resolve) => setTimeout(resolve, 60));
            }
            setWaiting(false);
        };
        const finish = () => {
            if (finished) return;
            setWaiting(false);
            finished = true;
            if (counted) {
                this.pending -= 1;
                this.deps.onCounts(this.pending, this.waitingCount);
            }
            release();
            if (counted) this.deps.onChanged();
        };
        return { turn, finish };
    }
}

/**
 * Pastes `text` once `clip` reaches its turn. Returns the paste error, or
 * null when the text was inserted. `skip` refuses the paste (a meeting took
 * the foreground) without inserting.
 */
export async function pasteDictation(clip: ClipTicket, text: string, skip: () => boolean, pasteToken?: string | null, window?: string | null): Promise<string | null> {
    await clip.turn();
    try {
        // A meeting that has just started must not get this text. The window the
        // user stopped dictating in still may, while it stays in front.
        const meetingStarted = skip();
        if (meetingStarted && !window) {
            throw new Error("Paste skipped because a new meeting is recording; transcript saved in history");
        }
        const typeResult = await invoke<CommandResult<null>>("type_text", { text, ...(pasteToken && { pasteToken }), ...(meetingStarted && { onlyInto: window }) });
        if (typeResult && !typeResult.ok) {
            return typeResult.error?.code ?? typeResult.error?.message ?? "paste_failed";
        }
        return null;
    } catch (e) {
        const pasteError = String(e);
        log.warn("[INSERT] type_text failed:", pasteError);
        return pasteError;
    }
}

/** What stop finished as. Paste and overlay paint belong to the queue and the overlay session. */
export type StopOutcome =
    | { kind: "busy" }
    | { kind: "superseded" }
    | { kind: "meeting_saved" }
    | { kind: "too_short" }
    | { kind: "nothing_heard" }
    | { kind: "text"; text: string }
    | { kind: "paste_failure"; text: string }
    | { kind: "failed"; restored: boolean };
