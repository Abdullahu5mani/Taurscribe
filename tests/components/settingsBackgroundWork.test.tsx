// Work that goes on after its screen is left (a backup or restore, a folder
// move, setting up syncing): what the screen shows when it is back, and what
// replacing from a backup warns about.
import "./dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({
    ...realDialog,
    open: async (options?: { directory?: boolean }) => options?.directory ? "/Volumes/Big/models" : "/Volumes/Big/old.taurscribe",
    save: async () => "/Volumes/Big/mine.taurscribe",
}));
const { render, fireEvent, screen, cleanup, waitFor, act } = await import("@testing-library/react");
const { StorageTab } = await import("../../src/components/settings/StorageTab");
const { SyncSetupPanel } = await import("../../src/components/settings/SyncSetupPanel");
const { StepSetup } = await import("../../src/components/setup/StepSetup");
const { computeModelRecommendation } = await import("../../src/modelRecommendations");

const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });
const deferred = () => {
    let resolve!: (value: unknown) => void, reject!: (error: unknown) => void;
    const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
    promise.catch(() => {});
    return { promise, resolve, reject };
};
const area = (name: string, path: string) => ({
    area: name, path, default_path: path, is_custom: false, is_other_drive: false, is_removable: false,
    available: true, used_bytes: 10_000_000_000, free_bytes: 50_000_000_000, drive_name: null,
});
const manifest = {
    created_at: "2026-12-01T10:00:00Z", device_name: "Old Mac", platform: "macos", app_version: "1",
    includes_audio: false, includes_voices: true, includes_settings: true,
    meetings: 4, dictations: 9, speakers: 2, audio_files: 0, audio_bytes: 0, audio_missing: 0,
};
let models: ReturnType<typeof area>;
let pending: ReturnType<typeof deferred>[] = [];
const hold = () => { const d = deferred(); pending.push(d); return d.promise; };
const last = () => pending.at(-1)!;

beforeEach(() => {
    backend.reset();
    pending = [];
    models = area("models", "/Users/a/models");
    backend.handlers.set("get_storage_locations", () => [models, area("recordings", "/Users/a/meetings")]);
    backend.handlers.set("measure_storage_speed", () => ({ path: "/x", write_mb_s: 900, read_mb_s: 900 }));
    backend.handlers.set("set_storage_location", hold);
    backend.handlers.set("backup_estimate", () => ({ meetings: 1, dictations: 1, speakers: 2, audio_files: 0, audio_bytes: 0, data_bytes: 1 }));
    backend.handlers.set("backup_create", hold);
});
// Nothing is left running for the next test.
afterEach(async () => {
    await act(async () => { for (const d of pending) d.resolve(manifest); await new Promise((r) => setTimeout(r, 20)); });
    cleanup();
    await settle();
});

const button = (id: string) => screen.getByTestId(id) as HTMLButtonElement;
const gone = (id: string) => screen.queryByTestId(id) === null;
const openTab = async () => {
    const view = render(<StorageTab />);
    await waitFor(() => screen.getByTestId("backup-create"));
    await settle();
    return view;
};

test("a backup still running when the tab is opened again keeps a second one from starting", async () => {
    const first = await openTab();
    fireEvent.click(button("backup-create"));
    await settle();
    first.unmount();
    await openTab();
    expect(button("backup-create").disabled).toBe(true);
    fireEvent.click(button("backup-create"));
    await settle();
    expect(backend.called("backup_create")).toHaveLength(1);
    await act(async () => last().resolve(manifest));
    await settle();
    expect(screen.getByTestId("backup-done").textContent).toContain("mine.taurscribe");
    expect(button("backup-create").disabled).toBe(false);
});

test("a backup that fails while the tab is closed says why when it is opened again, once", async () => {
    const first = await openTab();
    fireEvent.click(button("backup-create"));
    await settle();
    first.unmount();
    await act(async () => last().reject("No space left on device (os error 28)"));
    await settle();
    const second = await openTab();
    expect(screen.getByTestId("backup-error").textContent).toContain("No space left");
    // Read now, so it is not still there the time after.
    second.unmount();
    await settle();
    await openTab();
    expect(gone("backup-error")).toBe(true);
});

const startMove = async () => {
    const view = await openTab();
    fireEvent.click(button("storage-change-models"));
    await settle();
    fireEvent.click(button("storage-move-models"));
    await settle();
    return view;
};
const progress = (done: number) => act(async () => backend.emit("storage-move-progress", { area: "models", done_bytes: done, total_bytes: 10_000_000_000 }));

test("a folder move still running when the tab is opened again shows its progress and its end", async () => {
    const first = await startMove();
    first.unmount();
    await openTab();
    await progress(6_000_000_000);
    expect(screen.getByTestId("storage-progress-models").getAttribute("aria-valuenow")).toBe("6000000000");
    expect(button("storage-change-models").disabled).toBe(true);
    await act(async () => { models = area("models", "/Volumes/Big/models"); last().resolve(models); });
    await settle();
    expect(gone("storage-progress-models")).toBe(true);
    expect(button("storage-change-models").disabled).toBe(false);
    expect(screen.getByTestId("storage-card-models").textContent).toContain("/Volumes/Big/models");
});

test("a folder move that fails while the tab is closed says why when it is opened again", async () => {
    const first = await startMove();
    first.unmount();
    await act(async () => last().reject("Write failed: No space left on device"));
    await settle();
    await openTab();
    expect(screen.getByTestId("storage-error-models").textContent).toContain("No space left");
    expect(gone("storage-progress-models")).toBe(true);
    // Choosing again starts clean.
    fireEvent.click(button("storage-change-models"));
    await settle();
    expect(gone("storage-error-models")).toBe(true);
});

const chooseReplace = async (includesVoices: boolean) => {
    backend.handlers.set("backup_inspect", () => ({ ...manifest, includes_voices: includesVoices, speakers: includesVoices ? 2 : 0 }));
    await openTab();
    fireEvent.click(button("backup-choose"));
    await waitFor(() => screen.getByTestId("backup-restore-replace"));
    fireEvent.click(button("backup-restore-replace"));
};

test("replacing from a backup without speaker profiles says the ones here are removed", async () => {
    await chooseReplace(false);
    expect(screen.getByTestId("backup-replace-warning").textContent)
        .toContain("The backup has no speaker profiles, so the ones on this computer are removed.");
    expect(screen.getByTestId("backup-restore-contents").textContent).toContain("without speaker profiles");
});

test("replacing from a backup with speaker profiles has no such warning", async () => {
    await chooseReplace(true);
    expect(screen.getByTestId("backup-replace-warning").textContent).not.toContain("speaker profiles");
    expect(screen.getByTestId("backup-restore-contents").textContent).not.toContain("without speaker profiles");
});

test("a restore still running when the tab is opened again keeps a backup from starting", async () => {
    backend.handlers.set("backup_inspect", () => manifest);
    backend.handlers.set("backup_restore", hold);
    const first = await openTab();
    fireEvent.click(button("backup-choose"));
    await waitFor(() => screen.getByTestId("backup-restore-add"));
    fireEvent.click(button("backup-restore-add"));
    await settle();
    first.unmount();
    await openTab();
    expect(button("backup-create").disabled).toBe(true);
    expect(button("backup-choose").disabled).toBe(true);
    expect(button("backup-restore-add").textContent).toContain("Adding");
    await act(async () => last().resolve({ meetings_added: 3, meetings_skipped: 0, dictations_added: 0, dictations_skipped: 0, speakers_added: 0, files_copied: 0, safety_backup: null, restart: false }));
    await settle();
    expect(screen.getByTestId("backup-done").textContent).toBe("Added 3 meetings.");
    expect(gone("backup-restore")).toBe(true);
    expect(button("backup-create").disabled).toBe(false);
});

const noop = () => {};
const setupStep = () => render(<StepSetup sysInfo={null} gpuReport={null} isMac={false}
    recommendation={computeModelRecommendation({ sysInfo: null, isAppleSilicon: false, useCase: "quick_notes" })}
    primary={{ id: "m", label: "M" }} keepCurrent={false} setKeepCurrent={noop} meetings={false}
    model={() => undefined} downloaded={() => false} download={noop} downloadProgress={{}} onNext={noop} onBack={noop} />);

test("setup: a models folder move still running when the step is shown again stays shown, and its failure is told", async () => {
    const first = setupStep();
    await settle();
    fireEvent.click(button("wizard-storage-change-btn"));
    await settle();
    first.unmount();
    setupStep();
    await settle();
    expect(button("wizard-storage-change-btn").disabled).toBe(true);
    await act(async () => last().reject("No space left on device"));
    await settle();
    expect(screen.getByTestId("wizard-storage").textContent).toContain("No space left");
    expect(button("wizard-storage-change-btn").disabled).toBe(false);
});

test("setting up syncing still running when the panel is shown again can't be started twice, and its failure is told", async () => {
    backend.handlers.set("sync_setup_status", () => ({ available: true, installed: false, running: false, folder: "/Users/a/Taurscribe Sync", paired: [], nearby: [], requests: [], error: null }));
    backend.handlers.set("sync_setup_enable", hold);
    const panel = async () => {
        const view = render(<SyncSetupPanel syncOn={false} onEnabled={noop} onChooseFolder={noop} />);
        await waitFor(() => screen.getByTestId("sync-setup-enable"));
        return view;
    };
    const first = await panel();
    fireEvent.click(button("sync-setup-enable"));
    await settle();
    first.unmount();
    await panel();
    expect(button("sync-setup-enable").disabled).toBe(true);
    await act(async () => last().reject("Couldn't download Syncthing."));
    await settle();
    expect(screen.getByTestId("sync-setup-error").textContent).toContain("Couldn't download Syncthing");
    expect(button("sync-setup-enable").disabled).toBe(false);
});
