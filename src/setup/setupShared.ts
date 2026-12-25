import type { OnboardingUseCase } from "../models/modelRecommendations";
import {
  type DownloadableModel, type DownloadProgress,
} from "../settings/types";
import { settingsStore } from "../settings/store";

/** What Taurscribe will be used for; chosen on the first step. */
export type SetupUse = 'dictation' | 'meetings' | 'files' | 'coding' | 'languages';

/** What finishing the wizard hands the app. `modelId`: the recommended
 *  speech model, already downloaded, to start on. */
export interface SetupResult {
  openSettings: boolean;
  useCase: OnboardingUseCase;
  modelId?: string;
  /** The chosen model, still downloading: switch to it when it finishes. */
  pendingModelId?: string;
  uses?: SetupUse[];
  /** Turn FlowScribe on once its download finishes (it may still be running). */
  enableFlowScribe?: boolean;
}

export const FLOWSCRIBE_MODEL_ID = 'flowscribe-350m';
export const ACTION_ITEMS_MODEL_ID = 'taurscribe-actions-4b-q4';
/** The fastest model for live text; offered for the live transcript when it suits this computer. */
export const LIVE_MODEL_ID = 'granite-speech-5';
/** The recommended model for transcribing a meeting again when it ends:
 *  Cohere Transcribe 2 Nano, the fewest meeting mistakes in our tests. */
export const FINAL_MODEL_ID = 'cohere-transcribe-2.0-nano';

/** The speech models setup offers, all ticked: Granite for live text, Cohere
 *  Transcribe 2 Nano and 2B for accuracy. The test step picks between them. */
export const SPEECH_MODEL_IDS = ['granite-speech-5', 'cohere-transcribe-2.0-nano', 'cohere-transcribe-2.0'];

/** Speech models a meeting can be transcribed again with: Cohere Transcribe,
 *  Granite and large Whisper, for this platform, the recommended one first. */
export function finalPassModels(models: DownloadableModel[], platform: string, appleSilicon: boolean): DownloadableModel[] {
  const rank: Partial<Record<DownloadableModel['type'], number>> = { Cohere: 0, Granite: 1, Whisper: 2 };
  return models
    .filter(m => m.type in rank && (m.type !== 'Whisper' || /large/i.test(m.id)) && !m.retired
      && (!m.macosOnly || platform === 'macos') && (!m.windowsOnly || platform === 'windows')
      && (!m.appleSiliconOnly || appleSilicon))
    .sort((a, b) => (rank[a.type] ?? 9) - (rank[b.type] ?? 9) || (a.id === FINAL_MODEL_ID ? -1 : b.id === FINAL_MODEL_ID ? 1 : 0));
}

const ACTIVE_DOWNLOAD = ['starting', 'downloading', 'copying', 'extracting', 'verifying', 'finalizing', 'cancelling'];

/** The single use case the model recommendation is tuned for. */
export function primaryUseCase(uses: SetupUse[]): OnboardingUseCase {
  if (uses.includes('languages')) return 'multilingual';
  if (uses.includes('coding')) return 'coding';
  if (uses.includes('meetings') && !uses.includes('dictation')) return 'meetings';
  return 'quick_notes';
}

/** Overall progress of one model's download, or null when none is running. */
export function downloadState(progress: DownloadProgress | undefined): { pct: number; label: string } | null {
  if (!progress || !ACTIVE_DOWNLOAD.includes(progress.status)) return null;
  const files = Math.max(1, progress.total_files ?? 1);
  const file = Math.min(Math.max(1, progress.current_file ?? 1), files);
  const filePct = progress.total > 0 ? Math.min(1, progress.bytes / progress.total) : 0;
  const pct = Math.round(((file - 1 + filePct) / files) * 100);
  const words: Record<string, string> = {
    starting: 'Starting…', verifying: 'Verifying…', copying: 'Copying…', extracting: 'Extracting…',
    finalizing: 'Finishing…', cancelling: 'Cancelling…',
  };
  return { pct, label: words[progress.status] ?? `${pct}%` };
}

export async function persist(key: string, value: unknown) {
  const store = await settingsStore();
  await store.set(key, value);
  await store.save();
}
