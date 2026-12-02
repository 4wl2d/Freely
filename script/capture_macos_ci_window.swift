import AppKit
import CoreGraphics
import Darwin
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers
import Vision

private enum FixtureScene: String, Encodable {
    case meeting
    case answer
    case connectionError = "connection-error"
    case presentation

    func isVisible(in image: CGImage) throws -> Bool {
        let request = VNRecognizeTextRequest()
        request.recognitionLanguages = ["en-US"]
        request.usesLanguageCorrection = false
        try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
        let lines = (request.results ?? []).compactMap {
            $0.topCandidates(1).first?.string.lowercased()
        }
        let text = lines.joined(separator: " ")
        switch self {
        case .meeting:
            return text.contains("listening") && (lines.contains("end") || text.contains("end meeting"))
        case .answer:
            return text.contains("preview fixture answer") || text.contains("preview fixture row")
        case .connectionError:
            return text.contains("connection was interrupted")
        case .presentation:
            return text.contains("approved fixture presentation answer") && hasFixtureFrame(image)
        }
    }
}

private struct FixtureCapture: Encodable {
    let windowId: CGWindowID
    let width: Int
    let height: Int
    let scene: FixtureScene
}

private enum Unavailable: String, Error {
    case runner = "Window evidence requires a GitHub-hosted runner."
    case arguments = "Expected the authenticated panel PID, mounted helper executable and PNG path."
    case permission = "Screen Recording is not already authorized for the screenshot helper."
    case identity = "The mounted Freely panel process could not be identified."
    case window = "ScreenCaptureKit did not report a unique on-screen Freely panel window."
    case geometry = "ScreenCaptureKit did not report usable Freely window dimensions."
    case content = "The captured Freely client has no visible interior detail."
    case changed = "The Freely panel process or window changed during capture."
    case state = "The captured preview did not visibly show the requested fixture state."
    case encode = "The Freely window image could not be encoded as PNG."
}

@MainActor
private func panelLaunchDate(_ pid: pid_t, executable: URL, identifier: String) -> Date? {
    guard let running = NSRunningApplication(processIdentifier: pid),
          !running.isTerminated,
          running.bundleIdentifier == identifier,
          running.executableURL?.resolvingSymlinksInPath().standardizedFileURL == executable
    else { return nil }
    return running.launchDate
}

@MainActor
private func panelWindow(_ pid: pid_t, identifier: String, title: String) async throws -> SCWindow {
    let content = try await SCShareableContent.excludingDesktopWindows(
        true, onScreenWindowsOnly: true
    )
    let windows = content.windows.filter {
        $0.isOnScreen && $0.title == title && $0.windowID != 0
            && $0.owningApplication?.processID == pid
            && $0.owningApplication?.bundleIdentifier == identifier
    }
    guard windows.count == 1, let window = windows.first else { throw Unavailable.window }
    return window
}

private func hasFixtureFrame(_ image: CGImage) -> Bool {
    let width = 16
    let height = 8
    let rowBytes = width * 4
    var pixels = [UInt8](repeating: 0, count: rowBytes * height)
    return pixels.withUnsafeMutableBytes { buffer in
        guard let context = CGContext(
            data: buffer.baseAddress, width: width, height: height,
            bitsPerComponent: 8, bytesPerRow: rowBytes, space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return false }
        context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        let bytes = buffer.bindMemory(to: UInt8.self)
        let left = (height / 2) * rowBytes + (width / 4) * 4
        let right = (height / 2) * rowBytes + (width * 3 / 4) * 4
        let green = Int(bytes[left + 1])
        let blue = Int(bytes[right + 2])
        return green > max(Int(bytes[left]), Int(bytes[left + 2])) + 32
            && blue > max(Int(bytes[right]), Int(bytes[right + 1])) + 32
    }
}

private func hasInteriorDetail(_ image: CGImage) -> Bool {
    let size = 64
    let rowBytes = size * 4
    var pixels = [UInt8](repeating: 0, count: rowBytes * size)
    return pixels.withUnsafeMutableBytes { buffer in
        guard let context = CGContext(
            data: buffer.baseAddress, width: size, height: size,
            bitsPerComponent: 8, bytesPerRow: rowBytes, space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return false }
        context.draw(image, in: CGRect(x: 0, y: 0, width: size, height: size))
        let bytes = buffer.bindMemory(to: UInt8.self)
        var rowsWithDetail = 0
        for y in 6..<(size - 6) {
            for x in 6..<(size - 7) {
                let index = y * rowBytes + x * 4
                let difference = (0..<3).reduce(0) {
                    $0 + abs(Int(bytes[index + $1]) - Int(bytes[index + 4 + $1]))
                }
                if difference >= 64 {
                    rowsWithDetail += 1
                    break
                }
            }
            if rowsWithDetail >= 4 { return true }
        }
        return false
    }
}

@MainActor
private func capturePanel(
    pid: pid_t, executable: URL, destination: URL, fixture: FixtureScene?
) async throws -> FixtureCapture? {
    // This process checks its own existing grant. It never asks macOS for permission.
    guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
    let isPresentation = fixture == .presentation
    let title = isPresentation ? "Freely Presentation" : "Freely"
    let identifier = isPresentation
        ? "local.freely.rust-preview.session"
        : (fixture == nil ? "local.freely.app.panel" : "local.freely.rust-preview.panel")
    guard let launched = panelLaunchDate(pid, executable: executable, identifier: identifier) else {
        throw Unavailable.identity
    }
    // The standalone helper must connect to the window server before creating the filter.
    _ = NSApplication.shared
    let clock = ContinuousClock()
    let windowDeadline = clock.now + .seconds(4)
    var candidate: SCWindow?
    while candidate == nil {
        do {
            candidate = try await panelWindow(pid, identifier: identifier, title: title)
        } catch Unavailable.window where isPresentation && clock.now < windowDeadline {
            try await Task.sleep(for: .milliseconds(100))
        }
    }
    guard let window = candidate else { throw Unavailable.window }
    let filter = SCContentFilter(desktopIndependentWindow: window)
    let scale = CGFloat(filter.pointPixelScale)
    let width = (filter.contentRect.width * scale).rounded(.up)
    let height = (filter.contentRect.height * scale).rounded(.up)
    guard let pixelWidth = Int(exactly: width), pixelWidth > 0,
          let pixelHeight = Int(exactly: height), pixelHeight > 0
    else { throw Unavailable.geometry }

    let configuration = SCStreamConfiguration()
    configuration.width = pixelWidth
    configuration.height = pixelHeight
    configuration.showsCursor = false
    configuration.capturesAudio = false
    configuration.includeChildWindows = false
    configuration.ignoreShadowsSingleWindow = true
    let deadline = clock.now + .seconds(4)
    var image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
    if let fixture {
        while try !fixture.isVisible(in: image) {
            guard clock.now < deadline else { throw Unavailable.state }
            try await Task.sleep(for: .milliseconds(100))
            image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
        }
    }
    guard hasInteriorDetail(image) else { throw Unavailable.content }

    guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
    let currentWindow = try await panelWindow(pid, identifier: identifier, title: title)
    guard currentWindow.windowID == window.windowID,
          panelLaunchDate(pid, executable: executable, identifier: identifier) == launched
    else { throw Unavailable.changed }
    guard let encoder = CGImageDestinationCreateWithURL(
        destination as CFURL, UTType.png.identifier as CFString, 1, nil
    ) else { throw Unavailable.encode }
    CGImageDestinationAddImage(encoder, image, nil)
    guard CGImageDestinationFinalize(encoder) else { throw Unavailable.encode }
    return fixture.map {
        FixtureCapture(windowId: window.windowID, width: image.width, height: image.height, scene: $0)
    }
}

do {
    guard ProcessInfo.processInfo.environment["FREELY_CI_RUNNER_ENVIRONMENT"] == "github-hosted"
    else { throw Unavailable.runner }
    var args = Array(CommandLine.arguments.dropFirst())
    let fixture: FixtureScene?
    if args.count == 5, args[0] == "--preview-fixture", let requested = FixtureScene(rawValue: args[1]) {
        fixture = requested
        args.removeFirst(2)
    } else {
        fixture = nil
    }
    guard args.count == 3, let pid = pid_t(args[0]), pid > 0
    else { throw Unavailable.arguments }
    let executable = URL(fileURLWithPath: args[1])
        .resolvingSymlinksInPath().standardizedFileURL
    let destination = URL(fileURLWithPath: args[2])
    _ = alarm(15)
    if let receipt = try await capturePanel(pid: pid, executable: executable, destination: destination, fixture: fixture) {
        let data = try JSONEncoder().encode(receipt)
        print(String(decoding: data, as: UTF8.self))
    }
    _ = alarm(0)
} catch let unavailable as Unavailable {
    FileHandle.standardError.write(Data((unavailable.rawValue + "\n").utf8))
    exit(EXIT_FAILURE)
} catch {
    FileHandle.standardError.write(Data("ScreenCaptureKit did not produce a Freely window image.\n".utf8))
    exit(EXIT_FAILURE)
}
