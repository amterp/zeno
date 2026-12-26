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
  private var dividerPaths: [[Bool]] = []
  private var tiles: [PaneKey: PaneClipView] = [:]
  /// One per pane drawn unreachable, by pane, so a placeholder that stays is not rebuilt.
  private var placeholders: [PaneKey: PlaceholderView] = [:]
  private var tree: PaneTree?
  var windowControlArea: CGRect = .zero {
    didSet { if windowControlArea != oldValue { needsLayout = true } }
  }
  private(set) var topFloat: FloatingPane?
  private(set) var lastMinimizedFloat: FloatingPane?
  /// The tab's own floats, which leave the screen with it.
  private let floatingLayer = FloatingLayer()
  /// The panes floating over the window whichever tab it shows, in front of the tab's own.
  private let windowFloatingLayer = FloatingLayer()
  var onFloatingBounds:
    ((PaneKey, String, CGRect, @escaping @MainActor @Sendable (String?) -> Void) -> Void)?
  var onWindowFloatBounds:
    ((PaneKey, CGRect, @escaping @MainActor @Sendable (String?) -> Void) -> Void)?

  /// What a placeholder's refused Remove from Tab shows the person.
  public var refused: ContextMenus.Refused = { _, _ in }
  private var tab: String?
  private var zoomedPaneIDs: Set<String> = []
  private var layoutBounds: CGRect?
  private var paneAction: (id: UUID, action: PaneAnimationAction)?
  private var animation: TabAnimation?
  private var animationLink: CADisplayLink?
  private var draggingDivider = false
  private var lastDividerDragTab: String?
  var animationTimeSeconds: () -> TimeInterval = CACurrentMediaTime
  var reduceMotion: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }
  var animationSettings = PaneAnimationSettings() {
    didSet { respectReduceMotion() }
  }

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
    for layer in [floatingLayer, windowFloatingLayer] {
      layer.area = self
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
    fatalError("zeno builds its views in code")
  }

  /// Top-left origin, so that "the first child is the upper one" is what the arithmetic says.
  /// A tab laid out bottom-up would have to invert every row split on the way out, which is
  /// one inversion away from a window that renders every stack upside down.
  public override var isFlipped: Bool { true }

  public override func viewWillMove(toWindow newWindow: NSWindow?) {
    if newWindow == nil { finishAnimation() }
    super.viewWillMove(toWindow: newWindow)
  }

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

  /// The part of the window each floating pane over `key` covers: every float over a tile, and
  /// the floats in front of a float.
  func panes(over key: PaneKey) -> [NSView] {
    let order = floats.map(\.key)
    let above = order.firstIndex(of: key).map { order[($0 + 1)...] } ?? order[...]
    return above.compactMap { tiles[$0] }
      .filter { !$0.isHiddenOrHasHiddenAncestor }
  }

  /// Called after every layout and every frame of a pane animation, when what is drawn where
  /// may have moved.
  var onGeometryChanged: (() -> Void)?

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
    apply(contents, parkDepartures: { _ in })
  }

  /// `parkDepartures` parks what the view stops showing, except the panes it is handed: those a
  /// zoom is still sliding over, which are parked here once it is done.
  func apply(_ contents: WindowContents, parkDepartures: (Set<PaneKey>) -> Void) {
    let sameTab = contents.tab == tab
    let nextTree = contents.tree ?? (sameTab && contents.floating.isEmpty ? tree : nil)
    let prepared = prepareAnimation(for: contents, tree: nextTree, sameTab: sameTab)
    if let prepared {
      animation = prepared
    } else if animation != nil,
      !sameTab || zoomedPaneIDs != contents.zoomedPaneIDs
        || paneFrames(tree, floats) != paneFrames(nextTree, contents.shownFloats)
        || tree?.frames(in: bounds).dividers != nextTree?.frames(in: bounds).dividers
    {
      finishAnimation()
    }
    parkDepartures(animation?.lingering ?? [])
    tab = contents.tab
    zoomedPaneIDs = contents.zoomedPaneIDs
    topFloat = contents.windowFloating.last ?? contents.floating.last
    lastMinimizedFloat =
      contents.windowFloating.last(where: \.minimized)
      ?? contents.floating.last(where: \.minimized)
    if !sameTab {
      floatingLayer.cancelDrag()
      paneAction = nil
      draggingDivider = false
    }
    let overWindow = contents.windowFloating.filter { !$0.minimized }
    let described = contents.tree != nil || !contents.floating.isEmpty
    guard described || !overWindow.isEmpty || !windowFloatingLayer.floats.isEmpty else {
      if !sameTab {
        self.tree = nil
        floatingLayer.show([])
        showing = []
        takePlaceholders([], layers: [:])
        keepTiles([])
        needsLayout = true
        layoutSubtreeIfNeeded()
      }
      startAnimation()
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
    let lingering = animation?.lingering ?? []
    keepTiles(Set(showing).union(placeholders.keys).union(lingering))
    for (key, tile) in tiles { tile.ignoresClicks = lingering.contains(key) }
    restack()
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
    startAnimation()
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
      taken.chrome.header.zoomed = zoomed && !floating
      taken.chrome.header.allowsZoomSelection = !floating && !zoomed
      let parent = tile(for: leaf.key)
      parent.castsShadow = floating
      let moved = taken.chrome.superview !== parent
      if moved {
        parent.addSubview(taken.chrome)
      }
      if moved || taken.chrome.isFloating != floating {
        taken.chrome.isFloating = floating
        if floating { taken.chrome.header.isTopRow = false }
        if floating {
          taken.chrome.header.onFloatingDrag = { [weak self] event, phase in
            self?.trackFloat(leaf.key, event: event, phase: phase, edges: [])
          }
          taken.chrome.onFloatingResize = { [weak self] event, phase, edges in
            self?.trackFloat(leaf.key, event: event, phase: phase, edges: edges)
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

  /// Looks the layer up each time, since a float can pass between the tab and the window.
  private func trackFloat(
    _ pane: PaneKey, event: NSEvent, phase: FloatingDragPhase, edges: FloatEdges
  ) {
    if phase == .start { finishAnimation() }
    let layer = [windowFloatingLayer, floatingLayer].first { layer in
      layer.floats.contains { $0.key == pane }
    }
    layer?.track(pane: pane, event: event, phase: phase, edges: edges)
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
    for placeholder in wanted {
      let view = placeholders[placeholder.key] ?? PlaceholderView(placeholder)
      if placeholders[placeholder.key] == nil {
        view.refused = { [weak self] heading, reason in self?.refused(heading, reason) }
        placeholders[placeholder.key] = view
      }
      view.show(placeholder)
      let parent = tile(for: placeholder.key)
      parent.castsShadow = layers[placeholder.key] != nil
      if view.superview !== parent {
        parent.addSubview(view, positioned: .below, relativeTo: nil)
      }
    }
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
    for key in animation?.lingering ?? [] { surfaces.chrome(for: key)?.apply(focused: false) }
    guard let keyboard, let chrome = chrome(for: keyboard), let window else { return }
    chrome.takeKeyboard(in: window)
  }

  public override func layout() {
    super.layout()
    defer { onGeometryChanged?() }
    if layoutBounds != bounds {
      finishAnimation()
      layoutBounds = bounds
    }
    empty?.frame = bounds
    for layer in [floatingLayer, windowFloatingLayer] {
      for float in layer.floats {
        let frame = layer.frame(of: float, in: bounds)
        if let chrome = chrome(for: float.key) {
          place(chrome, key: float.key, in: frame)
          chrome.windowControlArea = controlArea(in: frame)
        } else if let placeholder = placeholders[float.key] {
          place(placeholder, key: float.key, in: frame)
        }
      }
    }
    guard let tree, let tab else {
      while let divider = dividers.popLast() { divider.removeFromSuperview() }
      dividerPaths = []
      draggingDivider = false
      return
    }
    let frames = tree.frames(in: bounds)
    dividerPaths = frames.dividers.map(\.path)

    while dividers.count < frames.dividers.count {
      let divider = DividerView(frame: .zero)
      addSubview(divider)
      divider.onDragState = { [weak self] active in self?.dividerDrag(active) }
      dividers.append(divider)
    }
    restack()
    while dividers.count > frames.dividers.count {
      dividers.removeLast().removeFromSuperview()
    }

    // Placed in the tree's reading order, which is the order of its leaves.
    for (placement, key) in zip(frames.panes, tree.leaves.map(\.key)) {
      guard let chrome = chrome(for: key) else { continue }
      place(chrome, key: key, in: placement.frame)
      chrome.header.isTopRow = placement.frame.minY <= bounds.minY + 0.5
      chrome.windowControlArea = controlArea(in: placement.frame)
    }
    for (placement, key) in zip(frames.placeholders, tree.placeholders.map(\.key)) {
      if let placeholder = placeholders[key] { place(placeholder, key: key, in: placement.frame) }
    }
    for (divider, placement) in zip(dividers, frames.dividers) {
      // Rebound every pass rather than once at pooling, because what a divider is named by is a
      // property of where it landed this time - the pool holds views and nothing else.
      let path = placement.path
      divider.onDrag = { [weak self] ratio in
        guard let self else { return }
        lastDividerDragTab = tab
        dividerPositions.send(tab: tab, path: path, ratio: ratio)
      }
      divider.axis = placement.axis
      divider.area = placement.area
      if animation?.dividers[path] == nil { divider.frame = placement.frame }
      // Cursor rectangles are cached against the frame they were set from, so a divider that
      // moved shows the wrong resize cursor - or none - until this is asked for.
      window?.invalidateCursorRects(for: divider)
    }
  }

  /// The window's own buttons, as a pane placed at `frame` sees them.
  private func controlArea(in frame: CGRect) -> CGRect {
    windowControlArea.isEmpty
      ? .zero : windowControlArea.offsetBy(dx: -frame.minX, dy: -frame.minY)
  }

  /// Puts everything drawn here in order, from the back. Reordered in place rather than taken out
  /// and put back, which would cost a pane the keyboard and its half-typed text.
  private func restack() {
    let floating = floats.map(\.key)
    let floatingKeys = Set(floating)
    let departures = animation?.departures ?? []
    func departing(_ place: PaneDeparture.Place) -> [NSView] {
      departures.filter { $0.place == place }.flatMap {
        [$0.view.shadowView, $0.view].compactMap(\.self)
      }
    }
    let lingering = animation?.lingering ?? []
    let raised = (animation?.raised ?? []).filter { !floatingKeys.contains($0) }
    let resting = subviews.filter { view in
      tiles.contains {
        $0.value === view && !floatingKeys.contains($0.key) && !raised.contains($0.key)
          && !lingering.contains($0.key)
      }
    }
    var order: [NSView] = empty.map { [$0] } ?? []
    order += departing(.underTiles)
    order += lingering.compactMap { tiles[$0] }
    order += resting
    order += dividers
    order += raised.compactMap { tiles[$0] }
    order += departing(.overTiles)
    for key in floating {
      order += departing(.behindFloat(key))
      guard let tile = tiles[key] else { continue }
      if let shadow = tile.shadowView { order.append(shadow) }
      order.append(tile)
    }
    // One whose float in front has since gone too is in front of everything left.
    let gone = departures.compactMap { departure -> PaneKey? in
      guard case .behindFloat(let key) = departure.place, !floatingKeys.contains(key) else {
        return nil
      }
      return key
    }
    for key in Set(gone) { order += departing(.behindFloat(key)) }
    order += departing(.front)
    let placed = Set(order.map(ObjectIdentifier.init))
    order.insert(
      contentsOf: subviews.filter { view in
        !placed.contains(ObjectIdentifier(view)) && !(view is PaneShadowView)
      }, at: empty == nil ? 0 : 1)
    if !subviews.elementsEqual(order, by: { $0 === $1 }) { subviews = order }
  }

  private func tile(for key: PaneKey) -> PaneClipView {
    if let tile = tiles[key] { return tile }
    let tile = PaneClipView(frame: .zero)
    addSubview(tile)
    tiles[key] = tile
    return tile
  }

  private func keepTiles(_ keys: Set<PaneKey>) {
    for (key, tile) in tiles where !keys.contains(key) {
      tile.castsShadow = false
      tile.removeFromSuperview()
      tiles[key] = nil
    }
  }

  private func place(_ view: NSView, key: PaneKey, in frame: CGRect) {
    if view.frame.size != frame.size, animation?.resizedAtEnd.contains(key) != true {
      view.setFrameSize(frame.size)
      view.needsLayout = true
    }
    if animation?.panes[key] == nil {
      tiles[key]?.show(PaneAnimationFrame(rect: frame))
    }
  }

  private func tileFrames(_ tree: PaneTree?) -> [PaneKey: CGRect] {
    guard let tree else { return [:] }
    let frames = tree.frames(in: bounds)
    return Dictionary(
      uniqueKeysWithValues: zip(
        tree.leaves.map(\.key) + tree.placeholders.map(\.key),
        (frames.panes + frames.placeholders).map(\.frame)))
  }

  private func paneFrames(_ tree: PaneTree?, _ floats: [FloatingPane]) -> [PaneKey: CGRect] {
    tileFrames(tree).merging(
      floats.map { ($0.key, $0.frame(in: bounds)) }, uniquingKeysWith: { _, float in float })
  }
}

extension TabView {
  func beginPaneAnimation(_ action: PaneAnimationAction, id: UUID) {
    paneAction = (id, action)
  }

  func endPaneAnimation(id: UUID) {
    if paneAction?.id == id { paneAction = nil }
  }

  func dividerDrag(_ active: Bool) {
    draggingDivider = active
    if active { finishAnimation() }
  }

  func respectReduceMotion() {
    if animationSettings.timing(reduceMotion: reduceMotion()) == nil { finishAnimation() }
  }

  private func prepareAnimation(
    for contents: WindowContents, tree nextTree: PaneTree?, sameTab: Bool
  ) -> TabAnimation? {
    guard var action = paneAction?.action, layoutBounds == bounds, !bounds.isEmpty,
      let timing = animationSettings.timing(reduceMotion: reduceMotion())
    else { return nil }
    let oldFrames = paneFrames(tree, floats)
    let newFrames = paneFrames(nextTree, contents.shownFloats)
    let zoomChanged = zoomedPaneIDs != contents.zoomedPaneIDs
    var movedPane: PaneKey?
    if case .rearrange(let moved, let side) = action {
      guard sameTab, !draggingDivider,
        lastDividerDragTab != tab || !dividerPositions.hasPendingRequests
      else { return nil }
      movedPane = moved
      if let moved, let side, oldFrames[moved] == nil, newFrames[moved] != nil {
        action = .split(side)
      }
    } else if zoomChanged {
      return nil
    }
    let closingFloat: PaneKey? =
      if case .close(let key) = action, sameTab, floats.contains(where: { $0.key == key }),
        !(contents.floating + contents.windowFloating).contains(where: { $0.key == key }),
        !tileFrames(nextTree).keys.contains(key)
      {
        key
      } else {
        nil
      }
    let edit: PaneLayoutEdit?
    if let key = closingFloat {
      edit = PaneLayoutEdit(closingFloat: key)
    } else if sameTab || (contents.tab == nil && nextTree == nil) {
      edit = PaneLayoutEdit(action: action, old: tree, new: nextTree, in: bounds)
    } else {
      edit = nil
    }
    guard let edit else { return nil }

    let style = timing.style
    let oldTiles = tileFrames(tree)
    let newTiles = tileFrames(nextTree)
    let oldDividers = tree?.frames(in: bounds).dividers ?? []
    let newDividers = nextTree?.frames(in: bounds).dividers ?? []
    let currentDividers = Dictionary(
      uniqueKeysWithValues: zip(oldDividers.map(\.path), dividers.map(\.frame)))
    let startedSeconds = animationTimeSeconds()
    var panes: [PaneKey: PaneTrack] = [:]
    var dividerTracks: [[Bool]: PaneTrack] = [:]
    var departures = animation?.departures ?? []

    var raised: [PaneKey] = []
    var lingering: Set<PaneKey> = []
    var resizedAtEnd: Set<PaneKey> = []

    for (key, destination) in newFrames
    where oldFrames[key] != destination || animation?.panes[key] != nil {
      let to = PaneAnimationFrame(rect: destination)
      if let tile = tiles[key], style == .push || tile.alphaValue < 1 {
        let from = tile.drawn
        if from != to { panes[key] = PaneTrack(from: from, to: to, scale: style == .bloom) }
      }
    }
    if style == .push {
      for divider in newDividers {
        if let path = edit.previousDividerPath(for: divider.path),
          let from = currentDividers[path], from != divider.frame
        {
          dividerTracks[divider.path] = PaneTrack(from: from, to: divider.frame)
        }
      }
    }

    switch edit.change {
    case .split(let key, let beside, let side, let path):
      guard let to = newTiles[key] else { return nil }
      let original = tiles[beside]?.frame ?? to
      let from =
        style == .push
        ? PaneAnimationFrame(
          rect: side.collapsed(in: original), contentOrigin: side.drawerOffset(for: to.size))
        : .bloom(in: to, anchor: side.dividerAnchor)
      panes[key] = PaneTrack(from: from, to: PaneAnimationFrame(rect: to), scale: style == .bloom)
      if style == .push, let divider = newDividers.first(where: { $0.path == path }) {
        dividerTracks[path] = PaneTrack(
          from: side.collapsed(in: original, keeping: divider.frame.size), to: divider.frame)
      }

    case .close(let key, let side, let parent):
      if let pane: NSView = chrome(for: key) ?? placeholders[key] {
        let tile = tiles[key]
        let from = tile?.drawn ?? PaneAnimationFrame(rect: pane.frame)
        let original = oldTiles[key] ?? tile?.frame ?? pane.frame
        let picture = DepartingPaneView(snapshotOf: pane)
        picture.castsShadow = closingFloat != nil
        let drawer = side ?? .left
        let to =
          style == .push
          ? PaneAnimationFrame(
            rect: drawer.collapsed(in: original),
            contentOrigin: drawer.drawerOffset(for: original.size))
          : .bloom(in: original, anchor: side?.dividerAnchor ?? CGPoint(x: 0.5, y: 0.5))
        departures.append(
          PaneDeparture(
            view: picture,
            track: PaneTrack(from: from, to: to, scale: style == .bloom),
            timing: timing, startedSeconds: startedSeconds,
            contentSize: pane.bounds.size,
            place: closingFloat == nil
              ? .overTiles
              : floats.drop(while: { $0.key != key }).dropFirst().first
                .map { .behindFloat($0.key) } ?? .front))
      }
      if style == .push, let parent, let side, let former = currentDividers[parent],
        let original = oldTiles[key],
        let index = oldDividers.firstIndex(where: { $0.path == parent }),
        dividers.indices.contains(index)
      {
        let view = DepartingPaneView(snapshotOf: dividers[index])
        let track = PaneTrack(from: former, to: side.collapsed(in: original, keeping: former.size))
        departures.append(
          PaneDeparture(
            view: view, track: track, timing: timing, startedSeconds: startedSeconds,
            contentSize: former.size))
      }

    case .rearrange(let sameSplits):
      let covered = Set(oldTiles.keys).union(animation?.lingering ?? [])
        .subtracting(newFrames.keys)
      if zoomChanged, !contents.zoomedPaneIDs.isEmpty {
        lingering = covered
        departures += dividers.map { divider in
          PaneDeparture(
            view: DepartingPaneView(snapshotOf: divider),
            track: PaneTrack(from: divider.frame, to: divider.frame),
            timing: timing, startedSeconds: startedSeconds, contentSize: divider.frame.size,
            place: .underTiles)
        }
      }
      let shrinking =
        zoomChanged
        ? newTiles.filter { key, frame in
          guard let size = tiles[key]?.subviews.first?.frame.size else { return false }
          return size != frame.size && size.width >= frame.width && size.height >= frame.height
        } : [:]
      let opening = contents.shownFloats.map(\.key).filter {
        oldFrames[$0] == nil && tiles[$0] == nil
      }
      switch style {
      case .push:
        for key in opening {
          guard let to = newFrames[key] else { continue }
          panes[key] = PaneTrack(
            from: PaneAnimationFrame(
              rect: DropSide.left.collapsed(in: to),
              contentOrigin: DropSide.left.drawerOffset(for: to.size)),
            to: PaneAnimationFrame(rect: to))
        }
        resizedAtEnd = Set(shrinking.keys)
        if zoomChanged || !sameSplits {
          // A zoom can be asked for from a pane it hides, which is lingering already.
          let front = movedPane.flatMap { newFrames[$0] == nil ? nil : $0 }
          raised = panes.keys.filter { $0 != front } + [front].compactMap(\.self)
        }

      case .bloom, .instant:
        for key in shrinking.keys {
          guard let tile = tiles[key], let pane = tile.subviews.first else { continue }
          departures.append(
            PaneDeparture(
              view: DepartingPaneView(snapshotOf: pane),
              track: PaneTrack(
                from: tile.drawn, to: .bloom(in: oldTiles[key] ?? tile.frame), scale: true),
              timing: timing, startedSeconds: startedSeconds, contentSize: pane.bounds.size))
        }
        let arriving =
          zoomChanged
          ? newTiles.keys.filter { shrinking.isEmpty && oldTiles[$0] != newTiles[$0] }
          : opening + (movedPane.map { [$0] } ?? [])
        for key in arriving {
          guard let to = newFrames[key], oldFrames[key] != to else { continue }
          panes[key] = PaneTrack(
            from: .bloom(in: to), to: PaneAnimationFrame(rect: to), scale: true)
          raised.append(key)
        }
      }
    }
    guard !panes.isEmpty || !dividerTracks.isEmpty || !departures.isEmpty else { return nil }
    return TabAnimation(
      timing: timing, startedSeconds: startedSeconds, panes: panes,
      dividers: dividerTracks, departures: departures,
      raised: raised, lingering: lingering, resizedAtEnd: resizedAtEnd,
      paneBackground: ChromePalette.current(for: effectiveAppearance).pane.background.color.cgColor)
  }

  /// Draws what `apply` prepared from its first frame, once the new layout is in place.
  private func startAnimation() {
    guard let animation, animation.drawnAtSeconds == nil else { return }
    restack()
    drawAnimation(progress: 0, at: animation.startedSeconds)
    if animationLink == nil, window != nil {
      let clock = PaneAnimationClock(tab: self)
      let link = displayLink(target: clock, selector: #selector(PaneAnimationClock.tick(_:)))
      animationLink = link
      link.add(to: .main, forMode: .common)
    }
  }

  func animate(at timeSeconds: TimeInterval) {
    guard let animation else { return }
    let progress = animation.timing.progress(at: timeSeconds - animation.startedSeconds)
    if progress == 1 || reduceMotion() {
      finishAnimation()
    } else {
      drawAnimation(progress: progress, at: timeSeconds)
    }
  }

  func finishAnimation() {
    if let animation {
      let animatedKeys = Array(animation.panes.keys)
      drawAnimation(progress: 1, at: .infinity)
      self.animation = nil
      if !animation.lingering.isEmpty {
        surfaces.park(everythingBut: Set(showing))
        keepTiles(Set(showing).union(placeholders.keys))
      }
      needsLayout = true
      for key in animatedKeys { chrome(for: key)?.needsLayout = true }
    }
    animationLink?.invalidate()
    animationLink = nil
  }

  private func drawAnimation(progress: CGFloat, at timeSeconds: TimeInterval) {
    guard var animation else { return }
    animation.drawnAtSeconds = timeSeconds
    defer { onGeometryChanged?() }
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    for (key, track) in animation.panes {
      let image = track.frame(at: progress)
      let final = track.to.rect
      let exposesBackground =
        !track.scale
        && (image.rect.width > final.width || image.rect.height > final.height)
      tiles[key]?.show(
        image, scaledFrom: track.scale ? final.size : nil,
        background: exposesBackground ? animation.paneBackground : nil)
    }
    for (divider, path) in zip(dividers, dividerPaths) {
      guard let track = animation.dividers[path] else { continue }
      divider.frame = track.frame(at: progress).rect
      window?.invalidateCursorRects(for: divider)
    }
    animation.departures.removeAll { departure in
      let progress = departure.timing.progress(at: timeSeconds - departure.startedSeconds)
      guard progress < 1 else {
        departure.view.castsShadow = false
        departure.view.removeFromSuperview()
        return true
      }
      departure.view.show(
        departure.track.frame(at: progress),
        scaledFrom: departure.track.scale ? departure.contentSize : nil)
      return false
    }
    self.animation = animation
    CATransaction.commit()
  }
}

private struct PaneTrack {
  let from: PaneAnimationFrame
  let to: PaneAnimationFrame
  var scale = false

  init(from: PaneAnimationFrame, to: PaneAnimationFrame, scale: Bool = false) {
    self.from = from
    self.to = to
    self.scale = scale
  }

  init(from: CGRect, to: CGRect) {
    self.init(from: PaneAnimationFrame(rect: from), to: PaneAnimationFrame(rect: to))
  }

  func frame(at progress: CGFloat) -> PaneAnimationFrame {
    from.interpolate(to: to, progress: progress)
  }
}

@MainActor
private struct PaneDeparture {
  let view: DepartingPaneView
  let track: PaneTrack
  let timing: PaneAnimationTiming
  let startedSeconds: TimeInterval
  let contentSize: CGSize
  var place = Place.overTiles

  enum Place: Equatable {
    case underTiles
    case overTiles
    case behindFloat(PaneKey)
    case front
  }
}

private struct TabAnimation {
  let timing: PaneAnimationTiming
  let startedSeconds: TimeInterval
  let panes: [PaneKey: PaneTrack]
  let dividers: [[Bool]: PaneTrack]
  var departures: [PaneDeparture]
  /// The tiles drawn over the others and the dividers, the last of them in front.
  let raised: [PaneKey]
  /// The panes a zoom hides, kept where they were until it has covered them.
  let lingering: Set<PaneKey>
  /// The panes that keep their former size inside a shrinking frame, so that the frame closes over
  /// what was on screen and the terminal is still resized once.
  let resizedAtEnd: Set<PaneKey>
  let paneBackground: CGColor
  var drawnAtSeconds: TimeInterval?
}

@MainActor
private final class PaneAnimationClock: NSObject {
  weak var tab: TabView?

  init(tab: TabView) { self.tab = tab }

  @objc func tick(_ link: CADisplayLink) {
    guard let tab else {
      link.invalidate()
      return
    }
    tab.animate(at: link.targetTimestamp)
  }
}
