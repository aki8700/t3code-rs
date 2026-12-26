// Adapted from GeminiDock c3a6ab5 (see GeminiDock-LICENSE).
import AppKit
import ApplicationServices

func attr(_ element: AXUIElement, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, key as CFString, &value) == .success else { return nil }
    return value
}

func find(_ element: AXUIElement, _ depth: Int, includeRows: Bool = false, where matches: (AXUIElement) -> Bool) -> AXUIElement? {
    if matches(element) { return element }
    guard depth > 0, includeRows || attr(element, "AXRole") as? String != "AXRow" else { return nil }
    for child in attr(element, "AXChildren") as? [AXUIElement] ?? [] {
        if let match = find(child, depth - 1, includeRows: includeRows, where: matches) { return match }
    }
    return nil
}

guard AXIsProcessTrusted(),
      let running = NSRunningApplication.runningApplications(withBundleIdentifier: "com.google.GeminiMacOS").first
else { exit(10) }
let app = AXUIElementCreateApplication(running.processIdentifier)

// The read fails while the app is briefly unresponsive.
let readDeadline = Date().addingTimeInterval(3)
var readWindows = attr(app, "AXWindows") as? [AXUIElement]
while readWindows == nil && Date() < readDeadline {
    RunLoop.current.run(until: Date().addingTimeInterval(0.1))
    readWindows = attr(app, "AXWindows") as? [AXUIElement]
}
guard let windows = readWindows,
      let window = windows.first(where: { attr($0, "AXMain") as? Bool == true }) ?? (windows.count == 1 ? windows.first : nil)
else { exit(11) }

func control(_ id: String) -> AXUIElement? {
    find(window, 18) { attr($0, "AXIdentifier") as? String == id }
}

func model() -> String? {
    guard let selector = control("tab_stop_model_selector"),
          let label = attr(selector, "AXDescription") as? String else { return nil }
    if label.contains("自動") || label.contains("自动") { return "auto" }
    // App names of 4 Hydrogen.
    if label.contains("ヘリウム") || label.lowercased().contains("helium") { return "hydrogen" }
    return ["hydrogen", "argon", "neon", "carbon", "auto"].first { label.lowercased().contains($0) }
}

func nextModel() -> AXUIElement? {
    guard let bar = attr(app, "AXMenuBar"), CFGetTypeID(bar) == AXUIElementGetTypeID() else { return nil }
    return find(bar as! AXUIElement, 6) {
        ["次のモデル", "Next Model", "下一个模型"].contains(attr($0, "AXTitle") as? String ?? "")
    }
}

switch CommandLine.arguments.dropFirst().first {
case "probe":
    print(model() ?? "unknown", nextModel() != nil, running.isActive)
case "maintain":
    // Never terminate forcibly, or when the app cannot prove it is idle.
    guard let launched = running.launchDate, Date().timeIntervalSince(launched) >= 20 * 3600,
          windows.count == 1, !running.isActive, control("sidebar_header_search") != nil,
          let field = find(window, 18, where: { attr($0, "AXRole") as? String == "AXTextArea" }),
          attr(field, "AXValue") as? String == "", control("stop_button") == nil,
          find(window, 18, includeRows: true, where: { element in
              if ["AXSheet", "AXDialog", "AXPopover"].contains(attr(element, "AXRole") as? String ?? "") { return true }
              guard (attr(element, "AXIdentifier") as? String)?.hasPrefix("sidebar.conversation.") == true else { return false }
              guard let label = attr(element, "AXDescription") as? String else { return true }
              return ["処理中", "要確認", "確認待ち", "承認待ち", "running", "working", "in progress",
                      "needs attention", "waiting for approval", "进行中", "需要注意"].contains { label.lowercased().hasSuffix($0) }
          }) == nil, !running.isActive, attr(field, "AXValue") as? String == "" else { exit(12) }
    guard running.terminate() else { exit(13) }
    let deadline = Date().addingTimeInterval(4)
    while !running.isTerminated && Date() < deadline { RunLoop.current.run(until: Date().addingTimeInterval(0.1)) }
    exit(running.isTerminated ? 0 : 14)
case "model":
    guard let target = CommandLine.arguments.last, let item = nextModel() else { exit(12) }
    var seen = Set<String>()
    while let current = model(), seen.insert(current).inserted {
        if current == target { exit(0) }
        guard AXUIElementPerformAction(item, kAXPressAction as CFString) == .success else { exit(13) }
        let deadline = Date().addingTimeInterval(1.5)
        while model() == current && Date() < deadline { RunLoop.current.run(until: Date().addingTimeInterval(0.05)) }
    }
    exit(14)
case "type":
    let data = FileHandle.standardInput.readDataToEndOfFile()
    guard let prompt = String(data: data, encoding: .utf8), !prompt.isEmpty,
          let field = find(window, 18, where: { attr($0, "AXRole") as? String == "AXTextArea" }),
          control("stop_button") == nil, attr(field, "AXValue") as? String == "" else { exit(15) }
    exit(AXUIElementSetAttributeValue(field, kAXValueAttribute as CFString, prompt as CFString) == .success ? 0 : 16)
case "submit":
    let data = FileHandle.standardInput.readDataToEndOfFile()
    guard let prompt = String(data: data, encoding: .utf8), !prompt.isEmpty,
          let send = control("send_button"),
          let field = find(window, 18, where: { attr($0, "AXRole") as? String == "AXTextArea" }),
          attr(field, "AXValue") as? String == prompt,
          attr(send, "AXEnabled") as? Bool == true,
          control("stop_button") == nil else { exit(15) }
    // After AXPress, even an error can mean that the task started.
    exit(AXUIElementPerformAction(send, kAXPressAction as CFString) == .success ? 0 : 20)
default: exit(2)
}
