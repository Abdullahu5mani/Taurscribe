import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../../events";
import { createSubscribers } from "../../utils/subscribe";

/**
 * Work that goes on after its screen is left (a backup, a folder move, setting
 * up syncing). Its state lives here, so the screen shows it again when it is
 * back. How it ended is kept until a screen that showed it is left.
 */
export function createTask<T extends object>(initial: T, running: (state: T) => boolean) {
    let state = initial;
    let watchers = 0;
    const changed = createSubscribers<T>();
    return {
        get: () => state,
        set(patch: Partial<T>) {
            state = { ...state, ...patch };
            changed.notify(state);
        },
        watch(listener: (state: T) => void) {
            const stop = changed.subscribe(listener);
            watchers += 1;
            listener(state);
            return () => {
                stop();
                watchers -= 1;
                // Later, so a screen that remounts at once (StrictMode) still finds it.
                queueMicrotask(() => { if (!watchers && !running(state)) state = initial; });
            };
        },
    };
}

type Task<T extends object> = ReturnType<typeof createTask<T>>;

/** A task's current state, kept up to date while the screen is shown. */
export function useTask<T extends object>(task: Task<T>): T {
    const [state, setState] = useState(task.get);
    useEffect(() => task.watch(setState), [task]);
    return state;
}

export type StorageArea = "models" | "recordings";

/** One folder as `get_storage_locations` reports it (storage.rs). */
export interface AreaInfo {
    area: StorageArea;
    path: string;
    default_path: string;
    is_custom: boolean;
    is_other_drive: boolean;
    is_removable: boolean;
    available: boolean;
    used_bytes: number;
    free_bytes: number | null;
    drive_name: string | null;
}

interface FolderChange {
    running: boolean;
    progress: { done: number; total: number } | null;
    error: string | null;
    /** Goes up when a change ends, for screens to read the folders again. */
    finished: number;
}

const unchanged: FolderChange = { running: false, progress: null, error: null, finished: 0 };

export const folderChanges: Record<StorageArea, Task<FolderChange>> = {
    models: createTask(unchanged, s => s.running),
    recordings: createTask(unchanged, s => s.running),
};

/** Moves an area to another folder, with its files when asked. Resolves to the
 *  area as it is now, or null when it wasn't changed. */
export async function changeStorageFolder(area: StorageArea, path: string | null, moveFiles: boolean, totalBytes: number): Promise<AreaInfo | null> {
    const task = folderChanges[area];
    if (task.get().running) return null;
    task.set({ running: true, progress: moveFiles ? { done: 0, total: totalBytes } : null, error: null });
    let stop: (() => void) | undefined;
    try {
        stop = await listen<{ area: StorageArea; done_bytes: number; total_bytes: number }>(EVENTS.storageMoveProgress, e => {
            if (e.payload.area === area) task.set({ progress: { done: e.payload.done_bytes, total: e.payload.total_bytes } });
        }).catch(() => undefined);
        return await invoke<AreaInfo>("set_storage_location", { area, path, moveFiles });
    } catch (e) {
        task.set({ error: String(e) });
        return null;
    } finally {
        stop?.();
        task.set({ running: false, progress: null, finished: task.get().finished + 1 });
    }
}
