import { useCallback, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { log } from "../utils/log";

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

export interface Qwen3ModelInfo {
    id: string;
    display_name: string;
    size_mb: number;
    requires_gpu?: boolean;
}

/** A Parakeet model (list_parakeet_models). */
export type ParakeetModelInfo = Qwen3ModelInfo;

export interface GraniteStatus {
    loaded: boolean;
    model_id: string | null;
    model_type: string | null;
    backend: string;
}

/**
 * Manages the Whisper, Granite, Qwen3 and Parakeet model lists and provides a refresh function.
 */
export function useModels(setHeaderStatus: (msg: string, dur?: number) => void) {
    const [models, setModels] = useState<ModelInfo[]>([]);
    const [currentModel, setCurrentModel] = useState<string | null>(null);
    const [graniteModels, setGraniteModels] = useState<GraniteModelInfo[]>([]);
    const [currentGraniteModel, setCurrentGraniteModel] = useState<string | null>(null);
    const [qwen3Models, setQwen3Models] = useState<Qwen3ModelInfo[]>([]);
    const [currentQwen3Model, setCurrentQwen3Model] = useState<string | null>(null);
    const [parakeetModels, setParakeetModels] = useState<ParakeetModelInfo[]>([]);
    const [currentParakeetModel, setCurrentParakeetModel] = useState<string | null>(null);

    const refreshModels = useCallback(async (showToast = true) => {
        try {
            log.debug("[INFO] Refreshing model lists...");
            const [modelList, pModels, qModels, parakeetList] = await Promise.all([
                invoke<ModelInfo[]>("list_models"),
                invoke<GraniteModelInfo[]>("list_granite_models"),
                invoke<Qwen3ModelInfo[]>("list_qwen3_models"),
                invoke<ParakeetModelInfo[]>("list_parakeet_models").then(list => list ?? [], () => []),
            ]);

            setModels(modelList);
            setGraniteModels(pModels);
            setQwen3Models(qModels);
            setParakeetModels(parakeetList);

            setCurrentModel(prev => {
                if (modelList.length === 0) return null;
                if (prev && modelList.some(model => model.id === prev)) return prev;
                return modelList[0].id;
            });
            setCurrentGraniteModel(prev => {
                if (pModels.length === 0) return null;
                if (prev && pModels.some(model => model.id === prev)) return prev;
                return pModels[0].id;
            });
            setCurrentQwen3Model(prev => {
                if (qModels.length === 0) return null;
                if (prev && qModels.some(model => model.id === prev)) return prev;
                return qModels[0].id;
            });
            setCurrentParakeetModel(prev => {
                if (parakeetList.length === 0) return null;
                if (prev && parakeetList.some(model => model.id === prev)) return prev;
                return parakeetList[0].id;
            });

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
        qwen3Models,
        setQwen3Models,
        currentQwen3Model,
        setCurrentQwen3Model,
        parakeetModels,
        setParakeetModels,
        currentParakeetModel,
        setCurrentParakeetModel,
        refreshModels,
    };
}
