// The whole app rendered against the demo backend (src/dev/demoBackend.ts),
// in its own `bun test` run: other component tests replace the Tauri API.
// the same stand-in the dev preview uses.
import "../components/dom";
import { afterAll, expect, test } from "bun:test";

(globalThis as any).localStorage?.clear?.();
const { installDemoBackend } = await import("../../src/dev/demoBackend");
installDemoBackend();
const { render, screen, waitFor, fireEvent, cleanup } = await import("@testing-library/react");
const { default: App } = await import("../../src/App");
afterAll(() => cleanup());

test("the app renders its dictation feed, engine and settings against the demo backend", async () => {
    render(<App />);
    // The demo's saved dictations appear in the feed.
    await waitFor(() => expect(screen.getAllByRole("button", { name: "Review and edit transcript" }).length).toBeGreaterThan(2), { timeout: 4000 });
    // The engine chip shows the selected engine.
    const engine = screen.getByTestId("engine-chip-button");
    expect(engine.textContent?.length).toBeGreaterThan(0);
    // Settings opens (loaded on demand) on the requested tab.
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await waitFor(() => expect(screen.getByRole("dialog")).toBeDefined(), { timeout: 4000 });
});
