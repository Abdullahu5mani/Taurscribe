import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EVENTS } from '../../events';
import { MeetingAudioPermissions } from './MeetingAudioPermissions';
import { MeetingRecordingSection } from './MeetingRecordingSection';
import { MeetingDetectionSection } from './MeetingDetectionSection';
import { MeetingSpeakersSection } from './MeetingSpeakersSection';
import { MeetingActionItemsSection } from './MeetingActionItemsSection';
import { IgnoredSitesCard } from './IgnoredSitesCard';
import { AlignSettings } from '../AlignSettings';
import { announceMeetingModel, defaultFinalModel, defaultLiveModel, KEEP_LIVE_TRANSCRIPT, type SpeechModelChoice } from '../../utils/meetingModel';
import { loadMeetingLiveModel, setMeetingLiveModel } from '../../utils/meetingLive';
import { MEETING_KEYS, DEFAULT_AUTORECORD_DELAY, DEFAULT_MATCH_THRESHOLD, DEFAULT_CONTINUE_MINUTES } from './types';
import { settingsStore } from "../../settings";
import { log } from "../../utils/log";

interface MeetingsTabProps {
    speakerModelDownloaded: boolean;
    diarizationModelDownloaded: boolean;
    onOpenModels: () => void;
    /** Downloaded speech models a meeting can be transcribed with. */
    speechModels?: SpeechModelChoice[];
}

/** What `get_meeting_detection_status` returns (meeting_detector.rs). */
interface DetectionStatus {
    is_watching: boolean;
    active_meetings?: unknown[];
}

async function persist(key: string, value: unknown) {
    const store = await settingsStore();
    await store.set(key, value);
    await store.save();
}

export function MeetingsTab({ speakerModelDownloaded, diarizationModelDownloaded, onOpenModels, speechModels = [] }: MeetingsTabProps) {
    const [meetingModel, setMeetingModel] = useState<string | null>(null);
    const [liveModel, setLiveModel] = useState<string | null>(null);
    const [audioSourceMode, setAudioSourceMode] = useState<string>('mic');
    const [detectionEnabled, setDetectionEnabled] = useState(true);
    const [autoRecord, setAutoRecord] = useState(false);
    const [autoRecordDelay, setAutoRecordDelay] = useState(DEFAULT_AUTORECORD_DELAY);
    const [showBanner, setShowBanner] = useState(true);
    const [callAlerts, setCallAlerts] = useState(true);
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
                setLiveModel(await loadMeetingLiveModel());
                setAutoRecordDelay((await store.get<number>(MEETING_KEYS.autoRecordDelay)) ?? DEFAULT_AUTORECORD_DELAY);
                setShowBanner((await store.get<boolean>(MEETING_KEYS.showBanner)) ?? true);
                setCallAlerts((await store.get<boolean>(MEETING_KEYS.callAlerts)) ?? true);
                setCopySpeakerLabel((await store.get<boolean>(MEETING_KEYS.copySpeakerLabel)) ?? true);
                setSeparateOverlaps((await store.get<boolean>(MEETING_KEYS.separateOverlaps)) ?? true);
                const status = await invoke<DetectionStatus>('get_meeting_detection_status').catch(() => null);
                if (status) {
                    setDetectionEnabled(status.is_watching);
                    setActiveMeetingCount(status.active_meetings?.length ?? 0);
                }
            } catch (e) {
                log.error('Failed to load meeting settings:', e);
            }
        })();
    }, []);

    // Keeps "Active calls" current while the tab is open.
    useEffect(() => {
        let alive = true;
        const read = () => void invoke<DetectionStatus>('get_meeting_detection_status')
            .then(status => { if (alive) setActiveMeetingCount(status?.active_meetings?.length ?? 0); })
            .catch(() => {});
        const offs = [EVENTS.meetingDetected, EVENTS.meetingEnded].map(name => listen(name, read));
        return () => { alive = false; offs.forEach(off => void off.then(stop => stop())); };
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

    const handleMeetingModel = (modelId: string) => {
        setMeetingModel(modelId);
        void save('meeting model', async () => {
            await invoke('set_meeting_transcription_model', { modelId });
            announceMeetingModel(modelId);
        }, MEETING_KEYS.transcriptionModel, modelId);
    };
    const handleLiveModel = (modelId: string) => {
        setLiveModel(modelId);
        void setMeetingLiveModel(modelId).then(flashSaved, e => log.error('Failed to save live meeting model:', e));
    };
    const downloaded = (id: string | null) => id !== null && speechModels.some(m => m.id === id);
    // A saved model that was deleted falls back to the default.
    const shownLive = downloaded(liveModel) ? liveModel! : defaultLiveModel(speechModels) ?? '';
    const shownFinal = meetingModel === KEEP_LIVE_TRANSCRIPT || downloaded(meetingModel)
        ? meetingModel! : defaultFinalModel(speechModels) ?? KEEP_LIVE_TRANSCRIPT;
    const modelOptions = (defaultId: string | null) => speechModels.map(m => (
        <option key={m.id} value={m.id}>{m.label}{m.id === defaultId ? ' (default)' : ''}</option>
    ));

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

    return (
        <div className="meetings-tab">
            <MeetingAudioPermissions />

            <MeetingRecordingSection toggle={toggle} />

            <MeetingDetectionSection
                saved={saved} detectionEnabled={detectionEnabled} toggle={toggle} handleDetection={handleDetection}
                activeMeetingCount={detectionEnabled ? activeMeetingCount : 0} showBanner={showBanner} handleShowBanner={handleShowBanner}
                callAlerts={callAlerts} setCallAlerts={setCallAlerts} save={save} autoRecord={autoRecord}
                handleAutoRecord={handleAutoRecord} autoRecordDelay={autoRecordDelay} handleDelay={handleDelay}
                continueMinutes={continueMinutes} handleContinue={handleContinue}
            />

            <IgnoredSitesCard />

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
                    <span className="setting-card-label">Live transcript model</span>
                </div>
                <p className="setting-card-desc">
                    Transcribes while the call is happening. Dictation and files keep using your usual model.
                </p>
                {speechModels.length === 0 ? (
                    <p className="setting-card-desc">Download a speech model first.{' '}
                        <button id="settings-meetings-open-models" data-testid="settings-meetings-open-models" type="button" className="ghost-btn" onClick={onOpenModels}>Open Models</button></p>
                ) : (
                    <select id="settings-meeting-live-model-select" data-testid="settings-meeting-live-model-select" aria-label="Live transcript model"
                        className="select-input select-input--full" value={shownLive} onChange={e => handleLiveModel(e.target.value)}>
                        {!shownLive && <option value="" disabled>Same as dictation (default)</option>}
                        {modelOptions(defaultLiveModel(speechModels))}
                    </select>
                )}
            </div>
            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <span className="setting-card-label">Final transcript model</span>
                </div>
                <p className="setting-card-desc">
                    Re-transcribes the whole recording after the call, which takes a few minutes but can catch what the live
                    pass missed. Imported recordings and re-transcriptions use it too.
                </p>
                <select id="settings-meeting-model-select" data-testid="settings-meeting-model-select" aria-label="Final transcript model"
                    className="select-input select-input--full" value={shownFinal} onChange={e => handleMeetingModel(e.target.value)}>
                    <option value={KEEP_LIVE_TRANSCRIPT}>
                        Keep the live transcript{defaultFinalModel(speechModels) === null ? ' (default)' : ''}
                    </option>
                    {modelOptions(defaultFinalModel(speechModels))}
                </select>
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

            <MeetingSpeakersSection
                diarizationModelDownloaded={diarizationModelDownloaded} speakerModelDownloaded={speakerModelDownloaded}
                onOpenModels={onOpenModels} toggle={toggle} separateOverlaps={separateOverlaps}
                handleSeparateOverlaps={handleSeparateOverlaps} matchThreshold={matchThreshold}
                setMatchThreshold={setMatchThreshold} handleThreshold={handleThreshold}
            />

            <MeetingActionItemsSection toggle={toggle} onSaved={flashSaved} />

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
