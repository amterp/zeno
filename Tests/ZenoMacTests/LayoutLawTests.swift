import AppKit
import Testing

@testable import ZenoMac

// The laws in `LayoutLaws`, held over a window composed the way a Zeno window is: the agent list,
// the tab view and the overlay layer inside one `WindowLayout`, in a real titled window with
// traffic lights. Each state is one the shell can be put in by somebody using it, and each check
// reads the views, so these pass or fail on what would be drawn.

/// A Zeno window's views, composed as the app composes them, with surfaces recorded rather than
/// allocated and the animation clock in the test's hands.
@MainActor
private final class ComposedWindow: OverlayTargets {
  let window: NSWindow
  let layout = WindowLayout(frame: .zero)
  let sidebar = SidebarView(frame: .zero)
  let tabs: TabView
  let store = paneSurfaces()
  let overlays = OverlayHost()
  var nowSeconds: TimeInterval = 10
  /// What each overlay target points at.
  var places: [String: NSView] = [:]

  init(width: CGFloat, height: CGFloat = 480, sidebarShown: Bool) {
    window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: width, height: height),
      styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
      backing: .buffered, defer: true)
    window.isReleasedWhenClosed = false
    WindowLook(dark: true, background: .black).apply(to: window)
    window.contentView = layout
    tabs = TabView(frame: NSRect(x: 0, y: 0, width: width, height: height), surfaces: store)
    tabs.animationTimeSeconds = { [unowned self] in nowSeconds }
    tabs.reduceMotion = { false }
    layout.attach(sidebar: sidebar, strip: tabs)
    layout.attach(overlays: overlays.view)
    layout.sidebarShown = sidebarShown
    overlays.targets = self
    overlays.reduceMotion = { true }
    overlays.increaseContrast = { false }
    overlays.requests = OverlayRequests(layout: { Self.place($0) }, respond: { _, _ in nil })
  }

  /// Shows `state` as the core would hand it over: the tab's contents, then each pane's row.
  func show(_ state: Shown) {
    store.park(
      everythingBut: (state.contents.panes ?? tabs.onScreenInTab)
        .union(state.contents.windowFloatingPanes))
    tabs.apply(state.contents)
    paint(state)
    sidebar.apply(roster: state.roster, agents: [:], keyboard: state.contents.keyboard)
    settle()
  }

  /// What changes in a header without the tree changing: its row and whether it has the keyboard.
  func paint(_ state: Shown) {
    for (key, row) in state.rows { tabs.chrome(for: key)?.apply(header: row) }
    for key in tabs.onScreenInTab { tabs.chrome(for: key)?.apply(focused: key == state.focused) }
  }

  func settle() {
    window.contentView?.superview?.layoutSubtreeIfNeeded()
    layout.layoutSubtreeIfNeeded()
  }

  /// Puts every scroll view in the window in `style`, as AppKit does once it has found the mouse,
  /// and lays the window out again.
  func scrollers(_ style: NSScroller.Style) {
    for scroll in LayoutLaws.shown(NSScrollView.self, in: layout) {
      scroll.scrollerStyle = style
      scroll.tile()
    }
    settle()
  }

  var root: NSView { layout }

  func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  {
    (places[target.id].map { .view($0) } ?? .absent(.hidden), [])
  }
  func overlaySafeRect(in root: NSView) -> CGRect { root.bounds }
  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] { [] }

  /// The core's part, as far as these laws need it: a ring around what each card's target shows,
  /// and the card below it, kept inside the safe area.
  private static func place(_ request: Zeno_LayoutOverlays) -> Zeno_OverlayLayout {
    var layout = Zeno_OverlayLayout()
    layout.revision = request.revision
    layout.layoutEpoch = request.layoutEpoch
    let safe = OverlayGeometry.rect(request.safeRect)
    for (target, measured) in zip(request.targets, request.measured) {
      guard target.visibility == .visible || target.visibility == .clipped else { continue }
      let shown = OverlayGeometry.rect(target.visibleRect)
      let size = CGSize(
        width: min(measured.widthPt, safe.width), height: min(measured.heightPt, safe.height))
      let origin = CGPoint(
        x: min(max(shown.minX, safe.minX), safe.maxX - size.width),
        y: min(max(shown.maxY + 8, safe.minY), safe.maxY - size.height))
      var placement = Zeno_OverlayPlacement()
      placement.id = measured.id
      placement.presentation = .shown
      placement.ring = target.visibleRect
      placement.rect = OverlayGeometry.wire(CGRect(origin: origin, size: size))
      layout.placements.append(placement)
    }
    return layout
  }
}

/// What a window shows: its tab, each pane's row, and where the keyboard is.
private struct Shown {
  var contents: WindowContents
  var rows: [PaneKey: SidebarModel.Row]
  var focused: PaneKey?

  /// The window's panes, then enough more that the list overflows and shows its scroller.
  var roster: Roster {
    let shown = rows.keys.sorted { $0.pane < $1.pane }.map { key in
      (key, rows[key]?.givenName ?? key.pane, rows[key]?.callsign ?? key.pane, true)
    }
    let more = (1...30).map { index in
      (PaneKey(daemon: "local", pane: "more-\(index)"), "zeno · claude", "more\(index)", false)
    }
    let panes = (shown + more).enumerated().map { index, pane in
      Roster.Pane(
        key: pane.0, place: index + 1, label: pane.1, onScreen: pane.3, callsign: pane.2)
    }
    return Roster(
      tabs: [
        Roster.Tab(
          id: "w1:t1", daemons: ["local"], place: 1,
          label: "a tab whose name is longer than the list is wide", onScreen: true,
          panes: panes)
      ],
      machines: [Roster.Machine(id: "local", state: "connected", panes: panes.count)],
      numbering: .panes)
  }
}

private func local(_ pane: String) -> PaneKey { PaneKey(daemon: "local", pane: pane) }

private func leaf(_ id: String) -> PaneTree {
  .pane(.init(daemon: "local", paneID: id, linkSocketPath: "/tmp/0.sock", bridgeRestarts: 0))
}

private func contents(
  _ tree: PaneTree, keyboard: String, zoomed: Bool = false, tiles: Int = 0
) -> WindowContents {
  WindowContents(
    tab: "w1:t1", tree: tree, keyboard: local(keyboard),
    machines: ["local": .init(socket: "/tmp/zeno/daemon.sock")],
    zoomedCount: zoomed ? 1 : 0, tabTileCount: zoomed ? tiles : 0,
    zoomedPaneIDs: zoomed ? [keyboard] : [])
}

/// A row with everything a header can draw at once, so a narrow pane has to give some of it up.
@MainActor
private func busyRow(
  _ id: String, name: String = "a pane name long enough to need truncating",
  status: String = "Deploying the release candidate to staging", percent: UInt32 = 60
) -> SidebarModel.Row {
  let decoration = Zeno_PaneDecoration.with {
    $0.plugin = "user"
    $0.kind = .status
    $0.text = status
    $0.progressPercent = percent
  }
  return testHeaderRow(
    id, state: "blocked", since: 300, tabPress: 1, press: 2,
    callsign: "longcallsign-\(id)", givenName: name,
    directory: "/Users/me/src/a-directory-with-a-long-name", context: 0.8,
    decorations: [decoration])
}

/// One window state of the matrix the laws run over.
struct LayoutWindowState: CustomTestStringConvertible, Sendable {
  var width: CGFloat
  var sidebarShown: Bool
  var legacyScrollers: Bool
  var zoomed: Bool
  var cards: Bool

  var testDescription: String {
    [
      width < 600 ? "narrow" : "standard", sidebarShown ? "sidebar" : "no sidebar",
      legacyScrollers ? "legacy scrollers" : "overlay scrollers", zoomed ? "zoomed" : "tiled",
      cards ? "cards" : "no cards",
    ].joined(separator: ", ")
  }

  static let all: [LayoutWindowState] = [460, 1000].flatMap { width in
    [false, true].flatMap { sidebar in
      [false, true].flatMap { legacy in
        [false, true].flatMap { zoomed in
          [false, true].map { cards in
            LayoutWindowState(
              width: width, sidebarShown: sidebar, legacyScrollers: legacy, zoomed: zoomed,
              cards: cards)
          }
        }
      }
    }
  }
}

private func card(_ id: String, target: String) -> Zeno_OverlayCardView {
  Zeno_OverlayCardView.with {
    $0.id = id
    $0.target = target
    $0.generation = 1
    $0.provenance = "ci on local"
    $0.content.title = "Tests failed"
    $0.content.tone = .warning
  }
}

@Suite("a composed window keeps its layout laws", .ownsTheSeam)
@MainActor
struct LayoutLawTests {
  private let three = PaneTree.split(
    axis: .columns, ratio: 0.5, first: leaf("left"),
    second: .split(axis: .rows, ratio: 0.5, first: leaf("top"), second: leaf("bottom")))

  @Test("every law holds in every window state", arguments: LayoutWindowState.all)
  func everyLawHolds(state: LayoutWindowState) throws {
    let composed = ComposedWindow(width: state.width, sidebarShown: state.sidebarShown)
    defer { composed.window.close() }
    let rows = Dictionary(
      uniqueKeysWithValues: ["left", "top", "bottom"].map { (local($0), busyRow($0)) })
    let shown =
      state.zoomed
      ? Shown(
        contents: contents(leaf("left"), keyboard: "left", zoomed: true, tiles: 3), rows: rows,
        focused: local("left"))
      : Shown(contents: contents(three, keyboard: "top"), rows: rows, focused: local("top"))
    composed.show(shown)
    composed.scrollers(state.legacyScrollers ? .legacy : .overlay)
    if state.cards {
      let header = try #require(composed.tabs.chrome(for: local("left"))?.header)
      let body = try #require(composed.tabs.chrome(for: shown.focused!))
      composed.places = ["header": header, "body": body]
      composed.overlays.apply(
        Zeno_OverlaysChanged.with {
          $0.revision = 1
          $0.targets = [
            .with {
              $0.id = "header"
              $0.role = .paneHeader
            },
            .with {
              $0.id = "body"
              $0.role = .paneBody
            },
          ]
          $0.cards = [card("c1", target: "header"), card("c2", target: "body")]
        })
      composed.overlays.layoutNow()
      let cards = composed.overlays.view.subviews.compactMap { $0 as? OverlayCardChrome }
      #expect(cards.filter { !$0.isHidden }.count == 2, "the cards were not drawn")
    }

    #expect(!LayoutLaws.shown(PaneHeaderView.self, in: composed.root).isEmpty)
    if !composed.sidebar.isHidden {
      let list = try #require(LayoutLaws.shown(NSScrollView.self, in: composed.sidebar).first)
      #expect(
        list.documentView.map { $0.frame.height > list.contentSize.height } == true,
        "the list does not overflow, so it shows no scroller to check")
    }
    let marks = state.cards ? composed.places.sorted { $0.key > $1.key }.map(\.value) : []
    let broken = LayoutLaws.violations(in: composed.root, marks: marks)
    #expect(broken.isEmpty, "\(broken.map(\.description).joined(separator: "\n"))")
  }

  @Test(
    "a push animation interrupted by focus and title updates settles where a fresh window starts",
    arguments: [false, true], LayoutPushEdit.allCases)
  func anInterruptedPushSettlesFresh(sidebarShown: Bool, edit: LayoutPushEdit) {
    let fresh = ComposedWindow(width: 900, sidebarShown: sidebarShown)
    defer { fresh.window.close() }
    fresh.show(edit.final)
    let started = SettledFrames(of: fresh.tabs, in: fresh.root)

    let retained = ComposedWindow(width: 900, sidebarShown: sidebarShown)
    defer { retained.window.close() }
    retained.show(edit.before)
    let action = UUID()
    retained.tabs.beginPaneAnimation(edit.action, id: action)
    retained.show(edit.after)
    retained.tabs.endPaneAnimation(id: action)
    // Updates landing at the animation's start and middle, each laid out at once, as a focus
    // change or a shell's title would be.
    var moving = false
    for step in edit.midway {
      retained.paint(step)
      retained.settle()
      retained.nowSeconds += 0.05
      retained.tabs.animate(at: retained.nowSeconds)
      retained.settle()
      let tiles = SettledFrames(of: retained.tabs, in: retained.root, panesOnly: true)
      moving = moving || !tiles.differences(from: started).isEmpty
    }
    #expect(moving, "nothing was in motion while the updates landed")
    retained.paint(edit.final)
    retained.nowSeconds += 5
    retained.tabs.animate(at: retained.nowSeconds)
    retained.settle()

    let settled = SettledFrames(of: retained.tabs, in: retained.root)
    #expect(
      settled.differences(from: started).isEmpty,
      "\(settled.differences(from: started).joined(separator: "\n"))")
    let broken = LayoutLaws.violations(in: retained.root)
    #expect(broken.isEmpty, "\(broken.map(\.description).joined(separator: "\n"))")
  }

  @Test(
    "a header given progress after progress matches one given only the latest, at every update",
    arguments: [220.0, 360.0, 640.0])
  func progressUpdatesSettleFresh(width: CGFloat) {
    let tree = PaneTree.split(
      axis: .columns, ratio: width / 900, first: leaf("a"), second: leaf("b"))
    let messages = [
      "Building", "Running 1,204 tests across 18 targets", "Linking", "Uploading artifacts",
      "Waiting for the release gate to finish its second pass", "Done",
    ]
    let final = Shown(
      contents: contents(tree, keyboard: "b"),
      rows: [local("a"): busyRow("a", status: "Done", percent: 100), local("b"): busyRow("b")],
      focused: local("b"))

    let retained = ComposedWindow(width: 900, sidebarShown: false)
    defer { retained.window.close() }
    retained.show(final)
    let steps = messages.enumerated().map { index, message in
      var step = final
      step.rows[local("a")] = busyRow(
        "a", status: message, percent: UInt32(index * 100 / messages.count))
      return step
    }
    for (index, step) in (steps + [final]).enumerated() {
      retained.paint(step)
      retained.settle()
      let fresh = ComposedWindow(width: 900, sidebarShown: false)
      defer { fresh.window.close() }
      fresh.show(step)
      let settled = SettledFrames(of: retained.tabs, in: retained.root)
      let started = SettledFrames(of: fresh.tabs, in: fresh.root)
      #expect(
        settled.differences(from: started).isEmpty,
        "update \(index): \(settled.differences(from: started).joined(separator: "\n"))")
      let broken = LayoutLaws.violations(in: retained.root)
      #expect(
        broken.isEmpty, "update \(index): \(broken.map(\.description).joined(separator: "\n"))")
    }
  }
}

/// A push split or close, the window before and after it, and what changes while it runs.
enum LayoutPushEdit: String, CaseIterable, CustomTestStringConvertible, Sendable {
  case splitUp = "split up"
  case splitLeft = "split left"
  case closeTopLeft = "close the top-left pane"

  var testDescription: String { rawValue }

  var action: PaneAnimationAction {
    switch self {
    case .splitUp: .split(.up)
    case .splitLeft: .split(.left)
    case .closeTopLeft: .close(local("left"))
    }
  }

  @MainActor
  fileprivate var before: Shown {
    switch self {
    case .splitUp, .splitLeft: shown(leaf("a"), "a", ["a": "build"])
    case .closeTopLeft:
      shown(
        .split(axis: .columns, ratio: 0.5, first: leaf("left"), second: leaf("right")), "left",
        ["left": "left", "right": "right"])
    }
  }

  @MainActor
  fileprivate var after: Shown {
    switch self {
    case .splitUp: shown(Self.up, "top", ["a": "build", "top": "new pane"])
    case .splitLeft: shown(Self.left, "new", ["a": "build", "new": "new pane"])
    case .closeTopLeft: shown(leaf("right"), "right", ["right": "right"])
    }
  }

  /// Each pane's row and the keyboard, changed while the animation runs.
  @MainActor
  fileprivate var midway: [Shown] {
    switch self {
    case .splitUp:
      [
        shown(Self.up, "a", ["a": "build (watching)", "top": "new pane"]),
        shown(Self.up, "top", ["a": "build (watching)", "top": "claude"]),
      ]
    case .splitLeft: [shown(Self.left, "a", ["a": "build", "new": "codex"])]
    case .closeTopLeft:
      [
        shown(leaf("right"), "right", ["right": "right · tests"]),
        shown(leaf("right"), "right", ["right": "right · lint"]),
      ]
    }
  }

  @MainActor
  fileprivate var final: Shown {
    switch self {
    case .splitUp: shown(Self.up, "top", ["a": "build (watching)", "top": "claude · reviewing"])
    case .splitLeft: shown(Self.left, "new", ["a": "build", "new": "codex · planning"])
    case .closeTopLeft: shown(leaf("right"), "right", ["right": "right · done"])
    }
  }

  private static var up: PaneTree {
    .split(axis: .rows, ratio: 0.5, first: leaf("top"), second: leaf("a"))
  }
  private static var left: PaneTree {
    .split(axis: .columns, ratio: 0.5, first: leaf("new"), second: leaf("a"))
  }

  @MainActor
  private func shown(_ tree: PaneTree, _ keyboard: String, _ names: [String: String]) -> Shown {
    Shown(
      contents: contents(tree, keyboard: keyboard),
      rows: Dictionary(uniqueKeysWithValues: names.map { (local($0), busyRow($0, name: $1)) }),
      focused: local(keyboard))
  }
}
