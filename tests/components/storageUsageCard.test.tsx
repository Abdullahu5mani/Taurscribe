// Settings → About: what Taurscribe takes on disk, and which models take it.
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, screen, waitFor, cleanup } = await import("@testing-library/react");
const { StorageUsageCard, formatUsageBytes, modelUsage } = await import("../../src/components/settings/StorageUsageCard");

beforeEach(() => backend.reset());
afterEach(() => cleanup());

test("sizes read in plain units", () => {
    expect(formatUsageBytes(1_520_000_000)).toBe("1.5 GB");
    expect(formatUsageBytes(312_400_000)).toBe("312 MB");
    expect(formatUsageBytes(18_000)).toBe("18 KB");
});

test("downloaded models are listed largest first by their plain names", () => {
    const models = [
        { id: "granite-speech-5", name: "Granite Speech 5 (470M, F16)", friendlyName: "Granite Speech 5", type: "Granite" },
        { id: "speaker-campplus-en", name: "Speaker Recognition (CAM++)", type: "Speaker" },
    ] as any;
    const rows = modelUsage([
        { id: "speaker-campplus-en", downloaded: true, size_on_disk: 28e6 },
        { id: "granite-speech-5", downloaded: true, size_on_disk: 904e6 },
        { id: "cohere-transcribe-2.0", downloaded: false, size_on_disk: 0 },
    ], models);
    expect(rows.map((r) => [r.name, r.bytes])).toEqual([["Granite Speech 5", 904e6], ["Speaker Recognition (CAM++)", 28e6]]);
});

test("the card shows the total, each part, each model and leftover downloads", async () => {
    backend.handlers.set("get_storage_breakdown", () => ({ app_bytes: 220e6, models_bytes: 1.2e9, recordings_bytes: 500e6, data_bytes: 30e6 }));
    backend.handlers.set("get_download_status", (args: any) => (args.modelIds as string[]).map((id) => ({
        id, downloaded: id === "granite-speech-5", verified: true, size_on_disk: id === "granite-speech-5" ? 948e6 : 0,
    })));
    render(<StorageUsageCard />);
    await waitFor(() => expect(screen.getByTestId("storage-usage-total").textContent).toBe("1.9 GB"));
    expect(screen.getByTestId("storage-usage-app_bytes").textContent).toContain("220 MB");
    expect(screen.getByTestId("storage-usage-models_bytes").textContent).toContain("1.2 GB");
    expect(screen.getByTestId("storage-usage-recordings_bytes").textContent).toContain("500 MB");
    await waitFor(() => expect(screen.getByTestId("storage-usage-models").textContent).toContain("Granite Speech 5"));
    // 1.2 GB in the folder, 948 MB of it the download: the rest is older files.
    expect(screen.getByTestId("storage-usage-other-models").textContent).toContain("252 MB");
});

test("a failed measurement says so instead of showing zeros", async () => {
    backend.handlers.set("get_storage_breakdown", () => { throw new Error("no access"); });
    render(<StorageUsageCard />);
    await waitFor(() => expect(screen.getByTestId("about-storage-usage").textContent).toContain("Couldn't measure"));
});

test("a backend without the command (no answer) says so instead of measuring forever", async () => {
    backend.handlers.set("get_storage_breakdown", () => null);
    render(<StorageUsageCard />);
    await waitFor(() => expect(screen.getByTestId("about-storage-usage").textContent).toContain("Couldn't measure"));
});

