import { FileLibraryTitle } from "./FileLibraryTitle";
import { Menu } from "./Menu";
import { memo, useState, useEffect, useRef, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open, save } from "@tauri-apps/plugin-dialog";
import { formatModelDisplay } from "../utils/modelDisplay";
import { importMethodLabel, saveFileHistory } from "../utils/fileHistory";
import type { FileHistoryRecord, FileImportMethod } from "../types/fileHistory";
import { useFileHistory } from "../hooks/useFileHistory";
import "./FilesLibrary.css";
import { IconChevronRight, IconClock, IconCopy, IconDownloadFile, IconFileText, IconPlay, IconPlus, IconRetry, IconSearch, IconWarning, IconX } from "./Icons";
import { EVENTS } from "../events";
import { log } from "../utils/log";
import { copyText as copyToClipboard } from "../utils/clipboard";

interface FileItem {
    id: string;
    path: string;
    importMethod: FileImportMethod;
    completedAt?: string;
    name: string;
    engine: string;
    modelId?: string | null;
    status: "queued" | "processing" | "done" | "error" | "cancelled";
    progress: number;
    phase?: string;
    stepsStarted?: string[];
    stepsCompleted?: string[];
    backend?: string;
    transcribedAudioMs?: number;
    transcriptionTimeMs?: number;
    transcript: string;
    audioDurationMs?: number;
    processingTimeMs?: number;
    expanded: boolean;
    detailsExpanded?: boolean;
    error?: string;
    historyError?: string;
    historySaving?: boolean;
    cancelError?: string;
}

interface FileTranscriptionResult {
    transcript: string;
    audio_duration_ms: number;
    processing_time_ms: number;
}

interface ProgressPayload {
    path: string;
    job_id?: string | null;
    percent: number;
    status: string;
    steps_started?: string[];
    steps_completed?: string[];
    model_id?: string | null;
    backend?: string | null;
    error?: string;
    transcribed_audio_ms?: number | null;
    transcription_time_ms?: number | null;
}

interface FileTranscriptionPanelProps {
    libraryRefreshKey?: number;
    activeEngine: string;
    asrBackend?: "gpu" | "cpu";
    currentModel?: string | null;
    currentGraniteModel?: string | null;
    currentQwen3Model?: string | null;
    currentParakeetModel?: string | null;
    isModelLoading?: boolean;
    isVoiceEnrolling?: boolean;
    isVisible?: boolean;
    onFileProcessingChange?: (processing: boolean) => void;
    /** Hands a recording to Meetings' import (transcribe, tell speakers apart, summarise). */
    onProcessAsMeeting?: (path: string, title: string) => void;
    /** Selects a saved transcript (from ⌘K search); `request` makes repeats count. */
    focusRequest?: { id: number; request: number } | null;
}

const AUDIO_EXTS = ["wav", "mp3", "m4a", "aac", "flac", "ogg", "mp4", "mov"];

function FileTranscriptionPanelComponent({ libraryRefreshKey=0, activeEngine, currentModel, currentGraniteModel, currentQwen3Model, currentParakeetModel, asrBackend = "gpu", isModelLoading = false, isVoiceEnrolling = false, isVisible = true, onFileProcessingChange, onProcessAsMeeting, focusRequest }: FileTranscriptionPanelProps) {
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
        activeEngine === "parakeet" ? (currentParakeetModel ?? null) :
        (currentQwen3Model ?? null);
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
                    progress: 0,
                    transcript: "",
                    expanded: false,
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
                const nextStatus: FileItem["status"] = "processing";

                const nextProgress = payload.status === "cancelled" ? 0 : Math.max(file.progress, payload.percent);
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
                    file.status === nextStatus &&
                    file.progress === nextProgress &&
                    file.error === nextError && file.phase === payload.status &&
                    file.transcribedAudioMs === audioMs && file.transcriptionTimeMs === timeMs &&
                    file.backend === backend && file.stepsStarted?.join() === stepsStarted.join() && file.stepsCompleted?.join() === stepsCompleted.join()
                ) {
                    return file;
                }

                changed = true;
                return {
                    ...file,
                    progress: nextProgress,
                    status: nextStatus,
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
                percent: Math.max(previous?.percent ?? 0, event.payload.percent),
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
        setFiles(prev =>
            prev.map(f => f.id === queued.id ? { ...f, engine: queued.engine, modelId: queued.modelId, status: "processing", progress: 5, phase: undefined, stepsStarted: [], stepsCompleted: [], backend: undefined, transcribedAudioMs: undefined, transcriptionTimeMs: undefined } : f)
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
                progress: 100,
                transcript: result.transcript,
                completedAt: new Date().toISOString(),
                audioDurationMs: result.audio_duration_ms,
                processingTimeMs: result.processing_time_ms,
                historyError: undefined,
                historySaving: true,
            };
            setFiles(prev =>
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
            const msg = `${e ?? ""}`;
            const cancelled =
                msg.includes("Transcription cancelled") ||
                msg.includes("cancelled") ||
                msg.includes("Cancelled");
            setFiles(prev =>
                prev.map(f =>
                    f.id === queued.id
                        ? {
                              ...f,
                              status: cancelled ? "cancelled" : "error",
                              progress: 0,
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
    }, [finishBatch]);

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
        setFiles(prev => prev.filter(f =>
            f.status !== "queued"
        ));
    };

    const retranscribe = async (item: FileItem) => {
        if (inputBlockedRef.current || (processingRef.current && activeFileRef.current?.id === item.id) || item.historySaving) return;
        setFiles(prev =>
            prev.map(f =>
                    f.id === item.id
                    ? {
                        ...f,
                        id: crypto.randomUUID(),
                        status: "queued",
                        progress: 0,
                        phase: undefined, stepsStarted: [], stepsCompleted: [], backend: undefined,
                        transcribedAudioMs: undefined, transcriptionTimeMs: undefined,
                        transcript: "",
                        expanded: false,
                        detailsExpanded: false,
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
    };

    const formatDuration = (ms: number) => {
        const s = Math.round(ms / 1000);
        if (s < 60) return `${s}s`;
        const m = Math.floor(s / 60);
        const rem = s % 60;
        return rem > 0 ? `${m}m ${rem}s` : `${m}m`;
    };

    const engineLabel = (engine: string, modelId?: string | null) => {
        const base = engine === "granite" ? "Granite"
            : engine === "parakeet" ? "Parakeet"
            : engine === "qwen3" ? "Qwen3-ASR"
            : "Whisper";
        const variant = formatModelDisplay(modelId ?? null);
        return variant ? `${base} · ${variant}` : base;
    };

    const formatRealtime = (audioDurationMs: number, processingTimeMs: number) => {
        if (!Number.isFinite(audioDurationMs) || !Number.isFinite(processingTimeMs) || audioDurationMs <= 0 || processingTimeMs <= 0) return null;
        const ratio = audioDurationMs / processingTimeMs;
        return ratio < 0.1 ? '<0.1×' : `${ratio.toFixed(1)}×`;
    };

    const removeFile = (id: string) => {
        setFiles(prev => prev.filter(f => f.id !== id));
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
            const file = item.getAsFile();
            if (file && (file as unknown as { path?: string }).path) {
                paths.push((file as unknown as { path: string }).path);
            }
        }
        if (paths.length) addPaths(paths, "drop");
    };

    // ── Library: this session's files and saved history in one list ─────────
    const history = useFileHistory(historyRefreshKey + libraryRefreshKey, isVisible);
    const [selection, setSelection] = useState<Selection | null>(null);
    const [query, setQuery] = useState("");
    const [hits, setHits] = useState<LibraryHit[] | null>(null);
    const [searchError, setSearchError] = useState<string | null>(null);
    const [fetched, setFetched] = useState<Map<number, FileHistoryRecord>>(() => new Map());
    const deletedRecordIdsRef = useRef(new Set<number>());
    const [menuOpen, setMenuOpen] = useState(false);
    const menuAnchorRef = useRef<HTMLButtonElement>(null);
    // Set when the file menu was opened by right-clicking a row.
    const [menuPoint, setMenuPoint] = useState<{ x: number; y: number } | null>(null);
    // The title being renamed ("job:<id>" or "rec:<id>"), started from the ⋯ menu.
    const [renaming, setRenaming] = useState<string | null>(null);
    const [confirmDelete, setConfirmDelete] = useState(false);
    // Which file's steps or details are open; a re-run is a new file, closed.
    const [stepsFor, setStepsFor] = useState<string | null>(null);
    const [notice, setNotice] = useState<string | null>(null);
    const [actionError, setActionError] = useState<string | null>(null);

    // Search every saved transcript (not only the loaded page) once typing pauses.
    useEffect(() => {
        const text = query.trim();
        setSearchError(null);
        if (!text) { setHits(null); return; }
        let current = true;
        const timer = setTimeout(() => {
            invoke<LibraryHit[]>("search_library", { query: { text, kind: "file", from: null, to: null, speaker: null } })
                .then(found => { if (current) setHits(found.filter(hit => hit.kind === "file" && !deletedRecordIdsRef.current.has(hit.id))); })
                .catch(error => { if (current) { setHits([]); setSearchError(String(error)); } });
        }, 200);
        return () => { current = false; clearTimeout(timer); };
    }, [query]);

    // A session file saved to history is listed once, as its history entry.
    const savedJobIds = new Set(history.records.map(record => record.job_id).filter(Boolean));
    const sessionRows = files.filter(f => !(f.status === "done" && !f.historySaving && !f.historyError && savedJobIds.has(f.id)));
    const needle = query.trim().toLocaleLowerCase();
    const sessionMatches = needle
        ? sessionRows.filter(f => (titles[`job:${f.id}`] ?? f.name).toLocaleLowerCase().includes(needle) || f.path.toLocaleLowerCase().includes(needle) || f.transcript.toLocaleLowerCase().includes(needle))
        : sessionRows;
    const historyRows: FileHistoryRecord[] = hits
        ? hits.map(hit => history.records.find(r => r.id === hit.id) ?? fetched.get(hit.id)
            ?? ({ id: hit.id, created_at: hit.created_at, transcript: hit.text, engine: "", model_id: null, audio_source: null, display_name: hit.title, source_path: null, import_method: null, duration_ms: null, processing_time_ms: null, grammar_llm_used: false, kind: "file" } as FileHistoryRecord))
        : history.records;
    const visibleHistoryRows = historyRows.filter(record => !deletedRecordIdsRef.current.has(record.id));

    const firstRow: Selection | null = sessionMatches[0] ? { kind: "job", id: sessionMatches[0].id }
        : visibleHistoryRows[0] ? { kind: "history", id: visibleHistoryRows[0].id } : null;
    const selectedJob = selection?.kind === "job" ? files.find(f => f.id === selection.id) : undefined;
    const selectedRecord = selection?.kind === "history"
        ? history.records.find(r => r.id === selection.id) ?? fetched.get(selection.id) : undefined;
    // A saved session file's selection moves to its history entry.
    useEffect(() => {
        if (selection?.kind !== "job") return;
        const job = files.find(f => f.id === selection.id);
        const saved = job && history.records.find(r => r.job_id === job.id);
        if (saved && job?.status === "done" && !job.historySaving) setSelection({ kind: "history", id: saved.id });
    }, [files, history.records, selection]);
    const active: Selection | null = (selectedJob || selectedRecord) ? selection : firstRow;
    const activeJob = active?.kind === "job" ? files.find(f => f.id === active.id) : undefined;
    const activeRecord = active?.kind === "history"
        ? history.records.find(r => r.id === active.id) ?? fetched.get(active.id) ?? historyRows.find(r => r.id === active.id) : undefined;

    const select = (next: Selection) => {
        setSelection(next);
        setMenuOpen(false); setConfirmDelete(false); setNotice(null); setActionError(null); setRenaming(null);
        // Search hits carry a passage; load the whole entry.
        if (next.kind === "history" && !history.records.some(r => r.id === next.id) && !fetched.has(next.id)) {
            invoke<FileHistoryRecord>("get_transcript_history", { id: next.id })
                .then(record => { if (record.kind !== "file") throw new Error("This transcript does not belong to Files"); if (!deletedRecordIdsRef.current.has(record.id)) setFetched(prev => new Map(prev).set(record.id, record)); })
                .catch(error => setActionError(`Could not open this transcript: ${String(error)}`));
        }
    };
    const selectRef = useRef(select);
    selectRef.current = select;
    useEffect(() => {
        if (!focusRequest) return;
        setQuery("");
        selectRef.current({ kind: "history", id: focusRequest.id });
    }, [focusRequest]);

    /** Right-click on a row: select it and open its menu at the pointer. */
    const openMenuAt = (event: React.MouseEvent, row: Selection) => {
        event.preventDefault();
        select(row);
        setMenuPoint({ x: event.clientX, y: event.clientY });
        setMenuOpen(true);
    };
    /** The context-menu key (or Shift+F10) on a focused row opens the same menu. */
    const openMenuFromKey = (event: React.KeyboardEvent, row: Selection) => {
        event.preventDefault();
        const box = event.currentTarget.getBoundingClientRect();
        select(row);
        setMenuPoint({ x: box.left + 24, y: box.bottom - 6 });
        setMenuOpen(true);
    };

    const runAction = async (label: string, action: () => Promise<unknown>) => {
        setActionError(null); setNotice(null); setMenuOpen(false);
        try { await action(); } catch (error) { setActionError(`${label}: ${String(error)}`); }
    };
    const exportTranscript = (name: string, text: string) => runAction("Could not export", async () => {
        const path = await save({ title: "Export transcript", defaultPath: `${name.replace(/\.[^.]+$/, "")}.txt`,
            filters: [{ name: "Text", extensions: ["txt", "md"] }] });
        if (!path) return;
        await invoke("export_file_transcript", { path, text });
        setNotice("Transcript exported.");
    });
    const revealSource = (path: string) => runAction("Could not show the file", () => invoke("reveal_file_source", { path }));
    const deleteRecord = (record: FileHistoryRecord) => runAction("Could not remove the transcript", async () => {
        await invoke("delete_transcript_history", { id: record.id });
        deletedRecordIdsRef.current.add(record.id);
        // History hides this session's saved copy. Remove that copy as well so
        // it cannot reappear when the refreshed history no longer contains it.
        if (record.job_id) setFiles(previous => previous.filter(file => file.id !== record.job_id));
        setFetched(previous => { const next = new Map(previous); next.delete(record.id); return next; });
        setHits(previous => previous?.filter(hit => hit.id !== record.id) ?? null);
        setSelection(null); setConfirmDelete(false);
        void history.refresh();
    });

    const processingOnOtherModel = files.some(
        (file) => file.status === "processing" &&
            (file.engine !== activeEngine || file.modelId !== currentActiveModelId)
    );
    const left = files.filter(f => f.status === "queued" || f.status === "processing").length;
    const batchFinished = files.filter(f => f.status === "done" || f.status === "error" || f.status === "cancelled").length;
    const hasActive = left > 0;
    const isEmpty = files.length === 0 && history.records.length === 0 && !history.loading && !query;
    const totalAudioMs = history.records.reduce((sum, r) => sum + (r.duration_ms ?? 0), 0);

    const phaseLabel = (item: FileItem) => item.phase === "paused by user" ? "Paused — press Resume to continue" : item.phase === "paused" ? "Paused for recording — resumes automatically" : item.phase === "loading model" ? "Loading model…" : item.phase === "waiting" ? "Waiting…" : item.phase === "done" || item.phase === "finalizing" ? "Finishing…" : item.phase === "cancelled" ? "Cancelling…" : item.phase === "decoding" || !item.phase ? "Decoding…" : item.phase === "resampling" ? "Converting audio to 16 kHz mono…" : item.phase === "detecting speech" ? "Finding speech…" : "Transcribing…";
    const backendLabel = (backend?: string) => backend ? ` · ${backend.replace(/^(CUDA|Vulkan|ROCm)\d+$/i, "$1").replace(/^MTL\d+$/, "Metal")}` : "";
    const stripExt = (name: string) => name.replace(/\.[^.\\/]+$/, "");

    const steps = (item: FileItem) => (
        <ol className="file-pipeline-checklist" aria-label={`Transcription steps for ${item.name}`}>
            {[
                ["model", `Load ${engineLabel(item.engine, item.modelId)}${backendLabel(item.backend)}`],
                ["open", "Open and decode file"],
                ["convert", "Convert to 16 kHz mono (streamed)"],
                ["speech", "Find speech and prepare audio (streamed)"],
                ["recognize", `Transcribe with ${engineLabel(item.engine, item.modelId)}${backendLabel(item.backend)}`],
                ["finalize", "Prepare transcript"],
                ["save", "Save to history"],
            ].map(([key, label]) => {
                const complete = key === "save" ? item.status === "done" && !item.historySaving && !item.historyError : item.status === "done" || item.stepsCompleted?.includes(key);
                const isActive = key === "save" ? item.historySaving : item.stepsStarted?.includes(key) && !complete;
                const state = complete ? "complete" : isActive ? item.phase === "paused" || item.phase === "paused by user" ? "paused" : item.status === "error" || item.status === "cancelled" ? "stopped" : "active" : "pending";
                return <li key={key} data-step={key} data-state={state}><span aria-hidden="true">{complete ? "✓" : isActive ? "◉" : "○"}</span><span>{label}</span><small>{state === "complete" ? "Done" : state === "active" ? "In progress" : state === "paused" ? "Paused" : state === "stopped" ? "Stopped" : "Waiting"}</small></li>;
            })}
        </ol>
    );

    const rowIcon = (status: FileItem["status"] | "saved") =>
        status === "processing" ? <span className="files-row-spinner" aria-hidden="true" />
        : status === "queued" ? <IconClock size={14} />
        : status === "error" ? <IconWarning size={14} />
        : status === "cancelled" ? <IconX size={14} />
        : <IconFileText size={14} />;

    const sessionRow = (item: FileItem) => {
        const isSelected = active?.kind === "job" && active.id === item.id;
        const trailing = item.status === "queued" ? "Queued"
            : item.status === "error" ? "Failed"
            : item.status === "cancelled" ? "Cancelled"
            : item.status === "done" && item.audioDurationMs != null ? formatDuration(item.audioDurationMs) : "";
        return (
            <div key={item.id} id={`file-card-${item.id}`} data-testid={`file-card-${item.id}`} role="article"
                aria-label={`File ${item.name}, status ${item.status}`}
                className={`files-row file-card--${item.status}${isSelected ? " files-row--selected" : ""}`}>
                <button type="button" className="files-row-main" aria-current={isSelected ? "true" : undefined}
                    id={`file-select-${item.id}`} data-testid={`file-select-${item.id}`}
                    onClick={() => select({ kind: "job", id: item.id })} title={item.path}
                    onContextMenu={e => openMenuAt(e, { kind: "job", id: item.id })}
                    onKeyDown={e => { if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) openMenuFromKey(e, { kind: "job", id: item.id }); }}>
                    <span className={`files-row-icon files-row-icon--${item.status}`}>{rowIcon(item.status)}</span>
                    <span className="files-row-text">
                        <span className="files-row-name">{titles[`job:${item.id}`] ?? stripExt(item.name)}</span>
                        {item.status === "processing" && <span className="files-row-sub" id={`file-phase-${item.id}`} data-testid={`file-phase-${item.id}`} role="status">{phaseLabel(item)}</span>}
                        {item.status === "done" && item.historySaving && <span className="files-row-sub">Saving…</span>}
                        {item.status === "done" && item.historyError && <span className="files-row-sub files-row-sub--warn">Not saved to history</span>}
                    </span>
                    {trailing && <span className={`files-row-trailing${item.status === "error" ? " files-row-trailing--warn" : ""}`}>{trailing}</span>}
                </button>
                {item.status === "queued" && (
                    <button type="button" id={`file-remove-${item.id}`} data-testid={`file-remove-${item.id}`} className="files-row-remove"
                        onClick={() => removeFile(item.id)} title="Remove from queue" aria-label={`Remove ${item.name}`}><IconX size={11} /></button>
                )}
            </div>
        );
    };

    const historyRow = (record: FileHistoryRecord) => {
        const isSelected = active?.kind === "history" && active.id === record.id;
        const hit = hits?.find(h => h.id === record.id);
        const name = record.audio_source ?? record.source_path?.split(/[\\/]/).pop() ?? "Audio file";
        return (
            <div key={`h${record.id}`} className={`files-row files-row--saved${isSelected ? " files-row--selected" : ""}`}>
                <button type="button" className="files-row-main" aria-current={isSelected ? "true" : undefined}
                    id={`file-history-row-${record.id}`} data-testid={`file-history-row-${record.id}`}
                    onClick={() => select({ kind: "history", id: record.id })} title={record.source_path ?? undefined}
                    onContextMenu={e => openMenuAt(e, { kind: "history", id: record.id })}
                    onKeyDown={e => { if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) openMenuFromKey(e, { kind: "history", id: record.id }); }}>
                    <span className="files-row-icon">{rowIcon("saved")}</span>
                    <span className="files-row-text">
                        <span className="files-row-name">{titles[`rec:${record.id}`] ?? record.display_name ?? stripExt(name)}</span>
                        {hit && <span className="files-row-sub files-row-snippet">{highlight(passage(hit.text, query), query)}</span>}
                    </span>
                    <span className="files-row-trailing">{record.duration_ms != null ? formatDuration(record.duration_ms) : ""}</span>
                </button>
            </div>
        );
    };

    // Day groups; this session's unsaved files lead "Today".
    const groups: { label: string; rows: React.ReactNode[] }[] = [];
    const groupFor = (label: string) => {
        let group = groups.find(g => g.label === label);
        if (!group) { group = { label, rows: [] }; groups.push(group); }
        return group;
    };
    for (const item of sessionMatches) groupFor(hits || needle ? "This session" : "Today").rows.push(sessionRow(item));
    for (const record of visibleHistoryRows) groupFor(hits ? "Saved transcripts" : dayLabel(record.created_at)).rows.push(historyRow(record));

    const detail = () => {
        if (activeJob) {
            const item = activeJob;
            return (
                <>
                    <div className="files-detail-head">
                        <div className="files-detail-title">
                            <FileLibraryTitle key={item.id} title={titles[`job:${item.id}`] ?? stripExt(item.name)}
                                originalName={item.path.split(/[\\/]/).pop() ?? item.name}
                                editing={renaming === `job:${item.id}`} onEditingChange={open => setRenaming(open ? `job:${item.id}` : null)}
                                onRename={async title => {
                                    if (item.status === "done" && !item.historyError && item.transcript.trim()) {
                                        await invoke("rename_file_transcript", { jobId: item.id, title });
                                        setHistoryRefreshKey(key => key + 1);
                                    }
                                    rememberTitle(`job:${item.id}`, title);
                                }} />
                            <p className="files-detail-meta">
                                {item.status === "done" ? <>
                                    <span>{new Date(item.completedAt ?? Date.now()).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</span>
                                    {item.audioDurationMs != null && <span>{formatDuration(item.audioDurationMs)}</span>}
                                    <span title={item.modelId ?? undefined}>{engineLabel(item.engine, item.modelId)}</span>
                                    {item.audioDurationMs != null && item.processingTimeMs != null && formatRealtime(item.audioDurationMs, item.processingTimeMs) && (
                                        <span title="Full file duration divided by total processing time, including model loading, decoding, and silence removal.">{formatRealtime(item.audioDurationMs, item.processingTimeMs)} overall speed</span>
                                    )}
                                </> : item.status === "queued" ? <span>Queued · will use {engineLabel(item.engine, item.modelId)}</span>
                                : item.status === "processing" ? <span>{engineLabel(item.engine, item.modelId)}</span>
                                : <span>{item.status === "cancelled" ? "Cancelled" : "Failed"}</span>}
                            </p>
                        </div>
                        <div className="files-detail-actions">
                            {item.status === "done" && <>
                                <button type="button" id={`file-copy-${item.id}`} data-testid={`file-copy-${item.id}`} className="files-btn"
                                    onClick={() => copyText(item.transcript)} aria-label={`Copy transcript for ${item.name}`}><IconCopy size={13} /> Copy</button>
                                <button type="button" id={`file-export-${item.id}`} data-testid={`file-export-${item.id}`} className="files-btn"
                                    onClick={() => void exportTranscript(titles[`job:${item.id}`] ? `${titles[`job:${item.id}`]}.txt` : item.name, item.transcript)}><IconDownloadFile size={13} /> Export</button>
                            </>}
                            {item.status === "processing" && (
                                <button type="button" id={`file-cancel-${item.id}`} data-testid={`file-cancel-${item.id}`} className="files-btn files-btn--danger"
                                    onClick={() => cancelTranscription(item)} aria-label={`Cancel transcription for ${item.name}`}>Cancel</button>
                            )}
                            {item.status === "error" && (
                                <button type="button" id={`file-retry-${item.id}`} data-testid={`file-retry-${item.id}`} className="files-btn"
                                    onClick={() => retranscribe(item)} disabled={isDisabled} aria-label={`Retry transcribing ${item.name}`}
                                    title={`Retry with ${engineLabel(activeEngineRef.current, activeModelIdRef.current)}`}><IconRetry size={13} /> Retry</button>
                            )}
                            {item.status === "cancelled" && (
                                <button type="button" id={`file-run-${item.id}`} data-testid={`file-run-${item.id}`} className="files-btn"
                                    onClick={() => retranscribe(item)} disabled={isDisabled} aria-label={`Transcribe ${item.name}`}><IconPlay size={12} /> Transcribe</button>
                            )}
                            {item.status !== "processing" && item.status !== "queued" && (
                                <div className="files-menu">
                                    <button ref={menuAnchorRef} type="button" className="files-btn files-btn--icon" aria-haspopup="menu" aria-expanded={menuOpen}
                                        id={`file-more-${item.id}`} data-testid={`file-more-${item.id}`} aria-label={`More actions for ${item.name}`}
                                        onClick={() => { setMenuPoint(null); setMenuOpen(open => !open); }}>⋯</button>
                                </div>
                            )}
                            <Menu anchorRef={menuAnchorRef} anchorPoint={menuPoint} open={menuOpen} onClose={() => setMenuOpen(false)} label={`Actions for ${item.name}`}>
                                {item.status === "done" && <>
                                    <button id="file-transcription-panel-button-1" data-testid="file-transcription-panel-button-1" type="button" role="menuitem" disabled={!item.transcript}
                                        onClick={() => { setMenuOpen(false); void copyText(item.transcript).then(ok => { if (ok) setNotice("Transcript copied."); }); }}>Copy transcript</button>
                                    <button id="file-transcription-panel-button-2" data-testid="file-transcription-panel-button-2" type="button" role="menuitem" disabled={!item.transcript}
                                        onClick={() => { setMenuOpen(false); void exportTranscript(titles[`job:${item.id}`] ? `${titles[`job:${item.id}`]}.txt` : item.name, item.transcript); }}>Export…</button>
                                    <div id="file-transcription-panel-div-3" data-testid="file-transcription-panel-div-3" className="app-menu-separator" role="separator" />
                                    <button id="file-transcription-panel-button-4" data-testid="file-transcription-panel-button-4" type="button" role="menuitem" disabled={item.historySaving}
                                        onClick={() => { setMenuOpen(false); setRenaming(`job:${item.id}`); }}>Rename…</button>
                                    <button type="button" role="menuitem" id={`file-rerun-${item.id}`} data-testid={`file-rerun-${item.id}`}
                                        onClick={() => { setMenuOpen(false); retranscribe(item); }} disabled={item.historySaving || isDisabled}
                                        aria-label={`Re-transcribe ${item.name} with ${engineLabel(activeEngineRef.current, activeModelIdRef.current)}`}>
                                        Re-run with {engineLabel(activeEngineRef.current, activeModelIdRef.current)}
                                    </button>
                                </>}
                                {(item.status === "error" || item.status === "cancelled") && (
                                    <button id="file-transcription-panel-button-5" data-testid="file-transcription-panel-button-5" type="button" role="menuitem" disabled={isDisabled} onClick={() => { setMenuOpen(false); retranscribe(item); }}>
                                        {item.status === "error" ? "Retry" : "Transcribe"} with {engineLabel(activeEngineRef.current, activeModelIdRef.current)}
                                    </button>
                                )}
                                {onProcessAsMeeting && item.status !== "processing" && (
                                    <button type="button" role="menuitem" id={`file-as-meeting-${item.id}`} data-testid={`file-as-meeting-${item.id}`}
                                        title="Transcribe it as a meeting: tell the speakers apart and write a summary"
                                        onClick={() => { setMenuOpen(false); onProcessAsMeeting(item.path, titles[`job:${item.id}`] ?? stripExt(item.name)); }}>Process as meeting…</button>
                                )}
                                {item.status === "processing" && <>
                                    <button id="file-transcription-panel-button-6" data-testid="file-transcription-panel-button-6" type="button" role="menuitem" className="app-menu-danger" onClick={() => { setMenuOpen(false); void cancelTranscription(item); }}>Cancel transcription</button>
                                    <button id="file-transcription-panel-button-7" data-testid="file-transcription-panel-button-7" type="button" role="menuitem" onClick={() => { setMenuOpen(false); void togglePause(); }}>{paused ? "Resume all files" : "Pause all files"}</button>
                                </>}
                                <div id="file-transcription-panel-div-8" data-testid="file-transcription-panel-div-8" className="app-menu-separator" role="separator" />
                                <button id="file-transcription-panel-button-9" data-testid="file-transcription-panel-button-9" type="button" role="menuitem" onClick={() => void revealSource(item.path)}>Show in {navigator.userAgent.includes("Windows") ? "Explorer" : "Finder"}</button>
                                <button id="file-transcription-panel-button-10" data-testid="file-transcription-panel-button-10" type="button" role="menuitem" onClick={() => { setMenuOpen(false); void copyText(item.path).then(ok => { if (ok) setNotice("File path copied."); }); }}>Copy file path</button>
                                {item.status !== "processing" && <>
                                    <div id="file-transcription-panel-div-11" data-testid="file-transcription-panel-div-11" className="app-menu-separator" role="separator" />
                                    <button type="button" role="menuitem" id={`file-remove-${item.id}`} data-testid={`file-remove-${item.id}`}
                                        onClick={() => { setMenuOpen(false); if (!item.historySaving) { removeFile(item.id); setSelection(null); } }}
                                        disabled={item.historySaving} aria-label={`Remove ${item.name}`}>{item.status === "queued" ? "Remove from queue" : "Remove from list"}</button>
                                </>}
                            </Menu>
                        </div>
                    </div>
                    {item.status === "processing" && (
                        <div className="files-detail-progress">
                            <p className="files-detail-phase">{phaseLabel(item)}</p>
                            {steps(item)}
                            <span className="file-card-live-speed" data-testid={`file-live-speed-${item.id}`} title="Average speech audio recognized per second of model inference. Updates after each completed chunk; excludes model loading, decoding, and silence removal.">
                                {item.transcribedAudioMs != null && item.transcriptionTimeMs != null && formatRealtime(item.transcribedAudioMs, item.transcriptionTimeMs)
                                    ? `Speech speed: ${formatRealtime(item.transcribedAudioMs, item.transcriptionTimeMs)} realtime · ${formatDuration(item.transcribedAudioMs)} speech processed`
                                    : "Measuring speech speed…"}
                            </span>
                            {item.cancelError && <p id={`file-cancel-error-${item.id}`} data-testid={`file-cancel-error-${item.id}`} className="file-card-error" role="alert">{item.cancelError}</p>}
                        </div>
                    )}
                    {item.status === "queued" && <p className="files-detail-empty">Waiting for the files ahead of it.</p>}
                    {(item.status === "error" || item.status === "cancelled") && item.error && (
                        <p id={`file-error-${item.id}`} data-testid={`file-error-${item.id}`} className="file-card-error" role="alert">{item.error}</p>
                    )}
                    {item.status === "done" && item.historySaving && steps(item)}
                    {item.status === "done" && item.historySaving && (
                        <p id={`file-history-saving-${item.id}`} data-testid={`file-history-saving-${item.id}`} className="files-detail-note" role="status">Saving transcript to history…</p>
                    )}
                    {item.status === "done" && item.historyError && (
                        <p id={`file-history-error-${item.id}`} data-testid={`file-history-error-${item.id}`} className="file-card-error" role="alert">
                            Transcript ready, but history save failed: {item.historyError}{" "}
                            <button id={`file-retry-history-save-${item.id}`} data-testid={`file-retry-history-save-${item.id}`} type="button"
                                className="files-btn" onClick={() => retryHistorySave(item)} disabled={item.historySaving}
                                title="Retry saving transcript to history">Retry save</button>
                        </p>
                    )}
                    {item.status !== "queued" && item.status !== "processing" && !item.historySaving && (
                        <>
                            <button id={`file-details-${item.id}`} data-testid={`file-details-${item.id}`} type="button" className="files-link"
                                aria-label={`Transcription details for ${item.name}`} aria-expanded={stepsFor === `job:${item.id}`}
                                onClick={() => setStepsFor(open => open === `job:${item.id}` ? null : `job:${item.id}`)}>
                                {stepsFor === `job:${item.id}` ? "Hide steps" : "Show steps"}
                            </button>
                            {stepsFor === `job:${item.id}` && steps(item)}
                        </>
                    )}
                    {item.status === "done" && (item.transcript
                        ? <div id={`file-transcript-text-${item.id}`} data-testid={`file-transcript-text-${item.id}`} className="files-transcript" tabIndex={0}><span className="files-transcript-text">{highlight(item.transcript, query)}</span></div>
                        : <p className="files-detail-empty">No speech was recognized in this file.</p>)}
                </>
            );
        }
        if (activeRecord) {
            const record = activeRecord;
            const name = record.audio_source ?? record.source_path?.split(/[\\/]/).pop() ?? "Audio file";
            const loadingFull = !history.records.some(r => r.id === record.id) && !fetched.has(record.id);
            return (
                <>
                    <div className="files-detail-head">
                        <div className="files-detail-title">
                            <FileLibraryTitle key={record.id} title={titles[`rec:${record.id}`] ?? record.display_name ?? stripExt(name)}
                                originalName={name}
                                editing={renaming === `rec:${record.id}`} onEditingChange={open => setRenaming(open ? `rec:${record.id}` : null)}
                                onRename={async title => {
                                    await invoke("rename_file_transcript", { id: record.id, title });
                                    rememberTitle(`rec:${record.id}`, title);
                                    setFetched(previous => new Map(previous).set(record.id, { ...record, display_name: title }));
                                    void history.refresh();
                                }} />
                            <p className="files-detail-meta">
                                <span>{new Date(record.created_at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</span>
                                {record.duration_ms != null && <span>{formatDuration(record.duration_ms)}</span>}
                                {record.engine && <span title={record.model_id ?? undefined}>{engineLabel(record.engine, record.model_id)}</span>}
                                {record.duration_ms != null && record.processing_time_ms != null && formatRealtime(record.duration_ms, record.processing_time_ms) && (
                                    <span>{formatRealtime(record.duration_ms, record.processing_time_ms)} overall speed</span>
                                )}
                            </p>
                        </div>
                        <div className="files-detail-actions">
                            <button type="button" id={`file-history-copy-${record.id}`} data-testid={`file-history-copy-${record.id}`} className="files-btn"
                                onClick={() => void copyText(record.transcript).then(ok => { if (ok) setNotice("Transcript copied."); })} disabled={loadingFull}><IconCopy size={13} /> Copy</button>
                            <button type="button" id={`file-history-export-${record.id}`} data-testid={`file-history-export-${record.id}`} className="files-btn"
                                onClick={() => void exportTranscript((titles[`rec:${record.id}`] ?? record.display_name) ? `${titles[`rec:${record.id}`] ?? record.display_name}.txt` : name, record.transcript)} disabled={loadingFull}><IconDownloadFile size={13} /> Export</button>
                            <div className="files-menu">
                                <button ref={menuAnchorRef} type="button" className="files-btn files-btn--icon" aria-haspopup="menu" aria-expanded={menuOpen}
                                    id={`file-history-more-${record.id}`} data-testid={`file-history-more-${record.id}`} aria-label={`More actions for ${name}`}
                                    onClick={() => { setMenuPoint(null); setMenuOpen(open => !open); setConfirmDelete(false); }}>⋯</button>
                                <Menu anchorRef={menuAnchorRef} anchorPoint={menuPoint} open={menuOpen} onClose={() => { setMenuOpen(false); setConfirmDelete(false); }} label={`Actions for ${name}`}>
                                        <button id="file-transcription-panel-button-12" data-testid="file-transcription-panel-button-12" type="button" role="menuitem" disabled={loadingFull}
                                            onClick={() => { setMenuOpen(false); void copyText(record.transcript).then(ok => { if (ok) setNotice("Transcript copied."); }); }}>Copy transcript</button>
                                        <button id="file-transcription-panel-button-13" data-testid="file-transcription-panel-button-13" type="button" role="menuitem" disabled={loadingFull}
                                            onClick={() => { setMenuOpen(false); void exportTranscript((titles[`rec:${record.id}`] ?? record.display_name) ? `${titles[`rec:${record.id}`] ?? record.display_name}.txt` : name, record.transcript); }}>Export…</button>
                                        <div id="file-transcription-panel-div-14" data-testid="file-transcription-panel-div-14" className="app-menu-separator" role="separator" />
                                        {record.source_path && <button id="file-transcription-panel-button-15" data-testid="file-transcription-panel-button-15" type="button" role="menuitem" disabled={isDisabled}
                                            onClick={() => { setMenuOpen(false); addPaths([record.source_path!], record.import_method === "drop" ? "drop" : "picker"); }}>
                                            Transcribe again with {engineLabel(activeEngineRef.current, activeModelIdRef.current)}
                                        </button>}
                                        {record.source_path && onProcessAsMeeting && <button type="button" role="menuitem"
                                            id={`file-history-as-meeting-${record.id}`} data-testid={`file-history-as-meeting-${record.id}`}
                                            title="Transcribe it as a meeting: tell the speakers apart and write a summary"
                                            onClick={() => { setMenuOpen(false); onProcessAsMeeting(record.source_path!, titles[`rec:${record.id}`] ?? record.display_name ?? stripExt(name)); }}>
                                            Process as meeting…
                                        </button>}
                                        <button id="file-transcription-panel-button-16" data-testid="file-transcription-panel-button-16" type="button" role="menuitem" disabled={loadingFull}
                                            onClick={() => { setMenuOpen(false); setRenaming(`rec:${record.id}`); }}>Rename…</button>
                                        {record.source_path && <>
                                            <div id="file-transcription-panel-div-17" data-testid="file-transcription-panel-div-17" className="app-menu-separator" role="separator" />
                                            <button id="file-transcription-panel-button-18" data-testid="file-transcription-panel-button-18" type="button" role="menuitem" onClick={() => void revealSource(record.source_path!)}>
                                                Show in {navigator.userAgent.includes("Windows") ? "Explorer" : "Finder"}
                                            </button>
                                            <button id="file-transcription-panel-button-19" data-testid="file-transcription-panel-button-19" type="button" role="menuitem" onClick={() => { setMenuOpen(false); void copyText(record.source_path!).then(ok => { if (ok) setNotice("File path copied."); }); }}>Copy file path</button>
                                        </>}
                                        <div id="file-transcription-panel-div-20" data-testid="file-transcription-panel-div-20" className="app-menu-separator" role="separator" />
                                        <button type="button" role="menuitem" className="app-menu-danger"
                                            id={`file-history-delete-${record.id}`} data-testid={`file-history-delete-${record.id}`}
                                            onClick={() => confirmDelete ? void deleteRecord(record) : setConfirmDelete(true)}>
                                            {confirmDelete ? "Click again to delete" : "Delete transcript"}
                                        </button>
                                </Menu>
                            </div>
                        </div>
                    </div>
                    <button id="file-transcription-panel-button-21" data-testid="file-transcription-panel-button-21" type="button" className="files-link" aria-expanded={stepsFor === `rec:${record.id}`}
                        onClick={() => setStepsFor(open => open === `rec:${record.id}` ? null : `rec:${record.id}`)}>
                        {stepsFor === `rec:${record.id}` ? "Hide details" : "Details"}
                    </button>
                    {stepsFor === `rec:${record.id}` && (
                        <dl className="file-history-metadata">
                            <dt>Model</dt><dd>{record.model_id ? <>{formatModelDisplay(record.model_id)} <code>({record.model_id})</code></> : "Unknown (older entry)"}</dd>
                            <dt>Source path</dt><dd>{record.source_path ?? "Not recorded for this older entry"}</dd>
                            <dt>Imported via</dt><dd>{importMethodLabel(record.import_method)}</dd>
                            {record.processing_time_ms != null && <><dt>Processing time</dt><dd>{(record.processing_time_ms / 1000).toFixed(1)} seconds</dd></>}
                        </dl>
                    )}
                    {loadingFull ? <p id="file-transcription-panel-p-22" data-testid="file-transcription-panel-p-22" className="files-detail-empty" role="status">Loading transcript…</p>
                        : <div className="files-transcript" tabIndex={0} data-testid={`file-history-transcript-${record.id}`}><span className="files-transcript-text">{highlight(record.transcript, query)}</span></div>}
                </>
            );
        }
        return <p className="files-detail-empty">Select a file to read its transcript.</p>;
    };

    return (
        <div className={`file-panel files-library${isDragOver ? " files-library--dragover" : ""}${(selection && (selectedJob || selectedRecord)) ? " files-library--has-selection" : ""}`}
            id="file-drop-zone" data-testid="file-drop-zone" role="region" aria-label="Audio file drop zone"
            onDragOver={isDisabled ? undefined : onDragOver} onDragLeave={isDisabled ? undefined : onDragLeave} onDrop={isDisabled ? undefined : onDrop}>
            <div className="files-header">
                <div className="files-header-title">
                    <h1>Files</h1>
                    <p>{history.records.length > 0 ? `${history.records.length}${history.hasMore ? "+" : ""} saved ${history.records.length === 1 ? "transcript" : "transcripts"}${totalAudioMs > 0 ? ` · ${formatDuration(totalAudioMs)} of audio` : ""}` : "Transcribe recordings, lectures and voice memos"}</p>
                </div>
                {isVoiceEnrolling ? <p id="file-transcription-panel-p-23" data-testid="file-transcription-panel-p-23" className="files-header-busy" role="status">Voice setup in progress · finish it before adding files</p>
                    : isModelLoading ? <p id="file-transcription-panel-p-24" data-testid="file-transcription-panel-p-24" className="files-header-busy" role="status">Loading model… you can add files once it's ready</p> : null}
                <button type="button" id="file-browse-btn" data-testid="file-browse-btn" className="files-btn files-btn--primary"
                    onClick={handleBrowse} disabled={isDisabled} aria-label="Browse audio files"><IconPlus size={13} /> Add files</button>
            </div>
            {importError && <p id="file-import-error" data-testid="file-import-error" className="file-card-error" role="alert">{importError}</p>}
            {copyError && <p id="file-copy-error" data-testid="file-copy-error" className="file-card-error" role="alert">{copyError}</p>}

            {isEmpty ? (
                <div className="files-empty">
                    <div className="file-drop-icon" aria-hidden="true">
                        <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
                            <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="17 8 12 3 7 8" /><line x1="12" y1="3" x2="12" y2="15" />
                        </svg>
                    </div>
                    <p className="file-drop-title">Drop audio files here</p>
                    <p className="file-drop-hint">One or more files · WAV, MP3, M4A, FLAC, OGG, MP4. Transcripts are saved here; the audio stays where it is.</p>
                </div>
            ) : (
                <div className="files-shell">
                    <aside className="files-list" aria-label="Transcribed files">
                        <label className="files-search">
                            <IconSearch size={13} />
                            <input type="search" id="files-search" data-testid="files-search" aria-label="Search transcripts" placeholder="Search transcripts"
                                value={query} onChange={e => setQuery(e.target.value)} onKeyDown={e => { if (e.key === "Escape") setQuery(""); }} />
                        </label>
                        {(hasActive || paused) && (
                            <div id="file-transcription-panel-div-25" data-testid="file-transcription-panel-div-25" className="files-progress" role="status">
                                <div className="files-progress-head">
                                    <span className="files-progress-label">{paused && hasActive ? `Paused · ${left} left` : hasActive ? `Transcribing · ${left} left` : "Paused"}</span>
                                    {pauseError && <span id="file-transcription-panel-span-26" data-testid="file-transcription-panel-span-26" className="file-card-error" role="alert">{pauseError}</span>}
                                    <span className="files-progress-actions">
                                    <button type="button" id="file-queue-pause-all" data-testid="file-queue-pause-all"
                                        className={`file-queue-pause${paused ? " file-queue-pause--paused" : ""}`} onClick={() => void togglePause()} aria-pressed={paused}
                                        title={paused ? "Continue transcribing files" : "Stop after the current section; dictation keeps working"}>{paused ? "Resume" : "Pause all"}</button>
                                    {hasActive && <button type="button" id="file-queue-cancel-all" data-testid="file-queue-cancel-all" className="file-queue-cancel-all"
                                        onClick={cancelAll} aria-label="Cancel all queued and active file transcriptions">Cancel all</button>}
                                    </span>
                                </div>
                                {hasActive && <div className="files-progress-bar" aria-hidden="true"><span style={{ width: `${Math.round(100 * batchFinished / Math.max(1, batchFinished + left))}%` }} /></div>}
                                {processingOnOtherModel && <p className="files-progress-note">The file in progress finishes on the model it started with. Queued files will use the model you just picked.</p>}
                            </div>
                        )}
                        <div className="files-list-scroll">
                            {searchError && <p id="file-transcription-panel-p-27" data-testid="file-transcription-panel-p-27" className="file-card-error" role="alert">Search failed: {searchError}</p>}
                            {history.error && <p id="file-history-error" data-testid="file-history-error" className="file-card-error" role="alert">Could not load file history: {history.error}</p>}
                            {groups.map(group => (
                                <section key={group.label} className="files-group" aria-label={group.label}>
                                    <h3>{group.label}</h3>
                                    {group.rows}
                                </section>
                            ))}
                            {query && groups.length === 0 && <p id="file-transcription-panel-p-28" data-testid="file-transcription-panel-p-28" className="files-list-empty" role="status">No transcript mentions “{query.trim()}”.</p>}
                            {history.loading && history.records.length === 0 && <p id="file-transcription-panel-p-29" data-testid="file-transcription-panel-p-29" className="files-list-empty" role="status">Loading history…</p>}
                            {!hits && history.hasMore && (
                                <button type="button" id="file-history-load-more-btn" data-testid="file-history-load-more-btn" className="files-load-more"
                                    disabled={history.loading} onClick={() => void history.loadMore()}>Load older transcripts</button>
                            )}
                        </div>
                    </aside>
                    <section className="files-detail" aria-label="Selected file" data-testid="files-detail">
                        <button id="file-transcription-panel-button-30" data-testid="file-transcription-panel-button-30" type="button" className="files-back" onClick={() => setSelection(null)}><IconChevronRight size={13} style={{ transform: "rotate(180deg)" }} /> Files</button>
                        {notice && <p id="file-transcription-panel-p-31" data-testid="file-transcription-panel-p-31" className="files-detail-note" role="status">{notice}</p>}
                        {actionError && <p id="file-transcription-panel-p-32" data-testid="file-transcription-panel-p-32" className="file-card-error" role="alert">{actionError}</p>}
                        {detail()}
                    </section>
                </div>
            )}
            {isDragOver && <div className="files-drop-overlay" aria-hidden="true">Drop to add files</div>}
        </div>
    );
}

type Selection = { kind: "job"; id: string } | { kind: "history"; id: number };
interface LibraryHit { id: number; kind: string; title: string; text: string; created_at: string }

function dayLabel(iso: string) {
    const day = new Date(iso); const today = new Date();
    const start = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    const days = Math.round((start(today) - start(day)) / 86_400_000);
    if (days <= 0) return "Today";
    if (days === 1) return "Yesterday";
    if (days < 7) return day.toLocaleDateString(undefined, { weekday: "long" });
    return day.toLocaleDateString(undefined, { month: "long", day: "numeric", ...(day.getFullYear() !== today.getFullYear() ? { year: "numeric" } : {}) });
}

function passage(text: string, query: string) {
    const at = text.toLocaleLowerCase().indexOf(query.trim().toLocaleLowerCase());
    const start = Math.max(0, at - 40);
    return `${start ? "…" : ""}${text.slice(start, start + 140)}${start + 140 < text.length ? "…" : ""}`;
}

/** Marks every occurrence of `query` in `text`. */
function highlight(text: string, query: string): React.ReactNode {
    const needle = query.trim();
    if (!needle) return text;
    const lower = text.toLocaleLowerCase(), target = needle.toLocaleLowerCase();
    const parts: React.ReactNode[] = [];
    let from = 0;
    for (let at = lower.indexOf(target); at >= 0; at = lower.indexOf(target, from)) {
        if (at > from) parts.push(text.slice(from, at));
        parts.push(<mark key={at}>{text.slice(at, at + needle.length)}</mark>);
        from = at + needle.length;
    }
    if (from < text.length) parts.push(text.slice(from));
    return parts;
}

export const FileTranscriptionPanel = memo(FileTranscriptionPanelComponent);
