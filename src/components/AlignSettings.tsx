import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
export type AlignStatus = { supported: boolean; enabled: boolean; downloaded: boolean; model_bytes?: number; languages?: string[] };

/** The bundled word timing model's size: "100 KB", "1.2 MB". */
export function alignModelSize(status: AlignStatus | null): string {
  const bytes = status?.model_bytes ?? 100_000;
  return bytes < 1_000_000 ? `${Math.round(bytes / 1_000)} KB` : `${(bytes / 1_000_000).toFixed(1)} MB`;
}

export function AlignSettings() {
  const [status, setStatus] = useState<AlignStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const pending = useRef(false), alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    void invoke<AlignStatus>("get_align_status").then(value => { if (alive.current) setStatus(value); })
      .catch(e => { if (alive.current) setError(String(e)); });
    return () => { alive.current = false; };
  }, []);
  const run = async (operation: () => Promise<void>) => {
    if (pending.current) return;
    pending.current = true; setBusy(true); setError("");
    try {
      await operation();
      const next = await invoke<AlignStatus>("get_align_status");
      if (alive.current) setStatus(next);
    } catch (e) { if (alive.current) setError(String(e)); }
    finally { pending.current = false; if (alive.current) setBusy(false); }
  };
  return <div className="setting-card" id="align-word-timing-settings" data-testid="align-word-timing-settings">
    <div className="setting-card-header">
      <span className="setting-card-label">Refine word timing</span>
      <span className="setting-card-meta" data-testid="align-tick-badge">Tick · {alignModelSize(status)} · built in</span>
    </div>
    <p className="setting-card-desc">Tick is Taurscribe’s own word timing model, made for this app. It moves each word’s estimated time onto the recording, so word-by-word playback lands on the word being said.</p>
    <p className="setting-card-desc">Runs on this device: nothing is downloaded, and audio and transcripts never leave your computer.</p>
    <label className="setting-row"><span>Offer Refine word timing in meetings</span><input id="align-enable" type="checkbox" aria-label="Offer Refine word timing in meetings" data-testid="align-enable"
      checked={status?.enabled ?? false} disabled={busy || !status?.supported}
      onChange={event => { const enabled = event.target.checked; void run(() => invoke("set_align_enabled", { enabled })); }} /></label>
    <p className="setting-card-desc">English only for now. Timing is best effort, especially in noisy audio or when the transcript differs from what was said. It never changes the transcript.</p>
    {error && <p id="align-settings-error" role="alert" className="storage-warning storage-warning--error" data-testid="align-settings-error">{error}</p>}
  </div>;
}
