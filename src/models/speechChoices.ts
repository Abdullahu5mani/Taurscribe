// The speech models as Settings and the engine picker offer them: up to three
// plain choices ("Fast", "Accurate", "More languages") picked for this
// computer, one of them recommended, and every other model under "More models".
// Names and sizes come from the catalog (src/models/modelCatalog.json).
import type { DownloadableModel } from "../shared/types/catalog";
import {
    computeModelRecommendation, whisperModelIdFor,
    type OnboardingUseCase, type SystemInfo,
} from "./modelRecommendations";
import { COHERE2_DEFAULT_MODEL } from "../shared/types/engine";
import { getEngineForModelId, whisperCatalogId } from "./engineUtils";
import type { EngineId } from "../shared/types/engine";

export type SpeechChoiceId = "fast" | "accurate" | "languages";

export const SPEECH_CHOICE_TITLES: Record<SpeechChoiceId, string> = {
    fast: "Fast",
    accurate: "Accurate",
    languages: "More languages",
};

export interface SpeechChoice {
    id: SpeechChoiceId;
    title: string;
    engine: EngineId;
    model: DownloadableModel;
    recommended: boolean;
}

/** What the choices are picked from: this computer and what it is used for. */
export interface SpeechMachine {
    sysInfo: SystemInfo | null;
    isAppleSilicon: boolean;
    useCase: OnboardingUseCase;
}

const SPEECH_TYPES = ["Whisper", "Granite", "Cohere"];
const USE_CASES: OnboardingUseCase[] = ["quick_notes", "coding", "meetings", "multilingual"];

export function asUseCase(value: unknown): OnboardingUseCase {
    return USE_CASES.includes(value as OnboardingUseCase) ? value as OnboardingUseCase : "quick_notes";
}

export const isSpeechModel = (m: DownloadableModel) => SPEECH_TYPES.includes(m.type);

/** One build per model: the one for this kind of machine, and nothing retired. */
export function offeredOnThisMachine(models: DownloadableModel[], isAppleSilicon: boolean): DownloadableModel[] {
    return models.filter(m => !m.retired && !(m.appleSiliconOnly && !isAppleSilicon) && !(m.notAppleSilicon && isAppleSilicon));
}

/** The name a model is shown by: its plain name, else the exact one. */
export function modelFriendlyName(model: DownloadableModel): string {
    return model.friendlyName ?? (model.name.toLowerCase().includes(model.type.toLowerCase()) || !isSpeechModel(model) ? model.name : `${model.type} ${model.name}`);
}

/** The catalog entry for a model id as the app holds it ("large-v3-turbo" for Whisper, the catalog id otherwise). */
export function catalogModelFor(models: DownloadableModel[], id: string | null | undefined): DownloadableModel | undefined {
    if (!id) return undefined;
    return models.find(m => m.id === id) ?? models.find(m => m.id === whisperCatalogId(id));
}

/**
 * Fast is Granite (English only). Accurate is Cohere Transcribe 2 Nano, the
 * default. More languages is this machine's Whisper. The recommended one is
 * the wizard's pick for this computer and use; Accurate when that pick is not
 * one of the choices. Cohere Transcribe 2 (2B) waits under More models.
 */
export function speechChoices(models: DownloadableModel[], machine: SpeechMachine): { choices: SpeechChoice[]; more: DownloadableModel[] } {
    const { sysInfo, isAppleSilicon, useCase } = machine;
    const offered = offeredOnThisMachine(models, isAppleSilicon).filter(isSpeechModel);
    const byId = (id: string) => offered.find(m => m.id === id);
    const picks: [SpeechChoiceId, DownloadableModel | undefined][] = [
        ["fast", byId("granite-speech-5")],
        ["accurate", byId(COHERE2_DEFAULT_MODEL)],
        ["languages", byId(whisperModelIdFor(isAppleSilicon))],
    ];
    const recommendedId = computeModelRecommendation({ sysInfo, isAppleSilicon, useCase }).primaryModelId;
    const chosen = picks.filter((p): p is [SpeechChoiceId, DownloadableModel] => !!p[1] && !!getEngineForModelId(p[1].id));
    const recommended = chosen.find(([, m]) => m.id === recommendedId)?.[0]
        ?? chosen.find(([id]) => id === "accurate")?.[0] ?? chosen[0]?.[0];
    const choices = chosen.map(([id, model]) => ({
        id, title: SPEECH_CHOICE_TITLES[id], engine: getEngineForModelId(model.id)!, model, recommended: id === recommended,
    }));
    const more = offered.filter(m => !choices.some(c => c.model.id === m.id));
    return { choices, more };
}
