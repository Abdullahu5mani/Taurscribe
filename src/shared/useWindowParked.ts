import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

/** How long the window stays hidden before its views are taken down. */
export const PARK_AFTER_MS = 60_000;

// Work a view owns that unmounting would cancel or lose (a Taurscribe Actions request,
// a clip render, a file transcript not yet saved). Views register it with
// useHoldViews; while any is held the views stay mounted.
let viewHolds = 0;
const holdListeners = new Set<() => void>();

/** Keeps the views mounted while `active` (see useWindowParked). */
export function useHoldViews(active: boolean): void {
    useEffect(() => {
        if (!active) return;
        viewHolds += 1;
        holdListeners.forEach(fn => fn());
        return () => {
            viewHolds -= 1;
            holdListeners.forEach(fn => fn());
        };
    }, [active]);
}

/**
 * True while the main window has been hidden for a while (closed to the tray,
 * or minimised) and nothing is running that its views own. App then renders
 * only what must keep working in the background (the meeting banner, which
 * runs the auto-record countdown), so the web process can give back the
 * memory the feed, the meetings and files views and Settings were holding.
 * Everything comes back as soon as the window is shown again.
 *
 * `busy` keeps the views mounted: a recording, a file or meeting import, or a
 * transcript still being processed. Views add their own via useHoldViews.
 */
export function useWindowParked(busy: boolean, delayMs: number = PARK_AFTER_MS): boolean {
    const [hidden, setHidden] = useState(
        () => typeof document !== "undefined" && document.visibilityState === "hidden",
    );
    const [hiddenLong, setHiddenLong] = useState(false);
    const [held, setHeld] = useState(() => viewHolds > 0);
    useEffect(() => {
        const update = () => setHeld(viewHolds > 0);
        holdListeners.add(update);
        update();
        return () => { holdListeners.delete(update); };
    }, []);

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

    return hiddenLong && !busy && !held;
}
