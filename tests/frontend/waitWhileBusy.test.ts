import { expect, test } from "bun:test";
import { isBusyError, waitWhileBusy } from "../../src/utils/waitWhileBusy";

const noSleep = async () => {};

test("an import waits while NuExtract holds the lock, then runs", async () => {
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
    const run = waitWhileBusy(async () => { if (++tries === 2) stop = true; throw new Error("NuExtract3 is busy with another request"); }, { shouldStop: () => stop, sleep: noSleep });
    await expect(run).rejects.toThrow("NuExtract3 is busy");
    expect(tries).toBe(2);
});

test("busy errors are recognised", () => {
    expect(isBusyError("A model switch is in progress")).toBe(true);
    expect(isBusyError("Wait for the speech model to finish loading")).toBe(true);
    expect(isBusyError("No such file")).toBe(false);
});
