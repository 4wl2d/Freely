import AVFoundation
import AppKit
import CoreGraphics
import CoreMedia
import CoreVideo
import CryptoKit
import Darwin
import Foundation
import ScreenCaptureKit

private let movieTimescale: Int32 = 90_000
private let nanosecondsPerSecond: UInt64 = 1_000_000_000
private let maximumFrameRate = 60

private enum CaptureError: String, Error {
    case usage = "Use --preflight, --list-displays, --qa-display DISPLAY_ID SECONDS NEW_ABSOLUTE_DIRECTORY or --qa-preview-window WINDOW_ID PANEL_PID PANEL_EXECUTABLE SECONDS NEW_ABSOLUTE_DIRECTORY (1–60 seconds)."
    case permission = "Screen Recording is not already authorized for this helper."
    case display = "The explicitly selected QA display is unavailable or changed during recording."
    case previewWindow = "The selected window is not owned by the same visible, isolated Freely Preview fixture."
    case previewSession = "The isolated Preview fixture session could not be verified."
    case geometry = "Use a QA display or window with even pixel dimensions, at most 3840 per side and 8,294,400 pixels."
    case directory = "The output must be a new directory in an existing local directory."
    case clock = "ScreenCaptureKit returned a missing, invalid or nonmonotonic WindowServer display timestamp."
    case stream = "The capture stream failed or the display became blank or suspended."
    case encoder = "The video encoder was unavailable, fell behind or did not finish the recording."
    case pts = "The video presentation times or encoded sample count do not match the frame index."
    case frames = "The number of complete frames is outside the recording limits."

    var code: String {
        switch self {
        case .usage: return "arguments"
        case .permission: return "permission"
        case .display, .geometry: return "geometry"
        case .previewWindow: return "window"
        case .previewSession: return "session"
        case .directory: return "output"
        case .clock: return "clock"
        case .stream: return "stream"
        case .encoder: return "encoder"
        case .pts: return "pts"
        case .frames: return "frame_bounds"
        }
    }
}

private struct Frame: Encodable, Sendable {
    let movieTimeValue: Int64
    let displayHostNs: UInt64
    let receivedHostNs: UInt64
}

private struct Receipt: Encodable {
    struct Artifact: Encodable {
        let path: String
        let sha256: String
    }

    let schemaVersion = 1
    let method: String
    let clock = "macos_uptime_raw"
    let displayId: CGDirectDisplayID?
    let previewWindow: PreviewWindowOwner?
    let width: Int
    let height: Int
    let durationLimitSeconds: UInt32
    let frameRateLimit = maximumFrameRate
    let movieTimeScale = movieTimescale
    let capture: Artifact
    let frames: [Frame]
}

private struct PreviewWindowOwner: Encodable, Equatable {
    let windowId: CGWindowID
    let panelPid: pid_t
    let panelLaunchDate: Date
    let panelExecutable: String
    let hostPid: pid_t
    let hostStartSeconds: UInt64
    let hostStartMicroseconds: UInt64
    let runId: String
}

private enum CaptureSource {
    case display(CGDirectDisplayID)
    case previewWindow(PreviewWindow)
}

private struct PreviewWindow {
    let windowId: CGWindowID
    let panelPid: pid_t
    let executable: URL
    private let identifier = "local.freely.rust-preview.panel"

    @MainActor
    func findWindow(in sources: SCShareableContent) throws -> SCWindow {
        let windows = sources.windows.filter {
            $0.windowID == windowId && $0.title == "Freely" && $0.isOnScreen
                && $0.owningApplication?.processID == panelPid
                && $0.owningApplication?.bundleIdentifier == identifier
        }
        guard windows.count == 1, let window = windows.first else { throw CaptureError.previewWindow }
        return window
    }

    @MainActor
    func checkOwner(outputParent: URL) throws -> PreviewWindowOwner {
        let env = ProcessInfo.processInfo.environment
        let fixture = outputParent.appendingPathComponent("synthetic-pcm")
        guard privateDirectory(outputParent), privateDirectory(fixture),
            let runId = env["FREELY_PREVIEW_EVIDENCE_ID"], runId.utf8.count == 32,
            runId.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
            let fixturePath = env["FREELY_PREVIEW_FIXTURE"], fixturePath.hasPrefix("/"),
            URL(fileURLWithPath: fixturePath).resolvingSymlinksInPath().standardizedFileURL.path == fixture.path,
            env["FREELY_PREVIEW_EVIDENCE_MODELS"]?.hasPrefix("/") == true
        else { throw CaptureError.previewSession }
        guard let panel = NSRunningApplication(processIdentifier: panelPid), !panel.isTerminated,
            panel.bundleIdentifier == identifier, panel.executableURL?.resolvingSymlinksInPath().standardizedFileURL == executable,
            let launched = panel.launchDate
        else { throw CaptureError.previewWindow }

        let panelBundle = executable.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let preview = panelBundle.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let expected = preview.appendingPathComponent("Contents/Helpers/FreelyPanel.app/Contents/MacOS/FreelyPanel")
        let launcher = preview.appendingPathComponent("Contents/MacOS/FreelyRustPreview")
        guard expected.path == executable.path,
            Bundle(url: preview)?.bundleIdentifier == "local.freely.rust-preview",
            Bundle(url: preview)?.executableURL?.standardizedFileURL.path == launcher.path,
            launcher.resolvingSymlinksInPath().standardizedFileURL.path == launcher.path,
            Bundle(url: panelBundle)?.bundleIdentifier == identifier
        else { throw CaptureError.previewWindow }
        let runtime = URL(fileURLWithPath: "/private/tmp/freely-qa-\(geteuid())-\(runId)")
        guard privateDirectory(runtime) else { throw CaptureError.previewSession }

        // Status targets only the nonce-scoped host and cannot start the app.
        let process = Process()
        let output = Pipe()
        process.executableURL = launcher
        process.arguments = ["--status"]
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        try process.run()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0,
            let status = try JSONSerialization.jsonObject(with: data) as? [String: Any],
            let fixtureStatus = status["preview_evidence"] as? [String: Any],
            fixtureStatus["run_id"] as? String == runId,
            status["panel_pid"] as? pid_t == panelPid, status["visible"] as? Bool == true,
            let share = status["display_share"] as? [String: Any], share["active"] as? Bool == false,
            let hostPid = status["host_pid"] as? pid_t, hostPid > 0
        else { throw CaptureError.previewSession }
        let host = preview.appendingPathComponent("Contents/Helpers/FreelyHost.app/Contents/MacOS/FreelyHost")
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(hostPid, PROC_PIDTBSDINFO, 0, &info, size) == size,
            info.pbi_uid == geteuid(), info.pbi_pid == UInt32(hostPid), info.pbi_start_tvsec > 0,
            info.pbi_start_tvusec < 1_000_000,
            processPath(hostPid) == host.path, !panel.isTerminated, panel.launchDate == launched
        else { throw CaptureError.previewSession }
        return PreviewWindowOwner(
            windowId: windowId, panelPid: panelPid, panelLaunchDate: launched, panelExecutable: executable.path,
            hostPid: hostPid, hostStartSeconds: info.pbi_start_tvsec, hostStartMicroseconds: info.pbi_start_tvusec,
            runId: runId
        )
    }
}

private func privateDirectory(_ url: URL) -> Bool {
    var info = stat()
    return lstat(url.path, &info) == 0 && info.st_mode & S_IFMT == S_IFDIR
        && info.st_uid == geteuid() && info.st_mode & 0o077 == 0
}

private func processPath(_ pid: pid_t) -> String? {
    var buffer = [UInt8](repeating: 0, count: 4 * Int(MAXPATHLEN))
    let count = buffer.withUnsafeMutableBytes { proc_pidpath(pid, $0.baseAddress, UInt32($0.count)) }
    guard count > 0, let end = buffer.firstIndex(of: 0),
        let path = String(bytes: buffer[..<end], encoding: .utf8), path.hasPrefix("/")
    else { return nil }
    return URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
}

private final class Recorder: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    let queue = DispatchQueue(label: "Freely QA compositor")
    private let writer: AVAssetWriter
    private let input: AVAssetWriterInput
    private let adaptor: AVAssetWriterInputPixelBufferAdaptor
    private let width: Int
    private let height: Int
    private let timebase: mach_timebase_info_data_t
    private let startHostNs: UInt64
    private let stopHostNs: UInt64
    private let frameLimit: Int
    // Accessed only on the serial sample queue, including shutdown.
    private var frames: [Frame] = []
    private var failure: CaptureError?
    private var accepting = true

    init(movie: URL, width: Int, height: Int, duration: UInt32) throws {
        var timebase = mach_timebase_info_data_t()
        guard mach_timebase_info(&timebase) == KERN_SUCCESS, timebase.numer > 0, timebase.denom > 0
        else { throw CaptureError.clock }
        self.timebase = timebase
        self.width = width
        self.height = height
        let writer = try AVAssetWriter(outputURL: movie, fileType: .mov)
        writer.movieTimeScale = movieTimescale
        let input = AVAssetWriterInput(
            mediaType: .video,
            outputSettings: [
                AVVideoCodecKey: AVVideoCodecType.h264,
                AVVideoWidthKey: width,
                AVVideoHeightKey: height,
                AVVideoCompressionPropertiesKey: [
                    AVVideoAverageBitRateKey: max(8_000_000, width * height * 4),
                    AVVideoAllowFrameReorderingKey: false,
                ] as [String: Any],
            ])
        input.mediaTimeScale = movieTimescale
        input.expectsMediaDataInRealTime = true
        let adaptor = AVAssetWriterInputPixelBufferAdaptor(
            assetWriterInput: input, sourcePixelBufferAttributes: nil
        )
        guard writer.canAdd(input) else { throw CaptureError.encoder }
        writer.add(input)
        guard writer.startWriting() else { throw CaptureError.encoder }
        writer.startSession(atSourceTime: .zero)
        self.writer = writer
        self.input = input
        self.adaptor = adaptor
        startHostNs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
        stopHostNs = startHostNs + UInt64(duration) * nanosecondsPerSecond
        frameLimit = Int(duration) * maximumFrameRate + 1
        super.init()
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        queue.async { self.failure = .stream }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard accepting, failure == nil, type == .screen else { return }
        let received = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
        guard
            let metadata =
                (CMSampleBufferGetSampleAttachmentsArray(
                    sampleBuffer, createIfNecessary: false
                ) as? [[SCStreamFrameInfo: Any]])?.first,
            let statusValue = metadata[.status] as? Int,
            let status = SCFrameStatus(rawValue: statusValue)
        else {
            failure = .stream
            return
        }
        if status == .blank || status == .suspended {
            failure = .stream
        }
        // Idle/start/stop notices do not establish visibility of a new complete frame.
        guard status == .complete else { return }
        guard sampleBuffer.isValid, let pixels = sampleBuffer.imageBuffer else {
            failure = .stream
            return
        }
        guard CVPixelBufferGetWidth(pixels) == width, CVPixelBufferGetHeight(pixels) == height else {
            failure = .geometry
            return
        }
        guard let ticks = metadata[.displayTime] as? UInt64, ticks > 0,
            let displayed = displayNanoseconds(ticks),
            displayed <= received + nanosecondsPerSecond
        else {
            failure = .clock
            return
        }
        guard displayed >= startHostNs, displayed <= stopHostNs else { return }
        let origin = frames.first?.displayHostNs ?? displayed
        if let previous = frames.last, displayed <= previous.displayHostNs {
            failure = .clock
            return
        }
        let elapsed = displayed - origin
        let movieTime = Int64(elapsed * UInt64(movieTimescale) / nanosecondsPerSecond)
        if let previous = frames.last, movieTime <= previous.movieTimeValue {
            failure = .pts
            return
        }
        guard frames.count < frameLimit else {
            failure = .frames
            return
        }
        let time = CMTime(value: movieTime, timescale: movieTimescale)
        guard input.isReadyForMoreMediaData,
            adaptor.append(pixels, withPresentationTime: time)
        else {
            failure = .encoder
            return
        }
        frames.append(Frame(movieTimeValue: movieTime, displayHostNs: displayed, receivedHostNs: received))
        if frames.count == 1 {
            FileHandle.standardOutput.write(Data("READY macos_uptime_raw \(displayed)\n".utf8))
        }
    }

    func finish() async throws -> [Frame] {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                self.accepting = false
                if let failure = self.failure {
                    self.writer.cancelWriting()
                    continuation.resume(throwing: failure)
                } else if self.frames.count < 2 {
                    self.writer.cancelWriting()
                    continuation.resume(throwing: CaptureError.frames)
                } else {
                    let frames = self.frames
                    self.input.markAsFinished()
                    self.writer.finishWriting {
                        self.queue.async {
                            if self.writer.status == .completed, self.failure == nil {
                                continuation.resume(returning: frames)
                            } else {
                                continuation.resume(throwing: self.failure ?? CaptureError.encoder)
                            }
                        }
                    }
                }
            }
        }
    }

    private func displayNanoseconds(_ ticks: UInt64) -> UInt64? {
        let product = ticks.multipliedFullWidth(by: UInt64(timebase.numer))
        let denominator = UInt64(timebase.denom)
        guard product.high < denominator else { return nil }
        return denominator.dividingFullWidth(product).quotient
    }
}

private func listDisplays() throws {
    var count: UInt32 = 0
    guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0
    else { throw CaptureError.display }
    let capacity = count
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(capacity))
    guard CGGetActiveDisplayList(capacity, &ids, &count) == .success
    else { throw CaptureError.display }
    for id in ids.prefix(Int(count)) {
        let bounds = CGDisplayBounds(id)
        print("\(id) \(CGDisplayPixelsWide(id))x\(CGDisplayPixelsHigh(id)) at (\(bounds.minX), \(bounds.minY))")
    }
}

private func sha256(_ url: URL) throws -> String {
    let reader = try FileHandle(forReadingFrom: url)
    defer { try? reader.close() }
    var hash = SHA256()
    while let chunk = try reader.read(upToCount: 1024 * 1024), !chunk.isEmpty {
        hash.update(data: chunk)
    }
    return hash.finalize().map { String(format: "%02x", $0) }.joined()
}

private func validateMovie(_ movie: URL, frames: [Frame]) async throws {
    // Read the encoded track without decoding pixels or estimating a frame rate.
    let asset = AVURLAsset(url: movie)
    let video = try await asset.loadTracks(withMediaType: .video)
    let audio = try await asset.loadTracks(withMediaType: .audio)
    guard video.count == 1, audio.isEmpty, let track = video.first else { throw CaptureError.encoder }
    let reader = try AVAssetReader(asset: asset)
    let samples = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
    samples.alwaysCopiesSampleData = false
    guard reader.canAdd(samples) else { throw CaptureError.encoder }
    reader.add(samples)
    guard reader.startReading() else { throw CaptureError.encoder }
    var index = 0
    while let sample = samples.copyNextSampleBuffer() {
        let count = CMSampleBufferGetNumSamples(sample)
        // The reader can deliver track markers that contain no encoded video sample.
        if count == 0 { continue }
        guard index < frames.count, count == 1 else { throw CaptureError.pts }
        let expected = CMTime(value: frames[index].movieTimeValue, timescale: movieTimescale)
        guard CMTimeCompare(CMSampleBufferGetPresentationTimeStamp(sample), expected) == 0
        else { throw CaptureError.pts }
        index += 1
    }
    guard reader.status == .completed else { throw CaptureError.encoder }
    guard index == frames.count else { throw CaptureError.pts }
}

@MainActor
private func capture(source: CaptureSource, duration: UInt32, directory: String) async throws {
    let requestedDestination = URL(fileURLWithPath: directory, isDirectory: true)
    let parent = try requestedDestination.deletingLastPathComponent().resourceValues(forKeys: [
        .isDirectoryKey, .volumeIsLocalKey,
    ])
    guard parent.isDirectory == true, parent.volumeIsLocal == true
    else { throw CaptureError.directory }
    guard CGPreflightScreenCaptureAccess() else { throw CaptureError.permission }
    if case let .display(displayId) = source, CGDisplayIsOnline(displayId) == 0 {
        throw CaptureError.display
    }
    _ = NSApplication.shared
    let filter: SCContentFilter
    let previewOwner: PreviewWindowOwner?
    let displayId: CGDirectDisplayID?
    let destination: URL
    let validation: @MainActor () async throws -> Void
    switch source {
    case let .display(selected):
        let sources = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard let display = sources.displays.first(where: { $0.displayID == selected })
        else { throw CaptureError.display }
        filter = SCContentFilter(display: display, excludingWindows: [])
        filter.includeMenuBar = true
        previewOwner = nil
        displayId = selected
        destination = requestedDestination
        let bounds = CGDisplayBounds(selected)
        validation = {
            guard CGDisplayIsOnline(selected) != 0, CGDisplayBounds(selected) == bounds
            else { throw CaptureError.display }
        }
    case let .previewWindow(selected):
        let outputParent = requestedDestination.deletingLastPathComponent()
            .resolvingSymlinksInPath().standardizedFileURL
        destination = outputParent.appendingPathComponent(requestedDestination.lastPathComponent, isDirectory: true)
        let owner = try selected.checkOwner(outputParent: outputParent)
        let sources = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        let window = try selected.findWindow(in: sources)
        filter = SCContentFilter(desktopIndependentWindow: window)
        previewOwner = owner
        displayId = nil
        validation = {
            guard CGPreflightScreenCaptureAccess() else { throw CaptureError.permission }
            let currentSources = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
            let currentWindow = try selected.findWindow(in: currentSources)
            let currentFilter = SCContentFilter(desktopIndependentWindow: currentWindow)
            guard currentFilter.contentRect.size == filter.contentRect.size,
                currentFilter.pointPixelScale == filter.pointPixelScale
            else { throw CaptureError.geometry }
            guard try selected.checkOwner(outputParent: outputParent) == owner
            else { throw CaptureError.previewSession }
        }
    }
    let scale = CGFloat(filter.pointPixelScale)
    guard let width = Int(exactly: (filter.contentRect.width * scale).rounded(.up)),
        let height = Int(exactly: (filter.contentRect.height * scale).rounded(.up)),
        (2...3840).contains(width), (2...3840).contains(height),
        width.isMultiple(of: 2), height.isMultiple(of: 2), width * height <= 8_294_400
    else { throw CaptureError.geometry }
    _ = umask(0o077)
    guard mkdir(destination.path, 0o700) == 0 else { throw CaptureError.directory }
    let basename = previewOwner == nil ? "compositor" : "window"
    let movie = destination.appendingPathComponent("\(basename).mov")
    let configuration = SCStreamConfiguration()
    configuration.width = width
    configuration.height = height
    configuration.pixelFormat = kCVPixelFormatType_32BGRA
    configuration.minimumFrameInterval = CMTime(value: 1, timescale: Int32(maximumFrameRate))
    configuration.queueDepth = 3
    configuration.capturesAudio = false
    configuration.captureMicrophone = false
    if previewOwner != nil {
        configuration.showsCursor = false
        configuration.includeChildWindows = false
        configuration.ignoreShadowsSingleWindow = true
        try await validation()
    }
    let recorder = try Recorder(movie: movie, width: width, height: height, duration: duration)
    let stream = SCStream(filter: filter, configuration: configuration, delegate: recorder)
    try stream.addStreamOutput(recorder, type: .screen, sampleHandlerQueue: recorder.queue)
    try await stream.startCapture()
    try await Task.sleep(nanoseconds: UInt64(duration) * nanosecondsPerSecond)
    try await stream.stopCapture()
    let frames = try await recorder.finish()
    try await validation()
    try await validateMovie(movie, frames: frames)
    let receipt = Receipt(
        method: previewOwner == nil ? "composed_desktop" : "owned_preview_window",
        displayId: displayId, previewWindow: previewOwner, width: width, height: height, durationLimitSeconds: duration,
        capture: .init(path: movie.lastPathComponent, sha256: try sha256(movie)), frames: frames
    )
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    try encoder.encode(receipt).write(to: destination.appendingPathComponent("\(basename).json"), options: .atomic)
    print("Recorded \(frames.count) frames. See \(basename).json.")
}

private func reportPreviewWindowFailure(_ error: CaptureError) {
    if CommandLine.arguments.dropFirst().first == "--qa-preview-window" {
        FileHandle.standardOutput.write(Data("FAILED \(error.code)\n".utf8))
    }
}

do {
    let args = Array(CommandLine.arguments.dropFirst())
    if args == ["--preflight"] {
        print("screenRecordingAuthorized=\(CGPreflightScreenCaptureAccess())")
    } else if args == ["--list-displays"] {
        try listDisplays()
    } else if args.count == 4, args[0] == "--qa-display",
        let displayId = CGDirectDisplayID(args[1]), displayId > 0,
        let duration = UInt32(args[2]), (1...60).contains(duration), args[3].hasPrefix("/")
    {
        _ = alarm(duration + 20)
        try await capture(source: .display(displayId), duration: duration, directory: args[3])
        _ = alarm(0)
    } else if args.count == 6, args[0] == "--qa-preview-window",
        let windowId = CGWindowID(args[1]), windowId > 0, let panelPid = pid_t(args[2]), panelPid > 0,
        args[3].hasPrefix("/"), let duration = UInt32(args[4]), (1...60).contains(duration), args[5].hasPrefix("/")
    {
        let executable = URL(fileURLWithPath: args[3]).resolvingSymlinksInPath().standardizedFileURL
        let window = PreviewWindow(windowId: windowId, panelPid: panelPid, executable: executable)
        _ = alarm(duration + 20)
        try await capture(source: .previewWindow(window), duration: duration, directory: args[5])
        _ = alarm(0)
    } else {
        throw CaptureError.usage
    }
} catch let error as CaptureError {
    reportPreviewWindowFailure(error)
    FileHandle.standardError.write(Data((error.rawValue + "\n").utf8))
    exit(EXIT_FAILURE)
} catch {
    if (error as NSError).domain == SCStreamErrorDomain {
        reportPreviewWindowFailure(.stream)
    }
    FileHandle.standardError.write(Data("Could not complete the compositor recording.\n".utf8))
    exit(EXIT_FAILURE)
}
