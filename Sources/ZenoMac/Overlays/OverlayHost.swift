import AppKit
import SwiftUI

// The overlays one window shows, drawn over everything in it (Fencil `lua-ui-and-cli-surfaces`).
//
// The core decides where each card goes; this measures the cards, reports where each target the
// core asked about is visible, draws the placements it answers, and tells it what the person did.
// The main window's message cards for the person are drawn here too, in the same chrome and the
// same stacks, though their content and what they send are the banners' (`Banners.swift`). With
// no overlays and no messages it does nothing at all: no pass, no measuring, no request.

/// Where the targets an overlay names are, as only the window knows.
@MainActor
protocol OverlayTargets: AnyObject {
  /// Where `target` is drawn, and the rects in `root` drawn over it, such as floating panes.
  func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  /// The window's content area, clear of permanent chrome, in `root`.
  func overlaySafeRect(in root: NSView) -> CGRect
  /// Room no plugin card may cover, such as a sheet.
  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved]
  /// The visible part of each pane's header in `root`.
  func overlayPaneHeaders(in root: NSView) -> [CGRect]
}

extension OverlayTargets {
  func overlayPaneHeaders(in root: NSView) -> [CGRect] { [] }
}

/// One message card for the person, which the host places in the message stack and draws in a
/// card's chrome. What it shows and sends is its source's.
struct MessageCard {
  /// Unique among the window's cards, and the same for as long as the card shows one message.
  let id: String
  let title: String
  let view: AnyView
}

/// Where a window's message cards come from: the banners, while it is the main window.
@MainActor
protocol MessageCards: AnyObject {
  /// The cards in the order they stand from the stack's corner.
  var messageCards: [MessageCard] { get }
  /// Whether a card is now drawn where the person can see it, said once per change. A card
  /// folded into the stack's count was not presented.
  func messageCard(_ id: String, shown: Bool)
  /// The person pressed Escape in a card: the keyboard goes back to the window's pane.
  func leaveMessageCard()
}

/// What the host asks of the core, through the core unless a test says otherwise.
@MainActor
struct OverlayRequests {
  var layout: (Zeno_LayoutOverlays) -> Zeno_OverlayLayout?
  /// Nil when the core took the response, or its reason for refusing it.
  var respond: (Zeno_OverlayResponse, Zeno_HumanInput?) -> String?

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
  /// The chord that sends a card's reply, as the core binds `send_message`.
  var sendChord: () -> Core.Binding? = { BannerBoard.shared.sendChord }
  /// Where unsent words go when the person copies them from a card that went away.
  var copy: (String) -> Void = { text in
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(text, forType: .string)
  }

  /// The window's message cards, while it draws them.
  weak var messages: MessageCards? {
    didSet { if messages !== oldValue { messagesChanged() } }
  }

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
  /// Where every card's draft is kept. A test gives each window a store of its own.
  var draftStore = OverlayDrafts.shared
  /// What is written and picked in each card that asks, by card id. An id names one
  /// generation, so a replacement starts empty and never inherits these words.
  private var drafts: [String: OverlayDraft] {
    get { draftStore.byCard }
    set { draftStore.byCard = newValue }
  }
  /// Cards that went away holding unsent words, drawn where they were until the person copies
  /// or discards them. The core places none of them.
  private var orphans: [String: DrawnCard] = [:]
  private var messageOrder: [String] = []
  private var drawnMessages:
    [String: (chrome: OverlayCardChrome, hosting: OverlayHostingView<AnyView>)] = [:]
  private var messageShown: [String: Bool] = [:]
  /// The room the message cards were last drawn for.
  private var drawnMessageRoom = CGSize.zero
  /// The width the core cut the message cards to, in a safe area as wide as it was then. Only the
  /// core knows the margin it keeps beside them.
  private var cutMessageWidth: (widthPt: CGFloat, safeWidthPt: CGFloat)?
  /// The horizontal span of the banner column from the last placement that gave a banner a rect,
  /// together with the safe rect it came from. Kept while banners fold so an omni bar covering
  /// the column cannot oscillate the layout, and cleared when the safe area changes or no banners
  /// remain.
  private var messageColumn: (span: ClosedRange<CGFloat>, safe: CGRect)?

  /// The room no message card may cover, as the last pass found it.
  private var reserved: [Zeno_OverlayReserved] = []

  /// How wide a message card may be, and how tall a stack of them.
  var messageRoom: CGSize { CGSize(width: messageRoomWidthPt, height: messageRoomPt) }

  private var messageRoomWidthPt: CGFloat {
    guard let safeWidthPt = targets?.overlaySafeRect(in: view).width else { return 0 }
    guard let cut = cutMessageWidth, cut.safeWidthPt == safeWidthPt else { return safeWidthPt }
    return cut.widthPt
  }

  /// How tall a stack of message cards may be, its margins included: the core moves a card past a
  /// find bar in the banners' column, and folds one too tall for either side of it.
  var messageRoomPt: CGFloat {
    guard let targets else { return 0 }
    let safe = targets.overlaySafeRect(in: view)
    let column = messageColumn?.safe == safe ? messageColumn?.span : nil
    let bars = reserved.filter { item in
      guard item.layer == .editor else { return false }
      guard let column else { return true }
      let rect = OverlayGeometry.rect(item.rect)
      return rect.maxX > column.lowerBound && rect.minX < column.upperBound
    }.map { OverlayGeometry.rect($0.rect) }
    return OverlayGeometry.tallestGap(in: safe, clearOf: bars)
  }
  private var folds: [String: OverlayHostingView<AnyView>] = [:]
  private var passQueued = false
  /// How wide the window's room for cards was at the last pass.
  private var roomPt = CGFloat.infinity
  /// The cards the core found no room for at the size they ask for, drawn at the standard size
  /// for as long as the window stays as it was.
  private var compact: (ids: Set<String>, room: Room)?
  /// The send chord the cards' keycaps were drawn with.
  private var drawnChord = ""
  private var outsideClicks: Any?
  /// Where the keyboard was before the person moved it into a card.
  private weak var keyboardBefore: NSResponder?
  /// The card the person moved the keyboard into, until they leave it.
  private var entered: String?
  /// The fold pill the person moved the keyboard onto, until they leave it.
  private(set) var enteredFold: String?

  /// Called when a button press on a card was refused (for example because the card changed).
  var onButtonRefused: () -> Void = { Beep.play() }
  private var buttonRefusals: [String: String] = [:]

  /// How many passes reached the core, for the tests that count them.
  private(set) var passes = 0
  /// Whether the last card to appear faded in.
  private(set) var lastAppearanceAnimated = false
  private(set) var lastLayout: Zeno_OverlayLayout?

  /// What the core places cards by, besides the cards themselves.
  private struct Room: Equatable {
    let safe: Zeno_OverlayRect
    let reserved: [Zeno_OverlayReserved]
    let targets: [Zeno_OverlayTargetGeometry]

    init(_ request: Zeno_LayoutOverlays) {
      safe = request.safeRect
      reserved = request.reserved
      targets = request.targets
    }
  }

  private struct DrawnCard {
    let chrome: OverlayCardChrome
    let hosting: OverlayHostingView<AnyView>
    var model: OverlayCardModel
    /// What the card needs to show all of itself.
    var wholePt: CGSize?
    /// The height it is drawn at while it was given less than that.
    var cutPt: CGFloat?
  }

  init() {
    view.host = self
  }

  var isEmpty: Bool { cards.isEmpty && messageOrder.isEmpty }

  var windowChromeCardFootprint: CGSize {
    guard let target = wanted.first(where: { $0.role == .windowChrome }) else { return .zero }
    var footprint = CGSize.zero
    for card in cards where card.target == target.id && !dismissed.contains(card.id) {
      guard case .beside(let placement) = card.placement, placement.side == .auto,
        let cardView = drawn[card.id]
      else {
        continue
      }
      let size = cardView.hosting.fittingSize
      let gapPoints = CGFloat(placement.gapPt)
      footprint.width = max(footprint.width, size.width + gapPoints)
      footprint.height = max(footprint.height, size.height + gapPoints)
    }
    return footprint
  }

  /// Takes a window's overlays and lays them out on the next pass.
  func apply(_ changed: Zeno_OverlaysChanged) {
    let before = (cards: cards, targets: wanted)
    revision = changed.revision
    cards = changed.cards
    wanted = changed.targets
    compact = nil
    handOver(from: before.cards, before.targets)
    let ids = Set(cards.map(\.id))
    // A card gone from this window but not ended is shown in another tab or window, and its
    // draft waits for it there.
    let ended = Set(changed.ended)
    for (id, card) in drawn where !ids.contains(id) {
      returnKeyboard(from: card.chrome)
      drawn[id] = nil
      if ended.contains(id), let draft = drafts[id], draft.hasUnsent {
        keepOrphan(id, card, draft)
      } else {
        card.chrome.removeFromSuperview()
      }
    }
    for id in ended where orphans[id] == nil {
      if let draft = drafts[id], draft.hasUnsent, let model = draft.card {
        keepOrphan(id, makeDrawn(model), draft)
      } else {
        drafts[id] = nil
      }
    }
    told = told.filter { ids.contains($0.key) }
    buttonRefusals = buttonRefusals.filter { ids.contains($0.key) }
    announced.formIntersection(ids)
    dismissed.formIntersection(ids)
    if let entered, !ids.contains(entered) { self.entered = nil }
    if cards.isEmpty {
      clear()
      setNeedsLayout()
      return
    }
    refreshCards()
    setNeedsLayout()
  }

  /// Gives each card that was published again, which has a new id, the view its last version is
  /// drawn in, so that it changes in place. One that now points at something else is hidden, to
  /// fade in where it goes. A card that asks is never handed over: its view holds the person's
  /// words, which belong to the version they were written for.
  private func handOver(from before: [Zeno_OverlayCardView], _ targets: [Zeno_OverlayTarget]) {
    let ids = Set(cards.map(\.id))
    for card in cards where card.hasContent && drawn[card.id] == nil {
      guard
        let last = before.first(where: { $0.isEarlierVersion(of: card) && !ids.contains($0.id) }),
        let view = drawn[last.id], !view.model.asks
      else { continue }
      returnKeyboard(from: view.chrome)
      view.hosting.takesKeyboard = false
      drawn[last.id] = nil
      drawn[card.id] = view
      let moved = targets.first { $0.id == last.target } != wanted.first { $0.id == card.target }
      if moved { view.chrome.isHidden = true }
    }
  }

  /// What became of a submission this window sent.
  func receive(_ changed: Zeno_OverlaySubmissionChanged) {
    guard let draft = drafts[changed.card] else { return }
    draft.receive(changed.state, submission: changed.submission, reason: changed.reason)
    if changed.state == .orphaned, let card = drawn[changed.card] {
      returnKeyboard(from: card.chrome)
    }
    setNeedsLayout()
  }

  /// A button press on a card was refused by the daemon.
  func receive(buttonRefused refused: Zeno_OverlayButtonRefused) {
    noteButtonRefused(card: refused.card, reason: refused.reason)
  }

  private func noteButtonRefused(card id: String, reason: String) {
    let reason = reason.isEmpty ? "the card changed before your press arrived" : reason
    let message = reason.prefix(1).uppercased() + reason.dropFirst() + "."
    onButtonRefused()
    announce(message)
    guard drawn[id] != nil else { return }
    buttonRefusals[id] = message
    refreshCards()
    setNeedsLayout()
  }

  /// The window's message cards changed: what they say, or which there are.
  func messagesChanged() {
    let wanted = messages?.messageCards ?? []
    let ids = Set(wanted.map(\.id))
    for (id, message) in drawnMessages where !ids.contains(id) {
      returnKeyboard(from: message.chrome)
      message.chrome.removeFromSuperview()
      drawnMessages[id] = nil
      if messageShown.removeValue(forKey: id) == true { messages?.messageCard(id, shown: false) }
    }
    if wanted.isEmpty { messageColumn = nil }
    drawnMessageRoom = messageRoom
    let look = look()
    let contrast = increaseContrast()
    for card in wanted {
      if let drawn = drawnMessages[card.id] {
        drawn.hosting.rootView = card.view
        drawn.chrome.look = look
        drawn.chrome.increasedContrast = contrast
        drawn.chrome.setAccessibilityLabel(card.title)
        continue
      }
      let hosting = OverlayHostingView(rootView: card.view)
      hosting.sendsReply = true
      hosting.onEscape = { [weak self] in self?.messages?.leaveMessageCard() }
      hosting.sizingOptions = [.intrinsicContentSize]
      hosting.layer?.backgroundColor = .clear
      let chrome = OverlayCardChrome(content: hosting)
      chrome.look = look
      chrome.increasedContrast = contrast
      chrome.isHidden = true
      chrome.setAccessibilityElement(true)
      chrome.setAccessibilityRole(.group)
      chrome.setAccessibilityLabel(card.title)
      view.addSubview(chrome)
      drawnMessages[card.id] = (chrome, hosting)
    }
    messageOrder = wanted.map(\.id)
    if isEmpty {
      lastLayout = nil
      placeFolds([])
      return
    }
    setNeedsLayout()
  }

  /// Something a target's geometry depends on moved: a split, a resize, a fold, a display. One
  /// pass runs at the end of this turn of the run loop, however many times this is called, and
  /// none at all while there are no overlays.
  func setNeedsLayout() {
    guard !isEmpty, !passQueued else { return }
    passQueued = true
    RunLoop.main.perform(inModes: [.common]) { [weak self] in
      MainActor.assumeIsolated { self?.layoutNow() }
    }
  }

  /// The messages of a conversation moved, which places nothing unless a card points at one.
  func messagesMoved() {
    if wanted.contains(where: { $0.role == .message }) { setNeedsLayout() }
  }

  /// Something a card draws from changed - the theme, the text size, a link card's pin, or a
  /// reloaded setting such as `[message_banners].position` - so every card is drawn and measured
  /// again and any cached banner column is re-learned.
  func refresh() {
    guard !isEmpty else { return }
    messageColumn = nil
    cutMessageWidth = nil
    refreshCards()
    messagesChanged()
    setNeedsLayout()
  }

  /// Measures, reports and places every card now.
  func layoutNow() {
    passQueued = false
    guard !isEmpty, let targets, view.window != nil else { return }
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
    reserved = targets.overlayReserved(in: view)
    let safe = targets.overlaySafeRect(in: view)
    if messageColumn?.safe != safe { messageColumn = nil }
    redrawMessagesForRoom()
    let started = ContinuousClock.now
    let room = safe.width
    if room != roomPt {
      roomPt = room
      refreshCards()
    }
    var request = layoutRequest(targets)
    if let held = compact, held.room != Room(request) {
      compact = nil
      refreshCards()
      request = layoutRequest(targets)
    }
    guard var layout = ask(request) else { return }
    rememberMessageColumn(from: layout, safe: safe)
    rememberMessageWidth(from: layout, asked: request)
    if redrawMessagesForRoom() {
      request = layoutRequest(targets)
      guard let fitted = ask(request) else { return }
      layout = fitted
      rememberMessageColumn(from: layout, safe: safe)
    }
    let crowded = crowded(by: layout, asked: request)
    if !crowded.isEmpty {
      compact = ((compact?.ids ?? []).union(crowded), Room(request))
      refreshCards()
      request = layoutRequest(targets)
      compact?.room = Room(request)
      // The core holds a card it had no room for as out of sight until it is told otherwise.
      for placement in layout.placements where placement.presentation != .shown {
        told[placement.id] = nil
      }
      guard let smaller = ask(request) else { return }
      layout = smaller
    }
    apply(layout, epoch: request.layoutEpoch)
    Core.debug(
      "overlays.laid_out",
      [
        "revision": String(revision), "epoch": String(request.layoutEpoch),
        "cards": String(cards.count), "messages": String(messageOrder.count),
        "us": String(started.duration(to: .now).microseconds),
      ])
  }

  /// Draws the message cards again if the room for them changed since they were last drawn.
  @discardableResult
  private func redrawMessagesForRoom() -> Bool {
    let room = messageRoom
    guard room != drawnMessageRoom else { return false }
    drawnMessageRoom = room
    for card in messages?.messageCards ?? [] {
      drawnMessages[card.id]?.hosting.rootView = card.view
    }
    return true
  }

  /// A new pass's question for the core, with every card measured as it is now drawn.
  private func layoutRequest(_ targets: OverlayTargets) -> Zeno_LayoutOverlays {
    epoch &+= 1
    var request = Zeno_LayoutOverlays()
    request.revision = revision
    request.layoutEpoch = epoch
    request.safeRect = OverlayGeometry.wire(targets.overlaySafeRect(in: view))
    // Read for each question, because the omni bar's room depends on the size a guide is drawn at.
    reserved = targets.overlayReserved(in: view)
    request.reserved = reserved
    request.paneHeaders = targets.overlayPaneHeaders(in: view).map(OverlayGeometry.wire)
    request.targets = wanted.map { target in
      let (place, covers) = targets.overlayPlace(of: target, in: view)
      return OverlayGeometry.geometry(id: target.id, of: place, in: view, covers: covers)
    }
    let sizes =
      cards.compactMap { card in wholeSize(of: card.id).map { (card.id, $0) } }
      + messageOrder.compactMap { id in drawnMessages[id].map { (id, $0.hosting.fittingSize) } }
    request.measured = sizes.map { id, size in
      var measured = Zeno_OverlayMeasuredCard()
      measured.id = id
      measured.widthPt = Double(size.width)
      measured.heightPt = Double(size.height)
      return measured
    }
    request.messageCards = messageOrder
    request.backingScale = Double(view.window?.backingScaleFactor ?? 2)
    if let focused = focusedCard { request.focusedCard = focused }
    request.expandedStacks = expandedStacks.sorted()
    return request
  }

  /// What a card needs to show all of itself. One drawn cut keeps the size it had before that, or
  /// it would never be given more room again; an asking card re-measures its live draft offscreen
  /// so edits and Sending state update its natural height without touching the focused view.
  private func wholeSize(of id: String) -> CGSize? {
    guard let drawnCard = drawn[id] else { return nil }
    if drawnCard.cutPt != nil {
      if drawnCard.model.asks, let card = cards.first(where: { $0.id == id }) {
        let probe = NSHostingView(rootView: content(drawnCard.model, card: card, heightPt: nil))
        probe.sizingOptions = [.intrinsicContentSize]
        let whole = probe.fittingSize
        drawn[id]?.wholePt = whole
        return whole
      }
      if let whole = drawnCard.wholePt { return whole }
    }
    let whole = drawnCard.hosting.fittingSize
    drawn[id]?.wholePt = whole
    return whole
  }

  private func ask(_ request: Zeno_LayoutOverlays) -> Zeno_OverlayLayout? {
    passes += 1
    return Core.speaking(for: windowName()) { requests.layout(request) }
  }

  private func rememberMessageColumn(from layout: Zeno_OverlayLayout, safe: CGRect) {
    let rects = layout.placements.compactMap { placement -> CGRect? in
      guard drawnMessages[placement.id] != nil,
        placement.presentation == .shown, placement.hasRect
      else { return nil }
      return OverlayGeometry.rect(placement.rect)
    }
    guard let minX = rects.map(\.minX).min(), let maxX = rects.map(\.maxX).max(), maxX > minX
    else { return }
    messageColumn = (minX...maxX, safe)
  }

  private func rememberMessageWidth(from layout: Zeno_OverlayLayout, asked: Zeno_LayoutOverlays) {
    let measured = Dictionary(
      asked.measured.map { ($0.id, $0.widthPt) }, uniquingKeysWith: { first, _ in first })
    let cut = layout.placements.first { placement in
      drawnMessages[placement.id] != nil && placement.hasRect
        && placement.rect.widthPt < measured[placement.id] ?? 0
    }
    guard let cut else { return }
    cutMessageWidth = (CGFloat(cut.rect.widthPt), CGFloat(asked.safeRect.widthPt))
  }

  /// The cards to draw at the standard size because `layout` was short of room: every larger one
  /// when it left a card out, since the cards share the room, or else each one it cut short that
  /// is shorter at that size. Narrower text can take more lines than a smaller font saves.
  private func crowded(by layout: Zeno_OverlayLayout, asked: Zeno_LayoutOverlays) -> [String] {
    let larger = layout.placements.filter { placement in
      guard let card = drawn[placement.id],
        card.model.size != OverlayCardSize.standard.within(roomPt)
      else { return false }
      if card.model.asks, !card.chrome.isHidden || drafts[placement.id]?.delivery != .editing {
        return false
      }
      return true
    }
    let leftOut = layout.placements.contains { placement in
      drawn[placement.id] != nil
        && (placement.presentation == .folded
          || (placement.presentation == .suspended && placement.suspendedBecause == .covered))
    }
    if leftOut { return larger.map(\.id) }
    let heights = Dictionary(
      asked.measured.map { ($0.id, $0.heightPt) }, uniquingKeysWith: { first, _ in first })
    return larger.filter { placement in
      guard placement.presentation == .shown, placement.hasRect,
        let height = heights[placement.id], placement.rect.heightPt < height - 1
      else { return false }
      return standardHeightPt(of: placement.id).map { $0 < height - 1 } ?? false
    }.map(\.id)
  }

  private func standardHeightPt(of id: String) -> Double? {
    guard let card = cards.first(where: { $0.id == id }), var model = drawn[id]?.model else {
      return nil
    }
    model.size = .standard.within(roomPt)
    return Double(NSHostingView(rootView: content(model, card: card)).fittingSize.height)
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
      if let message = drawnMessages[placement.id] {
        placeMessage(placement.id, message.chrome, at: placement)
        continue
      }
      guard let card = byID[placement.id] else { continue }
      let shown = placement.presentation == .shown && !dismissed.contains(card.id)
      if shown, placement.hasRing { rings.append(OverlayGeometry.rect(placement.ring)) }
      if let drawn = drawn[card.id] {
        if shown, placement.hasRect {
          cut(card, to: placement.rect.heightPt)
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
      look: look(), increasedContrast: increaseContrast(), reduceMotion: reduceMotion())
    placeFolds(layout.folds)
    watchOutsideClicks(pinned)
  }

  // MARK: Cards

  private func refreshCards() {
    let look = look()
    let contrast = increaseContrast()
    // A card's keycap names the send chord, which a rebind changes with no change to the card.
    let chord = BannerReplyField.chord(sendChord())
    let rechorded = chord != drawnChord
    drawnChord = chord
    for card in cards where card.hasContent {
      let target = wanted.first { $0.id == card.target }
      let size =
        compact?.ids.contains(card.id) == true
        ? OverlayCardSize.standard.within(roomPt)
        : .preferred(for: card, on: target?.role, roomPt: roomPt)
      var model = OverlayCardModel(card, hostAction: target.flatMap(hostAction), size: size)
      model.entered = entered == card.id
      model.buttonRefusal = buttonRefusals[card.id]
      if var existing = drawn[card.id] {
        var withoutEntered = existing.model
        withoutEntered.entered = model.entered
        let sizeChanged = withoutEntered != model || rechorded
        if existing.model != model || rechorded {
          existing.model = model
          if sizeChanged {
            existing.cutPt = nil
            existing.wholePt = nil
          }
          existing.hosting.rootView = content(model, card: card, heightPt: existing.cutPt)
          existing.hosting.sendsReply = model.asks
          existing.chrome.setAccessibilityLabel(Self.label(model))
          drawn[card.id] = existing
        }
        existing.chrome.look = look
        existing.chrome.increasedContrast = contrast
        continue
      }
      let made = makeDrawn(model)
      made.hosting.rootView = content(model, card: card)
      drawn[card.id] = made
    }
  }

  /// A card's chrome and hosting view, hidden until the core places it.
  private func makeDrawn(_ model: OverlayCardModel) -> DrawnCard {
    let hosting = OverlayHostingView(rootView: AnyView(EmptyView()))
    hosting.sendsReply = model.asks
    hosting.sizingOptions = [.intrinsicContentSize]
    hosting.layer?.backgroundColor = .clear
    hosting.onEscape = { [weak self] in self?.leaveCard() }
    let chrome = OverlayCardChrome(content: hosting)
    chrome.look = look()
    chrome.increasedContrast = increaseContrast()
    chrome.isHidden = true
    chrome.setAccessibilityElement(true)
    chrome.setAccessibilityRole(.group)
    chrome.setAccessibilityLabel(Self.label(model))
    view.addSubview(chrome)
    return DrawnCard(chrome: chrome, hosting: hosting, model: model)
  }

  private static func label(_ model: OverlayCardModel) -> String {
    model.title.isEmpty ? "Overlay" : model.title
  }

  private func content(
    _ model: OverlayCardModel, card: Zeno_OverlayCardView, heightPt: CGFloat? = nil
  ) -> AnyView {
    let id = card.id
    let actions = OverlayCardActions(
      button: { [weak self] button in self?.pressed(button, on: id) },
      dismiss: { [weak self] in self?.dismiss(id) },
      host: { [weak self] in self?.pressedHostAction(on: id) },
      link: { [weak self] url in self?.onOpenLink(url, card.daemonID) })
    return AnyView(
      OverlayCardContent(
        model: model, actions: actions, draft: model.asks ? draft(for: id, model) : nil,
        reply: replyActions(for: id, choices: model.choices),
        chord: BannerReplyField.chord(sendChord()), heightPt: heightPt
      ).inPaneLook())
  }

  private func draft(for id: String, _ model: OverlayCardModel) -> OverlayDraft {
    let draft = drafts[id] ?? OverlayDraft()
    drafts[id] = draft
    draft.card = model
    return draft
  }

  private func replyActions(for id: String, choices: [Zeno_OverlayCardChoice])
    -> OverlayReplyActions
  {
    OverlayReplyActions(
      submit: { [weak self] in self?.submit(id) },
      copy: { [weak self] in
        guard let self, let draft = drafts[id] else { return }
        copy(draft.unsentText(choices: choices))
      },
      discard: { [weak self] in self?.discardOrphan(id) },
      leave: { [weak self] in self?.leaveCard() },
      endComposition: { [weak self] in self?.endComposition() ?? false },
      sends: { [weak self] press in
        SendChord.matches(self?.sendChord(), press)
          || BannerBoard.shared.alternateSendChords.contains { SendChord.matches($0, press) }
      })
  }

  /// Sends what is written and picked in card `id`. A refusal of the response itself means the
  /// card is no longer this window's to answer, which leaves the words orphaned here.
  func submit(_ id: String) {
    guard let card = cards.first(where: { $0.id == id }), card.answerable,
      let draft = drafts[id], let submit = draft.beginSubmit()
    else { return }
    var response = response(to: card)
    response.submit = submit
    if send(response, input: Self.input(of: NSApp.currentEvent)) != nil { draft.orphan() }
    // The field is disabled from here on, which would leave the keyboard with nothing.
    if focusedCard == id { leaveCard() }
    setNeedsLayout()
  }

  /// Sends from the card whose reply holds the keyboard: the menu's Send Message.
  func sendFocused() {
    guard let id = focusedCard, drafts[id] != nil else { return }
    submit(id)
  }

  /// Ends an input method's composition in the card field holding the keyboard, discarding what
  /// was being composed. False when nothing was being composed.
  func endComposition() -> Bool {
    guard let field = view.window?.firstResponder as? NSTextView, field.isDescendant(of: view)
    else { return false }
    return field.endComposition()
  }

  private func keepOrphan(_ id: String, _ card: DrawnCard, _ draft: OverlayDraft) {
    draft.orphan()
    var orphan = card
    orphan.model.entered = false
    orphan.hosting.takesKeyboard = false
    orphan.hosting.rootView = AnyView(
      OverlayCardContent(
        model: orphan.model,
        actions: OverlayCardActions(dismiss: { [weak self] in
          self?.discardOrphan(id)
        }), draft: draft, reply: replyActions(for: id, choices: card.model.choices)
      ).inPaneLook())
    orphans[id] = orphan
    // Shown where it was, at the size its words now take: even a card that was folded or
    // dismissed when it ended, or never drawn in this window, so the words are never lost
    // unseen.
    let size = orphan.hosting.fittingSize
    let origin =
      orphan.chrome.cardRect.isEmpty
      ? CGPoint(x: view.bounds.minX + 16, y: view.bounds.minY + 16) : orphan.chrome.cardRect.origin
    orphan.chrome.place(
      card: CGRect(origin: origin, size: size), arrowTip: nil, side: .unspecified)
    orphan.chrome.isHidden = false
    Core.debug("overlays.orphaned", ["card": id])
  }

  /// Takes an orphaned card's words away with it.
  func discardOrphan(_ id: String) {
    if let orphan = orphans.removeValue(forKey: id) {
      returnKeyboard(from: orphan.chrome)
      orphan.chrome.removeFromSuperview()
    } else if let card = drawn[id] {
      // Orphaned by a stale submit while this window still lists it: hidden until the change
      // that takes it away arrives.
      returnKeyboard(from: card.chrome)
      dismissed.insert(id)
      card.chrome.isHidden = true
    }
    drafts[id] = nil
  }

  private func placeMessage(
    _ id: String, _ chrome: OverlayCardChrome, at placement: Zeno_OverlayPlacement
  ) {
    let shown = placement.presentation == .shown && placement.hasRect
    if shown {
      let appearing = chrome.isHidden
      chrome.place(card: OverlayGeometry.rect(placement.rect), arrowTip: nil, side: .unspecified)
      chrome.isHidden = false
      if appearing { fadeIn(chrome) }
    } else {
      chrome.isHidden = true
    }
    guard messageShown[id] != shown else { return }
    messageShown[id] = shown
    messages?.messageCard(id, shown: shown)
  }

  /// Has a card keep its title and buttons inside `heightPt` when it needs more than that.
  private func cut(_ card: Zeno_OverlayCardView, to heightPt: CGFloat) {
    guard let existing = drawn[card.id], let whole = existing.wholePt else { return }
    let wanted = heightPt < whole.height - 1 ? heightPt : nil
    guard wanted != existing.cutPt else { return }
    drawn[card.id]?.cutPt = wanted
    existing.hosting.rootView = content(existing.model, card: card, heightPt: wanted)
  }

  private func place(_ drawn: DrawnCard, at placement: Zeno_OverlayPlacement) {
    let appearing = drawn.chrome.isHidden
    drawn.chrome.place(
      card: OverlayGeometry.rect(placement.rect),
      arrowTip: placement.hasArrowTip ? OverlayGeometry.point(placement.arrowTip) : nil,
      side: placement.side)
    drawn.chrome.isHidden = false
    guard appearing else { return }
    fadeIn(drawn.chrome)
  }

  private func fadeIn(_ chrome: OverlayCardChrome) {
    lastAppearanceAnimated = !reduceMotion()
    if lastAppearanceAnimated {
      chrome.alphaValue = 0
      NSAnimationContext.runAnimationGroup { context in
        context.duration = 0.12
        chrome.animator().alphaValue = 1
      }
    } else {
      chrome.alphaValue = 1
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

  @discardableResult
  private func send(_ response: Zeno_OverlayResponse, input: Zeno_HumanInput?) -> String? {
    Core.speaking(for: windowName()) { requests.respond(response, input) }
  }

  private func pressed(_ button: String, on id: String) {
    guard let card = cards.first(where: { $0.id == id }), card.answerable,
      card.content.actions.contains(where: { $0.id == button })
    else { return }
    if buttonRefusals.removeValue(forKey: id) != nil {
      refreshCards()
      setNeedsLayout()
    }
    var response = response(to: card)
    response.button = button
    if let reason = send(response, input: Self.input(of: NSApp.currentEvent)) {
      noteButtonRefused(card: id, reason: reason)
    }
  }

  private func dismiss(_ id: String) {
    guard let card = cards.first(where: { $0.id == id }) else { return }
    dismissed.insert(id)
    drawn[id]?.chrome.isHidden = true
    setNeedsLayout()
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

  /// Opens or closes a fold so the core lays its cards out across the container height or back to
  /// the folded budget.
  func toggle(stack: String) {
    if expandedStacks.remove(stack) == nil { expandedStacks.insert(stack) }
    setNeedsLayout()
  }

  // MARK: The keyboard

  /// The card whose content holds the keyboard, which the core keeps still.
  var focusedCard: String? {
    guard let responder = view.window?.firstResponder as? NSView else { return nil }
    return drawn.first { responder.isDescendant(of: $0.value.hosting) }?.key
      ?? drawnMessages.first { responder.isDescendant(of: $0.value.hosting) }?.key
  }

  /// Whether a card's field or answer, a message's included, holds the keyboard.
  var holdsKeyboard: Bool {
    guard let responder = view.window?.firstResponder as? NSView else { return false }
    return responder.isDescendant(of: view)
  }

  /// Notes where the keyboard is as a click lands in a card, so Escape can give it back there.
  func noteClick() {
    guard let window = view.window else { return }
    let inside = (window.firstResponder as? NSView).map { $0.isDescendant(of: view) } ?? false
    if !inside { keyboardBefore = window.firstResponder }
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
    guard window.makeFirstResponder(drawn.hosting) else { return false }
    // A card that asks takes the keyboard into its field, where the person writes.
    if drawn.model.composer != nil, let field = Self.firstField(in: drawn.hosting) {
      window.makeFirstResponder(field)
    }
    return true
  }

  /// Moves the keyboard into a message card's reply field. False when it has none.
  @discardableResult
  func enterMessage(_ id: String) -> Bool {
    guard let message = drawnMessages[id], !message.chrome.isHidden, let window = view.window,
      let field = Self.firstField(in: message.hosting)
    else { return false }
    releaseEntered(in: window)
    return window.makeFirstResponder(field)
  }

  /// The first editable text view in a card's hosting view. SwiftUI builds a `TextEditor`'s
  /// text view only once the hosting view is laid out, which a card that has not been drawn
  /// since it changed has not been.
  static func firstField(in hosting: NSView) -> NSTextView? {
    hosting.layoutSubtreeIfNeeded()
    return editableText(in: hosting)
  }

  private static func editableText(in view: NSView) -> NSTextView? {
    if let field = view as? NSTextView, field.isEditable { return field }
    for subview in view.subviews {
      if let field = editableText(in: subview) { return field }
    }
    return nil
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
    case message(String)
    case card(String)
    case fold(String)
  }

  /// Moves the keyboard to the overlay after the one holding it - each card that shows, in the
  /// order the core lists them, then each fold's pill - or to the first when it is in none, and
  /// says which card it reached and who published it. False when nothing shows to enter.
  @discardableResult
  func enterNext() -> Bool {
    let shown = cards.filter { drawn[$0.id].map { !$0.chrome.isHidden } ?? false }
    let messages = messageOrder.filter { id in
      drawnMessages[id].map { !$0.chrome.isHidden && Self.firstField(in: $0.hosting) != nil }
        ?? false
    }
    let stops =
      messages.map(Stop.message) + shown.map { Stop.card($0.id) }
      + folds.keys.sorted().map { Stop.fold($0) }
    guard !stops.isEmpty else { return false }
    let holding = focusedCard.flatMap { id in drawnMessages[id] != nil ? Stop.message(id) : nil }
    let current = holding ?? entered.map(Stop.card) ?? enteredFold.map(Stop.fold)
    let next = current.flatMap { stops.firstIndex(of: $0) }.map { stops[($0 + 1) % stops.count] }
    switch next ?? stops[0] {
    case .message(let id):
      guard enterMessage(id) else { return false }
      announce(drawnMessages[id]?.chrome.accessibilityLabel() ?? "Message")
      return true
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
    } else if focusedCard != nil {
      // A message card's field, which needs no taking back.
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

  /// Takes down every plugin card and fold. Message cards and orphaned drafts stay.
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
    view.backdrop.draw(
      rings: [], spotlight: nil, look: look(), increasedContrast: false, reduceMotion: true)
    watchOutsideClicks(false)
    lastLayout = nil
  }

  /// Draws nothing more and stops watching clicks: the window is going.
  func windowClosed() {
    cards = []
    wanted = []
    messages = nil
    for id in Array(orphans.keys) { discardOrphan(id) }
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

  func chrome(for id: String) -> OverlayCardChrome? {
    drawn[id]?.chrome ?? orphans[id]?.chrome ?? drawnMessages[id]?.chrome
  }
  func hosting(for id: String) -> OverlayHostingView<AnyView>? {
    drawn[id]?.hosting ?? orphans[id]?.hosting ?? drawnMessages[id]?.hosting
  }
  func draftFor(_ id: String) -> OverlayDraft? { drafts[id] }
  var orphanIDs: [String] { orphans.keys.sorted() }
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
    if hit === self || hit === backdrop { return nil }
    if hit != nil, NSApp.currentEvent?.type == .leftMouseDown { host?.noteClick() }
    return hit
  }

  override func setFrameSize(_ newSize: NSSize) {
    let heightChanged = newSize.height != frame.height
    super.setFrameSize(newSize)
    backdrop.frame = bounds
    // A message card's height depends on the room the window has, so they are drawn again.
    if heightChanged { host?.messagesChanged() }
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
  private(set) var halos: [OverlayHaloLayer] = []
  private(set) var rings: [CGRect] = []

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

  /// Dims everything but `spotlight`, and draws a halo around each of `rings`, whose light keeps a
  /// plugin's emphasis from being mistaken for the plain ring around the pane that has the
  /// keyboard. The light travels unless `reduceMotion`.
  func draw(
    rings wanted: [CGRect], spotlight cutout: CGRect?, look: PaneLook,
    increasedContrast: Bool, reduceMotion: Bool
  ) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    rings = wanted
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
    while halos.count > wanted.count {
      halos.removeLast().removeFromSuperlayer()
    }
    while halos.count < wanted.count {
      let halo = OverlayHaloLayer()
      layer?.addSublayer(halo)
      halos.append(halo)
    }
    guard !wanted.isEmpty else { return }
    let palette = ChromePalette.current(for: NSApp?.effectiveAppearance ?? .currentDrawing())
    let colors = OverlayHaloLayer.colors(palette, look: look)
    for (halo, ring) in zip(halos, wanted) {
      halo.draw(
        ring, within: bounds, look: look, colors: colors, increasedContrast: increasedContrast,
        traveling: !reduceMotion)
    }
  }
}

extension Zeno_OverlayCardView {
  /// Whether `card` replaced this one: an update keeps its slot's number and is given a new id.
  /// A link's card has no generation and is never updated this way.
  fileprivate func isEarlierVersion(of card: Zeno_OverlayCardView) -> Bool {
    generation > 0 && card.generation > 0 && daemonID == card.daemonID
      && sequence > 0 && sequence == card.sequence
  }
}

extension Duration {
  fileprivate var microseconds: Int64 {
    components.seconds * 1_000_000 + components.attoseconds / 1_000_000_000_000
  }
}
