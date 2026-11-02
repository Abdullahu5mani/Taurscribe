/** A downloaded speech model a meeting can be transcribed with. */
export interface SpeechModelChoice {
    id: string;
    label: string;
    engine: "whisper" | "granite" | "qwen3" | "parakeet";
    size_mb: number;
}

/** settings.json key (and the old localStorage key) for the meeting model. */
export const MEETING_MODEL_KEY = "meeting_transcription_model";
type MeetingModelListener = (modelId: string | null) => void;
const meetingModelListeners = new Set<MeetingModelListener>();

/** Tell open views that Settings → Meetings changed the meeting model. */
export function announceMeetingModel(modelId: string | null) {
    for (const listener of meetingModelListeners) listener(modelId);
}

/** Hear about meeting model changes; returns the unsubscribe function. */
export function onMeetingModelChange(listener: MeetingModelListener) {
    meetingModelListeners.add(listener);
    return () => { meetingModelListeners.delete(listener); };
}

/** Whisper tiny and base are fine for live dictation but garble a whole meeting. */
export const isSmallModel = (id: string | null | undefined) => !id || /tiny|base/i.test(id);

/** Every downloaded speech model, Granite first, then Parakeet, Qwen3 and Whisper, each largest first. */
export function speechModelChoices(
    whisper: { id: string; display_name: string; size_mb: number }[],
    granite: { id: string; display_name: string; size_mb: number }[],
    qwen3: { id: string; display_name: string; size_mb: number }[],
    parakeet: { id: string; display_name: string; size_mb: number }[] = [],
): SpeechModelChoice[] {
    const bySize = (a: SpeechModelChoice, b: SpeechModelChoice) => b.size_mb - a.size_mb;
    const pick = (list: typeof whisper, engine: SpeechModelChoice["engine"]) =>
        list.map(m => ({ id: m.id, label: m.display_name || m.id, engine, size_mb: m.size_mb ?? 0 })).sort(bySize);
    return [...pick(granite, "granite"), ...pick(parakeet, "parakeet"), ...pick(qwen3, "qwen3"), ...pick(whisper, "whisper")];
}

/**
 * The model meetings are transcribed with unless the user picks another:
 * Granite when it's downloaded (fast and accurate); otherwise the dictation
 * model unless that is a small Whisper model; otherwise the largest download.
 */
export function recommendedMeetingModel(choices: SpeechModelChoice[], activeModelId: string | null | undefined): string | null {
    const granite = choices.find(c => c.id === "granite-speech-5") ?? choices.find(c => c.id === "granite-speech-5-nc") ?? choices.find(c => c.engine === "granite");
    if (granite) return granite.id;
    if (activeModelId && !isSmallModel(activeModelId) && choices.some(c => c.id === activeModelId)) return activeModelId;
    const largest = [...choices].sort((a, b) => b.size_mb - a.size_mb)[0];
    return largest?.id ?? activeModelId ?? null;
}

/** The user's saved choice while it is still downloaded, else the recommendation. */
export function meetingModelFor(choices: SpeechModelChoice[], saved: string | null, activeModelId: string | null | undefined): string | null {
    if (saved && choices.some(c => c.id === saved)) return saved;
    return recommendedMeetingModel(choices, activeModelId);
}
