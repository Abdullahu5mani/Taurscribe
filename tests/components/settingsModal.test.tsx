import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, cleanup } = await import("@testing-library/react");
const { SettingsModal } = await import("../../src/components/SettingsModal");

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
