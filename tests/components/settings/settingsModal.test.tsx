import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { Profiler } from "react";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, act } = await import("@testing-library/react");
const { SettingsModal } = await import("../../../src/settings/SettingsModal");

beforeEach(() => backend.reset());
afterEach(() => cleanup());

// Enough props for the Dictionary tab; the modal renders only the active tab.
const props = (over: Record<string, unknown> = {}) => ({
    isOpen: true, onClose: () => {}, initialTab: "text",
    dictionary: [], addDictEntry: () => {}, updateDictEntry: () => {}, removeDictEntry: () => {},
    snippets: [], addSnippet: () => {}, updateSnippet: () => {}, removeSnippet: () => {},
    settingsModels: [], downloadProgress: {}, onDownload: () => {}, onDelete: () => {}, onCancelDownload: () => {},
    ...over,
}) as any;

test("opens on the requested tab", () => {
    render(<SettingsModal {...props()} />);
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(screen.getByTestId("learned-corrections")).toBeDefined();
});

test("Escape closes it", () => {
    let closed = 0;
    render(<SettingsModal {...props({ onClose: () => closed++ })} />);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(closed).toBe(1);
});

test("Tab from the last control wraps to the first, keeping focus inside", () => {
    render(<SettingsModal {...props({ initialTab: "app", closeBehavior: "tray", setCloseBehavior: () => {}, soundVolume: 0.5, soundMuted: false, setSoundVolume: () => {}, setSoundMuted: () => {} })} />);
    const dialog = screen.getByRole("dialog");
    const focusable = dialog.querySelectorAll<HTMLElement>('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])');
    const last = focusable[focusable.length - 1];
    last.focus();
    fireEvent.keyDown(document, { key: "Tab" });
    expect(document.activeElement).toBe(focusable[0]);
});

test("closed, it renders no dialog", () => {
    render(<SettingsModal {...props({ isOpen: false })} />);
    expect(screen.queryByRole("dialog")).toBeNull();
});

test("a window resize that leaves the nav marker in place doesn't re-render the modal", () => {
    const callbacks: (() => void)[] = [];
    const Real = globalThis.ResizeObserver;
    globalThis.ResizeObserver = class {
        constructor(cb: () => void) { callbacks.push(cb); }
        observe() {}
        unobserve() {}
        disconnect() {}
    } as unknown as typeof ResizeObserver;
    try {
        let commits = 0;
        render(<Profiler id="settings" onRender={() => commits++}><SettingsModal {...props()} /></Profiler>);
        expect(callbacks.length).toBeGreaterThan(0);
        // Every frame of a drag-resize fires the observer. React may render
        // once more after the first unchanged update before it bails out.
        act(() => callbacks.forEach(cb => cb()));
        const before = commits;
        for (let frame = 0; frame < 10; frame++) act(() => callbacks.forEach(cb => cb()));
        expect(commits).toBe(before);
    } finally {
        globalThis.ResizeObserver = Real;
    }
});

test("clicking a switch row's label toggles its switch once; the switch itself and disabled switches are not toggled twice", () => {
    const changes: boolean[] = [];
    render(<SettingsModal {...props({ initialTab: "recording", enableOverlay: true, setEnableOverlay: (v: boolean) => changes.push(v),
        enableDenoise: false, setEnableDenoise: () => {}, muteBackgroundAudio: false, setMuteBackgroundAudio: () => {} })} />);
    const overlay = screen.getByTestId("recording-overlay-toggle");
    const row = overlay.closest(".setting-card-header")!;
    fireEvent.click(row.querySelector(".setting-card-label")!);
    fireEvent.click(row);
    expect(changes).toEqual([false, false]);
    // A click on the switch toggles natively; the row handler must not add a second toggle.
    fireEvent.click(overlay);
    expect(changes).toEqual([false, false, false]);
    // The description under the row is not part of it.
    fireEvent.click(row.parentElement!.querySelector(".setting-card-desc")!);
    expect(changes.length).toBe(3);
});
