import { afterEach, beforeEach, expect, mock, test, jest } from 'bun:test';
import { renderHook } from '../hookHarness';
let status = 'undetermined';
let read: () => unknown;
let request: () => unknown;
const calls: string[] = [];
const core = { ...(await import('@tauri-apps/api/core')) };
mock.module('@tauri-apps/api/core', () => ({ ...core, invoke: async (cmd: string) => {
    calls.push(cmd);
    if (cmd === 'check_microphone_permission') return read();
    if (cmd === 'request_microphone_permission') return request();
    if (cmd === 'open_microphone_settings') return null;
    throw new Error('Unexpected command '+cmd);
} }));
const { useMicrophonePermission } = await import('../../../src/dictation/useMicrophonePermission');
const { requestMicrophoneAccess } = await import('../../../src/shared/microphonePermission');
const originalWindow = Object.getOwnPropertyDescriptor(globalThis,'window');
const originalDocument = Object.getOwnPropertyDescriptor(globalThis,'document');
const events = new Map<string, Set<() => void>>();
const eventTarget = {
    addEventListener: (name: string, fn: () => void) => { if (!events.has(name)) events.set(name,new Set()); events.get(name)!.add(fn); },
    removeEventListener: (name: string, fn: () => void) => { events.get(name)?.delete(fn); },
};
const fire = (name: string) => { for (const fn of events.get(name) ?? []) fn(); };
const deferred = () => { let resolve!: (v: string) => void; const promise = new Promise<string>(r => resolve=r); return {promise,resolve}; };
beforeEach(() => {
    calls.length=0;events.clear();status='undetermined';read=()=>status;request=()=>{status='granted';return status;};
    Object.defineProperty(globalThis,'window',{configurable:true,value:eventTarget});
    Object.defineProperty(globalThis,'document',{configurable:true,value:{...eventTarget,visibilityState:'visible'}});
});
afterEach(() => {
    for (const unmount of [...((globalThis as any).__hookHarnessMounted ?? [])] as (()=>void)[]) unmount();
    for (const [key,previous] of [['window',originalWindow],['document',originalDocument]] as const) {
        if(previous)Object.defineProperty(globalThis,key,previous);else delete (globalThis as any)[key];
    }
});

test('a grant made outside the app clears a stale banner without another prompt',async()=>{
    const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    status='granted';await h.handle.current.request();await h.settle();
    expect(h.handle.current.status).toBe('granted');
    expect(calls).not.toContain('request_microphone_permission');
    expect(calls).not.toContain('open_microphone_settings');
});
test('an undecided permission requests native consent and immediately displays its grant',async()=>{
    const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    await h.handle.current.request();await h.settle();
    expect(h.handle.current.status).toBe('granted');expect(h.handle.current.requesting).toBe(false);
    expect(calls.filter(c=>c==='request_microphone_permission')).toHaveLength(1);
    expect(calls).not.toContain('open_microphone_settings');
});
test.each(['denied','restricted'])('%s access opens Settings instead of requesting another consent dialog',async value=>{
    status=value;expect(await requestMicrophoneAccess()).toBe(value);
    expect(calls).toContain('open_microphone_settings');expect(calls).not.toContain('request_microphone_permission');
});
test('a consent request that produces no decision has a functional Settings fallback',async()=>{
    request=()=> 'undetermined';const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    await h.handle.current.request();await h.settle();
    expect(calls).toContain('open_microphone_settings');expect(h.handle.current.status).toBe('undetermined');
    expect(h.handle.current.error).toContain('macOS has not confirmed');expect(h.handle.current.requesting).toBe(false);
});
test('an older status read cannot restore a missing-permission banner after a grant',async()=>{
    const old=deferred();let reads=0;read=()=>++reads===1?old.promise:'granted';
    const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    await h.handle.current.request();await h.settle();old.resolve('undetermined');await h.settle();
    expect(h.handle.current.status).toBe('granted');
});
test('duplicate grant clicks make only one native consent request',async()=>{
    const pending=deferred();request=()=>pending.promise;const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    const first=h.handle.current.request();await h.settle();await h.handle.current.request();
    status='granted';pending.resolve('granted');await first;await h.settle();
    expect(calls.filter(c=>c==='request_microphone_permission')).toHaveLength(1);expect(h.handle.current.requesting).toBe(false);
});
test('returning from System Settings refreshes the grant',async()=>{
    const h=renderHook(()=>useMicrophonePermission(true));await h.settle();status='granted';fire('focus');await h.settle();
    expect(h.handle.current.status).toBe('granted');
});
test('an external grant is discovered without a focus event',async()=>{
    jest.useFakeTimers();
    try{
        const h=renderHook(()=>useMicrophonePermission(true));await h.settle();status='granted';
        jest.advanceTimersByTime(1550);await h.settle();expect(h.handle.current.status).toBe('granted');
    }finally{jest.useRealTimers();}
});
test('native failures remain errors and release the request button for retry',async()=>{
    const h=renderHook(()=>useMicrophonePermission(true));await h.settle();request=()=>{throw new Error('Native request failed');};
    await h.handle.current.request();await h.settle();expect(h.handle.current.requesting).toBe(false);expect(h.handle.current.error).toContain('Could not request');
    read=()=> 'unexpected';await h.handle.current.refresh();await h.settle();expect(h.handle.current.status).toBe('error');
});
test('disabling the Mac check invalidates an in-flight status read',async()=>{
    let enabled=true;const old=deferred();read=()=>old.promise;const h=renderHook(()=>useMicrophonePermission(enabled));await h.settle();
    enabled=false;h.rerender();old.resolve('denied');await h.settle();expect(h.handle.current.status).toBeNull();
});
test('Check again after an update asks macOS, which restores an earlier grant without Settings',async()=>{
    const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    expect(h.handle.current.status).toBe('undetermined');
    await h.handle.current.recheck();await h.settle();
    expect(h.handle.current.status).toBe('granted');expect(h.handle.current.error).toBe('');
    expect(calls.filter(c=>c==='request_microphone_permission')).toHaveLength(1);
    expect(calls).not.toContain('open_microphone_settings');
});
test('Check again never re-prompts or opens Settings for a decided permission',async()=>{
    status='denied';const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    await h.handle.current.recheck();await h.settle();
    expect(h.handle.current.status).toBe('denied');
    expect(calls).not.toContain('request_microphone_permission');expect(calls).not.toContain('open_microphone_settings');
});
test('Check again explains a request that macOS leaves undecided',async()=>{
    request=()=> 'undetermined';const h=renderHook(()=>useMicrophonePermission(true));await h.settle();
    await h.handle.current.recheck();await h.settle();
    expect(h.handle.current.status).toBe('undetermined');expect(h.handle.current.error).toContain('Grant Access');
    expect(h.handle.current.requesting).toBe(false);expect(calls).not.toContain('open_microphone_settings');
});
