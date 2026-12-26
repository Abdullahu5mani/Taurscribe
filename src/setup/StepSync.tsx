import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { SyncStatus } from '../settings/SyncFolderCard';
import { enableProgress, enableSync, enableTask, peerLine, type SetupPeer, type SetupStatus } from '../settings/SyncSetupPanel';
import { useTask } from '../settings/backgroundTasks';
import { Head, Nav } from './chrome';
import { SyncDemo } from './demos';

/** Turns on one-click syncing and pairs with another computer. Everything else
 *  about syncing (a folder of your own, names, recordings) is in Settings › Sync. */
export function StepSync({ onNext, onBack }: { onNext: () => void; onBack: () => void }) {
  const [setup, setSetup] = useState<SetupStatus | null>(null);
  /** A folder the user already syncs through, without one-click syncing. */
  const [ownFolder, setOwnFolder] = useState<string | null>(null);
  const [calling, setCalling] = useState(false);
  const [callError, setCallError] = useState('');
  const enable = useTask(enableTask);

  const load = useCallback(async () => {
    const [next, sync] = await Promise.all([
      invoke<SetupStatus>('sync_setup_status').catch(() => null),
      invoke<SyncStatus>('get_meeting_sync').catch(() => null),
    ]);
    if (next) setSetup(next);
    setOwnFolder(sync?.folder ?? null);
  }, []);
  // Nearby computers and requests come and go. Again at once when set up.
  useEffect(() => {
    void load();
    const timer = setInterval(load, 4000);
    return () => clearInterval(timer);
  }, [load, enable.result]);

  const run = async (cmd: string, args: Record<string, unknown>) => {
    setCalling(true); setCallError('');
    try { setSetup(await invoke<SetupStatus>(cmd, args)); }
    catch (e) { setCallError(String(e)); }
    finally { setCalling(false); }
  };

  const error = callError || enable.error || setup?.error;
  const busy = calling || enable.running;
  const row = (p: SetupPeer, desc: string, action?: { label: string; cmd: string }) => (
    <div className="wz-row" key={p.id} data-testid={`wizard-sync-peer-${p.id}`}>
      <div className="wz-row-copy"><span className="wz-row-title">{p.name}</span><span className="wz-row-desc">{desc}</span></div>
      {action && (
        <button type="button" id={`wizard-sync-${action.label.toLowerCase()}-${p.id}`} data-testid={`wizard-sync-${action.label.toLowerCase()}-${p.id}`}
          className="wz-btn wz-btn--small wz-btn--primary" disabled={busy} onClick={() => void run(action.cmd, { id: p.id, name: p.name })}>{action.label}</button>
      )}
    </div>
  );
  const asking = new Set(setup?.requests.map(p => p.id));
  const known = setup ? [
    ...setup.requests.map(p => row(p, 'Wants to sync with this computer.', { label: 'Accept', cmd: 'sync_setup_accept' })),
    ...setup.paired.filter(p => !asking.has(p.id)).map(p => row(p, peerLine(p).text)),
    ...setup.nearby.filter(p => !asking.has(p.id)).map(p => row(p, 'On this network.', { label: 'Pair', cmd: 'sync_setup_pair' })),
  ] : [];

  return (
    <>
      <Head title="Use more than one computer?" sub="Your meetings and dictations can show up on all of them." />
      <SyncDemo />
      <div className="wz-card" data-testid="wizard-sync">
        {setup?.running ? (known.length ? known : (
          <div className="wz-row"><div className="wz-row-copy">
            <span className="wz-row-title">Sync is on</span>
            <span className="wz-row-desc">Now turn it on in Taurscribe on your other computer, on this network. It will show up here.</span>
          </div></div>
        )) : ownFolder ? (
          <div className="wz-row"><div className="wz-row-copy">
            <span className="wz-row-title">Already syncing</span>
            <span className="wz-row-desc wz-path" title={ownFolder}>{ownFolder}</span>
          </div></div>
        ) : setup?.available ? (
          <div className="wz-row">
            <div className="wz-row-copy">
              <span className="wz-row-title">Sync my computers</span>
              <span className="wz-row-desc">{setup.installed ? 'Uses Syncthing.' : 'Downloads Syncthing, about 15 MB.'} You may be asked to allow the local network.</span>
            </div>
            <button type="button" id="wizard-sync-enable" data-testid="wizard-sync-enable" className="wz-btn wz-btn--small wz-btn--primary" disabled={busy}
              onClick={() => { setCallError(''); void enableSync(); }}>{enable.running ? enableProgress(enable) : 'Turn on'}</button>
          </div>
        ) : setup ? (
          <div className="wz-row"><div className="wz-row-copy">
            <span className="wz-row-title">Pick a folder to sync</span>
            <span className="wz-row-desc">Choose a Dropbox, OneDrive or Nextcloud folder later in Settings → Sync.</span>
          </div></div>
        ) : null}
      </div>
      {error && <p id="wizard-sync-error" className="wz-row-error" role="alert" data-testid="wizard-sync-error">{error}</p>}
      <Nav id="sync" onBack={onBack} onNext={onNext} nextLabel={setup?.running || ownFolder ? 'Continue' : 'Skip for now'} />
    </>
  );
}
