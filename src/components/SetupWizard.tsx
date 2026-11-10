import React, { useState, useEffect, useRef, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { TitleBar } from './TitleBar';
import { Logo } from './Logo';
import {
  computeModelRecommendation,
  type OnboardingUseCase,
  type SystemInfo,
  type GpuReport,
  hardwareVerdict,
} from '../modelRecommendations';
import {
  DIARIZATION_MODEL_ID, MEETING_KEYS, SPEAKER_MODEL_ID,
  type DownloadableModel, type DownloadProgress,
} from './settings/types';
import type { MeetingPermissions } from '../utils/meetingPermissions';
import {
  DEFAULT_BINDING, HOTKEY_CHANGED_EVENT, KEY_LABELS, loadHotkeyBinding,
  type HotkeyBinding, type RecordingMode,
} from '../utils/hotkey';
import './SetupWizard.css';
import { VoiceEnrollment } from './VoiceEnrollment';
import { requestMicrophoneAccess } from '../utils/microphonePermission';
import { settingsStore } from "../settings";

/** What Taurscribe will be used for; chosen on the first step. */
export type SetupUse = 'dictation' | 'meetings' | 'files' | 'coding' | 'languages';

/** What finishing the wizard hands the app. `modelId`: the recommended
 *  speech model, already downloaded, to start on. */
export interface SetupResult {
  openSettings: boolean;
  useCase: OnboardingUseCase;
  modelId?: string;
  uses?: SetupUse[];
  /** Turn FlowScribe on once its download finishes (it may still be running). */
  enableFlowScribe?: boolean;
}

interface Props {
  onComplete: (result: SetupResult) => void;
  handleDownload: (id: string, name: string) => void;
  handleCancelDownload: (id: string) => void;
  downloadProgress: Record<string, DownloadProgress>;
  settingsModels: DownloadableModel[];
  enableDenoise: boolean;
  setEnableDenoise: (val: boolean) => void;
  enableOverlay: boolean;
  setEnableOverlay: (val: boolean) => void;
  muteBackgroundAudio: boolean;
  setMuteBackgroundAudio: (val: boolean) => void;
  transcriptionStyle?: string;
  setTranscriptionStyle?: (val: string) => void;
  /** FlowScribe is already on (setup opened again from Settings). */
  flowScribeOn?: boolean;
  /** The downloaded speech model in use, when setup is opened again from
   *  Settings: it can be kept instead of downloading the recommended one. */
  currentModel?: { id: string; name: string };
}

export const FLOWSCRIBE_MODEL_ID = 'flowscribe-qwen3.5-0.8b-v3';
export const ACTION_ITEMS_MODEL_ID = 'nuextract3-4b-q4';

/** `note`: what the choice changes, shown in the margin like the app's metadata. */
const USES: Array<{ id: SetupUse; title: string; body: string; note: string; icon: React.ReactNode }> = [
  { id: 'dictation', title: 'Dictation', body: 'Type with your voice in any app.', note: 'hotkey, writing style',
    icon: <><rect x="9" y="3" width="6" height="11" rx="3" /><path d="M5 11a7 7 0 0 0 14 0M12 18v3" /></> },
  { id: 'meetings', title: 'Meetings', body: 'Record calls, tell speakers apart, get notes and action items.', note: 'speaker ID, notes',
    icon: <path d="M3 7h11a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H3zM16 11l5-3v8l-5-3" /> },
  { id: 'files', title: 'Audio files', body: 'Transcribe recordings and voice memos you already have.', note: 'import',
    icon: <path d="M6 3h8l4 4v14H6zM14 3v4h4M9 13h6M9 17h6" /> },
  { id: 'coding', title: 'Coding', body: 'Technical terms, names and casing that matter.', note: 'vocabulary, casing',
    icon: <path d="M8 8l-4 4 4 4M16 8l4 4-4 4M13.5 5l-3 14" /> },
  { id: 'languages', title: 'Several languages', body: 'You speak more than English or switch between languages.', note: 'multilingual model',
    icon: <><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3c2.5 3 2.5 15 0 18M12 3c-2.5 3-2.5 15 0 18" /></> },
];

const STYLES: Array<{ id: string; title: string; body: string }> = [
  { id: 'Verbatim', title: 'Verbatim', body: 'Every word kept. Only punctuation, casing and numbers.' },
  { id: 'Clean', title: 'Clean', body: 'Fillers, repeats and corrections removed. Your wording kept.' },
  { id: 'Formatted', title: 'Formatted', body: 'Clean, plus the layout of the app you type into.' },
];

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

const keyLabel = (code: string) => KEY_LABELS[code] ?? code;
const comboOf = (binding: HotkeyBinding) => binding.keys.map(keyLabel).join(' + ');

async function persist(key: string, value: unknown) {
  const store = await settingsStore();
  await store.set(key, value);
  await store.save();
}

const Icon = ({ children, size = 20 }: { children: React.ReactNode; size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{children}</svg>
);
const Check = () => <Icon size={12}><path d="M5 12.5l4.5 4.5L19 7" /></Icon>;

function Switch({ id, label, on, onChange, disabled }: { id: string; label: string; on: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <button type="button" id={id} data-testid={id} role="switch" aria-label={label} aria-checked={on} disabled={disabled}
      className={`wz-switch${on ? ' wz-switch--on' : ''}`} onClick={() => onChange(!on)}>
      <span className="wz-switch-thumb" />
    </button>
  );
}

type StepId = 'uses' | 'setup' | 'permissions' | 'dictation' | 'meetings' | 'try';
const STEP_TITLES: Record<StepId, { title: string; hint: string }> = {
  uses: { title: 'What it’s for', hint: 'Shapes the rest of setup' },
  setup: { title: 'Models & storage', hint: 'Downloads start here' },
  permissions: { title: 'Permissions', hint: 'Microphone, hotkey, typing' },
  dictation: { title: 'Dictation', hint: 'Hotkey and writing style' },
  meetings: { title: 'Meetings', hint: 'Detection and speakers' },
  try: { title: 'Try it', hint: 'Dictate your first words' },
};

export function SetupWizard({
  onComplete,
  handleDownload,
  handleCancelDownload,
  downloadProgress,
  settingsModels,
  enableDenoise,
  setEnableDenoise,
  enableOverlay,
  setEnableOverlay,
  muteBackgroundAudio,
  setMuteBackgroundAudio,
  transcriptionStyle = 'Clean',
  setTranscriptionStyle = () => {},
  flowScribeOn = false,
  currentModel,
}: Props) {
  const [sysInfo, setSysInfo] = useState<SystemInfo | null>(null);
  const [gpuReport, setGpuReport] = useState<GpuReport | null>(null);
  const [platform, setPlatform] = useState<string>('');
  const [isAppleSilicon, setIsAppleSilicon] = useState(false);
  const [uses, setUses] = useState<SetupUse[]>(['dictation']);
  const [flowScribe, setFlowScribe] = useState(flowScribeOn);
  const [keepCurrent, setKeepCurrent] = useState(true);
  const [index, setIndex] = useState(0);
  const [visited, setVisited] = useState(0);
  const [forward, setForward] = useState(true);
  const [restartNeeded, setRestartNeeded] = useState(false);
  const isMac = platform === 'macos';
  const meetings = uses.includes('meetings');
  const useCase = primaryUseCase(uses);
  const recommendation = computeModelRecommendation({ sysInfo, isAppleSilicon, useCase });
  const offerKeep = !!currentModel && currentModel.id !== recommendation.primaryModelId;
  const keeping = offerKeep && keepCurrent;
  const modelId = keeping ? currentModel!.id : recommendation.primaryModelId;
  const modelLabel = keeping ? currentModel!.name : recommendation.primaryLabel;

  const steps: StepId[] = ['uses', 'setup', ...(isMac ? ['permissions' as const] : []), 'dictation', ...(meetings ? ['meetings' as const] : []), 'try'];
  const step = steps[Math.min(index, steps.length - 1)];

  useEffect(() => {
    invoke<SystemInfo>('get_system_info')
      .then(setSysInfo)
      .catch(() => setSysInfo({ cpu_name: 'Unknown', cpu_cores: 0, ram_total_gb: 0, gpu_name: 'Unknown', cuda_available: false, vram_gb: null, backend_hint: 'CPU' }));
    invoke<GpuReport>('get_gpu_report').then(setGpuReport).catch(() => setGpuReport(null));
    invoke<string>('get_platform').then(setPlatform).catch(() => {});
    invoke<boolean>('is_apple_silicon').then(setIsAppleSilicon).catch(() => {});
  }, []);

  const goTo = useCallback((target: number) => {
    const clamped = Math.max(0, Math.min(target, steps.length - 1));
    setForward(clamped > index);
    setIndex(clamped);
    setVisited(v => Math.max(v, clamped));
  }, [steps.length, index]);
  const next = useCallback(() => goTo(index + 1), [goTo, index]);
  const back = useCallback(() => goTo(index - 1), [goTo, index]);

  const model = (id: string) => settingsModels.find(m => m.id === id);
  const downloaded = (id: string) => model(id)?.downloaded === true;
  const download = (id: string) => {
    if (downloaded(id) || downloadState(downloadProgress[id])) return;
    handleDownload(id, model(id)?.name ?? id);
  };
  const ready = downloaded(modelId);
  const finish = (openSettings: boolean) => onComplete({
    openSettings,
    useCase,
    // The model already in use needs no switch.
    modelId: ready && modelId !== currentModel?.id ? modelId : undefined,
    uses,
    enableFlowScribe: flowScribe,
  });

  // New macOS permissions apply after a relaunch, which would start setup over:
  // save it as finished first.
  const finishAndRestart = async () => {
    await persist('setup_complete', true).catch(() => {});
    await persist('onboarding_use_case', useCase).catch(() => {});
    if (flowScribe && downloaded(FLOWSCRIBE_MODEL_ID)) await persist('enable_grammar_lm', true).catch(() => {});
    else if (!flowScribe && flowScribeOn) await persist('enable_grammar_lm', false).catch(() => {});
    finish(false);
    await invoke('relaunch_app').catch(() => {});
  };

  // Downloads this setup started, for the progress strip at the bottom.
  const active = [modelId, DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID, FLOWSCRIBE_MODEL_ID, ACTION_ITEMS_MODEL_ID]
    .filter((id, i, all) => all.indexOf(id) === i)
    .map(id => ({ id, name: model(id)?.name ?? id, state: downloadState(downloadProgress[id]) }))
    .filter((d): d is { id: string; name: string; state: { pct: number; label: string } } => d.state !== null);

  const renderStep = () => {
    switch (step) {
      case 'uses': return <StepUses uses={uses} setUses={setUses} onNext={next} />;
      case 'setup': return (
        <StepSetup sysInfo={sysInfo} gpuReport={gpuReport} isMac={isMac} recommendation={recommendation}
          primary={{ id: modelId, label: modelLabel }} currentModel={offerKeep ? currentModel : undefined}
          keepCurrent={keepCurrent} setKeepCurrent={setKeepCurrent}
          meetings={meetings} model={model} downloaded={downloaded} download={download}
          downloadProgress={downloadProgress} onNext={next} onBack={back} />
      );
      case 'permissions': return <StepPermissions meetings={meetings} arrivedForward={forward} onRestartNeeded={() => setRestartNeeded(true)} onNext={next} onBack={back} />;
      case 'dictation': return (
        <StepDictation transcriptionStyle={transcriptionStyle} setTranscriptionStyle={setTranscriptionStyle}
          flowScribe={flowScribe} setFlowScribe={(on) => { setFlowScribe(on); if (on) download(FLOWSCRIBE_MODEL_ID); }}
          flowScribeModel={model(FLOWSCRIBE_MODEL_ID)}
          enableDenoise={enableDenoise} setEnableDenoise={setEnableDenoise}
          enableOverlay={enableOverlay} setEnableOverlay={setEnableOverlay}
          muteBackgroundAudio={muteBackgroundAudio} setMuteBackgroundAudio={setMuteBackgroundAudio}
          onNext={next} onBack={back} />
      );
      case 'meetings': return (
        <StepMeetings speakerModel={downloaded(SPEAKER_MODEL_ID) ? undefined : { progress: downloadState(downloadProgress[SPEAKER_MODEL_ID]), onDownload: () => { download(DIARIZATION_MODEL_ID); download(SPEAKER_MODEL_ID); } }} actionItems={downloaded(ACTION_ITEMS_MODEL_ID) || !!downloadState(downloadProgress[ACTION_ITEMS_MODEL_ID])}
          actionModel={model(ACTION_ITEMS_MODEL_ID)} onActionItems={() => download(ACTION_ITEMS_MODEL_ID)}
          onCancelActionItems={() => handleCancelDownload(ACTION_ITEMS_MODEL_ID)}
          onNext={next} onBack={back} />
      );
      case 'try': return (
        <StepTry ready={ready} modelLabel={modelLabel} uses={uses}
          progress={downloadState(downloadProgress[modelId])} modelSize={model(modelId)?.size}
          onDownload={() => download(modelId)} onCancel={() => handleCancelDownload(modelId)}
          restartNeeded={restartNeeded} downloading={active.length > 0} onRestart={finishAndRestart}
          onLaunch={() => finish(false)} onSkip={() => finish(true)} onBack={back} />
      );
    }
  };

  return (
    <div className="setup-overlay">
      <TitleBar />
      <div className="wz-shell">
        <aside className="wz-rail" aria-label="Setup steps">
          <div className="wz-brand">
            <Logo size={28} />
            <span>Taurscribe</span>
          </div>
          <ol className="wz-steps" data-testid="wizard-steps">
            {steps.map((id, i) => {
              const state = i === index ? 'current' : i < index ? 'done' : i <= visited ? 'seen' : 'todo';
              return (
                <li key={id}>
                  <button type="button" id={`wizard-rail-${id}`} data-testid={`wizard-rail-${id}`}
                    className={`wz-step wz-step--${state}`} disabled={i > visited} aria-current={i === index ? 'step' : undefined}
                    onClick={() => goTo(i)}>
                    <span className="wz-step-mark">{state === 'done' ? <Check /> : i + 1}</span>
                    <span className="wz-step-text">
                      <span className="wz-step-title">{STEP_TITLES[id].title}</span>
                      <span className="wz-step-hint">{STEP_TITLES[id].hint}</span>
                    </span>
                  </button>
                </li>
              );
            })}
          </ol>
          <p className="wz-rail-foot">Everything runs on this computer. Audio and transcripts stay here.</p>
        </aside>

        <main className="wz-main">
          <div key={step} className="wz-panel" data-testid={`wizard-step-${step}`}>
            {renderStep()}
          </div>
          {active.length > 0 && step !== 'try' && (
            <div className="wz-downloads" data-testid="wizard-downloads" role="status">
              {active.map(d => (
                <div className="wz-download" key={d.id}>
                  <span className="wz-download-name">{d.name}</span>
                  <span className="wz-download-bar"><span style={{ width: `${d.state.pct}%` }} /></span>
                  <span className="wz-download-pct">{d.state.label}</span>
                </div>
              ))}
            </div>
          )}
        </main>
      </div>
    </div>
  );
}

function Nav({ id, onBack, onNext, nextLabel = 'Continue', nextDisabled }: { id: string; onBack?: () => void; onNext: () => void; nextLabel?: string; nextDisabled?: boolean }) {
  return (
    <div className="wz-nav">
      {onBack
        ? <button type="button" id={`wizard-${id}-back-btn`} data-testid={`wizard-${id}-back-btn`} className="wz-btn wz-btn--ghost" onClick={onBack}>Back</button>
        : <span />}
      <button type="button" id={`wizard-${id}-next-btn`} data-testid={`wizard-${id}-next-btn`} className="wz-btn wz-btn--primary"
        onClick={onNext} disabled={nextDisabled}>{nextLabel}</button>
    </div>
  );
}

/** A step's title. `eyebrow` is no longer shown: the step rail says where you are. */
function Head({ title, sub }: { eyebrow?: string; title: string; sub?: string }) {
  return (
    <header className="wz-head">
      <h1 className="wz-title">{title}</h1>
      {sub && <p className="wz-sub">{sub}</p>}
    </header>
  );
}

// ─────────────────────────────────────────────────────────────────
// 1 — WHAT IT'S FOR
// ─────────────────────────────────────────────────────────────────
function StepUses({ uses, setUses, onNext }: { uses: SetupUse[]; setUses: React.Dispatch<React.SetStateAction<SetupUse[]>>; onNext: () => void }) {
  const toggle = (id: SetupUse) => setUses(prev => prev.includes(id) ? prev.filter(u => u !== id) : [...prev, id]);
  return (
    <>
      <Head eyebrow="Welcome to Taurscribe" title="What will you use it for?"
        sub="Pick any that apply. This decides which models to download; you can change it later." />
      <div className="wz-uses" role="group" aria-label="What you will use Taurscribe for">
        {USES.map(u => {
          const on = uses.includes(u.id);
          return (
            <button key={u.id} type="button" id={`wizard-use-${u.id}`} data-testid={`wizard-use-${u.id}`}
              role="checkbox" aria-checked={on} className={`wz-use${on ? ' wz-use--on' : ''}`} onClick={() => toggle(u.id)}>
              <span className="wz-use-box" aria-hidden="true">{on && <Check />}</span>
              <span className="wz-use-copy">
                <span className="wz-use-title">{u.title}</span>
                <span className="wz-use-body">{u.body}</span>
              </span>
              <span className="wz-use-note">{u.note}</span>
            </button>
          );
        })}
      </div>
      <Nav id="uses" onNext={onNext} nextDisabled={uses.length === 0} nextLabel={uses.length === 0 ? 'Pick at least one' : 'Continue'} />
    </>
  );
}

// ─────────────────────────────────────────────────────────────────
// 2 — MODELS & STORAGE
// ─────────────────────────────────────────────────────────────────
interface ModelsArea { path: string; is_other_drive: boolean; available: boolean; used_bytes: number; free_bytes: number | null; drive_name: string | null }

function formatGb(bytes: number | null) {
  if (bytes == null) return '';
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(0)} GB free` : `${Math.round(bytes / 1e6)} MB free`;
}

function StepSetup({ sysInfo, gpuReport, isMac, recommendation, primary, currentModel, keepCurrent, setKeepCurrent, meetings, model, downloaded, download, downloadProgress, onNext, onBack }: {
  sysInfo: SystemInfo | null;
  gpuReport: GpuReport | null;
  isMac: boolean;
  recommendation: ReturnType<typeof computeModelRecommendation>;
  /** The speech model setup ends on: the recommended one, or the kept one. */
  primary: { id: string; label: string };
  /** Offered as an alternative to the recommendation, when set. */
  currentModel?: { id: string; name: string };
  keepCurrent: boolean;
  setKeepCurrent: (keep: boolean) => void;
  meetings: boolean;
  model: (id: string) => DownloadableModel | undefined;
  downloaded: (id: string) => boolean;
  download: (id: string) => void;
  downloadProgress: Record<string, DownloadProgress>;
  onNext: () => void;
  onBack: () => void;
}) {
  const [speakers, setSpeakers] = useState(true);
  const [area, setArea] = useState<ModelsArea | null>(null);
  const [storageError, setStorageError] = useState('');
  const [moving, setMoving] = useState(false);
  useEffect(() => {
    invoke<ModelsArea[]>('get_storage_locations')
      .then(list => setArea((list as Array<ModelsArea & { area: string }>).find(a => a.area === 'models') ?? null))
      .catch(() => setArea(null));
  }, []);

  const changeFolder = async () => {
    setStorageError('');
    const picked = await openDialog({ directory: true, multiple: false, title: 'Choose a folder for models' }).catch(() => null);
    if (!picked || typeof picked !== 'string') return;
    setMoving(true);
    try {
      setArea(await invoke<ModelsArea>('set_storage_location', { area: 'models', path: picked, moveFiles: (area?.used_bytes ?? 0) > 0 }));
    } catch (e) { setStorageError(String(e)); }
    finally { setMoving(false); }
  };

  const verdict = hardwareVerdict(sysInfo, gpuReport, isMac);
  const items = [
    { id: primary.id, label: primary.label, required: true,
      why: currentModel && keepCurrent ? 'The model you use now.' : recommendation.primaryReasoning[0] ?? recommendation.summary },
    ...(meetings ? [{ id: DIARIZATION_MODEL_ID, label: 'Speaker models', why: 'Tell up to 8 people apart and recognise them in later meetings.', required: false, also: SPEAKER_MODEL_ID }] : []),
  ];
  const sizeOf = (id: string, also?: string) => {
    const sizes = [model(id)?.size, also ? model(also)?.size : undefined].filter(Boolean);
    return sizes.join(' + ');
  };
  const start = () => {
    download(primary.id);
    if (meetings && speakers) { download(DIARIZATION_MODEL_ID); download(SPEAKER_MODEL_ID); }
    onNext();
  };
  const allDone = downloaded(primary.id) && (!meetings || !speakers || (downloaded(DIARIZATION_MODEL_ID) && downloaded(SPEAKER_MODEL_ID)));

  return (
    <>
      <Head eyebrow="Models & storage" title="What we'll download"
        sub="Everything runs on this computer, so the models download once. They keep downloading while you finish setup." />

      <div className="wz-hw" data-testid="wizard-hardware">
        {sysInfo === null ? <span className="wz-hw-loading">Checking this computer…</span> : (
          <>
            {/* One line of facts, like the app's margin notes. */}
            <span className="wz-hw-line">{[
              sysInfo.cpu_name,
              `${sysInfo.ram_total_gb.toFixed(0)} GB`,
              sysInfo.gpu_name && sysInfo.gpu_name !== 'Unknown' && sysInfo.gpu_name !== sysInfo.cpu_name
                ? `${sysInfo.gpu_name}${!isMac && sysInfo.vram_gb ? ` ${sysInfo.vram_gb.toFixed(0)} GB` : ''}` : null,
              sysInfo.backend_hint,
            ].filter(Boolean).join(' · ')}</span>
          </>
        )}
      </div>
      {verdict && <p className={`wz-note${verdict.warn ? ' wz-note--warn' : ''}`}>{verdict.title && <strong>{verdict.title} </strong>}{verdict.text}</p>}

      {currentModel && (
        <div className="wz-styles wz-styles--two" role="radiogroup" aria-label="Speech model">
          <button type="button" role="radio" id="wizard-keep-current-model" data-testid="wizard-keep-current-model"
            aria-checked={keepCurrent} className={`wz-style${keepCurrent ? ' wz-style--on' : ''}`} onClick={() => setKeepCurrent(true)}>
            <span className="wz-style-title">Keep {currentModel.name}</span>
            <span className="wz-style-body">The model you use now. Nothing to download.</span>
          </button>
          <button type="button" role="radio" id="wizard-use-recommended-model" data-testid="wizard-use-recommended-model"
            aria-checked={!keepCurrent} className={`wz-style${keepCurrent ? '' : ' wz-style--on'}`} onClick={() => setKeepCurrent(false)}>
            <span className="wz-style-title">Switch to {recommendation.primaryLabel}</span>
            <span className="wz-style-body">Recommended for this computer.{model(recommendation.primaryModelId)?.downloaded ? ' Downloaded.' : model(recommendation.primaryModelId)?.size ? ` ${model(recommendation.primaryModelId)?.size} download.` : ''}</span>
          </button>
        </div>
      )}

      <div className="wz-card">
        {items.map(item => {
          const isDone = downloaded(item.id) && (!item.also || downloaded(item.also));
          const state = downloadState(downloadProgress[item.id]) ?? (item.also ? downloadState(downloadProgress[item.also]) : null);
          return (
            <div className="wz-row" key={item.id} data-testid={`wizard-model-${item.id}`}>
              <div className="wz-row-copy">
                <span className="wz-row-title">{item.label}{!item.required && <span className="wz-tag">Recommended</span>}</span>
                <span className="wz-row-desc">{item.why}</span>
              </div>
              <span className="wz-row-meta">{isDone ? <span className="wz-ok"><Check /> Ready</span> : state ? state.label : sizeOf(item.id, item.also)}</span>
              {!item.required && !isDone && !state && <Switch id="wizard-toggle-speaker-models" label="Download speaker models" on={speakers} onChange={setSpeakers} />}
            </div>
          );
        })}
        <div className="wz-row" data-testid="wizard-storage">
          <div className="wz-row-copy">
            <span className="wz-row-title">Where models are saved</span>
            <span className="wz-row-desc wz-path" title={area?.path}>
              {area ? `${area.path}${area.free_bytes != null ? ` · ${formatGb(area.free_bytes)}` : ''}` : 'Default app folder'}
            </span>
            {storageError && <span className="wz-row-error" role="alert">{storageError}</span>}
          </div>
          <button type="button" id="wizard-storage-change-btn" data-testid="wizard-storage-change-btn" className="wz-btn wz-btn--small" onClick={changeFolder} disabled={moving}>
            {moving ? 'Moving…' : 'Change…'}
          </button>
        </div>
      </div>
      <p className="wz-hint">Short on space? Pick a folder on another drive before downloading.</p>

      <Nav id="setup" onBack={onBack} onNext={start} nextLabel={allDone ? 'Continue' : 'Download and continue'} />
    </>
  );
}

// ─────────────────────────────────────────────────────────────────
// 3 — PERMISSIONS (macOS)
// ─────────────────────────────────────────────────────────────────
function StepPermissions({ meetings, arrivedForward, onRestartNeeded, onNext, onBack }: {
  meetings: boolean; arrivedForward: boolean; onRestartNeeded: () => void; onNext: () => void; onBack: () => void;
}) {
  const [micStatus, setMicStatus] = useState<string>('checking');
  const [audioStatus, setAudioStatus] = useState<string>('checking');
  const [accGranted, setAccGranted] = useState<boolean | null>(null);
  const [inputGranted, setInputGranted] = useState<boolean | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [restartNeeded, setRestartNeeded] = useState(false);
  const [checked, setChecked] = useState(false);
  const initial = useRef<{ acc: boolean | null; input: boolean | null }>({ acc: null, input: null });
  const version = useRef(0);

  const check = useCallback(async () => {
    const ticket = ++version.current;
    const live = () => ticket === version.current;
    try { const mic = await invoke<string>('check_microphone_permission'); if (live()) setMicStatus(mic); } catch { if (live()) setMicStatus('error'); }
    try { const p = await invoke<MeetingPermissions>('check_meeting_permissions'); if (live()) setAudioStatus(p.system_audio); } catch { if (live()) setAudioStatus('error'); }
    try {
      const acc = await invoke<boolean>('check_accessibility_permission');
      if (!live()) return;
      if (initial.current.acc === null) initial.current.acc = acc;
      else if (initial.current.acc === false && acc) setRestartNeeded(true);
      setAccGranted(acc);
    } catch { if (live()) setAccGranted(false); }
    try {
      const input = await invoke<boolean>('check_input_monitoring_permission');
      if (!live()) return;
      if (initial.current.input === null) initial.current.input = input;
      else if (initial.current.input === false && input) setRestartNeeded(true);
      setInputGranted(input);
    } catch { if (live()) setInputGranted(false); }
    if (live()) setChecked(true);
  }, []);

  useEffect(() => {
    void check();
    const timer = setInterval(check, 1500);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
    return () => { version.current++; clearInterval(timer); };
  }, [check]);

  const micOk = micStatus === 'granted';
  const audioOk = !meetings || audioStatus === 'granted' || audioStatus === 'not_required';
  const accOk = accGranted === true;
  const inputOk = inputGranted === true;
  const allGranted = micOk && audioOk && accOk && inputOk;

  // Already granted when setup moves forward onto this step: nothing to do here.
  const skipped = useRef(false);
  useEffect(() => {
    if (checked && allGranted && arrivedForward && !skipped.current && !restartNeeded) { skipped.current = true; onNext(); }
  }, [checked, allGranted, arrivedForward, restartNeeded, onNext]);
  useEffect(() => { if (restartNeeded) onRestartNeeded(); }, [restartNeeded, onRestartNeeded]);

  const run = async (kind: string, action: () => Promise<unknown>) => {
    setBusy(kind);
    version.current++;
    try { await action(); } catch { /* the next check shows the state */ }
    finally { setBusy(null); void check(); }
  };
  const requestMic = () => run('mic', async () => {
    if (micStatus === 'denied' || micStatus === 'error') await invoke('open_microphone_settings');
    else setMicStatus(await requestMicrophoneAccess());
  });
  const requestAudio = () => run('audio', () => invoke(audioStatus === 'denied' ? 'open_system_audio_settings' : 'request_system_audio_permission'));
  const requestAccessibility = () => run('acc', async () => { if (!(await invoke<boolean>('request_accessibility_permission'))) await invoke('open_accessibility_settings'); });
  const requestInput = () => run('input', async () => { if (!(await invoke<boolean>('request_input_monitoring_permission'))) await invoke('open_input_monitoring_settings'); });

  if (!checked) return null;

  const row = (id: string, ok: boolean, title: string, desc: string, action: React.ReactNode) => (
    <div className={`wz-row wz-perm${ok ? ' wz-perm--ok' : ''}`} key={id} data-testid={`wizard-perm-${id}`}>
      <span className="wz-perm-mark" aria-hidden="true">{ok ? <Check /> : null}</span>
      <div className="wz-row-copy">
        <span className="wz-row-title">{title}</span>
        <span className="wz-row-desc">{desc}</span>
      </div>
      {ok ? <span id={`wizard-perm-${id}-ok`} data-testid={`wizard-perm-${id}-ok`} className="wz-ok" role="status"><Check /> Allowed</span> : action}
    </div>
  );
  const grant = (id: string, label: string, onClick: () => void, disabled = false) => (
    <button type="button" id={`wizard-perm-${id}-grant-btn`} data-testid={`wizard-perm-${id}-grant-btn`} className="wz-btn wz-btn--small wz-btn--primary"
      onClick={onClick} disabled={disabled || busy !== null}>{busy === id ? 'Asking…' : label}</button>
  );

  return (
    <>
      <Head eyebrow="Permissions" title="Let Taurscribe hear and type"
        sub="macOS asks once for each. Taurscribe only listens while you record." />
      <div className="wz-card">
        {row('mic', micOk, 'Microphone', micStatus === 'restricted' ? 'Restricted by a device policy.' : micStatus === 'denied' ? 'Switched off in System Settings.' : 'Records your voice.',
          micStatus === 'restricted'
            ? <span id="wizard-perm-mic-restricted" data-testid="wizard-perm-mic-restricted" className="wz-bad" role="status">Restricted</span>
            : grant('mic', micStatus === 'denied' || micStatus === 'error' ? 'Open Settings' : 'Allow', requestMic))}
        {meetings && row('audio', audioOk, 'Call audio',
          audioStatus === 'unsupported' ? 'Needs macOS 14.2 or later.' : audioStatus === 'denied' ? 'Turn Taurscribe on in Screen & System Audio Recording, then reopen it.' : 'Records the other people on a call.',
          audioStatus === 'unsupported'
            ? <span id="wizard-perm-audio-unsupported" data-testid="wizard-perm-audio-unsupported" className="wz-bad" role="status">Update macOS</span>
            : grant('audio', audioStatus === 'denied' ? 'Open Settings' : 'Allow', requestAudio))}
        {row('input', inputOk, 'Input Monitoring', 'Lets the hotkey work in every app.', grant('input', 'Allow', requestInput))}
        {row('acc', accOk, 'Accessibility', 'Types your words into the app you are using.', grant('accessibility', 'Allow', requestAccessibility))}
      </div>
      {restartNeeded && (
        <div className="wz-note wz-note--warn" id="wizard-perm-restart-notice" data-testid="wizard-perm-restart-notice" role="alert">
          <strong>Restart needed.</strong> The hotkey and typing start working after Taurscribe reopens. Finish setup first; the last step restarts it for you.
        </div>
      )}
      <Nav id="perm" onBack={onBack} onNext={onNext} nextLabel={allGranted ? 'Continue' : 'Skip for now'} />
    </>
  );
}

// ─────────────────────────────────────────────────────────────────
// 4 — DICTATION
// ─────────────────────────────────────────────────────────────────
function StepDictation(props: {
  transcriptionStyle: string; setTranscriptionStyle: (v: string) => void;
  flowScribe: boolean; setFlowScribe: (v: boolean) => void; flowScribeModel?: DownloadableModel;
  enableDenoise: boolean; setEnableDenoise: (v: boolean) => void;
  enableOverlay: boolean; setEnableOverlay: (v: boolean) => void;
  muteBackgroundAudio: boolean; setMuteBackgroundAudio: (v: boolean) => void;
  onNext: () => void; onBack: () => void;
}) {
  const [binding, setBinding] = useState<HotkeyBinding>(DEFAULT_BINDING);
  const [capturing, setCapturing] = useState(false);
  const [pending, setPending] = useState<string[]>([]);
  const [error, setError] = useState('');
  const [more, setMore] = useState(false);
  const held = useRef<string[]>([]);

  useEffect(() => { loadHotkeyBinding().then(setBinding).catch(() => {}); }, []);

  const save = async (next: HotkeyBinding) => {
    setError('');
    try {
      await invoke('set_hotkey', { binding: next });
      await persist('hotkey_binding', next);
      setBinding(next);
      if (typeof window.dispatchEvent === 'function') window.dispatchEvent(new Event(HOTKEY_CHANGED_EVENT));
    } catch (e) { setError(String(e)); }
  };

  useEffect(() => {
    if (!capturing || typeof window.addEventListener !== 'function') return;
    invoke('set_hotkey_suppressed', { suppressed: true }).catch(() => {});
    const down = (e: KeyboardEvent) => {
      e.preventDefault(); e.stopPropagation();
      if (!(e.code in KEY_LABELS) || held.current.includes(e.code) || held.current.length >= 2) return;
      held.current = [...held.current, e.code];
      setPending(held.current);
    };
    const up = (e: KeyboardEvent) => {
      e.preventDefault();
      if (held.current.length === 2) {
        const keys = held.current;
        held.current = [];
        setCapturing(false);
        void save({ keys, mode: binding.mode });
      } else {
        held.current = held.current.filter(k => k !== e.code);
        setPending(held.current);
      }
    };
    window.addEventListener('keydown', down, true);
    window.addEventListener('keyup', up, true);
    return () => {
      window.removeEventListener('keydown', down, true);
      window.removeEventListener('keyup', up, true);
      invoke('set_hotkey_suppressed', { suppressed: false }).catch(() => {});
    };
  }, [capturing, binding.mode]);

  const keys = capturing ? pending : binding.keys;
  const fsSize = props.flowScribeModel?.size;
  const fsReady = props.flowScribeModel?.downloaded === true;

  return (
    <>
      <Head eyebrow="Dictation" title="Your hotkey and writing style" sub="Dictate into any app without switching windows." />

      <div className="wz-card">
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">Hotkey</span>
            <span className="wz-row-desc">{capturing ? 'Press two keys together…' : 'Two keys pressed together.'}</span>
            {error && <span className="wz-row-error" role="alert">{error}</span>}
          </div>
          <div className="wz-keys" data-testid="wizard-hotkey-keys" aria-live="polite">
            {keys.length ? keys.map(k => <kbd key={k} className="wz-key">{keyLabel(k)}</kbd>) : <span className="wz-key wz-key--empty">…</span>}
          </div>
          <button type="button" id="wizard-hotkey-change-btn" data-testid="wizard-hotkey-change-btn" className="wz-btn wz-btn--small"
            onClick={() => { held.current = []; setPending([]); setCapturing(c => !c); }}>
            {capturing ? 'Cancel' : 'Change'}
          </button>
        </div>
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">How it records</span>
            <span className="wz-row-desc">{binding.mode === 'hold' ? 'Hold the keys while you speak, let go to finish.' : 'Press once to start, again to finish.'}</span>
          </div>
          <div className="wz-seg" role="radiogroup" aria-label="How the hotkey records">
            {(['hold', 'toggle'] as RecordingMode[]).map(mode => (
              <button key={mode} type="button" role="radio" id={`wizard-hotkey-mode-${mode}`} data-testid={`wizard-hotkey-mode-${mode}`}
                aria-checked={binding.mode === mode} className={binding.mode === mode ? 'is-on' : ''}
                onClick={() => binding.mode !== mode && void save({ ...binding, mode })}>
                {mode === 'hold' ? 'Hold to talk' : 'Press to start/stop'}
              </button>
            ))}
          </div>
        </div>
      </div>

      <h2 className="wz-section">Writing style</h2>
      <div className="wz-card wz-card--flow">
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">Polish with FlowScribe <span className="wz-tag">Beta</span></span>
            <span className="wz-row-desc">
              A small on-device model that turns “um ship it thursday no wait friday” into “Ship it Friday.”
              {fsReady ? ' Downloaded.' : fsSize ? ` ${fsSize} download.` : ''}
              {!props.flowScribe && ' Off: text comes straight from the speech model.'}
            </span>
          </div>
          <Switch id="wizard-toggle-flowscribe" label="Polish with FlowScribe" on={props.flowScribe} onChange={props.setFlowScribe} />
        </div>
      </div>
      {props.flowScribe && (
        <div className="wz-styles" role="radiogroup" aria-label="How much FlowScribe changes">
          {STYLES.map(s => (
            <button key={s.id} type="button" role="radio" id={`wizard-style-${s.id.toLowerCase()}`} data-testid={`wizard-style-${s.id.toLowerCase()}`}
              aria-checked={props.transcriptionStyle === s.id} className={`wz-style${props.transcriptionStyle === s.id ? ' wz-style--on' : ''}`}
              onClick={() => props.setTranscriptionStyle(s.id)}>
              <span className="wz-style-title">{s.title}</span>
              <span className="wz-style-body">{s.body}</span>
            </button>
          ))}
        </div>
      )}

      <button type="button" className="wz-more" id="wizard-dictation-more-btn" data-testid="wizard-dictation-more-btn" aria-expanded={more} onClick={() => setMore(m => !m)}>
        {more ? 'Fewer options' : 'More options'}
      </button>
      {more && (
        <div className="wz-card">
          {[
            { id: 'wizard-toggle-overlay', title: 'Recording overlay', desc: 'A small capsule with the live waveform while you dictate.', on: props.enableOverlay, set: props.setEnableOverlay },
            { id: 'wizard-toggle-denoise', title: 'Reduce background noise', desc: 'Cleans the audio before it is transcribed.', on: props.enableDenoise, set: props.setEnableDenoise },
            { id: 'wizard-toggle-mute-bg', title: 'Pause other audio', desc: 'Mutes music and videos while you record.', on: props.muteBackgroundAudio, set: props.setMuteBackgroundAudio },
          ].map(o => (
            <div className="wz-row" key={o.id}>
              <div className="wz-row-copy"><span className="wz-row-title">{o.title}</span><span className="wz-row-desc">{o.desc}</span></div>
              <Switch id={o.id} label={o.title} on={o.on} onChange={o.set} />
            </div>
          ))}
        </div>
      )}

      <Nav id="dictation" onBack={props.onBack} onNext={props.onNext} />
    </>
  );
}

// ─────────────────────────────────────────────────────────────────
// 5 — MEETINGS
// ─────────────────────────────────────────────────────────────────
function StepMeetings({ speakerModel, actionItems, actionModel, onActionItems, onCancelActionItems, onNext, onBack }: {
  speakerModel?: { progress: { pct: number; label: string } | null; onDownload: () => void };
  actionItems: boolean; actionModel?: DownloadableModel;
  onActionItems: () => void; onCancelActionItems: () => void;
  onNext: () => void; onBack: () => void;
}) {
  const [detect, setDetect] = useState(true);
  const [autoRecord, setAutoRecord] = useState(false);

  useEffect(() => {
    invoke<{ is_watching: boolean }>('get_meeting_detection_status').then(s => s && setDetect(s.is_watching)).catch(() => {});
    invoke<boolean>('get_auto_record_meetings').then(v => setAutoRecord(v === true)).catch(() => {});
  }, []);

  const changeDetect = (on: boolean) => {
    setDetect(on);
    invoke(on ? 'start_meeting_detection' : 'stop_meeting_detection').catch(() => {});
    void persist(MEETING_KEYS.detection, on).catch(() => {});
    if (!on && autoRecord) changeAutoRecord(false);
  };
  const changeAutoRecord = (on: boolean) => {
    setAutoRecord(on);
    invoke('set_auto_record_meetings', { enabled: on }).catch(() => {});
    void persist(MEETING_KEYS.autoRecord, on).catch(() => {});
  };
  return (
    <>
      <Head eyebrow="Meetings" title="Record calls without a bot"
        sub="Taurscribe notices Zoom, Meet, Teams, Slack, Discord and Webex calls on this computer and records both sides. Nothing joins the call." />
      <div className="wz-card">
        <div className="wz-row">
          <div className="wz-row-copy"><span className="wz-row-title">Notice calls</span><span className="wz-row-desc">Shows a banner when a call starts, with a record button.</span></div>
          <Switch id="wizard-toggle-meeting-detection" label="Notice calls" on={detect} onChange={changeDetect} />
        </div>
        <div className="wz-row">
          <div className="wz-row-copy"><span className="wz-row-title">Record automatically</span><span className="wz-row-desc">Starts recording when you join. You get a few seconds to cancel.</span></div>
          <Switch id="wizard-toggle-auto-record" label="Record calls automatically" on={autoRecord} onChange={changeAutoRecord} disabled={!detect} />
        </div>
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">Action items <span className="wz-tag">Optional</span></span>
            <span className="wz-row-desc">Drafts tasks with owners and quotes from each meeting.{actionModel?.size ? ` ${actionModel.size} download.` : ''}</span>
          </div>
          <Switch id="wizard-toggle-action-items" label="Download the action items model" on={actionItems}
            onChange={on => on ? onActionItems() : onCancelActionItems()} disabled={actionModel?.downloaded === true} />
        </div>
      </div>
      <div className="wz-voice">
        <VoiceEnrollment idPrefix="wizard" title="Your voice (optional)"
          description="Read this aloud once so in-person meetings label you as “Me”. Calls already know which side is you. It stays on this computer."
          speakerModel={speakerModel} />
      </div>
      <p className="wz-hint">Each meeting is transcribed again in full when it ends, with the most accurate model you have. Change it in Settings → Meetings.</p>
      <Nav id="meetings" onBack={onBack} onNext={onNext} />
    </>
  );
}

// ─────────────────────────────────────────────────────────────────
// 6 — TRY IT
// ─────────────────────────────────────────────────────────────────
function StepTry({ ready, modelLabel, modelSize, uses, progress, restartNeeded, downloading, onRestart, onDownload, onCancel, onLaunch, onSkip, onBack }: {
  ready: boolean; modelLabel: string; modelSize?: string; uses: SetupUse[];
  progress: { pct: number; label: string } | null;
  restartNeeded: boolean; downloading: boolean; onRestart: () => void;
  onDownload: () => void; onCancel: () => void; onLaunch: () => void; onSkip: () => void; onBack: () => void;
}) {
  const [binding, setBinding] = useState<HotkeyBinding>(DEFAULT_BINDING);
  const [text, setText] = useState('');
  useEffect(() => { loadHotkeyBinding().then(setBinding).catch(() => {}); }, []);
  const combo = comboOf(binding);

  const tips = [
    ...(uses.includes('files') ? [{ title: 'Audio files', body: 'Drop recordings into the Files tab.' }] : []),
    ...(uses.includes('meetings') ? [{ title: 'In-person meetings', body: 'Record a room from the Meetings tab.' }] : []),
    { title: 'Dictionary', body: 'Teach it names and words. Settings → Dictionary.' },
    { title: 'Your AI apps', body: 'Let Claude or Cursor search transcripts. Settings → General.' },
  ];

  return (
    <>
      <Head eyebrow="Try it" title={ready ? 'Say something' : 'Almost ready'}
        sub={ready ? `Click in the box, ${binding.mode === 'hold' ? `hold ${combo} and speak, then let go` : `press ${combo}, speak, then press it again`}.` : `${modelLabel} needs to finish downloading first.`} />

      <div className="wz-card wz-model" data-testid="wizard-try-model">
        {ready ? (
          <span className="wz-ok"><Check /> {modelLabel} is ready</span>
        ) : progress ? (
          <>
            <div className="wz-model-line"><span>{modelLabel}</span><span>{progress.label}</span></div>
            <span className="wz-download-bar wz-download-bar--big"><span style={{ width: `${progress.pct}%` }} /></span>
            <button type="button" id="wizard-ready-cancel-download-btn" data-testid="wizard-ready-cancel-download-btn" className="wz-link" onClick={onCancel}>Cancel download</button>
          </>
        ) : (
          <button type="button" id="wizard-ready-download-model-btn" data-testid="wizard-ready-download-model-btn" className="wz-btn wz-btn--primary wz-btn--full" onClick={onDownload}>
            Download {modelLabel}{modelSize ? ` · ${modelSize}` : ''}
          </button>
        )}
      </div>

      {restartNeeded && (
        <div className="wz-note wz-note--warn" data-testid="wizard-try-restart" role="status">
          <strong>Restart first.</strong> macOS turns on the hotkey and typing after Taurscribe reopens.
          {downloading ? ' Wait for the downloads to finish, then restart.' : ''}
          <button type="button" id="wizard-try-restart-btn" data-testid="wizard-try-restart-btn" className="wz-btn wz-btn--small"
            disabled={downloading} onClick={onRestart}>Finish and restart</button>
        </div>
      )}
      <textarea id="wizard-try-box" data-testid="wizard-try-box" className="wz-try" value={text} onChange={e => setText(e.target.value)}
        disabled={!ready} placeholder={ready ? 'Your words appear here.' : 'Waiting for the model…'} aria-label="Try dictation here" rows={4} />

      <h2 className="wz-section">Also in Taurscribe</h2>
      <ul className="wz-tips">
        {tips.map(t => <li key={t.title}><strong>{t.title}</strong><span>{t.body}</span></li>)}
      </ul>

      <div className="wz-nav">
        <button type="button" id="wizard-try-back-btn" data-testid="wizard-try-back-btn" className="wz-btn wz-btn--ghost" onClick={onBack}>Back</button>
        <span className="wz-nav-right">
          <button type="button" id="wizard-ready-skip-btn" data-testid="wizard-ready-skip-btn" className="wz-link" onClick={onSkip}>
            {ready ? 'Open Models instead' : 'Skip, choose models myself'}
          </button>
          <button type="button" id="wizard-ready-launch-btn" data-testid="wizard-ready-launch-btn" className="wz-btn wz-btn--primary"
            disabled={!ready} onClick={() => ready && onLaunch()}>Start using Taurscribe</button>
        </span>
      </div>
    </>
  );
}
