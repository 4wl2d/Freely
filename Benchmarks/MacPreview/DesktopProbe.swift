import AppKit
import ApplicationServices
import Carbon

struct ProbeError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

func frontmostPID() -> pid_t? {
    NSWorkspace.shared.frontmostApplication?.processIdentifier
}

func attribute(_ element: AXUIElement, _ name: CFString) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, name, &value) == .success ? value : nil
}

func string(_ element: AXUIElement, _ name: String) -> String? {
    attribute(element, name as CFString) as? String
}

func elements(_ element: AXUIElement, _ name: String) -> [AXUIElement] {
    attribute(element, name as CFString) as? [AXUIElement] ?? []
}

func findElement(_ roots: [AXUIElement], matching matches: (AXUIElement) -> Bool) -> AXUIElement? {
    var candidates = roots
    var index = 0
    while index < candidates.count && index < 350 {
        let element = candidates[index]
        index += 1
        if matches(element) { return element }
        if candidates.count < 350 {
            candidates.append(contentsOf: elements(element, kAXChildrenAttribute).prefix(80))
        }
    }
    return nil
}

func windowElements(_ pid: pid_t) -> [AXUIElement] {
    elements(AXUIElementCreateApplication(pid), kAXWindowsAttribute)
}

func questionEditor(_ pid: pid_t) -> AXUIElement? {
    findElement(windowElements(pid)) { string($0, kAXRoleAttribute) == kAXTextAreaRole }
}

func focused(on pid: pid_t) -> Bool {
    let system = AXUIElementCreateSystemWide()
    if let element = attribute(system, kAXFocusedUIElementAttribute as CFString),
       CFGetTypeID(element) == AXUIElementGetTypeID() {
        var owner: pid_t = 0
        AXUIElementGetPid(element as! AXUIElement, &owner)
        if owner == pid { return true }
    }
    // Nonactivating panels can own keyboard focus with a different frontmost application.
    return questionEditor(pid).map { attribute($0, kAXFocusedAttribute as CFString) as? Bool == true } ?? false
}

func inputProperty(_ source: TISInputSource, _ name: CFString) -> String? {
    TISGetInputSourceProperty(source, name).map {
        Unmanaged<CFString>.fromOpaque($0).takeUnretainedValue() as String
    }
}

func inputSources(includeDisabled: Bool = false) -> [TISInputSource] {
    let filter = [kTISPropertyInputSourceCategory as String: kTISCategoryKeyboardInputSource]
    return TISCreateInputSourceList(filter as CFDictionary, includeDisabled)
        .takeRetainedValue() as NSArray as! [TISInputSource]
}

func currentInput() -> String? {
    guard let source = TISCopyCurrentKeyboardInputSource()?.takeRetainedValue() else { return nil }
    return inputProperty(source, kTISPropertyInputSourceID)
}

func setInput(_ id: String, action: String) throws -> [String: Any] {
    guard let source = inputSources(includeDisabled: true).first(where: {
        inputProperty($0, kTISPropertyInputSourceID) == id
    }) else { throw ProbeError("Keyboard input source is unavailable: \(id)") }
    let status: OSStatus
    switch action {
    case "input-select": status = TISSelectInputSource(source)
    case "input-enable": status = TISEnableInputSource(source)
    case "input-disable": status = TISDisableInputSource(source)
    default: throw ProbeError("Unknown keyboard input action")
    }
    guard status == noErr else { throw ProbeError("\(action) \(id) failed with OSStatus \(status)") }
    return ["current_input": currentInput() as Any, "source": id]
}

func keyEvents(_ codes: [CGKeyCode], modifiers: UInt8, frontmost: pid_t, focusPID: pid_t?,
               repeatCount: Int = 0) throws {
    guard CGPreflightPostEventAccess() else { throw ProbeError("macOS denied posting input events") }
    guard let source = CGEventSource(stateID: .combinedSessionState) else { throw ProbeError("No session event source") }
    let requested: [(UInt8, CGKeyCode, CGEventFlags)] = [
        (1, CGKeyCode(kVK_Command), .maskCommand),
        (2, CGKeyCode(kVK_Control), .maskControl),
        (4, CGKeyCode(kVK_Option), .maskAlternate),
        (8, CGKeyCode(kVK_Shift), .maskShift),
    ]
    var flags: CGEventFlags = []
    var pressed: [(CGKeyCode, CGEventFlags)] = []
    func verifyTarget() throws {
        guard frontmostPID() == frontmost else { throw ProbeError("Foreground changed before key post") }
        if let focusPID, !focused(on: focusPID) { throw ProbeError("Expected PID \(focusPID) does not own keyboard focus") }
    }
    func post(_ code: CGKeyCode, down: Bool, modifier: Bool = false, repeating: Bool = false) -> Bool {
        guard let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
        else { return false }
        if modifier { event.type = .flagsChanged }
        if repeating { event.setIntegerValueField(.keyboardEventAutorepeat, value: 1) }
        event.flags = flags
        event.post(tap: .cghidEventTap)
        return true
    }
    defer {
        for (code, flag) in pressed.reversed() {
            flags.remove(flag)
            _ = post(code, down: false, modifier: true)
        }
    }
    for (mask, code, flag) in requested where modifiers & mask != 0 {
        try verifyTarget()
        flags.insert(flag)
        guard post(code, down: true, modifier: true) else { throw ProbeError("Could not press modifier") }
        pressed.append((code, flag))
    }
    Thread.sleep(forTimeInterval: 0.025)
    for code in codes {
        try verifyTarget()
        guard post(code, down: true)
        else { throw ProbeError("Could not construct key events") }
        do {
            defer { _ = post(code, down: false) }
            Thread.sleep(forTimeInterval: 0.02)
            for _ in 0..<repeatCount {
                try verifyTarget()
                guard post(code, down: true, repeating: true) else { throw ProbeError("Could not post key repeat") }
                Thread.sleep(forTimeInterval: 0.02)
            }
        }
        Thread.sleep(forTimeInterval: 0.06)
    }
}

func onScreenWindows() -> [(pid_t, CGRect)] {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]] ?? []
    return windows.compactMap { window in
        guard let pid = window[kCGWindowOwnerPID as String] as? pid_t,
              let bounds = window[kCGWindowBounds as String] as? [String: Any],
              let frame = CGRect(dictionaryRepresentation: bounds as CFDictionary),
              (window[kCGWindowAlpha as String] as? Double ?? 1) > 0
        else { return nil }
        return (pid, frame)
    }
}

func menuItemCount(_ pid: pid_t) throws -> Int {
    guard AXIsProcessTrusted() else { throw ProbeError("Accessibility is required to observe menu extras") }
    let app = AXUIElementCreateApplication(pid)
    var extras: CFTypeRef?
    let result = AXUIElementCopyAttributeValue(app, kAXExtrasMenuBarAttribute as CFString, &extras)
    switch result {
    case .success:
        guard let extras, CFGetTypeID(extras) == AXUIElementGetTypeID()
        else { throw ProbeError("Unexpected menu extras AX value for PID \(pid)") }
        return elements(extras as! AXUIElement, kAXChildrenAttribute).count
    case .noValue, .attributeUnsupported:
        return 0
    default:
        throw ProbeError("Reading menu extras on PID \(pid) returned AXError \(result.rawValue)")
    }
}

func frame(of element: AXUIElement) -> CGRect? {
    guard let position = attribute(element, kAXPositionAttribute as CFString),
          let size = attribute(element, kAXSizeAttribute as CFString),
          CFGetTypeID(position) == AXValueGetTypeID(), CFGetTypeID(size) == AXValueGetTypeID()
    else { return nil }
    var origin = CGPoint.zero
    var dimensions = CGSize.zero
    guard AXValueGetValue(position as! AXValue, .cgPoint, &origin),
          AXValueGetValue(size as! AXValue, .cgSize, &dimensions),
          dimensions.width > 0, dimensions.height > 0
    else { return nil }
    return CGRect(origin: origin, size: dimensions)
}

func center(of element: AXUIElement) -> CGPoint? {
    frame(of: element).map { CGPoint(x: $0.midX, y: $0.midY) }
}

func panelPoint(_ windows: [(pid_t, CGRect)], pid: pid_t, x: Double, y: Double) -> CGPoint? {
    windows.first { $0.0 == pid && $0.1.width >= 280 && $0.1.height >= 220 }.map {
        CGPoint(x: $0.1.minX + x, y: $0.1.minY + y)
    }
}

func positionPointer(_ source: CGEventSource, at point: CGPoint, on pid: pid_t) throws {
    guard let move = CGEvent(mouseEventSource: source, mouseType: .mouseMoved,
                             mouseCursorPosition: point, mouseButton: .left)
    else { throw ProbeError("Could not aim the pointer") }
    move.post(tap: .cghidEventTap)
    let end = ProcessInfo.processInfo.systemUptime + 0.3
    while ProcessInfo.processInfo.systemUptime < end {
        if let cursor = CGEvent(source: nil)?.location,
           abs(cursor.x - point.x) < 1, abs(cursor.y - point.y) < 1 { break }
        Thread.sleep(forTimeInterval: 0.01)
    }
    guard let cursor = CGEvent(source: nil)?.location,
          abs(cursor.x - point.x) < 1, abs(cursor.y - point.y) < 1,
          onScreenWindows().first(where: { $0.1.contains(point) })?.0 == pid
    else { throw ProbeError("The pointer did not reach the unobscured target") }
}

func click(pid: pid_t, label: String, x: Double?, y: Double?, aimPointer: Bool = false) throws -> [String: Any] {
    guard CGPreflightPostEventAccess() else { throw ProbeError("macOS denied posting input events") }
    let element = label == "Question draft" ? questionEditor(pid) : findElement(windowElements(pid)) {
        string($0, kAXTitleAttribute) == label || string($0, kAXDescriptionAttribute) == label
    }
    let windows = onScreenWindows()
    let accessibilityPoint = element.flatMap(center)
    var point = accessibilityPoint
    if point == nil, let x, let y {
        point = panelPoint(windows, pid: pid, x: x, y: y)
    }
    guard let point, let (owner, frame) = windows.first(where: { $0.1.contains(point) }), owner == pid
    else { throw ProbeError("Control \(label) has no unobscured point on PID \(pid)") }
    guard let source = CGEventSource(stateID: .hidSystemState),
          let down = CGEvent(mouseEventSource: source, mouseType: .leftMouseDown, mouseCursorPosition: point, mouseButton: .left),
          let up = CGEvent(mouseEventSource: source, mouseType: .leftMouseUp, mouseCursorPosition: point, mouseButton: .left)
    else { throw ProbeError("Could not construct mouse events") }
    down.setIntegerValueField(.mouseEventClickState, value: 1)
    up.setIntegerValueField(.mouseEventClickState, value: 1)
    if aimPointer {
        try positionPointer(source, at: point, on: pid)
    }
    down.post(tap: .cghidEventTap)
    if aimPointer { Thread.sleep(forTimeInterval: 0.025) }
    up.post(tap: .cghidEventTap)
    return [
        "x": point.x, "y": point.y, "label": label,
        "coordinate_source": accessibilityPoint == nil ? "window_offset" : "accessibility",
        "window_origin": [frame.minX, frame.minY],
        "pointer_positioned": aimPointer,
    ]
}

func scroll(pid: pid_t, x: Double, y: Double, pixels: Int32) throws -> [String: Any] {
    guard CGPreflightPostEventAccess() else { throw ProbeError("macOS denied posting input events") }
    let windows = onScreenWindows()
    guard let point = panelPoint(windows, pid: pid, x: x, y: y),
          windows.first(where: { $0.1.contains(point) })?.0 == pid
    else { throw ProbeError("Scroll target is obscured on PID \(pid)") }
    guard let source = CGEventSource(stateID: .hidSystemState),
          let event = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 1,
                              wheel1: pixels, wheel2: 0, wheel3: 0)
    else { throw ProbeError("Could not construct scroll event") }
    try positionPointer(source, at: point, on: pid)
    event.location = point
    event.post(tap: .cghidEventTap)
    return ["x": point.x, "y": point.y, "requested_pixels": pixels]
}

func editorState(_ pid: pid_t, inspectIME: Bool = false) -> [String: Any] {
    guard let editor = questionEditor(pid) else { return ["present": false] }
    var value: [String: Any] = ["present": true, "focused": focused(on: pid)]
    value["text"] = string(editor, kAXValueAttribute)
    if let range = attribute(editor, kAXSelectedTextRangeAttribute as CFString),
       CFGetTypeID(range) == AXValueGetTypeID() {
        var result = CFRange()
        if AXValueGetValue(range as! AXValue, .cfRange, &result) {
            value["selection"] = [result.location, result.length]
        }
    }
    if inspectIME {
        if let bounds = frame(of: editor) {
            value["editor_bounds"] = [bounds.minX, bounds.minY, bounds.width, bounds.height]
        }
        let markerAttribute = "AXTextInputMarkedTextMarkerRange"
        var names: CFArray?
        let namesStatus = AXUIElementCopyAttributeNames(editor, &names)
        var marker: CFTypeRef?
        let markerStatus = AXUIElementCopyAttributeValue(editor, markerAttribute as CFString, &marker)
        value["ax_marker_attribute_advertised"] = (names as? [String])?.contains(markerAttribute) ?? false
        value["ax_attribute_names_status"] = namesStatus.rawValue
        value["ax_marker_status"] = markerStatus.rawValue
        value["ax_marker_present"] = markerStatus == .success && marker != nil
        if let text = value["text"] as? String, !text.isEmpty {
            var range = CFRange(location: 0, length: text.utf16.count)
            if let rangeValue = AXValueCreate(.cfRange, &range) {
                var attributes: CFTypeRef?
                let status = AXUIElementCopyParameterizedAttributeValue(
                    editor, kAXAttributedStringForRangeParameterizedAttribute as CFString, rangeValue, &attributes
                )
                value["ax_style_status"] = status.rawValue
                if let attributed = attributes as? NSAttributedString {
                    var runs: [[String: Any]] = []
                    attributed.enumerateAttributes(in: NSRange(location: 0, length: attributed.length)) { keys, range, _ in
                        runs.append(["range": [range.location, range.length], "keys": keys.keys.map(\.rawValue).sorted()])
                    }
                    value["ax_style_runs"] = runs
                }
            }
        }
    }
    return value
}

func selectEditorRange(_ pid: pid_t, location: Int, length: Int) throws -> [String: Any] {
    guard let editor = questionEditor(pid), focused(on: pid),
          let text = string(editor, kAXValueAttribute), location >= 0, length >= 0,
          location <= text.utf16.count, length <= text.utf16.count - location
    else { throw ProbeError("No focused editor with the requested selection range") }
    var range = CFRange(location: location, length: length)
    guard let value = AXValueCreate(.cfRange, &range) else { throw ProbeError("Could not construct selection") }
    let status = AXUIElementSetAttributeValue(editor, kAXSelectedTextRangeAttribute as CFString, value)
    guard status == .success else { throw ProbeError("Setting editor selection returned AXError \(status.rawValue)") }
    return editorState(pid)
}

func selectedFinderItem(_ pid: pid_t, name: String) -> AXUIElement? {
    guard let app = NSRunningApplication(processIdentifier: pid),
          app.bundleIdentifier == "com.apple.finder", frontmostPID() == pid else { return nil }
    let matches: (AXUIElement) -> Bool = { element in
        [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute].contains { key in
            let label = string(element, key)
            return label == name || label == name + ".app"
        }
    }
    let finder = AXUIElementCreateApplication(pid)
    guard let window = attribute(finder, kAXFocusedWindowAttribute as CFString),
          CFGetTypeID(window) == AXUIElementGetTypeID() else { return nil }
    func selection(_ element: AXUIElement) -> [AXUIElement] {
        var selected = elements(element, kAXSelectedChildrenAttribute)
        if attribute(element, kAXSelectedAttribute as CFString) as? Bool == true {
            selected.append(element)
        }
        return selected
    }
    guard let container = findElement([window as! AXUIElement], matching: {
        findElement(selection($0), matching: matches) != nil
    }) else { return nil }
    return findElement(selection(container), matching: matches)
}

func openSelectedFinderItem(_ pid: pid_t, name: String) throws -> [String: Any] {
    guard CGPreflightPostEventAccess(), let item = selectedFinderItem(pid, name: name),
          let point = center(of: item),
          onScreenWindows().first(where: { $0.1.contains(point) })?.0 == pid,
          let source = CGEventSource(stateID: .hidSystemState)
    else { throw ProbeError("The selected Finder item has no unobscured click target") }
    for count in 1...2 {
        guard frontmostPID() == pid,
              let down = CGEvent(mouseEventSource: source, mouseType: .leftMouseDown,
                                 mouseCursorPosition: point, mouseButton: .left),
              let up = CGEvent(mouseEventSource: source, mouseType: .leftMouseUp,
                               mouseCursorPosition: point, mouseButton: .left)
        else { throw ProbeError("Finder lost focus before double-click") }
        down.setIntegerValueField(.mouseEventClickState, value: Int64(count))
        up.setIntegerValueField(.mouseEventClickState, value: Int64(count))
        down.post(tap: .cghidEventTap)
        Thread.sleep(forTimeInterval: 0.025)
        up.post(tap: .cghidEventTap)
        Thread.sleep(forTimeInterval: 0.045)
    }
    return ["x": point.x, "y": point.y]
}

@MainActor final class IMEReadback: NSObject {
    let editor: NSTextView
    private var lastSample: Data?

    init(editor: NSTextView) {
        self.editor = editor
    }

    @objc func sample(_ timer: Timer) {
        let range = editor.markedRange()
        let value: [String: Any] = [
            "text": editor.string,
            "has_marked_text": editor.hasMarkedText(),
            "marked_range": range.location == NSNotFound ? NSNull() : [range.location, range.length],
        ]
        guard let sample = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]),
              sample != lastSample else { return }
        lastSample = sample
        FileHandle.standardOutput.write(sample + Data([0x0a]))
    }
}

@MainActor func runFocusReceiver(recordIME: Bool) {
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 420, height: 180),
                          styleMask: [.titled], backing: .buffered, defer: false)
    window.title = recordIME ? "Freely IME verification" : "Freely focus verification"
    let editor = NSTextView(frame: NSRect(x: 0, y: 0, width: 420, height: 180))
    editor.isRichText = false
    editor.setAccessibilityLabel("Control text editor")
    window.contentView = editor
    if recordIME, let screen = NSScreen.main {
        // Keep a test-owned backing behind the editor crop during manual readback.
        window.setFrame(screen.visibleFrame, display: false)
    } else {
        window.center()
    }
    window.makeKeyAndOrderFront(nil)
    window.makeFirstResponder(editor)
    app.activate(ignoringOtherApps: true)
    let timer = recordIME ? Timer(
        timeInterval: 0.05, target: IMEReadback(editor: editor),
        selector: #selector(IMEReadback.sample(_:)), userInfo: nil, repeats: true
    ) : nil
    if let timer { RunLoop.main.add(timer, forMode: .common) }
    withExtendedLifetime(window) { app.run() }
    timer?.invalidate()
}

if let mode = CommandLine.arguments.dropFirst().first, mode == "focus-receiver" || mode == "ime-receiver" {
    MainActor.assumeIsolated { runFocusReceiver(recordIME: mode == "ime-receiver") }
    exit(0)
}

func run() throws -> [String: Any] {
    let arguments = Array(CommandLine.arguments.dropFirst())
    let usage = "Expected preflight, frontmost, activate, input-select/enable/disable, keys, repeat-key, surfaces, click, aimed-click, scroll, editor, editor-ime, editor-select, finder-selected or finder-open"
    guard let command = arguments.first else { throw ProbeError(usage) }
    switch command {
    case "preflight":
        return [
            "accessibility": AXIsProcessTrusted(),
            "post_events": CGPreflightPostEventAccess(),
            "listen_events": CGPreflightListenEventAccess(),
            "secure_input": IsSecureEventInputEnabled(),
            "frontmost_pid": frontmostPID() as Any,
            "current_input": currentInput() as Any,
            "enabled_inputs": inputSources().compactMap { inputProperty($0, kTISPropertyInputSourceID) },
        ]
    case "frontmost":
        let app = NSWorkspace.shared.frontmostApplication
        return ["pid": app?.processIdentifier as Any, "bundle_id": app?.bundleIdentifier as Any]
    case "activate":
        guard arguments.count == 2, let pid = pid_t(arguments[1]),
              let app = NSRunningApplication(processIdentifier: pid)
        else { throw ProbeError("Expected a running application PID") }
        _ = app.activate(options: [])
        return ["requested_pid": pid]
    case "input-select", "input-enable", "input-disable":
        guard arguments.count == 2 else { throw ProbeError("Expected an input source ID") }
        return try setInput(arguments[1], action: command)
    case "keys":
        guard arguments.count >= 5, let foreground = pid_t(arguments[1]),
              let focus = pid_t(arguments[2]), let modifiers = UInt8(arguments[3])
        else { throw ProbeError("Expected foreground PID, focus PID (0 for none), modifier bitmask and physical key codes") }
        let keys = arguments.dropFirst(4).compactMap(CGKeyCode.init)
        guard keys.count == arguments.count - 4 else { throw ProbeError("Invalid physical key code") }
        try keyEvents(keys, modifiers: modifiers, frontmost: foreground, focusPID: focus == 0 ? nil : focus)
        return ["posted": keys]
    case "repeat-key":
        guard arguments.count == 4, let foreground = pid_t(arguments[1]),
              let modifiers = UInt8(arguments[2]), let key = CGKeyCode(arguments[3])
        else { throw ProbeError("Expected foreground PID, modifier bitmask and physical key code") }
        let repeatCount = 3
        try keyEvents([key], modifiers: modifiers, frontmost: foreground, focusPID: nil, repeatCount: repeatCount)
        return ["posted": [key], "repeats": repeatCount]
    case "surfaces":
        let pids = arguments.dropFirst(2).compactMap(pid_t.init)
        guard arguments.count >= 3, let menuOwner = pid_t(arguments[1]), pids.count == arguments.count - 2
        else { throw ProbeError("Expected a menu owner PID (0 for none) and process IDs to inspect") }
        let windows = onScreenWindows().filter { pids.contains($0.0) && !$0.1.isEmpty }
        let items = menuOwner == 0 ? 0 : try menuItemCount(menuOwner)
        return ["window_pids": windows.map(\.0), "menu_owner": menuOwner, "menu_items": items]
    case "click", "aimed-click":
        guard arguments.count == 3 || arguments.count == 5, let pid = pid_t(arguments[1])
        else { throw ProbeError("Expected window-owner PID, control label and optional fallback coordinates") }
        return try click(pid: pid, label: arguments[2],
                         x: arguments.count == 5 ? Double(arguments[3]) : nil,
                         y: arguments.count == 5 ? Double(arguments[4]) : nil,
                         aimPointer: command == "aimed-click")
    case "scroll":
        guard arguments.count == 5, let pid = pid_t(arguments[1]), let x = Double(arguments[2]),
              let y = Double(arguments[3]), let pixels = Int32(arguments[4])
        else { throw ProbeError("Expected window-owner PID, coordinates and scroll distance in pixels") }
        return try scroll(pid: pid, x: x, y: y, pixels: pixels)
    case "editor", "editor-ime":
        guard arguments.count == 2, let pid = pid_t(arguments[1]) else { throw ProbeError("Expected panel PID") }
        return editorState(pid, inspectIME: command == "editor-ime")
    case "editor-select":
        guard arguments.count == 4, let pid = pid_t(arguments[1]), let location = Int(arguments[2]),
              let length = Int(arguments[3]) else { throw ProbeError("Expected panel PID and selection range") }
        return try selectEditorRange(pid, location: location, length: length)
    case "finder-selected", "finder-open":
        guard arguments.count == 3, let pid = pid_t(arguments[1]) else { throw ProbeError("Expected Finder PID and bundle name") }
        if command == "finder-open" { return try openSelectedFinderItem(pid, name: arguments[2]) }
        return ["selected": selectedFinderItem(pid, name: arguments[2]) != nil]
    default:
        throw ProbeError(usage)
    }
}

do {
    let data = try JSONSerialization.data(withJSONObject: run(), options: [.sortedKeys])
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([0x0a]))
} catch {
    FileHandle.standardError.write(Data("\(error)\n".utf8))
    exit(1)
}
