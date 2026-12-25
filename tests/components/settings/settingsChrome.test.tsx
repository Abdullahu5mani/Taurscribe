// Settings keeps the hotkey on, and the Quick settings popover
// closing on Escape or a press outside it.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup } = await import("@testing-library/react");
const { SettingsModal } = await import("../../../src/settings/SettingsModal");
const { QuickSettings } = await import("../../../src/dictation/QuickSettings");

beforeEach(() => backend.reset());
afterEach(() => cleanup());

test("open Settings leaves the hotkey on and shows no 'Hotkey off' notice", () => {
    const props = {
        onClose: () => {}, initialTab: "text",
        dictionary: [], addDictEntry: () => {}, updateDictEntry: () => {}, removeDictEntry: () => {},
        snippets: [], addSnippet: () => {}, updateSnippet: () => {}, removeSnippet: () => {},
        settingsModels: [], downloadProgress: {}, onDownload: () => {}, onDelete: () => {}, onCancelDownload: () => {},
    } as any;
    const view = render(<SettingsModal {...props} isOpen />);
    expect(screen.queryByTestId("settings-hotkey-paused")).toBeNull();
    view.rerender(<SettingsModal {...props} isOpen={false} />);
    expect(backend.called("set_hotkey_suppressed")).toHaveLength(0);
});

const quickProps =(over: Record<string, unknown> = {}) => ({
    enableGrammarLM: false, setEnableGrammarLM: () => {}, llmStatus: "Not Downloaded",
    enableDenoise: true, setEnableDenoise: () => {}, enableOverlay: true, setEnableOverlay: () => {},
    muteBackgroundAudio: false, setMuteBackgroundAudio: () => {},
    transcriptionStyle: "Casual", setTranscriptionStyle: () => {},
    backendInfo: "CPU", asrBackend: "cpu" as const, onToggleAsrBackend: () => {}, asrBackendLoading: false, activeEngine: "granite",
    llmBackend: "cpu" as const, setLlmBackend: () => {},
    soundVolume: 0.5, soundMuted: false, setSoundVolume: () => {}, setSoundMuted: () => {},
    ...over,
});

test("Quick settings closes on Escape and on a press outside it", () => {
    let closed = 0;
    const { container } = render(<QuickSettings {...quickProps({ open: true, onClose: () => closed++ })} />);
    const panel = container.querySelector("#quick-settings")!;
    expect(panel.getAttribute("aria-hidden")).toBeNull();
    expect(panel.getAttribute("role")).toBe("dialog");
    expect(panel.contains(document.activeElement)).toBe(true);
    // A press inside does not close it.
    fireEvent.click(panel);
    expect(closed).toBe(0);
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(closed).toBe(1);
    fireEvent.click(container.querySelector(".quick-settings-scrim")!);
    expect(closed).toBe(2);
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(closed).toBe(2);
});

test("closed, Quick settings is hidden and ignores Escape", () => {
    let closed = 0;
    const { container } = render(<QuickSettings {...quickProps({ open: false, onClose: () => closed++ })} />);
    expect(container.querySelector("#quick-settings")!.getAttribute("aria-hidden")).toBe("true");
    expect(container.querySelector(".quick-settings-scrim")).toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(closed).toBe(0);
});
