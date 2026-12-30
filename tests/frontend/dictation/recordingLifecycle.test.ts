import { beforeEach, expect, mock, test, jest } from "bun:test";
import { renderHook } from "../hookHarness";

const listeners = new Map<string, (event: { payload: any }) => void>();
let calls: string[];
let argumentsByCommand: Map<string, any>;
let responses: Map<string, () => unknown>;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args?: unknown) => {
    calls.push(cmd);
    argumentsByCommand.set(cmd, args);
    if (responses.has(cmd)) return responses.get(cmd)!();
    switch (cmd) {
        case "get_granite_status": return { loaded: true, model_id: "granite-test" };
        case "get_cohere2_status": return { loaded: false, model_id: null };
        case "get_audio_source_mode": return "mic";
        case "check_meeting_permissions": return { microphone: "granted", system_audio: "granted" };
        case "start_recording": case "pause_recording": case "resume_recording": case "type_text": case "cancel_recording":
            return { ok: true, data: "ok" };
        case "stop_recording": return stopped();
        default: return null;
    }
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent,
    listen: async (name: string, callback: any) => {
        listeners.set(name, callback);
        return () => { if (listeners.get(name) === callback) listeners.delete(name); };
    }, emit: async () => {},
}));
// settings.json, for Settings › Meetings › Live transcript model.
let savedSettings: Record<string, unknown> = {};
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
mock.module("@tauri-apps/plugin-store", () => ({ ...realStore, Store: { load: async () => ({
    get: async (key: string) => savedSettings[key],
}) } }));
const { useRecording, START_RETRY_ATTEMPTS } = await import("../../../src/dictation/useRecording");
const { resetMeetingLiveModel } = await import("../../../src/meetings/meetingLive");
const { resetSettingsStore } = await import("../../../src/settings/store");
const stopped = () => ({ ok: true, data: {
    kind: "dictation", transcript: "final text", warnings: [], recording_path: null,
    meeting_id: null, duration_ms: 2000, too_short: false, history: { status: "saved", id: 1 },
} });
function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((done) => { resolve = done; });
    return { promise, resolve };
}
function fixture(options: { grammar?: boolean; mute?: boolean; file?: boolean; profiles?: any[]; overlay?: boolean; settings?: (open: boolean) => void; cohere2?: string[]; granite?: string[]; whisper?: string[]; engine?: string; onPasteSound?: () => void; onErrorSound?: () => void } = {}) {
    const phases: string[] = [], notices: any[] = [], transcripts: string[] = [], headers: string[] = [], loadedEngines: any[] = [];
    const noop = () => {};
    const hook = renderHook(() => useRecording({
        profilesRef: { current: options.profiles ?? [] },
        activeEngineRef: { current: options.engine ?? "granite" }, models: (options.whisper ?? []).map(id => ({ id })),
        graniteModels: (options.granite ?? ["granite-test"]).map(id => ({ id })), cohere2Models: (options.cohere2 ?? []).map(id => ({ id })),
        isFileTranscribingRef: { current: options.file ?? false },
        currentModel: options.whisper?.[0] ?? null, currentGraniteModel: "granite-test", currentCohere2Model: null, asrBackend: "cpu",
        setCurrentModel: noop, setLoadedEngine: (engine: any) => loadedEngines.push(engine), enableGrammarLMRef: { current: options.grammar ?? false },
        enableDenoiseRef: { current: true }, enableOverlayRef: { current: options.overlay ?? false },
        muteBackgroundAudioRef: { current: options.mute ?? false }, transcriptionStyleRef: { current: "Clean" },
        setHeaderStatus: (s: string) => headers.push(s), setTrayState: async () => {}, setIsSettingsOpen: options.settings ?? noop,
        dictionaryRef: { current: [] }, snippetsRef: { current: [] },
        setSessionPhase: (s: string) => phases.push(s), setSessionNotice: (n: any) => notices.push(n),
        setSessionTranscript: (s: string) => transcripts.push(s), playPaste: options.onPasteSound, playError: options.onErrorSound,
    } as any));
    return { ...hook, phases, notices, transcripts, headers, loadedEngines };
}
const fire = (event: string, payload: unknown) => listeners.get(event)!({ payload });
beforeEach(() => {
    calls = []; argumentsByCommand = new Map(); responses = new Map(); listeners.clear();
    savedSettings = {}; resetMeetingLiveModel(); resetSettingsStore();
});
const saveLiveModel = (id: string) => { savedSettings.meeting_live_model = id; };

test("double Stop sends one command and stays processing until it completes", async () => {
    const h = fixture();
    await h.handle.current.handleStartRecording();
    const pending = deferred<any>(); responses.set("stop_recording", () => pending.promise);
    const first = h.handle.current.handleStopRecording();
    const second = h.handle.current.handleStopRecording();
    await h.settle();
    const count = calls.filter(c => c === "stop_recording").length;
    const processing = h.handle.current.isProcessingTranscript;
    expect(h.handle.current.pendingDictations).toBe(1);
    pending.resolve(stopped()); await Promise.all([first, second]); await h.settle();
    expect(count).toBe(1); expect(processing).toBe(true);
    expect(h.handle.current.pendingDictations).toBe(0);
    expect(calls.filter(c => c === "type_text")).toHaveLength(1);
});

test("double Start while a model is loading opens devices only once", async () => {
    const pending = deferred<any>(); responses.set("get_granite_status", () => pending.promise);
    const h = fixture();
    const first = h.handle.current.handleStartRecording();
    const second = h.handle.current.handleStartRecording();
    await h.settle(); expect(calls).not.toContain("start_recording");
    pending.resolve({ loaded: true, model_id: "granite-test" });
    await Promise.all([first, second]); await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(1);
});

test("a dictation can start while the last one is transcribed, and they paste in order", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const pasted: string[] = [];
    responses.set("type_text", () => { pasted.push((argumentsByCommand.get("type_text") as any).text); return { ok: true, data: null, error: null }; });
    const first = deferred<any>(); responses.set("stop_recording", () => first.promise);
    const stopFirst = h.handle.current.handleStopRecording(); await h.settle();

    // The next start has been asked for, but its recording event has not arrived.
    const secondStart = deferred<any>();
    responses.set("start_recording", () => secondStart.promise);
    const startSecond = h.handle.current.handleStartRecording(); await h.settle();
    first.resolve({ ...stopped(), data: { ...stopped().data, transcript: "first clip" } });
    await h.settle();
    expect(pasted).toEqual([]);
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.handle.current.waitingDictations).toBeGreaterThan(0);

    // Once that start is recording, the older clip still waits.
    secondStart.resolve({ ok: true, data: "ok" });
    await startSecond; await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(2);
    expect(h.handle.current.isRecording).toBe(true);
    expect(pasted).toEqual([]);

    // The second stops and finishes quickly; the first still pastes first.
    responses.set("stop_recording", () => ({ ...stopped(), data: { ...stopped().data, transcript: "second clip" } }));
    const stopSecond = h.handle.current.handleStopRecording();
    await Promise.all([stopFirst, stopSecond]); await h.settle();
    expect(pasted).toEqual(["first clip", "second clip"]);
});

test("a manually started meeting shows both channels before any level event", async () => {
    const h = fixture({ mute: true }); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    expect(h.handle.current.isDualChannelRecording).toBe(true);
    expect(calls).not.toContain("mute_system_audio");
});

test("the hotkey may stop a dictation or a meeting it started, not a meeting started elsewhere", async () => {
    const meeting = fixture();
    await meeting.handle.current.handleStartRecording(false, "dual_channel"); await meeting.settle();
    expect(meeting.handle.current.hotkeyMayStop()).toBe(false);

    const byHotkey = fixture();
    await byHotkey.handle.current.handleStartRecording(true, "in_person"); await byHotkey.settle();
    expect(byHotkey.handle.current.hotkeyMayStop()).toBe(true);

    const dictation = fixture();
    await dictation.handle.current.handleStartRecording(false); await dictation.settle();
    expect(dictation.handle.current.hotkeyMayStop()).toBe(true);
});

test("denied system audio never loads a model or starts a mic-only meeting", async () => {
    responses.set("check_meeting_permissions", () => ({ microphone: "granted", system_audio: "denied" }));
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    expect(calls).not.toContain("start_recording");
    expect(calls).not.toContain("get_granite_status");
    expect(h.handle.current.isRecording).toBe(false);
    const notice = h.notices.at(-1);
    expect(notice.code).toBe("system_audio_permission_denied");
    notice.actions[0].onClick(); await h.settle();
    expect(calls).toContain("open_system_audio_settings");
});

test("an undecided audio grant is requested and verified before opening tracks", async () => {
    let granted = false;
    responses.set("check_meeting_permissions", () => ({ microphone: "granted", system_audio: granted ? "granted" : "undetermined" }));
    responses.set("request_system_audio_permission", () => { granted = true; return "granted"; });
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    expect(calls.indexOf("request_system_audio_permission")).toBeLessThan(calls.indexOf("start_recording"));
    expect(h.handle.current.isDualChannelRecording).toBe(true);
});

test("an unreadable permission status fails closed while dictation remains independent", async () => {
    responses.set("check_meeting_permissions", () => null);
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel");
    expect(calls).not.toContain("start_recording");
    expect(h.notices.at(-1).code).toBe("meeting_permission_check_failed");
    calls.length = 0;
    await h.handle.current.handleStartRecording(false, "mic");
    expect(calls).toContain("start_recording");
    expect(calls).not.toContain("check_meeting_permissions");
});

test("a permission reply after an external Stop cannot open a new capture", async () => {
    const pending = deferred<any>();
    responses.set("check_meeting_permissions", () => pending.promise);
    const h = fixture(); const start = h.handle.current.handleStartRecording(false, "dual_channel");
    await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    pending.resolve({ microphone: "granted", system_audio: "granted" });
    await start; await h.settle();
    expect(calls).not.toContain("start_recording");
});

test("silent caller warning has a retry action and clears when sound returns", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    fire("meeting-audio-status", { status: "silent", message: "If someone is speaking, check call audio" });
    const notice = h.notices.at(-1);
    expect(notice.code).toBe("meeting_audio_unverified");
    expect(notice.sticky).toBe(true);
    notice.actions[0].onClick(); await h.settle();
    expect(calls).toContain("retry_meeting_audio_capture");
    fire("meeting-audio-status", { status: "restored", message: "Call audio received" });
    expect(h.notices.at(-1)).toBe(null);
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    const count = h.notices.length;
    fire("meeting-audio-status", { status: "silent", message: "Late warning" });
    expect(h.notices).toHaveLength(count);
});

test("a capture that cannot recover is not described as still reconnecting", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    fire("meeting-audio-status", { status: "failed", message: "Meeting audio capture could not recover. The captured recording will be saved." });
    expect(h.notices.at(-1)).toMatchObject({ code: "meeting_audio_failed", title: "Meeting audio stopped", level: "error" });
    fire("meeting-audio-status", { status: "restored", message: "Call audio is coming through." });
    expect(h.notices.at(-1).code).toBe("meeting_audio_failed");
});

test("a lost microphone says the call is still recording and stays up while call audio flows", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    fire("meeting-audio-status", { status: "mic_lost", message: "Your microphone stopped. Still recording the other participants." });
    expect(h.notices.at(-1)).toMatchObject({ code: "meeting_mic_lost", title: "Your microphone stopped", level: "warning" });
    fire("meeting-audio-status", { status: "restored", message: "Call audio is coming through." });
    expect(h.notices.at(-1).code).toBe("meeting_mic_lost");
    expect(h.handle.current.isRecording).toBe(true);
});

test("a finished meeting stop does not disarm or unmute a newer recording", async () => {
    const h = fixture({ mute: true });
    await h.handle.current.handleStartRecording(false, "dual_channel");
    const pending = deferred<any>();
    responses.set("stop_recording", () => pending.promise);
    const stop = h.handle.current.handleStopRecording();
    await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    // A new call starts while the old meeting is still finishing.
    fire("recording-state", { is_recording: true, is_dual_channel: true });
    const unmutesBefore = calls.filter(c => c === "unmute_system_audio").length;
    pending.resolve({ ok: true, data: {
        kind: "meeting", transcript: "kept", warnings: [], recording_path: null,
        meeting_id: 4, duration_ms: 5000, too_short: false, history: { status: "skipped" },
    } });
    await stop; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isDualChannelRecording).toBe(true);
    expect(calls.filter(c => c === "unmute_system_audio").length).toBe(unmutesBefore);
    fire("meeting-audio-status", { status: "silent", message: "If someone is speaking, check call audio" });
    expect(h.notices.at(-1)?.code).toBe("meeting_audio_unverified");
});

test("system-audio fallback stays visible during capture and clears on external Stop", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    fire("meeting-audio-status", { status: "fallback", message: "Recording all system audio" });
    fire("meeting-audio-status", { status: "restored", message: "Sound received" });
    expect(h.notices.at(-1).code).toBe("meeting_audio_fallback");
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    expect(h.notices.at(-1)).toBe(null);
});

test("late meeting levels cannot restore meeting UI after backend Stop", async () => {
    const h = fixture();
    fire("recording-state", { is_recording: true, is_dual_channel: true }); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false }); await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.handle.current.isDualChannelRecording).toBe(false);
    // Levels go straight to the meters (useDualLevels), never through recording state.
    expect(listeners.has("dual-audio-levels")).toBe(false);
});

const { useDualLevels } = await import("../../../src/meetings/useDualLevels");

test("meeting meters follow levels only while a call is recorded, and late levels after Stop are ignored", async () => {
    let active = true;
    const h = renderHook(() => useDualLevels(active));
    await h.settle();
    fire("dual-audio-levels", { mic: 0.3, system: 0.4 }); await h.settle();
    expect(h.handle.current).toEqual({ mic: 0.3, system: 0.4 });
    active = false; h.rerender(); await h.settle();
    expect(h.handle.current).toEqual({ mic: 0, system: 0 });
    expect(listeners.has("dual-audio-levels")).toBe(false);
    h.unmount();
});

test("failed pause leaves capture live and accepts subsequent chunks", async () => {
    responses.set("pause_recording", () => ({ ok: false, error: { message: "device failed" } }));
    const h = fixture(); await h.handle.current.handleStartRecording();
    await h.handle.current.handlePauseRecording(); h.handle.current.handleTranscriptionChunk(" hello"); await h.settle();
    expect(h.handle.current.isPaused).toBe(false); expect(h.handle.current.isRecording).toBe(true);
    expect(h.transcripts.at(-1)).toBe("hello");
});

test("pause rejects chunks; failed resume remains paused; successful resume accepts them", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    await h.handle.current.handlePauseRecording(); h.handle.current.handleTranscriptionChunk(" stale");
    responses.set("resume_recording", () => ({ ok: false, error: { message: "device failed" } }));
    await h.handle.current.handleResumeRecording(); await h.settle();
    expect(h.handle.current.isPaused).toBe(true); expect(h.transcripts.at(-1)).toBe("");
    responses.delete("resume_recording"); await h.handle.current.handleResumeRecording();
    h.handle.current.handleTranscriptionChunk(" fresh"); expect(h.transcripts.at(-1)).toBe("fresh");
});

test("tail chunks are accepted during Stop and stale chunks rejected after completion", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    h.handle.current.handleTranscriptionChunk("First sentence."); h.handle.current.handleTranscriptionChunk("Second sentence.");
    expect(h.transcripts.at(-1)).toBe("First sentence. Second sentence.");
    const pending = deferred<any>(); responses.set("stop_recording", () => pending.promise);
    const stop = h.handle.current.handleStopRecording(); await h.settle();
    h.handle.current.handleTranscriptionChunk(" tail"); expect(h.transcripts.at(-1)).toBe("First sentence. Second sentence. tail");
    pending.resolve(stopped()); await stop;
    h.handle.current.handleTranscriptionChunk(" stale"); expect(h.transcripts.at(-1)).toBe("final text");
});

test("paste failure preserves history and restores muted audio", async () => {
    responses.set("type_text", () => ({ ok: false, error: { code: "secure_input" } }));
    const h = fixture({ mute: true }); await h.handle.current.handleStartRecording();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(calls).toContain("update_transcript_history"); expect(calls).toContain("unmute_system_audio");
    expect(h.notices.at(-1)?.code).toBe("paste_blocked_secure_input"); expect(h.phases.at(-1)).toBe("warning");
    expect(h.transcripts.at(-1)).toBe("final text"); expect(h.handle.current.isProcessingTranscript).toBe(false);
});

test("the paste sound waits until the speakers are unmuted, however long that takes", async () => {
    for (const mute of [true, false]) {
        const events: string[] = [];
        const unmute = deferred<null>();
        responses.set("unmute_system_audio", () => unmute.promise.then(() => { events.push("unmuted"); return null; }));
        const h = fixture({ mute, onPasteSound: () => events.push("sound") });
        await h.handle.current.handleStartRecording();
        const stop = h.handle.current.handleStopRecording(); await h.settle();
        // The text itself doesn't wait for the speakers.
        expect(calls).toContain("type_text");
        expect(events).toEqual(mute ? [] : ["sound"]);
        unmute.resolve(null); await stop; await h.settle();
        expect(events).toEqual(mute ? ["unmuted", "sound"] : ["sound"]);
    }
});

test("the paste sound still plays when unmuting fails", async () => {
    responses.set("unmute_system_audio", () => { throw new Error("no output"); });
    let sounds = 0;
    const h = fixture({ mute: true, onPasteSound: () => { sounds += 1; } });
    await h.handle.current.handleStartRecording();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(sounds).toBe(1);
});

test("grammar failure keeps the original transcript and its warning after paste succeeds", async () => {
    responses.set("correct_text", () => { throw new Error("model unavailable"); });
    const h = fixture({ grammar: true }); await h.handle.current.handleStartRecording();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(h.transcripts.at(-1)).toBe("final text");
    expect(h.notices.at(-1)?.title).toBe("Grammar correction failed"); expect(h.phases.at(-1)).toBe("warning");
    expect(argumentsByCommand.get("update_transcript_history").grammarLlmUsed).toBe(false);
});

test("successful grammar correction is pasted and saved with truthful history metadata", async () => {
    responses.set("correct_text", () => "Final corrected text.");
    const h = fixture({ grammar: true }); await h.handle.current.handleStartRecording();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(argumentsByCommand.get("type_text")).toEqual({ text: "Final corrected text." });
    expect(argumentsByCommand.get("update_transcript_history")).toMatchObject({ transcript: "Final corrected text.", grammarLlmUsed: true });
    expect(h.phases.at(-1)).toBe("success"); expect(h.notices.at(-1)).toBeNull();
});

test("paste failure does not hide capture, history or grammar failure warnings", async () => {
    responses.set("correct_text", () => { throw new Error("model unavailable"); });
    responses.set("type_text", () => ({ ok: false, error: { code: "secure_input" } }));
    responses.set("stop_recording", () => ({ ok: true, data: { ...stopped().data,
        warnings: ["Capture lost 960 frames"], history: { status: "not_saved", error: "disk full", recording_path: "/tmp/recovery.wav" },
    } }));
    responses.set("save_transcript_history", () => { throw new Error("disk full"); });
    const h = fixture({ grammar: true }); await h.handle.current.handleStartRecording();
    await h.handle.current.handleStopRecording(); await h.settle();
    const notice = h.notices.at(-1);
    expect(notice.code).toBe("paste_blocked_secure_input");
    for (const message of ["960 frames", "disk full", "recovery.wav", "grammar correction step failed"]) expect(notice.message).toContain(message);
    expect(h.transcripts.at(-1)).toBe("final text");
});

test("cancel failure retains active recording and a successful retry clears it", async () => {
    responses.set("cancel_recording", () => { throw new Error("device busy"); });
    const h = fixture(); await h.handle.current.handleStartRecording(false, "dual_channel");
    await h.handle.current.handleCancelRecording(); await h.settle(); expect(h.handle.current.isRecording).toBe(true);
    responses.delete("cancel_recording"); await h.handle.current.handleCancelRecording(); await h.settle();
    expect(h.handle.current.isRecording).toBe(false); expect(h.handle.current.isDualChannelRecording).toBe(false);
    expect(h.notices.at(-1)?.title).toBe("Recording discarded");
});

test("a pending pause cannot put a stopped recording back into the paused state", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const pending = deferred<any>(); responses.set("pause_recording", () => pending.promise);
    const pause = h.handle.current.handlePauseRecording();
    await h.handle.current.handleStopRecording();
    pending.resolve({ ok: true, data: "paused" }); await pause; await h.settle();
    expect(h.handle.current.isPaused).toBe(false); expect(h.phases.at(-1)).toBe("success");
});

test("a pending resume cannot change the phase of a newer recording", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording(); await h.handle.current.handlePauseRecording();
    const pending = deferred<any>(); responses.set("resume_recording", () => pending.promise);
    const resume = h.handle.current.handleResumeRecording();
    await h.handle.current.handleStopRecording(); await h.handle.current.handleStartRecording();
    await h.handle.current.handlePauseRecording();
    pending.resolve({ ok: true, data: "resumed" }); await resume; await h.settle();
    expect(h.handle.current.isPaused).toBe(true); expect(h.phases.at(-1)).toBe("paused");
});


test("external starts initialize the timer and reset prior pause and transcript state", async () => {
    const originalNow = Date.now;
    let now = 100_000;
    Date.now = () => now;
    try {
        const h = fixture(); await h.settle();
        fire("recording-state", { is_recording: true, is_dual_channel: false });
        expect(h.handle.current.getRecordingMs()).toBe(0);
        now += 2000;
        await h.handle.current.handlePauseRecording();
        now += 5000;
        fire("recording-state", { is_recording: false, is_dual_channel: false });
        now += 3000;
        fire("recording-state", { is_recording: true, is_dual_channel: false, is_in_person: true });
        await h.settle();
        expect(h.handle.current.isPaused).toBe(false);
        expect(h.handle.current.getRecordingMs()).toBe(0);
        expect(h.handle.current.getLiveTranscript()).toBe("");
        now += 1500;
        expect(h.handle.current.getRecordingMs()).toBe(1500);
        fire("recording-state", { is_recording: true, is_dual_channel: false, is_in_person: true });
        expect(h.handle.current.getRecordingMs()).toBe(1500); // Duplicate event must not reset it.
    } finally { Date.now = originalNow; }
});

test("voice setup blocks button and hotkey starts before loading or opening audio", async () => {
    const h = fixture(); await h.settle();
    fire("voice-enrollment-state", { active: true }); await h.settle();
    expect(h.handle.current.isVoiceEnrolling).toBe(true);
    await h.handle.current.handleStartRecording();
    await h.handle.current.handleStartRecording(true);
    expect(calls).not.toContain("get_granite_status");
    expect(calls).not.toContain("start_recording");
    fire("voice-enrollment-state", { active: false }); await h.settle();
    await h.handle.current.handleStartRecording();
    expect(calls).toContain("start_recording");
});

test("an old voice status response cannot overwrite a newer enrollment event", async () => {
    const pending = deferred<any>(); responses.set("get_my_voice", () => pending.promise);
    const h = fixture(); await h.settle();
    fire("voice-enrollment-state", { active: true });
    pending.resolve({ active: false }); await h.settle();
    expect(h.handle.current.isVoiceEnrolling).toBe(true);
});

test("mounting during voice enrollment hydrates the busy state", async () => {
    responses.set("get_my_voice", () => ({ active: true }));
    const h = fixture(); await h.settle();
    expect(h.handle.current.isVoiceEnrolling).toBe(true);
    await h.handle.current.handleStartRecording();
    expect(calls).not.toContain("start_recording");
});

test("recording during a file skips the conflicting UI model load and supplies the model to the priority worker", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    const h = fixture({ file: true }); await h.settle();
    await h.handle.current.handleStartRecording(true);
    expect(calls).toContain("start_recording"); expect(calls).not.toContain("load_granite_model");
    expect(argumentsByCommand.get("start_recording")).toMatchObject({ modelId: "granite-test", useGpu: false });
    expect(h.headers).toContain("Pausing file transcription at the next chunk…");
    expect(h.handle.current.isRecordingRef.current).toBe(true);
});

test("an unloaded model does not delay Start: recording begins at once and the backend loads it", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(calls).not.toContain("init_granite");
    expect(calls).toContain("start_recording");
    expect(argumentsByCommand.get("start_recording")).toMatchObject({
        modelId: "granite-test", engine: "granite", backgroundLoad: true,
    });
    expect(h.handle.current.isRecording).toBe(true);
    // The backend reports the model ready: no failure, recording continues.
    fire("recording-model-loading", { loading: false, model_id: "granite-test" });
    await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(calls).not.toContain("cancel_recording");
});

test("a model that fails to load during a dictation keeps what was said and says why", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    fire("recording-model-loading", { loading: false, model_id: "granite-test", error: "model file is corrupt" });
    await h.settle();
    expect(calls).not.toContain("cancel_recording");
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.notices.at(-1)).toMatchObject({ title: "Model failed to load", sticky: true });
    expect(h.notices.at(-1).message).toContain("model file is corrupt");
    // Stopping finds no model: the backend saves the audio in History.
    responses.set("stop_recording", () => ({ ok: true, data: { ...stopped().data, transcript: "", warnings: ["Final transcription failed: no model"] } }));
    await h.handle.current.handleStopRecording();
    await h.settle();
    expect(h.notices.at(-1)).toMatchObject({ code: "transcription_failed" });
    expect(h.notices.at(-1).message).toContain("saved in History");
});

test("a dictation that couldn't be transcribed doesn't say nothing was heard", async () => {
    const overlay: string[] = [];
    responses.set("set_overlay_state", () => { overlay.push(argumentsByCommand.get("set_overlay_state").phase); });
    const h = fixture({ overlay: true });
    await h.handle.current.handleStartRecording(true);
    await h.settle();
    responses.set("stop_recording", () => ({ ok: true, data: { ...stopped().data, transcript: "", warnings: ["Final transcription failed: no model"] } }));
    await h.handle.current.handleStopRecording();
    await h.settle();
    expect(overlay).toContain("transcription_failed");
    expect(overlay).not.toContain("nothing_heard");
});

test("a model the graphics card refused keeps the dictation going and says it's on the processor", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    fire("recording-model-loading", { loading: false, model_id: "granite-test", gpu_refused: true });
    await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.notices.at(-1)).toMatchObject({ code: "gpu_refused", sticky: true });
    expect(h.notices.at(-1).message).toContain("reopen Taurscribe");
    fire("recording-model-loading", { loading: false, model_id: "granite-test", gpu_refused: true, reopens: true });
    await h.settle();
    expect(h.notices.at(-1).message).toContain("reopens itself");
});

test("a call recording waits for a model that is still loading instead of failing", async () => {
    // Loading at launch, then another model that this meeting can't share.
    const refusals: (() => unknown)[] = [
        () => { throw "A model switch is in progress"; },
        () => ({ ok: false, error: { code: "engine_loading", message: "Whisper (base.en) is still loading. Wait for it to finish before recording with Granite (granite-test)." } }),
    ];
    responses.set("start_recording", () => refusals.length ? refusals.shift()!() : { ok: true, data: "started" });
    const h = fixture();
    await h.handle.current.handleStartRecording(false, "dual_channel");
    await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(3);
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.headers.some(m => m.includes("once the speech model has loaded"))).toBe(true);
    expect(h.notices.filter(Boolean)).toHaveLength(0);
});

test("a dictation is told at once that another model is loading", async () => {
    responses.set("start_recording", () => { throw "A model switch is in progress"; });
    const h = fixture();
    await h.handle.current.handleStartRecording(true);
    await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(1);
    expect(h.handle.current.isRecording).toBe(false);
});

test("a model that loads before start_recording replies doesn't leave the loading status up", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    responses.set("start_recording", () => {
        fire("recording-model-loading", { loading: false, model_id: "granite-test" });
        return { ok: true, data: "ok" };
    });
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.headers.at(-1)).toBe("Model loaded. Transcribing…");
    expect(h.headers.some(m => m.includes("keep talking"))).toBe(false);
});

test("a model that fails before start_recording replies still keeps the dictation", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    responses.set("start_recording", () => {
        fire("recording-model-loading", { loading: false, model_id: "granite-test", error: "model file is corrupt" });
        return { ok: true, data: "ok" };
    });
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(calls).not.toContain("cancel_recording");
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.notices.at(-1)).toMatchObject({ title: "Model failed to load" });
    expect(h.notices.at(-1).message).toContain("model file is corrupt");
});

test("a model that loads while a start fails still shows as loaded", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    responses.set("start_recording", () => {
        fire("recording-model-loading", { loading: false, model_id: "granite-test" });
        return { ok: false, error: { code: "no_input_device", message: "No input device found." } };
    });
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.loadedEngines.at(-1)).toBe("granite");
});

test("a model that loads while an externally stopped start is in flight still shows as loaded", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    const pending = deferred<any>(); responses.set("start_recording", () => pending.promise);
    const h = fixture();
    const start = h.handle.current.handleStartRecording();
    await h.settle();
    // A stop from outside only ever follows the backend's "recording" event.
    fire("recording-state", { is_recording: true, is_dual_channel: false });
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    fire("recording-model-loading", { loading: false, model_id: "granite-test" });
    pending.resolve({ ok: true, data: "ok" });
    await start; await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.loadedEngines.at(-1)).toBe("granite");
});

test("a loaded model keeps the normal start: no background load requested", async () => {
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(argumentsByCommand.get("start_recording")).toMatchObject({ backgroundLoad: false });
});

test("start retries only while a recording is still starting or finishing", async () => {
    let tries = 0;
    responses.set("start_recording", () => {
        tries += 1;
        if (tries < 3) throw new Error("A recording is starting or finishing; try again in a moment");
        return { ok: true, data: "ok" };
    });
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(tries).toBe(3);
    expect(h.handle.current.isRecording).toBe(true);

    tries = 0;
    responses.set("start_recording", () => { tries += 1; throw new Error("No input device found."); });
    const other = fixture();
    await other.handle.current.handleStartRecording();
    await other.settle();
    expect(tries).toBe(1);
    expect(other.handle.current.isRecording).toBe(false);
    expect(other.headers.some((msg: string) => msg.includes("No input device"))).toBe(true);
    h.unmount();
    other.unmount();
});

test("a start gives up after START_RETRY_ATTEMPTS busy replies from the microphone", async () => {
    try {
        jest.useFakeTimers();
        let tries = 0;
        responses.set("start_recording", () => {
            tries += 1;
            throw new Error("A recording is starting or finishing; try again in a moment");
        });
        const h = fixture();
        const start = h.handle.current.handleStartRecording();
        for (let n = 0; n < START_RETRY_ATTEMPTS; n++) {
            await h.settle();
            jest.advanceTimersByTime(50);
        }
        await start;
        await h.settle();
        // attempt 0 through the last attempt, then the same error is rethrown.
        expect(tries).toBe(START_RETRY_ATTEMPTS + 1);
        expect(h.handle.current.isRecording).toBe(false);
        h.unmount();
    } finally {
        jest.useRealTimers();
    }
});

test("a thrown start clears the in-flight generation", async () => {
    responses.set("start_recording", () => { throw new Error("microphone disappeared"); });
    const h = fixture();
    await h.handle.current.handleStartRecording();
    await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(1);
    expect(h.loadedEngines).not.toContain("granite");
    // A load result that arrives after the throw must apply, not stay parked
    // on a generation the start already left.
    fire("recording-model-loading", { loading: false, model_id: "granite-test" });
    await h.settle();
    expect(h.loadedEngines.at(-1)).toBe("granite");
    expect(h.handle.current.isRecording).toBe(false);
    h.unmount();
});


test("app profile is snapshotted at Start and overrides cleanup and vocabulary",async()=>{
 const profile={id:"work",name:"Project mail",pattern:"Mail",enabled:true,style:"Formatted",vocabulary:["Taurscribe"]};
 responses.set("get_active_context_preview",()=>({active_window:"Mail — Project"}));
 responses.set("correct_text",()=>"Cleaned text");
 const h=fixture({grammar:true,profiles:[profile]});await h.handle.current.handleStartRecording();
 expect(argumentsByCommand.get("start_recording").profileVocabulary).toEqual(["Taurscribe"]);
 profile.style="Original";profile.vocabulary.push("Later");
 await h.handle.current.handleStopRecording();
 expect(argumentsByCommand.get("correct_text")).toMatchObject({style:"Formatted",vocabulary:["Taurscribe"],appContext:"Mail — Project"});
 expect(argumentsByCommand.get("set_transcript_profile")).toEqual({id:1,name:"Project mail"});
 h.unmount();
});
test("Original profile bypasses FlowScribe and no-match uses global cleanup",async()=>{
 const profile={id:"terminal",name:"Terminal",pattern:"Terminal",enabled:true,style:"Original",vocabulary:[]};
 responses.set("get_active_context_preview",()=>({active_window:"Terminal"}));
 const h=fixture({grammar:true,profiles:[profile]});await h.handle.current.handleStartRecording();await h.handle.current.handleStopRecording();expect(calls).not.toContain("correct_text");h.unmount();
 calls=[];responses.set("get_active_context_preview",()=>({active_window:"Notes"}));responses.set("correct_text",()=>"Cleaned text");
 const j=fixture({grammar:true,profiles:[profile]});await j.handle.current.handleStartRecording();await j.handle.current.handleStopRecording();expect(argumentsByCommand.get("correct_text").style).toBe("Clean");j.unmount();
});
test("bookmark hotkey only marks meetings and excludes paused time",async()=>{
 const h=fixture();await h.handle.current.handleStartRecording();await h.handle.current.handleAddBookmark();expect(calls).not.toContain("add_recording_bookmark");await h.handle.current.handleStopRecording();
 await h.handle.current.handleStartRecording(false,"in_person");await h.settle();
 await h.handle.current.handlePauseRecording();const at=h.handle.current.getRecordingMs();await new Promise(r=>setTimeout(r,15));
 fire("hotkey-bookmark",null);await h.settle();expect(argumentsByCommand.get("add_recording_bookmark").atMs).toBe(at);
 h.unmount();expect(listeners.has("hotkey-bookmark")).toBe(false);
});

test("a profile label failure does not claim the transcript edits were lost",async()=>{
 responses.set("get_active_context_preview",()=>({active_window:"Mail"}));
 responses.set("set_transcript_profile",()=>{throw new Error("label unavailable");});
 const h=fixture({profiles:[{id:"mail",name:"Mail",pattern:"Mail",enabled:true,style:"Default",vocabulary:[]}]});
 await h.handle.current.handleStartRecording();await h.handle.current.handleStopRecording();
 expect(calls).toContain("update_transcript_history");expect(h.notices.filter(Boolean).some(n=>n.title==="Profile label not saved")).toBe(true);h.unmount();
});


test("an overlay stays processing after the first paste until the second clip pastes", async () => {
    try {
    const h = fixture({ overlay: true });
    const overlayStates: any[] = [];
    const pasted: string[] = [];
    responses.set("set_overlay_state", () => { overlayStates.push({ ...argumentsByCommand.get("set_overlay_state") }); });
    responses.set("type_text", () => { pasted.push(argumentsByCommand.get("type_text").text); return { ok: true, data: null }; });
    await h.handle.current.handleStartRecording(true);
    const first = deferred<any>(), second = deferred<any>();
    responses.set("stop_recording", () => first.promise);
    const stopFirst = h.handle.current.handleStopRecording(); await h.settle();
    await h.handle.current.handleStartRecording(true); await h.settle();
    responses.set("stop_recording", () => second.promise);
    const stopSecond = h.handle.current.handleStopRecording(); await h.settle();
    // Both captures are running (their starts wait on real timers); the overlay's
    // hide delay from here on is driven by the fake clock.
    jest.useFakeTimers();
    first.resolve({ ...stopped(), data: { ...stopped().data, transcript: "first clip" } });
    await stopFirst; await h.settle();
    expect(pasted).toEqual(["first clip"]);
    expect(overlayStates.at(-1).phase).toBe("transcribing");
    jest.advanceTimersByTime(1600); await h.settle();
    expect(calls).not.toContain("hide_overlay");
    second.resolve({ ...stopped(), data: { ...stopped().data, transcript: "second clip" } });
    await stopSecond; await h.settle();
    expect(pasted).toEqual(["first clip", "second clip"]);
    expect(overlayStates.at(-1).phase).toBe("done");
    jest.advanceTimersByTime(1600); await h.settle();
    expect(calls.filter(c => c === "hide_overlay")).toHaveLength(1);
    h.unmount();
    } finally { jest.useRealTimers(); }
});

test("a meeting outcome never pastes or saves to dictation history", async () => {
    const h = fixture();
    await h.handle.current.handleStartRecording(false, "in_person"); await h.settle();
    responses.set("stop_recording", () => ({ ...stopped(), data: { ...stopped().data, kind: "meeting", meeting_id: 9, history: { status: "skipped" } } }));
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(calls).not.toContain("type_text");
    expect(calls).not.toContain("save_transcript_history");
    expect(calls).not.toContain("update_transcript_history");
    expect(h.headers.at(-1)).toContain("Meetings");
    h.unmount();
});

test("a meeting transcript never pastes and does not hold an older dictation in the queue", async () => {
    const h = fixture();
    const pasted: string[] = [];
    responses.set("type_text", () => { pasted.push((argumentsByCommand.get("type_text") as any).text); return { ok: true, data: null }; });
    await h.handle.current.handleStartRecording();
    const dictation = deferred<any>();
    responses.set("stop_recording", () => dictation.promise);
    const stopDictation = h.handle.current.handleStopRecording();
    await h.settle();
    expect(h.handle.current.pendingDictations).toBe(1);

    await h.handle.current.handleStartRecording(false, "in_person");
    await h.settle();
    const meeting = deferred<any>();
    responses.set("stop_recording", () => meeting.promise);
    const stopMeeting = h.handle.current.handleStopRecording();
    await h.settle();
    // The meeting is not another clip waiting its turn.
    expect(h.handle.current.pendingDictations).toBe(1);

    dictation.resolve({ ...stopped(), data: { ...stopped().data, transcript: "said first" } });
    await stopDictation;
    await h.settle();
    expect(pasted).toEqual(["said first"]);

    meeting.resolve({ ...stopped(), data: { ...stopped().data, kind: "meeting", meeting_id: 3, transcript: "the whole call", history: { status: "skipped" } } });
    await stopMeeting;
    await h.settle();
    expect(pasted).toEqual(["said first"]);
    expect(h.handle.current.pendingDictations).toBe(0);
    h.unmount();
});

test("the dictation hotkey ignores a stored meeting audio mode", async () => {
    responses.set("get_audio_source_mode", () => "dual_channel");
    const h = fixture();
    await h.handle.current.handleStartRecording(true); await h.settle();
    expect(argumentsByCommand.get("start_recording").audioSource).toBe("mic");
    expect(calls).not.toContain("check_meeting_permissions");
    h.unmount();
});

/** A dictation, then the shortcut pressed again while it is still being transcribed. */
async function secondPress(second: any, paste: any = { ok: true, data: null }) {
    const sounds: string[] = [], overlay: string[] = [];
    responses.set("type_text", () => paste);
    responses.set("set_overlay_state", () => { overlay.push(argumentsByCommand.get("set_overlay_state").phase); });
    const h = fixture({ overlay: true, mute: true, onPasteSound: () => sounds.push("paste"), onErrorSound: () => sounds.push("error") });
    await h.handle.current.handleStartRecording(true);
    const first = deferred<any>(); responses.set("stop_recording", () => first.promise);
    const stopFirst = h.handle.current.handleStopRecording(); await h.settle();
    await h.handle.current.handleStartRecording(true); await h.settle();
    responses.set("stop_recording", () => ({ ...stopped(), data: { ...stopped().data, transcript: "", history: { status: "skipped" }, ...second } }));
    const stopSecond = h.handle.current.handleStopRecording(); await h.settle();
    first.resolve(stopped());
    await Promise.all([stopFirst, stopSecond]); await h.settle();
    return { h, sounds, overlay };
}

test("a quick empty press right after a dictation leaves that dictation's result", async () => {
    for (const second of [{ duration_ms: 400 }, { duration_ms: 120, too_short: true }]) {
        const { h, sounds, overlay } = await secondPress(second);
        expect(sounds).toEqual(["paste"]);
        expect(h.notices.map(n => n?.code)).not.toContain("nothing_heard");
        expect(h.notices.map(n => n?.code)).not.toContain("recording_too_short");
        expect(h.phases.at(-1)).toBe("success");
        expect(overlay.at(-1)).toBe("done");
        expect(h.handle.current.isProcessingTranscript).toBe(false);
        expect(calls).toContain("unmute_system_audio");
        h.unmount();
    }
});

test("a quick empty press doesn't hide that the dictation before it failed to paste", async () => {
    const { h, sounds, overlay } = await secondPress({ duration_ms: 400 }, { ok: false, error: { code: "secure_input" } });
    expect(sounds).toEqual(["error"]);
    expect(h.notices.at(-1)?.title).toBe("Dictation not pasted");
    expect(overlay.at(-1)).toBe("paste_failed");
    h.unmount();
});

test("a longer silent dictation after another one still warns", async () => {
    const { h, sounds } = await secondPress({ duration_ms: 4000 });
    expect(sounds.sort()).toEqual(["error", "paste"]);
    expect(h.notices.at(-1)?.code).toBe("nothing_heard");
    h.unmount();
});

test("a quick empty press on its own still says it was too short", async () => {
    const sounds: string[] = [];
    const h = fixture({ onErrorSound: () => sounds.push("error") });
    await h.handle.current.handleStartRecording();
    responses.set("stop_recording", () => ({ ...stopped(), data: { ...stopped().data, transcript: "", duration_ms: 120, too_short: true, history: { status: "skipped" } } }));
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(sounds).toEqual(["error"]);
    expect(h.notices.at(-1)?.code).toBe("recording_too_short");
});

test("a quiet hotkey recording reports nothing heard without cleanup, history or paste", async()=>{
 const h=fixture({grammar:true});await h.handle.current.handleStartRecording();
 responses.set("stop_recording",()=>({...stopped(),data:{...stopped().data,transcript:"",duration_ms:12000,history:{status:"skipped"}}}));
 await h.handle.current.handleStopRecording();await h.settle();
 expect(calls).not.toContain("type_text");expect(calls).not.toContain("correct_text");
 expect(calls).not.toContain("save_transcript_history");expect(calls).not.toContain("update_transcript_history");
 expect(h.notices.at(-1)?.code).toBe("nothing_heard");
});
test("an actually spoken thank you is still pasted normally",async()=>{
 const h=fixture();await h.handle.current.handleStartRecording();
 responses.set("stop_recording",()=>({...stopped(),data:{...stopped().data,transcript:"Thank you."}}));
 await h.handle.current.handleStopRecording();await h.settle();
 expect(argumentsByCommand.get("type_text")?.text).toBe("Thank you.");
});

test("new meetings can capture and stop while earlier meeting results are still pending", async () => {
    const h = fixture();
    await h.handle.current.handleStartRecording(false, "dual_channel");
    const first = deferred<any>(); responses.set("stop_recording", () => first.promise);
    const firstStop = h.handle.current.handleStopRecording(); await h.settle();
    await h.handle.current.handleStartRecording(false, "in_person"); await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isInPersonRecording).toBe(true);
    const second = deferred<any>(); responses.set("stop_recording", () => second.promise);
    const secondStop = h.handle.current.handleStopRecording(); await h.settle();
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(3);
    const meeting = (id: number) => ({ ok: true, data: { ...stopped().data, kind: "meeting", meeting_id: id, transcript: `meeting ${id}` } });
    first.resolve(meeting(1)); await firstStop; second.resolve(meeting(2)); await secondStop; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isDualChannelRecording).toBe(true);
    expect(h.handle.current.isProcessingTranscript).toBe(false);
    expect(calls).not.toContain("type_text");
    expect(h.transcripts).not.toContain("meeting 1");
    expect(h.transcripts).not.toContain("meeting 2");
    responses.set("stop_recording", () => meeting(3));
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
});

test("a hotkey dictation closes Settings; one started in the app leaves it", async () => {
    const settings: boolean[] = [];
    const h = fixture({ settings: (open) => settings.push(open) });
    await h.handle.current.handleStartRecording(); await h.settle();
    expect(settings).toEqual([]);
    responses.set("stop_recording", () => stopped());
    await h.handle.current.handleStopRecording(); await h.settle();
    await h.handle.current.handleStartRecording(true); await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(settings).toEqual([false]);
});

const ALL = { granite: ["granite-speech-5-nc", "granite-speech-5"], cohere2: ["cohere-transcribe-2.0-nano", "cohere-transcribe-2.0"], whisper: ["small.en-q5_1"] };

test("a meeting's live transcript defaults to Nano even with Granite and the 2B downloaded", async () => {
    const h = fixture({ ...ALL, engine: "whisper" });
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    expect(argumentsByCommand.get("start_recording")).toMatchObject({ engine: "cohere2", modelId: "cohere-transcribe-2.0-nano" });
});

test("a saved live transcript model is used for meetings", async () => {
    saveLiveModel("cohere-transcribe-2.0-nano");
    const h = fixture({ ...ALL, engine: "whisper" });
    await h.handle.current.handleStartRecording(false, "in_person"); await h.settle();
    expect(argumentsByCommand.get("start_recording")).toMatchObject({ engine: "cohere2", modelId: "cohere-transcribe-2.0-nano" });
});

test("a saved live transcript model that was deleted falls back to Nano", async () => {
    saveLiveModel("cohere-transcribe-2.0");
    const h = fixture({ granite: ["granite-speech-5-nc"], cohere2: ["cohere-transcribe-2.0-nano"], whisper: ["small.en-q5_1"], engine: "whisper" });
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    expect(argumentsByCommand.get("start_recording")).toMatchObject({ engine: "cohere2", modelId: "cohere-transcribe-2.0-nano" });
});

test("dictation keeps the active engine whatever the live meeting model is", async () => {
    saveLiveModel("cohere-transcribe-2.0-nano");
    const h = fixture({ ...ALL, engine: "whisper" });
    await h.handle.current.handleStartRecording(false); await h.settle();
    expect(argumentsByCommand.get("start_recording")).toMatchObject({ engine: "whisper", modelId: "small.en-q5_1" });
});
