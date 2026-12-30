import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EVENTS } from '../events';
import { settingsStore } from '../settings/store';
import type { CommandResult } from '../shared/types/session';
import { announceMeetingModel, KEEP_LIVE_TRANSCRIPT } from '../meetings/meetingModel';
import { setMeetingLiveModel } from '../meetings/meetingLive';
import { getEngineForModelId, whisperListId } from './engineUtils';
import { MEETING_KEYS } from '../settings/types';
import {
  recommend, SPEECH_BENCHMARK_KEY, MAX_WER,
  type Recommendations, type SavedSpeechBenchmark, type SpeechBenchProgress, type SpeechBenchResult,
} from './speechBenchmarkResults';
import './SpeechBenchmark.css';

const STAGES: Record<SpeechBenchProgress['stage'], string> = {
  loading: 'Loading…', dictation: 'Timing a dictation…', long: 'Timing a minute of audio…', done: 'Done', failed: 'Failed',
};

/** Meeting settings name Whisper models by their list id ("large-v3-turbo"). */
const meetingId = (id: string) => getEngineForModelId(id) === 'whisper' ? whisperListId(id) ?? id : id;

/** Saves the live and final meeting models, as Settings › Meetings does. */
async function applyMeetingModels(recs: Recommendations) {
  const finalId = recs.final
    ? (recs.final.modelId === KEEP_LIVE_TRANSCRIPT ? KEEP_LIVE_TRANSCRIPT : meetingId(recs.final.modelId))
    : null;
  if (finalId !== null) await invoke('set_meeting_transcription_model', { modelId: finalId });
  if (recs.live) await setMeetingLiveModel(meetingId(recs.live.modelId));
  if (finalId !== null) {
    announceMeetingModel(finalId);
    const store = await settingsStore();
    await store.set(MEETING_KEYS.transcriptionModel, finalId);
    await store.save();
  }
}

/**
 * "Test the models on this computer": times each downloaded speech model, then
 * suggests one for dictation, live meeting text and the final meeting pass.
 * Shared by the setup wizard and Settings › Models.
 */
export function SpeechBenchmark({ idPrefix, wizard = false, models, pending = [], showSaved = false, onUseDictation, onDone, onSkip, onTested }: {
  idPrefix: string;
  /** Styled as a setup step. */
  wizard?: boolean;
  /** Speech models to test (downloaded, or still downloading), catalog ids. */
  models: { id: string; name: string }[];
  /** Downloads among `models` still running: the test waits for them. */
  pending?: { id: string; name: string; state: { pct: number; label: string } }[];
  /** Show the last saved test until a new one runs. */
  showSaved?: boolean;
  /** Switch dictation to a model (catalog id). */
  onUseDictation: (id: string) => void;
  /** After "Use these" or "Keep the defaults". */
  onDone?: () => void;
  /** A new test finished and was saved. */
  onTested?: (run: SavedSpeechBenchmark) => void;
  /** Shown as a Skip button when given. */
  onSkip?: () => void;
}) {
  const [phase, setPhase] = useState<'idle' | 'waiting' | 'running' | 'results' | 'applied'>('idle');
  const [stages, setStages] = useState<Record<string, SpeechBenchProgress['stage']>>({});
  const [saved, setSaved] = useState<SavedSpeechBenchmark | null>(null);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  useEffect(() => {
    if (!showSaved) return;
    settingsStore().then(s => s.get<SavedSpeechBenchmark>(SPEECH_BENCHMARK_KEY))
      .then(last => { if (alive.current && last?.results?.length) { setSaved(last); setPhase(p => p === 'idle' ? 'results' : p); } })
      .catch(() => {});
  }, [showSaved]);

  const nameOf = (id: string) => models.find(m => m.id === id)?.name ?? id;

  const start = async () => {
    const ids = models.map(m => m.id);
    setPhase('running');
    setError(null);
    setStages({});
    const unlisten = await listen<SpeechBenchProgress>(EVENTS.speechBenchmarkProgress, e => {
      if (alive.current) setStages(s => ({ ...s, [e.payload.model_id]: e.payload.stage }));
    }).catch(() => null);
    try {
      const res = await invoke<CommandResult<SpeechBenchResult[]>>('benchmark_speech_models', { modelIds: ids });
      if (res?.ok && res.data) {
        // Saved even if this view closed meanwhile, so Settings can show it.
        const run = { date: new Date().toISOString(), results: res.data };
        await settingsStore().then(async store => { await store.set(SPEECH_BENCHMARK_KEY, run); await store.save(); }).catch(() => {});
        if (!alive.current) return;
        setSaved(run);
        onTested?.(run);
        setPhase('results');
      } else if (alive.current) {
        setError(res?.error?.message ?? 'The test could not run');
        setPhase('idle');
      }
    } catch (e) {
      if (alive.current) { setError(String(e)); setPhase('idle'); }
    } finally {
      unlisten?.();
    }
  };

  // Downloads still running: start once they finish.
  const waitingFor = pending.length;
  useEffect(() => {
    if (phase === 'waiting' && waitingFor === 0) void start();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- start reads the latest models
  }, [phase, waitingFor]);

  const run = () => {
    if (waitingFor > 0) setPhase('waiting');
    else void start();
  };

  const recs = saved ? recommend(saved.results) : null;
  const apply = async () => {
    if (!recs) return;
    setError(null);
    try {
      await applyMeetingModels(recs);
    } catch (e) {
      if (alive.current) setError(String(e));
      return;
    }
    if (!alive.current) return;
    if (recs.dictation) onUseDictation(recs.dictation.modelId);
    setPhase('applied');
    onDone?.();
  };

  const btn = (kind: 'primary' | 'plain') => wizard
    ? `wz-btn${kind === 'primary' ? ' wz-btn--primary' : ' wz-btn--ghost'}`
    : `ghost-btn${kind === 'primary' ? ' ghost-btn--confirm' : ''}`;
  const id = (name: string) => `${idPrefix}-bench-${name}`;
  const nothing = models.length === 0;

  return (
    <div className={`bench${wizard ? ' bench--wizard' : ''}`} data-testid={id('panel')}>
      {phase === 'idle' && (
        <>
          <p className="bench-copy">
            {nothing ? 'Download a speech model first.' : `Loads ${models.map(m => m.name).join(', ')} one at a time and times a short dictation and a minute of speech. Your current model stays loaded.`}
          </p>
          {waitingFor > 0 && <p className="bench-copy" data-testid={id('downloads-note')}>Downloads are still running; the test starts when they finish.</p>}
        </>
      )}

      {phase === 'waiting' && (
        <div id={id('waiting')} className="bench-list" data-testid={id('waiting')} role="status">
          <p className="bench-copy">The test starts when these downloads finish.</p>
          {pending.map(d => (
            <div className="bench-line" key={d.id}>
              <span className="bench-name">{d.name}</span>
              <span className="bench-bar"><span style={{ width: `${d.state.pct}%` }} /></span>
              <span className="bench-meta">{d.state.label}</span>
            </div>
          ))}
        </div>
      )}

      {/* While it runs, the results table is already there: one row per model with its stage, filled in at the end. */}
      {phase === 'running' && (
        <table id={id('progress')} className="bench-table" data-testid={id('progress')} role="status">
          <thead>
            <tr><th>Model</th><th>Load</th><th>Dictation (11 s clip)</th><th>Speed</th></tr>
          </thead>
          <tbody>
            {models.map(m => (
              <tr key={m.id} data-testid={id(`progress-${m.id}`)}>
                <td>{m.name}</td>
                <td colSpan={3} className="bench-meta">{stages[m.id] ? STAGES[stages[m.id]] : 'Waiting'}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {(phase === 'results' || phase === 'applied') && saved && (
        <>
          <table className="bench-table" data-testid={id('results')}>
            <thead>
              <tr><th>Model</th><th>Load</th><th>Dictation (11 s clip)</th><th>Speed</th></tr>
            </thead>
            <tbody>
              {saved.results.map(r => (
                <tr key={r.model_id} data-testid={id(`result-${r.model_id}`)}>
                  <td>{nameOf(r.model_id)}{r.backend ? <span className="bench-meta"> · {r.backend}</span> : null}</td>
                  {r.error
                    ? <td colSpan={3} className="bench-error" title={r.error}>Failed: {r.error}</td>
                    : <>
                      <td>{(r.load_ms / 1000).toFixed(1)} s</td>
                      <td>{(r.dictation_ms / 1000).toFixed(2)} s{r.wer > MAX_WER ? <span className="bench-error"> · wrong words, not used</span> : null}</td>
                      <td>{r.realtime_factor >= 10 ? Math.round(r.realtime_factor) : r.realtime_factor.toFixed(1)}×</td>
                    </>}
                </tr>
              ))}
            </tbody>
          </table>
          {!wizard && <p className="bench-meta">Tested {new Date(saved.date).toLocaleDateString()}</p>}
          {recs && (recs.dictation || recs.live || recs.final) ? (
            <ul className="bench-recs" data-testid={id('recommendations')}>
              {([['Dictation', recs.dictation], ['Live meeting transcript', recs.live], ['Final meeting transcript', recs.final]] as const).map(([label, rec]) => rec && (
                <li key={label}>
                  <span className="bench-rec-label">{label}</span>
                  <span className="bench-rec-model">{rec.modelId === KEEP_LIVE_TRANSCRIPT ? 'Keep the live transcript' : nameOf(rec.modelId)}</span>
                  <span className="bench-rec-why">{rec.reason}</span>
                </li>
              ))}
            </ul>
          ) : <p className="bench-copy">No model passed the test, so nothing is suggested.</p>}
          {phase === 'applied' && <p id={id('saved')} data-testid={id('saved')} className="bench-copy" role="status">Saved.</p>}
        </>
      )}

      {error && <p id={id('error')} data-testid={id('error')} className="bench-error" role="alert">{error}</p>}

      <div className={wizard ? 'wz-nav' : 'bench-actions'}>
        {phase === 'idle' || phase === 'waiting' ? (
          <>
            {onSkip ? <button type="button" id={id('skip')} data-testid={id('skip')} className={btn('plain')} onClick={onSkip}>Skip</button> : <span />}
            <button type="button" id={id('run')} data-testid={id('run')} className={btn('primary')}
              disabled={nothing || phase === 'waiting'} onClick={run}>
              {phase === 'waiting' ? 'Waiting for downloads…' : 'Run the test (about a minute)'}
            </button>
          </>
        ) : phase === 'results' ? (
          <>
            {wizard && <button type="button" id={id('keep')} data-testid={id('keep')} className={btn('plain')} onClick={() => onDone?.()}>Keep the defaults</button>}
            {recs && (recs.dictation || recs.live || recs.final)
              ? <button type="button" id={id('use')} data-testid={id('use')} className={btn('primary')} onClick={apply}>Use these</button>
              : null}
            {!wizard && <button type="button" id={id('rerun')} data-testid={id('rerun')} className={btn('plain')} onClick={run}>Test again</button>}
          </>
        ) : phase === 'applied' && !wizard ? (
          <button type="button" id={id('retry')} data-testid={id('rerun')} className={btn('plain')} onClick={run}>Test again</button>
        ) : <span />}
      </div>
    </div>
  );
}
