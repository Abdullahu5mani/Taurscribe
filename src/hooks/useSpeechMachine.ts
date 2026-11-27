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
        Promise.all([
            invoke<SystemInfo | null>("get_system_info").catch(() => null),
            invoke<boolean>("is_apple_silicon").catch(() => false),
            settingsStore().then(store => store.get<string>("onboarding_use_case")).catch(() => null),
        ]).then(([sysInfo, isAppleSilicon, useCase]) => {
            if (alive) setMachine({ sysInfo: sysInfo ?? null, isAppleSilicon: isAppleSilicon === true, useCase: asUseCase(useCase) });
        });
        return () => { alive = false; };
    }, []);
    return machine;
}
