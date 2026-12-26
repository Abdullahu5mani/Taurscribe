// Settings › Models: one "Speech model" card with two choices picked
// for this computer (one recommended), every other model under "More models",
// extras as plain rows, Tick listed as built in, and memory/hardware settings
// under a collapsed "Advanced". Retired models show only when on disk, and a
// user on one keeps it.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, waitFor, within } = await import("@testing-library/react");
const { ModelsTab } = await import("../../../src/settings/ModelsTab");
const { MODELS } = await import("../../../src/settings/types");

const GPU_PC = { cpu_name: "Ryzen", cpu_cores: 16, ram_total_gb: 32, gpu_name: "RTX 5070", cuda_available: true, vram_gb: 12, backend_hint: "CUDA" };
const CPU_LAPTOP = { cpu_name: "Core i5", cpu_cores: 8, ram_total_gb: 8, gpu_name: "Unknown", cuda_available: false, vram_gb: null, backend_hint: "CPU" };

let appleSilicon = false;
let system: unknown = GPU_PC;
beforeEach(() => {
    backend.reset();
    appleSilicon = false;
    system = GPU_PC;
    backend.handlers.set("is_apple_silicon", () => appleSilicon);
    backend.handlers.set("get_system_info", () => system);
    backend.handlers.set("get_model_page_urls", () => ({}));
    backend.handlers.set("get_align_status", () => ({ supported: true, enabled: true, downloaded: true, model_bytes: 100_000 }));
});
afterEach(() => cleanup());

const model = (id: string) => MODELS.find((m) => m.id === id)!;
const withDownloaded = (...ids: string[]) => MODELS.map((m) => ({ ...m, downloaded: ids.includes(m.id), verified: ids.includes(m.id) }));
const renderTab = (models = withDownloaded(), extra: Record<string, unknown> = {}) =>
    render(<ModelsTab models={models} downloadProgress={{}} onDownload={() => {}} onDelete={async () => {}} onCancelDownload={() => {}} {...extra} />);
const choices = async () => await screen.findByTestId("models-speech-choices");
const openAdvanced = async () => { fireEvent.click(await screen.findByTestId("models-advanced-toggle")); return await screen.findByTestId("models-advanced"); };
const openMore = async () => { await choices(); fireEvent.click(screen.getByTestId("models-more-toggle")); return await screen.findByTestId("models-more"); };

test("a new user on a GPU computer sees two plain choices, sized from the catalog, with one recommended", async () => {
    const { container } = renderTab();
    const card = await choices();
    const rows = Array.from(card.querySelectorAll("[data-testid^='model-row-']"));
    expect(rows.map((r) => r.getAttribute("data-testid"))).toEqual(
        ["model-row-cohere-transcribe-2.0-nano", "model-row-whisper-large-v3-turbo-q5_0"]);
    expect(rows.map((r) => r.querySelector("h3")!.textContent)).toEqual(["Accurate", "More languages"]);
    for (const id of ["cohere-transcribe-2.0-nano", "whisper-large-v3-turbo-q5_0"]) {
        expect(screen.getByTestId(`model-row-${id}`).textContent).toContain(model(id).size);
        expect(screen.getByTestId(`model-download-btn-${id}`)).toBeDefined();
    }
    // The model behind each choice is small print under it.
    expect(rows.map((r) => r.querySelector(".model-meta-name")!.textContent)).toEqual(["uses Cohere Transcribe 2 Nano", "uses Whisper"]);
    // Exactly one "Recommended for this computer": Cohere Transcribe 2 Nano, the default.
    expect(container.querySelectorAll("[data-testid^='model-recommended-badge-']")).toHaveLength(1);
    expect(screen.getByTestId("model-recommended-badge-cohere-transcribe-2.0-nano").textContent).toBe("Recommended for this computer");
    // The other model, older models and the technical wording are not on the first screen.
    expect(screen.queryByTestId("model-row-cohere-transcribe-2.0")).toBeNull();
    expect(screen.queryByTestId("models-group-older")).toBeNull();
    expect(container.textContent).not.toContain("Granite");
    expect(container.textContent).not.toMatch(/GGUF|Q5_0|Q8|F16|Q4_K_M|transcribe\.cpp|CoreML|Experimental/);
    // Nor are the memory and hardware settings.
    expect(screen.queryByTestId("models-advanced")).toBeNull();
    expect(screen.queryByTestId("model-load-on-launch-toggle")).toBeNull();
    expect(screen.queryByTestId("whisper-spoken-language-select")).toBeNull();
});

test("the recommendation follows what setup said Taurscribe is used for: Cohere Transcribe 2 Nano for meetings too", async () => {
    backend.settings.onboarding_use_case = "meetings";
    renderTab();
    await choices();
    expect(screen.getByTestId("model-recommended-badge-cohere-transcribe-2.0-nano")).toBeDefined();
    expect(screen.queryByTestId("model-recommended-badge-granite-speech-5")).toBeNull();
});

test("without a GPU the same two choices are offered, and Cohere Transcribe 2 is under More models", async () => {
    system = CPU_LAPTOP;
    renderTab();
    const card = await choices();
    expect(Array.from(card.querySelectorAll("h3")).map((h) => h.textContent)).toEqual(["Accurate", "More languages"]);
    expect(screen.queryByTestId("model-row-granite-speech-5")).toBeNull();
    expect(screen.getByTestId("model-recommended-badge-cohere-transcribe-2.0-nano")).toBeDefined();
    const more = await openMore();
    expect(within(more).getByTestId("model-row-cohere-transcribe-2.0").querySelector("h3")!.textContent).toBe("Cohere Transcribe 2");
});

test("Apple Silicon is offered its own Whisper build, not the other one", async () => {
    appleSilicon = true;
    system = { ...CPU_LAPTOP, ram_total_gb: 16, gpu_name: "Apple M4", backend_hint: "Metal" };
    renderTab();
    await choices();
    expect(screen.getByTestId("model-row-whisper-large-v3-turbo").textContent).toContain(model("whisper-large-v3-turbo").size);
    expect(screen.queryByTestId("model-row-whisper-large-v3-turbo-q5_0")).toBeNull();
});

test("More models holds the other model; Download asks for exactly that model", async () => {
    const asked: string[] = [];
    renderTab(withDownloaded(), { onDownload: (id: string) => asked.push(id) });
    const more = await openMore();
    expect(more.textContent).toContain("Cohere Transcribe 2");
    fireEvent.click(within(more).getByTestId("model-download-btn-cohere-transcribe-2.0"));
    fireEvent.click(screen.getByTestId("model-download-btn-cohere-transcribe-2.0-nano"));
    expect(asked).toEqual(["cohere-transcribe-2.0", "cohere-transcribe-2.0-nano"]);
    expect(more.textContent).not.toContain("Granite");
    // Closing it again hides the rows.
    fireEvent.click(screen.getByTestId("models-more-toggle"));
    expect(screen.queryByTestId("models-more")).toBeNull();
});

test("Details keeps the exact model, build and licence reachable", async () => {
    renderTab();
    await openMore();
    expect(screen.queryByTestId("model-details-cohere-transcribe-2.0")).toBeNull();
    const toggle = screen.getByTestId("model-details-toggle-cohere-transcribe-2.0");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);
    const details = screen.getByTestId("model-details-cohere-transcribe-2.0");
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(details.textContent).toContain(model("cohere-transcribe-2.0").name);
    expect(details.textContent).toContain("Apache-2.0");
    // The speaker bundle's licence too.
    fireEvent.click(screen.getByTestId("model-details-toggle-meeting-speakers"));
    expect(screen.getByTestId("model-details-meeting-speakers").textContent).toContain("OpenMDW");
});

test("a downloaded model can be put to use, and the one in use says so", async () => {
    const used: string[] = [];
    renderTab(withDownloaded("granite-speech-5", "cohere-transcribe-2.0-nano"), { activeSpeechModelId: "granite-speech-5", onUseSpeechModel: (id: string) => used.push(id) });
    await choices();
    expect(screen.getByTestId("model-in-use-badge-granite-speech-5").textContent).toContain("In use");
    expect(screen.queryByTestId("model-use-btn-granite-speech-5")).toBeNull();
    // Not downloaded: nothing to use yet.
    expect(screen.queryByTestId("model-use-btn-whisper-large-v3-turbo-q5_0")).toBeNull();
    fireEvent.click(screen.getByTestId("model-use-btn-cohere-transcribe-2.0-nano"));
    expect(used).toEqual(["cohere-transcribe-2.0-nano"]);
    // Download, then Use, then In use: a verified model has no second "Verified" button beside them.
    expect(screen.queryByTestId("model-status-badge-cohere-transcribe-2.0-nano")).toBeNull();
});

test("switching is off, with the reason, while the app can't change models", async () => {
    const used: string[] = [];
    renderTab(withDownloaded("cohere-transcribe-2.0-nano"), { onUseSpeechModel: (id: string) => used.push(id), speechSwitchBlockedReason: "Stop recording first." });
    await choices();
    const use = screen.getByTestId("model-use-btn-cohere-transcribe-2.0-nano") as HTMLButtonElement;
    expect(use.disabled).toBe(true);
    expect(use.title).toBe("Stop recording first.");
    fireEvent.click(use);
    expect(used).toEqual([]);
});

test("a user on an older model keeps it: it is shown in use under More models, opened for them, and nothing is switched", async () => {
    const used: string[] = [];
    // Whisper Tiny (English), as the app holds a Whisper id.
    renderTab(withDownloaded("whisper-tiny-en", "granite-speech-5-nc", "granite-speech-5"), { activeSpeechModelId: "tiny.en", onUseSpeechModel: (id: string) => used.push(id) });
    await choices();
    const older = await screen.findByTestId("models-group-older");
    expect(screen.getByTestId("models-more-toggle").getAttribute("aria-expanded")).toBe("true");
    expect(within(older).getByText("Older models")).toBeDefined();
    expect(within(older).getByTestId("model-in-use-badge-whisper-tiny-en")).toBeDefined();
    expect(within(older).queryByTestId("model-use-btn-whisper-tiny-en")).toBeNull();
    // It can still be deleted, and the other older model can still be chosen.
    expect(within(older).getByTestId("model-delete-btn-whisper-tiny-en")).toBeDefined();
    expect(within(older).getByTestId("model-use-btn-granite-speech-5-nc")).toBeDefined();
    // Older models have no plain name: they are listed by their exact one, family included.
    expect(within(older).getByTestId("model-row-whisper-tiny-en").querySelector("h3")!.textContent).toBe("Whisper Tiny (English)");
    // No choice claims to be in use, and rendering switched nothing.
    expect(screen.queryByTestId("model-in-use-badge-granite-speech-5")).toBeNull();
    expect(used).toEqual([]);
    for (const cmd of ["switch_model", "init_granite", "init_cohere2"]) expect(backend.called(cmd)).toHaveLength(0);
});

test("a downloaded retired model is listed only under Older models", async () => {
    const retired = model("granite-speech-5-nc");
    renderTab(withDownloaded("granite-speech-5-nc"));
    await choices();
    // Not in use, so More models stays closed until asked for.
    expect(screen.queryByTestId("models-group-older")).toBeNull();
    expect(screen.getByTestId("models-more-toggle").textContent).toContain("1 older on this computer");
    await openMore();
    const older = screen.getByTestId("models-group-older");
    expect(older.textContent).toContain(retired.name);
    const mentions = screen.getAllByText((_, el) => !!el && el.children.length === 0 && (el.textContent ?? "").trim() === retired.name);
    expect(mentions.every((el) => older.contains(el))).toBe(true);
    // A retired model that isn't on disk is not offered anywhere.
    expect(document.body.textContent).not.toContain(model("whisper-large-v3-q5_0").name);
});

test("extras are plain rows named for what they do, each with its size", async () => {
    renderTab();
    const extras = await screen.findByTestId("models-group-extras");
    const titles = Array.from(extras.querySelectorAll("h3")).map((h) => h.textContent);
    expect(titles).toEqual(["Extras", "Clean up my dictation", "Tell speakers apart", "Draft meeting action items"]);
    expect(within(extras).getByTestId("models-group-postprocessing").textContent).toContain(model("flowscribe-350m").size);
    expect(within(extras).getByTestId("models-group-actions").textContent).toContain(model("taurscribe-actions-4b-q4").size);
    expect(within(extras).getByTestId("models-group-speaker").textContent).toContain("227 MB");
    expect(extras.textContent).not.toMatch(/Taurscribe Actions|Qwen3\.5|Q4_K_M|Nemotron|CAM\+\+/);
    // The speaker row keeps the name the rest of the app uses for it ("Install Meeting speakers…").
    expect(within(extras).getByTestId("models-group-speaker").textContent).toContain("Meeting speakers");
});

test("Tick is listed as built in, with its size, without opening anything", async () => {
    renderTab();
    const builtin = await screen.findByTestId("models-group-builtin");
    const tick = within(builtin).getByTestId("models-builtin-tick");
    expect(tick.textContent).toContain("Tick");
    expect(tick.textContent).toContain("word timing");
    await waitFor(() => expect(tick.textContent).toContain("100 KB"));
    expect(within(builtin).getByTestId("models-builtin-voice-isolation").textContent).toContain("MIT");
});

test("Advanced is closed until asked for, and holds memory, the speech device and the spoken language", async () => {
    backend.handlers.set("get_gpu_report", () => report);
    renderTab(withDownloaded(), { onSelectComputeDevice: async () => {} });
    await choices();
    const toggle = screen.getByTestId("models-advanced-toggle");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    const advanced = await openAdvanced();
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(within(advanced).getByTestId("model-memory-retention-options")).toBeDefined();
    expect(within(advanced).getByTestId("whisper-spoken-language-select")).toBeDefined();
    expect(await within(advanced).findByTestId("device-list")).toBeDefined();
    fireEvent.click(toggle);
    expect(screen.queryByTestId("models-advanced")).toBeNull();
});

test("the spoken language sits with the choices while Whisper is the model in use", async () => {
    renderTab(withDownloaded("whisper-large-v3-turbo-q5_0"), { activeSpeechModelId: "large-v3-turbo-q5_0" });
    const speech = await screen.findByTestId("models-speech");
    await choices();
    const select = within(speech).getByTestId("whisper-spoken-language-select") as HTMLSelectElement;
    fireEvent.change(select, { target: { value: "fr" } });
    await waitFor(() => expect(backend.settings.whisper_language).toBe("fr"));
    // And is not repeated under Advanced.
    const advanced = await openAdvanced();
    expect(within(advanced).queryByTestId("whisper-spoken-language-select")).toBeNull();
});

test("a link to an engine lands on its choice, once, even with a second model under More models", async () => {
    let handled = 0;
    renderTab(withDownloaded(), { scrollTarget: "cohere2", onScrollHandled: () => { handled++; } });
    const card = await choices();
    expect(within(card).getByTestId("models-group-cohere2")).toBeDefined();
    await waitFor(() => expect(handled).toBe(1), { timeout: 2000 });
    // Its choice is on the first screen, so More models stays closed; opened, only the first row is the link's target.
    expect(screen.queryByTestId("models-more")).toBeNull();
    await openMore();
    expect(screen.getAllByTestId("models-group-cohere2")).toHaveLength(1);
    expect(screen.queryByTestId("models-group-granite")).toBeNull();
    expect(screen.getByTestId("models-group-actions")).toBeDefined();
});

test("Load model when Taurscribe starts is saved, and locked off while the model unloads after each use", async () => {
    renderTab();
    await openAdvanced();
    const toggle = await screen.findByTestId("model-load-on-launch-toggle") as HTMLInputElement;
    await waitFor(() => expect(toggle.checked).toBe(true));
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.load_model_on_launch).toBe(false));
    cleanup();

    backend.settings.auto_unload_timeout_secs = 1;
    backend.settings.load_model_on_launch = true;
    renderTab();
    await openAdvanced();
    const locked = await screen.findByTestId("model-load-on-launch-toggle") as HTMLInputElement;
    await waitFor(() => expect(locked.disabled).toBe(true));
    expect(locked.checked).toBe(false);
    expect(screen.getByTestId("model-memory-each-use-note")).toBeDefined();
    expect(document.body.textContent).toContain("Off while the model unloads after each use");
    // The saved preference itself is kept for when the timeout changes.
    expect(backend.settings.load_model_on_launch).toBe(true);
});

const report = {
    build_flavor: "cuda",
    compute_devices: [
        { id: "cuda:0", name: "NVIDIA GeForce RTX 5070", backend: "CUDA", kind: "gpu", memory_gb: 12, usable: true, note: null },
        { id: "cpu", name: "CPU", backend: "CPU", kind: "cpu", memory_gb: null, usable: true, note: null },
    ],
};

test("Keep GPU ready while recording starts off, and switching it on is saved", async () => {
    backend.handlers.set("get_gpu_report", () => report);
    backend.handlers.set("check_grammar_llm_available", () => false);
    renderTab(withDownloaded(), { onSelectComputeDevice: async () => {} });
    await openAdvanced();
    const toggle = await screen.findByTestId("keep-gpu-ready-toggle") as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.keep_gpu_ready).toBe(true));
    expect(toggle.checked).toBe(true);
});

test("files can be put on another device than dictation, and the choice is saved", async () => {
    backend.handlers.set("get_gpu_report", () => report);
    backend.handlers.set("check_grammar_llm_available", () => false);
    renderTab(withDownloaded(), { onSelectComputeDevice: async () => {} });
    await openAdvanced();
    const files = await screen.findByTestId("job-device-files_device") as HTMLSelectElement;
    expect(files.value).toBe("same");
    fireEvent.change(files, { target: { value: "cpu" } });
    await waitFor(() => expect(backend.settings.files_device).toBe("cpu"));
    expect((screen.getByTestId("job-device-live_meeting_device") as HTMLSelectElement).value).toBe("same");
});

test("after the speed test, live meeting text can be moved to the suggested chip", async () => {
    const speed = (id: string, name: string, transcribe_s: number) => ({ device_id: id, name, backend: "", load_s: 1, transcribe_s, unloaded_total_s: 1, loaded_total_s: transcribe_s, flowscribe_load_s: 0, flowscribe_s: 0, flowscribe_device_id: null, realtime: 11 / transcribe_s, error: null });
    backend.handlers.set("get_gpu_report", () => report);
    backend.handlers.set("check_grammar_llm_available", () => false);
    backend.handlers.set("benchmark_compute_devices", () => ({ ok: true, data: {
        engine: "cohere", model: "cohere-transcribe-2.0-nano", clip_seconds: 11, rounds: 3, include_flowscribe: false, restore_error: null, free_ram_mb: 8_000,
        results: [speed("cuda:0", "NVIDIA GeForce RTX 5070", 0.1), speed("cpu", "CPU", 0.9)],
    } }));
    renderTab(withDownloaded(), { onSelectComputeDevice: async () => {} });
    await openAdvanced();
    expect(screen.queryByTestId("device-suggestion")).toBeNull();
    fireEvent.click(await screen.findByTestId("device-measure-speed"));
    expect((await screen.findByTestId("device-suggestion")).textContent).toContain("live meeting text on the CPU");
    fireEvent.click(screen.getByTestId("use-device-suggestion"));
    await waitFor(() => expect(backend.settings.live_meeting_device).toBe("cpu"));
    await waitFor(() => expect(screen.queryByTestId("use-device-suggestion")).toBeNull());
    expect(backend.settings.files_device).toBe("same");
});
