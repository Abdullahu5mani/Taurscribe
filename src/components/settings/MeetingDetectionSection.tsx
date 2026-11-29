import { MEETING_KEYS } from './types';
import './MeetingDetectionSection.css';

const AUTORECORD_DELAYS = [0, 3, 5, 10];
const CONTINUE_WINDOWS = [0, 5, 10, 30];

type Toggle = (id: string, label: string, checked: boolean, onChange: (v: boolean) => void, disabled?: boolean) => React.ReactNode;

export function MeetingDetectionSection({
    saved, detectionEnabled, toggle, handleDetection, activeMeetingCount,
    showBanner, handleShowBanner, callAlerts, setCallAlerts, save,
    autoRecord, handleAutoRecord, autoRecordDelay, handleDelay,
    continueMinutes, handleContinue,
}: {
    saved: boolean;
    detectionEnabled: boolean;
    toggle: Toggle;
    handleDetection: (enabled: boolean) => void;
    activeMeetingCount: number;
    showBanner: boolean;
    handleShowBanner: (enabled: boolean) => void;
    callAlerts: boolean;
    setCallAlerts: (on: boolean) => void;
    save: (label: string, apply: () => Promise<unknown>, key: string, value: unknown) => void;
    autoRecord: boolean;
    handleAutoRecord: (enabled: boolean) => void;
    autoRecordDelay: number;
    handleDelay: (seconds: number) => void;
    continueMinutes: number;
    handleContinue: (minutes: number) => void;
}) {
    return (
        <>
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
                    <span className="setting-card-label">Notify me when a call starts</span>
                    {toggle('meeting-call-alerts-toggle', 'Notify me when a call starts', callAlerts, (on) => {
                        setCallAlerts(on);
                        void save('call notifications', async () => {}, MEETING_KEYS.callAlerts, on);
                    }, !detectionEnabled)}
                </div>
                <p className="setting-card-desc">A system notification when a call is detected while Taurscribe is closed to the menu bar or behind other windows.</p>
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

        </>
    );
}
