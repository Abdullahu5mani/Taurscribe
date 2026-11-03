import { useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { clearWebStorage } from "../utils/webStorage";
import { Store } from "@tauri-apps/plugin-store";
import { MODELS, MEETING_KEYS } from "../components/settings/types";
import type { DownloadableModel } from "../components/settings/types";
import type { ModelInfo, GraniteModelInfo, Qwen3ModelInfo } from "./useModels";
import type { ASREngine } from "./useEngineSwitch";
import type { EngineSelectionState } from "../types/session";
import { loadEngineModel } from "../utils/engineLoader";
import { LOAD_MODEL_ON_LAUNCH_KEY } from "./useAutoUnload";
import { settingsStore } from "../settings";
import { log } from "../utils/log";

interface UseInitialLoadParams {
    // Model state setters
    setModels: (models: ModelInfo[]) => void;
    setCurrentModel: (id: string | null) => void;
    setGraniteModels: (models: GraniteModelInfo[]) => void;
    setCurrentGraniteModel: (id: string | null) => void;
    setQwen3Models: (models: Qwen3ModelInfo[]) => void;
    setCurrentQwen3Model: (id: string | null) => void;
    setParakeetModels?: (models: Qwen3ModelInfo[]) => void;
    setCurrentParakeetModel?: (id: string | null) => void;
    setSettingsModels: React.Dispatch<React.SetStateAction<DownloadableModel[]>>;

    // Engine/loading state setters
    setLoadedEngine: (engine: ASREngine | null) => void;
    setActiveEngine: (engine: ASREngine) => void;
    activeEngineRef: React.MutableRefObject<ASREngine>;
    isLoadingRef: React.MutableRefObject<boolean>;
    setIsLoading: (v: boolean) => void;
    setLoadingMessage: (msg: string) => void;

    // App state setters
    setBackendInfo: (info: string) => void;
    setHeaderStatus: (msg: string, dur?: number) => void;
    setShowSetupWizard: (v: boolean) => void;
    setIsInitialLoading: (v: boolean) => void;
    setCloseBehavior: (v: "tray" | "quit") => void;

    // Store ref — populated by this hook so callers can use it later
    storeRef: React.MutableRefObject<Store | null>;
}

/**
 * Runs the app's startup sequence exactly once on mount:
 *   1. Fetches backend info and all model lists
 *   2. Pre-fetches download status for all known models
 *   3. Loads and restores settings.json (engine, hotkey, device, close-behavior, overlay)
 *   4. Restores the active engine and lazy-loads heavyweight backends as needed
 */
export function useInitialLoad({
    setModels,
    setCurrentModel,
    setGraniteModels,
    setCurrentGraniteModel,
    setQwen3Models,
    setCurrentQwen3Model,
    setParakeetModels,
    setCurrentParakeetModel,
    setSettingsModels,
    setLoadedEngine,
    setActiveEngine,
    activeEngineRef,
    isLoadingRef,
    setIsLoading,
    setLoadingMessage,
    setBackendInfo,
    setHeaderStatus,
    setShowSetupWizard,
    setIsInitialLoading,
    setCloseBehavior,
    storeRef,
}: UseInitialLoadParams) {
    useEffect(() => {
        let cancelled = false;

        async function loadInitialData() {
            let startHidden = false;

            // First thing after a factory reset, before anything reads it.
            try {
                if (await invoke<boolean>("take_factory_reset_completed")) clearWebStorage();
            } catch { /* older backend: nothing to clear */ }

            try {
                const backend = await invoke("get_backend_info");
                if (cancelled) return;
                setBackendInfo(backend as string);

                // Pre-fetch download status of all known models
                try {
                    const statuses = await invoke<{ id: string; downloaded: boolean; verified: boolean }[]>("get_download_status", {
                        modelIds: MODELS.map((m) => m.id),
                    });
                    if (!cancelled) {
                        setSettingsModels((prev) =>
                            prev.map((m) => {
                                const s = statuses.find((x) => x.id === m.id);
                                return s ? { ...m, downloaded: s.downloaded, verified: s.verified } : m;
                            })
                        );
                    }
                } catch (e) {
                    log.error("Failed to fetch initial model statuses:", e);
                }

                const modelList = (await invoke("list_models")) as ModelInfo[];
                if (cancelled) return;
                setModels(modelList);

                const pModels = (await invoke("list_granite_models")) as GraniteModelInfo[];
                if (cancelled) return;
                setGraniteModels(pModels);

                const qModels = (await invoke("list_qwen3_models")) as Qwen3ModelInfo[];
                if (cancelled) return;
                setQwen3Models(qModels);

                const parakeetList = ((await invoke("list_parakeet_models").catch(() => [])) ?? []) as Qwen3ModelInfo[];
                if (cancelled) return;
                setParakeetModels?.(parakeetList);

                const engineState = await invoke<EngineSelectionState>("get_engine_selection_state");
                if (cancelled) return;

                const validWhisperModel = engineState.active_engine === "whisper" && engineState.selected_model_id && modelList.some((m) => m.id === engineState.selected_model_id)
                    ? engineState.selected_model_id
                    : modelList[0]?.id ?? null;
                const validGraniteModel = engineState.active_engine === "granite" && engineState.selected_model_id && pModels.some((m) => m.id === engineState.selected_model_id)
                    ? engineState.selected_model_id
                    : pModels[0]?.id ?? null;
                const validQwen3Model = engineState.active_engine === "qwen3" && engineState.selected_model_id && qModels.some((m) => m.id === engineState.selected_model_id)
                    ? engineState.selected_model_id
                    : qModels[0]?.id ?? null;

                setCurrentModel(validWhisperModel);
                setCurrentGraniteModel(validGraniteModel);
                setCurrentQwen3Model(validQwen3Model);
                const validParakeetModel = engineState.active_engine === "parakeet" && engineState.selected_model_id && parakeetList.some((m) => m.id === engineState.selected_model_id)
                    ? engineState.selected_model_id
                    : parakeetList[0]?.id ?? null;
                setCurrentParakeetModel?.(validParakeetModel);
                if (engineState.loaded_engine) {
                    setLoadedEngine(engineState.loaded_engine);
                }

                let savedEngine: ASREngine | null = null;
                try {
                    const loadedStore = await settingsStore();
                    if (cancelled) return;
                    storeRef.current = loadedStore;
                    await loadedStore.save(); // ensure the file exists on disk on first launch

                    // One call for every saved value instead of a round trip per key.
                    const snapshot = new Map<string, unknown>(await loadedStore.entries());
                    const saved = <T,>(key: string) => snapshot.get(key) as T | undefined;

                    const setupComplete = saved<boolean>("setup_complete");
                    if (!cancelled) setShowSetupWizard(setupComplete !== true);
                    // "Start hidden": stay in the background (tray / Dock) until the
                    // user opens the window. Never before setup is done.
                    startHidden = setupComplete === true && saved<boolean>("start_hidden") === true;

                    // Restore saved hotkey binding
                    const savedHotkey = saved<{ keys: string[] }>("hotkey_binding");
                    if (savedHotkey?.keys?.length && !cancelled) {
                        invoke("set_hotkey", { binding: savedHotkey }).catch(() => {});
                    }

                    // Restore saved input device preference
                    const savedDevice = saved<string>("input_device");
                    if (savedDevice && !cancelled) {
                        invoke("set_input_device", { name: savedDevice }).catch(() => {});
                    }

                    // Restore close-button behavior preference
                    const savedCloseBehavior = saved<"tray" | "quit">("close_behavior");
                    if (savedCloseBehavior && !cancelled) {
                        setCloseBehavior(savedCloseBehavior);
                        invoke("set_close_behavior", { behavior: savedCloseBehavior }).catch(() => {});
                    }

                    // Restore meeting preferences (Settings → Meetings). The detector
                    // starts in Rust at launch; stop it if the user turned it off.
                    const savedSourceMode = saved<string>(MEETING_KEYS.sourceMode);
                    if (savedSourceMode) invoke("set_audio_source_mode", { mode: savedSourceMode }).catch(() => {});
                    if (saved<boolean>(MEETING_KEYS.detection) === false) {
                        invoke("stop_meeting_detection").catch(() => {});
                    }
                    const savedAutoRecord = saved<boolean>(MEETING_KEYS.autoRecord);
                    if (typeof savedAutoRecord === "boolean") invoke("set_auto_record_meetings", { enabled: savedAutoRecord }).catch(() => {});
                    const savedThreshold = saved<number>(MEETING_KEYS.matchThreshold);
                    if (typeof savedThreshold === "number") invoke("set_speaker_match_threshold", { value: savedThreshold }).catch(() => {});
                    const savedContinue = saved<number>(MEETING_KEYS.continueMinutes);
                    if (typeof savedContinue === "number") invoke("set_meeting_continue_minutes", { minutes: savedContinue }).catch(() => {});
                    // The meeting model used to live in the Meetings panel's localStorage.
                    let savedMeetingModel = saved<string | null>(MEETING_KEYS.transcriptionModel);
                    if (savedMeetingModel === undefined) {
                        try { savedMeetingModel = localStorage.getItem(MEETING_KEYS.transcriptionModel); localStorage.removeItem(MEETING_KEYS.transcriptionModel); } catch { savedMeetingModel = null; }
                        if (savedMeetingModel) { await loadedStore.set(MEETING_KEYS.transcriptionModel, savedMeetingModel); await loadedStore.save(); }
                    }
                    if (savedMeetingModel) invoke("set_meeting_transcription_model", { modelId: savedMeetingModel }).catch(() => {});

                    const rawSavedEngine = saved<string>("active_engine") || null;
                    // Migrate retired engine names without discarding a current Granite selection.
                    // "parakeet" was once Parakeet Nemotron (now Granite); the
                    // current Parakeet engine always saves its model alongside.
                    const retiredParakeet = rawSavedEngine === "parakeet" && !saved<string>("parakeet_model");
                    if (rawSavedEngine === "cohere" || retiredParakeet) {
                        await loadedStore.set("active_engine", retiredParakeet ? "granite" : "whisper");
                        await loadedStore.delete("cohere_model");
                        await loadedStore.save();
                    }
                    savedEngine = rawSavedEngine === "cohere" ? "whisper"
                        : retiredParakeet ? "granite"
                        : (rawSavedEngine as ASREngine | null);
                    if (savedEngine) {
                        setActiveEngine(savedEngine);
                        activeEngineRef.current = savedEngine;
                    }

                    // Every engine remembers its own choice, even when another
                    // engine was active at shutdown. Restoring only the active
                    // one caused a later switch to overwrite the other choices.
                    const [savedWhisper, savedGranite, savedQwen3, savedParakeet] = await Promise.all([
                        saved<string>("whisper_model"),
                        saved<string>("granite_model"),
                        saved<string>("qwen3_model"),
                        saved<string>("parakeet_model"),
                    ]);
                    if (cancelled) return;
                    const restoredWhisper = savedWhisper && modelList.some(m => m.id === savedWhisper) ? savedWhisper : validWhisperModel;
                    const restoredGranite = savedGranite && pModels.some(m => m.id === savedGranite) ? savedGranite : validGraniteModel;
                    const restoredQwen3 = savedQwen3 && qModels.some(m => m.id === savedQwen3) ? savedQwen3 : validQwen3Model;
                    setCurrentModel(restoredWhisper);
                    setCurrentGraniteModel(restoredGranite);
                    setCurrentQwen3Model(restoredQwen3);
                    const restoredParakeet = savedParakeet && parakeetList.some(m => m.id === savedParakeet) ? savedParakeet : validParakeetModel;
                    setCurrentParakeetModel?.(restoredParakeet);

                    const savedAsrBackend = saved<"gpu" | "cpu">("asr_backend");
                    const useGpuPref = savedAsrBackend !== "cpu";
                    // Immediate-unload mode is explicitly for low residency, and
                    // "Load model when Taurscribe starts" can be switched off.
                    // Either way, keep the selection and load alongside the first
                    // capture rather than holding weights idle from launch.
                    const [savedUnload, savedLoadOnLaunch] = await Promise.all([
                        saved<number>("auto_unload_timeout_secs"),
                        saved<boolean>(LOAD_MODEL_ON_LAUNCH_KEY),
                    ]);
                    const loadOnStartup = savedUnload !== 1 && savedLoadOnLaunch !== false;
                    if (cancelled) return;
                    if (!loadOnStartup && savedEngine && !engineState.loaded_engine) {
                        await invoke("select_idle_asr_engine", { engine: savedEngine });
                        if (cancelled) return;
                    }

                    if (savedEngine === "whisper" && restoredWhisper) {
                        const targetWhisper = restoredWhisper;
                        const alreadyOk = engineState.loaded_engine === "whisper" && engineState.loaded_model_id === targetWhisper;
                        setCurrentModel(targetWhisper);
                        if (alreadyOk) {
                            setLoadedEngine("whisper");
                        }
                    } else if (savedEngine === "granite" && restoredGranite && loadOnStartup) {
                        const targetModel = restoredGranite;

                        isLoadingRef.current = true;
                        setIsLoading(true);
                        setLoadingMessage(`Loading Granite (${targetModel})...`);
                        try {
                            if (cancelled) return;
                            await loadEngineModel("granite", targetModel, useGpuPref);
                            if (cancelled) return;
                            setCurrentGraniteModel(targetModel);
                            setLoadedEngine("granite");
                            setHeaderStatus("Granite model loaded");
                        } catch (e) {
                            if (cancelled) return;
                            setHeaderStatus(`Failed to auto-load Granite: ${e instanceof Error ? e.message : e}`, 5000);
                        } finally {
                            if (!cancelled) {
                                isLoadingRef.current = false;
                                setIsLoading(false);
                                setLoadingMessage("");
                            }
                        }
                    } else if (savedEngine === "qwen3" && restoredQwen3 && loadOnStartup) {
                        const target = restoredQwen3;
                        isLoadingRef.current = true;
                        setIsLoading(true);
                        setLoadingMessage("Loading Qwen3-ASR...");
                        try {
                            await loadEngineModel("qwen3", target, useGpuPref);
                            if (cancelled) return;
                            setCurrentQwen3Model(target);
                            setLoadedEngine("qwen3");
                            setHeaderStatus("Qwen3-ASR model loaded");
                        } catch (e) {
                            if (!cancelled) setHeaderStatus(`Failed to auto-load Qwen3-ASR: ${e instanceof Error ? e.message : e}`, 5000);
                        } finally {
                            if (!cancelled) {
                                isLoadingRef.current = false;
                                setIsLoading(false);
                                setLoadingMessage("");
                            }
                        }
                    } else if (savedEngine === "parakeet" && restoredParakeet && loadOnStartup) {
                        const target = restoredParakeet;
                        isLoadingRef.current = true;
                        setIsLoading(true);
                        setLoadingMessage("Loading Parakeet...");
                        try {
                            await loadEngineModel("parakeet", target, useGpuPref);
                            if (cancelled) return;
                            setCurrentParakeetModel?.(target);
                            setLoadedEngine("parakeet");
                            setHeaderStatus("Parakeet model loaded");
                        } catch (e) {
                            if (!cancelled) setHeaderStatus(`Failed to auto-load Parakeet: ${e instanceof Error ? e.message : e}`, 5000);
                        } finally {
                            if (!cancelled) {
                                isLoadingRef.current = false;
                                setIsLoading(false);
                                setLoadingMessage("");
                            }
                        }
                    }
                } catch (storeErr) {
                    log.warn("Store load failed:", storeErr);
                    if (!cancelled) setShowSetupWizard(true);
                }

                if (!cancelled && engineState.loaded_engine && !savedEngine) {
                    setActiveEngine(engineState.loaded_engine);
                    activeEngineRef.current = engineState.loaded_engine;
                }
            } catch (e) {
                if (cancelled) return;
                log.error("Failed to load initial data:", e);
                setBackendInfo("Unknown");
                setHeaderStatus(`Error loading models: ${e}`, 5000);
                setShowSetupWizard(false);
            } finally {
                if (!cancelled) {
                    setIsInitialLoading(false);
                    if (!startHidden) invoke("show_main_window").catch(() => {});
                }
            }
        }

        loadInitialData();
        return () => {
            cancelled = true;
        };
    }, []); // eslint-disable-line react-hooks/exhaustive-deps -- loads once on mount
}
