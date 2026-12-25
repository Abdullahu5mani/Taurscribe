// Another computer asking to pair: the corner toast that appears anywhere in
// the app, so the request isn't missed when Settings › Sync is closed.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { SyncPairRequestCard } = await import("../../../src/settings/SyncPairRequestCard");

const air = { id: "A".repeat(56), name: "Abdullah's MacBook Air", platform: "macos", paired: false, connected: false };
const pc = { id: "W".repeat(56), name: "Windows laptop", platform: "windows", paired: false, connected: false };
const setup = (requests: unknown[]) => ({ available: true, installed: true, running: true, folder: "/Users/me/Taurscribe Sync", paired: [], nearby: [], requests, error: null });

beforeEach(() => {
    backend.reset();
    backend.handlers.set("sync_setup_status", () => setup([]));
});
afterEach(() => cleanup());

// Waits for the listener to be attached before the backend speaks.
const ask = (list: unknown[]) => act(async () => { await new Promise(r => setTimeout(r, 0)); backend.emit("sync-pair-requests", list); });

test("nothing shows until a computer asks to pair", async () => {
    render(<SyncPairRequestCard />);
    await act(async () => {});
    expect(screen.queryByTestId("sync-pair-requests")).toBeNull();
});

test("a request already waiting when the window opens is shown", async () => {
    backend.handlers.set("sync_setup_status", () => setup([air]));
    render(<SyncPairRequestCard />);
    await waitFor(() => expect(screen.getByTestId(`sync-pair-request-${air.id}`).textContent)
        .toContain("Abdullah's MacBook Air wants to sync"));
    expect(screen.getByTestId(`sync-pair-request-${air.id}`).textContent).toContain("with this Mac.");
});

test("Accept pairs with that computer and says so", async () => {
    const calls: unknown[] = [];
    backend.handlers.set("sync_setup_accept", (args: unknown) => { calls.push(args); return setup([]); });
    render(<SyncPairRequestCard />);
    await ask([air, pc]);
    expect(screen.getByTestId(`sync-pair-request-${pc.id}`).textContent).toContain("this Windows computer");
    await act(async () => { fireEvent.click(screen.getByTestId(`sync-pair-accept-${air.id}`)); });
    expect(calls).toEqual([{ id: air.id, name: air.name }]);
    expect(screen.queryByTestId(`sync-pair-request-${air.id}`)).toBeNull();
    // The other request is still waiting, so the "Paired" note waits too.
    expect(screen.getByTestId(`sync-pair-request-${pc.id}`)).toBeTruthy();
    await ask([]);
    expect(screen.getByTestId("sync-pair-done").textContent).toContain("Paired with Abdullah's MacBook Air");
});

test("a failed Accept keeps the request and shows why", async () => {
    backend.handlers.set("sync_setup_accept", () => { throw "Syncing isn't running."; });
    render(<SyncPairRequestCard />);
    await ask([air]);
    await act(async () => { fireEvent.click(screen.getByTestId(`sync-pair-accept-${air.id}`)); });
    expect(screen.getByTestId(`sync-pair-request-${air.id}`).textContent).toContain("Couldn't pair: Syncing isn't running.");
});

test("Later hides the request until that computer asks again", async () => {
    render(<SyncPairRequestCard />);
    await ask([air]);
    fireEvent.click(screen.getByTestId(`sync-pair-later-${air.id}`));
    expect(screen.queryByTestId("sync-pair-requests")).toBeNull();
    // Still asking: stays hidden.
    await ask([air]);
    expect(screen.queryByTestId("sync-pair-requests")).toBeNull();
    // The request went away and came back: it's news again.
    await ask([]);
    await ask([air]);
    expect(screen.getByTestId(`sync-pair-request-${air.id}`)).toBeTruthy();
});

test("accepting from Settings › Sync clears the toast", async () => {
    render(<SyncPairRequestCard />);
    await ask([air]);
    await ask([]);
    expect(screen.queryByTestId("sync-pair-requests")).toBeNull();
});
