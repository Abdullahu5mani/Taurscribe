import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

/** A computer sharing the sync folder (meeting_sync_devices.rs). */
export interface SyncDevice { id: string; name: string; platform: string }

interface DeviceState {
    /** Syncing is on: only then is "which computer" worth showing. */
    enabled: boolean;
    myId: string;
    devices: SyncDevice[];
}

let state: DeviceState = { enabled: false, myId: "", devices: [] };
const listeners = new Set<() => void>();
let started = false;

function set(status: { folder: string | null; device_id?: string; devices?: SyncDevice[] } | null) {
    if (!status) return;
    state = { enabled: !!status.folder, myId: status.device_id ?? "", devices: status.devices ?? [] };
    listeners.forEach(l => l());
}

function start() {
    if (started) return;
    started = true;
    invoke<Parameters<typeof set>[0]>("get_meeting_sync").then(set).catch(() => {});
    listen<Parameters<typeof set>[0]>(EVENTS.meetingSyncStatus, e => set(e.payload)).catch(() => {});
}

/** For tests: start over. */
export function resetSyncDevices() { state = { enabled: false, myId: "", devices: [] }; started = false; listeners.clear(); }
/** Lets the settings card share what it already loaded. */
export function updateSyncDevices(status: Parameters<typeof set>[0]) { set(status); }

export function useSyncDevices(): DeviceState {
    start();
    const [value, setValue] = useState(state);
    useEffect(() => {
        const update = () => setValue(state);
        listeners.add(update);
        update();
        return () => { listeners.delete(update); };
    }, []);
    return value;
}

/** Where an item was made: null while syncing is off (everything is from here). */
export function originOf(origin: string | null | undefined, s: DeviceState): { name: string; platform: string; here: boolean } | null {
    if (!s.enabled) return null;
    const id = origin || s.myId;
    const here = !origin || origin === s.myId;
    const device = s.devices.find(d => d.id === id);
    return { name: device?.name ?? (here ? "This computer" : "Another computer"), platform: device?.platform ?? "", here };
}
