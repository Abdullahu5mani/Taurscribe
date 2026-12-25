import { useCallback, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { log } from "../shared/log";
import { COHERE2_DEFAULT_MODEL, type EngineId } from "../shared/types/engine";

export interface ModelInfo {
    id: string;
    display_name: string;
    file_name: string;
    size_mb: number;
    has_coreml: boolean;
}

export interface GraniteModelInfo {
    id: string;
    display_name: string;
    model_type: string;
    size_mb: number;
}

/** A Cohere Transcribe model (list_cohere2_models). */
export interface Cohere2ModelInfo {
    id: string;
    display_name: string;
    size_mb: number;
    requires_gpu?: boolean;
}

export interface GraniteStatus {
    loaded: boolean;
    model_id: string | null;
    model_type: string | null;
    backend: string;
}

/**
 * The model to fall back to when an engine's selection is empty or confirmed
 * gone: the largest installed one, as the most accurate of the family (the
 * lists come smallest first, so the first entry would be the weakest, e.g.
 * Whisper tiny.en). Ties keep list order. Null when nothing is installed.
 */
export function bestInstalledModel(list: { id: string; size_mb?: number }[]): string | null {
    let best: { id: string; size_mb?: number } | null = null;
    for (const model of list) {
        if (!best || (model.size_mb ?? 0) > (best.size_mb ?? 0)) best = model;
    }
    return best?.id ?? null;
}

/**
 * An engine's model when its selection is empty. Cohere Transcribe prefers
 * its default (Nano) when that is downloaded, then any downloaded Cohere
 * model, and names the default when none is, so Settings shows what a
 * download would load. Every other engine takes its best installed model.
 */
export function fallbackModel(engine: EngineId, list: { id: string; size_mb?: number }[]): string | null {
    if (engine !== "cohere2") return bestInstalledModel(list);
    if (list.some(m => m.id === COHERE2_DEFAULT_MODEL)) return COHERE2_DEFAULT_MODEL;
    return list[0]?.id ?? COHERE2_DEFAULT_MODEL;
}

/**
 * Cohere's selection after a listing: kept, unless it is only the default
 * named as a placeholder (not downloaded) while another Cohere model is.
 * A real selection a listing briefly misses is kept, like every engine's.
 */
function nextCohere2Model(prev: string | null, list: { id: string }[]): string | null {
    if (prev === null) return fallbackModel("cohere2", list);
    if (prev === COHERE2_DEFAULT_MODEL && list.length > 0 && !list.some(m => m.id === prev)) return fallbackModel("cohere2", list);
    return prev;
}

/**
 * Manages the Whisper, Granite and Cohere Transcribe model lists and provides a refresh function.
 */
export function useModels(setHeaderStatus: (msg: string, dur?: number) => void) {
    const [models, setModels] = useState<ModelInfo[]>([]);
    const [currentModel, setCurrentModel] = useState<string | null>(null);
    const [graniteModels, setGraniteModels] = useState<GraniteModelInfo[]>([]);
    const [currentGraniteModel, setCurrentGraniteModel] = useState<string | null>(null);
    const [cohere2Models, setCohere2Models] = useState<Cohere2ModelInfo[]>([]);
    const [currentCohere2Model, setCurrentCohere2Model] = useState<string | null>(null);

    const refreshModels = useCallback(async (showToast = true) => {
        try {
            log.debug("[INFO] Refreshing model lists...");
            const [modelList, pModels, cModels] = await Promise.all([
                invoke<ModelInfo[]>("list_models"),
                invoke<GraniteModelInfo[]>("list_granite_models"),
                invoke<Cohere2ModelInfo[]>("list_cohere2_models").then(list => list ?? []),
            ]);

            setModels(modelList);
            setGraniteModels(pModels);
            setCohere2Models(cModels);

            // A listing that lacks the selected model doesn't change the
            // selection: a watcher or poll on an external drive can briefly
            // miss a file, and falling back here used to switch the user to
            // another model for good. Only an empty selection (first install,
            // or after deleting the selected model) is filled in.
            setCurrentModel(prev => prev ?? bestInstalledModel(modelList));
            setCurrentGraniteModel(prev => prev ?? bestInstalledModel(pModels));
            setCurrentCohere2Model(prev => nextCohere2Model(prev, cModels));

            if (showToast) {
                setHeaderStatus("Model list refreshed!");
            }
        } catch (e) {
            log.error("Failed to refresh models:", e);
        }
    }, [setHeaderStatus]);

    return {
        models,
        setModels,
        currentModel,
        setCurrentModel,
        graniteModels,
        setGraniteModels,
        currentGraniteModel,
        setCurrentGraniteModel,
        cohere2Models,
        setCohere2Models,
        currentCohere2Model,
        setCurrentCohere2Model,
        refreshModels,
    };
}
