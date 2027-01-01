import AppKit
import SwiftUI
import Testing

@testable import ZenoMac

// What the shell does with the core's banners: what it keeps of a reply being written, what it
// tells the core, and how it words a time. What stands and what a reply came to are the core's
// and are tested there (corpus/conformance/banners.json); these are the wiring.

@MainActor
func recordedBoard() -> (BannerBoard, BannerRecorder) {
  let board = BannerBoard()
  let recorder = BannerRecorder()
  board.core = recorder.requests
  return (board, recorder)
}

@MainActor
final class BannerRecorder {
  var sent: [String] = []
  var holdReplies = false
  var replyCompletions: [@MainActor @Sendable () -> Void] = []
  /// The banners reported shown, apart from what the person did with them.
  var shown: [String] = []

  var requests: BannerRequests {
    BannerRequests(
      reply: { [self] daemon, group, seq, body, done in
        sent.append("reply \(daemon)/\(group)#\(seq): \(body)")
        if holdReplies { replyCompletions.append(done) } else { done() }
      },
      dismiss: { [self] in sent.append("dismiss \($0)/\($1)#\($2)") },
      hold: { [self] in sent.append("hold \($0)/\($1)#\($2) \($3)") },
      pick: { [self] in sent.append("pick \($0)/\($1)#\($2) \($3.map(String.init) ?? "none")") },
      open: { [self] in sent.append("open \($0)/\($1)") },
      showHelpers: { [self] parent, notice in
        sent.append("show helpers \(parent) from \(notice.daemonID)/\(notice.group)#\(notice.seq)")
      },
      focusPane: { [self] in sent.append("focus \($0)") },
      shown: { [self] in shown.append("\($0)/\($1)") })
  }
}

func aBanner(
  _ group: String, seq: UInt64, author: String = "otter", sent: Zeno_PostOutcome? = nil,
  answers: [String] = [], picked: UInt32? = nil
) -> Zeno_Banner {
  var banner = Zeno_Banner()
  banner.daemonID = "local"
  banner.group = group
  banner.seq = seq
  banner.author = author
  banner.replyable = true
  banner.answers = answers
  if let picked { banner.picked = picked }
  if let sent { banner.sent = sent }
  return banner
}

private func outcome(_ state: Zeno_PostOutcome.State, said: String = "", body: String = "")
  -> Zeno_PostOutcome
{
  var outcome = Zeno_PostOutcome()
  outcome.state = state
  outcome.said = said
  outcome.heard = true
  outcome.body = body
  return outcome
}

func bannerStack(_ banners: Zeno_Banner...) -> Zeno_BannersChanged {
  var changed = Zeno_BannersChanged()
  changed.shown = banners
  return changed
}

@Suite("the banners for messages")
struct BannerTests {
  @MainActor
  @Test("a queued banner reply keeps its selected answer and cannot be dismissed or sent twice")
  func queuedReplyKeepsItsAnswer() {
    let (board, recorder) = recordedBoard()
    recorder.holdReplies = true
    let picked = aBanner("g", seq: 4, answers: ["A", "B"], picked: 0)
    board.apply(bannerStack(picked))
    board.send(picked)
    #expect(board.pending(picked))
    #expect(!board.dismissable(picked))
    board.pick(1, in: picked)
    board.unpick(picked)
    board.dismiss(picked)
    board.setReply("different note", for: picked)
    board.send(picked)
    #expect(board.reply(for: picked).isEmpty)
    #expect(recorder.sent == ["reply local/g#4: "])

    let newer = aBanner("g", seq: 5, answers: ["C", "D"], picked: 1)
    #expect(!board.pending(newer))
    board.send(newer)
    #expect(board.pending(newer))
    recorder.replyCompletions[0]()
    #expect(!board.pending(picked))
    #expect(board.pending(newer), "an older reply's completion cleared a newer reply")
    recorder.replyCompletions[1]()
    #expect(!board.pending(newer))
  }

  @MainActor
  @Test("a banner is reported shown once for each message a window presents it on")
  func shownOncePerMessage() {
    let (board, recorder) = recordedBoard()
    board.apply(bannerStack(aBanner("g", seq: 4)))
    #expect(recorder.shown.isEmpty, "standing on the board is not being presented")
    board.present(aBanner("g", seq: 4))
    board.apply(bannerStack(aBanner("g", seq: 4), aBanner("h", seq: 2)))
    board.present(aBanner("g", seq: 4))
    board.present(aBanner("h", seq: 2))
    board.apply(bannerStack(aBanner("g", seq: 5), aBanner("h", seq: 2)))
    board.present(aBanner("g", seq: 5))

    #expect(recorder.shown == ["local/g", "local/h", "local/g"])
  }

  @MainActor
  @Test("the core hears that a reply is being written only when the field fills or empties")
  func holdingFollowsTheFieldFillingAndEmptying() {
    let (board, recorder) = recordedBoard()
    let shown = aBanner("g", seq: 4)
    board.apply(bannerStack(shown))

    board.setReply("y", for: shown)
    board.setReply("ye", for: shown)
    board.setReply("yes", for: shown)
    board.setReply("", for: shown)

    #expect(recorder.sent == ["hold local/g#4 true", "hold local/g#4 false"])
  }

  @MainActor
  @Test("a reply goes to the banner it was written in, and an empty one is not sent")
  func sendingNamesTheBannersMessage() {
    let (board, recorder) = recordedBoard()
    let shown = aBanner("g", seq: 4)
    board.apply(bannerStack(shown))

    board.send(shown)
    board.setReply("yes", for: shown)
    board.send(shown)

    #expect(recorder.sent == ["hold local/g#4 true", "reply local/g#4: yes"])
  }

  @MainActor
  @Test("a refused reply keeps its words, and a posted one, whose banner is gone, clears them")
  func theWordsStayUntilTheReplyIsPosted() {
    let (board, _) = recordedBoard()
    board.apply(bannerStack(aBanner("g", seq: 4)))
    board.apply(
      bannerStack(aBanner("g", seq: 4, sent: outcome(.refused, said: "a left g", body: "yes"))))
    #expect(
      board.reply(for: aBanner("g", seq: 4)) == "yes", "the core kept the words, so does the field")

    board.apply(bannerStack())
    #expect(board.reply(for: aBanner("g", seq: 4)) == "")
  }

  @Test("a reply of blank words sends nothing, and an answer picked alone does")
  func blankWordsAreNotAReply() {
    #expect(!BannerBoard.canSend(text: "", picked: false))
    #expect(!BannerBoard.canSend(text: "  \n", picked: false), "the button would do nothing")
    #expect(BannerBoard.canSend(text: "yes", picked: false))
    #expect(BannerBoard.canSend(text: "  ", picked: true))
  }

  @MainActor
  @Test("a banner whose reply is on its way offers no dismissal")
  func aPendingReplyIsNotDismissed() {
    let (board, recorder) = recordedBoard()
    let pending = aBanner("g", seq: 4, sent: outcome(.pending, said: "", body: "yes"))
    board.apply(bannerStack(pending))

    #expect(!board.dismissable(pending))
    board.dismiss(pending)
    #expect(recorder.sent.isEmpty, "the outcome would have nowhere to show")
    #expect(board.dismissable(aBanner("g", seq: 4)))
  }

  @MainActor
  @Test("picking an answer asks the core, which decides that picking it again takes it back")
  func pickingAnAnswerTogglesItThroughTheCore() {
    let (board, recorder) = recordedBoard()
    let question = aBanner("g", seq: 4, answers: ["Run it now", "Skip it"])
    board.apply(bannerStack(question))

    board.pick(1, in: question)
    let picked = aBanner("g", seq: 4, answers: ["Run it now", "Skip it"], picked: 1)
    board.apply(bannerStack(picked))
    board.pick(1, in: picked)
    board.pick(0, in: picked)
    board.unpick(picked)

    #expect(
      recorder.sent == [
        "pick local/g#4 1", "pick local/g#4 1", "pick local/g#4 0", "pick local/g#4 none",
      ])
  }

  @MainActor
  @Test("an answer picked with nothing written is a whole reply")
  func aPickedAnswerSendsWithNothingWritten() {
    let (board, recorder) = recordedBoard()
    let unpicked = aBanner("g", seq: 4, answers: ["Run it now", "Skip it"])
    board.apply(bannerStack(unpicked))
    board.send(unpicked)
    #expect(recorder.sent.isEmpty, "nothing written and nothing picked is no reply")

    let picked = aBanner("g", seq: 4, answers: ["Run it now", "Skip it"], picked: 0)
    board.apply(bannerStack(picked))
    board.send(picked)

    #expect(recorder.sent == ["reply local/g#4: "])
  }

  @MainActor
  @Test("Zeno's question is answered like any other: a pick and a send, or words and a send")
  func zenosQuestionTakesAPickAndAReply() {
    let (board, recorder) = recordedBoard()
    let asked = aBanner("g", seq: 4, author: "Zeno", answers: ["Yes", "No"])
    board.apply(bannerStack(asked))

    board.pick(0, in: asked)
    let picked = aBanner("g", seq: 4, author: "Zeno", answers: ["Yes", "No"], picked: 0)
    board.apply(bannerStack(picked))
    board.send(picked)
    #expect(recorder.sent == ["pick local/g#4 0", "reply local/g#4: "])

    let again = aBanner("h", seq: 2, author: "Zeno", answers: ["Yes", "No"])
    board.apply(bannerStack(again))
    board.setReply("raise its limit first", for: again)
    board.send(again)
    #expect(recorder.sent.last == "reply local/h#2: raise its limit first")
  }

  @MainActor
  @Test("what was written for a banner that came down is forgotten")
  func aGoneBannersReplyGoes() {
    let (board, _) = recordedBoard()
    let shown = aBanner("g", seq: 4)
    board.apply(bannerStack(shown))
    board.setReply("half a thought", for: shown)
    board.apply(bannerStack(shown, aBanner("h", seq: 1)))
    #expect(board.reply(for: shown) == "half a thought", "another banner arriving keeps it")

    board.apply(bannerStack())
    #expect(board.replies.isEmpty)
  }

  @MainActor
  @Test("the chord that sends is the core's binding, modifiers and all")
  func theSendChordIsTheCores() {
    let (board, _) = recordedBoard()
    #expect(!board.sends(key: "\r", modifiers: .command), "nothing sends before the core says")

    board.take(bindings: [
      Core.Binding(action: "zoom", key: "Enter", modifiers: ["shift", "super"]),
      Core.Binding(action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true),
    ])

    #expect(board.sends(key: "\r", modifiers: .command))
    #expect(!board.sends(key: "\r", modifiers: []), "Return alone writes a new line")
    #expect(!board.sends(key: "\r", modifiers: [.command, .shift]))
    #expect(board.sends(key: "\r", modifiers: [.command, .capsLock]), "caps lock is no chord")
  }

  @MainActor
  @Test("Send Message is available only while a banner's reply field has the keyboard")
  func sendMessageNeedsAReplyField() {
    let send = #selector(ZenoWindow.sendMessage(_:))
    #expect(!ZenoWindow.isAvailable(send))
    #expect(ZenoWindow.isAvailable(send, replying: true))
  }

  @MainActor
  @Test("Send Message gets no key equivalent and is still listed with its chord")
  func sendMessageIsListedButNotAMenuChord() {
    let bindings = [
      Core.Binding(action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
    ]
    let item = AppMenu.paneItems(bindings).first

    #expect(item?.title == "Send Message")
    #expect(item?.key == "")
    let rows = Shortcuts.sections(bindings).flatMap(\.rows)
    #expect(rows.contains { $0.title == "Send Message" && $0.chord == "⌘↩" })
  }

  @Test("a time today is the time of day, and another day's carries its date")
  func timesAreTwentyFourHourWithSeconds() {
    let zone = TimeZone(secondsFromGMT: 2 * 3600)!
    let at: UInt64 = 1_792_852_083_123  // 2026-10-24 16:28:03.123 at UTC+2
    let sameDay = Date(timeIntervalSince1970: 1_792_860_000)
    let nextDay = Date(timeIntervalSince1970: 1_792_960_000)

    #expect(BannerTime.shown(atMs: at, now: sameDay, zone: zone) == "16:28:03")
    #expect(BannerTime.shown(atMs: at, now: nextDay, zone: zone) == "2026-10-24 16:28:03")
    #expect(BannerTime.exact(atMs: at, zone: zone) == "2026-10-24 16:28:03.123 +02:00")
  }

  @Test("a message's runs keep their styles and links")
  func runsBecomeStyledText() {
    var strong = Zeno_MarkdownRun()
    strong.text = "now"
    strong.strong = true
    var link = Zeno_MarkdownRun()
    link.text = "the MIP"
    link.link = "https://example.com/mip"
    var plain = Zeno_MarkdownRun()
    plain.text = "read "

    let pieces = BannerMarkdown.pieces([plain, link, strong])

    #expect(pieces.map { String($0.characters) } == ["read ", "the MIP", "now"])
    #expect(pieces[1].link == URL(string: "https://example.com/mip"))
    #expect(pieces[2].inlinePresentationIntent == .stronglyEmphasized)
  }

  @Test("an inline code span is monospaced in its own ink, with room for its chip on both sides")
  func codeSpansStandOut() {
    func run(_ text: String, _ style: (inout Zeno_MarkdownRun) -> Void = { _ in })
      -> Zeno_MarkdownRun
    {
      var run = Zeno_MarkdownRun()
      run.text = text
      style(&run)
      return run
    }
    let ink = Color.purple
    let pieces = BannerMarkdown.pieces(
      [
        run("ask "), run("otter") { $0.code = true }, run(" with ", { $0.emphasis = true }),
        run("--option") { $0.code = true }, run(" now") { $0.strong = true },
        run("docs") { $0.link = "https://example.com/docs" },
      ], codeInk: ink)

    #expect(
      pieces.map { String($0.characters) }
        == ["ask ", "otter", " with ", "--option", " now", "docs"])
    #expect(
      pieces.map(\.inlinePresentationIntent)
        == [nil, .code, .emphasized, .code, .stronglyEmphasized, nil])
    #expect(pieces.map(\.swiftUI.foregroundColor) == [nil, ink, nil, ink, nil, nil])
    #expect(pieces[5].link == URL(string: "https://example.com/docs"))
    let spaced = pieces.map { piece in
      piece.runs.filter { $0.swiftUI.kern == CodeChip.paddingPt }.map {
        String(piece[$0.range].characters)
      }
    }
    #expect(spaced == [[" "], ["r"], [" "], ["n"], [], []])
  }

  @MainActor
  @Test("a paragraph of thousands of code spans is drawn")
  func aParagraphOfManyCodeSpansIsDrawn() {
    let runs = (0..<3000).flatMap { index in
      var name = Zeno_MarkdownRun()
      name.text = "file\(index)"
      name.code = true
      var space = Zeno_MarkdownRun()
      space.text = " "
      return [name, space]
    }
    let view = NSHostingView(rootView: BannerMarkdown.text(runs).frame(width: 400))
    #expect(view.fittingSize.height > 1000)
  }

  @Test("a code span has one chip on each line it is on, wider than its text on both sides")
  func codeChipsFollowTheirSpans() {
    let line = { (y: CGFloat, x: CGFloat, width: CGFloat) in
      CGRect(x: x, y: y, width: width, height: 16)
    }
    // Kerning the last letter lays it out apart from the rest of its span.
    let boxes = CodeChip.boxes([
      .init(span: 1, line: 0, box: line(0, 30, 40)), .init(span: 1, line: 0, box: line(0, 70, 11)),
      .init(span: 2, line: 0, box: line(0, 81, 20)),
      .init(span: 2, line: 1, box: line(16, 0, 50)),
    ])
    #expect(boxes.map(\.minX) == [27, 78, -3])
    #expect(boxes.map(\.maxX) == [81, 101, 50])
    #expect(boxes[1].maxY < boxes[2].minY, "the two lines of one span do not touch")
  }

  @MainActor
  @Test("a banner with an about pane focuses it, and one without sends nothing")
  func bannerFocusesItsAboutPane() {
    let (board, recorder) = recordedBoard()
    var withAbout = aBanner("g", seq: 5)
    withAbout.aboutPane = "p1"
    withAbout.aboutPaneLabel = "otter"
    let withoutAbout = aBanner("g", seq: 6)

    board.focusPane(in: withAbout)
    board.focusPane(in: withoutAbout)

    #expect(recorder.sent == ["focus p1"])
  }

  @MainActor
  @Test("a banner's header stays on one line, whatever its author and its button are called")
  func theHeaderIsOneLine() {
    let (board, _) = recordedBoard()
    func heightPt(_ banner: Zeno_Banner) -> CGFloat {
      let card = BannerCard(
        banner: banner, board: board, onSend: {}, onLeave: {}, endComposition: { false })
      return NSHostingView(rootView: card).fittingSize.height
    }
    var plain = aBanner("g", seq: 5)
    plain.atMs = 1_792_852_083_123
    let oneLinePt = heightPt(plain)

    var helpers = plain
    helpers.group = "otter+heron+linen+walnut"
    helpers.helpersOf = "parent"
    #expect(heightPt(helpers) == oneLinePt, "Show Helpers wrapped")

    var longAuthor = plain
    longAuthor.author = "a-callsign-as-long-as-they-come-and-then-some-more"
    longAuthor.aboutPane = "p1"
    longAuthor.aboutPaneLabel = "a pane with a long name of its own"
    #expect(heightPt(longAuthor) == oneLinePt, "a long name wrapped")
  }

  @MainActor
  @Test("the card opens the closed parent's helpers or its ordinary conversation")
  func activationUsesTheNoticeTarget() {
    let (board, recorder) = recordedBoard()
    var closed = aBanner("parent@remote", seq: 4)
    closed.helpersOf = "parent"
    let ordinary = aBanner("review", seq: 5)
    board.apply(bannerStack(closed, ordinary))
    board.activate(closed)
    board.activate(ordinary)
    #expect(
      recorder.sent == ["show helpers parent from local/parent@remote#4", "open local/review"])
  }
}

@Suite("opening a group", .ownsTheSeam)
@MainActor
struct OpeningAGroupTests {
  @Test("opening a group asks the core to show its conversation")
  func openingShowsTheConversation() async {
    let recorder = recorder()

    Core.openConversation(daemonID: "devenv", group: "review")
    await until("the conversation request") { !recorder.requests.isEmpty }

    let shown = recorder.requests.compactMap {
      if case .showConversation(let show) = $0.payload { show } else { nil }
    }
    #expect(shown.map { "\($0.daemonID)/\($0.group)" } == ["devenv/review"])
  }

  @Test("a closed-parent card sends ShowHelpers with the notice to acknowledge")
  func openingShowsTheHelpers() async throws {
    let recorder = recorder()
    var banner = aBanner("parent@remote", seq: 4)
    banner.helpersOf = "parent"
    BannerBoard().activate(banner)
    await until("the ShowHelpers request") { !recorder.requests.isEmpty }

    let shown = recorder.requests.compactMap {
      if case .showHelpers(let show) = $0.payload { show } else { nil }
    }
    let show = try #require(shown.first)
    #expect(show.paneID == "parent")
    #expect(show.takeFocus)
    #expect(show.notice.daemonID == banner.daemonID)
    #expect(show.notice.group == banner.group)
    #expect(show.notice.seq == banner.seq)
    #expect(
      !recorder.requests.contains {
        if case .showConversation = $0.payload { true } else { false }
      })
  }
}
