import { useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { clearWebStorage } from "./webStorage";
import { Store } from "@tauri-apps/plugin-store";
import { MODELS, MEETING_KEYS } from "../settings/types";
import type { DownloadableModel } from "./types/catalog";
import { fallbackModel } from "../models/useModels";
import type { ModelInfo, GraniteModelInfo, Cohere2ModelInfo } from "../models/useModels";
import type { ASREngine } from "../models/useEngineSwitch";
import { ENGINE_IDS, type EngineId } from "./types/engine";
import { ENGINES } from "../models/engines";
import type { EngineSelectionState, SessionNotice } from "./types/session";
import { loadEngineModel } from "../models/engineLoader";
import { setInFlightLoad } from "../models/inFlightLoad";
import { LOAD_MODEL_ON_LAUNCH_KEY } from "../models/useAutoUnload";
import { settingsStore } from "../settings/store";
import { log } from "./log";

interface UseInitialLoadParams {
    // Model state setters
    setModels: (models: ModelInfo[]) => void;
    setCurrentModel: (id: string | null) => void;
    setGraniteModels: (models: GraniteModelInfo[]) => void;
    setCurrentGraniteModel: (id: string | null) => void;
    setCohere2Models: (models: Cohere2ModelInfo[]) => void;
    setCurrentCohere2Model: (id: string | null) => void;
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
    setSessionNotice: (notice: SessionNotice | null) => void;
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
    setCohere2Models,
    setCurrentCohere2Model,
    setSettingsModels,
    setLoadedEngine,
    setActiveEngine,
    activeEngineRef,
    isLoadingRef,
    setIsLoading,
    setLoadingMessage,
    setBackendInfo,
    setHeaderStatus,
    setSessionNotice,
    setShowSetupWizard,
    setIsInitialLoading,
    setCloseBehavior,
    storeRef,
}: UseInitialLoadParams) {
    useEffect(() => {
        let cancelled = false;

        async function loadInitialData() {
            let startHidden = false;
            let windowShown = false;
            // Shown once, as soon as there is something to show: before a
            // saved model loads (its loading state is part of the window),
            // else at the end. Never while "start hidden" holds.
            const showWindow = () => {
                if (cancelled || startHidden || windowShown) return;
                windowShown = true;
                invoke("show_main_window").catch(() => {});
            };

            // First thing after a factory reset, before anything reads it.
            try {
                if (await invoke<boolean>("take_factory_reset_completed")) clearWebStorage();
            } catch { /* older backend: nothing to clear */ }

            // A reset that didn't finish is not retried, so say so until dismissed.
            try {
                const failure = await invoke<string | null>("take_factory_reset_failure");
                if (failure) {
                    setSessionNotice({
                        level: "error",
                        code: "unknown",
                        title: "Factory reset didn't finish",
                        message: failure,
                        sticky: true,
                        actions: [{ id: "dismiss-reset-failure", label: "Dismiss", onClick: () => setSessionNotice(null) }],
                    });
                }
            } catch { /* older backend */ }

            // A call that fails (the models folder's drive isn't connected,
            // say) must not take the saved settings below down with it.
            const failures: unknown[] = [];
            const orElse = async <T,>(cmd: string, fallback: T): Promise<T> => {
                try { return (await invoke<T | null>(cmd)) ?? fallback; }
                catch (e) {
                    log.error(`${cmd} failed at launch:`, e);
                    failures.push(e);
                    return fallback;
                }
            };
            // Lists that couldn't be read, which is not the same as none installed.
            const unlisted = new Set<EngineId>();
            const listOf = async <T,>(engine: EngineId, cmd: string): Promise<T[]> => {
                const before = failures.length;
                const list = await orElse<T[]>(cmd, []);
                if (failures.length > before) unlisted.add(engine);
                return list;
            };

            try {
                const backend = await orElse("get_backend_info", "Unknown");
                if (cancelled) return;
                setBackendInfo(backend);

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

                const modelList = await listOf<ModelInfo>("whisper", "list_models");
                if (cancelled) return;
                setModels(modelList);

                const pModels = await listOf<GraniteModelInfo>("granite", "list_granite_models");
                if (cancelled) return;
                setGraniteModels(pModels);

                const cModels = await listOf<Cohere2ModelInfo>("cohere2", "list_cohere2_models");
                if (cancelled) return;
                setCohere2Models(cModels);

                const engineState = await orElse<Partial<EngineSelectionState>>("get_engine_selection_state", {});
                if (cancelled) return;
                if (failures.length > 0) setHeaderStatus(`Error loading models: ${failures[0]}`, 5000);

                const listsByEngine: Record<EngineId, { id: string }[]> = {
                    whisper: modelList, granite: pModels, cohere2: cModels,
                };
                const applyCurrent: Record<EngineId, (id: string | null) => void> = {
                    whisper: setCurrentModel,
                    granite: setCurrentGraniteModel,
                    cohere2: setCurrentCohere2Model,
                };
                // The backend's selection counts only for the engine it says is active.
                // Every other engine falls back to its largest installed model
                // (Cohere Transcribe: its default, see fallbackModel).
                const chosen = (engine: EngineId) => {
                    const list = listsByEngine[engine];
                    return engineState.active_engine === engine && engineState.selected_model_id && list.some((m) => m.id === engineState.selected_model_id)
                        ? engineState.selected_model_id
                        : fallbackModel(engine, list);
                };
                for (const engine of ENGINE_IDS) applyCurrent[engine](chosen(engine));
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
                    // user opens the window. Never before setup is done, and
                    // never without a way back: with the tray icon off, only
                    // macOS still has one (its Dock icon). Same rule as lib.rs.
                    const hasDock = (navigator.platform ?? "").toLowerCase().includes("mac");
                    startHidden = setupComplete === true && saved<boolean>("start_hidden") === true
                        && (saved<boolean>("show_tray_icon") !== false || hasDock);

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
                    // Migrate retired engine names. "cohere" is an old Granite 4 id,
                    // not Cohere Transcribe: it goes to Whisper. Qwen3-ASR
                    // and Parakeet were replaced by Cohere Transcribe, so either
                    // becomes "cohere2" and their saved models are dropped.
                    const retiredForCohere2 = rawSavedEngine === "qwen3" || rawSavedEngine === "parakeet";
                    if (rawSavedEngine === "cohere") {
                        await loadedStore.set("active_engine", "whisper");
                        await loadedStore.delete("cohere_model");
                    }
                    if (retiredForCohere2) await loadedStore.set("active_engine", "cohere2");
                    const retiredModelKeys = ["qwen3_model", "parakeet_model"].filter(key => snapshot.has(key));
                    for (const key of retiredModelKeys) await loadedStore.delete(key);
                    if (rawSavedEngine === "cohere" || retiredForCohere2 || retiredModelKeys.length > 0) {
                        await loadedStore.save();
                    }
                    savedEngine = rawSavedEngine === "cohere" ? "whisper"
                        : retiredForCohere2 ? "cohere2"
                        : (rawSavedEngine as ASREngine | null);
                    // Without a saved choice, follow the backend's engine (it
                    // survives a window reload) rather than the Whisper default.
                    const startEngine = savedEngine ?? engineState.loaded_engine ?? (engineState.active_engine as ASREngine | undefined) ?? "whisper";
                    setActiveEngine(startEngine);
                    activeEngineRef.current = startEngine;

                    // Every engine remembers its own choice, even when another
                    // engine was active at shutdown. Restoring only the active
                    // one caused a later switch to overwrite the other choices.
                    const [savedWhisper, savedGranite, savedCohere2] = await Promise.all([
                        saved<string>("whisper_model"),
                        saved<string>("granite_model"),
                        saved<string>("cohere2_model"),
                    ]);
                    if (cancelled) return;
                    const savedModel: Record<EngineId, string | undefined> = {
                        whisper: savedWhisper, granite: savedGranite, cohere2: savedCohere2,
                    };
                    const restored: Partial<Record<EngineId, string | null>> = {};
                    for (const engine of ENGINE_IDS) {
                        const savedId = savedModel[engine];
                        const id = savedId && (unlisted.has(engine) || listsByEngine[engine].some(m => m.id === savedId)) ? savedId : chosen(engine);
                        restored[engine] = id;
                        applyCurrent[engine](id);
                    }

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
                    // Before the load too: if it's refused (too little free memory),
                    // the backend would stay on Whisper and say no model is downloaded.
                    // It refuses while a dictation is already starting; that's fine.
                    if (savedEngine && !engineState.loaded_engine) {
                        await invoke("select_idle_asr_engine", { engine: savedEngine }).catch(e => log.warn("Engine choice not restored:", e));
                        if (cancelled) return;
                    }

                    const launchEngine = (engine: string | null): engine is EngineId =>
                        engine === "whisper" || engine === "granite" || engine === "cohere2";
                    const loadOnLaunch = async (engine: EngineId) => {
                        const target = restored[engine];
                        if (!target || unlisted.has(engine)) return;
                        // Cohere's default is named before it is downloaded; nothing to load yet.
                        if (engine === "cohere2" && !listsByEngine.cohere2.some(m => m.id === target)) return;
                        const spec = ENGINES[engine];
                        // Whisper still selects its model when the tab is active but the
                        // weights are already loaded, and when launch loading is off.
                        if (engine === "whisper") {
                            applyCurrent.whisper(target);
                            if (engineState.loaded_engine === "whisper" && engineState.loaded_model_id === target) {
                                setLoadedEngine("whisper");
                                return;
                            }
                        }
                        if (!loadOnStartup) return;
                        isLoadingRef.current = true;
                        // A dictation for this model may start during the load (models/inFlightLoad.ts).
                        setInFlightLoad({ engine, modelId: target });
                        setIsLoading(true);
                        setLoadingMessage(spec.launchLoading(target));
                        try {
                            if (engine === "granite" && cancelled) return;
                            await loadEngineModel(engine, target, useGpuPref);
                            if (cancelled) return;
                            applyCurrent[engine](target);
                            setLoadedEngine(engine);
                            setHeaderStatus(spec.launchLoaded);
                        } catch (e) {
                            if (engine === "granite" && cancelled) return;
                            // A dictation started before this load reached the
                            // backend: its recording loads the model instead.
                            const code = (e as { code?: string })?.code;
                            if (code === "already_recording" || String(e).includes("operation is in progress")) return;
                            if (!cancelled) setHeaderStatus(`${spec.launchFailed}: ${e instanceof Error ? e.message : e}`, 5000);
                        } finally {
                            setInFlightLoad(null);
                            if (!cancelled) {
                                isLoadingRef.current = false;
                                setIsLoading(false);
                                setLoadingMessage("");
                            }
                        }
                    };
                    showWindow();
                    // Not awaited: the model loads in the background while the
                    // window is usable. Awaiting it kept the full-window
                    // "Loading model…" overlay up (and the app unclickable)
                    // until the load finished. The engine picker still shows
                    // "Loading…" from isLoading, and loadOnLaunch handles its
                    // own errors.
                    if (launchEngine(savedEngine)) void loadOnLaunch(savedEngine);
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
                    showWindow();
                }
            }
        }

        loadInitialData();
        return () => {
            cancelled = true;
        };
    }, []); // eslint-disable-line react-hooks/exhaustive-deps -- loads once on mount
}
