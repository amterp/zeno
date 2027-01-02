import AppKit
import SwiftUI

// A group's conversation, drawn inside a pane. The core sends the header and the thread's rows
// (`ConversationChanged`), the members column (`ConversationMembersChanged`), and the message
// box's draft and where a post from it stands (`MessageBoxChanged`). This file draws their last
// word and says what the person did. Each event has a model of its own, so that typing in the
// box or an agent changing state never redraws the thread.
//
// Hosted in the AppKit window on the terms `FindBar.swift` sets out: the keyboard goes into the
// message box through AppKit rather than `@FocusState`.

/// A group as a window names the conversation it shows: the daemon keeping it here, and its name
/// there.
public struct ConversationGroup: Equatable, Hashable, Sendable {
  public let daemon: String
  public let group: String

  public init(daemon: String, group: String) {
    self.daemon = daemon
    self.group = group
  }

  init(_ target: Zeno_ConversationTarget) {
    self.init(daemon: target.daemon, group: target.group)
  }
}

/// The message box as the person left it, for the core to take in.
struct DraftEdit: Equatable {
  var text: String
  /// Where the cursor is, in Unicode scalar values.
  var cursor: Int
  var to: [String]
  var againstDelivery: Bool
  var unaddress = false
  /// The member to complete the @name at the cursor to, by participant name.
  var complete = ""
}

/// What a conversation asks of the core, as functions so a test can see them without one.
struct ConversationRequests {
  var leave: @MainActor () -> Void
  var openFold: @MainActor (ConversationGroup, UInt64) -> Void
  var showWhole: @MainActor (ConversationGroup, UInt64) -> Void
  var saveDraft: @MainActor (ConversationGroup, DraftEdit) -> Zeno_MessageBoxDraft?
  /// Picks question #seq's answer by its place, or takes the pick back with nil.
  var pick: @MainActor (ConversationGroup, UInt64, UInt32?) -> Zeno_MessageBoxDraft?
  var post:
    @MainActor (ConversationGroup, _ then: @escaping @MainActor @Sendable () -> Void) -> Void
  var loadEarlier: @MainActor (ConversationGroup) -> Void
  /// Says the newest message whose start has been on screen, and whether the thread's end is now.
  var seen: @MainActor (ConversationGroup, _ through: UInt64, _ atEnd: Bool) -> Void
  var pause: @MainActor (ConversationGroup, Bool) -> Void
  var focus: @MainActor (PaneKey) -> Void

  /// Through the core, each naming the window `window` says, which need not be the one in front.
  static func core(
    window: @escaping @MainActor () -> String, pane: PaneKey? = nil
  ) -> ConversationRequests {
    ConversationRequests(
      leave: {
        guard let pane else { return }
        Core.speaking(for: window()) { Core.closeConversation(pane: pane) }
      },
      openFold: { group, first in
        Core.speaking(for: window()) { Core.openFold(group, first: first) }
      },
      showWhole: { group, seq in
        Core.speaking(for: window()) { Core.showWholeMessage(group, seq: seq) }
      },
      saveDraft: { group, edit in Core.speaking(for: window()) { Core.saveDraft(group, edit) } },
      pick: { group, question, answer in
        Core.speaking(for: window()) {
          Core.pickConversationAnswer(group, question: question, answer: answer)
        }
      },
      post: { group, then in Core.postFromConversation(group, window: window(), then: then) },
      loadEarlier: { group in Core.speaking(for: window()) { Core.loadEarlier(group) } },
      seen: { group, through, atEnd in
        Core.speaking(for: window()) {
          Core.conversationSeen(group, through: through, atEnd: atEnd)
        }
      },
      pause: { group, paused in
        Core.speaking(for: window()) { Core.pauseGroup(group, paused: paused) }
      },
      focus: { pane in
        Core.speaking(for: window()) { Core.focus(daemonID: pane.daemon, paneID: pane.pane) }
      })
  }
}

/// The header and the thread, as the core last sent them.
@MainActor
final class ConversationThread: ObservableObject {
  @Published private(set) var shown = Zeno_ConversationChanged()
  /// An answer asked to take the keyboard, for the thread to give it to; the thread clears it.
  @Published var answerFocus: AnswerFocus?
  /// A message asked to be brought on screen, for the thread to scroll to; the thread clears it.
  @Published var bringing: UInt64?

  var group: ConversationGroup? {
    shown.group.isEmpty ? nil : ConversationGroup(daemon: shown.daemonID, group: shown.group)
  }

  /// The questions the human may answer now, newest first.
  private var openQuestions: [Zeno_ConversationMessage] {
    shown.rows.reversed().compactMap { row in
      guard case .message(let message) = row.kind, message.answerable, message.answeredBy.isEmpty,
        !message.answers.isEmpty
      else { return nil }
      return message
    }
  }

  var hasOpenQuestion: Bool { !openQuestions.isEmpty }

  /// The question whose answers Tab from the message box reaches; the others take a click.
  /// Picking an answer addresses the box to whoever asked, so once something is written, only a
  /// question from somebody it is already addressed to.
  func questionTabReaches(from draft: Zeno_MessageBoxDraft) -> Zeno_ConversationMessage? {
    guard !draft.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
      return openQuestions.first
    }
    let recipients = Set(draft.to.map(\.name))
    return openQuestions.first { recipients.contains($0.authorName) }
  }

  /// Counts the times a group came on screen, so the thread opens each one on its unread line:
  /// the hosted view, and what it remembers, outlives leaving the conversation.
  private(set) var opening = 0

  /// Where somebody is reading: the first message in the thread's visible part, and which point of
  /// its row is level with the same point of the visible part, as `scrollTo` takes it. Other rows,
  /// such as the unread line, can be gone or elsewhere once the thread loads again.
  struct Place: Equatable, Sendable {
    let row: String
    let anchorY: CGFloat
  }

  /// The messages in the thread's visible part, and how far below each one's top that part starts,
  /// less than zero for one that starts lower.
  private var visible: [String: (topPt: CGFloat, anchorY: CGFloat)] = [:]
  var place: Place? {
    visible.max { $0.value.topPt < $1.value.topPt }
      .map { Place(row: $0.key, anchorY: $0.value.anchorY) }
  }

  /// Whether the thread is scrolled to `place`. Its message need not be the first one now, as when
  /// a row above it has gone.
  func isAt(_ place: Place) -> Bool {
    visible[place.row].map { abs($0.anchorY - place.anchorY) < 0.002 } ?? false
  }

  func showing(_ row: String, topPt: CGFloat, anchorY: CGFloat) {
    visible[row] = (topPt, anchorY)
  }

  func notShowing(_ row: String) { visible[row] = nil }

  /// Where a thread that loads again goes back to; nil for one left at its end, and for a group
  /// opened.
  private(set) var returning: Place?

  /// The newest message whose start has been on screen, which outlives leaving the conversation.
  @Published private(set) var seenThrough: UInt64 = 0
  /// Whether the end of the thread is on screen.
  @Published private(set) var atEnd = false
  private var endIsDrawn = false
  /// What SwiftUI last reported, which it repeats only once it changes: an end that goes and comes
  /// back is not reported again.
  private var endOnScreen = false
  /// Counts what the core has sent, for the thread's end to say where it is again after each: the
  /// core forgets that when the conversation comes back on screen.
  private(set) var applied = 0
  var onSeen: ((ConversationGroup, _ through: UInt64, _ atEnd: Bool) -> Void)?
  /// The part of each message on screen, by its number, in `ConversationView.coordinates`.
  private(set) var messageRects: [UInt64: CGRect] = [:]
  var onMessagesMoved: (() -> Void)?
  private var telling = false

  func apply(_ changed: Zeno_ConversationChanged) {
    let before = group
    // The core lets go of a log no window shows, so one coming back on screen loads again.
    let loadsAgain = changed.loading && !shown.rows.isEmpty
    if loadsAgain { returning = atEnd ? nil : place }
    applied += 1
    shown = changed
    if group != before { returning = nil }
    if let group, group != before || loadsAgain { opening += 1 }
  }

  func place(message seq: UInt64, at rect: CGRect?) {
    guard messageRects[seq] != rect else { return }
    messageRects[seq] = rect
    onMessagesMoved?()
  }

  func startSeen(of seq: UInt64) {
    guard seq > seenThrough else { return }
    seenThrough = seq
    tellSoon()
  }

  func endMoved(onScreen: Bool) {
    endOnScreen = onScreen
    endChanged()
  }

  func endDrawn(_ drawn: Bool) {
    endIsDrawn = drawn
    endChanged()
  }

  private func endChanged() {
    let seen = endIsDrawn && endOnScreen
    if atEnd != seen { atEnd = seen }
    tellSoon()
  }

  /// The first message from somebody else that has not been on screen, while the end is not.
  var firstUnseen: UInt64? {
    guard !atEnd, seenThrough > 0 else { return nil }
    for row in shown.rows {
      if case .message(let message) = row.kind, message.seq > seenThrough, !message.byYou {
        return message.seq
      }
    }
    return nil
  }

  func showFirstUnseen() {
    bringing = firstUnseen
  }

  /// Once for everything one layout brought on screen.
  private func tellSoon() {
    guard !telling else { return }
    telling = true
    DispatchQueue.main.async { [weak self] in
      guard let self else { return }
      telling = false
      if let group { onSeen?(group, seenThrough, atEnd) }
    }
  }
}

/// The members column, and what each member's agent is doing.
///
/// What an agent is doing is its pane's own event, which arrives for every pane in the window;
/// only a member's is kept, so an agent elsewhere changing state redraws nothing here.
@MainActor
final class ConversationMembers: ObservableObject {
  @Published private(set) var members: [Zeno_ConversationMember] = []
  @Published private(set) var agents: [PaneKey: PaneAgent] = [:]
  /// The roster's line for each member's pane: what its agent says it is doing.
  @Published private(set) var subtitles: [PaneKey: String] = [:]
  /// The keys that reach each member's pane, as the core numbered them for the agent list.
  @Published private(set) var chords: [PaneKey: Chord] = [:]
  /// The members' panes, which the sidebar marks.
  private(set) var panes: Set<PaneKey> = []

  struct Chord: Equatable {
    let first: Int
    let second: Int
  }

  func apply(
    _ changed: Zeno_ConversationMembersChanged, agents: [PaneKey: PaneAgent], roster: Roster
  ) {
    members = changed.members
    panes = Set(members.compactMap(\.pane))
    self.agents = agents.filter { panes.contains($0.key) }
    apply(roster: roster)
  }

  func apply(pane: PaneKey, agent: PaneAgent) {
    guard panes.contains(pane), agents[pane] != agent else { return }
    agents[pane] = agent
  }

  func apply(roster: Roster) {
    let fresh = Dictionary(
      roster.panes.filter { panes.contains($0.key) }.map { ($0.key, $0.subtitle) },
      uniquingKeysWith: { first, _ in first })
    if fresh != subtitles { subtitles = fresh }
    let keys = Dictionary(
      roster.panes.filter { panes.contains($0.key) }.map {
        ($0.key, Chord(first: $0.tabPress, second: $0.press))
      }, uniquingKeysWith: { first, _ in first })
    if keys != chords { chords = keys }
  }
}

extension Zeno_ConversationMember {
  /// The member's pane, for Go to pane and its agent's state, when it is in one this window
  /// reaches.
  var pane: PaneKey? { paneID.isEmpty ? nil : PaneKey(daemon: daemonID, pane: paneID) }
}

/// What a member's row says, worked out apart from drawing it.
enum MemberLine {
  /// The state its dot is painted for: its agent's, or what the daemon says of the member.
  static func state(_ member: Zeno_ConversationMember, agent: PaneAgent?) -> String {
    switch member.liveness {
    case .unreachable: "unreachable"
    case .gone: "unknown"
    default: agent?.state ?? "unknown"
    }
  }

  /// What the member is doing: its agent's own line, as the agent list says it.
  static func doing(
    _ member: Zeno_ConversationMember, agent: PaneAgent?, subtitle: String?
  ) -> String {
    switch member.liveness {
    case .human: return ""
    case .gone: return "no longer running"
    case .unreachable: return "on a machine that cannot be reached now"
    default: break
    }
    guard let agent else { return member.pane == nil ? "in no pane this window shows" : "" }
    return SidebarModel.subtitle(subtitle ?? "", agent: agent)
  }

  /// Whether messages wait on the member unread, from whom, and why it has not read them, in the
  /// daemon's words.
  static func unread(_ member: Zeno_ConversationMember) -> String? {
    guard member.unreadFirst > 0 else { return nil }
    let from = member.unreadFrom.isEmpty ? "" : " from \(member.unreadFrom)"
    let why = member.unreadWhy.isEmpty ? "" : ": \(member.unreadWhy)"
    return "has not read what waits\(from)\(why)"
  }
}

/// The message box: the draft as the core keeps it, and where a post from it stands.
///
/// Every edit is the core's to take in (`SaveDraft`), and its answer replaces the box's own
/// text: a leading @name may have become a recipient, Backspace may have turned one back into
/// text. The field applies the answer to an edit it made itself; anything else that changes the
/// draft bumps `revision`, which the field takes as its cue to show the core's text.
@MainActor
final class MessageBox: ObservableObject {
  @Published private(set) var group: ConversationGroup?
  @Published private(set) var draft = Zeno_MessageBoxDraft()
  @Published private(set) var sent = Zeno_PostOutcome()
  @Published private var queuedPosts: Set<ConversationGroup> = []
  /// The completion Tab takes.
  @Published private(set) var highlighted = 0
  private(set) var revision = 0

  /// The chord that sends, as the core binds `send_message`.
  var sendChord: Core.Binding?
  var alternateSendChords: [Core.Binding] = []
  var requests: ConversationRequests
  /// Puts the keyboard in the field, for Reply.
  var onFocus: () -> Void = {}
  /// Gives the keyboard to a question's answers, and says whether Tab was used up: false leaves it
  /// to be typed.
  var tabToAnswers: () -> Bool = { false }
  /// What the field holds now, with its cursor in scalars; nil while it is composing or absent.
  var fieldContents: () -> (text: String, cursor: Int)? = { nil }

  init(requests: ConversationRequests) {
    self.requests = requests
  }

  var recipients: [String] { draft.to.map(\.name) }
  var pending: Bool { sent.state == .pending || group.map(queuedPosts.contains) == true }

  func apply(_ changed: Zeno_MessageBoxChanged) {
    group =
      changed.group.isEmpty
      ? nil : ConversationGroup(daemon: changed.daemonID, group: changed.group)
    sent = changed.hasSent ? changed.sent : Zeno_PostOutcome()
    // An event waits its turn on the main thread, and letters typed meanwhile are in a newer draft.
    if changed.hasDraft, changed.draft.revision < draft.revision { return }
    take(changed.hasDraft ? changed.draft : Zeno_MessageBoxDraft(), fromField: false)
  }

  /// The field's text changed; answers with the draft the field should show.
  @discardableResult
  func edited(text: String, cursor: Int) -> Zeno_MessageBoxDraft? {
    save(edit(text: text, cursor: cursor), fromField: true)
  }

  /// The cursor moved without the text changing, so what it completes may have: the arrows or
  /// a click. Nothing is sent while the field's text differs from the core's draft, since that
  /// is an edit, which `edited` sends, and nothing when the cursor is already where the core
  /// has it, as after the field shows one of its answers.
  @discardableResult
  func moved(text: String, cursor: Int) -> Zeno_MessageBoxDraft? {
    guard text == draft.text, cursor != Int(draft.cursor) else { return nil }
    return save(edit(text: text, cursor: cursor), fromField: true)
  }

  /// Backspace straight after the last recipient, which turns it back into text.
  @discardableResult
  func unaddress(text: String) -> Zeno_MessageBoxDraft? {
    var unaddressing = edit(text: text, cursor: 0)
    unaddressing.unaddress = true
    return save(unaddressing, fromField: true)
  }

  /// Completes the @name at the cursor to the highlighted completion, from the field.
  @discardableResult
  func completeHighlighted(text: String, cursor: Int) -> Zeno_MessageBoxDraft? {
    guard draft.completions.indices.contains(highlighted) else { return nil }
    return complete(
      draft.completions[highlighted].name, text: text, cursor: cursor, fromField: true)
  }

  /// Completes the @name at the cursor to `name`, chosen with the pointer.
  func complete(_ name: String) {
    complete(name, text: draft.text, cursor: Int(draft.cursor), fromField: false)
    onFocus()
  }

  func moveHighlight(by step: Int) {
    let count = draft.completions.count
    guard count > 0 else { return }
    highlighted = (highlighted + step + count) % count
  }

  func remove(recipient: String) {
    var removing = edit(text: draft.text, cursor: Int(draft.cursor))
    removing.to.removeAll { $0 == recipient }
    save(removing, fromField: false)
  }

  /// Reply on a message: addressed to its author, keeping what is written.
  func reply(to author: String) {
    var replying = edit(text: draft.text, cursor: Int(draft.cursor))
    replying.to = [author]
    save(replying, fromField: false)
    onFocus()
  }

  /// Posts it the other way from how the group delivers: at once where the group waits for idle,
  /// or once idle where it delivers at once.
  func setAgainstDelivery(_ against: Bool) {
    var marking = edit(text: draft.text, cursor: Int(draft.cursor))
    marking.againstDelivery = against
    save(marking, fromField: false)
  }

  /// The answer picked from a question in the thread, to go with the words.
  var picked: (question: UInt64, answer: String)? {
    draft.pickedQuestion == 0 ? nil : (draft.pickedQuestion, draft.pickedAnswer)
  }

  /// Whether Send posts anything: the core's rule, which counts an answer picked with nothing
  /// written as a whole reply.
  var sendable: Bool { !pending && draft.sendable }

  /// Picks question #`question`'s answer at `answer`, which fills the reply rather than sending
  /// it (MIP-9, section 6; Fencil: question-offered-answers-and-fill-reply), and puts the keyboard
  /// in the box for a note or the send chord
  /// (mine). Picking the picked answer again takes it back; the core says which.
  func pick(question: UInt64, answer: Int) {
    guard let group, !pending,
      let answered = requests.pick(group, question, UInt32(clamping: answer))
    else { return }
    take(answered, fromField: false)
    onFocus()
  }

  /// Takes the picked answer back: the cross beside it.
  func unpick() {
    guard !pending, let group, let picked, let answered = requests.pick(group, picked.question, nil)
    else { return }
    take(answered, fromField: false)
  }

  func send() {
    guard !pending else { return }
    // The core posts its own copy of the draft, which hears of the field's text on each change.
    // An input method that commits its composition without changing the text would leave that
    // copy a composition behind, so the field's words go first.
    if let field = fieldContents(), field.text != draft.text {
      edited(text: field.text, cursor: field.cursor)
    }
    guard let group, sendable else { return }
    Core.info("conversation.send", ["daemon": group.daemon, "group": group.group])
    queuedPosts.insert(group)
    requests.post(group) { [weak self] in self?.queuedPosts.remove(group) }
  }

  private func edit(text: String, cursor: Int) -> DraftEdit {
    DraftEdit(text: text, cursor: cursor, to: recipients, againstDelivery: draft.againstDelivery)
  }

  @discardableResult
  private func complete(
    _ name: String, text: String, cursor: Int, fromField: Bool
  ) -> Zeno_MessageBoxDraft? {
    var completing = edit(text: text, cursor: cursor)
    completing.complete = name
    return save(completing, fromField: fromField)
  }

  @discardableResult
  private func save(_ edit: DraftEdit, fromField: Bool) -> Zeno_MessageBoxDraft? {
    guard !pending, let group, let answer = requests.saveDraft(group, edit) else { return nil }
    take(answer, fromField: fromField)
    return answer
  }

  private func take(_ fresh: Zeno_MessageBoxDraft, fromField: Bool) {
    if fresh.completions != draft.completions { highlighted = 0 }
    draft = fresh
    if !fromField { revision += 1 }
  }
}

/// What a key press means while a conversation is shown, wherever in it the keyboard is.
enum ConversationKeys {
  enum Meaning: Equatable {
    /// Back to the panes.
    case leave
    /// Ends the input method's composition in the message box, and nothing else (MIP-9,
    /// section 7): somebody typing Japanese presses Escape to drop a candidate, not to leave.
    case endComposition
    /// Sends the message box: the send chord pressed with the keyboard elsewhere in the
    /// conversation, on an answer's button say. The box's field matches it itself.
    case send
    /// Not the conversation's: on to whatever holds the keyboard.
    case pass
  }

  static func meaning(
    key: String, modifiers: NSEvent.ModifierFlags, leave chord: Core.Binding?, composing: Bool,
    send: Core.Binding? = nil, inField: Bool = false
  ) -> Meaning {
    if chord?.matches(key: key, modifiers: modifiers) == true {
      return composing ? .endComposition : .leave
    }
    if !inField, send?.matches(key: key, modifiers: modifiers) == true { return .send }
    return .pass
  }
}

extension Zeno_ConversationRow {
  /// What the thread knows this row by, stable as rows arrive around it: a message by its number,
  /// a fold by its first message, a divider by its day.
  var identity: String {
    switch kind {
    case .divider(let date): "d:\(date)"
    case .changes(let changes): "c:\(changes.atMs)"
    case .fold(let fold): "f:\(fold.first)"
    case .message(let message): "m:\(message.seq)"
    case .unread: "unread"
    case nil: "none"
    }
  }
}

/// The rows with an identity each that no other row shares: two merged change rows from the same
/// millisecond would otherwise collide.
func identified(_ rows: [Zeno_ConversationRow]) -> [(id: String, row: Zeno_ConversationRow)] {
  var seen: [String: Int] = [:]
  return rows.map { row in
    let identity = row.identity
    let count = seen[identity, default: 0]
    seen[identity] = count + 1
    return (count == 0 ? identity : "\(identity)#\(count)", row)
  }
}

@MainActor
final class ConversationHost {
  let thread = ConversationThread()
  let members = ConversationMembers()
  let box: MessageBox
  var requests: ConversationRequests {
    didSet { box.requests = requests }
  }
  private(set) var hosting: NSHostingView<ConversationView>?
  /// The group on screen, or nil while the window shows its panes.
  private(set) var shown: ConversationGroup?
  private var leaveChord: Core.Binding?
  private var alternateLeaveChords: [Core.Binding] = []
  /// Opens a link in a message, by the window's link policy.
  var onLink: (URL, ConversationGroup) -> Void = { _, _ in }
  var mayTakeKeyboard: () -> Bool = { true }

  init(requests: ConversationRequests) {
    self.requests = requests
    box = MessageBox(requests: requests)
    box.onFocus = { [weak self] in self?.takeKeyboard() }
    thread.onSeen = { [weak self] group, through, atEnd in
      self?.requests.seen(group, through, atEnd)
    }
    box.tabToAnswers = { [weak self] in self?.tabFromBox() ?? false }
    box.fieldContents = { [weak self] in
      guard let hosting = self?.hosting, let field = Self.field(in: hosting),
        !field.hasMarkedText()
      else { return nil }
      return (field.string, field.scalarCursor)
    }
  }

  func take(bindings: [Core.Binding]) {
    leaveChord = bindings.first { $0.action == "close_conversation" }
    box.sendChord = bindings.first { $0.action == "send_message" }
    alternateLeaveChords = bindings.filter { $0.action == "core.close_conversation" }
    box.alternateSendChords = bindings.filter { $0.action == "core.send_message" }
  }

  /// Shows `group`'s conversation over the panes, or takes it down for nil. Building the view
  /// the first time needs somewhere to put it, which `attach` is.
  func show(_ group: ConversationGroup?, takeFocus: Bool = true, attach: (NSView) -> Void) {
    let before = shown
    shown = group
    guard let group else {
      hosting?.isHidden = true
      return
    }
    let view = hosting ?? build(attach: attach)
    view.isHidden = false
    if takeFocus && before != group { takeKeyboard() }
  }

  /// The part of a message on screen, in the hosting view's coordinates. SwiftUI draws the
  /// conversation below the part of the pane that the window's title bar reaches over.
  func rect(ofMessage seq: UInt64) -> CGRect? {
    guard let hosting, let rect = thread.messageRects[seq] else { return nil }
    let insets = hosting.safeAreaInsets
    return rect.offsetBy(dx: insets.left, dy: insets.top)
  }

  private func build(attach: (NSView) -> Void) -> NSHostingView<ConversationView> {
    let view = NSHostingView(
      rootView: ConversationView(
        thread: thread, members: members, box: box, requests: { [weak self] in self?.requests },
        leaveChord: { [weak self] in self?.leaveChord },
        onLink: { [weak self] url, group in self?.onLink(url, group) }))
    attach(view)
    hosting = view
    return view
  }

  /// Puts the keyboard in the message box. Through AppKit, once SwiftUI has made the field: a
  /// view shown this turn has none yet.
  func takeKeyboard(attempts: Int = 5) {
    DispatchQueue.main.async { [weak self] in
      guard let self, shown != nil, mayTakeKeyboard(), let hosting, let window = hosting.window
      else { return }
      guard let field = Self.field(in: hosting) else {
        if attempts > 1 { takeKeyboard(attempts: attempts - 1) }
        return
      }
      if window.firstResponder !== field { window.makeFirstResponder(field) }
    }
  }

  /// The message box's text view, wherever SwiftUI put it.
  static func field(in view: NSView) -> MessageBoxTextView? {
    if let field = view as? MessageBoxTextView { return field }
    for child in view.subviews {
      if let field = field(in: child) { return field }
    }
    return nil
  }

  /// Whether the message box holds the keyboard.
  var holdsKeyboard: Bool {
    guard shown != nil, let hosting else { return false }
    guard let field = hosting.window?.firstResponder as? MessageBoxTextView else { return false }
    return field.isDescendant(of: hosting)
  }

  /// Takes a key press the conversation means something by, before any view sees it: while the
  /// keyboard is somewhere in the conversation, or nowhere. A banner over it keeps its own keys.
  func handles(_ event: NSEvent) -> Bool {
    guard shown != nil, let hosting, let window = hosting.window else { return false }
    let responder = window.firstResponder
    if let view = responder as? NSView, !view.isDescendant(of: hosting) { return false }
    let field = responder as? NSTextView
    let composing = field?.hasMarkedText() ?? false
    switch ConversationKeys.meaning(
      key: event.charactersIgnoringModifiers ?? "", modifiers: event.modifierFlags,
      leave: alternateLeaveChords.first { $0.matches(event) } ?? leaveChord,
      composing: composing,
      send: box.alternateSendChords.first { $0.matches(event) } ?? box.sendChord,
      inField: responder is MessageBoxTextView)
    {
    case .leave:
      requests.leave()
      return true
    case .endComposition:
      return field?.endComposition() ?? false
    case .send:
      box.send()
      return true
    case .pass:
      return false
    }
  }

  /// Tab in the message box. With a question waiting that this reply may not reach, it does
  /// nothing: a tab typed there would look like a press that missed.
  private func tabFromBox() -> Bool {
    if let question = thread.questionTabReaches(from: box.draft) {
      thread.answerFocus = AnswerFocus(question: question.seq, index: 0)
      return true
    }
    return thread.hasOpenQuestion
  }
}

@MainActor
final class ConversationPaneView: NSView, PaneContent, ReadsActions {
  let actionsRead = ["send_message", "close_conversation"]

  let group: ConversationGroup
  let host: ConversationHost
  var view: NSView { self }
  var onClick: (@MainActor () -> Void)?
  var onMenu: (@MainActor () -> NSMenu?)?

  init(group: ConversationGroup, requests: ConversationRequests) {
    self.group = group
    host = ConversationHost(requests: requests)
    super.init(frame: .zero)
    if group.daemon.isEmpty {
      let status = NSTextField(labelWithString: "Conversation unavailable")
      status.textColor = .secondaryLabelColor
      status.translatesAutoresizingMaskIntoConstraints = false
      addSubview(status)
      NSLayoutConstraint.activate([
        status.centerXAnchor.constraint(equalTo: centerXAnchor),
        status.centerYAnchor.constraint(equalTo: centerYAnchor),
      ])
      return
    }
    host.show(group, takeFocus: false) { content in
      content.frame = bounds
      content.autoresizingMask = [.width, .height]
      addSubview(content)
    }
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  func focus(in window: NSWindow) {
    if let responder = window.firstResponder as? NSView, responder.isDescendant(of: self) { return }
    host.takeKeyboard()
  }

  func apply(windowIsKey: Bool) {}
  func apply(windowIsVisible: Bool) {}
  func apply(parked: Bool) {}
  func apply(covered: Bool) {}
  func matchBackingScale() {}
  func setFontSizeOffset(_ points: Int32) -> [String] { [] }
  func tearDown() {}
}

// MARK: - Drawing

/// Chrome sizing for a conversation pane so messages stay visible in short splits and answers
/// stay readable down to 160 pt wide.
struct ConversationLayout: Equatable {
  let narrow: Bool
  let short: Bool
  let veryShort: Bool

  init(size: CGSize) {
    narrow = size.width < 220
    short = size.height < 320
    veryShort = size.height < 260
  }

  var headerHorizontalPadding: CGFloat { narrow ? 8 : 14 }
  var headerVerticalPadding: CGFloat { short ? 6 : 10 }
  var threadPadding: CGFloat { narrow || short ? 8 : 14 }
  var messagePadding: CGFloat { narrow ? 6 : 10 }
  var boxPadding: CGFloat { short ? 6 : 10 }
  var boxInnerPadding: CGFloat { short ? 6 : 8 }
  var boxFieldHeight: CGFloat { veryShort ? 28 : (short ? 42 : 64) }
  var showEmptyRecipientsHint: Bool { !short }
}

struct ConversationView: View {
  let thread: ConversationThread
  let members: ConversationMembers
  let box: MessageBox
  /// Read when used rather than held, so the host can hand the view new ones.
  let requests: @MainActor () -> ConversationRequests?
  let leaveChord: @MainActor () -> Core.Binding?
  let onLink: @MainActor (URL, ConversationGroup) -> Void

  /// The terminal's colors, which the conversation is drawn in (`PaneLook`).
  @ObservedObject private var lookBoard = PaneLookBoard.shared

  /// The conversation's own coordinates. SwiftUI's global ones are the window's, which a pane beside
  /// others does not start at the corner of.
  nonisolated static let coordinates = "conversation"

  static let membersWidth: CGFloat = 220
  /// The narrowest the thread is let get before the members column gives it its room: enough
  /// for a line of a message beside its author and time.
  static let narrowestThread: CGFloat = 320

  /// The narrowest the thread is laid out; a narrower pane cuts the rest off at its edge.
  /// Between 36 and 54 points wide, SwiftUI lays a scrolling lazy stack out again on every frame
  /// with nothing changed, and a window that needs too many layout passes ends the app.
  static let narrowestScroll: CGFloat = 160

  /// Whether the members column fits beside the thread. In a narrower pane it is left out
  /// rather than laid out past the pane's edge; the header still names the group.
  static func showsMembers(inWidth width: CGFloat) -> Bool {
    width >= membersWidth + 1 + narrowestThread
  }

  var body: some View {
    GeometryReader { room in
      let layout = ConversationLayout(size: room.size)
      VStack(spacing: 0) {
        ConversationHeader(
          thread: thread, layout: layout, requests: requests, leaveChord: leaveChord)
        PaneRule()
        HStack(spacing: 0) {
          VStack(spacing: 0) {
            ConversationThreadView(
              thread: thread, box: box, members: members, layout: layout, requests: requests
            )
            .frame(minWidth: Self.narrowestScroll)
            .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
            .layoutPriority(1)
            .clipped()
            PaneRule()
            MessageBoxView(box: box, thread: thread, layout: layout)
          }
          if Self.showsMembers(inWidth: room.size.width) {
            PaneRule(vertical: true)
            ConversationMembersView(members: members, requests: requests)
              .frame(width: Self.membersWidth)
          }
        }
      }
    }
    .background(lookBoard.look.background)
    .coordinateSpace(.named(Self.coordinates))
    .inPaneLook(lookBoard)
    // Every link an agent writes, through the policy the terminal's links follow, rather than
    // opened as whatever scheme it names.
    .environment(
      \.openURL,
      OpenURLAction { url in
        if let group = thread.group { onLink(url, group) }
        return .handled
      })
  }
}

struct ConversationHeader: View {
  @ObservedObject var thread: ConversationThread
  var layout = ConversationLayout(size: CGSize(width: 600, height: 600))
  let requests: @MainActor () -> ConversationRequests?
  let leaveChord: @MainActor () -> Core.Binding?

  @Environment(\.paneLook) private var look

  var body: some View {
    let header = thread.shown.header
    VStack(alignment: .leading, spacing: 4) {
      ViewThatFits(in: .horizontal) {
        HStack(spacing: 8) {
          title
          details
          Spacer()
          buttons
        }
        HStack(spacing: 8) {
          title
          Spacer()
          buttons
        }
        VStack(alignment: .leading, spacing: 4) {
          title
          HStack(spacing: 8) { buttons }
        }
      }
      .lineLimit(1)
      if !header.behind.isEmpty {
        Text(
          "\(header.behind) cannot be reached, so this group may be missing what was posted "
            + "there since, and a post here is refused until it answers."
        )
        .font(.callout).foregroundStyle(look.warning)
        .fixedSize(horizontal: false, vertical: true)
      }
      if header.paused {
        Text("Paused: a post here wakes nobody until the group resumes.")
          .font(.callout).foregroundStyle(look.dimText)
      }
      if let failed = Self.failure(thread.shown) {
        Text(failed)
          .font(.callout).foregroundStyle(look.alert)
          .fixedSize(horizontal: false, vertical: true)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(.horizontal, layout.headerHorizontalPadding)
    .padding(.vertical, layout.headerVerticalPadding)
  }

  private var title: some View {
    Text(thread.shown.header.title).font(.headline).truncationMode(.middle)
      .help(thread.shown.header.title)
  }

  @ViewBuilder private var details: some View {
    let header = thread.shown.header
    if !header.keeper.isEmpty {
      Text("kept on \(header.keeper)").foregroundStyle(look.dimText)
    }
    if header.membersKnown {
      Text(header.members == 1 ? "1 member" : "\(header.members) members")
        .foregroundStyle(look.dimText)
    }
  }

  @ViewBuilder private var buttons: some View {
    let paused = thread.shown.header.paused
    if let group = thread.group {
      Button(paused ? "Resume" : "Pause") { requests()?.pause(group, !paused) }
        .help(
          paused ? "Let posts here wake their members again" : "Have posts here wake nobody for now"
        )
    }
    Button("Close") { requests()?.leave() }
      .help("Close this conversation pane (\(BannerReplyField.chord(leaveChord())))")
  }
}

extension ConversationHeader {
  /// Why the conversation shows no more of the log, in the core's own sentence: it says whether
  /// Zeno is still asking or the group is gone, and only it knows which.
  static func failure(_ shown: Zeno_ConversationChanged) -> String? {
    shown.failed.isEmpty ? nil : shown.failed
  }
}

struct ConversationThreadView: View {
  @ObservedObject var thread: ConversationThread
  let box: MessageBox
  let members: ConversationMembers
  var layout = ConversationLayout(size: CGSize(width: 600, height: 600))
  let requests: @MainActor () -> ConversationRequests?

  /// The opening whose first rows this thread has scrolled to, so it does that once each time a
  /// group comes on screen.
  @State private var scrolledFor: Int?
  /// The row that was first when "Load earlier" was chosen, to stay on once the page lands, or
  /// the end once the human has sent something since.
  @State private var keeping: String?
  /// The scroll still under way, to the end or back to where somebody was reading.
  @State private var settling: Task<Void, Never>?
  @State private var settlingAtEnd = false
  /// Which question's answer holds the keyboard, if one does.
  @FocusState private var answerFocus: AnswerFocus?

  var body: some View {
    let rows = identified(thread.shown.rows)
    ScrollViewReader { proxy in
      ScrollView {
        LazyVStack(alignment: .leading, spacing: 8) {
          if thread.shown.earlier, let group = thread.group {
            Button("Load earlier") {
              keeping = rows.first?.id
              requests()?.loadEarlier(group)
            }
            .buttonStyle(.link)
            .frame(maxWidth: .infinity)
          }
          if thread.shown.loading {
            ProgressView().controlSize(.small).frame(maxWidth: .infinity)
          }
          ForEach(rows, id: \.id) { entry in
            ConversationRowView(
              row: entry.row, group: thread.group, box: box, members: members, layout: layout,
              requests: requests, focus: $answerFocus
            )
            .onGeometryChange(for: Bool.self) {
              Self.startIsOnScreen($0)
            } action: { onScreen in
              if onScreen, case .message(let message) = entry.row.kind {
                thread.startSeen(of: message.seq)
              }
            }
            .onGeometryChange(for: Overlap?.self) {
              Self.overlap($0)
            } action: { overlap in
              if let overlap, case .message = entry.row.kind {
                thread.showing(entry.id, topPt: overlap.topPt, anchorY: overlap.anchorY)
              } else {
                thread.notShowing(entry.id)
              }
            }
            .onDisappear { thread.notShowing(entry.id) }
            .onGeometryChange(for: CGRect?.self) {
              Self.partOnScreen($0)
            } action: { rect in
              if case .message(let message) = entry.row.kind {
                thread.place(message: message.seq, at: rect)
              }
            }
            .onDisappear {
              if case .message(let message) = entry.row.kind {
                thread.place(message: message.seq, at: nil)
              }
            }
            .id(entry.id)
          }
          Color.clear.frame(height: 1)
            .onGeometryChange(for: End.self) { [applied = thread.applied] in
              End(applied: applied, onScreen: Self.startIsOnScreen($0))
            } action: {
              thread.endMoved(onScreen: $0.onScreen)
            }
            .onAppear { thread.endDrawn(true) }
            .onDisappear { thread.endDrawn(false) }
            // Outermost: under `onGeometryChange`, `scrollTo` finds no id until the marker is drawn.
            .id(ThreadScroll.end)
        }
        .padding(layout.threadPadding)
      }
      .overlay(alignment: .bottom) {
        if scrolledFor == thread.opening, thread.firstUnseen != nil {
          Button(action: thread.showFirstUnseen) {
            Label("New messages below", systemImage: "arrow.down")
          }
          .buttonStyle(.borderedProminent)
          .padding(10)
        }
      }
      .onChange(of: rows.map(\.id)) { before, after in
        scroll(proxy, from: before, to: after, yours: yours(among: rows))
      }
      // A group left and shown again can come back with the rows it had, which changes no id.
      .onChange(of: thread.opening) { _, _ in scroll(proxy, from: [], to: rows.map(\.id)) }
      // Somebody scrolling away has the last word, also once the end has been on screen. A scroll
      // back to a place can pass the end on its way there, while the rows' heights are guesses.
      .onChange(of: thread.atEnd) { _, atEnd in if atEnd, settlingAtEnd { settling?.cancel() } }
      .onScrollPhaseChange { _, phase in if phase == .interacting { settling?.cancel() } }
      .onChange(of: thread.bringing) { _, message in
        guard let message else { return }
        thread.bringing = nil
        settling?.cancel()
        proxy.scrollTo("m:\(message)", anchor: .top)
      }
      .onChange(of: thread.answerFocus) { _, wanted in
        guard let wanted else { return }
        thread.answerFocus = nil
        settling?.cancel()
        proxy.scrollTo("m:\(wanted.question)")
        // A row scrolled to this turn may not be drawn yet, and an undrawn button cannot take
        // the keyboard.
        DispatchQueue.main.async { answerFocus = wanted }
      }
      .onAppear { scroll(proxy, from: [], to: rows.map(\.id)) }
    }
  }

  private struct End: Equatable, Sendable {
    let applied: Int
    let onScreen: Bool
  }

  /// Whether a view's first line, or all of a shorter view, is above the bottom of the thread's
  /// visible part.
  nonisolated private static func startIsOnScreen(_ view: GeometryProxy) -> Bool {
    let linePt: CGFloat = 24
    // A scroll stops on a whole pixel, which can leave the row it was asked for just short.
    let roundingPt: CGFloat = 1
    guard let visible = view.bounds(of: .scrollView) else { return false }
    return visible.maxY >= min(linePt, view.size.height) - roundingPt
  }

  private struct Overlap: Equatable, Sendable {
    /// How far below the row's top the thread's visible part starts.
    let topPt: CGFloat
    /// Which point of the row is level with the same point of the visible part.
    let anchorY: CGFloat
  }

  /// How a row lies in the thread's visible part; nil for one outside it.
  nonisolated private static func overlap(_ row: GeometryProxy) -> Overlap? {
    guard let visible = row.bounds(of: .scrollView), visible.minY < row.size.height,
      visible.maxY > 0
    else { return nil }
    let slack = row.size.height - visible.height
    return Overlap(topPt: visible.minY, anchorY: abs(slack) < 1 ? 0 : visible.minY / slack)
  }

  nonisolated private static func partOnScreen(_ view: GeometryProxy) -> CGRect? {
    guard let visible = view.bounds(of: .scrollView) else { return nil }
    let shown = CGRect(origin: .zero, size: view.size).intersection(visible)
    guard !shown.isEmpty else { return nil }
    let origin = view.frame(in: .named(ConversationView.coordinates)).origin
    return shown.offsetBy(dx: origin.x, dy: origin.y)
  }

  private func yours(among rows: [(id: String, row: Zeno_ConversationRow)]) -> Set<String> {
    Set(rows.filter { $0.row.message.byYou }.map(\.id))
  }

  private func scroll(
    _ proxy: ScrollViewProxy, from before: [String], to after: [String], yours: Set<String> = []
  ) {
    guard thread.group != nil else { return }
    let scrolling = ThreadScroll.next(
      opening: thread.opening, scrolledFor: scrolledFor, before: before, after: after,
      yours: yours, keeping: keeping, returning: thread.returning?.row, atEnd: thread.atEnd)
    switch scrolling {
    case .back(let row):
      scrolledFor = thread.opening
      guard let place = thread.returning else { break }
      let anchor = UnitPoint(x: 0, y: place.anchorY)
      proxy.scrollTo(row, anchor: anchor)
      // A row not drawn yet has only a guessed height, and the place is a share of it. SwiftUI
      // ignores a second ask in the same turn.
      settle(
        atEnd: false, until: { thread.isAt(place) },
        again: { proxy.scrollTo(row, anchor: anchor) })
    case .open(let row):
      scrolledFor = thread.opening
      show(row, in: after, with: proxy)
    case .keep(let row):
      keeping = nil
      show(row, in: after, with: proxy)
    case .yours:
      let pageLanded = before.first != after.first
      keeping = keeping == nil || pageLanded ? nil : ThreadScroll.end
      show(ThreadScroll.end, in: after, with: proxy)
    case .follow(let row):
      show(row, in: after, with: proxy)
    case nil:
      break
    }
  }

  private func show(_ row: String, in rows: [String], with proxy: ScrollViewProxy) {
    settling?.cancel()
    guard row == ThreadScroll.end, let last = rows.last else {
      proxy.scrollTo(row, anchor: .top)
      return
    }
    // Straight to the end past long rows not drawn yet, SwiftUI stops where it guesses the end is,
    // draws nothing there, and takes a second ask as already done. By way of the last row it draws
    // that one, and finds the end below it.
    proxy.scrollTo(last, anchor: .top)
    settle(
      atEnd: true, until: { thread.atEnd },
      again: { proxy.scrollTo(ThreadScroll.end, anchor: .bottom) })
  }

  /// Scrolls again as rows are drawn, until `there` or somebody scrolls.
  private func settle(
    atEnd: Bool, until there: @escaping @MainActor () -> Bool,
    again scroll: @escaping @MainActor () -> Void
  ) {
    settling?.cancel()
    settlingAtEnd = atEnd
    settling = Task {
      for _ in 0..<Self.settleRetries {
        try? await Task.sleep(for: Self.settleRetryDelay)
        guard !Task.isCancelled, !there() else { return }
        scroll()
      }
    }
  }

  private static let settleRetries = 10
  private static let settleRetryDelay = Duration.milliseconds(50)
}

/// Where a conversation's thread scrolls when its rows change: on opening, to the first message
/// the human has not read, or the end; afterwards to a message of the human's own, to anybody
/// else's only while the end is on screen, and to the reader's place when an earlier page lands
/// above it.
enum ThreadScroll: Equatable {
  /// The thread's first scroll since it came on screen, to this row's top.
  case open(String)
  /// Back to the row that was being read when the thread went out of sight.
  case back(String)
  /// Back to the row that was first when an earlier page was asked for.
  case keep(String)
  /// To the start of the first new row, or the end when there is less than a screen below that.
  case follow(String)
  /// To the end, after a message of the human's own.
  case yours

  /// The row below every message.
  static let end = "end"

  static func next(
    opening: Int, scrolledFor: Int?, before: [String], after: [String], yours: Set<String> = [],
    keeping: String?, returning: String? = nil, atEnd: Bool
  ) -> ThreadScroll? {
    guard !after.isEmpty else { return nil }
    if scrolledFor != opening {
      if let returning, after.contains(returning) { return .back(returning) }
      return .open(after.contains("unread") ? "unread" : end)
    }
    let arrived = before.isEmpty ? [] : arrived(from: before, to: after)
    if arrived.contains(where: yours.contains) { return .yours }
    if let keeping, before.first != after.first, after.contains(keeping) || keeping == end {
      return .keep(keeping)
    }
    // Rows that were not there before are the thread arriving, not a message: an opening that
    // changed the rows too is told twice, and the second telling would scroll past the unread
    // line to the end.
    guard !before.isEmpty, before.last != after.last else { return nil }
    return atEnd ? .follow(arrived.first ?? end) : nil
  }

  /// The rows below every row that was there before, which leaves out an earlier page.
  private static func arrived(from before: [String], to after: [String]) -> ArraySlice<String> {
    let known = Set(before)
    guard let last = after.lastIndex(where: known.contains) else { return [] }
    return after[(last + 1)...]
  }
}

struct ConversationRowView: View {
  let row: Zeno_ConversationRow
  let group: ConversationGroup?
  let box: MessageBox
  let members: ConversationMembers
  var layout = ConversationLayout(size: CGSize(width: 600, height: 600))
  let requests: @MainActor () -> ConversationRequests?
  var focus: FocusState<AnswerFocus?>.Binding

  @Environment(\.paneLook) private var look

  var body: some View {
    switch row.kind {
    case .divider(let date):
      HStack(spacing: 8) {
        rule
        Text(date).font(.caption.monospacedDigit()).foregroundStyle(look.dimText).lineLimit(1)
          .fixedSize()
        rule
      }
    case .changes(let changes):
      HStack(spacing: 6) {
        Text(changes.text)
        Spacer()
        time(changes.atMs, look: look)
      }
      .font(.caption)
      .foregroundStyle(look.dimText)
    case .fold(let fold):
      // Messages between agents, none to the person, as one line: a chevron, how many and when.
      Button(action: { if let group { requests()?.openFold(group, fold.first) } }) {
        HStack(spacing: 6) {
          Image(systemName: "chevron.right")
          Text("\(fold.count) messages between agents, none to you")
          Spacer()
          Text(
            "\(BannerTime.timeOfDay(atMs: fold.fromMs))-\(BannerTime.timeOfDay(atMs: fold.toMs))"
          )
          .monospacedDigit()
          .help("\(BannerTime.exact(atMs: fold.fromMs)) to \(BannerTime.exact(atMs: fold.toMs))")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(RoundedRectangle(cornerRadius: 8).fill(look.raised))
        .contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .font(.callout)
      .foregroundStyle(look.dimText)
      .help("Show these messages")
    case .message(let message):
      ConversationMessageView(
        message: message, group: group, box: box, members: members, layout: layout,
        requests: requests, focus: focus)
    case .unread:
      HStack(spacing: 8) {
        Rectangle().fill(look.alert).frame(height: 1)
        Text("Unread").font(.caption.bold()).foregroundStyle(look.alert).lineLimit(1).fixedSize()
        Rectangle().fill(look.alert).frame(height: 1)
      }
    case nil:
      EmptyView()
    }
  }

  private var rule: some View {
    Rectangle().fill(look.rule).frame(height: 1)
  }
}

/// A time in the thread: the time of day, under its day's divider, with the milliseconds and the
/// UTC offset when the pointer is on it.
@MainActor
private func time(_ atMs: UInt64, look: PaneLook) -> some View {
  Text(BannerTime.timeOfDay(atMs: atMs))
    .font(.caption)
    .monospacedDigit()
    .foregroundStyle(look.dimText)
    .help(BannerTime.exact(atMs: atMs))
}

/// A message's author as an avatar: their identity color and, for an agent this window shows, its
/// state. Observes the members alone, so an agent changing state redraws this and not the message.
struct AuthorAvatar: View {
  let message: Zeno_ConversationMessage
  @ObservedObject var members: ConversationMembers
  var size: CGFloat = 26

  var body: some View {
    let pane =
      message.authorPaneID.isEmpty
      ? nil : PaneKey(daemon: message.authorDaemonID, pane: message.authorPaneID)
    AvatarView(
      name: message.author,
      color: IdentityColor.color(
        paneID: message.authorPaneID, name: message.authorName, isHuman: message.byYou,
        isZeno: message.fromZeno),
      state: pane.flatMap { members.agents[$0]?.state }, size: size)
  }
}

/// "Go to Pane", with the keys that reach the pane as the agent list draws them.
struct PaneLink: View {
  let pane: PaneKey
  let help: String
  @ObservedObject var members: ConversationMembers
  let requests: @MainActor () -> ConversationRequests?

  var body: some View {
    HStack(spacing: 4) {
      Button("Go to Pane") { requests()?.focus(pane) }
        .buttonStyle(.link)
        .help(help)
      if let chord = members.chords[pane] {
        ChordKeys(first: chord.first, second: chord.second)
      }
    }
  }
}

struct ConversationMessageView: View {
  let message: Zeno_ConversationMessage
  let group: ConversationGroup?
  let box: MessageBox
  let members: ConversationMembers
  var layout = ConversationLayout(size: CGSize(width: 600, height: 600))
  let requests: @MainActor () -> ConversationRequests?
  var focus: FocusState<AnswerFocus?>.Binding

  @Environment(\.paneLook) private var look

  var body: some View {
    HStack(alignment: .top, spacing: 8) {
      if !layout.narrow {
        AuthorAvatar(message: message, members: members)
      }
      VStack(alignment: .leading, spacing: 6) {
        ViewThatFits(in: .horizontal) {
          HStack(spacing: 6) {
            author
            recipients
            tags
            Spacer()
            time(message.atMs, look: look)
          }
          HStack(spacing: 6) {
            author
            tags
            Spacer()
            time(message.atMs, look: look)
          }
          VStack(alignment: .leading, spacing: 4) {
            author
            HStack(spacing: 6) { tags }
          }
        }
        .lineLimit(1)
        MarkdownBlocksView(blocks: message.body)
          .textSelection(.enabled)
          .foregroundStyle(message.fromZeno ? look.dimText : look.text)
        if message.more, let group {
          Button("Show all") { requests()?.showWhole(group, message.seq) }
            .buttonStyle(.link)
        }
        if !message.answers.isEmpty {
          QuestionAnswersView(message: message, box: box, focus: focus)
        }
        if !message.said.isEmpty {
          Text(message.said).font(.caption).foregroundStyle(look.dimText)
        }
        actions
      }
    }
    .padding(layout.messagePadding)
    .background(tint)
    .overlay(alignment: .leading) {
      // A message to the person has a bar down its edge, which a tint alone did not give.
      if message.toYou { Rectangle().fill(look.accent).frame(width: 3) }
    }
    .clipShape(RoundedRectangle(cornerRadius: 8))
  }

  private var author: some View {
    HStack(spacing: 5) {
      if layout.narrow {
        AuthorAvatar(message: message, members: members, size: 16)
      }
      Text(message.author).bold().help(message.author)
    }
  }

  @ViewBuilder private var recipients: some View {
    if !message.to.isEmpty {
      Text("to \(message.to.joined(separator: ", "))").foregroundStyle(look.dimText)
    }
  }

  @ViewBuilder private var tags: some View {
    if message.toYou {
      TagView(text: "To you", foreground: look.accent, fill: look.raised)
    }
    if !message.against.isEmpty {
      TagView(text: message.against, foreground: look.alert, fill: look.raised)
    }
  }

  @ViewBuilder private var actions: some View {
    let pane =
      message.authorPaneID.isEmpty
      ? nil : PaneKey(daemon: message.authorDaemonID, pane: message.authorPaneID)
    if message.replyable || pane != nil {
      HStack(spacing: 12) {
        if message.replyable {
          Button("Reply") { box.reply(to: message.authorName) }
            .buttonStyle(.link)
            .help("Address the message box to \(message.author)")
        }
        if let pane {
          PaneLink(
            pane: pane, help: "Return to the panes, on \(message.author)'s", members: members,
            requests: requests)
        }
      }
      .font(.callout)
      .lineLimit(1)
    }
  }

  private var tint: Color {
    if message.toYou { return look.accentTint }
    if message.byYou { return look.raised }
    return .clear
  }
}

/// What holds the keyboard among the thread's answers: question #`question`'s answer at `index`.
struct AnswerFocus: Hashable {
  let question: UInt64
  let index: Int
}

/// A question's answers under it (MIP-9, section 6; Fencil:
/// question-offered-answers-and-fill-reply): buttons while the human may pick one, who
/// answered once somebody has, and otherwise - a question asked of somebody else - the answers
/// listed, so the human still sees what was offered (mine).
struct QuestionAnswersView: View {
  let message: Zeno_ConversationMessage
  @ObservedObject var box: MessageBox
  var focus: FocusState<AnswerFocus?>.Binding

  @Environment(\.paneLook) private var look

  var body: some View {
    if !message.answeredBy.isEmpty {
      Text(
        message.answeredInWords
          ? "Answered by \(message.answeredBy) in words"
          : "Answered by \(message.answeredBy): \(message.answeredWith)"
      )
      .font(.callout)
      .foregroundStyle(look.dimText)
    } else if message.answerable {
      let question = message.seq
      AnswerButtons(
        answers: message.answers, picked: picked,
        recommended: message.hasRecommended ? Int(message.recommended) : nil,
        enabled: !box.pending, focus: focus,
        focusing: { AnswerFocus(question: question, index: $0) },
        onPick: { box.pick(question: question, answer: $0) },
        onTabOut: { _ in
          focus.wrappedValue = nil
          box.onFocus()
        })
    } else {
      VStack(alignment: .leading, spacing: 2) {
        ForEach(Array(message.answers.enumerated()), id: \.offset) { index, answer in
          if message.hasRecommended, Int(message.recommended) == index {
            ViewThatFits(in: .horizontal) {
              HStack(spacing: 6) {
                Text("\(index + 1)").monospacedDigit().foregroundStyle(look.dimText)
                Text(answer).foregroundStyle(look.dimText).lineLimit(1)
                RecommendedLabel()
              }
              VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                  Text("\(index + 1)").monospacedDigit().foregroundStyle(look.dimText)
                  Text(answer).foregroundStyle(look.dimText)
                    .fixedSize(horizontal: false, vertical: true)
                }
                RecommendedLabel()
              }
            }
          } else {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
              Text("\(index + 1)").monospacedDigit().foregroundStyle(look.dimText)
              Text(answer).foregroundStyle(look.dimText)
                .fixedSize(horizontal: false, vertical: true)
            }
          }
        }
      }
      .font(.callout)
    }
  }

  /// The answer the message box holds for this question, by its place.
  private var picked: Int? {
    guard let held = box.picked, held.question == message.seq else { return nil }
    return message.answers.firstIndex(of: held.answer)
  }
}

struct ConversationMembersView: View {
  @ObservedObject var members: ConversationMembers
  let requests: @MainActor () -> ConversationRequests?

  @Environment(\.paneLook) private var look

  var body: some View {
    ScrollView {
      VStack(alignment: .leading, spacing: 12) {
        Text("Members").font(.caption.bold()).foregroundStyle(look.dimText)
        ForEach(members.members, id: \.name) { member in
          memberRow(member)
        }
      }
      .padding(12)
      .frame(maxWidth: .infinity, alignment: .leading)
    }
  }

  private func memberRow(_ member: Zeno_ConversationMember) -> some View {
    let agent = member.pane.flatMap { members.agents[$0] }
    let doing = MemberLine.doing(
      member, agent: agent, subtitle: member.pane.flatMap { members.subtitles[$0] })
    let isHuman = member.liveness == .human
    return HStack(alignment: .top, spacing: 8) {
      AvatarView(
        name: member.shown,
        color: IdentityColor.color(
          paneID: member.paneID, name: member.name, isHuman: isHuman,
          isZeno: member.name.drop(while: { $0 == "@" }) == "zeno"),
        state: isHuman ? nil : MemberLine.state(member, agent: agent), size: 22)
      VStack(alignment: .leading, spacing: 2) {
        HStack(spacing: 6) {
          Text(member.shown).bold()
          Spacer(minLength: 0)
          if let pane = member.pane, let chord = members.chords[pane] {
            ChordKeys(first: chord.first, second: chord.second)
          }
        }
        if !doing.isEmpty {
          Text(doing).font(.caption).foregroundStyle(look.dimText)
            .fixedSize(horizontal: false, vertical: true)
        }
        if let unread = MemberLine.unread(member) {
          Text(unread).font(.caption).foregroundStyle(look.warning)
            .fixedSize(horizontal: false, vertical: true)
        }
        if let pane = member.pane {
          Button("Go to Pane") { requests()?.focus(pane) }
            .buttonStyle(.link)
            .font(.caption)
        }
      }
    }
  }
}

/// A hairline between regions, in the terminal's colors rather than the system's.
struct PaneRule: View {
  var vertical = false

  @Environment(\.paneLook) private var look

  var body: some View {
    Rectangle().fill(look.rule)
      .frame(width: vertical ? 1 : nil, height: vertical ? nil : 1)
  }
}

/// Says whose answers Tab reaches, while it reaches any.
struct AnswerHint: View {
  @ObservedObject var thread: ConversationThread
  @ObservedObject var box: MessageBox

  @Environment(\.paneLook) private var look

  var body: some View {
    if let author = thread.questionTabReaches(from: box.draft)?.author {
      Text("Tab reaches \(author)'s answers").font(.caption).foregroundStyle(look.dimText)
    }
  }
}

struct MessageBoxView: View {
  @ObservedObject var box: MessageBox
  let thread: ConversationThread
  var layout = ConversationLayout(size: CGSize(width: 600, height: 600))

  @Environment(\.paneLook) private var look

  var body: some View {
    VStack(alignment: .leading, spacing: layout.short ? 4 : 8) {
      if !box.draft.completions.isEmpty {
        completions
      }
      VStack(alignment: .leading, spacing: layout.short ? 4 : 6) {
        recipients
        if let picked = box.picked {
          HStack(spacing: 4) {
            Text("Answer: \(picked.answer)").bold()
            Button(action: { box.unpick() }) { Image(systemName: "xmark.circle.fill") }
              .buttonStyle(.plain)
              .foregroundStyle(look.dimText)
              .disabled(box.pending)
              .help("Take the answer back")
          }
          .font(.callout)
        }
        MessageBoxField(box: box)
          .frame(height: layout.boxFieldHeight)
      }
      .padding(layout.boxInnerPadding)
      .background(RoundedRectangle(cornerRadius: 8).fill(look.raised))
      .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(look.rule))
      ViewThatFits(in: .horizontal) {
        HStack(spacing: 10) {
          delivery
          AnswerHint(thread: thread, box: box)
          Spacer()
          send
        }
        HStack(spacing: 10) {
          delivery
          Spacer()
          send
        }
        VStack(alignment: .leading, spacing: 6) {
          delivery
          send
        }
      }
      .lineLimit(1)
      outcome
    }
    .padding(layout.boxPadding)
  }

  private var delivery: some View {
    Toggle(
      thread.shown.header.againstLabel,
      isOn: Binding(
        get: { box.draft.againstDelivery }, set: { box.setAgainstDelivery($0) })
    )
    .toggleStyle(.checkbox)
    .disabled(box.pending)
    .help(thread.shown.header.againstHelp)
  }

  private var send: some View {
    Button(action: { box.send() }) {
      HStack(spacing: 6) {
        Text("Send")
        ChordCap(text: BannerReplyField.chord(box.sendChord), onAccent: true)
      }
    }
    .buttonStyle(.borderedProminent)
    .disabled(!box.sendable)
    .help("Send (\(BannerReplyField.chord(box.sendChord)))")
  }

  @ViewBuilder private var recipients: some View {
    if box.draft.to.isEmpty {
      if layout.showEmptyRecipientsHint {
        Text("To nobody in particular: the group's policy decides whom this wakes")
          .font(.caption).foregroundStyle(look.dimText)
          .fixedSize(horizontal: false, vertical: true)
      }
    } else {
      HStack(spacing: 6) {
        Text("To").font(.caption).foregroundStyle(look.dimText).fixedSize()
        ForEach(box.draft.to, id: \.name) { recipient in
          HStack(spacing: 2) {
            Text(recipient.shown).lineLimit(1)
            Button(action: { box.remove(recipient: recipient.name) }) {
              Image(systemName: "xmark.circle.fill")
            }
            .buttonStyle(.plain)
            .foregroundStyle(look.dimText)
            .disabled(box.pending)
            .help("Address the message to the group's policy instead of \(recipient.shown)")
          }
          .font(.callout)
          .padding(.horizontal, 6)
          .padding(.vertical, 2)
          .background(look.accentTint)
          .clipShape(Capsule())
        }
      }
    }
  }

  private var completions: some View {
    HStack(spacing: 6) {
      ForEach(Array(box.draft.completions.enumerated()), id: \.offset) { index, completion in
        Button("@\(completion.shown)") { box.complete(completion.name) }
          .buttonStyle(.plain)
          .padding(.horizontal, 6)
          .padding(.vertical, 2)
          .background(index == box.highlighted ? look.accentTint : .clear)
          .clipShape(RoundedRectangle(cornerRadius: 4))
      }
      Text("Tab to complete").font(.caption).foregroundStyle(look.dimText)
    }
    .font(.callout)
  }

  @ViewBuilder private var outcome: some View {
    switch box.pending ? Zeno_PostOutcome.State.pending : box.sent.state {
    case .pending:
      Text("Sending…").font(.caption).foregroundStyle(look.dimText)
        .fixedSize(horizontal: false, vertical: true)
    case .posted:
      Text("Sent - \(box.sent.said)")
        .font(.caption)
        .foregroundStyle(box.sent.heard ? look.dimText : look.warning)
        .fixedSize(horizontal: false, vertical: true)
    case .refused:
      Text("Not sent: \(box.sent.said)")
        .font(.caption).foregroundStyle(look.alert)
        .fixedSize(horizontal: false, vertical: true)
    case .unknown:
      Text("Perhaps sent: \(box.sent.said)")
        .font(.caption).foregroundStyle(look.warning)
        .fixedSize(horizontal: false, vertical: true)
    default:
      EmptyView()
    }
  }
}
