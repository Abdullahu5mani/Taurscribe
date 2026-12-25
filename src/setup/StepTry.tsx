import { useState, useEffect } from 'react';
import { DEFAULT_BINDING, loadHotkeyBinding, type HotkeyBinding } from '../dictation/hotkey';
import type { SetupUse } from './setupShared';
import type { SessionNotice } from '../shared/types/session';
import { SessionNoticeCard } from '../shared/SessionNoticeCard';
import { Check, Head, comboOf } from './chrome';
import './StepTry.css';

export function StepTry({ ready, modelLabel, modelSize, uses, progress, restartNeeded, notice, downloading, onRestart, onDownload, onCancel, onLaunch, onSkip, onBack }: {
  ready: boolean; modelLabel: string; modelSize?: string; uses: SetupUse[];
  progress: { pct: number; label: string } | null;
  notice?: SessionNotice | null;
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
      <Head title={ready ? 'Say something' : 'Almost ready'}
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
        <div id="wizard-try-restart" className="wz-note wz-note--warn" data-testid="wizard-try-restart" role="status">
          <strong>Restart first.</strong> macOS turns on the hotkey and typing after Taurscribe reopens.
          {downloading ? ' Wait for the downloads to finish, then restart.' : ''}
          <button type="button" id="wizard-try-restart-btn" data-testid="wizard-try-restart-btn" className="wz-btn wz-btn--small"
            disabled={downloading} onClick={onRestart}>Finish and restart</button>
        </div>
      )}
      {notice && <SessionNoticeCard notice={notice} />}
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
