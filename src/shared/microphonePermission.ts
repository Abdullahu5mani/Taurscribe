import { invoke } from '@tauri-apps/api/core';

export type MicrophonePermission = 'granted' | 'denied' | 'restricted' | 'undetermined' | 'error';
export function microphonePermission(value: unknown): MicrophonePermission {
    return ['granted', 'denied', 'restricted', 'undetermined'].includes(String(value))
        ? value as MicrophonePermission : 'error';
}
export async function readMicrophonePermission(): Promise<MicrophonePermission> {
    return microphonePermission(await invoke('check_microphone_permission'));
}

/**
 * "Check again". macOS keeps a grant per signed build, so after an update it
 * reports "undetermined" until the app asks, even when System Settings shows
 * Taurscribe switched on. Asking then either picks up that grant silently or
 * shows the consent dialog. Unlike Grant Access, this never opens Settings.
 */
export async function recheckMicrophoneAccess(): Promise<MicrophonePermission> {
    const status = await readMicrophonePermission();
    if (status !== 'undetermined') return status;
    await invoke('request_microphone_permission');
    return readMicrophonePermission();
}

/** Re-read first: the banner may predate a grant made in System Settings. */
export async function requestMicrophoneAccess(): Promise<MicrophonePermission> {
    let status = await readMicrophonePermission();
    if (status === 'granted') return status;
    if (status === 'undetermined') {
        await invoke('request_microphone_permission');
        status = await readMicrophonePermission();
    }
    // macOS will not show another consent dialog after a denial. Also provide
    // a real destination when a request times out without a visible prompt.
    if (status !== 'granted') await invoke('open_microphone_settings');
    return status;
}
