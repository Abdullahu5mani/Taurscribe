import { useSyncExternalStore } from "react";
import type { EngineId } from "../shared/types/engine";

/**
 * The speech model loading right now that a dictation may start during: the
 * backend lets a recording for the same engine and model share the load
 * (`AudioState::join_model_load`), so capture starts at once and the live
 * transcription waits for the model. Set by the launch load.
 */
export type InFlightLoad = { engine: EngineId; modelId: string };

let current: InFlightLoad | null = null;
const listeners = new Set<() => void>();

export function setInFlightLoad(load: InFlightLoad | null) {
    if (current === load) return;
    current = load;
    for (const listener of listeners) listener();
}

export function inFlightLoad(): InFlightLoad | null {
    return current;
}

const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
};

/** `inFlightLoad()` as React state. */
export function useInFlightLoad(): InFlightLoad | null {
    return useSyncExternalStore(subscribe, inFlightLoad, inFlightLoad);
}

/**
 * Whether a dictation on `engine` may start while a model is loading. A load
 * of another engine (or one this doesn't know about) still refuses it; the
 * backend checks the model itself and says so if it differs.
 */
export function mayStartDuringLoad(load: InFlightLoad | null, engine: EngineId): boolean {
    return load !== null && load.engine === engine;
}
