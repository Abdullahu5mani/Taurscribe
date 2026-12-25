import { useCallback, useEffect, useRef, useState } from 'react';
import { readMicrophonePermission, recheckMicrophoneAccess, requestMicrophoneAccess, type MicrophonePermission } from '../shared/microphonePermission';

export function useMicrophonePermission(enabled: boolean) {
    const [status, setStatus] = useState<MicrophonePermission | null>(null);
    const [requesting, setRequesting] = useState(false);
    const [error, setError] = useState('');
    const [dismissed, setDismissed] = useState(false);
    const version = useRef(0);
    const busy = useRef(false);
    const reading = useRef(false);
    const mounted = useRef(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
    useEffect(() => { mounted.current = true; return () => { mounted.current = false; version.current++; }; }, []);

    const refresh = useCallback(async () => {
        if (!enabled || busy.current || reading.current) return;
        reading.current = true;
        const ticket = ++version.current;
        try {
            const next = await readMicrophonePermission();
            if (!mounted.current || ticket !== version.current) return;
            setStatus(next);
            setError(next === 'error' ? 'Could not verify microphone access. Open Settings or check again.' : '');
        } catch {
            if (mounted.current && ticket === version.current) {
                setStatus('error'); setError('Could not verify microphone access. Open Settings or check again.');
            }
        } finally { reading.current = false; }
    }, [enabled]);

    useEffect(() => {
        if (!enabled) { version.current++; setStatus(null); return; }
        void refresh();
        const focus = () => { void refresh(); };
        const visible = () => { if (document.visibilityState === 'visible') void refresh(); };
        window.addEventListener('focus', focus);
        document.addEventListener('visibilitychange', visible);
        // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
        return () => { version.current++; window.removeEventListener('focus', focus); document.removeEventListener('visibilitychange', visible); };
    }, [enabled, refresh]);

    // A settings grant may arrive without a focus event (including remote
    // desktop sessions). Reads never request access or open an input device.
    useEffect(() => {
        if (!enabled || status === 'granted' || dismissed) return;
        const timer = setInterval(() => void refresh(), 1500);
        return () => clearInterval(timer);
    }, [enabled, status, dismissed, refresh]);

    // The banner's Check again: a plain read cannot clear "undetermined".
    const recheck = useCallback(async () => {
        if (!enabled || busy.current) return;
        busy.current = true;
        const ticket = ++version.current;
        setRequesting(true); setError('');
        try {
            const next = await recheckMicrophoneAccess();
            if (!mounted.current || ticket !== version.current) return;
            setStatus(next);
            if (next === 'undetermined') setError('macOS has not confirmed microphone access yet. Use Grant Access, or enable Taurscribe in the Microphone settings panel.');
            if (next === 'error') setError('Could not verify microphone access. Open Settings or check again.');
        } catch {
            if (mounted.current && ticket === version.current) { setStatus('error'); setError('Could not verify microphone access. Open Settings or check again.'); }
        } finally {
            busy.current = false;
            if (mounted.current) setRequesting(false);
        }
    }, [enabled]);

    const request = useCallback(async () => {
        if (!enabled || busy.current) return;
        busy.current = true;
        const ticket = ++version.current;
        setRequesting(true); setError('');
        try {
            const next = await requestMicrophoneAccess();
            if (!mounted.current || ticket !== version.current) return;
            setStatus(next); setDismissed(false);
            if (next === 'undetermined') setError('macOS has not confirmed microphone access. Enable Taurscribe in the Microphone settings panel.');
            if (next === 'error') setError('Could not verify microphone access. Check the Microphone settings panel.');
        } catch {
            if (mounted.current && ticket === version.current) setError('Could not request microphone access. Open Settings or check again.');
        } finally {
            busy.current = false;
            if (mounted.current) setRequesting(false);
        }
    }, [enabled]);

    return { status, requesting, error, dismissed, refresh, recheck, request, dismiss: () => setDismissed(true) };
}
