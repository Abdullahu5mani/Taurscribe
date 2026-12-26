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
      <label className="switch"><input id="align-enable" type="checkbox" role="switch" aria-label="Offer Refine word timing in meetings" data-testid="align-enable"
        checked={status?.enabled ?? false} aria-checked={status?.enabled ?? false} disabled={busy || !status?.supported}
        onChange={event => { const enabled = event.target.checked; void run(() => invoke("set_align_enabled", { enabled })); }} /><span className="slider round" /></label>
    </div>
    <p className="setting-card-desc">Adds a button to meetings that lines playback up with each spoken word. English only, less exact in noisy audio. Runs on this computer and never changes the transcript.</p>
    {error && <p id="align-settings-error" role="alert" className="storage-warning storage-warning--error" data-testid="align-settings-error">{error}</p>}
  </div>;
}
