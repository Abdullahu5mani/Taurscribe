import type { TrayState } from "../shared/tray";
import { useState, useRef, startTransition } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Store } from "@tauri-apps/plugin-store";
import type { ModelInfo, GraniteModelInfo, Cohere2ModelInfo } from "./useModels";
import type { DownloadProgress } from "../shared/types/catalog";
import type { EngineSelectionState, SessionNotice } from "../shared/types/session";
import { STATUS_COMMAND, type EngineId, type EngineStatus } from "../shared/types/engine";
import { loadEngineModel } from "./engineLoader";
import { ENGINES } from "./engines";
import { bestInstalledModel } from "./useModels";
import { log } from "../shared/log";

export type ASREngine = EngineId;

const FILE_WAIT_TIMEOUT_MS = 60_000;
const FILE_WAIT_POLL_MS = 150;

// Download statuses during which a model's files are still being fetched,
// checked or removed, so it can't be loaded yet. "finalizing" is left out: the
// download is complete and its completion handler is the one loading it.
const DOWNLOAD_BUSY = new Set(["starting", "downloading", "copying", "extracting", "verifying", "cancelling", "deleting"]);
/**
 * Whether a load of `prefix`'s engine has to wait for a download. A named
 * model (a finished download, a pick from the installed list) is complete, so
 * it never waits: the progress map can still show its last "downloading" tick
 * until the next render, and another model of the family may still be
 * downloading. A load of whatever is selected waits while any is busy.
 */
function engineDownloadBusy(progress: Record<string, DownloadProgress>, prefix: string, named?: string): boolean {
    if (named) return false;
    return Object.entries(progress).some(([id, p]) => id.startsWith(prefix) && DOWNLOAD_BUSY.has(p?.status));
}

interface UseEngineSwitchParams {
    models: ModelInfo[];
    graniteModels: GraniteModelInfo[];
    cohere2Models: Cohere2ModelInfo[];
    currentModel: string | null;
    currentGraniteModel: string | null;
    currentCohere2Model: string | null;
    setCurrentModel: (id: string) => void;
    setCurrentGraniteModel: (id: string) => void;
    setCurrentCohere2Model: (id: string) => void;
    setBackendInfo: (info: string) => void;
    storeRef: React.RefObject<Store | null>;
    setHeaderStatus: (msg: string, dur?: number, isProcessing?: boolean) => void;
    setTrayState: (state: TrayState) => Promise<void>;
    asrBackend: "gpu" | "cpu";
    setAsrBackend: (backend: "gpu" | "cpu") => void;
    computeDevice?: string;
    setComputeDevice?: (id: string) => Promise<void>;
    isRecordingRef: React.RefObject<boolean>;
    /** True while a file in Files is being transcribed. */
    isFileTranscribingRef?: React.RefObject<boolean>;
    /** Maximum wait (ms) for an in-flight file transcription before failing a switch. */
    fileWaitTimeoutMs?: number;
    downloadProgressRef: React.RefObject<Record<string, DownloadProgress>>;
    setSessionPhase?: (phase: "idle" | "loading_model" | "recording" | "paused" | "processing" | "success" | "warning" | "error") => void;
    setSessionNotice?: (notice: SessionNotice | null) => void;
}

type ListedModel = { id: string; display_name?: string };

/**
 * Manages the active ASR engine (Whisper / Granite / Cohere Transcribe),
 * loading state, and engine-switch handlers.
 */
export function useEngineSwitch({
    models,
    graniteModels,
    cohere2Models,
    currentModel,
    currentGraniteModel,
    currentCohere2Model,
    setCurrentModel,
    setCurrentGraniteModel,
    setCurrentCohere2Model,
    setBackendInfo,
    storeRef,
    setHeaderStatus,
    setTrayState,
    asrBackend,
    setAsrBackend,
    computeDevice = "auto",
    setComputeDevice,
    isRecordingRef,
    isFileTranscribingRef,
    fileWaitTimeoutMs = FILE_WAIT_TIMEOUT_MS,
    downloadProgressRef,
    setSessionPhase,
    setSessionNotice,
}: UseEngineSwitchParams) {
    const [activeEngine, setActiveEngine] = useState<ASREngine>("whisper");
    const [loadedEngine, setLoadedEngine] = useState<ASREngine | null>(null);
    const [isLoading, setIsLoading] = useState(false);
    const [loadingMessage, setLoadingMessage] = useState("");
    const [loadingTargetEngine, setLoadingTargetEngine] = useState<ASREngine | null>(null);
    const [transferLineFadingOut, setTransferLineFadingOut] = useState(false);

    // Ref prevents double-switch when state updates are async
    const isLoadingRef = useRef(false);
    const activeEngineRef = useRef(activeEngine);

    const lists: Record<EngineId, ListedModel[]> = {
        whisper: models,
        granite: graniteModels,
        cohere2: cohere2Models,
    };
    const selected: Record<EngineId, string | null> = {
        whisper: currentModel,
        granite: currentGraniteModel,
        cohere2: currentCohere2Model,
    };
    const selectModel: Record<EngineId, (id: string) => void> = {
        whisper: setCurrentModel,
        granite: setCurrentGraniteModel,
        cohere2: setCurrentCohere2Model,
    };
    const modelName = (engine: EngineId, id: string) => lists[engine].find(m => m.id === id)?.display_name || id;

    const reloadReady = (engine: EngineId) => {
        const id = selected[engine];
        const count = lists[engine].length;
        const when = ENGINES[engine].reloadWhen;
        if (when === "selected") return !!id;
        if (when === "selected-or-list") return !!(id || count > 0);
        return count > 0;
    };
    const reloadModelId = (engine: EngineId) => {
        const id = selected[engine];
        if (ENGINES[engine].reloadWhen === "selected") return id ?? "";
        return id || lists[engine][0]?.id || "";
    };

    // ── Loading lifecycle wrapper ─────────────────────────────────────────
    // Handles the identical boilerplate that surrounded every engine-load:
    //   set loading flags → set tray → run fn → clear flags → set tray ready
    // Each handler only provides the unique message + async work (fn).
    const withEngineLoad = async (
        engine: ASREngine,
        message: string,
        fn: () => Promise<void>
    ): Promise<void> => {
        // Async status/device preflights can outlive the handler's initial check.
        if (isLoadingRef.current || isRecordingRef.current) return;
        isLoadingRef.current = true;
        // Non-urgent UI: keep clicks/scroll responsive while the heavy invoke runs.
        startTransition(() => {
            setIsLoading(true);
            setLoadingTargetEngine(engine);
            setLoadingMessage(message);
        });
        setSessionPhase?.("loading_model");
        // Do not clear loadedEngine here — avoids flashing every engine to "unloaded"
        // during a switch; handlers update loadedEngine on success.
        setHeaderStatus(message, 60_000);

        let loadStarted = false;
        // A recording that started during the wait owns the tray and status.
        let recordingStarted = false;
        try {
            // A file being transcribed holds its model until it finishes. The
            // switch waits for it, and the loading state (set at once, not in
            // a transition) keeps Files from starting the next file meanwhile:
            // that file then runs on the new model.
            if (isFileTranscribingRef?.current) {
                setIsLoading(true);
                setLoadingMessage("Switching after the current file…");
                setHeaderStatus("Switching models after the current file finishes…", fileWaitTimeoutMs, true);
                const deadline = Date.now() + fileWaitTimeoutMs;
                while (isFileTranscribingRef.current) {
                    const remaining = deadline - Date.now();
                    if (remaining <= 0) {
                        throw new Error("Timed out waiting for file transcription to finish");
                    }
                    await new Promise((resolve) => setTimeout(resolve, Math.min(FILE_WAIT_POLL_MS, remaining)));
                }
                // Recording started while it waited: loading now would swap the
                // model under that recording.
                if (isRecordingRef.current) { recordingStarted = true; return; }
                setLoadingMessage(message);
                setHeaderStatus(message, 60_000);
            }
            await setTrayState("loading_model");
            loadStarted = true;
            await fn();
        } catch (error) {
            if (loadStarted) {
                try {
                    const state = await invoke<EngineSelectionState>("get_engine_selection_state");
                    if (state) setLoadedEngine(state.loaded_engine);
                } catch {
                    // Load failures can release the previous model. Never advertise
                    // it as loaded when the authoritative snapshot is unavailable.
                    setLoadedEngine(null);
                }
            }
            throw error;
        } finally {
            isLoadingRef.current = false;
            startTransition(() => {
                setIsLoading(false);
                setLoadingMessage("");
                setLoadingTargetEngine(null);
            });
            setTransferLineFadingOut(true);
            if (!recordingStarted) {
                setSessionPhase?.("idle");
                await setTrayState("ready");
            }
        }
    };

    // Choosing an engine whose model isn't installed yet still saves the
    // choice, so a restart (or a later download) doesn't fall back to Whisper.
    const persistEngine = (engine: ASREngine) => {
        const store = storeRef.current;
        if (!store) return;
        void store.set("active_engine", engine).then(() => store.save())
            .catch(e => log.warn("Failed to save the active engine:", e));
    };

    const remember = async (engine: EngineId, modelId: string) => {
        if (!storeRef.current) return;
        await storeRef.current.set(ENGINES[engine].storeKey, modelId);
        await storeRef.current.set("active_engine", engine);
        await storeRef.current.save();
    };

    const failLoad = (engine: EngineId, error: unknown) => {
        const spec = ENGINES[engine];
        setHeaderStatus(spec.loadError(error), 5000);
        setSessionPhase?.("error");
        if (!spec.loadErrorTitle) return;
        setSessionNotice?.({
            level: "error",
            code: "model_load_failed",
            title: spec.loadErrorTitle,
            message: String(error),
            sticky: true,
        });
    };

    // Whisper reloads when its tab is active but the model is unloaded, and a
    // loaded id is left alone. The other engines ask their status command.
    const whisperLoadedId = async () => {
        try {
            return await invoke<string | null>(STATUS_COMMAND.whisper);
        } catch {
            return undefined;
        }
    };

    const loadWhisper = async (modelId: string) => {
        if (isRecordingRef.current) return;
        // Same UI selection can be "unloaded" in VRAM — only skip if Whisper already holds this id.
        if (modelId === currentModel && activeEngine === "whisper") {
            const loadedId = await whisperLoadedId();
            if (loadedId === modelId) return;
        }
        if (isLoading || isLoadingRef.current) {
            log.debug("[LOADING] Skipping handleModelChange — already loading");
            return;
        }

        const spec = ENGINES.whisper;
        const displayName = modelName("whisper", modelId);
        await withEngineLoad("whisper", spec.loadingMessage(displayName), async () => {
            await loadEngineModel("whisper", modelId, asrBackend === "gpu");
            if (activeEngine !== "whisper") {
                setActiveEngine("whisper");
                activeEngineRef.current = "whisper";
                setHeaderStatus(spec.switchedTo({ displayName, modelId }));
            } else {
                setHeaderStatus(spec.switchedModel?.(modelId) ?? spec.switchedTo({ displayName, modelId }));
            }
            setSessionNotice?.(null);
            setCurrentModel(modelId);
            setLoadedEngine("whisper");
            await remember("whisper", modelId);
            setBackendInfo(await invoke<string>("get_backend_info"));
        }).catch(e => failLoad("whisper", e));
    };

    const activateWhisper = async () => {
        if (isRecordingRef.current) return;
        if (isLoading || isLoadingRef.current) {
            log.debug("[LOADING] Skipping handleSwitchToWhisper — already loading");
            return;
        }
        // After unload, active tab is still Whisper — must reload, not return.
        if (activeEngine === "whisper") {
            const loadedId = await whisperLoadedId();
            if (loadedId != null && loadedId !== "") return;
        }
        const best = bestInstalledModel(models);
        if (!currentModel && best) await loadWhisper(best);
        else if (currentModel) await loadWhisper(currentModel);
        else {
            setActiveEngine("whisper");
            activeEngineRef.current = "whisper";
            persistEngine("whisper");
        }
    };

    const loadFamily = async (engine: Exclude<EngineId, "whisper">, modelId?: string) => {
        const spec = ENGINES[engine];
        if (isRecordingRef.current || isLoadingRef.current) return;
        const progress = downloadProgressRef.current ?? {};
        if (spec.downloadingNotice && engineDownloadBusy(progress, spec.downloadPrefix, modelId)) {
            setHeaderStatus(spec.downloadingNotice, 3000);
            return;
        }
        // Nothing installed still saves the choice. A named model (a just-finished
        // download) loads even when this render's list doesn't have it yet.
        if (lists[engine].length === 0 && !modelId) {
            setActiveEngine(engine);
            activeEngineRef.current = engine;
            persistEngine(engine);
            return;
        }
        if (isLoading || isLoadingRef.current) {
            if (spec.skipLog) log.debug(spec.skipLog);
            return;
        }
        const target = modelId || selected[engine] || lists[engine][0]?.id;
        if (!target) return;
        const displayName = modelName(engine, target);
        if (activeEngine === engine) {
            const status = await invoke<EngineStatus>(STATUS_COMMAND[engine]).catch(() => null);
            if (status?.loaded && status.model_id === target) return;
        }
        await withEngineLoad(engine, spec.loadingMessage(displayName), async () => {
            await loadEngineModel(engine, target, asrBackend === "gpu");
            selectModel[engine](target);
            setActiveEngine(engine);
            activeEngineRef.current = engine;
            setLoadedEngine(engine);
            setSessionNotice?.(null);
            await remember(engine, target);
            setBackendInfo(await invoke<string>("get_backend_info"));
            setHeaderStatus(spec.switchedTo({ displayName, modelId: target }));
        }).catch(error => failLoad(engine, error));
    };

    /** One switch. A missing model id activates the engine's saved or best model. */
    const switchTo = (engine: EngineId, modelId?: string) => {
        if (engine === "whisper") return modelId === undefined ? activateWhisper() : loadWhisper(modelId);
        return loadFamily(engine, modelId);
    };

    const handleModelChange = (modelId: string) => switchTo("whisper", modelId);
    const handleSwitchToWhisper = () => switchTo("whisper");
    const handleSwitchToGranite = (modelId?: string) => switchTo("granite", modelId);
    const handleSwitchToCohere2 = (modelId?: string) => switchTo("cohere2", modelId);

    // ── CPU / GPU hot-swap ────────────────────────────────────────────────
    /**
     * Runs the speech engine on the GPU or CPU and reloads the loaded model.
     * `device` picks a GPU ("cpu" or an id from get_gpu_report) where there is
     * more than one; `deviceLabel` names it in status messages.
     */
    const handleToggleAsrBackend = async (newBackend: "gpu" | "cpu", device?: string, deviceLabel?: string) => {
        const deviceChanges = newBackend === "gpu" && device !== undefined && device !== computeDevice;
        if (newBackend === asrBackend && !deviceChanges) return;
        if (isLoading || isLoadingRef.current) return;
        if (isRecordingRef.current) return;

        const useGpu = newBackend === "gpu";
        const label = deviceLabel ?? (useGpu ? "GPU" : "CPU");
        const engine = activeEngineRef.current;
        const spec = ENGINES[engine];
        const hasModel = reloadReady(engine);

        // Heavy-path: reload active model on the new backend via withEngineLoad
        await withEngineLoad(engine, hasModel ? `Reloading on ${label}...` : `Selecting ${label}...`, async () => {
            if (deviceChanges && device) await setComputeDevice?.(device);
            if (!hasModel) {
                setAsrBackend(newBackend);
                setHeaderStatus(`ASR backend set to ${label}`);
                return;
            }
            const target = reloadModelId(engine);
            if (spec.reloadingOn) setLoadingMessage(spec.reloadingOn(modelName(engine, target), label));
            try {
                await loadEngineModel(engine, target, useGpu);
            } catch (error) {
                // The card is saved before the load: put it back, or later loads use one that fails.
                if (deviceChanges) await setComputeDevice?.(computeDevice).catch(e => log.warn("Failed to restore the graphics card:", e));
                throw error;
            }
            // Saved only once the model runs there: a failed load keeps the old backend.
            setAsrBackend(newBackend);
            setLoadedEngine(engine);
            setBackendInfo(await invoke<string>("get_backend_info"));
            setHeaderStatus(spec.runningOn(label));
            if (spec.clearsNoticeOnReload) setSessionNotice?.(null);
        }).catch(e => {
            setHeaderStatus(`Failed to switch to ${label}: ${e}`, 5000);
            setSessionPhase?.("error");
            setSessionNotice?.({
                level: "error",
                code: "model_load_failed",
                title: `Failed to switch to ${label}`,
                message: String(e),
                sticky: true,
            });
        });
    };

    return {
        activeEngine,
        setActiveEngine,
        activeEngineRef,
        loadedEngine,
        setLoadedEngine,
        isLoading,
        setIsLoading,
        isLoadingRef,
        loadingMessage,
        loadingTargetEngine,
        transferLineFadingOut,
        setTransferLineFadingOut,
        handleModelChange,
        handleSwitchToWhisper,
        handleSwitchToGranite,
        handleSwitchToCohere2,
        handleToggleAsrBackend,
    };
}
