import { LibrarySearch, type MeetingFocus } from "./shared/LibrarySearch";
import type { MeetingImportRequest } from "./meetings/MeetingRecordingImport";
import { TranscriptReview } from "./dictation/TranscriptReview";
import { SpeechModelUnloadButton } from "./models/SpeechModelUnloadButton";
import { lazy, Suspense, useEffect, useRef, useCallback, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Store } from "@tauri-apps/plugin-store";
import { EVENTS } from "./events";
// Loaded the first time Settings opens: its tabs and their CSS are a large
// part of the app and nothing in them runs while it is closed.
const SettingsModal = lazy(() => import("./settings/SettingsModal").then((m) => ({ default: m.SettingsModal })));
import { FLOWSCRIBE_MODEL_ID, SetupWizard, type SetupResult } from "./setup/SetupWizard";
import { TitleBar } from "./shared/TitleBar";
import { useState } from "react";
import { useHeaderStatus } from "./shared/useHeaderStatus";
import { useModels } from "./models/useModels";
import { usePostProcessing } from "./dictation/usePostProcessing";
import { useEngineSwitch } from "./models/useEngineSwitch";
import type { ASREngine } from "./models/useEngineSwitch";
import { useSessionState } from "./shared/useSessionState";
import { useRecording } from "./dictation/useRecording";
import { useMacPermissions } from "./settings/useMacPermissions";
import { SetupChecklist, setupProgress } from "./setup/SetupChecklist";
import { useMicrophonePermission } from "./dictation/useMicrophonePermission";
import { useRecordingMeeting } from "./meetings/useRecordingMeeting";
import { useActiveMeeting } from "./meetings/useActiveMeeting";
import { useSounds } from "./dictation/useSounds";
import { useAppProfiles } from "./dictation/useAppProfiles";
import { usePersonalization } from "./dictation/usePersonalization";
import { DictationStatus } from "./dictation/DictationStatus";
import { TranscriptFeed } from "./dictation/TranscriptFeed";
import { FileTranscriptionPanel } from "./files/FileTranscriptionPanel";
import { QuickSettings } from "./dictation/QuickSettings";
import { SyncButton } from "./settings/SyncButton";
import { EnginePicker } from "./models/EnginePicker";
import { useSpeechMachine } from "./models/useSpeechMachine";
import { speechChoices } from "./models/speechChoices";
import { MeetingBanner } from "./meetings/MeetingBanner";
import { UpdateBanner } from "./settings/UpdateBanner";
import { MeetingsPanel } from "./meetings/MeetingsPanel";
import { speechModelChoices } from "./meetings/meetingModel";
import { ignoreSite } from "./meetings/ignoredSites";
import { useWindowLayout } from "./shared/useWindowLayout";
import { levelToPercent } from "./shared/audioLevel";
import { useDualLevels } from "./meetings/useDualLevels";
import { SessionNoticeCard } from "./shared/SessionNoticeCard";
import { SyncPairRequestCard } from "./settings/SyncPairRequestCard";
import { useDownloads } from "./models/useDownloads";
import { useInitialLoad } from "./shared/useInitialLoad";
import { useHotkeyListeners } from "./dictation/useHotkeyListeners";
import { useMeetingDictation } from "./dictation/meetingDictation";
import { useModelsWatcher } from "./models/useModelsWatcher";
import { useSyncedRef } from "./shared/useSyncedRef";
import { DIARIZATION_MODEL_ID, MODELS } from "./settings/types";
import type { DownloadableModel } from "./settings/types";
import { beautifyModelName } from "./models/modelDisplay";
import "./shared/TitleBar.css";
import "./App.css";
import { IconFileText, IconBolt, IconClock, IconEject, IconDownload, IconMic, IconVideo, IconLightbulb, IconSettings, IconSearch } from "./shared/Icons";
import { InPersonPanel } from "./meetings/InPersonPanel";
import { getEngineForModelId, whisperCatalogId, whisperListId } from "./models/engineUtils";
import { useAutoUnload, AUTO_UNLOAD_OPTIONS, formatTimeoutLabel } from "./models/useAutoUnload";
import { autoUnloadPillLabel, computeLabel, modelStateLabel } from "./shared/statusLabels";
import { useSlidingIndicator } from "./shared/useSlidingIndicator";
import { useWindowParked } from "./shared/useWindowParked";
import { Menu } from "./shared/Menu";
import { OverlayScrollbarsComponent } from "overlayscrollbars-react";
import type { EventListeners } from "overlayscrollbars";
import { installAudioPlaybackLifecycle, setAudioPlaybackVisible } from "./shared/audioPlayback";
import { trackScrollState } from "./shared/scrollState";
import type { CommandResult, EngineSelectionState } from "./shared/types/session";




import { settingsStore } from "./settings/store";
import { setTrayState } from "./shared/tray";
import { useTraySync } from "./shared/useTraySync";
import { log } from "./shared/log";
import { mayStartDuringLoad, useInFlightLoad } from "./models/inFlightLoad";
// Last, so the identity rules (src/identity.css) sit above every component sheet.
import "./identity.css";
// Motion for things that open, close and change (after identity.css).
import "./motion.css";
import { Presence } from "./shared/Presence";
import { EXIT_MS, usePresence } from "./shared/usePresence";
import { leavingClass } from "./shared/Presence";

/** The badge's live levels; re-renders on its own at the 20 Hz level rate. */
function DualChannelLevels() {
  const levels = useDualLevels(true);
  return (
    <span className="dual-channel-levels">
      <span className="dual-ch-tag">M</span>
      <span className="dual-ch-val">{levelToPercent(levels.mic)}%</span>
      <span className="dual-ch-sep">·</span>
      <span className="dual-ch-tag">S</span>
      <span className="dual-ch-val">{levelToPercent(levels.system)}%</span>
    </span>
  );
}

function App() {
  useWindowLayout();
  useEffect(() => installAudioPlaybackLifecycle(), []);
  // M6 fix: containerBooting controls the CSS stagger class; cleared after
  // the boot animation completes so re-mounts don't re-trigger the stagger.
  const [containerBooting, setContainerBooting] = useState(true);

  useEffect(() => {
    // Container stagger: clear after all children finish (10 × 80ms + 500ms duration)
    const staggerTimer = setTimeout(() => setContainerBooting(false), 1400);

    return () => {
      clearTimeout(staggerTimer);
    };
  }, []);



  // Close the settings modal when the window is hidden to tray so the hotkey
  // works immediately when the user restores the window.
  useEffect(() => {
    const unlisten = listen(EVENTS.windowHidden, () => {
      appHiddenRef.current = true;
      setAudioPlaybackVisible(false);
      setIsSettingsOpen(false);
    });
    return () => { unlisten.then(fn => fn()); };
  }, []);

  const storeRef = useRef<Store | null>(null);
  const appHiddenRef = useRef(false);
  const pendingNoModelCtaPulseRef = useRef(false);
  const noModelCtaTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [backendInfo, setBackendInfo] = useState("Loading...");
  const [engineSelectionState, setEngineSelectionState] = useState<EngineSelectionState | null>(null);
  const [isInitialLoading, setIsInitialLoading] = useState(true);
  const loadingPresence = usePresence(isInitialLoading, EXIT_MS);
  const [loadingMessage, setLoadingMessage] = useState("");
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  // Quick settings opens as a popover from the header (not a permanent column).
  const [quickOpen, setQuickOpen] = useState(false);
  const closeQuick = useCallback(() => setQuickOpen(false), []);
  const [isEnginePickerOpen, setIsEnginePickerOpen] = useState(false);
  const autoUnloadAnchorRef = useRef<HTMLButtonElement>(null);
  const modeToggleRef = useRef<HTMLDivElement>(null);
  const [settingsInitialTab, setSettingsInitialTab] = useState<string | undefined>(undefined);
  const [settingsScrollTarget, setSettingsScrollTarget] = useState<ASREngine | "actions" | null>(null);
  /** null = not yet loaded from store; true = show wizard (first run); false = show main app */
  const [showSetupWizard, setShowSetupWizard] = useState<boolean | null>(null);
  /** Setup was opened again from Settings, over a working app. */
  const [setupRerun, setSetupRerun] = useState(false);
  /** A recorded or imported meeting is being transcribed in the background. */
  const [isMeetingProcessing, setIsMeetingProcessing] = useState(false);
  /** Incremented after each successful save_transcript_history; tells TranscriptFeed to reload. */
  const [historyRefreshKey, setHistoryRefreshKey] = useState(0);
  type NavMode = "mic" | "meetings" | "files";
  /** Whether the output area is in mic, meetings, or file-transcription mode */
  const [navMode, setNavMode] = useState<NavMode>("mic");
  /** The in-person recording section is open in the Meetings tab. */
  const [inPersonOpen, setInPersonOpen] = useState(false);
  const modeIndicator = useSlidingIndicator(modeToggleRef, ".mode-toggle-btn--active", navMode);
  // Scroll state of the main area as data attributes on it (edge fades,
  // hover pause while scrolling); see shared/scrollState.ts.
  const feedScrollEvents = useMemo<EventListeners>(() => {
    let stop: (() => void) | undefined;
    return {
      initialized: (os) => {
        stop?.();
        const { host, viewport } = os.elements();
        stop = trackScrollState(host, viewport);
      },
      destroyed: () => {
        stop?.();
        stop = undefined;
      },
    };
  }, []);
  const setFileMode = (files: boolean) => setNavMode(files ? "files" : "mic");
  /** True while FileTranscriptionPanel has a file actively transcribing */
  const [isFileJobTranscribing, setIsFileTranscribing] = useState(false);
  const [isMeetingImporting, setIsMeetingImporting] = useState(false);
  const [isUnloadingModel, setIsUnloadingModel] = useState(false);
  const isUnloadingModelRef = useRef(false);
  const isFileTranscribing = isFileJobTranscribing || isMeetingImporting;
  const isFileJobTranscribingRef = useSyncedRef(isFileJobTranscribing);
  const [noModelCtaAttention, setNoModelCtaAttention] = useState(false);

  const [platform, setPlatform] = useState('');

  // Silence warning: shown when recording is active but no audio comes through
  // (mic muted, wrong device, hardware issue, etc.).
  const [showSilenceWarning, setShowSilenceWarning] = useState(false);
  const silenceTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Active microphone name and full device list — shown as a dropdown on the
  // home view so the user can switch mics without opening Settings.
  const [activeMic, setActiveMic] = useState<string | null>(null);
  const [inputDevices, setInputDevices] = useState<string[]>([]);
  const inputDevicesRefreshRef = useRef({ inFlight: false, lastFetchAt: 0 });
  // Close-button behavior: 'tray' = hide to tray (default), 'quit' = exit process
  const [closeBehavior, setCloseBehavior] = useState<'tray' | 'quit'>('tray');
  useEffect(() => {
    invoke<string>('get_platform').then(setPlatform).catch(() => {});
  }, []);
  const isMac = platform === 'macos';
  const microphoneAccess = useMicrophonePermission(isMac);
  const micPermission = microphoneAccess.status;

  const refreshInputDevices = useCallback((force = false) => {
    const now = Date.now();
    if (!force && now - inputDevicesRefreshRef.current.lastFetchAt < 1200) {
      return;
    }
    if (inputDevicesRefreshRef.current.inFlight) {
      return;
    }

    inputDevicesRefreshRef.current.inFlight = true;
    inputDevicesRefreshRef.current.lastFetchAt = now;
    invoke<string[]>('list_input_devices')
      .then(setInputDevices)
      .catch(() => {})
      .finally(() => {
        inputDevicesRefreshRef.current.inFlight = false;
      });
  }, []);

  // Fetch the active mic and the full device list on launch (all platforms).
  useEffect(() => {
    invoke<string>('get_active_input_device').then(setActiveMic).catch(() => {});
    refreshInputDevices(true);
  }, [refreshInputDevices]);

  // Handle mic selection from the hardware bar dropdown.
  const handleMicChange = useCallback(async (name: string) => {
    const value = name || null; // empty string = system default
    setActiveMic(name || null);
    try {
      await invoke('set_input_device', { name: value });
      const store = await settingsStore();
      if (value) { await store.set('input_device', value); }
      else { await store.delete('input_device'); }
      await store.save();
      // Re-resolve the actual device name (in case "default" mapped to a real name)
      invoke<string>('get_active_input_device').then(setActiveMic).catch(() => {});
      refreshInputDevices(true);
    } catch (e) { log.error('Failed to set input device:', e); }
  }, [refreshInputDevices]);

  const macPermissions = useMacPermissions(isMac);
  const { accessibilityMissing, inputMonitoringMissing, refresh: refreshMacPermissions } = macPermissions;

  const [settingsModels, setSettingsModels] = useState<DownloadableModel[]>(MODELS);

  // --- Custom Hooks ---
  const { headerStatusMessage, headerStatusIsProcessing, setHeaderStatus } = useHeaderStatus();
  const {
    sessionState,
    setSessionPhase,
    setSessionNotice,
    setLastTranscript,
    setLatestLatency: setSessionLatency,
  } = useSessionState();
  useEffect(() => {
    if (micPermission !== "denied") return;
    setSessionNotice({
      level: "error",
      code: "mic_permission_denied",
      title: "Microphone permission is blocked",
      message: "Taurscribe cannot start recording until microphone access is granted in system settings.",
      sticky: true,
      actions: isMac ? [{
        id: "open-mic-settings",
        label: "Open Microphone Settings",
        onClick: () => { void invoke("open_microphone_settings"); },
      }] : undefined,
    });
  }, [micPermission, isMac, setSessionNotice]);
  useEffect(() => {
    if (micPermission === 'granted' && sessionState.notice?.code === 'mic_permission_denied') setSessionNotice(null);
  }, [micPermission, sessionState.notice?.code, setSessionNotice]);
  const {
    models, setModels, currentModel, setCurrentModel,
    graniteModels, setGraniteModels, currentGraniteModel, setCurrentGraniteModel,
    cohere2Models, setCohere2Models, currentCohere2Model, setCurrentCohere2Model,
    refreshModels,
  } = useModels(setHeaderStatus);

  // Factory: refreshes model status after a download event. `fallbackDownloaded`
  // is what we assume if the status check fails — true on success, false on failure.
  const makeDownloadStatusHandler = useCallback((fallbackDownloaded: boolean) => async (id: string) => {
    const [statuses] = await Promise.all([
      invoke<{ id: string; downloaded: boolean; verified: boolean }[]>("get_download_status", { modelIds: [id] }).catch(() => null),
      refreshModels(false),
    ]);
    const s = statuses?.find(x => x.id === id);
    setSettingsModels(prev => prev.map(m =>
      m.id === id ? { ...m, downloaded: s?.downloaded ?? fallbackDownloaded, verified: s?.verified ?? false } : m
    ));
  }, [refreshModels]);

  // Keep stable references so useDownloads doesn't re-subscribe its event
  // listener on every render (which would cause missed events).
  // NOTE: the ref is updated again after useEngineSwitch to include auto-load logic.
  const pendingAutoLoadModelIdRef = useRef<string | null>(null);
  // The model setup chose but couldn't switch to yet (still downloading). Unlike
  // a download from Settings, it becomes the model in use even on another engine.
  const setupModelIdRef = useRef<string | null>(null);
  const onModelDownloadedImpl = makeDownloadStatusHandler(true);
  const onModelDownloadedRef = useRef(onModelDownloadedImpl);
  const onModelDownloaded = useCallback((id: string) => onModelDownloadedRef.current(id), []);

  const onDownloadFailedImpl = useCallback(async (id: string) => {
    if (pendingAutoLoadModelIdRef.current === id) {
      pendingAutoLoadModelIdRef.current = null;
    }
    if (setupModelIdRef.current === id) setupModelIdRef.current = null;
    await makeDownloadStatusHandler(false)(id);
  }, [makeDownloadStatusHandler]);
  const onDownloadFailedRef = useRef(onDownloadFailedImpl);
  useEffect(() => {
    onDownloadFailedRef.current = onDownloadFailedImpl;
  }, [onDownloadFailedImpl]);
  const onDownloadFailed = useCallback((id: string) => onDownloadFailedRef.current(id), []);

  const { downloadProgress, handleDownload, handleCancelDownload } = useDownloads(onModelDownloaded, onDownloadFailed);
  const downloadProgressRef = useRef(downloadProgress);
  useEffect(() => { downloadProgressRef.current = downloadProgress; }, [downloadProgress]);


  const handleDownloadWithCoreml = (id: string, name: string) => {
    const engineForModel = getEngineForModelId(id);
    if (engineForModel) {
      pendingAutoLoadModelIdRef.current = id;
    }
    handleDownload(id, name);
  };

  const handleCancelDownloadWithSelection = (id: string) => {
    if (pendingAutoLoadModelIdRef.current === id) {
      pendingAutoLoadModelIdRef.current = null;
    }
    if (setupModelIdRef.current === id) setupModelIdRef.current = null;
    handleCancelDownload(id);
  };


  const {
    llmStatus, enableGrammarLM, setEnableGrammarLM, enableGrammarLMRef,
    enableDenoise, setEnableDenoise, enableDenoiseRef,
    enableOverlay, setEnableOverlay, enableOverlayRef,
    muteBackgroundAudio, setMuteBackgroundAudio, muteBackgroundAudioRef,
    transcriptionStyle, setTranscriptionStyle, transcriptionStyleRef,
    llmBackend, setLlmBackend,
    asrBackend, setAsrBackend,
    computeDevice, setComputeDevice,
    llmComputeDevice, setLlmComputeDevice,
  } = usePostProcessing(setHeaderStatus, () => setIsSettingsOpen(true), storeRef);


  const [libraryOpen,setLibraryOpen]=useState(false);
  const [libraryReview,setLibraryReview]=useState<number|null>(null);
  const [meetingFocus,setMeetingFocus]=useState<MeetingFocus|null>(null);
  const clearMeetingFocus=useCallback(()=>setMeetingFocus(null),[]);
  // A recording sent from Files to Meetings' import ("Process as meeting…").
  const [meetingImportRequest, setMeetingImportRequest] = useState<MeetingImportRequest | null>(null);
  const [fileFocus, setFileFocus] = useState<{ id: number; request: number } | null>(null);
  useEffect(()=>{const handler=(event:KeyboardEvent)=>{if((event.metaKey||event.ctrlKey)&&event.key.toLowerCase()==="k"){if(document.querySelector('[role="dialog"][aria-modal="true"]'))return;event.preventDefault();setLibraryOpen(true);}};window.addEventListener("keydown",handler);return()=>window.removeEventListener("keydown",handler);},[]);
  const appProfiles = useAppProfiles();
  const { volume, muted, setVolume, setMuted, playStart, playPaste, playError } = useSounds();

  const {
    dictionary, dictionaryRef, rememberCorrection, forgetLearned, addDictEntry, updateDictEntry, removeDictEntry,
    snippets, snippetsRef, addSnippet, updateSnippet, removeSnippet,
    customVocabulary, vocabularyRef, contextBiasEnabled,
    addVocabWord, removeVocabWord, addVocabPreset, clearVocab, setContextBiasEnabled,
    loadError: dictionaryLoadError, retryLoad: retryDictionaryLoad,
  } = usePersonalization();

  // useEngineSwitch must be declared before useRecording is *used* but after
  // useRecording is *called* (hooks cannot be moved past each other in call order).
  // We use a forwarded ref so useEngineSwitch can populate activeEngineRef and
  // setLoadedEngine before any handler runs — this is safe because React
  // guarantees handlers only fire after everything renders.
  const activeEngineForwarded = useRef<ASREngine>("whisper");
  const setLoadedEngineForwarded = useRef<(e: ASREngine | null) => void>(() => {});

  const {
    isRecording, isRecordingRef, isPaused, isProcessingTranscript, pendingDictations, waitingDictations, isVoiceEnrolling,
    isDualChannelRecording, isInPersonRecording, getRecordingMs, getLiveTranscript, hotkeyMayStop, overlaySession, dictationQueue,
    handleStartRecording, handleStopRecording, handleTranscriptionChunk, handleCancelRecording,
    handleAddBookmark, handlePauseRecording, handleResumeRecording,
  } = useRecording({
    activeEngineRef: activeEngineForwarded,
    models, graniteModels, cohere2Models, currentModel, currentGraniteModel, currentCohere2Model,
    asrBackend, isFileTranscribingRef: isFileJobTranscribingRef,
    setCurrentModel, setLoadedEngine: (e) => setLoadedEngineForwarded.current(e), enableGrammarLMRef,
    enableDenoiseRef, enableOverlayRef, muteBackgroundAudioRef, transcriptionStyleRef, setHeaderStatus, setTrayState, setIsSettingsOpen,
    openModelSettings: () => handleOpenSettingsTab('models'),
    playStart, playPaste, playError,
    dictionaryRef, snippetsRef, vocabularyRef, profilesRef: appProfiles.profilesRef,
    onHistorySaved: () => setHistoryRefreshKey(k => k + 1),
    setSessionPhase,
    setSessionNotice,
    setSessionTranscript: setLastTranscript,
    setSessionLatency,
  });

  // Covers banner, tray, auto-record, hotkey and external/native starts alike.
  useEffect(() => {
    if (isRecording && (isDualChannelRecording || isInPersonRecording)) setNavMode("meetings");
  }, [isRecording, isDualChannelRecording, isInPersonRecording]);

  const captureBusyRef = useSyncedRef(isRecording || isVoiceEnrolling);
  const {
    activeEngine, setActiveEngine, activeEngineRef,
    loadedEngine, setLoadedEngine,
    isLoading, setIsLoading, isLoadingRef,
    loadingTargetEngine,
    handleModelChange, handleSwitchToWhisper, handleSwitchToGranite, handleSwitchToCohere2,
    handleToggleAsrBackend,
  } = useEngineSwitch({
    models, graniteModels, cohere2Models,
    currentModel, currentGraniteModel, currentCohere2Model,
    setCurrentModel, setCurrentGraniteModel, setCurrentCohere2Model,
    setBackendInfo, storeRef, setHeaderStatus, setTrayState, asrBackend,
    setAsrBackend, computeDevice, setComputeDevice,
    isRecordingRef: captureBusyRef,
    isFileTranscribingRef: isFileJobTranscribingRef,
    downloadProgressRef,
    setSessionPhase,
    setSessionNotice,
  });
  // The launch load of the active engine's model: a dictation may start during
  // it (the backend shares the load), so it doesn't make recording "busy".
  const inFlightLoad = useInFlightLoad();
  const loadBlocksDictation = isLoading && !mayStartDuringLoad(inFlightLoad, activeEngine);

  // A recorded call stays the active call until it ends (see useActiveMeeting).
  const activeMeeting = useActiveMeeting(isRecording && isDualChannelRecording);
  const recordingMeeting = useRecordingMeeting(activeMeeting, isRecording && isDualChannelRecording, {
    // The call ended and nobody chose to keep going: stop and process it.
    onAutoStop: () => { void handleStopRecordingRef.current("the call ended"); },
  });

  useTraySync({
    meeting: recordingMeeting.meeting, callEnded: recordingMeeting.callEnded, activeMeeting,
    isRecording, isPaused, isProcessingTranscript, isFileTranscribing,
    notice: sessionState.notice, downloadProgress, settingsModels,
  });

  // The `taurscribe` CLI waits for this before sending a dictation start, which
  // the hotkey handler ignores while a model is loading (including at startup)
  // or the last dictation is still being transcribed, cleaned up and pasted.
  useEffect(() => {
    invoke("cli_ui_busy", {
      busy: loadBlocksDictation || isInitialLoading || isProcessingTranscript || isVoiceEnrolling,
    }).catch(() => {});
  }, [loadBlocksDictation, isInitialLoading, isProcessingTranscript, isVoiceEnrolling]);

  // Handle tray menu click "Record [Platform] Call"
  // Subscribed once: re-subscribing on every render (the handler changes each
  // render and unlisten is async) left several listeners live, and one click
  // started several recordings.
  useEffect(() => {
    const unlistenPromise = listen(EVENTS.startMeetingRecording, () => {
      void handleStartRecordingRef.current(false, "dual_channel");
    });
    return () => {
      unlistenPromise.then((unlisten) => unlisten());
    };
    // Subscribed once; the handler is read through its ref when the event fires
    // (the ref is declared further down, so it cannot be listed here).
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the handler is read through its ref
  }, []);

  // Tray menu "Ignore Meetings from <site>": the backend can't write settings.json.
  useEffect(() => {
    const unlistenPromise = listen<string>(EVENTS.ignoreMeetingSite, (event) => {
      if (event.payload) void ignoreSite(event.payload).catch(err => log.error("Failed to ignore the site:", err));
    });
    return () => {
      unlistenPromise.then((unlisten) => unlisten());
    };
  }, []);

  const meetingSpeechModels = useMemo(() => speechModelChoices(models, graniteModels, cohere2Models), [models, graniteModels, cohere2Models]);

  // Wire the forwarded refs so useRecording's handlers use the real values
  activeEngineForwarded.current = activeEngineRef.current;
  setLoadedEngineForwarded.current = setLoadedEngine;

  useEffect(() => {
    // A dictation started during the launch load shows as recording.
    if (isLoading && !isRecording) {
      setSessionPhase("loading_model");
      return;
    }
    if (isProcessingTranscript) {
      setSessionPhase("processing");
      return;
    }
    if (isRecording) {
      setSessionPhase(isPaused ? "paused" : "recording");
      return;
    }
    if (["loading_model", "recording", "paused", "processing"].includes(sessionState.phase)) {
      setSessionPhase("idle");
    }
  }, [isLoading, isProcessingTranscript, isRecording, isPaused, sessionState.phase, setSessionPhase]);

  // handleDeleteModel moved here so setLoadedEngine is in scope
  const handleDeleteModel = async (id: string, _name: string) => {
    // Settings passes catalog ids; currentModel holds Whisper's list id.
    const engineForModel = getEngineForModelId(id);
    const whisperId = engineForModel === "whisper" ? whisperListId(id) : null;
    const removesWhisper = whisperId !== null && whisperId === currentModel;
    const removesGranite = id === currentGraniteModel;
    const removesCohere2 = id === currentCohere2Model;
    const isActiveModel = removesWhisper || removesGranite || removesCohere2;
    if (isFileTranscribing && isActiveModel) {
      throw new Error("Cannot delete the active model while a file is being transcribed.");
    }
    try {
      const result = await invoke<CommandResult<string>>("delete_model", { modelId: id });
      if (!result.ok) {
        throw new Error(result.error?.message ?? "Failed to delete model");
      }
      setSettingsModels(prev => prev.map(m => m.id === id ? { ...m, downloaded: false, verified: false } : m));
      // Only the engine in use (or loaded) loses its model; another engine's pick just resets.
      if (isActiveModel && engineForModel !== null && (engineForModel === activeEngine || engineForModel === loadedEngine)) {
        setLoadedEngine(null);
        setSessionNotice({
          level: "warning",
          code: "model_missing",
          title: "Active model removed",
          message: "The active model was deleted. Choose another installed model or switch engines before recording again.",
          sticky: true,
        });
      }
      if (removesWhisper) setCurrentModel(null);
      if (removesGranite) setCurrentGraniteModel(null);
      if (removesCohere2) setCurrentCohere2Model(null);
      await refreshModels(false);
    } catch (e) {
      log.error("Failed to delete model", e);
      throw e;
    }
  };

  // ── Stable handler refs for useHotkeyListeners ──
  const handleStartRecordingRef = useSyncedRef(handleStartRecording);
  const handleStopRecordingRef = useSyncedRef(handleStopRecording);
  const hotkeyMayStopRef = useSyncedRef(hotkeyMayStop);
  const handleTranscriptionChunkRef = useSyncedRef(handleTranscriptionChunk);
  const asrModelCountsRef = useRef({
    whisper: 0,
    granite: 0,
    cohere2: 0,
  });
  asrModelCountsRef.current = {
    whisper: models.length,
    granite: graniteModels.length,
    cohere2: cohere2Models.length,
  };
  const isMeetingRecordingRef = useSyncedRef(isDualChannelRecording || isInPersonRecording);
  const playErrorRef = useSyncedRef(playError);
  const setHeaderStatusRef = useSyncedRef(setHeaderStatus);
  const startNoModelCtaAttention = useCallback(() => {
    if (noModelCtaTimerRef.current !== null) {
      clearTimeout(noModelCtaTimerRef.current);
      noModelCtaTimerRef.current = null;
    }
    setNoModelCtaAttention(true);
    noModelCtaTimerRef.current = setTimeout(() => {
      noModelCtaTimerRef.current = null;
      setNoModelCtaAttention(false);
    }, 2600);
  }, []);
  const triggerNoModelAttention = useCallback(() => {
    if (appHiddenRef.current) {
      pendingNoModelCtaPulseRef.current = true;
      return;
    }

    pendingNoModelCtaPulseRef.current = false;
    setFileMode(false);
    startNoModelCtaAttention();
  }, [startNoModelCtaAttention]);
  const triggerNoModelAttentionRef = useSyncedRef(triggerNoModelAttention);

  useEffect(() => {
    return () => {
      if (noModelCtaTimerRef.current !== null) {
        clearTimeout(noModelCtaTimerRef.current);
      }
    };
  }, []);

  // Tray "Load Model" runs the same load as the Load button.
  const loadActiveEngineRef = useRef<() => void>(() => {});
  useEffect(() => {
    const unlisten = listen(EVENTS.trayLoadModel, () => loadActiveEngineRef.current());
    return () => { unlisten.then(fn => fn()); };
  }, []);

  // Window restored from the tray
  useEffect(() => {
    const unlisten = listen(EVENTS.windowRestored, () => {
      appHiddenRef.current = false;
      if (pendingNoModelCtaPulseRef.current) {
        pendingNoModelCtaPulseRef.current = false;
        setFileMode(false);
        startNoModelCtaAttention();
      }
    });
    return () => { unlisten.then(fn => fn()); };
  }, [startNoModelCtaAttention]);

  // ── Hooks extracted from App.tsx ──
  useInitialLoad({
    setModels, setCurrentModel,
    setGraniteModels, setCurrentGraniteModel,
    setCohere2Models, setCurrentCohere2Model,
    setSettingsModels,
    setLoadedEngine, setActiveEngine, activeEngineRef,
    isLoadingRef, setIsLoading, setLoadingMessage,
    setBackendInfo, setHeaderStatus, setSessionNotice,
    setShowSetupWizard, setIsInitialLoading,
    setCloseBehavior,
    storeRef,
  });

  const meetingDictation = useMeetingDictation({ overlay: overlaySession, queue: dictationQueue, playErrorRef, setHeaderStatusRef,
    text: {
      dictionary: () => dictionaryRef.current ?? [], snippets: () => snippetsRef.current ?? [],
      cleanup: () => enableGrammarLMRef.current ? transcriptionStyleRef.current : null,
      profiles: () => appProfiles.profilesRef.current,
      onSaved: () => setHistoryRefreshKey(k => k + 1),
    } });
  const meetingDictationRef = useSyncedRef(meetingDictation);

  useHotkeyListeners({
    isRecordingRef,
    isMeetingRecordingRef,
    isLoadingRef,
    activeEngineRef,
    enableOverlayRef,
    asrModelCountsRef,
    handleStartRecordingRef,
    handleStopRecordingRef,
    hotkeyMayStopRef,
    meetingDictationRef,
    overlaySession,
    handleTranscriptionChunkRef,
    playErrorRef,
    setHeaderStatusRef,
    triggerNoModelAttentionRef,
    setLoadedEngine,
    silenceTimerRef,
    setShowSilenceWarning,
    refreshMacPermissions,
  });

  useModelsWatcher({ isSettingsOpen, refreshModels, downloadProgressRef, setSettingsModels });

  const {
    timeoutSeconds: autoUnloadTimeout,
    isMenuOpen: isAutoUnloadMenuOpen,
    setIsMenuOpen: setIsAutoUnloadMenuOpen,
    updateTimeout: handleUpdateAutoUnloadTimeout,
  } = useAutoUnload({
    setLoadedEngine,
    setHeaderStatus,
  });
  const closeAutoUnloadMenu = useCallback(() => setIsAutoUnloadMenuOpen(false), [setIsAutoUnloadMenuOpen]);

  // ── Small helpers (local, use hook outputs) ──
  const modelUnloadBusy = isInitialLoading || isLoading || isRecording || isProcessingTranscript
    || isFileTranscribing || isVoiceEnrolling || pendingDictations > 0;
  // Closed to the tray for a while with nothing running: render only what
  // works in the background, so the web process can give back the views' memory.
  const viewsParked = useWindowParked(modelUnloadBusy || isMeetingProcessing || isInPersonRecording
    || inPersonOpen || libraryReview !== null);
  const handleEjectModel = async () => {
    if (modelUnloadBusy || isLoadingRef.current || isUnloadingModelRef.current
      || !engineSelectionState?.can_unload_asr) return;
    isUnloadingModelRef.current = true;
    setIsUnloadingModel(true);
    try {
      setHeaderStatus("Unloading speech models…", 10_000);
      const result = await invoke<CommandResult<string>>("unload_current_model");
      if (!result.ok) {
        throw new Error(result.error?.message ?? "Failed to unload model");
      }
      setLoadedEngine(null);
      setEngineSelectionState(current => current ? {
        ...current, loaded_engine: null, loaded_model_id: null, asr_models_loaded: false,
      } : current);
      setHeaderStatus("Speech models unloaded — RAM freed. Models reload when needed.");
      try {
        const backend = await invoke<string>("get_backend_info");
        setBackendInfo(backend);
      } catch {
        /* keep previous hardware line */
      }
      await setTrayState("ready");
    } catch (e) {
      setHeaderStatus(`Failed to unload: ${e}`, 4000);
    } finally {
      isUnloadingModelRef.current = false;
      setIsUnloadingModel(false);
    }
  };

  const handleLoadActiveEngine = () => {
    if (activeEngine === "whisper") void handleSwitchToWhisper();
    else if (activeEngine === "granite") void handleSwitchToGranite();
    else void handleSwitchToCohere2();
  };
  loadActiveEngineRef.current = handleLoadActiveEngine;

  // Settings stays loaded after its first opening (its close animation runs after isOpen turns false).
  const [settingsLoaded, setSettingsLoaded] = useState(false);
  if (isSettingsOpen && !settingsLoaded) setSettingsLoaded(true);

  const refreshEngineSelectionState = useCallback(() => {
    invoke<EngineSelectionState>("get_engine_selection_state")
      .then(setEngineSelectionState)
      .catch(() => {});
  }, []);

  // Only shown in the window: refresh when it comes into view, and slowly while
  // it is visible. Model and job events update it in between.
  useEffect(() => {
    refreshEngineSelectionState();
    const whenVisible = () => { if (document.visibilityState === "visible") refreshEngineSelectionState(); };
    const timer = window.setInterval(whenVisible, 15_000);
    window.addEventListener("focus", refreshEngineSelectionState);
    document.addEventListener("visibilitychange", whenVisible);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", refreshEngineSelectionState);
      document.removeEventListener("visibilitychange", whenVisible);
    };
  }, [refreshEngineSelectionState]);

  // Jobs started by the CLI also reserve models. Disable immediately on their
  // lifecycle events; the native snapshot and unload gate remain authoritative.
  useEffect(() => {
    const blockUnload = () => setEngineSelectionState(current => current?.can_unload_asr
      ? { ...current, can_unload_asr: false } : current);
    const off = [
      listen(EVENTS.meetingProcessingStarted, blockUnload),
      listen(EVENTS.meetingProcessingFinished, refreshEngineSelectionState),
      // Auto-unload and model downloads/removals change what can be selected.
      listen(EVENTS.modelUnloaded, refreshEngineSelectionState),
      listen(EVENTS.modelsChanged, refreshEngineSelectionState),
      listen<{status: string}>(EVENTS.fileTranscriptionProgress, ({payload}) => {
        if (['done', 'error', 'cancelled'].includes(payload.status)) refreshEngineSelectionState();
        else blockUnload();
      }),
    ];
    return () => { off.forEach(p => p.then(unlisten => unlisten())); };
  }, [refreshEngineSelectionState]);

  useEffect(() => {
    refreshEngineSelectionState();
  }, [
    refreshEngineSelectionState,
    activeEngine,
    loadedEngine,
    currentModel,
    currentGraniteModel,
    currentCohere2Model,
    backendInfo,
    isLoading,
    isRecording,
    isProcessingTranscript,
  ]);

  // Auto-load newly downloaded model if it matches the active engine.
  // Status refresh is delegated to makeDownloadStatusHandler to avoid duplication.
  useEffect(() => {
    onModelDownloadedRef.current = async (id: string) => {
      // Reuse the factory for the status-refresh step (invoke + refreshModels + setSettingsModels)
      await makeDownloadStatusHandler(true)(id);

      const engineForModel = getEngineForModelId(id);
      const isExplicitSelection = pendingAutoLoadModelIdRef.current === id;
      if (isExplicitSelection) pendingAutoLoadModelIdRef.current = null;
      const chosenInSetup = setupModelIdRef.current === id;
      if (chosenInSetup) setupModelIdRef.current = null;

      // Downloads are named by catalog id; Whisper loads by list id (a CoreML
      // encoder download has none and loads nothing).
      const whisperId = engineForModel === 'whisper' ? whisperListId(id) : null;
      if (engineForModel === 'whisper' && !whisperId) return;
      const load = () => engineForModel === 'whisper' ? handleModelChange(whisperId!)
        : engineForModel === 'granite' ? handleSwitchToGranite(id)
        : handleSwitchToCohere2(id);
      if (chosenInSetup && engineForModel && !isLoadingRef.current) {
        await load();
        return;
      }
      if (engineForModel && engineForModel === activeEngineRef.current && !isLoadingRef.current) {
        if (isExplicitSelection) {
          await load();
          return;
        }
        if (loadedEngine) return;
        void load();
      }
    };
  }, [handleModelChange, handleSwitchToGranite, handleSwitchToCohere2, loadedEngine, refreshModels, makeDownloadStatusHandler, activeEngineRef, isLoadingRef]);






  // Quiet time is normal in meetings; this hint belongs only to dictation.
  useEffect(() => {
    if (!isRecording || isDualChannelRecording || isInPersonRecording) {
      if (silenceTimerRef.current) {
        clearTimeout(silenceTimerRef.current);
        silenceTimerRef.current = null;
      }
      setShowSilenceWarning(false);
    }
  }, [isRecording, isDualChannelRecording, isInPersonRecording]);

  const activeSpeechModelId = { whisper: currentModel, granite: currentGraniteModel, cohere2: currentCohere2Model }[activeEngine];

  // --- Derived UI state ---
  const noWhisperModel = models.length === 0;
  const noGraniteModel = graniteModels.length === 0;
  const noCohere2Model = cohere2Models.length === 0;
  const noAnyAsrModel = noWhisperModel && noGraniteModel && noCohere2Model;
  const activeEngineHasNoModel =
    (activeEngine === "whisper" && noWhisperModel) ||
    (activeEngine === "granite" && noGraniteModel) ||
    (activeEngine === "cohere2" && noCohere2Model);
  const noModel = activeEngineHasNoModel;
  const noLlm = llmStatus === "Not Downloaded";
  const downloadProgressKeys = useMemo(() => Object.keys(downloadProgress), [downloadProgress]);
  const isWhisperDownloading = useMemo(
    () => downloadProgressKeys.some((key) => key.startsWith("whisper-")),
    [downloadProgressKeys],
  );
  const isGraniteDownloading = useMemo(
    () => downloadProgressKeys.some((key) => key.startsWith("granite")),
    [downloadProgressKeys],
  );
  const isCohere2Downloading = useMemo(
    () => downloadProgressKeys.some((key) => key.startsWith("cohere-transcribe")),
    [downloadProgressKeys],
  );
  const recordBtnBusy = loadBlocksDictation || isProcessingTranscript || isVoiceEnrolling;
  const loadControlsBusy = modelUnloadBusy || isUnloadingModel;
  // A meeting can record with another engine's model: Stop must keep working.
  const recordNeedsModel = noModel && !isRecording;
  const recordBtnClass =
    recordNeedsModel ? "record-btn disabled" :
      isMeetingImporting ? "record-btn disabled" :
        isRecording ? "record-btn recording" :
          recordBtnBusy ? "record-btn processing" :
            "record-btn idle";
  const recordBtnLabel =
    recordNeedsModel ? "Record" :
      isMeetingImporting ? "Busy" :
        isRecording ? "Stop" :
          recordBtnBusy ? "Working…" : "Record";
  const recordBtnAriaLabel =
    recordNeedsModel ? "Download a model first in Settings" :
      isMeetingImporting ? "Wait for the meeting import to finish" :
        isRecording ? "Stop recording" :
          recordBtnBusy ? "Please wait…" :
            "Start recording (REC)";
  const recordBtnDisabled = isVoiceEnrolling || isMeetingImporting || (loadBlocksDictation && !isRecording) || isProcessingTranscript;

  const onRecordClick = () => {
    if (recordNeedsModel) { setIsSettingsOpen(true); return; }
    if (isRecording) handleStopRecording();
    else handleStartRecording(false, "mic");
  };

  const engineChipMeta = useMemo(() => {
    if (activeEngine === "whisper") {
      const label = "Whisper";
      const color = "var(--whisper-color)";
      if (isLoading && loadingTargetEngine === "whisper") return { label, color, model: "Loading…" };
      if (isWhisperDownloading) return { label, color, model: "Downloading…" };
      if (models.length === 0) return { label, color, model: "No model" };
      const m = models.find(x => x.id === currentModel);
      return { label, color, model: m ? beautifyModelName(m.display_name) : "None" };
    }
    if (activeEngine === "granite") {
      const label = "Granite";
      const color = "var(--granite-color)";
      if (isLoading && loadingTargetEngine === "granite") return { label, color, model: "Loading…" };
      if (isGraniteDownloading) return { label, color, model: "Downloading…" };
      if (graniteModels.length === 0) return { label, color, model: "No model" };
      const m = graniteModels.find(x => x.id === currentGraniteModel) ?? graniteModels[0];
      return { label, color, model: beautifyModelName(m.display_name) };
    }
    const label = "Cohere Transcribe";
    const color = "var(--cohere-color)";
    if (isLoading && loadingTargetEngine === "cohere2") return { label, color, model: "Loading…" };
    if (isCohere2Downloading) return { label, color, model: "Downloading…" };
    if (cohere2Models.length === 0) return { label, color, model: "No model" };
    const m = cohere2Models.find(x => x.id === currentCohere2Model) ?? cohere2Models[0];
    return { label, color, model: m.display_name };
  }, [activeEngine, isLoading, loadingTargetEngine, isWhisperDownloading, isGraniteDownloading, isCohere2Downloading,
      models, currentModel, graniteModels, currentGraniteModel, cohere2Models, currentCohere2Model]);

  // The family name is enough everywhere but Settings; the full model name is
  // in the tooltip. Whisper adds its size only when there's more than one.
  const engineShortName = activeEngine === "cohere2" ? "Cohere"
    : activeEngine === "whisper" && models.length > 1 && !/…|^No model$|^None$/.test(engineChipMeta.model)
      ? `Whisper ${engineChipMeta.model.replace(/^Whisper\s*/i, "")}`
      : engineChipMeta.label;

  const recordReadinessMeta = useMemo(() => {
    const loadedEngineName = engineSelectionState?.loaded_engine as ASREngine | null | undefined;
    const activeModelLoaded = loadedEngineName === activeEngine && !!engineSelectionState?.loaded_model_id;
    const selectedOrLoadedModelId =
      activeModelLoaded
        ? engineSelectionState?.loaded_model_id
        : engineSelectionState?.selected_model_id;
    const findModelName = () => {
      if (activeEngine === "whisper") {
        const m = models.find(x => x.id === selectedOrLoadedModelId) ?? models.find(x => x.id === currentModel);
        return m ? beautifyModelName(m.display_name) : engineChipMeta.model;
      }
      if (activeEngine === "granite") {
        const m = graniteModels.find(x => x.id === selectedOrLoadedModelId) ?? graniteModels.find(x => x.id === currentGraniteModel) ?? graniteModels[0];
        return m ? beautifyModelName(m.display_name) : engineChipMeta.model;
      }
      const m = cohere2Models.find(x => x.id === selectedOrLoadedModelId) ?? cohere2Models.find(x => x.id === currentCohere2Model) ?? cohere2Models[0];
      return m ? m.display_name : engineChipMeta.model;
    };

    const backend = activeModelLoaded
      ? (engineSelectionState?.backend || backendInfo || "Unknown")
      : asrBackend === "gpu"
        ? "GPU pref"
        : "CPU pref";
    const backendKey = backend.toLowerCase().replace(/[^a-z0-9]+/g, "-");
    const phase = isLoading || engineSelectionState?.engine_loading
      ? "LOADING"
      : isRecording
        ? "RECORDING"
        : isProcessingTranscript
          ? "PROCESSING"
          : noModel
            ? "NO MODEL"
            : activeModelLoaded
              ? "READY"
              : "LOAD REQUIRED";

    return {
      phase,
      backend,
      backendKey,
      model: findModelName(),
      activeModelLoaded,
    };
  }, [
    engineSelectionState,
    activeEngine,
    models,
    currentModel,
    graniteModels,
    currentGraniteModel,
    cohere2Models,
    currentCohere2Model,
    engineChipMeta.model,
    backendInfo,
    asrBackend,
    isLoading,
    isRecording,
    isProcessingTranscript,
    noModel,
  ]);

  const handleOpenSettingsTab = useCallback((tab?: string) => {
    setSettingsInitialTab(tab);
    setIsSettingsOpen(true);
  }, []);

  const openModelSettingsForEngine = useCallback((engine: ASREngine) => {
    setSettingsInitialTab('models');
    // Granite is no longer offered: a link to download it lands on Cohere Transcribe.
    setSettingsScrollTarget(engine === "granite" && graniteModels.length === 0 ? "cohere2" : engine);
    setIsSettingsOpen(true);
  }, [graniteModels.length]);

  const handleCloseSettings = useCallback(() => {
    setIsSettingsOpen(false);
    // Refresh the mic dropdown in case the user changed the device in Settings.
    invoke<string>('get_active_input_device').then(setActiveMic).catch(() => {});
    refreshInputDevices(true);
  }, [refreshInputDevices]);

  useEffect(() => {
    if (!activeEngineHasNoModel && sessionState.notice?.code === "model_missing") {
      setSessionNotice(null);
    }
  }, [activeEngineHasNoModel, sessionState.notice?.code, setSessionNotice]);

  // Engine names are plain text: engines are metadata, not colour-coded categories.
  // The last message stays while the rail fades away, instead of vanishing first.
  const lastStatusRef = useRef("");
  if (headerStatusMessage) lastStatusRef.current = headerStatusMessage;
  const statusPresence = usePresence(headerStatusMessage !== null, EXIT_MS);
  const colorizedStatus = headerStatusMessage ?? lastStatusRef.current;

  // FlowScribe chosen in setup is turned on once its download finishes.
  const [flowScribeWanted, setFlowScribeWanted] = useState(false);
  useEffect(() => {
    if (!flowScribeWanted) return;
    if (settingsModels.some(m => m.id === FLOWSCRIBE_MODEL_ID && m.downloaded)) {
      setFlowScribeWanted(false);
      setEnableGrammarLM(true);
    }
  }, [flowScribeWanted, settingsModels, setEnableGrammarLM]);

  // The speech model in use, as the models list names it, for setup opened again.
  const setupCurrentModel = useMemo(() => {
    const id = activeSpeechModelId;
    if (!id) return undefined;
    const settingsId = activeEngine === "whisper" ? whisperCatalogId(id) : id;
    const entry = settingsModels.find(m => m.id === settingsId);
    if (!entry?.downloaded) return undefined;
    const name = entry.name.toLowerCase().includes(entry.type.toLowerCase()) ? entry.name : `${entry.type} ${entry.name}`;
    return { id: settingsId, name };
  }, [activeEngine, activeSpeechModelId, settingsModels]);

  useEffect(() => {
    // A queued job that finishes or is cancelled leaves the running one going.
    let activeJob: string | undefined;
    const unlisten = [
      listen<{ job_id?: string } | null>(EVENTS.meetingProcessingStarted, e => {
        activeJob = e.payload?.job_id;
        setIsMeetingProcessing(true);
      }),
      listen<{ job_id?: string } | null>(EVENTS.meetingProcessingFinished, e => {
        const jobId = e.payload?.job_id;
        if (jobId && activeJob && jobId !== activeJob) return;
        activeJob = undefined;
        setIsMeetingProcessing(false);
      }),
    ];
    return () => { unlisten.forEach(p => p.then(fn => fn()).catch(() => {})); };
  }, []);

  // "Use" on a downloaded speech model in Settings › Models (a catalog id).
  const handleUseSpeechModel = useCallback((modelId: string) => {
    const engine = getEngineForModelId(modelId);
    const whisperId = engine === "whisper" ? whisperListId(modelId) : null;
    if (whisperId) void handleModelChange(whisperId);
    else if (engine === "granite") void handleSwitchToGranite(modelId);
    else if (engine === "cohere2") void handleSwitchToCohere2(modelId);
  }, [handleModelChange, handleSwitchToGranite, handleSwitchToCohere2]);

  const handleSetupComplete = useCallback(({ openSettings, useCase, modelId, pendingModelId, uses, enableFlowScribe }: SetupResult) => {
    // Every value is set before the file is saved. With no store from launch
    // (it failed to load), load it now, or setup would show again next launch.
    void (async () => {
      const store = storeRef.current ?? await settingsStore();
      await store.set("setup_complete", true);
      await store.set("onboarding_use_case", useCase);
      if (uses) await store.set("onboarding_uses", uses);
      await store.save();
    })().catch(log.error);
    setShowSetupWizard(false);
    setSetupRerun(false);
    if (enableFlowScribe) setFlowScribeWanted(true);
    // Setup opened again from Settings starts from the current choice, so off here was switched off.
    else if (enableGrammarLM) setEnableGrammarLM(false);
    // Start on the model the wizard recommended and showed as ready; switching
    // to it also saves it as the active engine.
    if (modelId) handleUseSpeechModel(modelId);
    setupModelIdRef.current = pendingModelId ?? null;
    if (openSettings) {
      setSettingsInitialTab("models");
      setIsSettingsOpen(true);
    }
  }, [handleUseSpeechModel, enableGrammarLM, setEnableGrammarLM]);

  // The three speech choices for this computer, as Settings › Models shows them.
  const speechMachine = useSpeechMachine();
  const speechOffer = useMemo(
    () => speechMachine ? speechChoices(settingsModels, speechMachine) : undefined,
    [speechMachine, settingsModels],
  );

  useEffect(() => {
    (window as Window & { __TAURSCRIBE_TEST__?: Record<string, (...args: never[]) => unknown> }).__TAURSCRIBE_TEST__ = {
      getActiveMeeting: () => activeMeeting,
      isRecording: () => isRecording,
      isDualChannel: () => isDualChannelRecording,
      getNavMode: () => navMode,
      setNavMode: (mode: NavMode) => setNavMode(mode),
      startDualRecording: () => handleStartRecording(false, "dual_channel"),
      stopRecording: () => handleStopRecording(),
      openSettings: () => setIsSettingsOpen(true),
      completeSetup: (result: SetupResult) => handleSetupComplete(result),
    };
  }, [activeMeeting, isRecording, isDualChannelRecording, navMode, handleStartRecording, handleStopRecording, handleSetupComplete]);

  const silencePresence = usePresence(showSilenceWarning && isRecording && !isPaused && !isDualChannelRecording && !isInPersonRecording, EXIT_MS);

  if (showSetupWizard === null) {
    return (
      <div className="app-loading" style={{ minHeight: "100vh", display: "flex", alignItems: "center", justifyContent: "center", background: "var(--bg-primary, #000000)", color: "var(--text-secondary)" }}>
        Loading…
      </div>
    );
  }

  if (showSetupWizard === true) {
    return (
      <SetupWizard
        onComplete={handleSetupComplete}
        handleDownload={handleDownloadWithCoreml}
        handleCancelDownload={handleCancelDownloadWithSelection}
        downloadProgress={downloadProgress}
        settingsModels={settingsModels}
        enableDenoise={enableDenoise}
        setEnableDenoise={setEnableDenoise}
        enableOverlay={enableOverlay}
        setEnableOverlay={setEnableOverlay}
        muteBackgroundAudio={muteBackgroundAudio}
        setMuteBackgroundAudio={setMuteBackgroundAudio}
        transcriptionStyle={transcriptionStyle}
        setTranscriptionStyle={setTranscriptionStyle}
        flowScribeOn={enableGrammarLM}
        currentModel={setupRerun ? setupCurrentModel : undefined}
        notice={sessionState.notice}
        onTryModel={handleUseSpeechModel}
      />
    );
  }

  const captureControls = (
            <div className={`bottom-bar${navMode === "files" ? " bottom-bar--files" : ` dictation-card${isRecording ? " dictation-card--live" : isProcessingTranscript ? " dictation-card--working" : ""}`}`}>
              {navMode === "mic" && <DictationStatus isRecording={isRecording} isPaused={isPaused}
                isProcessing={isProcessingTranscript} pendingCount={pendingDictations} waitingCount={waitingDictations} getRecordingMs={getRecordingMs}
                message={isRecording ? null : headerStatusMessage} noModel={noModel} />}
              <div className="bottom-left">
              {/* Microphone selector — lists all available input devices;
                  selecting one persists the choice to settings.json.
                  Files mode keeps only the engine/model controls. */}
              {navMode === "mic" && (
              <div className="bottom-left-status-row">
                <div className="mic-selector-bar">
                  <svg className="mic-selector-icon" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                    <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
                    <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                    <line x1="12" y1="19" x2="12" y2="23" />
                    <line x1="8" y1="23" x2="16" y2="23" />
                  </svg>
                  <select
                    id="mic-selector-dropdown"
                    data-testid="mic-selector-dropdown"
                    className="mic-selector-dropdown"
                    aria-label="Input device"
                    title={activeMic || "System default microphone"}
                    value={activeMic ?? ''}
                    onChange={(e) => handleMicChange(e.target.value)}
                    onFocus={() => refreshInputDevices(false)}
                    onMouseEnter={() => refreshInputDevices(false)}
                  >
                    <option value="">System Default</option>
                    {inputDevices.map((d) => (
                      <option key={d} value={d}>{d}</option>
                    ))}
                  </select>
                </div>

                {isDualChannelRecording && isRecording && (
                  <div
                    id="dual-channel-active-badge"
                    data-testid="dual-channel-active-badge"
                    className="dual-channel-active-badge"
                    title="Recording Dual-Channel: Mic (CH1) + System Loopback (CH2)"
                    role="status"
                    aria-label="Dual-Channel Audio Active"
                  >
                    <span className="dual-channel-dot" />
                    <span className="dual-channel-text">DUAL-CH</span>
                    <DualChannelLevels />
                  </div>
                )}
              </div>
              )}

              <button
                type="button"
                id="engine-chip-button"
                data-testid="engine-chip-button"
                className="engine-chip"
                onClick={() => setIsEnginePickerOpen(o => !o)}
                title={`${engineChipMeta.label} · ${engineChipMeta.model}`}
                aria-label={`${engineShortName}. Switch engine or model; status ${recordReadinessMeta.phase}`}
                aria-expanded={isEnginePickerOpen}
                aria-haspopup="dialog"
              >
                {/* Ready and idle are the normal states and say nothing; the
                    dot only marks something in progress. */}
                {((isLoading && loadingTargetEngine === activeEngine) || isProcessingTranscript) && (
                  <span className="eng-status-dot eng-status-dot--loading" aria-hidden="true" />
                )}
                <span className="eng-chip-label">Model</span>
                <span className="eng-chip-text">{engineShortName}</span>
                {navMode === "files" && computeLabel(recordReadinessMeta.backend) && <span className={`eng-chip-backend eng-chip-backend--${recordReadinessMeta.backendKey}`}
                  title={`Runs on ${recordReadinessMeta.backend}`}>
                  · {computeLabel(recordReadinessMeta.backend)}
                </span>}
                <span className={`eng-chip-state eng-chip-state--${recordReadinessMeta.phase.toLowerCase().replace(/[^a-z]+/g, "-")}`}>
                  · {modelStateLabel(recordReadinessMeta.phase, navMode === "files" ? "files" : "mic")}
                </span>
                <span className="eng-chip-caret" aria-hidden="true">▾</span>
              </button>
              <SpeechModelUnloadButton
                loaded={engineSelectionState?.asr_models_loaded === true}
                available={engineSelectionState?.can_unload_asr === true}
                busy={modelUnloadBusy} unloading={isUnloadingModel}
                onUnload={() => { void handleEjectModel(); }} />
              {navMode === "mic" && (
                <button
                  type="button"
                  role="switch"
                  id="dictation-cleanup-toggle"
                  data-testid="dictation-cleanup-toggle"
                  className="dictation-cleanup"
                  aria-checked={enableGrammarLM && !noLlm}
                  aria-label="Grammar LLM cleanup"
                  disabled={llmStatus === "Loading..."}
                  title={noLlm ? "Download FlowScribe to clean up dictations"
                    : enableGrammarLM ? `Cleanup is on (${transcriptionStyle}). Click to turn it off.`
                    : "Cleanup is off. Click to fix grammar and punctuation after each dictation."}
                  onClick={() => noLlm ? handleOpenSettingsTab("models") : setEnableGrammarLM(!enableGrammarLM)}
                >
                  <span className="dictation-cleanup-track" aria-hidden="true"><i /></span>
                  Cleanup
                  {enableGrammarLM && !noLlm && <span className="dictation-cleanup-style">{transcriptionStyle}</span>}
                  {llmStatus === "Loading..." && <span className="dictation-cleanup-style">loading…</span>}
                </button>
              )}

              {/* Load / unload toggle — hidden while busy (its space kept, so the
                  bar doesn't jump when recording starts or a model loads), and
                  absent while the active engine has no installed model to load. */}
              {navMode === "files" && <div
                className={`load-eject-slot${loadControlsBusy ? " load-eject-slot--busy" : ""}`}
                inert={loadControlsBusy}
              >
              {(
                loadedEngine === activeEngine ? (
                  <div className="load-eject-group">
                    <button
                      ref={autoUnloadAnchorRef}
                      type="button"
                      id="auto-unload-timer-btn"
                      data-testid="auto-unload-timer-btn"
                      className={`auto-unload-timer-btn${isAutoUnloadMenuOpen ? " auto-unload-timer-btn--active" : ""}`}
                      onClick={() => setIsAutoUnloadMenuOpen(!isAutoUnloadMenuOpen)}
                      title={`Unload the model after ${formatTimeoutLabel(autoUnloadTimeout)} idle (click to change)`}
                      aria-label="Configure model memory auto-unload"
                    >
                      <IconClock size={12} className="auto-unload-pill-icon" aria-hidden="true" />
                      <span className="auto-unload-pill-text">{autoUnloadPillLabel(autoUnloadTimeout)}</span>
                      <span className="auto-unload-pill-caret" aria-hidden="true">▾</span>
                    </button>

                    <Menu anchorRef={autoUnloadAnchorRef} open={isAutoUnloadMenuOpen && !loadControlsBusy} onClose={closeAutoUnloadMenu}
                      id="auto-unload-menu" testId="auto-unload-menu" className="auto-unload-menu" label="Model memory retention options">
                          <div className="auto-unload-menu-header">
                            <span className="auto-unload-menu-title">Model Memory & Auto-Unload</span>
                          </div>

                          <button
                            type="button"
                            role="menuitem"
                            id="auto-unload-eject-btn"
                            data-testid="auto-unload-eject-btn"
                            className="auto-unload-eject-action"
                            disabled={modelUnloadBusy || isUnloadingModel || engineSelectionState?.can_unload_asr !== true}
                            onClick={() => {
                              setIsAutoUnloadMenuOpen(false);
                              void handleEjectModel();
                            }}
                          >
                            <IconEject size={13} />
                            <span>Free memory now</span>
                          </button>

                          <div className="auto-unload-menu-divider" />
                          <div className="auto-unload-menu-section-label">Keep model loaded in memory:</div>

                          {AUTO_UNLOAD_OPTIONS.map((opt) => (
                            <button
                              key={opt.value}
                              type="button"
                              role="menuitemradio"
                              aria-checked={autoUnloadTimeout === opt.value}
                              id={`auto-unload-option-${opt.value}`}
                              data-testid={`auto-unload-option-${opt.value}`}
                              className={`auto-unload-menu-item${autoUnloadTimeout === opt.value ? " auto-unload-menu-item--selected" : ""}`}
                              onClick={() => {
                                void handleUpdateAutoUnloadTimeout(opt.value);
                                setIsAutoUnloadMenuOpen(false);
                              }}
                            >
                              <div className="auto-unload-item-info">
                                <span className="auto-unload-item-label">{opt.label}</span>
                                <span className="auto-unload-item-desc">{opt.description}</span>
                              </div>
                              {autoUnloadTimeout === opt.value && (
                                <span className="auto-unload-item-check" aria-hidden="true">✓</span>
                              )}
                            </button>
                          ))}
                    </Menu>
                  </div>
                ) : (
                  (activeEngine === "whisper" ? !noWhisperModel :
                   activeEngine === "granite" ? !noGraniteModel :
                   !noCohere2Model) && (
                    <button
                      type="button"
                      id="model-load-btn"
                      data-testid="model-load-btn"
                      className="load-eject-btn load-eject-btn--load"
                      onClick={handleLoadActiveEngine}
                      title="Load model"
                      aria-label="Load model"
                    >
                      <IconBolt size={14} />
                    </button>
                  )
                )
              )}
              </div>}

              {isEnginePickerOpen && (
                <EnginePicker
                  activeEngine={activeEngine}
                  loadedEngine={engineSelectionState ? engineSelectionState.loaded_engine as ASREngine | null : loadedEngine}
                  loadedModelId={engineSelectionState?.loaded_model_id}
                  loadingTargetEngine={loadingTargetEngine}
                  models={models}
                  currentModel={currentModel}
                  graniteModels={graniteModels}
                  currentGraniteModel={currentGraniteModel}
                  cohere2Models={cohere2Models}
                  currentCohere2Model={currentCohere2Model}
                  downloadProgress={downloadProgress}
                  isWhisperDownloading={isWhisperDownloading}
                  isGraniteDownloading={isGraniteDownloading}
                  isCohere2Downloading={isCohere2Downloading}
                  disabled={isRecording || isMeetingImporting}
                  onSelectWhisperModel={(id) => handleModelChange(id)}
                  onSelectGraniteModel={(id) => { void handleSwitchToGranite(id); }}
                  onSelectCohere2Model={(id) => { void handleSwitchToCohere2(id); }}
                  onUnload={handleEjectModel}
                  unloadDisabled={modelUnloadBusy || isUnloadingModel || engineSelectionState?.can_unload_asr !== true}
                  onOpenDownloads={openModelSettingsForEngine}
                  onClose={() => setIsEnginePickerOpen(false)}
                  choices={speechOffer?.choices}
                  moreModels={speechOffer?.more}
                  onDownload={handleDownloadWithCoreml}
                  onCancelDownload={handleCancelDownloadWithSelection}
                />
              )}
            </div>

            {navMode === "mic" && (
            <div className="record-btn-wrap">
              <button
                type="button"
                id="record-button"
                data-testid="record-button"
                aria-pressed={isRecording}
                aria-label={recordBtnAriaLabel}
                className={recordBtnClass}
                disabled={recordNeedsModel || recordBtnDisabled}
                onClick={onRecordClick}
                title={recordNeedsModel ? "Download a model first in Settings" : isMeetingImporting ? "Wait for the meeting import to finish" : recordBtnBusy ? "Please wait…" : isRecording ? "Stop recording" : "Start recording"}
              >
                {recordBtnLabel}
              </button>
            </div>
            )}

          </div>
  );

  return (
    <>
      <TitleBar
        meeting={recordingMeeting.meeting}
        isRecording={isRecording}
        isDualChannelRecording={isDualChannelRecording}
        onStartDualRecording={() => handleStartRecording(false, "dual_channel")}
      />
      <div className={`app-body${navMode === "meetings" ? " app-body--meetings" : ""}`}>
        <main className={`container${containerBooting ? " container--booting" : ""}`}>
          <div>
            {/* One setup card for microphone, shortcut and pasting (macOS). */}
            {isMac && micPermission !== null && !setupProgress({ mic: micPermission, shortcutMissing: inputMonitoringMissing, pastingMissing: accessibilityMissing }).complete
              && !(macPermissions.dismissedForLaunch && microphoneAccess.dismissed) && (
              <SetupChecklist
                state={{ mic: micPermission, micBusy: microphoneAccess.requesting, micError: microphoneAccess.error,
                  shortcutMissing: inputMonitoringMissing, pastingMissing: accessibilityMissing,
                  permissionBusy: macPermissions.busy, askedPermissions: macPermissions.asked }}
                onMic={() => void microphoneAccess.request()}
                onMicSettings={() => { void invoke('open_microphone_settings').catch(() => {}); }}
                onMicRecheck={() => void microphoneAccess.recheck()}
                onAllow={kind => void macPermissions.allow(kind)}
                onRestart={() => { void invoke('relaunch_app').catch(() => {}); }}
                onDismiss={() => { macPermissions.dismiss(); microphoneAccess.dismiss(); }}
              />
            )}

            {silencePresence.render && (
              <div
                id="silence-warning-banner"
                data-testid="silence-warning-banner"
                className={`silence-banner${leavingClass(silencePresence.leaving)}`}
                role="alert"
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" style={{ flexShrink: 0 }}>
                  <line x1="1" y1="1" x2="23" y2="23" />
                  <path d="M9 9v3a3 3 0 0 0 5.12 2.12M15 9.34V4a3 3 0 0 0-5.94-.6" />
                  <path d="M17 16.95A7 7 0 0 1 5 12v-2m14 0v2a7 7 0 0 1-.11 1.23" />
                  <line x1="12" y1="19" x2="12" y2="23" />
                  <line x1="8" y1="23" x2="16" y2="23" />
                </svg>
                <span>No audio detected — is your mic muted or the wrong device selected?</span>
                <button
                  type="button"
                  id="dismiss-silence-banner-btn"
                  data-testid="dismiss-silence-banner-btn"
                  className="silence-banner-dismiss"
                  onClick={() => setShowSilenceWarning(false)}
                  aria-label="Dismiss silence warning"
                >
                  ✕
                </button>
              </div>
            )}

            <UpdateBanner />

            <MeetingBanner
              meeting={activeMeeting}
              isRecording={isRecording}
              isDictating={isRecording && !isDualChannelRecording && !isInPersonRecording}
              isProcessing={isVoiceEnrolling}
              onStartDualRecording={() => handleStartRecording(false, "dual_channel")}
              onDiscardRecording={() => { void handleCancelRecording(); }}
              suppressBanner={navMode === "meetings"}
            />
          </div>

          {!viewsParked && (<>
          {/* Mode toggle (Mic / Meetings / Files) — top bar with Settings shortcut */}
          <div className="mode-toggle-row">
            <div
              id="mode-toggle-group"
              data-testid="mode-toggle-group"
              ref={modeToggleRef}
              className="mode-toggle"
              role="radiogroup"
              aria-label="Input mode"
            >
              <span
                className="mode-toggle-indicator"
                aria-hidden="true"
                style={{
                  transform: `translateX(${modeIndicator.left}px)`,
                  width: modeIndicator.width,
                  opacity: modeIndicator.ready ? 1 : 0,
                }}
              />
              <button
                type="button"
                id="mode-toggle-mic"
                data-testid="mode-toggle-mic"
                role="radio"
                aria-checked={navMode === "mic"}
                aria-label="Microphone dictation mode"
                className={`mode-toggle-btn${navMode === "mic" ? " mode-toggle-btn--active" : ""}`}
                onClick={() => setNavMode("mic")}
              >
                <IconMic size={13} /> Mic
              </button>
              <button
                type="button"
                id="mode-toggle-meetings"
                data-testid="mode-toggle-meetings"
                role="radio"
                aria-checked={navMode === "meetings"}
                aria-label="Meeting detection and dual-channel recording mode"
                className={`mode-toggle-btn${navMode === "meetings" ? " mode-toggle-btn--active" : ""}`}
                onClick={() => setNavMode("meetings")}
              >
                <IconVideo size={13} /> Meetings
                {activeMeeting && (
                  <span className="mode-toggle-meeting-dot" title="Active Meeting Detected" />
                )}
              </button>
              <button
                type="button"
                id="mode-toggle-files"
                data-testid="mode-toggle-files"
                role="radio"
                aria-checked={navMode === "files"}
                aria-label="File transcription mode"
                className={`mode-toggle-btn${navMode === "files" ? " mode-toggle-btn--active" : ""}`}
                onClick={() => setNavMode("files")}
              >
                <IconFileText size={13} /> Files
              </button>
            </div>

            <div className="top-actions">
              <button type="button" id="library-search-open" data-testid="library-search-open" className="library-search-trigger" title={`Search library (${isMac ? "⌘K" : "Ctrl+K"})`} aria-label="Search library" aria-keyshortcuts={isMac ? "Meta+K" : "Control+K"} onClick={()=>setLibraryOpen(true)}>
                <IconSearch size={13} />
                <span>Search</span>
                <kbd aria-hidden="true">{isMac ? "⌘K" : "Ctrl K"}</kbd>
              </button>
              <SyncButton onOpenSettings={() => handleOpenSettingsTab("sync")} />
              <button
                type="button"
                id="quick-settings-btn"
                data-testid="quick-settings-btn"
                className="top-settings-btn"
                onClick={() => setQuickOpen(o => !o)}
                title="Quick settings"
                aria-label="Quick settings"
                aria-expanded={quickOpen}
                aria-controls="quick-settings"
              >
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
                  <path d="M4 7h10M18 7h2M4 17h4M12 17h8" /><circle cx="16" cy="7" r="2" /><circle cx="10" cy="17" r="2" />
                </svg>
              </button>
              <button
                type="button"
                id="settings-open-btn"
                data-testid="settings-open-btn"
                className="top-settings-btn"
                onClick={() => setIsSettingsOpen(true)}
                title="Settings"
                aria-label="Settings"
              >
                <IconSettings size={14} />
              </button>
            </div>
          </div>

          {navMode !== "mic" && <div className={`app-status-rail${headerStatusMessage ? " app-status-rail--visible" : ""}`}>
            {statusPresence.render && (
              <span
                className={`header-status-message${headerStatusIsProcessing ? " header-status-message--processing" : ""}${statusPresence.leaving ? " is-dismissing" : ""}`}
                key={colorizedStatus}
              >
                {colorizedStatus}
              </span>
            )}
          </div>}

          {recordingMeeting.needsDecision && (
            <section data-testid="call-ended-recording-notice" id="call-ended-recording-notice" className="session-notice-card session-notice-card--warning" role="alert">
              <div className="session-notice-card__body">
                <div className="session-notice-card__title">Call ended — saving the recording{recordingMeeting.autoStopIn !== null ? ` in ${recordingMeeting.autoStopIn}s` : ""}</div>
                <div className="session-notice-card__message">Keep recording if the call is still going.</div>
              </div>
              <div className="session-notice-card__actions">
                <button data-testid="call-ended-stop" type="button" id="call-ended-stop" className="session-notice-card__action" onClick={() => { void handleStopRecording(); }}>Save now</button>
                <button data-testid="call-ended-continue" type="button" id="call-ended-continue" className="session-notice-card__action" onClick={recordingMeeting.keepRecording}>Keep recording</button>
              </div>
            </section>
          )}

          {sessionState.notice && (
            <SessionNoticeCard notice={sessionState.notice} />
          )}

          <SyncPairRequestCard />

          {loadingPresence.render && (
            <div className={`loading-overlay-backdrop${leavingClass(loadingPresence.leaving)}`} aria-busy={isInitialLoading} aria-live="polite">
              <div className="loading-overlay">
                <div className="loading-spinner" />
                <span className="loading-text">{loadingMessage || "Loading model…"}</span>
              </div>
            </div>
          )}

          {navMode === "mic" && captureControls}

          <OverlayScrollbarsComponent
            className={`output-area output-area--feed${navMode === "meetings" ? " output-area--meetings" : navMode === "files" ? " output-area--files" : ""}`}
            options={{
              scrollbars: { theme: "os-theme-pure", autoHide: "move", autoHideDelay: 400 },
              // Meetings and Files scroll their own panes (list, transcript), not the page.
              overflow: { x: "hidden", y: navMode === "mic" ? "scroll" : "hidden" },
            }}
            events={feedScrollEvents}
            defer
          >
            <div className="nav-view-enter files-view-frame" style={navMode === "files" ? undefined : { display: 'none' }}>
              <FileTranscriptionPanel
                libraryRefreshKey={historyRefreshKey}
                focusRequest={fileFocus}
                onProcessAsMeeting={(path, title) => {
                  // Meetings' import transcribes it, tells the speakers apart and summarises.
                  setNavMode("meetings");
                  setMeetingImportRequest({ id: Date.now(), paths: [path], title });
                  if (isFileJobTranscribing) setHeaderStatus("The meeting import opens when the current file finishes", 6000);
                }}
                activeEngine={activeEngine}
                asrBackend={asrBackend}
                currentModel={currentModel}
                currentGraniteModel={currentGraniteModel}
                currentCohere2Model={currentCohere2Model}
                isModelLoading={isLoading}
                isVoiceEnrolling={isVoiceEnrolling}
                isVisible={navMode === "files"}
                onFileProcessingChange={setIsFileTranscribing}
              />
            </div>
            <div className="meetings-view-frame" style={{ display: navMode === "meetings" ? "flex" : "none" }}>
              <MeetingsPanel
                focusRequest={meetingFocus}
                onFocusHandled={clearMeetingFocus}
                onBookmarkRecording={isDualChannelRecording || isInPersonRecording ? handleAddBookmark : undefined}
                isVisible={navMode === "meetings"}
                modelId={activeSpeechModelId}
                speechModels={meetingSpeechModels}
                useGpu={asrBackend !== "cpu"}
                importBlocked={isLoading || isVoiceEnrolling || isProcessingTranscript || isFileJobTranscribing}
                importRequest={meetingImportRequest}
                hasDiarizationModel={settingsModels.some((m) => m.id === DIARIZATION_MODEL_ID && m.downloaded)}
                onImportProcessingChange={setIsMeetingImporting}
                onMovedToFiles={id => { setNavMode("files"); setFileFocus({ id, request: Date.now() }); }}
                activeMeeting={recordingMeeting.meeting}
                callEnded={recordingMeeting.callEnded}
                getRecordingMs={getRecordingMs}
                isRecording={isRecording}
                isDualChannelRecording={isDualChannelRecording}
                onStartDualRecording={() => handleStartRecording(false, "dual_channel")}
                onStopRecording={handleStopRecording}
                onOpenSettings={() => handleOpenSettingsTab("meetings")}
                onOpenModelSettings={() => handleOpenSettingsTab("models")}
                speechModelMissing={noModel}
                onOpenActionModelSettings={() => {setSettingsScrollTarget("actions");handleOpenSettingsTab("models");}}
                onRecordInPerson={() => setInPersonOpen(true)}
                inPerson={(inPersonOpen || isInPersonRecording) ? (
                  <InPersonPanel
                    isRecording={isRecording}
                    isInPersonRecording={isInPersonRecording}
                    isPaused={isPaused}
                    isProcessing={isVoiceEnrolling}
                    separatorInstalled={settingsModels.some((m) => m.id === DIARIZATION_MODEL_ID && m.downloaded)}
                    onStart={(speakers) => handleStartRecording(false, "in_person", speakers)}
                    onStop={handleStopRecording}
                    onPause={handlePauseRecording}
                    onResume={handleResumeRecording}
                    onOpenModelSettings={() => handleOpenSettingsTab("models")}
                    onClose={() => setInPersonOpen(false)}
                    getRecordingMs={getRecordingMs}
                    getLiveTranscript={getLiveTranscript}
                    getSetting={async (key) => (await storeRef.current?.get(key)) ?? null}
                    setSetting={async (key, value) => {
                      const store = storeRef.current;
                      if (!store) return;
                      await store.set(key, value);
                      await store.save();
                    }}
                  />
                ) : null}
              />
            </div>
            {navMode === "mic" && (activeEngineHasNoModel ? (
              <div className="empty-state">
                <div className="empty-state-icon" aria-hidden="true">
                  {noAnyAsrModel ? <IconDownload size={32} /> : activeEngine === "whisper" ? <IconMic size={32} /> : <IconBolt size={32} style={{ color: 'var(--warning-text)' }} />}
                </div>
                <h2 className="empty-state-title">
                  {noAnyAsrModel
                    ? "No speech model downloaded"
                    : activeEngine === "whisper"
                      ? "No Whisper model downloaded"
                      : activeEngine === "granite"
                        ? "Granite not downloaded"
                        : "Cohere Transcribe not downloaded"}
                </h2>
                <p className="empty-state-body">
                  {noAnyAsrModel ? (
                    <>Download a <strong>Cohere Transcribe</strong> or <strong>Whisper</strong> model to start transcribing. Cohere Transcribe 2 Nano is a good start on most computers.</>
                  ) : activeEngine === "whisper" ? (
                    <>You're on the <strong>Whisper</strong> engine but haven't downloaded it yet. Download Whisper from Settings, or switch to <strong>Cohere Transcribe</strong> for faster dictation in 14 languages.</>
                  ) : activeEngine === "granite" ? (
                    <>You're on the <strong>Granite</strong> engine but its model isn't on this computer. Download <strong>Cohere Transcribe</strong> from Settings, or switch to another model you have.</>
                  ) : (
                    <>You're on the <strong>Cohere Transcribe</strong> engine but its model isn't downloaded yet. Download Cohere Transcribe from Settings or switch to another installed engine.</>
                  )}
                </p>
                {!noAnyAsrModel && (
                  <p className="empty-state-hint">
                    {activeEngine === "whisper" && !noGraniteModel
                      ? <><IconLightbulb size={14} /> You already have a Granite model: choose it under Model above to switch.</>
                      : activeEngine === "granite" && !noWhisperModel
                        ? <><IconLightbulb size={14} /> You already have a Whisper model: choose it under Model above to switch.</>
                        : null}
                  </p>
                )}
                <button
                  type="button"
                  id="empty-state-download-cta"
                  data-testid="empty-state-download-cta"
                  className={`empty-state-cta${noModelCtaAttention ? " empty-state-cta--attention" : ""}`}
                  onClick={() => {
                    setNoModelCtaAttention(false);
                    openModelSettingsForEngine(activeEngine);
                  }}
                  aria-label="Open Settings to download models"
                >
                  Open Settings → Download Models
                </button>
                {noLlm && (
                  <p className="empty-state-llm-hint">
                    <span className="empty-state-llm-dot" />FlowScribe grammar LLM also not downloaded — optional but improves quality.
                  </p>
                )}
              </div>
            ) : (
              <TranscriptFeed
                refreshKey={historyRefreshKey}
                onRemember={rememberCorrection}
              />
            ))}
          </OverlayScrollbarsComponent>

          {navMode === "files" && captureControls}

          <Presence show={libraryOpen}>{libraryOpen && <LibrarySearch onClose={()=>setLibraryOpen(false)} onOpenTranscript={id=>{setLibraryOpen(false);setLibraryReview(id);}} onOpenFile={id=>{setLibraryOpen(false);setNavMode("files");setFileFocus({id,request:Date.now()});}} onOpenMeeting={hit=>{setLibraryOpen(false);setNavMode("meetings");setMeetingFocus(hit);}}/>}</Presence>
          <Presence show={libraryReview!==null}>{libraryReview!==null && <TranscriptReview key={libraryReview} id={libraryReview} onClose={()=>setLibraryReview(null)} onRemember={rememberCorrection} onChanged={()=>setHistoryRefreshKey(k=>k+1)}/>}</Presence>
          {settingsLoaded && (
          <Suspense fallback={null}>
            <SettingsModal
              appProfiles={appProfiles}
              isOpen={isSettingsOpen}
              onClose={handleCloseSettings}
              meetingSpeechModels={meetingSpeechModels}
              activeSpeechModelId={activeSpeechModelId}
              onRunSetup={() => { setIsSettingsOpen(false); setSetupRerun(true); setShowSetupWizard(true); }}
              runSetupBlockedReason={isRecording ? "Stop recording first."
                : isProcessingTranscript ? "Wait for the current transcript to finish."
                : isFileTranscribing || isMeetingProcessing ? "Wait for the current file or meeting to finish transcribing."
                : undefined}
              initialTab={settingsInitialTab as Parameters<typeof SettingsModal>[0]['initialTab']}
              scrollTarget={settingsScrollTarget ?? undefined}
              onScrollHandled={() => setSettingsScrollTarget(null)}
              enableGrammarLM={enableGrammarLM}
              setEnableGrammarLM={setEnableGrammarLM}
              llmStatus={llmStatus}
  
              enableDenoise={enableDenoise}
              setEnableDenoise={setEnableDenoise}
              muteBackgroundAudio={muteBackgroundAudio}
              setMuteBackgroundAudio={setMuteBackgroundAudio}
              enableOverlay={enableOverlay}
              setEnableOverlay={setEnableOverlay}
              transcriptionStyle={transcriptionStyle}
              setTranscriptionStyle={setTranscriptionStyle}
              llmBackend={llmBackend}
              setLlmBackend={setLlmBackend}
              asrBackend={asrBackend}
              computeDevice={computeDevice}
              onSelectComputeDevice={handleToggleAsrBackend}
              deviceSwitchBlocked={isLoading || isRecording || isVoiceEnrolling || llmStatus === "Loading..."}
              llmComputeDevice={llmComputeDevice}
              onSelectLlmDevice={setLlmComputeDevice}
              soundVolume={volume}
              soundMuted={muted}
              setSoundVolume={setVolume}
              setSoundMuted={setMuted}
              dictionary={dictionary}
              dictionaryLoadError={dictionaryLoadError}
              onRetryDictionaryLoad={retryDictionaryLoad}
              addDictEntry={addDictEntry}
              updateDictEntry={updateDictEntry}
              removeDictEntry={removeDictEntry}
              forgetLearned={forgetLearned}
              snippets={snippets}
              addSnippet={addSnippet}
              updateSnippet={updateSnippet}
              removeSnippet={removeSnippet}
              customVocabulary={customVocabulary}
              contextBiasEnabled={contextBiasEnabled}
              addVocabWord={addVocabWord}
              removeVocabWord={removeVocabWord}
              addVocabPreset={addVocabPreset}
              clearVocab={clearVocab}
              setContextBiasEnabled={setContextBiasEnabled}
              settingsModels={settingsModels}
              downloadProgress={downloadProgress}
              onDownload={handleDownloadWithCoreml}
              onDelete={handleDeleteModel}
              onCancelDownload={handleCancelDownloadWithSelection}
              onUseSpeechModel={handleUseSpeechModel}
              speechSwitchBlockedReason={isRecording ? "Stop recording first."
                : isMeetingImporting ? "Wait for the meeting import to finish."
                : isLoading ? "Wait for the model to finish loading."
                : undefined}
              closeBehavior={closeBehavior}
              setCloseBehavior={setCloseBehavior}
            />
          </Suspense>
          )}
          </>)}
        </main>

        {!viewsParked && <QuickSettings
          enableGrammarLM={enableGrammarLM}
          setEnableGrammarLM={setEnableGrammarLM}
          llmStatus={llmStatus}
          enableDenoise={enableDenoise}
          setEnableDenoise={setEnableDenoise}
          enableOverlay={enableOverlay}
          setEnableOverlay={setEnableOverlay}
          muteBackgroundAudio={muteBackgroundAudio}
          setMuteBackgroundAudio={setMuteBackgroundAudio}
          llmBackend={llmBackend}
          setLlmBackend={setLlmBackend}
          transcriptionStyle={transcriptionStyle}
          setTranscriptionStyle={setTranscriptionStyle}
          backendInfo={backendInfo}
          asrBackend={asrBackend}
          computeDevice={computeDevice}
          onToggleAsrBackend={handleToggleAsrBackend}
          asrBackendLoading={isLoading}
          activeEngine={activeEngine}
          soundVolume={volume}
          soundMuted={muted}
          setSoundVolume={setVolume}
          setSoundMuted={setMuted}
          open={quickOpen}
          onClose={closeQuick}
        />}
      </div>
    </>
  );
}

export default App;
