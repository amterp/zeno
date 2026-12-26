import AppKit
import Testing
import os

@testable import ZenoMac

// Dragging a pane by its header onto another pane's side.
//
// The rules are Ghostty's and live in `PaneDrop`, so most of this is arithmetic. What needs a
// view is that the header is where a hand looks for it and takes the press there from the
// terminal, and that a drop becomes the one request a script can send too, naming both panes
// and the side.

@MainActor private let laptop = PaneKey(daemon: "laptop", pane: "p1")
@MainActor private let neighbor = PaneKey(daemon: "laptop", pane: "p2")
@MainActor private let devenv = PaneKey(daemon: "devenv", pane: "p9")

@Suite("dragging a pane", .ownsTheSeam)
@MainActor
struct PaneDragTests {
  /// The diagonals cut a pane into four triangles, corner to corner whatever its shape, so a
  /// point is nearest the edge whose triangle it is in.
  @Test("a drop goes to the side of the pane the pointer is nearest")
  func theFourTriangles() {
    let wide = CGSize(width: 400, height: 100)
    #expect(PaneDrop.zone(at: CGPoint(x: 10, y: 50), in: wide) == .left)
    #expect(PaneDrop.zone(at: CGPoint(x: 390, y: 50), in: wide) == .right)
    #expect(PaneDrop.zone(at: CGPoint(x: 200, y: 95), in: wide) == .up)
    #expect(PaneDrop.zone(at: CGPoint(x: 200, y: 5), in: wide) == .down)
    // A quarter of the way across and most of the way up: a share of each side rather than a
    // distance in points, so the top wins in a wide pane where points would say left.
    #expect(PaneDrop.zone(at: CGPoint(x: 100, y: 90), in: wide) == .up)

    let tall = CGSize(width: 100, height: 400)
    #expect(PaneDrop.zone(at: CGPoint(x: 10, y: 200), in: tall) == .left)
    #expect(PaneDrop.zone(at: CGPoint(x: 50, y: 390), in: tall) == .up)
  }

  @Test("a point equally near two sides goes left, right, up, down in that order")
  func ties() {
    let square = CGSize(width: 100, height: 100)
    #expect(PaneDrop.zone(at: CGPoint(x: 0, y: 100), in: square) == .left)
    #expect(PaneDrop.zone(at: CGPoint(x: 100, y: 100), in: square) == .right)
    #expect(PaneDrop.zone(at: CGPoint(x: 50, y: 50), in: square) == .left)
  }

  @Test("the overlay fills the half of the pane the dropped pane would take")
  func theOverlay() {
    let bounds = CGRect(x: 0, y: 0, width: 400, height: 200)
    #expect(PaneDrop.overlay(for: .left, in: bounds) == CGRect(x: 0, y: 0, width: 200, height: 200))
    #expect(
      PaneDrop.overlay(for: .right, in: bounds) == CGRect(x: 200, y: 0, width: 200, height: 200))
    #expect(PaneDrop.overlay(for: .up, in: bounds) == CGRect(x: 0, y: 100, width: 400, height: 100))
    #expect(PaneDrop.overlay(for: .down, in: bounds) == CGRect(x: 0, y: 0, width: 400, height: 100))
  }

  /// Every window of the app shares one core, so a pane from any of them can be moved. Another
  /// machine's pane is a place in the same tab's tree, so a drop onto one is a move too. Another
  /// app names panes this core does not follow.
  @Test("a pane drops onto another pane from any window of this app, on either machine")
  func whatIsAccepted() {
    #expect(PaneDrop.accepts(laptop, onto: neighbor, fromThisApp: true))
    #expect(PaneDrop.accepts(laptop, onto: devenv, fromThisApp: true))
    #expect(!PaneDrop.accepts(laptop, onto: laptop, fromThisApp: true))
    #expect(!PaneDrop.accepts(laptop, onto: neighbor, fromThisApp: false))
  }

  /// The agent list takes this payload already, so a pane dragged by its header can land on a
  /// row or a tab caption there, and a row dragged out of the list can land on a pane.
  @Test("a dragged pane is carried as the agent list carries one")
  func thePayload() {
    #expect(PaneDrop.type == SidebarView.draggedPane)
    #expect(PaneDrop.pane(fromPayload: PaneDrop.payload(laptop)) == laptop)
    #expect(PaneDrop.pane(fromPayload: "laptop") == nil)
    #expect(PaneDrop.pane(fromPayload: "\tp1") == nil)
  }

  @Test("the header is the top of the pane, and is what a pane is dragged by")
  func whereTheHeaderIs() {
    let chrome = chrome(width: 400, height: 300)
    let inset = PaneAppearance.inset
    #expect(
      chrome.header.frame
        == CGRect(
          x: inset, y: 300 - inset - PaneHeaderModel.height, width: 400 - 2 * inset,
          height: PaneHeaderModel.height))
    #expect(chrome.header.isHidden == false)
  }

  /// The header is the one place a drag in a pane is Zeno's rather than the program's, so it
  /// has to win the press there and lose it everywhere else.
  @Test("a press on the header is the header's, and a point below it is the terminal's")
  func theHeaderTakesThePress() {
    let chrome = chrome(width: 400, height: 300)
    #expect(chrome.hitTest(NSPoint(x: 200, y: 290)) === chrome.header)
    #expect(chrome.hitTest(NSPoint(x: 20, y: 290)) === chrome.header, "a label is still the header")
    #expect(chrome.hitTest(NSPoint(x: 200, y: 200)) === chrome.content.view)
  }

  @Test("a floating pane's header buttons win a press over its top resize strip")
  func floatingButtonsBeatTheResizeStrip() {
    let chrome = chrome(width: 400, height: 300)
    chrome.isFloating = true
    chrome.header.zoomed = true
    chrome.apply(header: testHeaderRow(neighbor.pane))
    chrome.layoutSubtreeIfNeeded()
    let header = chrome.header
    header.hover(at: NSPoint(x: 100, y: 12))
    for button in [header.zoomButton, header.menuButton] {
      #expect(!button.isHidden)
      let top = chrome.convert(
        NSPoint(x: button.frame.midX, y: button.frame.maxY - 1), from: header)
      #expect(!chrome.resizeEdges(at: top).isEmpty, "the point is in the resize strip")
      #expect(chrome.hitTest(top) === button)
    }
  }

  /// What the pane's right-click menu splits on: the side nearest the click, judged as a drop
  /// is, and the first split when nothing was clicked.
  @Test("a right-click names the side of the pane nearest it")
  func aRightClickNamesItsSide() throws {
    let chrome = chrome(width: 400, height: 300)
    let window = NSWindow(
      contentRect: chrome.frame, styleMask: [.borderless], backing: .buffered, defer: false)
    window.contentView = chrome
    func click(_ x: CGFloat, _ y: CGFloat, _ type: NSEvent.EventType = .rightMouseDown) throws
      -> NSEvent
    {
      try #require(
        NSEvent.mouseEvent(
          with: type, location: NSPoint(x: x, y: y), modifierFlags: [], timestamp: 0,
          windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1,
          pressure: 0))
    }

    #expect(chrome.side(nearest: try click(20, 150)) == .left)
    #expect(chrome.side(nearest: try click(380, 150)) == .right)
    #expect(chrome.side(nearest: try click(200, 280)) == .up)
    #expect(chrome.side(nearest: try click(200, 20)) == .down)
    #expect(chrome.side(nearest: try click(200, 20, .leftMouseDown)) == .down, "a ctrl-click")
    #expect(chrome.side(nearest: nil) == .right)
  }

  @Test("a pane with nothing behind it has no header to grab")
  func noPaneNoHeader() {
    let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let bare = PaneChrome(frame: frame, content: SurfaceView(frame: frame))
    bare.layoutSubtreeIfNeeded()
    #expect(bare.header.isHidden)
  }

  @Test("a pane too short for a header cannot be grabbed by one")
  func tooShortForAGrip() {
    let short = chrome(width: 400, height: PaneHeaderModel.minimumPaneHeight - 1)
    #expect(short.header.isHidden)
    #expect(short.hitTest(NSPoint(x: 200, y: 30)) === short.content.view)
  }

  @Test("the grip shows while the pointer is over the header and not otherwise")
  func theGrip() {
    let header = chrome(width: 400, height: 300).header
    #expect(!header.gripShown)
    header.mouseEntered(with: mouse())
    #expect(header.gripShown)
    header.mouseExited(with: mouse())
    #expect(!header.gripShown)
  }

  @Test("a press on the header asks for the keyboard, as a click on the pane does")
  func aPressFocuses() {
    let chrome = chrome(width: 400, height: 300)
    var asked: [String] = []
    chrome.onFocusRequested = { asked.append($0) }
    chrome.header.mouseDown(with: mouse())
    #expect(asked == ["p2"])
  }

  @Test("a drop on a side asks the core to put the pane there, naming both and the side")
  func aDropIsOneRequest() async {
    let recorder = recorder()
    let chrome = chrome(width: 400, height: 300)
    chrome.onPaneDropped = { dragged, side in
      Core.arrange(pane: dragged, onto: neighbor, side: side)
    }
    let mark = recorder.requests.count

    #expect(chrome.drop(laptop, at: NSPoint(x: 200, y: 10), fromThisApp: true))

    await settled()
    let sent = recorder.sent(since: mark) {
      if case .arrangePane = $0.payload { true } else { false }
    }
    #expect(sent.count == 1)
    #expect(sent.first?.arrangePane.daemonID == "laptop")
    #expect(sent.first?.arrangePane.paneID == "p1")
    #expect(sent.first?.arrangePane.ontoPaneID == "p2")
    #expect(sent.first?.arrangePane.side == "down")
  }

  @Test("a pane from another machine dropped on an edge is one request naming its machine")
  func aDropAcrossMachines() async {
    let recorder = recorder()
    let chrome = chrome(width: 400, height: 300)
    chrome.onPaneDropped = { dragged, side in
      Core.arrange(pane: dragged, onto: neighbor, side: side)
    }
    let mark = recorder.requests.count

    #expect(chrome.drop(devenv, at: NSPoint(x: 200, y: 10), fromThisApp: true))

    await settled()
    let sent = recorder.sent(since: mark) {
      if case .arrangePane = $0.payload { true } else { false }
    }
    #expect(sent.count == 1)
    #expect(sent.first?.arrangePane.daemonID == "devenv")
    #expect(sent.first?.arrangePane.paneID == "p9")
    #expect(sent.first?.arrangePane.ontoPaneID == "p2")
    #expect(sent.first?.arrangePane.side == "down")
  }

  @Test("a drop the pane may not take sends nothing")
  func aRefusedDrop() async {
    let recorder = recorder()
    let chrome = chrome(width: 400, height: 300)
    chrome.onPaneDropped = { dragged, side in
      Core.arrange(pane: dragged, onto: neighbor, side: side)
    }
    let mark = recorder.requests.count

    #expect(!chrome.drop(neighbor, at: NSPoint(x: 200, y: 10), fromThisApp: true))
    #expect(!chrome.drop(laptop, at: NSPoint(x: 200, y: 10), fromThisApp: false))
    await settled()

    #expect(
      recorder.sent(since: mark) {
        if case .arrangePane = $0.payload { true } else { false }
      }.isEmpty)
  }

  @Test("a floating pane takes no drop on its edges, which the daemon could not split")
  func aFloatingPaneTakesNoDrop() {
    let chrome = chrome(width: 400, height: 300)
    chrome.isFloating = true
    #expect(chrome.side(for: laptop, at: NSPoint(x: 200, y: 10), fromThisApp: true) == nil)
    chrome.isFloating = false
    #expect(chrome.side(for: laptop, at: NSPoint(x: 200, y: 10), fromThisApp: true) == .down)
  }

  @Test("a drop is sent as the window it landed in, though the window it came from is in front")
  func aDropFromAnotherWindowNamesItsOwn() async {
    let recorder = recorder()
    let front = Core.windowInFront
    Core.windowInFront = "window-1"
    defer { Core.windowInFront = front }
    let mark = recorder.requests.count

    PaneSurfaces.drop(laptop, onto: neighbor, side: .left, in: "window-2")

    await settled()
    let sent = recorder.sent(since: mark) {
      if case .arrangePane = $0.payload { true } else { false }
    }
    #expect(sent.count == 1)
    #expect(sent.first?.window == "window-2")
    #expect(sent.first?.arrangePane.side == "left")
  }

  @Test("dragging a window's last pane onto another window closes the emptied window")
  func draggingLastPaneClosesEmptiedWindow() async {
    let source = StandIn("window-1", closes: true)
    let destination = StandIn("window-2", closes: true)
    let rosters = OSAllocatedUnfairLock(initialState: [
      "window-1": [["p1"]],
      "window-2": [["p2"]],
    ])
    let _ = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .readWindow:
          let tabs = rosters.withLock { $0[request.window] ?? [] }
          return .window(rosterWindow(tabs))
        case .arrangePane:
          rosters.withLock {
            $0["window-1"] = []
            $0["window-2"] = [["p2", "p1"]]
          }
          return nil
        default: return nil
        }
      })
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    Windows.register(source)
    Windows.register(destination)

    PaneSurfaces.drop(laptop, onto: neighbor, side: .left, in: "window-2")
    await settled()

    #expect(source.applied.contains("close"))
    #expect(!destination.applied.contains("close"))
  }

  @Test("an emptied source window closes once its empty roster arrives after the drop reply")
  func draggingLastPaneWaitsForEmptyRoster() async {
    let source = StandIn("window-1", closes: true)
    let destination = StandIn("window-2", closes: true)
    let rosters = OSAllocatedUnfairLock(initialState: [
      "window-1": [["p1"]],
      "window-2": [["p2"]],
    ])
    let _ = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .readWindow:
          let tabs = rosters.withLock { $0[request.window] ?? [] }
          return .window(rosterWindow(tabs))
        default: return nil
        }
      })
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    Windows.register(source)
    Windows.register(destination)

    PaneSurfaces.drop(laptop, onto: neighbor, side: .left, in: "window-2")
    await settled()
    #expect(!source.applied.contains("close"), "still waiting while the mirror holds the pane")

    rosters.withLock { $0["window-1"] = [] }
    EmptiedWindow.rosterArrived(for: source, roster: Roster(Zeno_RosterChanged()))
    #expect(source.applied.contains("close"))
  }

  @Test("dragging a window's last pane or tab into another window's sidebar closes the source")
  func sidebarDragClosesEmptiedWindow() async {
    for action in ["arrange", "group", "tab"] {
      let source = StandIn("window-1", closes: true)
      let destination = StandIn("window-2", closes: true)
      let rosters = OSAllocatedUnfairLock(initialState: [
        "window-1": action == "tab" ? [["p1", "p3"]] : [["p1"]],
        "window-2": [["p2"]],
      ])
      let _ = seam(
        RecordingDispatcher { request in
          switch request.payload {
          case .readWindow:
            let tabs = rosters.withLock { $0[request.window] ?? [] }
            return .window(rosterWindow(tabs))
          case .arrangePane, .moveTab:
            rosters.withLock { $0["window-1"] = [] }
            return nil
          default: return nil
          }
        })
      Windows.forgetAll()
      Windows.register(source)
      Windows.register(destination)

      switch action {
      case "arrange":
        ZenoWindow.dropPane(laptop, onto: neighbor, in: "window-2")
      case "group":
        ZenoWindow.dropPane(laptop, intoTab: "tab-2", in: "window-2")
      default:
        ZenoWindow.dropTab("window-1-tab-1", before: "", after: "", in: "window-2")
      }
      await settled()

      #expect(source.applied.contains("close"), "action \(action) closes emptied window")
      #expect(!destination.applied.contains("close"))
      Windows.forgetAll()
    }
  }

  @Test("a source window stays open when it keeps another pane, the drop fails, or a tab arrives")
  func sourceStaysOpenWhenNotEmptied() async {
    // Keeps a second pane in its tab.
    do {
      let source = StandIn("window-1", closes: true)
      let destination = StandIn("window-2", closes: true)
      let _ = seam(
        RecordingDispatcher { request in
          switch request.payload {
          case .readWindow:
            let tabs = request.window == "window-1" ? [["p1", "p3"]] : [["p2"]]
            return .window(rosterWindow(tabs))
          default: return nil
          }
        })
      Windows.forgetAll()
      Windows.register(source)
      Windows.register(destination)
      PaneSurfaces.drop(laptop, onto: neighbor, side: .left, in: "window-2")
      await settled()
      #expect(!source.applied.contains("close"))
      Windows.forgetAll()
    }

    // Refused drop leaves the source window open.
    do {
      let source = StandIn("window-1", closes: true)
      let destination = StandIn("window-2", closes: true)
      let _ = seam(
        RecordingDispatcher { request in
          switch request.payload {
          case .readWindow:
            let tabs = request.window == "window-1" ? [["p1"]] : [["p2"]]
            return .window(rosterWindow(tabs))
          case .arrangePane:
            return .failure(.with { $0.reason = "refused" })
          default: return nil
          }
        })
      Windows.forgetAll()
      Windows.register(source)
      Windows.register(destination)
      PaneSurfaces.drop(laptop, onto: neighbor, side: .left, in: "window-2")
      await settled()
      #expect(!source.applied.contains("close"))
      Windows.forgetAll()
    }

    // A new pane arrives in the source window before the empty roster.
    do {
      let source = StandIn("window-1", closes: true)
      let destination = StandIn("window-2", closes: true)
      let _ = seam(
        RecordingDispatcher { request in
          switch request.payload {
          case .readWindow:
            let tabs = request.window == "window-1" ? [["p1"]] : [["p2"]]
            return .window(rosterWindow(tabs))
          default: return nil
          }
        })
      Windows.forgetAll()
      Windows.register(source)
      Windows.register(destination)
      PaneSurfaces.drop(laptop, onto: neighbor, side: .left, in: "window-2")
      await settled()
      EmptiedWindow.rosterArrived(for: source, roster: Roster(rosterWindow([["p3"]]).roster))
      EmptiedWindow.rosterArrived(for: source, roster: Roster(Zeno_RosterChanged()))
      #expect(!source.applied.contains("close"))
      Windows.forgetAll()
    }
  }
}

private func rosterWindow(_ tabs: [[String]], prefix: String = "window-1") -> Zeno_Window {
  var window = Zeno_Window()
  window.roster.tabs = tabs.enumerated().map { index, panes in
    .with { tab in
      tab.tabID = "\(prefix)-tab-\(index + 1)"
      tab.panes = panes.map { pane in
        .with {
          $0.daemonID = "laptop"
          $0.paneID = pane
          $0.label = pane
        }
      }
    }
  }
  return window
}

/// `neighbor`'s chrome, laid out.
@MainActor
private func chrome(width: CGFloat, height: CGFloat) -> PaneChrome {
  let frame = NSRect(x: 0, y: 0, width: width, height: height)
  let chrome = PaneChrome(frame: frame, content: SurfaceView(frame: frame))
  chrome.attach(paneID: neighbor.pane)
  chrome.key = neighbor
  chrome.layoutSubtreeIfNeeded()
  return chrome
}

private func mouse() -> NSEvent {
  NSEvent.mouseEvent(
    with: .leftMouseDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
    context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
}

@Test("a floating pane keeps its shadow and outline when the window turns light")
@MainActor func aFloatKeepsItsEdgeAcrossAppearances() throws {
  let chrome = PaneChrome(
    frame: CGRect(x: 0, y: 0, width: 300, height: 200),
    content: SurfaceView(frame: .zero))
  let window = NSWindow(
    contentRect: chrome.frame, styleMask: [.borderless], backing: .buffered, defer: false)
  window.appearance = NSAppearance(named: .darkAqua)
  window.contentView = NSView(frame: chrome.frame)
  window.contentView?.wantsLayer = true
  window.contentView?.addSubview(chrome)
  chrome.isFloating = true
  window.displayIfNeeded()
  let layer = try #require(chrome.layer)
  let cast = PaneShadowView(frame: chrome.frame)
  window.contentView?.addSubview(cast, positioned: .below, relativeTo: chrome)
  window.displayIfNeeded()
  #expect(cast.layer?.shadowOpacity ?? 0 > 0)

  window.appearance = NSAppearance(named: .aqua)
  window.displayIfNeeded()

  #expect(cast.layer?.shadowOpacity ?? 0 > 0)
  #expect(cast.layer?.shadowRadius ?? 0 > 0)
  #expect(layer.borderWidth > 0)
  let edge = try #require(
    layer.borderColor.flatMap(NSColor.init(cgColor:))?.usingColorSpace(NSColorSpace.sRGB))
  #expect(edge.brightnessComponent < 0.5, "a light window's outline is dark")
}
