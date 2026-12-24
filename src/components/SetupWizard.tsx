import { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { TitleBar } from './TitleBar';
import { Logo } from './Logo';
import {
  computeModelRecommendation, graniteFitsMachine,
  type SystemInfo,
  type GpuReport,
} from '../modelRecommendations';
import { DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID, type DownloadableModel, type DownloadProgress } from './settings/types';
import type { SessionNotice } from '../types/session';
import './SetupWizard.css';
import { Check } from './setup/chrome';
import {
  ACTION_ITEMS_MODEL_ID, FLOWSCRIBE_MODEL_ID, FINAL_MODEL_ID, LIVE_MODEL_ID, SPEECH_MODEL_IDS,
  downloadState, finalPassModels, persist, primaryUseCase,
  type SetupResult, type SetupUse,
} from './setup/setupShared';
import { StepUses } from './setup/StepUses';
import { StepSetup } from './setup/StepSetup';
import { StepPermissions } from './setup/StepPermissions';
import { StepDictation } from './setup/StepDictation';
import { StepMeetings } from './setup/StepMeetings';
import { StepText } from './setup/StepText';
import { StepTry } from './setup/StepTry';
import { StepBenchmark } from './setup/StepBenchmark';

export type { SetupResult, SetupUse };
export {
  FLOWSCRIBE_MODEL_ID, ACTION_ITEMS_MODEL_ID, LIVE_MODEL_ID, FINAL_MODEL_ID,
  finalPassModels, primaryUseCase, downloadState,
};
export { LiveTranscriptDemo } from './setup/LiveTranscriptDemo';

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
  /** Why the last dictation went wrong; shown where dictation is tried. */
  notice?: SessionNotice | null;
  /** Switches dictation to this model: the last page tries it before setup is finished. */
  onTryModel?: (modelId: string) => void;
}

type StepId = 'uses' | 'setup' | 'permissions' | 'dictation' | 'meetings' | 'text' | 'benchmark' | 'try';
const STEP_TITLES: Record<StepId, { title: string; hint: string }> = {
  uses: { title: 'What it’s for', hint: 'Shapes the rest of setup' },
  setup: { title: 'Models & storage', hint: 'Downloads start here' },
  permissions: { title: 'Permissions', hint: 'Microphone, hotkey, typing' },
  dictation: { title: 'Dictation', hint: 'Hotkey and recording' },
  meetings: { title: 'Meetings', hint: 'Detection and speakers' },
  text: { title: 'Clean-up & action items', hint: 'What happens to the text' },
  benchmark: { title: 'Test the models', hint: 'Speed on this computer' },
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
  notice,
  onTryModel,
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
  /** A model picked on the Meetings step for live text (and so dictation too). */
  const [liveOverride, setLiveOverride] = useState<{ id: string; label: string } | null>(null);
  /** The dictation model the test step suggested and the user took. */
  const [testedPick, setTestedPick] = useState<{ id: string; label: string } | null>(null);
  /** Speech models ticked on the download step; all by default. */
  const [speechPicks, setSpeechPicks] = useState<string[]>(SPEECH_MODEL_IDS);
  const isMac = platform === 'macos';
  const meetings = uses.includes('meetings');
  const useCase = primaryUseCase(uses);
  const recommendation = computeModelRecommendation({ sysInfo, isAppleSilicon, useCase });
  const kept = currentModel && currentModel.id !== recommendation.primaryModelId ? currentModel : null;
  const keeping = kept !== null && keepCurrent;
  const modelId = testedPick?.id ?? liveOverride?.id ?? (keeping ? kept.id : recommendation.primaryModelId);
  const modelLabel = testedPick?.label ?? liveOverride?.label ?? (keeping ? kept.name : recommendation.primaryLabel);
  // Granite, the fastest English model, suits live text where a GPU runs it.
  const graniteFits = graniteFitsMachine(sysInfo, isAppleSilicon);

  const model = (id: string) => settingsModels.find(m => m.id === id);
  // The speech models to test: the ticked ones and the one setup ends on,
  // where the catalog lists them. No step without any.
  const speechOffered = SPEECH_MODEL_IDS.filter(id => model(id) && !model(id)?.retired);
  const testable = [...new Set([modelId, ...speechPicks.filter(id => speechOffered.includes(id))])]
    .filter(id => model(id) && ['Whisper', 'Granite', 'Cohere'].includes(model(id)!.type));
  const steps: StepId[] = ['uses', 'setup', ...(isMac ? ['permissions' as const] : []), 'dictation', ...(meetings ? ['meetings' as const] : []), 'text',
    ...(testable.some(id => speechOffered.includes(id)) ? ['benchmark' as const] : []), 'try'];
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

  const downloaded = (id: string) => model(id)?.downloaded === true;
  const download = (id: string) => {
    if (downloaded(id) || downloadState(downloadProgress[id])) return;
    handleDownload(id, model(id)?.name ?? id);
  };
  const ready = downloaded(modelId);
  const triedModel = useRef<string | null>(null);
  useEffect(() => {
    if (step !== 'try' || !ready || modelId === currentModel?.id || triedModel.current === modelId) return;
    triedModel.current = modelId;
    onTryModel?.(modelId);
  }, [step, ready, modelId, currentModel?.id, onTryModel]);
  const finish = (openSettings: boolean) => onComplete({
    openSettings,
    useCase,
    // The model already in use needs no switch.
    modelId: ready && modelId !== currentModel?.id ? modelId : undefined,
    pendingModelId: !ready && downloadState(downloadProgress[modelId]) ? modelId : undefined,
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
  const [finalModel, setFinalModel] = useState<string | null>(null);
  const active = [modelId, DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID, FLOWSCRIBE_MODEL_ID, ACTION_ITEMS_MODEL_ID, ...(finalModel ? [finalModel] : [])]
    .filter((id, i, all) => all.indexOf(id) === i)
    .map(id => ({ id, name: model(id)?.name ?? id, state: downloadState(downloadProgress[id]) }))
    .filter((d): d is { id: string; name: string; state: { pct: number; label: string } } => d.state !== null);

  const renderStep = () => {
    switch (step) {
      case 'uses': return <StepUses uses={uses} setUses={setUses} onNext={next} />;
      case 'setup': return (
        <StepSetup sysInfo={sysInfo} gpuReport={gpuReport} isMac={isMac} recommendation={recommendation}
          primary={{ id: modelId, label: modelLabel }} currentModel={kept ?? undefined}
          keepCurrent={keepCurrent} setKeepCurrent={setKeepCurrent}
          meetings={meetings} model={model} downloaded={downloaded} download={download}
          speechModels={speechOffered.filter(id => id !== modelId)} speechPicks={speechPicks} setSpeechPicks={setSpeechPicks}
          downloadProgress={downloadProgress} onNext={next} onBack={back} />
      );
      case 'permissions': return <StepPermissions meetings={meetings} arrivedForward={forward} onRestartNeeded={() => setRestartNeeded(true)} onNext={next} onBack={back} />;
      case 'dictation': return (
        <StepDictation enableDenoise={enableDenoise} setEnableDenoise={setEnableDenoise}
          enableOverlay={enableOverlay} setEnableOverlay={setEnableOverlay}
          muteBackgroundAudio={muteBackgroundAudio} setMuteBackgroundAudio={setMuteBackgroundAudio}
          onNext={next} onBack={back} />
      );
      case 'meetings': return (
        <StepMeetings speakerModel={downloaded(SPEAKER_MODEL_ID) ? undefined : { progress: downloadState(downloadProgress[SPEAKER_MODEL_ID]), onDownload: () => { download(DIARIZATION_MODEL_ID); download(SPEAKER_MODEL_ID); } }}
          liveModel={{ id: modelId, label: modelLabel }}
          liveModels={settingsModels.filter(m => downloaded(m.id) || downloadState(downloadProgress[m.id]))}
          granite={graniteFits && modelId !== LIVE_MODEL_ID && model(LIVE_MODEL_ID) ? model(LIVE_MODEL_ID) : undefined}
          onUseGranite={() => { setLiveOverride({ id: LIVE_MODEL_ID, label: model(LIVE_MODEL_ID)?.name ?? 'Granite Speech 5' }); download(LIVE_MODEL_ID); }}
          finalModels={finalPassModels(settingsModels, platform, isAppleSilicon)}
          finalModel={finalModel} setFinalModel={(id) => { setFinalModel(id); if (id) download(id); }}
          onNext={next} onBack={back} />
      );
      case 'text': return (
        <StepText meetings={meetings} transcriptionStyle={transcriptionStyle} setTranscriptionStyle={setTranscriptionStyle}
          flowScribe={flowScribe} setFlowScribe={(on) => { setFlowScribe(on); if (on) download(FLOWSCRIBE_MODEL_ID); }}
          flowScribeModel={model(FLOWSCRIBE_MODEL_ID)}
          actionItems={downloaded(ACTION_ITEMS_MODEL_ID) || !!downloadState(downloadProgress[ACTION_ITEMS_MODEL_ID])}
          actionModel={model(ACTION_ITEMS_MODEL_ID)} onActionItems={() => download(ACTION_ITEMS_MODEL_ID)}
          onCancelActionItems={() => handleCancelDownload(ACTION_ITEMS_MODEL_ID)}
          onNext={next} onBack={back} />
      );
      case 'benchmark': {
        // Downloaded or still downloading; a failed download drops out.
        const models = testable.filter(id => downloaded(id) || downloadState(downloadProgress[id]))
          .map(id => ({ id, name: model(id)?.friendlyName ?? model(id)?.name ?? id }));
        const pending = testable.flatMap(id => {
          const state = downloadState(downloadProgress[id]);
          return state ? [{ id, name: model(id)?.friendlyName ?? model(id)?.name ?? id, state }] : [];
        });
        return <StepBenchmark models={models} pending={pending} onNext={next}
          onUseDictation={(id) => setTestedPick({ id, label: model(id)?.name ?? id })} />;
      }
      case 'try': return (
        <StepTry ready={ready} modelLabel={modelLabel} uses={uses}
          progress={downloadState(downloadProgress[modelId])} modelSize={model(modelId)?.size}
          onDownload={() => download(modelId)} onCancel={() => handleCancelDownload(modelId)}
          notice={notice} restartNeeded={restartNeeded} downloading={active.length > 0} onRestart={finishAndRestart}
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
                      <span className="wz-step-title">{id === 'text' && !meetings ? 'Text clean-up' : STEP_TITLES[id].title}</span>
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
            <div id="wizard-downloads" className="wz-downloads" data-testid="wizard-downloads" role="status">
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
