import { invoke } from "@tauri-apps/api/core";
import type { ASREngine } from "../models/useEngineSwitch";

export type OverlayPhase =
    | "recording"
    | "paused"
    | "transcribing"
    | "correcting"
    | "done"
    | "too_short"
    | "nothing_heard"
    | "transcription_failed"
    | "paste_failed"
    | "cancelled"
    | "hidden";

const TERMINAL_OVERLAY_PHASES = new Set<OverlayPhase>([
    "done",
    "too_short",
    "nothing_heard",
    "transcription_failed",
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
    private feedbackHideTimer: ReturnType<typeof setTimeout> | null = null;
    private idleClipWaiters: Array<() => void> = [];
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
        this.clearPendingFeedbackHide();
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

    clearPendingFeedbackHide() {
        if (this.feedbackHideTimer !== null) {
            clearTimeout(this.feedbackHideTimer);
            this.feedbackHideTimer = null;
        }
    }

    private notifyIdleClips() {
        if (this.counts.pending() > 0 || this.idleClipWaiters.length === 0) return;
        const waiters = this.idleClipWaiters;
        this.idleClipWaiters = [];
        for (const resolve of waiters) resolve();
    }

    /** Waits until no counted dictation clip is pending (used by meeting dictation). */
    async waitForPendingClips(): Promise<void> {
        while (this.counts.pending() > 0) {
            await new Promise<void>((resolve) => {
                let settled = false;
                const wake = () => {
                    if (settled) return;
                    settled = true;
                    clearTimeout(timer);
                    resolve();
                };
                const timer = setTimeout(() => {
                    const idx = this.idleClipWaiters.indexOf(wake);
                    if (idx >= 0) this.idleClipWaiters.splice(idx, 1);
                    wake();
                }, 60);
                this.idleClipWaiters.push(wake);
            });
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
        this.clearPendingFeedbackHide();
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
        this.notifyIdleClips();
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
        // A remote desktop paste holds the transcript on the clipboard for a
        // few seconds: stay up until the user's clipboard is back, so the
        // pill can say so (at most 4 s more).
        let waited = 0;
        const fire = () => {
            this.hideTimer = null;
            void invoke<boolean>("clipboard_restore_pending").catch(() => false).then(pending => {
                if (sessionId !== this.sessionId || this.hideTimer) return;
                if (pending && waited < 4000) {
                    waited += 250;
                    this.hideTimer = setTimeout(fire, 250);
                    return;
                }
                if (waited > 0) {
                    // Long enough to read "Clipboard restored".
                    this.hideTimer = setTimeout(() => { this.hideTimer = null; void this.hide(sessionId); }, 900);
                    waited = 0;
                    return;
                }
                void this.hide(sessionId);
            });
        };
        this.hideTimer = setTimeout(fire, delay);
    }

    /**
     * Non-clip overlay feedback (meeting dictation, model_loading, no_model).
     * Serialized on the same IPC chain as `emit`/`hide` so phases stay ordered,
     * while not counting as an overlay clip or waiting on `busy()` to hide.
     */
    feedback(phase: string, autoHideMs?: number): Promise<void> {
        if (!this.activity.enableOverlayRef.current) return Promise.resolve();
        this.clearPendingFeedbackHide();
        const sessionId = this.sessionId;
        const engine = this.activity.activeEngineRef.current;
        if (autoHideMs !== undefined && phase !== "hidden") {
            this.feedbackHideTimer = setTimeout(() => {
                this.feedbackHideTimer = null;
                if (sessionId !== this.sessionId) return;
                void this.feedback("hidden");
            }, autoHideMs);
        }
        return this.enqueue(sessionId, async () => {
            if (phase === "hidden") {
                await invoke("hide_overlay").catch(() => {});
                if (sessionId !== this.sessionId) return;
                await invoke("set_overlay_state", { phase: "hidden", engine }).catch(() => {});
                return;
            }
            await invoke("set_overlay_state", { phase, engine }).catch(() => {});
            if (sessionId !== this.sessionId) return;
            await invoke("show_overlay").catch(() => {});
        });
    }
}
