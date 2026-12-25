import { expect, test } from "bun:test";
import { createMeetingShortcutReader, meetingShortcut } from "../../../src/meetings/meetingShortcuts";

const el = (tagName: string, extra: any = {}) => ({ tagName, closest: () => null, ...extra });
test("keys map to playback and rename", () => {
  expect(meetingShortcut({ key: " ", target: el("DIV") })).toBe("toggle");
  expect(meetingShortcut({ key: "k", target: el("BODY") })).toBe("toggle");
  expect(meetingShortcut({ key: "J", target: el("DIV") })).toBe("back");
  expect(meetingShortcut({ key: "l", target: el("DIV") })).toBe("forward");
  expect(meetingShortcut({ key: "e", target: el("DIV") })).toBe("rename");
  expect(meetingShortcut({ key: "x", target: el("DIV") })).toBeNull();
});
test("never while typing, with modifiers, in dialogs, or on a focused button's Space", () => {
  for (const tag of ["INPUT", "TEXTAREA", "SELECT"]) expect(meetingShortcut({ key: "j", target: el(tag) })).toBeNull();
  expect(meetingShortcut({ key: "j", target: el("DIV", { isContentEditable: true }) })).toBeNull();
  expect(meetingShortcut({ key: "k", metaKey: true, target: el("DIV") })).toBeNull();
  expect(meetingShortcut({ key: "l", target: el("DIV", { closest: () => ({}) }) })).toBeNull();
  expect(meetingShortcut({ key: " ", target: el("BUTTON") })).toBeNull();
  expect(meetingShortcut({ key: "k", repeat: true, target: el("DIV") })).toBeNull();
});

test('keys typed as words are not shortcuts, a lone key still is', () => {
    let t = 0;
    const read = createMeetingShortcutReader(() => t);
    const body = { tagName: 'BODY' };
    // "white label" typed with nothing focused: the e must not open the title editor.
    const hits = [...'white label'].map((key) => { t += 90; return read({ key, target: body }); });
    expect(hits.filter(Boolean)).toEqual([]);
    t += 2000;
    expect(read({ key: 'e', target: body })).toBe('rename');
    t += 2000;
    expect(read({ key: ' ', target: body })).toBe('toggle');
    t += 100;
    expect(read({ key: 'l', target: body })).toBeNull();
});

test('held J and L keep skipping even though repeats arrive fast', () => {
    let t = 0;
    const read = createMeetingShortcutReader(() => t);
    const body = { tagName: 'BODY' };
    expect(read({ key: 'l', target: body })).toBe('forward');
    t += 30; expect(read({ key: 'l', repeat: true, target: body })).toBe('forward');
    t += 30; expect(read({ key: 'l', repeat: true, target: body })).toBe('forward');
});
