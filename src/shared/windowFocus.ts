import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

/** Whether Taurscribe's own window has keyboard focus (false where there is no DOM). */
export const windowHasFocus = (): boolean =>
    typeof document !== "undefined" && typeof document.hasFocus === "function" && document.hasFocus();

/**
 * Calls `onLeft` when the user leaves the window: it loses focus (another app),
 * is minimised, or is hidden to the tray. Returns the unsubscribe.
 */
export function onWindowLeft(onLeft: () => void): () => void {
    const onVisibility = () => { if (document.visibilityState === "hidden") onLeft(); };
    window.addEventListener("blur", onLeft);
    document.addEventListener("visibilitychange", onVisibility);
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listen(EVENTS.windowHidden, onLeft)
        .then((fn) => { if (disposed) fn(); else unlisten = fn; })
        .catch(() => {});
    return () => {
        disposed = true;
        window.removeEventListener("blur", onLeft);
        document.removeEventListener("visibilitychange", onVisibility);
        unlisten?.();
    };
}
