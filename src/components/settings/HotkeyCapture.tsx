import { useState, useEffect, useRef, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
    DEFAULT_BINDING, HOTKEY_CHANGED_EVENT, KEY_LABELS, isLinux, isMac, isPageKey,
    type HotkeyBinding, type RecordingMode,
} from '../../utils/hotkey';
import { settingsStore } from "../../settings";
import { log } from "../../utils/log";
import { onWindowLeft } from "../../utils/windowFocus";
import './HotkeyCapture.css';

const ALLOWED_KEYS = new Set(Object.keys(KEY_LABELS));

export function HotkeyCapture() {
    const [currentBinding, setCurrentBinding] = useState<HotkeyBinding>(DEFAULT_BINDING);
    const [pendingMode, setPendingMode] = useState<RecordingMode>('hold');
    const [recording, setRecording] = useState(false);
    const [heldKeys, setHeldKeys] = useState<string[]>([]);
    const [pendingKeys, setPendingKeys] = useState<string[]>([]);
    const [hotkeySaved, setHotkeySaved] = useState(false);

    const heldRef = useRef<string[]>([]);
    const pendingRef = useRef<string[]>([]);

    useEffect(() => {
        const load = async () => {
            try {
                const store = await settingsStore();
                const saved = await store.get<Partial<HotkeyBinding>>('hotkey_binding');
                if (saved?.keys?.length) {
                    const binding: HotkeyBinding = { keys: saved.keys!, mode: saved.mode ?? 'hold' };
                    setCurrentBinding(binding);
                    setPendingMode(binding.mode);
                    return;
                }
            } catch { /* fall through */ }
            const fromRust = await invoke<HotkeyBinding>('get_hotkey').catch(() => null);
            if (fromRust) {
                const binding: HotkeyBinding = { keys: fromRust.keys, mode: fromRust.mode ?? 'hold' };
                setCurrentBinding(binding);
                setPendingMode(binding.mode);
            }
        };
        load();
    }, []);

    const cancelRecording = useCallback(() => {
        setRecording(false);
        heldRef.current = []; pendingRef.current = [];
        setHeldKeys([]); setPendingKeys([]);
    }, []);

    const onKeyDown = useCallback((e: KeyboardEvent) => {
        if (isPageKey(e, heldRef.current)) {
            if (e.code === 'Escape') { e.preventDefault(); e.stopPropagation(); cancelRecording(); }
            return;
        }
        e.preventDefault(); e.stopPropagation();
        if (!ALLOWED_KEYS.has(e.code)) return;
        if (heldRef.current.includes(e.code)) return;
        if (heldRef.current.length >= 2) return;
        const next = [...heldRef.current, e.code];
        heldRef.current = next; setHeldKeys([...next]);
        pendingRef.current = next; setPendingKeys([...next]);
    }, [cancelRecording]);

    const onKeyUp = useCallback((e: KeyboardEvent) => {
        // A key that wasn't captured belongs to the page (Space presses a button on release).
        if (!heldRef.current.includes(e.code)) return;
        e.preventDefault();
        heldRef.current = heldRef.current.filter(k => k !== e.code);
        setHeldKeys([...heldRef.current]);
    }, []);

    useEffect(() => {
        if (!recording) return;
        // Only while you're pressing a new hotkey: those keys mustn't start a recording.
        invoke('set_hotkey_suppressed', { suppressed: true }).catch(log.error);
        window.addEventListener('keydown', onKeyDown, true);
        window.addEventListener('keyup', onKeyUp, true);
        // Left for another app mid-capture: this window can't hear the keys
        // any more, so stop capturing rather than leave the hotkey off.
        const stopWatching = onWindowLeft(() => {
            setRecording(false);
            heldRef.current = []; pendingRef.current = [];
            setHeldKeys([]); setPendingKeys([]);
        });
        return () => {
            window.removeEventListener('keydown', onKeyDown, true);
            window.removeEventListener('keyup', onKeyUp, true);
            stopWatching();
            invoke('set_hotkey_suppressed', { suppressed: false }).catch(log.error);
        };
    }, [recording, onKeyDown, onKeyUp]);

    const startRecording = () => {
        heldRef.current = []; pendingRef.current = [];
        setHeldKeys([]); setPendingKeys([]);
        setHotkeySaved(false); setRecording(true);
    };

    // The keyboard follows along: Cancel first, Save once two keys are chosen.
    const saveRef = useRef<HTMLButtonElement>(null);
    const cancelRef = useRef<HTMLButtonElement>(null);
    const ready = pendingKeys.length === 2;
    useEffect(() => {
        if (recording) (ready ? saveRef : cancelRef).current?.focus();
    }, [recording, ready]);

    const saveBinding = async () => {
        const keys = pendingRef.current;
        if (keys.length !== 2) return;
        const binding: HotkeyBinding = { keys, mode: pendingMode };
        try {
            await invoke('set_hotkey', { binding });
            const store = await settingsStore();
            await store.set('hotkey_binding', binding);
            await store.save();
            setCurrentBinding(binding);
            window.dispatchEvent(new Event(HOTKEY_CHANGED_EVENT));
            setHotkeySaved(true); setRecording(false);
            setPendingKeys([]); heldRef.current = []; pendingRef.current = [];
            setTimeout(() => setHotkeySaved(false), 2000);
        } catch (err) { log.error('Failed to save hotkey:', err); }
    };

    const handleModeChange = async (mode: RecordingMode) => {
        setPendingMode(mode);
        const binding: HotkeyBinding = { ...currentBinding, mode };
        try {
            await invoke('set_hotkey', { binding });
            const store = await settingsStore();
            await store.set('hotkey_binding', binding);
            await store.save();
            setCurrentBinding(binding);
            window.dispatchEvent(new Event(HOTKEY_CHANGED_EVENT));
            setHotkeySaved(true);
            setTimeout(() => setHotkeySaved(false), 2000);
        } catch (err) { log.error('Failed to save mode:', err); }
    };

    const chips = (keys: string[]) =>
        keys.map((k, i) => <span key={i} className="key-chip">{KEY_LABELS[k] ?? k}</span>);

    const captureChips = heldKeys.length > 0 ? heldKeys : pendingKeys;

    const modeDescription = currentBinding.mode === 'hold'
        ? 'Hold all keys while speaking. Releasing any key stops recording.'
        : 'Press the hotkey once to start recording, then press it again to stop.';

    return (
        <>
            <h3 className="settings-section-title">Global hotkey</h3>

            <div className="setting-card">

                <div
                    id="hotkey-mode-group"
                    data-testid="hotkey-mode-group"
                    className="recording-mode-seg"
                    role="radiogroup"
                    aria-label="Recording mode"
                    style={{ marginBottom: '16px' }}
                >
                    <button
                        type="button"
                        id="hotkey-mode-hold-btn"
                        data-testid="hotkey-mode-hold-btn"
                        role="radio"
                        aria-checked={currentBinding.mode === 'hold'}
                        aria-label="Hold to record mode"
                        className={currentBinding.mode === 'hold' ? 'active' : ''}
                        onClick={() => handleModeChange('hold')}
                    >Hold to record</button>
                    <button
                        type="button"
                        id="hotkey-mode-toggle-btn"
                        data-testid="hotkey-mode-toggle-btn"
                        role="radio"
                        aria-checked={currentBinding.mode === 'toggle'}
                        aria-label="Click to toggle record mode"
                        className={currentBinding.mode === 'toggle' ? 'active' : ''}
                        onClick={() => handleModeChange('toggle')}
                    >Press to toggle</button>
                </div>
                <p className="setting-card-desc" style={{ marginBottom: '16px' }}>{modeDescription}</p>

                {!recording && (
                    <div className="hotkey-current">
                        <div className="hotkey-chips">{chips(currentBinding.keys)}</div>
                        <div className="hotkey-current-actions">
                            {hotkeySaved && <span className="saved-confirm">Saved ✓</span>}
                            <button
                                type="button"
                                id="hotkey-change-btn"
                                data-testid="hotkey-change-btn"
                                className="ghost-btn"
                                onClick={startRecording}
                                aria-label="Change global hotkey binding"
                            >
                                Change
                            </button>
                        </div>
                    </div>
                )}

                {recording && (
                    <div className="hotkey-capture">
                        <p className="hotkey-capture-hint">
                            Press exactly <strong>2 keys</strong> (modifier or F-key), then choose Save. Esc cancels.
                        </p>
                        <div className="hotkey-capture-zone">
                            {captureChips.length > 0
                                ? captureChips.map((k, i) => (
                                    <span key={i} className="key-chip key-chip--active">{KEY_LABELS[k] ?? k}</span>
                                ))
                                : <span className="hotkey-capture-placeholder">Waiting for input…</span>
                            }
                        </div>
                        <div className="hotkey-capture-actions">
                            <button
                                ref={saveRef}
                                type="button"
                                id="hotkey-save-btn"
                                data-testid="hotkey-save-btn"
                                className={`ghost-btn ghost-btn--confirm ${pendingKeys.length !== 2 ? 'ghost-btn--disabled' : ''}`}
                                onClick={saveBinding}
                                disabled={pendingKeys.length !== 2}
                                aria-label="Save hotkey binding"
                            >Save</button>
                            <button
                                ref={cancelRef}
                                type="button"
                                id="hotkey-cancel-btn"
                                data-testid="hotkey-cancel-btn"
                                className="ghost-btn"
                                onClick={cancelRecording}
                                aria-label="Cancel hotkey recording"
                            >Cancel</button>
                        </div>
                        <p className="hotkey-supported-keys">
                            Supported: Ctrl · Shift · Alt{isMac ? ' · Option' : ''} · {isMac ? 'Cmd' : isLinux ? 'Super' : 'Win'} · Caps Lock · Esc · Tab · F1–F12
                        </p>
                    </div>
                )}
            </div>
        </>
    );
}
