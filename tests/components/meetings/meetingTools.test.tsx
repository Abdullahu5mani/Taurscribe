import "../dom";
import { beforeEach, expect, mock, test } from "bun:test";

let calls: { cmd: string; args: any }[] = [];
let tags: string[] = [];
let marks: { id: string; at_ms: number; label: string }[] = [];
let failSet = false;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args: any) => {
        calls.push({ cmd, args });
        switch (cmd) {
            case "get_meeting_tags": return [...tags];
            case "set_meeting_tags":
                if (failSet) throw new Error("disk full");
                tags = args.tags.map((t: string) => t.trim()).filter(Boolean);
                return [...tags];
            case "list_meeting_bookmarks": return [...marks];
            case "add_meeting_bookmark":
                marks.push({ id: `b${marks.length}`, at_ms: args.atMs, label: args.label });
                return marks.at(-1);
            case "delete_meeting_bookmark": marks = marks.filter((m) => m.id !== args.id); return null;
            default: return null;
        }
    },
}));
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { MeetingTags } = await import("../../../src/meetings/MeetingTags");
const { MeetingBookmarks } = await import("../../../src/meetings/MeetingBookmarks");

beforeEach(() => { cleanup(); calls = []; tags = []; marks = []; failSet = false; });

test("tags are loaded, edited as a comma list, saved trimmed, and the change reported", async () => {
    tags = ["Client"];
    let changed = 0;
    render(<MeetingTags meetingId={7} onChanged={() => changed++} />);
    await waitFor(() => expect(screen.getByTestId("meeting-tags-edit-btn").textContent).toBe("Edit tags"));
    fireEvent.click(screen.getByTestId("meeting-tags-edit-btn"));
    fireEvent.change(screen.getByTestId("meeting-tags-input"), { target: { value: "Client,  Planning , " } });
    fireEvent.click(screen.getByTestId("meeting-tags-save-btn"));
    await waitFor(() => expect(changed).toBe(1));
    expect(calls.find((c) => c.cmd === "set_meeting_tags")?.args).toEqual({ meetingId: 7, tags: ["Client", "  Planning ", " "] });
    expect([...document.querySelectorAll(".meeting-tag-chip")].map((n) => n.textContent)).toEqual(["Client", "Planning"]);
});

test("a failed tag save keeps editing open and shows the error", async () => {
    failSet = true;
    render(<MeetingTags meetingId={7} onChanged={() => {}} />);
    await waitFor(() => expect(screen.getByTestId("meeting-tags-edit-btn").textContent).toBe("Add tags"));
    fireEvent.click(screen.getByTestId("meeting-tags-edit-btn"));
    fireEvent.click(screen.getByTestId("meeting-tags-save-btn"));
    await waitFor(() => expect(screen.getByTestId("meeting-tags-error").textContent).toContain("disk full"));
    expect(screen.getByTestId("meeting-tags-input")).toBeDefined();
});

test("bookmarks: add at the playhead, seek to one, and delete it", async () => {
    const seeks: number[] = [];
    let positions: number[] = [];
    render(<MeetingBookmarks meetingId={3} currentMs={65_000} canPlay onSeek={(ms) => seeks.push(ms)} onMarksChange={(p) => { positions = p; }} />);
    await waitFor(() => expect(screen.getByTestId("bookmark-add")).toBeDefined());
    fireEvent.change(screen.getByTestId("bookmark-label"), { target: { value: "Decision" } });
    fireEvent.click(screen.getByTestId("bookmark-add"));
    await waitFor(() => expect(screen.getByTestId("bookmark-seek-0")).toBeDefined());
    expect(calls.find((c) => c.cmd === "add_meeting_bookmark")?.args).toMatchObject({ meetingId: 3, atMs: 65_000, label: "Decision" });
    expect(positions).toEqual([65_000]);
    fireEvent.click(screen.getByTestId("bookmark-seek-0"));
    expect(seeks).toEqual([65_000]);
    fireEvent.click(screen.getByTestId("bookmark-delete-0"));
    // A boolean: printing the element when a retry fails takes Bun most of a minute.
    await waitFor(() => expect(!!screen.queryByTestId("bookmark-seek-0")).toBe(false));
    expect(positions).toEqual([]);
});

test("without a recording and no saved marks the bookmark bar is hidden", async () => {
    render(<MeetingBookmarks meetingId={3} currentMs={0} canPlay={false} onSeek={() => {}} />);
    await waitFor(() => expect(calls.some((c) => c.cmd === "list_meeting_bookmarks")).toBe(true));
    expect(screen.queryByLabelText("Meeting bookmarks")).toBeNull();
});
