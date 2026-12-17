import AppKit
import Testing

@testable import ZenoMac

// A card that asks for an answer, and the message cards the main window draws for the person:
// what stays in the app while it is written, what is sent and when, what a failed or orphaned
// send keeps, and how messages join the shared stack. The core places every card, so each
// test answers the host's layout pass as the core would.

/// A window holding a typing view that has the keyboard, and an overlay host over it whose
/// layout passes and responses are answered here.
@MainActor
final class OverlayTestWindow: OverlayTargets {
  let window = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 900, height: 700), styleMask: [.titled],
    backing: .buffered, defer: false)
  let root = NSView(frame: NSRect(x: 0, y: 0, width: 900, height: 700))
  let typing = NSTextView(frame: NSRect(x: 0, y: 0, width: 100, height: 20))
  let host = OverlayHost()
  var asked: [Zeno_LayoutOverlays] = []
  var responses: [(Zeno_OverlayResponse, Zeno_HumanInput?)] = []
  var copied: [String] = []
  /// What the core says to the next response, nil for taking it.
  var refusal: String?
  /// How many message cards fit before the rest fold.
  var messagesThatFit = Int.max

  init() {
    window.isReleasedWhenClosed = false
    window.contentView = root
    root.addSubview(typing)
    host.view.frame = root.bounds
    root.addSubview(host.view)
    window.makeFirstResponder(typing)
    host.targets = self
    host.announce = { _ in }
    host.reduceMotion = { true }
    host.increaseContrast = { false }
    host.sendChord = {
      Core.Binding(action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
    }
    host.copy = { [unowned self] in copied.append($0) }
    host.requests = OverlayRequests(
      layout: { [unowned self] request in
        asked.append(request)
        return place(request)
      },
      respond: { [unowned self] in
        responses.append(($0, $1))
        return refusal
      })
  }

  func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  {
    (.view(typing), [])
  }
  func overlaySafeRect(in root: NSView) -> CGRect { root.bounds }
  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] { [] }

  /// Plugin cards at the top left; message cards down the right from the top, as many as fit.
  private func place(_ request: Zeno_LayoutOverlays) -> Zeno_OverlayLayout {
    var layout = Zeno_OverlayLayout()
    layout.revision = request.revision
    layout.layoutEpoch = request.layoutEpoch
    var y = 8.0
    var hidden: UInt32 = 0
    for measured in request.measured {
      var placement = Zeno_OverlayPlacement()
      placement.id = measured.id
      let index = request.messageCards.firstIndex(of: measured.id)
      if let index, index >= messagesThatFit {
        placement.presentation = .folded
        hidden += 1
      } else if index != nil {
        placement.presentation = .shown
        placement.rect = OverlayGeometry.wire(
          CGRect(
            x: 900 - 8 - measured.widthPt, y: y, width: measured.widthPt,
            height: measured.heightPt))
        y += measured.heightPt + 8
      } else {
        placement.presentation = .shown
        placement.rect = OverlayGeometry.wire(
          CGRect(x: 8, y: 8, width: measured.widthPt, height: measured.heightPt))
      }
      layout.placements.append(placement)
    }
    if hidden > 0 {
      var fold = Zeno_OverlayFold()
      fold.stack = "window@top_right"
      fold.hidden = hidden
      fold.rect = OverlayGeometry.wire(CGRect(x: 600, y: y, width: 200, height: 28))
      layout.folds = [fold]
    }
    return layout
  }

  var submits: [Zeno_OverlaySubmit] {
    responses.compactMap { if case .submit(let submit) = $0.0.response { submit } else { nil } }
  }
}

/// A question card: Markdown, two choices with the first recommended, and a reply field.
func aQuestionCard(_ id: String = "7.3@local", generation: UInt64 = 3, answerable: Bool = true)
  -> Zeno_OverlayCardView
{
  var card = Zeno_OverlayCardView()
  card.id = id
  card.target = "window"
  card.generation = generation
  card.answerable = answerable
  card.provenance = "cache on local"
  var content = Zeno_OverlayCardContent()
  content.title = "Cache policy"
  var keep = Zeno_OverlayCardChoice()
  keep.id = "keep"
  keep.label = "Keep"
  keep.recommended = true
  var clear = Zeno_OverlayCardChoice()
  clear.id = "clear"
  clear.label = "Clear"
  content.choices = [keep, clear]
  var composer = Zeno_OverlayCardComposer()
  composer.placeholder = "Add a note"
  composer.submit = "Apply"
  content.composer = composer
  card.content = content
  return card
}

func overlaysChanged(revision: UInt64 = 1, _ cards: Zeno_OverlayCardView...)
  -> Zeno_OverlaysChanged
{
  var changed = Zeno_OverlaysChanged()
  changed.revision = revision
  var window = Zeno_OverlayTarget()
  window.id = "window"
  changed.targets = cards.isEmpty ? [] : [window]
  changed.cards = cards
  return changed
}

func receipt(
  _ card: String, _ submission: String, _ state: Zeno_OverlaySubmissionState, reason: String = ""
) -> Zeno_OverlaySubmissionChanged {
  var changed = Zeno_OverlaySubmissionChanged()
  changed.card = card
  changed.submission = submission
  changed.state = state
  changed.reason = reason
  return changed
}

@Suite("a card's draft and what becomes of sending it")
@MainActor
struct OverlayDraftTests {
  private func draft() -> OverlayDraft {
    let draft = OverlayDraft()
    var minted = 0
    draft.mint = {
      minted += 1
      return "s\(minted)"
    }
    return draft
  }

  @Test("a pick, a nonblank note or both can be sent, and blank words alone cannot")
  func whatCanBeSent() {
    let draft = draft()
    #expect(!draft.canSend)
    draft.text = "  \n"
    #expect(!draft.canSend, "blank words are nothing to send")
    draft.toggle("keep")
    #expect(draft.canSend)
    #expect(draft.beginSubmit()?.hasText == false, "a blank note is not sent with a pick")
  }

  @Test("while pending nothing more is sent and the words cannot change")
  func pendingLocks() throws {
    let draft = draft()
    draft.text = "for now"
    let first = try #require(draft.beginSubmit())
    #expect(first.submission == "s1")
    #expect(draft.beginSubmit() == nil, "a second send while the first is pending")
    draft.text = "edited"
    #expect(draft.text == "for now")
    draft.toggle("keep")
    #expect(draft.pick == nil)
  }

  @Test("a refusal keeps the words, an unchanged retry reuses the id and an edit mints one")
  func refusalAndRetry() throws {
    let draft = draft()
    draft.text = "for now"
    draft.toggle("keep")
    _ = draft.beginSubmit()
    draft.receive(.refused, submission: "s1", reason: "busy")
    #expect(draft.delivery == .refused("busy"))
    #expect(draft.text == "for now" && draft.pick == "keep")
    #expect(try #require(draft.beginSubmit()).submission == "s1", "an explicit retry")

    draft.receive(.uncertain, submission: "s1", reason: "its plugin stopped")
    #expect(draft.text == "for now", "an unknown outcome keeps the words too")
    draft.text = "for now, and later"
    let edited = try #require(draft.beginSubmit())
    #expect(edited.submission == "s2")
    #expect(edited.text == "for now, and later" && edited.choice == "keep")
  }

  @Test("delivery clears the draft, and a receipt for another submission changes nothing")
  func deliveryClears() {
    let draft = draft()
    draft.text = "yes"
    _ = draft.beginSubmit()
    draft.receive(.delivered, submission: "other", reason: "")
    #expect(draft.delivery == .pending)
    draft.receive(.delivered, submission: "s1", reason: "")
    #expect(draft.delivery == .editing)
    #expect(draft.text.isEmpty && draft.pick == nil && draft.submission == nil)
  }

  @Test("an orphaned draft keeps its words to copy and sends nothing more")
  func orphanedKeepsWords() {
    let draft = draft()
    draft.text = "half a thought"
    draft.toggle("clear")
    draft.orphan()
    #expect(!draft.canSend)
    #expect(draft.beginSubmit() == nil)
    draft.receive(.delivered, submission: "s1", reason: "")
    #expect(draft.delivery == .orphaned, "a late receipt does not bring it back")
    var clear = Zeno_OverlayCardChoice()
    clear.id = "clear"
    clear.label = "Clear"
    #expect(draft.unsentText(choices: [clear]) == "Clear\n\nhalf a thought")
  }
}

@Suite("cards that ask, in a window", .ownsTheSeam)
@MainActor
struct OverlayReplyTests {
  private func shown(_ fixture: OverlayTestWindow, _ cards: Zeno_OverlayCardView...) throws
    -> OverlayDraft
  {
    var changed = Zeno_OverlaysChanged()
    changed.revision = 1
    var window = Zeno_OverlayTarget()
    window.id = "window"
    changed.targets = [window]
    changed.cards = cards
    fixture.host.apply(changed)
    fixture.host.layoutNow()
    return try #require(fixture.host.draftFor(cards[0].id))
  }

  @Test("a published question never takes the keyboard, and a submit carries pick and note")
  func submitCarriesPickAndNote() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    #expect(fixture.window.firstResponder === fixture.typing, "publishing grabbed the keyboard")
    #expect(fixture.host.hosting(for: "7.3@local")?.acceptsFirstResponder == false)

    draft.toggle("clear")
    draft.text = "the disk is full"
    fixture.host.submit("7.3@local")
    fixture.host.submit("7.3@local")
    let submit = try #require(fixture.submits.first)
    #expect(fixture.submits.count == 1, "a second send while pending")
    #expect(submit.choice == "clear" && submit.text == "the disk is full")
    #expect(!submit.submission.isEmpty)
    #expect(fixture.responses.last?.0.generation == 3)
    #expect(fixture.window.firstResponder === fixture.typing)
  }

  @Test("a refused submit keeps the draft and retries under its id only when asked")
  func refusedKeepsDraft() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "keep it"
    fixture.host.submit("7.3@local")
    let first = try #require(fixture.submits.last).submission
    fixture.host.receive(receipt("7.3@local", first, .refused, reason: "the plugin said no"))
    #expect(draft.text == "keep it")
    #expect(fixture.submits.count == 1, "a refusal was retried on its own")

    fixture.host.submit("7.3@local")
    #expect(fixture.submits.last?.submission == first)
    fixture.host.receive(receipt("7.3@local", first, .uncertain, reason: "it went away"))
    draft.text = "keep it, please"
    fixture.host.submit("7.3@local")
    #expect(fixture.submits.last?.submission != first, "edited words are a new submission")
    fixture.host.receive(
      receipt("7.3@local", fixture.submits.last!.submission, .delivered))
    #expect(draft.text.isEmpty)
  }

  @Test("a submit the core refuses as stale orphans the draft")
  func staleSubmitOrphans() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "too late"
    fixture.refusal = "that overlay was replaced; nothing was sent"
    fixture.host.submit("7.3@local")
    #expect(draft.delivery == .orphaned)
    #expect(draft.text == "too late")
  }

  @Test("a card withdrawn with unsent words stays to be copied or discarded, never handed on")
  func withdrawnCardOrphansItsWords() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "half a thought"
    let chrome = try #require(fixture.host.chrome(for: "7.3@local"))
    let rect = chrome.cardRect

    // The publisher replaces the card: a new generation under the same key.
    fixture.host.apply(overlaysChanged(revision: 2, aQuestionCard("7.4@local", generation: 4)))
    fixture.host.layoutNow()
    #expect(fixture.host.orphanIDs == ["7.3@local"])
    #expect(draft.delivery == .orphaned)
    #expect(fixture.host.chrome(for: "7.3@local")?.cardRect == rect, "it stays where it was")
    #expect(fixture.host.chrome(for: "7.3@local")?.isHidden == false)
    let fresh = try #require(fixture.host.draftFor("7.4@local"))
    #expect(fresh.text.isEmpty, "the new generation inherited the old words")
    #expect(!fixture.asked.last!.measured.contains { $0.id == "7.3@local" }, "placed by nobody")

    fixture.host.submit("7.3@local")
    #expect(fixture.submits.isEmpty, "an orphan sent its words")
    #expect(fixture.window.firstResponder === fixture.typing)

    fixture.host.discardOrphan("7.3@local")
    #expect(fixture.host.orphanIDs.isEmpty)
    #expect(fixture.host.chrome(for: "7.3@local") == nil)
  }

  @Test("a card withdrawn with nothing written simply goes")
  func withdrawnEmptyCardGoes() throws {
    let fixture = OverlayTestWindow()
    _ = try shown(fixture, aQuestionCard())
    fixture.host.apply(overlaysChanged(revision: 2))
    #expect(fixture.host.orphanIDs.isEmpty)
    #expect(fixture.host.chrome(for: "7.3@local") == nil)
  }

  @Test("a card withdrawn while its submit is pending orphans the words")
  func withdrawnWhilePending() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.toggle("keep")
    fixture.host.submit("7.3@local")
    fixture.host.apply(overlaysChanged(revision: 2))
    #expect(draft.delivery == .orphaned)
    #expect(fixture.host.orphanIDs == ["7.3@local"])
  }

  @Test("another window's card draws its answers but sends nothing")
  func anotherWindowsCardSendsNothing() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard(answerable: false))
    draft.toggle("keep")
    fixture.host.submit("7.3@local")
    #expect(fixture.submits.isEmpty)
  }
}

/// Banners a test hands the host through a `BannerHost` of its own board.
@MainActor
private func messageWindow(_ banners: Zeno_Banner...) -> (
  OverlayTestWindow, BannerHost, BannerRecorder
) {
  let fixture = OverlayTestWindow()
  let (board, recorder) = recordedBoard()
  var changed = Zeno_BannersChanged()
  changed.shown = banners
  board.apply(changed)
  let banners = BannerHost(board: board)
  banners.overlays = fixture.host
  banners.show(true)
  fixture.host.layoutNow()
  return (fixture, banners, recorder)
}

@Suite("message cards in the shared stack", .ownsTheSeam)
@MainActor
struct MessageCardTests {
  @Test("the first banner and those holding a reply stand in full, the rest fold into a line")
  func messagesJoinTheStack() throws {
    let (fixture, banners, _) = messageWindow(
      aBanner("a", seq: 1), aBanner("b", seq: 2), aBanner("c", seq: 3))
    banners.board.setReply("half", for: aBanner("c", seq: 3))
    banners.changed()
    fixture.host.layoutNow()
    let request = try #require(fixture.asked.last)
    #expect(request.messageCards == ["msg.local/a#1", "msg.local/c#3", BannerHost.moreID])
    #expect(request.measured.map(\.id) == request.messageCards, "each message is measured")
    #expect(request.measured.allSatisfy { $0.widthPt == Double(BannerHost.width) })
    let first = try #require(fixture.host.chrome(for: "msg.local/a#1"))
    #expect(!first.isHidden)
    #expect(first.cardRect.maxX == 892 && first.cardRect.minY == 8)
  }

  @Test("a message is told shown once it is drawn, never while folded into a count")
  func presentedOnlyWhenDrawn() throws {
    let (fixture, banners, recorder) = messageWindow(aBanner("a", seq: 1))
    #expect(recorder.shown == ["local/a"])
    fixture.host.layoutNow()
    #expect(recorder.shown == ["local/a"], "told once")

    fixture.messagesThatFit = 0
    var changed = Zeno_BannersChanged()
    changed.shown = [aBanner("a", seq: 2)]
    banners.board.apply(changed)
    banners.changed()
    fixture.host.layoutNow()
    #expect(recorder.shown == ["local/a"], "a folded message was presented")
    fixture.messagesThatFit = .max
    fixture.host.layoutNow()
    #expect(recorder.shown == ["local/a", "local/a"])
  }

  @Test("a window that is not main draws no messages, and its reply survives the move")
  func replySurvivesTheMainWindowMoving() throws {
    let (first, banners, recorder) = messageWindow(aBanner("g", seq: 4))
    banners.board.setReply("on my way", for: aBanner("g", seq: 4))
    let second = OverlayTestWindow()
    let other = BannerHost(board: banners.board)
    other.overlays = second.host

    banners.show(false)
    other.show(true)
    first.host.layoutNow()
    second.host.layoutNow()
    #expect(first.host.chrome(for: "msg.local/g#4") == nil)
    #expect(second.asked.last?.messageCards.first == "msg.local/g#4")
    #expect(other.board.reply(for: aBanner("g", seq: 4)) == "on my way")
    #expect(recorder.shown == ["local/g"], "moving windows is not a new presentation")
  }

  @Test("a later question waits behind the one being answered, which keeps its words")
  func laterQuestionWaits() throws {
    let (fixture, banners, recorder) = messageWindow(aBanner("g", seq: 4))
    banners.board.setReply("yes, ship it", for: aBanner("g", seq: 4))
    #expect(recorder.sent == ["hold local/g#4 true"])
    // The core holds the group's banner on seq 4 while its reply is written, and says a newer
    // message waits behind it.
    var held = aBanner("g", seq: 4)
    held.held = true
    held.waitingAuthor = "otter"
    var changed = Zeno_BannersChanged()
    changed.shown = [held]
    banners.board.apply(changed)
    banners.changed()
    fixture.host.layoutNow()
    #expect(fixture.asked.last?.messageCards.first == "msg.local/g#4")
    #expect(banners.board.reply(for: held) == "yes, ship it")
    banners.board.send(held)
    #expect(recorder.sent.last == "reply local/g#4: yes, ship it", "it goes to the question")
  }

  @Test("message cards never take the keyboard as they come and go")
  func messagesNeverTakeTheKeyboard() {
    let (fixture, banners, _) = messageWindow(aBanner("a", seq: 1))
    var changed = Zeno_BannersChanged()
    changed.shown = [aBanner("a", seq: 2), aBanner("b", seq: 1)]
    banners.board.apply(changed)
    banners.changed()
    fixture.host.apply(overlaysChanged(aQuestionCard()))
    fixture.host.layoutNow()
    #expect(fixture.window.firstResponder === fixture.typing)
    #expect(!banners.holdsKeyboard)
  }

  @Test("the folded line's Show draws every banner in full")
  func showExpands() throws {
    let (fixture, banners, _) = messageWindow(
      aBanner("a", seq: 1), aBanner("b", seq: 2), aBanner("c", seq: 3))
    #expect(fixture.asked.last?.messageCards.last == BannerHost.moreID)
    #expect(!banners.expanded)
    let more = try #require(banners.messageCards.last)
    #expect(more.id == BannerHost.moreID)
    #expect(more.title.hasPrefix("2 more"))
  }
}
