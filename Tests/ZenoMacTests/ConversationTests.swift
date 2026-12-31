import AppKit
import Testing

@testable import ZenoMac

// What the shell does with a group's conversation: what it tells the core as the person writes,
// replies and sends, which key presses it takes, and how it words a member's row. What a
// conversation holds and what an edit makes of a draft are the core's, and are tested there
// (corpus/conformance/conversation.json and message_box.json); these are the wiring. No text
// view takes the keyboard here, for the input-method reason `SurfaceGUITests` gives.

@MainActor
final class ConversationRecorder {
  var sent: [String] = []
  var edits: [DraftEdit] = []
  /// Each pick sent: the question, and the answer's place or nil for taking it back.
  var picks: [(question: UInt64, answer: UInt32?)] = []
  var holdPosts = false
  var postCompletions: [@MainActor @Sendable () -> Void] = []
  /// What the core answers a pick with.
  var picked: (UInt64, UInt32?) -> Zeno_MessageBoxDraft? = { question, answer in
    var draft = Zeno_MessageBoxDraft()
    if let answer {
      draft.pickedQuestion = question
      draft.pickedAnswer = "answer \(answer)"
      draft.sendable = true
    }
    return draft
  }
  /// What the core answers an edit with.
  var answer: (DraftEdit) -> Zeno_MessageBoxDraft? = { edit in
    var draft = Zeno_MessageBoxDraft()
    draft.text = edit.text
    draft.cursor = UInt32(edit.cursor)
    draft.againstDelivery = edit.againstDelivery
    draft.to = edit.to.map { recipient($0) }
    draft.sendable = !edit.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    return draft
  }

  struct Seen: Equatable {
    let through: UInt64
    let atEnd: Bool
  }
  var seen: [Seen] = []

  var requests: ConversationRequests {
    ConversationRequests(
      leave: { [self] in sent.append("leave") },
      openFold: { [self] in sent.append("fold \($0.group) \($1)") },
      showWhole: { [self] in sent.append("whole \($0.group) \($1)") },
      saveDraft: { [self] _, edit in
        edits.append(edit)
        return answer(edit)
      },
      pick: { [self] _, question, answer in
        picks.append((question, answer))
        return picked(question, answer)
      },
      post: { [self] group, done in
        sent.append("post \(group.group)")
        if holdPosts { postCompletions.append(done) } else { done() }
      },
      loadEarlier: { [self] in sent.append("earlier \($0.group)") },
      seen: { [self] _, through, atEnd in seen.append(Seen(through: through, atEnd: atEnd)) },
      pause: { [self] in sent.append("pause \($0.group) \($1)") },
      focus: { [self] in sent.append("focus \($0.pane)") })
  }
}

private func tallRow(_ seq: UInt64, byYou: Bool = false, lines: Int = 8) -> Zeno_ConversationRow {
  var row = Zeno_ConversationRow()
  row.message.seq = seq
  row.message.author = byYou ? "@human" : "otter"
  row.message.byYou = byYou
  row.message.body = (1...lines).map { line in
    var block = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = "Line \(line) of message \(seq)."
    block.paragraph.runs = [run]
    return block
  }
  return row
}

private func recipient(_ name: String) -> Zeno_Recipient {
  var recipient = Zeno_Recipient()
  recipient.name = name
  recipient.shown = name
  return recipient
}

@MainActor
private func openBox(
  text: String = "", to: [String] = [], completions: [String] = [],
  sent: Zeno_PostOutcome.State = .none
) -> (MessageBox, ConversationRecorder) {
  let recorder = ConversationRecorder()
  let box = MessageBox(requests: recorder.requests)
  var changed = Zeno_MessageBoxChanged()
  changed.daemonID = "local"
  changed.group = "review"
  changed.draft.text = text
  changed.draft.to = to.map { recipient($0) }
  changed.draft.completions = completions.map { recipient($0) }
  changed.draft.sendable = !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
  changed.sent.state = sent
  box.apply(changed)
  return (box, recorder)
}

private func question(
  _ seq: UInt64, answerable: Bool = true, answeredBy: String = "", from author: String = ""
) -> Zeno_ConversationRow {
  var row = Zeno_ConversationRow()
  row.message.seq = seq
  row.message.author = author
  row.message.authorName = author.isEmpty ? "" : "pane-of-\(author)"
  row.message.answers = ["Run it now", "Skip it"]
  row.message.answerable = answerable
  row.message.answeredBy = answeredBy
  return row
}

@MainActor
private func undoItem() -> NSMenuItem {
  NSMenuItem(title: "Undo", action: #selector(TextUndo.undo(_:)), keyEquivalent: "")
}

private func member(
  _ name: String, liveness: Zeno_ConversationMember.Liveness = .alive, pane: String = "",
  unread: (first: UInt64, from: String, why: String)? = nil
) -> Zeno_ConversationMember {
  var member = Zeno_ConversationMember()
  member.name = name
  member.shown = name
  member.liveness = liveness
  if !pane.isEmpty {
    member.daemonID = "local"
    member.paneID = pane
  }
  if let unread {
    member.unreadFirst = unread.first
    member.unreadFrom = unread.from
    member.unreadWhy = unread.why
  }
  return member
}

@Suite("a group's conversation in the shell")
@MainActor
struct ConversationTests {
  @Test("the message box takes the core's draft, and tells the field to show it")
  func theBoxTakesTheCoresDraft() {
    let (box, _) = openBox(text: "hello", to: ["otter"])
    #expect(box.group == ConversationGroup(daemon: "local", group: "review"))
    #expect(box.draft.text == "hello")
    #expect(box.recipients == ["otter"])
    #expect(box.revision == 1, "a draft from the core is one the field has not shown")
  }

  @Test("an edit hands the core the whole box, and its answer is the field's own")
  func anEditSendsTheWholeBox() {
    let (box, recorder) = openBox(to: ["otter"])
    box.setAgainstDelivery(true)
    let revision = box.revision

    let answer = box.edited(text: "ship it", cursor: 7)

    #expect(
      recorder.edits.last
        == DraftEdit(text: "ship it", cursor: 7, to: ["otter"], againstDelivery: true))
    #expect(answer?.text == "ship it")
    #expect(box.revision == revision, "the field applies an answer to its own edit itself")
  }

  @Test("letters typed before an event about an earlier one lands stay in the box")
  func aLateEventKeepsNewerLetters() {
    let (box, recorder) = openBox(to: ["otter"], sent: .posted)
    var revision: UInt64 = 0
    let echo = recorder.answer
    recorder.answer = { edit in
      revision += 1
      var draft = echo(edit)
      draft?.revision = revision
      return draft
    }
    var outcomeGone = Zeno_MessageBoxChanged()
    outcomeGone.daemonID = "local"
    outcomeGone.group = "review"
    outcomeGone.draft = box.edited(text: "a", cursor: 1) ?? Zeno_MessageBoxDraft()
    box.edited(text: "ab", cursor: 2)
    let shown = box.revision

    box.apply(outcomeGone)

    #expect(box.draft.text == "ab")
    #expect(box.revision == shown, "the field is not told to show the older draft")
    #expect(box.sent.state == .none, "what the event says of the last post still holds")
  }

  @Test("Reply addresses the author and keeps what is written")
  func replyAddressesTheAuthor() {
    let (box, recorder) = openBox(text: "on it", to: ["otter"])
    var focused = false
    box.onFocus = { focused = true }
    let revision = box.revision

    box.reply(to: "heron")

    #expect(recorder.edits.last?.to == ["heron"])
    #expect(recorder.edits.last?.text == "on it")
    #expect(box.revision == revision + 1, "the field shows the core's answer")
    #expect(focused, "and the keyboard goes to the box")
  }

  @Test("taking a recipient away hands the core the rest")
  func takingARecipientAway() {
    let (box, recorder) = openBox(to: ["otter", "heron"])
    box.remove(recipient: "otter")
    #expect(recorder.edits.last?.to == ["heron"])
  }

  @Test("Backspace after a recipient asks the core to turn it back into text")
  func backspaceUnaddresses() {
    let (box, recorder) = openBox(text: "go", to: ["heron"])
    box.unaddress(text: "go")
    #expect(recorder.edits.last?.unaddress == true)
    #expect(recorder.edits.last?.to == ["heron"], "the core decides which goes back")
  }

  @Test("a completion is the core's to make, and the highlight walks the list")
  func completionsAreTheCores() {
    let (box, recorder) = openBox(text: "@o", completions: ["olive", "otter"])
    box.moveHighlight(by: 1)
    #expect(box.highlighted == 1)
    box.moveHighlight(by: 1)
    #expect(box.highlighted == 0, "the highlight wraps")
    box.moveHighlight(by: -1)

    box.completeHighlighted(text: "@o", cursor: 2)

    #expect(recorder.edits.last?.complete == "otter")
    #expect(recorder.edits.last?.text == "@o")
  }

  @Test("a queued post keeps its draft unchanged and cannot be sent twice")
  func queuedPostKeepsItsDraft() {
    let (box, recorder) = openBox(text: "send these words", to: ["otter"])
    recorder.holdPosts = true
    box.send()
    #expect(box.pending)
    #expect(!box.sendable)
    #expect(box.edited(text: "different words", cursor: 15) == nil)
    box.remove(recipient: "otter")
    box.setAgainstDelivery(true)
    box.send()
    #expect(box.draft.text == "send these words")
    #expect(box.recipients == ["otter"])
    #expect(!box.draft.againstDelivery)
    #expect(recorder.edits.isEmpty)
    #expect(recorder.sent == ["post review"])
    recorder.postCompletions.first?()
    #expect(!box.pending)
  }

  @Test("Send posts a draft with words in it, once, and nothing while a post is on its way")
  func sendPostsOnce() {
    let (empty, emptyRecorder) = openBox(text: "  ")
    empty.send()
    #expect(emptyRecorder.sent.isEmpty, "an empty box posted")

    let (pending, pendingRecorder) = openBox(text: "yes", sent: .pending)
    pending.send()
    #expect(pendingRecorder.sent.isEmpty, "a box whose post is on its way posted again")

    let (box, recorder) = openBox(text: "yes")
    box.send()
    #expect(recorder.sent == ["post review"])
  }

  @Test("the box leaving the conversation empties it")
  func leavingEmptiesTheBox() {
    let (box, _) = openBox(text: "kept on the core")
    box.apply(Zeno_MessageBoxChanged())
    #expect(box.group == nil)
    #expect(box.draft.text.isEmpty)
  }

  @Test("the members column keeps only its members' agents")
  func membersKeepTheirOwnAgents() {
    let members = ConversationMembers()
    var changed = Zeno_ConversationMembersChanged()
    changed.members = [member("otter", pane: "p1"), member("@human", liveness: .human)]
    let p1 = PaneKey(daemon: "local", pane: "p1")
    let p2 = PaneKey(daemon: "local", pane: "p2")
    members.apply(changed, agents: [p1: "working", p2: "idle"], roster: Roster(tabs: []))
    #expect(members.agents == [p1: "working"])
    #expect(members.panes == [p1], "the sidebar marks the panes of members, and only theirs")

    members.apply(pane: p2, agent: "blocked")
    #expect(members.agents[p2] == nil, "an agent outside the group was kept")
    members.apply(pane: p1, agent: "blocked")
    #expect(members.agents[p1] == "blocked")
  }

  @Test("a member's row says what its agent is doing, and why it has not read")
  func aMembersRow() {
    let otter = member(
      "otter", pane: "p1", unread: (4, "heron", "it is at a dialog, waiting for somebody"))
    #expect(
      MemberLine.doing(otter, agent: "working", subtitle: "fixing the build") == "fixing the build")
    var waiting = PaneAgent(state: "waiting")
    waiting.waiting = "./dev"
    #expect(MemberLine.doing(otter, agent: waiting, subtitle: "") == "waiting on ./dev")
    #expect(
      MemberLine.unread(otter)
        == "has not read what waits from heron: it is at a dialog, waiting for somebody")
    #expect(MemberLine.unread(member("heron")) == nil)
    #expect(
      MemberLine.doing(member("gone", liveness: .gone), agent: nil, subtitle: nil)
        == "no longer running")
    #expect(MemberLine.doing(member("@human", liveness: .human), agent: nil, subtitle: nil).isEmpty)
    #expect(
      MemberLine.state(member("far", liveness: .unreachable), agent: "working") == "unreachable")
  }

  @Test("Escape leaves the conversation, except while an input method composes")
  func escapeLeaves() {
    let leave = Core.Binding(action: "close_conversation", key: "Escape", modifiers: [])
    #expect(
      ConversationKeys.meaning(key: "\u{1B}", modifiers: [], leave: leave, composing: false)
        == .leave)
    #expect(
      ConversationKeys.meaning(key: "\u{1B}", modifiers: [], leave: leave, composing: true)
        == .endComposition)
    #expect(
      ConversationKeys.meaning(key: "a", modifiers: [], leave: leave, composing: false) == .pass)
    #expect(
      ConversationKeys.meaning(key: "\u{1B}", modifiers: .shift, leave: leave, composing: false)
        == .pass)
    let rebound = Core.Binding(action: "close_conversation", key: "KeyW", modifiers: ["control"])
    #expect(
      ConversationKeys.meaning(key: "\u{1B}", modifiers: [], leave: rebound, composing: false)
        == .pass, "Escape left after leaving was moved off it")
    #expect(
      ConversationKeys.meaning(key: "w", modifiers: .control, leave: rebound, composing: false)
        == .leave)
  }

  @Test("a cursor converts between the core's scalars and AppKit's UTF-16")
  func cursorsConvert() {
    let text = "a😀e\u{301}b"
    #expect(ScalarOffsets.utf16(beforeScalars: 2, in: text) == 3)
    #expect(ScalarOffsets.scalars(beforeUTF16: 3, in: text) == 2)
    #expect(ScalarOffsets.utf16(beforeScalars: 4, in: text) == 5)
    #expect(ScalarOffsets.scalars(beforeUTF16: text.utf16.count, in: text) == 5)
    #expect(ScalarOffsets.utf16(beforeScalars: 99, in: text) == text.utf16.count)
  }

  @Test("picking an answer asks the core, shows its draft and puts the keyboard in the box")
  func pickingAnAnswer() {
    let (box, recorder) = openBox()
    var focused = false
    box.onFocus = { focused = true }
    let revision = box.revision
    #expect(!box.sendable)

    box.pick(question: 44, answer: 1)

    #expect(recorder.picks.map(\.question) == [44])
    #expect(recorder.picks.map(\.answer) == [1])
    #expect(box.picked?.question == 44)
    #expect(box.picked?.answer == "answer 1")
    #expect(box.revision == revision + 1, "the field shows the core's answer")
    #expect(focused)
    #expect(box.sendable, "an answer picked with nothing written is a whole reply")

    box.unpick()

    #expect(recorder.picks.last?.question == 44)
    #expect(recorder.picks.last?.answer == nil, "taking it back names no answer")
    #expect(box.picked == nil)
    #expect(!box.sendable)
  }

  @Test("a pick crosses the seam naming the group, the question and the answer", .ownsTheSeam)
  func aPickCrossesTheSeam() {
    let core = seam(RecordingDispatcher())
    let review = ConversationGroup(daemon: "local", group: "review")

    _ = Core.pickConversationAnswer(review, question: 44, answer: 2)
    _ = Core.pickConversationAnswer(review, question: 44, answer: nil)

    // By payload: a refusal writes a log record, which crosses the same seam.
    let picks = core.requests.compactMap { request -> Zeno_PickConversationAnswer? in
      guard case .pickConversationAnswer(let pick) = request.payload else { return nil }
      return pick
    }
    #expect(picks.count == 2)
    #expect(picks.allSatisfy { $0.daemonID == "local" && $0.group == "review" })
    #expect(picks.allSatisfy { $0.question == 44 })
    #expect(picks.first?.hasAnswer == true && picks.first?.answer == 2)
    #expect(picks.last?.hasAnswer == false, "taking the pick back names no answer")
  }

  @Test("Tab reaches the newest question the human may answer, and is text with none")
  func tabReachesTheNewestQuestion() {
    let host = ConversationHost(requests: ConversationRecorder().requests)
    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "review"
    var plain = Zeno_ConversationRow()
    plain.message.seq = 45
    changed.rows = [
      question(40), question(42), question(43, answeredBy: "otter"),
      question(44, answerable: false), plain,
    ]
    host.thread.apply(changed)

    #expect(host.box.tabToAnswers())
    #expect(
      host.thread.answerFocus == AnswerFocus(question: 42, index: 0),
      "answered, unanswerable and plain rows are skipped")

    changed.rows = [question(43, answeredBy: "otter")]
    host.thread.apply(changed)
    host.thread.answerFocus = nil
    #expect(!host.box.tabToAnswers(), "Tab is text with no question to answer")
    #expect(host.thread.answerFocus == nil)
  }

  @Test("Tab leaves a reply already begun with whoever it is for")
  func tabKeepsTheRecipient() {
    let host = ConversationHost(requests: ConversationRecorder().requests)
    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "review"
    func show(_ rows: [Zeno_ConversationRow]) {
      changed.rows = rows
      host.thread.apply(changed)
      host.thread.answerFocus = nil
    }
    func write(_ text: String, to recipients: [String]) {
      var box = Zeno_MessageBoxChanged()
      box.daemonID = "local"
      box.group = "review"
      box.draft.text = text
      box.draft.to = recipients.map { name in
        .with {
          $0.name = name
          $0.shown = name
        }
      }
      host.box.apply(box)
    }
    var plain = Zeno_ConversationRow()
    plain.message.seq = 40
    plain.message.author = "alpha"
    plain.message.authorName = "pane-of-alpha"

    show([plain, question(41, from: "beta")])
    write("Onto main", to: ["pane-of-alpha"])
    #expect(host.box.tabToAnswers(), "Tab is not typed into the reply either")
    #expect(host.thread.answerFocus == nil, "beta's question would take alpha's reply")
    #expect(host.thread.questionTabReaches(from: host.box.draft) == nil)

    write("Onto main", to: [])
    #expect(host.box.tabToAnswers())
    #expect(host.thread.answerFocus == nil, "a message to nobody in particular is not beta's")

    write(" \n", to: ["pane-of-alpha"])
    #expect(host.box.tabToAnswers())
    #expect(host.thread.answerFocus == AnswerFocus(question: 41, index: 0), "nothing is written")

    show([question(39, from: "alpha"), question(41, from: "beta")])
    write("Onto main", to: ["pane-of-alpha"])
    #expect(host.box.tabToAnswers())
    #expect(host.thread.answerFocus == AnswerFocus(question: 39, index: 0))
    #expect(host.thread.questionTabReaches(from: host.box.draft)?.author == "alpha")

    show([plain])
    #expect(!host.box.tabToAnswers(), "with no question waiting, Tab is text")
  }

  @Test("the send chord on an answer's button sends the box; in the field the field takes it")
  func theSendChordOffTheField() {
    let leave = Core.Binding(
      action: "close_conversation", key: "Escape", modifiers: [], inTextField: true)
    let send = Core.Binding(
      action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
    #expect(
      ConversationKeys.meaning(
        key: "\r", modifiers: .command, leave: leave, composing: false, send: send,
        inField: false) == .send)
    #expect(
      ConversationKeys.meaning(
        key: "\r", modifiers: .command, leave: leave, composing: false, send: send,
        inField: true) == .pass)
    #expect(
      ConversationKeys.meaning(
        key: "\u{1B}", modifiers: [], leave: leave, composing: false, send: send,
        inField: false) == .leave)
  }

  @Test("Send gives the core the field's words first, if it has not heard them")
  func sendCatchesTheCoreUp() {
    let (box, recorder) = openBox(text: "on i")
    box.fieldContents = { ("on it", 5) }

    box.send()

    #expect(recorder.edits.last?.text == "on it")
    #expect(recorder.sent.last == "post review")
    #expect(recorder.edits.count == 1)

    box.send()
    #expect(recorder.edits.count == 1, "a core that has the words is not told them again")
  }

  @Test("nothing is picked while a post is on its way")
  func noPickWhilePending() {
    let (box, recorder) = openBox(sent: .pending)
    box.pick(question: 44, answer: 0)
    #expect(recorder.picks.isEmpty)
  }

  @Test("moving the cursor asks the core what it completes now")
  func aMovedCursorIsSent() {
    let (box, recorder) = openBox(text: "@ot hi @he")
    var answered = Zeno_MessageBoxDraft()
    answered.text = "@ot hi @he"
    answered.cursor = 3
    answered.completions = [recipient("otter")]
    recorder.answer = { _ in answered }

    let answer = box.moved(text: "@ot hi @he", cursor: 3)

    #expect(recorder.edits.map(\.cursor) == [3])
    #expect(answer?.cursor == 3)
    #expect(box.draft.completions.map(\.name) == ["otter"], "the stale completions are gone")
    #expect(box.moved(text: "@ot hi @he", cursor: 3) == nil, "the core has that cursor already")
    #expect(box.moved(text: "@ot hi @her", cursor: 11) == nil, "an edit is sent as an edit")
    #expect(recorder.edits.count == 1)
  }

  @Test("the field tells the box of a cursor moved, and not of one it set itself")
  func theFieldSendsAMovedCursor() {
    let (box, recorder) = openBox(text: "@ot hi")
    let coordinator = MessageBoxField.Coordinator(box: box)
    let field = MessageBoxTextView(frame: .zero)
    field.box = box
    field.delegate = coordinator
    field.take(box.draft)
    #expect(recorder.edits.isEmpty, "showing the core's draft is not a move")

    field.setSelectedRange(NSRange(location: 3, length: 0))

    #expect(recorder.edits.map(\.cursor) == [3])
    withExtendedLifetime(coordinator) {}
  }

  @Test("the message box undoes what was typed, and forgets it when the core rewrites the text")
  func undoForgetsWhatTheCoreRewrote() {
    let field = MessageBoxTextView(frame: .zero)
    field.allowsUndo = true
    let editing = EditMenu.editedText
    defer { EditMenu.editedText = editing }
    EditMenu.editedText = { field }
    field.insertText("hi", replacementRange: NSRange(location: 0, length: 0))
    field.breakUndoCoalescing()
    #expect(field.undoManager?.canUndo == true)
    #expect(TextUndo.shared.validateMenuItem(undoItem()))

    var rewritten = Zeno_MessageBoxDraft()
    rewritten.text = "hi there"
    rewritten.cursor = 8
    field.take(rewritten)

    #expect(field.undoManager?.canUndo == false, "Undo would replay against the old text")
    #expect(!TextUndo.shared.validateMenuItem(undoItem()))
    #expect(field.string == "hi there")
  }

  @Test("Undo in the message box tells the core, as typing does")
  func undoTellsTheCore() {
    let (box, recorder) = openBox()
    let coordinator = MessageBoxField.Coordinator(box: box)
    let field = MessageBoxTextView(frame: .zero)
    field.allowsUndo = true
    field.box = box
    field.delegate = coordinator
    let editing = EditMenu.editedText
    defer { EditMenu.editedText = editing }
    EditMenu.editedText = { field }
    field.insertText("yes", replacementRange: NSRange(location: 0, length: 0))
    field.breakUndoCoalescing()
    #expect(recorder.edits.last?.text == "yes")
    let typed = recorder.edits.count

    TextUndo.shared.undo(nil)

    #expect(field.string == "")
    #expect(recorder.edits.last?.text == "", "the core still holds the undone words")
    #expect(recorder.edits.count == typed + 1, "the undo was told once")

    TextUndo.shared.redo(nil)

    #expect(field.string == "yes")
    #expect(recorder.edits.last?.text == "yes")
    withExtendedLifetime(coordinator) {}
  }

  @Test("why the conversation shows no more is drawn in the core's words, whichever it is")
  func aFailureIsDrawnAsTheCoreSaysIt() {
    var shown = Zeno_ConversationChanged()
    #expect(ConversationHeader.failure(shown) == nil)
    for failed in [
      "The group's messages could not be fetched: the daemon went away. Zeno keeps asking.",
      "g was deleted or you left it, so nothing more arrives here.",
    ] {
      shown.failed = failed
      #expect(ConversationHeader.failure(shown) == failed)
    }
  }

  @Test("a group shown again after leaving opens afresh, on its unread line")
  func aGroupShownAgainOpensAfresh() {
    let thread = ConversationThread()
    var review = Zeno_ConversationChanged()
    review.daemonID = "local"
    review.group = "review"
    thread.apply(review)
    let first = thread.opening
    thread.apply(review)
    #expect(thread.opening == first, "a new row in the same showing is not a new opening")

    thread.apply(Zeno_ConversationChanged())
    thread.apply(review)

    #expect(thread.opening == first + 1)
  }

  @Test("a thread opens on its unread line, and its rows arriving with the opening keep it there")
  func aThreadOpensOnItsUnreadLine() {
    let rows = ["d:1", "m:3", "unread", "m:4"]
    let opened = ThreadScroll.next(
      opening: 2, scrolledFor: 1, before: [], after: rows, keeping: nil, atEnd: true)
    #expect(opened == .open("unread"))
    let toldAgain = ThreadScroll.next(
      opening: 2, scrolledFor: 2, before: [], after: rows, keeping: nil, atEnd: true)
    #expect(toldAgain == nil, "the same opening told a second time stays on the unread line")
    let arrived = ThreadScroll.next(
      opening: 2, scrolledFor: 2, before: rows, after: rows + ["m:5"], keeping: nil, atEnd: true)
    #expect(arrived == .follow("m:5"), "a new message with the end on screen is followed")
    let away = ThreadScroll.next(
      opening: 2, scrolledFor: 2, before: rows, after: rows + ["m:5"], keeping: nil, atEnd: false)
    #expect(away == nil, "and not when the reader has scrolled away from the end")
  }

  @Test("a thread that was only out of sight goes back to where it was read")
  func aThreadGoesBackToWhereItWasRead() {
    func opened(_ rows: [String], returning: String?) -> ThreadScroll? {
      ThreadScroll.next(
        opening: 2, scrolledFor: 1, before: [], after: rows, keeping: nil, returning: returning,
        atEnd: false)
    }
    #expect(opened(["m:3", "unread", "m:4"], returning: "m:3") == .back("m:3"))
    #expect(opened(["unread", "m:4"], returning: "m:3") == .open("unread"), "its row is gone")
    #expect(opened(["m:3", "m:4"], returning: nil) == .open(ThreadScroll.end))
  }

  @Test("your own message is scrolled to from anywhere in the thread, and nobody else's is")
  func yourOwnMessageComesIntoView() {
    let rows = ["d:1", "unread", "m:3", "m:4"]
    func next(_ after: [String], yours: Set<String>, keeping: String? = nil) -> ThreadScroll? {
      ThreadScroll.next(
        opening: 2, scrolledFor: 2, before: rows, after: after, yours: yours, keeping: keeping,
        atEnd: false)
    }
    #expect(next(rows + ["m:5"], yours: ["m:5"]) == .yours)
    #expect(
      next(rows + ["m:5", "m:6"], yours: ["m:5"]) == .yours, "an answer came with it")
    #expect(next(rows + ["m:5"], yours: ["m:3"]) == nil, "one of yours was there before")
    #expect(
      next(["m:1", "m:2"] + rows + ["m:5"], yours: ["m:1"]) == nil,
      "one of yours in an earlier page is not a new message")
    #expect(
      next(["m:1", "m:2"] + rows + ["m:5"], yours: ["m:5"], keeping: "d:1") == .yours,
      "sent while an earlier page was on its way, and arriving with it")
    #expect(
      next(["m:1", "m:2"] + rows, yours: [], keeping: ThreadScroll.end) == .keep(ThreadScroll.end),
      "the page landing after a message of yours leaves the thread at its end")
  }

  @Test("a thread says which messages were on screen, and points at the first that was not")
  func aThreadSaysWhatWasOnScreen() async throws {
    let recorder = ConversationRecorder()
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"), requests: recorder.requests)
    pane.frame = NSRect(x: 0, y: 0, width: 800, height: 600)
    let window = NSWindow(
      contentRect: pane.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = pane
    let thread = pane.host.thread
    func tell(_ rows: [Zeno_ConversationRow]) {
      var changed = Zeno_ConversationChanged()
      changed.daemonID = "local"
      changed.group = "g"
      changed.rows = rows
      thread.apply(changed)
    }

    var unread = Zeno_ConversationRow()
    unread.unread = true
    var rows = (1...4).map { tallRow(UInt64($0)) } + [unread] + (5...12).map { tallRow(UInt64($0)) }
    tell(rows)
    await until("the thread to open on its unread line") {
      pane.layoutSubtreeIfNeeded()
      return recorder.seen.last.map { $0.through >= 5 } ?? false
    }
    try await Task.sleep(for: .milliseconds(300))
    let opened = try #require(recorder.seen.last)
    #expect(opened.through < 8, "messages below the window were reported: \(opened)")
    #expect(!opened.atEnd)
    #expect(thread.firstUnseen == opened.through + 1)

    rows.append(tallRow(13))
    tell(rows)
    try await Task.sleep(for: .milliseconds(300))
    #expect(recorder.seen.last?.through == opened.through, "one arrived out of sight")

    rows.append(tallRow(14, byYou: true))
    tell(rows)
    await until("a sent message to bring the end on screen") {
      pane.layoutSubtreeIfNeeded()
      return recorder.seen.last == .init(through: 14, atEnd: true)
    }
    #expect(thread.firstUnseen == nil)

    rows.append(tallRow(15, lines: 60))
    tell(rows)
    await until("the start of a message taller than the window to come on screen") {
      pane.layoutSubtreeIfNeeded()
      return recorder.seen.last == .init(through: 15, atEnd: false)
    }
    rows.append(tallRow(16))
    tell(rows)
    try await Task.sleep(for: .milliseconds(300))
    #expect(recorder.seen.last == .init(through: 15, atEnd: false))
    #expect(thread.firstUnseen == 16)

    thread.showFirstUnseen()
    await until("New messages below to bring the message on screen") {
      pane.layoutSubtreeIfNeeded()
      return recorder.seen.last?.through == 16
    }
  }

  @Test(
    "a reply sent above several long unread messages brings the end on screen",
    arguments: [(messages: 5, lines: 200), (8, 90), (20, 200)])
  func aReplyAboveLongMessagesReachesTheEnd(messages: Int, lines: Int) async throws {
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"),
      requests: ConversationRecorder().requests)
    pane.frame = NSRect(x: 0, y: 0, width: 900, height: 600)
    let window = NSWindow(
      contentRect: pane.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = pane
    let thread = pane.host.thread
    func tell(_ rows: [Zeno_ConversationRow]) {
      var changed = Zeno_ConversationChanged()
      changed.daemonID = "local"
      changed.group = "g"
      changed.rows = rows
      thread.apply(changed)
    }

    var unread = Zeno_ConversationRow()
    unread.unread = true
    let reply = UInt64(messages + 2)
    // Uneven heights, which SwiftUI cannot guess from the rows it has drawn.
    var rows =
      [tallRow(1), unread]
      + (2..<reply).map { tallRow($0, lines: lines + Int($0 % 3) * 17) }
    tell(rows)
    await until("the thread to open on its unread line") {
      pane.layoutSubtreeIfNeeded()
      return thread.seenThrough >= 2
    }
    #expect(!thread.atEnd)

    rows.append(tallRow(reply, byYou: true))
    tell(rows)
    await until("the reply to bring the end on screen") {
      pane.layoutSubtreeIfNeeded()
      return thread.atEnd && thread.seenThrough == reply
    }
  }

  @Test("a thread says where each message on screen is, and forgets one scrolled away")
  func aThreadPlacesTheMessagesOnScreen() async throws {
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"),
      requests: ConversationRecorder().requests)
    // Away from the window's corner, as a pane beside others is.
    pane.frame = NSRect(x: 900, y: 100, width: 800, height: 600)
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 1700, height: 900), styleMask: [.titled],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView?.addSubview(pane)
    let thread = pane.host.thread
    var moves = 0
    thread.onMessagesMoved = { moves += 1 }
    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "g"
    changed.rows = (1...20).map { tallRow(UInt64($0)) }
    thread.apply(changed)
    await until("the thread to open at its end") {
      pane.layoutSubtreeIfNeeded()
      return thread.atEnd && thread.messageRects[20] != nil
    }
    let hosting = try #require(pane.host.hosting)
    let last = try #require(thread.messageRects[20])
    #expect(hosting.bounds.contains(last))
    #expect(last.height > 0)
    #expect(thread.messageRects[1] == nil)
    #expect(moves > 0)

    thread.bringing = 1
    await until("the first message to be brought on screen") {
      pane.layoutSubtreeIfNeeded()
      return thread.messageRects[1] != nil && thread.messageRects[20] == nil
    }
  }

  @Test("a message is where it is drawn in a pane the title bar reaches over")
  func aMessageUnderTheTitleBar() async throws {
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"),
      requests: ConversationRecorder().requests)
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 700),
      styleMask: [.titled, .fullSizeContentView], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    pane.frame = NSRect(x: 0, y: 0, width: 800, height: 600)
    window.contentView?.addSubview(pane)
    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "g"
    changed.rows = [tallRow(1, lines: 1)]
    pane.host.thread.apply(changed)
    await until("the message to be drawn") {
      pane.layoutSubtreeIfNeeded()
      return pane.host.rect(ofMessage: 1) != nil
    }
    let below = try #require(pane.host.rect(ofMessage: 1))
    let hosting = try #require(pane.host.hosting)
    #expect(hosting.safeAreaInsets.top == 0)

    pane.setFrameOrigin(NSPoint(x: 0, y: 100))
    pane.layoutSubtreeIfNeeded()
    let coveredPt = hosting.safeAreaInsets.top
    #expect(coveredPt > 0)
    #expect(pane.host.rect(ofMessage: 1) == below.offsetBy(dx: 0, dy: coveredPt))
  }

  @Test("a conversation left and shown again opens on its unread line, or at its end")
  func aConversationShownAgainOpensAfresh() async throws {
    let recorder = ConversationRecorder()
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"), requests: recorder.requests)
    pane.frame = NSRect(x: 0, y: 0, width: 800, height: 600)
    let window = NSWindow(
      contentRect: pane.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = pane
    let thread = pane.host.thread
    func tell(_ rows: [Zeno_ConversationRow], loading: Bool = false) {
      var changed = Zeno_ConversationChanged()
      changed.daemonID = "local"
      changed.group = "g"
      changed.rows = rows
      changed.loading = loading
      thread.apply(changed)
    }
    func untilAtEnd(_ what: String) async {
      await until(what) {
        pane.layoutSubtreeIfNeeded()
        return thread.atEnd && !thread.shown.rows.isEmpty
      }
    }
    /// The core lets go of the log of a conversation nobody is shown, and fetches it again.
    func leaveAndReturn() async throws {
      tell([], loading: true)
      pane.layoutSubtreeIfNeeded()
      try await Task.sleep(for: .milliseconds(100))
    }

    var rows = (1...12).map { tallRow(UInt64($0)) }
    tell(rows)
    await untilAtEnd("the thread to open at its end")

    try await leaveAndReturn()
    tell(rows)
    await untilAtEnd("the thread to open at its end again")

    try await leaveAndReturn()
    var unread = Zeno_ConversationRow()
    unread.unread = true
    rows += [unread] + (13...20).map { tallRow(UInt64($0)) }
    tell(rows)
    await until("the thread to open on its unread line") {
      pane.layoutSubtreeIfNeeded()
      return thread.seenThrough >= 13
    }
    #expect(thread.seenThrough < 16)
    #expect(!thread.atEnd)

    rows.append(tallRow(21, byYou: true))
    tell(rows)
    await untilAtEnd("a sent message to bring the end on screen")
    #expect(thread.seenThrough == 21)
  }

  /// The thread's scroll view, once its rows are taller than the window.
  private func scroller(in view: NSView) -> NSScrollView? {
    if let found = view as? NSScrollView,
      found.documentView.map({ $0.frame.height > 600 }) == true
    {
      return found
    }
    return view.subviews.lazy.compactMap(scroller).first
  }

  /// Where a thread's scroll view is, beside what the thread says of it.
  private func standing(_ scrolled: NSScrollView, _ thread: ConversationThread) -> String {
    let clip = scrolled.contentView.bounds
    let documentPt = scrolled.documentView?.frame.height ?? 0
    return "shows \(clip.minY) to \(clip.maxY) pt of \(documentPt) pt, atEnd \(thread.atEnd)"
  }

  /// Scrolls as somebody's hand does, `pt` toward the start or, below zero, the end. SwiftUI takes a
  /// clip view that moves for somebody scrolling only between AppKit's live scroll notifications,
  /// and otherwise goes back to where it last scrolled itself. Sent a wheel event instead, the
  /// conversation did not scroll while the display was asleep.
  private func scrollByHand(_ scrolled: NSScrollView, by pt: CGFloat) async throws {
    let stepPt: CGFloat = 100
    let clip = scrolled.contentView
    func tell(_ name: Notification.Name) {
      NotificationCenter.default.post(name: name, object: scrolled)
    }
    tell(NSScrollView.willStartLiveScrollNotification)
    for _ in 0..<Int(abs(pt) / stepPt) {
      var moved = clip.bounds
      moved.origin.y -= pt < 0 ? -stepPt : stepPt
      clip.scroll(to: clip.constrainBoundsRect(moved).origin)
      scrolled.reflectScrolledClipView(clip)
      tell(NSScrollView.didLiveScrollNotification)
      scrolled.layoutSubtreeIfNeeded()
      try await Task.sleep(for: .milliseconds(5))
    }
    tell(NSScrollView.didEndLiveScrollNotification)
  }

  @Test(
    "a conversation scrolled up and down again is at its end",
    arguments: [[8, 90, 8], Array(repeating: 8, count: 12)])
  func scrollingBackDownReachesTheEnd(lines: [Int]) async throws {
    let recorder = ConversationRecorder()
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"), requests: recorder.requests)
    pane.frame = NSRect(x: 0, y: 0, width: 800, height: 600)
    let window = NSWindow(
      contentRect: pane.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = pane
    let thread = pane.host.thread
    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "g"
    changed.rows = lines.enumerated().map { tallRow(UInt64($0 + 1), lines: $1) }
    thread.apply(changed)
    await until("the thread to open at its end") {
      pane.layoutSubtreeIfNeeded()
      return thread.atEnd
    }

    let scrolled = try #require(scroller(in: pane))
    try await scrollByHand(scrolled, by: 900)
    await until("the thread to notice it is not at its end") {
      pane.layoutSubtreeIfNeeded()
      return !thread.atEnd
    }
    try await scrollByHand(scrolled, by: -5000)
    await until(
      "the thread to notice it is at its end again", state: standing(scrolled, thread)
    ) {
      pane.layoutSubtreeIfNeeded()
      return thread.atEnd
    }

    changed.rows.append(tallRow(UInt64(lines.count + 1)))
    thread.apply(changed)
    await until("a new message to be followed") {
      pane.layoutSubtreeIfNeeded()
      return thread.seenThrough == UInt64(lines.count + 1) && thread.atEnd
    }
  }

  @Test(
    "a conversation scrolled away from its end comes back where it was left",
    arguments: [[8, 90, 8], Array(repeating: 8, count: 12)])
  func aConversationComesBackWhereItWasLeft(lines: [Int]) async throws {
    let recorder = ConversationRecorder()
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"), requests: recorder.requests)
    pane.frame = NSRect(x: 0, y: 0, width: 800, height: 600)
    let window = NSWindow(
      contentRect: pane.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = pane
    let thread = pane.host.thread
    func tell(_ rows: [Zeno_ConversationRow], loading: Bool = false) {
      var changed = Zeno_ConversationChanged()
      changed.daemonID = "local"
      changed.group = "g"
      changed.rows = rows
      changed.loading = loading
      thread.apply(changed)
    }
    // A message several screens long, whose row alone does not say where it was read, or many
    // short ones.
    let rows = lines.enumerated().map { tallRow(UInt64($0 + 1), lines: $1) }
    tell(rows)
    await until("the thread to open at its end") {
      pane.layoutSubtreeIfNeeded()
      return thread.atEnd
    }
    try await scrollByHand(#require(scroller(in: pane)), by: 900)
    await until("the thread to notice it is not at its end") {
      pane.layoutSubtreeIfNeeded()
      return !thread.atEnd
    }
    try await Task.sleep(for: .milliseconds(100))
    let left = try #require(thread.place)

    tell([], loading: true)
    pane.layoutSubtreeIfNeeded()
    try await Task.sleep(for: .milliseconds(100))
    #expect(thread.place == nil, "its rows are still there")
    tell(rows)

    // Not the scroll offset, which counts the guessed heights of rows above that are not drawn.
    await until("the thread to come back to \(left)") {
      pane.layoutSubtreeIfNeeded()
      return thread.isAt(left)
    }
    #expect(!thread.atEnd)
  }

  /// The core works out the unread line afresh each time a conversation comes on screen.
  @Test(
    "a conversation left where it opened, on its unread line, comes back there without the line")
  func aConversationComesBackToWhereItsUnreadLineWas() async throws {
    let recorder = ConversationRecorder()
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "g"), requests: recorder.requests)
    pane.frame = NSRect(x: 0, y: 0, width: 800, height: 600)
    let window = NSWindow(
      contentRect: pane.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = pane
    let thread = pane.host.thread
    func tell(_ rows: [Zeno_ConversationRow], loading: Bool = false) {
      var changed = Zeno_ConversationChanged()
      changed.daemonID = "local"
      changed.group = "g"
      changed.rows = rows
      changed.loading = loading
      thread.apply(changed)
    }
    var unread = Zeno_ConversationRow()
    unread.unread = true
    let read = (1...4).map { tallRow(UInt64($0)) }
    let new = (5...12).map { tallRow(UInt64($0)) }
    tell(read + [unread] + new)
    await until("the thread to open on its unread line") {
      pane.layoutSubtreeIfNeeded()
      return thread.place?.row == "m:5"
    }
    try await Task.sleep(for: .milliseconds(100))
    let left = try #require(thread.place)

    tell([], loading: true)
    pane.layoutSubtreeIfNeeded()
    try await Task.sleep(for: .milliseconds(100))
    #expect(thread.place == nil, "its rows are still there")
    tell(read + new)

    await until("the thread to come back to \(left)") {
      pane.layoutSubtreeIfNeeded()
      return thread.isAt(left)
    }
    #expect(!thread.atEnd)
  }

  @Test("the window's view says which conversation it shows")
  func theViewNamesTheConversation() {
    var changed = Zeno_ViewChanged()
    #expect(WindowContents(changed).conversation == nil)
    changed.conversationDaemonID = "local"
    changed.conversationGroup = "review"
    #expect(
      WindowContents(changed).conversation == ConversationGroup(daemon: "local", group: "review"))
  }

  @Test("a conversation pane has pane actions and no terminal actions")
  func aConversationHasPaneActions() {
    let close = #selector(ZenoWindow.closePane(_:))
    let split = #selector(ZenoWindow.splitRight(_:))
    let leave = #selector(ZenoWindow.closeConversation(_:))
    let find = #selector(ZenoWindow.find(_:))
    #expect(ZenoWindow.isAvailable(close, conversationFocused: true))
    #expect(ZenoWindow.isAvailable(split, conversationFocused: true))
    #expect(!ZenoWindow.isAvailable(find, conversationFocused: true))
    #expect(!ZenoWindow.isAvailable(leave))
    #expect(ZenoWindow.isAvailable(leave, conversationFocused: true))
  }

  @Test("two rows the core sent alike are still told apart")
  func rowsAreIdentifiedOnce() {
    var changes = Zeno_ConversationRow()
    changes.changes.atMs = 5
    var message = Zeno_ConversationRow()
    message.message.seq = 3
    let ids = identified([changes, message, changes]).map(\.id)
    #expect(ids == ["c:5", "m:3", "c:5#1"])
  }

  @Test("the menu leaves Escape to a pane", .ownsTheSeam)
  func theMenuLeavesEscapeToAPane() throws {
    let app = NSApplication.shared
    let (before, help) = (app.mainMenu, app.helpMenu)
    defer { (app.mainMenu, app.helpMenu) = (before, help) }
    AppMenu.install(
      target: NSObject(),
      bindings: [
        Core.Binding(
          action: "close_conversation", key: "Escape", modifiers: [], inTextField: true)
      ])
    let escape = NSEvent.keyEvent(
      with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
      context: nil, characters: "\u{1B}", charactersIgnoringModifiers: "\u{1B}",
      isARepeat: false, keyCode: 0x35)
    #expect(app.mainMenu?.performKeyEquivalent(with: try #require(escape)) == false)
  }
}
