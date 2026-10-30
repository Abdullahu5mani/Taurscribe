import { useState, useRef, useEffect, useCallback } from 'react';
import { Store } from '@tauri-apps/plugin-store';
import recStartUrl from '../assets/sounds/recStart.wav';
import pasteUrl from '../assets/sounds/paste.wav';
import errorUrl from '../assets/sounds/error.wav';
import { settingsStore } from "../settings";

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

    const recStartAudio = useRef<HTMLAudioElement | null>(null);
    const pasteAudio = useRef<HTMLAudioElement | null>(null);
    const errorAudio = useRef<HTMLAudioElement | null>(null);

    // Pre-load audio elements once
    useEffect(() => {
        recStartAudio.current = new Audio(recStartUrl);
        pasteAudio.current = new Audio(pasteUrl);
        errorAudio.current = new Audio(errorUrl);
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

    const play = useCallback((audio: HTMLAudioElement | null): Promise<void> => {
        if (!audio || mutedRef.current) return Promise.resolve();
        audio.currentTime = 0;
        audio.volume = volumeRef.current;
        return new Promise<void>((resolve) => {
            let done = false;
            const finish = () => { if (!done) { done = true; resolve(); } };
            audio.addEventListener('ended', finish, { once: true });
            setTimeout(finish, 2000); // Safety: never block more than 2s
            audio.play().catch(finish);
        });
    }, []);

    const playStart = useCallback(() => play(recStartAudio.current), [play]);
    const playPaste = useCallback(() => play(pasteAudio.current), [play]);
    const playError = useCallback(() => play(errorAudio.current), [play]);

    return { volume, muted, setVolume, setMuted, playStart, playPaste, playError };
}
