import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { advanceWaveform } from "../utils/waveform";
import { EVENTS } from "../events";

/** The backend emits normalized microphone energy, not raw RMS. */
export function useAudioWaveform(active: boolean, count = 21) {
    const [levels, setLevels] = useState<number[]>(() => Array(count).fill(0));
    useEffect(() => {
        let disposed = false;
        let unlisten: (() => void) | undefined;
        let sample = 0, receivedAt = 0;
        setLevels(Array(count).fill(0));
        if (!active) return;
        void listen<number>(EVENTS.audioLevel, ({ payload }) => {
            if (disposed) return;
            sample = payload;
            receivedAt = Date.now();
        }).then(off => { if (disposed) off(); else unlisten = off; });
        const timer = window.setInterval(() => {
            // A disconnected device must not leave the last loud sample on screen.
            const value = Date.now() - receivedAt < 150 ? sample : 0;
            setLevels(previous => advanceWaveform(previous, value));
        }, 50);
        return () => { disposed = true; unlisten?.(); window.clearInterval(timer); };
    }, [active, count]);
    return levels;
}
