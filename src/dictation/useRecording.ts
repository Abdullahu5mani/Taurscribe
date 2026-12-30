import type { AppProfile } from "./appProfiles";
import type { TrayState } from "../shared/tray";
import { useState, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ModelInfo, GraniteModelInfo, Cohere2ModelInfo } from "../models/useModels";
import type { ASREngine } from "../models/useEngineSwitch";
import { wordsUsed } from "./learnedWords";
import { applyDictionary, applySnippets } from "./usePersonalization";
import { isEngineModelLoaded } from "../models/engineLoader";
import { meetingLiveChoice } from "../meetings/meetingModel";
import { loadMeetingLiveModel } from "../meetings/meetingLive";
import { ensureMeetingPermissions, permissionNotice } from "../meetings/meetingPermissions";
import type { DictEntry, SnippetEntry } from "./usePersonalization";
import type { CommandResult, RecordingOutcome, SessionNotice } from "../shared/types/session";
import { isMac } from "./hotkey";
import { log } from "../shared/log";
import { afterTextNotice, cleanupRequest, pasteFailure, preview, readDictationTarget, storeFinalText } from "./dictationOutcome";
import { EVENTS } from "../events";
import { windowHasFocus } from "../shared/windowFocus";
import { DictationQueue, pasteDictation, type StopOutcome } from "./dictationQueue";
import { OverlaySession } from "./overlaySession";

export type { StopOutcome };

interface UseRecordingParams {
    profilesRef?: React.RefObject<AppProfile[]>;
    activeEngineRef: React.RefObject<ASREngine>;
    models: ModelInfo[];
    graniteModels: GraniteModelInfo[];
    cohere2Models: Cohere2ModelInfo[];
    currentModel: string | null;
    currentGraniteModel: string | null;
    currentCohere2Model: string | null;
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
type BackgroundLoadResult = { loading: boolean; model_id?: string; error?: string; gpu_refused?: boolean; reopens?: boolean };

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

/** Retries, 50 ms apart, of a start refused while the last recording finishes closing. */
export const START_RETRY_ATTEMPTS = 160;
/** How long a meeting's start waits for another model that is still loading, and how often it asks. */
const MEETING_LOAD_WAIT_MS = 60_000;
const MODEL_BUSY_RETRY_MS = 250;
/** How long the overlay says "Couldn't start" after a refused hotkey start. */
const START_FAILED_OVERLAY_MS = 3000;

/** An empty recording shorter than this, made while a dictation was still finishing, was not meant. */
const STRAY_PRESS_MS = 1000;

export function useRecording({
    profilesRef,
    activeEngineRef,
    models,
    graniteModels,
    cohere2Models,
    currentModel,
    currentGraniteModel,
    currentCohere2Model,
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
    // This app muted system audio and hasn't restored it yet. Unmute follows
    // this, not the setting, which can be switched off mid-recording.
    const systemAudioMutedRef = useRef(false);
    const unmuteSystemAudio = () => {
        systemAudioMutedRef.current = false;
        return invoke("unmute_system_audio");
    };
    // A dictation still being transcribed leaves the speakers muted: a call must be heard.
    const unmuteForMeeting = async () => {
        if (systemAudioMutedRef.current) {
            await unmuteSystemAudio().catch(e => log.warn("unmute_system_audio failed:", e));
        }
    };
    const isProcessingTranscriptRef = useRef(false);
    const isPausedRef = useRef(false);
    // Pause/resume commands may settle after Stop or after a new session begins.
    const recordingGenerationRef = useRef(0);
    // The generation of a UI start whose start_recording call is in flight, and
    // the generation the backend's "recording started" event moved it to if
    // that event arrived first (the backend emits it before replying).
    const startInFlightGenerationRef = useRef<number | null>(null);
    const startEventGenerationRef = useRef<number | null>(null);
    // The generation of a UI start the backend hasn't replied "recording" to.
    const unrecordedStartRef = useRef<number | null>(null);
    // A paste failure announced for an earlier dictation: the newer recording
    // keeps it up until the next one starts.
    const heldPasteNoticeRef = useRef<SessionNotice | null>(null);
    // How the last paste in the queue went; null until one was tried.
    const lastPasteRef = useRef<{ error: string | null; text: string } | null>(null);
    const recordingEventVersionRef = useRef(0);
    const recordingSessionRef = useRef(0);
    // Only one Pause/Resume request per generation may be in flight.
    const pauseResumeOperationRef = useRef<number | null>(null);
    const recordingStartTimeRef = useRef(0);
    const hotkeySessionRef = useRef(false);
    const startingRef = useRef(false);
    const liveTranscriptRef = useRef("");
    const callAudioNoticeRef = useRef<string | null>(null);
    const pausedAtRef = useRef<number | null>(null);
    const totalPausedMsRef = useRef(0);

    const getEffectiveRecordingMs = () => {
        // One end time: reading the clock twice could be a millisecond off.
        const end = isPausedRef.current && pausedAtRef.current ? pausedAtRef.current : Date.now();
        return end - recordingStartTimeRef.current - totalPausedMsRef.current;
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

    const [pendingDictations, setPendingDictations] = useState(0);
    const [waitingDictations, setWaitingDictations] = useState(0);
    const activeProfileRef = useRef<AppProfile | null>(null);
    const targetContextRef = useRef("");
    const presentationRef = useRef<{ queue: DictationQueue; overlay: OverlaySession } | null>(null);
    if (!presentationRef.current) {
        const overlay = new OverlaySession(
            {
                enableOverlayRef, activeEngineRef, hotkeySessionRef, isRecordingRef, isPausedRef,
                startingRef, activeProfileRef,
            },
            {
                pending: () => queue.pendingCount(),
                queued: () => queue.queued(),
                waiting: () => queue.waitingShown(),
            },
        );
        const queue: DictationQueue = new DictationQueue({
            blockers: { isRecordingRef, meetingSessionRef, startingRef, startEventGenerationRef },
            onCounts: (pending, waiting) => {
                setPendingDictations(pending);
                setWaitingDictations(waiting);
            },
            onChanged: () => overlay.refresh(),
        });
        presentationRef.current = { queue, overlay };
    }
    const { queue, overlay } = presentationRef.current;
    const emitOverlayState: OverlaySession["emit"] = (phase, text, ms, words) => overlay.emit(phase, text, ms, words);
    const hideOverlay = (sessionId?: number) => overlay.hide(sessionId);
    const scheduleOverlayHide = (delay: number) => overlay.scheduleHide(delay);
    const clearPendingOverlayHide = () => overlay.clearPendingHide();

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
                heldPasteNoticeRef.current = null;
                showNotice(null);
                setIsRecording(true);
                isRecordingRef.current = true;
                setIsDualChannelRecording(is_dual_channel);
                setIsInPersonRecording(is_in_person);
                meetingSessionRef.current = is_dual_channel || is_in_person;
                if (meetingSessionRef.current) void unmuteForMeeting();
                setSessionPhase?.("recording");
                void emitOverlayState("recording").catch(() => {});
            } else if (!is_recording) {
                // A start that has recorded nothing hears this when it fails (its
                // reply says why) or when an earlier capture closes: neither ends it.
                if (!isRecordingRef.current && unrecordedStartRef.current === recordingGenerationRef.current) return;
                if (callAudioNoticeRef.current) showNotice(null);
                // While a stopped dictation is still finishing, a stop event with
                // nothing recording here is that session's capture closing: it must
                // not abort a start retrying meanwhile. Otherwise it ends a start too.
                if (isRecordingRef.current || !isProcessingTranscriptRef.current) recordingGenerationRef.current += 1;
                const stoppedHere = isRecordingRef.current;
                if (isRecordingRef.current) {
                    setIsRecording(false);
                    isRecordingRef.current = false;
                    meetingSessionRef.current = false;
                    resetRecordingSession();
                }
                if (!isProcessingTranscriptRef.current) {
                    setSessionPhase?.("idle");
                    void setTrayState("ready");
                    // Stopped from the tray or control server: nothing will paint
                    // the hotkey overlay again, so take it down.
                    if (stoppedHere && (hotkeySessionRef.current || overlay.batchActive)) {
                        if (queue.pendingCount() === 0) hotkeySessionRef.current = false;
                        void hideOverlay();
                    }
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
            const micSilent = payload.status === "mic_silent";
            showNotice({
                level: failed ? "error" : "warning",
                code: retryable ? "meeting_audio_unverified" : fallback ? "meeting_audio_fallback" : failed ? "meeting_audio_failed" : micLost ? "meeting_mic_lost" : micSilent ? "meeting_mic_silent" : "meeting_audio_recovering",
                title: retryable ? "Check call audio" : fallback ? "Recording all system audio" : failed ? "Meeting audio stopped" : micLost ? "Your microphone stopped" : micSilent ? "Your microphone is silent" : "Meeting audio interrupted",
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
            const target = await readDictationTarget(profilesRef.current);
            if (!isCurrent()) return;
            targetContextRef.current = target.context;
            activeProfileRef.current = target.profile;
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
        // A meeting's live transcript runs on the model picked in Settings ›
        // Meetings (Cohere Nano by default), whichever engine dictation uses. The
        // next dictation asks for its own engine again.
        let meetingLive: { engine: ASREngine; id: string } | null = null;
        if (isMeeting) {
            const saved = await loadMeetingLiveModel();
            if (!isCurrent()) return;
            meetingLive = meetingLiveChoice(saved, models, graniteModels, cohere2Models);
        }
        if (fromHotkey) overlay.beginHotkeyBatch();
        const currentEngine: ASREngine = meetingLive?.engine ?? activeEngineRef.current;
        const liveId = (engine: ASREngine) => meetingLive?.engine === engine ? meetingLive.id : null;

        // Make sure the active engine's model is loaded (models/engineLoader.ts).
        const engineSetup = {
            whisper: {
                installed: models,
                selected: liveId("whisper") ?? (currentModel ?? "").trim(),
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
                selected: liveId("granite") ?? currentGraniteModel ?? "",
                select: null,
                label: "Granite",
                missingHeader: "No Granite models installed!",
                missingNotice: {
                    title: "Granite is not installed",
                    message: "Download Granite from Settings or switch to another installed engine before recording.",
                },
            },
            cohere2: {
                installed: cohere2Models,
                // The default is named before it is downloaded: then the installed one records.
                selected: liveId("cohere2")
                    ?? (cohere2Models.some(m => m.id === currentCohere2Model) ? currentCohere2Model ?? "" : ""),
                select: null,
                label: "Cohere Transcribe",
                missingHeader: "No Cohere Transcribe model installed. Download it from Settings.",
                missingNotice: {
                    title: "Cohere Transcribe is not installed",
                    message: "Download Cohere Transcribe from Settings or switch to another installed engine before recording.",
                },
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
                backgroundLoadEngineRef.current = currentEngine;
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
        // Only once the checks above passed: an early return must not leave a
        // meeting flagged (InPersonPanel stuck open, a dictation's stop refused).
        setIsDualChannelRecording(isDual);
        setIsInPersonRecording(isInPerson);
        meetingSessionRef.current = isMeeting;

        // A start that ends without its recording (failed or superseded) still
        // records what a background load that ended meanwhile left in memory.
        const settleEarlyBackgroundLoad = () => {
            const early = earlyBackgroundLoadRef.current;
            earlyBackgroundLoadRef.current = null;
            if (early) setLoadedEngine(early.error ? null : currentEngine);
        };
        let mutedByStart = false;
        try {
            resetRecordingSession();
            // Play start sound before muting so the app's own audio isn't silenced.
            if (!fileHasPriority) playStart?.();
            if (muteBackgroundAudioRef.current && !isMeeting) {
                await invoke("mute_system_audio").then(() => { mutedByStart = true; systemAudioMutedRef.current = true; })
                    .catch(e => log.warn("mute_system_audio failed:", e));
            } else if (isMeeting) {
                await unmuteForMeeting();
            }
            if (!isCurrent()) return;
            // Set before the call: the load can finish (or fail) before it replies.
            modelLoadingInBackgroundRef.current = backgroundLoad;
            earlyBackgroundLoadRef.current = null;
            startInFlightGenerationRef.current = generation;
            startEventGenerationRef.current = null;
            unrecordedStartRef.current = generation;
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
            // Opening the microphone waits on the system audio service. When
            // that hangs, say so instead of looking stuck.
            const invokeStartWhenIdle = async (args: typeof startArgs, isCurrent: () => boolean) => {
                const watchSlowStart = () => setTimeout(() => {
                    if (!isCurrent()) return;
                    setHeaderStatus("Still opening the microphone…", 60_000);
                    showNotice(AUDIO_STUCK_NOTICE);
                }, SLOW_START_MS);
                let slowStart = watchSlowStart();
                // A call can't wait to be asked again: while another model is
                // loading (the one restored at launch, say) keep trying.
                const loadDeadline = Date.now() + MEETING_LOAD_WAIT_MS;
                const waitForLoad = async (reason: unknown) => {
                    const loading = /model switch is in progress|still loading|getting ready to load/i.test(String(reason));
                    if (!isMeeting || !loading || !isCurrent() || Date.now() >= loadDeadline) return false;
                    clearTimeout(slowStart);
                    setHeaderStatus("Recording starts once the speech model has loaded…", 60_000, true);
                    await new Promise((resolve) => setTimeout(resolve, MODEL_BUSY_RETRY_MS));
                    slowStart = watchSlowStart();
                    return isCurrent();
                };
                try {
                    for (let attempt = 0; ;) {
                        try {
                            const reply = await invoke<CommandResult<string>>("start_recording", args);
                            if (reply.ok || reply.error?.code !== "engine_loading" || !await waitForLoad(reply.error.message)) return reply;
                        } catch (error) {
                            if (await waitForLoad(error)) continue;
                            // Up to 8 s: a meeting that just ended can still be
                            // closing its capture when the hotkey is pressed.
                            if (attempt++ >= START_RETRY_ATTEMPTS || !String(error).includes("starting or finishing") || !isCurrent()) throw error;
                            await new Promise((resolve) => setTimeout(resolve, 50));
                        }
                    }
                } finally {
                    clearTimeout(slowStart);
                }
            };
            let result: CommandResult<string>;
            try {
                result = await invokeStartWhenIdle(startArgs, isCurrent);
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
            unrecordedStartRef.current = null;
            // Only now: a start that failed or was dropped left the tray saying
            // "Recording" with nothing recording.
            await setTrayState("recording");
            // A Stop or Cancel pressed while the tray updated wins.
            if (!isCurrent()) {
                settleEarlyBackgroundLoad();
                return;
            }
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
            // Settings left open and forgotten: a hotkey dictation closes it,
            // so the app isn't sitting on Settings when you come back. Not while
            // this window has focus: you may be dictating into a Settings field.
            if (fromHotkey && !windowHasFocus()) setIsSettingsOpen(false);
            setIsDualChannelRecording(isDual);
            setIsInPersonRecording(isInPerson);
            setSessionPhase?.("recording");
            showNotice(heldPasteNoticeRef.current);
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
                // Through the overlay session's queue (it shows the window after
                // setting its state), so a pause or stop right after the start wins.
                if (enableOverlayRef.current && isCurrent() && isRecordingRef.current) {
                    emitOverlayState(isPausedRef.current ? "paused" : "recording").catch(() => { });
                }
            }
        } catch (e) {
            settleEarlyBackgroundLoad();
            if (!isCurrent()) return;
            const error = e as { code?: string; message?: string };
            const errStr = String(error.message ?? e);
            // This start never owned a recording: it is not a meeting session.
            if (!isRecordingRef.current) {
                meetingSessionRef.current = false;
                setIsDualChannelRecording(false);
                setIsInPersonRecording(false);
            }
            if ((error.code ?? "").includes("already_recording") || errStr.includes("Already recording")) {
                setHeaderStatus("Recording already in progress", 2000);
                return;
            }
            log.error("Start recording failed:", e);
            setHeaderStatus("Error: " + errStr, 5000);
            if (systemAudioMutedRef.current) {
                await unmuteSystemAudio().catch(() => {});
            }
            if (!isCurrent()) return;
            playError?.();
            // A meeting still being transcribed keeps its "processing" tray.
            if (!isProcessingTranscriptRef.current) await setTrayState("ready");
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
            if (fromHotkey) {
                // With the window closed this is the only sign the hotkey did anything.
                hideOverlay();
                void overlay.feedback("start_failed", START_FAILED_OVERLAY_MS);
            }
        } finally {
            // A cancelled request can finish muting after Stop already restored
            // audio. Release that late mute unless a live dictation needs it.
            if (mutedByStart && (!isRecordingRef.current || meetingSessionRef.current)) {
                await unmuteSystemAudio().catch(() => {});
            }
        }
    };

    // A recording that started while its model was still loading.
    const modelLoadingInBackgroundRef = useRef(false);
    // The engine that load is for: a meeting's live model can differ from dictation's.
    const backgroundLoadEngineRef = useRef<ASREngine | null>(null);
    // That load's result when it arrived before start_recording replied (a fast
    // load, or one that failed at once): the recording isn't this session's yet,
    // and a cancel would be refused while the start is still finishing.
    const earlyBackgroundLoadRef = useRef<BackgroundLoadResult | null>(null);
    const applyBackgroundLoadResult = (payload: BackgroundLoadResult) => {
        if (payload.error) {
            // Nothing is in memory: don't show the engine as loaded, and let
            // a later download auto-load it.
            setLoadedEngine(null);
            if (isRecordingRef.current) {
                // What is being said can't be redone: keep capturing. On stop
                // the audio is kept (the final pass reports the missing model;
                // a dictation goes to History as failed) so it can be
                // transcribed with another model later.
                const meeting = meetingSessionRef.current;
                setHeaderStatus(meeting
                    ? "The speech model didn't load. The meeting keeps recording and its audio is kept"
                    : "The speech model didn't load. Your dictation keeps recording and its audio is kept", 10000);
                showNotice({
                    level: "warning",
                    code: "model_load_failed",
                    title: "Model failed to load",
                    message: meeting
                        ? `${payload.error}. The meeting is still being recorded; when you stop, its audio is kept so you can transcribe it with another model.`
                        : `${payload.error}. Your dictation is still being recorded; when you stop, it is saved in History so you can re-transcribe it with another model.`,
                    sticky: true,
                });
                return;
            }
            setHeaderStatus(`Failed to load the model: ${payload.error}`, 6000);
            showNotice(commandErrorToNotice({ code: "model_load_failed", message: payload.error }, "Model failed to load"));
            return;
        }
        setLoadedEngine(backgroundLoadEngineRef.current ?? activeEngineRef.current);
        if (isRecordingRef.current) setHeaderStatus("Model loaded. Transcribing…", 2500);
        if (payload.gpu_refused) {
            showNotice({
                level: "warning",
                code: "gpu_refused",
                title: "Using the processor for now",
                message: payload.reopens
                    ? "Your graphics card stopped responding to Taurscribe, usually because its driver restarted. Dictation runs on the processor, which is slower. Taurscribe reopens itself when you close its window and aren't using it, or you can quit and reopen it now."
                    : "Your graphics card wouldn't take the speech model, so it runs on the processor, which is slower. Quit and reopen Taurscribe to use the card again. If this keeps happening, close apps that use a lot of graphics memory.",
                sticky: true,
            });
        }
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
    const handleStartRecording = async (fromHotkey = false, audioSource?: string, speakers?: number) => {
        if (isVoiceEnrollingRef.current) {
            setHeaderStatus("Finish setting up your voice before recording", 4000);
            if (fromHotkey) void overlay.feedback("start_failed", START_FAILED_OVERLAY_MS);
            return;
        }
        // Final transcription runs independently of capture for both dictation
        // and meetings. The native transition only covers device teardown.
        if (startingRef.current || isRecordingRef.current) return;
        startingRef.current = true;
        heldPasteNoticeRef.current = null;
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

    /** `reason`: why it stops when the user didn't press Stop, written to the log. */
    const handleStopRecording = async (reason?: string): Promise<StopOutcome> => {
        if (isProcessingTranscriptRef.current) return { kind: "busy" };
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
        const followsDictation = !wasMeeting && queue.pendingCount() > 0;
        if (!followsDictation) lastPasteRef.current = null;
        const clip = wasMeeting ? queue.ignore() : queue.join();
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
            if (superseded()) return { kind: "superseded" };
            ui.header("Processing transcription...", 15_000, true);

            const stopResult = await invoke<CommandResult<RecordingOutcome>>("stop_recording", typeof reason === "string" ? { reason } : undefined);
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
                if (systemAudioMutedRef.current && live()) {
                    await unmuteSystemAudio().catch(() => {});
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
                    return { kind: "meeting_saved" };
                }
                await ui.tray("done", undefined, "Meeting saved to Meetings");
                ui.phase(captureNotice ? "warning" : "idle");
                ui.notice(captureNotice);
                ui.header(captureNotice ? "Meeting saved with incomplete audio. Check the warning" : "Meeting recording saved to Meetings", 6000);
                if (isOverlay) {
                    hideOverlay();
                }
                return { kind: "meeting_saved" };
            }

            // Apply custom dictionary substitutions (before grammar LLM)
            const recognizedTrans = finalTrans;
            finalTrans = applyDictionary(finalTrans, dictionaryRef.current ?? []);

            // Measured by the backend from the audio captured.
            const recordingDurationMs = outcome.duration_ms ?? recordedMsAtStop;
            // Nothing to paste: say why and end the session.
            const endWithoutText = async (overlayPhase: "too_short" | "nothing_heard" | "transcription_failed", header: string, tray: string, notice: SessionNotice, overlayMs: number) => {
                clip.finish();
                ui.header(header, overlayPhase === "too_short" ? 5000 : 5500);
                if (systemAudioMutedRef.current && live()) {
                    await unmuteSystemAudio().catch(() => {});
                }
                ui.error();
                ui.reset();
                setStopProcessing(false);
                await ui.tray("nothing_heard", undefined, tray);
                ui.phase("warning");
                ui.notice(notice.code === "transcription_failed" ? notice : captureNotice ?? notice);
                if (showOverlay) {
                    overlay.armTerminal();
                    await emitOverlayState(overlayPhase);
                    await new Promise(resolve => setTimeout(resolve, overlayMs));
                }
                if (isOverlay) hideOverlay();
            };
            // The shortcut pressed again for a moment while the last dictation was
            // finishing: that dictation's result is the one to report.
            if (followsDictation && !finalTrans.trim() && !captureNotice && outcome.history.status !== "saved"
                && recordingDurationMs < STRAY_PRESS_MS) {
                if (systemAudioMutedRef.current && live()) {
                    await unmuteSystemAudio().catch(() => {});
                }
                await clip.turn();
                clip.finish();
                const earlier = lastPasteRef.current;
                ui.reset();
                setStopProcessing(false);
                if (earlier?.error) ui.error();
                ui.header(earlier?.error ? pasteFailure(earlier.error).message : earlier ? "Done!" : "", earlier?.error ? 5000 : 900);
                ui.phase(earlier?.error ? "warning" : earlier ? "success" : "idle");
                await ui.tray("ready");
                if (showOverlay && earlier && live()) {
                    overlay.armTerminal();
                    await emitOverlayState(earlier.error ? "paste_failed" : "done", earlier.error ? earlier.text : preview(earlier.text));
                }
                return { kind: outcome.too_short ? "too_short" : "nothing_heard" };
            }
            if (outcome.too_short) {
                await endWithoutText("too_short", "Recording too short. Try speaking a little longer", "Recording too short", {
                    level: "warning",
                    code: "recording_too_short",
                    title: "Recording too short",
                    message: "Hold the hotkey a little longer so the app has enough speech to process.",
                    sticky: true,
                }, 1000);
                return { kind: "too_short" };
            }
            // Speech was there but transcription failed: the backend kept the
            // audio in History, where it can be transcribed again.
            if (!finalTrans.trim() && outcome.history.status === "saved") {
                onHistorySaved?.();
                await endWithoutText("transcription_failed", "Transcription failed. Open it in Recent dictations to re-transcribe", "Transcription failed", {
                    level: "warning",
                    code: "transcription_failed",
                    title: "Transcription failed",
                    message: [captureWarning, "Your recording is saved in History: open it and choose Re-transcribe, with this model or another one you load."].filter(Boolean).join(" "),
                    sticky: true,
                }, 1100);
                return { kind: "nothing_heard" };
            }
            if (!finalTrans.trim()) {
                await endWithoutText("nothing_heard", "Nothing was heard. Check your mic and try again", "Nothing heard. Check your microphone", {
                    level: "warning",
                    code: "nothing_heard",
                    title: "Nothing was heard",
                    message: "Check the selected microphone, input level, or background noise and try again.",
                    sticky: true,
                }, 1100);
                return { kind: "nothing_heard" };
            }

            const cleanup = cleanupRequest(finalTrans, enableGrammarLMRef.current ? transcriptionStyleRef.current : null,
                { profile: sessionProfile, context: sessionContext });
            if (cleanup) {
                if (showOverlay) {
                    emitOverlayState("correcting", liveTranscriptRef.current).catch(() => { });
                }
                ui.header("Correcting grammar...", 60_000, true);
                void ui.tray("grammar");
                try {
                    finalTrans = await invoke("correct_text", cleanup);
                    grammarApplied = true;
                    ui.header("Transcribed & Corrected!");
                } catch (e) {
                    ui.header("Transcript ready, but cleanup failed: " + e, 5000);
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
            let usedWords: string[] = [];
            // Earlier dictations paste first, and nothing pastes while a newer
            // one is being recorded. A meeting that started after this stop never
            // gets the text: unless the window dictated into is still in front,
            // it stays in history.
            const pasteError = await pasteDictation(
                clip,
                finalTrans,
                () => superseded() && isRecordingRef.current && meetingSessionRef.current,
                outcome.paste_token,
                outcome.target_window,
            );
            lastPasteRef.current = { error: pasteError, text: finalTrans };
            clip.finish();

            // Speakers first: the paste sound is half a second long, and on a busy
            // computer it was over before they were unmuted.
            const speakersBack = systemAudioMutedRef.current && (live() || (!isRecordingRef.current && !startingRef.current))
                ? unmuteSystemAudio().catch(e => log.warn("unmute_system_audio failed:", e))
                : null;
            // The text is in the target app: say so now. Saving to history
            // below takes a moment and is not something to wait on.
            if (!pasteError) {
                if (speakersBack) void speakersBack.then(() => playPaste?.());
                else playPaste?.();
                if (showOverlay) {
                    overlay.armTerminal();
                    // Names the replacements and vocabulary terms this dictation used.
                    usedWords = wordsUsed(recognizedTrans, finalTrans, dictionaryRef.current ?? [], vocabularyRef?.current ?? []);
                    await emitOverlayState("done", preview(finalTrans), totalMs, usedWords.length ? usedWords : undefined);
                }
                if (isOverlay) {
                    // Long enough to read the words it used.
                    scheduleOverlayHide(usedWords.length ? 2600 : 1500);
                }
            }
            await speakersBack;

            const activeModelId =
                currentEngine === "whisper" ? currentModel :
                currentEngine === "granite" ? currentGraniteModel :
                currentEngine === "cohere2" ? (cohere2Models.some(m => m.id === currentCohere2Model) ? currentCohere2Model : cohere2Models[0]?.id ?? null) : null;
            const history = await storeFinalText({
                outcome, text: finalTrans, grammarApplied, processingTimeMs: totalMs, durationMs: recordingDurationMs,
                engine: currentEngine, modelId: activeModelId ?? null, profileName: sessionProfile?.name,
            });
            if (history.saved) onHistorySaved?.();
            const unsavedNotice = afterTextNotice(history, captureNotice, grammarNotice);

            if (pasteError && superseded()) {
                // The newer recording owns the status and tray, but words that
                // were never typed must still be announced.
                const why = meetingSessionRef.current
                    ? "A meeting started before the text was ready, so it was not typed into it."
                    : "An earlier dictation could not be pasted.";
                const message = [why, history.saved ? "Copy it from History." : "", unsavedNotice?.message].filter(Boolean).join(" ");
                // A warning about the call's audio outranks this one.
                if (callAudioNoticeRef.current) setHeaderStatus(message, 8000);
                else {
                    heldPasteNoticeRef.current = { level: "warning", code: pasteFailure(pasteError).code, title: "Dictation not pasted", message, sticky: true };
                    showNotice(heldPasteNoticeRef.current);
                }
            }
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
                    overlay.armTerminal();
                    await emitOverlayState("paste_failed", finalTrans);
                }
                if (isOverlay) {
                    scheduleOverlayHide(2000);
                }
            } else {
                // Clear the "Processing transcription..." status only when no
                // clean-up ran (that step already set its own message).
                if (!cleanup) {
                    ui.header(unsavedNotice ? unsavedNotice.title : "Done!", unsavedNotice ? 6000 : 900);
                }
                await ui.tray("done", undefined, preview(finalTrans));
                ui.phase(unsavedNotice ? "warning" : "success");
                ui.notice(unsavedNotice ?? heldPasteNoticeRef.current);
            }

            setStopProcessing(false);
            await ui.tray("ready");
            return pasteError ? { kind: "paste_failure", text: finalTrans } : { kind: "text", text: finalTrans };
        } catch (e) {
            if (superseded()) return { kind: "superseded" };
            log.error("Stop recording failed:", e);
            const error = e as { code?: string; message?: string };
            const errStr = String(error.message ?? e);
            // A native stop-state event confirms teardown even when final processing fails.
            // Without that event a gate/IPC rejection may have left capture running.
            let restored = false;
            if (!stopAccepted && error.code !== "not_recording" && !errStr.includes("Not recording")
                && eventVersion === recordingEventVersionRef.current && wasRecording) {
                restored = true;
                setIsRecording(true);
                isRecordingRef.current = true;
                setIsPaused(wasPaused);
                isPausedRef.current = wasPaused;
                pausedAtRef.current = pausedAt;
                totalPausedMsRef.current = pausedTotal;
            }
            if (!errStr.includes("Not recording")) {
                setHeaderStatus("Error: " + errStr, 5000);
                if (systemAudioMutedRef.current && !isRecordingRef.current) {
                    await unmuteSystemAudio().catch(() => {});
                }
                if (superseded()) return { kind: "superseded" };
                playError?.();
                setSessionPhase?.("error");
                showNotice(commandErrorToNotice(error, "Recording failed to stop cleanly"));
            }
            setStopProcessing(false);
            await setTrayState(isRecordingRef.current ? (isPausedRef.current ? "paused" : "recording") : "ready");
            if (superseded()) return { kind: "superseded" };
            if (isRecordingRef.current) setSessionPhase?.(isPausedRef.current ? "paused" : "recording");
            // Still capturing: take the overlay back from "transcribing".
            if (showOverlay && isRecordingRef.current) {
                emitOverlayState(isPausedRef.current ? "paused" : "recording", liveTranscriptRef.current).catch(() => { });
            }
            if (isOverlay && !isRecordingRef.current) {
                overlay.armTerminal();
                hideOverlay();
            }
            return { kind: "failed", restored };
        } finally {
            clip.finish();
            if (overlay.batchActive && !overlay.hasPendingHide()) scheduleOverlayHide(1500);
            if (session === recordingSessionRef.current) {
                if (systemAudioMutedRef.current && !isRecordingRef.current) {
                    unmuteSystemAudio().catch(e => log.warn("unmute_system_audio failed:", e));
                }
                // A refused stop leaves the hotkey session recording: keep it.
                if (!startingRef.current && !isRecordingRef.current && queue.pendingCount() === 0) hotkeySessionRef.current = false;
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
            if (systemAudioMutedRef.current) {
                await unmuteSystemAudio().catch(() => {});
            }
            if (!isCurrent()) return;
            setIsRecording(false);
            isRecordingRef.current = false;
            setProcessingTranscript(false);
            await setTrayState("cancelled");
            if (!isCurrent()) return;
            meetingSessionRef.current = false;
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
                overlay.armTerminal();
                await emitOverlayState("cancelled");
                await new Promise((resolve) => setTimeout(resolve, 900));
            }
        } catch (e) {
            if (!isCurrent()) return;
            const error = e as { code?: string; message?: string };
            if (error.code === "not_recording") {
                setIsRecording(false);
                isRecordingRef.current = false;
                meetingSessionRef.current = false;
                resetRecordingSession();
            }
            setHeaderStatus("Couldn't cancel recording: " + (error.message ?? e), 4000);
        } finally {
            if (isCurrent()) {
                setProcessingTranscript(false);
                if (isOverlay) hideOverlay();
                if (!isRecordingRef.current && queue.pendingCount() === 0) hotkeySessionRef.current = false;
                if (overlay.batchActive) scheduleOverlayHide(1500);
            }
        }
    };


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

        if (hotkeySessionRef.current && enableOverlayRef.current && !overlay.terminal) {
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
        overlaySession: overlay,
        dictationQueue: queue,
    };
}
