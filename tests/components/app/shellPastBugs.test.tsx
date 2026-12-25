// App shell, rendered through the whole <App />: the window hidden to the
// tray and shown again.
import "../dom";
import { afterEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const realWindow = { ...(await import("@tauri-apps/api/window")) };
mock.module("@tauri-apps/api/window", () => ({
    ...realWindow,
    getCurrentWindow: () => ({
        close: async () => {}, minimize: async () => {}, toggleMaximize: async () => {}, startDragging: async () => {},
        setTheme: async () => {}, setBackgroundColor: async () => {},
    }),
}));
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({
    ...realWebview,
    getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
}));
const { render, cleanup, act } = await import("@testing-library/react");
const { default: App } = await import("../../../src/App");

const wait = (ms: number) => act(() => new Promise<void>((r) => setTimeout(r, ms)));
afterEach(() => { cleanup(); backend.reset(); });

// `window-hidden` marks the app hidden; `window-restored` clears it. The
// backend sends window-restored from reveal_main_window, which every way back
// uses (tray click or menu, Dock, a second launch), so the frontend never
// stays "hidden" with its window on screen.
async function launchWithoutModels() {
    backend.settings = { setup_complete: true, active_engine: "whisper" };
    backend.handlers.set("get_backend_info", () => "Metal");
    backend.handlers.set("get_download_status", () => []);
    backend.handlers.set("list_models", () => []);
    backend.handlers.set("list_granite_models", () => []);
    backend.handlers.set("list_cohere2_models", () => []);
    backend.handlers.set("get_engine_selection_state", () => ({ active_engine: "whisper", selected_model_id: null, loaded_engine: null, loaded_model_id: null }));
    for (const cmd of ["list_input_devices", "list_transcript_history", "list_meetings", "list_speaker_vault", "list_my_action_items", "list_voiceprints", "list_meeting_bookmarks"]) {
        backend.handlers.set(cmd, () => []);
    }
    const view = render(<App />);
    await wait(300);
    return view;
}

test("without a close-to-tray, the hotkey pulses the no-model hint", async () => {
    const view = await launchWithoutModels();
    await act(async () => { backend.emit("hotkey-start-recording", null); });
    await wait(50);
    expect(view.container.querySelector("#empty-state-download-cta")!.className).toContain("empty-state-cta--attention");
});

test("after close-to-tray and reopening, the hotkey pulses the no-model hint again", async () => {
    const view = await launchWithoutModels();
    const cta = () => view.container.querySelector("#empty-state-download-cta");
    expect(cta()).not.toBeNull(); // no model: the empty state is up

    await act(async () => { backend.emit("window-hidden", null); });
    await act(async () => { backend.emit("window-restored", null); });
    await wait(20);
    await act(async () => { backend.emit("hotkey-start-recording", null); });
    await wait(50);
    expect(cta()!.className).toContain("empty-state-cta--attention");
});

test("while hidden, the no-model hint waits and plays when the window comes back", async () => {
    const view = await launchWithoutModels();
    const cta = () => view.container.querySelector("#empty-state-download-cta");
    await act(async () => { backend.emit("window-hidden", null); });
    await act(async () => { backend.emit("hotkey-start-recording", null); });
    await wait(50);
    expect(cta()!.className).not.toContain("empty-state-cta--attention");
    await act(async () => { backend.emit("window-restored", null); });
    await wait(20);
    expect(cta()!.className).toContain("empty-state-cta--attention");
});
