import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { settingsStore } from "../settings";
import type { SystemInfo } from "../modelRecommendations";
import { asUseCase, type SpeechMachine } from "../utils/speechChoices";

/**
 * This computer, as the speech model choices need it: hardware, Apple Silicon
 * or not, and what setup said Taurscribe is used for. Null until all three
 * were asked for, so the choices are drawn once and don't reshuffle.
 */
export function useSpeechMachine(): SpeechMachine | null {
    const [machine, setMachine] = useState<SpeechMachine | null>(null);
    useEffect(() => {
        let alive = true;
        // Setup can pick the use case after this mounted: follow it.
        let changed: { value: string | null } | null = null;
        let unlisten: (() => void) | undefined;
        settingsStore()
            .then(store => store.onKeyChange<string>("onboarding_use_case", value => {
                if (!alive) return;
                changed = { value: value ?? null };
                setMachine(m => m ? { ...m, useCase: asUseCase(value ?? null) } : m);
            }))
            .then(fn => { if (alive) unlisten = fn; else fn(); })
            .catch(() => {});
        Promise.all([
            invoke<SystemInfo | null>("get_system_info").catch(() => null),
            invoke<boolean>("is_apple_silicon").catch(() => false),
            settingsStore().then(store => store.get<string>("onboarding_use_case")).catch(() => null),
        ]).then(([sysInfo, isAppleSilicon, useCase]) => {
            if (alive) setMachine({ sysInfo: sysInfo ?? null, isAppleSilicon: isAppleSilicon === true, useCase: asUseCase(changed ? changed.value : useCase) });
        });
        return () => { alive = false; unlisten?.(); };
    }, []);
    return machine;
}
