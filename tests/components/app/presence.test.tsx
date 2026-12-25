// Exit animations: <Presence> and usePresence keep the last thing shown on
// screen while it fades (the status line, dialogs, banners), and the title
// bar's meeting pill leaves through one.
import "../dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { useState } from "react";
import { installBackend } from "../backend";

await installBackend();
const realWindow = { ...(await import("@tauri-apps/api/window")) };
mock.module("@tauri-apps/api/window", () => ({
    ...realWindow,
    getCurrentWindow: () => ({
        close: async () => {}, minimize: async () => {}, toggleMaximize: async () => {}, startDragging: async () => {},
        setTheme: async () => {}, setBackgroundColor: async () => {},
    }),
}));
const { render, screen, cleanup, act } = await import("@testing-library/react");
const { Presence, useLeaving } = await import("../../../src/shared/Presence");
const { usePresence, EXIT_MS } = await import("../../../src/shared/usePresence");
const { TitleBar } = await import("../../../src/shared/TitleBar");

const wait = (ms: number) => act(() => new Promise<void>((r) => setTimeout(r, ms)));
const originalMatchMedia = globalThis.matchMedia;
const reduceMotion = () => {
    globalThis.matchMedia = ((q: string) => ({ matches: q.includes("reduce"), media: q, addEventListener() {}, removeEventListener() {} })) as any;
};
beforeEach(() => { globalThis.matchMedia = originalMatchMedia; });
afterEach(() => { cleanup(); globalThis.matchMedia = originalMatchMedia; });

function Child({ text }: { text: string }) {
    const leaving = useLeaving();
    return <p data-testid="child" className={leaving ? "is-leaving" : ""}>{text}</p>;
}

test("Presence keeps the last content, marked as leaving, until the exit has played", async () => {
    const view = render(<Presence show><Child text="first" /></Presence>);
    expect(screen.getByTestId("child").className).toBe("");
    // Hidden with nothing to show: the last content stays while it fades.
    view.rerender(<Presence show={false}>{null}</Presence>);
    expect(screen.getByTestId("child").textContent).toBe("first");
    expect(screen.getByTestId("child").className).toBe("is-leaving");
    await wait(EXIT_MS + 40);
    expect(screen.queryByTestId("child")).toBeNull();
});

test("shown again while leaving, Presence comes back with the new content", async () => {
    const view = render(<Presence show><Child text="first" /></Presence>);
    view.rerender(<Presence show={false}>{null}</Presence>);
    view.rerender(<Presence show><Child text="second" /></Presence>);
    expect(screen.getByTestId("child").textContent).toBe("second");
    expect(screen.getByTestId("child").className).toBe("");
    await wait(EXIT_MS + 40);
    expect(screen.getByTestId("child").textContent).toBe("second");
});

test("with reduced motion Presence removes content at once", async () => {
    reduceMotion();
    const view = render(<Presence show><Child text="first" /></Presence>);
    view.rerender(<Presence show={false}>{null}</Presence>);
    await wait(0);
    expect(screen.queryByTestId("child")).toBeNull();
});

// The status line (App.tsx): the message stays while the line fades, using usePresence(…, 180).
function StatusLine({ message }: { message: string | null }) {
    const [last, setLast] = useState("");
    if (message && message !== last) setLast(message);
    const presence = usePresence(message !== null, 180);
    return presence.render ? <span data-testid="status" data-leaving={String(presence.leaving)}>{message ?? last}</span> : null;
}

test("usePresence keeps a status message for its exit time after it clears", async () => {
    const view = render(<StatusLine message="Saved" />);
    view.rerender(<StatusLine message={null} />);
    expect(screen.getByTestId("status").textContent).toBe("Saved");
    expect(screen.getByTestId("status").dataset.leaving).toBe("true");
    await wait(100);
    expect(screen.getByTestId("status")).toBeDefined();
    await wait(140);
    expect(screen.queryByTestId("status")).toBeNull();
});

const call = { pid: 1, app_name: "Zoom", title: "Standup", url: "", platform: "zoom", confidence: 1, should_record: true, is_using_mic: true, is_playing_audio: true };

test("the title bar's meeting pill fades out when the call goes away", async () => {
    const view = render(<TitleBar meeting={call} />);
    expect(document.querySelector("#titlebar-header")!.textContent).toContain("Zoom");
    view.rerender(<TitleBar meeting={null} />);
    // Still there while it leaves.
    expect(document.querySelector("#titlebar-header")!.textContent).toContain("Zoom");
    await wait(EXIT_MS + 40);
    expect(document.querySelector("#titlebar-header")!.textContent).not.toContain("Zoom");
});
