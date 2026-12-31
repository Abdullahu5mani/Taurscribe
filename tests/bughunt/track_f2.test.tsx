import "../components/dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../components/backend";

await installBackend();
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({
    ...realWebview,
    getCurrentWebview: () => ({
        onDragDropEvent: async () => () => {},
    }),
}));
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({
    ...realDialog,
    open: async () => null,
    save: async () => null,
}));

const { render, renderHook, fireEvent, screen, cleanup, act, waitFor } = await import("@testing-library/react");
const { useRecording } = await import("../../src/dictation/useRecording");
const { OverlaySession } = await import("../../src/dictation/overlaySession");
const { DictationQueue } = await import("../../src/dictation/dictationQueue");
const { createMeetingDictation } = await import("../../src/dictation/meetingDictation");
const { useEngineSwitch } = await import("../../src/models/useEngineSwitch");
const { useFileTranscriptionQueue } = await import("../../src/files/useFileTranscriptionQueue");
const { FileTranscriptionPanel } = await import("../../src/files/FileTranscriptionPanel");
const { OverlayApp } = await import("../../src/OverlayApp");
const { resetMeetingLiveModel } = await import("../../src/meetings/meetingLive");

function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

const wait = (ms = 0) => new Promise<void>((resolve) => setTimeout(resolve, ms));

const stoppedDictation = (transcript = "final text") => ({
    ok: true,
    data: {
        kind: "dictation",
        transcript,
        warnings: [],
        recording_path: null,
        meeting_id: null,
        duration_ms: 2000,
        too_short: false,
        history: { status: "saved", id: 1 },
    },
});

const overlaysToClean: InstanceType<typeof OverlaySession>[] = [];

function setupDefaultRecordingHandlers() {
    backend.handlers.set("get_my_voice", () => ({ active: false }));
    backend.handlers.set("get_granite_status", () => ({ loaded: true, model_id: "granite-test" }));
    backend.handlers.set("get_cohere2_status", () => ({ loaded: false, model_id: null }));
    backend.handlers.set("get_current_model", () => "whisper-test");
    backend.handlers.set("get_audio_source_mode", () => "mic");
    backend.handlers.set("check_meeting_permissions", () => ({ microphone: "granted", system_audio: "granted" }));
    backend.handlers.set("start_recording", () => ({ ok: true, data: "started" }));
    backend.handlers.set("pause_recording", () => ({ ok: true, data: "paused" }));
    backend.handlers.set("resume_recording", () => ({ ok: true, data: "resumed" }));
    backend.handlers.set("cancel_recording", () => ({ ok: true, data: null }));
    backend.handlers.set("stop_recording", () => stoppedDictation());
    backend.handlers.set("type_text", () => ({ ok: true, data: null, error: null }));
    backend.handlers.set("update_transcript_history", () => null);
    backend.handlers.set("mute_system_audio", () => null);
    backend.handlers.set("unmute_system_audio", () => null);
    backend.handlers.set("show_overlay", () => null);
    backend.handlers.set("hide_overlay", () => null);
    backend.handlers.set("set_overlay_state", () => null);
    backend.handlers.set("clipboard_restore_pending", () => false);
}

function mountUseRecording(overrides: Record<string, unknown> = {}) {
    const loadedEngines: Array<string | null> = [];
    const phases: string[] = [];
    const notices: unknown[] = [];
    const headers: string[] = [];
    const trays: string[] = [];
    const noop = () => {};

    const activeEngineRef = (overrides.activeEngineRef as { current: any }) ?? { current: "granite" };
    const enableOverlayRef = (overrides.enableOverlayRef as { current: boolean }) ?? { current: false };
    const muteBackgroundAudioRef = (overrides.muteBackgroundAudioRef as { current: boolean }) ?? { current: false };

    const rendered = renderHook(() =>
        useRecording({
            activeEngineRef,
            models: [],
            graniteModels: [{ id: "granite-test", display_name: "Granite", size_mb: 500 }],
            cohere2Models: [],
            currentModel: null,
            currentGraniteModel: "granite-test",
            currentCohere2Model: null,
            asrBackend: "cpu",
            setCurrentModel: noop,
            setLoadedEngine: (engine) => { loadedEngines.push(engine); },
            enableGrammarLMRef: { current: false },
            enableDenoiseRef: { current: true },
            enableOverlayRef,
            muteBackgroundAudioRef,
            transcriptionStyleRef: { current: "Clean" },
            setHeaderStatus: (msg) => { headers.push(msg); },
            setTrayState: async (state) => { trays.push(state); },
            setIsSettingsOpen: noop,
            dictionaryRef: { current: [] },
            snippetsRef: { current: [] },
            setSessionPhase: (p) => { phases.push(p); },
            setSessionNotice: (n) => { notices.push(n); },
            setSessionTranscript: noop,
            ...overrides,
        } as any),
    );
    overlaysToClean.push(rendered.result.current.overlaySession);
    return {
        ...rendered,
        loadedEngines,
        phases,
        notices,
        headers,
        trays,
        activeEngineRef,
        enableOverlayRef,
        muteBackgroundAudioRef,
    };
}

beforeEach(() => {
    backend.reset();
    resetMeetingLiveModel();
});

afterEach(() => {
    for (const overlay of overlaysToClean.splice(0)) {
        overlay.clearPendingHide();
        overlay.clearPendingFeedbackHide();
    }
    cleanup();
});

// ============================================================================
// F-05 (P1): Meeting dictation ignores generation during finish() and is not
// wired to DictationQueue, pasting & hiding overlay during a subsequent dictation.
// ============================================================================
test("f05_meeting_dictation_finish_after_meeting_ended_must_not_paste_or_clobber_next_dictation", async () => {
    const stopGate = deferred<{ text: string; history_id: null }>();
    backend.handlers.set("start_meeting_dictation", () => null);
    backend.handlers.set("stop_meeting_dictation", () => stopGate.promise);
    backend.handlers.set("type_text", () => ({ ok: true, data: null, error: null }));

    const activity = {
        enableOverlayRef: { current: true },
        activeEngineRef: { current: "whisper" as const },
        hotkeySessionRef: { current: false },
        isRecordingRef: { current: true },
        isPausedRef: { current: false },
        startingRef: { current: false },
        activeProfileRef: { current: null },
    };
    const counts = { pending: () => 0, queued: () => 0, waiting: () => 0 };
    const overlay = new OverlaySession(activity, counts);
    overlaysToClean.push(overlay);

    // Matches App.tsx:627 which omits `queue`
    const meeting = createMeetingDictation({
        overlay,
        playError: () => {},
        setHeaderStatus: () => {},
    });

    await meeting.toggle(); // starts meeting dictation
    const finishing = meeting.toggle(); // enters finish(), awaiting stop_meeting_dictation
    await wait(5);

    // Meeting ends while stop_meeting_dictation is still running, and user starts regular dictation D1
    meeting.meetingEnded();
    activity.hotkeySessionRef.current = true;
    activity.isRecordingRef.current = true;
    overlay.beginHotkeyBatch();
    await overlay.emit("recording");
    backend.calls.length = 0;

    // Stale meeting dictation finally returns text
    stopGate.resolve({ text: "stale meeting dictation text", history_id: null });
    await finishing;
    await wait(5);

    // Correct behavior: stale meeting dictation must NOT paste into D1 or overwrite D1's overlay with "done"
    expect(backend.called("type_text")).toHaveLength(0);
    const emittedPhases = backend.called("set_overlay_state").map((c) => c.args?.phase);
    expect(emittedPhases).not.toContain("done");
});

// ============================================================================
// F-06 (P1): Premature setIsInPersonRecording(true) and uncleaned meetingSessionRef
// trap InPersonPanel open and drop a dictation on already_recording.
// ============================================================================
test("f06_in_person_no_installed_models_must_not_leave_in_person_recording_stuck", async () => {
    setupDefaultRecordingHandlers();
    const h = mountUseRecording({
        activeEngineRef: { current: "granite" },
        models: [],
        graniteModels: [],
        cohere2Models: [],
        currentGraniteModel: null,
    });
    await wait(5);

    await act(async () => {
        await h.result.current.handleStartRecording(false, "in_person");
    });

    // Preflight failed (no model installed): in-person flag and meetingSessionRef must stay clean
    expect(h.result.current.isRecording).toBe(false);
    expect(h.result.current.isInPersonRecording).toBe(false);
    expect(h.result.current.hotkeyMayStop()).toBe(true);
});

test("f06_already_recording_meeting_start_must_not_poison_meeting_session_and_drop_dictation", async () => {
    setupDefaultRecordingHandlers();
    backend.handlers.set("start_recording", () => ({
        ok: false,
        error: { code: "already_recording", message: "Already recording" },
    }));
    const h = mountUseRecording();
    await wait(5);

    // Racing meeting start hits already_recording while an external dictation is running
    await act(async () => {
        await h.result.current.handleStartRecording(false, "dual_channel");
    });

    // Meeting start did not take ownership; stopping the dictation must succeed and paste
    expect(h.result.current.isDualChannelRecording).toBe(false);
    expect(h.result.current.hotkeyMayStop()).toBe(true);

    let outcome: any;
    await act(async () => {
        outcome = await h.result.current.handleStopRecording();
    });
    expect(outcome).toEqual({ kind: "text", text: "final text" });
    expect(backend.called("type_text")).toHaveLength(1);
});

// ============================================================================
// F-07 (P1): startRecordingOnce fires unserialized show_overlay and an unguarded
// 80ms delayed emitOverlayState('recording') after recording has paused/stopped.
// ============================================================================
test("f07_delayed_recording_overlay_emit_must_not_overwrite_paused_phase", async () => {
    setupDefaultRecordingHandlers();
    const h = mountUseRecording({ enableOverlayRef: { current: true } });
    await wait(5);

    let pausedDuringStartWindow: Promise<void> | null = null;
    backend.handlers.set("show_overlay", () => {
        if (!pausedDuringStartWindow) {
            // Pause right after show_overlay resolves, inside startRecordingOnce's 80ms sleep
            pausedDuringStartWindow = wait(10).then(async () => {
                await act(async () => {
                    await h.result.current.handlePauseRecording();
                });
            });
        }
        return null;
    });

    await act(async () => {
        await h.result.current.handleStartRecording(true);
    });
    if (pausedDuringStartWindow) await pausedDuringStartWindow;
    await wait(25);

    expect(h.result.current.isPaused).toBe(true);
    const phases = backend.called("set_overlay_state").map((c) => c.args?.phase);
    expect(phases.at(-1)).toBe("paused");
});

// ============================================================================
// F-10 (P1): useFileTranscriptionQueue reads stale queueRef.current in
// setTimeout(processNext, 0), starting cancelled/removed queued files as hidden
// uncancellable transcribe_file jobs.
// ============================================================================
test("f10_cancel_all_with_settling_job_must_not_start_cancelled_queued_file", async () => {
    const firstJob = deferred<any>();
    const startedPaths: string[] = [];
    backend.handlers.set("get_file_transcription_paused", () => false);
    backend.handlers.set("cancel_file_transcription", () => null);
    backend.handlers.set("transcribe_file", (args) => {
        startedPaths.push(args.path);
        if (args.path === "/first.wav") return firstJob.promise;
        return new Promise(() => {});
    });

    const { result } = renderHook(() =>
        useFileTranscriptionQueue({
            activeEngine: "granite",
            currentGraniteModel: "granite-speech-5",
            asrBackend: "cpu",
        }),
    );

    await act(async () => {
        result.current.addPaths(["/first.wav", "/second.wav"], "drop");
    });
    await waitFor(() => expect(startedPaths).toEqual(["/first.wav"]));

    // Queue cancelAll right before firstJob settles so cancelAll runs before
    // finally's setTimeout(processNext, 0) within the same timers turn, before
    // React's passive useEffect refreshes queueRef.current.
    setTimeout(() => {
        result.current.cancelAll();
    }, 0);
    firstJob.reject("Transcription cancelled");

    await act(async () => {
        await wait(30);
    });

    // Correct behavior: /second.wav was cancelled by cancelAll() and must never start
    expect(startedPaths).toEqual(["/first.wav"]);
});

test("f10_remove_queued_file_with_settling_job_must_not_start_removed_file", async () => {
    const firstJob = deferred<any>();
    const startedPaths: string[] = [];
    backend.handlers.set("get_file_transcription_paused", () => false);
    backend.handlers.set("transcribe_file", (args) => {
        startedPaths.push(args.path);
        if (args.path === "/first.wav") return firstJob.promise;
        return new Promise(() => {});
    });

    const { result } = renderHook(() =>
        useFileTranscriptionQueue({
            activeEngine: "granite",
            currentGraniteModel: "granite-speech-5",
            asrBackend: "cpu",
        }),
    );

    await act(async () => {
        result.current.addPaths(["/first.wav", "/second.wav"], "drop");
    });
    await waitFor(() => expect(startedPaths).toEqual(["/first.wav"]));

    const secondId = result.current.files.find((f) => f.path === "/second.wav")!.id;
    setTimeout(() => {
        result.current.removeFile(secondId);
    }, 0);
    firstJob.reject("corrupt audio");

    await act(async () => {
        await wait(30);
    });

    // Correct behavior: removed /second.wav must never be transcribed
    expect(startedPaths).toEqual(["/first.wav"]);
});

// ============================================================================
// F-12 (P2): External recording stop (recording-state { is_recording: false })
// leaves hotkey overlay stuck visible indefinitely.
// ============================================================================
test("f12_external_recording_stop_must_hide_hotkey_overlay", async () => {
    setupDefaultRecordingHandlers();
    const h = mountUseRecording({ enableOverlayRef: { current: true } });
    await wait(5);

    await act(async () => {
        await h.result.current.handleStartRecording(true);
    });
    await wait(20);
    backend.calls.length = 0;

    // External stop from tray or control server
    await act(async () => {
        backend.emit("recording-state", { is_recording: false, is_dual_channel: false });
    });
    await wait(20);

    expect(h.result.current.isRecording).toBe(false);
    expect(backend.called("hide_overlay").length).toBeGreaterThanOrEqual(1);
    expect(backend.called("set_overlay_state").some((c) => c.args?.phase === "hidden")).toBe(true);
});

// ============================================================================
// F-13 (P2): applyBackgroundLoadResult sets loadedEngine to activeEngineRef.current
// instead of the meeting live engine that actually loaded.
// ============================================================================
test("f13_background_load_result_for_meeting_live_engine_must_report_loaded_meeting_engine", async () => {
    setupDefaultRecordingHandlers();
    // Dictation uses whisper, meeting live transcript defaults to granite (unloaded -> backgroundLoad=true)
    backend.handlers.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    const h = mountUseRecording({
        activeEngineRef: { current: "whisper" },
        models: [{ id: "whisper-test", display_name: "Whisper", size_mb: 400 }],
        graniteModels: [{ id: "granite-speech-5", display_name: "Granite", size_mb: 500 }],
        currentModel: "whisper-test",
        currentGraniteModel: "granite-speech-5",
    });
    await wait(5);

    await act(async () => {
        await h.result.current.handleStartRecording(false, "dual_channel");
    });

    // Confirm start_recording actually requested granite with backgroundLoad: true
    const startCall = backend.called("start_recording")[0];
    expect(startCall.args.engine).toBe("granite");
    expect(startCall.args.backgroundLoad).toBe(true);

    h.loadedEngines.length = 0;
    await act(async () => {
        backend.emit("recording-model-loading", { loading: false, model_id: "granite-speech-5" });
    });

    // Correct behavior: loadedEngine must be set to "granite", not activeEngineRef ("whisper")
    expect(h.loadedEngines).toEqual(["granite"]);
});

// ============================================================================
// F-14 (P2): Toggling 'Mute background audio' off mid-recording skips
// unmute_system_audio, leaving system audio muted.
// ============================================================================
test("f14_disabling_mute_setting_mid_recording_must_still_unmute_on_stop", async () => {
    setupDefaultRecordingHandlers();
    const muteRef = { current: true };
    const h = mountUseRecording({ muteBackgroundAudioRef: muteRef });
    await wait(5);

    await act(async () => {
        await h.result.current.handleStartRecording();
    });
    expect(backend.called("mute_system_audio")).toHaveLength(1);

    // User toggles "Mute background audio" off while recording is active
    muteRef.current = false;

    await act(async () => {
        await h.result.current.handleStopRecording();
    });

    expect(backend.called("unmute_system_audio").length).toBeGreaterThanOrEqual(1);
});

// ============================================================================
// F-15 (P2): handleToggleAsrBackend persists asrBackend before loadEngineModel
// succeeds, and withEngineLoad skips re-checking isRecordingRef after file wait.
// ============================================================================
test("f15_toggle_asr_backend_failure_must_not_persist_failed_backend", async () => {
    backend.handlers.set("switch_model", () => ({
        ok: false,
        error: { code: "gpu_init_failed", message: "GPU unavailable" },
    }));
    backend.handlers.set("get_engine_selection_state", () => ({ loaded_engine: null }));

    const backendUpdates: Array<"gpu" | "cpu"> = [];
    const { result } = renderHook(() =>
        useEngineSwitch({
            models: [{ id: "whisper-test", display_name: "Whisper" }],
            graniteModels: [],
            cohere2Models: [],
            currentModel: "whisper-test",
            currentGraniteModel: null,
            currentCohere2Model: null,
            setCurrentModel: () => {},
            setCurrentGraniteModel: () => {},
            setCurrentCohere2Model: () => {},
            setBackendInfo: () => {},
            storeRef: { current: null },
            setHeaderStatus: () => {},
            setTrayState: async () => {},
            asrBackend: "cpu",
            setAsrBackend: (b) => { backendUpdates.push(b); },
            isRecordingRef: { current: false },
            downloadProgressRef: { current: {} },
        } as any),
    );

    await act(async () => {
        await result.current.handleToggleAsrBackend("gpu");
    });

    // Correct behavior: failed GPU reload must leave asrBackend on "cpu" (not call setAsrBackend("gpu"))
    expect(backendUpdates).toEqual([]);
});

test("f15_with_engine_load_must_recheck_is_recording_after_file_transcription_wait", async () => {
    backend.handlers.set("init_granite", () => ({ ok: true, data: "loaded", error: null }));
    backend.handlers.set("get_backend_info", () => "CPU");

    const isRecordingRef = { current: false };
    const isFileTranscribingRef = { current: true };
    const { result } = renderHook(() =>
        useEngineSwitch({
            models: [],
            graniteModels: [{ id: "granite-speech-5", display_name: "Granite" }],
            cohere2Models: [],
            currentModel: null,
            currentGraniteModel: "granite-speech-5",
            currentCohere2Model: null,
            setCurrentModel: () => {},
            setCurrentGraniteModel: () => {},
            setCurrentCohere2Model: () => {},
            setBackendInfo: () => {},
            storeRef: { current: null },
            setHeaderStatus: () => {},
            setTrayState: async () => {},
            asrBackend: "cpu",
            setAsrBackend: () => {},
            isRecordingRef,
            isFileTranscribingRef,
            downloadProgressRef: { current: {} },
        } as any),
    );

    let switching!: Promise<void>;
    await act(async () => {
        switching = result.current.handleSwitchToGranite();
        await wait(15);
        // Recording starts while withEngineLoad is waiting for the file transcription to end
        isRecordingRef.current = true;
        isFileTranscribingRef.current = false;
        await switching;
    });

    // Correct behavior: must NOT invoke init_granite once recording started
    expect(backend.called("init_granite")).toHaveLength(0);
});

// ============================================================================
// F-18 (P2): retranscribe rotates item.id (losing custom title & jumping
// selection) and FileJobDetail rename races persistFileHistory.
// ============================================================================
test("f18_retranscribe_must_preserve_custom_title_and_panel_selection", async () => {
    let callCount = 0;
    backend.handlers.set("list_transcript_history", () => []);
    backend.handlers.set("get_file_transcription_paused", () => false);
    backend.handlers.set("transcribe_file", (args) => {
        callCount += 1;
        if (callCount <= 2) return Promise.reject(new Error(`failed ${args.path}`));
        return new Promise(() => {});
    });

    render(<FileTranscriptionPanel activeEngine="granite" currentGraniteModel="granite-speech-5" asrBackend="cpu" />);
    const dropZone = screen.getByTestId("file-drop-zone");

    const makeDropEvent = (paths: string[]) => ({
        dataTransfer: {
            items: paths.map((p) => ({ getAsFile: () => ({ path: p }) })),
        },
    });

    await act(async () => {
        fireEvent.drop(dropZone, makeDropEvent(["/alpha.wav", "/beta.wav"]));
    });
    await waitFor(() => expect(callCount).toBe(2));

    // Select the second file (/beta.wav) via its row select button
    const cards = await screen.findAllByTestId(/^file-card-/);
    expect(cards).toHaveLength(2);
    const betaCard = cards.find((el) => el.textContent?.includes("beta"))!;
    const betaOldId = betaCard.getAttribute("data-testid")!.replace("file-card-", "");

    fireEvent.click(screen.getByTestId(`file-select-${betaOldId}`));
    await waitFor(() => expect(screen.getByTestId(`file-retry-${betaOldId}`)).toBeDefined());

    // Clicking Retry on beta.wav rotates its UUID; panel selection must stay on beta, not jump to alpha
    fireEvent.click(screen.getByTestId(`file-retry-${betaOldId}`));
    await waitFor(() => expect(callCount).toBe(3));

    // Correct behavior: detail pane must still show beta, not jump to alpha (firstRow)
    const detailHeading = screen.getByTestId("files-detail").querySelector("h2")?.textContent;
    expect(detailHeading).toBe("beta");
});

test("f18_retranscribe_must_migrate_custom_title_to_new_job_id", async () => {
    backend.handlers.set("get_file_transcription_paused", () => false);
    backend.handlers.set("transcribe_file", () => Promise.reject(new Error("boom")));

    const { result } = renderHook(() =>
        useFileTranscriptionQueue({
            activeEngine: "granite",
            currentGraniteModel: "granite-speech-5",
            asrBackend: "cpu",
        }),
    );

    await act(async () => {
        result.current.addPaths(["/meeting.wav"], "drop");
    });
    await waitFor(() => expect(result.current.files[0]?.status).toBe("error"));

    const oldItem = result.current.files[0];
    act(() => {
        result.current.rememberTitle(`job:${oldItem.id}`, "Board Sync");
    });
    expect(result.current.titles[`job:${oldItem.id}`]).toBe("Board Sync");

    backend.handlers.set("transcribe_file", () => new Promise(() => {}));
    await act(async () => {
        await result.current.retranscribe(oldItem);
    });

    const newItem = result.current.files[0];
    // Correct behavior: custom title "Board Sync" must stay attached to the retried item
    expect(result.current.titles[`job:${newItem.id}`]).toBe("Board Sync");
});

test("f18_file_job_detail_rename_while_history_saving_must_defer_db_rename", async () => {
    const saveGate = deferred<null>();
    backend.handlers.set("list_transcript_history", () => []);
    backend.handlers.set("get_file_transcription_paused", () => false);
    backend.handlers.set("transcribe_file", () => ({
        transcript: "Hello world",
        audio_duration_ms: 1000,
        processing_time_ms: 200,
    }));
    backend.handlers.set("save_transcript_history", () => saveGate.promise);
    backend.handlers.set("rename_file_transcript", () => {
        throw new Error("row does not exist yet");
    });

    const { FileJobDetail } = await import("../../src/files/FileJobDetail");
    const remembered: Record<string, string> = {};
    const savingItem = {
        id: "job-saving-1",
        path: "/talk.wav",
        importMethod: "drop" as const,
        name: "talk.wav",
        engine: "granite" as const,
        modelId: "granite-speech-5",
        status: "done" as const,
        transcript: "Hello world",
        historySaving: true,
    };

    render(
        <FileJobDetail
            item={savingItem}
            titles={{}}
            renaming="job:job-saving-1"
            setRenaming={() => {}}
            rememberTitle={(k, t) => { remembered[k] = t; }}
            setHistoryRefreshKey={() => {}}
            query=""
            menuAnchorRef={{ current: null }}
            menuOpen={false}
            setMenuOpen={() => {}}
            setMenuPoint={() => {}}
            menuPoint={null}
            copyText={async () => true}
            exportTranscript={() => {}}
            isDisabled={false}
            activeEngineRef={{ current: "granite" }}
            activeModelIdRef={{ current: "granite-speech-5" }}
            retranscribe={() => {}}
            cancelTranscription={() => {}}
            paused={false}
            togglePause={() => {}}
            revealSource={() => {}}
            setNotice={() => {}}
            removeFile={() => {}}
            setSelection={() => {}}
            retryHistorySave={() => {}}
            stepsFor={null}
            setStepsFor={() => {}}
        />,
    );

    const input = screen.getByTestId("file-library-title-input");
    await act(async () => {
        fireEvent.change(input, { target: { value: "Keynote" } });
        fireEvent.submit(input.closest("form")!);
        await wait(10);
    });

    // Correct behavior: while historySaving === true, must NOT invoke rename_file_transcript prematurely,
    // and MUST remember the title locally so persistFileHistory applies it after save_transcript_history resolves.
    expect(backend.called("rename_file_transcript")).toHaveLength(0);
    expect(remembered["job:job-saving-1"]).toBe("Keynote");
});

// ============================================================================
// NEW BUG F2-N1 (P1): Previous session's `recording-state { is_recording: false }`
// unconditionally bumps recordingGenerationRef even when isRecordingRef is already
// false, silently killing an in-flight back-to-back handleStartRecording retry!
// ============================================================================
test("f2_n1_previous_stop_event_must_not_abort_back_to_back_start_retry", async () => {
    setupDefaultRecordingHandlers();
    const stopGate = deferred<any>();
    const h = mountUseRecording();
    await wait(5);

    // Session 1 starts normally
    await act(async () => {
        await h.result.current.handleStartRecording(true);
    });
    expect(h.result.current.isRecording).toBe(true);

    // Session 1 stops: isRecordingRef becomes false immediately while Rust is still tearing down capture
    backend.handlers.set("stop_recording", () => stopGate.promise);
    let stop1!: Promise<any>;
    await act(async () => {
        stop1 = h.result.current.handleStopRecording();
        await wait(5);
    });

    // User immediately starts Session 2: first start_recording hits "starting or finishing" while Session 1 closes
    let startAttempts = 0;
    backend.handlers.set("start_recording", () => {
        startAttempts += 1;
        if (startAttempts <= 2) {
            throw "A recording is starting or finishing; try again in a moment";
        }
        return { ok: true, data: "started" };
    });

    let start2!: Promise<void>;
    await act(async () => {
        start2 = h.result.current.handleStartRecording(true);
        await wait(15);
        // Session 1 finishes closing capture and emits recording-state { is_recording: false }
        backend.emit("recording-state", { is_recording: false, is_dual_channel: false });
        await start2;
    });

    // Correct behavior: Session 2's retry loop must NOT be aborted by Session 1's late stop event
    expect(h.result.current.isRecording).toBe(true);
    expect(startAttempts).toBe(3);

    // Cleanup: Session 1's clip pastes in spoken order, so it waits while the newer
    // Session 2 records (DictationQueue). Stop Session 2 too, then let both settle.
    stopGate.resolve(stoppedDictation("clip 1"));
    backend.handlers.set("stop_recording", () => stoppedDictation("clip 2"));
    await act(async () => {
        await h.result.current.handleStopRecording();
        await stop1;
    });
});

// ============================================================================
// NEW BUG F2-N2 (P1): Rejected stop_recording (restored: true) leaves hotkey
// overlay stuck on "transcribing" AND clears hotkeySessionRef = false in finally
// while recording is still active, breaking the overlay on the retried Stop.
// ============================================================================
test("f2_n2_rejected_stop_must_restore_overlay_and_keep_hotkey_session_active", async () => {
    setupDefaultRecordingHandlers();
    const h = mountUseRecording({ enableOverlayRef: { current: true } });
    await wait(5);

    await act(async () => {
        await h.result.current.handleStartRecording(true);
    });
    await wait(20);
    backend.calls.length = 0;

    // First Stop fails transiently: capture is still live (restored = true)
    backend.handlers.set("stop_recording", () => {
        throw "A recording is starting or finishing; try again in a moment";
    });
    let firstOutcome: any;
    await act(async () => {
        firstOutcome = await h.result.current.handleStopRecording();
    });
    await wait(10);

    expect(firstOutcome).toEqual({ kind: "failed", restored: true });
    expect(h.result.current.isRecording).toBe(true);

    // Part A: overlay must revert from "transcribing" back to "recording"
    const phasesAfterRejectedStop = backend.called("set_overlay_state").map((c) => c.args?.phase);
    expect(phasesAfterRejectedStop.at(-1)).toBe("recording");

    // Part B: retrying Stop must still recognize hotkeySessionRef and emit "done" to overlay
    backend.calls.length = 0;
    backend.handlers.set("stop_recording", () => stoppedDictation("recovered text"));
    await act(async () => {
        await h.result.current.handleStopRecording();
    });
    await wait(10);

    const phasesAfterRetryStop = backend.called("set_overlay_state").map((c) => c.args?.phase);
    expect(phasesAfterRetryStop).toContain("done");
});

test("f2_n2_failed_cancel_must_not_clear_hotkey_session_while_recording_continues", async () => {
    setupDefaultRecordingHandlers();
    const h = mountUseRecording({ enableOverlayRef: { current: true } });
    await wait(5);

    await act(async () => {
        await h.result.current.handleStartRecording(true);
    });
    await wait(20);

    // Cancel fails transiently: recording is still live
    backend.handlers.set("cancel_recording", () => ({
        ok: false,
        error: { code: "busy", message: "Cancel busy" },
    }));
    await act(async () => {
        await h.result.current.handleCancelRecording();
    });
    expect(h.result.current.isRecording).toBe(true);

    // Subsequent Stop must still emit "done" to the hotkey overlay
    backend.calls.length = 0;
    backend.handlers.set("stop_recording", () => stoppedDictation("after failed cancel"));
    await act(async () => {
        await h.result.current.handleStopRecording();
    });
    await wait(10);

    const phases = backend.called("set_overlay_state").map((c) => c.args?.phase);
    expect(phases).toContain("done");
});

// ============================================================================
// NEW BUG F2-N3 (P2): createMeetingDictation.start() catch block ignores
// `started !== generation`, clobbering post-meeting overlay & playing bogus
// "A meeting is being recorded" error after meetingEnded().
// ============================================================================
test("f2_n3_meeting_dictation_start_failure_after_meeting_ended_must_not_error_or_clobber_overlay", async () => {
    const startGate = deferred<null>();
    backend.handlers.set("start_meeting_dictation", () => startGate.promise);

    const activity = {
        enableOverlayRef: { current: true },
        activeEngineRef: { current: "whisper" as const },
        hotkeySessionRef: { current: false },
        isRecordingRef: { current: true },
        isPausedRef: { current: false },
        startingRef: { current: false },
        activeProfileRef: { current: null },
    };
    const overlay = new OverlaySession(activity, { pending: () => 0, queued: () => 0, waiting: () => 0 });
    overlaysToClean.push(overlay);

    let errorSounds = 0;
    const headers: string[] = [];
    const meeting = createMeetingDictation({
        overlay,
        playError: () => { errorSounds += 1; },
        setHeaderStatus: (msg) => { headers.push(msg); },
    });

    const starting = meeting.toggle();
    await wait(5);

    // Meeting ends while start_meeting_dictation is in flight; user starts a regular dictation
    meeting.meetingEnded();
    activity.hotkeySessionRef.current = true;
    overlay.beginHotkeyBatch();
    await overlay.emit("recording");
    backend.calls.length = 0;

    // Backend rejects start_meeting_dictation because the meeting already ended
    startGate.reject(new Error("No meeting is recording"));
    await starting;
    await wait(5);

    expect(errorSounds).toBe(0);
    expect(headers).toEqual([]);
    expect(backend.called("set_overlay_state").map((c) => c.args?.phase)).not.toContain("start_failed");
});

// ============================================================================
// NEW BUG F2-N4 (P2): OverlayApp never resets micWaiting when overlay hides or
// starts a new recording session, leaving "Connecting mic…" stuck across sessions.
// ============================================================================
test("f2_n4_overlay_app_must_clear_mic_waiting_when_hidden_and_reopened", async () => {
    backend.handlers.set("get_overlay_state", () => null);
    render(<OverlayApp />);
    await waitFor(() => expect(backend.listeners.get("overlay-state")?.length ?? 0).toBeGreaterThan(0));

    // Session 1: recording starts, mic enters waiting state ("Connecting mic…")
    await act(async () => {
        backend.emit("overlay-state", { phase: "recording" });
        backend.emit("mic-waiting", "connecting");
    });
    expect(screen.getByTestId("overlay-mic-waiting")).toBeDefined();

    // Session 1 ends and hides without a trailing mic-waiting: false event
    await act(async () => {
        backend.emit("overlay-state", { phase: "hidden" });
    });

    // Session 2 starts on a working mic: must show waveform, NOT stale "Connecting mic…"
    await act(async () => {
        backend.emit("overlay-state", { phase: "recording" });
    });
    expect(screen.queryByTestId("overlay-mic-waiting") !== null).toBe(false);
});

// ============================================================================
// NEW BUG F2-N5 (P2): FileTranscriptionPanel.select() lacks a stale-request
// guard on get_transcript_history, showing an error from an abandoned search hit
// on top of the newly selected transcript.
// ============================================================================
test("f2_n5_stale_get_transcript_history_rejection_must_not_show_error_on_newer_selection", async () => {
    const staleFetch = deferred<any>();
    const rec1 = {
        id: 1,
        created_at: new Date().toISOString(),
        transcript: "Loaded transcript 1",
        engine: "granite",
        model_id: "granite-speech-5",
        audio_source: "first.wav",
        source_path: "/first.wav",
        import_method: "drop",
        duration_ms: 1000,
        processing_time_ms: 100,
        grammar_llm_used: false,
        kind: "file",
        job_id: null,
    };
    backend.handlers.set("list_transcript_history", () => [rec1]);
    backend.handlers.set("get_file_transcription_paused", () => false);
    backend.handlers.set("get_transcript_history", (args) => {
        if (args.id === 999) return staleFetch.promise;
        return rec1;
    });

    // Focus uncached record #999 (triggers get_transcript_history(999)), then switch to loaded record #1
    const { rerender } = render(
        <FileTranscriptionPanel
            activeEngine="granite"
            currentGraniteModel="granite-speech-5"
            asrBackend="cpu"
            focusRequest={{ id: 999, nonce: 1 }}
        />,
    );
    await waitFor(() => expect(backend.called("get_transcript_history")).toHaveLength(1));

    // User clicks loaded record #1 before #999 resolves
    const row1 = await screen.findByTestId("file-history-row-1");
    fireEvent.click(row1);
    await waitFor(() => expect(screen.getByText("Loaded transcript 1")).toBeDefined());

    // Now the stale #999 request rejects
    await act(async () => {
        staleFetch.reject("Record 999 deleted");
        await wait(10);
    });

    // Correct behavior: stale error from #999 must NOT appear while viewing #1
    expect(screen.queryByText(/Could not open this transcript/) !== null).toBe(false);
});
