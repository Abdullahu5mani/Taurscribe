import { useState, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { MEETING_KEYS, type DownloadableModel } from '../settings/types';
import { announceMeetingModel, DEFAULT_FINAL_MODELS, KEEP_LIVE_TRANSCRIPT, meetingLiveChoice } from '../meetings/meetingModel';
import { loadMeetingLiveDefault, loadMeetingLiveModel, setMeetingLiveDefault } from '../meetings/meetingLive';
import { whisperListId } from '../models/engineUtils';
import { settingsStore } from '../settings/store';
import { VoiceEnrollment } from '../meetings/VoiceEnrollment';
import { FINAL_MODEL_ID, LIVE_MODEL_ID, persist } from './setupShared';
import { Head, Nav, Switch } from './chrome';
import { LiveTranscriptDemo } from './LiveTranscriptDemo';
import './StepMeetings.css';

/** The id the backend and Settings know a catalog model by. */
const storedId = (id: string) => whisperListId(id) ?? id;

/** The model that will write a meeting's live transcript (meetings/meetingModel.ts)
 *  among those here or on their way; none leaves it to the dictation model. */
function liveWriter(saved: string | null, models: DownloadableModel[]) {
  const list = (type: DownloadableModel['type']) => models.filter(m => m.type === type)
    .map(m => ({ id: storedId(m.id), display_name: m.name, size_mb: 0 }));
  const choice = meetingLiveChoice(saved, list('Whisper'), list('Granite'), list('Cohere'));
  return choice && models.find(m => storedId(m.id) === choice.id);
}

export function StepMeetings({ speakerModel, liveModel, liveModels, granite, onUseGranite,
  finalModels, finalModel, setFinalModel, onNext, onBack }: {
  speakerModel?: { progress: { pct: number; label: string } | null; onDownload: () => void };
  /** The dictation model, which writes the live transcript when no other does. */
  liveModel: { id: string; label: string };
  /** Speech models downloaded or downloading: one of them may write it instead. */
  liveModels: DownloadableModel[];
  /** Granite, offered for faster live text when it suits this computer and isn't picked yet. */
  granite?: DownloadableModel; onUseGranite: () => void;
  /** Models a meeting can be transcribed again with; `finalModel` null keeps the live transcript. */
  finalModels: DownloadableModel[]; finalModel: string | null; setFinalModel: (id: string | null) => void;
  onNext: () => void; onBack: () => void;
}) {
  const [detect, setDetect] = useState(true);
  const [autoRecord, setAutoRecord] = useState(false);
  const [live, setLive] = useState(true);
  const [redoPick, setRedoPick] = useState<string | null>(null);
  const [finalError, setFinalError] = useState<string | null>(null);
  const [savedLive, setSavedLive] = useState<string | null>(null);
  /** The choice shown isn't saved that way yet, so leaving the step saves it. */
  const unsaved = useRef(false);
  const picked = liveWriter(savedLive, liveModels);
  const writer = picked ? { id: picked.id, label: picked.name } : liveModel;

  useEffect(() => {
    invoke<{ is_watching: boolean }>('get_meeting_detection_status').then(s => s && setDetect(s.is_watching)).catch(() => {});
    invoke<boolean>('get_auto_record_meetings').then(v => setAutoRecord(v === true)).catch(() => {});
    void loadMeetingLiveDefault().then(setLive);
    void loadMeetingLiveModel().then(setSavedLive);
    invoke<string | null>('get_meeting_transcription_model').then(async id => {
      if (id) {
        const found = finalModels.find(m => m.downloaded && (storedId(m.id) === id || m.id === id));
        if (found) {
          setFinalModel(found.id);
          unsaved.current = storedId(found.id) !== id;
        }
        return;
      }
      // Nothing saved means a second pass when a model for it is here
      // (capture_plan.rs): setup opened again shows that. The first time, what
      // is shown is what gets saved.
      const again = await settingsStore().then(store => store.get<boolean>('setup_complete')).catch(() => false);
      if (!again) { unsaved.current = true; return; }
      const used = DEFAULT_FINAL_MODELS.find(wanted => finalModels.some(m => m.id === wanted && m.downloaded));
      if (used) setFinalModel(used);
    }).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const changeLive = (on: boolean) => {
    setLive(on);
    void setMeetingLiveDefault(on).catch(() => {});
  };
  const chooseFinal = async (id: string | null): Promise<boolean> => {
    setFinalError(null);
    // Unset would mean the default second pass, so keeping is stored as such.
    const stored = id ? storedId(id) : KEEP_LIVE_TRANSCRIPT;
    try {
      await invoke('set_meeting_transcription_model', { modelId: stored });
    } catch (e) {
      setFinalError(String(e));
      return false;
    }
    unsaved.current = false;
    setFinalModel(id);
    if (id) setRedoPick(id);
    announceMeetingModel(stored);
    try {
      await persist(MEETING_KEYS.transcriptionModel, stored);
    } catch (e) {
      setFinalError(String(e));
      return false;
    }
    return true;
  };
  const leave = async () => {
    if (unsaved.current) {
      // Once: a second Continue moves on even if it could not be saved.
      unsaved.current = false;
      if (!await chooseFinal(finalModel)) return;
    }
    onNext();
  };
  const redoModel = redoPick ?? finalModel ?? finalModels[0]?.id ?? null;
  const sizeOf = (m?: DownloadableModel) => m && !m.downloaded && m.size ? ` · ${m.size} download` : '';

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
      <Head title="Record calls without a bot"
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
      </div>
      <h2 className="wz-section">Live transcript</h2>
      <LiveTranscriptDemo />
      <div className="wz-card">
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">Transcribe as the call goes</span>
            <span className="wz-row-desc">
              Read what was said while you're still in the call, and scroll back to anything you missed. Written by {writer.label}{writer.id === liveModel.id ? ', your dictation model' : ''}.
              {' '}Off saves power: the transcript is then made when the call ends.
            </span>
          </div>
          <Switch id="wizard-toggle-live-transcript" label="Transcribe calls as they go" on={live} onChange={changeLive} />
        </div>
        {granite && writer.id !== LIVE_MODEL_ID && (
          <div className="wz-row" data-testid="wizard-live-granite">
            <div className="wz-row-copy">
              <span className="wz-row-title">Use Granite for live text <span className="wz-tag">Fastest</span></span>
              <span className="wz-row-desc">Words show up a second or two after they're said, in English only. It becomes your dictation model too.{sizeOf(granite)}</span>
            </div>
            <button id="wizard-use-granite" type="button" className="wz-btn" data-testid="wizard-use-granite" onClick={onUseGranite}>Use Granite</button>
          </div>
        )}
      </div>

      <h2 className="wz-section">When the call ends</h2>
      <div id="wizard-final-choice" data-testid="wizard-final-choice" className="wz-styles wz-styles--two" role="radiogroup" aria-label="When the call ends">
        <button id="wizard-final-keep" type="button" role="radio" aria-checked={finalModel === null} data-testid="wizard-final-keep"
          className={`wz-style${finalModel === null ? ' wz-style--on' : ''}`} onClick={() => chooseFinal(null)}>
          <span className="wz-style-title">Keep the live transcript</span>
          <span className="wz-style-body">Ready a few seconds after the call, with speakers named.</span>
        </button>
        <button id="wizard-final-redo" type="button" role="radio" aria-checked={finalModel !== null} data-testid="wizard-final-redo" disabled={!redoModel}
          className={`wz-style${finalModel !== null ? ' wz-style--on' : ''}`} onClick={() => redoModel && chooseFinal(redoModel)}>
          <span className="wz-style-title">Transcribe it again</span>
          <span className="wz-style-body">The whole recording, with a model you pick. A few minutes per meeting, and it can catch what the live pass missed.</span>
        </button>
      </div>
      {finalModel !== null && finalModels.length > 0 && (
        <div className="wz-final-pick">
          <select id="wizard-final-model" className="wz-select" data-testid="wizard-final-model" aria-label="Model for transcribing meetings again"
            value={finalModel} onChange={e => chooseFinal(e.target.value)}>
            {finalModels.map(m => (
              <option key={m.id} value={m.id}>{m.name}{m.id === FINAL_MODEL_ID ? ' (recommended)' : ''}{sizeOf(m)}</option>
            ))}
          </select>
          {finalModel === writer.id && (
            <p className="wz-hint" data-testid="wizard-final-same">That's your live model too, so the live transcript is kept as it is.</p>
          )}
        </div>
      )}
      {finalError && <p id="wizard-final-error" className="wz-row-error" role="alert" data-testid="wizard-final-error">{finalError}</p>}

      <div className="wz-voice">
        <VoiceEnrollment idPrefix="wizard" title="Your voice (optional)"
          description="Read this aloud once so in-person meetings label you as “Me”. Calls already know which side is you. It stays on this computer."
          speakerModel={speakerModel} />
      </div>
      <p className="wz-hint">You can change all of this later in Settings → Meetings.</p>
      <Nav id="meetings" onBack={onBack} onNext={() => void leave()} />
    </>
  );
}
