import { expect, test } from "bun:test";
import { originOf } from "../../src/utils/syncDevices";

const devices = [
    { id: "d-air", name: "Abdullah's MacBook Air", platform: "macos" },
    { id: "d-win", name: "Windows laptop", platform: "windows" },
];

test("nothing is labelled while syncing is off", () => {
    expect(originOf("d-win", { enabled: false, myId: "d-air", devices })).toBeNull();
});

test("items say which computer made them, this one included", () => {
    const s = { enabled: true, myId: "d-air", devices };
    expect(originOf("d-win", s)).toEqual({ name: "Windows laptop", platform: "windows", here: false });
    // Made here before computers were tracked (no origin), or stamped with this computer's id.
    expect(originOf(null, s)).toEqual({ name: "Abdullah's MacBook Air", platform: "macos", here: true });
    expect(originOf("d-air", s)?.here).toBe(true);
    // A computer whose name hasn't synced yet.
    expect(originOf("d-new", s)).toEqual({ name: "Another computer", platform: "", here: false });
});
