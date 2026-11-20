import { matchAppProfile, type AppProfile } from "../utils/appProfiles";
import type { TrayState } from "../utils/tray";
import { useState, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ModelInfo, GraniteModelInfo, Qwen3ModelInfo } from "./useModels";
import type { ASREngine } from "./useEngineSwitch";
import { wordsUsed } from "../utils/learnedWords";
import { applyDictionary, applySnippets } from "./usePersonalization";
import { isEngineModelLoaded } from "../utils/engineLoader";
import { ensureMeetingPermissions, permissionNotice } from "../utils/meetingPermissions";
import type { DictEntry, SnippetEntry } from "./usePersonalization";
import type { CommandResult, RecordingOutcome, SessionNotice } from "../types/session";
import { isMac } from "../utils/hotkey";
import { log } from "../utils/log";
import { afterTextNotice, pasteFailure, preview, storeFinalText } from "../utils/dictationOutcome";
import { EVENTS } from "../events";

interface UseRecordingParams {
    profilesRef?: React.RefObject<AppProfile[]>;
    activeEngineRef: React.RefObject<ASREngine>;
    models: ModelInfo[];
    graniteModels: GraniteModelInfo[];
    qwen3Models: Qwen3ModelInfo[];
    currentModel: string | null;
    currentGraniteModel: string | null;
    currentQwen3Model: string | null;
    parakeetModels?: Qwen3ModelInfo[];
    currentParakeetModel?: string | null;
    asrBackend: "gpu" | "cpu";
    isFileTranscribingRef?: React.RefObject<boolean>;
    setCurrentModel: (id: string) => void;
    setLoadedEngine: (engine: ASREngine | null) => void;
    enableGrammarLMRef: React.RefObject<boolean>;
    enableDenoiseRef: React.RefObject<boolean>;
    enableOverlayRef: React.RefObject<boolean>;
    muteBackgroundAudioRef: React.RefObject<boolean>;
    transcriptionStyleRef: React.MutableRefObject<string>;
    setHeaderStatus: (msg: string, dur?: number, isProcessing?: boolean) => void;
    setTrayState: (state: TrayState, meeting?: undefined, detail?: string) => Promise<void>;
    setIsSettingsOpen: (open: boolean) => void;
    /** Opens Settings → Models (for a meeting refused without speaker models). */
    openModelSettings?: () => void;
    playStart?: () => void;
    playPaste?: () => void;
    playError?: () => void;
    dictionaryRef: React.RefObject<DictEntry[]>;
    snippetsRef: React.RefObject<SnippetEntry[]>;
    /** The custom vocabulary, to name the user's words in the overlay. */
    vocabularyRef?: React.RefObject<string[]>;
    /** Called after each successful save_transcript_history — lets the parent refresh the history UI. */
    onHistorySaved?: () => void;
    setSessionPhase?: (phase: "idle" | "loading_model" | "recording" | "paused" | "processing" | "success" | "warning" | "error") => void;
    setSessionNotice?: (notice: SessionNotice | null) => void;
    setSessionTranscript?: (transcript: string) => void;
    setSessionLatency?: (latency: number | null) => void;
}

/** `recording-model-loading`: a model loading beside a recording that already started. */
type BackgroundLoadResult = { loading: boolean; model_id?: string; error?: string };

type OverlayPhase =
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

/**
 * Manages recording state and the start/stop recording handlers,
 * including post-processing (grammar LM).
 */
/** A microphone that hasn't opened by now is waiting on a stuck audio system. */
export const SLOW_START_MS = 12_000;
export const AUDIO_STUCK_NOTICE: SessionNotice = isMac ? {
    level: "warning",
    code: "audio_system_stuck",
    title: "macOS audio isn't responding",
    message: "The microphone is taking unusually long to open. If this keeps up, macOS's audio service is stuck: other apps' sound will be stuck too. Restart it in Terminal with \"sudo killall coreaudiod\" (it asks for your password), then try again.",
    sticky: true,
} : {
    level: "warning",
    code: "audio_system_stuck",
    title: "Windows audio isn't responding",
    message: "The microphone is taking unusually long to open. If this keeps up, restart the Windows Audio service (Services → Windows Audio → Restart) or unplug and replug the microphone, then try again.",
    sticky: true,
};

export function useRecording({
    profilesRef,
    activeEngineRef,
    models,
    graniteModels,
    qwen3Models,
    currentModel,
    currentGraniteModel,
    currentQwen3Model,
    parakeetModels = [],
    currentParakeetModel = null,
    asrBackend,
    isFileTranscribingRef,
    setCurrentModel,
    setLoadedEngine,
    enableGrammarLMRef,
    enableDenoiseRef,
    enableOverlayRef,
    muteBackgroundAudioRef,
    transcriptionStyleRef,
    setHeaderStatus,
    setTrayState,
    setIsSettingsOpen,
    openModelSettings,
    playStart,
    playPaste,
    playError,
    dictionaryRef,
    snippetsRef,
    vocabularyRef,
    onHistorySaved,
    setSessionPhase,
    setSessionNotice,
    setSessionTranscript,
    setSessionLatency,
}: UseRecordingParams) {
    const [isRecording, setIsRecording] = useState(false);
    const [isVoiceEnrolling, setIsVoiceEnrolling] = useState(false);
    const isVoiceEnrollingRef = useRef(false);
    const [isPaused, setIsPaused] = useState(false);
    const [isProcessingTranscript, setIsProcessingTranscript] = useState(false);
    const [latestLatency, setLatestLatency] = useState<number | null>(null);

    const isRecordingRef = useRef(false);
    /** True while the running session is a dual-channel meeting recording. */
    const meetingSessionRef = useRef(false);
    const isProcessingTranscriptRef = useRef(false);
    const isPausedRef = useRef(false);
    // Pause/resume commands may settle after Stop or after a new session begins.
    const recordingGenerationRef = useRef(0);
    // The generation of a UI start whose start_recording call is in flight, and
    // the generation the backend's "recording started" event moved it to if
    // that event arrived first (the backend emits it before replying).
    const startInFlightGenerationRef = useRef<number | null>(null);
    const startEventGenerationRef = useRef<number | null>(null);
    const recordingEventVersionRef = useRef(0);
    const recordingSessionRef = useRef(0);
    // Only one Pause/Resume request per generation may be in flight.
    const pauseResumeOperationRef = useRef<number | null>(null);
    const recordingStartTimeRef = useRef(0);
    const hotkeySessionRef = useRef(false);
    const overlayHideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const overlaySessionIdRef = useRef(0);
    const overlayTerminalRef = useRef(false);
    const overlayBatchActiveRef = useRef(false);
    const overlayCommandChainRef = useRef<Promise<void>>(Promise.resolve());
    const liveTranscriptRef = useRef("");
    const callAudioNoticeRef = useRef<string | null>(null);
    const pausedAtRef = useRef<number | null>(null);
    const totalPausedMsRef = useRef(0);

    const clearPendingOverlayHide = () => {
        if (overlayHideTimerRef.current !== null) {
            clearTimeout(overlayHideTimerRef.current);
            overlayHideTimerRef.current = null;
        }
    };

    const getEffectiveRecordingMs = () => {
        const pauseMs = isPausedRef.current && pausedAtRef.current
            ? Date.now() - pausedAtRef.current
            : 0;
        return Date.now() - recordingStartTimeRef.current - totalPausedMsRef.current - pauseMs;
    };

    const settlePauseWindow = () => {
        if (isPausedRef.current && pausedAtRef.current) {
            totalPausedMsRef.current += Date.now() - pausedAtRef.current;
            pausedAtRef.current = null;
        }
    };

    const setProcessingTranscript = (processing: boolean) => {
        isProcessingTranscriptRef.current = processing;
        setIsProcessingTranscript(processing);
    };

    const queueOverlayCommand = (sessionId: number, command: () => Promise<void>) => {
        const queued = overlayCommandChainRef.current
            .catch(() => { })
            .then(async () => {
                if (sessionId !== overlaySessionIdRef.current) return;
                await command();
            });
        overlayCommandChainRef.current = queued.catch(() => { });
        return queued;
    };

    // Dictations stopped but not yet pasted. A new dictation may start while
    // earlier ones are still being transcribed; their text is pasted in the
    // order they were spoken, each waiting for the one before it.
    const pendingClipsRef = useRef(0);
    const [pendingDictations, setPendingDictations] = useState(0);
    // Of those, the ones whose text is ready and only waits to paste: behind a
    // newer recording (nothing pastes while one is held) or an earlier paste.
    const waitingClipsRef = useRef(0);
    const [waitingDictations, setWaitingDictations] = useState(0);
    const pasteTurnRef = useRef<Promise<void>>(Promise.resolve());
    const lastOverlayRef = useRef<{ phase: OverlayPhase; text?: string; ms?: number; words?: string[] } | null>(null);

    /** Earlier dictations not yet pasted, as the overlay counts them. */
    const queuedClips = () =>
        Math.max(0, pendingClipsRef.current - (isRecordingRef.current ? 0 : 1));
    /** Of `queuedClips`, those already transcribed and waiting to paste. */
    const waitingClips = () => Math.min(waitingClipsRef.current, queuedClips());

    const activeProfileRef = useRef<AppProfile | null>(null);
    const targetContextRef = useRef("");
    const emitOverlayState = async (phase: OverlayPhase, text?: string, ms?: number, words?: string[]) => {
        if ((!hotkeySessionRef.current && !overlayBatchActiveRef.current) || !enableOverlayRef.current) return;
        // Completion belongs to the whole queue. An older clip must not turn
        // the newer capture or its unfinished processing into "Pasted".
        if (TERMINAL_OVERLAY_PHASES.has(phase) && (pendingClipsRef.current > 0 || isRecordingRef.current || startingRef.current)) {
            phase = isRecordingRef.current ? (isPausedRef.current ? "paused" : "recording") : "transcribing";
            text = undefined; ms = undefined; words = undefined;
            overlayTerminalRef.current = false;
        } else if (isRecordingRef.current && phase !== "recording" && phase !== "paused") {
            refreshOverlayQueue();
            return;
        }
        const isTerminal = TERMINAL_OVERLAY_PHASES.has(phase);
        if (overlayTerminalRef.current && !isTerminal) return;
        const sessionId = overlaySessionIdRef.current;
        const engine = activeEngineRef.current;
        const profile = activeProfileRef.current?.name;
        const queued = queuedClips();
        const waiting = waitingClips();
        lastOverlayRef.current = { phase, text, ms, words };
        return queueOverlayCommand(sessionId, async () => {
            // State first: a window shown before it draws its last dictation's result.
            await invoke("set_overlay_state", { phase, text, ms, engine, profile, queued, waiting, words }).catch(() => { });
            await invoke("show_overlay").catch(() => { });
        });
    };

    /** Re-sends the overlay's current state when the queue count changes. */
    const refreshOverlayQueue = () => {
        const last = lastOverlayRef.current;
        if (!last || (!hotkeySessionRef.current && !overlayBatchActiveRef.current) || !enableOverlayRef.current) return;
        const sessionId = overlaySessionIdRef.current;
        const engine = activeEngineRef.current;
        const profile = activeProfileRef.current?.name;
        const queued = queuedClips();
        const waiting = waitingClips();
        void queueOverlayCommand(sessionId, async () => {
            await invoke("set_overlay_state", { ...last, engine, profile, queued, waiting }).catch(() => { });
        });
    };

    /**
     * Joins the paste queue: `turn` resolves when every earlier dictation has
     * pasted (or given up) and no newer one is being recorded, so a paste never
     * lands while the hotkey is held; `finish` must run once, on every path.
     */
    const queueClip = () => {
        const previous = pasteTurnRef.current;
        let release = () => { };
        pasteTurnRef.current = new Promise<void>((resolve) => { release = resolve; });
        pendingClipsRef.current += 1;
        setPendingDictations(pendingClipsRef.current);
        let finished = false;
        let waiting = false;
        const setWaiting = (value: boolean) => {
            if (waiting === value || (value && finished)) return;
            waiting = value;
            waitingClipsRef.current += value ? 1 : -1;
            setWaitingDictations(waitingClipsRef.current);
            refreshOverlayQueue();
        };
        const blocked = () => (isRecordingRef.current && !meetingSessionRef.current) ||
            (startingRef.current && startEventGenerationRef.current === null);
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
            pendingClipsRef.current -= 1;
            setPendingDictations(pendingClipsRef.current);
            release();
            refreshOverlayQueue();
        };
        return { turn, finish };
    };

    const hideOverlay = (sessionId = overlaySessionIdRef.current) => {
        const engine = activeEngineRef.current;
        return queueOverlayCommand(sessionId, async () => {
            // Re-check when the serialized command actually executes.
            if (pendingClipsRef.current > 0 || isRecordingRef.current || startingRef.current) return;
            await invoke("hide_overlay").catch(() => { });
            if (sessionId !== overlaySessionIdRef.current || pendingClipsRef.current > 0 || isRecordingRef.current || startingRef.current) return;
            overlayBatchActiveRef.current = false;
            await invoke("set_overlay_state", { phase: "hidden", engine }).catch(() => { });
        });
    };

    const scheduleOverlayHide = (delay: number) => {
        clearPendingOverlayHide();
        if (pendingClipsRef.current > 0 || isRecordingRef.current || startingRef.current) return;
        const sessionId = overlaySessionIdRef.current;
        overlayHideTimerRef.current = setTimeout(() => {
            overlayHideTimerRef.current = null;
            void hideOverlay(sessionId);
        }, delay);
    };

    const resetRecordingSession = () => {
        liveTranscriptRef.current = "";
        setLatestLatency(null);
        setSessionTranscript?.("");
        setSessionLatency?.(null);
        setIsPaused(false);
        isPausedRef.current = false;
        pausedAtRef.current = null;
        totalPausedMsRef.current = 0;
        setIsDualChannelRecording(false);
        setIsInPersonRecording(false);
    };

    const showNotice = (notice: SessionNotice | null) => {
        callAudioNoticeRef.current = notice && ["meeting_audio_unverified", "meeting_audio_recovering", "meeting_audio_fallback", "meeting_audio_failed"].includes(notice.code) ? notice.code : null;
        setSessionNotice?.(notice);
    };

    const commandErrorToNotice = permissionNotice;

    const [isDualChannelRecording, setIsDualChannelRecording] = useState(false);
    // An in-person meeting: one microphone, saved to Meetings like a call.
    const [isInPersonRecording, setIsInPersonRecording] = useState(false);

    useEffect(() => {
        let disposed = false;
        let receivedEvent = false;
        const update = (active: boolean) => {
            isVoiceEnrollingRef.current = active;
            setIsVoiceEnrolling(active);
        };
        const subscription = listen<{ active: boolean }>(EVENTS.voiceEnrollmentState, ({ payload }) => {
            receivedEvent = true;
            if (!disposed) update(payload.active);
        });
        // Subscribe before hydrating so an old status response cannot overwrite
        // a newer transition from a setup running in another window.
        subscription.then(() => invoke<{ active?: boolean }>("get_my_voice"))
            .then(status => { if (!disposed && !receivedEvent) update(status?.active === true); })
            .catch(() => {});
        return () => { disposed = true; subscription.then(unlisten => unlisten()); };
    }, []);

    // Recordings can start or stop outside the UI (control server, tray). Follow
    // the backend so the UI never keeps showing RECORDING for a stopped session.
    useEffect(() => {
        const unlistenPromise = listen<{ is_recording: boolean; is_dual_channel: boolean; is_in_person?: boolean }>(EVENTS.recordingState, (event) => {
            const { is_recording, is_dual_channel, is_in_person = false } = event.payload;
            recordingEventVersionRef.current += 1;
            if (is_recording && !isRecordingRef.current) {
                const startInFlight = startInFlightGenerationRef.current === recordingGenerationRef.current;
                recordingGenerationRef.current += 1;
                // Possibly this start's own event: the start adopts it if its
                // call then succeeds (an external start would have failed it).
                startEventGenerationRef.current = startInFlight ? recordingGenerationRef.current : null;
                recordingSessionRef.current += 1;
                if (isProcessingTranscriptRef.current) {
                    // The earlier dictation finishes in the background; this
                    // start's own hotkey session is set by the start itself.
                    if (!startInFlight) hotkeySessionRef.current = false;
                    setProcessingTranscript(false);
                }
                resetRecordingSession();
                recordingStartTimeRef.current = Date.now();
                showNotice(null);
                setIsRecording(true);
                isRecordingRef.current = true;
                setIsDualChannelRecording(is_dual_channel);
                setIsInPersonRecording(is_in_person);
                meetingSessionRef.current = is_dual_channel || is_in_person;
                setSessionPhase?.("recording");
                void emitOverlayState("recording").catch(() => {});
            } else if (!is_recording) {
                if (callAudioNoticeRef.current) showNotice(null);
                recordingGenerationRef.current += 1;
                if (isRecordingRef.current) {
                    setIsRecording(false);
                    isRecordingRef.current = false;
                    resetRecordingSession();
                }
                if (!isProcessingTranscriptRef.current) {
                    setSessionPhase?.("idle");
                    void setTrayState("ready");
                }
            }
        });
        return () => {
            unlistenPromise.then((unlisten) => unlisten());
        };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- subscribed once; the handlers read current state through refs
    }, []);

    useEffect(() => {
        let disposed = false;
        const subscription = listen<{ status: string; message: string }>(EVENTS.meetingAudioStatus, ({ payload }) => {
            if (disposed || !isRecordingRef.current || !meetingSessionRef.current) return;
            if (payload.status === "restored") {
                const kept = callAudioNoticeRef.current === "meeting_audio_fallback"
                    || callAudioNoticeRef.current === "meeting_audio_failed"
                    || callAudioNoticeRef.current === "meeting_mic_lost";
                if (callAudioNoticeRef.current && !kept) showNotice(null);
                return;
            }
            const retryable = payload.status === "silent";
            const failed = payload.status === "failed";
            const fallback = payload.status === "fallback";
            // The microphone is gone for good but the call is still being recorded.
            const micLost = payload.status === "mic_lost";
            showNotice({
                level: failed ? "error" : "warning",
                code: retryable ? "meeting_audio_unverified" : fallback ? "meeting_audio_fallback" : failed ? "meeting_audio_failed" : micLost ? "meeting_mic_lost" : "meeting_audio_recovering",
                title: retryable ? "Check call audio" : fallback ? "Recording all system audio" : failed ? "Meeting audio stopped" : micLost ? "Your microphone stopped" : "Meeting audio interrupted",
                message: payload.message, sticky: true,
                actions: retryable ? [
                    { id: "retry-call-audio", label: "Retry call audio", onClick: () => {
                        void invoke("retry_meeting_audio_capture").catch(e => showNotice({ level: "error", code: "meeting_audio_retry_failed", title: "Call audio retry failed", message: String(e), sticky: true }));
                    } },
                    { id: "system-audio-settings", label: "Open Audio Recording Settings", onClick: () => { void invoke("open_system_audio_settings").catch(() => {}); } },
                ] : undefined,
            });
        });
        return () => { disposed = true; void subscription.then(unlisten => unlisten()); };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- subscribed once; the handlers read current state through refs
    }, []);

    /** `speakers`: in person, the number of people the user said are in the room. */
    const startRecordingOnce = async (generation: number, fromHotkey = false, audioSource?: string, speakers?: number) => {
        // `generation` can move forward below: a start adopts the generation of
        // its own "recording started" event.
        const isCurrent = () => generation === recordingGenerationRef.current;
        hotkeySessionRef.current = fromHotkey; // tracks hotkey session independent of overlay toggle
        let effectiveAudioSource = audioSource ?? (fromHotkey ? "mic" : undefined);
        if (!effectiveAudioSource) {
            try {
                effectiveAudioSource = await invoke<string>("get_audio_source_mode");
            } catch {
                effectiveAudioSource = "mic";
            }
        }
        if (!isCurrent()) return;
        const isDual = effectiveAudioSource === "dual_channel";
        const isInPerson = effectiveAudioSource === "in_person";
        activeProfileRef.current = null;
        targetContextRef.current = "";
        if (!isDual && !isInPerson && profilesRef?.current?.length) {
            try {
                const context = await invoke<{ active_window?: string }>("get_active_context_preview", { customVocab: [], includeWindow: true });
                if (!isCurrent()) return;
                targetContextRef.current = context?.active_window ?? "";
                const profile = matchAppProfile(profilesRef.current, targetContextRef.current);
                activeProfileRef.current = profile ? { ...profile, vocabulary: [...profile.vocabulary] } : null;
            } catch { /* Unsupported app detection falls back to global settings. */ }
        }

        const isMeeting = isDual || isInPerson;
        if (isDual) {
            try {
                setHeaderStatus("Checking meeting recording permissions…", 15000);
                await ensureMeetingPermissions(isCurrent);
                if (!isCurrent()) return;
            } catch (e) {
                if (!isCurrent()) return;
                setSessionPhase?.("error");
                showNotice(permissionNotice(e as { code?: string; message?: string }, "Meeting recording could not start"));
                setHeaderStatus("Meeting recording needs permission", 6000);
                return;
            }
        }
        setIsDualChannelRecording(isDual);
        setIsInPersonRecording(isInPerson);
        meetingSessionRef.current = isMeeting;
        if (fromHotkey) {
            overlayBatchActiveRef.current = enableOverlayRef.current;
            overlaySessionIdRef.current += 1;
            overlayTerminalRef.current = false;
        }
        const currentEngine = activeEngineRef.current;

        // Make sure the active engine's model is loaded (utils/engineLoader.ts).
        const engineSetup = {
            whisper: {
                installed: models,
                selected: (currentModel ?? "").trim(),
                select: setCurrentModel as ((id: string) => void) | null,
                label: "Whisper model",
                missingHeader: "No Whisper models installed! Please download one.",
                missingNotice: {
                    title: "No Whisper model installed",
                    message: "Download a Whisper model or switch to another installed engine before recording.",
                } as { title: string; message: string } | null,
            },
            granite: {
                installed: graniteModels,
                selected: currentGraniteModel ?? "",
                select: null,
                label: "Granite",
                missingHeader: "No Granite models installed!",
                missingNotice: {
                    title: "Granite is not installed",
                    message: "Download Granite from Settings or switch to another installed engine before recording.",
                },
            },
            qwen3: {
                installed: qwen3Models,
                selected: currentQwen3Model ?? "",
                select: null,
                label: "Qwen3-ASR",
                missingHeader: "No Qwen3-ASR model installed. Download it from Settings.",
                missingNotice: null,
            },
            parakeet: {
                installed: parakeetModels,
                selected: currentParakeetModel ?? "",
                select: null,
                label: "Parakeet",
                missingHeader: "No Parakeet model installed. Download it from Settings.",
                missingNotice: null,
            },
        }[currentEngine];
        if (engineSetup.installed.length === 0) {
            setHeaderStatus(engineSetup.missingHeader, 5000);
            if (engineSetup.missingNotice) {
                showNotice({ level: "warning", code: "model_missing", sticky: true, ...engineSetup.missingNotice });
            }
            setIsSettingsOpen(true);
            return;
        }
        const targetModel = engineSetup.selected || engineSetup.installed[0].id;
        if (!engineSetup.selected) engineSetup.select?.(targetModel);
        const fileHasPriority = isFileTranscribingRef?.current === true;
        if (fileHasPriority) setHeaderStatus("Pausing file transcription at the next chunk…", 60_000);
        // The model is not loaded yet (first use, or it was unloaded to save
        // memory): do not make the user wait. Recording starts at once and the
        // backend loads the model beside it; what is said meanwhile is kept and
        // transcribed as soon as the model is ready.
        let backgroundLoad = false;
        try {
            if (!fileHasPriority && !(await isEngineModelLoaded(currentEngine, targetModel))) {
                if (!isCurrent()) throw new Error("Recording request superseded");
                backgroundLoad = true;
                setHeaderStatus(`Loading ${engineSetup.label}… you can start talking`, 60_000);
                setSessionPhase?.("loading_model");
            }
        } catch (e) {
            if (!isCurrent()) return;
            const error = e as { code?: string; message?: string };
            setHeaderStatus(`Failed to load ${engineSetup.label}: ${error.message}`, 5000);
            setSessionPhase?.("error");
            showNotice(commandErrorToNotice(error, `${engineSetup.label} failed to load`));
            return;
        }

        // A start that ends without its recording (failed or superseded) still
        // records what a background load that ended meanwhile left in memory.
        const settleEarlyBackgroundLoad = () => {
            const early = earlyBackgroundLoadRef.current;
            earlyBackgroundLoadRef.current = null;
            if (early) setLoadedEngine(early.error ? null : currentEngine);
        };
        let mutedByStart = false;
        try {
            await setTrayState("recording");
            if (!isCurrent()) return;
            resetRecordingSession();
            // Play start sound before muting so the app's own audio isn't silenced.
            if (!fileHasPriority) playStart?.();
            if (muteBackgroundAudioRef.current && !isMeeting) {
                await invoke("mute_system_audio").then(() => { mutedByStart = true; })
                    .catch(e => log.warn("mute_system_audio failed:", e));
            }
            if (!isCurrent()) return;
            // Set before the call: the load can finish (or fail) before it replies.
            modelLoadingInBackgroundRef.current = backgroundLoad;
            earlyBackgroundLoadRef.current = null;
            startInFlightGenerationRef.current = generation;
            startEventGenerationRef.current = null;
            let result: CommandResult<string>;
            try {
                const startArgs = {
                    denoise: enableDenoiseRef.current,
                    modelId: targetModel, useGpu: asrBackend === "gpu",
                    engine: currentEngine, backgroundLoad,
                    profileVocabulary: activeProfileRef.current?.vocabulary,
                    audioSource: isDual ? "dual_channel" : isInPerson ? "in_person" : "mic",
                    speakers: isInPerson ? speakers : undefined,
                };
                // Pressed again right after a stop: the last dictation's
                // microphone takes a moment to close. Wait for it (its
                // transcription carries on alongside) rather than failing.
                // Opening the microphone waits on macOS's audio service. When
                // that hangs (it has: only `sudo killall coreaudiod` helped),
                // say so instead of looking stuck.
                const slowStart = setTimeout(() => {
                    if (!isCurrent()) return;
                    setHeaderStatus("Still opening the microphone…", 60_000);
                    showNotice(AUDIO_STUCK_NOTICE);
                }, SLOW_START_MS);
                try {
                    for (let attempt = 0; ; attempt++) {
                        try {
                            result = await invoke<CommandResult<string>>("start_recording", startArgs);
                            break;
                        } catch (error) {
                            if (attempt >= 30 || !String(error).includes("starting or finishing") || !isCurrent()) throw error;
                            await new Promise((resolve) => setTimeout(resolve, 50));
                        }
                    }
                } finally {
                    clearTimeout(slowStart);
                }
            } finally {
                if (startInFlightGenerationRef.current === generation) startInFlightGenerationRef.current = null;
            }
            // The backend announces the recording before replying. When that
            // event won the race and nothing else happened since, it was this
            // start's own: carry on (clear a pending overlay hide, show the
            // loading status, ...) instead of treating the start as superseded.
            if (!isCurrent() && result.ok && startEventGenerationRef.current === recordingGenerationRef.current) {
                generation = recordingGenerationRef.current;
            }
            startEventGenerationRef.current = null;
            if (!isCurrent()) {
                settleEarlyBackgroundLoad();
                return;
            }
            if (!result.ok) throw result.error ?? new Error("Failed to start recording");
            if (fileHasPriority) playStart?.();
            // With a background load the model isn't in memory yet; the
            // "recording-model-loading" result decides (it can still fail).
            if (!backgroundLoad) setLoadedEngine(currentEngine);
            // The command reports the temp file path; users only need to know it started.
            setHeaderStatus("Recording started");
            // A backend event may already have established this session's clock.
            if (!isRecordingRef.current) {
                recordingStartTimeRef.current = Date.now();
                recordingSessionRef.current += 1;
            }
            // The previous dictation, if still being transcribed, now finishes
            // in the background: this session is the one that can be stopped.
            if (isProcessingTranscriptRef.current) setProcessingTranscript(false);
            setIsRecording(true);
            isRecordingRef.current = true;
            setIsDualChannelRecording(isDual);
            setIsInPersonRecording(isInPerson);
            setSessionPhase?.("recording");
            showNotice(null);
            if (backgroundLoad) {
                // A load that ended while start_recording was in flight applies
                // now that the recording is this session's.
                const early = earlyBackgroundLoadRef.current;
                earlyBackgroundLoadRef.current = null;
                if (early) applyBackgroundLoadResultRef.current(early);
                else if (modelLoadingInBackgroundRef.current) setHeaderStatus(`Loading ${engineSetup.label}… keep talking`, 60_000);
            }
            if (fromHotkey) {
                clearPendingOverlayHide();
                if (enableOverlayRef.current) {
                    for (let attempt = 0; attempt < 2; attempt++) {
                        try {
                            await invoke("show_overlay");
                            break;
                        } catch {
                            if (attempt === 1) log.warn("show_overlay failed after retry");
                        }
                    }
                    await new Promise(r => setTimeout(r, 80));
                    emitOverlayState("recording").catch(() => { });
                }
            }
        } catch (e) {
            settleEarlyBackgroundLoad();
            if (!isCurrent()) return;
            const error = e as { code?: string; message?: string };
            const errStr = String(error.message ?? e);
            if ((error.code ?? "").includes("already_recording") || errStr.includes("Already recording")) {
                setHeaderStatus("Recording already in progress", 2000);
                return;
            }
            log.error("Start recording failed:", e);
            setHeaderStatus("Error: " + errStr, 5000);
            if (muteBackgroundAudioRef.current) {
                await invoke("unmute_system_audio").catch(() => {});
            }
            if (!isCurrent()) return;
            playError?.();
            await setTrayState("ready");
            if (!isCurrent()) return;
            setIsRecording(false);
            isRecordingRef.current = false;
            setIsDualChannelRecording(false);
            setIsInPersonRecording(false);
            setSessionPhase?.("error");
            showNotice(error.code === "meeting_models_missing"
                ? {
                    level: "error",
                    code: "meeting_models_missing",
                    title: "Install Meeting speakers first",
                    message: errStr,
                    sticky: true,
                    actions: [{ id: "open-model-settings", label: "Open Models", onClick: () => (openModelSettings ?? (() => setIsSettingsOpen(true)))() }],
                }
                : commandErrorToNotice(error, "Recording failed to start"));
            if (fromHotkey) hideOverlay();
        } finally {
            // A cancelled request can finish muting after Stop already restored
            // audio. Release that late mute unless a live dictation needs it.
            if (mutedByStart && (!isRecordingRef.current || meetingSessionRef.current)) {
                await invoke("unmute_system_audio").catch(() => {});
            }
        }
    };

    // A recording that started while its model was still loading.
    const modelLoadingInBackgroundRef = useRef(false);
    // That load's result when it arrived before start_recording replied (a fast
    // load, or one that failed at once): the recording isn't this session's yet,
    // and a cancel would be refused while the start is still finishing.
    const earlyBackgroundLoadRef = useRef<BackgroundLoadResult | null>(null);
    const cancelRecordingRef = useRef<(() => Promise<void>) | null>(null);
    const applyBackgroundLoadResult = (payload: BackgroundLoadResult) => {
        if (payload.error) {
            // Nothing is in memory: don't show the engine as loaded, and let
            // a later download auto-load it.
            setLoadedEngine(null);
            if (isRecordingRef.current && meetingSessionRef.current) {
                // A meeting can't be redone: keep capturing. On stop the
                // audio is kept (the final pass reports the missing model)
                // so it can be transcribed with another model later.
                setHeaderStatus("The speech model didn't load — the meeting keeps recording and its audio will be kept", 10000);
                showNotice({
                    level: "warning",
                    code: "model_load_failed",
                    title: "Model failed to load",
                    message: `${payload.error}. The meeting is still being recorded; when you stop, its audio is kept so you can transcribe it with another model.`,
                    sticky: true,
                });
                return;
            }
            setHeaderStatus(`Failed to load the model: ${payload.error}`, 6000);
            showNotice(commandErrorToNotice({ code: "model_load_failed", message: payload.error }, "Model failed to load"));
            // A dictation can't be transcribed or pasted: discard it.
            if (isRecordingRef.current) void cancelRecordingRef.current?.();
            return;
        }
        setLoadedEngine(activeEngineRef.current);
        if (isRecordingRef.current) setHeaderStatus("Model loaded — transcribing", 2500);
    };
    const applyBackgroundLoadResultRef = useRef(applyBackgroundLoadResult);
    applyBackgroundLoadResultRef.current = applyBackgroundLoadResult;
    useEffect(() => {
        const unlistenPromise = listen<BackgroundLoadResult>(
            EVENTS.recordingModelLoading,
            ({ payload }) => {
                if (payload.loading) return;
                modelLoadingInBackgroundRef.current = false;
                if (startInFlightGenerationRef.current !== null) {
                    earlyBackgroundLoadRef.current = payload;
                    return;
                }
                applyBackgroundLoadResultRef.current(payload);
            },
        );
        return () => { unlistenPromise.then((fn) => fn()).catch(() => {}); };
    }, []);

    // One start at a time: a second start request (a duplicate tray/hotkey event
    // arriving while the first is still loading a model or opening devices) used
    // to start overlapping recordings.
    const startingRef = useRef(false);
    const handleStartRecording = async (fromHotkey = false, audioSource?: string, speakers?: number) => {
        if (isVoiceEnrollingRef.current) {
            setHeaderStatus("Finish setting up your voice before recording", 4000);
            return;
        }
        // Final transcription runs independently of capture for both dictation
        // and meetings. The native transition only covers device teardown.
        if (startingRef.current || isRecordingRef.current) return;
        startingRef.current = true;
        recordingGenerationRef.current += 1;
        try {
            await startRecordingOnce(recordingGenerationRef.current, fromHotkey, audioSource, speakers);
        } finally {
            startingRef.current = false;
        }
    };

    const handlePauseRecording = async () => {
        if (!isRecordingRef.current || isPausedRef.current || isProcessingTranscriptRef.current) return;
        const generation = recordingGenerationRef.current;
        if (pauseResumeOperationRef.current === generation) return;
        pauseResumeOperationRef.current = generation;
        try {
            const result = await invoke<CommandResult<string>>("pause_recording");
            if (generation !== recordingGenerationRef.current) return;
            if (!result.ok) throw result.error?.message ?? "not paused";
            setIsPaused(true);
            isPausedRef.current = true;
            pausedAtRef.current = Date.now();
            setHeaderStatus("Recording paused", 1500);
            setSessionPhase?.("paused");
            await setTrayState("paused");
            if (generation !== recordingGenerationRef.current) return;
            await emitOverlayState("paused", liveTranscriptRef.current);
        } catch (e) {
            if (generation !== recordingGenerationRef.current) return;
            setHeaderStatus("Couldn't pause recording: " + e, 4000);
        } finally {
            if (pauseResumeOperationRef.current === generation) pauseResumeOperationRef.current = null;
        }
    };

    const handleResumeRecording = async () => {
        if (!isRecordingRef.current || !isPausedRef.current || isProcessingTranscriptRef.current) return;
        const generation = recordingGenerationRef.current;
        if (pauseResumeOperationRef.current === generation) return;
        pauseResumeOperationRef.current = generation;
        try {
            const result = await invoke<CommandResult<string>>("resume_recording");
            if (generation !== recordingGenerationRef.current) return;
            if (!result.ok) throw result.error?.message ?? "not resumed";
            settlePauseWindow();
            setIsPaused(false);
            isPausedRef.current = false;
            setHeaderStatus("Recording resumed", 1500);
            setSessionPhase?.("recording");
            await setTrayState("recording");
            if (generation !== recordingGenerationRef.current) return;
            await emitOverlayState("recording", liveTranscriptRef.current);
        } catch (e) {
            if (generation !== recordingGenerationRef.current) return;
            setHeaderStatus("Couldn't resume recording: " + e, 4000);
        } finally {
            if (pauseResumeOperationRef.current === generation) pauseResumeOperationRef.current = null;
        }
    };

    const handleStopRecording = async () => {
        if (isProcessingTranscriptRef.current) return;
        recordingGenerationRef.current += 1;
        const wasRecording = isRecordingRef.current;
        const wasMeeting = meetingSessionRef.current;
        const wasPaused = isPausedRef.current;
        const pausedAt = pausedAtRef.current;
        const pausedTotal = totalPausedMsRef.current;
        const eventVersion = recordingEventVersionRef.current;
        const session = recordingSessionRef.current;
        const superseded = () => session !== recordingSessionRef.current;
        const setStopProcessing = (value: boolean) => {
            if (!superseded()) setProcessingTranscript(value);
        };
        // Once a newer dictation has started, this one finishes in the
        // background: it still pastes (in turn) and saves its history, but the
        // app's status, tray and notices belong to the newer one.
        const live = () => !superseded();
        const ui = {
            header: (...args: Parameters<typeof setHeaderStatus>) => { if (live()) setHeaderStatus(...args); },
            tray: async (...args: Parameters<typeof setTrayState>) => { if (live()) await setTrayState(...args); },
            phase: (phase: Parameters<NonNullable<typeof setSessionPhase>>[0]) => { if (live()) setSessionPhase?.(phase); },
            notice: (notice: SessionNotice | null) => { if (live()) showNotice(notice); },
            error: () => { if (live()) playError?.(); },
            reset: () => { if (live()) resetRecordingSession(); },
        };
        let stopAccepted = false;
        const currentEngine = activeEngineRef.current;
        const sessionProfile = activeProfileRef.current;
        const sessionContext = targetContextRef.current;
        const processingStartMs = Date.now();
        const isOverlay = hotkeySessionRef.current;              // true for any hotkey session
        const showOverlay = isOverlay && enableOverlayRef.current; // true only when overlay is enabled
        log.debug("[STOP] handleStopRecording called. GrammarLM:", enableGrammarLMRef.current);
        setIsRecording(false);
        isRecordingRef.current = false;
        // A meeting is never pasted, and its stop only returns once the whole
        // meeting is transcribed: it must not hold dictations behind it in the
        // paste queue or count as a clip in the overlay.
        const clip = wasMeeting ? { turn: async () => { }, finish: () => { } } : queueClip();
        settlePauseWindow();
        // Taken now: the time spent processing after Stop is not recording time.
        const recordedMsAtStop = getEffectiveRecordingMs();
        setIsPaused(false);
        isPausedRef.current = false;
        setStopProcessing(true);
        setSessionPhase?.("processing");
        if (showOverlay) {
            emitOverlayState("transcribing", liveTranscriptRef.current).catch(() => { });
        }

        try {
            // The tray only shows progress: stopping doesn't wait for it.
            ui.tray(meetingSessionRef.current ? "processing_meeting" : "processing_speech").catch(() => { });
            // Capture may have stopped elsewhere and a new session started. Stop only this one.
            if (superseded()) return;
            if (currentEngine === "whisper") ui.header("Processing transcription...", 15_000, true);

            const stopResult = await invoke<CommandResult<RecordingOutcome>>("stop_recording");
            if (!stopResult.ok || !stopResult.data) {
                throw stopResult.error ?? new Error("Failed to stop recording");
            }
            stopAccepted = true;
            const outcome = stopResult.data;
            const captureWarning = (outcome.warnings ?? []).join(" ");
            const recovery = outcome.recording_path ? ` Recording retained at ${outcome.recording_path}.` : "";
            const captureNotice: SessionNotice | null = captureWarning
                ? { level: "warning", code: "recording_incomplete", title: "Recording needs attention", message: captureWarning + recovery, sticky: true }
                : null;
            if (wasMeeting && outcome.kind !== "meeting") {
                throw new Error("Meeting processing returned a dictation result; it was not pasted or added to the microphone feed.");
            }
            let finalTrans = outcome.transcript;
            let grammarNotice: SessionNotice | null = null;
            let grammarApplied = false;

            // Meeting recordings belong to the meetings area only: the backend
            // saves and processes them there, and says which kind this was.
            // Never paste a meeting transcript or add it to dictation history.
            if (live()) meetingSessionRef.current = false;
            if (outcome.kind === "meeting") {
                if (muteBackgroundAudioRef.current && live()) {
                    await invoke("unmute_system_audio").catch(() => {});
                }
                ui.reset();
                setStopProcessing(false);
                // The call waited for someone else to talk and nobody did (Discord).
                if (outcome.meeting_id == null && !outcome.recording_path && captureWarning) {
                    await ui.tray("done", undefined, "Nothing saved");
                    ui.phase("idle");
                    ui.notice(null);
                    ui.header(captureWarning, 6000);
                    if (isOverlay) hideOverlay();
                    return;
                }
                await ui.tray("done", undefined, "Meeting saved to Meetings");
                ui.phase(captureNotice ? "warning" : "idle");
                ui.notice(captureNotice);
                ui.header(captureNotice ? "Meeting saved with incomplete audio — check the warning" : "Meeting recording saved to Meetings", 6000);
                if (isOverlay) {
                    hideOverlay();
                }
                return;
            }

            // Apply custom dictionary substitutions (before grammar LLM)
            const recognizedTrans = finalTrans;
            finalTrans = applyDictionary(finalTrans, dictionaryRef.current ?? []);

            // Measured by the backend from the audio captured.
            const recordingDurationMs = outcome.duration_ms ?? recordedMsAtStop;
            // Nothing to paste: say why and end the session.
            const endWithoutText = async (overlayPhase: "too_short" | "nothing_heard", header: string, tray: string, notice: SessionNotice, overlayMs: number) => {
                clip.finish();
                ui.header(header, overlayPhase === "too_short" ? 5000 : 5500);
                if (muteBackgroundAudioRef.current && live()) {
                    await invoke("unmute_system_audio").catch(() => {});
                }
                ui.error();
                ui.reset();
                setStopProcessing(false);
                await ui.tray("nothing_heard", undefined, tray);
                ui.phase("warning");
                ui.notice(captureNotice ?? notice);
                if (showOverlay) {
                    overlayTerminalRef.current = true;
                    await emitOverlayState(overlayPhase);
                    await new Promise(resolve => setTimeout(resolve, overlayMs));
                }
                if (isOverlay) hideOverlay();
            };
            if (outcome.too_short) {
                await endWithoutText("too_short", "Recording too short — try holding a little longer", "Recording too short", {
                    level: "warning",
                    code: "recording_too_short",
                    title: "Recording too short",
                    message: "Hold the hotkey a little longer so the app has enough speech to process.",
                    sticky: true,
                }, 1000);
                return;
            }
            if (!finalTrans.trim()) {
                await endWithoutText("nothing_heard", "Nothing was heard — check your mic input or try again", "Nothing heard — check your microphone", {
                    level: "warning",
                    code: "nothing_heard",
                    title: "Nothing was heard",
                    message: "Check the selected microphone, input level, or background noise and try again.",
                    sticky: true,
                }, 1100);
                return;
            }

            if (enableGrammarLMRef.current && sessionProfile?.style !== "Original") {
                if (showOverlay) {
                    emitOverlayState("correcting", liveTranscriptRef.current).catch(() => { });
                }
                ui.header("Correcting grammar...", 60_000, true);
                void ui.tray("grammar");
                try {
                    const profile = sessionProfile;
                    const activeStyle = profile && profile.style !== "Default" ? profile.style : transcriptionStyleRef.current;
                    finalTrans = await invoke("correct_text", { text: finalTrans, style: activeStyle,
                        vocabulary: profile?.vocabulary, appContext: sessionContext || undefined });
                    grammarApplied = true;
                    ui.header("Transcribed & Corrected!");
                } catch (e) {
                    ui.header("Transcript ready — grammar step failed: " + e, 5000);
                    grammarNotice = {
                        level: "warning",
                        code: "unknown",
                        title: "Grammar correction failed",
                        message: "The transcript is ready, but the grammar correction step failed.",
                        sticky: true,
                    };
                    ui.notice(grammarNotice);
                }
            }

            // Apply text snippets last (after grammar LLM so expansions aren't mangled)
            finalTrans = applySnippets(finalTrans, snippetsRef.current ?? []);

            const totalMs = Date.now() - processingStartMs;
            if (live()) {
                setLatestLatency(totalMs);
                liveTranscriptRef.current = finalTrans;
                setSessionTranscript?.(finalTrans);
                setSessionLatency?.(totalMs);
            }

            // Capture paste result without blocking history/unmute — a failed
            // paste means the transcript is still shown in the UI, just not
            // inserted into the target app.
            let pasteError: string | null = null;
            let usedWords: string[] = [];
            // Earlier dictations paste first, and nothing pastes while a newer
            // one is being recorded.
            await clip.turn();
            try {
                // A meeting started after this dictation stopped. Preserve the
                // result in history without typing into the meeting window.
                if (superseded() && isRecordingRef.current && meetingSessionRef.current) {
                    throw new Error("Paste skipped because a new meeting is recording; transcript saved in history");
                }
                const typeResult = await invoke<CommandResult<null>>("type_text", { text: finalTrans });
                if (!typeResult.ok) {
                    pasteError = typeResult.error?.code ?? typeResult.error?.message ?? "paste_failed";
                }
            } catch (e) {
                pasteError = String(e);
                log.warn("[INSERT] type_text failed:", pasteError);
            }
            clip.finish();

            // The text is in the target app: say so now. Saving to history
            // below takes a moment and is not something to wait on.
            if (!pasteError) {
                playPaste?.();
                if (showOverlay) {
                    overlayTerminalRef.current = true;
                    // Names the replacements and vocabulary terms this dictation used.
                    usedWords = wordsUsed(recognizedTrans, finalTrans, dictionaryRef.current ?? [], vocabularyRef?.current ?? []);
                    await emitOverlayState("done", preview(finalTrans), totalMs, usedWords.length ? usedWords : undefined);
                }
                if (isOverlay) {
                    // Long enough to read the words it used.
                    scheduleOverlayHide(usedWords.length ? 2600 : 1500);
                }
            }
            if (muteBackgroundAudioRef.current && live()) {
                await invoke("unmute_system_audio").catch(e => log.warn("unmute_system_audio failed:", e));
            }

            const activeModelId =
                currentEngine === "whisper" ? currentModel :
                currentEngine === "granite" ? currentGraniteModel :
                currentEngine === "qwen3" ? currentQwen3Model :
                currentEngine === "parakeet" ? currentParakeetModel : null;
            const history = await storeFinalText({
                outcome, text: finalTrans, grammarApplied, processingTimeMs: totalMs, durationMs: recordingDurationMs,
                engine: currentEngine, modelId: activeModelId ?? null, profileName: sessionProfile?.name,
            });
            if (history.saved) onHistorySaved?.();
            const unsavedNotice = afterTextNotice(history, captureNotice, grammarNotice);

            if (pasteError) {
                const { message: headerMsg, code } = pasteFailure(pasteError);
                ui.header(headerMsg, 5000);
                ui.error();
                await ui.tray("paste_failed", undefined, headerMsg);
                ui.phase("warning");
                ui.notice({
                    level: "warning",
                    code,
                    title: "Transcript ready but paste was blocked",
                    message: [headerMsg, unsavedNotice?.message].filter(Boolean).join(" "),
                    sticky: true,
                });
                if (showOverlay) {
                    overlayTerminalRef.current = true;
                    await emitOverlayState("paste_failed", finalTrans);
                }
                if (isOverlay) {
                    scheduleOverlayHide(2000);
                }
            } else {
                // Clear the "Processing transcription..." status only when no
                // grammar LM ran (the grammar branch already set its own message).
                if (!enableGrammarLMRef.current) {
                    ui.header(unsavedNotice ? unsavedNotice.title : "Done!", unsavedNotice ? 6000 : 900);
                }
                await ui.tray("done", undefined, preview(finalTrans));
                ui.phase(unsavedNotice ? "warning" : "success");
                ui.notice(unsavedNotice);
            }

            setStopProcessing(false);
            await ui.tray("ready");
        } catch (e) {
            if (superseded()) return;
            log.error("Stop recording failed:", e);
            const error = e as { code?: string; message?: string };
            const errStr = String(error.message ?? e);
            // A native stop-state event confirms teardown even when final processing fails.
            // Without that event a gate/IPC rejection may have left capture running.
            if (!stopAccepted && error.code !== "not_recording" && !errStr.includes("Not recording")
                && eventVersion === recordingEventVersionRef.current && wasRecording) {
                setIsRecording(true);
                isRecordingRef.current = true;
                setIsPaused(wasPaused);
                isPausedRef.current = wasPaused;
                pausedAtRef.current = pausedAt;
                totalPausedMsRef.current = pausedTotal;
            }
            if (!errStr.includes("Not recording")) {
                setHeaderStatus("Error: " + errStr, 5000);
                if (muteBackgroundAudioRef.current && !isRecordingRef.current) {
                    await invoke("unmute_system_audio").catch(() => {});
                }
                if (superseded()) return;
                playError?.();
                setSessionPhase?.("error");
                showNotice(commandErrorToNotice(error, "Recording failed to stop cleanly"));
            }
            setStopProcessing(false);
            await setTrayState(isRecordingRef.current ? (isPausedRef.current ? "paused" : "recording") : "ready");
            if (superseded()) return;
            if (isRecordingRef.current) setSessionPhase?.(isPausedRef.current ? "paused" : "recording");
            if (isOverlay && !isRecordingRef.current) {
                overlayTerminalRef.current = true;
                hideOverlay();
            }
        } finally {
            clip.finish();
            if (overlayBatchActiveRef.current && !overlayHideTimerRef.current) scheduleOverlayHide(1500);
            if (session === recordingSessionRef.current) {
                if (muteBackgroundAudioRef.current && !isRecordingRef.current) {
                    invoke("unmute_system_audio").catch(e => log.warn("unmute_system_audio failed:", e));
                }
                if (!startingRef.current && pendingClipsRef.current === 0) hotkeySessionRef.current = false;
            }
        }
    };

    const handleCancelRecording = async () => {
        const isOverlay = hotkeySessionRef.current;
        const showOverlay = isOverlay && enableOverlayRef.current;
        if ((!isRecordingRef.current && !isPausedRef.current) || isProcessingTranscriptRef.current) return;

        clearPendingOverlayHide();
        const session = recordingSessionRef.current;
        const isCurrent = () => session === recordingSessionRef.current;
        setProcessingTranscript(true);
        try {
            const result = await invoke<CommandResult<null>>("cancel_recording");
            if (!isCurrent()) return;
            if (!result.ok) throw result.error ?? new Error("Failed to cancel recording");
            recordingGenerationRef.current += 1;
            if (muteBackgroundAudioRef.current) {
                await invoke("unmute_system_audio").catch(() => {});
            }
            if (!isCurrent()) return;
            setIsRecording(false);
            isRecordingRef.current = false;
            setProcessingTranscript(false);
            await setTrayState("cancelled");
            if (!isCurrent()) return;
            resetRecordingSession();
            setHeaderStatus("Recording discarded", 1800);
            playError?.();
            setSessionPhase?.("warning");
            showNotice({
                level: "warning",
                code: "unknown",
                title: "Recording discarded",
                message: "The current recording was cancelled before transcription finished.",
                sticky: false,
            });

            if (showOverlay) {
                overlayTerminalRef.current = true;
                await emitOverlayState("cancelled");
                await new Promise((resolve) => setTimeout(resolve, 900));
            }
        } catch (e) {
            if (!isCurrent()) return;
            const error = e as { code?: string; message?: string };
            if (error.code === "not_recording") {
                setIsRecording(false);
                isRecordingRef.current = false;
                resetRecordingSession();
            }
            setHeaderStatus("Couldn't cancel recording: " + (error.message ?? e), 4000);
        } finally {
            if (isCurrent()) {
                setProcessingTranscript(false);
                if (isOverlay) hideOverlay();
                if (pendingClipsRef.current === 0) hotkeySessionRef.current = false;
                if (overlayBatchActiveRef.current) scheduleOverlayHide(1500);
            }
        }
    };

    cancelRecordingRef.current = handleCancelRecording;

    const handleTranscriptionChunk = (chunkText: string) => {
        // Accept chunks when actively recording OR during the processing window
        // (tail flush events arrive while stop_recording is awaited). Reject when
        // the session is fully idle or paused — that would be stale/cross-session audio.
        if ((!isRecordingRef.current && !isProcessingTranscriptRef.current) || isPausedRef.current) return;
        const cleanChunk = chunkText.trim();
        if (!cleanChunk) return;

        // Each backend event contains a complete ASR chunk, not a token fragment.
        const nextTranscript = `${liveTranscriptRef.current} ${cleanChunk}`.replace(/\s+/g, " ").trim();
        liveTranscriptRef.current = nextTranscript;
        setSessionTranscript?.(nextTranscript);

        if (hotkeySessionRef.current && enableOverlayRef.current && !overlayTerminalRef.current) {
            const phase = isRecordingRef.current ? "recording" : "transcribing";
            emitOverlayState(phase, nextTranscript)?.catch(() => { });
        }
    };

    const handleAddBookmark = async () => {
        if (!isRecordingRef.current || !meetingSessionRef.current) return;
        try {
            await invoke("add_recording_bookmark", {atMs: Math.round(getEffectiveRecordingMs()), label: ""});
            setHeaderStatus("Bookmark saved", 2000);
        } catch (error) { setHeaderStatus(`Bookmark failed: ${String(error)}`, 5000); }
    };
    const bookmarkHandlerRef = useRef(handleAddBookmark);
    bookmarkHandlerRef.current = handleAddBookmark;
    useEffect(() => {
        let disposed = false;
        let cleanup: (() => void) | undefined;
        listen(EVENTS.hotkeyBookmark, () => { void bookmarkHandlerRef.current(); }).then(fn => { if (disposed) fn(); else cleanup = fn; });
        return () => { disposed = true; cleanup?.(); };
    }, []);

    return {
        isVoiceEnrolling,
        isRecording,
        isRecordingRef,
        isPaused,
        isProcessingTranscript,
        pendingDictations,
        waitingDictations,
        latestLatency,
        isDualChannelRecording,
        isInPersonRecording,
        /** Recording time so far, not counting pauses. */
        getRecordingMs: getEffectiveRecordingMs,
        /** The live transcript of the recording so far. */
        getLiveTranscript: () => liveTranscriptRef.current,
        /** False while a meeting the hotkey didn't start is recording: the hotkey
         * dictates, and pressing it during a call must not end the call's recording. */
        hotkeyMayStop: () => !meetingSessionRef.current || hotkeySessionRef.current,
        handleStartRecording,
        handleAddBookmark,
        handlePauseRecording,
        handleResumeRecording,
        handleStopRecording,
        handleCancelRecording,
        handleTranscriptionChunk,
    };
}
