import { useState, useRef, useEffect, useCallback } from 'react';
import { Store } from '@tauri-apps/plugin-store';
import { invoke } from '@tauri-apps/api/core';
import { settingsStore } from "../settings/store";

export function useSounds() {
    const [volume, setVolumeState] = useState(0.7);
    const [muted, setMutedState] = useState(false);

    const volumeRef = useRef(0.7);
    const mutedRef = useRef(false);
    const storeRef = useRef<Store | null>(null);

    const editedRef = useRef({ volume: false, muted: false });
    const writesRef = useRef<Promise<void>>(Promise.resolve());
    // Store writes must finish before save, and newer changes must stay last.
    const persist = useCallback((key: string, value: unknown) => {
        const store = storeRef.current;
        if (!store) return;
        writesRef.current = writesRef.current.catch(() => {}).then(async () => {
            await store.set(key, value);
            await store.save();
        }).catch(() => {});
    }, []);

    // An early user change wins over a late read and is saved once the store opens.
    useEffect(() => {
        let disposed = false;
        settingsStore().then(store => {
            if (disposed) return;
            storeRef.current = store;
            if (editedRef.current.volume) persist('sound_volume', volumeRef.current);
            if (editedRef.current.muted) persist('sound_muted', mutedRef.current);
            void store.get<number>('sound_volume').then(v => {
                if (!disposed && !editedRef.current.volume && v != null) {
                    volumeRef.current = v;
                    setVolumeState(v);
                }
            }).catch(() => {});
            void store.get<boolean>('sound_muted').then(m => {
                if (!disposed && !editedRef.current.muted && m != null) {
                    mutedRef.current = m;
                    setMutedState(m);
                }
            }).catch(() => {});
        }).catch(() => {});
        return () => { disposed = true; storeRef.current = null; };
    }, [persist]);

    const setVolume = useCallback((v: number) => {
        editedRef.current.volume = true;
        volumeRef.current = v;
        setVolumeState(v);
        persist('sound_volume', v);
    }, [persist]);

    const setMuted = useCallback((m: boolean) => {
        editedRef.current.muted = true;
        mutedRef.current = m;
        setMutedState(m);
        persist('sound_muted', m);
    }, [persist]);

    // Played by the app, not the WebView: a WebView sound waits on macOS's
    // audio service, and when that hangs the whole window froze with it.
    const play = useCallback((name: "start" | "paste" | "error"): Promise<void> => {
        if (mutedRef.current) return Promise.resolve();
        return invoke<void>("play_ui_sound", { name, volume: volumeRef.current }).catch(() => {});
    }, []);

    const playStart = useCallback(() => play("start"), [play]);
    const playPaste = useCallback(() => play("paste"), [play]);
    const playError = useCallback(() => play("error"), [play]);

    return { volume, muted, setVolume, setMuted, playStart, playPaste, playError };
}
