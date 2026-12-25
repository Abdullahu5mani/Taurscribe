import { SyncFolderCard } from './SyncFolderCard';

/**
 * Settings › Sync: your meetings and dictations on every computer. Setting up
 * Syncthing, pairing computers, naming them, and the sync folder all live here.
 */
export function SyncTab() {
    return (
        <div className="storage-tab sync-tab" data-testid="settings-sync-tab">
            <h3 className="settings-section-title">Your meetings on every computer</h3>
            <SyncFolderCard />
        </div>
    );
}
