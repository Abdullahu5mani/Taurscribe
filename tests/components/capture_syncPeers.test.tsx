// Settings › Sync, one-click syncing: what each paired computer is doing,
// Refresh, Reconnect, and files Syncthing couldn't sync.
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { SyncSetupPanel, peerLine, seenAgo } = await import("../../src/components/settings/SyncSetupPanel");

const now = Date.parse("2026-11-23T20:00:00Z");
const air = { id: "A".repeat(56), name: "MacBook Air", platform: "macos", paired: true, connected: false, state: "unreachable", need_items: 0, last_seen: "2026-11-23T17:00:00Z" };
const pc = { id: "W".repeat(56), name: "Old desktop", platform: "windows", paired: true, connected: false, state: "never", need_items: 0, last_seen: null };
const mini = { id: "M".repeat(56), name: "Mac mini", platform: "macos", paired: true, connected: true, state: "up_to_date", need_items: 0, last_seen: "2026-11-23T19:59:30Z" };
const setup = (over: Record<string, unknown> = {}) => ({ available: true, installed: true, running: true, folder: "/Users/me/Taurscribe Sync",
    paired: [air, pc, mini], nearby: [], requests: [], error: null, folder_state: "idle", receiving: 0, folder_errors: [], ...over });
let current: any;
beforeEach(() => {
    backend.reset();
    current = setup();
    backend.handlers.set("sync_setup_status", () => current);
});
afterEach(() => cleanup());
const show = () => render(<SyncSetupPanel syncOn onEnabled={() => {}} onChooseFolder={() => {}} />);
const stateOf = (p: { id: string }) => screen.getByTestId(`sync-paired-state-${p.id}`).textContent;

test("each paired computer says what it is doing, in words", () => {
    expect(peerLine(air, now)).toEqual({ text: "can’t reach it · last seen 3 h ago", tone: "off", reconnect: true });
    expect(peerLine(pc, now).text).toBe("hasn’t connected yet · open Taurscribe on it and accept");
    expect(peerLine(mini, now)).toEqual({ text: "up to date", tone: "ok", reconnect: false });
    expect(peerLine({ ...mini, state: "sending", need_items: 1 }, now).text).toBe("sending 1 item");
    expect(peerLine({ ...mini, state: "waiting" }, now).text).toBe("connected · waiting for it to accept");
    // Without a state (an older backend) it falls back to connected or not.
    expect(peerLine({ ...air, state: undefined }, now).text).toBe("not connected right now");
    expect(seenAgo("2026-11-21T20:00:00Z", now)).toBe("2 days ago");
    expect(seenAgo("2026-11-22T20:00:00Z", now)).toBe("yesterday");
    expect(seenAgo("2026-11-23T19:59:30Z", now)).toBe("a moment ago");
});

test("Reconnect shows up only for computers that aren't connected", async () => {
    show();
    await waitFor(() => expect(stateOf(mini)).toBe("Mac · up to date"));
    expect(stateOf(air)).toContain("Mac · can’t reach it · last seen");
    expect(screen.getByTestId(`sync-reconnect-${air.id}`)).toBeTruthy();
    expect(screen.getByTestId(`sync-reconnect-${pc.id}`)).toBeTruthy();
    expect(screen.queryByTestId(`sync-reconnect-${mini.id}`)).toBeNull();
});

test("Reconnect that reaches the computer updates its row", async () => {
    const calls: unknown[] = [];
    backend.handlers.set("sync_setup_reconnect", (args: unknown) => {
        calls.push(args);
        current = setup({ paired: [{ ...air, connected: true, state: "sending", need_items: 3 }, pc, mini] });
        return current;
    });
    show();
    await waitFor(() => expect(screen.getByTestId(`sync-reconnect-${air.id}`)).toBeTruthy());
    await act(async () => { fireEvent.click(screen.getByTestId(`sync-reconnect-${air.id}`)); });
    expect(calls).toEqual([{ id: air.id }]);
    await waitFor(() => expect(stateOf(air)).toBe("Mac · sending 3 items"));
    expect(screen.queryByTestId(`sync-reconnect-${air.id}`)).toBeNull();
});

test("Reconnect that can't reach it says so under that computer", async () => {
    backend.handlers.set("sync_setup_reconnect", () => { throw "Couldn't reach Old desktop. Check that it's turned on, online, and has Taurscribe open."; });
    show();
    await waitFor(() => expect(screen.getByTestId(`sync-reconnect-${pc.id}`)).toBeTruthy());
    await act(async () => { fireEvent.click(screen.getByTestId(`sync-reconnect-${pc.id}`)); });
    await waitFor(() => expect(screen.getByTestId(`sync-paired-error-${pc.id}`).textContent).toContain("Couldn't reach Old desktop"));
    expect(screen.queryByTestId(`sync-paired-error-${air.id}`)).toBeNull();
});

test("Refresh says which computers it still couldn't reach", async () => {
    let refreshed = 0;
    backend.handlers.set("sync_setup_refresh", () => { refreshed++; return current; });
    show();
    await waitFor(() => expect(screen.getByTestId("sync-refresh")).toBeTruthy());
    await act(async () => { fireEvent.click(screen.getByTestId("sync-refresh")); });
    expect(refreshed).toBe(1);
    await waitFor(() => expect(screen.getByTestId("sync-refresh-result").textContent).toBe("Couldn’t reach 2 computers."));
    current = setup({ paired: [mini] });
    await act(async () => { fireEvent.click(screen.getByTestId("sync-refresh")); });
    await waitFor(() => expect(screen.getByTestId("sync-refresh-result").textContent).toBe("All computers are connected."));
});

test("a failed Refresh shows the error", async () => {
    backend.handlers.set("sync_setup_refresh", () => { throw "Syncing isn't running."; });
    show();
    await waitFor(() => expect(screen.getByTestId("sync-refresh")).toBeTruthy());
    await act(async () => { fireEvent.click(screen.getByTestId("sync-refresh")); });
    await waitFor(() => expect(screen.getByTestId("sync-setup-error").textContent).toBe("Syncing isn't running."));
});

test("files Syncthing couldn't sync are counted, and listed on request", async () => {
    current = setup({ folder_errors: ["meetings/m1/audio.ogg: permission denied", "disk full"] });
    show();
    await waitFor(() => expect(screen.getByTestId("sync-folder-errors-toggle").textContent).toBe("Couldn’t sync 2 files"));
    fireEvent.click(screen.getByTestId("sync-folder-errors-toggle"));
    expect(screen.getByTestId("sync-folder-errors").textContent).toContain("meetings/m1/audio.ogg: permission denied");
});

test("items still arriving show as Receiving", async () => {
    current = setup({ receiving: 5, folder_state: "syncing" });
    show();
    await waitFor(() => expect(screen.getByTestId("sync-folder-activity").textContent).toContain("Receiving 5 items…"));
});
