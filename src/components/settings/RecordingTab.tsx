import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { settingsStore } from "../../settings";
import { log } from "../../utils/log";
import { HotkeyCapture } from './HotkeyCapture';

interface RecordingTabProps {
    enableOverlay: boolean;
    setEnableOverlay: (val: boolean) => void;
    enableDenoise: boolean;
    setEnableDenoise: (val: boolean) => void;
    muteBackgroundAudio: boolean;
    setMuteBackgroundAudio: (val: boolean) => void;
}

export function RecordingTab({
    enableOverlay, setEnableOverlay,
    enableDenoise, setEnableDenoise,
    muteBackgroundAudio, setMuteBackgroundAudio,
}: RecordingTabProps) {

    // ── Audio state ──────────────────────────────────────────────
    const [devices, setDevices] = useState<string[]>([]);
    const [selected, setSelected] = useState('');
    const [audioSaved, setAudioSaved] = useState(false);
    const [audioError, setAudioError] = useState<string | null>(null);
    const [loadingDevices, setLoadingDevices] = useState(true);

    useEffect(() => {
        const init = async () => {
            try {
                const list = await invoke<string[]>('list_input_devices');
                setDevices(list);
                const store = await settingsStore();
                const savedDevice = await store.get<string>('input_device');
                if (savedDevice) {
                    setSelected(savedDevice);
                    invoke('set_input_device', { name: savedDevice }).catch(() => {});
                } else { setSelected(''); }
            } catch (e) { log.error('Failed to load audio devices:', e); }
            finally { setLoadingDevices(false); }
        };
        init();
    }, []);

    const handleDeviceChange = async (value: string) => {
        setSelected(value); setAudioSaved(false); setAudioError(null);
        try {
            await invoke('set_input_device', { name: value || null });
            const store = await settingsStore();
            if (value) { await store.set('input_device', value); }
            else { await store.delete('input_device'); }
            await store.save();
            setAudioSaved(true);
            setTimeout(() => setAudioSaved(false), 2000);
        } catch (e) {
            log.error('Failed to set input device:', e);
            setAudioError('Failed to set device. Try again or restart the app.');
            setTimeout(() => setAudioError(null), 5000);
        }
    };

    return (
        <div className="recording-tab">

            <HotkeyCapture />

            {/* ── Overlay ──────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Overlay</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: enableOverlay ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Recording overlay</span>
                    </div>
                    <label className="switch" htmlFor="recording-overlay-toggle">
                        <input
                            id="recording-overlay-toggle"
                            data-testid="recording-overlay-toggle"
                            role="switch"
                            aria-checked={enableOverlay}
                            aria-label="Recording overlay HUD"
                            type="checkbox"
                            checked={enableOverlay}
                            onChange={e => setEnableOverlay(e.target.checked)}
                        />
                        <span className="slider round" />
                    </label>
                </div>
                <p className="setting-card-desc">A small live waveform at the bottom of the screen while you dictate.</p>
            </div>

            {/* ── Audio ────────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Audio</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    {audioSaved && (
                        <span
                            id="recording-audio-saved"
                            data-testid="recording-audio-saved"
                            className="saved-confirm"
                            role="status"
                        >
                            Saved ✓
                        </span>
                    )}
                    {audioError && (
                        <span
                            id="recording-audio-error"
                            data-testid="recording-audio-error"
                            role="alert"
                            className="setting-card-error"
                        >
                            {audioError}
                        </span>
                    )}
                </div>
                {loadingDevices ? (
                    <div className="audio-detecting">Detecting devices…</div>
                ) : (
                    <select
                        id="recording-device-select"
                        data-testid="recording-device-select"
                        aria-label="Microphone input device"
                        className="select-input select-input--full"
                        value={selected}
                        onChange={e => handleDeviceChange(e.target.value)}
                        onFocus={() => invoke<string[]>('list_input_devices').then(setDevices).catch(() => {})}
                        onMouseEnter={() => invoke<string[]>('list_input_devices').then(setDevices).catch(() => {})}
                    >
                        <option value="">System default</option>
                        {devices.map(name => (
                            <option key={name} value={name}>{name}</option>
                        ))}
                    </select>
                )}
                {devices.length === 0 && !loadingDevices && (
                    <p className="audio-no-devices">No input devices detected. Check that a microphone is connected.</p>
                )}
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: enableDenoise ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>RNNoise</span>
                        <span className="setting-card-meta">CPU · real-time</span>
                    </div>
                    <label className="switch" htmlFor="recording-denoise-toggle">
                        <input
                            id="recording-denoise-toggle"
                            data-testid="recording-denoise-toggle"
                            role="switch"
                            aria-checked={enableDenoise}
                            aria-label="RNNoise background noise reduction"
                            type="checkbox"
                            checked={enableDenoise}
                            onChange={e => setEnableDenoise(e.target.checked)}
                        />
                        <span className="slider round" />
                    </label>
                </div>
                <p className="setting-card-desc">Only affects transcription; the saved recording keeps the original audio.</p>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: muteBackgroundAudio ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Mute while recording</span>
                    </div>
                    <label className="switch" htmlFor="recording-mute-bg-toggle">
                        <input
                            id="recording-mute-bg-toggle"
                            data-testid="recording-mute-bg-toggle"
                            role="switch"
                            aria-checked={muteBackgroundAudio}
                            aria-label="Mute system audio during recording"
                            type="checkbox"
                            checked={muteBackgroundAudio}
                            onChange={e => setMuteBackgroundAudio(e.target.checked)}
                        />
                        <span className="slider round" />
                    </label>
                </div>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <h4 className="setting-card-label-plain">Voice activity detection</h4>
                <div className="info-row">
                    <span className="info-row-label">Method</span>
                    <span className="info-row-value">Energy-based (RMS threshold)</span>
                </div>
                <div className="info-row">
                    <span className="info-row-label">Min recording</span>
                    <span className="info-row-value">1500 ms</span>
                </div>
            </div>

        </div>
    );
}
