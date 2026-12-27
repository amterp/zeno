import AppKit
import SwiftUI
import Testing

@testable import ZenoMac

// What the restyled conversation takes from the palette and the roster. How it looks is judged by
// rendering it; these hold the parts that could be wrong without anybody seeing.

@MainActor
@Suite("the conversation's look")
struct ConversationLookTests {
  private func member(_ name: String, pane: String) -> Zeno_ConversationMember {
    var member = Zeno_ConversationMember()
    member.name = name
    member.shown = name
    member.liveness = .alive
    member.daemonID = "local"
    member.paneID = pane
    return member
  }

  @Test("a member's keys are the ones the roster gives its pane, as the agent list draws them")
  func chordsFromTheRoster() {
    let there = PaneKey(daemon: "local", pane: "w1:p2")
    let elsewhere = PaneKey(daemon: "local", pane: "w1:p9")
    let panes = [
      Roster.Pane(
        key: there, place: 2, tabPress: 2, press: 3, label: "otter", subtitle: "", givenName: "",
        onScreen: true, directory: ""),
      Roster.Pane(
        key: elsewhere, place: 3, tabPress: 1, press: 1, label: "lynx", subtitle: "",
        givenName: "", onScreen: true, directory: ""),
    ]
    let tab = Roster.Tab(
      id: "w1:t1", daemons: ["local"], place: 1, press: 0, armed: false, label: "t",
      onScreen: true, folded: false, panes: panes)
    let roster = Roster(tabs: [tab], machines: [], numbering: .panes)
    var changed = Zeno_ConversationMembersChanged()
    changed.members = [member("otter", pane: "w1:p2"), member("linen", pane: "")]

    let members = ConversationMembers()
    members.apply(changed, agents: [:], roster: roster)

    #expect(members.chords[there] == ConversationMembers.Chord(first: 2, second: 3))
    #expect(members.chords[elsewhere] == nil, "only a member's keys are kept")
  }

  @Test("an avatar shows the first letter or digit of a name, past any leading @")
  func initials() {
    #expect(AvatarView.initial(of: "otter") == "O")
    #expect(AvatarView.initial(of: "@human") == "H")
    #expect(AvatarView.initial(of: "9lives") == "9")
    #expect(AvatarView.initial(of: "") == "?")
  }

  @Test("the message box types in the terminal's text color, not the Mac's")
  func fieldColor() throws {
    defer { PaneAppearance.adopt(chrome: .none) }
    PaneAppearance.adopt(chrome: .none, pane: .init(background: "#fdf6e3", foreground: "#073642"))
    PaneLookBoard.shared.refresh()
    let host = ConversationHost(requests: ConversationRecorder().requests)
    let container = NSView(frame: NSRect(x: 0, y: 0, width: 900, height: 560))
    host.show(ConversationGroup(daemon: "local", group: "g")) { view in
      view.frame = container.bounds
      container.addSubview(view)
    }
    let window = NSWindow(
      contentRect: container.bounds, styleMask: [.titled], backing: .buffered, defer: false)
    window.contentView = container
    container.layoutSubtreeIfNeeded()
    RunLoop.current.run(until: Date().addingTimeInterval(0.3))

    let hosting = try #require(host.hosting)
    let field = try #require(ConversationHost.field(in: hosting))
    #expect(field.textColor == PaneLookBoard.shared.look.surface.text.color)
  }

  /// A window tiled to part of the screen is resized by moving its frame, and a conversation
  /// pane in it can end up narrower than the members column beside a readable thread. Whatever
  /// the width, everything drawn has to stay inside the pane, rather than being laid out wider and
  /// cut off at its edges (kan a_33sdtDvfx).
  @Test("a conversation fits a window resized narrower than its longest line")
  func fitsAResizedWindow() throws {
    let wide = NSRect(x: 0, y: 0, width: 1400, height: 700)
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "kayak"),
      requests: ConversationRecorder().requests)
    pane.frame = wide
    pane.autoresizingMask = [.width, .height]
    let container = NSView(frame: wide)
    container.addSubview(pane)
    let window = NSWindow(
      contentRect: wide, styleMask: [.titled, .resizable], backing: .buffered, defer: false)
    window.contentView = container

    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "kayak"
    var row = Zeno_ConversationRow()
    row.message.seq = 1
    row.message.atMs = 1_700_000_000_000
    row.message.author = "otter"
    var run = Zeno_MarkdownRun()
    run.text =
      "A path with no break in it: /" + String(repeating: "deeply-nested-directory/", count: 40)
    var paragraph = Zeno_MarkdownParagraph()
    paragraph.runs = [run]
    var prose = Zeno_MarkdownBlock()
    prose.paragraph = paragraph
    row.message.body = [prose, wideTable()]
    changed.rows = [row]
    pane.host.thread.apply(changed)
    var members = Zeno_ConversationMembersChanged()
    members.members = [member("otter", pane: "w1:p2"), member("linen", pane: "w1:p3")]
    pane.host.members.apply(members, agents: [:], roster: Roster(tabs: [], machines: []))
    container.layoutSubtreeIfNeeded()
    RunLoop.current.run(until: Date().addingTimeInterval(0.3))

    for width in [600.0, 300.0] {
      window.setFrame(
        window.frameRect(forContentRect: NSRect(x: 0, y: 0, width: width, height: 700)),
        display: true)
      container.layoutSubtreeIfNeeded()
      RunLoop.current.run(until: Date().addingTimeInterval(0.3))

      let hosting = try #require(pane.host.hosting)
      #expect(abs(pane.frame.width - width) < 0.5)
      #expect(hosting.frame.width == pane.bounds.width, "at \(width), as wide as its pane")
      for drawn in hosting.subviews where !drawn.isHidden {
        #expect(
          drawn.frame.minX >= -0.5 && drawn.frame.maxX <= hosting.bounds.maxX + 0.5,
          "at \(width), \(type(of: drawn)) at \(drawn.frame) runs past the pane's edge")
      }
    }
  }

  /// Wider than any pane here with each cell on one line.
  private func wideTable() -> Zeno_MarkdownBlock {
    func row(_ cells: [String]) -> Zeno_MarkdownTableRow {
      .with { row in
        row.cells = cells.map { text in .with { $0.runs = [.with { $0.text = text }] } }
      }
    }
    let long = "a sentence long enough that no column could show it whole on a single line"
    return .with {
      $0.table = .with {
        $0.rows = [
          row(["Name", "Count", "Why", "Next"]), row(["Alpha", "7", long, long]),
          row(["Beta", "12", long, ""]),
        ]
      }
    }
  }

  /// Between 36 and 54 points wide, SwiftUI laid a thread out again on every frame, until AppKit
  /// ended the app for it. A window in a test draws no frames, so this holds the width instead.
  @Test("a pane too narrow to read cuts its thread off", arguments: [24.0, 48])
  func threadIsCutOffInASliver(width: Double) throws {
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "kayak"),
      requests: ConversationRecorder().requests)
    pane.frame = NSRect(x: 0, y: 0, width: width, height: 572)
    let container = NSView(frame: NSRect(x: 0, y: 0, width: 960, height: 572))
    container.addSubview(pane)
    let window = NSWindow(
      contentRect: container.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.contentView = container
    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "kayak"
    var row = Zeno_ConversationRow()
    row.message.seq = 1
    row.message.author = "otter"
    row.message.body = [wideTable()]
    changed.rows = [row]
    pane.host.thread.apply(changed)
    container.layoutSubtreeIfNeeded()
    RunLoop.current.run(until: Date().addingTimeInterval(0.3))

    let hosting = try #require(pane.host.hosting)
    let field = try #require(ConversationHost.field(in: hosting))
    let thread = try #require(scrollViews(in: hosting).first { !field.isDescendant(of: $0) })
    #expect(hosting.frame.width == pane.bounds.width)
    #expect(thread.frame.width >= 100, "the thread is squeezed into the pane")
    #expect(
      field.convert(field.bounds, to: pane).maxX <= pane.bounds.maxX,
      "what is typed runs past the pane's edge")
  }

  @Test(
    "a narrow conversation keeps Recommended on one line from 160 pt wide",
    arguments: [120.0, 200.0])
  func recommendedLabelStaysOnOneLine(width: Double) throws {
    struct Probe: View {
      @FocusState var focus: Int?
      let width: Double
      var body: some View {
        AnswerButtons(
          answers: ["Keep the current daemon and migrate later", "Start fresh"],
          picked: nil, recommended: 0, enabled: true, focus: $focus, focusing: { $0 },
          onPick: { _ in }, onTabOut: { _ in }
        )
        .frame(width: width)
        .inPaneLook(PaneLookBoard.shared)
      }
    }
    let host = NSHostingView(rootView: Probe(width: width))
    host.frame = NSRect(x: 0, y: 0, width: width, height: 200)
    let window = NSWindow(
      contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
    window.contentView = host
    host.layoutSubtreeIfNeeded()
    RunLoop.current.run(until: Date().addingTimeInterval(0.2))

    let recommended = host.descendants(NSTextField.self).first { $0.stringValue == "Recommended" }
    if let recommended {
      #expect(recommended.frame.height < 24, "at \(width), got \(recommended.frame)")
      #expect(recommended.frame.maxX <= width + 0.5, "at \(width), got \(recommended.frame)")
    }
    let fitting = host.fittingSize
    #expect(fitting.width <= width + 1, "at \(width), fitting width was \(fitting.width)")
    #expect(
      fitting.height > 40 && fitting.height < 140,
      "at \(width), fitting height was \(fitting.height)")
  }

  @Test("a narrow and short conversation still shows messages")
  func narrowAndShortSplitShowsMessages() throws {
    let size = NSRect(x: 0, y: 0, width: 200, height: 240)
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: "local", group: "kayak"),
      requests: ConversationRecorder().requests)
    pane.frame = size
    let window = NSWindow(
      contentRect: size, styleMask: [.titled], backing: .buffered, defer: false)
    window.contentView = pane

    var changed = Zeno_ConversationChanged()
    changed.daemonID = "local"
    changed.group = "kayak"
    changed.header.title = "kayak"
    changed.header.againstLabel = "When idle"
    var row = Zeno_ConversationRow()
    row.message.seq = 1
    row.message.author = "otter"
    row.message.body = [.with { $0.paragraph.runs = [.with { $0.text = "Ready to ship." }] }]
    changed.rows = [row]
    pane.host.thread.apply(changed)
    pane.layoutSubtreeIfNeeded()
    RunLoop.current.run(until: Date().addingTimeInterval(0.3))

    let rect = try #require(pane.host.thread.messageRects[1], "message should be visible")
    #expect(rect.height >= 16, "visible message height was \(rect.height)")
  }

  private func size(of view: some View) -> CGSize {
    NSHostingView(rootView: view.inPaneLook(PaneLookBoard.shared)).fittingSize
  }

  @Test("a list's number is drawn as it was written, with no thousands separator")
  func listNumbersKeepTheirDigits() {
    func list(from start: UInt64) -> MarkdownBlocksView {
      var item = Zeno_MarkdownItem()
      item.blocks = [Self.prose("That was the year.")]
      var block = Zeno_MarkdownBlock()
      block.list.numbered = true
      block.list.start = start
      block.list.items = [item]
      return MarkdownBlocksView(blocks: [block])
    }
    let added = size(of: list(from: 2000)).width - size(of: list(from: 200)).width
    let digit = size(of: Text(verbatim: "2000.")).width - size(of: Text(verbatim: "200.")).width
    #expect(abs(added - digit) <= 1)
  }

  @Test("a quote is set in behind a bar, and a quote inside it further")
  func quotesAreSetIn() {
    let words = Self.prose("Ship it on Friday.")
    func quoted(_ blocks: [Zeno_MarkdownBlock]) -> Zeno_MarkdownBlock {
      var block = Zeno_MarkdownBlock()
      block.quote.blocks = blocks
      return block
    }
    let plain = size(of: MarkdownBlocksView(blocks: [words]))
    let once = size(of: MarkdownBlocksView(blocks: [quoted([words])]))
    let twice = size(of: MarkdownBlocksView(blocks: [quoted([quoted([words])])]))
    #expect(once.width - plain.width == MarkdownBlocksView.quoteIndentPt)
    #expect(twice.width - once.width == MarkdownBlocksView.quoteIndentPt)
    #expect(twice.height == plain.height)
    #expect(MarkdownBlocksView.quoteBarWidthPt < MarkdownBlocksView.quoteIndentPt)
  }

  private static func prose(_ text: String) -> Zeno_MarkdownBlock {
    var run = Zeno_MarkdownRun()
    run.text = text
    var block = Zeno_MarkdownBlock()
    block.paragraph.runs = [run]
    return block
  }

  @Test("a code block draws without language hyphenation when wrapping long tokens")
  func codeBlockDisablesHyphenation() throws {
    let sample = "https://example.com/very_long_unbroken_identifier_for_testing_wrapping"
    var code = Zeno_MarkdownBlock()
    code.code.text = sample

    func renderPNG<V: View>(_ content: V, width: CGFloat = 180, height: CGFloat = 120) throws
      -> Data
    {
      let host = NSHostingView(
        rootView:
          content
          .frame(width: width, height: height, alignment: .topLeading)
          .inPaneLook(PaneLookBoard.shared))
      host.frame = NSRect(x: 0, y: 0, width: width, height: height)
      let window = NSWindow(
        contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
      window.contentView = host
      host.layoutSubtreeIfNeeded()
      RunLoop.current.run(until: Date().addingTimeInterval(0.1))
      let rep = try #require(host.bitmapImageRepForCachingDisplay(in: host.bounds))
      host.cacheDisplay(in: host.bounds, to: rep)
      return try #require(rep.representation(using: .png, properties: [:]))
    }

    let look = PaneLookBoard.shared.look
    let actual = try renderPNG(MarkdownBlocksView(blocks: [code]))
    let expectedNoHyphens = try renderPNG(
      Text(sample)
        .font(.system(.body, design: .monospaced))
        .typesettingLanguage(.explicit(Locale.Language(identifier: "zxx")))
        .textSelection(.enabled)
        .padding(MarkdownBlocksView.codePaddingPt)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(look.raised)
        .clipShape(RoundedRectangle(cornerRadius: 4)))
    let englishHyphenated = try renderPNG(
      Text(sample)
        .font(.system(.body, design: .monospaced))
        .typesettingLanguage(.explicit(Locale.Language(identifier: "en")))
        .textSelection(.enabled)
        .padding(MarkdownBlocksView.codePaddingPt)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(look.raised)
        .clipShape(RoundedRectangle(cornerRadius: 4)))

    #expect(actual == expectedNoHyphens)
    #expect(actual != englishHyphenated)
  }

  @Test(
    "wrapped recipient hint in the message box stays multi-line when the thread has layout priority"
  )
  func messageBoxHintDoesNotCollapseToOneLine() throws {
    func spaceAboveMessageField(width: CGFloat) throws -> CGFloat {
      let size = NSRect(x: 0, y: 0, width: width, height: 500)
      let pane = ConversationPaneView(
        group: ConversationGroup(daemon: "local", group: "team"),
        requests: ConversationRecorder().requests)
      pane.frame = size
      let window = NSWindow(
        contentRect: size, styleMask: [.titled], backing: .buffered, defer: false)
      window.contentView = pane

      var changed = Zeno_ConversationChanged()
      changed.daemonID = "local"
      changed.group = "team"
      changed.header.title = "team"
      changed.header.againstLabel = "When idle"
      var row = Zeno_ConversationRow()
      row.message.seq = 1
      row.message.author = "otter"
      row.message.body = [.with { $0.paragraph.runs = [.with { $0.text = "Ready when you are." }] }]
      changed.rows = [row]
      pane.host.thread.apply(changed)
      pane.layoutSubtreeIfNeeded()
      RunLoop.current.run(until: Date().addingTimeInterval(0.3))

      let hosting = try #require(pane.host.hosting)
      let field = try #require(ConversationHost.field(in: hosting))
      let fieldScroll = try #require(field.enclosingScrollView)
      let thread = try #require(scrollViews(in: hosting).first { !field.isDescendant(of: $0) })
      let threadRect = thread.convert(thread.bounds, to: pane)
      let fieldRect = fieldScroll.convert(fieldScroll.bounds, to: pane)
      return threadRect.minY - fieldRect.maxY
    }

    let wide = try spaceAboveMessageField(width: 600)
    let narrow = try spaceAboveMessageField(width: 240)
    #expect(
      narrow > wide + 8,
      "expected wrapped recipient hint at 240 pt (\(narrow)) to exceed single-line at 600 pt (\(wide))"
    )
  }

  private func scrollViews(in view: NSView) -> [NSScrollView] {
    view.subviews.flatMap { ($0 as? NSScrollView).map { [$0] } ?? scrollViews(in: $0) }
  }
}
