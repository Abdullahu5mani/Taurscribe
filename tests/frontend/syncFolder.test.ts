import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";

const off = { folder: null, include_audio: true, running: false, last_sync: null, last_error: null, last_report: null, device: "Work Mac",
    device_id: "d-mac", devices: [{ id: "d-mac", name: "Work Mac", platform: "macos" }, { id: "d-win", name: "WIN-SK4CHL0VTH7", platform: "windows" }] };
let current: any = off;
let calls: { cmd: string; args: any }[] = [];
let failSet: string | null = null;
let failSync: string | null = null;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args: any) => {
    calls.push({ cmd, args });
    if (cmd === "get_meeting_sync") return current;
    if (cmd === "set_meeting_sync") {
        if (failSet) throw failSet;
        current = { ...current, folder: args.folder, include_audio: args.includeAudio };
        return current;
    }
    if (cmd === "sync_setup_disable") return null;
    if (cmd === "rename_sync_device") {
        current = { ...current, devices: current.devices.map((d: any) => d.id === args.id ? { ...d, name: args.name } : d) };
        return current;
    }
    if (cmd === "sync_meetings_now") {
        if (failSync) throw failSync;
        current = { ...current, last_sync: new Date().toISOString(), last_report: { exported: 1, imported: 2, updated: 0, removed: 0, conflicts: 1, problems: ["broken: couldn't read meeting.json"] } };
        return current;
    }
    throw new Error(cmd);
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async () => () => {} }));
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => "/Users/me/Sync/Taurscribe" }));
const { SyncFolderCard, reportLine, syncedAgo } = await import("../../src/components/settings/SyncFolderCard");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (view: any, id: string) => nodes(view.handle.current).find(n => n.props?.["data-testid"] === id);
const text = (node: any): string => typeof node === "string" ? node : Array.isArray(node) ? node.map(text).join("") : node?.props ? text(node.props.children) : "";
beforeEach(() => { current = off; calls = []; failSet = null; failSync = null; });
/** "Use a folder I already sync…" lives in the setup panel; the card hands it `choose`. */
const chooseFolder = (view: any) => nodes(view.handle.current).find((n: any) => typeof n.type === "function" && n.props?.onChooseFolder).props.onChooseFolder();

test("choosing a folder turns sync on with recordings included", async () => {
    const view = renderHook(() => SyncFolderCard()); await view.settle();
    expect(text(by(view, "sync-state"))).toBe("Off");
    chooseFolder(view); await view.settle();
    expect(calls.find(c => c.cmd === "set_meeting_sync")?.args).toEqual({ folder: "/Users/me/Sync/Taurscribe", includeAudio: true });
    expect(text(by(view, "sync-state"))).toBe("Waiting to sync");
    expect(by(view, "sync-now")).toBeTruthy();
    view.unmount();
});

test("sync now reports what changed and lists skipped items on request", async () => {
    current = { ...off, folder: "/Sync" };
    const view = renderHook(() => SyncFolderCard()); await view.settle();
    by(view, "sync-now").props.onClick(); await view.settle();
    expect(text(by(view, "sync-state"))).toBe("Synced just now");
    expect(text(by(view, "sync-report"))).toContain("2 meetings added here · 1 meeting sent · 1 edited on two computers");
    expect(text(by(view, "sync-problems-toggle"))).toBe("1 item in the folder was skipped");
    by(view, "sync-problems-toggle").props.onClick(); await view.settle();
    expect(text(by(view, "sync-problems"))).toContain("broken: couldn't read meeting.json");
    view.unmount();
});

test("a failed sync now shows the error and unlocks Sync now", async () => {
    current = { ...off, folder: "/Sync" };
    failSync = "sync daemon unavailable";
    const view = renderHook(() => SyncFolderCard()); await view.settle();
    by(view, "sync-now").props.onClick(); await view.settle();
    expect(text(by(view, "sync-set-error"))).toContain("sync daemon unavailable");
    expect(text(by(view, "sync-state"))).not.toBe("Syncing…");
    expect(by(view, "sync-now").props.disabled).toBe(false);
    view.unmount();
});

test("recordings can be left out, sync can stop, and a refused folder says why", async () => {
    current = { ...off, folder: "/Sync" };
    const view = renderHook(() => SyncFolderCard()); await view.settle();
    by(view, "sync-include-audio").props.onChange({ target: { checked: false } }); await view.settle();
    expect(calls.at(-1)?.args).toEqual({ folder: "/Sync", includeAudio: false });
    by(view, "sync-stop").props.onClick(); await view.settle();
    expect(calls.find(c => c.cmd === "sync_setup_disable")).toBeTruthy();
    expect(calls.filter(c => c.cmd === "set_meeting_sync").at(-1)?.args).toEqual({ folder: null, includeAudio: false });
    failSet = "Choose a folder outside Taurscribe's own data folder.";
    chooseFolder(view); await view.settle();
    expect(text(by(view, "sync-set-error"))).toContain("outside Taurscribe's own data folder");
    view.unmount();
});

test("a sync error shows instead of the last report", async () => {
    current = { ...off, folder: "/Volumes/USB/Sync", last_error: "The sync folder /Volumes/USB/Sync isn't available." };
    const view = renderHook(() => SyncFolderCard()); await view.settle();
    expect(text(by(view, "sync-state"))).toBe("Can’t sync");
    expect(text(by(view, "sync-error"))).toContain("isn't available");
    view.unmount();
});

test("helpers: time since sync and the report line", () => {
    const now = Date.parse("2026-11-17T12:00:00Z");
    expect(syncedAgo("2026-11-17T11:59:50Z", now)).toBe("just now");
    expect(syncedAgo("2026-11-17T11:56:00Z", now)).toBe("4 min ago");
    expect(syncedAgo("2026-11-17T09:00:00Z", now)).toBe("3 h ago");
    expect(reportLine({ exported: 0, imported: 0, updated: 0, removed: 0, conflicts: 0, problems: [] })).toBeNull();
    expect(reportLine({ exported: 0, imported: 0, updated: 2, removed: 1, conflicts: 0, problems: [] })).toBe("2 updated · 1 removed");
});

test("a computer with an odd name can be renamed", async () => {
    current = { ...off, folder: "/Sync" };
    const view = renderHook(() => SyncFolderCard()); await view.settle();
    expect(text(by(view, "sync-device-d-mac"))).toContain("this computer");
    by(view, "sync-device-rename-d-win").props.onClick(); await view.settle();
    by(view, "sync-device-name").props.onChange({ target: { value: "  " } }); await view.settle();
    nodes(view.handle.current).find((n: any) => n.type === "form").props.onSubmit({ preventDefault() {} }); await view.settle();
    expect(text(by(view, "sync-set-error"))).toContain("Give the computer a name");
    by(view, "sync-device-name").props.onChange({ target: { value: "Windows laptop" } }); await view.settle();
    nodes(view.handle.current).find((n: any) => n.type === "form").props.onSubmit({ preventDefault() {} }); await view.settle();
    expect(calls.at(-1)).toEqual({ cmd: "rename_sync_device", args: { id: "d-win", name: "Windows laptop" } });
    expect(text(by(view, "sync-device-d-win"))).toContain("Windows laptop");
    view.unmount();
});

test("one-click setup: set up, then pair with a computer nearby and accept one asking", async () => {
    const { SyncSetupPanel } = await import("../../src/components/settings/SyncSetupPanel");
    const peerA = "A".repeat(56), peerB = "B".repeat(56);
    let setup: any = { available: true, installed: false, running: false, folder: "/Users/me/Taurscribe Sync", paired: [], nearby: [], requests: [], error: null };
    const setupCalls: any[] = [];
    mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args: any) => {
        setupCalls.push({ cmd, args });
        if (cmd === "sync_setup_status") return setup;
        if (cmd === "sync_setup_enable") {
            setup = { ...setup, installed: true, running: true, nearby: [{ id: peerA, name: "Windows laptop", platform: "windows", paired: false, connected: false }], requests: [{ id: peerB, name: "Mac mini", platform: "macos", paired: false, connected: false }] };
            return setup;
        }
        if (cmd === "sync_setup_pair" || cmd === "sync_setup_accept") {
            const p = [...setup.nearby, ...setup.requests].find((x: any) => x.id === args.id);
            setup = { ...setup, nearby: setup.nearby.filter((x: any) => x.id !== args.id), requests: setup.requests.filter((x: any) => x.id !== args.id), paired: [...setup.paired, { ...p, paired: true, connected: true }] };
            return setup;
        }
        throw new Error(cmd);
    } }));
    let enabled = 0;
    const view = renderHook(() => SyncSetupPanel({ syncOn: false, onEnabled: () => { enabled++; }, onChooseFolder: () => {} }));
    await view.settle();
    expect(text(by(view, "sync-setup"))).toContain("about 15 MB");
    by(view, "sync-setup-enable").props.onClick(); await view.settle();
    expect(enabled).toBe(1);
    expect(text(by(view, `sync-request-${peerB}`))).toContain("Mac mini wants to sync");
    by(view, `sync-pair-${peerA}`).props.onClick(); await view.settle();
    by(view, `sync-accept-${peerB}`).props.onClick(); await view.settle();
    expect(setupCalls.filter(c => c.cmd !== "sync_setup_status").map(c => c.cmd)).toEqual(["sync_setup_enable", "sync_setup_pair", "sync_setup_accept"]);
    expect(text(by(view, `sync-paired-${peerA}`))).toContain("Windows laptop");
    expect(text(by(view, `sync-paired-${peerB}`))).toContain("connected");
    view.unmount();
});
