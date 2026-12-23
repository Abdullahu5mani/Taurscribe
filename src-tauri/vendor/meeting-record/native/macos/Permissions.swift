import AVFoundation
import CoreAudio
import Foundation

/// Audio-capture permission handling for CoreAudio process taps.
///
/// Taps are gated by `kTCCServiceAudioCapture` — a separate TCC service from
/// microphone and from screen recording, surfaced in System Settings under
/// "Screen & System Audio Recording".
///
/// Taurscribe patch: the answer comes from TCC itself. The original probe built
/// a throwaway tap and called it allowed if IO started, but macOS 26 runs a
/// refused tap too and feeds it silence, so a refusal read as "granted" (seen
/// 2026-12-23). The probe also showed the prompt on a mere status check. It is
/// kept only for a macOS without the TCC functions.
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

    private typealias Preflight = @convention(c) (CFString, CFDictionary?) -> Int
    private typealias Request = @convention(c) (CFString, CFDictionary?, @escaping @convention(block) (Bool) -> Void) -> Void
    private static let tcc = dlopen("/System/Library/PrivateFrameworks/TCC.framework/TCC", RTLD_NOW)
    private static let preflight: Preflight? = symbol("TCCAccessPreflight")
    private static let request: Request? = symbol("TCCAccessRequest")
    private static let service = "kTCCServiceAudioCapture" as CFString

    private static func symbol<T>(_ name: String) -> T? {
        guard let tcc, let found = dlsym(tcc, name) else { return nil }
        return unsafeBitCast(found, to: T.self)
    }

    /// Returns GRANTED or DENIED when macOS has an answer, UNKNOWN when it has
    /// not asked yet. Never prompts, except through the old probe, which waits
    /// up to `timeout`.
    static func audioCaptureStatus(timeout: TimeInterval = 1.5) -> Int32 {
        if request != nil, let preflight {
            switch preflight(service, nil) {
            case 0: return 1
            case 1: return 2
            default: break // not asked, or answered since this process first looked
            }
            cacheLock.lock()
            defer { cacheLock.unlock() }
            return cachedStatus
        }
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
        guard preflight != nil, let request else {
            _ = beginProbeIfNeeded()
            return 0
        }
        request(service, nil) { granted in
            cacheLock.lock()
            cachedStatus = granted ? 1 : 2
            cacheLock.unlock()
        }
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
