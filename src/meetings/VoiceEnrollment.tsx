import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { IconCheck, IconMic, IconWarning } from "../shared/Icons";
import "./VoiceEnrollment.css";

/** What `get_my_voice` / `record_my_voice` report (meetings/commands/my_voice.rs). */
export interface MyVoiceStatus {
    enrolled: boolean;
    speech_seconds: number | null;
    created_at: string | null;
    speaker_model_installed: boolean;
    /** Recorded, waiting for the speaker model to download before it's saved. */
    pending?: boolean;
}

interface CommandResult<T> { ok: boolean; data?: T; error?: { code: string; message: string } }

interface Progress { elapsed_ms: number; total_ms: number; level: number; speech_ms?: number; device?: string }

/** Read aloud for the voice setup: about 20 s, with varied sounds. */
export const VOICE_PASSAGE =
    "I'm setting up my voice so Taurscribe can tell when I'm the one speaking in a meeting. " +
    "On Thursday afternoon we moved the budget review to the large room upstairs, and everyone agreed " +
    "to bring their numbers, questions and quick sketches. If the projector fails again, we'll share " +
    "screens from a laptop and keep going.";

/** Speech the backend needs (MIN_SPEECH_SECONDS in my_voice.rs). */
const MIN_SPEECH_MS = 8000;
/** Speech that makes a good voiceprint; the progress bar is full here. */
const GOOD_SPEECH_MS = 15000;
/** Roughly how fast people read the passage aloud, for the highlight. */
const WORDS_PER_SPEECH_SECOND = 3.1;
/** Below this level for a while, the mic probably isn't hearing the user. */
const QUIET_LEVEL = 0.006;
const METER_BARS = 18;

const PASSAGE_WORDS = VOICE_PASSAGE.split(" ");

type Phase = "loading" | "idle" | "recording" | "finishing" | "saved" | "pending" | "error";

/** 0–1 for the meter: speech RMS is small, so a log scale reads naturally. */
export function meterLevel(rms: number): number {
    if (!(rms > 0)) return 0;
    return Math.min(1, Math.log10(1 + rms * 100) / Math.log10(31));
}

/** How many words of the passage have probably been read. */
export function wordsRead(speechMs: number): number {
    return Math.min(PASSAGE_WORDS.length, Math.floor((speechMs / 1000) * WORDS_PER_SPEECH_SECOND));
}

const seconds = (ms: number) => Math.floor(ms / 1000);

/**
 * "Your voice": the user reads a passage aloud once and Taurscribe saves a
 * voiceprint, so in-person meetings label them. Shows the passage up front,
 * a live level meter and how much speech it has heard, and lets them finish
 * early or record again. Works before the speaker model has downloaded: the
 * recording waits and is saved when the model arrives.
 */
export function VoiceEnrollment({
    idPrefix, title = "Your voice", description, speakerModel, disabled, onStatus,
}: {
    idPrefix: string;
    title?: string;
    description: string;
    /** The speaker model's download, when it isn't installed yet. */
    speakerModel?: { progress: { pct: number; label: string } | null; onDownload?: () => void };
    /** Recording is unavailable (another recording is running). */
    disabled?: boolean;
    onStatus?: (status: MyVoiceStatus) => void;
}) {
    const [phase, setPhase] = useState<Phase>("loading");
    const [status, setStatus] = useState<MyVoiceStatus | null>(null);
    const [progress, setProgress] = useState<Progress>({ elapsed_ms: 0, total_ms: 1, level: 0 });
    const [quietMs, setQuietMs] = useState(0);
    const [error, setError] = useState("");
    const [confirmDelete, setConfirmDelete] = useState(false);
    const lastTick = useRef(0);
    const recordingRef = useRef(false);
    recordingRef.current = phase === "recording";
    const onStatusRef = useRef(onStatus);
    onStatusRef.current = onStatus;

    const apply = (s: MyVoiceStatus) => {
        setStatus(s);
        onStatusRef.current?.(s);
        setPhase(s.enrolled ? "saved" : s.pending ? "pending" : "idle");
    };

    useEffect(() => {
        invoke<MyVoiceStatus>("get_my_voice")
            .then((s) => s ? apply(s) : setPhase("idle"))
            .catch(() => setPhase("idle"));
        // A recording made before the speaker model downloaded is saved later.
        const off = listen<{ ok: boolean; status?: MyVoiceStatus; error?: string }>(EVENTS.myVoiceSaved, (e) => {
            if (e.payload.ok && e.payload.status) apply(e.payload.status);
            else { setError(e.payload.error ?? "Couldn't save your voice"); setPhase("error"); }
        });
        return () => {
            off.then((f) => f());
            // Leaving mid-recording (Back, Skip) ends it; enough speech still saves.
            if (recordingRef.current) invoke("stop_my_voice").catch(() => {});
        };
    }, []);

    useEffect(() => {
        if (phase !== "recording") return;
        lastTick.current = 0;
        const off = listen<Progress>(EVENTS.myVoiceProgress, (e) => {
            const p = e.payload;
            const step = lastTick.current ? p.elapsed_ms - lastTick.current : 0;
            lastTick.current = p.elapsed_ms;
            setQuietMs((q) => (p.level < QUIET_LEVEL ? q + step : 0));
            setProgress(p);
        });
        return () => { off.then((f) => f()); };
    }, [phase]);

    const record = async () => {
        setError("");
        setQuietMs(0);
        setProgress({ elapsed_ms: 0, total_ms: 1, level: 0 });
        setPhase("recording");
        try {
            const res = await invoke<CommandResult<MyVoiceStatus>>("record_my_voice");
            if (res?.ok && res.data) apply(res.data);
            else { setError(res?.error?.message ?? "Couldn't save your voice"); setPhase("error"); }
        } catch (e) {
            setError(String(e));
            setPhase("error");
        }
    };

    const remove = async () => {
        if (!confirmDelete) { setConfirmDelete(true); return; }
        setConfirmDelete(false);
        try { apply(await invoke<MyVoiceStatus>("delete_my_voice")); }
        catch (e) { setError(`Couldn't delete your voice: ${String(e)}`); setPhase("error"); }
    };

    const finish = () => {
        setPhase("finishing");
        invoke("stop_my_voice").catch(() => {});
    };

    const speechMs = progress.speech_ms ?? 0;
    const live = phase === "recording" || phase === "finishing";
    const read = live ? wordsRead(speechMs) : 0;
    const level = meterLevel(progress.level);
    const modelMissing = status != null && !status.speaker_model_installed;
    const tooQuiet = phase === "recording" && quietMs >= 2500 && progress.elapsed_ms > 3000;
    const enough = speechMs >= MIN_SPEECH_MS;

    const liveStatus = phase === "finishing" ? "Saving…"
        : tooQuiet ? "It can’t hear you. Speak up or move closer to the microphone."
        : speechMs < 500 ? "Listening… start reading whenever you’re ready."
        : `Listening · ${seconds(speechMs)} s of speech${enough ? " · enough to save" : ""}`;

    return (
        <section className={`venroll${live ? " venroll--live" : ""}`} data-testid={`${idPrefix}-voice`} aria-label={title}>
            <div className="venroll-head">
                <div className="venroll-copy">
                    <span className="venroll-title">{title}</span>
                    <span className="venroll-desc">{description}</span>
                </div>
                {phase === "saved" && (
                    <span className="venroll-ok" data-testid={`${idPrefix}-voice-saved`}><IconCheck size={14} /> Saved</span>
                )}
            </div>

            {phase !== "saved" && phase !== "pending" && (
                <p className="venroll-passage" data-testid={`${idPrefix}-voice-script`} aria-live="off">
                    {live
                        ? PASSAGE_WORDS.map((w, i) => (
                            <span key={i} className={i < read ? "venroll-word venroll-word--read" : "venroll-word"}>{w} </span>
                        ))
                        : VOICE_PASSAGE}
                </p>
            )}

            {live && (
                <div className="venroll-live" data-testid={`${idPrefix}-voice-live`}>
                    <div id={`${idPrefix}-voice-meter`} data-testid={`${idPrefix}-voice-meter`} className="venroll-meter" role="meter" aria-label="Microphone level" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(level * 100)}>
                        <IconMic size={13} />
                        <span className="venroll-bars">
                            {Array.from({ length: METER_BARS }, (_, i) => (
                                <span key={i} className={(i + 0.5) / METER_BARS <= level ? "venroll-bar venroll-bar--on" : "venroll-bar"} />
                            ))}
                        </span>
                    </div>
                    <span className="venroll-progress" aria-hidden="true">
                        <span className={enough ? "venroll-progress-fill venroll-progress-fill--ok" : "venroll-progress-fill"}
                            style={{ width: `${Math.min(100, (speechMs / GOOD_SPEECH_MS) * 100)}%` }} />
                    </span>
                    <span id={`${idPrefix}-voice-status`} className={tooQuiet ? "venroll-status venroll-status--warn" : "venroll-status"} role="status" data-testid={`${idPrefix}-voice-status`}>
                        {liveStatus}
                    </span>
                    {progress.device && <span className="venroll-device">Microphone: {progress.device}</span>}
                </div>
            )}

            {phase === "saved" && status && (
                <p className="venroll-result" data-testid={`${idPrefix}-voice-result`}>
                    {status.speech_seconds != null ? `Made from ${Math.round(status.speech_seconds)} s of clear speech.` : "Your voiceprint is saved."}
                </p>
            )}

            {phase === "pending" && (
                <div className="venroll-result" data-testid={`${idPrefix}-voice-pending`}>
                    <span><IconCheck size={14} /> Recorded. It’s saved as soon as the speaker model finishes downloading.</span>
                    {speakerModel?.progress && (
                        <span className="venroll-download">
                            <span className="venroll-progress"><span className="venroll-progress-fill" style={{ width: `${speakerModel.progress.pct}%` }} /></span>
                            <span>Speaker model · {speakerModel.progress.label}</span>
                        </span>
                    )}
                </div>
            )}

            {phase === "error" && error && (
                <p id={`${idPrefix}-voice-error`} className="venroll-error" role="alert" data-testid={`${idPrefix}-voice-error`}><IconWarning size={14} /> {error}</p>
            )}

            {modelMissing && phase === "idle" && (
                <p className="venroll-note">
                    {speakerModel?.progress
                        ? `The speaker model is downloading (${speakerModel.progress.label}). You can read now; your voice is saved when it finishes.`
                        : "Your voice is saved once the speaker model is downloaded. You can read now."}
                    {!speakerModel?.progress && speakerModel?.onDownload && (
                        <> <button type="button" className="venroll-link" id={`${idPrefix}-voice-download-model-btn`} data-testid={`${idPrefix}-voice-download-model-btn`} onClick={speakerModel.onDownload}>Download it</button></>
                    )}
                </p>
            )}

            <div className="venroll-actions">
                {live ? (
                    <button type="button" className="venroll-btn venroll-btn--primary" id={`${idPrefix}-voice-done-btn`} data-testid={`${idPrefix}-voice-done-btn`}
                        onClick={finish} disabled={phase === "finishing"}>
                        {phase === "finishing" ? "Saving…" : "Done"}
                    </button>
                ) : phase === "saved" || phase === "pending" ? (<>
                    <button type="button" className="venroll-btn" id={`${idPrefix}-voice-again-btn`} data-testid={`${idPrefix}-voice-again-btn`}
                        onClick={() => { setConfirmDelete(false); void record(); }} disabled={disabled}>
                        Record again
                    </button>
                    <button type="button" className="venroll-btn" id={`${idPrefix}-voice-delete-btn`} data-testid={`${idPrefix}-voice-delete-btn`}
                        onClick={() => void remove()} onBlur={() => setConfirmDelete(false)} title="Meetings stop recognising you by voice until you record it again">
                        {confirmDelete ? "Click again to delete" : "Delete my voice"}
                    </button>
                </>) : (
                    <button type="button" className="venroll-btn venroll-btn--primary" id={`${idPrefix}-record-voice-btn`} data-testid={`${idPrefix}-record-voice-btn`}
                        onClick={() => void record()} disabled={disabled || phase === "loading"}>
                        <IconMic size={13} /> {phase === "error" ? "Try again" : "Start reading"}
                    </button>
                )}
                {phase === "idle" && <span className="venroll-hint">About 20 seconds. Read at your normal pace, then press Done.</span>}
            </div>
        </section>
    );
}
