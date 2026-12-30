import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import {
  computeModelRecommendation, hardwareVerdict,
  type SystemInfo,
  type GpuReport,
} from '../models/modelRecommendations';
import {
  DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID,
  type DownloadableModel, type DownloadProgress,
} from '../settings/types';
import { changeStorageFolder, folderChanges, useTask } from '../settings/backgroundTasks';
import { SMALLER_MODEL_WHEN_LOW_KEY, STAND_IN_MODEL_ID } from '../models/useAutoUnload';
import { settingsStore } from '../settings/store';
import { downloadState, persist } from './setupShared';
import { MemoryDemo } from './demos';
import { Check, Head, Nav, Switch } from './chrome';

interface ModelsArea { area?: string; path: string; is_other_drive: boolean; available: boolean; used_bytes: number; free_bytes: number | null; drive_name: string | null }

function formatGb(bytes: number | null) {
  if (bytes == null) return '';
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(0)} GB free` : `${Math.round(bytes / 1e6)} MB free`;
}

export function StepSetup({ sysInfo, gpuReport, isMac, recommendation, primary, currentModel, keepCurrent, setKeepCurrent, meetings, model, downloaded, download, downloadProgress, speechModels = [], speechPicks = [], setSpeechPicks = () => {}, onNext, onBack }: {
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
  /** The other speech models offered, each with a tick; `speechPicks` are the ticked ones. */
  speechModels?: string[];
  speechPicks?: string[];
  setSpeechPicks?: (ids: string[]) => void;
  onNext: () => void;
  onBack: () => void;
}) {
  const [speakers, setSpeakers] = useState(true);
  const [smallerWhenLow, setSmallerWhenLow] = useState(false);
  useEffect(() => {
    settingsStore().then(store => store.get<boolean>(SMALLER_MODEL_WHEN_LOW_KEY)).then(on => setSmallerWhenLow(on === true)).catch(() => {});
  }, []);
  const [area, setArea] = useState<ModelsArea | null>(null);
  // A move goes on when the step is left, so it is followed outside it.
  const change = useTask(folderChanges.models);
  useEffect(() => {
    invoke<ModelsArea[]>('get_storage_locations')
      .then(list => setArea(list.find(a => a.area === 'models') ?? null))
      .catch(() => setArea(null));
  }, [change.finished]);

  const changeFolder = async () => {
    folderChanges.models.set({ error: null });
    const picked = await openDialog({ directory: true, multiple: false, title: 'Choose a folder for models' }).catch(() => null);
    if (!picked || typeof picked !== 'string') return;
    const next = await changeStorageFolder('models', picked, (area?.used_bytes ?? 0) > 0, area?.used_bytes ?? 0);
    if (next) setArea(next);
  };

  const verdict = hardwareVerdict(sysInfo, gpuReport, isMac);
  const items: { id: string; label: string; why: string; required: boolean; also?: string; speech?: boolean }[] = [
    { id: primary.id, label: primary.label, required: true,
      why: currentModel && keepCurrent ? 'The model you use now.' : recommendation.primaryReasoning[0] ?? recommendation.summary },
    ...speechModels.map(id => ({ id, label: model(id)?.friendlyName ?? model(id)?.name ?? id, required: false, speech: true,
      why: model(id)?.tagline ?? 'Another speech model, compared on this computer before you finish.' })),
    ...(meetings ? [{ id: DIARIZATION_MODEL_ID, label: 'Speaker models', why: 'Tell up to 8 people apart and recognise them in later meetings.', required: false, also: SPEAKER_MODEL_ID }] : []),
  ];
  const sizeOf = (id: string, also?: string) => {
    const sizes = [model(id)?.size, also ? model(also)?.size : undefined].filter(Boolean);
    return sizes.join(' + ');
  };
  const picked = speechModels.filter(id => speechPicks.includes(id));
  const start = () => {
    download(primary.id);
    picked.forEach(download);
    if (meetings && speakers) { download(DIARIZATION_MODEL_ID); download(SPEAKER_MODEL_ID); }
    onNext();
  };
  const chooseSmaller = (on: boolean) => {
    setSmallerWhenLow(on);
    persist(SMALLER_MODEL_WHEN_LOW_KEY, on).catch(() => {});
    // The smaller model has to be there to take over.
    if (on && speechModels.includes(STAND_IN_MODEL_ID) && !speechPicks.includes(STAND_IN_MODEL_ID)) setSpeechPicks([...speechPicks, STAND_IN_MODEL_ID]);
  };
  const allDone = downloaded(primary.id) && picked.every(downloaded) && (!meetings || !speakers || (downloaded(DIARIZATION_MODEL_ID) && downloaded(SPEAKER_MODEL_ID)));

  return (
    <>
      <Head title="What we'll download"
        sub="They keep downloading while you finish setup." />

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
        <div id="wizard-speech-choice" data-testid="wizard-speech-choice" className="wz-styles wz-styles--two" role="radiogroup" aria-label="Speech model">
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
                <span className="wz-row-title">{item.label}</span>
                <span className="wz-row-desc">{item.why}</span>
              </div>
              <span className="wz-row-meta">{isDone ? <span className="wz-ok"><Check /> Ready</span> : state ? state.label : sizeOf(item.id, item.also)}</span>
              {!item.required && !isDone && !state && (item.speech
                ? <Switch id={`wizard-toggle-model-${item.id}`} label={`Download ${item.label}`} on={speechPicks.includes(item.id)}
                    onChange={on => setSpeechPicks(on ? [...speechPicks, item.id] : speechPicks.filter(id => id !== item.id))} />
                : <Switch id="wizard-toggle-speaker-models" label="Download speaker models" on={speakers} onChange={setSpeakers} />)}
            </div>
          );
        })}
        <div className="wz-row" data-testid="wizard-storage">
          <div className="wz-row-copy">
            <span className="wz-row-title">Where models are saved</span>
            <span className="wz-row-desc wz-path" title={area?.path}>
              {area ? `${area.path}${area.free_bytes != null ? ` · ${formatGb(area.free_bytes)}` : ''}` : 'Default app folder'}
            </span>
            {change.error && <span id="wizard-models-folder-error" data-testid="wizard-models-folder-error" className="wz-row-error" role="alert">{change.error}</span>}
          </div>
          <button type="button" id="wizard-storage-change-btn" data-testid="wizard-storage-change-btn" className="wz-btn wz-btn--small" onClick={changeFolder} disabled={change.running}>
            {change.running ? 'Moving…' : 'Change…'}
          </button>
        </div>
      </div>

      <MemoryDemo />
      <div className="wz-card">
        <div className="wz-row" data-testid="wizard-memory">
          <div className="wz-row-copy">
            <span className="wz-row-title">When memory runs low</span>
            <span className="wz-row-desc">The recording overlay tells you. Turn this on and a bigger model makes way for Cohere Transcribe 2 Nano until there is room again.</span>
          </div>
          <Switch id="wizard-toggle-smaller-when-low" label="Use a smaller model when memory is low" on={smallerWhenLow} onChange={chooseSmaller} />
        </div>
      </div>

      <Nav id="setup" onBack={onBack} onNext={start} nextLabel={allDone ? 'Continue' : 'Download and continue'} />
    </>
  );
}
