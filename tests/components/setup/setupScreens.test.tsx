// Setup's meetings step (what it saves and which models it names), the macOS
// setup checklist, and the GPU badge in Settings › About.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
// Window APIs (the wizard's title bar) read Tauri's internals directly.
(window as any).__TAURI_EVENT_PLUGIN_INTERNALS__ ??= { unregisterListener: () => {} };
(window as any).__TAURI_INTERNALS__ ??= {
    invoke: async (cmd: string, args?: any) => { backend.calls.push({ cmd, args }); return backend.handlers.get(cmd)?.(args) ?? null; },
    transformCallback: () => 0,
    unregisterCallback: () => {},
    convertFileSrc: (p: string) => p,
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
};
const { render, fireEvent, screen, cleanup, act, waitFor } = await import("@testing-library/react");
const { SetupWizard } = await import("../../../src/setup/SetupWizard");
const { SetupChecklist } = await import("../../../src/setup/SetupChecklist");
const { AboutTab } = await import("../../../src/settings/AboutTab");
const { resetMeetingLiveModel } = await import("../../../src/meetings/meetingLive");
const { resetSettingsStore } = await import("../../../src/settings/store");
const { HOTKEY_CHANGED_EVENT } = await import("../../../src/dictation/hotkey");
const { comboOf } = await import("../../../src/setup/chrome");

const wait = (ms = 20) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

beforeEach(() => {
    backend.reset();
    resetMeetingLiveModel();
    resetSettingsStore();
    backend.handlers.set("get_system_info", () => ({ cpu_name: "Ryzen 7", cpu_cores: 16, ram_total_gb: 32, gpu_name: "NVIDIA GeForce RTX 4070", cuda_available: true, vram_gb: 8, backend_hint: "CUDA" }));
    backend.handlers.set("get_platform", () => "windows");
    backend.handlers.set("is_apple_silicon", () => false);
    backend.handlers.set("get_storage_locations", () => []);
    backend.handlers.set("get_meeting_detection_status", () => ({ is_watching: true, supported: true, active_meetings: [] }));
    backend.handlers.set("get_auto_record_meetings", () => false);
    // A fresh install: nothing chosen yet.
    backend.handlers.set("get_meeting_transcription_model", () => null);
});
afterEach(() => cleanup());

const model = (id: string, name: string, type: "Granite" | "Cohere", downloaded = true) => ({ id, name, type, size: "1 GB", description: "", downloaded });
const all = [
    model("granite-speech-5", "Granite Speech 5", "Granite"),
    model("cohere-transcribe-2.0-nano", "Cohere Transcribe 2 Nano", "Cohere"),
    model("cohere-transcribe-2.0", "Cohere Transcribe 2", "Cohere"),
];

async function toMeetingsStep(models = all, downloadProgress: Record<string, any> = {}) {
    const noop = () => {};
    render(<SetupWizard onComplete={noop} handleDownload={noop} handleCancelDownload={noop} downloadProgress={downloadProgress} settingsModels={models}
        enableDenoise={false} setEnableDenoise={noop} enableOverlay setEnableOverlay={noop} muteBackgroundAudio={false} setMuteBackgroundAudio={noop} />);
    await wait();
    fireEvent.click(screen.getByTestId("wizard-use-meetings"));
    for (const next of ["uses", "setup", "dictation"]) {
        await wait();
        fireEvent.click(screen.getByTestId(`wizard-${next}-next-btn`));
    }
    await waitFor(() => expect(screen.getByTestId("wizard-final-keep")).toBeDefined());
    await wait();
}
const leaveStep = async () => { fireEvent.click(screen.getByTestId("wizard-meetings-next-btn")); await wait(); };
const checked = (id: string) => screen.getByTestId(id).getAttribute("aria-checked");
const onMeetingsStep = () => screen.queryByTestId("wizard-meetings-next-btn") !== null;
const writtenBy = () => /Written by (.*?)(, your dictation model)?\. Turn it off/.exec(document.body.textContent!.replace(/\s+/g, " "));

test("Keep the live transcript, shown as chosen, is saved when the step is left", async () => {
    await toMeetingsStep();
    expect(checked("wizard-final-keep")).toBe("true");
    await leaveStep();
    expect(backend.settings.meeting_transcription_model).toBe("live");
    expect(backend.called("set_meeting_transcription_model").at(-1)?.args).toEqual({ modelId: "live" });
    expect(onMeetingsStep()).toBe(false);
});

test("if that choice can't be saved the step says why, and Continue still moves on after", async () => {
    backend.handlers.set("set_meeting_transcription_model", () => { throw "settings are read-only"; });
    await toMeetingsStep();
    await leaveStep();
    expect(screen.getByTestId("wizard-final-error").textContent).toContain("settings are read-only");
    expect(onMeetingsStep()).toBe(true);
    await leaveStep();
    expect(onMeetingsStep()).toBe(false);
});

test("setup opened again shows the second pass in use and leaving the step does not switch it off", async () => {
    backend.settings.setup_complete = true;
    await toMeetingsStep();
    expect(checked("wizard-final-redo")).toBe("true");
    expect((screen.getByTestId("wizard-final-model") as HTMLSelectElement).value).toBe("cohere-transcribe-2.0");
    await leaveStep();
    expect(backend.called("set_meeting_transcription_model")).toHaveLength(0);
    expect(backend.settings.meeting_transcription_model).toBeUndefined();
});

test("setup opened again keeps a saved Keep the live transcript", async () => {
    backend.settings.setup_complete = true;
    backend.handlers.set("get_meeting_transcription_model", () => "live");
    await toMeetingsStep();
    expect(checked("wizard-final-keep")).toBe("true");
});

test("the step names Cohere Nano as the live model when it is coming, though Granite is here", async () => {
    await toMeetingsStep(all.map((m) => m.type === "Cohere" ? { ...m, downloaded: false } : m),
        { "cohere-transcribe-2.0-nano": { status: "downloading", bytes: 1, total: 2 } });
    expect(writtenBy()?.[1]).toBe("Cohere Transcribe 2 Nano");
});

test("a Granite already here writes the live transcript when Nano isn't", async () => {
    await toMeetingsStep(all.map((m) => m.type === "Cohere" ? { ...m, downloaded: false } : m));
    expect(writtenBy()?.slice(1)).toEqual(["Granite Speech 5", undefined]);
});

test("a new user is never offered Granite, and picking the dictation model again is pointed out", async () => {
    await toMeetingsStep(all.map((m) => m.type === "Granite" ? { ...m, downloaded: false, retired: true } : m));
    expect(writtenBy()?.slice(1)).toEqual(["Cohere Transcribe 2 Nano", ", your dictation model"]);
    expect(document.body.textContent).not.toContain("Granite");
    fireEvent.click(screen.getByTestId("wizard-final-redo"));
    await wait();
    fireEvent.change(screen.getByTestId("wizard-final-model"), { target: { value: "cohere-transcribe-2.0-nano" } });
    await wait();
    expect(screen.queryByTestId("wizard-final-same") !== null).toBe(true);
});

test("the note that a final model is also the live one follows the live model", async () => {
    await toMeetingsStep();
    fireEvent.click(screen.getByTestId("wizard-final-redo"));
    await wait();
    const pick = async (id: string) => {
        fireEvent.change(screen.getByTestId("wizard-final-model"), { target: { value: id } });
        await wait();
        return screen.queryByTestId("wizard-final-same") !== null;
    };
    expect(await pick("granite-speech-5")).toBe(false);
    expect(await pick("cohere-transcribe-2.0-nano")).toBe(true);
});

test("the step names the live model chosen in Settings", async () => {
    backend.settings.meeting_live_model = "cohere-transcribe-2.0";
    await toMeetingsStep();
    expect(writtenBy()?.[1]).toBe("Cohere Transcribe 2");
});

const withWhisper = [...all, { ...model("whisper-large-v3-turbo", "Whisper Large v3 Turbo", "Granite"), type: "Whisper" as const }];
const finalPick = () => (screen.getByTestId("wizard-final-model") as HTMLSelectElement).value;

test("a Whisper model picked for the second pass is saved by the name the app knows it by", async () => {
    await toMeetingsStep(withWhisper as any);
    fireEvent.click(screen.getByTestId("wizard-final-redo"));
    await wait();
    fireEvent.change(screen.getByTestId("wizard-final-model"), { target: { value: "whisper-large-v3-turbo" } });
    await wait();
    expect(backend.settings.meeting_transcription_model).toBe("large-v3-turbo");
    expect(finalPick()).toBe("whisper-large-v3-turbo");
});

test("setup opened again shows a Whisper second pass chosen in Settings", async () => {
    backend.settings.setup_complete = true;
    backend.handlers.set("get_meeting_transcription_model", () => "large-v3-turbo");
    await toMeetingsStep(withWhisper as any);
    expect(checked("wizard-final-redo")).toBe("true");
    expect(finalPick()).toBe("whisper-large-v3-turbo");
    await leaveStep();
    expect(backend.called("set_meeting_transcription_model")).toHaveLength(0);
});

const checklist = () => render(<SetupChecklist
    state={{ mic: "granted", micBusy: false, micError: "", shortcutMissing: true, pastingMissing: false, permissionBusy: null, askedPermissions: [] }}
    onMic={() => {}} onMicSettings={() => {}} onMicRecheck={() => {}} onAllow={() => {}} onRestart={() => {}} onDismiss={() => {}} />);
const shortcutRow = () => screen.getByTestId("setup-step-shortcut").textContent;

test("the setup checklist names the shortcut in use, and follows a change", async () => {
    backend.handlers.set("get_hotkey", () => ({ keys: ["MetaLeft", "ShiftLeft"], mode: "hold" }));
    checklist();
    await wait();
    expect(shortcutRow()).toContain(`Lets ${comboOf({ keys: ["MetaLeft", "ShiftLeft"], mode: "hold" })} start dictation from any app.`);
    backend.settings.hotkey_binding = { keys: ["AltRight"], mode: "toggle" };
    await act(async () => { window.dispatchEvent(new Event(HOTKEY_CHANGED_EVENT)); });
    await wait();
    expect(shortcutRow()).toContain(`Lets ${comboOf({ keys: ["AltRight"], mode: "toggle" })} start dictation from any app.`);
});

const hardware = {
    platform: "linux", platform_label: "Linux", os_detail: "Linux", arch: "x86_64", is_apple_silicon: false, cpu_name: "Ryzen", cpu_cores: 16,
    ram_total_gb: 32, ram_used_gb: 8, gpu_name: "AMD Radeon RX 7800 XT", gpu_cores: null, metal_version: null, vram_gb: 16,
    neural_accelerator: "Not used",
    sim_dsp: "AVX2", audio_driver: "PipeWire", whisper_framework: "whisper.cpp · CPU", whisper_coreml_models: [], granite_framework: "transcribe.cpp · CPU",
    grammar_framework: "llama.cpp · CPU", active_engine: "granite", active_model_id: null, active_backend: "",
};

test("About shows the GPU a Vulkan or ROCm build uses instead of calling it the processor", async () => {
    const badge = async (extra: Partial<typeof hardware>) => {
        backend.handlers.set("get_hardware_diagnostics", () => ({ ...hardware, ...extra }));
        const view = render(<AboutTab />);
        await waitFor(() => expect(document.querySelector(".about-chip-badge")).not.toBeNull());
        const text = document.querySelector(".about-chip-badge")!.textContent!.trim();
        view.unmount();
        return text;
    };
    expect(await badge({ whisper_framework: "whisper.cpp · Vulkan GPU" })).toBe("Vulkan");
    expect(await badge({ whisper_framework: "whisper.cpp · NVIDIA CUDA" })).toBe("NVIDIA CUDA");
    expect(await badge({ whisper_framework: "whisper.cpp · AMD ROCm (HIP)" })).toBe("AMD ROCm");
    expect(await badge({})).toBe("Processor");
});

test("a dictation that fails on setup's last page says why there", async () => {
    const noop = () => {};
    const notice = { level: "error", code: "mic_permission_denied", title: "Recording failed to start", message: "Microphone permission denied." } as any;
    const setup = (notice?: any) => <SetupWizard onComplete={noop} handleDownload={noop} handleCancelDownload={noop} downloadProgress={{}} settingsModels={all}
        enableDenoise={false} setEnableDenoise={noop} enableOverlay setEnableOverlay={noop} muteBackgroundAudio={false} setMuteBackgroundAudio={noop} notice={notice} />;
    const { rerender } = render(setup(notice));
    await wait();
    // Only where dictation is tried.
    expect(screen.queryByText("Microphone permission denied.")).toBeNull();
    for (let i = 0; i < 8 && !screen.queryByTestId("wizard-try-box"); i++) {
        const next = document.querySelector<HTMLElement>('[id^="wizard-"][id$="-next-btn"]') ?? [...document.querySelectorAll("button")].find((b) => b.textContent === "Skip")!;
        fireEvent.click(next);
        await wait();
    }
    expect(screen.getByText("Microphone permission denied.")).toBeDefined();
    rerender(setup());
    expect(screen.queryByText("Microphone permission denied.")).toBeNull();
});

test("setup's last page switches to the model it says is ready, once", async () => {
    const noop = () => {};
    const switched: string[] = [];
    const setup = (models: any[]) => <SetupWizard onComplete={noop} onTryModel={(id) => switched.push(id)} handleDownload={noop} handleCancelDownload={noop} downloadProgress={{}} settingsModels={models}
        enableDenoise={false} setEnableDenoise={noop} enableOverlay setEnableOverlay={noop} muteBackgroundAudio={false} setMuteBackgroundAudio={noop} />;
    // Nothing downloaded yet: nothing to switch to.
    const { rerender } = render(setup(all.map((m) => ({ ...m, downloaded: false }))));
    await wait();
    for (let i = 0; i < 8 && !screen.queryByTestId("wizard-try-model"); i++) {
        const next = document.querySelector<HTMLElement>('[id^="wizard-"][id$="-next-btn"]') ?? [...document.querySelectorAll("button")].find((b) => b.textContent === "Skip")!;
        fireEvent.click(next);
        await wait();
    }
    expect(switched).toEqual([]);
    // The download ends while the page is open: the shortcut now has a model.
    rerender(setup(all));
    await wait();
    const shown = screen.getByTestId("wizard-try-model").textContent!;
    expect(switched).toHaveLength(1);
    expect(shown).toContain(all.find((m) => m.id === switched[0])!.name);
    rerender(setup(all));
    await wait();
    expect(switched).toHaveLength(1);
});

test("setup shows what the overlay says when memory runs low, and saves the smaller-model switch", async () => {
    const noop = () => {};
    render(<SetupWizard onComplete={noop} handleDownload={noop} handleCancelDownload={noop} downloadProgress={{}} settingsModels={all}
        enableDenoise={false} setEnableDenoise={noop} enableOverlay setEnableOverlay={noop} muteBackgroundAudio={false} setMuteBackgroundAudio={noop} />);
    await wait();
    fireEvent.click(screen.getByTestId("wizard-uses-next-btn"));
    await wait();
    const example = screen.getByTestId("wizard-memory-demo").textContent;
    for (const said of ["Low memory · slower", "Low memory · small model", "Back to your model"]) expect(example).toContain(said);
    const toggle = document.getElementById("wizard-toggle-smaller-when-low")!;
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.smaller_model_when_low).toBe(true));
    expect(document.getElementById("wizard-toggle-smaller-when-low")!.getAttribute("aria-checked")).toBe("true");
});
