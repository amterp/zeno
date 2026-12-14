import AppKit
import Testing

@testable import MusterMac

@MainActor
@Suite("zoom clicks", .ownsTheSeam)
struct ZoomClickTests {
  @Test("Command and Shift on a sidebar row select without moving the keyboard")
  func sidebarSelection() throws {
    let fixture = Fixture()
    let core = recorder()
    let keyboardView = try #require(fixture.keyboardView)

    try fixture.clickRow(.command)
    try fixture.clickRow(.shift)

    let clicks = core.sent(since: 0) {
      if case .zoomSelection = $0.payload { true } else { false }
    }.map(\.zoomSelection)
    #expect(clicks.map(\.mode) == [.toggle, .range])
    #expect(clicks.map(\.paneID) == [fixture.other.pane, fixture.other.pane])
    #expect(clicks.map(\.daemonID) == [fixture.other.daemon, fixture.other.daemon])
    #expect(focusRequests(in: core).isEmpty)
    #expect(fixture.window.firstResponder === keyboardView)
    #expect(fixture.surface.buttons.isEmpty)
  }

  @Test("Command on a zoomed sidebar row asks the core to toggle membership")
  func sidebarMembership() async throws {
    let fixture = Fixture(zoomed: true)
    let core = recorder()
    let keyboardView = try #require(fixture.keyboardView)

    try fixture.clickRow(.command)
    try fixture.clickRow(.shift)
    await settled()

    let clicks = core.sent(since: 0) {
      if case .zoomPane = $0.payload { true } else { false }
    }.map(\.zoomPane)
    #expect(clicks.map(\.mode) == [.toggleMember])
    #expect(clicks.map(\.paneID) == [fixture.other.pane])
    #expect(focusRequests(in: core).isEmpty)
    #expect(!core.requests.contains { if case .zoomSelection = $0.payload { true } else { false } })
    #expect(fixture.window.firstResponder === keyboardView)
    #expect(fixture.surface.buttons.isEmpty)
  }

  @Test("Command on a header selects and Shift leaves the keyboard in place")
  func headerSelection() throws {
    let fixture = Fixture()
    let core = recorder()
    let keyboardView = try #require(fixture.keyboardView)
    let header = try #require(fixture.tabView.chrome(for: fixture.other)?.header)

    header.mouseDown(with: mouse(.command))
    header.mouseDown(with: mouse(.shift))

    let clicks = core.sent(since: 0) {
      if case .zoomSelection = $0.payload { true } else { false }
    }.map(\.zoomSelection)
    #expect(clicks.map(\.mode) == [.toggle])
    #expect(clicks.map(\.paneID) == [fixture.other.pane])
    #expect(focusRequests(in: core).isEmpty)
    #expect(fixture.window.firstResponder === keyboardView)
    #expect(fixture.surface.buttons.isEmpty)

    let mark = core.requests.count
    header.mouseDown(with: mouse([]))
    let sent = core.requests.dropFirst(mark)
    guard case .zoomSelection(let cleared) = sent.first?.payload else {
      Issue.record("expected the click to clear the selection before requesting focus")
      return
    }
    #expect(cleared.mode == .clear)
    #expect(focusRequests(in: core).map(\.focusPane.paneID) == [fixture.other.pane])
  }

  @Test("the menu's Zoom Pane runs the core action that reads selection")
  func zoomActionUsesCoreSelection() async {
    let keyboard = PaneKey(daemon: "local", pane: "p1")
    let core = seam(
      RecordingDispatcher { request in
        if case .readWindow = request.payload { windowShowing(keyboard: keyboard) } else { nil }
      })

    Core.speaking(for: "window-2") {
      Core.runCoreAction("zoom", title: "Zoom Pane") { _ in }
    }
    await settled()

    let sent = core.sent(since: 0) {
      if case .runAction = $0.payload { true } else { false }
    }
    #expect(sent.map(\.window) == ["window-2"])
    #expect(sent.map(\.runAction.action) == ["core.zoom"])
    #expect(sent.map(\.runAction.pane) == [keyboard.pane])
    #expect(!core.requests.contains { if case .zoomPane = $0.payload { true } else { false } })
  }

  private func focusRequests(in core: RecordingDispatcher) -> [Muster_Request] {
    core.sent(since: 0) { if case .focusPane = $0.payload { true } else { false } }
  }

  @MainActor
  private final class Fixture {
    let keyboard = PaneKey(daemon: "local", pane: "p1")
    let other = PaneKey(daemon: "devenv", pane: "p2")
    let surface = RecordingSurface()
    let sidebar = SidebarView(frame: CGRect(x: 0, y: 0, width: 200, height: 300))
    let window: NSWindow
    let tabView: TabView

    var keyboardView: NSView? { tabView.chrome(for: keyboard)?.content.view }

    init(zoomed: Bool = false) {
      _ = NSApplication.shared
      window = NSWindow(
        contentRect: CGRect(x: 0, y: 0, width: 600, height: 300), styleMask: [.titled],
        backing: .buffered, defer: true)
      let surface = self.surface
      let other = self.other
      tabView = TabView(
        frame: CGRect(x: 200, y: 0, width: 400, height: 300),
        surfaces: paneSurfaces { _, terminal, pane in
          if pane.key == other { terminal.attach(surface, typeable: true) }
        })
      window.contentView?.addSubview(sidebar)
      window.contentView?.addSubview(tabView)
      let first = PaneTree.pane(
        .init(daemon: keyboard.daemon, paneID: keyboard.pane, linkSocketPath: nil))
      let second = PaneTree.pane(
        .init(daemon: other.daemon, paneID: other.pane, linkSocketPath: nil))
      let zoomedPaneIDs: Set<String> = zoomed ? [keyboard.pane] : []
      tabView.apply(
        WindowContents(
          tab: "t1",
          tree: zoomed ? first : .split(axis: .columns, ratio: 0.5, first: first, second: second),
          keyboard: keyboard, zoomedCount: zoomedPaneIDs.count, tabTileCount: 2,
          zoomedPaneIDs: zoomedPaneIDs))
      sidebar.activeZoom = ("t1", zoomedPaneIDs)
      sidebar.onPanePicked = { Core.focus(shownPane: $0.pane, daemonID: $0.daemon) }
      sidebar.apply(
        roster: Roster(tabs: [
          .init(
            id: "t1", place: 1, label: "Tab", onScreen: true,
            panes: [
              .init(key: keyboard, label: "First", onScreen: true),
              .init(key: other, label: "Other", onScreen: !zoomed),
            ])
        ]), agents: [:], keyboard: keyboard)
    }

    func clickRow(_ modifiers: NSEvent.ModifierFlags) throws {
      let tables = sidebar.subviews.compactMap {
        ($0 as? NSScrollView)?.documentView as? SidebarTable
      }
      let table = try #require(tables.first)
      sidebar.layoutSubtreeIfNeeded()
      let index = try #require(sidebar.rows.firstIndex { $0.pane == other })
      let row = table.rect(ofRow: index)
      table.mouseDown(
        with: mouse(modifiers, at: table.convert(NSPoint(x: row.midX, y: row.midY), to: nil)))
    }
  }
}

private func mouse(_ modifiers: NSEvent.ModifierFlags, at point: NSPoint = .zero) -> NSEvent {
  NSEvent.mouseEvent(
    with: .leftMouseDown, location: point, modifierFlags: modifiers, timestamp: 0, windowNumber: 0,
    context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
}
