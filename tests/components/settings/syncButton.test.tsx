// The header's Sync button, computer colors, sync arrivals, and Settings ›
// Storage's backup card.
import "../dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const dialog = { save: null as string | null, open: null as string | null };
mock.module("@tauri-apps/plugin-dialog", () => ({ save: async () => dialog.save, open: async () => dialog.open }));
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { SyncButton, syncResult } = await import("../../../src/settings/SyncButton");
const { DeviceChip } = await import("../../../src/settings/DeviceChip");
const { resetSyncDevices } = await import("../../../src/settings/syncDevices");
const { autoColor, deviceColor, DEVICE_COLORS } = await import("../../../src/settings/deviceColors");
const { useSyncArrivals } = await import("../../../src/settings/useSyncArrivals");
const { BackupCard, backupSummary, contents, restoreSummary } = await import("../../../src/settings/BackupCard");

const longName = "Abdullah's Windows Desktop With A Long Name (RTX 5070)";
const devices = [
    { id: "d-air", name: "MacBook Air", platform: "macos" },
    { id: "d-mini", name: "Mac mini", platform: "macos", color: "orange" },
    { id: "d-win", name: longName, platform: "windows" },
];
const report = { exported: 1, imported: 2, updated: 1, removed: 0, conflicts: 0, problems: [], dictations_received: 0, dictations_sent: 0 };
const syncStatus = (over: Record<string, unknown> = {}) => ({ folder: "/Users/me/Sync", include_audio: true, running: false, last_sync: null, last_error: null,
    last_report: null, device: "MacBook Air", device_id: "d-air", devices, ...over });
const peer = (name: string, over: Record<string, unknown>) => ({ id: name[0].repeat(56), name, platform: "macos", paired: true, connected: true, state: "up_to_date", need_items: 0, last_seen: new Date().toISOString(), ...over });
const setup = { available: true, installed: true, running: true, folder: "/Users/me/Sync", nearby: [], requests: [], error: null, folder_state: "idle", receiving: 0, folder_errors: [],
    paired: [peer("Mac mini", {}), peer(longName, { connected: false, state: "unreachable", last_seen: new Date(Date.now() - 3 * 3600_000).toISOString() })] };

beforeEach(() => {
    backend.reset();
    resetSyncDevices();
    backend.handlers.set("get_meeting_sync", () => syncStatus());
    backend.handlers.set("sync_setup_status", () => setup);
});
afterEach(() => cleanup());

test("the Sync button shows only while syncing is on", async () => {
    backend.handlers.set("get_meeting_sync", () => syncStatus({ folder: null }));
    render(<SyncButton />);
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(screen.queryByTestId("sync-btn")).toBeNull();
    act(() => backend.emit("meeting-sync-status", syncStatus()));
    await waitFor(() => expect(screen.getByTestId("sync-btn")).toBeTruthy());
});

test("its panel says how each computer is doing, with that computer's color", async () => {
    render(<SyncButton />);
    await waitFor(() => expect(screen.getByTestId("sync-btn")).toBeTruthy());
    fireEvent.click(screen.getByTestId("sync-btn"));
    const mini = await screen.findByTestId(`sync-panel-peer-${"M".repeat(56)}`);
    expect(mini.textContent).toContain("up to date · connected now");
    expect(mini.querySelector(".device-dot")?.getAttribute("style")).toContain("--device-orange");
    const win = screen.getByTestId(`sync-panel-peer-${"A".repeat(56)}`);
    expect(win.textContent).toContain("can’t reach it · last seen 3 h ago");
    expect(screen.getByTestId("sync-panel").textContent).toContain("Not synced yet");
});

test("Sync now calls computers, syncs, and says what came in", async () => {
    backend.handlers.set("sync_setup_refresh", () => setup);
    backend.handlers.set("sync_meetings_now", () => syncStatus({ last_sync: new Date().toISOString(), last_report: report }));
    render(<SyncButton />);
    await waitFor(() => expect(screen.getByTestId("sync-btn")).toBeTruthy());
    fireEvent.click(screen.getByTestId("sync-btn"));
    await screen.findByTestId(`sync-panel-peer-${"M".repeat(56)}`);
    await act(async () => { fireEvent.click(screen.getByTestId("sync-now")); });
    await waitFor(() => expect(screen.getByTestId("sync-now-result").textContent).toBe(`Synced · 2 new, 1 updated, 1 sent · couldn’t reach ${longName}.`));
    expect(backend.called("sync_setup_refresh").length).toBe(1);
    expect(backend.called("sync_meetings_now").length).toBe(1);
});

test("sync results read as a few words", () => {
    expect(syncResult(null)).toBe("Synced.");
    expect(syncResult({ ...report, imported: 0, updated: 0, exported: 0 })).toBe("Everything is up to date.");
    expect(syncResult({ ...report, imported: 0, updated: 0, exported: 0, dictations_received: 3 })).toBe("Synced · 3 new");
});

test("each computer has a steady color until one is picked", () => {
    expect(autoColor("d-win")).toBe(autoColor("d-win"));
    expect(DEVICE_COLORS).toContain(autoColor("anything"));
    expect(deviceColor({ id: "d-win", color: "teal" })).toBe("teal");
    // A color a newer app knows falls back to the automatic one.
    expect(deviceColor({ id: "d-win", color: "chartreuse" })).toBe(autoColor("d-win"));
});

test("a long computer name keeps its color dot and shows in full on hover", async () => {
    render(<DeviceChip origin="d-win" />);
    const chip = await screen.findByTestId("device-chip");
    expect(chip.getAttribute("title")).toBe(`Made on ${longName}`);
    expect(chip.querySelector(".device-dot")?.getAttribute("style")).toContain(`--device-${autoColor("d-win")}`);
    expect(chip.querySelector(".device-chip-name")?.textContent).toBe(longName);
});

function Rows({ items }: { items: { id: number; origin: string | null }[] }) {
    const marks = useSyncArrivals(items, i => i.id, i => i.origin, "meetings");
    return <ul>{items.map(i => <li key={i.id} data-testid={`row-${i.id}`} data-mark={marks.get(i.id) ?? ""} />)}</ul>;
}

test("meetings a sync brings in from another computer are marked new; changed ones updated", async () => {
    const before = [{ id: 1, origin: null }, { id: 2, origin: "d-mini" }];
    const { rerender } = render(<Rows items={before} />);
    await waitFor(() => expect(screen.getByTestId("row-1")).toBeTruthy());
    // The first list is just there.
    expect(screen.getByTestId("row-1").dataset.mark).toBe("");
    act(() => backend.emit("meetings-synced", { changed_ids: [2, 3], removed_ids: [] }));
    rerender(<Rows items={[{ id: 3, origin: "d-mini" }, { id: 4, origin: null }, ...before]} />);
    expect(screen.getByTestId("row-3").dataset.mark).toBe("new");
    expect(screen.getByTestId("row-2").dataset.mark).toBe("updated");
    // Recorded here, or not part of the sync: no mark.
    expect(screen.getByTestId("row-4").dataset.mark).toBe("");
    expect(screen.getByTestId("row-1").dataset.mark).toBe("");
    // The mark lasts through another render.
    rerender(<Rows items={[{ id: 3, origin: "d-mini" }, { id: 4, origin: null }, ...before]} />);
    expect(screen.getByTestId("row-3").dataset.mark).toBe("new");
});

const manifest = { created_at: "2026-11-20T21:14:00Z", device_name: "Mac mini", platform: "macos", app_version: "0.2.0", includes_audio: true, includes_voices: true,
    includes_settings: true, meetings: 96, dictations: 64, speakers: 3, audio_files: 190, audio_bytes: 431e6 };

test("backup and restore wording", () => {
    expect(contents({ meetings: 1, dictations: 2, speakers: 0 })).toBe("1 meeting and 2 dictations");
    expect(contents({ meetings: 3, dictations: 1, speakers: 2 }, "40 MB of recordings")).toBe("3 meetings, 1 dictation, 2 speakers and 40 MB of recordings");
    const r = { meetings_added: 3, meetings_skipped: 93, dictations_added: 5, dictations_skipped: 59, speakers_added: 0, files_copied: 0, safety_backup: null, restart: false };
    expect(restoreSummary(r)).toBe("Added 3 meetings and 5 dictations. 152 items were already here.");
    expect(restoreSummary({ ...r, meetings_added: 0, dictations_added: 0 })).toBe("Everything in this backup is already here.");
});

test("a backup says when recordings were missing from it", () => {
    const complete = "Saved 96 meetings, 64 dictations, 3 speakers and 431 MB of recordings to b.taurscribe.";
    expect(backupSummary(manifest, "b.taurscribe")).toBe(complete);
    expect(backupSummary({ ...manifest, audio_missing: 1 }, "b.taurscribe")).toBe(`${complete} 1 recording wasn’t in the recordings folder, so it isn’t in this backup.`);
    expect(backupSummary({ ...manifest, audio_missing: 4 }, "b.taurscribe")).toContain("4 recordings weren’t in the recordings folder, so they aren’t in this backup.");
});

test("Back up saves to the chosen file with the chosen contents", async () => {
    backend.handlers.set("backup_estimate", () => ({ meetings: 5, dictations: 9, speakers: 4, audio_files: 2, audio_bytes: 470e6, data_bytes: 7e6 }));
    backend.handlers.set("backup_create", (a: any) => ({ ...manifest, includes_audio: a.includeAudio, includes_voices: a.includeVoices, audio_bytes: a.includeAudio ? 470e6 : 0 }));
    dialog.save = "/Users/me/Documents/Taurscribe backup.taurscribe";
    render(<BackupCard />);
    await waitFor(() => expect(screen.getByTestId("backup-estimate").textContent).toBe("Right now: 5 meetings, 9 dictations and 4 speakers."));
    fireEvent.click(screen.getByTestId("backup-include-voices"));
    await act(async () => { fireEvent.click(screen.getByTestId("backup-create")); });
    await waitFor(() => expect(screen.getByTestId("backup-done").textContent).toContain("470 MB of recordings to Taurscribe backup.taurscribe."));
    expect(backend.called("backup_create")[0].args).toEqual({ path: dialog.save, includeAudio: true, includeVoices: false });
});

test("Restore shows what's in the backup, adds by default, and asks before replacing", async () => {
    backend.handlers.set("backup_inspect", () => manifest);
    backend.handlers.set("backup_restore", (a: any) => ({ meetings_added: a.mode === "add" ? 3 : 96, meetings_skipped: 0, dictations_added: 0, dictations_skipped: 0,
        speakers_added: 0, files_copied: 0, safety_backup: null, restart: a.mode === "replace" }));
    dialog.open = "/Users/me/Documents/old.taurscribe";
    render(<BackupCard />);
    await act(async () => { fireEvent.click(screen.getByTestId("backup-choose")); });
    await waitFor(() => expect(screen.getByTestId("backup-restore-contents").textContent).toBe("96 meetings, 64 dictations and 3 speakers, with 431 MB of recordings."));
    fireEvent.click(screen.getByTestId("backup-restore-replace"));
    expect(screen.getByTestId("backup-replace-warning").textContent).toContain("What’s here now is saved first");
    expect(backend.called("backup_restore").length).toBe(0);
    await act(async () => { fireEvent.click(screen.getByTestId("backup-replace-confirm")); });
    await waitFor(() => expect(screen.getByTestId("backup-done").textContent).toBe("Restored. Taurscribe is restarting…"));
    expect(backend.called("backup_restore")[0].args).toEqual({ path: dialog.open, mode: "replace" });
});
