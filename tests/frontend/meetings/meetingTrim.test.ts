import { expect, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { clockOf, droppedTurns, MeetingTrimCard, parseClock, runawayEnd } from "../../../src/meetings/MeetingTrimCard";

const turn = (start_ms: number, end_ms: number, text = "words", speaker_id = "speaker_1") =>
    ({ speaker_id, speaker_name: speaker_id, start_ms, end_ms, channel: 1, text, snippet_path: null }) as any;

test("times read and print as m:ss and h:mm:ss", () => {
    expect(clockOf(0)).toBe("0:00");
    expect(clockOf(65_400)).toBe("1:05");
    expect(clockOf(3_723_000)).toBe("1:02:03");
    expect(parseClock("1:05")).toBe(65_000);
    expect(parseClock(" 1:02:03 ")).toBe(3_723_000);
    expect(parseClock("90")).toBe(90_000);
    expect(parseClock("1:5x")).toBeNull();
    expect(parseClock("")).toBeNull();
    expect(parseClock("1:2:3:4")).toBeNull();
});

test("a turn goes when most of it is cut, as the backend decides", () => {
    const turns = [turn(0, 4_000), turn(5_000, 9_000), turn(20_000, 50_000)];
    expect(droppedTurns(turns, 3_000, 13_000)).toBe(2);
    expect(droppedTurns(turns, 0, 60_000)).toBe(0);
});

test("a long quiet tail after the last words is offered as the end", () => {
    const turns = [turn(0, 4_000), turn(5_000, 600_000), turn(700_000, 3_000_000, "", "background")];
    expect(runawayEnd(turns, 3_600_000)).toBe(605_000);
    // Under a minute of quiet: nothing to suggest.
    expect(runawayEnd(turns, 640_000)).toBeNull();
    expect(runawayEnd([], 60_000)).toBeNull();
});

const nodes = (root: any): any[] => root == null || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const byTest = (root: any, id: string) => nodes(root).find(node => node.props?.["data-testid"] === id);
const textOf = (root: any): string => root == null || typeof root === "boolean" ? "" : typeof root !== "object" ? String(root) : Array.isArray(root) ? root.map(textOf).join("") : textOf(root.props?.children);

test("trim asks once, then cuts that range, and another meeting starts over", async () => {
    const cuts: [number, number][] = [];
    let meetingId = 4;
    let durationMs = 120_000;
    const view = renderHook(() => MeetingTrimCard({
        meetingId, durationMs, turns: [turn(0, 4_000), turn(10_000, 40_000)], positionMs: 15_000, disabled: false,
        onTrim: async (start, end) => {
            cuts.push([start, end]);
            return { duration_ms: end - start, removed_ms: durationMs - (end - start), removed_turns: 1, original_kept: "/before.wav" };
        },
    }));
    await view.settle();
    expect(byTest(view.handle.current, "meeting-trim-start").props.value).toBe("0:00");
    expect(byTest(view.handle.current, "meeting-trim-end").props.value).toBe("2:00");
    expect(byTest(view.handle.current, "meeting-trim-btn").props.disabled).toBe(true);
    byTest(view.handle.current, "meeting-trim-start-here").props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meeting-trim-start").props.value).toBe("0:15");
    expect(textOf(byTest(view.handle.current, "meeting-trim-summary"))).toBe("Removes 15s from the start; 1 transcript line goes with it.");
    byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    expect(cuts).toEqual([]);
    expect(textOf(byTest(view.handle.current, "meeting-trim-btn"))).toContain("Trim for good");
    byTest(view.handle.current, "meeting-trim-cancel").props.onClick();
    await view.settle();
    expect(cuts).toEqual([]);
    expect(byTest(view.handle.current, "meeting-trim-cancel")).toBeUndefined();
    byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    await byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    expect(cuts).toEqual([[15_000, 120_000]]);
    expect(textOf(byTest(view.handle.current, "meeting-trim-done"))).toContain("Trimmed to 1:45.");
    expect(textOf(byTest(view.handle.current, "meeting-trim-done"))).toContain("before-trim");
    meetingId = 9;
    durationMs = 60_000;
    view.rerender();
    await view.settle();
    expect(byTest(view.handle.current, "meeting-trim-start").props.value).toBe("0:00");
    expect(byTest(view.handle.current, "meeting-trim-end").props.value).toBe("1:00");
    expect(byTest(view.handle.current, "meeting-trim-done")).toBeUndefined();
    expect(byTest(view.handle.current, "meeting-trim-btn").props.disabled).toBe(true);
    view.unmount();
});

test("a bad time or a failed trim does not cut, and the quiet-tail suggestion replaces a pending confirm", async () => {
    const turns = [turn(0, 4_000), turn(5_000, 600_000), turn(700_000, 3_000_000, "", "background")];
    let fail = false;
    const cuts: [number, number][] = [];
    const view = renderHook(() => MeetingTrimCard({
        meetingId: 3, durationMs: 3_600_000, turns, positionMs: null, disabled: false,
        onTrim: async (start, end) => {
            cuts.push([start, end]);
            if (fail) throw "disk full";
            return { duration_ms: end - start, removed_ms: 0, removed_turns: 0, original_kept: null };
        },
    }));
    await view.settle();
    byTest(view.handle.current, "meeting-trim-start").props.onChange({ target: { value: "nope" } });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "meeting-trim-summary"))).toBe("Use a time like 1:05 or 1:02:30.");
    expect(byTest(view.handle.current, "meeting-trim-btn").props.disabled).toBe(true);
    byTest(view.handle.current, "meeting-trim-suggest").props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meeting-trim-end").props.value).toBe("10:05");
    byTest(view.handle.current, "meeting-trim-start").props.onChange({ target: { value: "0:00" } });
    await view.settle();
    byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    expect(textOf(byTest(view.handle.current, "meeting-trim-btn"))).toContain("Trim for good");
    byTest(view.handle.current, "meeting-trim-suggest").props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meeting-trim-cancel")).toBeUndefined();
    expect(cuts).toEqual([]);
    fail = true;
    byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    await byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    expect(cuts).toEqual([[0, 605_000]]);
    expect(textOf(view.handle.current)).toContain("disk full");
    expect(byTest(view.handle.current, "meeting-trim-done")).toBeUndefined();
    expect(textOf(byTest(view.handle.current, "meeting-trim-btn"))).toContain("Trim for good");
    view.unmount();
});

test("an untouched card offers no trim for a part second, and trimming the start keeps the end", async () => {
    const cuts: [number, number][] = [];
    const view = renderHook(() => MeetingTrimCard({
        meetingId: 1, durationMs: 65_400, turns: [], positionMs: null, disabled: false,
        onTrim: async (start, end) => {
            cuts.push([start, end]);
            return { duration_ms: end - start, removed_ms: start, removed_turns: 0, original_kept: null };
        },
    }));
    await view.settle();
    expect(byTest(view.handle.current, "meeting-trim-btn").props.disabled).toBe(true);
    expect(textOf(byTest(view.handle.current, "meeting-trim-summary"))).toBe("Change a time to trim.");
    byTest(view.handle.current, "meeting-trim-start").props.onChange({ target: { value: "0:15" } });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "meeting-trim-summary"))).toBe("Removes 15s from the start.");
    byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    await byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    expect(cuts).toEqual([[15_000, 65_400]]);
    // An end typed earlier than the recording's still cuts there.
    byTest(view.handle.current, "meeting-trim-end").props.onChange({ target: { value: "1:00" } });
    await view.settle();
    byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    await byTest(view.handle.current, "meeting-trim-btn").props.onClick();
    await view.settle();
    expect(cuts[1]).toEqual([15_000, 60_000]);
    view.unmount();
});
