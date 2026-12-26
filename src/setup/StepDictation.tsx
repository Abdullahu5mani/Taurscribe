import { useState, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  DEFAULT_BINDING, HOTKEY_CHANGED_EVENT, KEY_LABELS, isPageKey, loadHotkeyBinding,
  type HotkeyBinding, type RecordingMode,
} from '../dictation/hotkey';
import { onWindowLeft } from '../shared/windowFocus';
import { persist } from './setupShared';
import { Head, Nav, Switch, keyLabel } from './chrome';
import { HotkeyDemo } from './demos';

export function StepDictation(props: {
  enableDenoise: boolean; setEnableDenoise: (v: boolean) => void;
  enableOverlay: boolean; setEnableOverlay: (v: boolean) => void;
  muteBackgroundAudio: boolean; setMuteBackgroundAudio: (v: boolean) => void;
  onNext: () => void; onBack: () => void;
}) {
  const [binding, setBinding] = useState<HotkeyBinding>(DEFAULT_BINDING);
  const [capturing, setCapturing] = useState(false);
  const [pending, setPending] = useState<string[]>([]);
  const [error, setError] = useState('');
  const [more, setMore] = useState(false);
  const held = useRef<string[]>([]);

  useEffect(() => { loadHotkeyBinding().then(setBinding).catch(() => {}); }, []);

  const save = async (next: HotkeyBinding) => {
    setError('');
    try {
      await invoke('set_hotkey', { binding: next });
      await persist('hotkey_binding', next);
      setBinding(next);
      if (typeof window.dispatchEvent === 'function') window.dispatchEvent(new Event(HOTKEY_CHANGED_EVENT));
    } catch (e) { setError(String(e)); }
  };

  useEffect(() => {
    if (!capturing || typeof window.addEventListener !== 'function') return;
    invoke('set_hotkey_suppressed', { suppressed: true }).catch(() => {});
    const down = (e: KeyboardEvent) => {
      if (isPageKey(e, held.current)) {
        if (e.code !== 'Escape') { held.current = []; setPending([]); return; }
        e.preventDefault(); e.stopPropagation();
        held.current = []; setPending([]); setCapturing(false);
        return;
      }
      e.preventDefault(); e.stopPropagation();
      if (!(e.code in KEY_LABELS) || held.current.includes(e.code) || held.current.length >= 2) return;
      held.current = [...held.current, e.code];
      setPending(held.current);
    };
    const up = (e: KeyboardEvent) => {
      if (!held.current.includes(e.code)) return;
      e.preventDefault();
      if (held.current.length === 2) {
        const keys = held.current;
        held.current = [];
        setCapturing(false);
        void save({ keys, mode: binding.mode });
      } else {
        held.current = held.current.filter(k => k !== e.code);
        setPending(held.current);
      }
    };
    window.addEventListener('keydown', down, true);
    window.addEventListener('keyup', up, true);
    // Left for another app (or hidden to the tray) mid-capture: the keys can't
    // be heard here any more, so stop capturing rather than leave the hotkey off.
    const stopWatching = onWindowLeft(() => {
      held.current = [];
      setPending([]);
      setCapturing(false);
    });
    return () => {
      window.removeEventListener('keydown', down, true);
      window.removeEventListener('keyup', up, true);
      stopWatching();
      invoke('set_hotkey_suppressed', { suppressed: false }).catch(() => {});
    };
  }, [capturing, binding.mode]);

  const keys = capturing ? pending : binding.keys;

  return (
    <>
      <Head title="Your hotkey" sub="It works in any app." />
      <HotkeyDemo binding={binding} />

      <div className="wz-card">
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">Hotkey</span>
            <span className="wz-row-desc">{capturing ? 'Press two keys together…' : 'Two keys pressed together.'}</span>
            {error && <span id="wizard-hotkey-error" data-testid="wizard-hotkey-error" className="wz-row-error" role="alert">{error}</span>}
          </div>
          <div className="wz-keys" data-testid="wizard-hotkey-keys" aria-live="polite">
            {keys.length ? keys.map(k => <kbd key={k} className="wz-key">{keyLabel(k)}</kbd>) : <span className="wz-key wz-key--empty">…</span>}
          </div>
          <button type="button" id="wizard-hotkey-change-btn" data-testid="wizard-hotkey-change-btn" className="wz-btn wz-btn--small"
            onClick={() => { held.current = []; setPending([]); setCapturing(c => !c); }}>
            {capturing ? 'Cancel' : 'Change'}
          </button>
        </div>
        <div className="wz-row">
          <div className="wz-row-copy">
            <span className="wz-row-title">How it records</span>
            <span className="wz-row-desc">{binding.mode === 'hold' ? 'Hold the keys while you speak, let go to finish.' : 'Press once to start, again to finish.'}</span>
          </div>
          <div id="wizard-record-mode" data-testid="wizard-record-mode" className="wz-seg" role="radiogroup" aria-label="How the hotkey records">
            {(['hold', 'toggle'] as RecordingMode[]).map(mode => (
              <button key={mode} type="button" role="radio" id={`wizard-hotkey-mode-${mode}`} data-testid={`wizard-hotkey-mode-${mode}`}
                aria-checked={binding.mode === mode} className={binding.mode === mode ? 'is-on' : ''}
                onClick={() => binding.mode !== mode && void save({ ...binding, mode })}>
                {mode === 'hold' ? 'Hold to talk' : 'Press to start/stop'}
              </button>
            ))}
          </div>
        </div>
      </div>

      <button type="button" className="wz-more" id="wizard-dictation-more-btn" data-testid="wizard-dictation-more-btn" aria-expanded={more} onClick={() => setMore(m => !m)}>
        {more ? 'Fewer options' : 'More options'}
      </button>
      {more && (
        <div className="wz-card">
          {[
            { id: 'wizard-toggle-overlay', title: 'Recording overlay', desc: 'A small capsule with the live waveform while you dictate.', on: props.enableOverlay, set: props.setEnableOverlay },
            { id: 'wizard-toggle-denoise', title: 'Reduce background noise', desc: 'Cleans the audio before it is transcribed.', on: props.enableDenoise, set: props.setEnableDenoise },
            { id: 'wizard-toggle-mute-bg', title: 'Pause other audio', desc: 'Mutes music and videos while you record.', on: props.muteBackgroundAudio, set: props.setMuteBackgroundAudio },
          ].map(o => (
            <div className="wz-row" key={o.id}>
              <div className="wz-row-copy"><span className="wz-row-title">{o.title}</span><span className="wz-row-desc">{o.desc}</span></div>
              <Switch id={o.id} label={o.title} on={o.on} onChange={o.set} />
            </div>
          ))}
        </div>
      )}

      <Nav id="dictation" onBack={props.onBack} onNext={props.onNext} />
    </>
  );
}
