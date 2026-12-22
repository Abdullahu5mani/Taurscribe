import { useState, useEffect, useRef, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { saveFileHistory } from "../../utils/fileHistory";
import type { FileImportMethod } from "../../types/fileHistory";
import { EVENTS } from "../../events";
import { log } from "../../utils/log";
import { copyText as copyToClipboard } from "../../utils/clipboard";
import { useHoldViews } from "../../hooks/useWindowParked";
import type { FileItem, FileTranscriptionPanelProps, FileTranscriptionResult, ProgressPayload } from "./fileTypes";

const AUDIO_EXTS = ["wav", "mp3", "m4a", "aac", "flac", "ogg", "mp4", "mov"];

export function useFileTranscriptionQueue({
    activeEngine, currentModel, currentGraniteModel, currentCohere2Model,
    asrBackend = "gpu", isModelLoading = false, isVoiceEnrolling = false, isVisible = true,
    onFileProcessingChange,
}: Omit<FileTranscriptionPanelProps, "onProcessAsMeeting" | "focusRequest" | "libraryRefreshKey">) {
    const visibleRef = useRef(isVisible);
    visibleRef.current = isVisible;
    const inputBlockedRef = useRef(isModelLoading || isVoiceEnrolling);
    inputBlockedRef.current = isModelLoading || isVoiceEnrolling;

    // Keep a ref to the active model ID so addPaths (a stable callback) can read it.
    const activeModelIdRef = useRef<string | null>(null);
    const activeEngineRef = useRef(activeEngine);
    const asrBackendRef = useRef(asrBackend);
    asrBackendRef.current = asrBackend;
    const currentActiveModelId =
        activeEngine === "whisper" ? (currentModel ?? null) :
        activeEngine === "granite" ? (currentGraniteModel ?? null) :
        (currentCohere2Model ?? null);
    useEffect(() => { activeModelIdRef.current = currentActiveModelId; }, [currentActiveModelId]);
    useEffect(() => { activeEngineRef.current = activeEngine; }, [activeEngine]);
    // Files still waiting follow the model picker; the one transcribing keeps its own.
    useEffect(() => {
        setFiles(prev => prev.some(f => f.status === "queued" && (f.engine !== activeEngine || f.modelId !== currentActiveModelId))
            ? prev.map(f => f.status === "queued" ? { ...f, engine: activeEngine, modelId: currentActiveModelId } : f)
            : prev);
    }, [activeEngine, currentActiveModelId]);

    const [titles, setTitles] = useState<Record<string, string>>({});
    const titlesRef = useRef<Record<string, string>>({});
    const rememberTitle = (key: string, title: string) => {
        titlesRef.current = { ...titlesRef.current, [key]: title };
        setTitles(titlesRef.current);
    };
    const persistFileHistory = async (item: Parameters<typeof saveFileHistory>[0]) => {
        await saveFileHistory(item);
        const title = item.id && titlesRef.current[`job:${item.id}`];
        if (title && item.transcript.trim()) await invoke("rename_file_transcript", { jobId: item.id, title });
    };
    const [files, setFiles] = useState<FileItem[]>([]);
    const [isDragOver, setIsDragOver] = useState(false);
    const [historyRefreshKey, setHistoryRefreshKey] = useState(0);
    const [copyError, setCopyError] = useState<string | null>(null);
    const [importError, setImportError] = useState<string | null>(null);
    const copyRequestRef = useRef(0);
    const importRequestRef = useRef(0);
    const cancelRequestsRef = useRef(new Map<string, number>());
    const processingRef = useRef(false);
    const batchOpenRef = useRef(false);
    const activeFileRef = useRef<{ id: string; path: string } | null>(null);
    const queueRef = useRef<FileItem[]>([]);
    const pendingProgressRef = useRef<Map<string, ProgressPayload>>(new Map());
    const progressRafRef = useRef<number | null>(null);
    const mountedRef = useRef(true);
    const historyWritesRef = useRef(new Set<string>());

    useEffect(() => {
        mountedRef.current = true;
        return () => { mountedRef.current = false; queueRef.current = []; };
    }, []);


    const getExt = (name: string) => name.split(".").pop()?.toLowerCase() ?? "";

    // Notify parent whenever a file transitions to/from active transcription
    const isFileProcessing = files.some(f => f.status === "processing");
    // Unmounting would drop queued files and transcripts not saved to history.
    useHoldViews(files.some(f => f.status === "queued" || f.status === "processing" || f.historySaving || !!f.historyError));
    useEffect(() => {
        onFileProcessingChange?.(isFileProcessing);
    }, [isFileProcessing, onFileProcessingChange]);

    const addPaths = useCallback((paths: string[], importMethod: FileImportMethod) => {
        if (inputBlockedRef.current) return;
        const audio = paths.filter(p => AUDIO_EXTS.includes(getExt(p)));
        if (audio.length === 0) return;
        const model = activeModelIdRef.current;
        const engine = activeEngineRef.current;
        setFiles(prev => {
            const newItems: FileItem[] = audio.map(p => {
                const baseName = p.split(/[\\/]/).pop() ?? p;
                // If this exact path + model combo already exists anywhere in the list,
                // suffix the display name with " (1)" so the user can tell it apart.
                const isDupe = prev.some(f => f.path === p && f.modelId === model && f.engine === engine);
                return {
                    id: crypto.randomUUID(),
                    path: p,
                    importMethod,
                    name: isDupe ? `${baseName} (1)` : baseName,
                    engine,
                    modelId: model,
                    status: "queued",
                    transcript: "",
                };
            });
            return [...prev, ...newItems];
        });
    }, []);

    const flushProgressUpdates = useCallback(() => {
        progressRafRef.current = null;
        const pending = Array.from(pendingProgressRef.current.entries());
        if (pending.length === 0) return;
        pendingProgressRef.current.clear();

        const updatesById = new Map(pending);

        setFiles(prev => {
            let changed = false;
            const next = prev.map(file => {
                const payload = updatesById.get(file.id);
                if (!payload || file.status !== "processing") return file;

                // The command result owns terminal state and transcript data.
                // A progress event can arrive before that result is delivered.
                const nextError = payload.status === "cancelled"
                    ? payload.error ?? "Cancelled"
                    : payload.error;
                const hasTiming = Number.isFinite(payload.transcribed_audio_ms) && Number.isFinite(payload.transcription_time_ms)
                    && (payload.transcribed_audio_ms ?? 0) > 0 && (payload.transcription_time_ms ?? 0) > 0
                    && payload.transcribed_audio_ms! >= (file.transcribedAudioMs ?? 0)
                    && payload.transcription_time_ms! >= (file.transcriptionTimeMs ?? 0);
                const audioMs = hasTiming ? payload.transcribed_audio_ms! : file.transcribedAudioMs;
                const timeMs = hasTiming ? payload.transcription_time_ms! : file.transcriptionTimeMs;
                const stepsStarted = [...new Set([...(file.stepsStarted ?? []), ...(payload.steps_started ?? [])])];
                const stepsCompleted = [...new Set([...(file.stepsCompleted ?? []), ...(payload.steps_completed ?? [])])];
                const backend = payload.backend ?? file.backend;

                if (
                    file.error === nextError && file.phase === payload.status &&
                    file.transcribedAudioMs === audioMs && file.transcriptionTimeMs === timeMs &&
                    file.backend === backend && file.stepsStarted?.join() === stepsStarted.join() && file.stepsCompleted?.join() === stepsCompleted.join()
                ) {
                    return file;
                }

                changed = true;
                return {
                    ...file,
                    error: nextError,
                    phase: payload.status,
                    stepsStarted, stepsCompleted, backend,
                    transcribedAudioMs: audioMs,
                    transcriptionTimeMs: timeMs,
                };
            });

            return changed ? next : prev;
        });
    }, []);

    // Tauri OS-level file drop
    useEffect(() => {
        let unlisten: (() => void) | undefined;
        let active = true;
        getCurrentWebview()
            .onDragDropEvent(event => {
                if (!active || !visibleRef.current) return;
                const blocked = inputBlockedRef.current;
                if (event.payload.type === "over") {
                    if (!blocked) setIsDragOver(true);
                } else if (event.payload.type === "drop") {
                    setIsDragOver(false);
                    if (!blocked) addPaths((event.payload as { type: "drop"; paths: string[] }).paths, "drop");
                } else {
                    setIsDragOver(false);
                }
            })
            .then(fn => { if (active) unlisten = fn; else fn(); });
        return () => { active = false; unlisten?.(); };
    }, [addPaths]);

    // Listen for progress events from Rust
    useEffect(() => {
        let unlisten: (() => void) | undefined;
        let subscribed = true;
        listen<ProgressPayload>(EVENTS.fileTranscriptionProgress, event => {
            if (!subscribed) return;
            const active = activeFileRef.current;
            if (!active || active.path !== event.payload.path || active.id !== event.payload.job_id) return;
            const previous = pendingProgressRef.current.get(active.id);
            const timing = (event.payload.transcribed_audio_ms ?? 0) >= (previous?.transcribed_audio_ms ?? 0)
                && (event.payload.transcription_time_ms ?? 0) >= (previous?.transcription_time_ms ?? 0)
                ? event.payload : previous;
            pendingProgressRef.current.set(active.id, {
                ...event.payload,
                steps_started: [...new Set([...(previous?.steps_started ?? []), ...(event.payload.steps_started ?? [])])],
                steps_completed: [...new Set([...(previous?.steps_completed ?? []), ...(event.payload.steps_completed ?? [])])],
                backend: event.payload.backend ?? previous?.backend,
                transcribed_audio_ms: timing?.transcribed_audio_ms,
                transcription_time_ms: timing?.transcription_time_ms,
            });
            if (progressRafRef.current !== null) return;
            progressRafRef.current = requestAnimationFrame(flushProgressUpdates);
        }).then(fn => { if (subscribed) unlisten = fn; else fn(); });
        return () => {
            subscribed = false;
            unlisten?.();
            if (progressRafRef.current !== null) {
                cancelAnimationFrame(progressRafRef.current);
                progressRafRef.current = null;
            }
            // eslint-disable-next-line react-hooks/exhaustive-deps -- cleanup must release what the ref holds at unmount, not at mount
            pendingProgressRef.current.clear();
        };
    }, [flushProgressUpdates]);

    // Process queue: one file at a time
    useEffect(() => {
        queueRef.current = files;
        processNext();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- processNext is recreated every render; listing it would restart the queue check on every render
    }, [files, isModelLoading, isVoiceEnrolling]);

    // Changes the queue now, not after React's next effect: processNext runs
    // from a timer and must not see a file that was just cancelled or removed.
    const updateFiles = useCallback((update: (prev: FileItem[]) => FileItem[]) => {
        queueRef.current = update(queueRef.current);
        setFiles(update);
    }, []);

    const finishBatch = useCallback(() => {
        if (!batchOpenRef.current) return;
        batchOpenRef.current = false;
        void invoke("finish_file_transcription_batch").catch(log.error);
    }, []);

    const processNext = useCallback(async () => {
        if (!mountedRef.current || processingRef.current) return;
        const next = queueRef.current.find(f => f.status === "queued");
        if (!next) {
            finishBatch();
            return;
        }
        if (inputBlockedRef.current) return;
        // A queued file runs on the model selected when it starts, so picking
        // another model mid-batch applies from the next file on.
        const queued = { ...next, engine: activeEngineRef.current, modelId: activeModelIdRef.current };

        batchOpenRef.current = true;
        processingRef.current = true;
        activeFileRef.current = { id: queued.id, path: queued.path };
        updateFiles(prev =>
            prev.map(f => f.id === queued.id ? { ...f, engine: queued.engine, modelId: queued.modelId, status: "processing", phase: undefined, stepsStarted: [], stepsCompleted: [], backend: undefined, transcribedAudioMs: undefined, transcriptionTimeMs: undefined } : f)
        );

        try {
            const result = await invoke<FileTranscriptionResult>("transcribe_file", {
                path: queued.path,
                expectedEngine: queued.engine,
                expectedModelId: queued.modelId ?? null,
                jobId: queued.id,
                deferAutoUnload: true,
                useGpu: asrBackendRef.current === "gpu",
            });
            pendingProgressRef.current.delete(queued.id);
            const completed = {
                ...queued,
                status: "done" as const,
                transcript: result.transcript,
                completedAt: new Date().toISOString(),
                audioDurationMs: result.audio_duration_ms,
                processingTimeMs: result.processing_time_ms,
                historyError: undefined,
                historySaving: true,
            };
            updateFiles(prev =>
                prev.map(f =>
                    f.id === queued.id
                        ? { ...completed, backend: f.backend, stepsStarted: f.stepsStarted, stepsCompleted: f.stepsCompleted }
                        : f
                )
            );
            try {
                await persistFileHistory(completed);
                setHistoryRefreshKey(key => key + 1);
                setFiles(prev => prev.map(f => f.id === queued.id
                    ? { ...f, historySaving: false }
                    : f));
            } catch (error) {
                setFiles(prev => prev.map(f => f.id === queued.id
                    ? { ...f, historySaving: false, historyError: String(error) }
                    : f));
            }
        } catch (e) {
            const msg = e instanceof Error ? e.message : `${e ?? ""}`;
            // The backend's exact words: other errors quote the file's path,
            // which may itself say "cancelled".
            const cancelled = msg === "Transcription cancelled";
            updateFiles(prev =>
                prev.map(f =>
                    f.id === queued.id
                        ? {
                              ...f,
                              status: cancelled ? "cancelled" : "error",
                              error: cancelled ? "Cancelled" : msg,
                          }
                        : f
                )
            );
        } finally {
            cancelRequestsRef.current.delete(queued.id);
            activeFileRef.current = null;
            pendingProgressRef.current.delete(queued.id);
            processingRef.current = false;
            setTimeout(() => {
                if (mountedRef.current) processNext();
                else finishBatch();
            }, 0);
        }
    }, [finishBatch, updateFiles]);

    // "Pause all": the file being transcribed stops after its current section
    // and queued files wait. Kept in the backend, so the CLI sees it too.
    const [paused, setPaused] = useState(false);
    const [pauseError, setPauseError] = useState<string | null>(null);
    useEffect(() => {
        let active = true;
        invoke<boolean>("get_file_transcription_paused").then(value => { if (active) setPaused(Boolean(value)); }).catch(() => {});
        const off = listen<boolean>(EVENTS.fileTranscriptionPaused, event => { if (active) setPaused(Boolean(event.payload)); });
        return () => { active = false; void off.then(unlisten => unlisten()); };
    }, []);
    const togglePause = async () => {
        const next = !paused;
        setPauseError(null);
        try {
            await invoke("set_file_transcription_paused", { paused: next });
            if (mountedRef.current) setPaused(next);
        } catch (error) {
            if (mountedRef.current) setPauseError(`Could not ${next ? "pause" : "resume"}: ${String(error)}`);
        }
    };

    const cancelAll = () => {
        const processing = files.find(f => f.status === "processing");
        if (processing) cancelTranscription(processing);
        updateFiles(prev => prev.filter(f =>
            f.status !== "queued"
        ));
    };

    /** Queues the file again under a new job id, which it returns. */
    const retranscribe = async (item: FileItem): Promise<string | undefined> => {
        if (inputBlockedRef.current || (processingRef.current && activeFileRef.current?.id === item.id) || item.historySaving) return;
        const id = crypto.randomUUID();
        // A name given to the job stays with it.
        const title = titlesRef.current[`job:${item.id}`];
        if (title) rememberTitle(`job:${id}`, title);
        setFiles(prev =>
            prev.map(f =>
                    f.id === item.id
                    ? {
                        ...f,
                        id,
                        status: "queued",
                        phase: undefined, stepsStarted: [], stepsCompleted: [], backend: undefined,
                        transcribedAudioMs: undefined, transcriptionTimeMs: undefined,
                        transcript: "",
                        audioDurationMs: undefined,
                        processingTimeMs: undefined,
                        error: undefined,
                        historyError: undefined,
                        historySaving: false,
                        cancelError: undefined,
                        engine: activeEngineRef.current,
                        modelId: activeModelIdRef.current,
                    }
                    : f
            )
        );
        return id;
    };

    const removeFile = (id: string) => {
        updateFiles(prev => prev.filter(f => f.id !== id));
    };

    const retryHistorySave = (item: FileItem) => {
        if (historyWritesRef.current.has(item.id)) return;
        historyWritesRef.current.add(item.id);
        setFiles(prev => prev.map(f => f.id === item.id ? { ...f, historySaving: true } : f));
        void persistFileHistory(item).then(() => {
            setHistoryRefreshKey(key => key + 1);
            setFiles(prev => prev.map(f => f.id === item.id ? { ...f, historySaving: false, historyError: undefined } : f));
        }).catch(error => {
            setFiles(prev => prev.map(f => f.id === item.id ? { ...f, historySaving: false, historyError: String(error) } : f));
        }).finally(() => { historyWritesRef.current.delete(item.id); });
    };

    /** Copies `text`; resolves to whether it worked (a refusal is shown, not hidden). */
    const copyText = async (text: string): Promise<boolean> => {
        const request = ++copyRequestRef.current;
        setCopyError(null);
        try {
            await copyToClipboard(text);
            return true;
        } catch (error) {
            if (mountedRef.current && copyRequestRef.current === request) {
                setCopyError(`Could not copy: ${String(error)}`);
            }
            return false;
        }
    };

    const cancelTranscription = async (item: FileItem) => {
        const request = (cancelRequestsRef.current.get(item.id) ?? 0) + 1;
        cancelRequestsRef.current.set(item.id, request);
        setFiles(prev => prev.map(f => f.id === item.id ? { ...f, cancelError: undefined } : f));
        try {
            await invoke("cancel_file_transcription", { path: item.path, jobId: item.id });
        } catch (error) {
            if (mountedRef.current && cancelRequestsRef.current.get(item.id) === request) {
                setFiles(prev => prev.map(f => f.id === item.id && f.status === "processing"
                    ? { ...f, cancelError: `Could not cancel transcription: ${String(error)}` } : f));
            }
        }
    };

    const handleBrowse = async () => {
        if (inputBlockedRef.current) return;
        const request = ++importRequestRef.current;
        setImportError(null);
        try {
            const selected = await open({
                multiple: true,
                filters: [{ name: "Audio", extensions: ["wav", "mp3", "m4a", "aac", "flac", "ogg", "mp4", "mov"] }],
            });
            if (mountedRef.current && selected) {
                const paths = Array.isArray(selected) ? selected : [selected];
                addPaths(paths, "picker");
            }
        } catch (error) {
            if (mountedRef.current && importRequestRef.current === request) {
                setImportError(`Could not open audio files: ${String(error)}`);
            }
        }
    };

    // HTML5 drag events (visual feedback for webview drags)
    const isDisabled = isModelLoading || isVoiceEnrolling;
    const onDragOver = (e: React.DragEvent) => { e.preventDefault(); if (!isDisabled) setIsDragOver(true); };
    const onDragLeave = () => setIsDragOver(false);
    const onDrop = (e: React.DragEvent) => {
        e.preventDefault();
        setIsDragOver(false);
        if (isDisabled) return;
        const paths: string[] = [];
        for (const item of Array.from(e.dataTransfer.items)) {
            const path = (item.getAsFile() as (File & { path?: string }) | null)?.path;
            if (path) paths.push(path);
        }
        if (paths.length) addPaths(paths, "drop");
    };
    return {
        files, setFiles, isDragOver, historyRefreshKey, setHistoryRefreshKey,
        copyError, importError, paused, pauseError, togglePause, addPaths, cancelAll,
        retranscribe, removeFile, retryHistorySave, copyText, cancelTranscription, handleBrowse,
        onDragOver, onDragLeave, onDrop, titles, rememberTitle, activeEngineRef, activeModelIdRef,
        currentActiveModelId, isDisabled,
    };
}
