import { useState, useEffect, useRef, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { MeetingPermissions } from '../../utils/meetingPermissions';
import { requestMicrophoneAccess } from '../../utils/microphonePermission';
import { Check, Head, Nav } from './chrome';

export function StepPermissions({ meetings, arrivedForward, onRestartNeeded, onNext, onBack }: {
  meetings: boolean; arrivedForward: boolean; onRestartNeeded: () => void; onNext: () => void; onBack: () => void;
}) {
  const [micStatus, setMicStatus] = useState<string>('checking');
  const [audioStatus, setAudioStatus] = useState<string>('checking');
  const [accGranted, setAccGranted] = useState<boolean | null>(null);
  const [inputGranted, setInputGranted] = useState<boolean | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [restartNeeded, setRestartNeeded] = useState(false);
  const [checked, setChecked] = useState(false);
  const initial = useRef<{ acc: boolean | null; input: boolean | null }>({ acc: null, input: null });
  const version = useRef(0);

  const check = useCallback(async () => {
    const ticket = ++version.current;
    const live = () => ticket === version.current;
    try { const mic = await invoke<string>('check_microphone_permission'); if (live()) setMicStatus(mic); } catch { if (live()) setMicStatus('error'); }
    try { const p = await invoke<MeetingPermissions>('check_meeting_permissions'); if (live()) setAudioStatus(p.system_audio); } catch { if (live()) setAudioStatus('error'); }
    try {
      const acc = await invoke<boolean>('check_accessibility_permission');
      if (!live()) return;
      if (initial.current.acc === null) initial.current.acc = acc;
      else if (initial.current.acc === false && acc) setRestartNeeded(true);
      setAccGranted(acc);
    } catch { if (live()) setAccGranted(false); }
    try {
      const input = await invoke<boolean>('check_input_monitoring_permission');
      if (!live()) return;
      if (initial.current.input === null) initial.current.input = input;
      else if (initial.current.input === false && input) setRestartNeeded(true);
      setInputGranted(input);
    } catch { if (live()) setInputGranted(false); }
    if (live()) setChecked(true);
  }, []);

  useEffect(() => {
    void check();
    const timer = setInterval(check, 1500);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
    return () => { version.current++; clearInterval(timer); };
  }, [check]);

  const micOk = micStatus === 'granted';
  const audioOk = !meetings || audioStatus === 'granted' || audioStatus === 'not_required';
  const accOk = accGranted === true;
  const inputOk = inputGranted === true;
  const allGranted = micOk && audioOk && accOk && inputOk;

  // Already granted when setup moves forward onto this step: nothing to do here.
  const skipped = useRef(false);
  useEffect(() => {
    if (checked && allGranted && arrivedForward && !skipped.current && !restartNeeded) { skipped.current = true; onNext(); }
  }, [checked, allGranted, arrivedForward, restartNeeded, onNext]);
  useEffect(() => { if (restartNeeded) onRestartNeeded(); }, [restartNeeded, onRestartNeeded]);

  const run = async (kind: string, action: () => Promise<unknown>) => {
    setBusy(kind);
    version.current++;
    try { await action(); } catch { /* the next check shows the state */ }
    finally { setBusy(null); void check(); }
  };
  const requestMic = () => run('mic', async () => {
    if (micStatus === 'denied' || micStatus === 'error') await invoke('open_microphone_settings');
    else setMicStatus(await requestMicrophoneAccess());
  });
  const requestAudio = () => run('audio', () => invoke(audioStatus === 'denied' ? 'open_system_audio_settings' : 'request_system_audio_permission'));
  const requestAccessibility = () => run('acc', async () => { if (!(await invoke<boolean>('request_accessibility_permission'))) await invoke('open_accessibility_settings'); });
  // A refused request clears Taurscribe's stale entry (an earlier build), asks
  // again and opens Input Monitoring with this copy listed, as the banner does.
  const requestInput = () => run('input', async () => { if (!(await invoke<boolean>('request_input_monitoring_permission'))) await invoke('reset_macos_permission', { kind: 'input_monitoring' }); });

  if (!checked) return null;

  const row = (id: string, ok: boolean, title: string, desc: string, action: React.ReactNode) => (
    <div className={`wz-row wz-perm${ok ? ' wz-perm--ok' : ''}`} key={id} data-testid={`wizard-perm-${id}`}>
      <span className="wz-perm-mark" aria-hidden="true">{ok ? <Check /> : null}</span>
      <div className="wz-row-copy">
        <span className="wz-row-title">{title}</span>
        <span className="wz-row-desc">{desc}</span>
      </div>
      {ok ? <span id={`wizard-perm-${id}-ok`} data-testid={`wizard-perm-${id}-ok`} className="wz-ok" role="status"><Check /> Allowed</span> : action}
    </div>
  );
  const grant = (id: string, label: string, onClick: () => void, disabled = false) => (
    <button type="button" id={`wizard-perm-${id}-grant-btn`} data-testid={`wizard-perm-${id}-grant-btn`} className="wz-btn wz-btn--small wz-btn--primary"
      onClick={onClick} disabled={disabled || busy !== null}>{busy === id ? 'Asking…' : label}</button>
  );

  return (
    <>
      <Head title="Let Taurscribe hear and type"
        sub="macOS asks once for each. Taurscribe only listens while you record." />
      <div className="wz-card">
        {row('mic', micOk, 'Microphone', micStatus === 'restricted' ? 'Restricted by a device policy.' : micStatus === 'denied' ? 'Switched off in System Settings.' : 'Records your voice.',
          micStatus === 'restricted'
            ? <span id="wizard-perm-mic-restricted" data-testid="wizard-perm-mic-restricted" className="wz-bad" role="status">Restricted</span>
            : grant('mic', micStatus === 'denied' || micStatus === 'error' ? 'Open Settings' : 'Allow', requestMic))}
        {meetings && row('audio', audioOk, 'Call audio',
          audioStatus === 'unsupported' ? 'Needs macOS 14.2 or later.' : audioStatus === 'denied' ? 'Turn Taurscribe on in Screen & System Audio Recording, then reopen it.' : 'Records the other people on a call.',
          audioStatus === 'unsupported'
            ? <span id="wizard-perm-audio-unsupported" data-testid="wizard-perm-audio-unsupported" className="wz-bad" role="status">Update macOS</span>
            : grant('audio', audioStatus === 'denied' ? 'Open Settings' : 'Allow', requestAudio))}
        {row('input', inputOk, 'Input Monitoring', 'Lets the hotkey work in every app.', grant('input', 'Allow', requestInput))}
        {row('acc', accOk, 'Accessibility', 'Types your words into the app you are using.', grant('accessibility', 'Allow', requestAccessibility))}
      </div>
      {restartNeeded && (
        <div className="wz-note wz-note--warn" id="wizard-perm-restart-notice" data-testid="wizard-perm-restart-notice" role="alert">
          <strong>Restart needed.</strong> The hotkey and typing start working after Taurscribe reopens. Finish setup first; the last step restarts it for you.
        </div>
      )}
      <Nav id="perm" onBack={onBack} onNext={onNext} nextLabel={allGranted ? 'Continue' : 'Skip for now'} />
    </>
  );
}
