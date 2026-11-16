import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { MeetingAudioPermissions } from './MeetingAudioPermissions';
import { AlignSettings } from '../AlignSettings';
import { announceMeetingModel, meetingModelFor, recommendedMeetingModel, type SpeechModelChoice } from '../../utils/meetingModel';
import { MEETING_KEYS, DEFAULT_AUTORECORD_DELAY, DEFAULT_MATCH_THRESHOLD, DEFAULT_CONTINUE_MINUTES, SAVED_MEETING_MIN_THRESHOLD } from './types';
import { settingsStore } from "../../settings";
import { log } from "../../utils/log";
import { loadMeetingLiveDefault, setMeetingLiveDefault } from '../../utils/meetingLive';

const AUTORECORD_DELAYS = [0, 3, 5, 10];
const CONTINUE_WINDOWS = [0, 5, 10, 30];

interface MeetingsTabProps {
    speakerModelDownloaded: boolean;
    diarizationModelDownloaded: boolean;
    onOpenModels: () => void;
    /** Downloaded speech models a meeting can be transcribed with. */
    speechModels?: SpeechModelChoice[];
    /** The dictation model, which automatic mode may reuse. */
    activeModelId?: string | null;
}

async function persist(key: string, value: unknown) {
    const store = await settingsStore();
    await store.set(key, value);
    await store.save();
}

export function MeetingsTab({ speakerModelDownloaded, diarizationModelDownloaded, onOpenModels, speechModels = [], activeModelId }: MeetingsTabProps) {
    const [meetingModel, setMeetingModel] = useState<string | null>(null);
    const [audioSourceMode, setAudioSourceMode] = useState<string>('mic');
    const [detectionEnabled, setDetectionEnabled] = useState(true);
    const [autoRecord, setAutoRecord] = useState(false);
    const [autoRecordDelay, setAutoRecordDelay] = useState(DEFAULT_AUTORECORD_DELAY);
    const [showBanner, setShowBanner] = useState(true);
    const [copySpeakerLabel, setCopySpeakerLabel] = useState(true);
    const [separateOverlaps, setSeparateOverlaps] = useState(true);
    const [matchThreshold, setMatchThreshold] = useState(DEFAULT_MATCH_THRESHOLD);
    const [continueMinutes, setContinueMinutes] = useState(DEFAULT_CONTINUE_MINUTES);
    const [activeMeetingCount, setActiveMeetingCount] = useState(0);
    const [saved, setSaved] = useState(false);

    // Backend state is authoritative for what is running; the store supplies
    // the UI-only preferences.
    useEffect(() => {
        (async () => {
            try {
                const store = await settingsStore();
                setAudioSourceMode(await invoke<string>('get_audio_source_mode').catch(() => 'mic'));
                setAutoRecord(await invoke<boolean>('get_auto_record_meetings').catch(() => false));
                setMatchThreshold(await invoke<number>('get_speaker_match_threshold').catch(() => DEFAULT_MATCH_THRESHOLD));
                setContinueMinutes(await invoke<number>('get_meeting_continue_minutes').catch(() => DEFAULT_CONTINUE_MINUTES));
                setMeetingModel((await invoke<string | null>('get_meeting_transcription_model').catch(() => null)) ?? null);
                setAutoRecordDelay((await store.get<number>(MEETING_KEYS.autoRecordDelay)) ?? DEFAULT_AUTORECORD_DELAY);
                setShowBanner((await store.get<boolean>(MEETING_KEYS.showBanner)) ?? true);
                setCopySpeakerLabel((await store.get<boolean>(MEETING_KEYS.copySpeakerLabel)) ?? true);
                setSeparateOverlaps((await store.get<boolean>(MEETING_KEYS.separateOverlaps)) ?? true);
                const status = await invoke<{ is_watching: boolean; active_meetings_count: number }>('get_meeting_detection_status').catch(() => null);
                if (status) {
                    setDetectionEnabled(status.is_watching);
                    setActiveMeetingCount(status.active_meetings_count);
                }
            } catch (e) {
                log.error('Failed to load meeting settings:', e);
            }
        })();
    }, []);

    const flashSaved = () => {
        setSaved(true);
        setTimeout(() => setSaved(false), 2000);
    };

    const save = async (label: string, apply: () => Promise<unknown>, key: string, value: unknown) => {
        try {
            await apply();
            await persist(key, value);
            flashSaved();
        } catch (e) {
            log.error(`Failed to save ${label}:`, e);
        }
    };

    const handleSourceMode = (mode: string) => {
        setAudioSourceMode(mode);
        void save('audio source mode', () => invoke('set_audio_source_mode', { mode }), MEETING_KEYS.sourceMode, mode);
    };

    const handleDetection = (enabled: boolean) => {
        setDetectionEnabled(enabled);
        void save('meeting detection', () => invoke(enabled ? 'start_meeting_detection' : 'stop_meeting_detection'), MEETING_KEYS.detection, enabled);
    };

    const handleAutoRecord = (enabled: boolean) => {
        setAutoRecord(enabled);
        void save('auto-record', () => invoke('set_auto_record_meetings', { enabled }), MEETING_KEYS.autoRecord, enabled);
    };

    const handleDelay = (seconds: number) => {
        setAutoRecordDelay(seconds);
        void save('auto-record delay', async () => {}, MEETING_KEYS.autoRecordDelay, seconds);
    };

    const handleShowBanner = (enabled: boolean) => {
        setShowBanner(enabled);
        void save('meeting banner', async () => {}, MEETING_KEYS.showBanner, enabled);
    };

    const handleCopySpeakerLabel = (enabled: boolean) => {
        setCopySpeakerLabel(enabled);
        void save('transcript copy format', async () => {}, MEETING_KEYS.copySpeakerLabel, enabled);
    };

    const handleSeparateOverlaps = (enabled: boolean) => {
        setSeparateOverlaps(enabled);
        void save('overlapping speech', async () => {}, MEETING_KEYS.separateOverlaps, enabled);
    };

    const handleContinue = (minutes: number) => {
        setContinueMinutes(minutes);
        void save('continue window', () => invoke('set_meeting_continue_minutes', { minutes }), MEETING_KEYS.continueMinutes, minutes);
    };

    const handleThreshold = (value: number) => {
        setMatchThreshold(value);
        void save('speaker match threshold', () => invoke('set_speaker_match_threshold', { value }), MEETING_KEYS.matchThreshold, value);
    };

    const handleMeetingModel = (modelId: string | null) => {
        setMeetingModel(modelId);
        void save('meeting model', async () => {
            await invoke('set_meeting_transcription_model', { modelId });
            announceMeetingModel(modelId);
        }, MEETING_KEYS.transcriptionModel, modelId);
    };
    const recommendedModel = recommendedMeetingModel(speechModels, activeModelId);
    const labelOf = (id: string | null) => speechModels.find(m => m.id === id)?.label ?? id ?? 'none';
    // A chosen model that was deleted falls back to automatic.
    const customModel = meetingModel && speechModels.some(m => m.id === meetingModel) ? meetingModel : null;
    const shownModel = meetingModelFor(speechModels, customModel, activeModelId);

    const toggle = (id: string, label: string, checked: boolean, onChange: (v: boolean) => void, disabled = false) => (
        <label className="switch" htmlFor={id}>
            <input
                id={id}
                data-testid={id}
                role="switch"
                aria-checked={checked}
                aria-label={label}
                type="checkbox"
                checked={checked}
                disabled={disabled}
                onChange={e => onChange(e.target.checked)}
            />
            <span className="slider round" />
        </label>
    );

    const [liveByDefault, setLiveByDefault] = useState(true);
    useEffect(() => { void loadMeetingLiveDefault().then(setLiveByDefault); }, []);

    const strictness = matchThreshold >= 0.7 ? 'Strict' : matchThreshold <= 0.52 ? 'Loose' : 'Balanced';

    return (
        <div className="meetings-tab">
            <MeetingAudioPermissions />

            {/* ── While recording ─────────────────────────────────── */}
            <h3 className="settings-section-title">While a call records</h3>
            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label">Transcribe as the call goes</span>
                    {toggle('meetings-live-transcript-toggle', 'Transcribe calls live while recording', liveByDefault, (on) => {
                        setLiveByDefault(on);
                        void setMeetingLiveDefault(on);
                    })}
                </div>
                <p className="setting-card-desc">
                    Shows what's been said so far while you record. Off saves power: press Transcribe now during a call to catch up whenever you need it.
                    Either way the full transcript, with speakers, is made when the call ends.
                </p>
            </div>

            {/* ── Detection ───────────────────────────────────────── */}
            <div className="setting-card-header">
                <h3 className="settings-section-title">Detection</h3>
                {saved && <span className="saved-confirm">Saved ✓</span>}
            </div>

            <div className="setting-card">
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: detectionEnabled ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Auto-detect meetings</span>
                        <span className="setting-card-meta">Zoom · Teams · Meet · Slack · Discord · Webex</span>
                    </div>
                    {toggle('meeting-detection-toggle', 'Auto-detect meetings', detectionEnabled, handleDetection)}
                </div>
                <p className="setting-card-desc">Detects calls on this computer. No bot joins.</p>
                <div className="info-row">
                    <span className="info-row-label">Active calls</span>
                    <span className="info-row-value">{activeMeetingCount > 0 ? `${activeMeetingCount} in progress` : 'None detected'}</span>
                </div>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <span className="setting-card-label">Show meeting banner</span>
                    {toggle('meeting-banner-toggle', 'Show a banner when a meeting is detected', showBanner, handleShowBanner, !detectionEnabled)}
                </div>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: autoRecord ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Auto-record meetings</span>
                    </div>
                    {toggle('auto-record-meetings-toggle', 'Auto-record detected meetings', autoRecord, handleAutoRecord, !detectionEnabled)}
                </div>
                <p className="setting-card-desc">Starts recording as soon as you join a call. For the time chosen below, ✕ on the meeting banner discards that recording.</p>
                <div
                    id="auto-record-delay-group"
                    data-testid="auto-record-delay-group"
                    className="recording-mode-seg"
                    role="radiogroup"
                    aria-label="Time to discard an auto-recording"
                    style={{ opacity: autoRecord && detectionEnabled ? 1 : 0.4 }}
                >
                    {AUTORECORD_DELAYS.map(s => (
                        <button
                            type="button"
                            key={s}
                            id={`auto-record-delay-${s}`}
                            data-testid={`auto-record-delay-${s}`}
                            role="radio"
                            aria-checked={autoRecordDelay === s}
                            className={autoRecordDelay === s ? 'active' : ''}
                            disabled={!autoRecord || !detectionEnabled}
                            onClick={() => handleDelay(s)}
                        >{s === 0 ? 'No undo' : `${s}s to discard`}</button>
                    ))}
                </div>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <span className="setting-card-label">Continue a call after a restart</span>
                </div>
                <p className="setting-card-desc">Restarting the same call within this time continues the same meeting.</p>
                <div
                    id="continue-window-group"
                    data-testid="continue-window-group"
                    className="recording-mode-seg"
                    role="radiogroup"
                    aria-label="Continue a call after a restart"
                >
                    {CONTINUE_WINDOWS.map(m => (
                        <button
                            type="button"
                            key={m}
                            id={`continue-window-${m}`}
                            data-testid={`continue-window-${m}`}
                            role="radio"
                            aria-checked={continueMinutes === m}
                            className={continueMinutes === m ? 'active' : ''}
                            onClick={() => handleContinue(m)}
                        >{m === 0 ? 'Off' : `Within ${m} min`}</button>
                    ))}
                </div>
            </div>

            {/* ── Audio ───────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Audio</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label">Hotkey recording source</span>
                </div>
                <p className="setting-card-desc">Meetings always record both sides.</p>
                <div
                    id="audio-source-mode-group"
                    data-testid="audio-source-mode-group"
                    className="recording-mode-seg"
                    role="radiogroup"
                    aria-label="Default audio source mode"
                    style={{ marginBottom: '16px' }}
                >
                    <button
                        type="button"
                        id="audio-source-mic-btn"
                        data-testid="audio-source-mic-btn"
                        role="radio"
                        aria-checked={audioSourceMode === 'mic'}
                        className={audioSourceMode === 'mic' ? 'active' : ''}
                        onClick={() => handleSourceMode('mic')}
                    >Microphone only</button>
                    <button
                        type="button"
                        id="audio-source-dual-btn"
                        data-testid="audio-source-dual-btn"
                        role="radio"
                        aria-checked={audioSourceMode === 'dual_channel'}
                        className={audioSourceMode === 'dual_channel' ? 'active' : ''}
                        onClick={() => handleSourceMode('dual_channel')}
                    >Mic + call audio</button>
                </div>
                <div className="info-row">
                    <span className="info-row-label">Left channel</span>
                    <span className="info-row-value">Microphone (you)</span>
                </div>
                <div className="info-row">
                    <span className="info-row-label">Right channel</span>
                    <span className="info-row-value">System audio (other participants)</span>
                </div>
            </div>

            <AlignSettings />
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Transcript</h3>
            <div className="setting-card">
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span>Choose the meeting model</span>
                        <span className="setting-card-meta">{customModel ? 'Your choice' : 'Automatic'}</span>
                    </div>
                    {toggle('meeting-model-custom-toggle', 'Choose the meeting model', customModel !== null,
                        on => handleMeetingModel(on ? (shownModel ?? speechModels[0]?.id ?? null) : null), speechModels.length === 0)}
                </div>
                <p className="setting-card-desc">
                    Transcribes each meeting when it ends, imported recordings, and re-transcriptions. Live captions keep your dictation model.
                </p>
                {speechModels.length === 0 ? (
                    <p className="setting-card-desc">Download a speech model first.{' '}
                        <button type="button" className="ghost-btn" onClick={onOpenModels}>Open Models</button></p>
                ) : customModel ? (
                    <select id="settings-meeting-model-select" data-testid="settings-meeting-model-select" aria-label="Meeting transcription model"
                        className="select-input select-input--full" value={customModel} onChange={e => handleMeetingModel(e.target.value)}>
                        {speechModels.map(m => (
                            <option key={m.id} value={m.id}>{m.label}{m.id === recommendedModel ? ' (recommended)' : ''}</option>
                        ))}
                    </select>
                ) : (
                    <div className="info-row">
                        <span className="info-row-label">Using</span>
                        <span className="info-row-value" data-testid="settings-meeting-model-auto">{labelOf(shownModel)}</span>
                    </div>
                )}
            </div>
            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <span className="setting-card-label">Copy speaker name with passage</span>
                    <label className="switch" htmlFor="meeting-copy-speaker-label">
                        <input id="meeting-copy-speaker-label" data-testid="meeting-copy-speaker-label" type="checkbox"
                            role="switch" aria-checked={copySpeakerLabel} aria-label="Copy speaker name with passage"
                            checked={copySpeakerLabel} onChange={e => handleCopySpeakerLabel(e.target.checked)} />
                        <span className="slider round" />
                    </label>
                </div>
                <p className="setting-card-desc">
                    On: Jinesh : "This work is Great!" · Off: This work is Great!
                </p>
            </div>

            {/* ── Speakers ────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Speakers</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: diarizationModelDownloaded ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Speaker separation</span>
                        <span className="setting-card-meta">{diarizationModelDownloaded ? 'Nemotron 3 · up to 8 people' : 'Built-in voice grouping'}</span>
                    </div>
                    {!diarizationModelDownloaded && (
                        <button
                            type="button"
                            id="meetings-download-diarization-model-btn"
                            data-testid="meetings-download-diarization-model-btn"
                            className="about-open-btn"
                            onClick={onOpenModels}
                        >Download</button>
                    )}
                </div>
                <p className="setting-card-desc">
                    Splits the call audio into speakers.
                    {diarizationModelDownloaded
                        ? ' Runs once when a meeting ends.'
                        : ' Without the Nemotron model, similar-sounding people can be merged into one speaker.'}
                </p>
                <div className="setting-card-header" style={{ marginTop: '12px' }}>
                    <span className="setting-card-label-plain">Separate people talking at once</span>
                    {toggle('meeting-separate-overlaps', 'Separate people talking at once', separateOverlaps, handleSeparateOverlaps)}
                </div>
                <p className="setting-card-desc" data-testid="meeting-separate-overlaps-desc">
                    In room recordings, when two people talk over each other, each gets their own line.
                    {!(diarizationModelDownloaded && speakerModelDownloaded) && ' Needs the Nemotron and speaker recognition models.'}
                </p>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: speakerModelDownloaded ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Speaker recognition</span>
                        <span className="setting-card-meta">CAM++ · 192-d voiceprints</span>
                    </div>
                    {!speakerModelDownloaded && (
                        <button
                            type="button"
                            id="meetings-download-speaker-model-btn"
                            data-testid="meetings-download-speaker-model-btn"
                            className="about-open-btn"
                            onClick={onOpenModels}
                        >Download</button>
                    )}
                </div>
                <p className="setting-card-desc">
                    Recognises people you have named in later meetings.
                    {!speakerModelDownloaded && ' Without this model, people are not recognised across meetings.'}
                </p>

                <div className="setting-card-header" style={{ marginTop: '12px' }}>
                    <span className="setting-card-label-plain">Match strictness</span>
                    <span className="setting-card-meta">{strictness} · {matchThreshold.toFixed(2)}</span>
                </div>
                <div className="volume-row" style={{ opacity: speakerModelDownloaded ? 1 : 0.4 }}>
                    <span className="setting-card-meta">Looser</span>
                    <input
                        type="range"
                        id="speaker-match-threshold-slider"
                        data-testid="speaker-match-threshold-slider"
                        aria-label="Speaker match strictness"
                        min={0.45} max={0.85} step={0.01}
                        value={matchThreshold}
                        disabled={!speakerModelDownloaded}
                        onChange={e => setMatchThreshold(Number(e.target.value))}
                        onPointerUp={e => handleThreshold(Number((e.target as HTMLInputElement).value))}
                        onKeyUp={e => handleThreshold(Number((e.target as HTMLInputElement).value))}
                        className="volume-slider"
                    />
                    <span className="setting-card-meta">Stricter</span>
                </div>
                <p className="setting-card-desc" style={{ marginTop: '8px' }}>
                    Looser finds more matches but may confuse similar voices.
                    {matchThreshold < SAVED_MEETING_MIN_THRESHOLD && ` Saved meetings are relabelled at ${SAVED_MEETING_MIN_THRESHOLD.toFixed(2)} or stricter.`}
                    {Math.abs(matchThreshold - DEFAULT_MATCH_THRESHOLD) > 0.001 && (
                        <>
                            {' '}
                            <button
                                type="button"
                                id="speaker-match-threshold-reset"
                                data-testid="speaker-match-threshold-reset"
                                className="ghost-btn"
                                onClick={() => handleThreshold(DEFAULT_MATCH_THRESHOLD)}
                            >Reset</button>
                        </>
                    )}
                </p>
            </div>

            {/* ── Storage ─────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Storage</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label">Meeting audio and voice snippets</span>
                    <button
                        type="button"
                        id="open-folder-meetings-btn"
                        data-testid="open-folder-meetings-btn"
                        className="about-open-btn"
                        onClick={() => invoke('open_app_folder', { folder: 'meetings' }).catch(err => log.warn('open_app_folder failed:', err))}
                        aria-label="Open meetings storage folder"
                    >Open</button>
                </div>
            </div>

        </div>
    );
}
