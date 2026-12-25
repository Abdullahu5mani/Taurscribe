import { expect, test } from "bun:test";
import { isBusyError, waitWhileBusy } from "../../../src/shared/waitWhileBusy";

const noSleep = async () => {};

test("an import waits while Taurscribe Actions holds the lock, then runs", async () => {
    let tries = 0, waits = 0;
    const id = await waitWhileBusy(async () => {
        if (++tries < 4) throw new Error("A recording is starting or finishing; try again in a moment");
        return 42;
    }, { onWait: () => waits++, sleep: noSleep });
    expect(id).toBe(42);
    expect(tries).toBe(4);
    expect(waits).toBe(1);
});

test("real failures are not retried", async () => {
    let tries = 0;
    await expect(waitWhileBusy(async () => { tries++; throw new Error("Unsupported audio format"); }, { sleep: noSleep })).rejects.toThrow("Unsupported");
    expect(tries).toBe(1);
});

test("Stop ends the wait with the busy error", async () => {
    let tries = 0, stop = false;
    const run = waitWhileBusy(async () => { if (++tries === 2) stop = true; throw new Error("Taurscribe Actions is busy with another request"); }, { shouldStop: () => stop, sleep: noSleep });
    await expect(run).rejects.toThrow("Taurscribe Actions is busy");
    expect(tries).toBe(2);
});

test("busy errors are recognised", () => {
    expect(isBusyError("A model switch is in progress")).toBe(true);
    expect(isBusyError("Wait for the speech model to finish loading")).toBe(true);
    expect(isBusyError("No such file")).toBe(false);
});

test("a payload code matches, and an unrelated code does not", () => {
    expect(isBusyError({ code: "nuextract_busy" })).toBe(true);
    expect(isBusyError({ code: "model_already_loading", message: "try again" })).toBe(true);
    expect(isBusyError({ code: "recording_busy" })).toBe(true);
    expect(isBusyError({ code: "model_switch_in_progress" })).toBe(true);
    expect(isBusyError({ code: "action_items_running" })).toBe(true);
    expect(isBusyError({ code: "speech_model_loading" })).toBe(true);
    expect(isBusyError({ code: "disk_full", message: "disk full" })).toBe(false);
    expect(isBusyError({ message: "Taurscribe Actions is busy" })).toBe(false);
});

test("the six busy sentences still match, and an unrelated error does not", () => {
    for (const sentence of [
        "A recording is starting or finishing",
        "A model switch is in progress",
        "Taurscribe Actions is busy",
        "Action-item generation is already running",
        "Wait for the speech model to finish loading",
        "A model is already loading",
    ]) expect(isBusyError(sentence)).toBe(true);
    expect(isBusyError(new Error("disk full"))).toBe(false);
});

test("the exclusive model operation busy sentence is recognised and retried", async () => {
    expect(isBusyError("An audio or model operation is in progress")).toBe(true);
    let tries = 0, waits = 0;
    const value = await waitWhileBusy(async () => {
        if (++tries === 1) throw "An audio or model operation is in progress";
        return "done";
    }, { onWait: () => waits++, sleep: noSleep });
    expect(value).toBe("done");
    expect(tries).toBe(2);
    expect(waits).toBe(1);
});
