// Setup's sync step: turning syncing on, pairing, and what it says when it can't.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, act } = await import("@testing-library/react");
const { StepSync } = await import("../../../src/setup/StepSync");

const wait = (ms = 20) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
const off = { available: true, installed: false, running: false, folder: "/Users/me/Taurscribe Sync", paired: [], nearby: [], requests: [], error: null };
const peer = (id: string, name: string, more = {}) => ({ id, name, platform: "windows", paired: false, connected: false, ...more });
let setup: any;
let left = 0;
const open = async () => { render(<StepSync onNext={() => { left++; }} onBack={() => {}} />); await wait(); };
const next = () => screen.getByTestId("wizard-sync-next-btn");

beforeEach(() => {
    backend.reset();
    setup = off; left = 0;
    backend.handlers.set("sync_setup_status", () => setup);
    backend.handlers.set("get_meeting_sync", () => ({ folder: null }));
});
afterEach(() => cleanup());

test("nothing is set up until you ask, and the step can be skipped", async () => {
    await open();
    expect(screen.getByTestId("wizard-sync").textContent).toContain("about 15 MB");
    expect(next().textContent).toBe("Skip for now");
    fireEvent.click(next());
    expect(left).toBe(1);
    expect(backend.called("sync_setup_enable")).toHaveLength(0);
});

test("turned on, it lists the computers nearby and pairs with one", async () => {
    backend.handlers.set("sync_setup_enable", () => (setup = { ...off, installed: true, running: true, nearby: [peer("W", "Laptop")] }));
    backend.handlers.set("sync_setup_pair", () => (setup = { ...setup, nearby: [], paired: [peer("W", "Laptop", { paired: true, connected: true, state: "waiting" })] }));
    await open();
    fireEvent.click(screen.getByTestId("wizard-sync-enable"));
    await wait();
    expect(next().textContent).toBe("Continue");
    fireEvent.click(screen.getByTestId("wizard-sync-pair-W"));
    await wait();
    expect(backend.called("sync_setup_pair").at(-1)?.args).toEqual({ id: "W", name: "Laptop" });
    expect(screen.getByTestId("wizard-sync-peer-W").textContent).toContain("waiting for it to accept");
});

test("a computer that asks is shown once, with Accept", async () => {
    setup = { ...off, running: true, nearby: [peer("W", "Laptop")], requests: [peer("W", "Laptop")] };
    backend.handlers.set("sync_setup_accept", () => setup);
    await open();
    expect(screen.queryByTestId("wizard-sync-pair-W")).toBeNull();
    fireEvent.click(screen.getByTestId("wizard-sync-accept-W"));
    await wait();
    expect(backend.called("sync_setup_accept").at(-1)?.args).toEqual({ id: "W", name: "Laptop" });
});

test("a folder already synced is left alone, and a failure says why", async () => {
    backend.handlers.set("get_meeting_sync", () => ({ folder: "/Users/me/Dropbox/Taurscribe" }));
    await open();
    expect(screen.getByTestId("wizard-sync").textContent).toContain("/Users/me/Dropbox/Taurscribe");
    expect(screen.queryByTestId("wizard-sync-enable")).toBeNull();
    cleanup();
    backend.handlers.set("get_meeting_sync", () => ({ folder: null }));
    backend.handlers.set("sync_setup_enable", () => { throw "Couldn't download Syncthing."; });
    await open();
    fireEvent.click(screen.getByTestId("wizard-sync-enable"));
    await wait();
    expect(screen.getByTestId("wizard-sync-error").textContent).toContain("Couldn't download Syncthing.");
    expect(next().textContent).toBe("Skip for now");
});
