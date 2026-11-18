// The Settings window's "Hotkey off" notice and the Quick settings popover
// closing on Escape or a press outside it.
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, cleanup } = await import("@testing-library/react");
const { SettingsModal } = await import("../../src/components/SettingsModal");
const { QuickSettings } = await import("../../src/components/QuickSettings");

beforeEach(() => backend.reset());
afterEach(() => cleanup());

test("open Settings says, on every tab, that the hotkey is off until Settings closes", () => {
    for (const tab of ["text", "app"]) {
        render(<SettingsModal {...({
            isOpen: true, onClose: () => {}, initialTab: tab,
            dictionary: [], addDictEntry: () => {}, updateDictEntry: () => {}, removeDictEntry: () => {},
            snippets: [], addSnippet: () => {}, updateSnippet: () => {}, removeSnippet: () => {},
            settingsModels: [], downloadProgress: {}, onDownload: () => {}, onDelete: () => {}, onCancelDownload: () => {},
            closeBehavior: "tray", setCloseBehavior: () => {}, soundVolume: 0.5, soundMuted: false, setSoundVolume: () => {}, setSoundMuted: () => {},
        } as any)} />);
        const notice = screen.getByTestId("settings-hotkey-paused");
        expect(notice.getAttribute("role")).toBe("status");
        expect(notice.textContent?.trim()).toBe("Hotkey off while Settings is open");
        expect(notice.title).toContain("turns back on when you close Settings");
        cleanup();
    }
});

test("opening Settings turns the hotkey off and closing it turns it back on", () => {
    const props = {
        onClose: () => {}, initialTab: "text",
        dictionary: [], addDictEntry: () => {}, updateDictEntry: () => {}, removeDictEntry: () => {},
        snippets: [], addSnippet: () => {}, updateSnippet: () => {}, removeSnippet: () => {},
        settingsModels: [], downloadProgress: {}, onDownload: () => {}, onDelete: () => {}, onCancelDownload: () => {},
    } as any;
    const view = render(<SettingsModal {...props} isOpen={false} />);
    expect(backend.called("set_hotkey_suppressed")).toHaveLength(0);
    view.rerender(<SettingsModal {...props} isOpen />);
    expect(backend.called("set_hotkey_suppressed").map((c) => c.args)).toEqual([{ suppressed: true }]);
    view.rerender(<SettingsModal {...props} isOpen={false} />);
    expect(backend.called("set_hotkey_suppressed").map((c) => c.args)).toEqual([{ suppressed: true }, { suppressed: false }]);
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
    expect(panel.getAttribute("aria-hidden")).toBe("false");
    // A press inside does not close it.
    fireEvent.click(panel);
    expect(closed).toBe(0);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(closed).toBe(1);
    fireEvent.click(container.querySelector(".quick-settings-scrim")!);
    expect(closed).toBe(2);
    fireEvent.keyDown(window, { key: "Enter" });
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
