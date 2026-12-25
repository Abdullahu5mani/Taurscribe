import { useSyncedRef } from "../shared/useSyncedRef";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { IconMic, IconPause, IconPlay, IconRecord, IconStop, IconUsers, IconWarning, IconX } from "../shared/Icons";
import "./InPersonPanel.css";
import { EVENTS } from "../events";

import { VoiceEnrollment, type MyVoiceStatus } from "./VoiceEnrollment";
export { VOICE_PASSAGE, type MyVoiceStatus } from "./VoiceEnrollment";

/** Settings key: the voice setup was offered once (set up or skipped). */
export const VOICE_PROMPTED_KEY = "in_person_voice_prompted";
/** Settings key: the last "who's talking" choice (1 = just one person). */
export const SPEAKERS_KEY = "in_person_speakers";

interface Props {
    isRecording: boolean;
    /** The recording running is an in-person meeting (not a dictation or call). */
    isInPersonRecording: boolean;
    isPaused: boolean;
    isProcessing: boolean;
    /** Speaker separation (Nemotron) is downloaded. */
    separatorInstalled: boolean;
    /** `speakers` is 1 when the user said only one person talks. */
    onStart: (speakers?: number) => void;
    onStop: () => void;
    onPause: () => void;
    onResume: () => void;
    onOpenModelSettings: () => void;
    /** Closes the section (when not recording). */
    onClose: () => void;
    /** Recording time so far without pauses, and the live transcript so far:
     * the section can be closed and reopened (another tab) mid-recording. */
    getRecordingMs: () => number;
    getLiveTranscript: () => string;
    /** settings.json, for remembering that the voice setup was offered. */
    getSetting: (key: string) => Promise<unknown>;
    setSetting: (key: string, value: unknown) => Promise<void>;
}

/** Below this microphone level the room counts as quiet. */
const QUIET_LEVEL = 0.08;
/** How long it must stay quiet before the hint says so. */
const QUIET_AFTER_MS = 4000;

function formatClock(ms: number) {
    const s = Math.floor(ms / 1000);
    const h = Math.floor(s / 3600);
    const mm = String(Math.floor((s % 3600) / 60)).padStart(2, "0");
    const ss = String(s % 60).padStart(2, "0");
    return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

/**
 * In-person recording, at the top of the Meetings tab: records a meeting in a
 * room on one microphone. On Stop it closes; the backend tells the speakers
 * apart and the meeting appears in the list like a call (Meetings shows the
 * processing and opens the review).
 */
export function InPersonPanel({
    isRecording, isInPersonRecording, isPaused, isProcessing, separatorInstalled,
    onStart, onStop, onPause, onResume, onOpenModelSettings, onClose, getRecordingMs, getLiveTranscript, getSetting, setSetting,
}: Props) {
    const [voice, setVoice] = useState<MyVoiceStatus | null>(null);
    const [setupOpen, setSetupOpen] = useState(false);
    const [lines, setLines] = useState<{ text: string; atMs: number }[]>([]);
    const [level, setLevel] = useState(0);
    const [quiet, setQuiet] = useState(false);
    const [onePerson, setOnePerson] = useState(false);
    const [elapsedMs, setElapsedMs] = useState(0);
    const feedRef = useRef<HTMLDivElement>(null);
    const recording = isRecording && isInPersonRecording;
    const busyElsewhere = isRecording && !isInPersonRecording;

    useEffect(() => {
        invoke<MyVoiceStatus>("get_my_voice").then(setVoice).catch(() => setVoice(null));
        getSetting(SPEAKERS_KEY).then((v) => setOnePerson(v === 1)).catch(() => {});
        // eslint-disable-next-line react-hooks/exhaustive-deps -- read once when the section opens
    }, []);
    const chooseOnePerson = (one: boolean) => {
        setOnePerson(one);
        void setSetting(SPEAKERS_KEY, one ? 1 : null).catch(() => {});
    };
    const speakers = onePerson ? 1 : undefined;

    // Live transcript and level of this recording only.
    // The parent passes new getter functions each render; read the latest through refs
    // so the subscription below is set up once per recording.
    const liveTranscriptRef = useSyncedRef(getLiveTranscript);
    const recordingMsRef = useSyncedRef(getRecordingMs);
    useEffect(() => {
        if (!recording) return;
        const sofar = liveTranscriptRef.current().trim();
        setLines(sofar ? [{ text: sofar, atMs: 0 }] : []);
        const offChunk = listen<{ text: string }>(EVENTS.transcriptionChunk, (e) => {
            const text = e.payload.text?.trim();
            if (text) setLines((prev) => [...prev, { text, atMs: recordingMsRef.current() }]);
        });
        // "Quiet" only after a few seconds without sound: pauses between words
        // dip below the threshold many times a second, and the hint flickered.
        let lastHeard = Date.now();
        const offLevel = listen<number>(EVENTS.audioLevel, (e) => {
            setLevel(e.payload);
            const now = Date.now();
            if (e.payload >= QUIET_LEVEL) lastHeard = now;
            setQuiet(now - lastHeard >= QUIET_AFTER_MS);
        });
        return () => {
            offChunk.then((f) => f());
            offLevel.then((f) => f());
            setLevel(0);
            setQuiet(false);
        };
    }, [recording, liveTranscriptRef, recordingMsRef]);

    // Recording time, not counting pauses.
    useEffect(() => {
        if (!recording) return;
        setElapsedMs(getRecordingMs());
        const id = setInterval(() => setElapsedMs(getRecordingMs()), 250);
        return () => clearInterval(id);
        // eslint-disable-next-line react-hooks/exhaustive-deps -- getRecordingMs is read fresh on every tick
    }, [recording]);

    // The feed fits what's been said; once it's full it scrolls, and only then
    // fades its top edge.
    const [feedScrolls, setFeedScrolls] = useState(false);
    useEffect(() => {
        const feed = feedRef.current;
        if (!feed) return;
        setFeedScrolls(feed.scrollHeight > feed.clientHeight + 1);
        feed.scrollTo({ top: feed.scrollHeight, behavior: "smooth" });
    }, [lines]);

    const stop = () => {
        onStop();
        onClose();
    };
    const closeSetup = async (startAfter: boolean) => {
        setSetupOpen(false);
        await setSetting(VOICE_PROMPTED_KEY, true);
        if (startAfter) onStart(speakers);
    };
    // The voice setup is offered once, the first time this records.
    const start = async () => {
        if (voice && !voice.enrolled && !(await getSetting(VOICE_PROMPTED_KEY))) {
            setSetupOpen(true);
            return;
        }
        onStart(speakers);
    };

    if (setupOpen) {
        return (
            <div className="inperson-panel" data-testid="inperson-panel">
                <VoiceSetup
                    voice={voice}
                    onSaved={(v) => setVoice(v)}
                    onDone={(startAfter) => void closeSetup(startAfter)}
                    onOpenModelSettings={onOpenModelSettings}
                />
            </div>
        );
    }

    return (
        <div className="inperson-panel" data-testid="inperson-panel">
            {!separatorInstalled && (
                <div className="inperson-note inperson-note--warn" data-testid="inperson-separator-missing">
                    <IconWarning size={14} />
                    <span>Recording a meeting needs the Meeting speakers download, which tells the people in the room apart.</span>
                    <button id="inperson-separator-download-btn" data-testid="inperson-separator-download-btn" type="button" className="inperson-link" onClick={onOpenModelSettings}>Download</button>
                </div>
            )}

            <div className={`inperson-stage${recording ? " inperson-stage--live" : ""}`}>
                <div className="inperson-stage-head">
                    <div className="inperson-title">
                        <IconUsers size={16} />
                        <span>{recording ? (isPaused ? "Paused" : "Recording in person") : "In-person meeting"}</span>
                        {recording && <span className="inperson-clock" data-testid="inperson-clock">{formatClock(elapsedMs)}</span>}
                    </div>
                    <div className="inperson-actions">
                        {recording ? (
                            <>
                                <button id="inperson-pause-btn" data-testid="inperson-pause-btn" type="button" className="inperson-btn" onClick={isPaused ? onResume : onPause}>
                                    {isPaused ? <IconPlay size={13} /> : <IconPause size={13} />}
                                    <span>{isPaused ? "Resume" : "Pause"}</span>
                                </button>
                                <button id="inperson-stop-btn" data-testid="inperson-stop-btn" type="button" className="inperson-btn inperson-btn--stop" onClick={stop}>
                                    <IconStop size={13} />
                                    <span>Stop</span>
                                </button>
                            </>
                        ) : (
                            <button id="inperson-record-btn" data-testid="inperson-record-btn"
                                type="button"
                                className="inperson-btn inperson-btn--record"

                                onClick={() => void start()}
                                disabled={busyElsewhere || isProcessing || !separatorInstalled}
                                title={busyElsewhere ? "Stop the current recording first" : !separatorInstalled ? "Install Meeting speakers first" : undefined}
                            >
                                <IconRecord size={13} />
                                <span>Start recording</span>
                            </button>
                        )}
                        {!recording && (
                            <button id="inperson-close-btn" data-testid="inperson-close-btn" type="button" className="inperson-icon-btn" onClick={onClose} aria-label="Close">
                                <IconX size={14} />
                            </button>
                        )}
                    </div>
                </div>

                {!recording && (
                    <div id="inperson-people" data-testid="inperson-people" className="inperson-people" role="radiogroup" aria-label="Who's talking">
                        <span className="inperson-people-label">Who's talking</span>
                        <button type="button" role="radio" aria-checked={!onePerson} id="inperson-people-several" data-testid="inperson-people-several"
                            className={`inperson-people-opt${!onePerson ? " is-on" : ""}`} onClick={() => chooseOnePerson(false)}>
                            Several people
                        </button>
                        <button type="button" role="radio" aria-checked={onePerson} id="inperson-people-one" data-testid="inperson-people-one"
                            className={`inperson-people-opt${onePerson ? " is-on" : ""}`} onClick={() => chooseOnePerson(true)}>
                            Just one person
                        </button>
                    </div>
                )}

                {recording && (
                    <div className="inperson-meter" aria-label="Microphone level">
                        <IconMic size={12} />
                        <span className="inperson-meter-track">
                            <span className="inperson-meter-fill" style={{ width: `${Math.round(Math.min(1, level) * 100)}%` }} />
                        </span>
                        <span className="inperson-meter-hint">
                            {isPaused ? "Paused" : quiet ? "Quiet — move the microphone closer to whoever's talking" : "Hearing the room"}
                        </span>
                    </div>
                )}

                {recording ? (
                    <div className={`inperson-feed${feedScrolls ? " inperson-feed--scrolls" : ""}`} ref={feedRef} data-testid="inperson-feed">
                        {lines.length === 0 && <p className="inperson-placeholder">Listening… the transcript appears here as people talk.</p>}
                        {lines.map((line, i) => (
                            <p key={i} className="inperson-line">
                                <span className="inperson-line-time">{formatClock(line.atMs)}</span>
                                <span>{line.text}</span>
                            </p>
                        ))}
                    </div>
                ) : (
                    <p className="inperson-intro">
                        {onePerson
                            ? "Records one person on this computer's microphone, such as a talk, a lecture or a voice memo. When you stop, the whole recording is kept as one speaker and appears below."
                            : "Records everyone in the room on this computer's microphone; put it where everyone can be heard. When you stop, Taurscribe works out who said what (up to about 5 people work best) and the meeting appears below."}
                    </p>
                )}
            </div>

            {!recording && voice && (
                <div className="inperson-voice-row" data-testid="inperson-voice-row">
                    <span>
                        {voice.enrolled ? "Your voice is set up: you're labelled “You” in the transcript." : "Your voice isn't set up: everyone is labelled Speaker 1, 2, …"}
                    </span>
                    <button id="inperson-voice-setup-open-btn" data-testid="inperson-voice-setup-open-btn" type="button" className="inperson-link" onClick={() => setSetupOpen(true)} disabled={isRecording}>
                        {voice.enrolled ? "Redo" : "Set up"}
                    </button>
                </div>
            )}
        </div>
    );
}

/** One-time "read this aloud" setup that saves the user's voiceprint. */
function VoiceSetup({ voice, onSaved, onDone, onOpenModelSettings }: {
    voice: MyVoiceStatus | null;
    onSaved: (v: MyVoiceStatus) => void;
    onDone: (startAfter: boolean) => void;
    onOpenModelSettings: () => void;
}) {
    const [current, setCurrent] = useState<MyVoiceStatus | null>(voice);
    const ready = current?.enrolled || current?.pending;
    return (
        <div className="inperson-setup" data-testid="inperson-voice-setup">
            <VoiceEnrollment idPrefix="inperson" title="Set up your voice"
                description="Everyone in the room is on one microphone. Read this once, and Taurscribe labels you “You” in every in-person meeting. It stays on this computer."
                speakerModel={{ progress: null, onDownload: onOpenModelSettings }}
                onStatus={(v) => { setCurrent(v); onSaved(v); }} />
            <div className="inperson-setup-actions">
                {ready && (
                    <button id="inperson-voice-continue" data-testid="inperson-voice-continue" type="button" className="inperson-btn inperson-btn--record" onClick={() => onDone(true)}>
                        <IconRecord size={13} /><span>Start recording</span>
                    </button>
                )}
                <button id="inperson-voice-skip" data-testid="inperson-voice-skip" type="button" className="inperson-btn" onClick={() => onDone(false)}>
                    {ready ? "Close" : "Skip"}
                </button>
            </div>
        </div>
    );
}
