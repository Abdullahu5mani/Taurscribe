import "./Dictation.css";
import { useAudioWaveform } from "../hooks/useAudioWaveform";
import { useEffect, useRef, useState } from "react";
import { HOTKEY_CHANGED_EVENT, KEY_LABELS, loadHotkeyBinding, type HotkeyBinding } from "../utils/hotkey";

export type DictationPhase = "ready" | "listening" | "paused" | "transcribing";

export function dictationPhase(isRecording: boolean, isPaused: boolean, isProcessing: boolean): DictationPhase {
    return isRecording ? (isPaused ? "paused" : "listening") : isProcessing ? "transcribing" : "ready";
}

/** How long the check stays after a dictation finishes transcribing. */
export const DONE_FLASH_MS = 1600;

/**
 * The top of the Mic screen: what state dictation is in and how to start or
 * finish it. One hint line changes with the state instead of adding lines, so
 * the card keeps its height through idle, recording and transcribing.
 *
 * Each state eases in: the heading slides in, the live waveform turns into a
 * slow working wave while transcribing, and a check draws itself when the
 * text is done. Reduced-motion settings keep all of it still.
 */
export function DictationStatus({ isRecording, isPaused, isProcessing, pendingCount, waitingCount = 0, getRecordingMs, message, noModel = false }: {
    isRecording: boolean; isPaused: boolean; isProcessing: boolean; pendingCount: number;
    /** Of `pendingCount`, dictations already transcribed and only waiting to paste. */
    waitingCount?: number;
    getRecordingMs: () => number; message?: string | null;
    /** The active engine has no speech model, so dictation can't start yet. */
    noModel?: boolean;
}) {
    const levels = useAudioWaveform(isRecording && !isPaused, 15);
    const phase = dictationPhase(isRecording, isPaused, isProcessing);
    const previous = useRef(phase);
    const [justDone, setJustDone] = useState(false);
    useEffect(() => {
        const was = previous.current;
        previous.current = phase;
        if (was !== "transcribing" || phase !== "ready") return;
        setJustDone(true);
        const timer = window.setTimeout(() => setJustDone(false), DONE_FLASH_MS);
        return () => { window.clearTimeout(timer); setJustDone(false); };
    }, [phase]);
    const [binding, setBinding] = useState<HotkeyBinding | null>(null);
    const [elapsed, setElapsed] = useState(0);
    useEffect(() => {
        let alive = true;
        const load = () => { void loadHotkeyBinding().then(value => { if (alive) setBinding(value); }); };
        load();
        window.addEventListener(HOTKEY_CHANGED_EVENT, load);
        return () => { alive = false; window.removeEventListener(HOTKEY_CHANGED_EVENT, load); };
    }, []);
    useEffect(() => {
        if (!isRecording) { setElapsed(0); return; }
        const update = () => setElapsed(Math.max(0, Math.floor(getRecordingMs() / 1000)));
        update();
        const timer = window.setInterval(update, 250);
        return () => window.clearInterval(timer);
    }, [isRecording, isPaused, getRecordingMs]);

    const keys = binding?.keys.map((key, i) => <span key={key}>{i > 0 && <span className="dictation-key-plus">+</span>}<kbd>{KEY_LABELS[key] ?? key}</kbd></span>);
    const toggle = binding?.mode === "toggle";
    const idleNoModel = noModel && phase === "ready";
    const hint = message
        ? <span className="dictation-hint-message">{message}</span>
        : idleNoModel ? <>Download a speech model below to start dictating.</>
        : !binding ? <>Press Record to start dictating.</>
        : isRecording ? <>{toggle ? "Press" : "Release"} {keys} {toggle ? "again " : ""}to finish and paste.</>
        : <>{toggle ? "Press" : "Hold"} {keys} anywhere to dictate.</>;

    const readyCount = Math.min(waitingCount, pendingCount);
    const transcribingCount = pendingCount - readyCount;
    const heading = phase === "paused" ? "Paused" : phase === "listening" ? "Listening" : phase === "transcribing" ? "Transcribing…" : idleNoModel ? "No model downloaded" : "Ready to dictate";
    const working = phase === "transcribing";
    return <div className={`dictation-status dictation-status--${phase}`} data-testid="dictation-status" data-phase={phase}>
        <div className="dictation-status-heading">
            <h2 key={phase} className="dictation-heading">{heading}</h2>
            {justDone && (
                <svg className="dictation-done" data-testid="dictation-done" viewBox="0 0 20 20" aria-hidden="true">
                    <circle cx="10" cy="10" r="8.5" /><path d="M6 10.4l2.7 2.6L14 7.6" />
                </svg>
            )}
            {(isRecording || working) && (
                <span className="dictation-live" key={working ? "working" : "live"}>
                    <span className={`dictation-wave${isPaused ? " dictation-wave--paused" : ""}${working ? " dictation-wave--working" : ""}`} aria-hidden="true">
                        {levels.map((level, i) => <i key={i} style={working ? { animationDelay: `${i * 70}ms` } : { transform: `scaleY(${(3 + level * 22) / 25})` }} />)}
                    </span>
                    {isRecording && <time className="dictation-timer" aria-label="Recording duration">{Math.floor(elapsed / 60)}:{String(elapsed % 60).padStart(2, "0")}</time>}
                </span>
            )}
        {transcribingCount > 0 && (
                <span id="dictation-status-span-1" data-testid="dictation-status-span-1" className="dictation-pending" role="status">
                    <span className="dictation-pending-spin" aria-hidden="true" />{transcribingCount} transcribing
                </span>
            )}
        {readyCount > 0 && (
                <span id="dictation-status-waiting" data-testid="dictation-status-waiting" className="dictation-pending dictation-pending--ready" role="status"
                    title={isRecording ? "Transcribed. Pastes in order when you stop recording." : "Transcribed. Pastes after the dictations before it."}>
                    <svg className="dictation-pending-ready" viewBox="0 0 20 20" aria-hidden="true"><path d="M5.5 10.4l3 2.9 6-6.2" /></svg>{readyCount} waiting to paste
                </span>
            )}
        </div>
        <p key={`${phase}-${message ?? ""}`} id="dictation-status-p-2" data-testid="dictation-status-p-2" className="dictation-shortcut" role="status" aria-atomic="true">{hint}</p>
    </div>;
}
