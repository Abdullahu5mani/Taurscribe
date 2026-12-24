import { beforeEach, expect, mock, test, jest } from "bun:test";
import { renderHook } from "./hookHarness";

// First-run setup: the steps each choice adds (permissions on macOS, Meetings
// when picked), the downloads it starts, the hotkey and meeting settings it
// saves, finishing with or without a model, and the permission states.
let platform = "windows";
let perms: { mic: string; acc: boolean; input: boolean };
let systemAudio = "granted";
const calls: { cmd: string; args?: any }[] = [];
const saved = new Map<string, unknown>();
let failCommand: ((cmd: string, args?: any) => Error | null) | null = null;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: any) => {
        calls.push({ cmd, args });
        const err = failCommand?.(cmd, args);
        if (err) throw err;
        switch (cmd) {
            case "get_system_info": return { cpu_name: "Ryzen 7 8845HS", cpu_cores: 16, ram_total_gb: 15.3, gpu_name: "NVIDIA GeForce RTX 4070 Laptop GPU", cuda_available: true, vram_gb: 8, backend_hint: "CUDA" };
            case "get_platform": return platform;
            case "is_apple_silicon": return platform === "macos";
            case "get_gpu_report": return null;
            case "get_storage_locations": return [{ area: "models", path: "/Users/me/models", used_bytes: 0, free_bytes: 200e9, is_other_drive: false, available: true, drive_name: null }];
            case "check_microphone_permission": return perms.mic;
            case "check_meeting_permissions": return { microphone: perms.mic, system_audio: systemAudio };
            case "check_accessibility_permission": return perms.acc;
            case "check_input_monitoring_permission": return perms.input;
            case "reset_macos_permission": return false;
            case "get_meeting_detection_status": return { is_watching: true, supported: true, active_meetings: [] };
            case "get_auto_record_meetings": return false;
            case "get_my_voice": return { enrolled: false };
            default: return null;
        }
    },
}));
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-store", () => ({
    ...realStore,
    Store: { load: async () => ({ get: async (k: string) => saved.get(k), set: async (k: string, v: unknown) => { saved.set(k, v); }, save: async () => {} }) },
}));
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => null }));
const { SetupWizard, primaryUseCase, downloadState, finalPassModels, FLOWSCRIBE_MODEL_ID, ACTION_ITEMS_MODEL_ID, LIVE_MODEL_ID, FINAL_MODEL_ID } = await import("../../src/components/SetupWizard");
const { DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID } = await import("../../src/components/settings/types");
const { onMeetingModelChange } = await import("../../src/utils/meetingModel");

const nodes = (root: any): any[] => {
    if (root == null || typeof root !== "object") return [];
    if (Array.isArray(root)) return root.flatMap(nodes);
    return [root, ...nodes(root.props?.children)];
};
/** A control by test id. The harness leaves child components unrendered, so
 *  Nav buttons and Switches are read through their props. */
const byTest = (root: any, id: string): any => {
    const all = nodes(root);
    const direct = all.find((n) => n.props?.["data-testid"] === id);
    if (direct) return direct;
    const nav = id.match(/^wizard-(.+)-(next|back)-btn$/);
    if (nav) {
        const n = all.find((x) => x.type?.name === "Nav" && x.props.id === nav[1]);
        if (!n) return undefined;
        return nav[2] === "next"
            ? { props: { onClick: n.props.onNext, disabled: n.props.nextDisabled, children: n.props.nextLabel ?? "Continue" } }
            : { props: { onClick: n.props.onBack, children: "Back" } };
    }
    const sw = all.find((x) => x.type?.name === "Switch" && x.props.id === id);
    return sw && { props: { onClick: () => sw.props.onChange(!sw.props.on), disabled: sw.props.disabled, "aria-checked": sw.props.on } };
};
const textOf = (root: any): string => {
    if (root == null || typeof root === "boolean") return "";
    if (typeof root !== "object") return String(root);
    if (Array.isArray(root)) return root.map(textOf).join(" ");
    return textOf(root.props?.children);
};
/** The step element on screen. */
const currentStep = (wizard: any) => nodes(wizard).find((n) => n.props?.className === "wz-panel").props.children;
const railSteps = (wizard: any) => nodes(wizard).filter((n) => String(n.props?.["data-testid"]).startsWith("wizard-rail-")).map((n) => n.props["data-testid"].slice("wizard-rail-".length));
/** Renders a step element's own component, as React would. */
const renderStep = async (el: any) => {
    const view = renderHook(() => el.type(el.props));
    await view.settle();
    return view;
};

let results: any[];
let downloads: string[];
let cancels: string[];
let props: any;
beforeEach(() => {
    platform = "windows";
    perms = { mic: "granted", acc: true, input: true };
    systemAudio = "granted";
    calls.length = 0;
    saved.clear();
    failCommand = null;
    results = [];
    downloads = [];
    cancels = [];
    props = {
        onComplete: (r: any) => results.push(r),
        handleDownload: (id: string) => downloads.push(id),
        handleCancelDownload: (id: string) => cancels.push(id),
        downloadProgress: {},
        settingsModels: [],
        enableDenoise: true, setEnableDenoise: () => {},
        enableOverlay: true, setEnableOverlay: () => {},
        muteBackgroundAudio: false, setMuteBackgroundAudio: () => {},
        transcriptionStyle: "Clean", setTranscriptionStyle: () => {},
    };
});

const openWizard = async () => {
    const view = renderHook(() => SetupWizard(props));
    await view.settle();
    return view;
};
/** Moves forward `count` times and returns the step names seen. */
const walk = async (view: any, count: number, forward = true) => {
    const names: string[] = [];
    for (let i = 0; i < count; i++) {
        const step = currentStep(view.handle.current);
        names.push(step.type.name);
        (forward ? step.props.onNext : step.props.onBack)();
        await view.settle();
    }
    names.push(currentStep(view.handle.current).type.name);
    return names;
};

test("Windows dictation: five steps, and Back returns through them", async () => {
    const view = await openWizard();
    expect(railSteps(view.handle.current)).toEqual(["uses", "setup", "dictation", "text", "try"]);
    expect(await walk(view, 4)).toEqual(["StepUses", "StepSetup", "StepDictation", "StepText", "StepTry"]);
    expect(await walk(view, 4, false)).toEqual(["StepTry", "StepText", "StepDictation", "StepSetup", "StepUses"]);
});

test("macOS with meetings adds permissions and a meetings step", async () => {
    platform = "macos";
    perms = { mic: "denied", acc: false, input: false };
    const view = await openWizard();
    // Choices live in the wizard: toggle Meetings through the step's own setter.
    currentStep(view.handle.current).props.setUses(["dictation", "meetings"]);
    await view.settle();
    expect(railSteps(view.handle.current)).toEqual(["uses", "setup", "permissions", "dictation", "meetings", "text", "try"]);
    expect(await walk(view, 6)).toEqual(["StepUses", "StepSetup", "StepPermissions", "StepDictation", "StepMeetings", "StepText", "StepTry"]);
});

test("the uses pick the recommendation's use case", () => {
    expect(primaryUseCase(["dictation"])).toBe("quick_notes");
    expect(primaryUseCase(["meetings"])).toBe("meetings");
    expect(primaryUseCase(["dictation", "meetings"])).toBe("quick_notes");
    expect(primaryUseCase(["dictation", "coding"])).toBe("coding");
    expect(primaryUseCase(["coding", "languages"])).toBe("multilingual");
});

test("the uses step blocks Continue with nothing picked", async () => {
    const view = await openWizard();
    currentStep(view.handle.current).props.setUses([]);
    await view.settle();
    const step = await renderStep(currentStep(view.handle.current));
    expect(byTest(step.handle.current, "wizard-uses-next-btn").props.disabled).toBe(true);
});

test("Download and continue fetches the speech model, plus speaker models for meetings unless turned off", async () => {
    const view = await openWizard();
    currentStep(view.handle.current).props.setUses(["meetings"]);
    await view.settle();
    await walk(view, 1);
    let step = await renderStep(currentStep(view.handle.current));
    expect(textOf(byTest(step.handle.current, "wizard-storage"))).toContain("/Users/me/models");
    byTest(step.handle.current, "wizard-setup-next-btn").props.onClick();
    expect(downloads.slice(1).sort()).toEqual([DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID].sort());
    await view.settle();
    expect(currentStep(view.handle.current).type.name).not.toBe("StepSetup");

    downloads = [];
    const again = await openWizard();
    currentStep(again.handle.current).props.setUses(["meetings"]);
    await again.settle();
    await walk(again, 1);
    step = await renderStep(currentStep(again.handle.current));
    byTest(step.handle.current, "wizard-toggle-speaker-models").props.onClick();
    await step.settle();
    byTest(step.handle.current, "wizard-setup-next-btn").props.onClick();
    expect(downloads).toHaveLength(1);
});

test("the last step downloads the model, can cancel, and starts only once it is ready", async () => {
    const view = await openWizard();
    await walk(view, 4);
    let ready = await renderStep(currentStep(view.handle.current));
    expect(byTest(ready.handle.current, "wizard-ready-launch-btn").props.disabled).toBe(true);
    byTest(ready.handle.current, "wizard-ready-download-model-btn").props.onClick();
    const modelId = downloads[0];
    expect(modelId).toBeTruthy();

    props = { ...props, downloadProgress: { [modelId]: { status: "downloading", bytes: 50, total: 200, current_file: 2, total_files: 2 } } };
    view.rerender(); await view.settle();
    expect(byTest(view.handle.current, "wizard-downloads")).toBeUndefined(); // the Try step shows its own bar
    ready = await renderStep(currentStep(view.handle.current));
    expect(textOf(ready.handle.current)).toContain("63%"); // file 2 of 2 at 25% → monotonic overall
    byTest(ready.handle.current, "wizard-ready-cancel-download-btn").props.onClick();
    expect(cancels).toEqual([modelId]);
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    expect(results).toEqual([]);

    props = { ...props, downloadProgress: {}, settingsModels: [{ id: modelId, downloaded: true }] };
    view.rerender(); await view.settle();
    ready = await renderStep(currentStep(view.handle.current));
    expect(byTest(ready.handle.current, "wizard-try-box").props.disabled).toBe(false);
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    expect(results).toEqual([{ openSettings: false, useCase: "quick_notes", modelId, uses: ["dictation"], enableFlowScribe: false }]);
});

test("downloads in progress show on the earlier steps", async () => {
    props.downloadProgress = { [SPEAKER_MODEL_ID]: { status: "verifying", bytes: 1, total: 1 } };
    const view = await openWizard();
    expect(textOf(byTest(view.handle.current, "wizard-downloads"))).toContain("Verifying…");
    expect(downloadState({ status: "done", bytes: 1, total: 1 } as any)).toBeNull();
});

test("Skip finishes setup and opens the Models tab without a model", async () => {
    const view = await openWizard();
    await walk(view, 4);
    const ready = await renderStep(currentStep(view.handle.current));
    byTest(ready.handle.current, "wizard-ready-skip-btn").props.onClick();
    expect(results).toEqual([{ openSettings: true, useCase: "quick_notes", modelId: undefined, uses: ["dictation"], enableFlowScribe: false }]);
});

test("dictation: the hotkey mode is saved", async () => {
    const view = await openWizard();
    await walk(view, 2);
    let step = await renderStep(currentStep(view.handle.current));
    byTest(step.handle.current, "wizard-hotkey-mode-toggle").props.onClick();
    await step.settle();
    expect(calls.find((c) => c.cmd === "set_hotkey")?.args.binding.mode).toBe("toggle");
    expect((saved.get("hotkey_binding") as any).mode).toBe("toggle");
});

test("clean-up: shows what it does and which model does it; switched on, it downloads and the styles change the example", async () => {
    props.settingsModels = [{ id: FLOWSCRIBE_MODEL_ID, name: "FlowScribe", type: "LLM", size: "366 MB", downloaded: false }];
    const view = await openWizard();
    await walk(view, 3);
    let step = await renderStep(currentStep(view.handle.current));
    const model = nodes(step.handle.current).find((n) => n.props?.id === "wizard-cleanup-model");
    expect(textOf(model.type(model.props))).toMatch(/FlowScribe\s+· 366 MB\s+· downloads when you turn it on/);
    const struck = () => nodes(byTest(step.handle.current, "wizard-cleanup-said")).filter((n) => n.type === "del").map(textOf);
    const typed = () => textOf(byTest(step.handle.current, "wizard-cleanup-typed"));
    expect(struck()).toEqual(["um so", "uh", "thursday no wait", "and"]);
    expect(typed()).toContain("move the launch to Friday");
    expect(byTest(step.handle.current, "wizard-style-clean")).toBeUndefined();
    // Action items belong to meetings, which weren't picked.
    expect(byTest(step.handle.current, "wizard-toggle-action-items")).toBeUndefined();

    currentStep(view.handle.current).props.setFlowScribe(true);
    await view.settle();
    expect(downloads).toEqual([FLOWSCRIBE_MODEL_ID]);
    step = await renderStep(currentStep(view.handle.current));
    expect(byTest(step.handle.current, "wizard-style-clean").props["aria-checked"]).toBe(true);
    props = { ...props, transcriptionStyle: "Verbatim" };
    view.rerender(); await view.settle();
    step = await renderStep(currentStep(view.handle.current));
    expect(struck()).toEqual([]);
    expect(typed()).toContain("Thursday, no wait, Friday");
    await walk(view, 1);
    const ready = await renderStep(currentStep(view.handle.current));
    byTest(ready.handle.current, "wizard-ready-skip-btn").props.onClick();
    expect(results[0].enableFlowScribe).toBe(true);
});

test("setup opened again from Settings shows FlowScribe as it is, and switching it off is reported", async () => {
    props.flowScribeOn = true;
    const view = await openWizard();
    await walk(view, 3);
    expect(currentStep(view.handle.current).props.flowScribe).toBe(true);
    currentStep(view.handle.current).props.setFlowScribe(false);
    await view.settle();
    await walk(view, 1);
    const ready = await renderStep(currentStep(view.handle.current));
    byTest(ready.handle.current, "wizard-ready-skip-btn").props.onClick();
    expect(results[0].enableFlowScribe).toBe(false);
    expect(downloads).not.toContain(FLOWSCRIBE_MODEL_ID);
});

test("setup opened again keeps the model in use without a download, or switches to the recommendation", async () => {
    props.currentModel = { id: "whisper-tiny", name: "Whisper Tiny (Multilingual)" };
    props.settingsModels = [{ id: "whisper-tiny", name: "Tiny (Multilingual)", downloaded: true }];
    const view = await openWizard();
    await walk(view, 1);
    let step = await renderStep(currentStep(view.handle.current));
    expect(byTest(step.handle.current, "wizard-keep-current-model").props["aria-checked"]).toBe(true);
    expect(textOf(byTest(step.handle.current, "wizard-model-whisper-tiny"))).toContain("Whisper Tiny");
    const next = byTest(step.handle.current, "wizard-setup-next-btn");
    expect(next.props.children).toBe("Continue");
    next.props.onClick();
    expect(downloads).toEqual([]);
    await view.settle();
    await walk(view, 2);
    let ready = await renderStep(currentStep(view.handle.current));
    expect(textOf(ready.handle.current).replace(/\s+/g, " ")).toContain("Whisper Tiny (Multilingual) is ready");
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    // Already in use: nothing to switch to.
    expect(results).toEqual([{ openSettings: false, useCase: "quick_notes", modelId: undefined, uses: ["dictation"], enableFlowScribe: false }]);

    results = [];
    const again = await openWizard();
    await walk(again, 1);
    step = await renderStep(currentStep(again.handle.current));
    byTest(step.handle.current, "wizard-use-recommended-model").props.onClick();
    await again.settle();
    step = await renderStep(currentStep(again.handle.current));
    expect(byTest(step.handle.current, "wizard-setup-next-btn").props.children).toBe("Download and continue");
    byTest(step.handle.current, "wizard-setup-next-btn").props.onClick();
    const recommended = downloads[0];
    expect(recommended).toBeTruthy();
    expect(recommended).not.toBe("whisper-tiny");
    props = { ...props, settingsModels: [...props.settingsModels, { id: recommended, downloaded: true }] };
    again.rerender(); await again.settle();
    await walk(again, 2);
    ready = await renderStep(currentStep(again.handle.current));
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    expect(results[0].modelId).toBe(recommended);
});

test("first-run setup offers no model to keep", async () => {
    props.settingsModels = [{ id: "whisper-tiny", downloaded: true }];
    const view = await openWizard();
    await walk(view, 1);
    const step = await renderStep(currentStep(view.handle.current));
    expect(byTest(step.handle.current, "wizard-keep-current-model")).toBeUndefined();
});

test("meetings: detection and auto-record are applied and saved; action items download on request", async () => {
    const view = await openWizard();
    currentStep(view.handle.current).props.setUses(["meetings"]);
    await view.settle();
    await walk(view, 3);
    expect(currentStep(view.handle.current).type.name).toBe("StepMeetings");
    const step = await renderStep(currentStep(view.handle.current));
    byTest(step.handle.current, "wizard-toggle-auto-record").props.onClick();
    await step.settle();
    expect(calls.find((c) => c.cmd === "set_auto_record_meetings")?.args).toEqual({ enabled: true });
    expect(saved.get("auto_record_meetings")).toBe(true);
    byTest(step.handle.current, "wizard-toggle-meeting-detection").props.onClick();
    await step.settle();
    expect(calls.some((c) => c.cmd === "stop_meeting_detection")).toBe(true);
    expect(saved.get("auto_record_meetings")).toBe(false); // off with detection
    // The voice can be read before the speaker model downloads; it saves when the model arrives.
    const voice = nodes(step.handle.current).find((n) => n.type?.name === "VoiceEnrollment");
    expect(voice.props.idPrefix).toBe("wizard");
    expect(voice.props.speakerModel).toBeDefined();
    expect(downloads).toEqual([]);
    await walk(view, 1);
    const text = await renderStep(currentStep(view.handle.current));
    byTest(text.handle.current, "wizard-toggle-action-items").props.onClick();
    expect(downloads).toEqual([ACTION_ITEMS_MODEL_ID]);
    // What it looks for is asked once the model is on.
    expect(byTest(text.handle.current, "wizard-actions-own-events")).toBeUndefined();
    const on = await renderStep({ ...currentStep(view.handle.current), props: { ...currentStep(view.handle.current).props, actionItems: true } });
    expect(byTest(on.handle.current, "wizard-actions-maybes").props.on ?? byTest(on.handle.current, "wizard-actions-maybes").props["aria-checked"]).toBe(true);
    byTest(on.handle.current, "wizard-actions-own-events").props.onClick();
    await on.settle();
    expect(saved.get("meeting_action_choices")).toEqual({ group_suggestions: false, own_events: true, maybes: true });
});

test("meetings: the live transcript can be turned off, Granite offered for it, and the end-of-call pass chosen", async () => {
    props.settingsModels = [
        { id: "whisper-large-v3-turbo", name: "Whisper Large v3 Turbo", type: "Whisper", size: "1.6 GB", downloaded: false },
        { id: "whisper-tiny", name: "Whisper Tiny", type: "Whisper", size: "75 MB", downloaded: false },
        { id: LIVE_MODEL_ID, name: "Granite Speech 5", type: "Granite", size: "1 GB", downloaded: false },
        { id: FINAL_MODEL_ID, name: "Cohere Transcribe 2 Nano", type: "Cohere", size: "528 MB", downloaded: false },
        { id: "cohere-transcribe-2.0", name: "Cohere Transcribe 2", type: "Cohere", size: "2.35 GB", downloaded: false },
    ];
    const view = await openWizard();
    currentStep(view.handle.current).props.setUses(["meetings"]);
    await view.settle();
    await walk(view, 3);
    let step = await renderStep(currentStep(view.handle.current));
    // Live text is on by default; turning it off is applied and saved.
    expect(byTest(step.handle.current, "wizard-toggle-live-transcript").props["aria-checked"]).toBe(true);
    byTest(step.handle.current, "wizard-toggle-live-transcript").props.onClick();
    await step.settle();
    expect(calls.filter((c) => c.cmd === "set_meeting_live_default").at(-1)?.args).toEqual({ on: false });
    expect(saved.get("meeting_live_transcript")).toBe(false);
    // Meetings alone picks Cohere Transcribe 2 Nano for dictation; on a GPU, Granite is offered for faster live text.
    expect(FINAL_MODEL_ID).toBe("cohere-transcribe-2.0-nano");
    expect(textOf(step.handle.current)).toContain("Cohere Transcribe 2 Nano");
    byTest(step.handle.current, "wizard-use-granite").props.onClick();
    await view.settle();
    expect(downloads).toEqual([LIVE_MODEL_ID]);
    step = await renderStep(currentStep(view.handle.current));
    expect(byTest(step.handle.current, "wizard-live-granite")).toBeUndefined();
    expect(textOf(step.handle.current)).toMatch(/Written by\s+Granite Speech 5\s*,/);
    // Keeping the live transcript is the default; transcribing again suggests Cohere Transcribe 2 Nano.
    expect(byTest(step.handle.current, "wizard-final-keep").props["aria-checked"]).toBe(true);
    byTest(step.handle.current, "wizard-final-redo").props.onClick();
    await view.settle();
    expect(calls.filter((c) => c.cmd === "set_meeting_transcription_model").at(-1)?.args).toEqual({ modelId: FINAL_MODEL_ID });
    expect(saved.get("meeting_transcription_model")).toBe(FINAL_MODEL_ID);
    expect(downloads).toEqual([LIVE_MODEL_ID, FINAL_MODEL_ID]);
    step = await renderStep(currentStep(view.handle.current));
    const select = byTest(step.handle.current, "wizard-final-model");
    expect(select.props.value).toBe(FINAL_MODEL_ID);
    // Picking the live model itself says the live transcript is kept.
    select.props.onChange({ target: { value: LIVE_MODEL_ID } });
    await view.settle();
    step = await renderStep(currentStep(view.handle.current));
    expect(byTest(step.handle.current, "wizard-final-same")).toBeDefined();
    byTest(step.handle.current, "wizard-final-keep").props.onClick();
    await view.settle();
    expect(saved.get("meeting_transcription_model")).toBe("live");
});

test("meetings: a failed final-model change shows an error and skips saving or announcing", async () => {
    props.settingsModels = [
        { id: LIVE_MODEL_ID, name: "Granite Speech 5", type: "Granite", size: "1 GB", downloaded: false },
        { id: FINAL_MODEL_ID, name: "Cohere Transcribe 2 Nano", type: "Cohere", size: "528 MB", downloaded: false },
    ];
    failCommand = (cmd) => cmd === "set_meeting_transcription_model" ? new Error("model rejected") : null;
    const announced: Array<string | null> = [];
    const unsubscribe = onMeetingModelChange((id) => announced.push(id));
    try {
        const view = await openWizard();
        currentStep(view.handle.current).props.setUses(["meetings"]);
        await view.settle();
        await walk(view, 3);
        const step = await renderStep(currentStep(view.handle.current));
        byTest(step.handle.current, "wizard-final-redo").props.onClick();
        await step.settle();
        await view.settle();
        expect(saved.has("meeting_transcription_model")).toBe(false);
        expect(announced).toEqual([]);
        expect(downloads).toEqual([]);
        expect(byTest(step.handle.current, "wizard-final-keep").props["aria-checked"]).toBe(true);
        const errNode = byTest(step.handle.current, "wizard-final-error");
        expect(errNode).toBeDefined();
        expect(errNode.props.role).toBe("alert");
        expect(textOf(errNode)).toContain("model rejected");
    } finally {
        unsubscribe();
    }
});

test("the end-of-call models are the capable ones for this platform, the recommended one first", () => {
    const list = finalPassModels([
        { id: "whisper-tiny", type: "Whisper" }, { id: "whisper-large-v3", type: "Whisper" },
        { id: "granite-speech-5", type: "Granite" }, { id: "cohere-transcribe-2.0", type: "Cohere" },
        { id: FINAL_MODEL_ID, type: "Cohere" },
        { id: "old", type: "Granite", retired: true }, { id: "mac-only", type: "Cohere", macosOnly: true },
        { id: "speaker", type: "Speaker" },
    ] as any, "windows", false).map((m) => m.id);
    expect(list).toEqual([FINAL_MODEL_ID, "cohere-transcribe-2.0", "granite-speech-5", "whisper-large-v3"]);
});

const permissionsStep = async (withMeetings = false) => {
    platform = "macos";
    const view = await openWizard();
    if (withMeetings) { currentStep(view.handle.current).props.setUses(["dictation", "meetings"]); await view.settle(); }
    await walk(view, 2);
    return { view, step: currentStep(view.handle.current) };
};

test("permissions: everything already granted skips the step going forward but not coming back", async () => {
    let advanced = 0;
    const { step } = await permissionsStep();
    await renderStep({ ...step, props: { ...step.props, onNext: () => advanced++ } });
    expect(advanced).toBe(1);
    await renderStep({ ...step, props: { ...step.props, arrivedForward: false, onNext: () => advanced++ } });
    expect(advanced).toBe(1);
});

test("permissions: call audio is asked only for meetings, and blocks the skip when denied", async () => {
    systemAudio = "denied";
    let advanced = 0;
    const { step } = await permissionsStep(true);
    const view = await renderStep({ ...step, props: { ...step.props, onNext: () => advanced++ } });
    expect(advanced).toBe(0);
    expect(textOf(byTest(view.handle.current, "wizard-perm-audio-grant-btn"))).toContain("Open Settings");

    const plain = await permissionsStep(false);
    let plainAdvanced = 0;
    const plainView = await renderStep({ ...plain.step, props: { ...plain.step.props, onNext: () => plainAdvanced++ } });
    expect(plainAdvanced).toBe(1);
    expect(byTest(plainView.handle.current, "wizard-perm-audio")).toBeUndefined();
});

test("permissions: denied mic opens Settings, restricted says so, missing ones can be skipped", async () => {
    perms = { mic: "denied", acc: false, input: true };
    const { step } = await permissionsStep();
    let view = await renderStep(step);
    expect(textOf(byTest(view.handle.current, "wizard-perm-mic-grant-btn"))).toContain("Open Settings");
    byTest(view.handle.current, "wizard-perm-mic-grant-btn").props.onClick();
    await view.settle();
    expect(calls.some((c) => c.cmd === "open_microphone_settings")).toBe(true);
    expect(textOf(byTest(view.handle.current, "wizard-perm-next-btn"))).toContain("Skip for now");

    perms.mic = "restricted";
    view = await renderStep(step);
    expect(byTest(view.handle.current, "wizard-perm-mic-restricted")).toBeTruthy();
});

test("permissions: Accessibility refused opens System Settings; granted later asks for a restart at the end", async () => {
    perms = { mic: "granted", acc: false, input: true };
    let restart = 0;
    jest.useFakeTimers();
    try {
    const { step } = await permissionsStep();
    const view = await renderStep({ ...step, props: { ...step.props, onRestartNeeded: () => restart++ } });
    byTest(view.handle.current, "wizard-perm-accessibility-grant-btn").props.onClick();
    await view.settle();
    expect(calls.some((c) => c.cmd === "reset_macos_permission" && c.args?.kind === "accessibility")).toBe(true);
    perms.acc = true;
    jest.advanceTimersByTime(1600);
    await view.settle();
    expect(byTest(view.handle.current, "wizard-perm-restart-notice")).toBeTruthy();
    expect(restart).toBeGreaterThan(0);
    } finally { jest.useRealTimers(); }
});

test("skipping permissions still advances", async () => {
    platform = "macos";
    perms = { mic: "denied", acc: false, input: false };
    const view = await openWizard();
    expect(await walk(view, 2)).toEqual(["StepUses", "StepSetup", "StepPermissions"]);
    const step = await renderStep(currentStep(view.handle.current));
    expect(textOf(byTest(step.handle.current, "wizard-perm-next-btn"))).toContain("Skip for now");
    byTest(step.handle.current, "wizard-perm-next-btn").props.onClick();
    await view.settle();
    expect(currentStep(view.handle.current).type.name).toBe("StepDictation");
});

test("the model already in use is not switched, and the speech model you choose is the one that is saved", async () => {
    props.currentModel = { id: "whisper-tiny", name: "Whisper Tiny (Multilingual)" };
    props.settingsModels = [{ id: "whisper-tiny", name: "Tiny (Multilingual)", downloaded: true }];
    const shownModel = (root: any) => nodes(root).map(n => String(n.props?.["data-testid"] ?? "")).find(id => id.startsWith("wizard-model-"))?.slice("wizard-model-".length);
    const kept = await openWizard();
    await walk(kept, 1);
    let step = await renderStep(currentStep(kept.handle.current));
    expect(byTest(step.handle.current, "wizard-keep-current-model").props["aria-checked"]).toBe(true);
    expect(shownModel(step.handle.current)).toBe("whisper-tiny");
    await walk(kept, 3);
    let ready = await renderStep(currentStep(kept.handle.current));
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    expect(results[0].modelId).toBeUndefined();
    expect(downloads).toEqual([]);

    results = [];
    const switched = await openWizard();
    await walk(switched, 1);
    step = await renderStep(currentStep(switched.handle.current));
    byTest(step.handle.current, "wizard-use-recommended-model").props.onClick();
    await switched.settle();
    step = await renderStep(currentStep(switched.handle.current));
    const chosen = shownModel(step.handle.current);
    expect(chosen).toBeTruthy();
    expect(chosen).not.toBe("whisper-tiny");
    props = { ...props, settingsModels: [...props.settingsModels, { id: chosen, name: "Chosen speech model", downloaded: true }] };
    switched.rerender(); await switched.settle();
    step = await renderStep(currentStep(switched.handle.current));
    expect(shownModel(step.handle.current)).toBe(chosen);
    byTest(step.handle.current, "wizard-setup-next-btn").props.onClick();
    expect(downloads).toEqual([]);
    await switched.settle();
    await walk(switched, 2);
    ready = await renderStep(currentStep(switched.handle.current));
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    expect(results[0].modelId).toBe(chosen);
});

test("the Try step offers Finish and restart once permissions need it, after downloads finish", async () => {
    const view = await openWizard();
    await walk(view, 4);
    const step = currentStep(view.handle.current);
    let ready = await renderStep({ ...step, props: { ...step.props, restartNeeded: true, downloading: true } });
    expect(byTest(ready.handle.current, "wizard-try-restart-btn").props.disabled).toBe(true);
    let restarted = 0;
    ready = await renderStep({ ...step, props: { ...step.props, restartNeeded: true, downloading: false, onRestart: () => restarted++ } });
    byTest(ready.handle.current, "wizard-try-restart-btn").props.onClick();
    expect(restarted).toBe(1);
});

test("the three speech models download ticked, and the model test comes just before Try", async () => {
    props.settingsModels = [
        { id: "granite-speech-5", name: "Granite Speech 5", type: "Granite", size: "948 MB", downloaded: false },
        { id: "cohere-transcribe-2.0-nano", name: "Cohere Transcribe 2 Nano", type: "Cohere", size: "528 MB", downloaded: false },
        { id: "cohere-transcribe-2.0", name: "Cohere Transcribe 2", type: "Cohere", size: "2.35 GB", downloaded: false },
    ];
    const view = await openWizard();
    expect(railSteps(view.handle.current)).toEqual(["uses", "setup", "dictation", "text", "benchmark", "try"]);
    await walk(view, 1);
    let step = await renderStep(currentStep(view.handle.current));
    const primary = currentStep(view.handle.current).props.primary.id;
    const others = ["granite-speech-5", "cohere-transcribe-2.0-nano", "cohere-transcribe-2.0"].filter(id => id !== primary);
    for (const id of others) {
        expect(textOf(byTest(step.handle.current, `wizard-model-${id}`))).toMatch(/MB|GB/);
        expect(byTest(step.handle.current, `wizard-toggle-model-${id}`).props["aria-checked"]).toBe(true);
    }
    // Untick one: it is not downloaded and not tested.
    byTest(step.handle.current, `wizard-toggle-model-${others[0]}`).props.onClick();
    await view.settle();
    step = await renderStep(currentStep(view.handle.current));
    byTest(step.handle.current, "wizard-setup-next-btn").props.onClick();
    expect(downloads.sort()).toEqual([primary, others[1]].sort());

    props = { ...props, downloadProgress: { [others[1]]: { status: "downloading", bytes: 1, total: 4 } },
        settingsModels: props.settingsModels.map((m: any) => m.id === primary ? { ...m, downloaded: true } : m) };
    view.rerender(); await view.settle();
    await walk(view, 2);
    const bench = currentStep(view.handle.current);
    expect(bench.type.name).toBe("StepBenchmark");
    expect(bench.props.models.map((m: any) => m.id).sort()).toEqual([primary, others[1]].sort());
    expect(bench.props.pending.map((m: any) => [m.id, m.state.label])).toEqual([[others[1], "25%"]]);

    // "Use these" picks the dictation model setup finishes on.
    bench.props.onUseDictation(others[1]);
    bench.props.onNext();
    await view.settle();
    props = { ...props, downloadProgress: {}, settingsModels: props.settingsModels.map((m: any) => ({ ...m, downloaded: true })) };
    view.rerender(); await view.settle();
    const ready = await renderStep(currentStep(view.handle.current));
    byTest(ready.handle.current, "wizard-ready-launch-btn").props.onClick();
    expect(results[0].modelId).toBe(others[1]);
});
