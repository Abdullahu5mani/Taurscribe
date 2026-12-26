// Settings › Storage › Sync across computers in a real DOM: the status chip as
// the backend reports progress, and computer names reaching the rest of the app.
import "../dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => "/Users/me/Dropbox/Taurscribe" }));
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { SyncFolderCard } = await import("../../../src/settings/SyncFolderCard");
const { useSyncDevices, originOf, resetSyncDevices } = await import("../../../src/settings/syncDevices");

const devices = [{ id: "d-mac", name: "Work Mac", platform: "macos" }, { id: "d-win", name: "WIN-SK4CHL0VTH7", platform: "windows" }];
const on = { folder: "/Users/me/Taurscribe Sync", include_audio: false, running: false, last_sync: null, last_error: null, last_report: null, device: "Work Mac", device_id: "d-mac", devices };
let status: any;
beforeEach(() => {
    backend.reset();
    resetSyncDevices();
    status = on;
    backend.handlers.set("get_meeting_sync", () => status);
    backend.handlers.set("sync_setup_status", () => ({ available: false, installed: false, running: false, folder: null, paired: [], nearby: [], requests: [], error: null }));
});
afterEach(() => { cleanup(); resetSyncDevices(); });

const chip = () => screen.getByTestId("sync-state").textContent;
const push = (next: any) => act(async () => { status = next; backend.emit("meeting-sync-status", next); });

test("the chip follows the backend: waiting, syncing, synced, then a failure", async () => {
    render(<SyncFolderCard />);
    await waitFor(() => expect(chip()).toBe("Waiting to sync"));
    expect(screen.getByTestId("sync-state").className).not.toContain("storage-chip");
    expect((screen.getByTestId("sync-include-audio") as HTMLInputElement).checked).toBe(false);
    await push({ ...on, running: true });
    expect(chip()).toBe("Syncing…");
    expect((screen.getByTestId("sync-now") as HTMLButtonElement).disabled).toBe(true);
    await push({ ...on, last_sync: new Date(Date.now() - 4 * 60_000).toISOString(),
        last_report: { exported: 0, imported: 0, updated: 0, removed: 0, conflicts: 0, problems: [], dictations_received: 3, dictations_removed: 1 } });
    expect(chip()).toBe("Synced 4 min ago");
    expect(screen.getByTestId("sync-report").textContent).toBe("Last sync: 3 dictations received · 1 removed.");
    await push({ ...on, last_sync: status.last_sync, last_error: "The sync folder isn't available." });
    expect(chip()).toBe("Can’t sync");
    // Only a problem is a pill; the normal states before it were plain text.
    expect(screen.getByTestId("sync-state").className).toContain("storage-chip--error");
    expect(screen.queryByTestId("sync-report")).toBeNull();
    expect(screen.getByTestId("sync-error").textContent).toContain("isn't available");
});

test("Sync now shows Syncing… until the pass finishes", async () => {
    let finish!: (s: any) => void;
    backend.handlers.set("sync_meetings_now", () => new Promise((resolve) => { finish = resolve; }));
    render(<SyncFolderCard />);
    await waitFor(() => expect(chip()).toBe("Waiting to sync"));
    fireEvent.click(screen.getByTestId("sync-now"));
    await waitFor(() => expect(chip()).toBe("Syncing…"));
    await act(async () => { finish({ ...on, last_sync: new Date().toISOString() }); });
    expect(chip()).toBe("Synced just now");
});

test("a computer renamed in the card is renamed wherever items say which computer made them", async () => {
    backend.handlers.set("rename_sync_device", ({ id, name }: { id: string; name: string }) => {
        status = { ...status, devices: status.devices.map((d: any) => d.id === id ? { ...d, name } : d) };
        return status;
    });
    function Origin({ from }: { from: string | null }) {
        const s = useSyncDevices();
        const o = originOf(from, s);
        return <span data-testid={`origin-${from ?? "here"}`}>{o ? `${o.name}${o.here ? " (here)" : ""}` : "none"}</span>;
    }
    render(<><SyncFolderCard /><Origin from="d-win" /><Origin from={null} /></>);
    await waitFor(() => expect(screen.getByTestId("origin-d-win").textContent).toBe("WIN-SK4CHL0VTH7"));
    expect(screen.getByTestId("origin-here").textContent).toBe("Work Mac (here)");
    fireEvent.click(screen.getByTestId("sync-device-rename-d-win"));
    fireEvent.change(screen.getByTestId("sync-device-name"), { target: { value: "Windows laptop" } });
    fireEvent.click(screen.getByTestId("sync-device-save"));
    await waitFor(() => expect(screen.getByTestId("origin-d-win").textContent).toBe("Windows laptop"));
    // Stopping sync: nothing is labelled any more.
    backend.handlers.set("set_meeting_sync", ({ folder }: { folder: string | null }) => (status = { ...status, folder }));
    fireEvent.click(screen.getByTestId("sync-stop"));
    await waitFor(() => expect(screen.getByTestId("origin-d-win").textContent).toBe("none"));
    expect(chip()).toBe("Off");
    expect(backend.called("sync_setup_disable")).toHaveLength(1);
});

const oneClick = { available: true, installed: true, running: true, folder: "/Users/me/Taurscribe Sync", paired: [], nearby: [], requests: [], error: null };
const changeFolder = async () => {
    render(<SyncFolderCard />);
    await waitFor(() => expect(chip()).toBe("Waiting to sync"));
    await act(async () => { fireEvent.click(screen.getByTestId("sync-change")); await new Promise((r) => setTimeout(r, 30)); });
};

test("a folder that sync refuses leaves one-click syncing on", async () => {
    backend.handlers.set("sync_setup_status", () => oneClick);
    backend.handlers.set("set_meeting_sync", () => { throw "Choose a folder outside Taurscribe's own data folder."; });
    await changeFolder();
    expect(screen.getByTestId("sync-set-error").textContent).toContain("outside Taurscribe's own data folder");
    expect(backend.called("sync_setup_disable")).toHaveLength(0);
});

test("a folder that sync accepts turns one-click syncing off", async () => {
    backend.handlers.set("sync_setup_status", () => oneClick);
    backend.handlers.set("sync_setup_disable", () => ({ ...oneClick, running: false }));
    backend.handlers.set("set_meeting_sync", ({ folder }: { folder: string }) => (status = { ...status, folder }));
    await changeFolder();
    const order = backend.calls.map((c) => c.cmd).filter((c) => c === "set_meeting_sync" || c === "sync_setup_disable");
    expect(order).toEqual(["set_meeting_sync", "sync_setup_disable"]);
});
