import type { EngineId } from "../shared/types/engine";
import { createSubscribers } from "../shared/subscribe";

/** A downloaded speech model a meeting can be transcribed with. */
export interface SpeechModelChoice {
    id: string;
    label: string;
    engine: EngineId;
    size_mb: number;
}

/** settings.json key (and the old localStorage key) for the final transcript model. */
export const MEETING_MODEL_KEY = "meeting_transcription_model";

/** Stored as the final transcript model to keep the live transcript, with no
 * second pass (capture_plan.rs, KEEP_LIVE_TRANSCRIPT). */
export const KEEP_LIVE_TRANSCRIPT = "live";

/** The final pass when none was chosen, best first (capture_plan.rs,
 * DEFAULT_FINAL_MODELS): Cohere Transcribe 2, then Nano. */
export const DEFAULT_FINAL_MODELS: readonly string[] = ["cohere-transcribe-2.0", "cohere-transcribe-2.0-nano"];

const meetingModelListeners = createSubscribers<string | null>();

/** Tell open views that Settings → Meetings changed the meeting model. */
export function announceMeetingModel(modelId: string | null) {
    meetingModelListeners.notify(modelId);
}

/** Hear about meeting model changes; returns the unsubscribe function. */
export function onMeetingModelChange(listener: (modelId: string | null) => void) {
    return meetingModelListeners.subscribe(listener);
}

/** Whisper tiny and base are fine for live dictation but garble a whole meeting. */
export const isSmallModel = (id: string | null | undefined) => !id || /tiny|base/i.test(id);

/** Every downloaded speech model, Cohere Transcribe first, then Granite and Whisper, each largest first. */
export function speechModelChoices(
    whisper: { id: string; display_name: string; size_mb: number }[],
    granite: { id: string; display_name: string; size_mb: number }[],
    cohere2: { id: string; display_name: string; size_mb: number }[] = [],
): SpeechModelChoice[] {
    const bySize = (a: SpeechModelChoice, b: SpeechModelChoice) => b.size_mb - a.size_mb;
    const pick = (list: typeof whisper, engine: SpeechModelChoice["engine"]) =>
        list.map(m => ({ id: m.id, label: m.display_name || m.id, engine, size_mb: m.size_mb ?? 0 })).sort(bySize);
    return [...pick(cohere2, "cohere2"), ...pick(granite, "granite"), ...pick(whisper, "whisper")];
}

/** Cohere Transcribe 2, then Nano, then any Cohere choice. */
export function preferredCohere2(choices: SpeechModelChoice[]): SpeechModelChoice | undefined {
    for (const id of DEFAULT_FINAL_MODELS) {
        const found = choices.find(c => c.id === id);
        if (found) return found;
    }
    return choices.find(c => c.engine === "cohere2");
}

/** granite-speech-5, then the non-commercial id, then any Granite choice. */
export function preferredGranite(choices: SpeechModelChoice[]): SpeechModelChoice | undefined {
    return choices.find(c => c.id === "granite-speech-5")
        ?? choices.find(c => c.id === "granite-speech-5-nc")
        ?? choices.find(c => c.engine === "granite");
}

/** A meeting's live transcript runs on Cohere Transcribe 2 Nano unless the user
 * picks another, or on Granite where only that is downloaded. Else null. */
export function defaultLiveModel(choices: SpeechModelChoice[]): string | null {
    return (choices.find(c => c.id === "cohere-transcribe-2.0-nano") ?? preferredGranite(choices))?.id ?? null;
}

/** The saved live model while it is still downloaded, else the default. */
export function liveModelFor(choices: SpeechModelChoice[], saved: string | null | undefined): string | null {
    if (saved && choices.some(c => c.id === saved)) return saved;
    return defaultLiveModel(choices);
}

/** The engine and model a meeting's live transcript starts on: the saved live
 * model while downloaded, else the default. Null when neither is downloaded. */
export function meetingLiveChoice(
    saved: string | null | undefined,
    whisper: Parameters<typeof speechModelChoices>[0],
    granite: Parameters<typeof speechModelChoices>[1],
    cohere2: Parameters<typeof speechModelChoices>[2],
): { engine: EngineId; id: string } | null {
    const choices = speechModelChoices(whisper, granite, cohere2);
    const choice = choices.find(c => c.id === liveModelFor(choices, saved));
    return choice ? { engine: choice.engine, id: choice.id } : null;
}

/** The final transcript model when none was chosen: Cohere Transcribe 2, then
 * Nano, then Granite. Null keeps the live transcript. */
export function defaultFinalModel(choices: SpeechModelChoice[]): string | null {
    return (preferredCohere2(choices) ?? preferredGranite(choices))?.id ?? null;
}

/**
 * The model an imported recording or a re-transcription uses unless the user
 * picks another: the final transcript default; otherwise the dictation model
 * unless that is a small Whisper model; otherwise the largest download.
 */
export function recommendedMeetingModel(choices: SpeechModelChoice[], activeModelId: string | null | undefined): string | null {
    const best = defaultFinalModel(choices);
    if (best) return best;
    if (activeModelId && !isSmallModel(activeModelId) && choices.some(c => c.id === activeModelId)) return activeModelId;
    const largest = [...choices].sort((a, b) => b.size_mb - a.size_mb)[0];
    return largest?.id ?? activeModelId ?? null;
}

/** The saved final model while it is still downloaded, else the recommendation.
 * "Keep the live transcript" means nothing here: an import has no live one. */
export function meetingModelFor(choices: SpeechModelChoice[], saved: string | null, activeModelId: string | null | undefined): string | null {
    if (saved && saved !== KEEP_LIVE_TRANSCRIPT && choices.some(c => c.id === saved)) return saved;
    return recommendedMeetingModel(choices, activeModelId);
}
