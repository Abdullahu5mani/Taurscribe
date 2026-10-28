import AVFoundation
import CoreAudio
import Foundation

/// Audio-capture permission handling for CoreAudio process taps.
///
/// Taps are gated by `kTCCServiceAudioCapture` — a separate TCC service from
/// microphone and from screen recording, surfaced in System Settings under
/// "Screen & System Audio Recording".
///
/// There is no preflight or request API, so status is probed by building a
/// throwaway tap and aggregate and checking whether IO starts.
///
/// The prompt requires a running `NSApplication`. Without one TCC has nowhere to
/// draw it and the CoreAudio call blocks instead of failing; calling from the main
/// thread deadlocks, since the prompt needs that run loop.
enum Permissions {
    /// A grant cannot be revoked without an app restart, so terminal states are
    /// cached. Most importantly, only one probe may exist: an undetermined TCC
    /// request can block indefinitely, and polling must not leak one thread and
    /// tap per status check.
    private static let cacheLock = NSLock()
    private static var cachedStatus: Int32 = 0
    private static var probeInFlight = false

    /// Returns GRANTED or DENIED when knowable within `timeout`, UNKNOWN when the
    /// probe blocks — meaning TCC has not been asked and a GUI prompt is required.
    static func audioCaptureStatus(timeout: TimeInterval = 0.05) -> Int32 {
        cacheLock.lock()
        let cached = cachedStatus
        cacheLock.unlock()
        if cached != 0 { return cached }

        let completion = beginProbeIfNeeded()
        if let completion {
            _ = completion.wait(timeout: .now() + timeout)
        }
        cacheLock.lock()
        let status = cachedStatus
        cacheLock.unlock()
        return status
    }

    /// Blocks indefinitely when the grant is undetermined and no prompt can be
    /// presented. Reach it only via `withTimeout`.
    private static func probeBlocking() -> Int32 {
        guard #available(macOS 14.2, *) else { return 0 /* UNKNOWN */ }

        let description = CATapDescription(monoGlobalTapButExcludeProcesses: [])
        description.uuid = UUID()
        description.muteBehavior = .unmuted
        description.isPrivate = true

        var tap = AudioObjectID(kAudioObjectUnknown)
        guard AudioHardwareCreateProcessTap(description, &tap) == noErr,
              tap != kAudioObjectUnknown else {
            return 2 // DENIED — tap creation itself is refused
        }
        defer { AudioHardwareDestroyProcessTap(tap) }

        guard let output = HAL.defaultOutputDevice(),
              let tapUID = HAL.string(tap, kAudioTapPropertyUID) else { return 0 }

        let aggregateDescription: [String: Any] = [
            kAudioAggregateDeviceNameKey: "meeting-record-probe",
            kAudioAggregateDeviceUIDKey: UUID().uuidString,
            kAudioAggregateDeviceMainSubDeviceKey: output.uid,
            kAudioAggregateDeviceSubDeviceListKey: [[String: Any]](),
            kAudioAggregateDeviceIsPrivateKey: true,
            kAudioAggregateDeviceIsStackedKey: false,
            kAudioAggregateDeviceTapAutoStartKey: true,
            kAudioAggregateDeviceTapListKey: [[
                kAudioSubTapUIDKey: tapUID,
                kAudioSubTapDriftCompensationKey: true,
            ]],
        ]
        var aggregate = AudioObjectID(kAudioObjectUnknown)
        guard AudioHardwareCreateAggregateDevice(aggregateDescription as CFDictionary,
                                                &aggregate) == noErr,
              aggregate != kAudioObjectUnknown else { return 0 }
        defer { AudioHardwareDestroyAggregateDevice(aggregate) }

        // A denied tap still yields an input stream, so only whether IO starts
        // distinguishes the two.
        let firstIO = ProbeFirstIO()
        var proc: AudioDeviceIOProcID?
        guard AudioDeviceCreateIOProcID(aggregate, probeIOProc,
                                        Unmanaged.passUnretained(firstIO).toOpaque(),
                                        &proc) == noErr,
              let proc else { return 2 }
        defer { AudioDeviceDestroyIOProcID(aggregate, proc) }

        guard AudioDeviceStart(aggregate, proc) == noErr else { return 2 }
        // Taurscribe patch: AudioDeviceStart can return while coreaudiod is still
        // bringing the tap's IO up ("Starting tap after waiting for writers"
        // after a slow TCC check). Stopping and destroying the aggregate in that
        // window crashed coreaudiod (SIGSEGV) on macOS 26, silencing every app.
        // Wait for the first IO cycle (normally ~20 ms) before tearing down.
        _ = firstIO.fired.wait(timeout: .now() + 1.0)
        AudioDeviceStop(aggregate, proc)
        withExtendedLifetime(firstIO) {}
        return 1 // GRANTED
    }

    /// Trigger the one-time prompt by probing off the main thread.
    ///
    /// Requires `NSAudioCaptureUsageDescription` in the host bundle's Info.plist;
    /// without it the system does not prompt. Returns immediately — poll
    /// `audioCaptureStatus()` for the answer.
    static func requestAudioCapture() -> Int32 {
        guard #available(macOS 14.2, *) else { return -1 /* UNSUPPORTED_OS */ }
        _ = beginProbeIfNeeded()
        return 0
    }

    static func noteAudioCaptureGranted() {
        cacheLock.lock()
        cachedStatus = 1
        cacheLock.unlock()
    }

    /// Starts the one allowed blocking probe and returns a completion semaphore
    /// to the caller that won the race. Other callers observe UNKNOWN immediately.
    private static func beginProbeIfNeeded() -> DispatchSemaphore? {
        cacheLock.lock()
        if cachedStatus != 0 || probeInFlight {
            cacheLock.unlock()
            return nil
        }
        probeInFlight = true
        cacheLock.unlock()

        let completion = DispatchSemaphore(value: 0)
        Thread.detachNewThread {
            let status = probeBlocking()
            cacheLock.lock()
            if status == 1 || (status != 0 && cachedStatus == 0) {
                cachedStatus = status
            }
            probeInFlight = false
            cacheLock.unlock()
            completion.signal()
        }
        return completion
    }

    static func microphoneStatus() -> Int32 {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            return 1
        case .denied, .restricted:
            return 2
        case .notDetermined:
            return 0
        @unknown default:
            return 0
        }
    }

    static func requestMicrophone() -> Int32 {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            return 0
        case .denied, .restricted:
            return 0
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .audio) { _ in }
            return 0
        @unknown default:
            return -9
        }
    }
}

/// Only whether IO starts matters, not the samples.
/// Signals once, on the probe's first IO cycle.
private final class ProbeFirstIO {
    let fired = DispatchSemaphore(value: 0)
    private var once = false
    private let lock = NSLock()
    func signal() {
        lock.lock(); defer { lock.unlock() }
        if !once { once = true; fired.signal() }
    }
}

private let probeIOProc: AudioDeviceIOProc = { _, _, _, _, _, _, client in
    if let client { Unmanaged<ProbeFirstIO>.fromOpaque(client).takeUnretainedValue().signal() }
    return noErr
}
