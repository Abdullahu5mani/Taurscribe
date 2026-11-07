import { useEffect, useRef, type MutableRefObject } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import type { ASREngine } from "./useEngineSwitch";
import { EVENTS } from "../events";

interface UseHotkeyListenersParams {
    // Recording state refs
    isRecordingRef: React.RefObject<boolean>;
    /** Quiet or muted participants are normal in call and in-person meetings. */
    isMeetingRecordingRef?: React.RefObject<boolean>;
    isLoadingRef: React.RefObject<boolean>;
    activeEngineRef: React.RefObject<ASREngine>;
    /** Meeting imports currently own the speech engine without file-job yielding. */
    isMeetingImportingRef?: React.RefObject<boolean>;
    /** Settings > Recording > Recording overlay. */
    enableOverlayRef: React.RefObject<boolean>;
    asrModelCountsRef: MutableRefObject<{
        whisper: number;
        granite: number;
        qwen3: number;
    }>;

    // Stable handler refs (always point to latest closure)
    handleStartRecordingRef: React.RefObject<(fromHotkey?: boolean) => Promise<void>>;
    handleStopRecordingRef: React.RefObject<() => Promise<void>>;
    /** False while recording a meeting the hotkey didn't start (useRecording.hotkeyMayStop). */
    hotkeyMayStopRef?: React.RefObject<() => boolean>;
    handleTranscriptionChunkRef: React.RefObject<(text: string) => void>;
    playErrorRef: React.RefObject<() => void>;
    setHeaderStatusRef: React.RefObject<(msg: string, dur?: number) => void>;
    triggerNoModelAttentionRef: React.RefObject<() => void>;

    // Direct setters needed by some events
    setLoadedEngine: (engine: ASREngine | null) => void;
    silenceTimerRef: React.MutableRefObject<ReturnType<typeof setTimeout> | null>;
    setShowSilenceWarning: (v: boolean) => void;
    refreshMacPermissions: () => Promise<void>;
}

// After a start that failed (no model, the microphone refused), presses this
// soon are not retried: each would fail the same way.
const HOTKEY_DEBOUNCE_MS = 350;
// A stop asked for while the recording was still starting waits this long
// after it starts, so the microphone has opened before it closes.
const STOP_AFTER_START_MS = 250;

/**
 * Registers and manages all Tauri event listeners related to hotkeys and
 * recording lifecycle. All handlers are read via refs so this effect only
 * runs once (empty deps), avoiding listener churn on every render.
 */
export function useHotkeyListeners({
    isRecordingRef,
    isMeetingRecordingRef,
    isLoadingRef,
    activeEngineRef,
    enableOverlayRef,
    asrModelCountsRef,
    handleStartRecordingRef,
    handleStopRecordingRef,
    hotkeyMayStopRef,
    handleTranscriptionChunkRef,
    playErrorRef,
    setHeaderStatusRef,
    triggerNoModelAttentionRef,
    setLoadedEngine,
    silenceTimerRef,
    setShowSilenceWarning,
    refreshMacPermissions,
}: UseHotkeyListenersParams) {
    // Debounce / sequencing guards live inside the hook, not App.tsx
    const startingRecordingRef = useRef(false);
    const stopInProgressRef = useRef(false);
    const lastFailedStart = useRef(0);
    /**
     * What the hotkey last asked for: recording or not. Presses while a start or
     * stop is under way only change this; once that finishes, the recording is
     * brought to it. So pressing quickly (or holding again right after letting
     * go) ends in the state of the last press, and a stop queued behind a slow
     * start never ends a recording the key is held down for again.
     */
    const wantRecordingRef = useRef(false);
    /** A dictation into a recorded call is running (meeting_dictation.rs). */
    const meetingDictatingRef = useRef(false);
    const overlayFeedbackHideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
        let active = true;
        let unlistenStart: (() => void) | undefined;
        let unlistenStop: (() => void) | undefined;
        let unlistenToggle: (() => void) | undefined;
        let unlistenChunk: (() => void) | undefined;
        let unlistenAccessibility: (() => void) | undefined;
        let unlistenAudioFallback: (() => void) | undefined;
        let unlistenAudioDisconnect: (() => void) | undefined;
        let unlistenWriteError: (() => void) | undefined;
        let unlistenAudioDropped: (() => void) | undefined;
        let unlistenLengthLimit: (() => void) | undefined;
        let unlistenModelUnloaded: (() => void) | undefined;
        let unlistenAudioLevel: (() => void) | undefined;

        const SILENCE_THRESHOLD = 0.02;
        const SILENCE_DELAY_MS = 3000;

        const clearOverlayFeedbackHide = () => {
            if (overlayFeedbackHideTimerRef.current !== null) {
                clearTimeout(overlayFeedbackHideTimerRef.current);
                overlayFeedbackHideTimerRef.current = null;
            }
        };

        const showTimedOverlayFeedback = (phase: "model_loading" | "no_model") => {
            if (!enableOverlayRef.current) return;
            clearOverlayFeedbackHide();
            invoke("show_overlay").catch(() => {});
            invoke("set_overlay_state", {
                phase,
                engine: activeEngineRef.current,
            }).catch(() => {});
            overlayFeedbackHideTimerRef.current = setTimeout(() => {
                overlayFeedbackHideTimerRef.current = null;
                invoke("hide_overlay").catch(() => {});
                invoke("set_overlay_state", {
                    phase: "hidden",
                    engine: activeEngineRef.current,
                }).catch(() => {});
            }, 2500);
        };

        // The hotkey dictates. While a call or in-person meeting it didn't start is
        // being recorded, a press (and a hold-to-talk release) must not end that
        // recording. `taurscribe stop` / `toggle` still do: they say so explicitly.
        const meetingBlocksHotkey = () => isRecordingRef.current && hotkeyMayStopRef?.current?.() === false;
        const fromCli = (event?: { payload?: unknown }) =>
            (event?.payload as { source?: string } | null | undefined)?.source === "cli";
        const sayMeetingIsRecording = () => {
            playErrorRef.current?.();
            setHeaderStatusRef.current?.("A meeting is being recorded. Stop it in Meetings to dictate.", 4000);
        };

        // Dictating during a recorded call (meeting_dictation.rs): the call's own
        // capture supplies your mic, and the text is pasted as usual.
        const overlay = (phase: string) => {
            if (!enableOverlayRef.current) return;
            if (phase !== "hidden") invoke("show_overlay").catch(() => {});
            invoke("set_overlay_state", { phase, engine: activeEngineRef.current }).catch(() => {});
            if (phase === "hidden") invoke("hide_overlay").catch(() => {});
        };
        const startMeetingDictation = async () => {
            try {
                await invoke("start_meeting_dictation");
                meetingDictatingRef.current = true;
                overlay("recording");
            } catch {
                sayMeetingIsRecording();
            }
        };
        const finishMeetingDictation = async () => {
            meetingDictatingRef.current = false;
            overlay("transcribing");
            try {
                const text = (await invoke<string | null>("stop_meeting_dictation")) ?? "";
                if (!text.trim()) {
                    overlay("nothing_heard");
                } else {
                    const pasted = await invoke<{ ok?: boolean }>("type_text", { text });
                    overlay(pasted && pasted.ok === false ? "paste_failed" : "done");
                }
            } catch (e) {
                overlay("hidden");
                setHeaderStatusRef.current?.(`Couldn't transcribe that dictation: ${String(e)}`, 5000);
                return;
            }
            setTimeout(() => overlay("hidden"), 1400);
        };

        const setup = async () => {
            /** Brings the recording to what the hotkey last asked for, once nothing is starting or stopping. */
            const settle = () => {
                if (startingRecordingRef.current || stopInProgressRef.current) return;
                if (wantRecordingRef.current && !isRecordingRef.current) {
                    void startNow();
                } else if (!wantRecordingRef.current && isRecordingRef.current && !meetingBlocksHotkey()) {
                    void stopNow();
                }
            };

            const startNow = async () => {
                if (Date.now() - lastFailedStart.current < HOTKEY_DEBOUNCE_MS) {
                    wantRecordingRef.current = false;
                    return;
                }

                clearOverlayFeedbackHide();

                // Block hotkey while model is loading
                if (isLoadingRef.current) {
                    wantRecordingRef.current = false;
                    playErrorRef.current?.();
                    showTimedOverlayFeedback("model_loading");
                    return;
                }

                const eng = activeEngineRef.current;
                const counts = asrModelCountsRef.current;
                const noModelsForEngine =
                    (eng === "whisper" && counts.whisper === 0) ||
                    (eng === "granite" && counts.granite === 0) ||
                    (eng === "qwen3" && counts.qwen3 === 0);
                if (noModelsForEngine) {
                    wantRecordingRef.current = false;
                    playErrorRef.current?.();
                    triggerNoModelAttentionRef.current?.();
                    showTimedOverlayFeedback("no_model");
                    return;
                }

                startingRecordingRef.current = true;
                try {
                    await handleStartRecordingRef.current?.(true);
                } finally {
                    startingRecordingRef.current = false;
                }
                // A start that failed leaves nothing to stop later.
                if (!isRecordingRef.current) {
                    lastFailedStart.current = Date.now();
                    wantRecordingRef.current = false;
                    return;
                }
                if (!wantRecordingRef.current) {
                    // Let go (or pressed again) while it was starting.
                    setTimeout(settle, STOP_AFTER_START_MS);
                }
            };

            const stopNow = async () => {
                stopInProgressRef.current = true;
                // The stop ends the recording at once; its transcription and
                // paste run on, and a new dictation may start meanwhile.
                let stopping: Promise<void> | undefined;
                try {
                    stopping = handleStopRecordingRef.current?.();
                } finally {
                    stopInProgressRef.current = false;
                }
                await stopping;
                // Held down again while it was stopping.
                if (wantRecordingRef.current && !isRecordingRef.current) settle();
            };

            const handleStartHotkey = async () => {
                if (meetingBlocksHotkey()) {
                    if (!meetingDictatingRef.current) await startMeetingDictation();
                    return;
                }
                wantRecordingRef.current = true;
                if (startingRecordingRef.current || stopInProgressRef.current) return;
                if (isRecordingRef.current) return;
                await startNow();
            };
            const unsub1 = await listen(EVENTS.hotkeyStartRecording, handleStartHotkey);

            const handleStopHotkey = async (event?: { payload?: unknown }) => {
                // During a recorded call: ends a dictation into it (hold-to-talk release).
                if (meetingBlocksHotkey() && !fromCli(event)) {
                    if (meetingDictatingRef.current) await finishMeetingDictation();
                    return;
                }
                wantRecordingRef.current = false;
                if (startingRecordingRef.current || stopInProgressRef.current) return;
                if (!isRecordingRef.current) return;
                await stopNow();
            };
            const unsub2 = await listen(EVENTS.hotkeyStopRecording, handleStopHotkey);
            const unsubToggle = await listen(EVENTS.hotkeyToggleRecording, async (event) => {
                if (meetingBlocksHotkey() && !fromCli(event)) {
                    if (meetingDictatingRef.current) await finishMeetingDictation();
                    else await startMeetingDictation();
                    return;
                }
                // Mid start or stop, each press flips what was asked for;
                // otherwise it flips what is happening now.
                const busy = startingRecordingRef.current || stopInProgressRef.current;
                const want = !(busy ? wantRecordingRef.current : isRecordingRef.current);
                if (want) await handleStartHotkey();
                else await handleStopHotkey(event);
            });

            const unsub3 = await listen<{ text: string }>(EVENTS.transcriptionChunk, (event) => {
                handleTranscriptionChunkRef.current?.(event.payload.text);
            });

            // Re-check macOS permissions if the backend notices the hotkey listener
            // cannot receive events.
            const unsub4 = await listen(EVENTS.accessibilityMissing, () => {
                void refreshMacPermissions();
            });

            const unsub5 = await listen(EVENTS.audioFallback, (event) => {
                const deviceName = event.payload as string;
                setHeaderStatusRef.current?.(`Mic lost, using fallback: ${deviceName}`, 6000);
            });

            const unsub6 = await listen<{ code?: string; message?: string } | string>(EVENTS.audioDisconnected, (event) => {
                const payload = typeof event.payload === "string"
                    ? { code: "audio_device_disconnected", message: event.payload }
                    : event.payload;
                const meetingLoss = payload?.code === "meeting_capture_lost";
                setHeaderStatusRef.current?.(
                    meetingLoss
                        ? `Meeting recording stopped: ${payload?.message ?? "call audio could not be captured"}. Saving what was recorded.`
                        : payload?.message
                            ? `Microphone disconnected: ${payload.message}`
                            : "Microphone disconnected! Recording stopped.",
                    meetingLoss ? 10000 : 6000
                );
                wantRecordingRef.current = false;
                if (isRecordingRef.current && !stopInProgressRef.current) {
                    stopInProgressRef.current = true;
                    handleStopRecordingRef.current?.().finally(() => {
                        stopInProgressRef.current = false;
                    });
                }
            });

            // A brief disk stall dropped some audio but capture is still running:
            // tell the user, don't end the recording.
            const unsubAudioDropped = await listen<string>(EVENTS.recordingAudioDropped, (event) => {
                setHeaderStatusRef.current?.(event.payload, 10000);
            });

            // The recording file is full: stop so what was saved gets processed.
            const unsubLengthLimit = await listen<string>(EVENTS.recordingLengthLimit, (event) => {
                setHeaderStatusRef.current?.(event.payload, 15000);
                wantRecordingRef.current = false;
                if (isRecordingRef.current && !stopInProgressRef.current) {
                    stopInProgressRef.current = true;
                    const stop = handleStopRecordingRef.current;
                    if (stop) void stop().finally(() => {
                        stopInProgressRef.current = false;
                    });
                    else stopInProgressRef.current = false;
                }
            });

            // The writer itself failed (disk full, file error): nothing more can
            // be saved, so stop and keep what was written.
            const unsubWriteError = await listen<string>(EVENTS.recordingWriteError, (event) => {
                setHeaderStatusRef.current?.(event.payload, 10000);
                wantRecordingRef.current = false;
                if (isRecordingRef.current && !stopInProgressRef.current) {
                    stopInProgressRef.current = true;
                    const stop = handleStopRecordingRef.current;
                    if (stop) void stop().finally(() => {
                        stopInProgressRef.current = false;
                    });
                    else stopInProgressRef.current = false;
                }
            });

            const unsub8 = await listen(EVENTS.modelUnloaded, () => {
                setLoadedEngine(null);
                setHeaderStatusRef.current?.(
                    "Model unloaded — VRAM freed. Next dictation will load the model again.",
                    5000
                );
            });

            // Dictation-only microphone hint. Meetings allow unlimited listening pauses;
            // native device/capture errors and call-audio health have separate notices.
            const unsub9 = await listen<number>(EVENTS.audioLevel, (event) => {
                if (!isRecordingRef.current || isMeetingRecordingRef?.current) {
                    if (silenceTimerRef.current !== null) {
                        clearTimeout(silenceTimerRef.current);
                        silenceTimerRef.current = null;
                    }
                    setShowSilenceWarning(false);
                    return;
                }
                const level = event.payload;
                if (level > SILENCE_THRESHOLD) {
                    if (silenceTimerRef.current) {
                        clearTimeout(silenceTimerRef.current);
                        silenceTimerRef.current = null;
                    }
                    setShowSilenceWarning(false);
                } else {
                    if (!silenceTimerRef.current) {
                        silenceTimerRef.current = setTimeout(() => {
                            if (active && isRecordingRef.current && !isMeetingRecordingRef?.current) setShowSilenceWarning(true);
                            silenceTimerRef.current = null;
                        }, SILENCE_DELAY_MS);
                    }
                }
            });

            if (active) {
                unlistenStart = unsub1;
                unlistenStop = unsub2;
                unlistenToggle = unsubToggle;
                unlistenChunk = unsub3;
                unlistenAccessibility = unsub4;
                unlistenAudioFallback = unsub5;
                unlistenAudioDisconnect = unsub6;
                unlistenWriteError = unsubWriteError;
                unlistenAudioDropped = unsubAudioDropped;
                unlistenLengthLimit = unsubLengthLimit;
                unlistenModelUnloaded = unsub8;
                unlistenAudioLevel = unsub9;
                // Lets the `taurscribe` CLI know dictation events will now be heard.
                invoke("cli_ui_ready").catch(() => {});
            } else {
                unsub1(); unsub2(); unsubToggle(); unsub3(); unsub4();
                unsub5(); unsub6(); unsubWriteError(); unsubAudioDropped(); unsubLengthLimit(); unsub8(); unsub9();
            }
        };

        setup();
        return () => {
            active = false;
            clearOverlayFeedbackHide();
            unlistenStart?.();
            unlistenStop?.();
            unlistenToggle?.();
            unlistenChunk?.();
            unlistenAccessibility?.();
            unlistenAudioFallback?.();
            unlistenAudioDisconnect?.();
            unlistenWriteError?.();
            unlistenAudioDropped?.();
            unlistenLengthLimit?.();
            unlistenModelUnloaded?.();
            unlistenAudioLevel?.();
        };
    }, []); // eslint-disable-line react-hooks/exhaustive-deps -- listeners subscribe once and read state through refs
}
