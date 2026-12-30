import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { Store } from "@tauri-apps/plugin-store";
import type { ASREngine } from "./useEngineSwitch";
import { serialTasks } from "../shared/serialTasks";
import { settingsStore } from "../settings/store";
import { log } from "../shared/log";

export interface AutoUnloadOption {
    label: string;
    shortLabel: string;
    value: number;
    description: string;
}

/** Settings key: load the chosen speech model at launch (unset means yes). */
export const LOAD_MODEL_ON_LAUNCH_KEY = "load_model_on_launch";

/** Settings key: dictate with a smaller model while memory is too low for the chosen one (low_memory.rs; unset means no). */
export const SMALLER_MODEL_WHEN_LOW_KEY = "smaller_model_when_low";
/** The model that stands in (gguf_asr.rs `STAND_IN`). */
export const STAND_IN_MODEL_ID = "cohere-transcribe-2.0-nano";

export const AUTO_UNLOAD_OPTIONS: AutoUnloadOption[] = [
    { label: "Immediately", shortLabel: "⚡ Instant", value: 1, description: "Unload right after each transcription. Frees memory at once, but every dictation waits for the model to load again" },
    { label: "5 minutes", shortLabel: "5m", value: 300, description: "Unload after 5 minutes of inactivity" },
    { label: "15 minutes", shortLabel: "15m", value: 900, description: "Unload after 15 minutes of inactivity" },
    { label: "30 minutes", shortLabel: "30m", value: 1800, description: "Unload after 30 minutes of inactivity (Recommended)" },
    { label: "1 hour", shortLabel: "1h", value: 3600, description: "Unload after 1 hour of inactivity" },
    { label: "Never", shortLabel: "Never", value: 0, description: "Keep model in memory indefinitely until manually unloaded" },
];

export function formatTimeoutLabel(seconds: number): string {
    switch (seconds) {
        case 0: return "Never";
        case 1: return "Instant";
        case 300: return "5m";
        case 900: return "15m";
        case 1800: return "30m";
        case 3600: return "1h";
        default:
            if (seconds < 60) return `${seconds}s`;
            if (seconds < 3600) return `${Math.round(seconds / 60)}m`;
            return `${Math.round(seconds / 3600)}h`;
    }
}

interface UseAutoUnloadParams {
    setLoadedEngine: (engine: ASREngine | null) => void;
    setHeaderStatus: (msg: string, dur?: number) => void;
}

export function useAutoUnload({
    setLoadedEngine,
    setHeaderStatus,
}: UseAutoUnloadParams) {
    const [timeoutSeconds, setTimeoutSeconds] = useState<number>(1800); // 30 min default
    const [isMenuOpen, setIsMenuOpen] = useState(false);
    const storeRef = useRef<Store | null>(null);
    const preferenceRevisionRef = useRef(0);
    const preferenceQueueRef = useRef(serialTasks());
    const appliedTimeoutRef = useRef(1800);
    const mountedRef = useRef(true);

    // ── Load saved preference on mount ────────────────────────────────────────
    useEffect(() => {
        let isMounted = true;
        mountedRef.current = true;
        const revision = preferenceRevisionRef.current;
        const init = async () => {
            try {
                const store = await settingsStore();
                storeRef.current = store;
                const saved = await store.get<number>("auto_unload_timeout_secs");
                if (!isMounted || revision !== preferenceRevisionRef.current) return;
                const seconds = typeof saved === "number" && Number.isSafeInteger(saved) && saved >= 0 ? saved : 1800;
                await preferenceQueueRef.current(async () => {
                    if (!isMounted || revision !== preferenceRevisionRef.current) return;
                    await invoke("set_auto_unload_timeout", { seconds });
                    appliedTimeoutRef.current = seconds;
                    if (isMounted && revision === preferenceRevisionRef.current) setTimeoutSeconds(seconds);
                });
            } catch (e) {
                log.warn("[AUTO-UNLOAD] Failed to load settings.json:", e);
            }
        };
        init();
        return () => {
            isMounted = false;
            mountedRef.current = false;
        };
    }, []);

    // ── Listen for auto-unload event from Rust background watchdog ─────────────
    useEffect(() => {
        let unlisten: (() => void) | undefined;
        let active = true;
        listen<{ timeout_seconds: number; unloaded_engines: string[]; reason?: string }>(
            EVENTS.modelAutoUnloaded,
            (event) => {
                if (!active) return;
                setLoadedEngine(null);
                if (event.payload.reason === "nuextract") {
                    setHeaderStatus("Speech model unloaded to make room for Taurscribe Actions. It loads again when you dictate.", 7000);
                    return;
                }
                const timeoutLabel = formatTimeoutLabel(event.payload.timeout_seconds);
                const msg = event.payload.timeout_seconds === 1
                    ? "Model unloaded after transcribing to free memory"
                    : `Model unloaded after ${timeoutLabel} idle to free memory`;
                setHeaderStatus(msg, 6000);
            },
        ).then((fn) => {
            if (active) unlisten = fn; else fn();
        }).catch(log.error);

        return () => {
            active = false;
            unlisten?.();
        };
    }, [setLoadedEngine, setHeaderStatus]);

    // ── Change timeout setting ────────────────────────────────────────────────
    const updateTimeout = useCallback(
        async (newSeconds: number) => {
            const revision = ++preferenceRevisionRef.current;
            setTimeoutSeconds(newSeconds);
            await preferenceQueueRef.current(async () => {
                try {
                    await invoke("set_auto_unload_timeout", { seconds: newSeconds });
                } catch (e) {
                    log.error("[AUTO-UNLOAD] Failed to apply timeout:", e);
                    if (mountedRef.current && revision === preferenceRevisionRef.current) {
                        setTimeoutSeconds(appliedTimeoutRef.current);
                        setHeaderStatus(`Failed to change auto-unload timeout: ${e}`, 6000);
                    }
                    return;
                }
                appliedTimeoutRef.current = newSeconds;
                try {
                    const store = storeRef.current ?? (await settingsStore());
                    storeRef.current = store;
                    await store.set("auto_unload_timeout_secs", newSeconds);
                    await store.save();
                } catch (e) {
                    log.error("[AUTO-UNLOAD] Failed to save timeout:", e);
                    if (mountedRef.current && revision === preferenceRevisionRef.current) {
                        setHeaderStatus(`Auto-unload timeout applied, but could not save the preference: ${e}`, 6000);
                    }
                }
            });
        },
        [setHeaderStatus],
    );

    return {
        timeoutSeconds,
        isMenuOpen,
        setIsMenuOpen,
        updateTimeout,
    };
}
