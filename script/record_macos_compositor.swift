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
    case usage = "Use --preflight, --list-displays or --qa-display DISPLAY_ID SECONDS NEW_ABSOLUTE_DIRECTORY (1–60 seconds)."
    case permission = "Screen Recording is not already authorized for this helper."
    case display = "The explicitly selected QA display is unavailable or changed during recording."
    case geometry = "Use a QA display with even pixel dimensions, at most 3840 per side and 8,294,400 pixels."
    case directory = "The output must be a new directory in an existing local directory."
    case clock = "ScreenCaptureKit returned a missing, invalid or nonmonotonic WindowServer display timestamp."
    case stream = "The capture stream failed or the display became blank or suspended."
    case encoder = "The video encoder was unavailable, fell behind or did not finish the recording."
    case frames = "The capture did not record at least two complete frames."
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
    let method = "composed_desktop"
    let clock = "macos_uptime_raw"
    let displayId: CGDirectDisplayID
    let width: Int
    let height: Int
    let durationLimitSeconds: UInt32
    let frameRateLimit = maximumFrameRate
    let movieTimeScale = movieTimescale
    let capture: Artifact
    let frames: [Frame]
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
        guard sampleBuffer.isValid, let pixels = sampleBuffer.imageBuffer,
            CVPixelBufferGetWidth(pixels) == width, CVPixelBufferGetHeight(pixels) == height
        else {
            failure = .display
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
            failure = .clock
            return
        }
        let time = CMTime(value: movieTime, timescale: movieTimescale)
        guard frames.count < frameLimit, input.isReadyForMoreMediaData,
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
        guard index < frames.count, CMSampleBufferGetNumSamples(sample) == 1
        else { throw CaptureError.encoder }
        let expected = CMTime(value: frames[index].movieTimeValue, timescale: movieTimescale)
        guard CMTimeCompare(CMSampleBufferGetPresentationTimeStamp(sample), expected) == 0
        else { throw CaptureError.encoder }
        index += 1
    }
    guard reader.status == .completed, index == frames.count else { throw CaptureError.encoder }
}

@MainActor
private func capture(displayId: CGDirectDisplayID, duration: UInt32, directory: String) async throws {
    let destination = URL(fileURLWithPath: directory, isDirectory: true)
    let parent = try destination.deletingLastPathComponent().resourceValues(forKeys: [
        .isDirectoryKey, .volumeIsLocalKey,
    ])
    guard parent.isDirectory == true, parent.volumeIsLocal == true
    else { throw CaptureError.directory }
    guard CGPreflightScreenCaptureAccess() else { throw CaptureError.permission }
    guard CGDisplayIsOnline(displayId) != 0 else { throw CaptureError.display }
    _ = NSApplication.shared
    let sources = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
    guard let display = sources.displays.first(where: { $0.displayID == displayId })
    else { throw CaptureError.display }
    let filter = SCContentFilter(display: display, excludingWindows: [])
    filter.includeMenuBar = true
    let scale = CGFloat(filter.pointPixelScale)
    guard let width = Int(exactly: (filter.contentRect.width * scale).rounded(.up)),
        let height = Int(exactly: (filter.contentRect.height * scale).rounded(.up)),
        (2...3840).contains(width), (2...3840).contains(height),
        width.isMultiple(of: 2), height.isMultiple(of: 2), width * height <= 8_294_400
    else { throw CaptureError.geometry }
    _ = umask(0o077)
    guard mkdir(directory, 0o700) == 0 else { throw CaptureError.directory }
    let movie = destination.appendingPathComponent("compositor.mov")
    let originalBounds = CGDisplayBounds(displayId)
    let configuration = SCStreamConfiguration()
    configuration.width = width
    configuration.height = height
    configuration.pixelFormat = kCVPixelFormatType_32BGRA
    configuration.minimumFrameInterval = CMTime(value: 1, timescale: Int32(maximumFrameRate))
    configuration.queueDepth = 3
    configuration.capturesAudio = false
    configuration.captureMicrophone = false
    let recorder = try Recorder(movie: movie, width: width, height: height, duration: duration)
    let stream = SCStream(filter: filter, configuration: configuration, delegate: recorder)
    try stream.addStreamOutput(recorder, type: .screen, sampleHandlerQueue: recorder.queue)
    try await stream.startCapture()
    try await Task.sleep(nanoseconds: UInt64(duration) * nanosecondsPerSecond)
    try await stream.stopCapture()
    let frames = try await recorder.finish()
    guard CGDisplayIsOnline(displayId) != 0, CGDisplayBounds(displayId) == originalBounds
    else { throw CaptureError.display }
    try await validateMovie(movie, frames: frames)
    let receipt = Receipt(
        displayId: displayId, width: width, height: height, durationLimitSeconds: duration,
        capture: .init(path: movie.lastPathComponent, sha256: try sha256(movie)), frames: frames
    )
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    try encoder.encode(receipt).write(to: destination.appendingPathComponent("compositor.json"), options: .atomic)
    print("Recorded \(frames.count) frames. See compositor.json.")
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
        try await capture(displayId: displayId, duration: duration, directory: args[3])
        _ = alarm(0)
    } else {
        throw CaptureError.usage
    }
} catch let error as CaptureError {
    FileHandle.standardError.write(Data((error.rawValue + "\n").utf8))
    exit(EXIT_FAILURE)
} catch {
    FileHandle.standardError.write(Data("Could not complete the compositor recording.\n".utf8))
    exit(EXIT_FAILURE)
}
