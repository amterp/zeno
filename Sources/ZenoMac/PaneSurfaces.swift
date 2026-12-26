import AppKit

/// Holds each pane's content while its daemon holds the pane.
///
/// One terminal surface per pane per window keeps its bridge and pane chrome when tabs switch.
///
/// **A surface used to belong to the region showing it**, so switching a region to another tab
/// destroyed the old tab's surfaces and the bridges they spawned, and switching back built
/// them again. On a devenv that costs about 440ms of ssh session setup per switch, because
/// every new bridge is a new `ssh` exec and the far machine has to spawn a session for it -
/// measured at 444-561ms against 29-59ms for a local pane. Held here instead, a pane pays it
/// once and switching is free (kan a_2HzbwzO32).
///
/// **Two regions showing one tab used to build two surfaces**, and only one bridge may draw a
/// pane - the other printed a refusal and could not be closed. The core no longer opens two
/// such regions, and a store keyed by pane cannot produce two surfaces even if it ever does
/// again (kan a_2Ht74jTXV).
///
/// **A pane's border and badge used to be found by walking the regions**, which reached only
/// what was on screen. Keyed by pane, a parked pane keeps its state painted, so a tab switched
/// back to is right on the first frame rather than on the next agent transition.
///
/// What it costs is what the card priced: one `zeno-bridge` per pane, held for as long as the
/// pane exists, rather than per pane on screen. They are released when the daemon stops holding
/// the pane, so the cost scales with panes rather than with switches.
@MainActor
public final class PaneSurfaces {
  public typealias MakeContent = @MainActor (PaneTree.Leaf) -> any PaneContent

  /// Gives a terminal its surface and starts the bridge that feeds it.
  ///
  /// Injected because the real one needs a GPU, a libghostty runtime and a subprocess, and
  /// what this class decides - which panes have surfaces, which are on screen, when one is let
  /// go - is worth testing without any of the three. `machine` is how the pane's daemon is
  /// reached, nil while the view names no such machine.
  public typealias StartPane =
    @MainActor (
      _ machine: WindowContents.Machine?, _ terminal: SurfaceView, _ pane: PaneTree.Leaf
    ) -> Void

  private struct Held {
    let chrome: PaneChrome

    /// Where its bridge was to report when it was built. A pane whose socket changed needs a
    /// new bridge, and a bridge is spawned by its surface's command - so it needs a new
    /// surface too.
    let linkSocketPath: String?

    /// Where its bridge was to dial when it was built. Only its absence is acted on: a pane
    /// whose daemon had no socket yet was never given a bridge, and gets one once there is a
    /// socket to dial.
    let daemonSocket: String?

    /// Which replacement its bridge was on when it was built. The core counts these, and a
    /// number that has moved means the bridge behind this surface has ended - most often
    /// because the connection carrying it died - so the surface has to be built again to
    /// start another.
    let bridgeRestarts: UInt32
  }

  private let makeContent: MakeContent
  private let startPane: StartPane

  /// Where a chrome waits while no region is showing its pane.
  ///
  /// Hidden, and inside the window rather than held with no superview. A surface is handed to
  /// libghostty as a view, and keeping that view in a window for its whole life is the state
  /// this code has always run in - a parked chrome that had left the hierarchy would be a new
  /// one, and the difference is only visible on a GPU.
  private let parking = NSView(frame: .zero)

  private var held: [PaneKey: Held] = [:]
  /// The last roster plus canvases just handed over by another window.
  private var alive: Set<PaneKey>?
  private var windowIsVisible = true
  private var windowIsKey = false

  /// Builds a pane's context menu for both its content and its header, splitting on the side
  /// of the pane nearest the click that opened it.
  public var menu: (@MainActor (PaneKey, DropSide) -> NSMenu?)?

  /// Shows a pane dropped on another whose move the core refused.
  public var refused: ContextMenus.Refused?

  /// Gives a canvas that left the roster a chance to move before teardown.
  var keepCanvas: ((PaneKey) -> Bool)?

  public init(
    parkedIn container: NSView,
    makeContent: @escaping MakeContent = { _ in SurfaceView(frame: .zero) },
    startPane: @escaping StartPane
  ) {
    self.makeContent = makeContent
    self.startPane = startPane
    parking.isHidden = true
    container.addSubview(parking)
  }

  public func chrome(for key: PaneKey) -> PaneChrome? { held[key]?.chrome }

  /// Tells every surface whether the window can be seen, and every one made later too. A hidden
  /// window's panes would otherwise draw at full rate for nobody: the app holds App Nap off, so
  /// nothing else slows them.
  public func window(visible: Bool) {
    windowIsVisible = visible
    for chrome in chromes { chrome.content.apply(windowIsVisible: visible) }
  }

  /// Tells every surface whether the window is key, so that only a key window's pane is focused.
  public func window(key: Bool) {
    windowIsKey = key
    for chrome in chromes { chrome.content.apply(windowIsKey: key) }
  }

  /// Tells every surface the scale of the screen the window is on now, parked ones included.
  ///
  /// For a window that changed screen. AppKit tells each view when its backing scale changes,
  /// but Ghostty found that it does not always (ghostty-org/ghostty#2731), and a surface left at
  /// the old scale runs its pane at half or twice the grid it has room for until a relaunch.
  public func matchBackingScale() {
    for chrome in chromes { chrome.content.matchBackingScale() }
  }

  /// Every pane this window is holding, on screen or parked. For a repaint that is about the
  /// colours rather than about any one pane - a config file saved changes no state, so nothing
  /// else would ever tell a parked pane its border moved.
  public var chromes: [PaneChrome] { held.values.map(\.chrome) }

  /// The chrome for a pane a region is about to show, and whether it was just created.
  ///
  /// The caller adds it to the region, lays the region out, and only then starts what this
  /// said was new - because libghostty is handed a view and sizes its surface from it, so a
  /// surface created against a zero-sized view is a PTY told it has no columns.
  ///
  /// A pane whose link socket moved is torn down and built again rather than reused. Left
  /// alone its bridge would keep reporting to a socket nothing is listening on, and the window
  /// would never hear that it died.
  public func borrow(
    daemonID: String, daemonSocket: String?, leaf: PaneTree.Leaf,
    focus: @escaping (String) -> Void, pointer: @escaping (String, Core.Pointer) -> Void
  ) -> (chrome: PaneChrome, isNew: Bool) {
    let key = PaneKey(daemon: daemonID, pane: leaf.paneID)
    if let existing = held[key] {
      let neverDialed = existing.daemonSocket == nil && daemonSocket != nil
      let conversationMoved =
        (existing.chrome.content as? ConversationPaneView)
        .map { leaf.conversation != $0.group } ?? false
      if !conversationMoved
        && (existing.chrome.terminal == nil
          || (existing.linkSocketPath == leaf.linkSocketPath
            && existing.bridgeRestarts == leaf.bridgeRestarts && !neverDialed))
      {
        if existing.chrome.onFocusRequested == nil {
          existing.chrome.onFocusRequested = focus
          existing.chrome.onPointerRequested = pointer
        }
        existing.chrome.content.apply(parked: false)
        return (existing.chrome, false)
      }
      let reason =
        if conversationMoved {
          "the route to its conversation changed"
        } else if existing.linkSocketPath != leaf.linkSocketPath {
          "its link socket changed, so its bridge was reporting to a closed listener"
        } else if neverDialed {
          "its daemon has a socket now, and it was never given a bridge without one"
        } else {
          "the core replaced its bridge, which only a new surface can start"
        }
      Core.info(
        "pane.surface.rebuilt",
        ["pane": leaf.paneID, "reason": reason, "bridge_restarts": String(leaf.bridgeRestarts)])
      release(key)
    }

    let chrome = makeChrome(for: key, content: makeContent(leaf))
    chrome.onFocusRequested = focus
    chrome.onPointerRequested = pointer
    held[key] = Held(
      chrome: chrome, linkSocketPath: leaf.linkSocketPath, daemonSocket: daemonSocket,
      bridgeRestarts: leaf.bridgeRestarts)
    return (chrome, true)
  }

  private func makeChrome(for key: PaneKey, content: any PaneContent) -> PaneChrome {
    let chrome = PaneChrome(frame: .zero, content: content)
    content.apply(windowIsVisible: windowIsVisible)
    content.apply(windowIsKey: windowIsKey)
    chrome.attach(paneID: key.pane)
    let menu: @MainActor () -> NSMenu? = { [weak self, weak chrome] in
      self?.menu?(key, chrome?.side(nearest: NSApp.currentEvent) ?? .right)
    }
    content.onMenu = menu
    chrome.header.onMenu = menu
    chrome.header.onZoomPressed = { [weak chrome] in
      Core.speaking(for: chrome?.shellWindowName ?? "") {
        Core.zoom(daemonID: key.daemon, paneID: key.pane) { taken in
          if !taken { Beep.play() }
        }
      }
    }
    chrome.key = key
    chrome.onPaneDropped = { [weak self, weak chrome] dragged, side in
      let window = chrome?.shellWindowName ?? ""
      Self.drop(dragged, onto: key, side: side, in: window) { [weak self] why in
        if let why { self?.refused?(PaneRefusal.move, why) }
      }
    }
    return chrome
  }

  func takeCanvas(_ key: PaneKey) -> CanvasView? {
    guard let chrome = held[key]?.chrome, let canvas = chrome.canvas else { return nil }
    held.removeValue(forKey: key)
    canvas.removeFromSuperview()
    chrome.removeFromSuperview()
    return canvas
  }

  func park(_ canvas: CanvasView) {
    let key = canvas.pane
    let chrome = makeChrome(for: key, content: canvas)
    held[key] = Held(
      chrome: chrome, linkSocketPath: nil, daemonSocket: nil, bridgeRestarts: 0)
    alive?.insert(key)
    parking.addSubview(chrome)
  }

  /// Asks the core to put a dropped pane beside `onto`, as the window the drop landed in.
  ///
  /// Named for that window rather than left to the one in front: a pane dragged from another
  /// window leaves that window in front, and the refusal, if any, belongs where the drop was.
  static func drop(
    _ dragged: PaneKey, onto: PaneKey, side: DropSide, in window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    let emptied = EmptiedWindow.byMoving(dragged, to: window)
    Core.speaking(for: window) {
      Core.arrange(pane: dragged, onto: onto, side: side) { why in
        if why == nil { emptied?.finish() }
        then(why)
      }
    }
  }

  /// Starts the bridge for a pane that has just been given a chrome and laid out.
  public func start(on machine: WindowContents.Machine?, chrome: PaneChrome, leaf: PaneTree.Leaf) {
    guard let terminal = chrome.terminal else { return }
    startPane(machine, terminal, leaf)
  }

  /// Takes back every chrome no region is showing, and keeps it alive off screen.
  ///
  /// In one pass over the whole window rather than per region, and it has to be: a pane that
  /// moved from one region to another is claimed by the second and given up by the first, and
  /// a region that parked its own departures as it applied would take back a chrome the region
  /// beside it had already adopted - whenever the two applied in that order.
  ///
  /// A pane the last roster left out is let go as soon as it is parked, rather than waiting for
  /// the next roster. A window that skips a stale view applies that view's roster while the pane
  /// is still on screen, and the roster after it may be a long time coming.
  public func park(everythingBut onScreen: Set<PaneKey>) {
    for (key, entry) in held where !onScreen.contains(key) {
      guard entry.chrome.superview !== parking else { continue }
      parking.addSubview(entry.chrome)
      entry.chrome.content.apply(parked: true)
    }
    if let alive { release(everythingBut: alive) }
  }

  func apply(_ roster: Roster) {
    let panes =
      roster.panes
      + roster.hiddenPanes.filter {
        $0.canvas != nil || $0.conversationBody != nil
      }
    release(everythingBut: Set(panes.map(\.key)))
    for pane in panes {
      if let info = pane.canvas, let canvas = chrome(for: pane.key)?.content as? CanvasView {
        canvas.apply(canvas: info)
      }
    }
  }

  /// Lets go of every parked pane the window no longer holds.
  ///
  /// Driven by the roster, which is the one message naming every pane on every attached
  /// daemon whether or not a region is showing it. A pane that closed while its tab was off
  /// screen leaves this way; without it, a window that visits fifteen tabs holds fifteen
  /// tabs' worth of bridges until it quits.
  ///
  /// Only parked panes, never one a region is showing, so a pane on screen survives a roster
  /// that does not name it. A parked pane has no such cover: a roster naming nothing releases
  /// every one of them. That is safe only because a roster cannot arrive empty while a daemon
  /// holds panes - a mirror is seeded from its snapshot before its backend is registered, and
  /// nothing empties one afterwards except the next snapshot. If that stops being true, this
  /// is where a window loses every off-screen bridge to a daemon that was only reconnecting.
  public func release(everythingBut alive: Set<PaneKey>) {
    self.alive = alive
    for (key, entry) in held
    where !alive.contains(key) && entry.chrome.superview === parking {
      release(key, checkCanvasPlacement: true)
    }
  }

  /// Drops every pane's chrome, on screen or parked, when the window holding them closes.
  public func releaseAll() {
    for key in Array(held.keys) {
      release(key, checkCanvasPlacement: true)
    }
  }

  /// How many panes have content, including parked panes.
  public var count: Int { held.count }

  /// Which panes are parked, for a test to say what is being held off screen.
  public var parked: Set<PaneKey> {
    Set(held.filter { $0.value.chrome.superview === parking }.keys)
  }

  private func release(_ key: PaneKey, checkCanvasPlacement: Bool = false) {
    guard let chrome = held[key]?.chrome else { return }
    if checkCanvasPlacement, chrome.canvas != nil, keepCanvas?(key) == true { return }
    held.removeValue(forKey: key)
    chrome.removeFromSuperview()
    chrome.content.tearDown()
  }
}
