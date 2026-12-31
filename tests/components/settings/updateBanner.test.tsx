// The update banner and Settings → About → Updates: what each updater state
// tells the user, and that "Restart now" asks the backend to install.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, act } = await import("@testing-library/react");
const { UpdateBanner } = await import("../../../src/settings/UpdateBanner");
const { UpdatesCard, describeUpdate } = await import("../../../src/settings/UpdatesCard");
const { EVENTS } = await import("../../../src/events");

let installs = 0;
beforeEach(() => {
    backend.reset();
    installs = 0;
    backend.handlers.set("get_update_status", () => ({ state: "idle" }));
    backend.handlers.set("install_update", () => { installs++; });
    backend.handlers.set("check_for_update", () => ({ state: "up_to_date", checked_at: 0 }));
});
afterEach(cleanup);

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });

test("the banner stays hidden until an update is ready", async () => {
    render(<UpdateBanner />);
    await flush();
    expect(screen.queryByTestId("update-banner")).toBeNull();
    await act(async () => backend.emit(EVENTS.updateStatus, { state: "downloading", version: "0.2.1", percent: 40 }));
    expect(screen.queryByTestId("update-banner")).toBeNull();
});

test("a ready update on macOS says it installs on quit, and Restart now installs", async () => {
    backend.handlers.set("get_update_status", () => ({ state: "ready", version: "0.2.1", notes: null, installs_on_quit: true }));
    render(<UpdateBanner />);
    await flush();
    expect(screen.getByTestId("update-banner").textContent).toContain("installs when you restart or quit");
    fireEvent.click(screen.getByTestId("update-restart-btn"));
    await flush();
    expect(installs).toBe(1);
});

test("Later hides the banner for that version", async () => {
    backend.handlers.set("get_update_status", () => ({ state: "ready", version: "0.2.1", notes: null, installs_on_quit: false }));
    render(<UpdateBanner />);
    await flush();
    expect(screen.getByTestId("update-banner").textContent).toContain("Restart to install it");
    fireEvent.click(screen.getByTestId("update-later-btn"));
    expect(screen.queryByTestId("update-banner")).toBeNull();
});

test("a refused restart (recording) shows why", async () => {
    backend.handlers.set("get_update_status", () => ({ state: "ready", version: "0.2.1", notes: null, installs_on_quit: true }));
    backend.handlers.set("install_update", () => { throw "Taurscribe is recording. Try again when it's done."; });
    render(<UpdateBanner />);
    await flush();
    fireEvent.click(screen.getByTestId("update-restart-btn"));
    await flush();
    expect(screen.getByTestId("update-banner").textContent).toContain("Taurscribe is recording");
});

test("each updater state has a plain sentence", () => {
    expect(describeUpdate({ state: "available", version: "0.2.1", notes: null })).toBe("Version 0.2.1 is available.");
    expect(describeUpdate({ state: "downloading", version: "0.2.1", percent: 35 })).toBe("Downloading 0.2.1 · 35%");
    expect(describeUpdate({ state: "error", message: "Couldn't check for updates: offline" })).toContain("offline");
});

test("the automatic-updates switch saves auto_update", async () => {
    render(<UpdatesCard />);
    await flush();
    const toggle = screen.getByTestId("auto-update-toggle") as HTMLInputElement;
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await flush();
    expect(backend.settings["auto_update"]).toBe(false);
});

test("a copy that can't update itself says so, with no switch and no check", async () => {
    backend.handlers.set("get_update_status", () => ({ state: "unsupported" }));
    render(<UpdatesCard />);
    await flush();
    const card = screen.getByTestId("updates-card").textContent;
    expect(card).toContain("This copy of Taurscribe can't update itself. Download the new version from the releases page.");
    expect(card).not.toContain("download in the background");
    expect(screen.queryByTestId("auto-update-toggle") === null).toBe(true);
    expect(screen.queryByTestId("update-check-btn") === null).toBe(true);
    expect(screen.getByTestId("update-releases-btn").textContent).toBe("Open releases page");
});
