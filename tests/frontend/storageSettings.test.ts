import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";

function deferred<T>() {
    let resolve!: (value: T) => void, reject!: (error: Error) => void;
    const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
    return { promise, resolve, reject };
}
const info = { area: "models", path: "/custom", default_path: "/default", available: true, is_custom: true, used_bytes: 100, free_bytes: 10000 };
let measurements: ReturnType<typeof deferred<any>>[] = [];
let picked = "/picked";
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string) => {
    if (cmd === "get_storage_locations") return [info];
    if (cmd === "set_storage_location") return { ...info, path: picked };
    if (cmd === "measure_storage_speed") {
        const pending = deferred<any>(); measurements.push(pending); return pending.promise;
    }
    throw new Error(cmd);
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async () => () => {} }));
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => picked }));
const { StorageTab } = await import("../../src/components/settings/StorageTab");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (view: any, id: string) => nodes(view.handle.current).find(n => n.props?.["data-testid"] === id);
const speed = { path: "/picked", write_mb_s: 100, read_mb_s: 100 };
async function fixture() {
    const parent = renderHook(() => StorageTab()); await parent.settle();
    const card = nodes(parent.handle.current).find(n => typeof n.type === "function" && n.props?.info);
    const view = renderHook(() => card.type(card.props)); await view.settle();
    return view;
}
beforeEach(() => { measurements = []; picked = "/picked"; });

for (const fails of [false, true]) {
    test(`canceling a folder choice ignores its late ${fails ? "error" : "speed result"}`, async () => {
        const view = await fixture();
        const choosing = by(view, "storage-change-models").props.onClick(); await view.settle();
        expect(by(view, "storage-confirm-models")).toBeDefined();
        by(view, "storage-cancel-models").props.onClick(); await view.settle();
        expect(by(view, "storage-confirm-models")).toBeUndefined();
        if (fails) measurements[0].reject(new Error("stale failure")); else measurements[0].resolve(speed);
        await choosing; await view.settle();
        expect(by(view, "storage-confirm-models")).toBeUndefined();
        expect(by(view, "storage-error-models")).toBeUndefined();
        expect(by(view, "storage-change-models").props.disabled).toBe(false);
    });
}

test("a canceled speed test cannot replace a newer folder selection", async () => {
    const view = await fixture();
    const first = by(view, "storage-change-models").props.onClick(); await view.settle();
    by(view, "storage-cancel-models").props.onClick(); await view.settle();
    picked = "/newer";
    const second = by(view, "storage-change-models").props.onClick(); await view.settle();
    measurements[0].resolve(speed); await first; await view.settle();
    expect(by(view, "storage-change-models").props.disabled).toBe(true);
    measurements[1].resolve({ ...speed, path: "/newer" }); await second; await view.settle();
    const paths = nodes(by(view, "storage-confirm-models")).filter(n => n.type === "code");
    expect(paths[0].props.title).toBe("/newer");
});

test("choosing the default folder supersedes a pending custom-folder measurement", async () => {
    const view = await fixture();
    const choosing = by(view, "storage-change-models").props.onClick(); await view.settle();
    by(view, "storage-reset-models").props.onClick(); await view.settle();
    measurements[0].resolve(speed); await choosing; await view.settle();
    const paths = nodes(by(view, "storage-confirm-models")).filter(n => n.type === "code");
    expect(paths[0].props.title).toBe("/default");
});

test("applying a folder while it is measured cannot reopen confirmation later", async () => {
    const view = await fixture();
    const choosing = by(view, "storage-change-models").props.onClick(); await view.settle();
    await by(view, "storage-use-models").props.onClick(); await view.settle();
    measurements[0].resolve(speed); await choosing; await view.settle();
    expect(by(view, "storage-confirm-models")).toBeUndefined();
});
