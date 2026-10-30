import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";

export type DualLevels = { mic: number; system: number };
const SILENT: DualLevels = { mic: 0, system: 0 };

/**
 * Microphone and call levels of a meeting recording, from the 20 Hz
 * `dual-audio-levels` event. Only the meters that show them call this, so
 * those small components re-render with the levels, not the whole app.
 * While `active` is false (no call being recorded) it listens to nothing and
 * reports silence, so late events after Stop cannot move a meter.
 */
export function useDualLevels(active: boolean): DualLevels {
    const [levels, setLevels] = useState<DualLevels>(SILENT);
    useEffect(() => {
        if (!active) {
            setLevels(SILENT);
            return;
        }
        let disposed = false;
        const unlisten = listen<DualLevels>(EVENTS.dualAudioLevels, (event) => {
            if (!disposed) setLevels(event.payload);
        });
        return () => {
            disposed = true;
            void unlisten.then((stop) => stop()).catch(() => {});
        };
    }, [active]);
    return active ? levels : SILENT;
}
