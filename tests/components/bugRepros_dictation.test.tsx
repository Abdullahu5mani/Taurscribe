// Regression tests: hotkey capture gives the hotkey back when you leave the
// window, and Settings doesn't pull focus when it closes in the background.
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { RecordingTab } = await import("../../src/components/settings/RecordingTab");
const { SettingsModal } = await import("../../src/components/SettingsModal");
const { onWindowLeft } = await import("../../src/utils/windowFocus");

beforeEach(() => {
    backend.reset();
    backend.handlers.set("list_input_devices", () => []);
    backend.handlers.set("get_hotkey", () => ({ keys: ["ControlLeft", "AltLeft"], mode: "hold" }));
});
afterEach(() => cleanup());

const props = {
    enableOverlay: true, setEnableOverlay: () => {},
    enableDenoise: false, setEnableDenoise: () => {},
    muteBackgroundAudio: false, setMuteBackgroundAudio: () => {},
};
const lastSuppressed = () => backend.called("set_hotkey_suppressed").at(-1)?.args.suppressed;

// Capture used to end only on Cancel/Save/unmount: switching to another app
// (window blur) or minimising (page hidden) left the global hotkey off.
test("leaving the window while capturing a new hotkey turns the global hotkey back on", async () => {
    render(<RecordingTab {...props} />);
    await waitFor(() => expect(backend.called("get_hotkey").length).toBe(1));
    fireEvent.click(screen.getByTestId("hotkey-change-btn"));
    expect(lastSuppressed()).toBe(true);
    await act(async () => {
        window.dispatchEvent(new Event("blur"));
        Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
        document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(lastSuppressed()).toBe(false);
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "visible" });
});

test("hiding the window to the tray mid-capture turns the global hotkey back on", async () => {
    render(<RecordingTab {...props} />);
    await waitFor(() => expect(backend.called("get_hotkey").length).toBe(1));
    fireEvent.click(screen.getByTestId("hotkey-change-btn"));
    await waitFor(() => expect(backend.listeners.get("window-hidden")?.length ?? 0).toBeGreaterThan(0));
    await act(async () => backend.emit("window-hidden", null));
    expect(lastSuppressed()).toBe(false);
});

test("onWindowLeft (also used by the setup wizard's capture) fires on blur, hide and window-hidden, and unsubscribes", async () => {
    let left = 0;
    const stop = onWindowLeft(() => left++);
    await waitFor(() => expect(backend.listeners.get("window-hidden")?.length ?? 0).toBe(1));
    window.dispatchEvent(new Event("blur"));
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
    document.dispatchEvent(new Event("visibilitychange"));
    backend.emit("window-hidden", null);
    expect(left).toBe(3);
    stop();
    window.dispatchEvent(new Event("blur"));
    backend.emit("window-hidden", null);
    expect(left).toBe(3);
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "visible" });
});

const modalProps = (over: Record<string, unknown> = {}) => ({
    isOpen: true, onClose: () => {}, initialTab: "text",
    dictionary: [], addDictEntry: () => {}, updateDictEntry: () => {}, removeDictEntry: () => {},
    snippets: [], addSnippet: () => {}, updateSnippet: () => {}, removeSnippet: () => {},
    settingsModels: [], downloadProgress: {}, onDownload: () => {}, onDelete: () => {}, onCancelDownload: () => {},
    ...over,
}) as any;

for (const focused of [true, false]) {
    test(`Settings closing ${focused ? "in" : "behind"} a focused window ${focused ? "restores" : "leaves"} focus`, async () => {
        const opener = document.createElement("button");
        document.body.appendChild(opener);
        opener.focus();
        let restored = 0;
        opener.addEventListener("focus", () => restored++);
        const hasFocus = document.hasFocus;
        document.hasFocus = () => focused;
        try {
            const view = render(<SettingsModal {...modalProps()} />);
            (document.activeElement as HTMLElement | null)?.blur?.();
            view.rerender(<SettingsModal {...modalProps({ isOpen: false })} />);
            expect(restored).toBe(focused ? 1 : 0);
        } finally {
            document.hasFocus = hasFocus;
            opener.remove();
        }
    });
}
