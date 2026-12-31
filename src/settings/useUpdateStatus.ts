import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

/** `crate::updater::UpdateStatus`, tagged by `state`. */
export type UpdateStatus =
    | { state: "idle" }
    | { state: "checking" }
    | { state: "up_to_date"; checked_at: number }
    | { state: "available"; version: string; notes: string | null }
    | { state: "downloading"; version: string; percent: number | null }
    | { state: "ready"; version: string; notes: string | null; installs_on_quit: boolean }
    | { state: "error"; message: string }
    | { state: "unsupported" };

/** The updater's state, kept current from its events. */
export function useUpdateStatus(): UpdateStatus {
    const [status, setStatus] = useState<UpdateStatus>({ state: "idle" });
    useEffect(() => {
        let alive = true;
        // An event is newer than the snapshot asked for at mount: a late reply must not undo it.
        let receivedEvent = false;
        invoke<UpdateStatus>("get_update_status")
            .then(s => { if (alive && !receivedEvent && s?.state) setStatus(s); })
            .catch(() => {});
        const unlisten = listen<UpdateStatus>(EVENTS.updateStatus, e => {
            if (!alive || !e.payload?.state) return;
            receivedEvent = true;
            setStatus(e.payload);
        });
        return () => { alive = false; unlisten.then(fn => fn()); };
    }, []);
    return status;
}

export const checkForUpdate = () => invoke<UpdateStatus>("check_for_update");
export const installUpdate = () => invoke<void>("install_update");
