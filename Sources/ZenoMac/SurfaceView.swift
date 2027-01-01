import AppKit
import ZenoRenderer

/// Hosts one libghostty surface, and feeds the pane it mirrors.
///
/// libghostty attaches its own Metal layer to whatever NSView it is handed, so this view
/// draws nothing itself. What it does own is input: the surface is a renderer, and nothing
/// typed here reaches the pane through it (architecture.md, the renderer seam).
///
/// A library rather than part of the executable, because a view is reachable by a test and
/// an executable's top-level code is not. `NSEvent.keyEvent(with:...)` builds a keystroke
/// with no app, window or run loop behind it, so what happens when you type is assertable
/// here - which is how the bug that sent every key twice would have been caught.
@MainActor
public final class SurfaceView: NSView, NSMenuItemValidation, PaneContent {
  private var surface: (any PaneSurface)?

  public var view: NSView { self }

  /// Where copy and paste meet the rest of the machine. Settable so a test can hand the view
  /// a pasteboard of its own rather than reaching into whatever the developer last copied.
  public var pasteboard: NSPasteboard = .general
  private static var imageKeys: Set<UInt16> = []

  /// Whether the window holding this pane is key, and whether it can be seen, as the window last
  /// said. Kept here so that a surface attached later starts from the window's answer rather
  /// than from libghostty's, which is focused and visible.
  private var windowIsKey = false
  private var windowIsVisible = true
  /// Whether this pane is parked: held off screen in a tab no region is showing.
  private var parked = false
  /// Whether this pane is in the tab on screen under a group's conversation, which hides it.
  private var covered = false

  /// Whether libghostty should draw this surface: its window can be seen, and it is in it.
  private var seen: Bool { windowIsVisible && !parked && !covered }

  /// Whether this view has a pane to type into. A bare `zeno` does not - it is the
  /// renderer check - and a view that sent keystrokes anyway would fill the log with
  /// refusals for a state that is expected.
  private var isTypeable = false

  var quickTerminal: (pane: PaneKey, presentation: UInt64)?

  /// The composition in progress, if any. Its length is the whole of "is the input method
  /// still working", which is what `NSTextInputClient` asks about constantly.
  private var markedText = NSMutableAttributedString()

  /// What the input method committed while the current `keyDown` was being interpreted.
  ///
  /// Held rather than sent, because at the moment `insertText` runs it is not yet known
  /// whether this is a composition finishing or AppKit simply handing back the character
  /// that was typed. `CompositionArbiter` decides once both facts are in.
  private var committedText: String?

  /// Whether `insertText` is being called from inside `keyDown`.
  private var interpretingKeyEvent = false

  /// Called when this view is clicked, meaning the user wants the keyboard here.
  ///
  /// A click is the primitive for picking a pane out of fifteen, and it is not first
  /// responder handling: which pane the keyboard feeds is the core's answer, so a click asks
  /// rather than takes. The responder move follows from the view the core publishes back.
  public var onClick: (@MainActor () -> Void)?

  /// Called when the wheel turns, a button goes down or up, or the pointer moves over this view,
  /// after the surface has been handed the same event.
  ///
  /// Reported rather than sent, for the same reason a click is: the view under the pointer
  /// knows the gesture happened and nothing else, and which pane that is belongs to the chrome
  /// around it. AppKit hit-tests pointer events to the view the pointer is over, so this fires
  /// on the right surface whether or not it is the one with the keyboard - which is what lets
  /// somebody read one agent while typing into another.
  public var onPointer: (@MainActor (Core.Pointer) -> Void)?

  /// Called when this pane's search has counted its matches or moved to one. Held here rather
  /// than on the surface, because the find bar can open before the pane's surface exists.
  public var onSearch: (@MainActor (SearchReport) -> Void)?

  /// Builds this pane's context menu, or answers nil for none. The window's to answer, because
  /// what the menu offers depends on the agent list and the machines, which a surface never sees.
  public var onMenu: (@MainActor () -> NSMenu?)?

  /// Called when somebody cmd-clicks a link in this pane. Held here for the reason `onSearch`
  /// is: whoever sets it may do so before the surface exists.
  public var onOpenLink: (@MainActor (OpenedLink) -> Void)?
  var onCustomLinkClick: (@MainActor (CustomLinkMatch) -> Void)?

  /// The card a link rule draws for the match under the pointer, while one is live.
  let linkMatches = LinkMatchTracker()
  /// Follows a pinned card's match from its Open or Run button, as a click would have.
  var onFollowLinkMatch: (@MainActor (CustomLinkMatch) -> Void)?
  /// Called when a link card starts, pins or ends, which the window's overlays draw from.
  var onLinkMatchChanged: (@MainActor () -> Void)?
  /// The pane this view shows, which a link card's match names.
  var pane: PaneKey?
  /// Samples the live match each frame while there is one, and never otherwise.
  private var linkMatchSampler: CADisplayLink?

  /// A cell of a pane that holds rows, counted from 0.
  struct Cell: Equatable {
    let row: Int
    let column: Int
  }
  /// Called with the paths of files dropped on this pane from the Finder, and the cell they were
  /// dropped on.
  var onFilesDropped: (@MainActor ([String], Cell?) -> Void)?
  /// Called with files dropped on this pane from any pane of this app.
  var onPaneFilesDropped: (@MainActor ([PaneFile], Cell?) -> Void)?
  /// Finds the files that `file://` links in this pane name. Files are dragged out of the pane
  /// only when this is set.
  var findFiles: (@MainActor ([String], @escaping FileLinks.Answer) -> Void)?
  /// Finds the file that a row of this pane stands for, counted from 0.
  var findRowFile: (@MainActor (Int, @escaping FileLinks.Answer) -> Void)?
  /// Whether the pane's type draws rows, and no program runs in it.
  var holdsRows = false
  /// Whether the pane's type takes the files dropped here. A pane that holds rows takes none
  /// otherwise.
  var takesDrops = false

  /// Called with the link under the pointer as it arrives over one, and nil as it leaves.
  public var onHoverLink: (@MainActor (String?) -> Void)?

  /// The pane key this view displays, used to key copy-mode state in the core.
  public var copyModePane: PaneKey?
  public private(set) var isCopyModeActive = false
  private var copyModePressedKeys: Set<UInt16> = []

  /// Whether the pane's type takes keys before its program does.
  var typeTakesKeys = false
  /// The key that is down for the type of some pane, which another pane's repeats of it belong to
  /// once the keyboard has moved there.
  private static var keyHeldByType: UInt16?
  /// True when copy mode left on the alternate screen while the primary view was held, so the
  /// primary screen still owes a jump back to live bottom once the program exits alternate screen.
  private var returnPrimaryToBottomOnAltExit = false
  /// Called whenever copy mode enters, moves, changes selection label, or exits (`nil`).
  public var onCopyModeChanged: (@MainActor (CopyModeEffect?) -> Void)?
  /// Called when `/` is pressed in copy mode to open the pane's FindBar.
  public var onCopyModeOpenFind: (@MainActor () -> Void)?

  private var surfacePointerShape: PointerShape = .text
  private var surfaceHoverLink: String?
  private var hoveringCustomLink = false
  private struct CapturedLink {
    let match: SurfaceLink
    let preview: String?
    let revision: UInt64?
    /// Its rule's card is shown at the pointer, in place of `preview`.
    var hasCard = false
  }
  private var capturedLink: CapturedLink? {
    didSet {
      if oldValue?.hasCard == true, capturedLink?.hasCard != true { linkMatches.pointerLeft() }
      showHoveredLink()
    }
  }
  private var pointerPosition: NSPoint?
  /// The modifiers held now. Those on the last event go stale while another app has the keyboard.
  var heldModifiers: @MainActor () -> NSEvent.ModifierFlags = { NSEvent.modifierFlags }
  private var leftButtonIsDown = false
  /// Whether the link rules changed and what is under the pointer has not been looked at since.
  private var linkRefreshOwed = false
  private var pressedLink: CapturedLink?
  private var pressedLinkCell: NSPoint?
  private var linkPressDragged = false

  /// A ⌘-press on a file's link, kept from the surface until it turns out to be a drag of the
  /// file or a click.
  private struct FilePress {
    let down: NSEvent
    let point: NSPoint
    var found: Result<[PaneFile], PaneActionFailure>?
    /// The last movement, once the pointer has gone far enough to be dragging.
    var dragging: NSEvent?
    /// The person was told that the file cannot be dragged. The press lasts until its release,
    /// which the surface would otherwise hear without having heard the press.
    var isRefused = false
  }
  private var filePress: FilePress?
  /// A press on a row, which the surface has had. Only the movement is kept from it, until it is
  /// known whether the row's file is dragged or text is selected.
  private struct RowPress {
    let down: NSEvent
    let point: NSPoint
    let row: Int
    var found: Result<[PaneFile], PaneActionFailure>?
    /// The last movement, once the pointer has gone far enough to be dragging.
    var dragging: NSEvent?
    /// The person was told that the file cannot be dragged.
    var isRefused = false
  }
  private var rowPress: RowPress?
  /// Calls back once a movement has waited as long as it may for a row's file.
  var afterRowWait: @MainActor (@escaping @MainActor () -> Void) -> Void = { late in
    DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(300)) {
      MainActor.assumeIsolated(late)
    }
  }
  /// AppKit's own drag, which a test must not start: it takes the person's pointer.
  var beginDrag: @MainActor (SurfaceView, [NSDraggingItem], NSEvent) -> Void = {
    $0.beginDraggingSession(with: $1, event: $2, source: $0)
  }
  /// What a drag that is under way started from.
  private enum DragOrigin {
    case link(String)
    case row(Int)
  }
  private var dragOrigin: DragOrigin?
  /// Called once when the files of a press are found.
  private var whenFilesAreFound: (@MainActor () -> Void)?

  /// Link hover overrides the renderer's shape while a program has captured the mouse.
  public private(set) var pointerShape: PointerShape = .text {
    didSet {
      guard pointerShape != oldValue else { return }
      window?.invalidateCursorRects(for: self)
      // A cursor rect takes effect as the pointer next crosses into it, and this changes while
      // the pointer sits still - a modifier pressed over a link - so it is set now as well.
      if let window, bounds.contains(convert(window.mouseLocationOutsideOfEventStream, from: nil)) {
        cursor.set()
      }
    }
  }

  /// The cursor for the shape libghostty asked for.
  public var cursor: NSCursor { Self.cursor(for: pointerShape) }

  /// Whether libghostty last asked for the pointer to be hidden, which it does as somebody types
  /// with `hide_pointer_while_typing` on. AppKit shows it again on the next move by itself, as
  /// Ghostty's app relies on (`SurfaceView_AppKit.swift`, `setCursorVisibility`).
  public private(set) var pointerHidden = false {
    didSet {
      // Only in a window: hiding is global to the app, and a view in no window has nobody's
      // pointer to hide - a test's least of all.
      guard window != nil else { return }
      NSCursor.setHiddenUntilMouseMoves(pointerHidden)
    }
  }

  /// Ghostty's choice of cursor for each shape (`SurfaceView_AppKit.swift`, `setCursorShape`).
  public static func cursor(for shape: PointerShape) -> NSCursor {
    switch shape {
    case .arrow: .arrow
    case .text: .iBeam
    case .verticalText: .iBeamCursorForVerticalLayout
    case .link: .pointingHand
    case .grab: .openHand
    case .grabbing: .closedHand
    case .crosshair: .crosshair
    case .notAllowed: .operationNotAllowed
    case .contextMenu: .contextualMenu
    case .resizeLeft: .resizeLeft
    case .resizeRight: .resizeRight
    case .resizeUp: .resizeUp
    case .resizeDown: .resizeDown
    case .resizeLeftRight: .resizeLeftRight
    case .resizeUpDown: .resizeUpDown
    }
  }

  public override func resetCursorRects() {
    addCursorRect(bounds, cursor: cursor)
  }

  public override init(frame: NSRect) {
    super.init(frame: frame)
    // Layer-backed before the surface is created, and on the main thread. libghostty's
    // renderer runs on its own thread and wants a layer waiting for it; making it ask
    // AppKit for one from there trips a dispatch-queue assertion. ghostty's own app never
    // hits this because SwiftUI has already made its view hierarchy layer-backed.
    wantsLayer = true
    updateTrackingAreas()
    // Files only. A pane dragged by its header carries a type of its own, which the chrome
    // around this view takes (PaneDrop).
    registerForDraggedTypes([.fileURL, FileDrag.type])
    linkMatches.owner = self
    linkMatches.onChange = { [weak self] in self?.linkMatchChanged() }
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  public override var acceptsFirstResponder: Bool { true }

  /// Called when this pane's bridge exits, so the window can report which pane it was.
  ///
  /// Separate from stopping the keystrokes, which happens here regardless: a view that kept
  /// sending them would fill the log with one refusal per key for a pane nobody can reach.
  /// Which pane and which daemon this was is the window's to know, not a surface's.
  public var onProcessExited: (@MainActor (Bool) -> Void)?

  public func attach(_ surface: any PaneSurface, typeable: Bool) {
    if isCopyModeActive { exitCopyMode() }
    returnPrimaryToBottomOnAltExit = false
    self.surface?.onCopyModeScrollbar = nil
    linkMatches.end(.surfaceGone)
    pressedLink = nil
    filePress = nil
    rowPress = nil
    pointerPosition = nil
    leftButtonIsDown = false
    linkRefreshOwed = false
    surfacePointerShape = .text
    surfaceHoverLink = nil
    hoveringCustomLink = false
    capturedLink = nil
    self.surface = surface
    if !seen {
      surface.setOcclusion(visible: false)
    }
    surface.onProcessExited = { [weak self] processAlive in
      self?.paneEnded(processAlive: processAlive)
    }
    surface.onSearch = { [weak self] report in
      self?.onSearch?(report)
    }
    surface.onOpenLink = { [weak self] link in
      self?.onOpenLink?(link)
    }
    surface.onPointerShape = { [weak self] shape in
      guard let self else { return }
      surfacePointerShape = shape
      if self.surface?.mouseCaptured != true { capturedLink = nil }
      pointerShape = isCurrent(capturedLink) ? .link : shape
    }
    surface.onHoverLink = { [weak self] url in
      guard let self else { return }
      surfaceHoverLink = url
      hoveringCustomLink = false
      if self.surface?.mouseCaptured != true { capturedLink = nil }
      showHoveredLink()
    }
    surface.onCustomLinkHover = { [weak self] match in
      guard let self else { return }
      guard let match else {
        // Late word from the renderer, which has no say over a card shown while the program has
        // the mouse.
        if capturedLink?.hasCard != true || !isCurrent(capturedLink) { linkMatches.pointerLeft() }
        guard hoveringCustomLink || capturedLink != nil else { return }
        hoveringCustomLink = false
        surfaceHoverLink = nil
        showHoveredLink()
        return
      }
      hoveringCustomLink = true
      // Before the card shows, since ending a captured link ends the card on screen.
      if self.surface?.mouseCaptured != true { capturedLink = nil }
      // A rule with a card shows it at the pointer; the line at the bottom left is for a rule
      // without one, and for a card the core would not draw.
      surfaceHoverLink = hoverCard(match) ? nil : Core.linkPreview(match)
      showHoveredLink()
    }
    surface.onCustomLinkClick = { [weak self] match in
      self?.onCustomLinkClick?(match)
    }
    surface.onLinkRulesChanged = { [weak self] in
      self?.linkMatches.end(.rulesChanged)
      self?.linkRefreshOwed = true
      self?.refreshLinkIfOwed()
    }
    surface.onPointerVisibility = { [weak self] visible in
      self?.pointerHidden = !visible
    }
    attach(typeable: typeable)
    updateDisplayID()
    // The whole match rather than a size alone: a surface made before its view was in a window
    // took the main screen's scale, which need not be this window's.
    matchBackingScale()
  }

  /// Backing pixels per point in this view's window, or 2 before it has one.
  private var backingScale: CGFloat { window?.backingScaleFactor ?? 2 }

  /// Tells the surface the scale of the screen its window is on now, and sizes it in that
  /// screen's pixels.
  ///
  /// What Ghostty's own view does when its backing properties change (`SurfaceView_AppKit`,
  /// `viewDidChangeBackingProperties`), in its order: the layer's scale first, so the compositor
  /// does not scale what libghostty already drew at the right one, then the content scale, then
  /// the size. Without the content scale a surface made on a 2x display and moved to a 1x one
  /// counted 1x pixels in 2x cells, and its pane's program ran at half the grid it had room for.
  public func matchBackingScale() {
    if let window {
      CATransaction.begin()
      // Otherwise Core Animation animates the layer from one scale to the other.
      CATransaction.setDisableActions(true)
      layer?.contentsScale = window.backingScaleFactor
      CATransaction.commit()
      surface?.setContentScale(Double(window.backingScaleFactor))
    }
    sizeSurface(to: bounds.size)
  }

  public override func viewDidChangeBackingProperties() {
    super.viewDidChangeBackingProperties()
    matchBackingScale()
  }

  public override func viewDidMoveToWindow() {
    super.viewDidMoveToWindow()
    if window == nil { linkMatches.end(.surfaceGone) }
    let center = NotificationCenter.default
    center.removeObserver(self, name: NSWindow.didChangeScreenNotification, object: nil)
    guard let window else { return }
    center.addObserver(
      self, selector: #selector(screenChanged(_:)), name: NSWindow.didChangeScreenNotification,
      object: window)
    updateDisplayID()
  }

  // Two screens can have the same backing scale and different refresh rates.
  @objc private func screenChanged(_ notification: Notification) {
    updateDisplayID()
  }

  private func updateDisplayID() {
    guard let surface, let displayID = window?.screen?.directDisplayID else { return }
    surface.setDisplayID(displayID)
  }

  private func sizeSurface(to size: NSSize) {
    surface?.setSize(
      width: UInt32(size.width * backingScale), height: UInt32(size.height * backingScale))
  }

  /// How big one cell is in points, which is what the core divides a `resize_step` by.
  ///
  /// Points rather than the backing pixels the renderer answers in, because every dimension a
  /// config file names - `pane_padding`, `[font] size` - is points, and two length keys in one
  /// file that mean different things is a trap. The scale factor is read here for the same
  /// reason `setSize` writes it here: AppKit keeps it on the window, which the renderer has no
  /// business knowing about.
  public var cellPointSize: (width: Float, height: Float)? {
    guard let pixels = surface?.cellPixelSize else { return nil }
    let scale = Float(backingScale)
    guard scale > 0 else { return nil }
    return (Float(pixels.width) / scale, Float(pixels.height) / scale)
  }

  /// Sizes this pane's text, once there is something rendering it.
  ///
  /// Silently nothing before a surface is attached, which is the ordinary case at launch: the
  /// window applies the offset to every pane it has, and a pane whose bridge has not started
  /// yet gets it when `attach` runs.
  @discardableResult
  public func setFontSizeOffset(_ points: Int32) -> [String] {
    surface?.setFontSizeOffset(points) ?? []
  }

  /// Searches this pane for a needle, and `nil` ends the search.
  ///
  /// Silently nothing before a surface is attached, on the same terms as sizing the text: a
  /// pane whose bridge has not started has nothing to search, and refusing would be reporting a
  /// renderer problem for a pane with no renderer yet.
  @discardableResult
  public func search(_ needle: String?) -> [String] {
    surface?.search(needle) ?? []
  }

  /// Moves to the next match of this pane's search, or the previous one.
  public func navigateSearch(next: Bool) {
    surface?.navigateSearch(next: next)
  }

  /// Points this view at a pane, independently of what renders it.
  ///
  /// Separate because the two are separate: a view will eventually be re-pointed at a
  /// different pane without its surface changing. It also lets a test drive the whole
  /// keystroke path with no GPU, no window and no daemon behind it.
  public func attach(typeable: Bool) {
    isTypeable = typeable
  }

  public func tearDown() {
    if isCopyModeActive { exitCopyMode() }
    returnPrimaryToBottomOnAltExit = false
    surface?.onCopyModeScrollbar = nil
    linkMatches.end(.surfaceGone)
    isTypeable = false
    surface = nil
  }

  /// What this view does about its own bridge having exited.
  ///
  /// It stops typing into it. This surface is now a picture - libghostty paints its own
  /// "press any key to close the window" over it, and no key here will ever reach that -
  /// so every keystroke after this would reach a channel with nobody on the other end.
  ///
  /// Once, and only from typeable: a surface that was never a pane has nothing to stop.
  private func paneEnded(processAlive: Bool) {
    if isCopyModeActive { exitCopyMode() }
    returnPrimaryToBottomOnAltExit = false
    surface?.onCopyModeScrollbar = nil
    linkMatches.end(.surfaceGone)
    guard isTypeable else { return }
    isTypeable = false
    Core.warn(
      "pane.bridge.exited",
      [
        "process_alive": processAlive ? "true" : "false",
        "impact": "this pane renders whatever it last painted and takes no more keystrokes; "
          + "every other pane in the window is unaffected",
        "check": "a bridge.closed record from this pane's own bridge, which says why it "
          + "ended - most often the daemon no longer holds the pane",
      ])
    onProcessExited?(processAlive)
  }

  public override func setFrameSize(_ newSize: NSSize) {
    if newSize != frame.size { linkMatches.end(.reflowed) }
    super.setFrameSize(newSize)
    sizeSurface(to: newSize)
  }

  // No draw override. libghostty runs its own display link on its own renderer thread and
  // paints the layer it attached to this view, so a host that also calls
  // ghostty_surface_draw is a second painter racing the first.

  public override func keyDown(with event: NSEvent) {
    // Escape dismisses a pinned link card, and is the card's rather than the program's.
    if event.keyCode == 0x35, linkMatches.live?.pinned == true {
      linkMatches.end(.dismissed)
      return
    }
    if isCopyModeActive {
      copyModePressedKeys.insert(event.keyCode)
      handleCopyModeKey(event)
      return
    }
    if event.isARepeat
      && (Self.imageKeys.contains(event.keyCode) || copyModePressedKeys.contains(event.keyCode))
    {
      return
    }
    // A release outside Zeno never reaches a surface.
    if !event.isARepeat {
      Self.imageKeys.remove(event.keyCode)
      copyModePressedKeys.remove(event.keyCode)
    }
    // A key the type already holds is asked about even once the type declares none, so that its
    // repeats do not reach the input method either, whatever it composes.
    let isHeld = event.isARepeat && event.keyCode == Self.keyHeldByType
    if isHeld || (typeTakesKeys && !hasMarkedText()), isTypeable,
      typeTakes(event, quickTerminal: quickTerminal?.presentation)
    {
      Self.keyHeldByType = event.keyCode
      return
    }
    Self.keyHeldByType = nil
    if quickTerminal == nil, isTypeable, !hasMarkedText(), event.keyCode == 0x09,
      event.modifierFlags.intersection([.control, .option, .command, .shift]) == .control,
      ClipboardImage.containsImage(pasteboard),
      let target = Core.imagePasteTarget(
        key: event.zenoKeyEvent(action: "press", isComposing: false))
    {
      Self.imageKeys.insert(event.keyCode)
      pasteImage(target: target)
      return
    }
    // The input method gets the event first: while it is composing, the keystrokes belong
    // to it - they select candidates and build characters - and the pane must see only
    // what it commits. interpretKeyEvents calls back into insertText or setMarkedText.
    let wasComposing = hasMarkedText()
    committedText = nil
    interpretingKeyEvent = true
    interpretKeyEvents([event])
    interpretingKeyEvent = false
    // Once for the whole keystroke rather than on every callback inside it, and only while a
    // composition is or was showing: clearing one that never was would redraw the pane on
    // every key.
    if wasComposing || hasMarkedText() { showComposition() }

    guard isTypeable else { return }
    // All three signals travel together and the core picks between them. Choosing here
    // would be the shell deciding what a keystroke means, and choosing *both* - the
    // committed text and the encoded key - is the bug that made `hello` arrive as
    // `hheelllloo`.
    let toPane = routeKeyDown(
      event, wasComposing: wasComposing, committed: committedText, stillComposing: hasMarkedText(),
      quickTerminal: quickTerminal?.presentation)
    // Only keys the program got (SurfaceKeys.swift says why the surface gets them at all), so
    // a chord Zeno kept moves nothing in the pane.
    guard toPane else { return }
    surface?.pressKey(
      event, committed: committedText, composing: wasComposing || hasMarkedText())
  }

  /// Takes ctrl+return and ctrl+/ as keystrokes for the pane, as Ghostty's view does.
  ///
  /// AppKit offers a control chord to the window's views as a key equivalent before it is a
  /// keystroke at all. Ghostty's view claims ctrl+return there "to prevent the default context
  /// menu equivalent", and ctrl+/ as ctrl+_, because macOS beeps on ctrl+/ and never delivers
  /// it. Every other key equivalent goes on its way unchanged.
  public override func performKeyEquivalent(with event: NSEvent) -> Bool {
    guard event.type == .keyDown, window?.firstResponder === self,
      let equivalent = Self.paneEquivalent(of: event)
    else { return super.performKeyEquivalent(with: event) }
    // The menu first, because Zeno's chords are its items, and claiming the key here comes
    // before AppKit would have asked the menu: a `[keymap]` line binding either chord would
    // otherwise never fire.
    if NSApp?.mainMenu?.performKeyEquivalent(with: event) == true { return true }
    keyDown(with: equivalent)
    return true
  }

  /// The keystroke the pane gets for a key equivalent it claims, or nothing for one it leaves.
  private static func paneEquivalent(of event: NSEvent) -> NSEvent? {
    let flags = event.modifierFlags
    switch event.charactersIgnoringModifiers {
    case "\r" where flags.contains(.control):
      return event
    case "/" where flags.contains(.control) && flags.isDisjoint(with: [.shift, .command, .option]):
      return NSEvent.keyEvent(
        with: .keyDown, location: event.locationInWindow, modifierFlags: flags,
        timestamp: event.timestamp, windowNumber: event.windowNumber, context: nil,
        characters: "_", charactersIgnoringModifiers: "_", isARepeat: event.isARepeat,
        keyCode: event.keyCode)
    default:
      return nil
    }
  }

  public override func keyUp(with event: NSEvent) {
    if isCopyModeActive {
      copyModePressedKeys.remove(event.keyCode)
      return
    }
    if copyModePressedKeys.remove(event.keyCode) != nil { return }
    if Self.imageKeys.remove(event.keyCode) != nil { return }
    // Only reported when the pane asked for release events, which the encoder decides from
    // the mode profile. Sending it unconditionally is how a program that never asked ends
    // up with every keystroke twice.
    guard isTypeable else { return }
    routeKeyUp(event, isComposing: hasMarkedText(), quickTerminal: quickTerminal?.presentation)
    surface?.releaseKey(event)
  }

  public override func flagsChanged(with event: NSEvent) {
    // A modifier held changes what the surface does with the pointer, as it does in Ghostty.
    // Not mid-composition, where the modifiers belong to the input method.
    if isTypeable, !hasMarkedText() {
      surface?.changeModifiers(event)
      if let pointerPosition {
        refreshCapturedLink(at: pointerPosition, modifiers: event.modifierFlags)
      }
    }
    // Onward regardless: the window watches modifiers for the numbered chords, and an override
    // here that stopped the event would end those silently.
    super.flagsChanged(with: event)
  }

  /// A click into a window that is not key still picks the pane, rather than being spent
  /// activating the app. Fifteen panes make the alternative - click once to focus the window,
  /// again to pick the pane - a papercut on every switch back.
  public override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  // Web and custom link clicks belong to the host even while a program has the mouse. Other
  // buttons and movements reach both the surface and the pane's daemon.
  //
  // The surface sees the pane's real byte stream, so it knows the program's modes: a drag over
  // a program that asked for the mouse is a report rather than a selection, and what the
  // surface writes for it is dropped by the bridge. The program gets its report from the
  // daemon, which holds the same modes and applies them - shift included, so a shift-drag
  // selects even there, unless the program asked to be sent shift-clicks (XTSHIFTESCAPE),
  // which both read from the same bytes.

  public override func mouseDown(with event: NSEvent) {
    takeKeyboard()
    onClick?()
    // Its release may have gone elsewhere, as to a dialog that opened meanwhile.
    rowPress = nil
    let point = flipped(event)
    if beginFilePress(event, at: point) { return }
    let stale =
      event.modifierFlags.contains(.command) && !isCurrent(capturedLink)
      ? capturedLink : nil
    refreshCapturedLink(at: point, modifiers: event.modifierFlags)
    if let captured = stale ?? capturedLink {
      pressedLink = captured
      pressedLinkCell = pointerCell(at: point)
      linkPressDragged = false
      return
    }
    beginRowPress(event, at: point)
    button(event, 0, pressed: true)
  }

  public override func mouseUp(with event: NSEvent) {
    if let press = filePress {
      filePress = nil
      // Let go before the files were found: a drag that never started, and no click.
      if press.dragging != nil { return }
      button(press.down, 0, pressed: true)
    }
    if let press = rowPress {
      rowPress = nil
      // Where it was pressed, since the surface would select text up to anywhere else.
      button(press.down, 0, pressed: false)
      return
    }
    if let pressedLink {
      self.pressedLink = nil
      defer { refreshLinkIfOwed() }
      let point = flipped(event)
      refreshCapturedLink(at: point, modifiers: event.modifierFlags)
      if !linkPressDragged, event.modifierFlags.contains(.command),
        bounds.contains(convert(event.locationInWindow, from: nil)),
        isCurrent(pressedLink), surface?.linkMatch(at: point) == pressedLink.match
      {
        switch pressedLink.match {
        case .url(let link): onOpenLink?(link)
        case .custom(let match): onCustomLinkClick?(match)
        }
      }
      return
    }
    button(event, 0, pressed: false)
  }

  public override func rightMouseDown(with event: NSEvent) {
    // Not consumed is libghostty leaving the click to the host, and AppKit then asks
    // `menu(for:)`. Consumed is a program that asked for the mouse, which gets the click and
    // no menu opens - Ghostty's rule, so a right-click means here what it means there.
    if !button(event, 1, pressed: true) { super.rightMouseDown(with: event) }
  }

  /// The pane's context menu, for a right-click libghostty left to the host or a ctrl-click.
  ///
  /// A ctrl-click is the platform's right-click, except over a program that asked for the
  /// mouse: AppKit asks this before any mouse event, so answering would take the click from a
  /// program that can do something with it. Ghostty draws the line in the same place.
  ///
  /// Showing a menu also asks for the keyboard here, as a left click does. Copy and Paste act
  /// on the pane with the keyboard, and a Paste chosen from this pane's menu has to land here.
  public override func menu(for event: NSEvent) -> NSMenu? {
    switch event.type {
    case .rightMouseDown:
      break
    case .leftMouseDown:
      guard event.modifierFlags.contains(.control), surface?.mouseCaptured != true else {
        return nil
      }
    default:
      return nil
    }
    guard let menu = onMenu?() else { return nil }
    takeKeyboard()
    onClick?()
    return menu
  }

  /// Takes the keyboard from whatever view had it, as Ghostty's own surface view does on a click.
  ///
  /// `onClick` asks the core for this pane, and the core moves the keyboard here when it
  /// publishes the change - but a click on the pane that already has it changes nothing, so
  /// nothing is published, and a keyboard the agent list or a banner had taken stayed there
  /// (kan a_2vDjJE0Sg). Keys reach the pane the core names whichever surface is first
  /// responder, so taking it ahead of the core cannot send them anywhere else.
  private func takeKeyboard() {
    guard let window, window.firstResponder !== self else { return }
    window.makeFirstResponder(self)
  }

  public override func rightMouseUp(with event: NSEvent) {
    if !button(event, 1, pressed: false) { super.rightMouseUp(with: event) }
  }

  public override func otherMouseDown(with event: NSEvent) {
    button(event, event.buttonNumber, pressed: true)
  }

  public override func otherMouseUp(with event: NSEvent) {
    button(event, event.buttonNumber, pressed: false)
  }

  public override func mouseMoved(with event: NSEvent) { moved(event) }
  public override func mouseExited(with event: NSEvent) {
    linkMatches.pointerLeft()
    pointerPosition = nil
    surfaceHoverLink = nil
    capturedLink = nil
  }
  public override func mouseDragged(with event: NSEvent) {
    if filePress != nil {
      dragFilePress(event)
    } else if rowPress != nil {
      dragRowPress(event)
    } else {
      moved(event)
    }
  }
  public override func rightMouseDragged(with event: NSEvent) { moved(event) }
  public override func otherMouseDragged(with event: NSEvent) { moved(event) }

  /// Asks for `mouseMoved` with no button held, which AppKit sends only to a view that tracks
  /// it. Ghostty's options: the visible rect, so a pane half behind the sidebar is not reported
  /// through it, and always, because a program asking for motion gets it whether or not this
  /// window is key.
  public override func updateTrackingAreas() {
    trackingAreas.forEach(removeTrackingArea)
    addTrackingArea(
      NSTrackingArea(
        rect: bounds,
        options: [.mouseMoved, .mouseEnteredAndExited, .inVisibleRect, .activeAlways], owner: self))
    super.updateTrackingAreas()
  }

  /// Hands a button to the surface and then to the pane's daemon, and says whether the surface
  /// consumed it.
  @discardableResult
  private func button(_ event: NSEvent, _ number: Int, pressed: Bool) -> Bool {
    // The position first, because a button event is about wherever the pointer already is and
    // libghostty holds that separately - a press reported without one starts the selection at
    // the last place the pointer was seen.
    let consumed =
      surface?.mouseButton(
        number, pressed: pressed, modifiers: event.modifierFlags,
        at: flipped(event)) ?? false
    if number == 0 { leftButtonIsDown = pressed }
    report(event, pressed ? .press : .release)
    refreshLinkIfOwed()
    return consumed
  }

  private func moved(_ event: NSEvent) {
    let point = flipped(event)
    surface?.mouseMoved(to: point, modifiers: event.modifierFlags)
    refreshCapturedLink(at: point, modifiers: event.modifierFlags)
    if let pressedLink {
      if event.type == .leftMouseDragged {
        if let pressedLinkCell {
          linkPressDragged = linkPressDragged || pointerCell(at: point) != pressedLinkCell
        } else if surface?.linkMatch(at: point) != pressedLink.match {
          linkPressDragged = true
        }
      }
      return
    }
    report(event, .motion)
    refreshLinkIfOwed()
  }

  /// Shows what the new link rules make of the text under a still pointer, so that the next click
  /// opens it.
  ///
  /// Never through `report`: a config reload is not the person using the pane. Left owed while
  /// this window is not key, since the config is usually edited in another app and a preview there
  /// would show behind it, and while looking would show a hidden pointer or extend a drag.
  private func refreshLinkIfOwed() {
    guard linkRefreshOwed, windowIsKey, seen, !pointerHidden, !leftButtonIsDown,
      pressedLink == nil, filePress == nil, let surface, let point = stillPointer()
    else { return }
    linkRefreshOwed = false
    if surface.mouseCaptured {
      refreshCapturedLink(at: point, modifiers: heldModifiers())
    } else {
      surface.refreshPointer(at: point, modifiers: heldModifiers())
    }
  }

  /// Where the pointer is over this pane, or nil when it is elsewhere.
  ///
  /// Asked of the window, because the last event's position is out of date for a pane that was off
  /// screen while the pointer moved.
  private func stillPointer() -> NSPoint? {
    guard let window else { return pointerPosition }
    let location = window.mouseLocationOutsideOfEventStream
    guard let content = window.contentView,
      content.hitTest(content.superview?.convert(location, from: nil) ?? location) === self
    else { return nil }
    return flipped(location)
  }

  private func refreshCapturedLink(at point: NSPoint, modifiers: NSEvent.ModifierFlags) {
    pointerPosition = point
    guard modifiers.contains(.command), let surface, surface.mouseCaptured,
      let match = surface.linkMatch(at: point)
    else {
      capturedLink = nil
      return
    }
    if let shown = capturedLink, shown.match == match, isCurrent(shown),
      // Output or a scroll may have ended the card with its match still under the pointer.
      !shown.hasCard || linkMatches.live != nil
    {
      return
    }
    switch match {
    case .url(let link) where LinkPolicy.isWebLink(link):
      capturedLink = CapturedLink(match: match, preview: link.url, revision: nil)
    case .custom(let custom):
      let hasCard = hoverCard(custom)
      capturedLink = CapturedLink(
        match: match, preview: hasCard ? nil : Core.linkPreview(custom),
        revision: surface.linkRuleRevision, hasCard: hasCard)
    case .url:
      capturedLink = nil
    }
  }

  private func isCurrent(_ link: CapturedLink?) -> Bool {
    guard let link else { return false }
    return link.revision == nil || link.revision == surface?.linkRuleRevision
  }

  private func showHoveredLink() {
    let captured = isCurrent(capturedLink)
    pointerShape = captured ? .link : surfacePointerShape
    onHoverLink?(captured ? capturedLink?.preview : surfaceHoverLink)
  }

  private func pointerCell(at point: NSPoint) -> NSPoint? {
    guard let cell = surface?.cellPixelSize else { return nil }
    let padding = surface?.padding ?? 0
    return NSPoint(
      x: floor((point.x - padding) * backingScale / CGFloat(cell.width)),
      y: floor((point.y - padding) * backingScale / CGFloat(cell.height)))
  }

  private func report(_ event: NSEvent, _ action: Core.Mouse.Action) {
    guard isTypeable, let button = Self.reportedButton(event) else { return }
    let (x, y) = pixels(event)
    onPointer?(
      .mouse(
        Core.Mouse(
          action: action, button: button, modifiers: event.modifierFlags.zenoNames, x: x, y: y)
      ))
  }

  /// The button a pane's daemon is told about: the one pressed or released, or for a drag the
  /// one held.
  ///
  /// Nil for the buttons past the middle one. A terminal reports only three, and a back button
  /// sent as "none" would be a lie a program could act on - motion while a button is held
  /// reported as motion with nothing held.
  private static func reportedButton(_ event: NSEvent) -> Core.Mouse.Button? {
    switch event.type {
    // Spelled out, because a bare `.none` here is the optional's nil.
    case .mouseMoved: Core.Mouse.Button.none
    case .leftMouseDown, .leftMouseUp, .leftMouseDragged: .left
    case .rightMouseDown, .rightMouseUp, .rightMouseDragged: .right
    default: event.buttonNumber == 2 ? .middle : nil
    }
  }

  /// Where an event landed, measured from this view's top left.
  ///
  /// AppKit measures this view from the bottom left and the surface measures itself from the
  /// top left, so an unflipped position selects the mirror image of the drag.
  private func flipped(_ event: NSEvent) -> NSPoint { flipped(event.locationInWindow) }

  private func flipped(_ locationInWindow: NSPoint) -> NSPoint {
    let point = convert(locationInWindow, from: nil)
    return NSPoint(x: point.x, y: frame.height - point.y)
  }

  /// Where an event landed in the pixels a pane's daemon measures its terminal in: backing
  /// pixels, from the top left of its text.
  ///
  /// From the text rather than the view's edge, because the terminal's size is what its cells
  /// cover, as libghostty sizes it. Ghostty counts a position over the padding as the nearest
  /// cell and one off the surface as outside it, and the daemon's encoder knows only the
  /// cells, so a position over the padding is moved onto them here and one off the view is
  /// left for the encoder's own rules about the world outside a terminal.
  private func pixels(_ event: NSEvent) -> (x: Double, y: Double) {
    let scale = backingScale
    let at = flipped(event)
    let inset = surface?.padding ?? 0
    var x = Double((at.x - inset) * scale)
    var y = Double((at.y - inset) * scale)
    if bounds.contains(convert(event.locationInWindow, from: nil)),
      let text = surface?.textPixelSize
    {
      x = min(max(0, x), Double(text.width) - 1)
      y = min(max(0, y), Double(text.height) - 1)
    }
    return (x, y)
  }

  public override func scrollWheel(with event: NSEvent) {
    linkMatches.end(.scrolled)
    // Built as Ghostty's own view builds it, precise deltas doubled included, so a pane scrolls
    // as far here as it would there.
    let precise = event.hasPreciseScrollingDeltas
    let scale = precise ? 2.0 : 1.0
    let dx = Double(event.scrollingDeltaX) * scale
    let dy = Double(event.scrollingDeltaY) * scale
    let momentum = scrollMomentum(event.momentumPhase)
    surface?.scroll(dx: dx, dy: dy, precise: precise, momentum: momentum)

    // The surface has scrolled its own history, or answered as the pane's modes say, and what
    // it wrote back is dropped. The program in the pane is owed the same gesture, and only its
    // daemon may write to it. The renderer check has no daemon to tell.
    guard isTypeable else { return }
    let (x, y) = pixels(event)
    onPointer?(
      .wheel(
        Core.Wheel(
          dx: dx, dy: dy, precise: precise, momentum: momentum,
          modifiers: event.modifierFlags.zenoNames, x: x, y: y)))
  }

  /// The clipboard, on its way to the pane.
  ///
  /// Reached through the responder chain from the Edit menu's ⌘V rather than by matching
  /// the chord in `keyDown`, because that is how macOS decides what ⌘V means - it honors a
  /// remapped shortcut, and it keeps working when the key equivalent is not the one we
  /// assumed.
  ///
  /// Not an override: `paste(_:)` is an action `NSResponder` dispatches by selector rather
  /// than a method `NSView` declares, so this declares it.
  @objc public func paste(_ sender: Any?) {
    if isCopyModeActive { exitCopyMode() }
    if let text = pasteboard.string(forType: .string) {
      if let quickTerminal {
        Core.quickTerminalInput(.paste(text), presentation: quickTerminal.presentation)
      } else {
        Core.paste(text: text)
      }
    } else if ClipboardImage.containsImage(pasteboard) {
      pasteImage(target: quickTerminal?.pane)
    } else {
      Core.debug(
        "input.paste.empty", ["impact": "nothing was sent; the clipboard has no text or image"])
    }
  }

  private func pasteImage(target: PaneKey? = nil) {
    do {
      let id = try Core.prepareImagePaste(target: target)
      guard let image = ClipboardImage.read(from: pasteboard) else {
        Core.completeImagePaste(id: id, error: "the clipboard image is no longer available")
        return
      }
      switch image {
      case .png(let data):
        Core.completeImagePaste(id: id, png: data)
      case .tiff:
        Task {
          let result = await Task.detached(priority: .userInitiated) {
            Result { try image.encoded() }
          }.value
          switch result {
          case .success(let data): Core.completeImagePaste(id: id, png: data)
          case .failure(let error):
            Core.completeImagePaste(
              id: id, error: (error as? ImagePasteFailure)?.reason ?? error.localizedDescription)
          }
        }
      }
    } catch {
      ImagePasteFailure.show(
        (error as? ImagePasteFailure)?.reason ?? error.localizedDescription, in: window)
    }
  }

  /// What is selected in this pane, on its way to the clipboard.
  ///
  /// Reached through the responder chain from the Edit menu, for the reason paste is: that is
  /// how macOS decides what ⌘C means, and it keeps working when somebody has rebound it.
  ///
  /// A pane with nothing selected copies nothing rather than clearing the clipboard, which is
  /// what every other terminal does and what anyone who mistyped the chord expects.
  @objc public func copy(_ sender: Any?) {
    guard let selected = surface?.selectedText, !selected.isEmpty else {
      Core.debug(
        "selection.empty",
        ["impact": "nothing was copied; the clipboard still holds whatever it held"])
      return
    }
    pasteboard.clearContents()
    pasteboard.setString(selected, forType: .string)
    Core.debug("selection.copied", ["bytes": String(selected.utf8.count)])
    if isCopyModeActive { exitCopyMode() }
  }

  public var hasSelection: Bool { selectedText?.isEmpty == false }

  var selectedText: String? { surface?.selectedText }

  public var canPaste: Bool {
    pasteboard.string(forType: .string) != nil || ClipboardImage.containsImage(pasteboard)
  }

  /// Greys out an Edit item that would do nothing.
  ///
  /// AppKit enables an item as soon as something in the responder chain implements it, so
  /// without this Copy looks available in a pane with nothing selected and then does nothing
  /// when pressed. A menu that lies about what it can do is the same failure as a window that
  /// lies about being typeable, one order of magnitude smaller.
  public func validateMenuItem(_ item: NSMenuItem) -> Bool {
    switch item.action {
    case #selector(copy(_:)):
      return hasSelection
    case #selector(paste(_:)):
      return canPaste
    default:
      // Anything else in the chain answers for itself; a view that claimed on their behalf
      // would grey out items it knows nothing about.
      return true
    }
  }

  /// Carries out one of Ghostty's surface-local binding actions on this pane.
  public func perform(_ action: SurfaceAction) {
    guard let refused = surface?.perform(action), !refused.isEmpty else { return }
    Core.debug(
      "surface.action.not_performed",
      [
        "action": refused.joined(separator: ","),
        "impact": "nothing moved; ordinary when there was nowhere to move to, such as no prompt "
          + "above the first",
        "check": "if it never works, whether a libghostty re-pin renamed the action",
      ])
  }

  /// A surface is focused only while it has the keyboard in a key window, as in Ghostty. The
  /// focused one's display link fires every frame, which is a cost for a window nobody is using.
  public func apply(windowIsKey key: Bool) {
    windowIsKey = key
    surface?.setFocus(key && window?.firstResponder === self)
    refreshLinkIfOwed()
  }

  /// libghostty stops drawing a surface only when told it cannot be seen.
  public func apply(windowIsVisible visible: Bool) {
    changeSeen { windowIsVisible = visible }
  }

  /// A parked pane is in a hidden view inside a window that may well be visible, so its window
  /// being seen says nothing about it: without this it drew at full rate for nobody.
  public func apply(parked: Bool) {
    if parked { linkMatches.end(.tabHidden) }
    changeSeen { self.parked = parked }
  }

  /// A covered pane is in the tab on screen, hidden under a group's conversation, so it is
  /// drawn for nobody as a parked one would be.
  public func apply(covered: Bool) {
    if covered { linkMatches.end(.tabHidden) }
    changeSeen { self.covered = covered }
  }

  private func changeSeen(_ change: () -> Void) {
    let before = seen
    change()
    guard seen != before else { return }
    surface?.setOcclusion(visible: seen)
    if seen, linkRefreshOwed {
      // A pane coming back is told before it is laid out, so where the pointer is in it is not
      // known until the next turn.
      Task { [weak self] in self?.refreshLinkIfOwed() }
    }
  }

  public override func becomeFirstResponder() -> Bool {
    surface?.setFocus(windowIsKey)
    return true
  }

  public override func resignFirstResponder() -> Bool {
    surface?.setFocus(false)
    return true
  }
}

/// Input method support.
///
/// Without this, composing scripts are unusable: dead keys, pinyin, kana and every
/// candidate window need somewhere to put text that is not finished yet. AppKit routes all
/// of it through this protocol. Zeno sends nothing until the method says it is done, and
/// meanwhile the surface draws the composition at the pane's cursor, where the candidate
/// window opens beside it, as in Ghostty.
extension SurfaceView: @preconcurrency NSTextInputClient {
  public func insertText(_ string: Any, replacementRange: NSRange) {
    let wasComposing = hasMarkedText()
    markedText = NSMutableAttributedString()
    if wasComposing, !interpretingKeyEvent { showComposition() }
    let text =
      switch string {
      case let attributed as NSAttributedString: attributed.string
      case let plain as String: plain
      default: ""
      }
    guard !text.isEmpty else { return }
    guard interpretingKeyEvent else {
      // Non-key text (dictation, character picker, macOS Services) leaves copy mode first.
      if isCopyModeActive { exitCopyMode() }
      // Not from a keystroke at all - a menu, a service, a character picker. Nothing else
      // is going to send this, so it goes now.
      if let quickTerminal {
        Core.quickTerminalInput(.text(text), presentation: quickTerminal.presentation)
      } else {
        Core.send(text: text)
      }
      return
    }
    committedText = (committedText ?? "") + text
  }

  public func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
    switch string {
    case let attributed as NSAttributedString:
      markedText = NSMutableAttributedString(attributedString: attributed)
    case let plain as String: markedText = NSMutableAttributedString(string: plain)
    default: break
    }
    // Inside a keystroke `keyDown` shows it once the keystroke is done. Outside one - a layout
    // switched mid-composition - nothing else will.
    if !interpretingKeyEvent {
      if isCopyModeActive { exitCopyMode() }
      showComposition()
    }
  }

  public func unmarkText() {
    guard hasMarkedText() else { return }
    markedText = NSMutableAttributedString()
    if !interpretingKeyEvent { showComposition() }
  }

  public func hasMarkedText() -> Bool {
    markedText.length > 0
  }

  public func markedRange() -> NSRange {
    markedText.length > 0
      ? NSRange(location: 0, length: markedText.length) : NSRange(location: NSNotFound, length: 0)
  }

  public func selectedRange() -> NSRange {
    NSRange(location: NSNotFound, length: 0)
  }

  public func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?)
    -> NSAttributedString?
  { nil }

  public func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }

  /// Where the input method should put its candidate window: on the pane's cursor, so it
  /// opens beside the text being composed. The view itself before there is a surface to ask.
  public func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
    guard let window else { return .zero }
    guard let surface else { return window.convertToScreen(convert(bounds, to: nil)) }
    let scale = window.backingScaleFactor
    let cellWidth = Double(surface.cellPixelSize?.width ?? 0) / scale
    let rect = Self.candidateRect(
      cursor: surface.cursorCell, range: range, cellWidth: cellWidth, height: bounds.height)
    return window.convertToScreen(convert(rect, to: nil))
  }

  public func characterIndex(for point: NSPoint) -> Int { 0 }

  /// The cursor's cell, as the surface measures it from its top left, in this view's own
  /// coordinates from the bottom left.
  ///
  /// An empty range is an insertion point rather than text - dictation asks with one to place
  /// its microphone - so it is a line at the range's position rather than a cell, as Ghostty
  /// answers it.
  static func candidateRect(cursor: NSRect, range: NSRange, cellWidth: Double, height: Double)
    -> NSRect
  {
    var x = cursor.minX
    var width = cursor.width
    if range.length == 0, width > 0 {
      width = 0
      x += cellWidth * Double(range.location)
    }
    return NSRect(x: x, y: height - cursor.minY, width: width, height: cursor.height)
  }

  /// Hands the composition to the surface to draw, or clears it when there is none.
  private func showComposition() {
    surface?.setPreedit(hasMarkedText() ? markedText.string : nil)
  }
}

// Files dropped from the Finder or out of a pane. The core types their paths escaped, copying the
// files first when the pane is on another machine, or hands them to a pane's type that takes them.
extension SurfaceView {
  /// The paths of the files a drag carries, in the order it carries them.
  static func droppedPaths(_ pasteboard: NSPasteboard) -> [String] {
    (pasteboard.pasteboardItems ?? []).compactMap { item in
      guard let plist = item.propertyList(forType: .fileURL),
        let url = NSURL(pasteboardPropertyList: plist, ofType: .fileURL) as URL?,
        url.isFileURL
      else { return nil }
      return url.path
    }
  }

  public override func draggingEntered(_ info: NSDraggingInfo) -> NSDragOperation {
    acceptsDrop(info) ? .copy : []
  }

  public override func draggingUpdated(_ info: NSDraggingInfo) -> NSDragOperation {
    acceptsDrop(info) ? .copy : []
  }

  public override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
    let cell = dropCell(info)
    guard !holdsRows || cell != nil else { return false }
    let files = paneFiles(info)
    if !files.isEmpty {
      guard isTypeable, let onPaneFilesDropped else { return false }
      if isCopyModeActive { exitCopyMode() }
      onPaneFilesDropped(files, cell)
      return true
    }
    let paths = Self.droppedPaths(info.draggingPasteboard)
    guard isTypeable, !paths.isEmpty, let onFilesDropped else { return false }
    if isCopyModeActive { exitCopyMode() }
    onFilesDropped(paths, cell)
    return true
  }

  private func acceptsDrop(_ info: NSDraggingInfo) -> Bool {
    let cell = dropCell(info)
    guard isTypeable, !holdsRows || cell != nil else { return false }
    if !paneFiles(info).isEmpty {
      // Back where it started is a drag somebody thought better of.
      let cameFromHere = info.draggingSource as? NSView === self
      let isAtItsOrigin =
        switch dragOrigin {
        case .row(let row): cell?.row == row
        case .link(let link): fileLink(at: flipped(info.draggingLocation)) == link
        case nil: false
        }
      return onPaneFilesDropped != nil && !(cameFromHere && isAtItsOrigin)
    }
    return onFilesDropped != nil && !Self.droppedPaths(info.draggingPasteboard).isEmpty
  }

  /// The cell that files are dragged over, in a pane that holds rows and takes them.
  private func dropCell(_ info: NSDraggingInfo) -> Cell? {
    guard holdsRows, takesDrops, let cell = pointerCell(at: flipped(info.draggingLocation))
    else { return nil }
    return Cell(row: max(0, Int(cell.y)), column: max(0, Int(cell.x)))
  }

  /// Only from this app: another one could write the same type and name any file.
  private func paneFiles(_ info: NSDraggingInfo) -> [PaneFile] {
    cameFromThisApp(info) ? FileDrag.files(on: info.draggingPasteboard) : []
  }
}

// Files dragged out of a pane by the links that name them.
extension SurfaceView: NSDraggingSource {
  private static let dragStartsAfterPoints: CGFloat = 3

  /// The `file://` link a program put on the cell here.
  private func fileLink(at point: NSPoint) -> String? {
    guard case .url(let link) = surface?.linkMatch(at: point), link.kind == .hyperlink,
      link.url.hasPrefix("file://")
    else { return nil }
    return link.url
  }

  /// The links to drag with a press on `link`: all those selected when it is one of them, else
  /// itself alone.
  private func linksToDrag(with link: String, at point: NSPoint) -> [String] {
    guard let surface, let cells = surface.selectedCells, let text = surface.selectedText,
      let grid = surface.copyGridInfo(), let pressed = pointerCell(at: point),
      let size = surface.cellPixelSize
    else { return [link] }
    let top = grid.historyRow(grid.viewportTopRow)
    let selected = FileDrag.links(
      with: Int(pressed.y) * Int(grid.cols) + Int(pressed.x),
      in: FileDrag.Selection(
        cells: cells, columns: Int(grid.cols), rowsOnScreen: Int(grid.rows), text: text,
        textOf: surface.text(ofCells:asBlock:)),
      row: {
        surface.readRowCells(historyRow: top + UInt64($0), maxCols: Int(grid.cols)).codepoints
      },
      link: { row, column in
        self.fileLink(
          at: NSPoint(
            x: surface.padding + (CGFloat(column) + 0.5) * CGFloat(size.width) / self.backingScale,
            y: surface.padding + (CGFloat(row) + 0.5) * CGFloat(size.height) / self.backingScale))
      })
    return selected.contains(link) ? selected : [link]
  }

  /// Whether the press is on a file's link, and so kept from the surface for now.
  private func beginFilePress(_ event: NSEvent, at point: NSPoint) -> Bool {
    filePress = nil
    guard event.modifierFlags.contains(.command), let findFiles, let link = fileLink(at: point)
    else { return false }
    filePress = FilePress(down: event, point: point)
    dragOrigin = .link(link)
    // Asked now rather than once the drag starts, since a machine far away takes a while to say.
    findFiles(linksToDrag(with: link, at: point)) { [weak self] found in
      guard let self, filePress?.down === event else { return }
      filePress?.found = found
      if let dragging = filePress?.dragging { startFileDrag(dragging) }
      let then = whenFilesAreFound
      whenFilesAreFound = nil
      then?()
    }
    return true
  }

  private func dragFilePress(_ event: NSEvent) {
    guard let press = filePress else { return }
    let point = flipped(event)
    guard
      press.dragging != nil
        || hypot(point.x - press.point.x, point.y - press.point.y) > Self.dragStartsAfterPoints
    else { return }
    filePress?.dragging = event
    startFileDrag(event)
  }

  private func startFileDrag(_ event: NSEvent) {
    guard let press = filePress, let found = press.found, !press.isRefused else { return }
    switch found {
    case .failure(let failure):
      filePress?.isRefused = true
      failure.show(
        title: "This file cannot be dragged", in: window, loggedAs: "file_drag.refused")
    case .success(let files):
      filePress = nil
      drag(files, from: press.point, event)
    }
  }

  private func drag(_ files: [PaneFile], from point: NSPoint, _ event: NSEvent) {
    let items = files.enumerated().map { index, file in
      let item = NSDraggingItem(pasteboardWriter: FileDrag.writer(for: file))
      let picture = FileDrag.picture(of: file)
      item.setDraggingFrame(
        NSRect(
          x: point.x + 8, y: frame.height - point.y - 12 - CGFloat(index) * 26,
          width: picture.size.width, height: picture.size.height), contents: picture)
      return item
    }
    beginDrag(self, items, event)
  }

  /// Asks for the file of the row under a plain press. With any key held, or on a second click, a
  /// drag selects text.
  private func beginRowPress(_ event: NSEvent, at point: NSPoint) {
    let keys: NSEvent.ModifierFlags = [.command, .control, .option, .shift]
    guard holdsRows, event.clickCount == 1, event.modifierFlags.isDisjoint(with: keys),
      let findRowFile, let cell = pointerCell(at: point), cell.y >= 0
    else { return }
    rowPress = RowPress(down: event, point: point, row: Int(cell.y))
    findRowFile(Int(cell.y)) { [weak self] found in
      guard let self, rowPress?.down === event else { return }
      rowPress?.found = found
      if let dragging = rowPress?.dragging { startRowDrag(dragging) }
      let then = whenFilesAreFound
      whenFilesAreFound = nil
      then?()
    }
  }

  private func dragRowPress(_ event: NSEvent) {
    guard let press = rowPress else { return }
    let point = flipped(event)
    if press.dragging == nil {
      let moved = hypot(point.x - press.point.x, point.y - press.point.y)
      guard moved > Self.dragStartsAfterPoints else { return }
      if press.found == nil {
        afterRowWait { [weak self] in
          guard let self, rowPress?.down === press.down, rowPress?.found == nil else { return }
          selectFromRowPress()
        }
      }
    }
    rowPress?.dragging = event
    startRowDrag(event)
  }

  private func startRowDrag(_ event: NSEvent) {
    guard let press = rowPress, let found = press.found, !press.isRefused else { return }
    switch found {
    case .failure(let failure):
      rowPress?.isRefused = true
      failure.show(
        title: "This file cannot be dragged", in: window, loggedAs: "file_drag.refused")
    case .success(let files) where files.isEmpty:
      selectFromRowPress()
    case .success(let files):
      rowPress = nil
      dragOrigin = .row(press.row)
      // The drag takes the release, which the surface waits for.
      button(press.down, 0, pressed: false)
      drag(files, from: press.point, event)
    }
  }

  /// Gives the surface the movement kept from it, which selects text from the press on.
  private func selectFromRowPress() {
    guard let press = rowPress else { return }
    rowPress = nil
    if let dragging = press.dragging { moved(dragging) }
  }

  /// Calls `then` once the files of the press under way are found, and says whether it will.
  func whenFilesAreFound(_ then: @escaping @MainActor () -> Void) -> Bool {
    let isLookedFor =
      filePress.map { $0.found == nil } ?? rowPress.map { $0.found == nil } ?? false
    guard isLookedFor else { return false }
    whenFilesAreFound = then
    return true
  }

  public func draggingSession(
    _ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext
  ) -> NSDragOperation { .copy }

  /// ⌘ is held to start the drag, and would otherwise ask for a move.
  public func ignoreModifierKeys(for session: NSDraggingSession) -> Bool { true }

  public func draggingSession(
    _ session: NSDraggingSession, endedAt point: NSPoint, operation: NSDragOperation
  ) {
    dragOrigin = nil
  }
}

// Keyboard copy mode: intercepts keys while active and drives the core state machine.
extension SurfaceView {
  /// Sentinel row sent by `zeno-core` (`LIVE_BOTTOM`) to return the viewport to live output.
  private static let copyModeLiveBottom = UInt64(UInt32.max)

  var copyModePadding: Double { surface?.padding ?? 2 }
  var copyModeRows: UInt16 { surface?.copyGridInfo()?.rows ?? 0 }

  private func copyStep(
    pane: PaneKey, grid: CopyGridInfo, kind: Zeno_CopyModeStep.OneOf_Kind
  ) -> CopyModeStepResult? {
    Core.speaking(for: shellWindowName) { Core.copyModeStep(pane: pane, grid: grid, kind: kind) }
  }

  public func toggleCopyMode() {
    if isCopyModeActive { exitCopyMode() } else { enterCopyMode() }
  }

  public func enterCopyMode() {
    guard !isCopyModeActive, let surface, let pane = copyModePane,
      let grid = surface.copyGridInfo(), grid.cols > 0, grid.rows > 0
    else { return }
    unmarkText()
    guard case .effect(let effect) = copyStep(pane: pane, grid: grid, kind: .enter(true)),
      effect.active
    else { return }
    isCopyModeActive = true
    surface.onCopyModeScrollbar = { [weak self] in self?.syncCopyMode(clampToViewport: false) }
    applyCopyModeEffect(effect, in: grid, on: surface)
  }

  public func exitCopyMode() {
    guard isCopyModeActive else { return }
    isCopyModeActive = false
    let currentSurface = surface
    currentSurface?.onCopyModeScrollbar = nil
    currentSurface?.clearSelection()
    if let pane = copyModePane {
      let empty = CopyGridInfo(
        cols: 0, rows: 0, totalRows: 0, viewportTopRow: 0, rowsTrimmed: 0,
        cursorCol: 0, cursorRow: 0, isAlternateScreen: false)
      let grid = currentSurface?.copyGridInfo() ?? empty
      let step = copyStep(pane: pane, grid: grid, kind: .exit(true))
      if case .effect(let effect) = step, let currentSurface {
        finishCopyModeExit(scrollToRow: effect.scrollToRow, in: grid, on: currentSurface)
      }
    }
    onCopyModeChanged?(nil)
  }

  public func syncCopyMode(clampToViewport: Bool) {
    guard isCopyModeActive, let surface, let pane = copyModePane,
      let grid = surface.copyGridInfo(),
      case .effect(let effect) = copyStep(
        pane: pane, grid: grid, kind: .syncClampToViewport(clampToViewport))
    else { return }
    if clampToViewport, !grid.isAlternateScreen {
      returnPrimaryToBottomOnAltExit = false
    }
    applyCopyModeEffect(effect, in: grid, on: surface)
  }

  private func handleCopyModeKey(_ event: NSEvent) {
    guard let surface, let pane = copyModePane, let grid = surface.copyGridInfo() else {
      exitCopyMode()
      return
    }
    let key = event.zenoKeyEvent(
      action: event.isARepeat ? "repeated" : "press", isComposing: false)
    var step = copyStep(pane: pane, grid: grid, kind: .key(key))
    var reads = 0
    while case .needRow(let rowIndex) = step, reads < 70 {
      reads += 1
      let (codepoints, flags) = surface.readRowCells(
        historyRow: grid.historyRow(rowIndex), maxCols: Int(grid.cols))
      var wireRow = Zeno_CopyModeRow()
      wireRow.screenRow = rowIndex
      wireRow.codepoints = codepoints
      wireRow.flags = Data(flags)
      step = copyStep(pane: pane, grid: grid, kind: .row(wireRow))
    }
    if case .effect(let effect) = step { applyCopyModeEffect(effect, in: grid, on: surface) }
  }

  /// Scrolls to `row` and corrects once when scrollback trimmed rows between reading `grid` and
  /// calling `scrollToRow`, which shifts every screen row index down by the trimmed delta.
  private func scrollCopyMode(to row: UInt64, in grid: CopyGridInfo, on surface: any PaneSurface) {
    if !grid.isAlternateScreen {
      returnPrimaryToBottomOnAltExit = false
    }
    surface.scrollToRow(row)
    guard row != Self.copyModeLiveBottom, !grid.isAlternateScreen,
      let after = surface.copyGridInfo(),
      !after.isAlternateScreen,
      after.cols == grid.cols,
      after.rows == grid.rows,
      after.rowsTrimmed > grid.rowsTrimmed
    else { return }
    let targetHistoryRow = grid.historyRow(row)
    let shifted = targetHistoryRow > after.rowsTrimmed ? targetHistoryRow - after.rowsTrimmed : 0
    let maxVp = after.totalRows > UInt64(after.rows) ? after.totalRows - UInt64(after.rows) : 0
    let corrected = min(shifted, maxVp)
    if corrected != after.viewportTopRow {
      surface.scrollToRow(corrected)
    }
  }

  /// Leaving copy mode on the alternate screen cannot scroll the primary screen yet, so remember
  /// the owed return on the view and keep listening until the program leaves the alternate screen,
  /// even if copy mode is entered and left again in the meantime.
  private func finishCopyModeExit(
    scrollToRow row: UInt64?, in grid: CopyGridInfo, on surface: any PaneSurface
  ) {
    if grid.isAlternateScreen {
      if row == Self.copyModeLiveBottom {
        returnPrimaryToBottomOnAltExit = true
      }
      if returnPrimaryToBottomOnAltExit {
        armReturnPrimaryToBottom(on: surface)
      } else if let row {
        scrollCopyMode(to: row, in: grid, on: surface)
      }
      return
    }
    let owedReturn = returnPrimaryToBottomOnAltExit
    returnPrimaryToBottomOnAltExit = false
    if let row {
      scrollCopyMode(to: row, in: grid, on: surface)
    } else if owedReturn {
      surface.scrollToRow(Self.copyModeLiveBottom)
    }
  }

  private func armReturnPrimaryToBottom(on surface: any PaneSurface) {
    surface.onCopyModeScrollbar = { [weak self, weak surface] in
      guard let self, let surface, self.surface === surface, !self.isCopyModeActive else { return }
      guard let current = surface.copyGridInfo(), !current.isAlternateScreen else { return }
      self.returnPrimaryToBottomOnAltExit = false
      surface.onCopyModeScrollbar = nil
      surface.scrollToRow(Self.copyModeLiveBottom)
    }
  }

  /// `grid` is the one the effect was computed from, whose rows its selection counts in.
  private func applyCopyModeEffect(
    _ effect: CopyModeEffect, in grid: CopyGridInfo, on surface: any PaneSurface
  ) {
    if effect.active, let row = effect.scrollToRow {
      scrollCopyMode(to: row, in: grid, on: surface)
    }
    if effect.copySelection, let selected = surface.selectedText, !selected.isEmpty {
      pasteboard.clearContents()
      pasteboard.setString(selected, forType: .string)
      Core.debug("selection.copied", ["bytes": String(selected.utf8.count)])
    }
    if let sel = effect.selection {
      surface.setSelection(
        startRow: grid.historyRow(sel.startRow), startCol: sel.startCol,
        endRow: grid.historyRow(sel.endRow), endCol: sel.endCol,
        rectangle: sel.rectangle)
    } else if effect.clearSelection {
      surface.clearSelection()
    }
    if !effect.active {
      isCopyModeActive = false
      surface.onCopyModeScrollbar = nil
      finishCopyModeExit(scrollToRow: effect.scrollToRow, in: grid, on: surface)
      onCopyModeChanged?(nil)
      return
    }
    onCopyModeChanged?(effect)
    if effect.openFind { onCopyModeOpenFind?() }
  }
}

// MARK: Link cards

extension SurfaceView: LinkMatchOwner {
  /// Starts the card of `match`'s rule at the pointer, when the rule has one. False when it has
  /// none or the core would not draw it, which leaves the rule's line preview to show.
  ///
  /// What is sampled is what the renderer reports at the pointer now, rather than the hover it
  /// reported a moment ago, so every later sample compares like with like.
  fileprivate func hoverCard(_ match: CustomLinkMatch) -> Bool {
    guard let surface, let pane, let rule = Core.linkRule(match.ruleIndex), rule.overlayPreview,
      let point = pointerPosition ?? stillPointer(),
      case .custom(let sampled) = surface.linkMatch(at: point)
    else {
      linkMatches.pointerLeft()
      return false
    }
    return linkMatches.hovered(
      sampled, rule: rule, revision: Core.activeLinkRulesRevision,
      rendererRevision: surface.linkRuleRevision, pane: pane, at: point,
      sample: LinkMatchSample(match: sampled, grid: surface.copyGridInfo()))
  }

  /// A Cmd-click on `match`. True when the click is its card's: a rule that pins its card pins
  /// it, starting it first when the hover has not, and only the card's button follows the link.
  /// False when the rule has no pinned card or the core would not draw one, which leaves the
  /// click to follow the link directly.
  func linkMatchClicked(_ match: CustomLinkMatch) -> Bool {
    guard let rule = Core.linkRule(match.ruleIndex), rule.overlayPreview, rule.pin else {
      return false
    }
    if let live = linkMatches.live, live.match != match { linkMatches.end(.left) }
    if linkMatches.live == nil, !hoverCard(match) { return false }
    return linkMatches.clicked(match)
  }

  fileprivate func linkMatchChanged() {
    if linkMatches.live == nil {
      linkMatchSampler?.invalidate()
      linkMatchSampler = nil
    } else if linkMatchSampler == nil, window != nil {
      let link = displayLink(
        target: LinkMatchSampling(view: self), selector: #selector(LinkMatchSampling.tick(_:)))
      link.add(to: .main, forMode: .common)
      linkMatchSampler = link
    }
    onLinkMatchChanged?()
  }

  /// Looks again at the live point, and ends the card if what is there is no longer what it
  /// describes: output replaced the text, the view scrolled, the grid reflowed or the rules
  /// changed. Once a frame while a card is live, since the renderer says nothing when the text
  /// under a still pointer changes.
  func sampleLinkMatch() {
    guard let live = linkMatches.live else { return }
    guard let surface else {
      linkMatches.end(.surfaceGone)
      return
    }
    let match: CustomLinkMatch? =
      if case .custom(let match) = surface.linkMatch(at: live.point) { match } else { nil }
    linkMatches.revalidate(
      LinkMatchSample(match: match, grid: surface.copyGridInfo()),
      rendererRevision: surface.linkRuleRevision)
  }

  func revalidateLinkMatch() -> Bool {
    sampleLinkMatch()
    return linkMatches.live != nil
  }

  func followLinkMatch(_ match: CustomLinkMatch) {
    onFollowLinkMatch?(match)
  }

  /// The cell under the live point, in this view's coordinates: the card's arrow points at it.
  var linkMatchAnchor: (view: NSView, rect: CGRect)? {
    guard let point = linkMatches.live?.point else { return nil }
    let padding = CGFloat(surface?.padding ?? 0)
    let cell = cellPointSize.map { CGSize(width: CGFloat($0.width), height: CGFloat($0.height)) }
    var top = CGRect(origin: point, size: CGSize(width: 1, height: 1))
    if let cell, cell.width > 0, cell.height > 0 {
      top = CGRect(
        x: padding + floor((point.x - padding) / cell.width) * cell.width,
        y: padding + floor((point.y - padding) / cell.height) * cell.height,
        width: cell.width, height: cell.height)
    }
    // The surface measures from the top left, and this view from the bottom left.
    let rect = CGRect(
      x: top.minX, y: bounds.height - top.maxY, width: top.width, height: top.height)
    return (self, rect)
  }
}

/// The display link's target, holding the view weakly: a display link keeps its target alive.
@MainActor
private final class LinkMatchSampling: NSObject {
  weak var view: SurfaceView?

  init(view: SurfaceView) { self.view = view }

  @objc func tick(_ link: CADisplayLink) {
    guard let view else {
      link.invalidate()
      return
    }
    view.sampleLinkMatch()
  }
}
