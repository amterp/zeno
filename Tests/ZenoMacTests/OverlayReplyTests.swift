import AppKit
import SwiftUI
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
  /// What the core keeps between a message card and the window's edges.
  var messageInsetPt = 8.0
  var reserved: [Zeno_OverlayReserved] = []
  /// Optional override for laying out cards when a test moves corners or simulates folding.
  var customLayout: ((Zeno_LayoutOverlays) -> Zeno_OverlayLayout)?
  /// Optional height cap for plugin cards, to simulate a stack's height budget.
  var maxPluginHeightPt: Double?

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
    host.draftStore = OverlayDrafts()
    host.requests = OverlayRequests(
      layout: { [unowned self] request in
        asked.append(request)
        return customLayout?(request) ?? place(request)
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
  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] { reserved }

  /// Plugin cards at the top left; message cards down the right from the top, as many as fit.
  private func place(_ request: Zeno_LayoutOverlays) -> Zeno_OverlayLayout {
    var layout = Zeno_OverlayLayout()
    layout.revision = request.revision
    layout.layoutEpoch = request.layoutEpoch
    let safe = OverlayGeometry.rect(request.safeRect)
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
        let width = min(measured.widthPt, safe.width - 2 * messageInsetPt)
        placement.rect = OverlayGeometry.wire(
          CGRect(
            x: safe.maxX - messageInsetPt - width, y: y, width: width, height: measured.heightPt))
        y += measured.heightPt + 8
      } else {
        placement.presentation = .shown
        let height = min(measured.heightPt, maxPluginHeightPt ?? measured.heightPt)
        placement.rect = OverlayGeometry.wire(
          CGRect(x: 8, y: 8, width: measured.widthPt, height: height))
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
  card.sequence = 4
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

func overlaysChanged(
  revision: UInt64 = 1, ended: [String] = [], _ cards: Zeno_OverlayCardView...
) -> Zeno_OverlaysChanged {
  var changed = Zeno_OverlaysChanged()
  changed.revision = revision
  changed.ended = ended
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

  @Test("a retry with canonically equivalent but different bytes is a new submission")
  func retryIdentityIsTheBytes() throws {
    let draft = draft()
    draft.text = "caf\u{E9}"
    _ = draft.beginSubmit()
    draft.receive(.refused, submission: "s1", reason: "busy")
    draft.text = "cafe\u{301}"
    #expect(draft.text == "caf\u{E9}", "Swift takes the two as equal")
    #expect(try #require(draft.beginSubmit()).submission == "s2")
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
    window.role = .window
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

  @Test("a submit from the card holding the keyboard gives it back while it is on its way")
  func sendingGivesTheKeyboardBack() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    #expect(fixture.host.enterCard("7.3@local"))
    #expect(fixture.host.focusedCard == "7.3@local")
    draft.text = "the disk is full"

    fixture.host.sendFocused()
    #expect(fixture.submits.count == 1)
    #expect(draft.isLocked)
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

    fixture.host.discardOrphan("7.3@local")
    #expect(fixture.host.draftFor("7.3@local") == nil, "Discard kept the words")
    #expect(fixture.host.chrome(for: "7.3@local")?.isHidden == true)
  }

  @Test("a card withdrawn with unsent words stays to be copied or discarded, never handed on")
  func withdrawnCardOrphansItsWords() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "half a thought"
    let chrome = try #require(fixture.host.chrome(for: "7.3@local"))
    let rect = chrome.cardRect

    // The publisher replaces the card: a new generation under the same key.
    fixture.host.apply(
      overlaysChanged(
        revision: 2, ended: ["7.3@local"], aQuestionCard("7.4@local", generation: 4)))
    fixture.host.layoutNow()
    #expect(fixture.host.orphanIDs == ["7.3@local"])
    #expect(draft.delivery == .orphaned)
    #expect(
      fixture.host.chrome(for: "7.3@local")?.cardRect.origin == rect.origin,
      "it stays where it was")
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
    fixture.host.apply(overlaysChanged(revision: 2, ended: ["7.3@local"]))
    #expect(fixture.host.orphanIDs.isEmpty)
    #expect(fixture.host.chrome(for: "7.3@local") == nil)
    #expect(fixture.host.draftFor("7.3@local") == nil)
  }

  @Test("a card that only leaves the window, for another tab, keeps its draft for its return")
  func aCardAwayKeepsItsDraft() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "half a thought"
    fixture.host.apply(overlaysChanged(revision: 2))
    #expect(fixture.host.orphanIDs.isEmpty, "a live card was orphaned")
    #expect(fixture.host.chrome(for: "7.3@local") == nil)

    let back = try shown(fixture, aQuestionCard())
    #expect(back === draft)
    #expect(back.text == "half a thought" && back.delivery == .editing)
  }

  @Test("a card moved to another window takes its draft along")
  func aCardMovedTakesItsDraft() throws {
    let first = OverlayTestWindow()
    let second = OverlayTestWindow()
    second.host.draftStore = first.host.draftStore
    let draft = try shown(first, aQuestionCard())
    draft.toggle("clear")
    first.host.apply(overlaysChanged(revision: 2))
    let moved = try shown(second, aQuestionCard())
    #expect(moved === draft && moved.pick == "clear")
  }

  @Test("a dismissed card with unsent words is offered to copy once it ends")
  func aDismissedCardKeepsItsWords() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "a long note"
    fixture.host.pressDismiss("7.3@local")
    #expect(fixture.host.chrome(for: "7.3@local")?.isHidden == true)
    fixture.host.apply(overlaysChanged(revision: 2, ended: ["7.3@local"]))
    #expect(fixture.host.orphanIDs == ["7.3@local"])
    #expect(fixture.host.chrome(for: "7.3@local")?.isHidden == false)
  }

  @Test("a card that ends while away from the window is offered back with its words")
  func aCardEndingAwayIsOfferedBack() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.text = "half a thought"
    fixture.host.apply(overlaysChanged(revision: 2))
    fixture.host.apply(overlaysChanged(revision: 3, ended: ["7.3@local"]))
    #expect(fixture.host.orphanIDs == ["7.3@local"])
    let chrome = try #require(fixture.host.chrome(for: "7.3@local"))
    #expect(!chrome.isHidden && !chrome.cardRect.isEmpty)
    #expect(draft.delivery == .orphaned)
  }

  @Test("a card withdrawn while its submit is pending orphans the words")
  func withdrawnWhilePending() throws {
    let fixture = OverlayTestWindow()
    let draft = try shown(fixture, aQuestionCard())
    draft.toggle("keep")
    fixture.host.submit("7.3@local")
    fixture.host.apply(overlaysChanged(revision: 2, ended: ["7.3@local"]))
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

  @Test(
    "a message is as wide as a narrow window leaves it, and wraps its text", arguments: [8, 64])
  func messageFitsANarrowWindow(insetPt: Double) throws {
    var banner = aBanner("a", seq: 1)
    banner.body = [
      .with {
        $0.paragraph.runs = [
          .with { $0.text = String(repeating: "Which tide should it wait for? ", count: 4) }
        ]
      }
    ]
    let (fixture, banners, _) = messageWindow(banner, aBanner("b", seq: 2))
    defer { withExtendedLifetime(banners) {} }
    let wide = try #require(fixture.host.chrome(for: "msg.local/a#1")).cardRect

    fixture.messageInsetPt = insetPt
    fixture.root.setFrameSize(NSSize(width: 290, height: 700))
    fixture.host.view.setFrameSize(NSSize(width: 290, height: 700))
    fixture.host.layoutNow()
    let room = 290 - 2 * insetPt
    let request = try #require(fixture.asked.last)
    #expect(request.measured.map(\.widthPt) == [room, room], "the count under it too")
    let narrow = try #require(fixture.host.chrome(for: "msg.local/a#1"))
    #expect(narrow.cardRect.minX == insetPt && narrow.cardRect.maxX == 290 - insetPt)
    #expect(narrow.cardRect.height > wide.height, "its text takes more lines")

    fixture.root.setFrameSize(NSSize(width: 900, height: 700))
    fixture.host.view.setFrameSize(NSSize(width: 900, height: 700))
    fixture.host.layoutNow()
    #expect(try #require(fixture.host.chrome(for: "msg.local/a#1")).cardRect.size == wide.size)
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

  @Test("long banners scroll their messages so that every one drawn in full fits a short window")
  func longBannersFitAShortWindow() throws {
    func long(_ group: String, seq: UInt64) -> Zeno_Banner {
      var banner = aBanner(group, seq: seq)
      banner.body = (1...30).map { line in
        var paragraph = Zeno_MarkdownBlock()
        var run = Zeno_MarkdownRun()
        run.text = "Line \(line) of a long message about the build."
        paragraph.paragraph.runs = [run]
        return paragraph
      }
      return banner
    }
    let (fixture, banners, _) = messageWindow(long("a", seq: 1), long("b", seq: 2))
    banners.board.setReply("keeps it in full", for: long("b", seq: 2))
    banners.changed()
    fixture.host.view.setFrameSize(NSSize(width: 900, height: 480))
    fixture.host.layoutNow()
    let request = try #require(fixture.asked.last)
    #expect(request.messageCards == ["msg.local/a#1", "msg.local/b#2"])
    let stacked = request.measured.map(\.heightPt).reduce(0, +) + 8
    #expect(stacked <= 480 - 2 * 16, "the stack is \(stacked) points tall")
  }

  @Test("a long paragraph under six answers fits its window, again after the window shrinks")
  func aLongQuestionFitsAfterAResize() throws {
    var banner = aBanner("a", seq: 1)
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = String(repeating: "abcdefghij ", count: 400)
    paragraph.paragraph.runs = [run]
    banner.body = [paragraph]
    banner.replyable = true
    banner.answers = (1...6).map { "Answer number \($0)" }
    let (fixture, banners, _) = messageWindow(banner)
    defer { withExtendedLifetime(banners) {} }
    for heightPt in [600.0, 340.0] {
      fixture.host.view.setFrameSize(NSSize(width: 900, height: heightPt))
      fixture.host.setNeedsLayout()
      fixture.host.layoutNow()
      let measured = try #require(fixture.asked.last?.measured.first)
      #expect(measured.heightPt <= heightPt - 2 * 16, "in a window \(heightPt) points tall")
      #expect(measured.heightPt > heightPt - 2 * 16 - 20, "the message has the room there is")
    }
  }

  @Test("a long banner fits beside an open find bar, on whichever side of it has more room")
  func aLongBannerLeavesRoomForTheFindBar() throws {
    var banner = aBanner("a", seq: 1)
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = String(repeating: "abcdefghij ", count: 400)
    paragraph.paragraph.runs = [run]
    banner.body = [paragraph]
    let (fixture, banners, _) = messageWindow(banner)
    defer { withExtendedLifetime(banners) {} }
    fixture.host.view.setFrameSize(NSSize(width: 900, height: 600))
    for (barTopPt, roomPt) in [(8.0, 550.0), (400.0, 400.0)] {
      let bar = CGRect(x: 600, y: barTopPt, width: 292, height: 42)
      fixture.reserved = [OverlayGeometry.reserved(bar, for: .editor)]
      fixture.host.layoutNow()
      let request = try #require(fixture.asked.last)
      #expect(request.reserved == fixture.reserved)
      let heightPt = try #require(request.measured.first).heightPt
      #expect(heightPt <= roomPt - 2 * 16, "with the find bar \(barTopPt) points down")
      #expect(heightPt > roomPt - 2 * 16 - 20, "the message has the room there is")
    }
  }

  @Test(
    "a find bar outside the banner column does not shorten a banner, and folding keeps the column")
  func aFindBarOutsideTheBannerColumnDoesNotShortenIt() throws {
    var banner = aBanner("a", seq: 1)
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = String(repeating: "abcdefghij ", count: 400)
    paragraph.paragraph.runs = [run]
    banner.body = [paragraph]
    let (fixture, banners, _) = messageWindow(banner)
    defer { withExtendedLifetime(banners) {} }
    fixture.host.view.setFrameSize(NSSize(width: 900, height: 600))
    fixture.root.setFrameSize(NSSize(width: 900, height: 600))

    // Find bar in the left pane (x: 8..300), outside the right-side banner column.
    let leftBar = CGRect(x: 8, y: 200, width: 292, height: 42)
    fixture.reserved = [OverlayGeometry.reserved(leftBar, for: .editor)]
    fixture.host.layoutNow()
    let heightPt = try #require(fixture.asked.last?.measured.first).heightPt
    #expect(heightPt > 600 - 2 * 16 - 20, "left-pane find bar must not shorten right-side banner")
    #expect(fixture.host.messageRoomPt == 600)

    // Folding all banners (e.g. under an omni bar) keeps the remembered column without oscillating.
    fixture.messagesThatFit = 0
    let beforeFold = fixture.asked.count
    fixture.host.layoutNow()
    fixture.host.layoutNow()
    #expect(fixture.host.messageRoomPt == 600, "folded banners keep their remembered column")
    #expect(fixture.asked.count == beforeFold + 2, "no extra re-layout passes while folded")

    // Changing the safe area clears the remembered column until a banner is placed again.
    fixture.root.setFrameSize(NSSize(width: 900, height: 500))
    fixture.host.view.setFrameSize(NSSize(width: 900, height: 500))
    fixture.host.layoutNow()
    #expect(fixture.host.messageRoomPt < 500, "new safe area clears the old column while folded")
  }

  @Test("changing banner corner while a find bar is open re-measures for the new column")
  func liveBannerCornerChangeRespectsFindBar() throws {
    var banner = aBanner("a", seq: 1)
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = String(repeating: "abcdefghij ", count: 400)
    paragraph.paragraph.runs = [run]
    banner.body = [paragraph]
    let (fixture, banners, _) = messageWindow(banner)
    defer { withExtendedLifetime(banners) {} }
    fixture.host.view.setFrameSize(NSSize(width: 900, height: 600))
    fixture.root.setFrameSize(NSSize(width: 900, height: 600))

    let leftBar = CGRect(x: 8, y: 200, width: 292, height: 42)
    fixture.reserved = [OverlayGeometry.reserved(leftBar, for: .editor)]

    var onLeft = false
    var lastLayout: Zeno_OverlayLayout?
    fixture.customLayout = { request in
      var layout = Zeno_OverlayLayout()
      layout.revision = request.revision
      layout.layoutEpoch = request.layoutEpoch
      layout.placements = request.measured.map { measured in
        var placement = Zeno_OverlayPlacement()
        placement.id = measured.id
        if onLeft {
          if measured.heightPt > 342 {
            placement.presentation = .folded
          } else {
            placement.presentation = .shown
            placement.rect = .with {
              $0.xPt = 16
              $0.yPt = 250
              $0.widthPt = measured.widthPt
              $0.heightPt = measured.heightPt
            }
          }
        } else {
          placement.presentation = .shown
          placement.rect = .with {
            $0.xPt = 900 - measured.widthPt - 16
            $0.yPt = 16
            $0.widthPt = measured.widthPt
            $0.heightPt = measured.heightPt
          }
        }
        return placement
      }
      lastLayout = layout
      return layout
    }

    fixture.host.layoutNow()
    #expect(fixture.host.messageRoomPt == 600)

    onLeft = true
    fixture.host.refresh()
    fixture.host.layoutNow()
    #expect(fixture.host.messageRoomPt < 600)
    #expect(lastLayout?.placements.first?.presentation == .shown)

    onLeft = false
    fixture.host.layoutNow()
    #expect(fixture.host.messageRoomPt == 600)
  }

  @Test("sending a 440 pt asking card keeps its width and a wrapped note grows its field")
  func sendingAnAskingCardKeepsWidthAndShowsWrappedNote() throws {
    let fixture = OverlayTestWindow()
    fixture.root.setFrameSize(NSSize(width: 1100, height: 760))
    fixture.host.view.setFrameSize(NSSize(width: 1100, height: 760))
    var card = aQuestionCard()
    card.inside.position = .center
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = "Roll back staging or keep the new container running while Redis recovers?"
    paragraph.paragraph.runs = [run]
    card.content.body = [paragraph]
    fixture.maxPluginHeightPt = 760 * 0.35

    var changed = Zeno_OverlaysChanged()
    changed.revision = 1
    var window = Zeno_OverlayTarget()
    window.id = "window"
    window.role = .window
    changed.targets = [window]
    changed.cards = [card]
    fixture.host.apply(changed)
    fixture.host.layoutNow()

    let wide = Double(OverlayCardSize.guide.widthPt)
    #expect(fixture.host.chrome(for: card.id)?.cardRect.width == CGFloat(wide))

    let draft = try #require(fixture.host.draftFor(card.id))
    draft.toggle("keep")
    draft.text = "Please roll back staging first and check the Redis health probe."
    fixture.host.submit(card.id)
    fixture.host.layoutNow()
    #expect(
      fixture.host.chrome(for: card.id)?.cardRect.width == CGFloat(wide),
      "pressing Send must not shrink a 440 pt asking card to 300 pt")

    // At 300 pt, a note that wraps onto two lines must grow the reply field past one line.
    let narrow = OverlayDraft()
    narrow.text = "Please roll back staging first and check the Redis health probe."
    let oneLine = OverlayDraft()
    oneLine.text = "Short note"
    let actions = OverlayReplyActions(
      submit: {}, copy: {}, discard: {}, leave: {}, endComposition: { false }, sends: { _ in false }
    )
    func hostHeight(_ draft: OverlayDraft) -> CGFloat {
      let view = OverlayReplyArea(
        choices: [], composer: card.content.composer, draft: draft, answerable: true,
        chord: "⌘↩", actions: actions
      ).inPaneLook().frame(width: 280)
      let hosting = NSHostingView(rootView: view)
      hosting.layoutSubtreeIfNeeded()
      return hosting.fittingSize.height
    }
    #expect(
      hostHeight(narrow) > hostHeight(oneLine) + 10,
      "a wrapped two-line note must grow the reply field instead of clipping at one line")
  }

  @Test("a cut asking card re-measures its wrapped note and Sending state before un-cutting")
  func cutAskingCardUpdatesNaturalHeightOnWrappedNoteAndSend() throws {
    let fixture = OverlayTestWindow()
    fixture.root.setFrameSize(NSSize(width: 1100, height: 760))
    fixture.host.view.setFrameSize(NSSize(width: 1100, height: 760))
    var card = aQuestionCard("ask-cut")
    card.inside.position = .center
    card.content.body = (1...8).map { line in
      var paragraph = Zeno_MarkdownBlock()
      var run = Zeno_MarkdownRun()
      run.text = "Check line \(line) of the rollout verification before approving."
      paragraph.paragraph.runs = [run]
      return paragraph
    }

    var changed = Zeno_OverlaysChanged()
    changed.revision = 1
    var window = Zeno_OverlayTarget()
    window.id = "window"
    window.role = .window
    changed.targets = [window]
    changed.cards = [card]
    fixture.host.apply(changed)
    fixture.host.layoutNow()

    let oldNatural = try #require(fixture.asked.last?.measured.first?.heightPt)

    fixture.maxPluginHeightPt = oldNatural - 80
    fixture.host.layoutNow()

    let draft = try #require(fixture.host.draftFor(card.id))
    draft.text =
      "Please wait for the canary metrics to settle for five minutes, verify error rates, and "
      + "confirm the queue depth drops back to baseline before rolling out."
    fixture.host.submit(card.id)

    fixture.maxPluginHeightPt = oldNatural
    fixture.host.layoutNow()

    let newNatural = try #require(fixture.asked.last?.measured.first?.heightPt)
    #expect(newNatural > oldNatural + 10)
    let chrome = try #require(fixture.host.chrome(for: card.id))
    #expect(Double(chrome.content.fittingSize.height) <= oldNatural + 1.0)
  }
  @Test("a banner says that its message goes on whenever any of it is out of sight")
  func aCutMessageSaysSo() {
    func share(message: CGFloat, answers: CGFloat = 0, room: CGFloat, continues: Bool = false)
      -> BannerColumn.Share
    {
      BannerColumn.share(
        messagePt: message, answersPt: answers, linePt: 20, roomPt: room, continues: continues)
    }
    #expect(
      share(message: 100, room: 100)
        == .init(messagePt: 100, answersPt: 0, saysItGoesOn: false))
    #expect(
      share(message: 101, room: 100) == .init(messagePt: 80, answersPt: 0, saysItGoesOn: true))
    #expect(
      share(message: 50, room: 100, continues: true)
        == .init(messagePt: 50, answersPt: 0, saysItGoesOn: true),
      "the core cut it before the window did")
    #expect(
      share(message: 900, answers: 170, room: 300)
        == .init(messagePt: 110, answersPt: 170, saysItGoesOn: true))
    #expect(
      share(message: 900, answers: 400, room: 300)
        == .init(messagePt: 40, answersPt: 240, saysItGoesOn: true),
      "answers taller than the window scroll, under a couple of lines of the message")
  }

  @Test("Escape while typing a reply in a banner gives the keyboard back to the pane")
  func escapeLeavesTheReply() throws {
    let (fixture, banners, _) = messageWindow(aBanner("a", seq: 1))
    var left = 0
    banners.onLeave = { left += 1 }
    func hosting(in view: NSView) -> OverlayHostingView<AnyView>? {
      view as? OverlayHostingView<AnyView>
        ?? view.subviews.lazy.compactMap(hosting).first
    }
    let card = try #require(hosting(in: fixture.host.view))

    // What AppKit does with Escape once the field being typed in has no use for it.
    card.doCommand(by: #selector(NSResponder.cancelOperation(_:)))
    #expect(left == 1)
  }

  @Test("a reply sent from a banner gives the keyboard back at once, however long the send takes")
  func sendingGivesTheKeyboardBack() async throws {
    let banner = aBanner("a", seq: 1)
    let (fixture, banners, recorder) = messageWindow(banner)
    recorder.holdReplies = true
    banners.onLeave = { fixture.window.makeFirstResponder(fixture.typing) }
    let id = BannerHost.id(of: banner)
    #expect(fixture.host.enterMessage(id))
    #expect(banners.holdsKeyboard)
    banners.board.setReply("on my way", for: banner)
    await until("the menu to know which banner is being answered") {
      banners.board.focused != nil
    }

    banners.sendFocused()
    #expect(recorder.sent.last == "reply local/a#1: on my way")
    #expect(banners.board.pending(banner))
    #expect(
      fixture.window.firstResponder === fixture.typing,
      "what is typed while the reply is on its way goes nowhere")

    // The field is drawn disabled, then the banner goes with its reply still on the way.
    banners.changed()
    fixture.host.layoutNow()
    banners.board.apply(Zeno_BannersChanged())
    banners.changed()
    #expect(fixture.host.chrome(for: id) == nil)
    #expect(fixture.window.firstResponder === fixture.typing)
  }

  @Test("a reply sent with the button leaves a keyboard that is elsewhere where it is")
  func sendingFromElsewhereMovesNothing() throws {
    let banner = aBanner("a", seq: 1)
    let (fixture, banners, recorder) = messageWindow(banner)
    recorder.holdReplies = true
    var left = 0
    banners.onLeave = { left += 1 }
    banners.board.setReply("on my way", for: banner)
    banners.send(banner)
    #expect(banners.board.pending(banner))
    #expect(left == 0)
    #expect(fixture.window.firstResponder === fixture.typing)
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
