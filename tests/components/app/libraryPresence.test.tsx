// Exit animations (usePresence, <Presence>, Menu) and the delete dialog,
// rendered for real. Tests run as Reduce Motion (harnessCleanup.ts); the
// "with motion" cases report no preference through matchMedia.
import "../dom";
import { afterEach, beforeEach, expect, jest, test } from "bun:test";
import { useRef, useState } from "react";

const { render, screen, fireEvent, cleanup, act } = await import("@testing-library/react");
const { Presence, useLeaving, leavingClass } = await import("../../../src/shared/Presence");
const { EXIT_MS, usePresence } = await import("../../../src/shared/usePresence");
const { Menu } = await import("../../../src/shared/Menu");
const { MeetingMenu } = await import("../../../src/meetings/MeetingMenu");
const { DeleteMeetingDialog } = await import("../../../src/meetings/DeleteMeetingDialog");

const realMatchMedia = globalThis.matchMedia;
const motion = (reduce: boolean) => {
    (globalThis as any).matchMedia = (query: string) => ({
        matches: reduce && query.includes("prefers-reduced-motion: reduce"), media: query,
        addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, onchange: null, dispatchEvent: () => false,
    });
};
beforeEach(() => motion(true));
afterEach(() => { cleanup(); jest.useRealTimers(); (globalThis as any).matchMedia = realMatchMedia; });

function Box({ label }: { label: string }) {
    const leaving = useLeaving();
    return <div data-testid="box" className={`box${leavingClass(leaving)}`}>{label}</div>;
}

test("with motion, a Presence keeps its last content mounted and is-leaving for EXIT_MS, then unmounts", () => {
    motion(false);
    jest.useFakeTimers();
    const view = render(<Presence show><Box label="Hello" /></Presence>);
    expect(screen.getByTestId("box").className).toBe("box");
    // Closing passes no children, as callers write `{open && <Dialog/>}`.
    view.rerender(<Presence show={false}>{false}</Presence>);
    expect(screen.getByTestId("box").className).toBe("box is-leaving");
    expect(screen.getByTestId("box").textContent).toBe("Hello");
    act(() => { jest.advanceTimersByTime(EXIT_MS - 1); });
    expect(screen.queryByTestId("box")).not.toBeNull();
    act(() => { jest.advanceTimersByTime(1); });
    expect(screen.queryByTestId("box")).toBeNull();
});

test("reopening during the exit cancels it and shows the new content without is-leaving", () => {
    motion(false);
    jest.useFakeTimers();
    const view = render(<Presence show><Box label="One" /></Presence>);
    view.rerender(<Presence show={false}>{null}</Presence>);
    act(() => { jest.advanceTimersByTime(50); });
    view.rerender(<Presence show><Box label="Two" /></Presence>);
    act(() => { jest.advanceTimersByTime(EXIT_MS * 2); });
    expect(screen.getByTestId("box").className).toBe("box");
    expect(screen.getByTestId("box").textContent).toBe("Two");
});

test("under Reduce Motion a Presence unmounts at once", () => {
    jest.useFakeTimers();
    const view = render(<Presence show><Box label="Hello" /></Presence>);
    view.rerender(<Presence show={false}>{null}</Presence>);
    expect(screen.queryByTestId("box")).toBeNull();
});

function PresenceProbe({ show, exitMs }: { show: boolean; exitMs?: number }) {
    const p = usePresence(show, exitMs);
    return <span data-testid="probe">{`${p.render}/${p.leaving}`}</span>;
}

test("usePresence: hidden from the start renders nothing; its own exit time is used", () => {
    motion(false);
    jest.useFakeTimers();
    const view = render(<PresenceProbe show={false} exitMs={300} />);
    expect(screen.getByTestId("probe").textContent).toBe("false/false");
    view.rerender(<PresenceProbe show exitMs={300} />);
    expect(screen.getByTestId("probe").textContent).toBe("true/false");
    view.rerender(<PresenceProbe show={false} exitMs={300} />);
    expect(screen.getByTestId("probe").textContent).toBe("true/true");
    act(() => { jest.advanceTimersByTime(299); });
    expect(screen.getByTestId("probe").textContent).toBe("true/true");
    act(() => { jest.advanceTimersByTime(1); });
    expect(screen.getByTestId("probe").textContent).toBe("false/false");
});

function MenuHarness({ initial = true }: { initial?: boolean }) {
    const [open, setOpen] = useState(initial);
    const [page, setPage] = useState<"main" | "copy" | "export">("main");
    const anchor = useRef<HTMLButtonElement>(null);
    const ran: string[] = ((globalThis as any).__ran ??= []);
    const run = (action: () => void) => () => { setOpen(false); action(); };
    return <>
        <button ref={anchor} data-testid="anchor" onClick={() => { setPage("main"); setOpen(o => !o); }}>More</button>
        <Menu anchorRef={anchor} open={open} onClose={() => setOpen(false)} label="Meeting actions" testId="menu" page={page}
            onBack={page === "main" ? undefined : () => setPage("main")}>
            <MeetingMenu variant="detail" page={page} onPage={setPage} hasAudio={false} hasLink={false} hasSummary={false} fileManager="Finder"
                run={run} on={{
                    copyTranscript: () => ran.push("copy"), copySummary: () => ran.push("summary"), copyLink: () => {},
                    exportAs: f => ran.push(`export:${f}`), rename: () => ran.push("rename"), reveal: () => {},
                    remove: () => ran.push("delete"), retranscribe: () => ran.push("retranscribe"),
                    moveToFiles: () => ran.push("move"),
                }} canMoveToFiles />
        </Menu>
    </>;
}
const ran = () => (globalThis as any).__ran as string[];
beforeEach(() => { (globalThis as any).__ran = []; });

test("with motion a closing menu stays (app-menu--leaving, same items) for 110 ms, then goes", () => {
    motion(false);
    jest.useFakeTimers();
    render(<MenuHarness />);
    expect(screen.getByTestId("menu").className).not.toContain("app-menu--leaving");
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.getByTestId("menu").className).toContain("app-menu--leaving");
    expect(screen.getByTestId("meetings-menu-rename")).toBeDefined();
    act(() => { jest.advanceTimersByTime(109); });
    expect(screen.queryByTestId("menu")).not.toBeNull();
    act(() => { jest.advanceTimersByTime(1); });
    expect(screen.queryByTestId("menu")).toBeNull();
});

test("under Reduce Motion a menu closes at once", () => {
    render(<MenuHarness />);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByTestId("menu")).toBeNull();
});

test("Escape closes a menu and hands focus back to its button; a press outside closes it too", () => {
    render(<MenuHarness />);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(document.activeElement).toBe(screen.getByTestId("anchor"));
    fireEvent.click(screen.getByTestId("anchor"));
    expect(screen.getByTestId("menu")).toBeDefined();
    fireEvent.pointerDown(document.body);
    expect(screen.queryByTestId("menu")).toBeNull();
});

test("the detail menu: arrows move between items, Right opens Export, Left goes back, and each item runs once", () => {
    render(<MenuHarness />);
    const items = () => [...screen.getByTestId("menu").querySelectorAll<HTMLElement>('[role="menuitem"]')].map(i => i.textContent);
    expect(items()).toEqual(["Copy", "Export", "RenameE", "Move to Files…", "Re-transcribe…", "Delete meeting…"]);
    screen.getByTestId("meetings-menu-copy-page").focus();
    fireEvent.keyDown(document, { key: "ArrowDown" });
    expect(document.activeElement?.id).toBe("meetings-menu-export-page");
    fireEvent.keyDown(document, { key: "End" });
    expect(document.activeElement?.textContent).toBe("Delete meeting…");
    fireEvent.keyDown(document, { key: "ArrowDown" });
    expect(document.activeElement?.id).toBe("meetings-menu-copy-page");
    fireEvent.keyDown(document, { key: "ArrowUp" });
    expect(document.activeElement?.textContent).toBe("Delete meeting…");
    screen.getByTestId("meetings-menu-export-page").focus();
    fireEvent.keyDown(document, { key: "ArrowRight" });
    expect(items()).toEqual(["Export", "Markdown….md", "Plain text….txt", "JSON….json"]);
    fireEvent.keyDown(document, { key: "ArrowLeft" });
    expect(items()[0]).toBe("Copy");
    fireEvent.click(screen.getByTestId("meetings-menu-export-page"));
    fireEvent.click(screen.getByTestId("meetings-panel-button-12"));
    expect(ran()).toEqual(["export:json"]);
    expect(screen.queryByTestId("menu")).toBeNull();
    for (const [id, expected] of [["meetings-menu-rename", "rename"], ["meetings-menu-move-to-files", "move"], ["meetings-tab-tools", "retranscribe"], ["meetings-panel-button-17", "delete"]] as const) {
        fireEvent.click(screen.getByTestId("anchor"));
        fireEvent.click(screen.getByTestId(id));
        expect(ran().at(-1)).toBe(expected);
    }
    fireEvent.click(screen.getByTestId("anchor"));
    fireEvent.click(screen.getByTestId("meetings-menu-export-page"));
    fireEvent.click(screen.getByTestId("meetings-menu-export-md"));
    fireEvent.click(screen.getByTestId("anchor"));
    fireEvent.click(screen.getByTestId("meetings-menu-export-page"));
    fireEvent.click(screen.getByTestId("meetings-panel-button-11"));
    expect(ran().slice(-2)).toEqual(["export:markdown", "export:text"]);
});

test("the Copy page offers the summary only when there is one, and no link without one", () => {
    render(<MenuHarness />);
    fireEvent.click(screen.getByTestId("meetings-menu-copy-page"));
    expect((screen.getByTestId("meetings-menu-copy-summary") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByTestId("meetings-panel-button-9")).toBeNull();
    fireEvent.click(screen.getByTestId("meetings-menu-copy"));
    expect(ran()).toEqual(["copy"]);
});

const dialog = (over: Partial<Parameters<typeof DeleteMeetingDialog>[0]> = {}, events: string[] = []) =>
    <DeleteMeetingDialog title="Pricing review" createdAt="2026-11-12T22:17:00Z" durationMs={18 * 60_000} busy={false} error=""
        onConfirm={() => events.push("confirm")} onCancel={() => events.push("cancel")} {...over} />;

test("the delete dialog names the meeting, focuses Cancel, and Escape cancels unless it is deleting", () => {
    const events: string[] = [];
    const view = render(dialog({}, events));
    expect(screen.getByTestId("meetings-delete-dialog-name").textContent).toBe("Pricing review");
    expect(document.activeElement).toBe(screen.getByTestId("meetings-delete-cancel-btn"));
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(events).toEqual(["cancel"]);
    view.rerender(dialog({ busy: true }, events));
    fireEvent.keyDown(document.body, { key: "Escape" });
    fireEvent.mouseDown(screen.getByTestId("meetings-delete-dialog-backdrop"));
    expect(events).toEqual(["cancel"]);
});

test("a failed delete keeps the dialog open with the reason; an untitled meeting is still named", () => {
    render(dialog({ title: "", error: "database is locked" }));
    expect(screen.getByTestId("meetings-delete-dialog-name").textContent).toBe("Untitled meeting");
    expect(screen.getByTestId("meetings-delete-dialog-error").textContent).toBe("Couldn't delete this meeting: database is locked");
    expect((screen.getByTestId("meetings-delete-confirm-btn") as HTMLButtonElement).disabled).toBe(false);
});

test("inside a closing Presence the delete dialog plays out with is-leaving (motion allowed)", () => {
    motion(false);
    jest.useFakeTimers();
    const view = render(<Presence show>{dialog()}</Presence>);
    view.rerender(<Presence show={false}>{null}</Presence>);
    expect(screen.getByTestId("meetings-delete-dialog-backdrop").className).toBe("delete-meeting-overlay is-leaving");
    act(() => { jest.advanceTimersByTime(EXIT_MS); });
    expect(screen.queryByTestId("meetings-delete-dialog")).toBeNull();
});
