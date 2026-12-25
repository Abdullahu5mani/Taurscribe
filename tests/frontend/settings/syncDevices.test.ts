import { expect, test } from "bun:test";
import { originOf } from "../../../src/settings/syncDevices";

const devices = [
    { id: "d-air", name: "Abdullah's MacBook Air", platform: "macos" },
    { id: "d-win", name: "Windows laptop", platform: "windows" },
];

test("nothing is labelled while syncing is off", () => {
    expect(originOf("d-win", { enabled: false, myId: "d-air", devices })).toBeNull();
});

test("items say which computer made them, this one included", () => {
    const s = { enabled: true, myId: "d-air", devices };
    expect(originOf("d-win", s)).toMatchObject({ name: "Windows laptop", platform: "windows", here: false });
    // Made here before computers were tracked (no origin), or stamped with this computer's id.
    expect(originOf(null, s)).toMatchObject({ name: "Abdullah's MacBook Air", platform: "macos", here: true });
    expect(originOf("d-air", s)?.here).toBe(true);
    // A computer whose name hasn't synced yet.
    expect(originOf("d-new", s)).toMatchObject({ name: "Another computer", platform: "", here: false });
    // Every computer has a color, picked or automatic.
    expect(originOf("d-win", s)?.color).toBeTruthy();
    expect(originOf("d-win", { ...s, devices: [{ ...devices[1], color: "teal" }] })?.color).toBe("teal");
});
