import AppKit
import Testing

@testable import ZenoMac

// A pane floating over its window is drawn by the view that draws the tab under it, in a layer
// of its own. What is held here is that a tab switch costs that pane nothing, since switching
// tabs is the whole reason to float one over the window instead of over a tab.

/// Counts the bridges a view asked for: one per pane, however often the pane is drawn.
@MainActor
private final class Started {
  var count = 0
}

@MainActor
private func tabView() -> (TabView, PaneSurfaces, Started) {
  let started = Started()
  let store = paneSurfaces { _, _, _ in started.count += 1 }
  return (
    TabView(frame: NSRect(x: 0, y: 0, width: 800, height: 600), surfaces: store), store, started
  )
}

/// A view, applied the way the window applies one: what it stops showing is parked first.
@MainActor
private func show(_ view: TabView, _ described: WindowContents, in store: PaneSurfaces) {
  let keeping = described.tab == nil ? [] : view.onScreenInTab
  store.park(everythingBut: (described.panes ?? keeping).union(described.windowFloatingPanes))
  view.apply(described)
}

private func local(_ pane: String) -> PaneKey { PaneKey(daemon: "local", pane: pane) }

private func leaf(_ id: String) -> PaneTree {
  .pane(.init(daemon: "local", paneID: id, linkSocketPath: "/tmp/\(id).sock", bridgeRestarts: 0))
}

private func float(_ id: String, x: CGFloat = 0.125, minimized: Bool = false) -> FloatingPane {
  FloatingPane(
    key: local(id), leaf: leaf(id), bounds: CGRect(x: x, y: 0.25, width: 0.5, height: 0.5),
    minimized: minimized)
}

private func contents(
  tab: String, tile: String?, keyboard: String? = nil, floating: [FloatingPane] = [],
  over window: [FloatingPane]
) -> WindowContents {
  WindowContents(
    tab: tab, tree: tile.map(leaf), keyboard: keyboard.map(local), floating: floating,
    windowFloating: window)
}

@Suite("a pane floating over its window", .ownsTheSeam)
struct WindowFloatTests {
  @MainActor
  @Test("keeps its surface and its place when the window shows another tab")
  func aTabSwitchKeepsTheFloat() throws {
    let (view, store, started) = tabView()
    show(view, contents(tab: "t1", tile: "a", over: [float("over")]), in: store)
    let chrome = try #require(view.chrome(for: local("over")))
    #expect(
      view.convert(chrome.bounds, from: chrome)
        == CGRect(x: 100, y: 150, width: 400, height: 300))
    #expect(chrome.isFloating)

    show(view, contents(tab: "t2", tile: "b", keyboard: "over", over: [float("over")]), in: store)

    #expect(view.chrome(for: local("over")) === chrome)
    #expect(
      view.convert(chrome.bounds, from: chrome)
        == CGRect(x: 100, y: 150, width: 400, height: 300))
    #expect(chrome.isFocused)
    #expect(view.chrome(for: local("a")) == nil)
    #expect(started.count == 3)
  }

  @MainActor
  @Test("stays on screen over a tab no machine has described yet")
  func anUndescribedTabKeepsTheFloat() throws {
    let (view, store, started) = tabView()
    show(view, contents(tab: "t1", tile: "a", over: [float("over")]), in: store)
    let chrome = try #require(view.chrome(for: local("over")))

    show(view, contents(tab: "t2", tile: nil, over: [float("over")]), in: store)

    #expect(view.chrome(for: local("over")) === chrome)
    #expect(view.panes == [local("over")])
    #expect(!store.parked.contains(local("over")))
    #expect(started.count == 2)
  }

  @MainActor
  @Test("keeps the tiles of its tab while that tab's tree has not arrived")
  func anAbsentTreeKeepsTheTilesUnderAFloat() throws {
    let (view, store, started) = tabView()
    show(view, contents(tab: "t1", tile: "a", keyboard: "a", over: []), in: store)
    let tile = try #require(view.chrome(for: local("a")))

    show(view, contents(tab: "t1", tile: nil, over: [float("over")]), in: store)

    #expect(view.chrome(for: local("a")) === tile)
    #expect(tile.isFocused, "a view that named no tile took the keyboard's mark off one")
    #expect(view.chrome(for: local("over")) != nil)
    #expect(started.count == 2)
  }

  @MainActor
  @Test("is drawn in front of the tab's own floating panes")
  func theWindowsFloatsAreInFront() throws {
    let (view, store, _) = tabView()
    show(
      view,
      contents(tab: "t1", tile: "a", floating: [float("tabs", x: 0.25)], over: [float("over")]),
      in: store)
    let ofTab = try #require(view.chrome(for: local("tabs"))?.superview)
    let ofWindow = try #require(view.chrome(for: local("over"))?.superview)

    let order = view.subviews
    let behind = try #require(order.firstIndex { $0 === ofTab })
    let front = try #require(order.firstIndex { $0 === ofWindow })
    #expect(behind < front)
  }

  @MainActor
  @Test("leaves the screen when minimized and returns to the tiles when tiled, on one surface")
  func minimizingAndTilingKeepTheSurface() throws {
    let (view, store, started) = tabView()
    show(view, contents(tab: "t1", tile: "a", over: [float("over")]), in: store)
    let chrome = try #require(view.chrome(for: local("over")))

    show(view, contents(tab: "t1", tile: "a", over: [float("over", minimized: true)]), in: store)
    #expect(view.chrome(for: local("over")) == nil)
    #expect(view.lastMinimizedFloat?.key == local("over"))

    let tiled = WindowContents(
      tab: "t1",
      tree: .split(axis: .columns, ratio: 0.5, first: leaf("a"), second: leaf("over")),
      keyboard: nil)
    show(view, tiled, in: store)
    #expect(view.chrome(for: local("over")) === chrome)
    #expect(chrome.superview is PaneClipView)
    #expect(chrome.superview?.superview === view)
    #expect(!chrome.isFloating)
    #expect(started.count == 2)
  }

  // The contents below name no keyboard, so nothing hands it back to a pane that lost it.
  @MainActor
  @Test("keeps the keyboard and half-typed text as it is floated, carried to a tab, and tiled")
  func floatingKeepsAComposition() throws {
    let (view, store, _) = tabView()
    let window = NSWindow(
      contentRect: view.frame, styleMask: .borderless, backing: .buffered, defer: true)
    window.contentView = view
    let tiled = WindowContents(
      tab: "t1", tree: .split(axis: .columns, ratio: 0.5, first: leaf("a"), second: leaf("b")),
      keyboard: nil)
    show(view, tiled, in: store)
    let terminal = try #require(view.chrome(for: local("b"))?.terminal)
    #expect(window.makeFirstResponder(terminal))
    terminal.setMarkedText(
      "かん", selectedRange: NSRange(location: 2, length: 0),
      replacementRange: NSRange(location: NSNotFound, length: 0))

    for contents in stops(from: tiled) {
      show(view, contents, in: store)
      #expect(window.firstResponder === terminal)
      #expect(terminal.markedRange().length == 2)
    }
  }

  @MainActor
  @Test("keeps the keyboard in Find as it is floated, carried to a tab, and tiled")
  func floatingKeepsFind() throws {
    let (view, store, _) = tabView()
    let window = NSWindow(
      contentRect: view.frame, styleMask: .borderless, backing: .buffered, defer: true)
    window.contentView = view
    let tiled = WindowContents(
      tab: "t1", tree: .split(axis: .columns, ratio: 0.5, first: leaf("a"), second: leaf("b")),
      keyboard: nil)
    show(view, tiled, in: store)
    let chrome = try #require(view.chrome(for: local("b")))
    let bar = FindBar()
    #expect(window.makeFirstResponder(chrome.content.view))
    bar.toggle(over: chrome)
    #expect(bar.holdsKeyboard)
    let field = window.firstResponder

    for contents in stops(from: tiled) {
      show(view, contents, in: store)
      #expect(bar.holdsKeyboard)
      #expect(window.firstResponder === field)
    }
  }

  @MainActor
  @Test("can be dragged and resized after changing between floating over its tab and the window")
  func dragsWhereverItFloats() throws {
    let (view, store, _) = tabView()
    let window = NSWindow(
      contentRect: view.frame, styleMask: .borderless, backing: .buffered, defer: true)
    window.contentView = view
    var asked: [String] = []
    view.onFloatingBounds = { _, _, _, _ in asked.append("tab") }
    view.onWindowFloatBounds = { _, _, _ in asked.append("window") }
    func event(_ x: CGFloat) throws -> NSEvent {
      try #require(
        NSEvent.mouseEvent(
          with: .leftMouseDragged, location: NSPoint(x: x, y: 300), modifierFlags: [],
          timestamp: 0, windowNumber: window.windowNumber, context: nil, eventNumber: 0,
          clickCount: 1, pressure: 1))
    }
    let overTab = contents(tab: "t1", tile: "a", floating: [float("b")], over: [])
    let overWindow = contents(tab: "t1", tile: "a", over: [float("b")])
    for (contents, owner) in [(overTab, "tab"), (overWindow, "window"), (overTab, "tab")] {
      show(view, contents, in: store)
      let chrome = try #require(view.chrome(for: local("b")))
      asked = []
      for phase in [FloatingDragPhase.start, .move, .end] {
        chrome.header.onFloatingDrag?(try event(phase == .start ? 200 : 240), phase)
      }
      for phase in [FloatingDragPhase.start, .move, .end] {
        chrome.onFloatingResize?(try event(phase == .start ? 200 : 240), phase, .right)
      }
      #expect(asked == [owner, owner])
    }
  }

  /// `b` floated over its tab, over the window, seen from another tab, and back in its tiles.
  private func stops(from tiled: WindowContents) -> [WindowContents] {
    [
      contents(tab: "t1", tile: "a", floating: [float("b")], over: []),
      contents(tab: "t1", tile: "a", over: [float("b")]),
      contents(tab: "t2", tile: "c", over: [float("b")]),
      contents(tab: "t1", tile: "a", over: [float("b")]),
      tiled,
    ]
  }

  @Test("is listed in the agent list under no tab, and found by its key")
  func theRosterListsIt() throws {
    let tiled = Roster.Pane(key: local("a"), label: "a", onScreen: true)
    let over = Roster.Pane(
      key: local("over"), label: "over", onScreen: true, floatingMinimized: false)
    let roster = Roster(
      tabs: [Roster.Tab(id: "t1", place: 1, label: "t", onScreen: true, panes: [tiled])],
      windowFloating: [over])

    let rows = SidebarModel.rows(roster: roster, agents: [:], keyboard: local("over"))
    let row = try #require(rows.first { $0.pane == local("over") })
    #expect(row.tab.isEmpty && row.onScreen && row.hasKeyboard)
    #expect(roster.pane(local("over"))?.floatingMinimized == false)
    #expect(roster.panes.map(\.key) == [local("a"), local("over")])
  }

  @MainActor
  @Test("has a header saying which pane it is, though no tab lists it")
  func theHeaderIsFilled() throws {
    let (view, store, _) = tabView()
    show(view, contents(tab: "t1", tile: "a", over: [float("over")]), in: store)
    let headers = PaneHeaders { view.chrome(for: $0) }
    let over = Roster.Pane(
      key: local("over"), label: "over", onScreen: true, callsign: "otter",
      floatingMinimized: false)

    headers.apply(roster: Roster(tabs: [], windowFloating: [over]), agents: [:])

    #expect(view.chrome(for: local("over"))?.headerRow?.callsign == "otter")
  }

  @Test("keeps its helpers under its row in the agent list")
  func itsHelpersAreListedUnderIt() throws {
    let over = Roster.Pane(
      key: local("over"), label: "over", onScreen: true, floatingMinimized: false)
    let helper = Roster.Pane(
      key: local("h"), label: "h", onScreen: false, parent: "over", under: "over")
    let roster = Roster(
      tabs: [],
      hidden: [Roster.Tab(id: "th", place: 0, label: "h", onScreen: false, panes: [helper])],
      windowFloating: [over])

    let rows = SidebarModel.rows(roster: roster, agents: [:], helpersOpen: [local("over")])
    let parent = try #require(rows.firstIndex { $0.pane == local("over") })
    #expect(rows[parent].helpers.map(\.key) == [local("h")])
    #expect(rows[parent + 1].pane == local("h") && rows[parent + 1].isHelper)
  }

  @Test("is offered on a pane that floats nowhere, and not on one that already floats")
  func theMenuOffersIt() {
    let offer = ContextEntry.item(.action("float_pane_in_window"), enabled: true)
    let tiled = ContextMenuModel.pane(machines: ["local"], hasSelection: false, canPaste: false)
    let floating = ContextMenuModel.pane(
      machines: ["local"], hasSelection: false, canPaste: false, floatingMinimized: false)
    #expect(tiled.contains(offer))
    #expect(!floating.contains(offer))
    #expect(floating.contains(.item(.action("tile_pane"), enabled: true)))
  }
}
