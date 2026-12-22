// Test-only native input and accessibility driver. Built inside a disposable
// guest. Never post input or collect UI from the developer's desktop.
import AppKit
import ApplicationServices
import Carbon.HIToolbox
import Foundation

func fail(_ reason: String) -> Never {
    FileHandle.standardError.write(Data(("Probe failed: " + reason + "\n").utf8))
    exit(2)
}

let args = Array(CommandLine.arguments.dropFirst())
let shared = URL(fileURLWithPath: "/Volumes/My Shared Files/Input", isDirectory: true)
var model = [CChar](repeating: 0, count: 128)
var length = model.count
guard sysctlbyname("hw.model", &model, &length, nil, 0) == 0,
      String(cString: model).hasPrefix("VirtualMac"),
      let token = ProcessInfo.processInfo.environment["FREELY_QA_TOKEN"], token.count >= 32,
      let input = try? String(contentsOf: shared.appendingPathComponent("qa-token"), encoding: .utf8),
      token == input.trimmingCharacters(in: .whitespacesAndNewlines),
      AXIsProcessTrusted(), CGPreflightPostEventAccess() else {
    fail("Requires a dedicated macOS guest with a matching test mount and accessibility access")
}
let appRoot = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Freely.app/Contents/Helpers").path + "/"
let owned = NSWorkspace.shared.runningApplications.filter {
    $0.executableURL?.path.hasPrefix(appRoot) == true
}
func app(_ index: Int) -> AXUIElement {
    guard args.indices.contains(index), let pid = pid_t(args[index]),
          owned.contains(where: { $0.processIdentifier == pid }) else { fail("Expected an owned Freely process") }
    return AXUIElementCreateApplication(pid)
}

func output(_ value: Any) {
    guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]) else {
        fail("Bad probe response")
    }
    print(String(decoding: data, as: UTF8.self))
}

func attr(_ element: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, key as CFString, &value) == .success else { return nil }
    return value
}

func string(_ element: AXUIElement, _ key: String) -> String {
    (attr(element, key) as? String) ?? ""
}

func frame(_ element: AXUIElement) -> [Int] {
    var point = CGPoint.zero
    var size = CGSize.zero
    guard let position = attr(element, kAXPositionAttribute), let dimensions = attr(element, kAXSizeAttribute),
          CFGetTypeID(position) == AXValueGetTypeID(), CFGetTypeID(dimensions) == AXValueGetTypeID(),
          AXValueGetValue(position as! AXValue, .cgPoint, &point),
          AXValueGetValue(dimensions as! AXValue, .cgSize, &size) else { return [] }
    return [point.x, point.y, size.width, size.height].map { Int($0.rounded()) }
}

func elements(_ root: AXUIElement, _ depth: Int = 0) -> [AXUIElement] {
    if depth > 15 { return [] }
    let children = attr(root, kAXChildrenAttribute) as? [AXUIElement] ?? []
    return [root] + children.flatMap { elements($0, depth + 1) }
}

func describe(_ element: AXUIElement) -> [String: Any] {
    let title = string(element, kAXTitleAttribute)
    let description = string(element, kAXDescriptionAttribute)
    // Do not export field contents, transcript text or generated answers.
    let identifier = string(element, kAXIdentifierAttribute)
    let value = ["freely-local-status", "freely-custom-status", "freely-local-speech-model-status", "freely-meeting-status",
                 "freely-meeting-sources", "freely-action-selection", "freely-panel-opacity-current"].contains(identifier)
        ? string(element, kAXValueAttribute) : ""
    return ["id": string(element, kAXIdentifierAttribute), "frame": frame(element),
            "role": string(element, kAXRoleAttribute),
            "help": identifier == "freely-capture-privacy" ? string(element, kAXHelpAttribute) : "",
            "title": description.isEmpty ? title : description, "status": value,
            "enabled": attr(element, kAXEnabledAttribute) as? Bool ?? false]
}

func press(_ element: AXUIElement) {
    guard AXUIElementPerformAction(element, kAXPressAction as CFString) == .success else {
        fail("Accessibility action refused")
    }
}

func pointer(_ type: CGEventType, _ point: CGPoint, _ precise: Bool = false) {
    guard let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point,
                              mouseButton: .left) else { fail("Cannot create mouse event") }
    event.flags = precise ? [.maskAlternate] : []
    event.post(tap: .cghidEventTap)
}

func beginDrag(_ start: CGPoint, precise: Bool) {
    pointer(.mouseMoved, start, precise)
    usleep(60_000)
    pointer(.leftMouseDown, start, precise)
    usleep(60_000)
}

func move(from start: CGPoint, to end: CGPoint, precise: Bool) {
    beginDrag(start, precise: precise)
    if start != end {
        for i in 1...14 {
            let t = CGFloat(i) / 14
            pointer(.leftMouseDragged, CGPoint(x: start.x + (end.x - start.x) * t,
                                              y: start.y + (end.y - start.y) * t), precise)
            usleep(18_000)
        }
    }
    pointer(.leftMouseUp, end, precise)
    usleep(110_000)
}

func key(_ code: CGKeyCode, _ down: Bool, _ flags: CGEventFlags, repeatKey: Bool = false) {
    guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else {
        fail("Cannot create keyboard event")
    }
    event.flags = flags
    event.setIntegerValueField(.keyboardEventAutorepeat, value: repeatKey ? 1 : 0)
    event.post(tap: .cghidEventTap)
    usleep(32_000)
}

func point(_ i: Int) -> CGPoint {
    guard args.indices.contains(i + 1), let x = Int(args[i]), let y = Int(args[i + 1]),
          CGDisplayBounds(CGMainDisplayID()).contains(CGPoint(x: x, y: y)) else {
        fail("Expected a point on the virtual display")
    }
    return CGPoint(x: x, y: y)
}

switch args.first {
case "check":
    output(["capture": CGPreflightScreenCaptureAccess(), "front": NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? ""])
case "welcome-background":
    // Sample the panel's inset margin away from text and rounded corners.
    guard let bytes = try? Data(contentsOf: URL(fileURLWithPath: "/tmp/freely-results/01-welcome.png")),
          let bitmap = NSBitmapImageRep(data: bytes), bitmap.pixelsWide > 20, bitmap.pixelsHigh > 20,
          let color = bitmap.colorAt(x: 8, y: bitmap.pixelsHigh / 2)?.usingColorSpace(.sRGB) else {
        fail("Missing first-run appearance sample")
    }
    output(["dark": max(color.redComponent, color.greenComponent, color.blueComponent) < 0.5])
case "privacy-sample":
    // Keep Freely in front of an opaque marker on the disposable desktop.
    // Check the composite, not NSWindow's requested sharing attribute.
    guard args.count == 7, ["before", "during", "after", "actions"].contains(args[5]),
          let number = UInt32(args[6]) else { fail("Expected a privacy step and window") }
    let first = point(1), last = point(3)
    _ = NSApplication.shared
    let backing = NSPanel(contentRect: NSScreen.main!.frame, styleMask: [.borderless, .nonactivatingPanel],
                          backing: .buffered, defer: false)
    backing.level = NSWindow.Level(rawValue: 2)
    backing.ignoresMouseEvents = true
    backing.hidesOnDeactivate = false
    backing.hasShadow = false
    backing.backgroundColor = NSColor(srgbRed: 0, green: 1, blue: 0, alpha: 1)
    backing.orderFrontRegardless()
    RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.35))
    func sample(_ kind: String, _ options: [String]) throws -> NSBitmapImageRep? {
        let path = "/tmp/freely-results/privacy-\(args[5])-\(kind).png"
        let capture = Process()
        capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        capture.arguments = ["-x"] + options + [path]
        capture.standardError = FileHandle.nullDevice
        try capture.run()
        capture.waitUntilExit()
        guard capture.terminationStatus == 0, let data = try? Data(contentsOf: URL(fileURLWithPath: path))
        else { return nil }
        return NSBitmapImageRep(data: data)
    }
    guard let desktop = try sample("display", ["-D", "1"]),
          desktop.pixelsWide == Int(NSScreen.main!.frame.width),
          desktop.pixelsHigh == Int(NSScreen.main!.frame.height) else { fail("Missing 1x guest display capture") }
    let direct = try sample("window", ["-o", "-l\(number)"])
    var tested = 0, through = 0
    for y in stride(from: Int(first.y) + 12, through: Int(last.y) - 12, by: 9) {
        for x in stride(from: Int(first.x) + 12, through: Int(last.x) - 12, by: 9) {
            guard let c = desktop.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { fail("Missing pixel") }
            tested += 1
            if c.greenComponent > 0.95 && c.redComponent < 0.05 && c.blueComponent < 0.05 { through += 1 }
        }
    }
    backing.orderOut(nil)
    output(["samples": tested, "underlay": through, "directImage": direct != nil])
case "welcome-transparency":
    // Change only what is behind the floating panel. A window-only capture
    // cannot tell whether the compositor actually shows the desktop through it.
    let origin = point(1), last = point(3), button = point(5)
    let width = Int(last.x - origin.x) + 1, height = Int(last.y - origin.y) + 1
    guard width > 24, height > 24 else { fail("Missing onboarding bounds") }
    _ = NSApplication.shared
    let backing = NSPanel(contentRect: NSScreen.main!.visibleFrame, styleMask: [.borderless, .nonactivatingPanel],
                          backing: .buffered, defer: false)
    backing.level = .normal
    backing.ignoresMouseEvents = true
    backing.hidesOnDeactivate = false
    backing.hasShadow = false
    func sample(_ color: NSColor, _ name: String) throws -> (background: CGFloat, button: CGFloat) {
        backing.backgroundColor = color
        backing.orderFrontRegardless()
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.25))
        let path = "/tmp/freely-results/01-backdrop-\(name).png"
        let capture = Process()
        capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        capture.arguments = ["-x", "-R\(Int(origin.x)),\(Int(origin.y)),\(width),\(height)", path]
        try capture.run()
        capture.waitUntilExit()
        guard capture.terminationStatus == 0,
              let bitmap = NSBitmapImageRep(data: try Data(contentsOf: URL(fileURLWithPath: path))),
              bitmap.pixelsWide == width, bitmap.pixelsHigh == height else { fail("Missing guest backdrop sample") }
        func level(_ x: Int, _ y: Int) -> CGFloat {
            guard let pixel = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { fail("Invalid sample") }
            return (pixel.redComponent + pixel.greenComponent + pixel.blueComponent) / 3
        }
        return (level(12, height / 2), level(Int(button.x - origin.x), Int(button.y - origin.y)))
    }
    let black = try sample(.black, "black")
    let white = try sample(.white, "white")
    backing.orderOut(nil)
    output(["background": white.background - black.background, "button": abs(white.button - black.button)])
case "fixture-access":
    // The ad hoc app's panel and session have distinct code identities.
    // Allow one read of ONLY the synthetic key scoped to the fixture URL
    // in Tart's disposable, factory-default test account. Never persist trust.
    let config = try JSONSerialization.jsonObject(with: Data(contentsOf: shared.appendingPathComponent("config.json"))) as? [String: Any]
    guard config?["provider"] as? String == "custom-key", NSUserName() == "admin",
          owned.contains(where: { $0.bundleIdentifier == "local.freely.app.session" }) else {
        fail("Unexpected guest keychain configuration")
    }
    let prompts = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.SecurityAgent")
        .flatMap { attr(AXUIElementCreateApplication($0.processIdentifier), kAXWindowsAttribute) as? [AXUIElement] ?? [] }
    guard !prompts.isEmpty else { output(["handled": false]); break }
    guard prompts.count == 1 else { fail("Ambiguous guest keychain prompt") }
    let nodes = elements(prompts[0])
    let labels = nodes.filter { string($0, kAXRoleAttribute) == "AXStaticText" }.map { string($0, kAXValueAttribute) }
    let service = "local.freely.desktop.answer.custom.0e8ffdb65457d9d3b9fdd1d58a93393aa09721d91fdffb0577f4a42530f0213e"
    let fields = nodes.filter { string($0, kAXSubroleAttribute) == "AXSecureTextField" }
    let once = nodes.filter { string($0, kAXRoleAttribute) == "AXButton" && string($0, kAXTitleAttribute) == "Allow" }
    guard args.count == 2, ["read", "access"].contains(args[1]) else { fail("Unexpected fixture access operation") }
    let request = args[1] == "read" ? "Freely Session wants to use your confidential information" : "Freely Session wants to access key"
    guard labels.contains(where: { $0.hasPrefix(request) && $0.contains("“" + service + "”") }) else {
        output(["handled": false]); break
    }
    guard labels.contains(where: { $0.contains("“login” keychain") }), fields.count == 1, once.count == 1 else {
        fail("Unexpected keychain dialog")
    }
    // The pinned public Tart image uses its account name as login password.
    guard AXUIElementSetAttributeValue(fields[0], kAXValueAttribute as CFString, NSUserName() as CFString) == .success else {
        fail("Guest declined one-time keychain approval")
    }
    press(once[0])
    output(["handled": true])
case "permission":
    // Match only the disposable driver's own screen request and Freely's
    // audio prompts, in an offline VM with no physical input devices.
    guard args.count == 2, ["frames", "appearance", "audio", "deny-audio", "microphone", "deny-microphone"].contains(args[1]) else {
        fail("Unexpected permission")
    }
    let services = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.UserNotificationCenter")
    let dialogs = services.flatMap {
        attr(AXUIElementCreateApplication($0.processIdentifier), kAXWindowsAttribute) as? [AXUIElement] ?? []
    }
    let frames = args[1] == "frames"
    let matching = dialogs.filter { dialog in
        let text = elements(dialog).map { string($0, kAXValueAttribute) }.joined(separator: " ")
        if args[1] == "appearance" {
            return text.contains("“tart-guest-agent” wants access to control “System Events”")
        }
        if args[1].hasSuffix("microphone") {
            return text.contains("“Freely”") && text.localizedCaseInsensitiveContains("microphone")
        }
        return frames
            ? text.contains("tart-guest-agent") && text.contains("window picker")
            : text.localizedCaseInsensitiveContains("“Freely” would like access to record your system audio")
    }
    guard matching.count == 1 else { output(["handled": false, "alerts": dialogs.count]); break }
    let nodes = elements(matching[0])
    let label = args[1].hasPrefix("deny-") ? "Don’t Allow" : "Allow"
    let buttons = nodes.filter { string($0, kAXRoleAttribute) == "AXButton" && string($0, kAXTitleAttribute) == label }
    guard buttons.count == 1 else { fail("Missing permission button") }
    // Wait out the dialog animation. The accessibility action targets the
    // matched button even if the window has moved during presentation.
    usleep(750_000)
    press(buttons[0])
    output(["handled": true])
case "windows":
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    let windows: [[String: Any]] = list.compactMap { window in
        guard let pid = window[kCGWindowOwnerPID as String] as? pid_t,
              owned.contains(where: { $0.processIdentifier == pid }) else { return nil }
        return ["pid":pid, "bounds":window[kCGWindowBounds as String]!, "number":window[kCGWindowNumber as String]!,
                "layer":window[kCGWindowLayer as String]!]
    }
    let screen = NSScreen.main!.visibleFrame
    output(["windows": windows, "work": [screen.minX, CGDisplayBounds(CGMainDisplayID()).height - screen.maxY, screen.width, screen.height]])
case "list", "press", "import-sheet":
    let nodes = (attr(app(1), kAXWindowsAttribute) as? [AXUIElement] ?? []).flatMap { elements($0) }
    if args[0] == "import-sheet" {
        // The file chooser can be hosted in a separate system process.
        // Only return state, never profile text, paths or directory contents.
        let sheet = nodes.contains { string($0, kAXRoleAttribute) == "AXSheet" }
        let importing = nodes.contains { node in
            string(node, kAXIdentifierAttribute) == "freely-context-status" &&
                [kAXValueAttribute, kAXTitleAttribute, kAXDescriptionAttribute].contains {
                    string(node, $0).contains("Importing a copy…")
                }
        }
        output(["open": sheet || importing])
    } else if args[0] == "list" {
        output(nodes.map(describe))
    } else {
        guard args.count == 3 else { fail("Expected a control identifier") }
        let matches = nodes.filter { string($0, kAXIdentifierAttribute) == args[2] }
        guard matches.count == 1 else { fail("Expected one control named " + args[2]) }
        press(matches[0])
    }
case "menu", "watch-menu":
    let owner = app(1)
    func menuNodes() -> [AXUIElement] {
        guard let bar = attr(owner, "AXExtrasMenuBar"), CFGetTypeID(bar) == AXUIElementGetTypeID() else {
            fail("Missing status item")
        }
        return elements(bar as! AXUIElement)
    }
    let nodes = menuNodes()
    if args[0] == "watch-menu" {
        // On Tahoe, the window server may render the status item outside
        // the app's own windows. Keep its original AX identity across Hide.
        func menuItem(_ nodes: [AXUIElement]) -> AXUIElement {
            let items = nodes.filter { string($0, kAXRoleAttribute) == "AXMenuBarItem" }
            guard items.count == 1 else { fail("Missing or duplicate status item") }
            return items[0]
        }
        guard args.count == 3 else { fail("Expected the localized Show command") }
        func showCommand(_ nodes: [AXUIElement]) -> AXUIElement {
            let matches = nodes.filter {
                string($0, kAXRoleAttribute) == "AXMenuItem" &&
                string($0, kAXTitleAttribute) == args[2] &&
                attr($0, kAXEnabledAttribute) as? Bool == true
            }
            guard matches.count == 1 else { fail("Missing or duplicate Show command") }
            return matches[0]
        }
        let original = menuItem(nodes)
        let show = showCommand(nodes)
        while readLine() == "check" {
            let current = menuNodes()
            guard CFEqual(original, menuItem(current)),
                  CFEqual(show, showCommand(current)) else { fail("The status item or Show command was replaced") }
            output(frame(original))
            fflush(stdout)
        }
    } else if args.count == 2 {
        output(nodes.map(describe))
    } else {
        let matches = nodes.filter { string($0, kAXRoleAttribute) == "AXMenuItem" && string($0, kAXTitleAttribute) == args[2] }
        guard matches.count == 1 else { fail("Missing menu command") }
        press(matches[0])
    }
case "scroll-down", "scroll-up":
    let at = point(1)
    let distance: Int32 = args[0] == "scroll-up" ? 300 : -170
    pointer(.mouseMoved, at)
    usleep(100_000)
    for _ in 0..<8 {
        guard let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1,
                                  wheel1: distance, wheel2: 0, wheel3: 0) else { fail("Cannot scroll the panel") }
        event.location = at
        event.post(tap: .cghidEventTap)
        usleep(40_000)
    }
    usleep(200_000)
case "legacy-toggle":
    let flags: CGEventFlags = [.maskControl, .maskAlternate]
    key(CGKeyCode(kVK_Control), true, .maskControl)
    key(CGKeyCode(kVK_Option), true, flags)
    key(CGKeyCode(kVK_Space), true, flags)
    key(CGKeyCode(kVK_Space), false, flags)
    key(CGKeyCode(kVK_Option), false, .maskControl)
    key(CGKeyCode(kVK_Control), false, [])
case "toggle":
    let code = CGKeyCode(kVK_ANSI_Backslash)
    let custom = args.contains("custom")
    let flags: CGEventFlags = custom ? [.maskShift, .maskCommand] : .maskCommand
    key(CGKeyCode(kVK_Command), true, .maskCommand)
    if custom { key(CGKeyCode(kVK_Shift), true, flags) }
    // Holding one key must toggle once. Distinct presses while keeping
    // Command down must each reach the native registration.
    for _ in 0..<(args.contains("burst") ? 8 : 1) {
        key(code, true, flags)
        if args.contains("hold") {
            usleep(650_000)
            for _ in 0..<6 { key(code, true, flags, repeatKey: true) }
        }
        key(code, false, flags)
    }
    if custom { key(CGKeyCode(kVK_Shift), false, .maskCommand) }
    key(CGKeyCode(kVK_Command), false, [])
case "modifier-first":
    // A user may release Command before lifting the backslash key.
    key(CGKeyCode(kVK_Command), true, .maskCommand)
    key(CGKeyCode(kVK_ANSI_Backslash), true, .maskCommand)
    key(CGKeyCode(kVK_Command), false, [])
    key(CGKeyCode(kVK_ANSI_Backslash), false, [])
case "hold-shortcut":
    // A separate guest process owns the real chord before Freely launches.
    let application = NSApplication.shared
    application.setActivationPolicy(.prohibited)
    application.finishLaunching()
    var registration: EventHotKeyRef?
    let result = RegisterEventHotKey(UInt32(kVK_ANSI_Backslash), UInt32(cmdKey),
                                     EventHotKeyID(signature: 0x46515453, id: 1),
                                     GetApplicationEventTarget(), OptionBits(kEventHotKeyExclusive), &registration)
    guard result == noErr, let registration else { fail("Cannot reserve the fixture hotkey") }
    FileHandle.standardOutput.write(Data("ready\n".utf8))
    _ = readLine()
    UnregisterEventHotKey(registration)
case "feed-microphone":
    // Explicitly route the generated test speech into the virtual loopback
    // device. No change to the default system output is needed.
    let sample = URL(fileURLWithPath: "/tmp/freely-results/source.aiff")
    guard let sound = NSSound(contentsOf: sample, byReference: false) else { fail("Missing synthetic speech") }
    sound.playbackDeviceIdentifier = "BlackHole2ch_UID"
    guard sound.play() else { fail("Virtual input could not start") }
    let end = Date().addingTimeInterval(15)
    while sound.isPlaying && Date() < end {
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
    }
    guard !sound.isPlaying else { fail("Virtual input stalled") }
case "finder":
    guard NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.finder").first?.activate(options: []) == true else {
        fail("Could not focus guest Finder")
    }
case "activate":
    _ = app(1)
    guard let pid = pid_t(args[1]), NSRunningApplication(processIdentifier: pid)?.activate(options: []) == true else {
        fail("Could not focus guest Freely")
    }
case "draft", "address", "model", "fixture-key", "bad-key", "position-action":
    _ = app(1)
    let value: String
    switch args[0] {
    case "position-action": value = "position"
    case "address": value = "http://127.0.0.1:1234/v1/"
    case "model": value = "freely-loopback"
    case "fixture-key": value = "freely-guest-fixture"
    case "bad-key": value = "freely-guest-rejected"
    default: value = "Sample question"
    }
    let text = Array(value.utf16)
    for down in [true, false] {
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down) else {
            fail("Cannot type test draft")
        }
        event.keyboardSetUnicodeString(stringLength: text.count, unicodeString: text)
        event.post(tap: .cghidEventTap)
        usleep(80_000)
    }
case "click":
    let at = point(1)
    move(from: at, to: at, precise: false)
case "drag":
    move(from: point(1), to: point(3), precise: args.contains("option"))
case "drag-start":
    beginDrag(point(1), precise: false)
case "drag-move", "drag-end":
    pointer(args[0] == "drag-end" ? .leftMouseUp : .leftMouseDragged, point(1), args.contains("option"))
case "option-down", "option-up":
    let down = args[0] == "option-down"
    guard let event = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kVK_Option), keyDown: down) else {
        fail("Cannot create Option event")
    }
    event.type = .flagsChanged
    event.flags = down ? .maskAlternate : []
    event.post(tap: .cghidEventTap)
case "actions":
    key(CGKeyCode(kVK_Command), true, .maskCommand)
    key(CGKeyCode(kVK_ANSI_K), true, .maskCommand)
    key(CGKeyCode(kVK_ANSI_K), false, .maskCommand)
    key(CGKeyCode(kVK_Command), false, [])
    usleep(180_000)
case "tab", "enter", "space":
    let code = CGKeyCode(args[0] == "tab" ? kVK_Tab : args[0] == "space" ? kVK_Space : kVK_Return)
    key(code, true, [])
    key(code, false, [])
    usleep(180_000)
case "escape":
    key(53, true, [])
    key(53, false, [])
default:
    fail("Expected check, windows, list, press, menu, toggle, finder, click, drag or escape")
}
