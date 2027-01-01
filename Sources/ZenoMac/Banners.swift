import AppKit
import Combine
import SwiftUI

// The banners Zeno draws for messages to the human (mip/0009-group-conversation.md, section 5;
// Fencil: zeno-own-message-ui).
// What stands, what each shows and what a reply came to are the core's (`banners.rs`); this file
// draws its last word and says what the person did. Each banner is a message card the main
// window's overlay host places in the `[message_banners]` stack and draws in a card's chrome
// (`OverlayHost.swift`), beside whatever plugin cards share that corner.

/// The banners the core last sent, and the reply being written in each.
///
/// One for the app: the stack is about every window's messages and is drawn in the window in
/// front, so a reply half-written in one window is still there when another comes forward.
@MainActor
final class BannerBoard: ObservableObject {
  static let shared = BannerBoard()

  @Published private(set) var banners: [Zeno_Banner] = []
  @Published private(set) var folded = 0
  @Published private(set) var oldest: Zeno_Banner?

  /// What is written in each banner's reply field, by `key(daemon:group:)`.
  @Published private(set) var replies: [String: String] = [:]
  @Published private var queuedReplies: Set<String> = []

  /// The chord that sends, as the core binds `send_message`.
  private(set) var sendChord: Core.Binding?
  private(set) var alternateSendChords: [Core.Binding] = []

  /// The banner whose reply field holds the keyboard, by `key(daemon:group:)`.
  @Published var focused: String?

  /// Takes the core's bindings, which say which chord sends.
  func take(bindings: [Core.Binding]) {
    sendChord = bindings.first { $0.action == "send_message" }
    alternateSendChords = bindings.filter { $0.action == "core.send_message" }
  }

  /// The requests a banner sends, through the core unless a test says otherwise.
  var core: BannerRequests = .core

  static func key(daemon: String, group: String) -> String { "\(daemon)/\(group)" }

  func apply(_ changed: Zeno_BannersChanged) {
    let before = Dictionary(
      banners.map { (Self.key(daemon: $0.daemonID, group: $0.group), $0) },
      uniquingKeysWith: { a, _ in a })
    banners = changed.shown
    folded = Int(changed.folded)
    if changed.oldestGroup.isEmpty {
      oldest = nil
    } else {
      var oldest = Zeno_Banner()
      oldest.daemonID = changed.oldestDaemonID
      oldest.group = changed.oldestGroup
      self.oldest = oldest
    }
    presented.formIntersection(changed.shown.map(\.identity))
    for banner in changed.shown {
      let key = Self.key(daemon: banner.daemonID, group: banner.group)
      let was = before[key]
      switch banner.sent.state {
      case .refused, .unknown:
        // The words stay the human's: a field emptied while the reply was pending gets back
        // what the core kept.
        if was?.sent.state != banner.sent.state, (replies[key] ?? "").isEmpty {
          replies[key] = banner.sent.body
        }
      default:
        // A banner that moved on to a newer message starts with an empty field.
        if let was, was.seq != banner.seq, !banner.held { replies[key] = nil }
      }
    }
    // A banner holding a reply is always among those shown, so a reply for one that is not has
    // nobody to go to.
    let standing = Set(changed.shown.map { Self.key(daemon: $0.daemonID, group: $0.group) })
    for key in replies.keys where !standing.contains(key) {
      replies[key] = nil
    }
  }

  /// The banners a window drew where the person could see them, by identity, so each message
  /// is told shown once whichever window drew it.
  private var presented: Set<String> = []

  /// A window drew `banner` in full where the person can see it. A banner folded into a count,
  /// or a stack drawn behind another window, has not been presented. Neither marks it read.
  func present(_ banner: Zeno_Banner) {
    guard presented.insert(banner.identity).inserted else { return }
    core.shown(banner.daemonID, banner.group)
  }

  func reply(for banner: Zeno_Banner) -> String {
    replies[Self.key(daemon: banner.daemonID, group: banner.group)] ?? ""
  }

  /// Takes what is written in a banner's reply field, and tells the core when the field starts
  /// or stops holding anything, which is what keeps the banner on the message being answered.
  func setReply(_ text: String, for banner: Zeno_Banner) {
    guard !pending(banner) else { return }
    let key = Self.key(daemon: banner.daemonID, group: banner.group)
    let held = !(replies[key] ?? "").isEmpty
    replies[key] = text
    if held != !text.isEmpty {
      core.hold(banner.daemonID, banner.group, banner.seq, !text.isEmpty)
    }
  }

  /// Picks the answer at `index` of the banner's question, or takes the pick back when it is
  /// the one already picked. What is picked is the core's to keep, and comes back in the banner.
  func pick(_ index: Int, in banner: Zeno_Banner) {
    guard !pending(banner) else { return }
    core.pick(banner.daemonID, banner.group, banner.seq, UInt32(index))
  }

  func unpick(_ banner: Zeno_Banner) {
    guard !pending(banner) else { return }
    core.pick(banner.daemonID, banner.group, banner.seq, nil)
  }

  /// Says whether there was a reply to send.
  @discardableResult
  func send(_ banner: Zeno_Banner) -> Bool {
    let body = reply(for: banner)
    guard !pending(banner), banner.replyable, Self.canSend(text: body, picked: banner.hasPicked)
    else {
      return false
    }
    Core.info(
      "banner.send", ["daemon": banner.daemonID, "group": banner.group, "seq": "\(banner.seq)"])
    let identity = banner.identity
    queuedReplies.insert(identity)
    core.reply(banner.daemonID, banner.group, banner.seq, body) { [weak self] in
      self?.queuedReplies.remove(identity)
    }
    return true
  }

  /// Whether a banner has to stay in full: its reply is being written or the keyboard is in it, or
  /// it is showing what a reply came to.
  func keeps(_ banner: Zeno_Banner) -> Bool {
    let key = Self.key(daemon: banner.daemonID, group: banner.group)
    return banner.held || focused == key || !(replies[key] ?? "").isEmpty
      || banner.sent.state != .none || pending(banner)
  }

  func dismiss(_ banner: Zeno_Banner) {
    guard dismissable(banner) else { return }
    core.dismiss(banner.daemonID, banner.group, banner.seq)
  }

  func activate(_ banner: Zeno_Banner) {
    core.activate(
      daemon: banner.daemonID, group: banner.group, seq: banner.seq, helpersOf: banner.helpersOf)
  }

  /// Focuses the pane this banner is about, when the core sent a reachable one.
  func focusPane(in banner: Zeno_Banner) {
    guard !banner.aboutPane.isEmpty else { return }
    core.focusPane(banner.aboutPane)
  }

  /// Whether a reply would send anything: words that are not all blank, or an answer picked
  /// with nothing written, which is a whole reply.
  nonisolated static func canSend(text: String, picked: Bool) -> Bool {
    picked || !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
  }

  /// Whether the banner can be taken down: not while its reply is on its way, since the banner
  /// is where that reply's outcome shows, the human's words kept with a refused or unknown one.
  func dismissable(_ banner: Zeno_Banner) -> Bool {
    !pending(banner)
  }

  func pending(_ banner: Zeno_Banner) -> Bool {
    queuedReplies.contains(banner.identity) || banner.sent.state == .pending
  }

  /// Whether a key press is the chord that sends.
  func sends(key: String, modifiers: NSEvent.ModifierFlags) -> Bool {
    sendChord?.matches(key: key, modifiers: modifiers) == true
      || alternateSendChords.contains { $0.matches(key: key, modifiers: modifiers) }
  }

  func sends(_ press: KeyPress) -> Bool {
    sends(key: String(press.key.character), modifiers: BannerReplyField.flags(press.modifiers))
  }
}

/// What a banner asks of the core, as functions so a test can see them without one.
struct BannerRequests {
  var reply:
    @MainActor (String, String, UInt64, String, _ then: @escaping @MainActor @Sendable () -> Void)
      -> Void
  var dismiss: @MainActor (String, String, UInt64) -> Void
  var hold: @MainActor (String, String, UInt64, Bool) -> Void
  var pick: @MainActor (String, String, UInt64, UInt32?) -> Void
  var open: @MainActor (String, String) -> Void
  var showHelpers: @MainActor (String, Zeno_DismissBanner) -> Void
  /// Focuses the pane a banner is about, on whichever attached machine holds it.
  var focusPane: @MainActor (String) -> Void = { _ in }
  /// A banner came up on a message it was not showing.
  var shown: @MainActor (String, String) -> Void

  static let core = BannerRequests(
    reply: { Core.replyToBanner(daemonID: $0, group: $1, seq: $2, body: $3, then: $4) },
    dismiss: { Core.dismissBanner(daemonID: $0, group: $1, seq: $2) },
    hold: { Core.holdBanner(daemonID: $0, group: $1, seq: $2, held: $3) },
    pick: { Core.pickBannerAnswer(daemonID: $0, group: $1, seq: $2, answer: $3) },
    open: { Core.openConversation(daemonID: $0, group: $1) },
    showHelpers: { Core.showHelpers(daemonID: "", paneID: $0, notice: $1) },
    focusPane: { Core.focus(daemonID: "", paneID: $0) },
    shown: { daemon, group in
      Core.shown(daemonID: daemon, group: group, as: .banner, why: "message")
    })

  @MainActor
  func activate(daemon: String, group: String, seq: UInt64, helpersOf: String) {
    guard !helpersOf.isEmpty else {
      open(daemon, group)
      return
    }
    var notice = Zeno_DismissBanner()
    notice.daemonID = daemon
    notice.group = group
    notice.seq = seq
    showHelpers(helpersOf, notice)
  }
}

/// When a message was posted, as a banner says it: the time of day with seconds, the date in
/// front when it is not today, and the milliseconds and UTC offset when the pointer is on it.
enum BannerTime {
  static func shown(atMs: UInt64, now: Date = Date(), zone: TimeZone = .current) -> String {
    let date = Date(timeIntervalSince1970: TimeInterval(atMs) / 1000)
    var calendar = Calendar(identifier: .gregorian)
    calendar.timeZone = zone
    let time = format(date, "HH:mm:ss", zone)
    return calendar.isDate(date, inSameDayAs: now)
      ? time : "\(format(date, "yyyy-MM-dd", zone)) \(time)"
  }

  /// The time of day alone, for a thread whose dividers say the day.
  static func timeOfDay(atMs: UInt64, zone: TimeZone = .current) -> String {
    format(Date(timeIntervalSince1970: TimeInterval(atMs) / 1000), "HH:mm:ss", zone)
  }

  static func exact(atMs: UInt64, zone: TimeZone = .current) -> String {
    format(
      Date(timeIntervalSince1970: TimeInterval(atMs) / 1000), "yyyy-MM-dd HH:mm:ss.SSS xxx", zone)
  }

  private static func format(_ date: Date, _ pattern: String, _ zone: TimeZone) -> String {
    let formatter = DateFormatter()
    formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.timeZone = zone
    formatter.dateFormat = pattern
    return formatter.string(from: date)
  }
}

/// A message's Markdown, as the core parsed it, in SwiftUI's terms.
enum BannerMarkdown {
  /// The colors an inline code span is drawn in (`PaneLook.codeSpan`).
  struct CodeStyle {
    var background: Color
    var edge: Color
    var text: Color
  }

  /// `runs` as styled text, one piece a run. An inline code span, such as a callsign or a flag, is
  /// set in the monospaced font and in `codeInk`, with room on both sides for its chip.
  static func pieces(_ runs: [Zeno_MarkdownRun], codeInk: Color? = nil) -> [AttributedString] {
    let shown = runs.filter { !$0.text.isEmpty }
    return shown.enumerated().map { index, run in
      var piece = AttributedString(run.text)
      var intent: InlinePresentationIntent = []
      if run.emphasis { intent.insert(.emphasized) }
      if run.strong { intent.insert(.stronglyEmphasized) }
      if run.code {
        intent.insert(.code)
        piece.swiftUI.foregroundColor = codeInk
      }
      if !intent.isEmpty { piece.inlinePresentationIntent = intent }
      if !run.link.isEmpty, let url = URL(string: run.link) { piece.link = url }
      let next = index + 1 < shown.count ? shown[index + 1] : nil
      if run.code || next?.code == true {
        let last = piece.index(beforeCharacter: piece.endIndex)
        piece[last...].swiftUI.kern = CodeChip.paddingPt
      }
      return piece
    }
  }

  static func text(_ runs: [Zeno_MarkdownRun], codeInk: Color? = nil) -> Text {
    let pieces = pieces(runs, codeInk: codeInk).enumerated().map { index, piece in
      let isCode = piece.inlinePresentationIntent?.contains(.code) == true
      return isCode ? Text(piece).customAttribute(CodeSpanAttribute(span: index)) : Text(piece)
    }
    return joined(pieces[...])
  }

  /// `texts` as one, halved at each step: SwiftUI draws a text inside a text by recursion, and one
  /// level for each of a few thousand runs overflows the stack.
  private static func joined(_ texts: ArraySlice<Text>) -> Text {
    guard texts.count > 1 else { return texts.first ?? Text(verbatim: "") }
    let middle = texts.startIndex + texts.count / 2
    return Text("\(joined(texts[..<middle]))\(joined(texts[middle...]))")
  }
}

/// Marks an inline code span in laid-out text, by its place in the paragraph.
private struct CodeSpanAttribute: TextAttribute {
  let span: Int
}

/// The rounded box behind an inline code span. A background color on the text itself can have
/// neither corners nor padding.
enum CodeChip {
  static let cornerRadiusPt: CGFloat = 4
  static let paddingPt: CGFloat = 3
  /// Keeps the chips of a span that wraps from touching.
  static let lineInsetPt: CGFloat = 0.5

  /// Part of a code span as one line of text lays it out.
  struct Fragment {
    let span: Int
    let line: Int
    let box: CGRect
  }

  /// One box for each line a span is on. A fragment's trailing edge already holds the span's
  /// kerning, which is the padding on that side.
  static func boxes(_ fragments: [Fragment]) -> [CGRect] {
    var boxes: [CGRect] = []
    var previous: Fragment?
    for fragment in fragments {
      if let before = previous, before.span == fragment.span, before.line == fragment.line {
        boxes[boxes.count - 1] = boxes[boxes.count - 1].union(fragment.box)
      } else {
        boxes.append(fragment.box)
      }
      previous = fragment
    }
    return boxes.map { box in
      CGRect(
        x: box.minX - paddingPt, y: box.minY + lineInsetPt, width: box.width + paddingPt,
        height: max(0, box.height - 2 * lineInsetPt))
    }
  }

  static func fragments(in layout: Text.Layout) -> [Fragment] {
    layout.enumerated().flatMap { line, runs in
      runs.compactMap { run in
        run[CodeSpanAttribute.self].map {
          Fragment(span: $0.span, line: line, box: run.typographicBounds.rect)
        }
      }
    }
  }
}

extension View {
  /// Draws a chip behind each inline code span of the text in this view.
  fileprivate func codeChips(_ style: BannerMarkdown.CodeStyle) -> some View {
    backgroundPreferenceValue(Text.LayoutKey.self) { texts in
      GeometryReader { room in
        ForEach(Array(texts.enumerated()), id: \.offset) { _, text in
          let origin = room[text.origin]
          let boxes = CodeChip.boxes(CodeChip.fragments(in: text.layout))
          ForEach(Array(boxes.enumerated()), id: \.offset) { _, box in
            RoundedRectangle(cornerRadius: CodeChip.cornerRadiusPt)
              .fill(style.background)
              .strokeBorder(style.edge, lineWidth: 0.5)
              .frame(width: box.width, height: box.height)
              .offset(x: origin.x + box.minX, y: origin.y + box.minY)
          }
        }
      }
      .accessibilityHidden(true)
    }
  }
}

struct MarkdownBlocksView: View {
  let blocks: [Zeno_MarkdownBlock]

  nonisolated static let codePaddingPt: CGFloat = 6
  static let quoteBarWidthPt: CGFloat = 3
  /// How far in from the bar's leading edge a quote's words start.
  nonisolated static let quoteIndentPt: CGFloat = 11

  /// How wide a code block holding `text` is drawn with no line wrapped.
  nonisolated static func codeWidthPt(_ text: String) -> CGFloat {
    let font = NSFont.monospacedSystemFont(
      ofSize: NSFont.preferredFont(forTextStyle: .body).pointSize, weight: .regular)
    let lines = text.split(separator: "\n").map {
      (String($0) as NSString).size(withAttributes: [.font: font]).width
    }
    return ceil(lines.max() ?? 0) + 2 * codePaddingPt
  }

  @Environment(\.paneLook) private var look
  @Environment(\.colorSchemeContrast) private var contrast

  var body: some View {
    VStack(alignment: .leading, spacing: 4) {
      ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
        switch block.kind {
        case .paragraph(let paragraph):
          text(paragraph)
        case .list(let list):
          VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(list.items.enumerated()), id: \.offset) { index, item in
              HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(verbatim: list.numbered ? "\(list.start + UInt64(index))." : "•")
                  .foregroundStyle(look.dimText)
                MarkdownBlocksView(blocks: item.blocks)
              }
            }
          }
        case .code(let code):
          Text(code.text)
            .font(.system(.body, design: .monospaced))
            .typesettingLanguage(.explicit(Locale.Language(identifier: "zxx")))
            .textSelection(.enabled)
            .padding(Self.codePaddingPt)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(look.raised)
            .clipShape(RoundedRectangle(cornerRadius: 4))
        case .quote(let quote):
          MarkdownBlocksView(blocks: quote.blocks)
            .foregroundStyle(look.dimText)
            .padding(.leading, Self.quoteIndentPt)
            .overlay(alignment: .leading) {
              Rectangle().fill(look.dimText.opacity(0.6)).frame(width: Self.quoteBarWidthPt)
            }
        case .table(let table):
          Grid(alignment: .topLeading, horizontalSpacing: 12, verticalSpacing: 3) {
            ForEach(Array(table.rows.enumerated()), id: \.offset) { index, row in
              GridRow {
                ForEach(Array(row.cells.enumerated()), id: \.offset) { _, cell in
                  text(cell)
                }
              }
              if index == 0 {
                Rectangle().fill(look.rule).frame(height: 1).gridCellUnsizedAxes(.horizontal)
              }
            }
          }
          .accessibilityElement(children: .contain)
        case nil:
          EmptyView()
        }
      }
    }
  }

  private func text(_ paragraph: Zeno_MarkdownParagraph) -> some View {
    let code = look.codeSpan(increasedContrast: contrast == .increased)
    return BannerMarkdown.text(paragraph.runs, codeInk: code.text)
      .codeChips(code)
      .fixedSize(horizontal: false, vertical: true)
  }
}

/// Which banners the stack draws in full and which it folds into one line.
///
/// The first is drawn in full and the rest fold, so a burst of messages is one line rather than a
/// column of cards over the panes. A banner the human is writing a reply in, or that holds the
/// keyboard, or that shows what a reply came to, is never folded: the core keeps such a banner among
/// those shown for that reason, and folding it would hide the words being written.
enum BannerStackModel {
  struct Layout: Equatable {
    var full: [Zeno_Banner]
    var folded: [Zeno_Banner]
    /// Banners the core holds back beyond the ones it shows.
    var others: Int

    /// "2 more, from cactus and lynx", or nil when nothing is folded.
    var summary: String? {
      let count = folded.count + others
      guard count > 0 else { return nil }
      var names: [String] = []
      for banner in folded {
        let name = banner.author.isEmpty ? banner.group : banner.author
        if !names.contains(name) { names.append(name) }
      }
      var from = ""
      switch (names.count, others) {
      case (0, _): break
      case (1, 0): from = names[0]
      case (_, 0): from = names.dropLast().joined(separator: ", ") + " and " + names.last!
      default:
        from = names.joined(separator: ", ") + " and \(others) other\(others == 1 ? "" : "s")"
      }
      return from.isEmpty ? "\(count) more" : "\(count) more, from \(from)"
    }
  }

  static func layout(
    banners: [Zeno_Banner], others: Int, keeps: (Zeno_Banner) -> Bool, expanded: Bool
  ) -> Layout {
    guard !expanded else { return Layout(full: banners, folded: [], others: others) }
    var full: [Zeno_Banner] = []
    var folded: [Zeno_Banner] = []
    for (index, banner) in banners.enumerated() {
      if index == 0 || keeps(banner) { full.append(banner) } else { folded.append(banner) }
    }
    return Layout(full: full, folded: folded, others: others)
  }
}

/// Which pane an author's callsign is in this window, and what its agent is doing, so a banner's
/// avatar is the one the conversation draws for the same agent.
struct BannerAuthor: Equatable {
  let paneID: String
  let state: String?

  /// The one pane in `roster` whose callsign is `callsign`; nil when none is, or when two are,
  /// since a banner cannot say which of two was meant and the name's own color is the safer
  /// answer than another agent's.
  static func find(callsign shown: String, roster: Roster, agents: [PaneKey: PaneAgent]) -> Self? {
    let callsign = name(in: shown)
    guard !callsign.isEmpty else { return nil }
    let named = roster.panes.filter { $0.callsign == callsign }
    guard named.count == 1, let pane = named.first else { return nil }
    return BannerAuthor(paneID: pane.key.pane, state: agents[pane.key]?.state)
  }
}

extension BannerAuthor {
  /// The participant behind a banner's author text, which the core words for reading: a post from
  /// a program says "otter via dashboard", and Zeno's own is "Zeno".
  static func name(in shown: String) -> String {
    shown.components(separatedBy: " via ").first ?? shown
  }

  static func isZeno(_ shown: String) -> Bool {
    name(in: shown).drop(while: { $0 == "@" }).lowercased() == "zeno"
  }
}

/// What a banner's header says it is from and in, which depends on whether the conversation is
/// one with a single agent (`OneToOne.name`).
enum BannerCaption {
  /// The bold name, and the words after it when there are any.
  ///
  /// A one-to-one conversation is named after its agent rather than as `human+otter`: a message
  /// from that agent needs nothing after its name, one from somebody else (Zeno) says whose
  /// conversation it is, and a banner that could not fetch its message names the agent.
  static func make(author: String, conversation: String?, group: String) -> (
    title: String, suffix: String?
  ) {
    guard let conversation else {
      return author.isEmpty ? (group, nil) : (author, "in \(group)")
    }
    if author.isEmpty { return (conversation, nil) }
    let theAgent = BannerAuthor.name(in: author) == conversation
    return (author, theAgent ? nil : "in \(conversation)")
  }
}

/// What a window knows of its banners' authors and conversations, which changes when its agents'
/// states and panes do: the stack redraws when a lookup result has.
@MainActor
final class BannerAuthors: ObservableObject {
  @Published private(set) var revision = 0
  private var held: [String: BannerAuthor?] = [:]
  private var conversations: [String: String?] = [:]

  /// Looks each banner's author and conversation up again, and says so to the stack when any
  /// answer moved.
  func refresh(
    banners: [Zeno_Banner], identify: (String) -> BannerAuthor?,
    conversation: (String, String) -> String? = { _, _ in nil }
  ) {
    let fresh = Dictionary(
      banners.map { ($0.author, identify($0.author)) }, uniquingKeysWith: { first, _ in first })
    let named = Dictionary(
      banners.map {
        (BannerBoard.key(daemon: $0.daemonID, group: $0.group), conversation($0.daemonID, $0.group))
      }, uniquingKeysWith: { first, _ in first })
    guard fresh != held || named != conversations else { return }
    held = fresh
    conversations = named
    revision += 1
  }
}

/// The banners past the first as one line. Show draws them in full; with none of them shown, it
/// opens the oldest conversation, as the count of unshown ones always did.
struct FoldedBannersLine: View {
  let summary: String
  var widthPt = BannerHost.width
  let show: () -> Void

  @Environment(\.paneLook) private var look

  var body: some View {
    HStack(spacing: 8) {
      Text(summary).foregroundStyle(look.dimText).lineLimit(1)
      Spacer(minLength: 0)
      Button("Show", action: show).buttonStyle(.link)
    }
    .font(.callout)
    .padding(.horizontal, 10)
    .padding(.vertical, 6)
    .frame(width: widthPt)
    .background(look.background)
    .overlay(alignment: .leading) { Rectangle().fill(look.accent).frame(width: 3) }
    .clipShape(RoundedRectangle(cornerRadius: OverlayCardChrome.cornerRadius))
  }
}

/// What holds the keyboard inside a banner: its reply field, or one of its question's answers.
enum BannerFocus: Hashable {
  case reply
  case answer(Int)
}

/// A banner's parts from the top, within a height: the message and its answers scroll in the room
/// the other parts leave, and the line saying the message goes on is there while any of it is cut.
///
/// The height is the smaller of `limitPt` and what the card is given, which the core cuts to the
/// window.
struct BannerColumn: Layout {
  enum Part: LayoutValueKey {
    case fixed, message, goesOn, answers
    static let defaultValue = Part.fixed
  }

  var limitPt: CGFloat = .infinity
  /// The message goes on in the conversation, however much of it is drawn here.
  var continues = false

  static let spacingPt: CGFloat = 6
  static let leastMessagePt: CGFloat = 40
  static let leastAnswersPt: CGFloat = 28

  struct Share: Equatable {
    var messagePt: CGFloat
    var answersPt: CGFloat
    /// Whether the line saying that the message goes on is drawn.
    var saysItGoesOn: Bool
  }

  /// What the message and the answers get of `roomPt`, which the line that the message goes on,
  /// `linePt` with its gap, comes out of when it is drawn. The message gives way first, down to a
  /// couple of lines, since the answers are what the person has to reach.
  static func share(
    messagePt: CGFloat, answersPt: CGFloat, linePt: CGFloat, roomPt: CGFloat, continues: Bool
  ) -> Share {
    func share(roomPt: CGFloat, saysItGoesOn: Bool) -> Share {
      let answers = min(answersPt, max(leastAnswersPt, roomPt - min(messagePt, leastMessagePt)))
      return Share(
        messagePt: max(0, min(messagePt, roomPt - answers)), answersPt: answers,
        saysItGoesOn: saysItGoesOn)
    }
    let whole = share(roomPt: roomPt, saysItGoesOn: false)
    guard continues || whole.messagePt < messagePt else { return whole }
    return share(roomPt: roomPt - linePt, saysItGoesOn: true)
  }

  /// Each part's height at `width`; nil for a line that is not drawn.
  private func heights(_ parts: Subviews, width: CGFloat?, within givenPt: CGFloat?) -> [CGFloat?] {
    let whole = parts.map { $0.sizeThatFits(ProposedViewSize(width: width, height: nil)).height }
    let kinds = parts.map { $0[Part.self] }
    func total(_ part: Part) -> CGFloat {
      zip(kinds, whole).reduce(0) { $1.0 == part ? $0 + $1.1 : $0 }
    }
    let alwaysDrawn = kinds.filter { $0 != .goesOn }.count
    let taken = total(.fixed) + Self.spacingPt * CGFloat(max(0, alwaysDrawn - 1))
    let share = Self.share(
      messagePt: total(.message), answersPt: total(.answers),
      linePt: total(.goesOn) + Self.spacingPt, roomPt: min(limitPt, givenPt ?? .infinity) - taken,
      continues: continues)
    return zip(kinds, whole).map { kind, height -> CGFloat? in
      switch kind {
      case .fixed: return height
      case .message: return share.messagePt
      case .answers: return share.answersPt
      case .goesOn: return share.saysItGoesOn ? height : nil
      }
    }
  }

  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
    let drawn = heights(subviews, width: proposal.width, within: proposal.height).compactMap { $0 }
    let width =
      proposal.width ?? subviews.map { $0.sizeThatFits(.unspecified).width }.max() ?? 0
    return CGSize(
      width: width, height: drawn.reduce(0, +) + Self.spacingPt * CGFloat(max(0, drawn.count - 1)))
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) {
    var y = bounds.minY
    let heights = heights(subviews, width: bounds.width, within: proposal.height)
    for (part, height) in zip(subviews, heights) {
      guard let height else {
        // A layout has to place every part, and the card clips what is past its edge.
        part.place(at: CGPoint(x: bounds.maxX + 10_000, y: bounds.minY), proposal: .zero)
        continue
      }
      part.place(
        at: CGPoint(x: bounds.minX, y: y),
        proposal: ProposedViewSize(width: bounds.width, height: height))
      y += height + Self.spacingPt
    }
  }
}

struct BannerCard: View {
  let banner: Zeno_Banner
  @ObservedObject var board: BannerBoard
  /// The author's pane in this window, when the callsign names one.
  var author: BannerAuthor?
  /// The agent's name when this banner is in a conversation with that one agent.
  var conversation: String?
  let onSend: () -> Void
  let onLeave: () -> Void
  let endComposition: () -> Bool
  /// How tall the card may be before its message scrolls, so that every banner in the stack fits
  /// the window.
  var limitPt: CGFloat = .infinity
  var widthPt = BannerHost.width
  @FocusState private var focus: BannerFocus?
  @Environment(\.paneLook) private var look

  static let paddingPt: CGFloat = 10

  var body: some View {
    HStack(alignment: .top, spacing: 8) {
      AvatarView(
        name: shownAuthor,
        color: IdentityColor.color(
          paneID: author?.paneID ?? "", name: BannerAuthor.name(in: banner.author),
          isZeno: BannerAuthor.isZeno(banner.author)),
        state: author?.state)
      content
    }
    .padding(Self.paddingPt)
    .frame(width: widthPt, alignment: .leading)
    .background(look.background)
    .overlay(alignment: .leading) {
      // A banner is a message to the person, which the conversation marks with the same bar.
      Rectangle().fill(look.accent).frame(width: 3)
    }
    .clipShape(RoundedRectangle(cornerRadius: OverlayCardChrome.cornerRadius))
  }

  private var caption: (title: String, suffix: String?) {
    BannerCaption.make(author: banner.author, conversation: conversation, group: banner.group)
  }

  private var shownAuthor: String { caption.title }

  private var content: some View {
    BannerColumn(limitPt: limitPt - 2 * Self.paddingPt, continues: banner.more) {
      header
      ScrollView(.vertical) {
        messageBody.frame(maxWidth: .infinity, alignment: .leading)
      }
      .layoutValue(key: BannerColumn.Part.self, value: .message)
      Text("More in the conversation")
        .font(.caption)
        .foregroundStyle(look.dimText)
        // A reader hears all of a message that is only cut.
        .accessibilityHidden(!banner.more)
        .layoutValue(key: BannerColumn.Part.self, value: .goesOn)
      if !banner.answers.isEmpty {
        ScrollView(.vertical) {
          AnswerButtons(
            answers: banner.answers, picked: banner.hasPicked ? Int(banner.picked) : nil,
            recommended: banner.hasRecommended ? Int(banner.recommended) : nil,
            enabled: banner.replyable && !board.pending(banner), focus: $focus,
            focusing: { .answer($0) },
            onPick: { board.pick($0, in: banner) }, onTabOut: { _ in focus = .reply }
          )
        }
        .onKeyPress(phases: .down) { press in
          guard board.sends(press) else { return .ignored }
          onSend()
          return .handled
        }
        .onExitCommand { onLeave() }
        .layoutValue(key: BannerColumn.Part.self, value: .answers)
      }
      if !banner.waitingAuthor.isEmpty {
        Text("\(banner.waitingAuthor) wrote since")
          .font(.caption)
          .foregroundStyle(look.dimText)
      }
      if banner.replyable || banner.sent.state == .refused || banner.sent.state == .unknown {
        BannerReplyField(
          banner: banner, board: board, focus: $focus, onSend: onSend, onLeave: onLeave,
          endComposition: endComposition)
      }
      outcome
    }
    .onChange(of: focus) { _, focus in
      // The menu's Send Message sends from whichever banner holds the keyboard, answer or field.
      let key = BannerBoard.key(daemon: banner.daemonID, group: banner.group)
      if focus != nil {
        board.focused = key
      } else if board.focused == key {
        board.focused = nil
      }
    }
  }

  /// A narrower banner leaves out the time and the conversation, so that its author's name fits.
  private var hasFullWidth: Bool { widthPt >= BannerHost.width }

  private var header: some View {
    HStack(spacing: 6) {
      // Who wrote it, then which conversation: "linen in human+linen".
      Text(shownAuthor).bold().lineLimit(1).help(shownAuthor)
      if let suffix = caption.suffix, hasFullWidth {
        Text(suffix).foregroundStyle(look.dimText).lineLimit(1).layoutPriority(-1)
      }
      TagView(text: "To you", foreground: look.accent, fill: look.raised)
      Spacer()
      if banner.atMs > 0, hasFullWidth {
        Text(BannerTime.shown(atMs: banner.atMs))
          .font(.caption)
          .monospacedDigit()
          .foregroundStyle(look.dimText)
          .lineLimit(1)
          .fixedSize()
          .help(BannerTime.exact(atMs: banner.atMs))
      }
      if !banner.aboutPane.isEmpty {
        Button(action: { board.focusPane(in: banner) }) {
          Text(banner.aboutPaneLabel).lineLimit(1)
        }
        .buttonStyle(.link)
        .help("Focus pane")
      }
      Button(banner.helpersOf.isEmpty ? "Open" : "Show Helpers") { board.activate(banner) }
        .buttonStyle(.link)
        .fixedSize()
        .help(banner.helpersOf.isEmpty ? "Open the conversation" : "Bring the helpers forward")
      if board.dismissable(banner) {
        Button(action: { board.dismiss(banner) }) { Image(systemName: "xmark") }
          .buttonStyle(.plain)
          .foregroundStyle(look.dimText)
          .help("Dismiss, leaving the message unread")
      }
    }
  }

  @ViewBuilder private var messageBody: some View {
    if !banner.unloaded.isEmpty {
      let from = banner.from.joined(separator: ", ")
      let count = banner.count == 1 ? "1 message" : "\(banner.count) messages"
      Text("\(count) for you\(from.isEmpty ? "" : " from \(from)"). \(banner.unloaded)")
        .foregroundStyle(look.dimText)
        .fixedSize(horizontal: false, vertical: true)
    } else {
      MarkdownBlocksView(blocks: banner.body)
    }
  }

  @ViewBuilder private var outcome: some View {
    switch board.pending(banner) ? Zeno_PostOutcome.State.pending : banner.sent.state {
    case .pending:
      Text("Sending…").font(.caption).foregroundStyle(look.dimText)
    case .refused:
      Text("Not sent: \(banner.sent.said)")
        .font(.caption).foregroundStyle(look.alert)
        .fixedSize(horizontal: false, vertical: true)
    case .unknown:
      Text("Perhaps sent: \(banner.sent.said)")
        .font(.caption).foregroundStyle(look.warning)
        .fixedSize(horizontal: false, vertical: true)
    default:
      EmptyView()
    }
  }
}

/// Where the human writes a reply. Sends on the core's `send_message` chord, matched here rather
/// than by the menu so the chord still reaches a pane when this field is not holding the keyboard.
struct BannerReplyField: View {
  let banner: Zeno_Banner
  @ObservedObject var board: BannerBoard
  var focus: FocusState<BannerFocus?>.Binding
  let onSend: () -> Void
  let onLeave: () -> Void
  let endComposition: () -> Bool

  @Environment(\.paneLook) private var look

  /// The answer picked from the banner's question, shown beside what is written.
  private var picked: String? {
    guard banner.hasPicked, banner.answers.indices.contains(Int(banner.picked)) else { return nil }
    return banner.answers[Int(banner.picked)]
  }

  var body: some View {
    let text = Binding(get: { board.reply(for: banner) }, set: { board.setReply($0, for: banner) })
    VStack(alignment: .leading, spacing: 4) {
      if let picked {
        HStack(spacing: 4) {
          Text("Answer: \(picked)").bold()
          Button(action: { board.unpick(banner) }) { Image(systemName: "xmark.circle.fill") }
            .buttonStyle(.plain)
            .foregroundStyle(look.dimText)
            .disabled(board.pending(banner))
            .help("Take the answer back")
        }
        .font(.callout)
      }
      field(text)
    }
  }

  private func field(_ text: Binding<String>) -> some View {
    HStack(alignment: .bottom, spacing: 6) {
      TextEditor(text: text)
        .font(.body)
        .scrollContentBackground(.hidden)
        .frame(minHeight: 22, maxHeight: 88)
        .fixedSize(horizontal: false, vertical: true)
        .padding(4)
        .background(look.raised)
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(look.rule))
        .overlay(alignment: .topLeading) {
          if text.wrappedValue.isEmpty {
            Text(
              picked == nil ? "Reply to \(banner.author)" : "Add a note, or send the answer alone"
            )
            .foregroundStyle(look.dimText)
            .padding(.horizontal, 9)
            .padding(.vertical, 4)
            .allowsHitTesting(false)
          }
        }
        .onKeyPress(phases: .down) { press in
          // Esc while composing ends the composition and nothing else (MIP-9, section 7). Done
          // here rather than left to the input method, since one that does not take Esc - a
          // dead key's accent waiting for its letter, or none at all - would strand it.
          if press.key == .escape, endComposition() { return .handled }
          if press.key == .tab, !press.modifiers.contains(.shift), !banner.answers.isEmpty,
            banner.replyable
          {
            focus.wrappedValue = .answer(0)
            return .handled
          }
          guard board.sends(press) else { return .ignored }
          onSend()
          return .handled
        }
        // Only an Esc with nothing being composed reaches this: the key press above took the
        // others.
        .onExitCommand { onLeave() }
        .disabled(board.pending(banner))
        .focused(focus, equals: .reply)
      let sendable = BannerBoard.canSend(text: text.wrappedValue, picked: picked != nil)
      // The chord that sends, on a cap, is the send button: it says what to press and can be
      // clicked.
      Button(action: onSend) {
        ChordCap(text: BannerReplyField.chord(board.sendChord))
          .opacity(sendable ? 1 : 0.5)
      }
      .buttonStyle(.plain)
      .disabled(board.pending(banner) || !banner.replyable || !sendable)
      .help("Send (\(BannerReplyField.chord(board.sendChord)))")
    }
  }

  static func flags(_ modifiers: EventModifiers) -> NSEvent.ModifierFlags {
    var flags: NSEvent.ModifierFlags = []
    if modifiers.contains(.shift) { flags.insert(.shift) }
    if modifiers.contains(.control) { flags.insert(.control) }
    if modifiers.contains(.option) { flags.insert(.option) }
    if modifiers.contains(.command) { flags.insert(.command) }
    return flags
  }

  static func chord(_ binding: Core.Binding?) -> String {
    guard let binding else { return "unbound" }
    let spelled = Shortcuts.spell(binding)
    return spelled.isEmpty ? "unbound" : spelled
  }
}

extension Zeno_Banner {
  /// Which group's banner this is, and which message it shows: a banner moving on to a newer
  /// message is drawn afresh, field and all.
  var identity: String { "\(daemonID)/\(group)#\(seq)" }
}

/// One window's message cards, and the only thing outside this file that knows banners exist.
/// Drawn by the window's overlay host while its window is the main one.
@MainActor
public final class BannerHost: MessageCards {
  /// How wide a banner is in a window with the room for it.
  static let width: CGFloat = 380
  static let moreID = "msg.more"

  let board: BannerBoard
  /// The window's overlay host, which places and draws the cards.
  weak var overlays: OverlayHost? {
    didSet { overlays?.messages = isShown ? self : nil }
  }
  private(set) var isShown = false
  /// Whether the person pressed Show on the folded line, which draws every banner in full until
  /// the stack empties.
  var expanded = false
  private var watching: AnyCancellable?
  private var changeQueued = false

  /// Gives the keyboard back to the window's pane.
  var onLeave: (() -> Void)?

  /// Finds the pane an author's callsign names among this window's, for the avatar's color and
  /// state.
  var identify: (String) -> BannerAuthor? = { _ in nil } {
    didSet { refreshAuthors() }
  }

  /// Names the agent a group is a conversation with, when this window has its pane.
  var conversationName: (String, String) -> String? = { _, _ in nil } {
    didSet { refreshAuthors() }
  }

  /// Looks the banners' authors and conversations up again after this window's agents, panes or
  /// groups changed, and redraws the cards when an answer moved.
  func refreshAuthors() {
    let before = authors.revision
    authors.refresh(banners: board.banners, identify: identify, conversation: conversationName)
    if authors.revision != before { changed() }
  }
  let authors = BannerAuthors()

  /// Opens a link in a banner's message, with its daemon and group, by the window's link policy.
  var onLink: ((URL, String, String) -> Void)?

  init(board: BannerBoard = .shared) {
    self.board = board
    watching = board.objectWillChange.sink { [weak self] _ in
      MainActor.assumeIsolated { self?.changeSoon() }
    }
  }

  func show(_ shown: Bool) {
    guard shown != isShown else { return }
    isShown = shown
    overlays?.messages = shown ? self : nil
  }

  /// The board changes before its new value is readable, so the cards are rebuilt once on the
  /// run loop's next turn, however many changes arrive in this one.
  private func changeSoon() {
    guard !changeQueued else { return }
    changeQueued = true
    RunLoop.main.perform(inModes: [.common]) { [weak self] in
      MainActor.assumeIsolated {
        self?.changeQueued = false
        self?.changed()
      }
    }
  }

  /// How tall each banner may be, so that `full` banners and the summary line fit in `roomPt`:
  /// the core folds a message card that does not fit, and the one folded would be one the person
  /// cannot reach.
  static func cardLimit(roomPt: CGFloat, full: Int, summary: Bool) -> CGFloat {
    guard full > 0, roomPt > 0 else { return .infinity }
    let marginsPt: CGFloat = 2 * 16
    let gapPt: CGFloat = 8
    let summaryPt: CGFloat = summary ? 36 + gapPt : 0
    let cards = CGFloat(full)
    return ((roomPt - marginsPt - summaryPt - gapPt * (cards - 1)) / cards).rounded(.down)
  }

  /// Draws the board's banners again now.
  func changed() {
    if board.banners.isEmpty { expanded = false }
    guard isShown else { return }
    overlays?.messagesChanged()
  }

  /// The cards in stack order: the first banner in full and those that must stay so, then one
  /// line for the rest.
  var messageCards: [MessageCard] {
    let layout = BannerStackModel.layout(
      banners: board.banners, others: board.folded, keeps: board.keeps, expanded: expanded)
    let room = overlays?.messageRoom
    let widthPt = min(Self.width, room?.width ?? Self.width)
    let limitPt = Self.cardLimit(
      roomPt: room?.height ?? 0, full: layout.full.count,
      summary: layout.summary != nil)
    var cards = layout.full.map { banner in
      MessageCard(
        id: Self.id(of: banner),
        title: "Message from \(banner.author.isEmpty ? banner.group : banner.author)",
        view: AnyView(
          BannerCard(
            banner: banner, board: board, author: identify(banner.author),
            conversation: conversationName(banner.daemonID, banner.group),
            onSend: { [weak self] in self?.send(banner) },
            onLeave: { [weak self] in self?.onLeave?() },
            endComposition: { [weak self] in self?.endComposition() ?? false },
            limitPt: limitPt, widthPt: widthPt
          )
          .environment(
            \.openURL,
            OpenURLAction { [weak self] url in
              self?.onLink?(url, banner.daemonID, banner.group)
              return .handled
            }
          )
          .inPaneLook()))
    }
    if let summary = layout.summary {
      let folded = !layout.folded.isEmpty
      cards.append(
        MessageCard(
          id: Self.moreID, title: summary,
          view: AnyView(
            FoldedBannersLine(
              summary: summary, widthPt: widthPt,
              show: { [weak self] in
                guard let self else { return }
                if folded {
                  expanded = true
                  changed()
                } else if let oldest = board.oldest {
                  board.core.open(oldest.daemonID, oldest.group)
                }
              }
            ).inPaneLook())))
    }
    return cards
  }

  func messageCard(_ id: String, shown: Bool) {
    guard shown, let banner = board.banners.first(where: { Self.id(of: $0) == id }) else { return }
    board.present(banner)
  }

  func leaveMessageCard() { onLeave?() }

  static func id(of banner: Zeno_Banner) -> String { "msg.\(banner.identity)" }

  /// Whether a reply field or answer of these cards holds the keyboard. While it is being typed
  /// in, what AppKit calls first responder is a text view inside a card's hosting view.
  var holdsKeyboard: Bool {
    guard isShown, let id = overlays?.focusedCard else { return false }
    return id.hasPrefix("msg.")
  }

  /// Ends an input method's composition in the reply field holding the keyboard, discarding what
  /// was being composed, as Esc does in a composing input method. False when nothing was being
  /// composed.
  func endComposition() -> Bool {
    guard holdsKeyboard else { return false }
    return overlays?.endComposition() ?? false
  }

  /// Sends the reply in the banner whose field holds the keyboard: the menu's Send Message.
  func sendFocused() {
    guard holdsKeyboard,
      let banner = board.banners.first(where: {
        BannerBoard.key(daemon: $0.daemonID, group: $0.group) == board.focused
      })
    else { return }
    send(banner)
  }

  /// Sends the reply in `banner`. A field is disabled while its reply is on its way, which leaves
  /// the keyboard with nothing, so one that held it gives it back to the pane here.
  func send(_ banner: Zeno_Banner) {
    let heldKeyboard = isShown && overlays?.focusedCard == Self.id(of: banner)
    if board.send(banner), heldKeyboard { onLeave?() }
  }
}
