// Settings › Models: one build per machine with Parakeet listed, retired
// models only under "Older models" and only when on disk, the
// "Load model when Taurscribe starts" lock, and "Keep GPU ready while recording".
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, cleanup, waitFor, within } = await import("@testing-library/react");
const { ModelsTab } = await import("../../src/components/settings/ModelsTab");
const { MODELS } = await import("../../src/components/settings/types");

let appleSilicon = false;
beforeEach(() => {
    backend.reset();
    appleSilicon = false;
    backend.handlers.set("is_apple_silicon", () => appleSilicon);
    backend.handlers.set("get_model_page_urls", () => ({}));
});
afterEach(() => cleanup());

const withDownloaded = (...ids: string[]) => MODELS.map((m) => ({ ...m, downloaded: ids.includes(m.id) }));
const renderTab = (models = withDownloaded(), extra: Record<string, unknown> = {}) =>
    render(<ModelsTab models={models} downloadProgress={{}} onDownload={() => {}} onDelete={async () => {}} onCancelDownload={() => {}} {...extra} />);

test("Parakeet is offered; retired models are hidden while not downloaded", async () => {
    const { container } = renderTab();
    await waitFor(() => expect(backend.called("is_apple_silicon")).toHaveLength(1));
    expect(container.textContent).toContain(MODELS.find((m) => m.id === "parakeet-tdt-0.6b-v3")!.name);
    expect(screen.queryByTestId("models-group-older")).toBeNull();
    // A retired model's name does not appear anywhere when it isn't on disk.
    const retired = MODELS.find((m) => m.id === "granite-speech-5-nc")!;
    expect(container.textContent).not.toContain(retired.name);
});

test("a downloaded retired model is listed only under Older models", async () => {
    const retired = MODELS.find((m) => m.id === "qwen3-asr-0.6b")!;
    renderTab(withDownloaded("qwen3-asr-0.6b"));
    const older = await screen.findByTestId("models-group-older");
    expect(within(older).getByText("Older models")).toBeDefined();
    expect(older.textContent).toContain(retired.name);
    // Only there: the current Qwen3 section doesn't repeat it.
    const mentions = screen.getAllByText((_, el) => !!el && el.children.length === 0 && (el.textContent ?? "").trim() === retired.name);
    expect(mentions.every((el) => older.contains(el))).toBe(true);
});

test("Load model when Taurscribe starts is saved, and locked off while the model unloads after each use", async () => {
    renderTab();
    const toggle = await screen.findByTestId("model-load-on-launch-toggle") as HTMLInputElement;
    await waitFor(() => expect(toggle.checked).toBe(true));
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.load_model_on_launch).toBe(false));
    cleanup();

    backend.settings.auto_unload_timeout_secs = 1;
    backend.settings.load_model_on_launch = true;
    renderTab();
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
    const toggle = await screen.findByTestId("keep-gpu-ready-toggle") as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => expect(backend.settings.keep_gpu_ready).toBe(true));
    expect(toggle.checked).toBe(true);
});
