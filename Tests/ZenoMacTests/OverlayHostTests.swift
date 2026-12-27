import AppKit
import SwiftUI
import Testing

@testable import ZenoMac

// The window's side of overlays: what it reports to the core about where things are, and what it
// draws of the core's answer. The core decides placement, so each test hands the host a layout
// as the core would and checks what the person would see, hear and be able to press.

@Suite("overlay cards", .ownsTheSeam)
@MainActor
struct OverlayHostTests {
  /// A window holding one pane-sized view the cards point at, with the keyboard in a text view.
  private final class Fixture: OverlayTargets {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.titled],
      backing: .buffered, defer: false)
    let root = NSView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
    let pane = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    let typing = NSTextView(frame: NSRect(x: 0, y: 0, width: 100, height: 20))
    let host = OverlayHost()
    var places: [String: OverlayGeometry.Place] = [:]
    var covers: [CGRect] = []
    var safeRect: CGRect?
    var reserved: [Zeno_OverlayReserved] = []
    var asked: [Zeno_LayoutOverlays] = []
    var responses: [(Zeno_OverlayResponse, Zeno_HumanInput?)] = []
    var announced: [String] = []
    /// What the core answers the next pass with, given what it was asked.
    var answer: (Zeno_LayoutOverlays) -> Zeno_OverlayLayout? = { _ in nil }

    init() {
      window.isReleasedWhenClosed = false
      window.contentView = root
      root.addSubview(pane)
      root.addSubview(typing)
      host.view.frame = root.bounds
      root.addSubview(host.view)
      window.makeFirstResponder(typing)
      host.targets = self
      host.announce = { [unowned self] in announced.append($0) }
      host.reduceMotion = { false }
      host.increaseContrast = { false }
      host.requests = OverlayRequests(
        layout: { [unowned self] request in
          asked.append(request)
          return answer(request)
        },
        respond: { [unowned self] in
          responses.append(($0, $1))
          return nil
        })
    }

    func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
      -> (place: OverlayGeometry.Place, covers: [CGRect])
    {
      (places[target.id] ?? .view(pane), covers)
    }
    func overlaySafeRect(in root: NSView) -> CGRect { safeRect ?? root.bounds }
    func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] { reserved }

    /// What a click at `point`, in the host view's own flipped coordinates, lands on.
    func hit(_ point: NSPoint) -> NSView? {
      host.view.hitTest(host.view.convert(point, to: root))
    }

    var presented: [Zeno_OverlayPresented] {
      responses.compactMap { if case .presented(let shown) = $0.0.response { shown } else { nil } }
    }
  }

  private func target(_ id: String = "t1", role: Zeno_OverlayTargetRole = .paneBody)
    -> Zeno_OverlayTarget
  {
    var target = Zeno_OverlayTarget()
    target.id = id
    target.role = role
    target.daemonID = "local"
    target.paneID = "p1"
    target.matchHandle = role == .terminalMatch ? "lm-test" : ""
    return target
  }

  private func card(
    _ id: String = "c1", target: String = "t1", title: String = "Tests failed",
    tone: Zeno_OverlayCardTone = .warning, answerable: Bool = true
  ) -> Zeno_OverlayCardView {
    var card = Zeno_OverlayCardView()
    card.id = id
    card.target = target
    card.generation = 3
    card.answerable = answerable
    card.provenance = "ci on local"
    var content = Zeno_OverlayCardContent()
    content.title = title
    content.tone = tone
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = "Two tests failed in the seam."
    paragraph.paragraph.runs = [run]
    content.body = [paragraph]
    var retry = Zeno_OverlayCardButton()
    retry.id = "retry"
    retry.label = "Retry"
    content.actions = [retry]
    card.content = content
    return card
  }

  private func changed(
    revision: UInt64 = 1, targets: [Zeno_OverlayTarget], cards: [Zeno_OverlayCardView]
  ) -> Zeno_OverlaysChanged {
    var changed = Zeno_OverlaysChanged()
    changed.revision = revision
    changed.targets = targets
    changed.cards = cards
    return changed
  }

  private func rect(_ x: Double, _ y: Double, _ width: Double, _ height: Double)
    -> Zeno_OverlayRect
  {
    OverlayGeometry.wire(CGRect(x: x, y: y, width: width, height: height))
  }

  private func point(_ x: Double, _ y: Double) -> Zeno_OverlayPoint {
    var point = Zeno_OverlayPoint()
    point.xPt = x
    point.yPt = y
    return point
  }

  @Test("only live chrome cards with automatic placement need room beside the picker")
  func chromeCardFootprint() async throws {
    let fixture = Fixture()
    var auto = card("auto", target: "chrome")
    auto.beside.side = .auto
    auto.beside.gapPt = 8
    var explicit = card("explicit", target: "chrome")
    explicit.beside.side = .below
    explicit.beside.gapPt = 24
    fixture.host.apply(
      changed(targets: [target("chrome", role: .windowChrome)], cards: [auto, explicit]))

    let size = try #require(fixture.host.hosting(for: "auto")).fittingSize
    #expect(
      fixture.host.windowChromeCardFootprint
        == CGSize(
          width: size.width + 8, height: size.height + 8))
    func drainLayoutRequests() async {
      await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
        RunLoop.main.perform(inModes: [.common]) { done.resume() }
      }
    }
    await drainLayoutRequests()
    let beforeDismiss = fixture.host.passes
    fixture.host.pressDismiss("auto")
    #expect(fixture.host.windowChromeCardFootprint == .zero)
    await drainLayoutRequests()
    #expect(fixture.host.passes == beforeDismiss + 1)
  }

  /// The core's answer to `request`, placing every card it lists the same way.
  private func shown(
    _ request: Zeno_LayoutOverlays, ids: [String] = ["c1"], at card: Zeno_OverlayRect? = nil,
    tip: Zeno_OverlayPoint? = nil, side: Zeno_OverlayCardSide = .above
  ) -> Zeno_OverlayLayout {
    var layout = Zeno_OverlayLayout()
    layout.revision = request.revision
    layout.layoutEpoch = request.layoutEpoch
    layout.placements = ids.map { id in
      var placement = Zeno_OverlayPlacement()
      placement.id = id
      placement.presentation = .shown
      placement.rect = card ?? rect(100, 100, 300, 80)
      if let tip { placement.arrowTip = tip }
      placement.side = side
      return placement
    }
    return layout
  }

  @Test("with no overlays nothing is measured, asked or drawn")
  func nothingWithoutOverlays() {
    let fixture = Fixture()
    fixture.host.setNeedsLayout()
    fixture.host.layoutNow()
    fixture.host.apply(changed(targets: [], cards: []))
    fixture.host.setNeedsLayout()
    fixture.host.refresh()
    fixture.host.layoutNow()
    #expect(fixture.host.passes == 0)
    #expect(fixture.asked.isEmpty)
    #expect(fixture.host.view.subviews.count == 1, "only the backdrop")
  }

  @Test(
    "messages that move ask for a pass only while a card points at one", arguments: [true, false])
  func messagesThatMove(pointedAt: Bool) async {
    let fixture = Fixture()
    fixture.answer = { shown($0) }
    let role: Zeno_OverlayTargetRole = pointedAt ? .message : .paneBody
    fixture.host.apply(changed(targets: [target(role: role)], cards: [card()]))
    fixture.host.layoutNow()
    func endOfTurn() async {
      await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
        RunLoop.main.perform(inModes: [.common]) { done.resume() }
      }
    }
    await endOfTurn()
    let before = fixture.host.passes
    fixture.host.messagesMoved()
    await endOfTurn()
    #expect(fixture.host.passes == before + (pointedAt ? 1 : 0))
  }

  @Test("a pass reports the target's geometry, the card's size, the scale and the epoch")
  func aPassReportsWhatTheCoreNeeds() throws {
    let fixture = Fixture()
    fixture.reserved = {
      var reserved = Zeno_OverlayReserved()
      reserved.rect = rect(600, 20, 180, 60)
      reserved.layer = .messages
      return [reserved]
    }()
    fixture.host.apply(changed(revision: 7, targets: [target()], cards: [card()]))
    fixture.host.layoutNow()

    let request = try #require(fixture.asked.last)
    #expect(request.revision == 7)
    #expect(request.layoutEpoch == fixture.host.epoch)
    #expect(request.backingScale == Double(fixture.window.backingScaleFactor))
    #expect(request.reserved == fixture.reserved)
    let geometry = try #require(request.targets.first)
    #expect(geometry.id == "t1")
    #expect(geometry.visibility == .visible)
    // The host view is flipped: the pane at the root's bottom left is 300pt down from the top.
    #expect(
      OverlayGeometry.rect(geometry.visibleRect) == CGRect(x: 0, y: 300, width: 400, height: 300))
    let measured = try #require(request.measured.first)
    #expect(measured.id == "c1")
    #expect(measured.widthPt == Double(OverlayCardSize.standard.widthPt))
    #expect(measured.heightPt > 0)
    #expect(request.focusedCard.isEmpty)
  }

  private func codeBlock(columns: Int) -> Zeno_MarkdownBlock {
    var block = Zeno_MarkdownBlock()
    block.code.text = String(repeating: "x", count: columns)
    return block
  }

  @Test("a card that guides is drawn larger than one in a corner, and never wider than the window")
  func guidesAreLarger() throws {
    var beside = card("beside")
    beside.beside.side = .above
    beside.layer = .guide
    var centered = card("centered", target: "window")
    centered.inside.position = .center
    centered.layer = .hud
    var corner = card("corner", target: "window")
    corner.inside.position = .topRight
    corner.layer = .hud
    let targets = [target(), target("window", role: .window)]

    let fixture = Fixture()
    fixture.host.apply(changed(targets: targets, cards: [beside, centered, corner]))
    fixture.host.layoutNow()
    let widths = try #require(fixture.asked.last).measured.map(\.widthPt)
    let standard = Double(OverlayCardSize.standard.widthPt)
    let guide = Double(OverlayCardSize.guide.widthPt)
    #expect(widths == [guide, guide, standard])

    fixture.safeRect = CGRect(x: 0, y: 0, width: 280, height: 600)
    fixture.host.layoutNow()
    #expect(try #require(fixture.asked.last).measured.map(\.widthPt) == [280, 280, 280])
  }

  @Test("a card grows to keep its code on one line, up to the widest a card may be")
  func codeWidensACard() throws {
    func measured(_ body: [Zeno_MarkdownBlock], guide: Bool = false) throws -> CGSize {
      let fixture = Fixture()
      var shown = card()
      shown.content.body = body
      if guide { shown.layer = .guide }
      fixture.host.apply(changed(targets: [target()], cards: [shown]))
      fixture.host.layoutNow()
      let size = try #require(fixture.asked.last?.measured.first)
      return CGSize(width: size.widthPt, height: size.heightPt)
    }
    let short = try measured([codeBlock(columns: 4)])
    let snippet = try measured([codeBlock(columns: 44)])
    let long = try measured([codeBlock(columns: 200)])
    var quote = Zeno_MarkdownBlock()
    quote.quote.blocks = [codeBlock(columns: 44)]
    let quoted = try measured([quote])
    #expect(short.width == OverlayCardSize.standard.widthPt)
    #expect(snippet.width > short.width)
    #expect(snippet.height == short.height, "the line did not wrap")
    #expect(quoted.width == snippet.width + MarkdownBlocksView.quoteIndentPt)
    #expect(quoted.height == snippet.height, "the quoted line did not wrap")
    #expect(long.width == OverlayCardSize.widestPt)
    #expect(long.height > short.height)
    #expect(
      try measured([codeBlock(columns: 48)], guide: true).height
        == measured([codeBlock(columns: 4)], guide: true).height, "48 columns fit in a guide")
  }

  @Test("a guide the window has no room for is asked about once more at the standard size")
  func aCrowdedGuideShrinks() throws {
    let fixture = Fixture()
    var guide = card()
    guide.layer = .guide
    let standard = Double(OverlayCardSize.standard.widthPt)
    fixture.answer = { request in
      var layout = self.roomy(request)
      if request.measured[0].widthPt > standard {
        layout.placements[0].presentation = .suspended
        layout.placements[0].suspendedBecause = .covered
        layout.placements[0].clearRect()
      }
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [guide]))
    fixture.host.layoutNow()
    #expect(fixture.asked.count == 2)
    #expect(fixture.host.chrome(for: "c1")?.isHidden == false)
    #expect(fixture.presented.map(\.visible) == [true], "never reported as hidden")

    fixture.host.layoutNow()
    #expect(fixture.asked.count == 3, "a window that stayed as it was is not asked twice again")

    fixture.answer = { self.roomy($0) }
    fixture.safeRect = CGRect(x: 0, y: 0, width: 790, height: 600)
    fixture.host.layoutNow()
    #expect(
      fixture.asked.last?.measured.first?.widthPt == Double(OverlayCardSize.guide.widthPt),
      "a window that changed may have room")
  }

  @Test("a guide that is shown again at the standard size is reported visible again")
  func aShrunkGuideIsReportedAgain() throws {
    let fixture = Fixture()
    var guide = card()
    guide.layer = .guide
    fixture.answer = { self.roomy($0) }
    fixture.host.apply(changed(targets: [target()], cards: [guide]))
    fixture.host.layoutNow()
    #expect(fixture.presented.map(\.visible) == [true])

    let standard = Double(OverlayCardSize.standard.widthPt)
    fixture.answer = { request in
      var layout = self.roomy(request)
      if request.measured[0].widthPt > standard {
        layout.placements[0].presentation = .suspended
        layout.placements[0].suspendedBecause = .covered
      }
      return layout
    }
    fixture.safeRect = CGRect(x: 0, y: 0, width: 700, height: 600)
    fixture.host.layoutNow()
    #expect(
      fixture.presented.map(\.visible) == [true, true],
      "the core counted it as hidden when it had no room for it")
  }

  @Test("a guide cut short, or one that leaves another card out, takes the standard size")
  func guidesGiveUpRoom() throws {
    var guide = card()
    guide.layer = .guide
    let standard = Double(OverlayCardSize.standard.widthPt)

    let short = Fixture()
    short.answer = { request in
      var layout = self.roomy(request)
      if request.measured[0].widthPt > standard { layout.placements[0].rect.heightPt -= 20 }
      return layout
    }
    short.host.apply(changed(targets: [target()], cards: [guide]))
    short.host.layoutNow()
    #expect(short.asked.last?.measured.map(\.widthPt) == [standard])

    let code = Fixture()
    code.answer = { request in
      var layout = self.roomy(request)
      if request.measured[0].widthPt > standard { layout.placements[0].rect.heightPt -= 20 }
      return layout
    }
    var widened = card()
    widened.content.body = [codeBlock(columns: 44)]
    code.host.apply(changed(targets: [target()], cards: [widened]))
    code.host.layoutNow()
    #expect(
      (code.asked.last?.measured.first?.widthPt ?? 0) > standard,
      "its code would wrap at the standard width, and it would be taller")
    #expect(code.asked.count == 1)

    let shared = Fixture()
    shared.answer = { request in
      var layout = self.roomy(request)
      if request.measured[0].widthPt > standard { layout.placements[1].presentation = .folded }
      return layout
    }
    shared.host.apply(changed(targets: [target()], cards: [guide, card("c2")]))
    shared.host.layoutNow()
    #expect(shared.asked.last?.measured.map(\.widthPt) == [standard, standard])
    #expect(shared.host.chrome(for: "c2")?.isHidden == false)
  }

  @Test("a card given less height than it needs stays inside it, and is whole again with room")
  func aCutCardStaysInItsBox() throws {
    let fixture = Fixture()
    var tall = card()
    tall.content.body = (1...6).map { line in
      var block = Zeno_MarkdownBlock()
      var run = Zeno_MarkdownRun()
      run.text = "Line \(line) of the tide report."
      block.paragraph.runs = [run]
      return block
    }
    tall.content.actions = (0..<4).map { index in
      var button = Zeno_OverlayCardButton()
      button.id = String(index)
      button.label = "Sail on the evening tide \(index)"
      return button
    }
    var givenPt = 210.0
    fixture.answer = { request in
      var layout = self.roomy(request)
      layout.placements[0].rect.heightPt = min(givenPt, request.measured[0].heightPt)
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [tall]))
    fixture.host.layoutNow()
    let whole = try #require(fixture.asked.last?.measured.first?.heightPt)
    #expect(whole > givenPt)
    let chrome = try #require(fixture.host.chrome(for: "c1"))
    #expect(Double(chrome.cardRect.height) == givenPt)
    #expect(Double(chrome.content.fittingSize.height) == givenPt)
    #expect(scrolls(in: chrome.content))

    givenPt = 90
    fixture.host.layoutNow()
    #expect(
      Double(chrome.content.fittingSize.height) == givenPt, "too short for the buttons as well")

    givenPt = 1000
    fixture.host.layoutNow()
    #expect(fixture.asked.last?.measured.first?.heightPt == whole, "it still asks for all it needs")
    #expect(Double(chrome.content.fittingSize.height) == whole)
    #expect(!scrolls(in: chrome.content))
  }

  @Test(
    "with raised limits a very long card stays inside the window with its close control in reach")
  func withRaisedLimitsALongCardKeepsCloseInReach() throws {
    let fixture = Fixture()
    var tall = card()
    tall.content.body = (1...80).map { line in
      var block = Zeno_MarkdownBlock()
      var run = Zeno_MarkdownRun()
      run.text = "Paragraph \(line) of a very long card that exceeds the window height."
      block.paragraph.runs = [run]
      return block
    }
    let maxHeight = 600.0 * 0.90
    fixture.answer = { request in
      var layout = self.roomy(request)
      let height = min(maxHeight, request.measured[0].heightPt)
      layout.placements[0].rect = self.rect(484, 16, request.measured[0].widthPt, height)
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [tall]))
    fixture.host.layoutNow()
    let chrome = try #require(fixture.host.chrome(for: "c1"))
    chrome.layoutSubtreeIfNeeded()
    #expect(chrome.frame.minY >= 0 && chrome.frame.maxY <= 600)
    #expect(Double(chrome.content.fittingSize.height) <= maxHeight + 0.5)
    let scrollView = try #require(firstScrollView(in: chrome.content))
    let scrollInChrome = chrome.convert(scrollView.bounds, from: scrollView)
    #expect(chrome.bounds.contains(scrollInChrome))
    #expect(
      chrome.bounds.height - scrollInChrome.height >= 20,
      "the header holding Dismiss stays pinned outside the scrolling body")
    fixture.host.pressDismiss("c1")
    #expect(fixture.responses.last?.0.response == .dismiss(Zeno_OverlayDismiss()))
    #expect(chrome.isHidden)
  }

  private func firstScrollView(in view: NSView) -> NSScrollView? {
    view.layoutSubtreeIfNeeded()
    if let scroll = view as? NSScrollView { return scroll }
    for subview in view.subviews {
      if let found = firstScrollView(in: subview) { return found }
    }
    return nil
  }

  @Test("a card that asks stays inside its given height without replacing its reply field")
  func anAskingCardCutsWithoutLosingItsField() throws {
    let fixture = Fixture()
    var cutByPt = 0.0
    fixture.answer = { request in
      var layout = self.roomy(request)
      layout.placements[0].rect.heightPt -= cutByPt
      return layout
    }
    let question = aQuestionCard()
    fixture.host.apply(changed(targets: [target("window", role: .window)], cards: [question]))
    fixture.host.layoutNow()
    let chrome = try #require(fixture.host.chrome(for: question.id))
    let content = chrome.content
    let whole = content.fittingSize.height
    #expect(scrolls(in: content))

    let field = try #require(OverlayHost.firstField(in: content))
    #expect(fixture.host.enterCard(question.id))
    #expect(fixture.window.firstResponder === field)

    for given in [30.0, 60.0, 0.0] {
      cutByPt = given
      fixture.host.layoutNow()
      #expect(
        abs(content.fittingSize.height - (whole - given)) <= 1,
        "cut by \(given) pt stays inside its box")
      #expect(
        OverlayHost.firstField(in: content) === field,
        "the reply field is kept across height changes (\(given) pt)")
      #expect(
        fixture.window.firstResponder === field,
        "keyboard focus stays in the reply field (\(given) pt)")
    }
  }

  private func scrolls(in view: NSView) -> Bool {
    view.layoutSubtreeIfNeeded()
    return view is NSScrollView || view.subviews.contains(where: scrolls)
  }

  /// Every card shown at the size it was measured.
  private func roomy(_ request: Zeno_LayoutOverlays) -> Zeno_OverlayLayout {
    var layout = shown(request, ids: request.measured.map(\.id))
    for (index, measured) in request.measured.enumerated() {
      layout.placements[index].rect = rect(0, 0, measured.widthPt, measured.heightPt)
    }
    return layout
  }

  @Test("buttons too wide for one row wrap onto as few rows as hold them, inside the card")
  func wideButtonsWrap() throws {
    let fixture = Fixture()
    fixture.host.apply(changed(revision: 1, targets: [target()], cards: [card()]))
    fixture.host.layoutNow()
    let one = try #require(fixture.asked.last?.measured.first)

    func measured(_ labels: [String]) throws -> Zeno_OverlayMeasuredCard {
      var wide = card()
      wide.content.actions = labels.map {
        var button = Zeno_OverlayCardButton()
        button.id = $0.lowercased().replacingOccurrences(of: " ", with: "_")
        button.label = $0
        return button
      }
      fixture.host.apply(changed(revision: 2, targets: [target()], cards: [wide]))
      fixture.host.layoutNow()
      return try #require(fixture.asked.last?.measured.first)
    }
    let two = try measured(["Close practice window", "Keep practice panes"])
    let three = try measured(["Close practice window", "Keep practice panes", "Restart"])
    let long = try measured(Array(repeating: "Close the practice window", count: 3))

    #expect(three.widthPt == Double(OverlayCardSize.standard.widthPt))
    let row = two.heightPt - one.heightPt
    #expect(row == 0, "two of them fit on one row")
    let added = three.heightPt - one.heightPt
    #expect(added > 10, "the third wraps")
    #expect(long.heightPt - one.heightPt == 2 * added, "each on a row of its own when none fit")
    #expect(
      try measured(["Retry"]).heightPt == one.heightPt,
      "a card keeps no height from what it showed before")
  }

  @Test("a card beside its target is drawn where the core put it, its arrow on the near edge")
  func theArrow() throws {
    let fixture = Fixture()
    fixture.answer = { self.shown($0, tip: self.point(250, 200), side: .above) }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()

    let chrome = try #require(fixture.host.chrome(for: "c1"))
    #expect(!chrome.isHidden)
    #expect(chrome.cardRect == CGRect(x: 100, y: 100, width: 300, height: 80))
    #expect(chrome.frame == CGRect(x: 100, y: 100, width: 300, height: 100), "grown to the tip")
    // Just inside the tip is the card's; beside the tip is the pane's, under the card's frame.
    let nearTip = NSPoint(x: 250, y: 197)
    #expect(fixture.hit(nearTip) != nil)
    #expect(chrome.hitTest(NSPoint(x: 120, y: 195)) == nil)
    #expect(fixture.hit(NSPoint(x: 120, y: 195)) == nil, "passes through")
  }

  @Test("an arrow whose target is at the card's corner keeps its base clear of the corner")
  func theArrowIsClamped() throws {
    let fixture = Fixture()
    fixture.answer = { self.shown($0, tip: self.point(102, 200), side: .above) }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()

    let chrome = try #require(fixture.host.chrome(for: "c1"))
    let outline = chrome.outline
    let inset = OverlayCardChrome.cornerRadius + OverlayCardChrome.arrowHalfWidth
    // In the chrome's own coordinates the card's bottom edge is at 80 and its left at 0.
    #expect(outline.contains(CGPoint(x: inset, y: 81)), "the base sits past the corner")
    #expect(!outline.contains(CGPoint(x: 1, y: 81)), "nothing below the rounded corner")
    #expect(outline.contains(CGPoint(x: 3.2, y: 98)), "and the tip is still where it was put")
  }

  @Test("an answer to an older pass or revision is dropped")
  func staleAnswersAreDropped() throws {
    let fixture = Fixture()
    fixture.answer = { self.shown($0) }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()
    let first = try #require(fixture.host.lastLayout)
    fixture.host.layoutNow()
    let current = try #require(fixture.host.lastLayout)
    #expect(current.layoutEpoch == first.layoutEpoch + 1)

    var late = shown(fixture.asked[0], at: rect(0, 0, 50, 50))
    late.layoutEpoch = first.layoutEpoch
    fixture.host.apply(late, epoch: first.layoutEpoch)
    #expect(fixture.host.lastLayout == current)
    #expect(
      fixture.host.chrome(for: "c1")?.cardRect == CGRect(x: 100, y: 100, width: 300, height: 80))

    var otherRevision = shown(fixture.asked[1])
    otherRevision.revision = 99
    fixture.host.apply(otherRevision, epoch: fixture.host.epoch)
    #expect(fixture.host.lastLayout == current)
  }

  @Test("a card is announced once and its presentation reported once per change")
  func announcedOnce() {
    let fixture = Fixture()
    var suspended = false
    fixture.answer = { request in
      var layout = self.shown(request)
      if suspended {
        layout.placements[0].presentation = .suspended
        layout.placements[0].clearRect()
        layout.placements[0].suspendedBecause = .covered
      }
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    for _ in 0..<3 { fixture.host.layoutNow() }
    #expect(fixture.announced == ["Warning. Tests failed. Two tests failed in the seam."])
    #expect(fixture.presented.map(\.visible) == [true])

    suspended = true
    fixture.host.layoutNow()
    fixture.host.layoutNow()
    #expect(fixture.host.chrome(for: "c1")?.isHidden == true)
    suspended = false
    fixture.host.layoutNow()
    #expect(fixture.presented.map(\.visible) == [true, false, true])
    #expect(fixture.presented[1].because == .covered)
    #expect(fixture.announced.count == 1, "coming back is not a new card")
    #expect(fixture.responses.allSatisfy { $0.1 == nil }, "a report is not the person's")
  }

  @Test("nothing a card does takes the keyboard from the pane that has it")
  func noFocusSteal() throws {
    let fixture = Fixture()
    fixture.answer = { self.shown($0) }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()
    fixture.host.refresh()
    fixture.host.layoutNow()
    fixture.host.press("retry", on: "c1")
    #expect(fixture.window.firstResponder === fixture.typing)
    #expect(fixture.host.hosting(for: "c1")?.acceptsFirstResponder == false)

    #expect(fixture.host.enterCard("c1"))
    #expect(fixture.host.focusedCard == "c1")
    fixture.host.layoutNow()
    #expect(fixture.asked.last?.focusedCard == "c1", "the core is told which card to keep still")
    fixture.host.hosting(for: "c1")?.cancelOperation(nil)
    #expect(fixture.window.firstResponder === fixture.typing, "Escape gives the keyboard back")
    #expect(fixture.host.focusedCard == nil)

    #expect(fixture.host.enterCard("c1"))
    fixture.window.makeFirstResponder(fixture.typing)
    fixture.host.layoutNow()
    #expect(
      fixture.host.hosting(for: "c1")?.acceptsFirstResponder == false,
      "clicking back into the pane leaves the card")
  }

  @Test("a button press answers the card, as the person's, and a card from elsewhere cannot")
  func buttonsAnswer() throws {
    let fixture = Fixture()
    fixture.answer = { self.shown($0, ids: ["c1", "c2"]) }
    fixture.host.apply(
      changed(
        revision: 4, targets: [target()],
        cards: [card(), card("c2", answerable: false)]))
    fixture.host.layoutNow()
    let before = fixture.responses.count

    fixture.host.press("retry", on: "c1")
    fixture.host.press("retry", on: "c2")
    fixture.host.press("no-such-button", on: "c1")
    let pressed = fixture.responses.dropFirst(before)
    #expect(pressed.count == 1)
    let (response, input) = try #require(pressed.first)
    #expect(response.card == "c1")
    #expect(response.revision == 4)
    #expect(response.generation == 3)
    #expect(response.button == "retry")
    #expect(input == .accessibility, "a press with no event behind it")

    fixture.host.pressDismiss("c1")
    #expect(fixture.responses.last?.0.response == .dismiss(Zeno_OverlayDismiss()))
    #expect(fixture.host.chrome(for: "c1")?.isHidden == true)
  }

  @Test("a link card is dismissed by ending its match, not by answering the card")
  func linkCardsEndTheirMatch() {
    let fixture = Fixture()
    var ended: [String] = []
    fixture.host.onDismissLink = { ended.append($0) }
    fixture.answer = { self.shown($0) }
    fixture.host.apply(changed(targets: [target(role: .terminalMatch)], cards: [card()]))
    fixture.host.layoutNow()
    let before = fixture.responses.count
    fixture.host.pressDismiss("c1")
    #expect(ended == ["lm-test"])
    #expect(fixture.responses.count == before)
  }

  @Test("a pinned link card carries the host's button, and a click outside it dismisses it")
  func pinnedLinkCards() throws {
    let fixture = Fixture()
    var ended: [String] = []
    var hostPressed: [String] = []
    fixture.host.hostAction = { $0.role == .terminalMatch ? "Open" : nil }
    fixture.host.onHostAction = { hostPressed.append($0.matchHandle) }
    fixture.host.onDismissLink = { ended.append($0) }
    fixture.answer = { self.shown($0) }
    fixture.host.apply(changed(targets: [target(role: .terminalMatch)], cards: [card()]))
    fixture.host.layoutNow()

    fixture.host.pressHostAction("c1")
    #expect(hostPressed == ["lm-test"])

    let inside = try #require(click(at: NSPoint(x: 150, y: 600 - 120), in: fixture.window))
    fixture.host.clickedOutside(inside)
    #expect(ended.isEmpty)
    let outside = try #require(click(at: NSPoint(x: 700, y: 50), in: fixture.window))
    fixture.host.clickedOutside(outside)
    #expect(ended == ["lm-test"])
    #expect(fixture.host.chrome(for: "c1")?.isHidden == true)

    fixture.host.windowClosed()
    #expect(fixture.host.chrome(for: "c1") == nil)
    #expect(fixture.host.isEmpty)
  }

  private func click(at point: NSPoint, in window: NSWindow) -> NSEvent? {
    NSEvent.mouseEvent(
      with: .leftMouseDown, location: point, modifierFlags: [], timestamp: 0,
      windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1,
      pressure: 1)
  }

  @Test("a fold's Show opens its stack on the next pass, and Hide closes it")
  func folds() throws {
    let fixture = Fixture()
    fixture.answer = { request in
      var layout = self.shown(request)
      var fold = Zeno_OverlayFold()
      fold.stack = "pane:p1:top_right"
      fold.hidden = 3
      fold.rect = self.rect(500, 40, 120, 24)
      layout.folds = [fold]
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()
    let pill = try #require(fixture.host.fold(for: "pane:p1:top_right"))
    #expect(pill.frame.midX == 560)
    #expect(fixture.asked.last?.expandedStacks == [])

    fixture.host.toggle(stack: "pane:p1:top_right")
    fixture.host.layoutNow()
    #expect(fixture.asked.last?.expandedStacks == ["pane:p1:top_right"])
    fixture.host.toggle(stack: "pane:p1:top_right")
    fixture.host.layoutNow()
    #expect(fixture.asked.last?.expandedStacks == [])

    fixture.host.toggle(stack: "pane:p1:top_right")
    fixture.answer = { self.shown($0) }
    fixture.host.layoutNow()
    #expect(fixture.host.fold(for: "pane:p1:top_right") == nil)
    #expect(fixture.host.expandedStacks.isEmpty, "a stack the core stopped folding is not open")
  }

  @Test("an expanded fold pill keeps counting when cards still do not fit")
  func expandedFoldLabel() {
    #expect(OverlayFoldContent.label(hidden: 6, expanded: false) == "6 more")
    #expect(OverlayFoldContent.spoken(hidden: 6, expanded: false) == "6 more overlays")
    #expect(OverlayFoldContent.label(hidden: 3, expanded: true) == "3 more")
    #expect(OverlayFoldContent.spoken(hidden: 3, expanded: true) == "3 more overlays")
    #expect(OverlayFoldContent.label(hidden: 0, expanded: true) == "Showing all")
    #expect(OverlayFoldContent.spoken(hidden: 0, expanded: true) == "All overlays shown")
  }

  @Test("the focus overlay action walks the keyboard through cards and then fold pills")
  func keyboardWalk() throws {
    let fixture = Fixture()
    fixture.answer = { request in
      var layout = self.shown(request, ids: ["c1", "c2"])
      var fold = Zeno_OverlayFold()
      fold.stack = "pane:p1:top_right"
      fold.hidden = 2
      fold.rect = self.rect(500, 40, 120, 24)
      layout.folds = [fold]
      return layout
    }
    fixture.host.apply(
      changed(targets: [target()], cards: [card(), card("c2", title: "Lint warnings")]))
    fixture.host.layoutNow()
    let pill = try #require(fixture.host.fold(for: "pane:p1:top_right"))
    #expect(!pill.acceptsFirstResponder, "a fold takes no keyboard until the person moves it")

    let menu = try #require(MenuActions.byName["focus_overlay"])
    #expect(menu.selector == #selector(ZenoWindow.focusOverlay(_:)))

    #expect(fixture.host.enterNext())
    #expect(fixture.host.focusedCard == "c1")
    #expect(fixture.announced.last == "Tests failed, from ci on local")
    #expect(fixture.host.enterNext())
    #expect(fixture.host.focusedCard == "c2")
    #expect(fixture.host.hosting(for: "c1")?.acceptsFirstResponder == false)

    #expect(fixture.host.enterNext())
    #expect(fixture.host.enteredFold == "pane:p1:top_right")
    #expect(fixture.window.firstResponder === pill)
    let space = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
        windowNumber: fixture.window.windowNumber, context: nil, characters: " ",
        charactersIgnoringModifiers: " ", isARepeat: false, keyCode: 49))
    pill.keyDown(with: space)
    #expect(fixture.host.expandedStacks == ["pane:p1:top_right"], "Space presses Show")
    fixture.host.layoutNow()
    #expect(fixture.window.firstResponder === pill, "the pill keeps the keyboard as it changes")

    #expect(fixture.host.enterNext())
    #expect(fixture.host.focusedCard == "c1", "the walk comes round again")
    fixture.host.hosting(for: "c1")?.cancelOperation(nil)
    #expect(
      fixture.window.firstResponder === fixture.typing,
      "Escape gives the keyboard back to where the walk began, not to the stop before")

    #expect(fixture.host.enterFold("pane:p1:top_right"))
    (fixture.window.firstResponder as? NSResponder)?.cancelOperation(nil)
    #expect(fixture.window.firstResponder === fixture.typing)
    #expect(fixture.host.enteredFold == nil)
  }

  @Test("a card under the title bar is no taller than one below it")
  func cardUnderTheTitleBar() {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
      styleMask: [.titled, .fullSizeContentView], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let root = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    window.contentView = root
    let card = OverlayHostingView(rootView: Text("Tests failed").frame(width: 200))
    card.sizingOptions = [.intrinsicContentSize]
    root.addSubview(card)
    func height(at y: CGFloat) -> CGFloat {
      card.frame = NSRect(x: 100, y: y, width: 200, height: 40)
      root.layoutSubtreeIfNeeded()
      return card.fittingSize.height
    }
    let below = height(at: 100)
    #expect(below > 0)
    #expect(height(at: 260) == below)
  }

  @Test("a card published again changes in place, and fades in only where it points elsewhere")
  func republishedInPlace() throws {
    func version(_ id: String, title: String, target: String = "t1") -> Zeno_OverlayCardView {
      var made = card(id, target: target, title: title)
      made.sequence = 4
      return made
    }
    let targets = [target(), target("t2", role: .sidebarRow)]
    let fixture = Fixture()
    fixture.answer = { self.shown($0, ids: $0.measured.map(\.id)) }
    fixture.host.apply(changed(targets: targets, cards: [version("c1", title: "One")]))
    fixture.host.layoutNow()
    let chrome = try #require(fixture.host.chrome(for: "c1"))
    chrome.alphaValue = 1

    fixture.host.apply(
      changed(revision: 2, targets: targets, cards: [version("c2", title: "Two")]))
    #expect(fixture.host.chrome(for: "c2") === chrome)
    #expect(!chrome.isHidden, "it is never taken down between the two")
    fixture.host.layoutNow()
    #expect(chrome.alphaValue == 1, "nor faded in again")
    #expect(chrome.accessibilityLabel() == "Two")
    #expect(fixture.host.chrome(for: "c1") == nil)
    fixture.host.press("retry", on: "c2")
    #expect(fixture.responses.last?.0.card == "c2", "its buttons answer the new version")

    fixture.host.apply(
      changed(revision: 3, targets: targets, cards: [version("c3", title: "Three", target: "t2")]))
    #expect(chrome.isHidden, "it goes somewhere else, so it appears there afresh")
    fixture.host.layoutNow()
    #expect(!chrome.isHidden)

    var other = version("c4", title: "Four", target: "t2")
    other.sequence = 5
    fixture.host.apply(changed(revision: 4, targets: targets, cards: [other]))
    #expect(fixture.host.chrome(for: "c4") !== chrome, "another card gets a view of its own")
    #expect(chrome.superview == nil)
  }

  @Test("a card or fold pill that goes while it holds the keyboard gives the keyboard back")
  func keyboardBackWhenWithdrawn() throws {
    let fixture = Fixture()
    fixture.answer = { request in
      var layout = self.shown(request, ids: ["c1", "c2"])
      var fold = Zeno_OverlayFold()
      fold.stack = "pane:p1:top_right"
      fold.hidden = 2
      fold.rect = self.rect(500, 40, 120, 24)
      layout.folds = [fold]
      return layout
    }
    fixture.host.apply(
      changed(targets: [target()], cards: [card(), card("c2", title: "Lint warnings")]))
    fixture.host.layoutNow()

    #expect(fixture.host.enterCard("c1"))
    fixture.host.apply(changed(targets: [target()], cards: [card("c2", title: "Lint warnings")]))
    #expect(
      fixture.window.firstResponder === fixture.typing,
      "a withdrawn card hands the keyboard back while another card stays")

    fixture.host.layoutNow()
    #expect(fixture.host.enterFold("pane:p1:top_right"))
    fixture.host.apply(changed(targets: [], cards: []))
    #expect(
      fixture.window.firstResponder === fixture.typing,
      "the last card going takes the fold pill holding the keyboard with it, not the keyboard")
  }

  @Test("with nothing showing, the focus overlay action has nowhere to go")
  func keyboardWalkWithNothing() {
    let fixture = Fixture()
    #expect(!fixture.host.enterNext())
    #expect(fixture.window.firstResponder === fixture.typing)
  }

  @Test("the spotlight dims everything but its cutout, and rings are halos; neither takes a click")
  func spotlightAndRings() throws {
    let fixture = Fixture()
    fixture.answer = { request in
      var layout = self.shown(request)
      layout.placements[0].ring = self.rect(10, 310, 380, 280)
      layout.spotlight.card = "c1"
      layout.spotlight.cutout = self.rect(0, 300, 400, 300)
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()

    let backdrop = fixture.host.view.backdrop
    let path = try #require(backdrop.spotlight.path)
    #expect(path.contains(CGPoint(x: 600, y: 100), using: .evenOdd))
    #expect(!path.contains(CGPoint(x: 200, y: 450), using: .evenOdd))
    #expect(backdrop.halos.count == 1)
    let halo = backdrop.halos[0]
    #expect(halo.rim.lineDashPattern == nil, "the rim is solid")
    #expect(halo.rim.lineWidth == OverlayHaloLayer.rimWidthPt)
    #expect(halo.backing.isHidden, "only Increase Contrast draws a backing stroke")
    #expect(halo.masksToBounds)
    let target = CGRect(x: 10, y: 310, width: 380, height: 280)
    #expect(
      try innerEdge(of: halo.rim) == target, "the rim touches the target and covers none of it")
    let lit = try #require(halo.glow.mask as? CAShapeLayer)
    let glows = try #require(lit.path)
    #expect(lit.fillRule == .evenOdd)
    #expect(!glows.contains(CGPoint(x: 200, y: 450), using: .evenOdd), "no glow over the target")
    #expect(glows.contains(CGPoint(x: 200, y: 305), using: .evenOdd))
    #expect(fixture.hit(NSPoint(x: 600, y: 500)) == nil)
    #expect(fixture.hit(NSPoint(x: 12, y: 312)) == nil)

    fixture.answer = { self.shown($0) }
    fixture.host.layoutNow()
    #expect(backdrop.spotlight.path == nil)
    #expect(backdrop.halos.isEmpty)
    #expect(halo.superlayer == nil)
  }

  private static let ringed = CGRect(x: 100, y: 100, width: 200, height: 40)

  /// A backdrop the size of the fixture's window drawing one ring around `target`.
  private func drawnHalo(
    around target: CGRect = ringed, contrast: Bool = false, reduceMotion: Bool = false
  ) -> (OverlayBackdropView, OverlayHaloLayer) {
    let backdrop = OverlayBackdropView(frame: CGRect(x: 0, y: 0, width: 800, height: 600))
    backdrop.draw(
      rings: [target], spotlight: nil, look: .standard, increasedContrast: contrast,
      reduceMotion: reduceMotion)
    return (backdrop, backdrop.halos[0])
  }

  /// What a stroke leaves uncovered in the middle.
  private func innerEdge(of stroke: CAShapeLayer) throws -> CGRect {
    let half = stroke.lineWidth / 2
    let inner = try #require(stroke.path).boundingBoxOfPath.insetBy(dx: half, dy: half)
    // Arcs leave a path's bounds a rounding error away from the numbers it was made from.
    func rounded(_ value: CGFloat) -> CGFloat { (value * 1000).rounded() / 1000 }
    return CGRect(
      x: rounded(inner.minX), y: rounded(inner.minY), width: rounded(inner.width),
      height: rounded(inner.height))
  }

  private func travel(of halo: OverlayHaloLayer) throws -> CABasicAnimation {
    try #require(
      halo.light.last?.animation(forKey: OverlayHaloLayer.travelKey) as? CABasicAnimation)
  }

  @Test("a ring's light travels round it for good, and drawing it again keeps it on its way")
  func lightTravels() throws {
    let (backdrop, halo) = drawnHalo()
    #expect(halo.isTraveling)
    let before = try travel(of: halo)
    #expect(before.repeatCount == .infinity)
    #expect(!before.isRemovedOnCompletion, "a window that comes back finds it still traveling")

    for _ in 0..<3 {
      backdrop.draw(
        rings: [Self.ringed], spotlight: nil, look: .standard, increasedContrast: false,
        reduceMotion: false)
    }
    #expect(backdrop.halos.count == 1)
    #expect(backdrop.halos[0] === halo, "the same ring keeps its layer")
    #expect(halo.light.allSatisfy { $0.animationKeys() == [OverlayHaloLayer.travelKey] })
    #expect(try travel(of: halo).beginTime == before.beginTime, "the light was not sent back")
  }

  @Test("a light keeps its place on its lap while its target moves or changes size")
  func lightFollowsItsTarget() throws {
    let halo = OverlayHaloLayer()
    var clockSeconds: CFTimeInterval = 1000
    halo.now = { clockSeconds }
    func draw(_ target: CGRect) {
      halo.draw(
        target, within: CGRect(x: 0, y: 0, width: 800, height: 600), look: .standard,
        colors: [.black, .white], increasedContrast: false, traveling: true)
    }
    draw(Self.ringed)
    let first = try travel(of: halo)
    #expect(first.timeOffset == 0)

    clockSeconds += first.duration * 1.25
    draw(Self.ringed.offsetBy(dx: 7.3, dy: -31))
    #expect(try travel(of: halo).beginTime == first.beginTime)
    #expect(try travel(of: halo).timeOffset == 0, "moving alone starts nothing again")

    draw(Self.ringed.insetBy(dx: -150, dy: 0))
    let second = try travel(of: halo)
    #expect(second.duration > first.duration)
    #expect(abs(second.timeOffset / second.duration - 0.25) < 0.001, "a quarter of the way round")

    clockSeconds += second.duration * 0.5
    draw(Self.ringed)
    let third = try travel(of: halo)
    #expect(abs(third.timeOffset / third.duration - 0.75) < 0.001)
  }

  @Test(
    "the light goes one whole lap clockwise at one speed, in a time that suits its size",
    arguments: [
      (CGRect(x: 100, y: 100, width: 250, height: 50), nil),
      (CGRect(x: 100, y: 100, width: 60, height: 20), OverlayHaloLayer.lapSeconds.lowerBound),
      (CGRect(x: 0, y: 0, width: 800, height: 600), OverlayHaloLayer.lapSeconds.upperBound),
    ])
  func lightKeepsItsSpeed(target: CGRect, seconds: CGFloat?) throws {
    let (_, halo) = drawnHalo(around: target)
    let travel = try travel(of: halo)
    let from = try #require(travel.fromValue as? CGFloat)
    let to = try #require(travel.toValue as? CGFloat)
    let pattern = try #require(halo.light.last?.lineDashPattern).map(\.doubleValue)
    let lap = pattern.reduce(0, +)
    #expect(to < from, "a falling phase moves a dash forward along the path")
    #expect(abs((from - to) - lap) < 0.001)
    #expect(travel.timingFunction == nil, "no easing, so no side is faster than another")
    #expect(abs(travel.duration - (seconds ?? lap / OverlayHaloLayer.speedPtPerSecond)) < 0.001)

    var points: [CGPoint] = []
    try #require(halo.rim.path).applyWithBlock { element in
      if element.pointee.type != .closeSubpath { points.append(element.pointee.points[0]) }
    }
    #expect(points[1].x > points[0].x && points[1].y == points[0].y, "along the top to the right")
  }

  @Test("the light changes the brightness of the edge it is on", arguments: [false, true])
  func lightChangesPixels(lightTheme: Bool) throws {
    let terminal =
      lightTheme
      ? ChromePalette.Terminal(background: .white, foreground: .black)
      : PaneAppearance.defaultTerminal
    let palette = ChromePalette.make(terminal: terminal, agents: [:])
    let look = PaneLook(surface: palette.pane)
    func topEdge(lightAt part: CGFloat) throws -> Double {
      let halo = OverlayHaloLayer()
      halo.draw(
        CGRect(x: 30, y: 30, width: 200, height: 40),
        within: CGRect(x: 0, y: 0, width: 260, height: 100), look: look,
        colors: OverlayHaloLayer.colors(palette, look: look), increasedContrast: false,
        traveling: true)
      try halo.holdLight(at: part)
      return try luminance(
        of: halo, in: CGRect(x: 80, y: 28, width: 50, height: 2),
        on: look.surface.background.color.cgColor)
    }
    let lit = try topEdge(lightAt: 0)
    let unlit = try topEdge(lightAt: 0.5)
    let contrast = (max(lit, unlit) + 0.05) / (min(lit, unlit) + 0.05)
    #expect(contrast > 1.3, "lit \(lit) and unlit \(unlit) look alike")
  }

  private func luminance(of halo: OverlayHaloLayer, in sample: CGRect, on background: CGColor)
    throws -> Double
  {
    let widthPx = Int(halo.frame.maxX)
    let heightPx = Int(halo.frame.maxY)
    let space = try #require(CGColorSpace(name: CGColorSpace.sRGB))
    let context = try #require(
      CGContext(
        data: nil, width: widthPx, height: heightPx, bitsPerComponent: 8, bytesPerRow: widthPx * 4,
        space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
    context.setFillColor(background)
    context.fill(CGRect(x: 0, y: 0, width: widthPx, height: heightPx))
    // The layer's coordinates run down from the top, as the first row of the bitmap does.
    context.translateBy(x: 0, y: CGFloat(heightPx))
    context.scaleBy(x: 1, y: -1)
    halo.render(in: context)
    let bytes = try #require(context.data).assumingMemoryBound(to: UInt8.self)
    var sum = 0.0
    for y in Int(sample.minY)..<Int(sample.maxY) {
      for x in Int(sample.minX)..<Int(sample.maxX) {
        let pixel = bytes + (y * widthPx + x) * 4
        let color = RGB(
          red: Double(pixel[0]) / 255, green: Double(pixel[1]) / 255, blue: Double(pixel[2]) / 255)
        sum += color.luminance
      }
    }
    return sum / Double(sample.width * sample.height)
  }

  @Test("the light runs from the theme's magenta through its accent to a bright or colored tip")
  func lightIsTheThemes() {
    for (background, foreground, dark) in [(RGB.black, RGB.white, true), (.white, .black, false)] {
      let palette = ChromePalette.make(
        terminal: ChromePalette.Terminal(background: background, foreground: foreground),
        agents: [:])
      let look = PaneLook(surface: palette.pane)
      let colors = OverlayHaloLayer.colors(palette, look: look)
      #expect(colors[0] == palette.personalHue("magenta"))
      #expect(colors[1] == look.surface.accentText)
      #expect(colors[2] == palette.personalHue("cyan"))
      if dark {
        #expect(colors[3].luminance > 0.8)
      } else {
        #expect(colors[3] == colors[2], "a tip in the text's near-black would look like a smudge")
      }
    }
  }

  @Test("with Reduce Motion a ring has no light and a brighter rim that holds still")
  func ringHoldsStill() throws {
    let (_, still) = drawnHalo(reduceMotion: true)
    #expect(!still.isTraveling)
    #expect(still.light.allSatisfy { $0.isHidden && $0.animationKeys() == nil })
    #expect(still.glow.source.animationKeys() == nil)

    let (backdrop, halo) = drawnHalo()
    let faint = try #require(halo.rim.strokeColor).alpha
    #expect(halo.isTraveling)
    backdrop.draw(
      rings: [Self.ringed], spotlight: nil, look: .standard, increasedContrast: false,
      reduceMotion: true)
    #expect(!halo.isTraveling)
    #expect(try #require(halo.rim.strokeColor).alpha > 2 * faint)

    backdrop.draw(
      rings: [Self.ringed], spotlight: nil, look: .standard, increasedContrast: false,
      reduceMotion: false)
    #expect(halo.isTraveling)
    #expect(halo.light.allSatisfy { !$0.isHidden })
  }

  @Test("a ring already showing follows Reduce Motion and Increase Contrast when they change")
  func ringFollowsSettingsLive() throws {
    let fixture = Fixture()
    fixture.answer = { request in
      var layout = self.shown(request)
      layout.placements[0].ring = self.rect(10, 310, 380, 280)
      return layout
    }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()
    let halo = try #require(fixture.host.view.backdrop.halos.first)
    #expect(halo.isTraveling)

    fixture.host.reduceMotion = { true }
    fixture.host.increaseContrast = { true }
    fixture.host.refresh()
    fixture.host.layoutNow()
    #expect(!halo.isTraveling)
    #expect(!halo.backing.isHidden)
  }

  @Test(
    "with Increase Contrast a ring's rim is wide and solid, over a stroke in the background color")
  func ringWithIncreasedContrast() throws {
    let (_, halo) = drawnHalo(contrast: true)
    #expect(halo.rim.lineWidth == OverlayHaloLayer.contrastRimWidthPt)
    #expect(halo.rim.strokeColor?.alpha == 1)
    #expect(!halo.backing.isHidden)
    #expect(halo.backing.lineWidth > halo.rim.lineWidth)
    #expect(halo.backing.path == halo.rim.path)
    #expect(halo.backing.strokeColor == PaneLook.standard.surface.background.color.cgColor)
    #expect(try innerEdge(of: halo.backing) == Self.ringed, "both strokes stay off the target")
  }

  @Test("a ring at the window's edge keeps its whole rim inside it", arguments: [false, true])
  func ringAtTheEdge(contrast: Bool) throws {
    let window = CGRect(x: 0, y: 0, width: 800, height: 600)
    let (_, halo) = drawnHalo(
      around: CGRect(x: 0, y: 0, width: 800, height: 30), contrast: contrast)
    let half = halo.rim.lineWidth / 2
    let rim = try #require(halo.rim.path).boundingBoxOfPath.insetBy(dx: -half, dy: -half)
    #expect(window.contains(rim))
    #expect(window.contains(halo.frame))

    let (_, offscreen) = drawnHalo(around: CGRect(x: 900, y: 900, width: 10, height: 10))
    #expect(offscreen.isHidden)
    #expect(!offscreen.isTraveling)
  }

  @Test("Reduce Motion puts a card up at once rather than fading it in")
  func reducedMotion() throws {
    for reduce in [false, true] {
      let fixture = Fixture()
      fixture.host.reduceMotion = { reduce }
      fixture.answer = { self.shown($0) }
      fixture.host.apply(changed(targets: [target()], cards: [card()]))
      fixture.host.layoutNow()
      #expect(fixture.host.lastAppearanceAnimated == !reduce)
      if reduce { #expect(fixture.host.chrome(for: "c1")?.alphaValue == 1) }
    }
  }

  @Test("an open card keeps its shadow when the window switches between dark and light")
  func cardKeepsItsShadowAcrossAppearances() throws {
    let fixture = Fixture()
    fixture.window.appearance = NSAppearance(named: .darkAqua)
    fixture.answer = { self.shown($0) }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()
    fixture.window.displayIfNeeded()
    let chrome = try #require(fixture.host.chrome(for: "c1"))
    #expect(chrome.layer?.shadowOpacity ?? 0 > 0)
    #expect(chrome.layer?.shadowRadius ?? 0 > 0)

    fixture.window.appearance = NSAppearance(named: .aqua)
    fixture.window.displayIfNeeded()

    #expect(chrome.layer?.shadowOpacity ?? 0 > 0)
    #expect(chrome.layer?.shadowRadius ?? 0 > 0)
  }

  @Test("a refused button press notifies the person instead of vanishing silently")
  func refusedButtonPressNotifies() {
    let fixture = Fixture()
    var beeps = 0
    fixture.host.onButtonRefused = { beeps += 1 }
    fixture.answer = { self.shown($0) }
    fixture.host.apply(changed(targets: [target()], cards: [card()]))
    fixture.host.layoutNow()

    var refused = Zeno_OverlayButtonRefused()
    refused.card = "c1"
    refused.generation = 3
    refused.button = "retry"
    refused.reason = "the card changed before your press arrived"
    fixture.host.receive(buttonRefused: refused)

    #expect(beeps == 1)
    #expect(fixture.announced.last == "The card changed before your press arrived.")
  }

  @Test("a press says whether it came from a key, the pointer or an accessibility action")
  func inputs() throws {
    let key = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, characters: " ", charactersIgnoringModifiers: " ", isARepeat: false,
        keyCode: 49))
    let click = try #require(
      NSEvent.mouseEvent(
        with: .leftMouseUp, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
    #expect(OverlayHost.input(of: key) == .keyboard)
    #expect(OverlayHost.input(of: click) == .pointer)
    #expect(OverlayHost.input(of: nil) == .accessibility)
  }

  @Test("a person's gesture marks what it sends, the outermost one wins, and reports stay unmarked")
  func invocations() throws {
    let core = recorder()
    Core.invoked(by: .menu) {
      Core.invoked(by: .keyboard) { Core.respond(toOverlay: Zeno_OverlayResponse(), input: nil) }
      var layout = Zeno_LayoutOverlays()
      layout.revision = 1
      _ = Core.layoutOverlays(layout)
    }
    Core.respond(toOverlay: Zeno_OverlayResponse(), input: nil)

    let sent = core.requests
    #expect(sent.count == 3)
    #expect(sent[0].invocation.input == .menu)
    #expect(!sent[0].invocation.id.isEmpty)
    #expect(!sent[1].hasInvocation, "a layout pass is the window's own")
    #expect(!sent[2].hasInvocation, "nothing the person did")
  }

  @Test("opening a shell action begins it under the gesture, and confirms with the same id")
  func shellActions() throws {
    let core = recorder()
    #expect(Core.beginShellAction("core.omni_bar") == nil, "no gesture, nothing to credit")
    let id = try #require(Core.invoked(by: .keyboard) { Core.beginShellAction("core.omni_bar") })
    Core.confirmShellEffect(.omniBarOpened, invocation: id)

    let sent = core.requests
    #expect(sent.count == 2)
    #expect(sent[0].beginShellAction.action == "core.omni_bar")
    #expect(sent[0].invocation.id == id)
    #expect(sent[1].confirmOverlayEffect.invocation == id)
    #expect(sent[1].confirmOverlayEffect.effect == .omniBarOpened)
    #expect(!sent[1].hasInvocation)
  }
}

@Suite("overlay geometry")
@MainActor
struct OverlayGeometryTests {
  private let window = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
    backing: .buffered, defer: false)
  private let root = FlippedView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))

  init() {
    window.isReleasedWhenClosed = false
    window.contentView = root
  }

  final class FlippedView: NSView {
    override var isFlipped: Bool { true }
  }

  @Test("a view inside a clipping ancestor reports only its visible part")
  func clipped() {
    let clip = NSClipView(frame: NSRect(x: 0, y: 0, width: 200, height: 100))
    let tall = FlippedView(frame: NSRect(x: 0, y: 0, width: 200, height: 400))
    clip.documentView = tall
    root.addSubview(clip)
    let geometry = OverlayGeometry.geometry(id: "t", of: .view(tall), in: root)
    #expect(geometry.visibility == .clipped)
    #expect(OverlayGeometry.rect(geometry.visibleRect).height == 100)
  }

  @Test("a pane header reports its visible anchor separately from the pane body")
  func headerAndBody() {
    let header = FlippedView(frame: CGRect(x: 200, y: 0, width: 200, height: 24))
    let body = FlippedView(frame: CGRect(x: 200, y: 24, width: 200, height: 276))
    root.addSubview(header)
    root.addSubview(body)
    let geometry = OverlayGeometry.geometry(
      id: "header", of: .view(header, paneBody: body), in: root)
    #expect(geometry.visibility == .visible)
    #expect(OverlayGeometry.rect(geometry.visibleRect) == header.frame)
    #expect(OverlayGeometry.rect(geometry.paneBodyRect) == body.frame)

    let covered = OverlayGeometry.geometry(
      id: "header", of: .view(header, paneBody: body), in: root, covers: [header.frame])
    #expect(covered.visibility == .covered)
    #expect(!covered.hasPaneBodyRect)
  }

  @Test("a cover over all of a target makes it covered, and over part leaves the largest strip")
  func covered() {
    let view = FlippedView(frame: NSRect(x: 0, y: 0, width: 200, height: 100))
    root.addSubview(view)
    let whole = OverlayGeometry.geometry(
      id: "t", of: .view(view), in: root, covers: [CGRect(x: -10, y: -10, width: 300, height: 300)])
    #expect(whole.visibility == .covered)
    #expect(!whole.hasVisibleRect)

    let part = OverlayGeometry.geometry(
      id: "t", of: .view(view), in: root, covers: [CGRect(x: 150, y: 0, width: 50, height: 100)])
    #expect(part.visibility == .clipped)
    #expect(OverlayGeometry.rect(part.visibleRect) == CGRect(x: 0, y: 0, width: 150, height: 100))
  }

  @Test("a part of a target that one cover leaves and another does not reach is still found")
  func twoCovers() {
    let target = CGRect(x: 0, y: 0, width: 100, height: 100)
    let covers = [
      CGRect(x: 0, y: 0, width: 60, height: 40), CGRect(x: 0, y: 40, width: 100, height: 60),
    ]
    #expect(
      OverlayGeometry.uncovered(target, by: covers) == CGRect(x: 60, y: 0, width: 40, height: 40))
  }

  @Test("a hidden view, a view in no window of the root's and an absent target have no rect")
  func notDrawn() {
    let hidden = NSView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
    hidden.isHidden = true
    root.addSubview(hidden)
    #expect(OverlayGeometry.geometry(id: "t", of: .view(hidden), in: root).visibility == .hidden)
    let elsewhere = NSView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
    let other = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 10, height: 10), styleMask: [], backing: .buffered,
      defer: false)
    other.isReleasedWhenClosed = false
    other.contentView?.addSubview(elsewhere)
    #expect(OverlayGeometry.geometry(id: "t", of: .view(elsewhere), in: root).visibility == .hidden)
    let gone = OverlayGeometry.geometry(id: "t", of: .absent(.gone), in: root)
    #expect(gone.visibility == .gone)
    #expect(!gone.hasVisibleRect)
  }

  @Test("a rect off the root's edge is clipped to it")
  func offTheEdge() {
    let geometry = OverlayGeometry.geometry(
      id: "t", of: .rect(CGRect(x: 350, y: 0, width: 100, height: 20)), in: root)
    #expect(geometry.visibility == .clipped)
    #expect(
      OverlayGeometry.rect(geometry.visibleRect) == CGRect(x: 350, y: 0, width: 50, height: 20))
  }
}

@Suite("overlay cards stay readable on any theme")
struct OverlayPaletteTests {
  private func rgb(_ hex: String) -> RGB { RGB(hex: hex)! }

  private var themes: [(name: String, terminal: ChromePalette.Terminal)] {
    [
      (
        "Tokyo Night",
        .init(
          background: rgb("#1a1b26"), foreground: rgb("#c0caf5"),
          hues: ["#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff"].map(rgb))
      ),
      (
        "Catppuccin Mocha",
        .init(
          background: rgb("#1e1e2e"), foreground: rgb("#cdd6f4"),
          hues: ["#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5"].map(rgb))
      ),
      (
        "Catppuccin Latte",
        .init(
          background: rgb("#eff1f5"), foreground: rgb("#4c4f69"),
          hues: ["#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb", "#179299"].map(rgb))
      ),
    ]
  }

  /// The agent colors AppKit falls back to in each appearance, as the palette suite has them.
  private var agents: [[String: RGB]] {
    [
      [
        "working": rgb("#4cc3e8"), "blocked": rgb("#ff9f0a"), "stuck": rgb("#ff5fae"),
        "waiting": rgb("#a5a3ff"), "done": rgb("#3dd16b"), "idle": rgb("#9497a1"),
        "unknown": rgb("#9497a1"),
      ],
      [
        "working": rgb("#0b8fbf"), "blocked": rgb("#ef8100"), "stuck": rgb("#d6337f"),
        "waiting": rgb("#5b57d1"), "done": rgb("#1fa34a"), "idle": rgb("#8a8e96"),
        "unknown": rgb("#8a8e96"),
      ],
    ]
  }

  @Test("a card's text, its tone and its emphasis ring reach 4.5:1 on Tokyo Night and Catppuccin")
  func contrast() {
    let tones: [Zeno_OverlayCardTone] = [.neutral, .info, .success, .warning, .error, .critical]
    let floor = ChromePalette.minimumContrast
    for theme in themes {
      for agents in agents {
        let surface = ChromePalette.make(terminal: theme.terminal, agents: agents).pane
        #expect(surface.text.contrast(with: surface.raised) >= floor, "title: \(theme.name)")
        #expect(surface.dimText.contrast(with: surface.raised) >= floor, "status: \(theme.name)")
        for tone in tones {
          let color = OverlayTone(tone).text(on: surface)
          #expect(color.contrast(with: surface.raised) >= floor, "\(tone): \(theme.name)")
        }
        #expect(
          surface.accentText.contrast(with: surface.background) >= floor, "ring: \(theme.name)")
      }
    }
  }

  @Test("every tone but neutral has a symbol and a spoken word, so color is never all it says")
  func tonesAreNotColorAlone() {
    for tone in [Zeno_OverlayCardTone.info, .success, .warning, .error, .critical] {
      #expect(OverlayTone(tone).symbol != nil)
      #expect(!OverlayTone(tone).spoken.isEmpty)
    }
    #expect(OverlayTone(.neutral).spoken.isEmpty)
  }
}

extension OverlayHaloLayer {
  /// Holds the light still where it is a `part` of the way round its lap.
  func holdLight(at part: CGFloat) throws {
    for dash in light {
      let travel = try #require(
        dash.animation(forKey: Self.travelKey) as? CABasicAnimation)
      let from = try #require(travel.fromValue as? CGFloat)
      let to = try #require(travel.toValue as? CGFloat)
      dash.removeAnimation(forKey: Self.travelKey)
      dash.lineDashPhase = from + (to - from) * part
    }
  }
}
