import AppKit
import CoreGraphics
import Darwin
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

private let panelBundleIdentifier = "local.freely.app.panel"

private enum Unavailable: String, Error {
    case runner = "Window evidence requires a GitHub-hosted runner."
    case arguments = "Expected the authenticated panel PID, mounted helper executable and PNG path."
    case permission = "Screen Recording is not already authorized for the screenshot helper."
    case identity = "The mounted Freely panel process could not be identified."
    case window = "ScreenCaptureKit did not report a unique on-screen Freely panel window."
    case geometry = "ScreenCaptureKit did not report usable Freely window dimensions."
    case content = "The captured Freely client has no visible interior detail."
    case changed = "The Freely panel process or window changed during capture."
    case encode = "The Freely window image could not be encoded as PNG."
}

@MainActor
private func panelLaunchDate(_ pid: pid_t, executable: URL) -> Date? {
    guard let running = NSRunningApplication(processIdentifier: pid),
          !running.isTerminated,
          running.bundleIdentifier == panelBundleIdentifier,
          running.executableURL?.resolvingSymlinksInPath().standardizedFileURL == executable
    else { return nil }
    return running.launchDate
}

@MainActor
private func panelWindow(_ pid: pid_t) async throws -> SCWindow {
    let content = try await SCShareableContent.excludingDesktopWindows(
        true, onScreenWindowsOnly: true
    )
    let windows = content.windows.filter {
        $0.isOnScreen && $0.title == "Freely" && $0.windowID != 0
            && $0.owningApplication?.processID == pid
            && $0.owningApplication?.bundleIdentifier == panelBundleIdentifier
    }
    guard windows.count == 1, let window = windows.first else { throw Unavailable.window }
    return window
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
private func capturePanel(pid: pid_t, executable: URL, destination: URL) async throws {
    // This process checks its own existing grant. It never asks macOS for permission.
    guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
    guard let launched = panelLaunchDate(pid, executable: executable) else {
        throw Unavailable.identity
    }
    // The standalone helper must connect to the window server before creating the filter.
    _ = NSApplication.shared
    let window = try await panelWindow(pid)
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
    let image = try await SCScreenshotManager.captureImage(
        contentFilter: filter, configuration: configuration
    )
    guard hasInteriorDetail(image) else { throw Unavailable.content }

    guard CGPreflightScreenCaptureAccess() else { throw Unavailable.permission }
    let currentWindow = try await panelWindow(pid)
    guard currentWindow.windowID == window.windowID,
          panelLaunchDate(pid, executable: executable) == launched
    else { throw Unavailable.changed }
    guard let encoder = CGImageDestinationCreateWithURL(
        destination as CFURL, UTType.png.identifier as CFString, 1, nil
    ) else { throw Unavailable.encode }
    CGImageDestinationAddImage(encoder, image, nil)
    guard CGImageDestinationFinalize(encoder) else { throw Unavailable.encode }
}

do {
    guard ProcessInfo.processInfo.environment["FREELY_CI_RUNNER_ENVIRONMENT"] == "github-hosted"
    else { throw Unavailable.runner }
    guard CommandLine.arguments.count == 4,
          let pid = pid_t(CommandLine.arguments[1]), pid > 0
    else { throw Unavailable.arguments }
    let executable = URL(fileURLWithPath: CommandLine.arguments[2])
        .resolvingSymlinksInPath().standardizedFileURL
    let destination = URL(fileURLWithPath: CommandLine.arguments[3])
    _ = alarm(15)
    try await capturePanel(pid: pid, executable: executable, destination: destination)
    _ = alarm(0)
} catch let unavailable as Unavailable {
    FileHandle.standardError.write(Data((unavailable.rawValue + "\n").utf8))
    exit(EXIT_FAILURE)
} catch {
    FileHandle.standardError.write(Data("ScreenCaptureKit did not produce a Freely window image.\n".utf8))
    exit(EXIT_FAILURE)
}
