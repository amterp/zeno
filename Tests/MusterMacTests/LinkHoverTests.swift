import AppKit
import MusterRenderer
import Testing

@testable import MusterMac

// The pointer over a pane, and the link under it.
//
// libghostty decides both - it knows which cell is a link and whether the modifier that opens one
// is held - and reports them to the surface. What is Muster's is turning that into a cursor and a
// line of text, which is what says a link can be clicked before anybody clicks it.

@Suite("hovering a link", .ownsTheSeam)
@MainActor
struct LinkHoverTests {
  @Test("each shape gets the cursor Ghostty draws for it, and a link gets the hand")
  func theCursors() {
    // AppKit has no I-beam or arrow until there is an application: both are nil, and a nil
    // `NSCursor` traps in `#expect`.
    _ = NSApplication.shared
    #expect(SurfaceView.cursor(for: .link) == .pointingHand)
    #expect(SurfaceView.cursor(for: .text) == .iBeam)
    #expect(SurfaceView.cursor(for: .arrow) == .arrow)
    #expect(SurfaceView.cursor(for: .grabbing) == .closedHand)
  }

  @Test("the pane's cursor is the shape its surface last asked for")
  func theCursorFollowsTheSurface() {
    _ = recorder()
    let recording = RecordingSurface()
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
    view.attach(recording, typeable: true)
    #expect(view.cursor == .iBeam, "a pane starts with the cursor for text")

    recording.onPointerShape?(.link)
    #expect(view.cursor == .pointingHand)

    recording.onPointerShape?(.text)
    #expect(view.cursor == .iBeam)
  }

  @Test("the pointer hides when the surface asks, and comes back when it asks again")
  func thePointerHidesWhileTyping() {
    _ = recorder()
    let recording = RecordingSurface()
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
    view.attach(recording, typeable: true)
    #expect(!view.pointerHidden)

    recording.onPointerVisibility?(false)
    #expect(view.pointerHidden)

    recording.onPointerVisibility?(true)
    #expect(!view.pointerHidden)
  }

  @Test("the link under the pointer shows at the pane's bottom left, and goes when it leaves")
  func theBanner() {
    _ = recorder()
    let recording = RecordingSurface()
    let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let terminal = SurfaceView(frame: frame)
    let chrome = PaneChrome(frame: frame, content: terminal)
    terminal.attach(recording, typeable: true)
    #expect(chrome.shownLink == nil)

    recording.onHoverLink?("https://example.com/a")
    recording.onCustomLinkHover?(nil)
    chrome.layoutSubtreeIfNeeded()
    #expect(chrome.shownLink == "https://example.com/a")
    // Over the terminal, and never in the way of a click on it.
    #expect(chrome.hitTest(NSPoint(x: 12, y: 10)) === terminal)

    recording.onHoverLink?(nil)
    #expect(chrome.shownLink == nil)
  }

  /// A pane in a key window with Cmd held and the pointer at (10, 10).
  private func pointedAt() -> (SurfaceView, RecordingSurface) {
    let surface = RecordingSurface()
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
    view.attach(surface, typeable: true)
    view.apply(windowIsKey: true)
    view.heldModifiers = { .command }
    view.mouseMoved(with: event(.mouseMoved))
    return (view, surface)
  }

  private func event(_ type: NSEvent.EventType) -> NSEvent {
    NSEvent.mouseEvent(
      with: type, location: NSPoint(x: 10, y: 90), modifierFlags: .command, timestamp: 0,
      windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
  }

  private let lookedAgain = RecordingSurface.PointerRefresh(
    point: NSPoint(x: 10, y: 10), modifiers: .command)

  @Test("new link rules are looked up once under a still pointer, as nobody's use of the pane")
  func newRulesReachAStillPointer() {
    let core = recorder()
    let (view, surface) = pointedAt()
    var reports: [Core.Pointer] = []
    view.onPointer = { reports.append($0) }
    let asked = core.requests.count

    surface.onLinkRulesChanged?()

    #expect(surface.pointerRefreshes == [lookedAgain])
    view.mouseMoved(with: event(.mouseMoved))
    #expect(surface.pointerRefreshes == [lookedAgain], "one change is looked up once")
    #expect(reports.count == 1, "only the move is the person's")
    #expect(core.requests.count == asked)
  }

  @Test("new link rules show nothing in a window that is not key until it is")
  func newRulesWaitForTheWindow() {
    _ = recorder()
    let (view, surface) = pointedAt()
    view.apply(windowIsKey: false)

    surface.onLinkRulesChanged?()
    surface.onLinkRulesChanged?()
    #expect(surface.pointerRefreshes.isEmpty)

    view.apply(windowIsKey: true)
    view.apply(windowIsKey: true)
    #expect(surface.pointerRefreshes == [lookedAgain])
  }

  @Test("new link rules are looked up with the modifiers held now, not those last seen")
  func newRulesUseTheModifiersHeld() {
    _ = recorder()
    let (view, surface) = pointedAt()
    view.apply(windowIsKey: false)
    surface.onLinkRulesChanged?()
    view.heldModifiers = { [] }

    view.apply(windowIsKey: true)

    #expect(surface.pointerRefreshes == [.init(point: lookedAgain.point, modifiers: [])])
  }

  @Test("new link rules wait for a pane that is off screen to come back")
  func newRulesWaitForThePane() async {
    _ = recorder()
    let (view, surface) = pointedAt()
    let hide: [@MainActor (Bool) -> Void] = [
      { view.apply(parked: $0) }, { view.apply(covered: $0) },
      { view.apply(windowIsVisible: !$0) },
    ]
    for (times, hidden) in hide.enumerated() {
      hidden(true)
      surface.onLinkRulesChanged?()
      #expect(surface.pointerRefreshes.count == times)
      hidden(false)
      await until("the link to be looked up") { surface.pointerRefreshes.count == times + 1 }
    }
    #expect(surface.pointerRefreshes == [lookedAgain, lookedAgain, lookedAgain])
  }

  @Test("new link rules leave a pointer that has gone alone, and one hidden by typing hidden")
  func newRulesNeedAPointer() {
    _ = recorder()
    let (view, surface) = pointedAt()
    surface.onPointerVisibility?(false)
    surface.onLinkRulesChanged?()
    #expect(surface.pointerRefreshes.isEmpty)
    surface.onPointerVisibility?(true)
    view.mouseMoved(with: event(.mouseMoved))
    #expect(surface.pointerRefreshes == [lookedAgain])

    view.mouseExited(with: event(.mouseMoved))
    surface.onLinkRulesChanged?()
    #expect(surface.pointerRefreshes == [lookedAgain])
  }

  @Test("new link rules wait for a drag to end")
  func newRulesWaitForADrag() {
    _ = recorder()
    let (view, surface) = pointedAt()
    view.mouseDown(with: event(.leftMouseDown))
    surface.onLinkRulesChanged?()
    view.mouseDragged(with: event(.leftMouseDragged))
    #expect(surface.pointerRefreshes.isEmpty)

    view.mouseUp(with: event(.leftMouseUp))
    #expect(surface.pointerRefreshes == [lookedAgain])
  }
}
