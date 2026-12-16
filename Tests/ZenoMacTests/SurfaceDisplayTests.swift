import AppKit
import Testing

@testable import ZenoMac

@Suite("a surface follows its window's display")
@MainActor
struct SurfaceDisplayTests {
  @Test("display IDs come from the screen's device description")
  func screenNumber() {
    let key = NSDeviceDescriptionKey("NSScreenNumber")
    #expect(TestScreen([key: NSNumber(value: UInt32.max - 1)]).directDisplayID == UInt32.max - 1)
    #expect(TestScreen([:]).directDisplayID == nil)
    #expect(TestScreen([key: "42"]).directDisplayID == nil)
  }

  @Test("attachment and screen changes send IDs even when both screens have the same scale")
  func attachAndChangeScreen() {
    let window = TestWindow()
    window.testScreen = TestScreen(id: 41)
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 50))
    window.contentView?.addSubview(view)
    let surface = RecordingSurface()
    view.attach(surface, typeable: true)
    #expect(surface.displayIDs == [41])

    window.testScreen = TestScreen(id: 42)
    NotificationCenter.default.post(name: NSWindow.didChangeScreenNotification, object: window)
    #expect(surface.displayIDs == [41, 42])

    window.testScreen = nil
    NotificationCenter.default.post(name: NSWindow.didChangeScreenNotification, object: window)
    #expect(surface.displayIDs == [41, 42])
  }

  @Test("an attached surface follows its view to a new window")
  func moveBetweenWindows() {
    let first = TestWindow()
    first.testScreen = TestScreen(id: 41)
    let second = TestWindow()
    second.testScreen = TestScreen(id: 42)
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 50))
    let surface = RecordingSurface()
    view.attach(surface, typeable: true)
    #expect(surface.displayIDs.isEmpty)

    first.contentView?.addSubview(view)
    #expect(surface.displayIDs == [41])
    second.contentView?.addSubview(view)
    #expect(surface.displayIDs == [41, 42])

    first.testScreen = TestScreen(id: 43)
    NotificationCenter.default.post(name: NSWindow.didChangeScreenNotification, object: first)
    #expect(surface.displayIDs == [41, 42])

    second.testScreen = TestScreen(id: 44)
    NotificationCenter.default.post(name: NSWindow.didChangeScreenNotification, object: second)
    #expect(surface.displayIDs == [41, 42, 44])
  }
}

private final class TestScreen: NSScreen {
  override var deviceDescription: [NSDeviceDescriptionKey: Any] { descriptionValues }
  private let descriptionValues: [NSDeviceDescriptionKey: Any]

  init(_ description: [NSDeviceDescriptionKey: Any]) {
    descriptionValues = description
    super.init()
  }

  convenience init(id: CGDirectDisplayID) {
    self.init([NSDeviceDescriptionKey("NSScreenNumber"): NSNumber(value: id)])
  }
}

@MainActor
private final class TestWindow: NSWindow {
  var testScreen: NSScreen?
  override var screen: NSScreen? { testScreen }
  override var backingScaleFactor: CGFloat { 2 }

  init() {
    super.init(
      contentRect: NSRect(x: 0, y: 0, width: 200, height: 100), styleMask: [.titled],
      backing: .buffered, defer: true)
  }
}
