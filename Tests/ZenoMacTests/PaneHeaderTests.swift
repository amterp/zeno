import AppKit
import Testing

@testable import ZenoMac

// What a pane's header says, when it is there, and what it costs to keep right. The header draws
// the row the agent list would draw for the same pane, so what is pinned here is the choice of
// what to show: the chord, the state as a shape, who it is, how long it has held, and what it
// gives up as it narrows.

private let epoch = Date(timeIntervalSince1970: 1_000_000)

/// A pane's row as its header is handed it: `state` is what the agent is doing, `since` how long
/// ago it began, in seconds.
@MainActor
func testHeaderRow(
  _ id: String, state: String = "working", since: Double? = nil, tabPress: Int = 0,
  press: Int = 0, callsign: String = "otter", givenName: String = "",
  directory: String = "/Users/me/src/zeno", context: Float? = nil, subtitle: String = "",
  now: Date = epoch, color: String = "", decorations: [Zeno_PaneDecoration] = [],
  programStatus: [PaneAgent.ProgramStatus] = [], displayedProgram: String? = nil,
  terminalProgress: PaneAgent.Progress? = nil, agent harness: String = "claude",
  closing: Bool = false
) -> SidebarModel.Row {
  let pane = Roster.Pane(
    key: PaneKey(daemon: "local", pane: id), place: press, tabPress: tabPress, press: press,
    label: givenName.isEmpty ? callsign : givenName, subtitle: subtitle, givenName: givenName,
    onScreen: true, agent: harness, callsign: callsign,
    besideCallsign: givenName.isEmpty
      ? (harness.isEmpty ? "zeno" : "zeno · \(harness)") : givenName, directory: directory,
    color: color)
  var agent = PaneAgent(state: state)
  agent.sinceMS = since.map { Int64((now.timeIntervalSince1970 - $0) * 1000) } ?? 0
  agent.contextUsed = context
  agent.decorations = decorations
  agent.programStatus = programStatus
  agent.displayProgramStatusID = displayedProgram
  agent.progress = terminalProgress
  agent.closesAfterTurn = closing
  return SidebarModel.paneRow(
    pane, in: "w1:t1", agent: agent, now: now, presses: (tabPress, press), onScreen: true)
}

@Test("the pane header chips just the callsign, beside the agent name or canvas title")
@MainActor func theHeaderShowsAColorChip() {
  let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 240, height: 24))
  header.show(testHeaderRow("p1", state: "blocked", color: "cyan"))
  #expect(header.shownChip != nil)
  #expect(header.shownName == "zeno · claude")
  #expect(header.showsTint)
  header.showCanvas(title: "Build log")
  #expect(header.shownChip != nil)
  #expect(header.shownName == "Build log")
  #expect(!header.showsTint)
  header.show(testHeaderRow("p1", state: "blocked"))
  #expect(header.shownChip == nil)
  #expect(header.shownName == "otter  Build log")
}

@Test("a canvas or conversation pane with no color still names its callsign beside its title")
@MainActor func anUncoloredDocumentPaneShowsItsCallsign() {
  let canvas = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 240, height: 24))
  canvas.showCanvas(title: "Build log")
  #expect(canvas.shownName == "Build log")
  canvas.show(testHeaderRow("p1", callsign: "journey"))
  #expect(canvas.shownChip == nil)
  #expect(canvas.shownName == "journey  Build log")

  let conversation = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 240, height: 24))
  conversation.show(testHeaderRow("p2", callsign: "heron"))
  conversation.showConversation(title: "umber+vole")
  #expect(conversation.shownName == "heron  umber+vole")
}

@Test("plugin badges are visible beside the callsign")
@MainActor func paneDecorationsFollowTheAgent() {
  let badge = Zeno_PaneDecoration.with {
    $0.kind = .badge
    $0.text = "Sched 17:15"
  }
  let row = testHeaderRow("p1", decorations: [badge])
  let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 480, height: 24))
  header.show(row)
  #expect(header.shownName.contains("Sched 17:15"))
  #expect(SidebarRowView.firstLine(for: row, color: .labelColor).string == "otter  Sched 17:15")
  header.show(testHeaderRow("p1"))
  #expect(!header.shownName.contains("Sched"))
}

@Test("plugin subtitles and statuses clear with their pane decorations")
@MainActor func pluginSubtitleAndStatus() {
  let subtitle = Zeno_PaneDecoration.with {
    $0.kind = .subtitle
    $0.text = "waiting for the build"
  }
  let status = Zeno_PaneDecoration.with {
    $0.kind = .status
    $0.text = "3"
    $0.progressPercent = 40
  }
  let row = testHeaderRow("p1", givenName: "release", decorations: [subtitle, status])
  let sidebar = SidebarRowView()
  sidebar.frame = NSRect(x: 0, y: 0, width: 260, height: 100)
  sidebar.show(row)
  #expect(sidebar.shownTaskLine == "release · waiting for the build")
  let view = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 480, height: 24))
  view.show(row)
  view.layout()
  #expect(view.shownPluginStatus == "3")
  #expect(view.shownProgress == 40)
  let plain = testHeaderRow("p1", givenName: "release")
  sidebar.show(plain)
  view.show(plain)
  #expect(sidebar.shownTaskLine == "release")
  #expect(view.shownPluginStatus == nil)
  #expect(view.shownProgress == nil)
}

@Test("progress text updates leave header frames steady", arguments: [CGFloat(240), 520])
@MainActor func progressTextDoesNotShiftHeader(width: CGFloat) throws {
  let view = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
  func showProgress(_ text: String, percent: UInt32) {
    let status = Zeno_PaneDecoration.with {
      $0.kind = .status
      $0.text = text
      $0.progressPercent = percent
    }
    view.show(
      testHeaderRow(
        "p1", since: 60, press: 1, givenName: "Release build", context: 0.4, color: "cyan",
        decorations: [status]))
    view.layout()
  }
  func visibleFrames() -> [NSRect] {
    view.subviews.filter { !$0.isHidden }.map(\.frame)
  }

  showProgress("Go", percent: 10)
  let bar = try #require(view.progressFrames)
  #expect(bar.track.width == width, "the bar runs the header's whole width at any width")
  #expect(view.shownPluginStatus == "Go")
  let shortFrames = visibleFrames()

  let longStatus = "Building and signing the release for macOS and Linux"
  showProgress(longStatus, percent: 50)
  #expect(view.shownPluginStatus == longStatus)
  #expect(view.shownProgress == 50)
  #expect(visibleFrames() == shortFrames)

  showProgress("Done", percent: 100)
  #expect(view.shownPluginStatus == "Done")
  #expect(view.shownProgress == 100)
  #expect(visibleFrames() == shortFrames)
}

@MainActor
@Test("a focused header retains its raised color under an attention tint")
func focusedHeaderTintFollowsTheRaisedColor() throws {
  defer { PaneAppearance.adopt(chrome: .none) }
  PaneAppearance.adopt(
    chrome: Core.Chrome(
      divider: nil, focusRing: nil, agents: Core.AgentColors(),
      colors: .init(
        header: .init(
          background: RGB(hex: "#111111"), raised: RGB(hex: "#333333"), text: .white))))
  let chrome = header(row: testHeaderRow("p1", state: "blocked"))
  let ordinary = try #require(chrome.header.tintColor)

  chrome.apply(focused: true)
  #expect(chrome.header.fillColor.map { RGB($0).hex } == "#333333")
  #expect(chrome.header.tintColor != ordinary)
}

@Test("canvas headers keep the callsign and display the pane name and document title once")
@MainActor func canvasHeaderIdentity() {
  for (givenName, title, color, text) in [
    ("", "Build log", "", "otter  Build log"),
    ("Release", "Build log", "", "otter  Release · Build log"),
    ("Release", "Build log", "cyan", "Release · Build log"),
    ("Build log", "Build log", "", "otter  Build log"),
    ("Release", "", "", "otter  Release"),
    ("", "", "", "otter"),
    ("", "", "cyan", ""),
  ] {
    let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 240, height: 24))
    header.showCanvas(title: title)
    header.show(testHeaderRow("p1", givenName: givenName, color: color))
    #expect((header.shownChip != nil) == !color.isEmpty)
    #expect(header.shownName == text)
  }
}

@Test("a pane of rows has its title in its header once, and no agent state")
@MainActor func rowsHeaderIdentity() {
  let pane = Roster.Pane(
    key: PaneKey(daemon: "local", pane: "p1"), label: "otter · Files", onScreen: true,
    callsign: "otter", besideCallsign: "Files", isRows: true)
  let drawn = header(
    row: SidebarModel.paneRow(
      pane, in: "w1:t1", agent: PaneAgent(state: "unknown"), now: epoch, presses: (0, 1),
      onScreen: true)
  ).header
  #expect(drawn.shownName == "otter  Files")
  #expect(drawn.shownIcon == nil)
  #expect(drawn.shownStateWord == nil)
}

@Test("a canvas is called what its type calls it, before its document's title")
@MainActor func aCanvasSaysTheTitleOfItsType() {
  for (beside, text) in [("Draft", "otter  Draft"), ("Report", "otter  Report")] {
    let pane = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "p1"), label: "otter · \(beside)", onScreen: true,
      callsign: "otter", besideCallsign: beside, typeTitle: beside == "Draft" ? "Draft" : "")
    let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 240, height: 24))
    header.showCanvas(title: "Report")
    header.show(
      SidebarModel.paneRow(
        pane, in: "w1:t1", agent: PaneAgent(state: "unknown"), now: epoch, presses: (0, 1),
        onScreen: true))
    #expect(header.shownName == text)
  }
}

@Test("a web page's own title gives way to the name somebody gave its pane")
@MainActor func aPagesOwnTitleYieldsToAGivenName() {
  for (givenName, text) in [("", "otter  Docs"), ("Release", "otter  Release")] {
    let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 240, height: 24))
    header.showCanvas(title: "Docs", fromPage: true)
    header.show(testHeaderRow("p1", givenName: givenName))
    #expect(header.shownName == text)
  }
}

@MainActor
private func header(
  width: CGFloat = 480, row: SidebarModel.Row
) -> PaneChrome {
  let frame = NSRect(x: 0, y: 0, width: width, height: 300)
  let chrome = PaneChrome(frame: frame, content: SurfaceView(frame: frame))
  chrome.attach(paneID: row.pane?.pane)
  chrome.key = row.pane
  chrome.apply(header: row)
  chrome.layoutSubtreeIfNeeded()
  chrome.header.layoutSubtreeIfNeeded()
  return chrome
}

@Suite("pane headers")
@MainActor
struct PaneHeaderTests {
  @MainActor
  @Test("a header can draw zoom selection alongside its numbered chord")
  func zoomSelectionKeepsTheNumberedChord() {
    let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 200, height: 24))
    let pane = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "p1"), label: "otter", onScreen: true)
    header.show(
      SidebarModel.paneRow(
        pane, in: "t1", agent: "idle", now: Date(), presses: (0, 1), onScreen: true))
    header.zoomSelected = true
    #expect(header.marksZoomSelection)
    #expect(header.shownKeys == [1])

    header.zoomSelected = false
    #expect(!header.marksZoomSelection)
    #expect(header.shownKeys == [1])
  }
  @Test("a blocked pane's header carries its chord, a shape, who it is and how long it has waited")
  func aBlockedHeader() throws {
    let row = testHeaderRow("w1:p1", state: "blocked", since: 300, tabPress: 2, press: 3)
    let header = header(row: row).header

    #expect(header.shownKeys == [2, 3])
    #expect(header.shownIcon == "blocked")
    #expect(header.shownStateWord == "Blocked 5m")
    #expect(header.shownName.contains("otter"))
    #expect(header.showsTint, "blocked is tinted, as its row is")
  }

  @Test(
    "a narrow header truncates its state with an ellipsis beside the callsign",
    arguments: [160.0, 200.0])
  func aNarrowHeaderTruncatesItsState(width: CGFloat) throws {
    let row = testHeaderRow(
      "w1:p1", state: "blocked", since: 300, tabPress: 2, press: 3,
      callsign: "longcallsign", givenName: "Long pane title")
    let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
    header.zoomed = true
    header.show(row)
    header.layout()

    let labels = header.subviews.compactMap { $0 as? NSTextField }
    let state = try #require(labels.first { $0.stringValue == "Blocked 5m" })
    let name = try #require(labels.first { $0.stringValue.hasPrefix("longcallsign") })
    let style =
      state.attributedStringValue.attribute(.paragraphStyle, at: 0, effectiveRange: nil)
      as? NSParagraphStyle
    #expect(style?.lineBreakMode == .byTruncatingTail)
    #expect(!state.isHidden)
    #expect(state.frame.width < state.fittingSize.width)
    #expect(name.frame.width > 0)
    #expect(name.frame.maxX < state.frame.minX)
    #expect(header.bounds.contains(name.frame))
    #expect(header.bounds.contains(state.frame))
  }

  @Test(
    "a narrow header shows its callsign and state whole while both fit",
    arguments: [190.0, 200.0, 240.0], ["", "cyan"])
  func aNarrowHeaderShowsWhoAndWhat(width: CGFloat, color: String) throws {
    let status = Zeno_PaneDecoration.with {
      $0.kind = .status
      $0.text = "no tests yet"
    }
    let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
    header.show(
      testHeaderRow(
        "w1:p1", state: "done", since: 5, tabPress: 1, press: 2, callsign: "lake",
        givenName: "Long pane title", color: color, decorations: [status]))
    header.layout()

    let labels = header.subviews.compactMap { $0 as? NSTextField }
    let state = try #require(labels.first { $0.stringValue == "Done <1m" })
    #expect(state.frame.width >= state.fittingSize.width)
    let callsign: NSView
    if color.isEmpty {
      callsign = try #require(labels.first { $0.stringValue.hasPrefix("lake") })
      let whole = NSTextField(labelWithString: "lake")
      whole.font = .monospacedSystemFont(ofSize: 11.5, weight: .semibold)
      #expect(callsign.frame.width >= whole.fittingSize.width)
      if width == 190 { #expect(header.shownName == "lake", "no ellipsis beside a whole callsign") }
    } else {
      let chip = try #require(header.callsignChip)
      #expect(chip.frame.width >= chip.fittingSize.width)
      callsign = chip
    }
    #expect(callsign.frame.maxX <= state.frame.minX)
    #expect(header.bounds.contains(state.frame))
  }

  @Test("a header too narrow for the time a state has held shows the state's word without it")
  func aNarrowerHeaderDropsTheAge() throws {
    let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 150, height: 24))
    header.show(
      testHeaderRow(
        "w1:p1", state: "done", since: 5, tabPress: 1, press: 2, callsign: "lake"))
    header.layout()
    #expect(header.shownName == "lake")
    #expect(header.shownStateWord == "Done")

    header.frame.size.width = 300
    header.layout()
    #expect(header.shownStateWord == "Done <1m")
  }

  @Test("a calm pane's header has no word and no tint, only where it is")
  func aCalmHeader() {
    let header = header(row: testHeaderRow("w1:p1", state: "working", since: 300, press: 4)).header

    #expect(header.shownKeys == [4], "a window of one tab names a pane with one press")
    #expect(header.shownIcon == "working")
    #expect(header.shownStateWord == nil)
    #expect(!header.showsTint)
  }

  @Test("a shell pane's header omits Unknown while an agent pane with unknown state keeps it")
  func aShellHeaderOmitsUnknown() {
    let shell = header(row: testHeaderRow("w1:p1", state: "unknown", agent: "")).header
    #expect(shell.shownStateWord == nil)

    let agent = header(row: testHeaderRow("w1:p2", state: "unknown", agent: "claude")).header
    #expect(agent.shownStateWord == "Unknown")
  }

  @Test("only blocked and stuck are tinted, and done says so in words without it")
  func theTintFollowsTheTier() {
    for (state, tinted) in [
      ("blocked", true), ("stuck", true), ("done", false), ("working", false), ("idle", false),
      ("waiting", false), ("unknown", false),
    ] {
      let header = header(row: testHeaderRow("w1:p1", state: state, since: 120)).header
      #expect(header.showsTint == tinted, "\(state)")
    }
    let done = header(row: testHeaderRow("w1:p1", state: "done", since: 120)).header
    #expect(done.shownStateWord == "Done 2m")
  }

  @Test("the tint is the palette's header tint for the state, so its text keeps its contrast")
  func theTintIsThePalettes() throws {
    let header = header(row: testHeaderRow("w1:p1", state: "stuck", since: 60)).header
    let palette = ChromePalette.current(for: header.effectiveAppearance).header
    let tint = try #require(header.tintColor)
    #expect(RGB(tint).hex == palette.tint["stuck"]?.hex)
  }

  @Test("every header is painted in the palette's header color, tinted or not")
  func everyHeaderIsPainted() throws {
    // The text was worked out against this color. A header left unpainted lets the window's own
    // background through, so a dark terminal under a light appearance drew light text on light.
    for state in ["working", "idle", "done", "blocked", "stuck"] {
      let header = header(row: testHeaderRow("w1:p1", state: state, since: 60)).header
      let palette = ChromePalette.current(for: header.effectiveAppearance).header
      let fill = try #require(header.fillColor, "\(state)")
      #expect(RGB(fill).hex == palette.background.hex, "\(state)")
      #expect(header.layer?.backgroundColor != nil, "\(state)")
    }
  }

  @Test("the header's text keeps its contrast against the color it is painted in")
  func theTextIsReadableOnTheFill() {
    // The two terminals that disagree with the macOS appearance in each direction: the check
    // that was missing, since the palette's own tests never saw what the view painted.
    for terminal in [
      ChromePalette.Terminal(background: RGB(hex: "#282c34")!, foreground: RGB(hex: "#ffffff")!),
      ChromePalette.Terminal(background: RGB(hex: "#fdf6e3")!, foreground: RGB(hex: "#222222")!),
    ] {
      let palette = ChromePalette.make(terminal: terminal, agents: [:]).header
      #expect(palette.text.contrast(with: palette.background) >= ChromePalette.minimumContrast)
      #expect(palette.dimText.contrast(with: palette.background) >= ChromePalette.minimumContrast)
    }
  }

  @Test("the directory is on a named pane's header and not on an unnamed one's")
  func theDirectoryOnlyWhenNamed() {
    let named = header(
      row: testHeaderRow("w1:p1", givenName: "My storage", directory: "/src/stage-manager")
    ).header
    #expect(named.showsDirectory)

    // An unnamed pane's name is its directory and harness already.
    let unnamed = header(row: testHeaderRow("w1:p1", directory: "/src/stage-manager")).header
    #expect(!unnamed.showsDirectory)
  }

  @Test("a named pane's header leaves its directory out while the pane is about to close")
  func noDirectoryWhileClosing() {
    func row(closing: Bool) -> SidebarModel.Row {
      testHeaderRow(
        "w1:p1", givenName: "My storage", directory: "/src/stage-manager", closing: closing)
    }
    let drawn = header(row: row(closing: true)).header
    #expect(!drawn.showsDirectory)

    drawn.show(row(closing: false))
    drawn.layout()
    #expect(drawn.showsDirectory)
  }

  @Test("a header gives up its directory and then its context bar as it narrows")
  func narrowing() {
    let named = testHeaderRow("w1:p1", givenName: "My storage", context: 40)
    let wide = PaneHeaderModel.parts(width: 400, for: named)
    #expect(wide == PaneHeaderModel.Parts(directory: true, context: true))
    let medium = PaneHeaderModel.parts(width: 300, for: named)
    #expect(medium == PaneHeaderModel.Parts(directory: false, context: true))
    let narrow = PaneHeaderModel.parts(width: 200, for: named)
    #expect(narrow == PaneHeaderModel.Parts(directory: false, context: false))

    let drawn = header(width: 200, row: named).header
    #expect(drawn.shownKeys.isEmpty, "this pane has no chord to draw")
    #expect(!drawn.showsContext)
    #expect(!drawn.showsDirectory)
    #expect(drawn.shownName.contains("My storage"), "the name never goes")
  }

  @Test("the context bar is drawn when the agent has said how full it is")
  func theContextBar() {
    #expect(header(row: testHeaderRow("w1:p1", context: 40)).header.showsContext)
    #expect(!header(row: testHeaderRow("w1:p1")).header.showsContext)
    // Nobody can say how full the context of an agent on an unreachable machine is.
    #expect(
      !header(row: testHeaderRow("w1:p1", state: "unreachable", context: 40)).header.showsContext)
  }

  @Test("a header has the whole story on hover")
  func theTooltip() {
    let row = testHeaderRow("w1:p1", state: "blocked", since: 60, context: 40)
    #expect(header(row: row).header.toolTip == SidebarModel.details(of: row))
  }

  @Test("the header is drawn again only when its row says something different")
  func redrawsOnlyOnAChange() {
    let chrome = header(row: testHeaderRow("w1:p1", state: "working"))
    #expect(chrome.headerRedrawCount == 1)
    chrome.apply(header: testHeaderRow("w1:p1", state: "working"))
    #expect(chrome.headerRedrawCount == 1)
    chrome.apply(header: testHeaderRow("w1:p1", state: "blocked"))
    #expect(chrome.headerRedrawCount == 2)
  }

  /// What a window holds: a chrome per pane, and the joins that feed them.
  @MainActor
  private final class Panes {
    var chromes: [PaneKey: PaneChrome] = [:]
    var now = epoch
    let headers: PaneHeaders
    let panes: [Roster.Pane]

    init(count: Int) {
      panes = (1...count).map {
        Roster.Pane(
          key: PaneKey(daemon: "local", pane: "w1:p\($0)"), place: $0, press: $0,
          label: "p\($0)", onScreen: true, callsign: "otter\($0)", directory: "/src/p\($0)")
      }
      var chromes: [PaneKey: PaneChrome] = [:]
      for pane in panes {
        let chrome = PaneChrome(
          frame: NSRect(x: 0, y: 0, width: 400, height: 200),
          content: SurfaceView(frame: .zero))
        chrome.attach(paneID: pane.key.pane)
        chromes[pane.key] = chrome
      }
      self.chromes = chromes
      headers = PaneHeaders { chromes[$0] }
      headers.clock = { [unowned self] in now }
    }

    var roster: Roster {
      Roster(
        tabs: [
          Roster.Tab(
            id: "w1:t1", daemons: ["local"], place: 1, label: "t", onScreen: true, panes: panes)
        ], machines: [])
    }

    var redraws: Int { chromes.values.reduce(0) { $0 + $1.headerRedrawCount } }

    func agents(lastIs state: String) -> [PaneKey: PaneAgent] {
      var agents: [PaneKey: PaneAgent] = [:]
      for pane in panes { agents[pane.key] = agent("idle", since: 90) }
      agents[panes[0].key] = agent("blocked", since: 90)
      if panes.count > 1 { agents[panes[1].key] = agent("done", since: 30) }
      if panes.count > 2 { agents[panes[panes.count - 1].key] = agent(state, since: 90) }
      return agents
    }

    private func agent(_ state: String, since seconds: Double) -> PaneAgent {
      var agent = PaneAgent(state: state)
      agent.sinceMS = Int64((now.timeIntervalSince1970 - seconds) * 1000)
      return agent
    }
  }

  @Test("what a change costs in redrawn headers, at one pane and at fifteen", arguments: [1, 15])
  func redrawCost(panes count: Int) {
    let window = Panes(count: count)
    let timed = min(count, 2)

    window.headers.apply(roster: window.roster, agents: window.agents(lastIs: "idle"))
    #expect(window.redraws == count, "the first draw is every header")
    #expect(window.headers.showsTime, "a blocked pane shows a time, so the minute is counted")

    // The same roster and states again, as a republish that changed nothing sends them.
    let before = window.redraws
    window.headers.apply(roster: window.roster, agents: window.agents(lastIs: "idle"))
    #expect(window.redraws == before, "an unchanged republish redrew headers")

    // One agent changes what it is doing: the one message that arrives all day.
    if count > 2 {
      let last = window.panes[count - 1].key
      window.headers.apply(pane: last, agent: PaneAgent(state: "working"))
      #expect(window.redraws == before + 1, "a state change redrew more than its own header")
    }

    // A minute passes: only the headers showing a time say something different, and a few
    // seconds more change nothing.
    let afterChange = window.redraws
    window.now = window.now.addingTimeInterval(60)
    window.headers.tick()
    #expect(window.redraws == afterChange + timed, "the minute redrew headers with no time")
    window.now = window.now.addingTimeInterval(10)
    window.headers.tick()
    #expect(window.redraws == afterChange + timed, "ten seconds redrew a header")
  }

  @Test("a header for a pane the roster does not hold is left empty")
  func anUnknownPaneHasNoHeader() {
    let window = Panes(count: 1)
    window.headers.apply(roster: Roster(tabs: []), agents: [:])
    #expect(window.chromes.values.allSatisfy { $0.headerRow == nil })
  }
}

@Test("a person's own plugin's status wins over the built-in model status")
@MainActor func aLaterPluginsStatusWins() {
  let model = Zeno_PaneDecoration.with {
    $0.plugin = "models"
    $0.kind = .status
    $0.text = "opus·XH"
  }
  let deploy = Zeno_PaneDecoration.with {
    $0.plugin = "user"
    $0.kind = .status
    $0.text = "Deploy 45%"
    $0.progressPercent = 45
  }
  let row = testHeaderRow("p1", givenName: "release", decorations: [model, deploy])
  let view = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 480, height: 24))
  view.show(row)
  view.layout()
  #expect(view.shownPluginStatus == "Deploy 45%")
  #expect(view.shownProgress == 45)
  let sidebar = SidebarRowView()
  sidebar.frame = NSRect(x: 0, y: 0, width: 260, height: 100)
  sidebar.show(row)
  sidebar.layout()
  #expect(sidebar.shownStatus == "Deploy 45%")
}

// The two buttons at the right of a header, and the split a top-row header makes between dragging
// the pane by its identity and moving the window by the rest.

/// A header in a window of its own, so that an event's location is a point in the header.
@MainActor
private func headerInWindow(
  width: CGFloat = 480, topRow: Bool = false, zoomed: Bool = false
) -> (PaneHeaderView, NSWindow) {
  let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: width, height: 24))
  let window = NSWindow(
    contentRect: header.frame, styleMask: [.borderless], backing: .buffered, defer: true)
  window.contentView = header
  header.zoomed = zoomed
  header.isTopRow = topRow
  header.show(testHeaderRow("p1", givenName: "release"))
  header.layout()
  return (header, window)
}

@MainActor
private func mouse(
  _ type: NSEvent.EventType, at point: NSPoint, in window: NSWindow,
  modifiers: NSEvent.ModifierFlags = [], clicks: Int = 1
) throws -> NSEvent {
  try #require(
    NSEvent.mouseEvent(
      with: type, location: point, modifierFlags: modifiers, timestamp: 0,
      windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: clicks,
      pressure: 0))
}

@MainActor
private func center(_ view: NSView) -> NSPoint {
  NSPoint(x: view.frame.midX, y: view.frame.midY)
}

@Test("clicking the zoom mark puts the tab back, and starts no drag")
@MainActor func theZoomMarkUnzooms() throws {
  for topRow in [false, true] {
    let (header, window) = headerInWindow(topRow: topRow, zoomed: true)
    var unzoomed = 0
    var windowDrags = 0
    header.onZoomPressed = { unzoomed += 1 }
    header.performWindowDrag = { _, _ in windowDrags += 1 }
    #expect(header.showsZoom)
    let point = center(header.zoomButton)
    #expect(header.pressTarget(at: point) == .zoomButton)
    #expect(
      header.hitTest(point) === header.zoomButton, "the press is the button's, not the header's")

    let button = header.zoomButton
    button.mouseDown(with: try mouse(.leftMouseDown, at: point, in: window))
    button.mouseUp(with: try mouse(.leftMouseUp, at: point, in: window))
    #expect(unzoomed == 1)
    #expect(windowDrags == 0)
    #expect(!header.dragging)

    // Let go somewhere else and the click is taken back.
    button.mouseDown(with: try mouse(.leftMouseDown, at: point, in: window))
    button.mouseUp(with: try mouse(.leftMouseUp, at: NSPoint(x: 20, y: 12), in: window))
    #expect(unzoomed == 1)

    #expect(button.accessibilityRole() == .button)
    #expect(button.accessibilityLabel() == "Unzoom pane")
    #expect(button.accessibilityPerformPress())
    #expect(unzoomed == 2)
  }
}

@Test("clicking the ellipsis opens the pane's menu under it, and starts no drag")
@MainActor func theEllipsisOpensTheMenu() throws {
  for topRow in [false, true] {
    let (header, window) = headerInWindow(topRow: topRow)
    let built = NSMenu(title: "Pane")
    var opened: [(NSMenu, NSView)] = []
    var pressed = 0
    var windowDrags = 0
    header.onMenu = { built }
    header.onPressed = { pressed += 1 }
    header.popUpMenu = { opened.append(($0, $1)) }
    header.performWindowDrag = { _, _ in windowDrags += 1 }
    let point = center(header.menuButton)
    #expect(header.hitTest(point) === header, "the ellipsis only shows while hovered")

    header.hover(at: point)
    #expect(!header.menuButton.isHidden)
    #expect(header.pressTarget(at: point) == .menuButton)
    #expect(header.hitTest(point) === header.menuButton)
    header.menuButton.mouseDown(with: try mouse(.leftMouseDown, at: point, in: window))
    header.menuButton.mouseUp(with: try mouse(.leftMouseUp, at: point, in: window))
    #expect(opened.count == 1)
    #expect(opened.first?.0 === built)
    #expect(opened.first?.1 === header.menuButton)
    #expect(
      pressed == 1, "the menu is about the pane it opened on, so that pane takes the keyboard")
    #expect(windowDrags == 0)
    #expect(!header.dragging)
    #expect(header.menuButton.accessibilityRole() == .button)
    #expect(header.menuButton.accessibilityLabel() == "Pane menu")
  }
}

@Test("a top-row header drags the pane by its identity and the window by the rest")
@MainActor func topRowPressTargets() throws {
  let (header, _) = headerInWindow(topRow: true, zoomed: true)
  header.hover(at: NSPoint(x: 200, y: 12))
  let identityEnd = header.identityMaxX
  #expect(identityEnd > PaneHeaderView.padding)
  #expect(identityEnd <= header.bounds.width - PaneHeaderView.windowGrabWidth)
  #expect(header.pressTarget(at: NSPoint(x: 12, y: 12)) == .pane)
  #expect(header.pressTarget(at: NSPoint(x: identityEnd - 1, y: 4)) == .pane)
  #expect(header.pressTarget(at: NSPoint(x: identityEnd + 30, y: 12)) == .window)
  #expect(header.pressTarget(at: center(header.zoomButton)) == .zoomButton)
  #expect(header.pressTarget(at: center(header.menuButton)) == .menuButton)

  // The same header on a lower row is the pane's from end to end.
  header.isTopRow = false
  header.layout()
  #expect(header.pressTarget(at: NSPoint(x: identityEnd + 30, y: 12)) == .pane)
  #expect(header.pressTarget(at: center(header.zoomButton)) == .zoomButton)

  // A floating pane is dragged as a whole, top row or not.
  header.isTopRow = true
  header.onFloatingDrag = { _, _ in }
  header.layout()
  #expect(header.pressTarget(at: NSPoint(x: identityEnd + 30, y: 12)) == .pane)
}

@Test("a press on a top-row header away from its identity moves the window and focuses the pane")
@MainActor func pressingTheEmptyHeaderMovesTheWindow() throws {
  let (header, window) = headerInWindow(topRow: true)
  var windowDrags = 0
  var pressed = 0
  header.performWindowDrag = { view, _ in
    #expect(view === header)
    windowDrags += 1
  }
  header.onPressed = { pressed += 1 }
  let empty = NSPoint(x: header.identityMaxX + 40, y: 12)
  header.mouseDown(with: try mouse(.leftMouseDown, at: empty, in: window))
  header.mouseDragged(with: try mouse(.leftMouseDragged, at: empty, in: window))
  header.mouseUp(with: try mouse(.leftMouseUp, at: empty, in: window))
  #expect(windowDrags == 1)
  #expect(pressed == 1)
  #expect(!header.dragging, "moving the window is not a pane drag")

  header.mouseDown(with: try mouse(.leftMouseDown, at: NSPoint(x: 14, y: 12), in: window))
  header.mouseUp(with: try mouse(.leftMouseUp, at: NSPoint(x: 14, y: 12), in: window))
  #expect(windowDrags == 1, "the identity drags the pane, never the window")
  #expect(pressed == 2)

  // Cmd-click picks the pane for a zoom wherever it lands, as it does on any header.
  header.mouseDown(with: try mouse(.leftMouseDown, at: empty, in: window, modifiers: .command))
  header.mouseUp(with: try mouse(.leftMouseUp, at: empty, in: window, modifiers: .command))
  #expect(windowDrags == 1)
  #expect(pressed == 2)
}

@Test("double-clicking a top-row header away from its identity acts as on a title bar")
@MainActor func doubleClickingTheEmptyHeaderZoomsTheWindow() throws {
  let (header, window) = headerInWindow(topRow: true)
  var windowDrags = 0
  var doubleClicks = 0
  header.performWindowDrag = { _, _ in windowDrags += 1 }
  header.performTitlebarDoubleClick = { view in
    #expect(view === header)
    doubleClicks += 1
  }
  func doubleClick(at point: NSPoint) throws {
    for clicks in 1...2 {
      header.mouseDown(with: try mouse(.leftMouseDown, at: point, in: window, clicks: clicks))
      header.mouseUp(with: try mouse(.leftMouseUp, at: point, in: window, clicks: clicks))
    }
  }

  try doubleClick(at: NSPoint(x: header.identityMaxX + 40, y: 12))
  #expect(doubleClicks == 1)
  #expect(windowDrags == 1, "a second press that stays put moves nothing")

  // A click, then a press at the same spot that turns into a drag.
  let start = NSPoint(x: header.identityMaxX + 40, y: 12)
  header.mouseDown(with: try mouse(.leftMouseDown, at: start, in: window, clicks: 2))
  let jitter = NSPoint(x: start.x + 2, y: start.y)
  header.mouseDragged(with: try mouse(.leftMouseDragged, at: jitter, in: window, clicks: 2))
  #expect(windowDrags == 1)
  let away = NSPoint(x: start.x + 20, y: start.y)
  header.mouseDragged(with: try mouse(.leftMouseDragged, at: away, in: window, clicks: 2))
  header.mouseUp(with: try mouse(.leftMouseUp, at: away, in: window, clicks: 2))
  #expect(windowDrags == 2)
  #expect(doubleClicks == 1, "a drag is not a double-click")

  try doubleClick(at: NSPoint(x: 14, y: 12))
  #expect(doubleClicks == 1, "the identity is the pane's")

  header.isTopRow = false
  header.layout()
  try doubleClick(at: NSPoint(x: 300, y: 12))
  #expect(doubleClicks == 1, "a lower header is all pane")
}

@Test("a title bar double-click follows the setting in System Settings")
func titlebarDoubleClickSetting() {
  #expect(TitlebarDoubleClick(setting: nil) == .zoom)
  #expect(TitlebarDoubleClick(setting: "Maximize") == .zoom)
  #expect(TitlebarDoubleClick(setting: "Fill") == .zoom)
  #expect(TitlebarDoubleClick(setting: "Minimize") == .minimize)
  #expect(TitlebarDoubleClick(setting: "None") == .nothing)
}

@Test("a lower-row header never moves the window")
@MainActor func aLowerHeaderDragsThePane() throws {
  let (header, window) = headerInWindow(topRow: false)
  var windowDrags = 0
  header.performWindowDrag = { _, _ in windowDrags += 1 }
  let point = NSPoint(x: 300, y: 12)
  header.mouseDown(with: try mouse(.leftMouseDown, at: point, in: window))
  header.mouseUp(with: try mouse(.leftMouseUp, at: point, in: window))
  #expect(windowDrags == 0)
}

@Test("hovering a top-row header's identity raises a pill in the header's own colors")
@MainActor func theIdentityPill() throws {
  let (header, _) = headerInWindow(topRow: true)
  header.hover(at: NSPoint(x: 14, y: 12))
  #expect(header.showsIdentityPill)
  header.hover(at: NSPoint(x: header.identityMaxX + 40, y: 12))
  #expect(!header.showsIdentityPill)
  header.hover(at: NSPoint(x: 14, y: 12))
  header.hover(at: nil)
  #expect(!header.showsIdentityPill)

  header.isTopRow = false
  header.hover(at: NSPoint(x: 14, y: 12))
  #expect(!header.showsIdentityPill, "a lower header is all pane, so there is nothing to set apart")
}

@Test("a top-row header keeps room to grab the window however long its name")
@MainActor func aLongNameLeavesRoomForTheWindow() throws {
  let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 480, height: 24))
  header.isTopRow = true
  header.show(
    testHeaderRow(
      "p1", givenName: String(repeating: "a very long name for a pane ", count: 6)))
  header.layout()
  #expect(header.identityMaxX <= header.bounds.width - PaneHeaderView.windowGrabWidth)
  #expect(header.pressTarget(at: NSPoint(x: header.bounds.width - 60, y: 12)) == .window)
}

@Test(
  "a narrow top-row header keeps its whole callsign, and the window moves by what is left",
  arguments: ["", "cyan"])
@MainActor func aNarrowTopRowHeaderKeepsItsCallsign(color: String) throws {
  let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 220, height: 24))
  header.isTopRow = true
  header.show(
    testHeaderRow("p1", callsign: "hippopotamus", givenName: "the release notes", color: color))
  header.layout()
  if color.isEmpty {
    let callsign = NSTextField(labelWithString: "hippopotamus")
    callsign.font = .monospacedSystemFont(ofSize: 11.5, weight: .semibold)
    #expect(header.nameWidth >= callsign.fittingSize.width)
  } else {
    let chip = try #require(header.callsignChip)
    #expect(chip.frame.width >= chip.fittingSize.width)
  }
  #expect(header.pressTarget(at: NSPoint(x: header.identityMaxX + 10, y: 12)) == .window)
}

@Test("a top-row header moves the window from where its name would be when the name is left out")
@MainActor func aHiddenNameDragsNothing() throws {
  let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: 300, height: 24))
  header.isTopRow = true
  header.show(
    testHeaderRow("p1", callsign: "hippopotamus", givenName: "the release notes", color: "cyan"))
  let name = try #require(
    header.subviews.compactMap { $0 as? NSTextField }
      .first { $0.stringValue == "the release notes" })
  var leftOut = 0
  for width in 160...300 {
    header.frame.size.width = CGFloat(width)
    header.layout()
    guard name.isHidden else { continue }
    leftOut += 1
    let chip = try #require(header.callsignChip)
    #expect(header.identityMaxX == chip.frame.maxX, "\(width) points wide")
  }
  #expect(leftOut > 0)
}

// Which of the three things that can say a pane's progress its bar draws: a plugin's status, then
// the program's OSC 7501 report, then OSC 9;4.

private func program(
  _ id: String, state: String = "working", percent: UInt32? = nil
) -> PaneAgent.ProgramStatus {
  PaneAgent.ProgramStatus(
    id: id, state: state, kind: "", progressPercent: percent, app: "", title: "build",
    message: "", sinceMS: 0)
}

private let pluginStatus60 = Zeno_PaneDecoration.with {
  $0.plugin = "user"
  $0.kind = .status
  $0.text = "Deploy"
  $0.progressPercent = 60
}

@Test("a pane's progress bar takes a plugin's, then OSC 7501's, then OSC 9;4's percentage")
@MainActor func progressPrecedence() {
  let terminal = PaneAgent.Progress(state: "running", percent: 20)
  let report = program("", percent: 40)
  let rows: [(SidebarModel.Row, Double?)] = [
    (testHeaderRow("p1"), nil),
    (testHeaderRow("p1", terminalProgress: terminal), 20),
    (
      testHeaderRow(
        "p1", programStatus: [report], displayedProgram: "", terminalProgress: terminal), 40
    ),
    (
      testHeaderRow(
        "p1", decorations: [pluginStatus60], programStatus: [report], displayedProgram: "",
        terminalProgress: terminal), 60
    ),
  ]
  for (row, expected) in rows {
    #expect(SidebarModel.progress(of: row)?.percent.map(Double.init) == expected)

    let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 520, height: 24))
    header.show(row)
    header.layout()
    #expect(header.shownProgress == expected)

    let sidebar = SidebarRowView()
    sidebar.frame = NSRect(x: 0, y: 0, width: 260, height: 44)
    sidebar.show(row)
    sidebar.layout()
    #expect(sidebar.showsProgress == (expected != nil))
    if let expected, let frames = sidebar.progressFrames {
      #expect(abs(frames.wash.width - frames.card.width * expected / 100) < 0.5)
    }
  }
}

@Test("a plugin status with no percentage leaves the bar to OSC 7501")
@MainActor func aPluginStatusWithoutAPercentage() {
  let words = Zeno_PaneDecoration.with {
    $0.kind = .status
    $0.text = "opus·XH"
  }
  let row = testHeaderRow(
    "p1", decorations: [words], programStatus: [program("", percent: 35)], displayedProgram: "")
  #expect(SidebarModel.progress(of: row)?.percent == 35)
  let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 520, height: 24))
  header.show(row)
  header.layout()
  #expect(header.shownProgress == 35)
  #expect(header.shownPluginStatus == "opus·XH")
}

/// An agent pane displays its agent's state rather than any record, so the bar takes the newest
/// record still at work that gave a percentage.
@Test("an agent pane's bar takes the newest OSC 7501 record at work that gave a percentage")
@MainActor func anUndisplayedReport() {
  let row = testHeaderRow(
    "p1",
    programStatus: [
      program("old", percent: 10), program("new", percent: 70),
      program("finished", state: "done", percent: 100), program("quiet"),
    ])
  #expect(SidebarModel.progress(of: row)?.percent == 70)

  let finished = testHeaderRow(
    "p1", programStatus: [program("finished", state: "done", percent: 100)])
  #expect(SidebarModel.progress(of: finished) == nil)

  let failed = testHeaderRow(
    "p1", programStatus: [program("", state: "error", percent: 30)], displayedProgram: "")
  #expect(SidebarModel.progress(of: failed)?.state == "error")
  let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 520, height: 24))
  header.show(failed)
  header.layout()
  #expect(header.showsProgressFailure, "a failure fills the bar in red, as the list's row does")
  #expect(header.shownProgress == 100)
}

@Test(
  "a header's progress is a hairline on its bottom edge that moves nothing on the line",
  arguments: [CGFloat(82), 120, 240, 520])
@MainActor func progressHairline(width: CGFloat) throws {
  let words = Zeno_PaneDecoration.with {
    $0.plugin = "models"
    $0.kind = .status
    $0.text = "opus·XH"
  }
  func header(_ terminalProgress: PaneAgent.Progress?) -> PaneHeaderView {
    let view = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
    view.zoomed = true
    view.show(
      testHeaderRow(
        "p1", since: 60, press: 1, givenName: "Release build", context: 0.4, color: "cyan",
        decorations: [words], terminalProgress: terminalProgress))
    view.layout()
    return view
  }
  let plain = header(nil)
  let busy = header(PaneAgent.Progress(state: "running", percent: 25))
  #expect(plain.progressFrames == nil)
  let frames = try #require(busy.progressFrames)
  #expect(frames.track == CGRect(x: 0, y: 0, width: width, height: PaneHeaderView.progressHeight))
  #expect(abs(frames.bar.width - width * 0.25) < 0.5)
  #expect(frames.bar.minX == 0 && frames.bar.minY == 0)
  #expect(
    busy.subviews.map(\.frame) == plain.subviews.map(\.frame),
    "the callsign, the status and the buttons keep their places")
  #expect(busy.subviews.map(\.isHidden) == plain.subviews.map(\.isHidden))
  #expect(busy.shownPluginStatus == plain.shownPluginStatus)
}

@Test("VoiceOver finds a header's progress, and hears a failure as one")
@MainActor func progressForVoiceOver() throws {
  func element(_ progress: PaneAgent.Progress?) -> NSAccessibilityElement? {
    let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 520, height: 24))
    header.show(testHeaderRow("p1", terminalProgress: progress))
    header.layout()
    return header.accessibilityChildren()?.compactMap { $0 as? NSAccessibilityElement }
      .first { $0.accessibilityRole() == .progressIndicator }
  }
  #expect(element(nil) == nil)
  let running = try #require(element(PaneAgent.Progress(state: "running", percent: 30)))
  #expect(running.accessibilityValue() as? Double == 30)
  #expect(running.accessibilityValueDescription() == "30 percent")
  #expect(running.accessibilityFrameInParentSpace().width == 520)
  let failed = try #require(element(PaneAgent.Progress(state: "error", percent: nil)))
  #expect(failed.accessibilityValueDescription() == "Failed")
  #expect(failed.accessibilityLabel() == "Progress, failed")
}

@Test("a progress change redraws one header, and an unchanged one none")
@MainActor func progressRedraws() {
  let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 520, height: 24))
  header.show(testHeaderRow("p1", programStatus: [program("", percent: 10)], displayedProgram: ""))
  let drawn = header.redrawCount
  header.show(testHeaderRow("p1", programStatus: [program("", percent: 10)], displayedProgram: ""))
  #expect(header.redrawCount == drawn)
  header.show(testHeaderRow("p1", programStatus: [program("", percent: 11)], displayedProgram: ""))
  #expect(header.redrawCount == drawn + 1)
  #expect(header.shownProgress == 11)
}

@Test("a drag that begins on a header button stays the button's")
@MainActor func aDragFromAButtonIsNotAPaneDrag() throws {
  let (header, window) = headerInWindow(topRow: true, zoomed: true)
  var headerDrags = 0
  var unzoomed = 0
  header.onFloatingDrag = { _, _ in headerDrags += 1 }
  header.onZoomPressed = { unzoomed += 1 }
  let button = header.zoomButton
  let point = center(button)
  button.mouseDown(with: try mouse(.leftMouseDown, at: point, in: window))
  button.mouseDragged(with: try mouse(.leftMouseDragged, at: NSPoint(x: 20, y: 12), in: window))
  button.mouseUp(with: try mouse(.leftMouseUp, at: NSPoint(x: 20, y: 12), in: window))
  #expect(headerDrags == 0)
  #expect(unzoomed == 0)
}

@Test("the cursor over a header's buttons is the arrow, however narrow the header")
@MainActor func buttonsWinTheCursor() throws {
  for width: CGFloat in [82, 120, 480] {
    let header = PaneHeaderView(frame: CGRect(x: 0, y: 0, width: width, height: 24))
    header.zoomed = true
    header.isTopRow = true
    header.show(testHeaderRow("p1", tabPress: 1, press: 2, givenName: "release"))
    header.layout()
    header.hover(at: NSPoint(x: 1, y: 12))
    let regions = header.cursorRegions()
    // Every point's cursor says what a press there does.
    for x in stride(from: CGFloat(0.5), to: width, by: 1) {
      for y: CGFloat in [0.5, 1, 12, 23.5] {
        let point = NSPoint(x: x, y: y)
        let cursor = regions.first { $0.0.contains(point) }?.1
        let expected: NSCursor =
          switch header.pressTarget(at: point) {
          case .pane: .openHand
          case .window, .zoomButton, .menuButton: .arrow
          }
        #expect(cursor === expected, "width \(width) at \(x), \(y)")
      }
    }
    for (index, region) in regions.enumerated() {
      for other in regions[(index + 1)...] { #expect(!region.0.intersects(other.0)) }
    }
  }
}

@Test("a percentage from OSC 7501 never hides a plugin's text-only status")
@MainActor func anOSCBarLeavesTextStatusAlone() {
  let words = Zeno_PaneDecoration.with {
    $0.kind = .status
    $0.text = "3"
  }
  // Narrower, the state the report adds and the callsign take the room.
  for width: CGFloat in [240, 280, 320, 520] {
    func statusShown(withReport: Bool) -> String? {
      let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
      header.show(
        testHeaderRow(
          "p1", since: 60, press: 1, givenName: "Release build", context: 0.4,
          decorations: [words], programStatus: withReport ? [program("", percent: 40)] : [],
          displayedProgram: withReport ? "" : nil))
      header.layout()
      return header.shownPluginStatus
    }
    #expect(statusShown(withReport: true) == statusShown(withReport: false), "width \(width)")
  }
}

@Test("a bar from OSC 7501 never narrows a plugin's text-only status")
@MainActor func anOSCBarLeavesTextStatusWidth() {
  let words = Zeno_PaneDecoration.with {
    $0.kind = .status
    $0.text = "Deploy queued"
  }
  for width: CGFloat in stride(from: 160, through: 640, by: 20) {
    func statusFrame(withReport: Bool) -> NSRect? {
      let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
      header.show(
        testHeaderRow(
          "p1", since: 60, press: 1, givenName: "Release build", context: 0.4,
          decorations: [words], programStatus: withReport ? [program("build", percent: 40)] : []))
      header.layout()
      let field = header.subviews.compactMap { $0 as? NSTextField }.first {
        $0.stringValue == "Deploy queued" && !$0.isHidden
      }
      return field?.frame
    }
    // An agent pane displays its agent's state, so the record adds a bar and nothing else.
    #expect(
      statusFrame(withReport: true)?.width == statusFrame(withReport: false)?.width,
      "width \(width)")
  }
}

@Test(
  "what a pane's type says takes a plugin status's place, whole on hover, red when broken",
  arguments: [false, true])
@MainActor func aTypesNotice(onAPage: Bool) {
  let fault = "No plugin provides the pane type files.browser."
  var row = testHeaderRow("p1", decorations: [pluginStatus60])
  row.typeNotice = TypeNotice(text: fault, isFault: true)
  let header = PaneHeaderView(frame: NSRect(x: 0, y: 0, width: 900, height: 24))
  if onAPage { header.showCanvas(title: "Preview") }
  header.show(row)
  header.layout()
  #expect(header.shownPluginStatus == fault)
  #expect(header.toolTip?.contains(fault) == true)
  let broken = header.pluginStatusColor

  row.typeNotice = TypeNotice(text: "Saved\nnotes.md", isFault: false)
  header.show(row)
  header.layout()
  #expect(header.shownPluginStatus == "Saved notes.md", "one line")
  #expect(header.pluginStatusColor != broken)

  row.typeNotice = nil
  header.show(row)
  header.layout()
  #expect(header.shownPluginStatus == (onAPage ? nil : "Deploy"))
}
