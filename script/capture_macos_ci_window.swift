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
            // A cold capture may start after four seconds of fixture silence.
            // Accept the waiting label in both current and older Preview builds.
            let compact = text.filter { !$0.isWhitespace }
            let active = compact.contains("listening") || compact.contains("waitingforaudio")
                || compact.contains("waitingformeetingaudio")
            return active && compact.contains("endmeeting") && compact.contains("pause")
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

private struct WelcomeSize: Encodable {
    let windowId: CGWindowID
    let width: Int
    let height: Int
    let titleHeightPx: Double
}

private enum DesktopWelcome: String {
    case english = "--desktop-welcome-size"
    case russian = "--desktop-welcome-ru"

    var title: String {
        switch self {
        case .english: return "welcome to freely"
        case .russian: return "добро пожаловать в freely"
        }
    }

    var recognitionLanguages: [String] {
        switch self {
        case .english: return ["en-US"]
        case .russian: return ["ru-RU", "en-US"]
        }
    }
}

private func welcomeSize(_ image: CGImage, windowId: CGWindowID, welcome: DesktopWelcome) throws -> WelcomeSize? {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    if welcome == .russian {
        guard VNRecognizeTextRequest.supportedRevisions.contains(VNRecognizeTextRequestRevision3)
        else { throw Unavailable.russianRecognition }
        request.revision = VNRecognizeTextRequestRevision3
        guard try request.supportedRecognitionLanguages().contains("ru-RU")
        else { throw Unavailable.russianRecognition }
    }
    request.recognitionLanguages = welcome.recognitionLanguages
    request.usesLanguageCorrection = false
    try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
    let titles = (request.results ?? []).filter { observation in
        // The Mac title ends with a period, which is a word of its own in
        // some readings.
        observation.topCandidates(1).first?.string
            .split(whereSeparator: { $0.isWhitespace || $0 == "." }).joined(separator: " ")
            .lowercased() == welcome.title
    }
    guard titles.count == 1, let title = titles.first, title.boundingBox.height > 0 else { return nil }
    return WelcomeSize(
        windowId: windowId, width: image.width, height: image.height,
        titleHeightPx: Double(title.boundingBox.height) * Double(image.height)
    )
}

private enum Unavailable: String, Error {
    case runner = "Window evidence requires a GitHub-hosted runner or explicit local Preview fixture mode."
    case arguments = "Expected the authenticated panel PID, mounted helper executable and PNG path."
    case permission = "Screen Recording is not already authorized for the screenshot helper."
    case identity = "The exact Freely window owner could not be identified."
    case fixtureScope = "The local capture request does not identify its private Preview fixture."
    case fixtureHost = "The private Preview host did not acknowledge this capture target."
    case fixtureHostIdentity = "The local fixture host does not match the packaged Preview helper."
    case window = "ScreenCaptureKit did not report a unique on-screen Freely panel window."
    case geometry = "ScreenCaptureKit did not report usable Freely window dimensions."
    case content = "The captured Freely client has no visible interior detail."
    case changed = "The Freely panel process or window changed during capture."
    case state = "The captured preview did not visibly show the requested fixture state."
    case welcome = "The Desktop welcome title was not uniquely visible."
    case russianRecognition = "This macOS runner does not support Russian OCR in Vision revision 3."
    case encode = "The Freely window image could not be encoded as PNG."
}

private struct NativeCaptureFailure: Error {
    let operation: String
    let error: NSError
}

@MainActor
private func panelWindow(_ pid: pid_t, identifier: String, title: String) async throws -> SCWindow {
    let content: SCShareableContent
    do {
        content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
    } catch {
        throw NativeCaptureFailure(operation: "Window enumeration", error: error as NSError)
    }
    let windows = content.windows.filter {
        $0.isOnScreen && $0.title == title && $0.windowID != 0
            && $0.owningApplication?.processID == pid
            && $0.owningApplication?.bundleIdentifier == identifier
    }
    guard windows.count == 1, let window = windows.first else { throw Unavailable.window }
    return window
}

private func processExecutable(_ pid: pid_t) -> URL? {
    // Swift does not import PROC_PIDPATHINFO_MAXSIZE (4 * MAXPATHLEN).
    var buffer = [UInt8](repeating: 0, count: 4 * Int(MAXPATHLEN))
    let count = buffer.withUnsafeMutableBytes {
        proc_pidpath(pid, $0.baseAddress, UInt32($0.count))
    }
    guard count > 0, let end = buffer.firstIndex(of: 0),
          let path = String(bytes: buffer[..<end], encoding: .utf8), path.hasPrefix("/")
    else { return nil }
    return URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL
}

private struct CaptureProcessStart: Equatable {
    let seconds: UInt64
    let microseconds: UInt64
}

private func processStart(_ pid: pid_t) -> CaptureProcessStart? {
    var info = proc_bsdinfo()
    let size = Int32(MemoryLayout<proc_bsdinfo>.size)
    guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size,
          info.pbi_pid == UInt32(pid),
          info.pbi_uid == geteuid(),
          info.pbi_start_tvsec > 0,
          info.pbi_start_tvusec < 1_000_000
    else { return nil }
    return CaptureProcessStart(seconds: info.pbi_start_tvsec, microseconds: info.pbi_start_tvusec)
}

@MainActor
private func captureProcessStart(
    _ pid: pid_t, executable: URL, identifier: String, isPresentation: Bool
) -> CaptureProcessStart? {
    // AppKit may omit launchDate for a directly spawned helper. Check the
    // kernel start time around the identity lookup to reject PID reuse.
    guard let started = processStart(pid), processExecutable(pid) == executable
    else { return nil }
    if !isPresentation {
        guard let running = NSRunningApplication(processIdentifier: pid),
              !running.isTerminated,
              running.bundleIdentifier == identifier,
              running.executableURL?.resolvingSymlinksInPath().standardizedFileURL == executable
        else { return nil }
    }
    guard processStart(pid) == started else { return nil }
    return started
}

@MainActor
private func verifyLocalFixture(
    scene: FixtureScene, pid: pid_t, executable: URL, destination: URL
) throws {
    let environment = ProcessInfo.processInfo.environment
    let expectedFixture = destination.deletingLastPathComponent().appendingPathComponent("synthetic-pcm")
    guard let runID = environment["FREELY_PREVIEW_EVIDENCE_ID"],
          runID.utf8.count == 32, runID.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
          environment["FREELY_PREVIEW_FIXTURE"] == expectedFixture.path,
          environment["FREELY_PREVIEW_EVIDENCE_MODELS"]?.hasPrefix("/") == true,
          destination.lastPathComponent == "\(scene.rawValue).png"
    else { throw Unavailable.fixtureScope }

    // Read the same private Preview host's receipt without creating content or starting a GUI.
    let helper = executable.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let preview = helper.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let launcher = preview.appendingPathComponent("Contents/MacOS/FreelyRustPreview")
    let host = preview.appendingPathComponent("Contents/Helpers/FreelyHost.app/Contents/MacOS/FreelyHost")
    let receipt = Pipe()
    let process = Process()
    process.executableURL = launcher
    process.arguments = ["--status"]
    process.standardOutput = receipt
    try process.run()
    let data = receipt.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    guard process.terminationStatus == 0,
          let status = try JSONSerialization.jsonObject(with: data) as? [String: Any],
          let fixture = status["preview_evidence"] as? [String: Any],
          fixture["run_id"] as? String == runID,
          status["visible"] as? Bool == true,
          let share = status["display_share"] as? [String: Any],
          share["active"] as? Bool == false,
          status[scene == .presentation ? "session_pid" : "panel_pid"] as? pid_t == pid,
          let hostPID = status["host_pid"] as? pid_t
    else { throw Unavailable.fixtureHost }
    // The background-only host has no AppKit window-owner identity.
    guard processExecutable(hostPID) == host.resolvingSymlinksInPath().standardizedFileURL
    else { throw Unavailable.fixtureHostIdentity }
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
        // The answer may stand to the right of the source, so both samples
        // are taken where the halves of the source are in either layout.
        let left = (height / 2) * rowBytes + 3 * 4
        let right = (height / 2) * rowBytes + (width / 2) * 4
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
private func captureImage(filter: SCContentFilter, configuration: SCStreamConfiguration) async throws -> CGImage {
    do {
        return try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
    } catch {
        throw NativeCaptureFailure(operation: "Single-window capture", error: error as NSError)
    }
}

@MainActor
private func capturePanel(
    pid: pid_t, executable: URL, destination: URL, fixture: FixtureScene?, localPreview: Bool,
    desktopWelcome: DesktopWelcome?
) async throws -> FixtureCapture? {
    // This process checks its own existing grant. It never asks macOS for permission.
    guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
    let isPresentation = fixture == .presentation
    let title = isPresentation ? "Freely Presentation" : "Freely"
    let identifier = isPresentation
        ? "local.freely.rust-preview.session"
        : (fixture == nil ? "local.freely.app.panel" : "local.freely.rust-preview.panel")
    guard let launched = captureProcessStart(
        pid, executable: executable, identifier: identifier, isPresentation: isPresentation
    ) else {
        throw Unavailable.identity
    }
    if localPreview, let fixture {
        try verifyLocalFixture(scene: fixture, pid: pid, executable: executable, destination: destination)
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
    var image = try await captureImage(filter: filter, configuration: configuration)
    if let fixture {
        while try !fixture.isVisible(in: image) {
            guard clock.now < deadline else { throw Unavailable.state }
            try await Task.sleep(for: .milliseconds(100))
            image = try await captureImage(filter: filter, configuration: configuration)
        }
    }
    var measuredWelcome: WelcomeSize? = nil
    if let desktopWelcome {
        while measuredWelcome == nil {
            measuredWelcome = try welcomeSize(image, windowId: window.windowID, welcome: desktopWelcome)
            if measuredWelcome != nil { break }
            guard clock.now < deadline else { throw Unavailable.welcome }
            try await Task.sleep(for: .milliseconds(100))
            image = try await captureImage(filter: filter, configuration: configuration)
        }
    }
    guard hasInteriorDetail(image) else { throw Unavailable.content }

    guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
    let currentWindow = try await panelWindow(pid, identifier: identifier, title: title)
    guard currentWindow.windowID == window.windowID,
          captureProcessStart(pid, executable: executable, identifier: identifier, isPresentation: isPresentation)
              == launched
    else { throw Unavailable.changed }
    guard let encoder = CGImageDestinationCreateWithURL(
        destination as CFURL, UTType.png.identifier as CFString, 1, nil
    ) else { throw Unavailable.encode }
    CGImageDestinationAddImage(encoder, image, nil)
    guard CGImageDestinationFinalize(encoder) else { throw Unavailable.encode }
    if let measuredWelcome {
        let data = try JSONEncoder().encode(measuredWelcome)
        print(String(decoding: data, as: UTF8.self))
    }
    return fixture.map {
        FixtureCapture(windowId: window.windowID, width: image.width, height: image.height, scene: $0)
    }
}

@MainActor
private func run() async throws {
    var args = Array(CommandLine.arguments.dropFirst())
    if args == ["--local-preview-preflight"] {
        // Run in the same helper as capture without opening AppKit or enumerating windows.
        guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
        print("Screen Recording is already authorized for the screenshot helper.")
        return
    }
    let localPreview = args.first == "--local-preview-fixture"
    guard localPreview
        || ProcessInfo.processInfo.environment["FREELY_CI_RUNNER_ENVIRONMENT"] == "github-hosted"
    else { throw Unavailable.runner }
    let fixture: FixtureScene?
    let desktopWelcome = args.first.flatMap(DesktopWelcome.init(rawValue:))
    if localPreview || args.first == "--preview-fixture" {
        guard args.count == 5, let requested = FixtureScene(rawValue: args[1])
        else { throw Unavailable.arguments }
        fixture = requested
        args.removeFirst(2)
    } else {
        fixture = nil
    }
    if desktopWelcome != nil { args.removeFirst() }
    guard args.count == 3, let pid = pid_t(args[0]), pid > 0
    else { throw Unavailable.arguments }
    let executable = URL(fileURLWithPath: args[1])
        .resolvingSymlinksInPath().standardizedFileURL
    let destination = URL(fileURLWithPath: args[2])
    _ = alarm(15)
    if let receipt = try await capturePanel(
        pid: pid, executable: executable, destination: destination, fixture: fixture,
        localPreview: localPreview, desktopWelcome: desktopWelcome
    ) {
        let data = try JSONEncoder().encode(receipt)
        print(String(decoding: data, as: UTF8.self))
    }
    _ = alarm(0)
}

do {
    try await run()
} catch let unavailable as Unavailable {
    FileHandle.standardError.write(Data((unavailable.rawValue + "\n").utf8))
    exit(EXIT_FAILURE)
} catch {
    let failure = error as? NativeCaptureFailure
    let native = failure?.error ?? (error as NSError)
    let operation = failure?.operation ?? "Freely window evidence"
    FileHandle.standardError.write(Data("\(operation) failed (\(native.domain), code \(native.code)).\n".utf8))
    exit(EXIT_FAILURE)
}
