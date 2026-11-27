import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { enable as enableAutostart, disable as disableAutostart, isEnabled as isAutostartEnabled } from '@tauri-apps/plugin-autostart';
import { LlmAccessSection } from './LlmAccessSection';
import { CliSection } from './CliSection';
import { settingsStore } from "../../settings";
import { applyAppearance, storedAppearance, type Appearance } from "../../theme";
import { setMyName, useMyName } from "../../utils/myName";

interface AppTabProps {
    closeBehavior: 'tray' | 'quit';
    setCloseBehavior: (val: 'tray' | 'quit') => void;
    soundVolume: number;
    soundMuted: boolean;
    setSoundVolume: (v: number) => void;
    setSoundMuted: (m: boolean) => void;
}

export function AppTab({
    closeBehavior, setCloseBehavior,
    soundVolume, soundMuted, setSoundVolume, setSoundMuted,
}: AppTabProps) {

    const handleCloseBehavior = async (val: 'tray' | 'quit') => {
        setCloseBehavior(val);
        const store = await settingsStore();
        await store.set('close_behavior', val);
        await store.save();
        await invoke('set_close_behavior', { behavior: val });
    };

    const savedName = useMyName();
    const [nameDraft, setNameDraft] = useState<string | null>(null);
    const [appearance, setAppearance] = useState<Appearance>(storedAppearance);
    const chooseAppearance = (next: Appearance) => { setAppearance(next); applyAppearance(next); };
    const isMac = (navigator.platform ?? '').toLowerCase().includes('mac');
    const trayName = isMac ? 'menu bar icon' : 'tray icon';
    const [launchAtLogin, setLaunchAtLogin] = useState(false);
    const [startHidden, setStartHidden] = useState(false);
    const [showTrayIcon, setShowTrayIcon] = useState(true);
    const [startupError, setStartupError] = useState<string | null>(null);
    // Without a tray icon, Windows and Linux have no way back to a hidden
    // window (macOS keeps its Dock icon), so the app never hides it then.
    const noWayBack = !isMac && !showTrayIcon;

    useEffect(() => {
        isAutostartEnabled().then(setLaunchAtLogin).catch(() => {});
        settingsStore().then(async (store) => {
            setStartHidden((await store.get<boolean>('start_hidden')) === true);
            setShowTrayIcon((await store.get<boolean>('show_tray_icon')) !== false);
        }).catch(() => {});
    }, []);

    const saveSetting = async (key: string, val: boolean) => {
        const store = await settingsStore();
        await store.set(key, val);
        await store.save();
    };

    const toggleLaunchAtLogin = async (val: boolean) => {
        setStartupError(null);
        try {
            await (val ? enableAutostart() : disableAutostart());
            setLaunchAtLogin(await isAutostartEnabled());
        } catch (e) {
            setStartupError(`Couldn't change launch at login: ${e}`);
        }
    };

    const toggleStartHidden = (val: boolean) => {
        setStartHidden(val);
        saveSetting('start_hidden', val).catch(() => {});
    };

    const toggleTrayIcon = async (val: boolean) => {
        setStartupError(null);
        try {
            await invoke('set_tray_icon_visible', { visible: val });
            setShowTrayIcon(val);
            await saveSetting('show_tray_icon', val);
        } catch (e) {
            setStartupError(`Couldn't change the ${trayName}: ${e}`);
        }
    };

    const switchRow = (
        id: string, label: string, desc: string, checked: boolean, onChange: (val: boolean) => void,
    ) => (
        <div className="setting-card">
            <div className="setting-card-header">
                <div className="setting-card-label">
                    <span className="status-dot" style={{ background: checked ? 'var(--success)' : 'var(--text-muted)' }} />
                    <span>{label}</span>
                </div>
                <label className="switch" htmlFor={id}>
                    <input
                        id={id}
                        data-testid={id}
                        role="switch"
                        aria-checked={checked}
                        aria-label={label}
                        type="checkbox"
                        checked={checked}
                        onChange={e => onChange(e.target.checked)}
                    />
                    <span className="slider round" />
                </label>
            </div>
            {desc && <p className="setting-card-desc">{desc}</p>}
        </div>
    );

    return (
        <div className="app-tab">

            {/* ── You ───────────────────────────────────────────────── */}
            <h3 className="settings-section-title">You</h3>
            <div className="setting-card">
                <div className="setting-card-header">
                    <label className="setting-card-label" htmlFor="app-your-name">Your name</label>
                </div>
                <p className="setting-card-desc">Shown instead of “You” for your side of calls, your voice in in-person meetings, and action items for you.</p>
                <input id="app-your-name" data-testid="app-your-name" className="setting-text-input" type="text" maxLength={60} placeholder="You"
                    value={nameDraft ?? savedName} onChange={e => setNameDraft(e.target.value)}
                    onBlur={() => { if (nameDraft !== null) { void setMyName(nameDraft); setNameDraft(null); } }}
                    onKeyDown={e => { if (e.key === 'Enter') (e.target as HTMLInputElement).blur(); }} />
            </div>

            {/* ── Startup ─────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Startup</h3>

            {switchRow('app-launch-at-login-toggle', 'Launch at login',
                '',
                launchAtLogin, toggleLaunchAtLogin)}
            {switchRow('app-start-hidden-toggle', 'Start hidden',
                noWayBack
                    ? `Needs the ${trayName}: without it the window opens, as it's the only way back to Taurscribe.`
                    : 'Open in the background, without the window.',
                startHidden, toggleStartHidden)}
            {switchRow('app-show-tray-icon-toggle', `Show ${trayName}`,
                noWayBack ? 'Off: closing the window minimises it instead of hiding it.' : '',
                showTrayIcon, toggleTrayIcon)}
            {startupError && <p id="app-startup-error" data-testid="app-startup-error" className="storage-warning storage-warning--error" role="alert">{startupError}</p>}

            {/* ── Window ──────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Window</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label">Appearance</span>
                </div>
                <div id="appearance-options" data-testid="appearance-options" className="close-behavior-options" role="radiogroup" aria-label="Appearance">
                    {([['system', 'Match system'], ['light', 'Light'], ['dark', 'Dark']] as const).map(([value, label]) => (
                        <label key={value} className={`close-behavior-option${appearance === value ? ' close-behavior-option--active' : ''}`} htmlFor={`appearance-${value}`}>
                            <input type="radio" id={`appearance-${value}`} data-testid={`appearance-${value}`} name="appearance" value={value}
                                checked={appearance === value} onChange={() => chooseAppearance(value)} />
                            <div className="close-behavior-option-content">
                                <span className="close-behavior-option-title">{label}</span>
                            </div>
                        </label>
                    ))}
                </div>
            </div>

            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label">Close button behavior</span>
                </div>
                <div
                    id="close-behavior-options"
                    data-testid="close-behavior-options"
                    className="close-behavior-options"
                    role="radiogroup"
                    aria-label="Close button behavior"
                >
                    <label className={`close-behavior-option${closeBehavior === 'tray' ? ' close-behavior-option--active' : ''}`} htmlFor="close-behavior-tray">
                        <input
                            type="radio"
                            id="close-behavior-tray"
                            data-testid="close-behavior-tray"
                            aria-label="Minimise to tray"
                            name="close_behavior"
                            value="tray"
                            checked={closeBehavior === 'tray'}
                            onChange={() => handleCloseBehavior('tray')}
                        />
                        <div className="close-behavior-option-content">
                            <span className="close-behavior-option-title">Minimise to tray</span>
                        </div>
                    </label>
                    <label className={`close-behavior-option${closeBehavior === 'quit' ? ' close-behavior-option--active' : ''}`} htmlFor="close-behavior-quit">
                        <input
                            type="radio"
                            id="close-behavior-quit"
                            data-testid="close-behavior-quit"
                            aria-label="Quit app"
                            name="close_behavior"
                            value="quit"
                            checked={closeBehavior === 'quit'}
                            onChange={() => handleCloseBehavior('quit')}
                        />
                        <div className="close-behavior-option-content">
                            <span className="close-behavior-option-title">Quit app</span>
                        </div>
                    </label>
                </div>
            </div>

            {/* ── Sounds ──────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Sound effects</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label-plain">Playback</span>
                    <button
                        type="button"
                        id="app-sound-mute-btn"
                        data-testid="app-sound-mute-btn"
                        className={`ghost-btn ${soundMuted ? 'ghost-btn--danger' : 'ghost-btn--ok'}`}
                        onClick={() => setSoundMuted(!soundMuted)}
                        aria-pressed={soundMuted}
                        aria-label={soundMuted ? 'Unmute sound effects' : 'Mute sound effects'}
                        title={soundMuted ? 'Unmute sounds' : 'Mute sounds'}
                    >
                        {soundMuted ? (
                            <>
                                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                                    <line x1="1" y1="1" x2="23" y2="23" />
                                    <path d="M9 9v3a3 3 0 0 0 5.12 2.12M15 9.34V4a3 3 0 0 0-5.94-.6" />
                                    <path d="M17 16.95A7 7 0 0 1 5 12v-2m14 0v2a7 7 0 0 1-.11 1.23" />
                                    <line x1="12" y1="19" x2="12" y2="23" />
                                    <line x1="8" y1="23" x2="16" y2="23" />
                                </svg>
                                Muted
                            </>
                        ) : (
                            <>
                                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                                    <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
                                    <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
                                    <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
                                </svg>
                                On
                            </>
                        )}
                    </button>
                </div>


                <div className="volume-row" style={{ opacity: soundMuted ? 0.35 : 1, transition: 'opacity 0.2s' }}>
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" style={{ color: 'var(--text-muted)', flexShrink: 0 }}>
                        <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
                    </svg>
                    <input
                        type="range"
                        id="app-sound-volume-slider"
                        data-testid="app-sound-volume-slider"
                        role="slider"
                        aria-valuemin={0}
                        aria-valuemax={100}
                        aria-valuenow={Math.round((soundMuted ? 0 : soundVolume) * 100)}
                        aria-label="Sound effects volume"
                        min={0} max={1} step={0.01}
                        value={soundVolume}
                        disabled={soundMuted}
                        onChange={e => setSoundVolume(Number(e.target.value))}
                        className="volume-slider"
                    />
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" style={{ color: 'var(--text-muted)', flexShrink: 0 }}>
                        <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
                        <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
                        <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
                    </svg>
                    <span className="volume-pct">{Math.round(soundVolume * 100)}%</span>
                </div>
            </div>

            <LlmAccessSection />

            <CliSection />

        </div>
    );
}
