import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { deviceColor, type DeviceColor } from "./deviceColors";
import { createSubscribers } from "../shared/subscribe";

/** A computer sharing the sync folder (meeting_sync_devices.rs). */
export interface SyncDevice { id: string; name: string; platform: string; color?: string | null }

interface DeviceState {
    /** Syncing is on: only then is "which computer" worth showing. */
    enabled: boolean;
    myId: string;
    devices: SyncDevice[];
}

let state: DeviceState = { enabled: false, myId: "", devices: [] };

/** What the latest sync pass changed here, so lists can show it arriving. */
export interface SyncArrival { at: number; meetingIds: Set<number>; dictations: boolean }
let arrival: SyncArrival | null = null;
const arrivalListeners = createSubscribers<undefined>();
/** How long rows that came from a pass are shown as arrivals. */
export const ARRIVAL_MS = 6000;

/** A pass changed things here (`meetings-synced`, sent before the lists reload). */
export function noteArrival(r: { changed_ids?: number[]; changed_dictations?: boolean; dictations_received?: number } | null | undefined) {
    if (!r) return;
    const meetingIds = new Set(r.changed_ids ?? []);
    const dictations = !!r.changed_dictations && (r.dictations_received ?? 0) > 0;
    if (!meetingIds.size && !dictations) return;
    arrival = { at: Date.now(), meetingIds, dictations };
    arrivalListeners.notify(undefined);
}
const listeners = createSubscribers<undefined>();
let started = false;
let generation = 0;
let unlisteners: (() => void)[] = [];

function set(status: { folder: string | null; device_id?: string; devices?: SyncDevice[] } | null) {
    if (!status) return;
    state = { enabled: !!status.folder, myId: status.device_id ?? "", devices: status.devices ?? [] };
    listeners.notify(undefined);
}

function start() {
    if (started) return;
    started = true;
    const gen = generation;
    const track = (registration: Promise<() => void>) => {
        registration.then(unlisten => {
            if (gen === generation) unlisteners.push(unlisten);
            else unlisten();
        }).catch(() => {});
    };
    invoke<Parameters<typeof set>[0]>("get_meeting_sync").then(status => {
        if (gen === generation) set(status);
    }).catch(() => {});
    track(listen<Parameters<typeof set>[0]>(EVENTS.meetingSyncStatus, e => { if (gen === generation) set(e.payload); }));
    track(listen<Parameters<typeof noteArrival>[0]>(EVENTS.meetingsSynced, e => { if (gen === generation) noteArrival(e.payload); }));
}

/** For tests: start over. */
export function resetSyncDevices() {
    generation++;
    const prev = unlisteners;
    unlisteners = [];
    for (const unlisten of prev) unlisten();
    state = { enabled: false, myId: "", devices: [] };
    started = false;
    listeners.clear();
    arrival = null;
    arrivalListeners.clear();
}

/** The latest pass's changes while they're fresh, else null. */
export function useSyncArrival(): SyncArrival | null {
    start();
    const fresh = () => (arrival && Date.now() - arrival.at < ARRIVAL_MS ? arrival : null);
    const [value, setValue] = useState(fresh);
    useEffect(() => {
        let timer: ReturnType<typeof setTimeout> | undefined;
        const update = () => {
            setValue(fresh());
            clearTimeout(timer);
            if (arrival) timer = setTimeout(() => setValue(fresh()), Math.max(0, ARRIVAL_MS - (Date.now() - arrival.at)) + 20);
        };
        const unsubscribe = arrivalListeners.subscribe(update);
        update();
        return () => { unsubscribe(); clearTimeout(timer); };
    }, []);
    return value;
}
/** Lets the settings card share what it already loaded. */
export function updateSyncDevices(status: Parameters<typeof set>[0]) { set(status); }

export function useSyncDevices(): DeviceState {
    start();
    const [value, setValue] = useState(state);
    useEffect(() => {
        const update = () => setValue(state);
        const unsubscribe = listeners.subscribe(update);
        update();
        return unsubscribe;
    }, []);
    return value;
}

/** Where an item was made: null while syncing is off (everything is from here). */
export function originOf(origin: string | null | undefined, s: DeviceState): { name: string; platform: string; here: boolean; color: DeviceColor } | null {
    if (!s.enabled) return null;
    const id = origin || s.myId;
    const here = !origin || origin === s.myId;
    const device = s.devices.find(d => d.id === id);
    return { name: device?.name ?? (here ? "This computer" : "Another computer"), platform: device?.platform ?? "", here, color: deviceColor(device ?? { id }) };
}
