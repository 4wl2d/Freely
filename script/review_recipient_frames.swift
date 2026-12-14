import CoreGraphics
import CryptoKit
import Darwin
import Foundation
import ImageIO
import UniformTypeIdentifiers
import Vision

private let maximumPlanBytes = 256 * 1024
private let maximumFrameBytes = 16 * 1024 * 1024
private let maximumFrames = 96
private let maximumMarkers = 32

private enum EvidenceError: String, Error {
    case arguments = "Use --plan /absolute/private/recipient-review.json [--output /absolute/private/new-report.json]"
    case read = "Could not read a nonempty evidence file within the size limit."
    case plan = "Invalid recipient frame review plan."
    case path = "Frame paths must resolve inside the private plan directory."
    case integrity = "A frame SHA-256 does not match the plan."
    case image = "Expected one PNG or JPEG frame within the image size limit."
    case recognize = "Offline text recognition could not review a frame."
    case publish = "Could not publish a new private recipient review report."
}

private enum Phase: String, Codable {
    case fullDisplayBeforeHide = "full_display_before_hide"
    case fullDisplayAfterHide = "full_display_after_hide"
    case presentationBeforeApproval = "presentation_before_approval"
    case presentationAfterApproval = "presentation_after_approval"
    case presentationAfterClear = "presentation_after_clear"
}

private struct Frame: Decodable {
    let phase: Phase
    let frameTimeNs: UInt64
    let path: String
    let sha256: String
    let expected: [Int]
    let absent: [Int]
}

private struct Plan: Decodable {
    let schemaVersion: Int
    let declaredRecordingSha256: String?
    let markers: [String]
    let frames: [Frame]
}

private enum Detection: String, Encodable {
    case recognized
    case ambiguous
    case unrecognized
}

private enum Expectation: String, Encodable {
    case present
    case absent
}

private enum Result: String, Encodable {
    case passed
    case failed
    case inconclusive
}

private struct MarkerCheck: Encodable {
    let markerIndex: Int
    let expectation: Expectation
    let detection: Detection
    let result: Result
}

private struct FrameReview: Encodable {
    let phase: Phase
    let frameTimeNs: UInt64
    let frameSha256: String
    let checks: [MarkerCheck]
}

private struct Report: Encodable {
    let schemaVersion = 1
    let scope = "sampled_recipient_marker_ocr"
    let planSha256: String
    let declaredRecordingSha256: String?
    let frames: [FrameReview]
    let sampledMarkerChecksPassed: Bool
}

private func readFile(_ url: URL, maximumBytes: Int) throws -> Data {
    let fd = open(url.path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
    guard fd >= 0 else { throw EvidenceError.read }
    let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    var metadata = stat()
    guard fstat(fd, &metadata) == 0, (metadata.st_mode & mode_t(S_IFMT)) == mode_t(S_IFREG),
        metadata.st_size > 0, metadata.st_size <= Int64(maximumBytes),
        let bytes = try file.read(upToCount: maximumBytes + 1),
        !bytes.isEmpty, bytes.count <= maximumBytes
    else { throw EvidenceError.read }
    return bytes
}

private func frameURL(_ path: String, directory: URL) throws -> URL {
    let components = path.split(separator: "/", omittingEmptySubsequences: false)
    guard !path.isEmpty, !path.utf8.contains(0),
        components.allSatisfy({ !$0.isEmpty && $0 != ".." && $0 != "." })
    else { throw EvidenceError.path }
    let url = directory.appendingPathComponent(path).resolvingSymlinksInPath()
    let prefix = directory.path.hasSuffix("/") ? directory.path : directory.path + "/"
    guard url.path.hasPrefix(prefix) else { throw EvidenceError.path }
    return url
}

private func hash(_ bytes: Data) -> String {
    SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
}

private func isSHA256(_ value: String) -> Bool {
    value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
}

private func words(_ text: String) -> [Substring] {
    text.lowercased().split { !$0.isASCII || !($0.isLetter || $0.isNumber) }
}

private func matches(_ marker: [Substring], in line: [Substring]) -> Bool {
    guard line.count >= marker.count else { return false }
    return (0...(line.count - marker.count)).contains { start in
        line[start..<start + marker.count].elementsEqual(marker)
    }
}

private func validate(_ plan: Plan) throws -> [[Substring]] {
    let markers = plan.markers.map(words)
    guard plan.schemaVersion == 1,
        plan.declaredRecordingSha256.map(isSHA256) ?? true,
        (1...maximumMarkers).contains(markers.count),
        (1...maximumFrames).contains(plan.frames.count),
        plan.markers.allSatisfy({ marker in
            marker.utf8.count <= 96 && marker.utf8.allSatisfy { (32...126).contains($0) }
        }),
        markers.allSatisfy({ !$0.isEmpty }),
        Set(markers.map { $0.joined(separator: " ") }).count == markers.count
    else { throw EvidenceError.plan }

    var previousTime: UInt64?
    for frame in plan.frames {
        let expected = Set(frame.expected)
        let absent = Set(frame.absent)
        guard !expected.isEmpty,
            previousTime.map({ $0 < frame.frameTimeNs }) ?? true,
            isSHA256(frame.sha256),
            expected.count == frame.expected.count,
            absent.count == frame.absent.count,
            expected.isDisjoint(with: absent),
            expected.union(absent).allSatisfy({ markers.indices.contains($0) })
        else { throw EvidenceError.plan }
        previousTime = frame.frameTimeNs
    }
    return markers
}

private func detect(_ markers: [[Substring]], in bytes: Data) throws -> [Detection] {
    guard let source = CGImageSourceCreateWithData(bytes as CFData, nil),
        let type = CGImageSourceGetType(source),
        [UTType.png.identifier, UTType.jpeg.identifier].contains(type as String),
        CGImageSourceGetCount(source) == 1,
        let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [String: Any],
        let width = properties[kCGImagePropertyPixelWidth as String] as? Int,
        let height = properties[kCGImagePropertyPixelHeight as String] as? Int,
        (1...4096).contains(width), (1...4096).contains(height), width * height <= 8_847_360,
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
    else { throw EvidenceError.image }

    let orientation =
        (properties[kCGImagePropertyOrientation as String] as? UInt32)
        .flatMap(CGImagePropertyOrientation.init(rawValue:)) ?? .up
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.recognitionLanguages = ["en-US"]
    request.usesLanguageCorrection = false
    do {
        try VNImageRequestHandler(cgImage: image, orientation: orientation, options: [:]).perform([request])
    } catch {
        throw EvidenceError.recognize
    }
    var detections = Array(repeating: Detection.unrecognized, count: markers.count)
    for observation in request.results ?? [] {
        let candidates = observation.topCandidates(3).map { words($0.string) }
        guard let primary = candidates.first else { continue }
        for index in markers.indices where detections[index] != .recognized {
            if matches(markers[index], in: primary) {
                detections[index] = .recognized
            } else if candidates.dropFirst().contains(where: { matches(markers[index], in: $0) }) {
                detections[index] = .ambiguous
            }
        }
    }
    return detections
}

private func checks(for frame: Frame, detections: [Detection]) -> [MarkerCheck] {
    let controlsRecognized = frame.expected.allSatisfy { detections[$0] == .recognized }
    let expected = frame.expected.map { index in
        let detection = detections[index]
        let result: Result
        switch detection {
        case .recognized: result = .passed
        case .ambiguous: result = .inconclusive
        case .unrecognized: result = .failed
        }
        return MarkerCheck(markerIndex: index, expectation: .present, detection: detection, result: result)
    }
    let absent = frame.absent.map { index in
        let detection = detections[index]
        let result: Result
        switch detection {
        case .recognized: result = .failed
        case .ambiguous: result = .inconclusive
        case .unrecognized: result = controlsRecognized ? .passed : .inconclusive
        }
        return MarkerCheck(markerIndex: index, expectation: .absent, detection: detection, result: result)
    }
    return expected + absent
}

private func review(_ planURL: URL) throws -> Report {
    let rawPlan = try readFile(planURL, maximumBytes: maximumPlanBytes)
    let plan: Plan
    do {
        plan = try JSONDecoder().decode(Plan.self, from: rawPlan)
    } catch {
        throw EvidenceError.plan
    }
    let markers = try validate(plan)
    let directory = planURL.deletingLastPathComponent().resolvingSymlinksInPath()
    let frames = try plan.frames.map { frame in
        try autoreleasepool {
            let url = try frameURL(frame.path, directory: directory)
            let bytes = try readFile(url, maximumBytes: maximumFrameBytes)
            let digest = hash(bytes)
            guard digest == frame.sha256 else { throw EvidenceError.integrity }
            return FrameReview(
                phase: frame.phase, frameTimeNs: frame.frameTimeNs, frameSha256: digest,
                checks: checks(for: frame, detections: try detect(markers, in: bytes))
            )
        }
    }
    return Report(
        planSha256: hash(rawPlan), declaredRecordingSha256: plan.declaredRecordingSha256, frames: frames,
        sampledMarkerChecksPassed: frames.allSatisfy { frame in frame.checks.allSatisfy { $0.result == .passed } }
    )
}

private func publish(_ bytes: Data, to destination: URL) throws {
    let temporary = destination.deletingLastPathComponent()
        .appendingPathComponent(".freely-recipient-\(UUID().uuidString)")
    let fd = open(temporary.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
    guard fd >= 0 else { throw EvidenceError.publish }
    let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    defer {
        try? file.close()
        _ = unlink(temporary.path)
    }
    do {
        try file.write(contentsOf: bytes)
        try file.synchronize()
    } catch {
        throw EvidenceError.publish
    }
    guard link(temporary.path, destination.path) == 0 else { throw EvidenceError.publish }
}

do {
    let args = Array(CommandLine.arguments.dropFirst())
    guard args.count == 2 || (args.count == 4 && args[2] == "--output"),
        args[0] == "--plan", args[1].hasPrefix("/"), !args[1].utf8.contains(0)
    else { throw EvidenceError.arguments }
    let output = args.count == 4 ? args[3] : nil
    guard output.map({ $0.hasPrefix("/") && !$0.utf8.contains(0) }) ?? true
    else { throw EvidenceError.arguments }
    _ = alarm(120)
    let report = try review(URL(fileURLWithPath: args[1]))
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
    var bytes = try encoder.encode(report)
    bytes.append(10)
    if let output {
        try publish(bytes, to: URL(fileURLWithPath: output))
    } else {
        FileHandle.standardOutput.write(bytes)
    }
    _ = alarm(0)
    exit(report.sampledMarkerChecksPassed ? 0 : 1)
} catch let error as EvidenceError {
    FileHandle.standardError.write(Data((error.rawValue + "\n").utf8))
    exit(2)
} catch {
    FileHandle.standardError.write(Data("The private recipient evidence review could not be completed.\n".utf8))
    exit(2)
}
