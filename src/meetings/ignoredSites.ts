import { invoke } from "@tauri-apps/api/core";
import { settingsStore } from "../settings/store";
import { MEETING_KEYS } from "../settings/types";
import { createSubscribers } from "../shared/subscribe";

/**
 * Websites whose microphone use is never a call. Dictating into ChatGPT holds
 * the browser's mic just like a call on an unknown site, so the user ignores
 * such a site from the call banner, the tray or a saved meeting's menu.
 * Saved in settings.json; the backend (meeting_ignore.rs) filters detection.
 */

/**
 * The site of a web address: its host, lowercase, without `www.` or a port.
 * Null for anything but http(s). Mirrors `site_of` in meeting_ignore.rs.
 */
export function siteOf(url: string | null | undefined): string | null {
    const lower = (url ?? "").trim().toLowerCase();
    const match = /^https?:\/\/([^/?#]*)/.exec(lower);
    if (!match) return null;
    let host = match[1].split("@").pop() ?? "";
    host = host.replace(/:\d*$/, "").replace(/\.+$/, "");
    if (host.startsWith("www.")) host = host.slice(4);
    if (!host || !/^[a-z0-9.-]+$/.test(host) || host.startsWith(".") || host.includes("..")) return null;
    return host;
}

/** Platforms a call is given when the detector doesn't know the site. */
const GENERIC = new Set(["browser", "other", "unknown", ""]);

/**
 * The site a call or meeting can be ignored by: only a web page the detector
 * didn't recognise as a call service (Meet, Teams, Zoom… stay calls).
 */
export function ignorableSite(meeting: { url?: string | null; platform?: string | null } | null | undefined): string | null {
    if (!meeting || !GENERIC.has((meeting.platform ?? "").toLowerCase())) return null;
    return siteOf(meeting.url);
}

/** Whether `url` is on one of `sites` or a subdomain of one. */
export function isOnSite(sites: readonly string[], url: string | null | undefined): boolean {
    const host = siteOf(url);
    return !!host && sites.some(site => host === site || host.endsWith(`.${site}`));
}

const listeners = createSubscribers<string[]>();

/** Hear about changes to the ignored sites; returns the unsubscribe function. */
export function onIgnoredSitesChange(listener: (sites: string[]) => void) {
    return listeners.subscribe(listener);
}

/** The ignored sites as saved. */
export async function loadIgnoredSites(): Promise<string[]> {
    const store = await settingsStore();
    const saved = await store.get<unknown>(MEETING_KEYS.ignoredSites);
    return Array.isArray(saved) ? saved.filter((s): s is string => typeof s === "string") : [];
}

/** Saves the ignored sites and applies them (a call on one ends at once). */
export async function saveIgnoredSites(sites: string[]): Promise<string[]> {
    const local = [...new Set(sites.map(site => siteOf(site.includes("://") ? site : `https://${site}`)).filter((s): s is string => !!s))];
    const applied = await invoke<unknown>("set_ignored_meeting_sites", { sites: local });
    // The backend's own cleanup when it answers with the list (an older build may not).
    const clean = Array.isArray(applied) ? applied.filter((s): s is string => typeof s === "string") : local;
    const store = await settingsStore();
    await store.set(MEETING_KEYS.ignoredSites, clean);
    await store.save();
    listeners.notify(clean);
    return clean;
}

/** Never treat this site's mic use as a call again. */
export async function ignoreSite(site: string): Promise<string[]> {
    const sites = await loadIgnoredSites();
    return saveIgnoredSites(sites.includes(site) ? sites : [...sites, site]);
}

/** Detect calls on this site again. */
export async function unignoreSite(site: string): Promise<string[]> {
    return saveIgnoredSites((await loadIgnoredSites()).filter(s => s !== site));
}
