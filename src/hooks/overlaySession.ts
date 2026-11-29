import { invoke } from "@tauri-apps/api/core";
import type { ASREngine } from "./useEngineSwitch";

export type OverlayPhase =
    | "recording"
    | "paused"
    | "transcribing"
    | "correcting"
    | "done"
    | "too_short"
    | "nothing_heard"
    | "paste_failed"
    | "cancelled"
    | "hidden";

const TERMINAL_OVERLAY_PHASES = new Set<OverlayPhase>([
    "done",
    "too_short",
    "nothing_heard",
    "paste_failed",
    "cancelled",
    "hidden",
]);

export interface OverlayActivity {
    enableOverlayRef: { readonly current: boolean };
    activeEngineRef: { readonly current: ASREngine };
    hotkeySessionRef: { readonly current: boolean };
    isRecordingRef: { readonly current: boolean };
    isPausedRef: { readonly current: boolean };
    startingRef: { readonly current: boolean };
    activeProfileRef: { readonly current: { name: string } | null };
}

/** Clip counts the overlay paints. A meeting is never one of these. */
export interface OverlayCounts {
    pending(): number;
    queued(): number;
    waiting(): number;
}

/**
 * The one overlay session. Dictation clips paint through `emit` (state is
 * written before the window is shown; hide waits while a clip, a recording,
 * or a start remains). A meeting dictation paints through `feedback` and
 * does not count as a clip.
 */
export class OverlaySession {
    private sessionId = 0;
    private terminalPhase = false;
    private hotkeyBatch = false;
    private hideTimer: ReturnType<typeof setTimeout> | null = null;
    private chain: Promise<void> = Promise.resolve();
    private last: { phase: OverlayPhase; text?: string; ms?: number; words?: string[] } | null = null;

    constructor(
        private activity: OverlayActivity,
        private counts: OverlayCounts,
    ) {}

    get terminal() { return this.terminalPhase; }
    get batchActive() { return this.hotkeyBatch; }
    hasPendingHide() { return this.hideTimer !== null; }

    armTerminal() { this.terminalPhase = true; }

    beginHotkeyBatch() {
        this.hotkeyBatch = this.activity.enableOverlayRef.current;
        this.sessionId += 1;
        this.terminalPhase = false;
    }

    clearPendingHide() {
        if (this.hideTimer !== null) {
            clearTimeout(this.hideTimer);
            this.hideTimer = null;
        }
    }

    private enqueue(sessionId: number, command: () => Promise<void>) {
        const queued = this.chain
            .catch(() => { })
            .then(async () => {
                if (sessionId !== this.sessionId) return;
                await command();
            });
        this.chain = queued.catch(() => { });
        return queued;
    }

    /** A clip, a live recording, or a start whose command has not finished. */
    private busy() {
        return this.counts.pending() > 0
            || this.activity.isRecordingRef.current
            || this.activity.startingRef.current;
    }

    emit(phase: OverlayPhase, text?: string, ms?: number, words?: string[]): Promise<void> {
        const { hotkeySessionRef, enableOverlayRef, isRecordingRef, isPausedRef, activeEngineRef, activeProfileRef } = this.activity;
        if ((!hotkeySessionRef.current && !this.hotkeyBatch) || !enableOverlayRef.current) return Promise.resolve();
        // Completion belongs to the whole queue. An older clip must not turn
        // the newer capture or its unfinished processing into "Pasted".
        if (TERMINAL_OVERLAY_PHASES.has(phase) && this.busy()) {
            phase = isRecordingRef.current ? (isPausedRef.current ? "paused" : "recording") : "transcribing";
            text = undefined; ms = undefined; words = undefined;
            this.terminalPhase = false;
        } else if (isRecordingRef.current && phase !== "recording" && phase !== "paused") {
            this.refresh();
            return Promise.resolve();
        }
        const isTerminal = TERMINAL_OVERLAY_PHASES.has(phase);
        if (this.terminalPhase && !isTerminal) return Promise.resolve();
        const sessionId = this.sessionId;
        const engine = activeEngineRef.current;
        const profile = activeProfileRef.current?.name;
        const queued = this.counts.queued();
        const waiting = this.counts.waiting();
        this.last = { phase, text, ms, words };
        return this.enqueue(sessionId, async () => {
            // State first: a window shown before it draws its last dictation's result.
            await invoke("set_overlay_state", { phase, text, ms, engine, profile, queued, waiting, words }).catch(() => { });
            await invoke("show_overlay").catch(() => { });
        });
    }

    /** Re-sends the overlay's current state when the queue count changes. */
    refresh() {
        const last = this.last;
        const { hotkeySessionRef, enableOverlayRef, activeEngineRef, activeProfileRef } = this.activity;
        if (!last || (!hotkeySessionRef.current && !this.hotkeyBatch) || !enableOverlayRef.current) return;
        const sessionId = this.sessionId;
        const engine = activeEngineRef.current;
        const profile = activeProfileRef.current?.name;
        const queued = this.counts.queued();
        const waiting = this.counts.waiting();
        void this.enqueue(sessionId, async () => {
            await invoke("set_overlay_state", { ...last, engine, profile, queued, waiting }).catch(() => { });
        });
    }

    hide(sessionId = this.sessionId) {
        const engine = this.activity.activeEngineRef.current;
        return this.enqueue(sessionId, async () => {
            // Re-check when the serialized command actually executes.
            if (this.busy()) return;
            await invoke("hide_overlay").catch(() => { });
            if (sessionId !== this.sessionId || this.busy()) return;
            this.hotkeyBatch = false;
            await invoke("set_overlay_state", { phase: "hidden", engine }).catch(() => { });
        });
    }

    scheduleHide(delay: number) {
        this.clearPendingHide();
        if (this.busy()) return;
        const sessionId = this.sessionId;
        this.hideTimer = setTimeout(() => {
            this.hideTimer = null;
            void this.hide(sessionId);
        }, delay);
    }

    /**
     * Meeting-dictation phases. The meeting itself is still recording, so this
     * does not use `hide` (that waits out a clip, a recording, or a start).
     * A meeting dictation is not an overlay clip.
     */
    feedback(phase: string) {
        if (!this.activity.enableOverlayRef.current) return;
        const engine = this.activity.activeEngineRef.current;
        if (phase !== "hidden") invoke("show_overlay").catch(() => {});
        invoke("set_overlay_state", { phase, engine }).catch(() => {});
        if (phase === "hidden") invoke("hide_overlay").catch(() => {});
    }
}
