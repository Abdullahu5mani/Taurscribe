// Dictating during a call, through the whole <App />: the app's profile applies
// as it does to any dictation.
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
const { render, cleanup, act, waitFor } = await import("@testing-library/react");
const { default: App } = await import("../../../src/App");

const wait = (ms: number) => act(() => new Promise<void>((r) => setTimeout(r, ms)));
afterEach(() => { cleanup(); backend.reset(); });

test("a dictation during a call follows the profile of the app it goes into", async () => {
    backend.settings = {
        setup_complete: true, active_engine: "granite", enable_grammar_lm: true, transcription_style: "Clean",
        app_profiles: [{ id: "t", name: "Terminal", pattern: "Terminal", enabled: true, style: "Original", vocabulary: [] }],
    };
    const model = { id: "granite-test", display_name: "Granite", size_mb: 1 };
    backend.handlers.set("get_backend_info", () => "Metal");
    backend.handlers.set("get_download_status", () => []);
    backend.handlers.set("list_models", () => []);
    backend.handlers.set("list_granite_models", () => [model]);
    backend.handlers.set("list_cohere2_models", () => []);
    backend.handlers.set("get_engine_selection_state", () => ({ active_engine: "granite", selected_model_id: model.id, loaded_engine: "granite", loaded_model_id: model.id }));
    for (const cmd of ["list_input_devices", "list_transcript_history", "list_meetings", "list_speaker_vault", "list_my_action_items", "list_voiceprints", "list_meeting_bookmarks"]) {
        backend.handlers.set(cmd, () => []);
    }
    backend.handlers.set("check_grammar_llm_available", () => true);
    backend.handlers.set("init_llm", () => "FlowScribe ready");
    backend.handlers.set("get_active_context_preview", () => ({ active_window: "Terminal" }));
    backend.handlers.set("stop_meeting_dictation", () => ({ text: "git push origin main", history_id: 5 }));
    backend.handlers.set("correct_text", () => "Git push to the origin's main.");
    backend.handlers.set("type_text", () => ({ ok: true }));
    const view = render(<App />);
    await wait(400);
    // Cleanup is on, so only the profile keeps these words as said.
    expect(view.container.querySelector(".dictation-cleanup")!.getAttribute("aria-checked")).toBe("true");

    await act(async () => { backend.emit("recording-state", { is_recording: true, is_dual_channel: true, is_in_person: false }); });
    await wait(100);
    await act(async () => { backend.emit("hotkey-start-recording", null); });
    await wait(100);
    await act(async () => { backend.emit("hotkey-stop-recording", null); });
    await waitFor(() => expect(backend.called("type_text")).toHaveLength(1), { timeout: 3000 });
    expect(backend.called("correct_text")).toHaveLength(0);
    expect(backend.called("type_text")[0].args.text).toBe("git push origin main");
}, 20000);
