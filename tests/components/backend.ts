// A fake Tauri backend for component tests: an in-memory settings.json store
// (plugin-store), a log of invoke calls, per-command handlers, and events.
// Call `installBackend()` before importing the components under test.
import { mock } from "bun:test";

export type Handler = (args: any) => unknown;
export const backend = {
    settings: {} as Record<string, unknown>,
    calls: [] as { cmd: string; args: any }[],
    handlers: new Map<string, Handler>(),
    listeners: new Map<string, ((event: { payload: unknown }) => void)[]>(),
    reset() {
        this.settings = {};
        this.calls = [];
        this.handlers.clear();
        this.listeners.clear();
    },
    called(cmd: string) {
        return this.calls.filter((c) => c.cmd === cmd);
    },
    emit(event: string, payload: unknown) {
        for (const listener of this.listeners.get(event) ?? []) listener({ payload });
    },
};

const store = {
    get: async (key: string) => backend.settings[key],
    set: async (key: string, value: unknown) => { backend.settings[key] = value; },
    delete: async (key: string) => { delete backend.settings[key]; },
    has: async (key: string) => key in backend.settings,
    entries: async () => Object.entries(backend.settings),
    save: async () => {},
    onKeyChange: async () => () => {},
};

export async function installBackend() {
    const realCore = { ...(await import("@tauri-apps/api/core")) };
    mock.module("@tauri-apps/api/core", () => ({
        ...realCore,
        invoke: async (cmd: string, args?: any) => {
            backend.calls.push({ cmd, args });
            const handler = backend.handlers.get(cmd);
            return handler ? handler(args) : null;
        },
    }));
    const realStore = { ...(await import("@tauri-apps/plugin-store")) };
    mock.module("@tauri-apps/plugin-store", () => ({ ...realStore, Store: { load: async () => store }, load: async () => store }));
    const realEvent = { ...(await import("@tauri-apps/api/event")) };
    mock.module("@tauri-apps/api/event", () => ({
        ...realEvent,
        listen: async (name: string, callback: (event: { payload: unknown }) => void) => {
            backend.listeners.set(name, [...(backend.listeners.get(name) ?? []), callback]);
            return () => backend.listeners.set(name, (backend.listeners.get(name) ?? []).filter((c) => c !== callback));
        },
        emit: async () => {},
    }));
}
