import { KEY_LABELS, type HotkeyBinding } from '../dictation/hotkey';

export const Icon = ({ children, size = 20 }: { children: React.ReactNode; size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{children}</svg>
);
export const Check = () => <Icon size={12}><path d="M5 12.5l4.5 4.5L19 7" /></Icon>;

export function Switch({ id, label, on, onChange, disabled }: { id: string; label: string; on: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <button type="button" id={id} data-testid={id} role="switch" aria-label={label} aria-checked={on} disabled={disabled}
      className={`wz-switch${on ? ' wz-switch--on' : ''}`} onClick={() => onChange(!on)}>
      <span className="wz-switch-thumb" />
    </button>
  );
}

export function Nav({ id, onBack, onNext, nextLabel = 'Continue', nextDisabled }: { id: string; onBack?: () => void; onNext: () => void; nextLabel?: string; nextDisabled?: boolean }) {
  return (
    <div className="wz-nav">
      {onBack
        ? <button type="button" id={`wizard-${id}-back-btn`} data-testid={`wizard-${id}-back-btn`} className="wz-btn wz-btn--ghost" onClick={onBack}>Back</button>
        : <span />}
      <button type="button" id={`wizard-${id}-next-btn`} data-testid={`wizard-${id}-next-btn`} className="wz-btn wz-btn--primary"
        onClick={onNext} disabled={nextDisabled}>{nextLabel}</button>
    </div>
  );
}

export function Head({ title, sub }: { title: string; sub?: string }) {
  return (
    <header className="wz-head">
      <h1 className="wz-title">{title}</h1>
      {sub && <p className="wz-sub">{sub}</p>}
    </header>
  );
}

export const keyLabel = (code: string) => KEY_LABELS[code] ?? code;
export const comboOf = (binding: HotkeyBinding) => binding.keys.map(keyLabel).join(' + ');
