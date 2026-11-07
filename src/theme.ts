/**
 * Light (paper) or dark (ink) theme: the system's appearance unless the user
 * picked one in Settings › General › Window. Applied as `data-theme` on
 * <html>, which App.css keys its colours on, and to the native window so the
 * title bar and menus match. Remembered per computer in localStorage, which
 * index.html also reads before the first paint so the window never flashes
 * the wrong theme.
 */
export type Appearance = "system" | "light" | "dark";
export const APPEARANCE_KEY = "taurscribe.appearance";

const darkQuery = () => (typeof window !== "undefined" && window.matchMedia ? window.matchMedia("(prefers-color-scheme: dark)") : null);

export function storedAppearance(): Appearance {
    try {
        const value = localStorage.getItem(APPEARANCE_KEY);
        if (value === "light" || value === "dark") return value;
    } catch { /* storage unavailable: follow the system */ }
    return "system";
}

export function resolveAppearance(appearance: Appearance, systemDark = darkQuery()?.matches ?? true): "light" | "dark" {
    return appearance === "system" ? (systemDark ? "dark" : "light") : appearance;
}

async function syncWindow(appearance: Appearance, theme: "light" | "dark") {
    try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        const win = getCurrentWindow();
        await win.setTheme(appearance === "system" ? null : appearance);
        await win.setBackgroundColor?.(theme === "light" ? [246, 243, 236, 255] : [0, 0, 0, 255]);
    } catch { /* not in Tauri (preview) or an older runtime */ }
}

let current: Appearance = "system";

export function applyAppearance(appearance: Appearance) {
    current = appearance;
    try {
        if (appearance === "system") localStorage.removeItem(APPEARANCE_KEY);
        else localStorage.setItem(APPEARANCE_KEY, appearance);
    } catch { /* remembered for this session only */ }
    const theme = resolveAppearance(appearance);
    document.documentElement.dataset.theme = theme;
    void syncWindow(appearance, theme);
}

/** Applies the saved choice and follows the system while it's "system". */
export function initTheme() {
    applyAppearance(storedAppearance());
    darkQuery()?.addEventListener?.("change", () => {
        if (current === "system") applyAppearance("system");
    });
}
