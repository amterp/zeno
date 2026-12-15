import AppKit

/// The tab on screen: its one tree over every machine it spans, rendered.
///
/// Rebuilt from the whole view every time, and yet it tears nothing down that survives.
/// Those are not in tension - the core publishes the whole arrangement because that is what
/// keeps the shell from holding a picture it has to patch, and this diffs against what it
/// already has because a surface is expensive and a rebuilt surface is a visible flicker.
/// The rule is that identity is the pane: same pane, same surface, whatever moved around it
/// (`architecture.md`, rendering is driven by diffs scoped to what changed).
///
/// Identity is settled when a view arrives; geometry is settled in `layout`. Keeping them
/// apart is what makes a window resize cost arithmetic and no surfaces.
@MainActor
public final class TabView: NSView {
  /// Where the panes come from. Borrowed for as long as this tab shows them and handed back
  /// when it stops, because a surface outlives the tab that was showing it: switching a tab
  /// away and back would otherwise cost a new bridge and, on a devenv, the 440ms its machine
  /// takes to open a session for one.
  private let surfaces: PaneSurfaces
  private var showing: [PaneKey] = []
  private var dividers: [DividerView] = []
  /// One per pane drawn unreachable, by pane, so a placeholder that stays is not rebuilt.
  private var placeholders: [PaneKey: PlaceholderView] = [:]
  private var tree: PaneTree?
  private(set) var topFloat: FloatingPane?
  private(set) var lastMinimizedFloat: FloatingPane?
  /// The tab's own floats, which leave the screen with it.
  private let floatingLayer = FloatingLayer(frame: .zero)
  /// The panes floating over the window whichever tab it shows, in front of the tab's own.
  private let windowFloatingLayer = FloatingLayer(frame: .zero)
  var onFloatingBounds:
    ((PaneKey, String, CGRect, @escaping @MainActor @Sendable (String?) -> Void) -> Void)?
  var onWindowFloatBounds:
    ((PaneKey, CGRect, @escaping @MainActor @Sendable (String?) -> Void) -> Void)?

  /// What a placeholder's refused Remove from Tab shows the person.
  public var refused: ContextMenus.Refused = { _, _ in }
  private var tab: String?

  /// What fills the tab when it has no panes. Behind them rather than beside them, so a pane
  /// drawn over it hides it.
  private var empty: NSView?

  /// Carries divider positions to the core without stalling the drag. One for the tab rather
  /// than one per divider, because a person drags one line at a time and a sender per pooled
  /// view would let two of them be in flight at once.
  ///
  /// Reachable so a test can wait for the round trip it started; the app never looks at it.
  public let dividerPositions = SplitRatioSender()

  public init(frame: NSRect, surfaces: PaneSurfaces) {
    self.surfaces = surfaces
    super.init(frame: frame)
    wantsLayer = true
    addSubview(floatingLayer)
    addSubview(windowFloatingLayer)
    for layer in [floatingLayer, windowFloatingLayer] {
      layer.view = { [weak self] key in self?.chrome(for: key) ?? self?.placeholders[key] }
      layer.refused = { [weak self] heading, reason in self?.refused(heading, reason) }
    }
    floatingLayer.onBounds = { [weak self] pane, bounds, then in
      guard let self, let tab = self.tab, let ask = self.onFloatingBounds else {
        return then(nil)
      }
      ask(pane, tab, bounds, then)
    }
    windowFloatingLayer.onBounds = { [weak self] pane, bounds, then in
      guard let ask = self?.onWindowFloatBounds else { return then(nil) }
      ask(pane, bounds, then)
    }
  }

  required init?(coder: NSCoder) {
    fatalError("muster builds its views in code")
  }

  /// Top-left origin, so that "the first child is the upper one" is what the arithmetic says.
  /// A tab laid out bottom-up would have to invert every row split on the way out, which is
  /// one inversion away from a window that renders every stack upside down.
  public override var isFlipped: Bool { true }

  func attach(empty: NSView) {
    self.empty = empty
    addSubview(empty, positioned: .below, relativeTo: nil)
    needsLayout = true
  }

  /// The panes this tab is showing, in reading order.
  public var panes: [PaneKey] { (tree?.leaves.map(\.key) ?? []) + floats.map(\.key) }

  /// Every float drawn here, from the back: the tab's own, then the window's over them.
  private var floats: [FloatingPane] { floatingLayer.floats + windowFloatingLayer.floats }

  /// The panes with a surface here right now, which is not always the same list. A tree that
  /// named a pane the daemon had not described yet gets no chrome until it does.
  public var onScreen: Set<PaneKey> { Set(showing) }

  /// The panes with a surface here that belong to the tab, so not the ones floating over the
  /// window: what a tab not described yet keeps.
  public var onScreenInTab: Set<PaneKey> {
    Set(showing).subtracting(windowFloatingLayer.floats.map(\.key))
  }

  public func chrome(for key: PaneKey) -> PaneChrome? {
    guard showing.contains(key) else { return nil }
    return surfaces.chrome(for: key)
  }

  /// Renders the tab, keeping every surface the new tree still names.
  ///
  /// A nil tree for the tab already here leaves what is on screen alone. No machine has said
  /// how the tab is arranged yet - a daemon publishes the tree on its own event, which may
  /// follow the panes it names - and tearing surfaces down for a moment that resolves in
  /// milliseconds is a flicker on every split. A nil tree for another tab shows nothing, since
  /// what is here belongs to the tab that went.
  ///
  /// Nothing is let go here. The window parks whatever the view stops showing before this
  /// applies, so a pane that moved is named once.
  public func apply(_ contents: WindowContents) {
    let sameTab = contents.tab == tab
    tab = contents.tab
    topFloat = contents.windowFloating.last ?? contents.floating.last
    lastMinimizedFloat =
      contents.windowFloating.last(where: \.minimized)
      ?? contents.floating.last(where: \.minimized)
    if !sameTab { floatingLayer.cancelDrag() }
    let overWindow = contents.windowFloating.filter { !$0.minimized }
    let described = contents.tree != nil || !contents.floating.isEmpty
    guard described || !overWindow.isEmpty || !windowFloatingLayer.floats.isEmpty else {
      if !sameTab {
        self.tree = nil
        floatingLayer.show([])
        showing = []
        takePlaceholders([], layers: [:])
        needsLayout = true
      }
      return
    }
    // A tab no machine has described keeps its tiles while the window's floats change over it.
    if described || !sameTab {
      tree = contents.tree
      floatingLayer.show(contents.floating.filter { !$0.minimized })
    }
    windowFloatingLayer.show(overWindow)
    var layers: [PaneKey: FloatingLayer] = [:]
    for float in floatingLayer.floats { layers[float.key] = floatingLayer }
    for float in windowFloatingLayer.floats { layers[float.key] = windowFloatingLayer }
    takePlaceholders(
      (tree?.placeholders ?? []) + floats.flatMap { $0.leaf.placeholders }, layers: layers)
    let fresh = takePanes(
      (tree?.leaves ?? []) + floats.flatMap { $0.leaf.leaves }, machines: contents.machines,
      layers: layers, zoomed: contents.zoomedCount > 0)
    floatingLayer.restack()
    windowFloatingLayer.restack()
    // Laid out before the surfaces are made, so each one is handed a view that already has
    // the size it will keep.
    needsLayout = true
    layoutSubtreeIfNeeded()
    for leaf in fresh {
      guard let chrome = chrome(for: leaf.key) else { continue }
      surfaces.start(on: contents.machines[leaf.daemon], chrome: chrome, leaf: leaf)
    }
    // A view that did not describe the tab names no keyboard on a tile, which is not the same
    // as the keyboard having left it.
    if described || contents.keyboard != nil { apply(keyboard: contents.keyboard) }
  }

  /// Puts the tab's panes in it, and says which of them still need a surface.
  ///
  /// A pane already here is left where it is: `addSubview` on a view that has this superview
  /// already still reorders it, and a surface reordered every publish is a flicker on every
  /// agent transition.
  private func takePanes(
    _ leaves: [PaneTree.Leaf], machines: [String: WindowContents.Machine],
    layers: [PaneKey: FloatingLayer], zoomed: Bool
  ) -> [PaneTree.Leaf] {
    var fresh: [PaneTree.Leaf] = []
    showing = leaves.map(\.key)
    for leaf in leaves {
      let daemon = leaf.daemon
      let taken = surfaces.borrow(
        daemonID: daemon, daemonSocket: machines[daemon]?.socket, leaf: leaf,
        focus: { paneID in Core.focus(shownPane: paneID, daemonID: daemon) },
        pointer: { paneID, pointer in Core.pointer(daemonID: daemon, paneID: paneID, pointer) })
      taken.chrome.header.zoomSelected = leaf.zoomSelected
      let layer = layers[leaf.key]
      let floating = layer != nil
      taken.chrome.header.allowsZoomSelection = !floating && !zoomed
      let parent: NSView = layer ?? self
      let moved = taken.chrome.superview !== parent
      if moved {
        taken.chrome.frame = bounds
        if let layer {
          layer.addSubview(taken.chrome)
        } else {
          addSubview(taken.chrome, positioned: .below, relativeTo: floatingLayer)
        }
      }
      if moved || taken.chrome.isFloating != floating {
        taken.chrome.isFloating = floating
        if let layer {
          taken.chrome.header.onFloatingDrag = { [weak layer] event, phase in
            layer?.track(pane: leaf.key, event: event, phase: phase, edges: [])
          }
          taken.chrome.onFloatingResize = { [weak layer] event, phase, edges in
            layer?.track(pane: leaf.key, event: event, phase: phase, edges: edges)
          }
        } else {
          taken.chrome.header.onFloatingDrag = nil
          taken.chrome.onFloatingResize = nil
        }
      }
      if taken.isNew { fresh.append(leaf) }
    }
    return fresh
  }

  /// Keeps a placeholder for each pane drawn unreachable, and lets go of the rest: one whose
  /// machine answered is a pane now, with a surface where it stood.
  private func takePlaceholders(
    _ wanted: [PaneTree.Placeholder], layers: [PaneKey: FloatingLayer]
  ) {
    let keys = Set(wanted.map(\.key))
    for (key, view) in placeholders where !keys.contains(key) {
      view.removeFromSuperview()
      placeholders[key] = nil
    }
    var added = false
    for placeholder in wanted {
      let view = placeholders[placeholder.key] ?? PlaceholderView(placeholder)
      if placeholders[placeholder.key] == nil {
        view.refused = { [weak self] heading, reason in self?.refused(heading, reason) }
        placeholders[placeholder.key] = view
        added = true
      }
      view.show(placeholder)
      let parent: NSView = layers[placeholder.key] ?? self
      if view.superview !== parent {
        parent.addSubview(view, positioned: .below, relativeTo: nil)
      }
    }
    // Behind the placeholders as it is behind the panes, so a placeholder drawn over it hides it.
    if added, let empty { addSubview(empty, positioned: .below, relativeTo: nil) }
  }

  /// Points the keyboard at a pane, and says so on screen.
  ///
  /// The responder move is what makes libghostty draw a live cursor in one pane and a hollow
  /// one in the rest, which is the platform's own answer to "which of these am I typing
  /// into". It follows the core's view rather than leading it: AppKit's own focus is a
  /// consequence here, never the source.
  private func apply(keyboard: PaneKey?) {
    for key in showing {
      chrome(for: key)?.apply(focused: key == keyboard)
    }
    guard let keyboard, let chrome = chrome(for: keyboard), let window, !chrome.overlayHasFocus
    else { return }
    chrome.content.focus(in: window)
  }

  public override func layout() {
    super.layout()
    empty?.frame = bounds
    for layer in [floatingLayer, windowFloatingLayer] {
      layer.frame = bounds
      layer.place()
    }
    guard let tree, let tab else {
      while let divider = dividers.popLast() { divider.removeFromSuperview() }
      return
    }
    let frames = tree.frames(in: bounds)

    while dividers.count < frames.dividers.count {
      let divider = DividerView(frame: .zero)
      addSubview(divider, positioned: .below, relativeTo: floatingLayer)
      dividers.append(divider)
    }
    while dividers.count > frames.dividers.count {
      dividers.removeLast().removeFromSuperview()
    }

    // Placed in the tree's reading order, which is the order of its leaves.
    for (placement, key) in zip(frames.panes, tree.leaves.map(\.key)) {
      guard let chrome = chrome(for: key) else { continue }
      chrome.frame = placement.frame
      chrome.needsLayout = true
    }
    for (placement, key) in zip(frames.placeholders, tree.placeholders.map(\.key)) {
      placeholders[key]?.frame = placement.frame
    }
    for (divider, placement) in zip(dividers, frames.dividers) {
      // Rebound every pass rather than once at pooling, because what a divider is named by is a
      // property of where it landed this time - the pool holds views and nothing else.
      let path = placement.path
      divider.onDrag = { [weak self] ratio in
        self?.dividerPositions.send(tab: tab, path: path, ratio: ratio)
      }
      divider.axis = placement.axis
      divider.area = placement.area
      divider.frame = placement.frame
      // Cursor rectangles are cached against the frame they were set from, so a divider that
      // moved shows the wrong resize cursor - or none - until this is asked for.
      window?.invalidateCursorRects(for: divider)
    }
  }
}
