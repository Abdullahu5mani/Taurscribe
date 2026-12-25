import { IconEject } from '../shared/Icons';

export function SpeechModelUnloadButton({ loaded, available, busy, unloading, onUnload }: {
  loaded: boolean;
  available: boolean;
  busy: boolean;
  unloading: boolean;
  onUnload: () => void;
}) {
  const disabled = !loaded || !available || busy || unloading;
  const title = unloading ? 'Unloading speech models…'
    : busy || !available ? 'Available after recording and transcription finish'
    : !loaded ? 'No speech model is loaded in RAM'
    : 'Free speech-model RAM. Models load automatically when needed again.';
  return <button type="button" id="model-eject-btn" data-testid="model-eject-btn"
    className="speech-model-unload-btn" disabled={disabled} title={title}
    aria-label="Unload speech models" aria-busy={unloading}
    onClick={() => { if (!disabled) onUnload(); }}>
    <IconEject size={12} aria-hidden="true" />{unloading ? 'Freeing memory…' : 'Free memory'}
  </button>;
}
