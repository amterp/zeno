import AppKit
import SwiftUI

// The overlays one window shows, drawn over everything in it (Fencil `lua-ui-and-cli-surfaces`).
//
// The core decides where each card goes; this measures the cards, reports where each target the
// core asked about is visible, draws the placements it answers, and tells it what the person did.
// With no overlays it does nothing at all: no pass, no measuring, no request.

/// Where the targets an overlay names are, as only the window knows.
@MainActor
protocol OverlayTargets: AnyObject {
  /// Where `target` is drawn, and the rects in `root` drawn over it, such as floating panes.
  func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  /// The window's content area, clear of permanent chrome, in `root`.
  func overlaySafeRect(in root: NSView) -> CGRect
  /// Room no plugin card may cover, such as the message banners.
  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved]
}

/// What the host asks of the core, through the core unless a test says otherwise.
@MainActor
struct OverlayRequests {
  var layout: (Zeno_LayoutOverlays) -> Zeno_OverlayLayout?
  var respond: (Zeno_OverlayResponse, Zeno_HumanInput?) -> Void

  static let core = OverlayRequests(
    layout: { Core.layoutOverlays($0) },
    respond: { Core.respond(toOverlay: $0, input: $1) })
}

@MainActor
final class OverlayHost {
  let view = OverlayHostView(frame: .zero)

  var requests = OverlayRequests.core
  weak var targets: OverlayTargets?
  /// The window's name, which every request names.
  var windowName: () -> String = { "" }
  /// Says a card's arrival aloud, once.
  var announce: (String) -> Void = { text in
    MainActor.assumeIsolated { OverlayHost.postAnnouncement(text) }
  }
  var reduceMotion: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }
  var increaseContrast: () -> Bool = {
    NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast
  }
  var look: () -> PaneLook = { PaneLookBoard.shared.look }

  /// The host's own button on a card, Open or Run for a pinned link, or nil for none.
  var hostAction: (Zeno_OverlayTarget) -> String? = { _ in nil }
  var onHostAction: (Zeno_OverlayTarget) -> Void = { _ in }
  /// A link card dismissed, by its match handle: the link's match ends rather than the card
  /// answering, since the hover owns it.
  var onDismissLink: (String) -> Void = { _ in }
  /// A link in a card's text, with the daemon that published the card.
  var onOpenLink: (URL, String) -> Void = { _, _ in }

  private(set) var revision: UInt64 = 0
  private(set) var cards: [Zeno_OverlayCardView] = []
  private var wanted: [Zeno_OverlayTarget] = []
  /// Rises with each pass, so an answer to an older pass is recognised and dropped.
  private(set) var epoch: UInt64 = 0
  /// The stacks the person opened with Show.
  private(set) var expandedStacks: Set<String> = []
  /// What each card's presentation was last reported as, so it is said once per change.
  private var told: [String: Zeno_OverlayPresented] = [:]
  private var announced: Set<String> = []
  private var dismissed: Set<String> = []
  private var drawn: [String: DrawnCard] = [:]
  private var folds: [String: OverlayHostingView<AnyView>] = [:]
  private var passQueued = false
  private var outsideClicks: Any?
  /// Where the keyboard was before the person moved it into a card.
  private weak var keyboardBefore: NSResponder?
  /// The card the person moved the keyboard into, until they leave it.
  private var entered: String?
  /// The fold pill the person moved the keyboard onto, until they leave it.
  private(set) var enteredFold: String?

  /// How many passes reached the core, for the tests that count them.
  private(set) var passes = 0
  /// Whether the last card to appear faded in.
  private(set) var lastAppearanceAnimated = false
  private(set) var lastLayout: Zeno_OverlayLayout?

  private struct DrawnCard {
    let chrome: OverlayCardChrome
    let hosting: OverlayHostingView<AnyView>
    var model: OverlayCardModel
  }

  init() {
    view.host = self
  }

  var isEmpty: Bool { cards.isEmpty }

  /// Takes a window's overlays and lays them out on the next pass.
  func apply(_ changed: Zeno_OverlaysChanged) {
    revision = changed.revision
    cards = changed.cards
    wanted = changed.targets
    let ids = Set(cards.map(\.id))
    for (id, card) in drawn where !ids.contains(id) {
      returnKeyboard(from: card.chrome)
      card.chrome.removeFromSuperview()
      drawn[id] = nil
    }
    told = told.filter { ids.contains($0.key) }
    announced.formIntersection(ids)
    dismissed.formIntersection(ids)
    if let entered, !ids.contains(entered) { self.entered = nil }
    if cards.isEmpty {
      clear()
      return
    }
    refreshCards()
    setNeedsLayout()
  }

  /// Something a target's geometry depends on moved: a split, a resize, a fold, a display. One
  /// pass runs at the end of this turn of the run loop, however many times this is called, and
  /// none at all while there are no overlays.
  func setNeedsLayout() {
    guard !cards.isEmpty, !passQueued else { return }
    passQueued = true
    RunLoop.main.perform(inModes: [.common]) { [weak self] in
      MainActor.assumeIsolated { self?.layoutNow() }
    }
  }

  /// Something a card draws from changed - the theme, the text size, a link card's pin - so
  /// every card is drawn and measured again.
  func refresh() {
    guard !cards.isEmpty else { return }
    refreshCards()
    setNeedsLayout()
  }

  /// Measures, reports and places every card now.
  func layoutNow() {
    passQueued = false
    guard !cards.isEmpty, let targets, view.window != nil else { return }
    // The person clicked away from a card they entered: it gives up the keyboard it held.
    if let entered, focusedCard != entered {
      drawn[entered]?.hosting.takesKeyboard = false
      self.entered = nil
      refreshCards()
    }
    if let enteredFold, let fold = folds[enteredFold], view.window?.firstResponder !== fold {
      fold.takesKeyboard = false
      self.enteredFold = nil
    }
    epoch &+= 1
    var request = Zeno_LayoutOverlays()
    request.revision = revision
    request.layoutEpoch = epoch
    request.safeRect = OverlayGeometry.wire(targets.overlaySafeRect(in: view))
    request.targets = wanted.map { target in
      let (place, covers) = targets.overlayPlace(of: target, in: view)
      return OverlayGeometry.geometry(id: target.id, of: place, in: view, covers: covers)
    }
    request.reserved = targets.overlayReserved(in: view)
    request.measured = cards.compactMap { card in
      guard let drawn = drawn[card.id] else { return nil }
      let size = drawn.hosting.fittingSize
      var measured = Zeno_OverlayMeasuredCard()
      measured.id = card.id
      measured.widthPt = Double(size.width)
      measured.heightPt = Double(size.height)
      return measured
    }
    request.backingScale = Double(view.window?.backingScaleFactor ?? 2)
    if let focused = focusedCard { request.focusedCard = focused }
    request.expandedStacks = expandedStacks.sorted()
    let asked = epoch
    passes += 1
    let started = ContinuousClock.now
    guard let layout = Core.speaking(for: windowName(), { requests.layout(request) }) else {
      return
    }
    apply(layout, epoch: asked)
    Core.debug(
      "overlays.laid_out",
      [
        "revision": String(revision), "epoch": String(asked),
        "cards": String(cards.count), "us": String(started.duration(to: .now).microseconds),
      ])
  }

  /// Draws the core's answer to pass `asked`, unless a newer pass or revision has begun.
  func apply(_ layout: Zeno_OverlayLayout, epoch asked: UInt64) {
    guard layout.layoutEpoch == asked, asked == epoch, layout.revision == revision else {
      Core.debug(
        "overlays.layout.stale",
        ["epoch": String(layout.layoutEpoch), "current": String(epoch)])
      return
    }
    lastLayout = layout
    let byID = Dictionary(cards.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
    var rings: [CGRect] = []
    var pinned = false
    for placement in layout.placements {
      guard let card = byID[placement.id] else { continue }
      let shown = placement.presentation == .shown && !dismissed.contains(card.id)
      if shown, placement.hasRing { rings.append(OverlayGeometry.rect(placement.ring)) }
      if let drawn = drawn[card.id] {
        if shown, placement.hasRect {
          place(drawn, at: placement)
          pinned = pinned || drawn.model.hostAction != nil
        } else {
          drawn.chrome.isHidden = true
        }
      }
      report(card, placement, shown: shown && (placement.hasRect || drawn[card.id] == nil))
    }
    view.backdrop.draw(
      rings: rings,
      spotlight: layout.hasSpotlight ? OverlayGeometry.rect(layout.spotlight.cutout) : nil,
      look: look(), increasedContrast: increaseContrast())
    placeFolds(layout.folds)
    watchOutsideClicks(pinned)
  }

  // MARK: Cards

  private func refreshCards() {
    let look = look()
    let contrast = increaseContrast()
    for card in cards where card.hasContent {
      let target = wanted.first { $0.id == card.target }
      var model = OverlayCardModel(card, hostAction: target.flatMap(hostAction))
      model.entered = entered == card.id
      if var existing = drawn[card.id] {
        if existing.model != model {
          existing.model = model
          existing.hosting.rootView = content(model, card: card)
          drawn[card.id] = existing
        }
        existing.chrome.look = look
        existing.chrome.increasedContrast = contrast
        continue
      }
      let hosting = OverlayHostingView(rootView: content(model, card: card))
      hosting.sizingOptions = [.intrinsicContentSize]
      hosting.layer?.backgroundColor = .clear
      hosting.onEscape = { [weak self] in self?.leaveCard() }
      let chrome = OverlayCardChrome(content: hosting)
      chrome.look = look
      chrome.increasedContrast = contrast
      chrome.isHidden = true
      chrome.setAccessibilityElement(true)
      chrome.setAccessibilityRole(.group)
      chrome.setAccessibilityLabel(model.title.isEmpty ? "Overlay" : model.title)
      view.addSubview(chrome)
      drawn[card.id] = DrawnCard(chrome: chrome, hosting: hosting, model: model)
    }
  }

  private func content(_ model: OverlayCardModel, card: Zeno_OverlayCardView) -> AnyView {
    let id = card.id
    let actions = OverlayCardActions(
      button: { [weak self] button in self?.pressed(button, on: id) },
      dismiss: { [weak self] in self?.dismiss(id) },
      host: { [weak self] in self?.pressedHostAction(on: id) },
      link: { [weak self] url in self?.onOpenLink(url, card.daemonID) })
    return AnyView(OverlayCardContent(model: model, actions: actions).inPaneLook())
  }

  private func place(_ drawn: DrawnCard, at placement: Zeno_OverlayPlacement) {
    let appearing = drawn.chrome.isHidden
    drawn.chrome.place(
      card: OverlayGeometry.rect(placement.rect),
      arrowTip: placement.hasArrowTip ? OverlayGeometry.point(placement.arrowTip) : nil,
      side: placement.side)
    drawn.chrome.isHidden = false
    guard appearing else { return }
    lastAppearanceAnimated = !reduceMotion()
    if lastAppearanceAnimated {
      drawn.chrome.alphaValue = 0
      NSAnimationContext.runAnimationGroup { context in
        context.duration = 0.12
        drawn.chrome.animator().alphaValue = 1
      }
    } else {
      drawn.chrome.alphaValue = 1
    }
  }

  /// Says whether a card can be seen now, once per change, and announces its first appearance.
  private func report(_ card: Zeno_OverlayCardView, _ placement: Zeno_OverlayPlacement, shown: Bool)
  {
    var presented = Zeno_OverlayPresented()
    presented.visible = shown
    if !shown {
      presented.because =
        placement.presentation == .folded ? .folded : placement.suspendedBecause
    }
    if shown, card.hasContent, !announced.contains(card.id) {
      announced.insert(card.id)
      if let model = drawn[card.id]?.model { announce(model.announcement) }
    }
    guard told[card.id] != presented else { return }
    told[card.id] = presented
    var response = response(to: card)
    response.presented = presented
    send(response, input: nil)
  }

  private func response(to card: Zeno_OverlayCardView) -> Zeno_OverlayResponse {
    var response = Zeno_OverlayResponse()
    response.revision = revision
    response.card = card.id
    response.generation = card.generation
    return response
  }

  private func send(_ response: Zeno_OverlayResponse, input: Zeno_HumanInput?) {
    Core.speaking(for: windowName()) { requests.respond(response, input) }
  }

  private func pressed(_ button: String, on id: String) {
    guard let card = cards.first(where: { $0.id == id }), card.answerable,
      card.content.actions.contains(where: { $0.id == button })
    else { return }
    var response = response(to: card)
    response.button = button
    send(response, input: Self.input(of: NSApp.currentEvent))
  }

  private func dismiss(_ id: String) {
    guard let card = cards.first(where: { $0.id == id }) else { return }
    dismissed.insert(id)
    drawn[id]?.chrome.isHidden = true
    if let target = wanted.first(where: { $0.id == card.target }), target.role == .terminalMatch {
      onDismissLink(target.matchHandle)
      return
    }
    var response = response(to: card)
    response.dismiss = Zeno_OverlayDismiss()
    send(response, input: Self.input(of: NSApp.currentEvent))
  }

  private func pressedHostAction(on id: String) {
    guard let card = cards.first(where: { $0.id == id }),
      let target = wanted.first(where: { $0.id == card.target })
    else { return }
    onHostAction(target)
  }

  /// What a press came from, by the event that delivered it: a key, or else the pointer. A press
  /// with no event behind it is an accessibility action.
  static func input(of event: NSEvent?) -> Zeno_HumanInput {
    switch event?.type {
    case .keyDown, .keyUp: .keyboard
    case nil: .accessibility
    default: .pointer
    }
  }

  // MARK: Folds

  private func placeFolds(_ wanted: [Zeno_OverlayFold]) {
    let stacks = Set(wanted.map(\.stack))
    if let enteredFold, !stacks.contains(enteredFold) { leaveCard() }
    for (stack, view) in folds where !stacks.contains(stack) {
      returnKeyboard(from: view)
      view.removeFromSuperview()
      folds[stack] = nil
    }
    for fold in wanted {
      let expanded = expandedStacks.contains(fold.stack)
      let stack = fold.stack
      let root = AnyView(
        OverlayFoldContent(
          hidden: Int(fold.hidden), expanded: expanded, entered: enteredFold == stack,
          toggle: { [weak self] in self?.toggle(stack: stack) }
        ).inPaneLook())
      let hosting =
        folds[stack]
        ?? {
          let made = OverlayHostingView(rootView: root)
          made.layer?.backgroundColor = .clear
          made.onEscape = { [weak self] in self?.leaveCard() }
          made.onActivate = { [weak self] in self?.toggle(stack: stack) }
          view.addSubview(made)
          folds[stack] = made
          return made
        }()
      hosting.rootView = root
      let rect = OverlayGeometry.rect(fold.rect)
      let size = hosting.fittingSize
      hosting.frame =
        CGRect(
          x: rect.midX - size.width / 2, y: rect.midY - size.height / 2, width: size.width,
          height: size.height
        ).integral
    }
    // Stacks the core no longer folds cannot stay open.
    expandedStacks.formIntersection(stacks)
  }

  /// Opens or closes a fold: the core lays its cards out again in a bounded scroll view.
  func toggle(stack: String) {
    if expandedStacks.remove(stack) == nil { expandedStacks.insert(stack) }
    setNeedsLayout()
  }

  // MARK: The keyboard

  /// The card whose content holds the keyboard, which the core keeps still.
  var focusedCard: String? {
    guard let responder = view.window?.firstResponder as? NSView else { return nil }
    return drawn.first { responder.isDescendant(of: $0.value.hosting) }?.key
  }

  /// Moves the keyboard into a card, which only the person asks for: by a host command, or by
  /// an accessibility action. Escape gives it back.
  @discardableResult
  func enterCard(_ id: String) -> Bool {
    guard let drawn = drawn[id], !drawn.chrome.isHidden, let window = view.window else {
      return false
    }
    releaseEntered(in: window)
    drawn.hosting.takesKeyboard = true
    entered = id
    refreshCards()
    return window.makeFirstResponder(drawn.hosting)
  }

  /// Moves the keyboard onto a fold's pill, where Space or Return presses its Show or Hide.
  @discardableResult
  func enterFold(_ stack: String) -> Bool {
    guard let fold = folds[stack], let window = view.window else { return false }
    releaseEntered(in: window)
    fold.takesKeyboard = true
    enteredFold = stack
    placeFolds(lastLayout?.folds ?? [])
    return window.makeFirstResponder(fold)
  }

  /// One stop on the keyboard's walk through the window's overlays.
  private enum Stop: Equatable {
    case card(String)
    case fold(String)
  }

  /// Moves the keyboard to the overlay after the one holding it - each card that shows, in the
  /// order the core lists them, then each fold's pill - or to the first when it is in none, and
  /// says which card it reached and who published it. False when nothing shows to enter.
  @discardableResult
  func enterNext() -> Bool {
    let shown = cards.filter { drawn[$0.id].map { !$0.chrome.isHidden } ?? false }
    let stops = shown.map { Stop.card($0.id) } + folds.keys.sorted().map { Stop.fold($0) }
    guard !stops.isEmpty else { return false }
    let current = entered.map(Stop.card) ?? enteredFold.map(Stop.fold)
    let next = current.flatMap { stops.firstIndex(of: $0) }.map { stops[($0 + 1) % stops.count] }
    switch next ?? stops[0] {
    case .card(let id):
      guard enterCard(id), let model = drawn[id]?.model else { return false }
      let title = model.title.isEmpty ? "Overlay" : model.title
      announce(model.provenance.isEmpty ? title : "\(title), from \(model.provenance)")
      return true
    case .fold(let stack):
      guard enterFold(stack) else { return false }
      announce(expandedStacks.contains(stack) ? "All overlays shown" : "More overlays folded")
      return true
    }
  }

  /// Takes the keyboard-taking back from whatever card or fold has it, leaving where the
  /// keyboard was first entered from as the place it goes back to.
  private func releaseEntered(in window: NSWindow) {
    let inside = (window.firstResponder as? NSView).map { $0.isDescendant(of: view) } ?? false
    if !inside { keyboardBefore = window.firstResponder }
    if let entered {
      drawn[entered]?.hosting.takesKeyboard = false
      self.entered = nil
      refreshCards()
    }
    if let enteredFold {
      folds[enteredFold]?.takesKeyboard = false
      self.enteredFold = nil
    }
  }

  /// Gives the keyboard back to where it was, if that is still in the window and the person has
  /// not moved it elsewhere since.
  func leaveCard() {
    guard let window = view.window else { return }
    if let id = focusedCard, let drawn = drawn[id] {
      drawn.hosting.takesKeyboard = false
      entered = nil
      refreshCards()
    } else if let stack = enteredFold, let fold = folds[stack], window.firstResponder === fold {
      fold.takesKeyboard = false
      enteredFold = nil
    } else {
      return
    }
    giveKeyboardBack(in: window)
  }

  /// Gives the keyboard back to where it was before the person entered an overlay, when the
  /// view about to go holds it.
  private func returnKeyboard(from going: NSView) {
    guard let window = view.window, let holder = window.firstResponder as? NSView,
      holder.isDescendant(of: going)
    else { return }
    giveKeyboardBack(in: window)
  }

  private func giveKeyboardBack(in window: NSWindow) {
    let back = keyboardBefore.flatMap { responder -> NSResponder? in
      guard let view = responder as? NSView else { return responder === window ? window : nil }
      return view.window === window ? view : nil
    }
    window.makeFirstResponder(back)
    keyboardBefore = nil
  }

  // MARK: Pinned links

  /// A click anywhere outside a pinned link card dismisses it, and still does what it would have.
  private func watchOutsideClicks(_ pinned: Bool) {
    if !pinned {
      if let outsideClicks { NSEvent.removeMonitor(outsideClicks) }
      outsideClicks = nil
      return
    }
    guard outsideClicks == nil else { return }
    outsideClicks = NSEvent.addLocalMonitorForEvents(matching: [
      .leftMouseDown, .rightMouseDown, .otherMouseDown,
    ]) { [weak self] event in
      MainActor.assumeIsolated { self?.clickedOutside(event) }
      return event
    }
  }

  /// Dismisses every pinned link card the click missed. The click goes on to wherever it was
  /// going.
  func clickedOutside(_ event: NSEvent) {
    guard event.window === view.window else { return }
    let point = view.convert(event.locationInWindow, from: nil)
    for card in cards {
      guard let drawn = drawn[card.id], drawn.model.hostAction != nil, !drawn.chrome.isHidden,
        !drawn.chrome.frame.contains(point),
        let target = wanted.first(where: { $0.id == card.target })
      else { continue }
      dismissed.insert(card.id)
      drawn.chrome.isHidden = true
      onDismissLink(target.matchHandle)
    }
  }

  // MARK: Nothing to show

  private func clear() {
    for card in drawn.values {
      returnKeyboard(from: card.chrome)
      card.chrome.removeFromSuperview()
    }
    drawn.removeAll()
    for fold in folds.values {
      returnKeyboard(from: fold)
      fold.removeFromSuperview()
    }
    folds.removeAll()
    enteredFold = nil
    expandedStacks.removeAll()
    view.backdrop.draw(rings: [], spotlight: nil, look: look(), increasedContrast: false)
    watchOutsideClicks(false)
    lastLayout = nil
  }

  /// Draws nothing more and stops watching clicks: the window is going.
  func windowClosed() {
    cards = []
    wanted = []
    clear()
  }

  /// Posts an announcement for VoiceOver, which reads it once and moves on.
  static func postAnnouncement(_ text: String) {
    guard !text.isEmpty, let element = NSApp?.mainWindow ?? NSApp?.keyWindow else { return }
    NSAccessibility.post(
      element: element, notification: .announcementRequested,
      userInfo: [
        .announcement: text,
        .priority: NSAccessibilityPriorityLevel.medium.rawValue,
      ])
  }

  // MARK: For tests

  func chrome(for id: String) -> OverlayCardChrome? { drawn[id]?.chrome }
  func hosting(for id: String) -> OverlayHostingView<AnyView>? { drawn[id]?.hosting }
  func fold(for stack: String) -> NSView? { folds[stack] }
  func press(_ button: String, on id: String) { pressed(button, on: id) }
  func pressDismiss(_ id: String) { dismiss(id) }
  func pressHostAction(_ id: String) { pressedHostAction(on: id) }
}

/// The view every overlay is drawn in: the whole window, passing every click through except the
/// ones that land on a card or a fold.
@MainActor
final class OverlayHostView: NSView {
  weak var host: OverlayHost?
  let backdrop = OverlayBackdropView(frame: .zero)

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    backdrop.autoresizingMask = [.width, .height]
    addSubview(backdrop)
    setAccessibilityElement(false)
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  override var isFlipped: Bool { true }

  override func hitTest(_ point: NSPoint) -> NSView? {
    let hit = super.hitTest(point)
    return hit === self || hit === backdrop ? nil : hit
  }

  override func setFrameSize(_ newSize: NSSize) {
    super.setFrameSize(newSize)
    backdrop.frame = bounds
    host?.setNeedsLayout()
  }

  override func viewDidChangeBackingProperties() {
    super.viewDidChangeBackingProperties()
    host?.setNeedsLayout()
  }
}

/// The spotlight's dimming and the emphasis rings, under every card and never hit.
@MainActor
final class OverlayBackdropView: NSView {
  let spotlight = CAShapeLayer()
  private(set) var rings: [CAShapeLayer] = []

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    spotlight.fillRule = .evenOdd
    spotlight.actions = ["path": NSNull(), "fillColor": NSNull()]
    layer?.addSublayer(spotlight)
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  override var isFlipped: Bool { true }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  /// Dims everything but `spotlight`, and draws a dashed ring around each of `rings`: dashed so
  /// that a plugin's emphasis is never mistaken for the solid ring around the pane that has the
  /// keyboard.
  func draw(
    rings wanted: [CGRect], spotlight cutout: CGRect?, look: PaneLook, increasedContrast: Bool
  ) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    spotlight.frame = bounds
    if let cutout {
      let path = CGMutablePath()
      path.addRect(bounds)
      path.addRoundedRect(in: cutout, cornerWidth: 6, cornerHeight: 6)
      spotlight.path = path
      spotlight.fillColor =
        NSColor.black.withAlphaComponent(increasedContrast ? 0.55 : 0.35).cgColor
    } else {
      spotlight.path = nil
    }
    while rings.count > wanted.count { rings.removeLast().removeFromSuperlayer() }
    while rings.count < wanted.count {
      let ring = CAShapeLayer()
      ring.actions = ["path": NSNull(), "strokeColor": NSNull()]
      ring.fillColor = nil
      layer?.addSublayer(ring)
      rings.append(ring)
    }
    for (ring, rect) in zip(rings, wanted) {
      ring.frame = bounds
      ring.path = CGPath(
        roundedRect: rect.insetBy(dx: -3, dy: -3), cornerWidth: 6, cornerHeight: 6, transform: nil)
      ring.strokeColor = look.surface.accentText.color.cgColor
      ring.lineWidth = increasedContrast ? 3 : 2
      ring.lineDashPattern = [6, 4]
    }
  }
}

extension Duration {
  fileprivate var microseconds: Int64 {
    components.seconds * 1_000_000 + components.attoseconds / 1_000_000_000_000
  }
}
