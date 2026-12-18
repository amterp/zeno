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
    addSubview(floatingLayer)
    addSubview(windowFloatingLayer)
    for layer in [floatingLayer, windowFloatingLayer] {
      layer.view = { [weak self] key in self?.chrome(for: key) ?? self?.placeholders[key] }
      layer.refused = { [weak self] heading, reason in self?.refused(heading, reason) }
      layer.onPlaced = { [weak self] in self?.onGeometryChanged?() }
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

  /// The floating panes drawn over `key`: every float over a tile, and the floats in front of a
  /// float.
  func panes(over key: PaneKey) -> [NSView] {
    let order = floats.map(\.key)
    let above = order.firstIndex(of: key).map { order[($0 + 1)...] } ?? order[...]
    return above.compactMap { chrome(for: $0) ?? placeholders[$0] }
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
    apply(contents, parkDepartures: {})
  }

  func apply(_ contents: WindowContents, parkDepartures: () -> Void) {
    let sameTab = contents.tab == tab
    let nextTree = contents.tree ?? (sameTab && contents.floating.isEmpty ? tree : nil)
    let prepared = prepareAnimation(for: contents, tree: nextTree, sameTab: sameTab)
    if prepared != nil {
      animation = nil
    } else if animation != nil,
      !sameTab || zoomedPaneIDs != contents.zoomedPaneIDs
        || tileFrames(tree) != tileFrames(nextTree)
        || tree?.frames(in: bounds).dividers != nextTree?.frames(in: bounds).dividers
    {
      finishAnimation()
    }
    parkDepartures()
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
      if let prepared { startAnimation(prepared) }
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
    keepTiles(Set((tree?.leaves.map(\.key) ?? []) + (tree?.placeholders.map(\.key) ?? [])))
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
    if let prepared { startAnimation(prepared) }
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
      let parent: NSView = layer ?? tile(for: leaf.key)
      let moved = taken.chrome.superview !== parent
      if moved {
        parent.addSubview(taken.chrome)
      }
      if moved || taken.chrome.isFloating != floating {
        taken.chrome.isFloating = floating
        if floating { taken.chrome.header.isTopRow = false }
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
      let parent: NSView = layers[placeholder.key] ?? tile(for: placeholder.key)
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
    defer { onGeometryChanged?() }
    if layoutBounds != bounds {
      finishAnimation()
      layoutBounds = bounds
    }
    empty?.frame = bounds
    for layer in [floatingLayer, windowFloatingLayer] {
      layer.frame = bounds
      layer.windowControlArea = windowControlArea
      layer.place()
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
      addSubview(divider, positioned: .below, relativeTo: floatingLayer)
      divider.onDragState = { [weak self] active in self?.dividerDrag(active) }
      dividers.append(divider)
    }
    while dividers.count > frames.dividers.count {
      dividers.removeLast().removeFromSuperview()
    }

    // Placed in the tree's reading order, which is the order of its leaves.
    for (placement, key) in zip(frames.panes, tree.leaves.map(\.key)) {
      guard let chrome = chrome(for: key) else { continue }
      place(chrome, key: key, in: placement.frame)
      chrome.header.isTopRow = placement.frame.minY <= bounds.minY + 0.5
      chrome.windowControlArea =
        windowControlArea.isEmpty
        ? .zero
        : windowControlArea.offsetBy(dx: -placement.frame.minX, dy: -placement.frame.minY)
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

  private func tile(for key: PaneKey) -> PaneClipView {
    if let tile = tiles[key] { return tile }
    let tile = PaneClipView(frame: .zero)
    let above: NSView = dividers.first.map { $0 as NSView } ?? floatingLayer
    addSubview(tile, positioned: .below, relativeTo: above)
    tiles[key] = tile
    return tile
  }

  private func keepTiles(_ keys: Set<PaneKey>) {
    for (key, tile) in tiles where !keys.contains(key) {
      tile.removeFromSuperview()
      tiles[key] = nil
    }
  }

  private func place(_ view: NSView, key: PaneKey, in frame: CGRect) {
    if view.frame.size != frame.size {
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
    guard let action = paneAction?.action, layoutBounds == bounds,
      zoomedPaneIDs == contents.zoomedPaneIDs, !bounds.isEmpty,
      let timing = animationSettings.timing(reduceMotion: reduceMotion())
    else { return nil }
    if case .resize = action,
      draggingDivider || (lastDividerDragTab == tab && dividerPositions.hasPendingRequests)
    {
      return nil
    }
    let closingFloat: (PaneKey, FloatingLayer)? =
      if case .close(let key) = action, sameTab,
        let former = [floatingLayer, windowFloatingLayer].first(where: {
          $0.floats.contains(where: { $0.key == key })
        }),
        !(contents.floating + contents.windowFloating).contains(where: { $0.key == key }),
        !tileFrames(nextTree).keys.contains(key)
      {
        (key, former)
      } else {
        nil
      }
    let edit: PaneLayoutEdit?
    if let (key, _) = closingFloat {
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
    var departures = animation?.departures.filter { $0.view.superview != nil } ?? []

    for (key, destination) in newTiles {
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
        let original = oldTiles[key] ?? pane.frame
        let drawer = side ?? .left
        let to =
          style == .push
          ? PaneAnimationFrame(
            rect: drawer.collapsed(in: original),
            contentOrigin: drawer.drawerOffset(for: original.size))
          : .bloom(in: original, anchor: side?.dividerAnchor ?? CGPoint(x: 0.5, y: 0.5))
        departures.append(
          PaneDeparture(
            view: DepartingPaneView(snapshotOf: pane),
            track: PaneTrack(from: from, to: to, scale: style == .bloom),
            timing: timing, startedSeconds: startedSeconds,
            contentSize: pane.bounds.size, layer: closingFloat?.1,
            above: closingFloat.flatMap { key, layer in
              layer.floats.drop(while: { $0.key != key }).dropFirst().first?.key
            }))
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

    case .resize:
      break
    }
    guard !panes.isEmpty || !dividerTracks.isEmpty || !departures.isEmpty else { return nil }
    return TabAnimation(
      timing: timing, startedSeconds: startedSeconds, panes: panes,
      dividers: dividerTracks, departures: departures,
      paneBackground: ChromePalette.current(for: effectiveAppearance).pane.background.color.cgColor)
  }

  private func startAnimation(_ prepared: TabAnimation) {
    animation = prepared
    for departure in prepared.departures where departure.view.superview == nil {
      if let layer = departure.layer {
        let upper: NSView? = departure.above.flatMap { chrome(for: $0) ?? placeholders[$0] }
        layer.addSubview(
          departure.view, positioned: upper == nil ? .above : .below, relativeTo: upper)
      } else {
        addSubview(departure.view, positioned: .below, relativeTo: floatingLayer)
      }
    }
    drawAnimation(progress: 0, at: prepared.startedSeconds, prepared)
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
      drawAnimation(progress: progress, at: timeSeconds, animation)
    }
  }

  func finishAnimation() {
    if let animation {
      let animatedKeys = Array(animation.panes.keys)
      drawAnimation(progress: 1, at: .infinity, animation)
      for departure in animation.departures { departure.view.removeFromSuperview() }
      self.animation = nil
      needsLayout = true
      for key in animatedKeys { chrome(for: key)?.needsLayout = true }
    }
    animationLink?.invalidate()
    animationLink = nil
  }

  private func drawAnimation(
    progress: CGFloat, at timeSeconds: TimeInterval, _ animation: TabAnimation
  ) {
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
    for departure in animation.departures {
      let progress = departure.timing.progress(at: timeSeconds - departure.startedSeconds)
      if progress == 1 {
        departure.view.removeFromSuperview()
        continue
      }
      departure.view.show(
        departure.track.frame(at: progress),
        scaledFrom: departure.track.scale ? departure.contentSize : nil)
    }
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
  weak var layer: FloatingLayer?
  var above: PaneKey?
}

private struct TabAnimation {
  let timing: PaneAnimationTiming
  let startedSeconds: TimeInterval
  let panes: [PaneKey: PaneTrack]
  let dividers: [[Bool]: PaneTrack]
  let departures: [PaneDeparture]
  let paneBackground: CGColor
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
