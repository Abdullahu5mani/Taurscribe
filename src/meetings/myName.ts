import { useEffect, useState } from "react";
import { settingsStore } from "../settings/store";
import { createSubscribers } from "../shared/subscribe";

/**
 * "Your name" (Settings › General): shown instead of "You" for your side of
 * calls, your voice in in-person meetings and action items assigned to you.
 * Meetings still store "You", so the swap is display-only and applies to
 * every meeting, old and new. Empty keeps "You".
 */
export const MY_NAME_KEY = "your_name";
const CACHE_KEY = "taurscribe.your-name";

let name = (() => { try { return localStorage.getItem(CACHE_KEY) ?? ""; } catch { return ""; } })();
const listeners = createSubscribers<undefined>();
let loaded = false;

function publish(next: string) {
    name = next.trim();
    try { if (name) localStorage.setItem(CACHE_KEY, name); else localStorage.removeItem(CACHE_KEY); } catch { /* cache only */ }
    listeners.notify(undefined);
}

function load() {
    if (loaded) return;
    loaded = true;
    settingsStore().then(s => s.get<string>(MY_NAME_KEY)).then(v => { if (typeof v === "string" && v.trim() !== name) publish(v); }).catch(() => {});
}

export async function setMyName(next: string) {
    publish(next);
    const store = await settingsStore();
    await store.set(MY_NAME_KEY, next.trim());
    await store.save();
}

export function useMyName(): string {
    load();
    const [value, setValue] = useState(name);
    useEffect(() => {
        const update = () => setValue(name);
        const unsubscribe = listeners.subscribe(update);
        update();
        return unsubscribe;
    }, []);
    return value;
}

export const isYouName = (speaker?: string | null) => (speaker ?? "").trim().toLowerCase() === "you";

/** The name to show for a speaker or assignee: yours in place of "You". */
export function shownName(speaker: string, myName: string): string {
    return myName && isYouName(speaker) ? myName : speaker;
}

/** For tests. */
export function resetMyName(value = "") { name = value; loaded = true; listeners.notify(undefined); }
