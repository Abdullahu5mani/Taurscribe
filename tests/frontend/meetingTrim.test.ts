import { expect, test } from "bun:test";
import { clockOf, droppedTurns, parseClock, runawayEnd } from "../../src/components/MeetingTrimCard";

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
