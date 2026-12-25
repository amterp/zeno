import AppKit
import ZenoRenderer

/// What a pane's agent state looks like, and what the window says about the daemon.
///
/// Pure and separate from the view, because these are the decisions - which state gets
/// which color, what a stale backend does to a title - and a decision inside `draw` is a
/// decision no test can reach. The views below only apply what this returns.
public enum PaneAppearance {
  /// The color for an agent state, by the backend's own spelling.
  ///
  /// Anything unrecognized falls to `unknown` rather than to `idle`. A state we could not
  /// read is not an agent that finished, and coloring it as one is how a user learns to stop
  /// trusting the colors.
  ///
  /// `unknown` is fainter than `idle` rather than another hue. The two used to share a gray,
  /// which cost nothing while the only thing painted was a border - neither state draws one
  /// - and became wrong the moment the sidebar drew a dot for every row, where a pane whose
  /// harness could not be read would have been indistinguishable from one with nothing to
  /// do. Faint rather than colorful because `unknown` is an absence of information, and a
  /// hue of its own would read as a fifth thing an agent can be doing.
  ///
  /// `working` is cyan rather than the blue it was, for two reasons that arrived separately.
  /// It collided with the focus ring, which follows the macOS accent and is blue on the
  /// default one - four points of blue saying two different things. And plain ANSI blue is the
  /// least legible of the sixteen on a dark background, which matters more for this row than
  /// any other because `working` is the state a window spends most of its time in. Cyan is
  /// legible in both mediums, distinct from green and from orange at a glance, and calm, which
  /// is what the resting-but-busy state should be while `blocked` is the loud one.
  ///
  /// This table is the legend *by default*, and `zeno window` paints the same one in the
  /// terminal's own sixteen (`crates/zeno-cli/src/render.rs`, `agent_style`) - the window is
  /// canonical because that is where attention lives, and the surface with the smaller audience
  /// is the one that moves. That medium has no orange, so blocked is yellow there, and it
  /// leaves idle and unknown bare because no color is what resting looks like in a list of
  /// words. Nothing can check the two across the language line, so a row changed here is
  /// changed in that file and in `docs/architecture.md` too.
  ///
  /// A person may repaint these (`[colors] agent_*`), and only here: the CLI keeps its fixed
  /// sixteen so that `zeno window` reads the same on anybody's machine. So this is the
  /// default rather than the whole answer, and it stays the canonical *default* - the file
  /// overrides a row, it does not move the row the CLI is pinned against.
  @MainActor
  public static func borderColor(state: String) -> NSColor {
    if let chosen = chosen(state: state) { return chosen }
    return defaultBorderColor(state: state)
  }

  /// Stuck's color, kept apart from the red of a full context ring on the same row for the
  /// common color-vision deficiencies: protanopia and deuteranopia keep only the blue-yellow
  /// axis, which reads red as a dark olive and purple as blue. Pink read as red to anyone at the
  /// size of a row's icon.
  public static let stuckColor = NSColor.systemPurple

  /// The legend Zeno ships, with nothing configured. What the tripwire pins, and what
  /// `docs/architecture.md` states.
  public static func defaultBorderColor(state: String) -> NSColor {
    switch state {
    case "working": return NSColor.systemCyan
    case "blocked": return NSColor.systemOrange
    case "stuck": return stuckColor
    case "waiting": return NSColor.systemIndigo
    case "done": return NSColor.systemGreen
    case "error", "crashed": return NSColor.systemRed
    case "idle": return NSColor.systemGray
    default: return NSColor.tertiaryLabelColor
    }
  }

  /// Which pane a keystroke would reach.
  ///
  /// Unset follows `controlAccentColor`, and that is a decision rather than a fallback: the
  /// accent is the platform's own answer to "which thing has focus", and it already tracks a
  /// choice the person made in System Settings. Ignoring that would be worse than the collision
  /// this ring was redrawn for.
  @MainActor
  public static var focusColor: NSColor {
    configured.focusRing.flatMap(NSColor.init(hex:)) ?? NSColor.controlAccentColor
  }

  /// What the config file said about Zeno's own chrome, or nothing.
  ///
  /// Held rather than asked for per paint, the way `DividerView.color` is: a header is drawn
  /// on every state change on every pane, and a round trip to the core per repaint would put
  /// the config file on the render path. Set from the one event that carries it, which is also
  /// what makes a saved file take effect without a relaunch.
  @MainActor private(set) static var configured: Core.Chrome = .none

  /// What the config file said about the terminal, beside the chrome above: the colors the
  /// terminal's background and foreground come from when it sets them.
  @MainActor private(set) static var configuredPane = ZenoRenderer.Appearance()

  /// Takes a new answer. The caller repaints; nothing here reaches a view.
  ///
  /// The pane half is kept for its `[colors] background` and `foreground`: chrome that sits beside
  /// a terminal takes its colors from the terminal's (`terminal`).
  @MainActor
  public static func adopt(chrome: Core.Chrome, pane: ZenoRenderer.Appearance = .init()) {
    configured = chrome
    configuredPane = pane
    ChromePalette.forgetResolved()
  }

  /// Parsed rather than trusted blindly, on the same terms as the divider: the core already
  /// refused anything malformed when it read the file, so a value that fails here means the two
  /// sides disagree about the format - and the shipped colour is a better answer than black.
  @MainActor
  private static func chosen(state: String) -> NSColor? {
    let named: String?
    switch state {
    case "working": named = configured.agents.working
    case "blocked": named = configured.agents.blocked
    case "stuck": named = configured.agents.stuck
    case "waiting": named = configured.agents.waiting
    case "done": named = configured.agents.done
    case "error", "crashed": named = nil
    case "idle": named = configured.agents.idle
    case "unknown": named = configured.agents.unknown
    // Every other spelling is a state the daemon invented since this was written, and it is
    // drawn as unknown rather than as itself - the same rule the default table follows, and for
    // the same reason: a state we could not read is not a fifth thing an agent can be doing.
    default: named = configured.agents.unknown
    }
    return named.flatMap(NSColor.init(hex:))
  }

  /// How thick the ring is that marks the pane the keyboard reaches, and so how far in from its edge
  /// the header and the terminal start.
  ///
  /// The only border a pane has (Fencil `pane-headers`): what an agent is doing is said by its
  /// header, so the edge says one small thing about the window rather than anything about an
  /// agent. The ring follows `controlAccentColor`, which a person picks in System Settings, so it
  /// is never given a state's color to collide with.
  ///
  /// Always reserved, drawn or not, so that moving the keyboard from one pane to another never
  /// resizes a terminal - which would reflow its text for the sake of a ring.
  public static let focusWidth: CGFloat = 2
  public static let inset: CGFloat = focusWidth

  /// How big the number drawn over a pane should be, for a pane this size.
  ///
  /// A share of the pane's shorter side, so one number fills a tall narrow split and a wide
  /// short one alike rather than being sized for whatever arrangement it was designed against.
  /// Clamped at both ends: past the ceiling it stops being readable as a digit and starts being
  /// a shape, and under the floor a pane split four ways would draw something too small to find
  /// - which is exactly the window where finding it matters.
  ///
  /// The share and both clamps doubled together, which is what keeps a big pane and a small one
  /// changing by the same amount: on anything roomy the ceiling is what governs, so moving the
  /// share alone would have left those panes exactly where they were.
  public static func badgeSize(in bounds: NSSize) -> CGFloat {
    min(max(min(bounds.width, bounds.height) * 0.8, 56), 264)
  }

  /// Diagnostics in the Window menu and the window's accessibility title.
  public static func title(
    hasPane: Bool, health: String, detail: String, daemon: String = "",
    problem: String? = nil, rendererCheck: Bool = false, unseenProblems: Int = 0
  ) -> String {
    if rendererCheck { return "zeno (renderer check - keyboard not connected)" }
    if let problem, !hasPane { return "zeno - \(problem)" }
    let title = hasPane ? "zeno" : "zeno - no panes"
    let status = daemonStatus(health: health, detail: detail, daemon: daemon)
    return title + (status.map { " · \($0)" } ?? "") + counted(problems: unseenProblems)
  }

  private static func counted(problems: Int) -> String {
    switch problems {
    case ..<1: return ""
    case 1: return " · 1 problem"
    default: return " · \(problems) problems"
    }
  }

  static func daemonStatus(health: String, detail: String, daemon: String) -> String? {
    let named = daemon.isEmpty ? "" : " \(daemon)"
    switch health {
    case "connected", "":
      return nil
    case "stale":
      return detail.isEmpty ? "stale\(named)" : "stale\(named) (\(detail))"
    default:
      return "\(health)\(named)"
    }
  }
}

/// Holds a pane's content under its header and draws its focus ring.
///
/// A container rather than the surface itself, because libghostty attaches its own Metal
/// layer to the view it is handed and a border on that layer is a fight over ownership -
/// not a thing to discover at render time.
///
/// What the agent is doing is the header's to say (`PaneHeaderView`). The one edge a pane has is
/// the keyboard's: a ring in the accent, so a working pane and the pane being typed into cannot be
/// confused, and no state color can collide with somebody's accent.
@MainActor
public final class PaneChrome: NSView {
  /// The pane this view is showing, or nil for the renderer check.
  public private(set) var paneID: String?
  public private(set) var isFocused = false

  /// What this pane's agent is doing, as its header last said, or `unknown` before it has said.
  public var state: String { headerRow?.state ?? "unknown" }

  /// The row the header draws, or nil before the window has joined the roster with the agents.
  public private(set) var headerRow: SidebarModel.Row?

  public let content: any PaneContent
  var terminal: SurfaceView? { content as? SurfaceView }
  var canvas: CanvasView? { content as? CanvasView }
  var supportsFind: Bool { terminal != nil || canvas != nil }

  /// Called when somebody clicks this pane, meaning they want the keyboard here.
  public var onFocusRequested: ((String) -> Void)?

  /// Called when the pointer does anything over this pane its daemon should hear about. Never
  /// moves the keyboard: a wheel scrolls what the pointer is over and a click is what asks for
  /// the keyboard, and keeping the two apart is what lets you read one agent while typing into
  /// another.
  public var onPointerRequested: ((_ paneID: String, _ pointer: Core.Pointer) -> Void)?

  /// The pane this view is showing, with its machine: what a drag of it carries, and what a
  /// drop on it names. Nil for the renderer check, which has no pane to drag.
  public var key: PaneKey? {
    didSet {
      header.pane = key
      terminal?.copyModePane = key
    }
  }

  /// Called when a pane is dropped on one of this pane's sides, meaning it should go there.
  public var onPaneDropped: ((_ dragged: PaneKey, _ side: DropSide) -> Void)?

  /// The side of this pane nearest a click, by the diagonals a drop is judged by; right for
  /// anything but a mouse event, such as a menu opened from the keyboard.
  public func side(nearest event: NSEvent?) -> DropSide {
    guard let event, Self.clicks.contains(event.type), event.windowNumber == window?.windowNumber
    else {
      return .right
    }
    return PaneDrop.zone(at: convert(event.locationInWindow, from: nil), in: bounds.size)
  }

  private static let clicks: Set<NSEvent.EventType> = [
    .rightMouseDown, .rightMouseUp, .leftMouseDown, .leftMouseUp, .otherMouseDown,
  ]

  /// What says which agent this is and what it is doing, and what the pane is dragged by.
  let header = PaneHeaderView(frame: .zero)
  private let dragBlocker = TitlebarDragBlocker(frame: .zero)

  var onFloatingResize: ((NSEvent, FloatingDragPhase, FloatEdges) -> Void)?
  private var resizing: FloatEdges = []
  var isFloating = false {
    didSet {
      guard isFloating != oldValue else { return }
      // The view's shadow and not its layer's, which AppKit clears when light turns to dark or back.
      shadow = isFloating ? Self.floatingShadow : nil
      updateTrackingAreas()
      applyAppearance()
    }
  }

  private static var floatingShadow: NSShadow {
    let shadow = NSShadow()
    shadow.shadowColor = NSColor.black.withAlphaComponent(0.45)
    shadow.shadowBlurRadius = 9
    shadow.shadowOffset = NSSize(width: 0, height: -3)
    return shadow
  }

  /// What lights the side a dragged pane would land on.
  private let dropOverlay = PaneDropOverlay(frame: .zero)

  /// The keyboard copy-mode cursor and mode indicator, above the surface and below FindBar.
  let copyModeOverlay = CopyModeOverlay(frame: .zero)

  /// A view laid out over the pane's content, below the header.
  var overlay: NSView? {
    didSet {
      oldValue?.removeFromSuperview()
      if oldValue !== overlay { returnKeyboardToOverlay = nil }
      if let overlay { addSubview(overlay, positioned: .above, relativeTo: copyModeOverlay) }
      needsLayout = true
    }
  }

  var overlayHasFocus: Bool {
    guard let overlay else { return false }
    let responder = window?.firstResponder
    let field = (responder as? NSText)?.delegate as? NSView
    let focused = field ?? (responder as? NSView)
    return focused?.isDescendant(of: overlay) ?? false
  }

  /// Puts the keyboard back in the overlay, and says whether it went there. Set by the overlay as
  /// it takes the keyboard, and dropped once somebody clicks the pane's content instead, so that
  /// leaving the pane and coming back finds the keyboard where it was.
  var returnKeyboardToOverlay: (@MainActor () -> Bool)?

  /// Gives this pane the keyboard: its overlay when that had it last, or else its content.
  func takeKeyboard(in window: NSWindow) {
    if overlayHasFocus || returnKeyboardToOverlay?() == true { return }
    content.focus(in: window)
  }

  /// The number a numbered chord would reach this pane by, drawn over it while one is being
  /// typed. Added over the surface rather than beside it, the way the find bar is.
  private let badge = PaneBadge(frame: .zero)

  /// The link under the pointer, at the pane's bottom left while the pointer is over one.
  private let linkBanner = LinkBanner(frame: .zero)
  private let imagePasteLabel = NSTextField(labelWithString: "Pasting image…")
  private var imagePasting = false
  private var fileCopying = false

  public init(frame: NSRect, content: any PaneContent) {
    self.content = content
    super.init(frame: frame)
    wantsLayer = true
    // Never animated. A ring recolored from a focus change would otherwise fade over a quarter
    // second, and a surface whose bounds lag its host by that long renders the previous
    // arrangement while the daemon has already moved on.
    layer?.actions = ["borderColor": NSNull(), "borderWidth": NSNull()]
    addSubview(dragBlocker)
    addSubview(header)
    addSubview(content.view)
    content.onClick = { [weak self] in
      self?.returnKeyboardToOverlay = nil
      guard let self, let paneID = self.paneID else { return }
      Core.invoked(by: .pointer) { self.onFocusRequested?(paneID) }
    }
    terminal?.onPointer = { [weak self] pointer in
      guard let self, let paneID = self.paneID else { return }
      self.onPointerRequested?(paneID, pointer)
    }
    terminal?.onHoverLink = { [weak self] url in
      self?.showLink(url)
    }
    terminal?.onCopyModeChanged = { [weak self] effect in
      self?.applyCopyMode(effect)
    }
    if let canvas = content as? CanvasView {
      header.showCanvas(title: canvas.title, fromPage: canvas.titleIsFromPage)
      canvas.onTitleChanged = { [weak self, weak canvas] title in
        self?.header.showCanvas(title: title, fromPage: canvas?.titleIsFromPage ?? false)
      }
    } else if let conversation = content as? ConversationPaneView {
      header.showConversation(title: conversation.group.group)
    }
    // After the surface, so it composites over libghostty's own layer rather than under it.
    addSubview(copyModeOverlay)
    addSubview(badge)
    badge.isHidden = true
    addSubview(linkBanner)
    imagePasteLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
    imagePasteLabel.textColor = .secondaryLabelColor
    imagePasteLabel.backgroundColor = .windowBackgroundColor
    imagePasteLabel.drawsBackground = true
    imagePasteLabel.isHidden = true
    addSubview(imagePasteLabel)
    addSubview(dropOverlay)
    header.onPressed = { [weak self] in
      guard let self, let paneID = self.paneID else { return }
      self.onFocusRequested?(paneID)
    }
    registerForDraggedTypes([PaneDrop.type])
    applyAppearance()
  }

  public override func hitTest(_ point: NSPoint) -> NSView? {
    let hit = super.hitTest(point)
    // A floating pane's top resize strip overlaps its header's buttons, which win the press.
    if hit is PaneHeaderButton { return hit }
    if !resizeEdges(at: convert(point, from: superview)).isEmpty { return self }
    return hit
  }

  func resizeEdges(at point: NSPoint) -> FloatEdges {
    isFloating ? FloatEdges.hit(point, in: bounds, flipped: isFlipped) : []
  }

  public override func updateTrackingAreas() {
    super.updateTrackingAreas()
    trackingAreas.forEach(removeTrackingArea)
    guard isFloating else { return }
    for rect in FloatEdges.trackingRects(in: bounds) {
      addTrackingArea(
        NSTrackingArea(rect: rect, options: [.cursorUpdate, .activeInKeyWindow], owner: self))
    }
  }

  public override func cursorUpdate(with event: NSEvent) {
    let location = event.locationInWindow
    if let content = window?.contentView,
      content.hitTest(content.superview?.convert(location, from: nil) ?? location) === self,
      let cursor = resizeEdges(at: convert(location, from: nil)).cursor
    {
      cursor.set()
    } else {
      super.cursorUpdate(with: event)
    }
  }

  public override func acceptsFirstMouse(for event: NSEvent?) -> Bool { isFloating }

  public override func mouseDown(with event: NSEvent) {
    guard isFloating else { return super.mouseDown(with: event) }
    resizing = resizeEdges(at: convert(event.locationInWindow, from: nil))
    guard !resizing.isEmpty else { return super.mouseDown(with: event) }
    if let paneID { onFocusRequested?(paneID) }
    onFloatingResize?(event, .start, resizing)
  }

  public override func mouseDragged(with event: NSEvent) {
    guard !resizing.isEmpty else { return super.mouseDragged(with: event) }
    onFloatingResize?(event, .move, resizing)
  }

  public override func mouseUp(with event: NSEvent) {
    guard !resizing.isEmpty else { return super.mouseUp(with: event) }
    onFloatingResize?(event, .end, resizing)
    resizing = []
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  public func attach(paneID: String?) {
    self.paneID = paneID
    applyAppearance()
  }

  public func showImagePaste(_ pasting: Bool) {
    imagePasting = pasting
    showUpload()
  }

  public func showFileCopy(_ copying: Bool) {
    fileCopying = copying
    showUpload()
  }

  /// One label for both: a pane holds one upload at a time.
  private func showUpload() {
    imagePasteLabel.stringValue = fileCopying ? "Copying files…" : "Pasting image…"
    imagePasteLabel.isHidden = !(imagePasting || fileCopying)
    needsLayout = true
  }

  /// Takes the row the header draws, if it is about this pane.
  ///
  /// The window joins the roster with every pane's agent and hands each chrome its own row, and a
  /// chrome shown a neighbor's would draw the neighbor's agent as its own - so one that is not
  /// this pane's is ignored. Nil takes the header's content away.
  public func apply(header row: SidebarModel.Row?) {
    if let row, row.pane?.pane != paneID { return }
    headerRow = row
    header.show(row)
  }

  /// How many times the header has been drawn with something new to say.
  var headerRedrawCount: Int { header.redrawCount }

  /// Takes the colours in force again, for a pane that was already drawn when they changed.
  ///
  /// The state has not moved, so nothing else here would repaint: a header is drawn when its row
  /// changes, and saving a config file is not one.
  public func recolor() {
    header.recolor()
    copyModeOverlay.recolor()
    applyAppearance()
  }

  private func applyCopyMode(_ effect: CopyModeEffect?) {
    let cell = terminal?.cellPointSize.map { (CGFloat($0.width), CGFloat($0.height)) }
    let padding = CGFloat(terminal?.copyModePadding ?? 2)
    let rows = terminal?.copyModeRows ?? 0
    copyModeOverlay.update(effect: effect, cellSize: cell, padding: padding, rows: rows)
  }

  public func apply(focused: Bool) {
    guard focused != isFocused else { return }
    isFocused = focused
    header.apply(focused: focused)
    applyAppearance()
  }

  /// Draws the number a chord would reach this pane by, or nothing for zero.
  ///
  /// Handed zero except while a press has named this pane's tab, so the resting window carries nothing extra. That gating is the window's -
  /// a pane's row carries its whole chord at all times, and only the window knows whether a
  /// press is outstanding. What number arrives comes off the roster - the same field the agent
  /// list draws - rather than being counted here, so the digit on the pane and the digit on its
  /// row cannot come apart.
  public func apply(badge reached: Int) {
    badge.apply(number: reached)
  }

  /// Whether a number is drawn over this pane right now.
  public var badgeShown: Bool { !badge.isHidden }

  /// The link the banner is showing, or nil while it is hidden.
  var shownLink: String? { linkBanner.isHidden ? nil : linkBanner.url }

  private func showLink(_ url: String?) {
    linkBanner.url = url
    needsLayout = true
  }

  /// The badge itself, so a test can check that a click did not land on it.
  var badgeView: NSView { badge }

  /// The overlay's rect while a dragged pane is over this one, or nil when it is not.
  var dropHighlight: CGRect? { dropOverlay.isHidden ? nil : dropOverlay.frame }

  // A pane dropped on a pane. Thin, because the decisions are `PaneDrop`'s and the two methods
  // below them are what a test drives without a real drag.

  public override func draggingEntered(_ info: NSDraggingInfo) -> NSDragOperation {
    hover(info)
  }

  public override func draggingUpdated(_ info: NSDraggingInfo) -> NSDragOperation {
    hover(info)
  }

  public override func draggingExited(_ info: NSDraggingInfo?) {
    dropOverlay.hide()
  }

  public override func draggingEnded(_ info: NSDraggingInfo) {
    dropOverlay.hide()
  }

  public override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
    dropOverlay.hide()
    guard let dragged = Self.dragged(info) else { return false }
    return drop(
      dragged, at: convert(info.draggingLocation, from: nil),
      fromThisApp: cameFromThisApp(info))
  }

  private func hover(_ info: NSDraggingInfo) -> NSDragOperation {
    let point = convert(info.draggingLocation, from: nil)
    guard let dragged = Self.dragged(info),
      let landing = side(for: dragged, at: point, fromThisApp: cameFromThisApp(info))
    else {
      dropOverlay.hide()
      return []
    }
    dropOverlay.show(PaneDrop.overlay(for: landing, in: bounds))
    return .move
  }

  /// The side a pane dropped at this point would go to, or nil when it may not be dropped here.
  func side(for dragged: PaneKey, at point: NSPoint, fromThisApp: Bool) -> DropSide? {
    // A floating pane has no edge to split: the daemon places a pane beside tiled ones only.
    guard let key, !isFloating, PaneDrop.accepts(dragged, onto: key, fromThisApp: fromThisApp)
    else {
      return nil
    }
    return PaneDrop.zone(at: point, in: bounds.size)
  }

  /// Drops a pane here, and says whether this pane took it.
  @discardableResult
  func drop(_ dragged: PaneKey, at point: NSPoint, fromThisApp: Bool) -> Bool {
    guard let side = side(for: dragged, at: point, fromThisApp: fromThisApp) else {
      return false
    }
    onPaneDropped?(dragged, side)
    return true
  }

  private static func dragged(_ info: NSDraggingInfo) -> PaneKey? {
    info.draggingPasteboard.string(forType: PaneDrop.type).flatMap(PaneDrop.pane(fromPayload:))
  }

  /// Whether this pane draws a header now: it has a pane to describe and room for one.
  var showsHeader: Bool {
    paneID != nil && PaneHeaderModel.isShown(paneHeight: bounds.height)
  }

  var windowControlArea: CGRect = .zero {
    didSet { if windowControlArea != oldValue { needsLayout = true } }
  }

  public override func layout() {
    super.layout()
    let area = bounds.insetBy(dx: PaneAppearance.inset, dy: PaneAppearance.inset)
    header.isHidden = !showsHeader
    let headerHeight = showsHeader ? PaneHeaderModel.height : 0
    var headerFrame = CGRect(
      x: area.minX, y: area.maxY - headerHeight, width: area.width, height: headerHeight)
    if showsHeader, !windowControlArea.isEmpty, let superview {
      let controls: CGRect
      if superview is PaneClipView {
        // TabView expresses windowControlArea relative to this pane's final placement frame in
        // flipped tile coordinates, so a mid-animation drawer offset inside PaneClipView cannot
        // skew header clearance.
        controls = CGRect(
          x: windowControlArea.minX,
          y: bounds.height - windowControlArea.maxY,
          width: windowControlArea.width,
          height: windowControlArea.height)
      } else {
        controls = convert(windowControlArea, from: superview)
      }
      if controls.intersects(headerFrame) {
        let insetPoints = min(headerFrame.width, controls.maxX - headerFrame.minX)
        headerFrame.origin.x += insetPoints
        headerFrame.size.width -= insetPoints
      }
    }
    header.frame = headerFrame
    dragBlocker.frame = bounds
    let view = content.view
    view.frame = CGRect(
      x: area.minX, y: area.minY, width: area.width, height: max(0, area.height - headerHeight))
    copyModeOverlay.frame = view.frame
    overlay?.frame = view.frame
    badge.frame = view.frame
    linkBanner.frame = linkBanner.frame(in: view.frame)
    imagePasteLabel.sizeToFit()
    imagePasteLabel.setFrameOrigin(
      NSPoint(
        x: view.frame.maxX - imagePasteLabel.frame.width - 8, y: view.frame.minY + 8))
    window?.invalidateCursorRects(for: header)
  }

  private func applyAppearance() {
    layer?.borderWidth = isFocused ? PaneAppearance.focusWidth : (isFloating ? 1 : 0)
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.borderColor =
        isFocused
        ? PaneAppearance.focusColor.cgColor : NSColor.separatorColor.cgColor
    }
    needsLayout = true
  }

  public override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    applyAppearance()
  }
}

/// The link under the pointer, in small type at the pane's bottom left, as Ghostty shows one.
///
/// What tells somebody where a link goes before they open it - an OSC 8 hyperlink's target is
/// not on the screen at all. Transparent to the mouse, for the reason the badge is.
@MainActor
final class LinkBanner: NSView {
  private let label = NSTextField(labelWithString: "")

  var url: String? {
    didSet {
      label.stringValue = url ?? ""
      isHidden = url == nil
    }
  }

  override init(frame: NSRect) {
    super.init(frame: frame)
    isHidden = true
    wantsLayer = true
    layer?.cornerRadius = 4
    layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.9).cgColor
    label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
    label.textColor = .secondaryLabelColor
    label.lineBreakMode = .byTruncatingMiddle
    addSubview(label)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  /// Its frame at the bottom left of `area`: as wide as the link and never past the area's
  /// width, so a long one is cut in the middle rather than running off the pane.
  func frame(in area: NSRect) -> NSRect {
    let padding = NSSize(width: 6, height: 2)
    let text = label.intrinsicContentSize
    let width = min(text.width + padding.width * 2, max(area.width - 8, 0))
    let height = text.height + padding.height * 2
    label.frame = NSRect(
      x: padding.width, y: padding.height, width: max(width - padding.width * 2, 0),
      height: text.height)
    return NSRect(x: area.minX + 4, y: area.minY + 4, width: width, height: height)
  }
}

/// One large number over a pane, while a two-stage numbered chord is being typed.
///
/// The agent list already draws these, and drawing them again here is not redundancy: the
/// second press picks between panes, and the panes are
/// what somebody is looking at while deciding. Reading a number off a list at the edge of the
/// window and mapping it back onto a split is the work this saves - and it is the only
/// indicator at all when the list is closed.
///
/// **Transparent to the mouse.** A click on a pane already asks for the keyboard, and a badge
/// that swallowed one would make the numbers look pressable and not be. Returning nil from
/// `hitTest` sends the click to the surface underneath, which is what makes "click the number
/// you can see" work without a second way to focus a pane.
@MainActor
final class PaneBadge: NSView {
  private var number = 0

  func apply(number reached: Int) {
    guard reached != number else { return }
    number = reached
    isHidden = reached < 1
    needsDisplay = true
  }

  /// Never the mouse's. See the note above.
  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  override func draw(_ dirty: NSRect) {
    guard number >= 1 else { return }
    // A halo in the page's own background rather than a plate behind the digit: a terminal is
    // mostly background with text scattered over it, so a rectangle would cover what somebody
    // is reading while a glow only separates the digit from whatever it happens to land on.
    let halo = NSShadow()
    halo.shadowColor = NSColor.textBackgroundColor.withAlphaComponent(0.85)
    halo.shadowBlurRadius = 16
    halo.shadowOffset = .zero

    let drawn = NSAttributedString(
      string: String(number),
      attributes: [
        .font: NSFont.monospacedDigitSystemFont(
          ofSize: PaneAppearance.badgeSize(in: bounds.size), weight: .bold),
        // Faint enough to read the pane through, strong enough to find at a glance. The pane
        // underneath is still the thing being chosen between, so the number sits over it
        // rather than replacing it.
        .foregroundColor: NSColor.labelColor.withAlphaComponent(0.38),
        .shadow: halo,
      ])
    let size = drawn.size()
    drawn.draw(
      at: NSPoint(x: (bounds.width - size.width) / 2, y: (bounds.height - size.height) / 2))
  }

  /// Kept even though it only calls up: defining `init?(coder:)` below stops `NSView`'s own
  /// designated initialisers being inherited, and this is the one every caller uses.
  override init(frame: NSRect) {
    super.init(frame: frame)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }
}
