import "../components/dom";
import { afterEach, beforeEach, describe, expect, mock, test } from "bun:test";
import { act, cleanup, fireEvent, render, renderHook, waitFor } from "@testing-library/react";
import { backend, installBackend } from "../components/backend";

await installBackend();

let pickedFolder: string | null = "/Users/me/Dropbox/Taurscribe";
mock.module("@tauri-apps/plugin-dialog", () => ({
    open: async () => pickedFolder,
    save: async () => null,
}));

const { useTraySync } = await import("../../src/hooks/useTraySync");
const { useSyncArrivals } = await import("../../src/hooks/useSyncArrivals");
const { noteArrival, resetSyncDevices, updateSyncDevices } = await import("../../src/utils/syncDevices");
const { SyncSetupPanel } = await import("../../src/components/settings/SyncSetupPanel");
const { SyncFolderCard } = await import("../../src/components/settings/SyncFolderCard");

beforeEach(() => {
    backend.reset();
    resetSyncDevices();
    pickedFolder = "/Users/me/Dropbox/Taurscribe";
});

afterEach(() => {
    cleanup();
});

const baseTrayProps = {
    meeting: null,
    callEnded: false,
    activeMeeting: null,
    isRecording: false,
    isPaused: false,
    isProcessingTranscript: false,
    isFileTranscribing: false,
    notice: null,
    downloadProgress: {} as Record<string, { bytes: number; total: number; error?: string }>,
    settingsModels: [{ id: "granite", name: "Granite" }] as any[],
};

describe("Track A frontend bug-hunt proofs", () => {
    // ── A-09 (P1, frontend UI half) ──────────────────────────────────────────
    test("a09_sync_setup_panel_renders_setup_error_banner", async () => {
        backend.handlers.set("sync_setup_status", () => ({
            available: true,
            installed: true,
            running: true,
            folder: "/Users/me/Taurscribe Sync",
            paired: [
                {
                    id: "A".repeat(56),
                    name: "Laptop",
                    platform: "windows",
                    paired: true,
                    connected: false,
                    state: "",
                    last_seen: null,
                    need_items: 0,
                },
            ],
            nearby: [],
            requests: [],
            error: "Syncthing isn't answering: connection refused",
            folder_state: "",
            receiving: 0,
            folder_errors: [],
        }));

        const view = render(
            <SyncSetupPanel syncOn={true} onEnabled={() => {}} onChooseFolder={() => {}} />,
        );

        await waitFor(() => {
            expect(view.getByTestId("sync-setup")).toBeTruthy();
        });

        // CORRECT behavior: setup.error from sync_setup_status must be rendered in an alert.
        const alerts = view.queryAllByRole("alert").map((el) => el.textContent ?? "");
        expect(alerts.some((t) => t.includes("Syncthing isn't answering"))).toBe(true);
    });

    // ── A-11 (P2, frontend) ──────────────────────────────────────────────────
    test("a11a_tray_download_finishing_during_file_transcription_must_not_reset_to_ready", async () => {
        const { rerender, unmount } = renderHook(
            (props: typeof baseTrayProps) => useTraySync(props),
            {
                initialProps: {
                    ...baseTrayProps,
                    isFileTranscribing: true,
                    downloadProgress: { granite: { bytes: 50, total: 100 } },
                },
            },
        );

        await act(async () => {});
        backend.calls = [];

        // Download finishes while file transcription is still running.
        rerender({
            ...baseTrayProps,
            isFileTranscribing: true,
            downloadProgress: { granite: { bytes: 100, total: 100 } },
        });
        await act(async () => {});

        const states = backend.called("set_tray_state").map((c) => c.args.newState);
        // CORRECT behavior: tray must NOT reset to "ready" while file transcription is active.
        expect(states).not.toContain("ready");
        expect(states.at(-1) ?? "processing_file").toBe("processing_file");
        unmount();
    });

    test("a11b_tray_file_transcription_finishing_during_download_must_restore_downloading", async () => {
        const { rerender, unmount } = renderHook(
            (props: typeof baseTrayProps) => useTraySync(props),
            {
                initialProps: {
                    ...baseTrayProps,
                    isFileTranscribing: true,
                    downloadProgress: { granite: { bytes: 30, total: 100 } },
                },
            },
        );

        await act(async () => {});
        backend.calls = [];

        // File transcription ends while Granite download is still at 30%.
        rerender({
            ...baseTrayProps,
            isFileTranscribing: false,
            downloadProgress: { granite: { bytes: 30, total: 100 } },
        });
        await act(async () => {});

        const calls = backend.called("set_tray_state");
        const last = calls.at(-1)?.args;
        // CORRECT behavior: tray must return to "downloading", not clobber to "ready".
        expect(last?.newState).toBe("downloading");
        expect(last?.detail).toBe("Granite · 30%");
        unmount();
    });

    // ── A-12 (P2, frontend half) ─────────────────────────────────────────────
    test("a12_switching_folder_via_change_must_disable_one_click_syncthing", async () => {
        let currentFolder: string | null = "/Users/me/Taurscribe Sync";
        let syncthingRunning = true;

        backend.handlers.set("get_meeting_sync", () => ({
            folder: currentFolder,
            include_audio: true,
            running: false,
            last_sync: null,
            last_error: null,
            last_report: null,
            device: "My Mac",
            device_id: "dev-mac",
            devices: [{ id: "dev-mac", name: "My Mac", platform: "macos" }],
        }));
        backend.handlers.set("sync_setup_status", () => ({
            available: true,
            installed: true,
            running: syncthingRunning,
            folder: "/Users/me/Taurscribe Sync",
            paired: [
                {
                    id: "B".repeat(56),
                    name: "Windows PC",
                    platform: "windows",
                    paired: true,
                    connected: true,
                    state: "up_to_date",
                },
            ],
            nearby: [],
            requests: [],
            error: null,
        }));
        backend.handlers.set("set_meeting_sync", (args) => {
            currentFolder = args.folder;
            return {
                folder: currentFolder,
                include_audio: args.includeAudio,
                running: false,
                last_sync: null,
                last_error: null,
                last_report: null,
                device: "My Mac",
                device_id: "dev-mac",
                devices: [{ id: "dev-mac", name: "My Mac", platform: "macos" }],
            };
        });
        backend.handlers.set("sync_setup_disable", () => {
            syncthingRunning = false;
            return {
                available: true,
                installed: true,
                running: false,
                folder: "/Users/me/Taurscribe Sync",
                paired: [],
                nearby: [],
                requests: [],
                error: null,
            };
        });

        const view = render(<SyncFolderCard />);
        await waitFor(() => {
            expect(view.getByTestId("sync-change")).toBeTruthy();
            expect(view.getByTestId("sync-setup")).toBeTruthy();
        });

        pickedFolder = "/Users/me/Dropbox/Taurscribe";
        await act(async () => {
            fireEvent.click(view.getByTestId("sync-change"));
        });

        await waitFor(() => {
            expect(backend.called("set_meeting_sync").length).toBe(1);
        });

        // CORRECT behavior: switching away from the Syncthing folder via Change... must stop/disable Syncthing.
        expect(backend.called("sync_setup_disable").length).toBe(1);
    });

    // ── A-N3 (NEW, P2 frontend) ──────────────────────────────────────────────
    test("a_n3_stop_syncing_must_surface_disable_error_and_not_leave_active_setup_panel_under_off_chip", async () => {
        let currentFolder: string | null = "/Users/me/Taurscribe Sync";

        backend.handlers.set("get_meeting_sync", () => ({
            folder: currentFolder,
            include_audio: true,
            running: false,
            last_sync: null,
            last_error: null,
            last_report: null,
            device: "My Mac",
            device_id: "dev-mac",
            devices: [{ id: "dev-mac", name: "My Mac", platform: "macos" }],
        }));
        backend.handlers.set("sync_setup_status", () => ({
            available: true,
            installed: true,
            running: true,
            folder: "/Users/me/Taurscribe Sync",
            paired: [
                {
                    id: "C".repeat(56),
                    name: "Desk Mac",
                    platform: "macos",
                    paired: true,
                    connected: true,
                    state: "up_to_date",
                },
            ],
            nearby: [],
            requests: [],
            error: null,
        }));
        backend.handlers.set("set_meeting_sync", (args) => {
            currentFolder = args.folder;
            return {
                folder: currentFolder,
                include_audio: args.includeAudio,
                running: false,
                last_sync: null,
                last_error: null,
                last_report: null,
                device: "My Mac",
                device_id: "dev-mac",
                devices: [{ id: "dev-mac", name: "My Mac", platform: "macos" }],
            };
        });
        backend.handlers.set("sync_setup_disable", () => {
            throw new Error("Could not persist disabled Syncthing config");
        });

        const view = render(<SyncFolderCard />);
        await waitFor(() => {
            expect(view.getByTestId("sync-stop")).toBeTruthy();
            expect(view.getByTestId("sync-refresh")).toBeTruthy();
        });

        await act(async () => {
            fireEvent.click(view.getByTestId("sync-stop"));
        });

        await waitFor(() => {
            expect(view.getByTestId("sync-state").textContent).toBe("Off");
        });

        // CORRECT behavior: sync_setup_disable rejection must be surfaced to the user (not swallowed via .catch(() => {})).
        const errorBanner = view.queryByTestId("sync-set-error");
        expect(errorBanner?.textContent ?? "").toContain("Could not persist disabled Syncthing config");
    });

    test("a_n3b_stop_syncing_must_immediately_sync_panel_out_of_running_state", async () => {
        let currentFolder: string | null = "/Users/me/Taurscribe Sync";
        let syncthingRunning = true;

        backend.handlers.set("get_meeting_sync", () => ({
            folder: currentFolder,
            include_audio: true,
            running: false,
            last_sync: null,
            last_error: null,
            last_report: null,
            device: "My Mac",
            device_id: "dev-mac",
            devices: [{ id: "dev-mac", name: "My Mac", platform: "macos" }],
        }));
        backend.handlers.set("sync_setup_status", () => ({
            available: true,
            installed: true,
            running: syncthingRunning,
            folder: "/Users/me/Taurscribe Sync",
            paired: [
                {
                    id: "D".repeat(56),
                    name: "Laptop",
                    platform: "windows",
                    paired: true,
                    connected: true,
                    state: "up_to_date",
                },
            ],
            nearby: [],
            requests: [],
            error: null,
        }));
        backend.handlers.set("set_meeting_sync", (args) => {
            currentFolder = args.folder;
            return {
                folder: currentFolder,
                include_audio: args.includeAudio,
                running: false,
                last_sync: null,
                last_error: null,
                last_report: null,
                device: "My Mac",
                device_id: "dev-mac",
                devices: [{ id: "dev-mac", name: "My Mac", platform: "macos" }],
            };
        });
        backend.handlers.set("sync_setup_disable", () => {
            syncthingRunning = false;
            return {
                available: true,
                installed: true,
                running: false,
                folder: "/Users/me/Taurscribe Sync",
                paired: [],
                nearby: [],
                requests: [],
                error: null,
            };
        });

        const view = render(<SyncFolderCard />);
        await waitFor(() => {
            expect(view.getByTestId("sync-stop")).toBeTruthy();
            expect(view.getByTestId("sync-refresh")).toBeTruthy();
        });

        await act(async () => {
            fireEvent.click(view.getByTestId("sync-stop"));
        });

        await waitFor(() => {
            expect(view.getByTestId("sync-state").textContent).toBe("Off");
        });

        // CORRECT behavior: once Stop syncing disables Syncthing and flips the card to "Off",
        // SyncSetupPanel must immediately leave its running ("Syncing with" / Refresh) UI
        // instead of showing active paired peers and Refresh for up to 4s until the next poll.
        expect(Boolean(view.queryByTestId("sync-refresh"))).toBe(false);
    });

    // ── A-N4 (NEW, P2 frontend) ──────────────────────────────────────────────
    test("a_n4_use_sync_arrivals_starting_from_empty_list_must_mark_first_synced_items_as_new", async () => {
        updateSyncDevices({
            folder: "/Users/me/Taurscribe Sync",
            device_id: "dev-local",
            devices: [
                { id: "dev-local", name: "This Mac", platform: "macos" },
                { id: "dev-remote", name: "Laptop", platform: "windows" },
            ],
        });

        type Item = { id: number; origin_device: string };

        // Fresh computer starts with 0 meetings.
        const { result, rerender, unmount } = renderHook(
            ({ items }: { items: Item[] }) =>
                useSyncArrivals(items, (x) => x.id, (x) => x.origin_device, "meetings"),
            { initialProps: { items: [] as Item[] } },
        );

        await act(async () => {});
        expect(result.current.size).toBe(0);

        // First sync pass brings in meeting #42 from dev-remote.
        await act(async () => {
            noteArrival({ changed_ids: [42], changed_dictations: false, dictations_received: 0 });
        });
        rerender({ items: [{ id: 42, origin_device: "dev-remote" }] });

        // CORRECT behavior: meeting #42 arrived on a fresh empty list and MUST be marked "new".
        expect(result.current.get(42)).toBe("new");

        // Re-rendering during the arrival window must keep it "new", never flip to "updated".
        rerender({ items: [{ id: 42, origin_device: "dev-remote" }] });
        expect(result.current.get(42)).toBe("new");
        unmount();
    });
});
