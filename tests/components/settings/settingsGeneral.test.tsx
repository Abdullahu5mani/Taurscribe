// Settings › General: Appearance (src/theme.ts and the pre-paint script in
// index.html) and Your name.
import "../dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { backend, installBackend } from "../backend";

await installBackend();
const windowCalls: unknown[][] = [];
const realWindow = { ...(await import("@tauri-apps/api/window")) };
mock.module("@tauri-apps/api/window", () => ({
    ...realWindow,
    getCurrentWindow: () => ({
        setTheme: async (theme: unknown) => { windowCalls.push(["setTheme", theme]); },
        setBackgroundColor: async (color: unknown) => { windowCalls.push(["setBackgroundColor", color]); },
    }),
}));
const { render, fireEvent, screen, cleanup, waitFor } = await import("@testing-library/react");
const theme = await import("../../../src/theme");
const { AppTab } = await import("../../../src/settings/AppTab");
const { resetMyName } = await import("../../../src/meetings/myName");

// A switchable system appearance that reports changes like matchMedia does.
let systemDark = true;
let systemListeners: (() => void)[] = [];
const originalMatchMedia = globalThis.matchMedia;
const fakeMatchMedia = (query: string) => ({
    get matches() { return query.includes("dark") ? systemDark : false; },
    media: query,
    addEventListener: (_: string, fn: () => void) => { systemListeners.push(fn); },
    removeEventListener() {},
});
const setSystem = (dark: boolean) => { systemDark = dark; for (const fn of systemListeners) fn(); };
const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
    backend.reset();
    backend.handlers.set("plugin:autostart|is_enabled", () => false);
    localStorage.clear();
    delete document.documentElement.dataset.theme;
    windowCalls.length = 0;
    systemDark = true;
    systemListeners = [];
    (globalThis as any).matchMedia = fakeMatchMedia;
    (window as any).matchMedia = fakeMatchMedia;
});
afterEach(() => {
    cleanup();
    (globalThis as any).matchMedia = originalMatchMedia;
    (window as any).matchMedia = originalMatchMedia;
    window.location.hash = "";
});

test("a saved light or dark choice is read back; anything else follows the system", () => {
    expect(theme.storedAppearance()).toBe("system");
    localStorage.setItem(theme.APPEARANCE_KEY, "light");
    expect(theme.storedAppearance()).toBe("light");
    localStorage.setItem(theme.APPEARANCE_KEY, "sepia");
    expect(theme.storedAppearance()).toBe("system");
    expect(theme.resolveAppearance("system", false)).toBe("light");
    expect(theme.resolveAppearance("system", true)).toBe("dark");
    expect(theme.resolveAppearance("dark", false)).toBe("dark");
});

test("choosing Light themes the page and window and remembers it; Match system forgets it", async () => {
    theme.applyAppearance("light");
    await settle();
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(localStorage.getItem(theme.APPEARANCE_KEY)).toBe("light");
    expect(windowCalls).toContainEqual(["setTheme", "light"]);
    expect(windowCalls).toContainEqual(["setBackgroundColor", [246, 243, 236, 255]]);

    windowCalls.length = 0;
    theme.applyAppearance("system");
    await settle();
    expect(localStorage.getItem(theme.APPEARANCE_KEY)).toBeNull();
    expect(document.documentElement.dataset.theme).toBe("dark");
    // The native window follows the system again.
    expect(windowCalls).toContainEqual(["setTheme", null]);
    expect(windowCalls).toContainEqual(["setBackgroundColor", [0, 0, 0, 255]]);
});

test("Match system follows a system change; a fixed choice ignores it", () => {
    theme.initTheme();
    expect(document.documentElement.dataset.theme).toBe("dark");
    setSystem(false);
    expect(document.documentElement.dataset.theme).toBe("light");

    theme.applyAppearance("dark");
    setSystem(true);
    setSystem(false);
    expect(document.documentElement.dataset.theme).toBe("dark");
    theme.applyAppearance("system");
});

test("the Appearance radios apply and remember the choice", async () => {
    render(<AppTab closeBehavior="tray" setCloseBehavior={() => {}} soundVolume={0.5} soundMuted={false} setSoundVolume={() => {}} setSoundMuted={() => {}} />);
    expect((screen.getByTestId("appearance-system") as HTMLInputElement).checked).toBe(true);
    fireEvent.click(screen.getByTestId("appearance-dark"));
    expect((screen.getByTestId("appearance-dark") as HTMLInputElement).checked).toBe(true);
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(localStorage.getItem(theme.APPEARANCE_KEY)).toBe("dark");
    fireEvent.click(screen.getByTestId("appearance-light"));
    expect(document.documentElement.dataset.theme).toBe("light");
    fireEvent.click(screen.getByTestId("appearance-system"));
    expect(localStorage.getItem(theme.APPEARANCE_KEY)).toBeNull();
});

// index.html loads public/theme-init.js before React, so the window never
// flashes. A file, not an inline script, so the content security policy
// can forbid inline scripts.
const inlineScript = (() => {
    const root = join(import.meta.dir, "..", "..", "..");
    const html = readFileSync(join(root, "index.html"), "utf8");
    if (!html.includes('<script src="/theme-init.js"></script>')) throw new Error("index.html doesn't load theme-init.js");
    if (/<script>/.test(html)) throw new Error("index.html has an inline script; the CSP blocks it");
    return readFileSync(join(root, "public", "theme-init.js"), "utf8");
})();
const runInline = () => new Function(inlineScript)();

test("the pre-paint script agrees with theme.ts for every saved choice and system setting", () => {
    for (const saved of [null, "light", "dark", "junk"]) {
        for (const dark of [true, false]) {
            localStorage.clear();
            if (saved) localStorage.setItem(theme.APPEARANCE_KEY, saved);
            systemDark = dark;
            delete document.documentElement.dataset.theme;
            runInline();
            expect(document.documentElement.dataset.theme).toBe(theme.resolveAppearance(theme.storedAppearance(), dark));
        }
    }
});

test("the pre-paint script leaves the overlay window alone", () => {
    localStorage.setItem(theme.APPEARANCE_KEY, "light");
    window.location.hash = "#overlay";
    runInline();
    expect(document.documentElement.dataset.theme).toBeUndefined();
});

test("Your name is saved trimmed when the field is left or Enter is pressed", async () => {
    resetMyName("");
    render(<AppTab closeBehavior="tray" setCloseBehavior={() => {}} soundVolume={0.5} soundMuted={false} setSoundVolume={() => {}} setSoundMuted={() => {}} />);
    const input = screen.getByTestId("app-your-name") as HTMLInputElement;
    expect(input.placeholder).toBe("You");
    fireEvent.change(input, { target: { value: "  Ada Lovelace  " } });
    // Typing alone saves nothing.
    expect(backend.settings.your_name).toBeUndefined();
    fireEvent.blur(input);
    await waitFor(() => expect(backend.settings.your_name).toBe("Ada Lovelace"));
    expect(input.value).toBe("Ada Lovelace");

    fireEvent.change(input, { target: { value: "" } });
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.blur(input);
    await waitFor(() => expect(backend.settings.your_name).toBe(""));
    resetMyName("");
});
