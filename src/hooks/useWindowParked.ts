import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

/** How long the window stays hidden before its views are taken down. */
export const PARK_AFTER_MS = 60_000;

/**
 * True while the main window has been hidden for a while (closed to the tray,
 * or minimised) and nothing is running that its views own. App then renders
 * only what must keep working in the background (the meeting banner, which
 * runs the auto-record countdown), so the web process can give back the
 * memory the feed, the meetings and files views and Settings were holding.
 * Everything comes back as soon as the window is shown again.
 *
 * `busy` keeps the views mounted: a recording, a file or meeting import, or a
 * transcript still being processed.
 */
export function useWindowParked(busy: boolean, delayMs: number = PARK_AFTER_MS): boolean {
    const [hidden, setHidden] = useState(
        () => typeof document !== "undefined" && document.visibilityState === "hidden",
    );
    const [hiddenLong, setHiddenLong] = useState(false);

    useEffect(() => {
        let disposed = false;
        const hide = () => { if (!disposed) setHidden(true); };
        const show = () => { if (!disposed) setHidden(false); };
        const onVisibility = () => { if (document.visibilityState === "visible") show(); else hide(); };
        document.addEventListener("visibilitychange", onVisibility);
        window.addEventListener("focus", show);
        const unlisteners = [listen(EVENTS.windowHidden, hide), listen(EVENTS.windowRestored, show)];
        return () => {
            disposed = true;
            document.removeEventListener("visibilitychange", onVisibility);
            window.removeEventListener("focus", show);
            for (const u of unlisteners) void u.then((fn) => fn()).catch(() => {});
        };
    }, []);

    useEffect(() => {
        if (!hidden) { setHiddenLong(false); return; }
        const timer = setTimeout(() => setHiddenLong(true), delayMs);
        return () => clearTimeout(timer);
    }, [hidden, delayMs]);

    return hiddenLong && !busy;
}
