import { useAudioWaveform } from "./dictation/useAudioWaveform";
import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import "./OverlayApp.css";
import { EVENTS } from "./events";

export type Phase =
    | "recording"
    | "paused"
    | "transcribing"
    | "correcting"
    | "done"
    | "too_short"
    | "paste_failed"
    | "cancelled"
    | "no_model"
    | "model_loading"
    | "nothing_heard"
    /** Speech was heard but couldn't be transcribed; the audio is in History. */
    | "transcription_failed"
    /** A hotkey start was refused; the reason is in the app's window. */
    | "start_failed";

interface Payload {
    profile?: string;
    phase: Phase | "hidden";
    text?: string;
    ms?: number;
    engine?: string | null;
    /** Earlier dictations not yet pasted behind this one. */
    queued?: number;
    /** Of `queued`, those already transcribed and only waiting to paste. */
    waiting?: number;
    /** The user's replacements and vocabulary terms a pasted dictation used. */
    words?: string[];
    /** The paste has put the user's previous clipboard back. */
    clipboard_restored?: boolean;
}

const BAR_COUNT = 21;

function formatElapsed(ms: number) {
    const totalSeconds = Math.max(0, Math.floor(ms / 1000));
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

function formatLatency(ms: number | null) {
    if (ms == null) return "--";
    return ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${ms}ms`;
}

function getStatusLabel(phase: Phase) {
    switch (phase) {
        case "recording":
            return "Listening";
        case "paused":
            return "Paused";
        case "transcribing":
            return "Transcribing…";
        case "correcting":
            return "Polishing…";
        case "done":
            return "Pasted";
        case "too_short":
            return "Too short";
        case "paste_failed":
            // With the next step: the text is kept in Taurscribe's recent dictations.
            return "Not pasted · see Taurscribe";
        case "cancelled":
            return "Discarded";
        case "no_model":
            return "No model loaded";
        case "model_loading":
            return "Loading model…";
        case "nothing_heard":
            return "Nothing heard";
        case "transcription_failed":
            return "Failed · audio saved";
        case "start_failed":
            return "Couldn't start";
    }
}

export function OverlayApp() {
    const [phase, setPhase] = useState<Phase>("recording");
    const [overlayActive, setOverlayActive] = useState(false);
    const [profile, setProfile] = useState<string | undefined>();
    const [queued, setQueued] = useState(0);
    const [waiting, setWaiting] = useState(0);
    const [words, setWords] = useState<string[]>([]);
    const [latencyMs, setLatencyMs] = useState<number | null>(null);
    const [elapsedMs, setElapsedMs] = useState(0);
    // The microphone is open but has sent no sound yet (a Bluetooth headset connecting).
    const [micWaiting, setMicWaiting] = useState<MicSilence | null>(null);
    const [micSwitched, setMicSwitched] = useState(false);
    const [clipboardRestored, setClipboardRestored] = useState(false);
    const [lowMemory, setLowMemory] = useState<LowMemory | null>(null);
    // "waiting": not said while recording yet; the next recording shows it for a moment.
    const [lowMemoryNews, setLowMemoryNews] = useState<"waiting" | "showing" | null>(null);
    const levels = useAudioWaveform(overlayActive && phase === "recording", BAR_COUNT);
    const sessionStartedAtRef = useRef(Date.now());
    const pauseStartedAtRef = useRef<number | null>(null);
    const pausedTotalMsRef = useRef(0);
    const previousPhaseRef = useRef<Phase | "hidden">("hidden");
    const isOverlayActiveRef = useRef(false);

    useEffect(() => {
        let disposed = false;
        let unlisten: (() => void) | undefined;
        listen<MicSilence | null>(EVENTS.micWaiting, event => setMicWaiting(event.payload)).then(fn => {
            if (disposed) fn(); else unlisten = fn;
        });
        return () => {
            disposed = true;
            if (unlisten) unlisten();
        };
    }, []);

    useEffect(() => {
        let disposed = false;
        let unlisten: (() => void) | undefined;
        let timer: ReturnType<typeof setTimeout> | undefined;
        listen(EVENTS.micSwitched, () => {
            setMicSwitched(true);
            clearTimeout(timer);
            timer = setTimeout(() => setMicSwitched(false), MIC_SWITCHED_MS);
        }).then(fn => {
            if (disposed) fn(); else unlisten = fn;
        });
        return () => {
            disposed = true;
            clearTimeout(timer);
            unlisten?.();
        };
    }, []);

    useEffect(() => {
        let disposed = false;
        let unlisten: (() => void) | undefined;
        listen<LowMemory | null>(EVENTS.lowMemory, event => {
            setLowMemory(event.payload);
            setLowMemoryNews(event.payload ? "waiting" : null);
        }).then(fn => {
            if (disposed) fn(); else unlisten = fn;
        });
        return () => {
            disposed = true;
            unlisten?.();
        };
    }, []);

    const recording = overlayActive && phase === "recording";
    useEffect(() => {
        if (recording) setLowMemoryNews(news => news === "waiting" ? "showing" : news);
        else setLowMemoryNews(news => news === "showing" ? null : news);
    }, [recording, lowMemory]);
    useEffect(() => {
        if (lowMemoryNews !== "showing") return;
        const timer = setTimeout(() => setLowMemoryNews(null), LOW_MEMORY_MS);
        return () => clearTimeout(timer);
    }, [lowMemoryNews, lowMemory]);

    useEffect(() => {
        let unlisten: (() => void) | undefined;
        let disposed = false;
        let revision = 0;
        const applyPayload = (payload: Payload) => {
            if (disposed) return;
            if (payload.phase === "hidden") {
                isOverlayActiveRef.current = false;
                setOverlayActive(false);
                // A session can end without a closing mic-waiting event: don't carry it into the next.
                setMicWaiting(null);
                previousPhaseRef.current = "hidden";
                return;
            }

            isOverlayActiveRef.current = true;
            setOverlayActive(true);

            if (typeof payload.ms === "number") {
                setLatencyMs(payload.ms);
            } else if (payload.phase !== "done") {
                setLatencyMs(null);
            }

            if (payload.phase === "recording") {
                if (previousPhaseRef.current === "paused" && pauseStartedAtRef.current) {
                    pausedTotalMsRef.current += Date.now() - pauseStartedAtRef.current;
                    pauseStartedAtRef.current = null;
                } else if (previousPhaseRef.current !== "recording") {
                    sessionStartedAtRef.current = Date.now();
                    pausedTotalMsRef.current = 0;
                    pauseStartedAtRef.current = null;
                    setElapsedMs(0);
                }
            }

            if (payload.phase === "paused" && previousPhaseRef.current !== "paused") {
                pauseStartedAtRef.current = Date.now();
            }

            if (payload.phase !== "paused" && previousPhaseRef.current === "paused" && pauseStartedAtRef.current) {
                pausedTotalMsRef.current += Date.now() - pauseStartedAtRef.current;
                pauseStartedAtRef.current = null;
            }

            previousPhaseRef.current = payload.phase;
            setProfile(payload.profile);
            setQueued(payload.queued ?? 0);
            setWaiting(payload.waiting ?? 0);
            setWords(payload.phase === "done" ? payload.words ?? [] : []);
            setClipboardRestored(payload.phase === "done" && payload.clipboard_restored === true);
            setPhase(payload.phase);
        };
        listen<Payload>(EVENTS.overlayState, event => { revision += 1; applyPayload(event.payload); }).then(fn => {
            if (disposed) {fn();return;}
            unlisten = fn;
            const observed = revision;
            void invoke<Payload | null>("get_overlay_state").then(payload => {
                if (!disposed && revision === observed && payload) applyPayload(payload);
            }).catch(() => {});
        });

        return () => {
            disposed = true;
            if (unlisten) unlisten();
        };
    }, []);

    useEffect(() => {
        if (!overlayActive || (phase !== "recording" && phase !== "paused")) return;

        const tick = () => {
            const pauseMs = phase === "paused" && pauseStartedAtRef.current
                ? Date.now() - pauseStartedAtRef.current
                : 0;
            const elapsed = Date.now() - sessionStartedAtRef.current - pausedTotalMsRef.current - pauseMs;
            setElapsedMs(Math.max(0, elapsed));
        };

        tick();
        const interval = setInterval(tick, 250);
        return () => clearInterval(interval);
    }, [phase, overlayActive]);

    // Hidden: draw nothing, so showing the window again never flashes the last
    // dictation's result before the new state arrives.
    if (!overlayActive) return null;
    return <OverlayPill profile={profile} phase={phase} elapsedMs={elapsedMs} latencyMs={latencyMs} levels={levels} queued={queued} waiting={waiting} words={words} micWaiting={micWaiting} micSwitched={micSwitched} clipboardRestored={clipboardRestored} lowMemory={lowMemory} lowMemoryNew={lowMemoryNews === "showing"} />;
}

const PROCESSING = new Set<Phase>(["transcribing", "correcting", "model_loading"]);
const WARNING = new Set<Phase>(["no_model", "too_short", "nothing_heard", "transcription_failed", "paste_failed", "start_failed"]);

function PhaseGlyph({ phase }: { phase: Phase }) {
    if (phase === "recording") return <span className="ov-dot" aria-hidden="true" />;
    if (phase === "paused") {
        return (
            <span className="ov-glyph ov-glyph--pause" aria-hidden="true">
                <svg viewBox="0 0 16 16"><rect x="3.5" y="3" width="3" height="10" rx="1" /><rect x="9.5" y="3" width="3" height="10" rx="1" /></svg>
            </span>
        );
    }
    if (PROCESSING.has(phase)) return <span className="ov-spinner" aria-hidden="true" />;
    if (phase === "done") {
        return (
            <span className="ov-glyph ov-glyph--done" aria-hidden="true">
                <svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="7" /><path d="M4.8 8.2l2.1 2.1 4.3-4.5" /></svg>
            </span>
        );
    }
    if (phase === "cancelled") {
        return (
            <span className="ov-glyph ov-glyph--muted" aria-hidden="true">
                <svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="7" /><path d="M5.6 5.6l4.8 4.8M10.4 5.6l-4.8 4.8" /></svg>
            </span>
        );
    }
    return (
        <span className="ov-glyph ov-glyph--warn" aria-hidden="true">
            <svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="7" /><path d="M8 4.6v4.2" /><circle className="ov-glyph-dotfill" cx="8" cy="11.3" r="0.9" /></svg>
        </span>
    );
}

/** Pure view of the overlay capsule; also rendered by the dev preview. */
export type MicSilence = "connecting" | "no_sound" | "asking" | "not_allowed" | "reopen";
/** Why an open microphone is silent (overlay.rs `MicSilence`). */
export const MIC_SILENCE_LABELS: Record<MicSilence, string> = {
    connecting: "Connecting mic…",
    no_sound: "No sound from mic",
    asking: "Allow the mic",
    not_allowed: "Mic not allowed",
    reopen: "Reopen Taurscribe",
};
/** Shown for a moment when a silent microphone was swapped for a working one. */
export const MIC_SWITCHED_LABEL = "Switched mic";
const MIC_SWITCHED_MS = 1500;
/** What the overlay says about memory (low_memory.rs `Notice`). */
export type LowMemory = "memory" | "graphics" | "memory_smaller" | "graphics_smaller" | "full" | "returned";
export const LOW_MEMORY_LABELS: Record<LowMemory, string> = {
    memory: "Low memory · slower",
    graphics: "Low VRAM · slower",
    memory_smaller: "Low memory · small model",
    graphics_smaller: "Low VRAM · small model",
    full: "Memory full · close apps",
    returned: "Back to your model",
};
const LOW_MEMORY_MS = 2500;
function saysLowMemory(phase: Phase, notice: LowMemory, isNew: boolean): boolean {
    if (phase === "recording") return isNew;
    if (phase === "transcribing" || phase === "model_loading") return notice !== "returned";
    return notice === "full" && (phase === "transcription_failed" || phase === "no_model" || phase === "start_failed");
}
/** Replaces "Pasted" once the paste has put the user's clipboard back. */
export const CLIPBOARD_RESTORED_LABEL = "Clipboard restored";

export function OverlayPill({ profile, phase, elapsedMs, latencyMs, levels, queued = 0, waiting = 0, words = [], micWaiting = null, micSwitched = false, clipboardRestored = false, lowMemory = null, lowMemoryNew = false }: {
    profile?: string;
    phase: Phase;
    elapsedMs: number;
    latencyMs: number | null;
    levels: number[];
    /** Earlier dictations not yet pasted. */
    queued?: number;
    /** Of `queued`, those already transcribed and only waiting to paste. */
    waiting?: number;
    /** Shown after "Pasted": the user's words this dictation used. */
    words?: string[];
    /** The microphone is open but has sent no sound yet. */
    micWaiting?: MicSilence | null;
    /** The recording just moved to another microphone. */
    micSwitched?: boolean;
    /** The paste has put the user's previous clipboard back. */
    clipboardRestored?: boolean;
    /** What to say about memory, if anything. */
    lowMemory?: LowMemory | null;
    /** It just became so: said once in place of the waveform. */
    lowMemoryNew?: boolean;
}) {
    const ready = Math.min(waiting, queued);
    const queueTitle = ready === queued
        ? `${queued} earlier ${queued === 1 ? "clip" : "clips"} transcribed, pasting when you stop`
        : ready > 0
            ? `${queued - ready} still transcribing, ${ready} transcribed and pasting when you stop`
            : `${queued} earlier ${queued === 1 ? "clip" : "clips"} still transcribing`;
    const isLive = phase === "recording" || phase === "paused";
    const isDone = phase === "done";
    const tone = isLive ? "live" : PROCESSING.has(phase) ? "busy" : isDone ? "ok" : WARNING.has(phase) ? "warn" : "muted";
    const lowLabel = lowMemory && saysLowMemory(phase, lowMemory, lowMemoryNew) ? LOW_MEMORY_LABELS[lowMemory] : null;
    // A memory notice needs the room of the timer and the queue for a moment.
    const showsTime = isLive && !lowLabel;
    const usedWords = isDone ? words : [];
    // The words it used say more; otherwise "Clipboard restored" replaces "Pasted".
    const restoredLabel = isDone && clipboardRestored && !usedWords.length;
    const wordsTitle = usedWords.length ? `Used your words: ${usedWords.join(", ")}` : undefined;
    const status = isDone
        ? `Transcription finished in ${formatLatency(latencyMs)}${wordsTitle ? `. ${wordsTitle}` : ""}`
        : isLive ? `Elapsed time ${formatElapsed(elapsedMs)}` : getStatusLabel(phase);

    return (
        <div
            id="overlay-pill"
            data-testid="overlay-pill"
            className={`overlay-pill ov ov--${tone} ov--${phase}`}
            role="status"
            aria-live="polite"
            aria-label={`Recording Overlay: ${getStatusLabel(phase)}${lowLabel ? `. ${lowLabel}` : ""}`}
        >
            {profile && <span style={{position:"absolute",bottom:2,left:40,fontSize:9,maxWidth:170,overflow:"hidden",textOverflow:"ellipsis",whiteSpace:"nowrap"}}>{profile}</span>}
            <PhaseGlyph phase={phase} />

            {phase === "recording" && micSwitched ? (
                <span className="ov-label" data-testid="overlay-mic-switched">{MIC_SWITCHED_LABEL}</span>
            ) : phase === "recording" && micWaiting ? (
                <span className="ov-label" data-testid="overlay-mic-waiting">{MIC_SILENCE_LABELS[micWaiting]}</span>
            ) : isLive && lowLabel ? (
                <span className="ov-label" data-testid="overlay-low-memory">{lowLabel}</span>
            ) : isLive ? (
                <div className="ov-wave" aria-hidden="true">
                    {levels.map((level, index) => (
                        <span
                            key={index}
                            className="ov-bar"
                            style={{ transform: `scaleY(${Math.max(0.08, Math.min(1, level))})` }}
                        />
                    ))}
                </div>
            ) : (
                <span className="ov-label" key={phase} title={wordsTitle} data-testid="overlay-label">
                    {usedWords.length > 2
                        // More than two words: drop "Used" and show a count, so no word is cut mid-way
                        // (the full list stays in the title and the accessible status).
                        ? <><span className="ov-words" data-testid="overlay-words">{usedWords.slice(0, 2).join(", ")}</span> <span className="ov-words-more">+{usedWords.length - 2}</span></>
                        : usedWords.length > 0
                        // The check mark already says it pasted; the pill has room for the words.
                        ? <>Used <span className="ov-words" data-testid="overlay-words">{usedWords.join(", ")}</span></>
                        : restoredLabel ? CLIPBOARD_RESTORED_LABEL
                        : lowLabel ? lowLabel
                        : phase === "transcribing" && queued > 0 ? `Transcribing ${queued + 1} clips…` : getStatusLabel(phase)}
                </span>
            )}

            {isLive && !lowLabel && queued > 0 && (
                <span
                    id="overlay-queue-badge"
                    data-testid="overlay-queue-badge"
                    className="ov-queue"
                    title={queueTitle}
                >
                    {ready < queued
                        ? <span className="ov-queue-spin" aria-hidden="true" />
                        : <svg className="ov-queue-ready" viewBox="0 0 20 20" aria-hidden="true"><path d="M5.5 10.4l3 2.9 6-6.2" /></svg>}
                    {queued}
                </span>
            )}

            <span
                id="overlay-time-label"
                data-testid="overlay-time-label"
                className={`ov-meta${showsTime ? "" : " ov-meta--empty"}`}
                aria-label={`Overlay status: ${status}`}
            >
                {/* Done says just "Pasted"; the time it took stays in the accessible status. */}
                {showsTime ? formatElapsed(elapsedMs) : ""}
            </span>
        </div>
    );
}
