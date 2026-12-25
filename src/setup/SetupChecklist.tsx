import { useEffect, useState } from "react";
import type { MicrophonePermission } from "../shared/microphonePermission";
import type { MacPermission } from "../settings/useMacPermissions";
import { HOTKEY_CHANGED_EVENT, loadHotkeyBinding } from "../dictation/hotkey";
import { comboOf } from "./chrome";

export interface SetupState {
  mic: MicrophonePermission | null;
  micBusy: boolean;
  micError: string;
  shortcutMissing: boolean;
  pastingMissing: boolean;
  permissionBusy: MacPermission | null;
  askedPermissions: MacPermission[];
}

/** Which setup steps are done, for the progress line and whether to show at all. */
export function setupProgress(s: Pick<SetupState, "mic" | "shortcutMissing" | "pastingMissing">) {
  const steps = [s.mic === "granted", !s.shortcutMissing, !s.pastingMissing];
  return { done: steps.filter(Boolean).length, total: steps.length, complete: steps.every(Boolean) };
}

/** What the shortcut row asks for, naming the shortcut in use. */
function ShortcutDetail() {
  const [combo, setCombo] = useState("");
  useEffect(() => {
    let alive = true;
    const load = () => void loadHotkeyBinding().then(binding => { if (alive) setCombo(comboOf(binding)); });
    load();
    window.addEventListener(HOTKEY_CHANGED_EVENT, load);
    return () => { alive = false; window.removeEventListener(HOTKEY_CHANGED_EVENT, load); };
  }, []);
  return <>Lets {combo || "your shortcut"} start dictation from any app.</>;
}

/**
 * One card for what Taurscribe still needs on macOS (microphone, the global
 * shortcut, pasting), each with a live tick and the one button that fixes it.
 * Replaces the separate stacked banners.
 */
export function SetupChecklist({ state, onMic, onMicSettings, onMicRecheck, onAllow, onRestart, onDismiss }: {
  state: SetupState;
  onMic: () => void;
  onMicSettings: () => void;
  onMicRecheck: () => void;
  onAllow: (kind: MacPermission) => void;
  onRestart: () => void;
  onDismiss: () => void;
}) {
  const progress = setupProgress(state);
  const micOk = state.mic === "granted";
  const micBlocked = state.mic === "denied" || state.mic === "restricted" || state.mic === "error";
  const anyAsked = state.askedPermissions.length > 0;
  const row = (id: string, ok: boolean, label: string, detail: React.ReactNode, action?: React.ReactNode) => (
    <li className={`setup-row${ok ? " setup-row--done" : ""}`} data-testid={`setup-step-${id}`}>
      <span className="setup-row-mark" aria-hidden="true">{ok ? "✓" : ""}</span>
      <span className="setup-row-text"><strong>{label}</strong><span>{ok ? "Done" : detail}</span></span>
      {!ok && action}
    </li>
  );
  return (
    <section className="setup-checklist" id="setup-checklist" data-testid="setup-checklist" aria-label="Finish setting up Taurscribe" role="status">
      <div className="setup-checklist-head">
        <strong>Finish setting up</strong>
        <span className="setup-checklist-count">{progress.done} of {progress.total}</span>
        <button type="button" className="setup-checklist-dismiss" id="dismiss-setup-checklist-btn" data-testid="dismiss-setup-checklist-btn"
          aria-label="Hide setup until Taurscribe restarts" title="Hide until Taurscribe restarts" onClick={onDismiss}>✕</button>
      </div>
      <div className="setup-checklist-bar" aria-hidden="true"><span style={{ width: `${(progress.done / progress.total) * 100}%` }} /></div>
      <ul className="setup-rows">
        {row("mic", micOk, "Microphone", micBlocked ? (state.mic === "restricted" ? "Restricted by a device policy." : "Switched off for Taurscribe in System Settings.") : "Needed to record anything.",
          micBlocked
            ? <span className="setup-row-actions">
                <button type="button" className="setup-row-btn" id="open-mic-settings-btn" data-testid="open-mic-settings-btn" onClick={onMicSettings}>Open Settings</button>
                <button type="button" className="setup-row-link" id="recheck-mic-permission-btn" data-testid="recheck-mic-permission-btn" disabled={state.micBusy} onClick={onMicRecheck}>Check again</button>
              </span>
            : <span className="setup-row-actions">
                <button type="button" className="setup-row-btn" id="grant-mic-permission-btn" data-testid="grant-mic-permission-btn" disabled={state.micBusy} onClick={onMic}>{state.micBusy ? "Asking…" : "Allow"}</button>
                <button type="button" className="setup-row-link" id="recheck-mic-denied-btn" data-testid="recheck-mic-permission-btn" disabled={state.micBusy} onClick={onMicRecheck}>Check again</button>
              </span>)}
        {row("shortcut", !state.shortcutMissing, "Shortcut", <ShortcutDetail />,
          <button type="button" className="setup-row-btn" id="enable-input-monitoring-btn" data-testid="enable-input-monitoring-btn" disabled={state.permissionBusy !== null} onClick={() => onAllow("input_monitoring")}>Allow</button>)}
        {row("pasting", !state.pastingMissing, "Pasting", "Puts your words into the app you're typing in.",
          <button type="button" className="setup-row-btn" id="enable-accessibility-btn" data-testid="enable-accessibility-btn" disabled={state.permissionBusy !== null} onClick={() => onAllow("accessibility")}>Allow</button>)}
      </ul>
      {state.micError && <p className="setup-checklist-note" id="mic-permission-error" data-testid="mic-permission-error" role="alert">{state.micError}</p>}
      {anyAsked && (state.shortcutMissing || state.pastingMissing) && (
        <p className="setup-checklist-note">Switch Taurscribe on in the System Settings window that opened. If it already looked on, that switch was for an older copy and has been cleared.</p>
      )}
      {state.askedPermissions.includes("input_monitoring") && (
        <p className="setup-checklist-note">The shortcut starts working after a restart. <button type="button" className="setup-row-link" id="restart-app-btn" data-testid="restart-app-btn" onClick={onRestart}>Restart now</button></p>
      )}
    </section>
  );
}
