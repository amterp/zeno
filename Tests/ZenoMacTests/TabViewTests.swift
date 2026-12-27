import AppKit
import IOSurface
import Testing

@testable import ZenoMac

// What the tab view does with a view it is handed. No GPU, no libghostty, no daemon: the surface
// factory is a closure and this injects one that records rather than one that allocates.
//
// The property under test throughout is that identity is the pane. The core publishes the whole
// arrangement every time, so a view that rebuilt what it was handed would tear down and respawn
// every surface and bridge in the window each time any pane in it changed - which is invisible in
// a screenshot and obvious the moment an agent's output flickers away.

/// Records the panes the view asked to have stood up, and what socket each was pointed at.
@MainActor
private final class Started {
  var panes: [String] = []
  /// Which daemon socket each pane's bridge was to dial, in the order they were started.
  var daemonSockets: [String?] = []
  /// Whether each pane's daemon was on another machine.
  var remote: [Bool] = []
}

/// A window's worth of surfaces, recorded rather than allocated.
@MainActor
private func surfaces(_ started: Started) -> PaneSurfaces {
  paneSurfaces { machine, _, pane in
    started.panes.append(
      "\(pane.daemon):\(pane.paneID)@\(pane.linkSocketPath ?? "-")")
    started.daemonSockets.append(machine?.socket)
    started.remote.append(machine?.remote ?? false)
  }
}

/// A tab view whose surfaces are recorded rather than allocated.
@MainActor
private func tabView(width: CGFloat = 800, height: CGFloat = 600) -> (TabView, Started) {
  let (view, started, _) = tabViewAndStore(width: width, height: height)
  return (view, started)
}

@MainActor
private func tabViewAndStore(
  width: CGFloat = 800, height: CGFloat = 600
) -> (TabView, Started, PaneSurfaces) {
  let started = Started()
  let store = surfaces(started)
  return (
    TabView(frame: NSRect(x: 0, y: 0, width: width, height: height), surfaces: store),
    started, store
  )
}

/// A view, applied the way the window applies one: what it stops showing is parked first.
@MainActor
private func show(_ view: TabView, _ described: WindowContents, in store: PaneSurfaces) {
  store.park(
    everythingBut: (described.panes ?? view.onScreenInTab).union(described.windowFloatingPanes))
  view.apply(described)
}

private func local(_ pane: String) -> PaneKey { PaneKey(daemon: "local", pane: pane) }

@MainActor
private func tiledChromes(in view: TabView) -> [PaneChrome] {
  view.subviews.compactMap { ($0 as? PaneClipView)?.subviews.first as? PaneChrome }
}

private func leaf(
  _ id: String, on daemon: String = "local", socket: String? = "/tmp/\(0).sock",
  restarts: UInt32 = 0
) -> PaneTree {
  .pane(.init(daemon: daemon, paneID: id, linkSocketPath: socket, bridgeRestarts: restarts))
}

private func contents(
  _ tree: PaneTree?, keyboard: String? = nil, daemonSocket: String? = "/tmp/zeno/daemon.sock",
  remote: Bool = false
) -> WindowContents {
  WindowContents(
    tab: "w1:t1", tree: tree, keyboard: keyboard.map(local),
    machines: ["local": .init(socket: daemonSocket, remote: remote)])
}

@Suite("a tab view renders a tree", .ownsTheSeam)
struct TabViewTests {
  @MainActor
  @Test("full-height chrome moves the control clearance from the sidebar to the first pane")
  func windowControlsFitBesidePaneHeaders() throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 400),
      styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
      backing: .buffered, defer: true)
    WindowLook(dark: true, background: .black).apply(to: window)
    let layout = WindowLayout(frame: .zero)
    window.contentView = layout
    let sidebar = SidebarView(frame: .zero)
    let (view, _, store) = tabViewAndStore()
    layout.attach(sidebar: sidebar, strip: view)
    let close = try #require(window.standardWindowButton(.closeButton))
    let zoom = try #require(window.standardWindowButton(.zoomButton))
    let drag = try #require(layout.subviews.first { $0 is WindowDragStrip })
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf("left"), second: leaf("right"))
    show(view, contents(tree), in: store)
    window.contentView?.superview?.layoutSubtreeIfNeeded()
    layout.layoutSubtreeIfNeeded()
    let left = try #require(view.chrome(for: local("left")))
    let right = try #require(view.chrome(for: local("right")))
    let buttons = layout.convert(close.bounds, from: close)
      .union(layout.convert(zoom.bounds, from: zoom))
    let paneTop = PaneAppearance.inset

    #expect(drag.frame.contains(buttons))
    #expect(sidebar.listFrame.maxY == sidebar.bounds.height - drag.frame.height)
    #expect(view.frame.minY == 0)
    #expect(layout.convert(left.header.bounds, from: left.header).minY == paneTop)
    #expect(left.header.frame.minX == paneTop)
    #expect(right.header.frame.minX == paneTop)

    layout.sidebarShown = false
    layout.layoutSubtreeIfNeeded()
    #expect(sidebar.isHidden)
    #expect(drag.frame.contains(buttons))
    #expect(layout.convert(left.header.bounds, from: left.header).minX >= drag.frame.maxX)
    #expect(right.header.frame.minX == paneTop)
    let root = try #require(layout.superview)
    let buttonHit = root.hitTest(
      root.convert(NSPoint(x: buttons.minX + 4, y: buttons.midY), from: layout))
    #expect(buttonHit === close || buttonHit?.isDescendant(of: close) == true)
    let header = layout.convert(left.header.bounds, from: left.header)
    let insideHeader = layout.convert(NSPoint(x: header.midX, y: header.midY), to: root.superview)
    #expect(root.hitTest(insideHeader) === left.header)

    let floatKey = local("float")
    let floatPane = FloatingPane(
      key: floatKey, leaf: leaf(floatKey.pane),
      bounds: CGRect(x: 0, y: 0, width: 0.5, height: 0.5), minimized: false)
    show(
      view,
      WindowContents(tab: "w1:t1", tree: nil, keyboard: floatKey, floating: [floatPane]),
      in: store)
    layout.layoutSubtreeIfNeeded()
    let floating = try #require(view.chrome(for: floatKey))
    #expect(layout.convert(floating.header.bounds, from: floating.header).minX >= drag.frame.maxX)

    layout.fullScreen = true
    layout.layoutSubtreeIfNeeded()
    #expect(drag.frame.isEmpty)
    #expect(floating.header.frame.minX == paneTop)

    layout.fullScreen = false
    layout.sidebarShown = true
    window.setContentSize(NSSize(width: 350, height: 400))
    layout.layoutSubtreeIfNeeded()
    #expect(sidebar.isHidden, "a narrow window uses the same layout as a collapsed sidebar")
    #expect(layout.convert(floating.header.bounds, from: floating.header).minX >= drag.frame.maxX)
  }

  @Test("the agent list starts below the title bar the window's buttons are in")
  @MainActor
  func theListStartsBelowTheTitleBar() throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 400),
      styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
      backing: .buffered, defer: true)
    WindowLook(dark: true, background: .black).apply(to: window)
    let layout = WindowLayout(frame: .zero)
    window.contentView = layout
    let sidebar = SidebarView(frame: .zero)
    layout.attach(sidebar: sidebar, strip: tabViewAndStore().0)
    layout.layoutSubtreeIfNeeded()

    // A scroll view that reached into the title bar would be inset by it at rest and still draw
    // the rows scrolled up into it.
    #expect(sidebar.listFrame.maxY <= window.contentLayoutRect.maxY)
    let drag = try #require(layout.subviews.first { $0 is WindowDragStrip })
    #expect(
      sidebar.listFrame.maxY == sidebar.bounds.height - drag.frame.height,
      "what is above the list still moves the window")
  }

  @Test("macOS moves the window by no point of a pane, and by the blank top of an empty window")
  @MainActor
  func thePaneAreaBlocksTheTitleBarsOwnDrag() throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 400),
      styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
      backing: .buffered, defer: true)
    WindowLook(dark: true, background: .black).apply(to: window)
    let layout = WindowLayout(frame: .zero)
    window.contentView = layout
    let (view, _, store) = tabViewAndStore()
    layout.attach(sidebar: SidebarView(frame: .zero), strip: view)
    show(
      view,
      contents(.split(axis: .columns, ratio: 0.5, first: leaf("left"), second: leaf("right"))),
      in: store)

    for sidebarShown in [true, false] {
      layout.sidebarShown = sidebarShown
      window.contentView?.superview?.layoutSubtreeIfNeeded()
      layout.layoutSubtreeIfNeeded()
      let blocked = try titleBarDragBlockers(in: layout)
      for pane in ["left", "right"] {
        let chrome = try #require(view.chrome(for: local(pane)))
        let area = layout.convert(chrome.bounds, from: chrome)
        #expect(blocked.contains { $0.contains(area) }, "\(pane), sidebar shown: \(sidebarShown)")
      }
      let header = try #require(view.chrome(for: local("right"))).header
      let point = layout.convert(NSPoint(x: 14, y: 12), from: header)
      #expect(layout.hitTest(layout.convert(point, to: layout.superview)) === header)
    }

    show(view, WindowContents(tab: nil, tree: nil, keyboard: nil, floating: []), in: store)
    layout.layoutSubtreeIfNeeded()
    #expect(tiledChromes(in: view).isEmpty)
    let blankTop = CGRect(x: view.frame.midX, y: 0, width: 100, height: 32)
    #expect(try !titleBarDragBlockers(in: layout).contains { $0.intersects(blankTop) })
  }

  @Test("pane header clearance survives push split and close animations with sidebar hidden")
  @MainActor
  func windowControlsSurvivePushAnimations() throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 400),
      styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
      backing: .buffered, defer: true)
    WindowLook(dark: true, background: .black).apply(to: window)
    let layout = WindowLayout(frame: .zero)
    window.contentView = layout
    let sidebar = SidebarView(frame: .zero)
    let (view, _, store) = tabViewAndStore()
    var now: TimeInterval = 10
    view.animationTimeSeconds = { now }
    view.reduceMotion = { false }
    layout.attach(sidebar: sidebar, strip: view)
    layout.sidebarShown = false
    let drag = try #require(layout.subviews.first { $0 is WindowDragStrip })

    show(view, contents(leaf("a")), in: store)
    window.contentView?.superview?.layoutSubtreeIfNeeded()
    layout.layoutSubtreeIfNeeded()

    // Split up so the new top-left pane starts offset at (0, -height) inside PaneClipView.
    let splitAction = UUID()
    view.beginPaneAnimation(.split(.up), id: splitAction)
    let splitTree = PaneTree.split(axis: .rows, ratio: 0.5, first: leaf("top"), second: leaf("a"))
    show(view, contents(splitTree, keyboard: "top"), in: store)
    view.endPaneAnimation(id: splitAction)
    // Simulate a mid-animation layout pass (e.g. focus or title update at progress 0).
    layout.layoutSubtreeIfNeeded()
    now += 0.25
    view.animate(at: now)
    layout.layoutSubtreeIfNeeded()

    let top = try #require(view.chrome(for: local("top")))
    let bottom = try #require(view.chrome(for: local("a")))
    #expect(layout.convert(top.header.bounds, from: top.header).minX >= drag.frame.maxX)
    #expect(bottom.header.frame.minX == PaneAppearance.inset)

    // Close the top-left pane in a column split while a mid-animation update runs.
    let cols = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf("left"), second: leaf("right"))
    show(view, contents(cols, keyboard: "left"), in: store)
    layout.layoutSubtreeIfNeeded()

    let closeAction = UUID()
    view.beginPaneAnimation(.close(local("left")), id: closeAction)
    show(view, contents(leaf("right"), keyboard: "right"), in: store)
    view.endPaneAnimation(id: closeAction)
    now += 0.05
    view.animate(at: now)
    // Mid-animation update on the same tree while right is still sliding from x = W/2 to 0.
    show(view, contents(leaf("right"), keyboard: "right"), in: store)
    layout.layoutSubtreeIfNeeded()
    now += 0.25
    view.animate(at: now)
    layout.layoutSubtreeIfNeeded()

    let right = try #require(view.chrome(for: local("right")))
    #expect(layout.convert(right.header.bounds, from: right.header).minX >= drag.frame.maxX)
  }

  @MainActor
  @Test("the pane header reports zoom while the zoomed tree is on screen")
  func zoomMovesTheIndicatorToTheVisiblePane() throws {
    let (view, _, store) = tabViewAndStore()
    let key = local("zoomed")
    let pane = leaf(key.pane)
    let unzoomed = contents(
      .split(axis: .columns, ratio: 0.5, first: pane, second: leaf("other")),
      keyboard: key.pane)
    let zoomed = WindowContents(
      tab: "w1:t1", tree: pane, keyboard: key, machines: unzoomed.machines,
      zoomedCount: 1, tabTileCount: 2,
      zoomedPaneIDs: [key.pane])
    show(view, zoomed, in: store)
    let chrome = try #require(view.chrome(for: key))
    chrome.apply(header: testHeaderRow(key.pane, state: "idle"))
    #expect(chrome.header.showsZoom)
    #expect(chrome.header.toolTip?.hasSuffix(", zoomed") == true)
    show(view, unzoomed, in: store)
    #expect(view.chrome(for: key) === chrome)
    #expect(!chrome.header.showsZoom)
  }

  @MainActor
  @Test("floats stack over an unchanged tile and keep their surface through minimize and restore")
  func floatingPlacementKeepsSurfaces() throws {
    let (view, started, store) = tabViewAndStore()
    let tiled = leaf("tile")
    let tile = local("tile")
    let one = local("one")
    let two = local("two")
    func float(_ key: PaneKey, _ x: CGFloat, minimized: Bool = false) -> FloatingPane {
      FloatingPane(
        key: key, leaf: leaf(key.pane), bounds: CGRect(x: x, y: 0.25, width: 0.5, height: 0.5),
        minimized: minimized)
    }
    func showing(_ floats: [FloatingPane]) -> WindowContents {
      WindowContents(tab: "w1:t1", tree: tiled, keyboard: tile, floating: floats)
    }
    func visibleTileFrame() -> CGRect? {
      view.chrome(for: tile).map { view.convert($0.bounds, from: $0) }
    }
    show(view, showing([]), in: store)
    let tileFrame = try #require(visibleTileFrame())
    show(view, showing([float(one, 0.125), float(two, 0.25)]), in: store)
    let first = try #require(view.chrome(for: one))
    let second = try #require(view.chrome(for: two))
    #expect(
      view.convert(first.bounds, from: first) == CGRect(x: 100, y: 150, width: 400, height: 300))
    #expect(view.subviews.last === second.superview)
    #expect(visibleTileFrame() == tileFrame)

    show(view, showing([float(two, 0.25), float(one, 0.125)]), in: store)
    #expect(view.subviews.last === first.superview)
    show(view, showing([float(two, 0.25), float(one, 0.125, minimized: true)]), in: store)
    #expect(view.chrome(for: one) == nil)
    show(view, showing([float(two, 0.25), float(one, 0.125)]), in: store)
    #expect(view.chrome(for: one) === first)
    #expect(visibleTileFrame() == tileFrame)
    #expect(started.panes.count == 3)
  }

  @Test("floating resize handles leave the center clickable even in a small frame")
  func floatingResizeHandles() {
    let area = CGRect(x: 0, y: 0, width: 32, height: 24)
    let frame = CGRect(x: 4, y: 3, width: 20, height: 16)
    #expect(FloatEdges.hit(CGPoint(x: 5, y: 4), in: frame, flipped: true) == [.left, .top])
    #expect(FloatEdges.hit(CGPoint(x: 5, y: 4), in: frame, flipped: false) == [.left, .bottom])
    #expect(FloatEdges.hit(CGPoint(x: 14, y: 11), in: frame, flipped: true).isEmpty)
    #expect(FloatEdges([.left, .top]).adjusted(frame, dx: 100, dy: 100, in: area) == frame)
    #expect(FloatEdges().adjusted(frame, dx: 100, dy: 100, in: area).maxX == area.maxX)
  }

  @MainActor
  @Test("float hover and hit testing share the expanded edge and corner regions")
  func floatingResizeCursors() throws {
    let frame = NSRect(x: 0, y: 0, width: 200, height: 140)
    let chrome = PaneChrome(frame: frame, content: SurfaceView(frame: frame))
    let cases: [(NSPoint, FloatEdges, NSCursor)] = [
      (NSPoint(x: 8, y: 70), .left, .resizeLeftRight),
      (NSPoint(x: 192, y: 70), .right, .resizeLeftRight),
      (NSPoint(x: 100, y: 132), .top, .resizeUpDown),
      (NSPoint(x: 100, y: 8), .bottom, .resizeUpDown),
      (NSPoint(x: 8, y: 132), [.top, .left], .frameResize(position: .topLeft, directions: .all)),
      (
        NSPoint(x: 192, y: 132), [.top, .right], .frameResize(position: .topRight, directions: .all)
      ),
      (
        NSPoint(x: 8, y: 8), [.bottom, .left], .frameResize(position: .bottomLeft, directions: .all)
      ),
      (
        NSPoint(x: 192, y: 8), [.bottom, .right],
        .frameResize(position: .bottomRight, directions: .all)
      ),
    ]

    chrome.isFloating = true
    for (point, edges, cursor) in cases {
      #expect(chrome.hitTest(point) === chrome)
      #expect(chrome.resizeEdges(at: point) == edges)
      #expect(chrome.trackingAreas.filter { $0.rect.contains(point) }.count == 1)
      let actual = try #require(chrome.resizeEdges(at: point).cursor)
      #expect(actual.hotSpot == cursor.hotSpot)
      #expect(actual.image.tiffRepresentation == cursor.image.tiffRepresentation)
    }
    let middle = NSPoint(x: 100, y: 70)
    #expect(chrome.resizeEdges(at: middle).cursor == nil)
    #expect(!chrome.trackingAreas.contains { $0.rect.contains(middle) })
    #expect(chrome.resizeEdges(at: NSPoint(x: -1, y: 70)).cursor == nil)

    chrome.isFloating = false
    #expect(chrome.trackingAreas.isEmpty)
    #expect(chrome.resizeEdges(at: cases[0].0).cursor == nil)
  }

  @MainActor
  @Test("a pane without a terminal can take focus, park, and close without starting a bridge")
  func aPaneCanHoldOtherContent() throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    let container = try #require(window.contentView)
    let content = RecordingPaneContent(frame: .zero)
    var starts = 0
    let store = PaneSurfaces(
      parkedIn: container, makeContent: { _ in content }, startPane: { _, _, _ in starts += 1 })
    let view = TabView(frame: container.bounds, surfaces: store)
    container.addSubview(view)
    let pane = local("w1:p1")

    show(view, contents(leaf(pane.pane, socket: nil), keyboard: pane.pane), in: store)

    let chrome = try #require(store.chrome(for: pane))
    #expect(chrome.content.view === content)
    #expect(content.superview === chrome)
    #expect(window.firstResponder === content)

    store.park(everythingBut: [])
    view.apply(WindowContents(tab: nil, tree: nil, keyboard: nil))
    #expect(store.parked == [pane])
    #expect(content.parked)
    #expect(content.teardowns == 0)

    show(
      view, contents(leaf(pane.pane, socket: nil, restarts: 1), keyboard: pane.pane), in: store)
    #expect(store.chrome(for: pane) === chrome)
    #expect(!content.parked)
    #expect(window.firstResponder === content)

    store.park(everythingBut: [])
    view.apply(WindowContents(tab: nil, tree: nil, keyboard: nil))
    store.release(everythingBut: [])
    #expect(store.chrome(for: pane) == nil)
    #expect(content.window == nil)
    #expect(content.teardowns == 1)
    #expect(starts == 0)
  }

  @MainActor
  @Test("a pane that survives a change keeps its surface")
  func survivingPanesAreNotRebuilt() {
    // The whole reason this class diffs rather than rebuilds. A split adds one pane; the
    // other one must not blink.
    let (view, started) = tabView()
    view.apply(contents(leaf("w1:p1", socket: "/tmp/a.sock")))
    let before = view.chrome(for: local("w1:p1"))

    view.apply(
      contents(
        .split(
          axis: .columns, ratio: 0.5,
          first: leaf("w1:p1", socket: "/tmp/a.sock"),
          second: leaf("w1:p2", socket: "/tmp/b.sock"))))

    #expect(view.chrome(for: local("w1:p1")) === before)
    #expect(started.panes == ["local:w1:p1@/tmp/a.sock", "local:w1:p2@/tmp/b.sock"])
  }

  @MainActor
  @Test("a conversation is a split alongside an existing terminal")
  func aConversationSharesTheTab() {
    let started = Started()
    let parking = NSView()
    let group = ConversationGroup(daemon: "local", group: "review")
    let surfaces = PaneSurfaces(
      parkedIn: parking,
      makeContent: { leaf in
        if let group = leaf.conversation {
          return ConversationPaneView(group: group, requests: ConversationRecorder().requests)
        }
        return SurfaceView(frame: .zero)
      },
      startPane: { _, _, leaf in started.panes.append(leaf.paneID) })
    let view = TabView(frame: NSRect(x: 0, y: 0, width: 800, height: 400), surfaces: surfaces)
    let terminal = leaf("p1", socket: "/tmp/a.sock")
    view.apply(contents(terminal, keyboard: "p1"))
    let before = view.chrome(for: local("p1"))
    let conversation = PaneTree.pane(.init(paneID: "p2", linkSocketPath: nil, conversation: group))
    let split = PaneTree.split(axis: .columns, ratio: 0.5, first: terminal, second: conversation)
    view.apply(contents(split, keyboard: "p2"))

    #expect(!view.isHidden)
    #expect(view.chrome(for: local("p1")) === before)
    #expect((view.chrome(for: local("p2"))?.content as? ConversationPaneView)?.group == group)
    #expect(started.panes == ["p1"])
  }

  @MainActor
  @Test("a pane the tree no longer names leaves the tab, and keeps its bridge")
  func departedPanesAreParked() {
    // Parked rather than torn down, which is the whole of a_2HzbwzO32. A remote pane's bridge
    // is an ssh exec, and the far machine takes about 440ms to open a session for one - so a
    // surface thrown away on every tab switch is half a second of blank pane on every switch
    // back. What replaces the teardown is the roster: a pane stops costing anything when its
    // daemon stops holding it.
    let (view, _, store) = tabViewAndStore()
    show(
      view, contents(.split(axis: .rows, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))),
      in: store)

    show(view, contents(leaf("w1:p1")), in: store)

    #expect(view.chrome(for: local("w1:p2")) == nil)
    #expect(view.panes.map(\.pane) == ["w1:p1"])
    #expect(tiledChromes(in: view).compactMap(\.paneID) == ["w1:p1"])
    #expect(store.parked == [PaneKey(daemon: "local", pane: "w1:p2")])
  }

  @MainActor
  @Test("a pane that comes back on screen starts no second bridge")
  func aParkedPaneIsReused() {
    // The measurement the card asked for, at the level a test can reach it: switching to a
    // tab and back used to spawn a bridge each time, and the log held seventeen bridge.start
    // records for three devenv panes in one session.
    let (view, started, store) = tabViewAndStore()
    let both = PaneTree.split(
      axis: .rows, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))
    show(view, contents(both), in: store)
    let parked = store.chrome(for: PaneKey(daemon: "local", pane: "w1:p2"))

    show(view, contents(leaf("w1:p1")), in: store)
    show(view, contents(both), in: store)

    #expect(started.panes.count == 2)
    #expect(view.chrome(for: local("w1:p2")) === parked)
  }

  @MainActor
  @Test("two views showing one pane share its surface")
  func onePanePerWindowHasOneSurface() {
    // A daemon lets one bridge draw a pane, so a pane drawn twice is one surface printing a
    // refusal and a panel nobody can close (kan a_2Ht74jTXV). The core
    // no longer opens two regions onto one tab; a store keyed by pane cannot draw one twice
    // even if it does again.
    let started = Started()
    let store = surfaces(started)
    let first = TabView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), surfaces: store)
    let second = TabView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), surfaces: store)

    first.apply(contents(leaf("w1:p1")))
    second.apply(contents(leaf("w1:p1")))

    #expect(started.panes == ["local:w1:p1@/tmp/0.sock"])
    #expect(store.count == 1)
    // And the second one is the one showing it, because it took it last.
    #expect(
      second.chrome(for: local("w1:p1"))
        === store.chrome(for: PaneKey(daemon: "local", pane: "w1:p1")))
  }

  @MainActor
  @Test("a parked pane the daemons no longer hold is let go")
  func closedPanesAreReleased() {
    // What stops the held set growing with switches. A window that visited fifteen tabs would
    // otherwise hold fifteen tabs' worth of bridges and sockets until it quit.
    let (view, _, store) = tabViewAndStore()
    show(
      view, contents(.split(axis: .rows, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))),
      in: store)
    show(view, contents(leaf("w1:p1")), in: store)

    store.release(everythingBut: [PaneKey(daemon: "local", pane: "w1:p1")])

    #expect(store.count == 1)
    #expect(store.parked.isEmpty)
  }

  @MainActor
  @Test("a pane parked after the roster that left it out is let go")
  func aPaneParkedAfterItsLastRosterIsReleased() {
    // The order a window meets when it skips a view that has a newer one behind it: the roster
    // published with the skipped view arrives while the pane is still on screen, and the view
    // that parks it comes after. No later roster need follow, so this park is the last chance
    // to let the pane go before it holds its surface and threads for as long as the window is
    // quiet.
    let (view, _, store) = tabViewAndStore()
    show(
      view, contents(.split(axis: .rows, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))),
      in: store)
    store.release(everythingBut: [PaneKey(daemon: "local", pane: "w1:p1")])

    show(view, contents(leaf("w1:p1")), in: store)

    #expect(store.parked.isEmpty)
    #expect(store.count == 1)
  }

  @MainActor
  @Test("a pane on screen survives a roster that does not name it")
  func onScreenPanesAreNeverReleased() {
    // A roster arrives empty for reasons that are not "every pane closed" - a daemon
    // mid-reconnect, a publish between arrangements - and tearing the window down for one
    // would be the worst answer available to a transient.
    let (view, _, store) = tabViewAndStore()
    show(view, contents(leaf("w1:p1")), in: store)

    store.release(everythingBut: [])

    #expect(view.chrome(for: local("w1:p1")) != nil)
    #expect(store.count == 1)
  }

  @MainActor
  @Test("a pane whose socket moved gets a new bridge")
  func aChangedSocketRebuildsTheSurface() {
    // A bridge is spawned by its surface's command, so a pane whose socket changed is a pane
    // dialing a listener that is gone. It would keep painting and swallow every keystroke,
    // which is the failure that has cost this project the most time.
    let (view, started) = tabView()
    view.apply(contents(leaf("w1:p1", socket: nil)))

    view.apply(contents(leaf("w1:p1", socket: "/tmp/opened.sock")))

    #expect(started.panes == ["local:w1:p1@-", "local:w1:p1@/tmp/opened.sock"])
  }

  @MainActor
  @Test("a pane whose bridge the core replaced gets a new surface")
  func aReplacedBridgeRebuildsTheSurface() {
    // The other half of kan a_2HrmSyRAQ. A bridge is a surface's command, so the core saying
    // "this pane's bridge is gone" can only be acted on by building the surface again - and
    // this pane's socket has not moved, so nothing else here would notice.
    let (view, started, store) = tabViewAndStore()
    show(view, contents(leaf("w1:p1", socket: "/tmp/a.sock")), in: store)
    let before = view.chrome(for: local("w1:p1"))

    show(view, contents(leaf("w1:p1", socket: "/tmp/a.sock", restarts: 1)), in: store)

    #expect(started.panes == ["local:w1:p1@/tmp/a.sock", "local:w1:p1@/tmp/a.sock"])
    #expect(view.chrome(for: local("w1:p1")) !== before)
    #expect(store.count == 1, "the surface it replaced is still being held somewhere")
  }

  @MainActor
  @Test("a tree that has not arrived leaves what is on screen alone")
  func anAbsentTreeChangesNothing() {
    // A tab's tree can arrive after the panes it names, so this is an ordinary moment rather
    // than a failure. Tearing surfaces down for it is a flicker on every split.
    let (view, started) = tabView()
    view.apply(contents(leaf("w1:p1")))

    view.apply(contents(nil))

    #expect(view.panes.map(\.pane) == ["w1:p1"])
    #expect(started.panes.count == 1)
  }

  @MainActor
  @Test("only the pane with the keyboard is marked as having it")
  func focusFollowsTheView() {
    let (view, _) = tabView()
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))

    view.apply(contents(tree, keyboard: "w1:p2"))

    #expect(view.chrome(for: local("w1:p2"))?.isFocused == true)
    #expect(view.chrome(for: local("w1:p1"))?.isFocused == false)
  }

  @MainActor
  @Test("a tab whose keyboard is on no pane marks none of them")
  func noKeyboardMarksNoPane() {
    // A focus ring on a pane nothing is typing into is a "type here" that is lying.
    let (view, _) = tabView()

    view.apply(contents(leaf("w1:p1"), keyboard: nil))

    #expect(view.chrome(for: local("w1:p1"))?.isFocused == false)
  }

  @MainActor
  @Test("a tree that has not arrived for another tab shows nothing of the last one")
  func anAbsentTreeForANewTabClearsTheView() {
    // Leaving the last tab's panes up would draw one tab's panes under another tab's name, and
    // feed the keyboard into a pane the sidebar says is somewhere else.
    let (view, _, store) = tabViewAndStore()
    show(view, contents(leaf("w1:p1")), in: store)

    show(view, WindowContents(tab: "w1:t2", tree: nil, keyboard: nil), in: store)

    #expect(view.panes.isEmpty)
    #expect(view.chrome(for: local("w1:p1")) == nil)
  }

  @MainActor
  @Test("each pane in a tab spanning machines is started on its own machine")
  func eachLeafIsStartedOnItsMachine() {
    // One tree, two machines: the leaf says which machine runs its pane, and the bridge has to
    // dial that machine's daemon, or a devenv pane is drawn from the laptop's.
    let (view, started) = tabView()
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf("w1:p1", socket: "/tmp/a.sock"),
      second: leaf("w1:p2", on: "devenv", socket: "/tmp/b.sock"))

    view.apply(
      WindowContents(
        tab: "w1:t1", tree: tree, keyboard: PaneKey(daemon: "devenv", pane: "w1:p2"),
        machines: [
          "local": .init(socket: "/tmp/zeno/daemon.sock"),
          "devenv": .init(socket: "/tmp/zeno/devenv.sock", remote: true),
        ]))

    #expect(started.panes == ["local:w1:p1@/tmp/a.sock", "devenv:w1:p2@/tmp/b.sock"])
    #expect(started.daemonSockets == ["/tmp/zeno/daemon.sock", "/tmp/zeno/devenv.sock"])
    #expect(started.remote == [false, true])
    #expect(view.chrome(for: PaneKey(daemon: "devenv", pane: "w1:p2"))?.isFocused == true)
  }

  @MainActor
  @Test("every pane and divider is laid out inside the tab")
  func layoutFillsTheTab() {
    let (view, _) = tabView(width: 900, height: 500)
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5,
      first: leaf("w1:p1"),
      second: .split(axis: .rows, ratio: 0.5, first: leaf("w1:p2"), second: leaf("w1:p3")))

    view.apply(contents(tree))
    view.layoutSubtreeIfNeeded()

    let frames = tiledChromes(in: view).map { view.convert($0.bounds, from: $0) }
    #expect(frames.count == 3)
    #expect(frames.allSatisfy { view.bounds.contains($0) })
    #expect(frames.allSatisfy { $0.width > 0 && $0.height > 0 })
    // Three panes need two dividers, and every one of them is a grab handle: a missing one
    // is a split nobody can resize.
    #expect(view.subviews.filter { $0 is DividerView }.count == 2)
  }

  @MainActor
  @Test("the wheel moves the pane it is over, not the one with the keyboard")
  func aWheelMovesThePaneUnderIt() throws {
    // The card's whole case: reading one agent's output while typing into another is the
    // ordinary thing to do in a window of fifteen, and a wheel that moved the focused pane
    // made it impossible without clicking away from what you were typing in first.
    let recorder = recorder()
    let (view, _) = tabView()
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))
    view.apply(contents(tree, keyboard: "w1:p1"))
    // The real path does this when the pane's bridge starts; here the surface factory only
    // records, so nothing else would make the view willing to report input.
    let scrolled = try #require(view.chrome(for: local("w1:p2"))?.terminal)
    scrolled.attach(typeable: true)
    let mark = recorder.requests.count
    guard let event = wheel(deltaY: 3) else { return }

    scrolled.scrollWheel(with: event)

    let wheels = recorder.sent(since: mark) {
      if case .wheel = $0.payload { true } else { false }
    }
    #expect(wheels.map { $0.wheel.paneID } == ["w1:p2"])
    #expect(wheels.map { $0.wheel.daemonID } == ["local"])
    #expect(wheels.map { $0.wheel.dy } == [3])
    // And the keyboard stayed where it was: nothing asked to focus the pane it moved over.
    let focuses = recorder.sent(since: mark) {
      if case .focusPane = $0.payload { true } else { false }
    }
    #expect(focuses.isEmpty)
  }

  @MainActor
  @Test("a click reaches the daemon of the pane it landed on")
  func aClickReachesThePaneUnderIt() throws {
    // The same path the wheel takes, so a program that asked for the mouse in a pane without
    // the keyboard is told about a click in it - which is also the click that moves the
    // keyboard there.
    let recorder = recorder()
    let (view, _) = tabView()
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf("w1:p1"), second: leaf("w1:p2"))
    view.apply(contents(tree, keyboard: "w1:p1"))
    let clicked = try #require(view.chrome(for: local("w1:p2"))?.terminal)
    clicked.attach(typeable: true)
    let mark = recorder.requests.count

    clicked.mouseDown(
      with: NSEvent.mouseEvent(
        with: .leftMouseDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!)

    let mice = recorder.sent(since: mark) {
      if case .mouse = $0.payload { true } else { false }
    }
    #expect(mice.map { $0.mouse.paneID } == ["w1:p2"])
    #expect(mice.map { $0.mouse.daemonID } == ["local"])
    #expect(mice.map { $0.mouse.action } == ["press"])
  }
}

@MainActor
final class RecordingPaneContent: NSView, PaneContent {
  var view: NSView { self }
  var onClick: (@MainActor () -> Void)?
  var onMenu: (@MainActor () -> NSMenu?)?
  var parked = false
  var teardowns = 0
  var frameSizes: [CGSize] = []

  override var acceptsFirstResponder: Bool { true }

  func apply(windowIsKey: Bool) {}
  func apply(windowIsVisible: Bool) {}
  func apply(covered: Bool) {}
  func matchBackingScale() {}
  func setFontSizeOffset(_ points: Int32) -> [String] { [] }

  func apply(parked: Bool) { self.parked = parked }
  func tearDown() { teardowns += 1 }

  override func setFrameSize(_ newSize: NSSize) {
    if newSize != frame.size { frameSizes.append(newSize) }
    super.setFrameSize(newSize)
  }
}

@Suite("pane animations", .ownsTheSeam)
@MainActor
struct PaneAnimationTests {
  @Test("a split sets both terminal sizes once, then moves the clips", arguments: DropSide.allCases)
  func splitAndClip(_ side: DropSide) throws {
    let fixture = AnimationFixture()
    fixture.show(leaf("a"))
    let original = try fixture.clip("a").frame
    let action = UUID()
    fixture.tab.beginPaneAnimation(.split(side), id: action)
    let second = side == .right || side == .down
    let axis: SplitAxis = side == .left || side == .right ? .columns : .rows
    let split = PaneTree.split(
      axis: axis, ratio: 0.5, first: leaf(second ? "a" : "b"), second: leaf(second ? "b" : "a"))
    let targets = split.frames(in: fixture.tab.bounds).panes
    fixture.recordings["a"]?.frameSizes = []

    fixture.show(split)
    fixture.tab.endPaneAnimation(id: action)

    let staying = try fixture.clip("a")
    let opening = try fixture.clip("b")
    let stayingTarget = targets[second ? 0 : 1].frame
    let openingTarget = targets[second ? 1 : 0].frame
    let a = try #require(fixture.recordings["a"])
    let b = try #require(fixture.recordings["b"])
    #expect(staying.frame == original)
    #expect(staying.layer?.backgroundColor != nil)
    #expect(opening.frame == side.collapsed(in: original))
    #expect(fixture.tab.chrome(for: local("a"))?.frame.size == stayingTarget.size)
    #expect(fixture.tab.chrome(for: local("b"))?.frame.size == openingTarget.size)
    #expect(a.frameSizes == [a.frame.size])
    #expect(b.frameSizes == [b.frame.size])

    fixture.advance(by: 0.1)
    let easing: CGFloat = 15.0 / 16
    #expect(
      staying.frame
        == PaneAnimationFrame(rect: original).interpolate(
          to: PaneAnimationFrame(rect: stayingTarget), progress: easing
        ).rect)
    fixture.advance(by: 0.11)
    #expect(staying.frame == stayingTarget)
    #expect(staying.layer?.backgroundColor == nil)
    #expect(opening.frame == openingTarget)
    #expect(a.frameSizes.count == 1)
    #expect(b.frameSizes.count == 1)
  }

  @Test("repeated keyboard resize starts from the drawn frames, including a nested divider")
  func retargets() throws {
    let fixture = AnimationFixture()
    func split(_ ratio: CGFloat) -> PaneTree {
      .split(
        axis: .rows, ratio: 0.5, first: leaf("parent"),
        second: .split(axis: .columns, ratio: ratio, first: leaf("a"), second: leaf("b")))
    }
    fixture.show(split(0.4))
    let action = UUID()
    fixture.tab.beginPaneAnimation(.rearrange(), id: action)
    fixture.show(split(0.5))
    fixture.tab.endPaneAnimation(id: action)
    fixture.advance(by: 0.05)
    let clip = try fixture.clip("a")
    let drawn = clip.frame
    #expect(drawn != split(0.5).frames(in: fixture.tab.bounds).panes[1].frame)
    let next = UUID()
    fixture.tab.beginPaneAnimation(.rearrange(), id: next)
    fixture.show(split(0.6))
    fixture.tab.endPaneAnimation(id: next)
    #expect(clip.frame == drawn)
    fixture.advance(by: 0.21)
    #expect(clip.frame == split(0.6).frames(in: fixture.tab.bounds).panes[1].frame)
  }

  @Test("closing detaches the content while its noninteractive snapshot animates")
  func closingReleasesContent() throws {
    let fixture = AnimationFixture(style: .bloom)
    weak var closing: PaneChrome?
    let former = try autoreleasepool {
      fixture.show(.split(axis: .columns, ratio: 0.5, first: leaf("a"), second: leaf("b")))
      closing = fixture.tab.chrome(for: local("b"))
      return try fixture.clip("b").frame
    }
    let action = UUID()
    fixture.tab.beginPaneAnimation(.close(local("b")), id: action)
    autoreleasepool { fixture.show(leaf("a")) }
    fixture.tab.endPaneAnimation(id: action)

    #expect(fixture.recordings["b"]?.teardowns == 1)
    #expect(closing == nil)
    #expect(try fixture.clip("a").frame == fixture.tab.bounds)
    let snapshot = try #require(fixture.departures.first)
    #expect(snapshot.frame == former)
    #expect(snapshot.hitTest(former.origin) == nil)
    fixture.advance(by: 0.05)
    #expect(abs(snapshot.alphaValue - 0.125) < 0.001)
    #expect(snapshot.frame.width < former.width)
    #expect(snapshot.frame.minX == former.minX)
    fixture.advance(by: 0.06)
    #expect(fixture.departures.isEmpty)
  }

  @Test("a blooming split anchors the incoming pane at the divider")
  func bloomsAtDivider() throws {
    let fixture = AnimationFixture(style: .bloom)
    fixture.show(leaf("a"))
    fixture.tab.beginPaneAnimation(.split(.left), id: UUID())
    let split = PaneTree.split(axis: .columns, ratio: 0.5, first: leaf("b"), second: leaf("a"))
    fixture.show(split)
    let target = split.frames(in: fixture.tab.bounds).panes[0].frame
    let new = try fixture.clip("b")
    #expect(abs(new.frame.maxX - target.maxX) < 0.001)
    #expect(abs(new.frame.width - target.width * 0.96) < 0.001)
    #expect(fixture.tab.chrome(for: local("b"))?.frame.size == target.size)
    #expect(new.alphaValue == 0)
    #expect(try fixture.clip("a").frame == split.frames(in: fixture.tab.bounds).panes[1].frame)
    fixture.advance(by: 0.05)
    #expect(abs(new.alphaValue - 0.875) < 0.001)
    fixture.advance(by: 0.06)
    #expect(new.frame == target)
  }

  @Test("a newer resize does not extend the life of an outgoing snapshot")
  func snapshotKeepsItsEndTime() throws {
    let fixture = AnimationFixture()
    let a = leaf("a")
    let b = leaf("b")
    let old = PaneTree.split(
      axis: .rows, ratio: 0.5,
      first: .split(axis: .columns, ratio: 0.5, first: a, second: leaf("closing")), second: b)
    fixture.show(old)
    fixture.tab.beginPaneAnimation(.close(local("closing")), id: UUID())
    fixture.show(.split(axis: .rows, ratio: 0.5, first: a, second: b))
    #expect(fixture.departures.count == 2)
    fixture.advance(by: 0.15)
    fixture.tab.beginPaneAnimation(.rearrange(), id: UUID())
    fixture.show(.split(axis: .rows, ratio: 0.6, first: a, second: b))
    fixture.advance(by: 0.06)
    #expect(fixture.departures.isEmpty)
    #expect(try fixture.clip("a").frame.height < fixture.tab.bounds.height * 0.6)
  }

  @Test("an outgoing terminal draws the IOSurface without keeping its source view")
  func carriesTerminalPixels() throws {
    let pixels = try #require(
      IOSurfaceCreate(
        [
          kIOSurfaceWidth as String: 8,
          kIOSurfaceHeight as String: 8,
          kIOSurfaceBytesPerElement as String: 4,
          kIOSurfacePixelFormat as String: 0x4247_5241,
        ] as CFDictionary))
    let terminal = SurfaceView(frame: .zero)
    terminal.wantsLayer = true
    terminal.layer?.contents = pixels
    let chrome = PaneChrome(frame: CGRect(x: 0, y: 0, width: 160, height: 110), content: terminal)
    chrome.layoutSubtreeIfNeeded()
    let outgoing = DepartingPaneView(snapshotOf: chrome)
    terminal.layer?.contents = nil
    let layer = try #require(outgoing.subviews.first?.layer?.sublayers?.first)
    #expect(layer.contents as AnyObject === pixels)
    #expect(layer.frame == chrome.convert(terminal.bounds, from: terminal))
  }

  @Test("only requested geometry animates, and dragging, Reduce Motion, and instant settle")
  func skipsImmediateLayouts() throws {
    let fixture = AnimationFixture()
    func split(_ ratio: CGFloat) -> PaneTree {
      .split(axis: .columns, ratio: ratio, first: leaf("a"), second: leaf("b"))
    }
    let action = UUID()
    fixture.tab.beginPaneAnimation(.split(.right), id: action)
    fixture.show(split(0.4))
    let clip = try fixture.clip("a")
    func frame(_ ratio: CGFloat) -> CGRect {
      split(ratio).frames(in: fixture.tab.bounds).panes[0].frame
    }
    #expect(clip.frame == frame(0.4))
    fixture.tab.endPaneAnimation(id: action)
    fixture.show(split(0.5))
    #expect(clip.frame == frame(0.5))

    fixture.tab.beginPaneAnimation(.rearrange(), id: action)
    fixture.show(split(0.6))
    #expect(clip.frame == frame(0.5))
    fixture.tab.dividerDrag(true)
    #expect(clip.frame == frame(0.6))
    fixture.show(split(0.65))
    #expect(clip.frame == frame(0.65))
    fixture.tab.dividerDrag(false)

    fixture.show(split(0.7))
    #expect(clip.frame == frame(0.65))
    fixture.tab.reduceMotion = { true }
    fixture.tab.respectReduceMotion()
    #expect(clip.frame == frame(0.7))
    fixture.show(split(0.75))
    #expect(clip.frame == frame(0.75))
    fixture.tab.reduceMotion = { false }
    fixture.tab.animationSettings.style = .instant
    fixture.show(split(0.8))
    #expect(clip.frame == frame(0.8))

    fixture.tab.animationSettings.style = .push
    fixture.show(split(0.4), tab: "switched")
    #expect(try fixture.clip("a").frame == frame(0.4))
  }

  @Test("the Mac adopts the settings carried by a reload")
  func adoptsAnimationSettings() {
    let previous = Core.paneAnimationSettings
    let previousStyle: Zeno_PaneAnimationSettings.Style =
      switch previous.style {
      case .push: .push
      case .bloom: .bloom
      case .instant: .instant
      }
    defer {
      Core.deliver(
        animationSettings(previousStyle, pushMs: previous.pushMs, bloomMs: previous.bloomMs))
    }
    Core.deliver(animationSettings(.bloom, pushMs: 180, bloomMs: 72))
    #expect(Core.paneAnimationSettings.style == .bloom)
    #expect(Core.paneAnimationSettings.timing(reduceMotion: false)?.durationSeconds == 0.072)
    Core.deliver(animationSettings(.instant, pushMs: 180, bloomMs: 72))
    #expect(Core.paneAnimationSettings.timing(reduceMotion: false) == nil)
  }

  private func animationSettings(
    _ style: Zeno_PaneAnimationSettings.Style, pushMs: UInt32, bloomMs: UInt32
  ) -> Zeno_Event {
    var settings = Zeno_PaneAnimationSettings()
    settings.style = style
    settings.pushMs = pushMs
    settings.bloomMs = bloomMs
    var event = Zeno_Event()
    event.paneAnimationSettings = settings
    return event
  }
}

@MainActor
final class AnimationFixture {
  private let parking = NSView()
  private lazy var store = PaneSurfaces(
    parkedIn: parking,
    makeContent: { [unowned self] leaf in
      let view = RecordingPaneContent()
      recordings[leaf.paneID] = view
      return view
    }, startPane: { _, _, _ in })
  private(set) var recordings: [String: RecordingPaneContent] = [:]
  private var timeSeconds: TimeInterval = 0
  private let style: PaneAnimationSettings.Style
  lazy var tab: TabView = {
    let tab = TabView(frame: CGRect(x: 0, y: 0, width: 800, height: 600), surfaces: store)
    tab.reduceMotion = { false }
    tab.animationTimeSeconds = { [unowned self] in timeSeconds }
    tab.animationSettings.style = style
    return tab
  }()

  init(style: PaneAnimationSettings.Style = .push) { self.style = style }

  /// `covered` names the panes a zoom leaves out of the tree, which are alive all the same.
  func show(
    _ tree: PaneTree, tab name: String = "animation-tab", floating: [FloatingPane] = [],
    over window: [FloatingPane] = [], zoomed: Set<String> = [], covered: [String] = [],
    keyboard: String? = nil
  ) {
    let contents = WindowContents(
      tab: name, tree: tree, keyboard: keyboard.map(local), floating: floating,
      windowFloating: window, zoomedCount: zoomed.count, zoomedPaneIDs: zoomed)
    let keys = Set(contents.leaves.map(\.key))
    store.release(everythingBut: keys.union(covered.map(local)))
    tab.apply(contents) { store.park(everythingBut: keys.union($0)) }
  }

  /// Shows a layout as the answer to `action`.
  func perform(_ action: PaneAnimationAction, _ show: () -> Void) {
    let id = UUID()
    tab.beginPaneAnimation(action, id: id)
    show()
    tab.endPaneAnimation(id: id)
  }

  var parked: Set<PaneKey> { store.parked }

  func clip(_ pane: String) throws -> PaneClipView {
    try #require(tab.chrome(for: local(pane))?.superview as? PaneClipView)
  }

  var departures: [DepartingPaneView] { tab.subviews.compactMap { $0 as? DepartingPaneView } }

  func advance(by seconds: TimeInterval) {
    timeSeconds += seconds
    tab.animate(at: timeSeconds)
  }
}

@Suite("a tab view says which daemon its panes come from")
struct TabFrameSourceTests {
  @MainActor
  @Test("the daemon's socket reaches the pane that is about to be started")
  func theDaemonSocketReachesTheBridge() {
    // A bridge has no way to find a daemon for itself, so dropping this value between the view
    // and the bridge's command line is invisible until a pane renders nothing - which is
    // exactly how it was found.
    let (view, started) = tabView()

    view.apply(contents(leaf("w1:p1"), daemonSocket: "/tmp/zeno/daemon.sock"))

    #expect(started.daemonSockets == ["/tmp/zeno/daemon.sock"])
    #expect(started.remote == [false])
  }

  @MainActor
  @Test("a remote machine says so, beside the near end of its forward")
  func aRemoteMachineSaysSo() {
    let (view, started) = tabView()

    view.apply(
      contents(leaf("w1:p1"), daemonSocket: "/tmp/zeno/devenv.sock", remote: true))

    #expect(started.daemonSockets == ["/tmp/zeno/devenv.sock"])
    #expect(started.remote == [true])
  }

  @MainActor
  @Test("a pane started before its daemon had a socket is started again once it has one")
  func aDaemonSocketArrivingRebuildsTheSurface() {
    // The window gives a pane no bridge while its daemon has no socket, because a bridge with
    // nothing to dial renders nothing. The pane's own sockets have not moved when the daemon's
    // arrives, so without this the pane would stay blank until something else about it changed.
    let (view, started, store) = tabViewAndStore()
    show(view, contents(leaf("w1:p1"), daemonSocket: nil), in: store)

    show(view, contents(leaf("w1:p1"), daemonSocket: "/tmp/zeno/daemon.sock"), in: store)

    #expect(started.daemonSockets == [nil, "/tmp/zeno/daemon.sock"])
    #expect(store.count == 1)
  }

  @MainActor
  @Test("a daemon's socket going away does not take its panes down")
  func aDaemonSocketLeavingKeepsTheSurface() {
    // A surface holds the pane's history, and its bridge's connection outlives whatever made the
    // view briefly name no socket. The core replaces a bridge that actually died.
    let (view, started, store) = tabViewAndStore()
    show(view, contents(leaf("w1:p1")), in: store)
    let before = view.chrome(for: local("w1:p1"))

    show(view, contents(leaf("w1:p1"), daemonSocket: nil), in: store)

    #expect(started.panes.count == 1)
    #expect(view.chrome(for: local("w1:p1")) === before)
  }

  /// A top-row header sits where a titlebar would, so part of it moves the window; one below
  /// another pane is a pane's header and nothing else.
  @MainActor
  @Test("only the headers on the tab's top edge are on its top row")
  func topRowHeaders() throws {
    let (view, _, store) = tabViewAndStore()
    let tree = PaneTree.split(
      axis: .rows, ratio: 0.5,
      first: .split(axis: .columns, ratio: 0.5, first: leaf("a"), second: leaf("b")),
      second: leaf("c"))
    show(view, contents(tree), in: store)
    view.layoutSubtreeIfNeeded()
    #expect(try #require(view.chrome(for: local("a"))).header.isTopRow)
    #expect(try #require(view.chrome(for: local("b"))).header.isTopRow)
    #expect(try !#require(view.chrome(for: local("c"))).header.isTopRow)

    show(
      view, contents(.split(axis: .rows, ratio: 0.5, first: leaf("c"), second: leaf("a"))),
      in: store)
    view.layoutSubtreeIfNeeded()
    #expect(try #require(view.chrome(for: local("c"))).header.isTopRow)
    #expect(try !#require(view.chrome(for: local("a"))).header.isTopRow)
  }
}

/// Where AppKit keeps the title bar from dragging the window, in `root`'s coordinates: it asks
/// each view under a transparent title bar for this rectangle, and nothing public answers it.
@MainActor
private func titleBarDragBlockers(in root: NSView) throws -> [CGRect] {
  let selector = NSSelectorFromString("_opaqueRectForWindowMoveWhenInTitlebar")
  typealias Answer = @convention(c) (NSView, Selector) -> NSRect
  try #require(root.responds(to: selector), "this macOS asks its views some other way")
  func blockers(_ view: NSView) -> [CGRect] {
    let answer = unsafeBitCast(view.method(for: selector), to: Answer.self)
    let rect = answer(view, selector)
    return (rect.isEmpty ? [] : [root.convert(rect, from: view)]) + view.subviews.flatMap(blockers)
  }
  return blockers(root)
}
