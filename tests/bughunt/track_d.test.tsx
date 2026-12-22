// Track D bughunt tests: capabilities contract (D-01), UpdatesCard double-click guard (D-05),
// and newly discovered updater UI state races (D-N1, D-N2).
// Each test asserts the CORRECT expected behavior and therefore FAILS while the bug is present.
import "../components/dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { readFileSync } from "fs";
import { join } from "path";
import { backend, installBackend } from "../components/backend";

await installBackend();
const { render, fireEvent, screen, cleanup, act } = await import("@testing-library/react");
const { UpdateBanner } = await import("../../src/components/UpdateBanner");
const { UpdatesCard } = await import("../../src/components/settings/UpdatesCard");
const { EVENTS } = await import("../../src/events");

const ROOT = join(import.meta.dir, "../..");

beforeEach(() => {
    backend.reset();
    backend.handlers.set("get_update_status", () => ({ state: "idle" }));
    backend.handlers.set("install_update", () => {});
    backend.handlers.set("check_for_update", () => ({ state: "up_to_date", checked_at: 0 }));
});
afterEach(cleanup);

const flush = () => act(async () => { await new Promise((r) => setTimeout(r, 0)); });

test("D-01: capabilities/default.json scopes main permissions to 'main' only (not 'overlay')", () => {
    const cap = JSON.parse(readFileSync(join(ROOT, "src-tauri/capabilities/default.json"), "utf8")) as {
        windows?: string[];
        permissions?: string[];
    };
    expect(cap.windows).toEqual(["main"]);
});

test("D-05: UpdatesCard disables 'Restart now' while install_update is in flight and blocks double-click", async () => {
    let resolveInstall!: () => void;
    backend.handlers.set("get_update_status", () => ({
        state: "ready",
        version: "0.2.1",
        notes: null,
        installed: false,
    }));
    backend.handlers.set(
        "install_update",
        () => new Promise<void>((resolve) => { resolveInstall = resolve; }),
    );

    render(<UpdatesCard />);
    await flush();

    const btn = screen.getByTestId("update-install-btn") as HTMLButtonElement;
    expect(btn.disabled).toBe(false);

    try {
        fireEvent.click(btn);
        await flush();
        fireEvent.click(btn);
        await flush();
        expect(backend.called("install_update").length).toBe(1);
        expect(btn.disabled).toBe(true);
    } finally {
        resolveInstall?.();
    }
});

test("D-N1: useUpdateStatus does not let a late get_update_status snapshot clobber a newer update-status event", async () => {
    let resolveInitial!: (status: unknown) => void;
    backend.handlers.set(
        "get_update_status",
        () => new Promise((resolve) => { resolveInitial = resolve; }),
    );

    render(<UpdateBanner />);
    await flush();

    // A fresher event arrives while initial get_update_status is still in flight.
    await act(async () => {
        backend.emit(EVENTS.updateStatus, {
            state: "ready",
            version: "0.2.1",
            notes: null,
            installed: true,
        });
    });
    expect(screen.queryByTestId("update-banner")).not.toBeNull();
    expect(screen.getByTestId("update-banner").textContent).toContain("0.2.1");

    // The earlier get_update_status snapshot resolves late with stale "idle".
    await act(async () => {
        resolveInitial({ state: "idle" });
        await new Promise((r) => setTimeout(r, 0));
    });

    // Banner must remain visible with the newer "ready" status, not vanish back to "idle".
    expect(screen.queryByTestId("update-banner")).not.toBeNull();
    expect(screen.getByTestId("update-banner").textContent).toContain("0.2.1");
});

test("D-N2: UpdatesCard clears stale action error when updater status advances to a newer state", async () => {
    backend.handlers.set("get_update_status", () => ({
        state: "ready",
        version: "0.2.1",
        notes: null,
        installed: false,
    }));
    backend.handlers.set("install_update", () => {
        throw "Taurscribe is recording. Try again when it's done.";
    });

    render(<UpdatesCard />);
    await flush();

    fireEvent.click(screen.getByTestId("update-install-btn"));
    await flush();
    expect(screen.getByTestId("update-status-line").textContent).toContain("Taurscribe is recording");

    // Recording finishes and install_when_idle completes on macOS, emitting a newer status.
    await act(async () => {
        backend.emit(EVENTS.updateStatus, {
            state: "ready",
            version: "0.2.1",
            notes: null,
            installed: true,
        });
    });

    // Status line must show the new installed state rather than staying stuck on the old error.
    const line = screen.getByTestId("update-status-line").textContent ?? "";
    expect(line).toContain("Version 0.2.1 is installed");
    expect(line).not.toContain("Taurscribe is recording");
});
