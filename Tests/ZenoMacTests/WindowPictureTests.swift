import AppKit
import Testing

@testable import ZenoMac

// Taken in a headless process of its own, since only there can a window be pictured without one
// appearing on the screen of whoever runs the tests.

private final class Filled: NSView {
  private let color: NSColor

  init(_ color: NSColor, _ size: NSSize) {
    self.color = color
    super.init(frame: NSRect(origin: .zero, size: size))
  }

  required init?(coder: NSCoder) { nil }

  override func draw(_ dirtyRect: NSRect) {
    color.setFill()
    bounds.fill()
  }
}

@MainActor
private func filled(_ color: NSColor, _ frame: NSRect, style: NSWindow.StyleMask) -> NSWindow {
  let window = NSWindow(contentRect: frame, styleMask: style, backing: .buffered, defer: false)
  window.isReleasedWhenClosed = false
  window.contentView = Filled(color, frame.size)
  return window
}

/// Which of red, green and blue a point is, measured in points from the picture's top left.
private func hue(_ shot: WindowScreenshot, _ x: Int, _ y: Int) -> String {
  guard let bitmap = NSBitmapImageRep(data: shot.png),
    let color = bitmap.colorAt(x: x * 2, y: y * 2)?.usingColorSpace(.sRGB)
  else { return "nothing" }
  let (red, green, blue) = (color.redComponent, color.greenComponent, color.blueComponent)
  if red > 0.8, green < 0.4, blue < 0.4 { return "red" }
  if green > 0.8, red < 0.6, blue < 0.4 { return "green" }
  if blue > 0.8, red < 0.4, green < 0.4 { return "blue" }
  return "other"
}

@Suite("Window pictures")
struct WindowPictureTests {
  @Test("a window is pictured at twice its points, with its panels, sheet and menu over it")
  func whatIsOverAWindow() async {
    await #expect(processExitsWith: .success) { @MainActor in
      HeadlessIntercepts.install()
      let window = filled(
        NSColor(srgbRed: 1, green: 0, blue: 0, alpha: 1),
        NSRect(x: 100, y: 100, width: 400, height: 300), style: [.borderless])
      window.makeKeyAndOrderFront(nil)
      let panel = filled(
        NSColor(srgbRed: 0, green: 1, blue: 0, alpha: 1),
        NSRect(x: 100, y: 100, width: 50, height: 50), style: [.borderless])
      window.addChildWindow(panel, ordered: .above)

      let plain = try await WindowPicture.take(of: window)
      #expect((plain.widthPx, plain.heightPx) == (800, 600))
      #expect((plain.widthPoints, plain.heightPoints) == (400, 300))
      #expect(hue(plain, 200, 20) == "red")
      #expect(hue(plain, 20, 280) == "green")

      let sheet = filled(
        NSColor(srgbRed: 0, green: 0, blue: 1, alpha: 1),
        NSRect(x: 0, y: 0, width: 100, height: 60), style: [.borderless])
      window.beginSheet(sheet, completionHandler: nil)
      #expect(hue(try await WindowPicture.take(of: window), 200, 20) == "blue")
      window.endSheet(sheet)
      #expect(hue(try await WindowPicture.take(of: window), 200, 20) == "red")

      let menu = NSMenu()
      menu.addItem(withTitle: "Split Right", action: nil, keyEquivalent: "")
      _ = menu.popUp(positioning: nil, at: NSPoint(x: 200, y: 200), in: window.contentView)
      #expect(hue(try await WindowPicture.take(of: window), 210, 110) != "red")

      window.orderOut(nil)
      await #expect(throws: WindowScreenshotRefusal.self) {
        try await WindowPicture.take(of: window)
      }
      #expect(HeadlessWatch.windowsOnScreen().isEmpty)
    }
  }

  @Test("a window shows through the clear parts of a panel over it")
  func whatIsUnderAClearPanel() async {
    await #expect(processExitsWith: .success) { @MainActor in
      HeadlessIntercepts.install()
      let window = filled(
        NSColor(srgbRed: 1, green: 0, blue: 0, alpha: 1),
        NSRect(x: 100, y: 100, width: 400, height: 300), style: [.borderless])
      window.makeKeyAndOrderFront(nil)
      let panel = filled(
        .clear, NSRect(x: 100, y: 100, width: 50, height: 50), style: [.borderless])
      panel.isOpaque = false
      panel.backgroundColor = .clear
      window.addChildWindow(panel, ordered: .above)

      let picture = try await WindowPicture.take(of: window)
      #expect(hue(picture, 20, 280) == "red")
    }
  }
}
