import AppKit
import Testing

/// Real AppKit calls in the test process itself, which `KeepsWindowsHidden` answers. The windows
/// are transparent and off every display, so a guard that failed would still show nobody anything.
@Suite(
  "the tests' own windows stay off the screen",
  .enabled(
    if: ProcessInfo.processInfo.environment["ZENO_GUI_TESTS"] != "1", "real windows are asked for"))
@MainActor
struct WindowsStayHiddenTests {
  private func window(_ type: NSWindow.Type = NSWindow.self) -> NSWindow {
    let window = type.init(
      contentRect: NSRect(x: -9000, y: -9000, width: 50, height: 50), styleMask: .borderless,
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.alphaValue = 0
    window.ignoresMouseEvents = true
    return window
  }

  private func onScreen() -> Int {
    let listed =
      CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    let own = ProcessInfo.processInfo.processIdentifier
    return listed.count { $0[kCGWindowOwnerPID as String] as? Int32 == own }
  }

  @Test("a window ordered in says it is visible and is not on the screen")
  func ordering() {
    _ = NSApplication.shared
    let ways: [(NSWindow) -> Void] = [
      { $0.orderFront(nil) }, { $0.orderBack(nil) }, { $0.orderFrontRegardless() },
      { $0.makeKeyAndOrderFront(nil) }, { $0.order(.above, relativeTo: 0) },
    ]
    for (index, show) in ways.enumerated() {
      for type in [NSWindow.self, NSPanel.self] {
        let window = window(type)
        #expect(!window.isVisible)
        show(window)
        #expect(window.isVisible && !window.isKeyWindow, "way \(index)")
        #expect(onScreen() == 0, "way \(index)")
        window.orderOut(nil)
        #expect(!window.isVisible, "way \(index)")
      }
    }
  }

  @Test("a sheet is attached to its host and ends with its answer, with neither on the screen")
  func sheets() {
    _ = NSApplication.shared
    let (host, sheet, next) = (window(), window(), window())
    var answers: [NSApplication.ModalResponse] = []
    host.beginSheet(sheet) { answers.append($0) }
    host.beginSheet(next) { answers.append($0) }
    #expect(host.attachedSheet === sheet && host.sheets == [sheet, next])
    #expect(sheet.isSheet && sheet.sheetParent === host)
    #expect(onScreen() == 0)

    host.endSheet(sheet, returnCode: .OK)
    #expect(answers == [.OK] && host.attachedSheet === next && !sheet.isSheet)
    host.endSheet(next)
    #expect(answers == [.OK, .stop] && host.sheets.isEmpty)
  }

  @Test("a panel over a window is its child, and not on the screen")
  func children() {
    _ = NSApplication.shared
    let (parent, panel) = (window(), window(NSPanel.self))
    parent.orderFront(nil)
    parent.addChildWindow(panel, ordered: .above)
    #expect(parent.childWindows == [panel])
    #expect(onScreen() == 0)
    parent.removeChildWindow(panel)
  }
}
