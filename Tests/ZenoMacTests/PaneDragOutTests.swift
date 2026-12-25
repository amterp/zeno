import AppKit
import Testing
import os

@testable import ZenoMac

private let dragged = PaneKey(daemon: "devenv", pane: "p1")
private let screen = CGRect(x: 0, y: 0, width: 1600, height: 1000)

/// A core whose one window holds the tabs it is given, each a list of panes, and which gives a
/// pane a tab of its own when asked.
private final class ArrangingCore: Sendable {
  private let tabs: OSAllocatedUnfairLock<[[String]]>
  private let refusal: String?

  init(_ tabs: [[String]], refusing refusal: String? = nil) {
    self.tabs = OSAllocatedUnfairLock(initialState: tabs)
    self.refusal = refusal
  }

  func answer(_ request: Zeno_Request) -> Zeno_Response.OneOf_Payload? {
    switch request.payload {
    case .readWindow:
      var window = Zeno_Window()
      window.roster.tabs = tabs.withLock { $0 }.enumerated().map { index, panes in
        .with { tab in
          tab.tabID = "tab-\(index + 1)"
          tab.panes = panes.map { pane in
            .with {
              $0.daemonID = dragged.daemon
              $0.paneID = pane
              $0.label = pane
            }
          }
        }
      }
      return .window(window)
    case .arrangePane(let arrange) where arrange.newTab:
      if let refusal { return .failure(.with { $0.reason = refusal }) }
      tabs.withLock { tabs in
        tabs = tabs.map { $0.filter { $0 != arrange.paneID } } + [[arrange.paneID]]
      }
      return nil
    default: return nil
    }
  }
}

@MainActor
private final class Source: NSObject, NSWindowDelegate, PaneDragSource {
  let name = "window-1"
  var isFullScreen = false
  var movedTo: CGPoint?
  var told: [String] = []

  func windowSize(for pane: PaneKey) -> CGSize { CGSize(width: 700, height: 500) }
  func move(topLeft: CGPoint) { movedTo = topLeft }
  func tell(_ heading: String, _ reason: String) { told.append("\(heading): \(reason)") }
}

/// One drag, over a Zeno window that covers the left half of the screen.
@MainActor
private final class Drag {
  let source = Source()
  let recorder: RecordingDispatcher
  let item: NSDraggingItem
  private let session: HeadlessDraggingSession
  private let out: PaneDragOut
  private var buttonDown = true
  private(set) var opened: [Core.WindowAsked] = []
  private let before = Core.openWindowAsked

  init(_ tabs: [[String]], refusing refusal: String? = nil, windowOpens: Bool = true) {
    let core = ArrangingCore(tabs, refusing: refusal)
    recorder = seam(RecordingDispatcher { core.answer($0) })
    Windows.forgetAll()
    let carried = NSPasteboardItem()
    carried.setString(PaneDrop.payload(dragged), forType: PaneDrop.type)
    item = NSDraggingItem(pasteboardWriter: carried)
    item.setDraggingFrame(
      CGRect(x: 90, y: 90, width: 80, height: 40),
      contents: PaneHeaderView.preview(for: CGSize(width: 400, height: 200)))
    session = HeadlessDraggingSession(
      NSPasteboard(name: .init("dev.zeno.tests.drag-out")), items: [item])
    out = PaneDragOut(dragged, from: source)
    out.isOutside = { $0.x >= 800 }
    out.buttonIsDown = { [unowned self] in buttonDown }
    out.screens = { [screen] }
    Core.openWindowAsked = { [unowned self] asked in
      opened.append(asked)
      if windowOpens { Windows.register(StandIn("window-2")) }
    }
  }

  func finish() {
    Core.openWindowAsked = before
    Windows.forgetAll()
  }

  func move(to point: CGPoint) {
    HeadlessScreen.shared.pointer = point
    out.moved(session)
  }

  func letGo(at point: CGPoint, operation: NSDragOperation = [], escaped: Bool = false) async {
    move(to: point)
    buttonDown = escaped
    out.ended(session, operation: operation)
    await settled()
  }

  var arranged: [Zeno_Request] {
    recorder.sent(since: 0) { if case .arrangePane = $0.payload { true } else { false } }
  }
}

@Suite("dragging a pane out of every window", .ownsTheSeam)
@MainActor
struct PaneDragOutTests {
  @Test("opens a window where it was let go, onto a tab the pane was given")
  func opensAWindow() async throws {
    let drag = Drag([["p1", "p2"]])
    defer { drag.finish() }
    await drag.letGo(at: CGPoint(x: 850, y: 900))
    let sent = try #require(drag.arranged.first).arrangePane
    #expect(drag.arranged.count == 1)
    #expect(sent.newTab && sent.paneID == "p1" && sent.daemonID == "devenv")
    let asked = try #require(drag.opened.first)
    #expect(asked.fresh && asked.tab == "tab-2")
    #expect(asked.frame == CGRect(x: 836, y: 408, width: 700, height: 500))
    #expect(drag.source.told.isEmpty && drag.source.movedTo == nil)
  }

  @Test("a pane alone in its tab takes that tab along")
  func takesItsTab() async {
    let drag = Drag([["p2"], ["p1"]])
    defer { drag.finish() }
    await drag.letGo(at: CGPoint(x: 850, y: 900))
    #expect(drag.arranged.isEmpty)
    #expect(drag.opened.map(\.tab) == ["tab-2"])
  }

  @Test(
    "a window's only pane moves the window, and not one in full screen", arguments: [true, false])
  func theOnlyPane(fullScreen: Bool) async {
    let drag = Drag([["p1"]])
    defer { drag.finish() }
    drag.source.isFullScreen = fullScreen
    await drag.letGo(at: CGPoint(x: 850, y: 900))
    #expect(drag.opened.isEmpty && drag.arranged.isEmpty)
    #expect(drag.source.movedTo == (fullScreen ? nil : CGPoint(x: 836, y: 908)))
    #expect(drag.item.draggingFrame.width == (fullScreen ? 80 : 700))
  }

  @Test("Escape, a drop that landed, and a drop on nothing inside a window open nothing")
  func opensNothing() async {
    for (point, operation, escaped) in [
      (CGPoint(x: 850, y: 900), NSDragOperation(), true),
      (CGPoint(x: 850, y: 900), NSDragOperation.move, false),
      (CGPoint(x: 400, y: 500), NSDragOperation(), false),
    ] {
      let drag = Drag([["p1", "p2"]])
      await drag.letGo(at: point, operation: operation, escaped: escaped)
      #expect(drag.opened.isEmpty && drag.arranged.isEmpty)
      drag.finish()
    }
  }

  @Test("says why when the pane may not leave its tab, and when no window opens")
  func refusals() async {
    let kept = Drag([["p1", "p2"]], refusing: "It is pinned.")
    await kept.letGo(at: CGPoint(x: 850, y: 900))
    #expect(kept.opened.isEmpty)
    #expect(kept.source.told.first?.contains("It is pinned.") == true)
    kept.finish()

    let unopened = Drag([["p1", "p2"]], windowOpens: false)
    await unopened.letGo(at: CGPoint(x: 850, y: 900))
    #expect(unopened.source.told.count == 1)
    unopened.finish()
  }

  @Test("the preview is the new window's outline while outside, and the pane's again inside")
  func theOutline() {
    let drag = Drag([["p1", "p2"]])
    defer { drag.finish() }
    drag.move(to: CGPoint(x: 100, y: 100))
    #expect(drag.item.draggingFrame == CGRect(x: 90, y: 90, width: 80, height: 40))
    drag.move(to: CGPoint(x: 850, y: 900))
    #expect(drag.item.draggingFrame == CGRect(x: 836, y: 408, width: 700, height: 500))
    #expect(drag.item.imageComponents?.count == 1)
    drag.move(to: CGPoint(x: 700, y: 900))
    #expect(drag.item.draggingFrame.size == CGSize(width: 80, height: 40))
    #expect(drag.item.draggingFrame.contains(CGPoint(x: 700, y: 900)))
  }

  @Test("the agent list follows the drag of a pane's row, and not of a tab's caption")
  func fromTheAgentList() {
    let source = Source()
    let window = NSWindow(
      contentRect: CGRect(x: 0, y: 0, width: 200, height: 300), styleMask: [], backing: .buffered,
      defer: true)
    window.isReleasedWhenClosed = false
    window.delegate = source
    let table = SidebarTable(frame: CGRect(x: 0, y: 0, width: 200, height: 300))
    window.contentView = table
    for (isCaption, follows) in [(false, true), (true, false)] {
      let carried = NSPasteboardItem()
      carried.setString(PaneDrop.payload(dragged), forType: PaneDrop.type)
      if isCaption { carried.setString("tab-1", forType: SidebarView.draggedTab) }
      let pasteboard = NSPasteboard(name: .init("dev.zeno.tests.drag-out-row"))
      pasteboard.clearContents()
      pasteboard.writeObjects([carried])
      let session = HeadlessDraggingSession(pasteboard, items: [])
      table.draggingSession(session, willBeginAt: .zero)
      #expect((table.dragOut != nil) == follows)
      table.dragOut?.isOutside = { _ in false }
      table.draggingSession(session, movedTo: .zero)
      table.draggingSession(session, endedAt: .zero, operation: [])
      #expect(table.dragOut == nil)
    }
  }

  @Test("another app's window over Zeno's is outside, and its menu bar over Zeno's is not")
  func covered() {
    let point = CGPoint(x: 50, y: 50)
    let frame = CGRect(x: 0, y: 0, width: 100, height: 100)
    let ours = PaneDragOut.Shown(frame: frame, isZenos: true, layer: 0)
    let floating = PaneDragOut.Shown(frame: frame, isZenos: true, layer: 3)
    let theirs = PaneDragOut.Shown(frame: frame, isZenos: false, layer: 0)
    let menuBar = PaneDragOut.Shown(frame: frame, isZenos: false, layer: 25)
    let elsewhere = PaneDragOut.Shown(
      frame: frame.offsetBy(dx: 200, dy: 0), isZenos: false, layer: 0)
    #expect(PaneDragOut.isOutside(point, of: [theirs, ours]))
    #expect(!PaneDragOut.isOutside(point, of: [ours, theirs]))
    #expect(!PaneDragOut.isOutside(point, of: [floating, theirs]))
    #expect(!PaneDragOut.isOutside(point, of: [menuBar, elsewhere, ours]))
    #expect(PaneDragOut.isOutside(point, of: []))
  }

  @Test("the window stays whole on the screen it is dropped on, and no smaller than one gets")
  func fits() {
    let second = CGRect(x: 1600, y: 0, width: 800, height: 600)
    let screens = [screen, second]
    let corner = PaneDragOut.frame(
      topLeft: CGPoint(x: 1500, y: 100), size: CGSize(width: 700, height: 500), screens: screens)
    #expect(corner == CGRect(x: 900, y: 0, width: 700, height: 500))
    let large = PaneDragOut.frame(
      topLeft: CGPoint(x: 1700, y: 500), size: CGSize(width: 1200, height: 900), screens: screens)
    #expect(large == second)
    let small = PaneDragOut.frame(
      topLeft: CGPoint(x: 10, y: 900), size: CGSize(width: 50, height: 50), screens: screens)
    #expect(small.size == ZenoWindow.smallestSizePoints)
  }
}
