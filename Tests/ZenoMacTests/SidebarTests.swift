import AppKit
import Testing

@testable import ZenoMac

// The list is where the founding desideratum stops depending on what happens to be on
// screen. Its decisions are all joins and orderings, which is exactly the kind of thing that
// looks right in a screenshot and is wrong for one daemon out of two.

@Suite("the sidebar lists what exists")
struct SidebarTests {
  @Test("panes excluded from the sidebar stay in the pane inventory")
  func excludedPanes() {
    let first = pane("local", "w1:p1", callsign: "otter")
    let excluded = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:p2"),
      label: "Scratchpad", onScreen: true, showInSidebar: false)
    let floating = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:p4"),
      label: "Overlay", onScreen: true, showInSidebar: false)
    let hidden = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:p3"),
      label: "Notes", onScreen: false, showInSidebar: false)
    let current = Roster(
      tabs: [tab("local", panes: [first]), tab("scratch", panes: [excluded])],
      hidden: [tab("local", panes: [hidden])],
      windowFloating: [floating])
    let rows = SidebarModel.rows(roster: current, agents: [:], hiddenCollapsed: false)
    #expect(rows.filter(\.isPane).compactMap(\.pane) == [first.key])
    #expect(rows.count == 2)
    #expect(current.pane(excluded.key) == excluded)
    #expect(current.pane(hidden.key) == hidden)
  }

  @Test("program status describes a failure on a pane with no agent")
  func programStatusOnPane() throws {
    let terminal = pane("local", "w1:p1", callsign: "otter")
    var changed = Zeno_PaneStateChanged()
    changed.state = "unknown"
    changed.programStatus.displayID = ""
    var report = Zeno_ProgramStatus()
    report.state = .error
    report.message = "Tests failed"
    changed.programStatus.records = [report]
    let agent = PaneAgent(changed)
    let rows = SidebarModel.rows(
      roster: roster([tab("local", panes: [terminal])]),
      agents: [terminal.key: agent])
    let row = try #require(rows.first { $0.isPane })
    #expect(agent.state == "unknown")
    #expect(row.state == "error")
    #expect(row.stateLine == "Error · Tests failed")
    #expect(SidebarModel.details(of: row).contains("Tests failed"))
    #expect(SidebarModel.accessories(of: row) == [.programReported])
    #expect(SidebarModel.details(of: row).contains("what a program in the pane wrote"))
  }

  @Test("a pane closing after its agent's turn says so in place of a calm state and its directory")
  @MainActor func aQueuedCloseIsSaid() throws {
    let terminal = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:p1"), label: "otter", onScreen: true, agent: "claude",
      callsign: "otter", directory: "/Users/me/src/zeno")
    func row(_ state: String, waiting: String = "", program: Bool = false) throws
      -> SidebarModel.Row
    {
      var changed = Zeno_PaneStateChanged()
      changed.state = state
      changed.facts.waiting = waiting
      changed.episodes.closesAfterTurn = true
      if program {
        changed.programStatus.displayID = "deploy"
        changed.programStatus.records = [
          .with {
            $0.id = "deploy"
            $0.state = .working
          }
        ]
      }
      let rows = SidebarModel.rows(
        roster: roster([tab("local", panes: [terminal])]),
        agents: [terminal.key: PaneAgent(changed)])
      return try #require(rows.first { $0.isPane })
    }

    for closing in [
      try row("working"), try row("idle"), try row("waiting", waiting: "the build"),
      try row("working", program: true),
    ] {
      #expect(closing.stateLine == "Closes after this turn")
      #expect(closing.stateWord == closing.stateLine, "a narrow list keeps all of it")
      let view = SidebarRowView()
      view.frame = CGRect(x: 0, y: 0, width: 400, height: SidebarModel.height(of: closing))
      view.show(closing)
      view.layoutSubtreeIfNeeded()
      let words = view.subviews.compactMap { ($0 as? NSTextField)?.stringValue }
      #expect(words.contains("Closes after this turn") && !words.contains("zeno"))
    }
    let blocked = try row("blocked")
    #expect(blocked.stateLine == "Blocked", "an agent asking for somebody still says so")
    #expect(SidebarModel.details(of: blocked).contains("closes after this turn"))
  }

  @Test("a row a program put in the asks tier says the program wrote its state")
  func programBlockedRowIsMarked() throws {
    let terminal = pane("local", "w1:p1", callsign: "otter")
    var changed = Zeno_PaneStateChanged()
    changed.state = "unknown"
    changed.programStatus.displayID = ""
    var report = Zeno_ProgramStatus()
    report.state = .blocked
    report.message = "Approve the deploy?"
    changed.programStatus.records = [report]
    let rows = SidebarModel.rows(
      roster: roster([tab("local", panes: [terminal])]),
      agents: [terminal.key: PaneAgent(changed)])
    let row = try #require(rows.first { $0.isPane })
    #expect(SidebarModel.Tier(state: row.state) == .asks)
    #expect(SidebarModel.accessories(of: row) == [.programReported])

    let detected = SidebarModel.rows(
      roster: roster([tab("local", panes: [terminal])]),
      agents: [terminal.key: PaneAgent(state: "blocked")]
    ).first { $0.isPane }
    #expect(detected.map(SidebarModel.accessories(of:)) == [])
  }

  @Test("a pane of rows shows a state only while its type asks the person")
  func rowsPaneAsks() throws {
    let rowsPane = pane("local", "w1:p1", callsign: "otter", isRows: true)
    var changed = Zeno_PaneStateChanged()
    changed.state = "blocked"
    changed.asks.type = "files.browser"
    changed.asks.title = "Delete notes.md?"
    changed.asks.agentState = "unknown"
    func row(_ agent: PaneAgent) throws -> SidebarModel.Row {
      let rows = SidebarModel.rows(
        roster: roster([tab("local", panes: [rowsPane])]), agents: [rowsPane.key: agent])
      return try #require(rows.first { $0.isPane })
    }
    let asking = try row(PaneAgent(changed))
    #expect(asking.state == "blocked")
    #expect(asking.stateLine == "Blocked")
    #expect(SidebarModel.Tier(state: asking.state) == .asks)
    #expect(try row(PaneAgent(state: "unknown")).state == "")
  }

  @Test("a shell's command shows as the row's state, with no mark saying a program wrote it")
  func commandRowIsNotMarked() throws {
    let terminal = pane("local", "w1:p1", callsign: "otter")
    var changed = Zeno_PaneStateChanged()
    changed.state = "unknown"
    changed.programStatus.displayID = "@command"
    var command = Zeno_ProgramStatus()
    command.id = "@command"
    command.state = .working
    command.title = "cargo test"
    changed.programStatus.records = [command]
    let rows = SidebarModel.rows(
      roster: roster([tab("local", panes: [terminal])]),
      agents: [terminal.key: PaneAgent(changed)])
    let row = try #require(rows.first { $0.isPane })
    #expect(row.state == "working")
    #expect(row.stateLine == "Working · cargo test")
    #expect(SidebarModel.accessories(of: row) == [])
    #expect(!SidebarModel.details(of: row).contains("what a program in the pane wrote"))
  }

  @Test("the roster keeps the core's tab fold and colors")
  func readsTabFold() {
    var tab = Zeno_RosterTab()
    tab.tabID = "t1"
    tab.folded = true
    tab.color = "blue"
    var pane = Zeno_RosterPane()
    pane.color = "#315864"
    tab.panes = [pane]
    let read = Roster.Tab(tab, homes: [:])
    #expect(read.folded)
    #expect(read.color == "blue")
    #expect(read.panes.first?.color == "#315864")
  }

  @MainActor
  @Test("zoom selection, keyboard focus and numbered chords have separate marks")
  func zoomSelectionKeepsTheNumberedChord() throws {
    let pane = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "p1"), press: 1, label: "otter", onScreen: true,
      zoomSelected: true)
    var row = SidebarModel.paneRow(
      pane, in: "t1", agent: "idle", now: Date(), presses: (0, 1), onScreen: true,
      hasKeyboard: true)
    let view = SidebarRowView()
    view.frame = CGRect(x: 0, y: 0, width: 200, height: 50)
    view.show(row)
    view.layoutSubtreeIfNeeded()
    #expect(view.marksKeyboard)
    #expect(view.marksZoomSelection)
    #expect(view.shownKeys == [1])
    let key = try #require(view.keyFrames.first)
    #expect(!view.firstLineFrame.intersects(key))

    row.zoomSelected = false
    view.show(row)
    #expect(view.marksKeyboard)
    #expect(!view.marksZoomSelection)
    #expect(view.shownKeys == [1])
  }

  @Test("only tiles covered by the drawn zoom are dimmed")
  func coveredRowsFollowTheDrawnZoom() {
    let panes = ["shown", "covered", "float"].map { id in
      Roster.Pane(
        key: PaneKey(daemon: "local", pane: id), label: id, onScreen: true,
        floatingMinimized: id == "float" ? false : nil)
    }
    let active = Roster.Tab(
      id: "t1", place: 1, label: "Active", onScreen: true, panes: panes,
      zoomedPaneIDs: ["covered"], tabTileCount: 2)
    let inactive = Roster.Tab(
      id: "t2", place: 2, label: "Inactive", onScreen: false,
      panes: [pane("local", "other")])
    let rows = SidebarModel.rows(
      roster: roster([active, inactive]), agents: [:], activeZoom: ("t1", ["shown"]))
    #expect(rows.filter(\.coveredByZoom).compactMap { $0.pane?.pane } == ["covered"])
  }

  @Test("the asking list keeps the core's entry")
  func readsAskingEntry() {
    var entry = Zeno_AskingEntry()
    entry.daemonID = "local"
    entry.group = "g"
    entry.alert = "message"
    entry.sinceMs = 42
    entry.preview = "hello"
    let read = AskingEntry(entry)
    #expect(read.daemon == "local")
    #expect(read.group == "g")
    #expect(read.alert == "message")
    #expect(read.sinceMs == 42)
    #expect(read.preview == "hello")
  }

  @MainActor
  @Test("a themed tab and pane use the sidebar's text colors in either macOS appearance")
  func themedRowsUseTheirPalette() throws {
    defer { PaneAppearance.adopt(chrome: .none) }
    let choices: [(NSAppearance.Name, String, String, String)] = [
      (.aqua, "#181818", "#eeeeee", "#cccccc"),
      (.darkAqua, "#eeeeee", "#181818", "#333333"),
    ]
    let agent = pane("local", "w1:p1", callsign: "otter")
    let roster = roster([tab("local", label: "Today", onScreen: true, panes: [agent])])
    let rows = SidebarModel.rows(roster: roster, agents: [:])
    let tabRow = try #require(rows.first { $0.isTab })
    let paneRow = try #require(rows.first { $0.isPane })
    for (name, background, text, dimText) in choices {
      let view = SidebarRowView()
      view.appearance = NSAppearance(named: name)
      PaneAppearance.adopt(
        chrome: Core.Chrome(
          divider: nil, focusRing: nil, agents: Core.AgentColors(),
          colors: .init(
            sidebar: .init(
              background: RGB(hex: background), text: RGB(hex: text), dimText: RGB(hex: dimText)))))
      for (row, label, expected) in [
        (tabRow, "Today", text),
        (paneRow, "otter", dimText),
      ] {
        view.show(row)
        let field = try #require(
          view.subviews.compactMap { $0 as? NSTextField }.first {
            $0.stringValue == label
          })
        let drawn = try #require(
          field.attributedStringValue.attribute(.foregroundColor, at: 0, effectiveRange: nil)
            as? NSColor ?? field.textColor)
        #expect(RGB(drawn).hex == expected)
      }
    }
  }

  /// One pane, numbered as the core would have numbered it.
  ///
  /// The place is stated rather than counted here, for the same reason a tab's is: the core
  /// decides it, and a helper that numbered for itself would make these tests agree with a rule
  /// the shell does not follow. Defaults to one, since most cases here are about something else.
  ///
  /// The chord that reaches it defaults to one press, its place, which is what the core sends in
  /// a window of one tab. A case about a window of several states both presses instead.
  private func pane(
    _ daemon: String, _ id: String, place: Int = 1, tabPress: Int = 0, press: Int? = nil,
    label: String? = nil, subtitle: String = "", givenName: String = "", onScreen: Bool = false,
    callsign: String = "", directory: String = "", home: String = "", isRows: Bool = false,
    color: String = ""
  ) -> Roster.Pane {
    Roster.Pane(
      key: PaneKey(daemon: daemon, pane: id), place: place, tabPress: tabPress,
      press: press ?? place, label: label ?? id, subtitle: subtitle, givenName: givenName,
      onScreen: onScreen, callsign: callsign, directory: directory, home: home, isRows: isRows,
      color: color)
  }

  /// One tab, numbered as the core would have numbered it.
  ///
  /// The place is stated rather than counted here, because the core decides it - a helper that
  /// numbered for itself would make these tests agree with a rule the shell does not follow.
  ///
  /// No press reaches it unless a case says one does, which is the only tab in a window.
  private func tab(
    _ daemon: String, _ id: String = "w1:t1", place: Int = 1, press: Int = 0,
    armed: Bool = false, label: String? = nil, onScreen: Bool = false, folded: Bool = false,
    color: String = "",
    panes: [Roster.Pane]
  ) -> Roster.Tab {
    Roster.Tab(
      id: id, daemons: [daemon], place: place, press: press, armed: armed, label: label ?? id,
      onScreen: onScreen, folded: folded, color: color, panes: panes)
  }

  /// The color the core draws for the two machine names these cases use.
  private func color(of daemon: String) -> String {
    daemon == "local" ? "#e5484d" : "#8d9440"
  }

  /// A roster of tabs, with the machines behind them worked out from the panes.
  ///
  /// Derived rather than stated, because what the machines list decides up here is whether a
  /// pane row says which machine it is on - and that follows from how many are attached, which
  /// is exactly what the panes say. A case about a machine holding nothing states them instead.
  private func roster(
    _ tabs: [Roster.Tab], machines: [Roster.Machine]? = nil,
    numbering: Roster.Numbering = .panes
  ) -> Roster {
    var found: [String] = []
    for daemon in tabs.flatMap(\.panes).map(\.key.daemon) where !found.contains(daemon) {
      found.append(daemon)
    }
    return Roster(
      tabs: tabs,
      machines: machines
        ?? found.map { Roster.Machine(id: $0, state: "connected", panes: 1, color: color(of: $0)) },
      numbering: numbering)
  }

  @Test("panes from two machines sit in one flat list of tabs")
  func daemonsAreGrouped() {
    let roster = roster([
      tab("local", panes: [pane("local", "w1:p1")]),
      tab("devenv", place: 2, panes: [pane("devenv", "w1:p1")]),
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])

    // No heading per machine: a tab may hold panes on two, so grouping by machine would be a
    // list that no longer describes the window beside it (MIP-2).
    #expect(rows.filter(\.isHeader).isEmpty)
    // The core's order, not re-sorted here. A list that sorted for itself would disagree
    // with the window it sits beside for any arrangement but the alphabetical one.
    #expect(rows.compactMap(\.pane?.daemon) == ["local", "devenv"])
    // And with two machines attached, every pane row says which it is on, in the color the core
    // gave that machine. With one it says nothing, because the answer would be the same on
    // every row.
    #expect(
      rows.compactMap(\.machine) == [
        SidebarModel.MachineMark(daemon: "local", color: "#e5484d"),
        SidebarModel.MachineMark(daemon: "devenv", color: "#8d9440"),
      ])
  }

  @Test("one machine marks nothing, and a heading carries its machine's mark")
  func theMachineMarkIsTheListsOwnLegend() {
    let alone = SidebarModel.rows(
      roster: roster([tab("local", panes: [pane("local", "w1:p1")])]), agents: [:])
    #expect(alone.allSatisfy { $0.machine == nil })

    // Two machines, one of them holding nothing, so it gets a heading. The heading's mark is the
    // one its panes would carry, which is what lets somebody learn the colors from the list.
    let rows = SidebarModel.rows(
      roster: roster(
        [tab("local", panes: [pane("local", "w1:p1")])],
        machines: [
          Roster.Machine(id: "local", state: "connected", panes: 1, color: "#e5484d"),
          Roster.Machine(id: "devenv", state: "disconnected", panes: 0, color: "#8d9440"),
        ]),
      agents: [:])
    let heading = try? #require(rows.first { $0.isMachine })
    #expect(heading?.machine == SidebarModel.MachineMark(daemon: "devenv", color: "#8d9440"))
    let paneRow = try? #require(rows.first { $0.isPane })
    #expect(paneRow?.machine == SidebarModel.MachineMark(daemon: "local", color: "#e5484d"))
    // A color says which machine to somebody who has learned the colors; hovering says it to
    // everybody else, and VoiceOver reads the same text.
    #expect(paneRow.map(SidebarModel.details(of:))?.contains("on local") == true)
  }

  /// What the sidebar's partial redraw rests on.
  ///
  /// One agent transition is the most frequent thing that happens in a window full of them, and
  /// the list redraws only the rows that came out different rather than reloading the table -
  /// which is what keeps the shell from undoing the core's care to make an agent-state change
  /// cost that change rather than a walk of every pane. That optimisation is only correct while
  /// a row is a function of its own subject: the moment one carries something window-wide - a
  /// total, a "how many are working" - every row differs on every blink and the diff quietly
  /// stops saving anything while still looking right.
  @Test("one agent changing state changes one row and leaves the rest identical")
  func aStateChangeTouchesOneRow() {
    let roster = roster([
      tab(
        "local",
        panes: [
          pane("local", "w1:p1", place: 1), pane("local", "w1:p2", place: 2),
          pane("local", "w1:p3", place: 3),
        ])
    ])
    let before = SidebarModel.rows(roster: roster, agents: [:])
    let after = SidebarModel.rows(
      roster: roster, agents: [PaneKey(daemon: "local", pane: "w1:p2"): "working"])

    #expect(before.count == after.count)
    let moved = before.indices.filter { before[$0] != after[$0] }
    #expect(moved.count == 1)
    #expect(after[moved[0]].pane == PaneKey(daemon: "local", pane: "w1:p2"))
  }

  @Test("two daemons handing out one pane id are two rows")
  func paneIdsAreScopedToTheirDaemon() {
    // The whole reason a row is keyed by the pair. Collapsing these would put one machine's
    // agent state on the other's row, and clicking it would open the wrong pane.
    let roster = roster([
      tab("local", panes: [pane("local", "w1:p1")]),
      tab("devenv", place: 2, panes: [pane("devenv", "w1:p1")]),
    ])
    let rows = SidebarModel.rows(
      roster: roster,
      agents: [
        PaneKey(daemon: "local", pane: "w1:p1"): "working",
        PaneKey(daemon: "devenv", pane: "w1:p1"): "blocked",
      ])

    let panes = rows.filter { $0.isPane }
    #expect(panes.count == 2)
    #expect(panes.map(\.state) == ["working", "blocked"])
  }

  @Test("a pane the core has said nothing about is unknown, not idle")
  func silenceIsNotSuccess() {
    // The roster and the states are two messages and arrive in either order, so a list built
    // from the first alone has no state for anything. Reading that as idle would paint a
    // window full of running agents as a window with nothing to do.
    let roster = roster([
      tab("local", panes: [pane("local", "w1:p1")])
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])

    #expect(rows.last?.state == "unknown")
    #expect(
      PaneAppearance.defaultBorderColor(state: "unknown")
        != PaneAppearance.defaultBorderColor(state: "idle"))
  }

  @MainActor
  @Test("the dot agrees with the border the same state draws on a pane")
  func theListAgreesWithTheWindow() {
    // Two places show one state. A sidebar that picked its own palette would make a user
    // check both and trust neither. That now has to survive a repainted state too: the
    // colours are a person's to change, and a file that moved the border and not the dot
    // would be the same failure arriving by a new route.
    defer { PaneAppearance.adopt(chrome: .none) }
    let repainted = Core.Chrome(
      divider: nil, focusRing: nil,
      agents: Core.AgentColors(working: "#7aa2f7", blocked: "#ff9e64"))
    for chrome in [Core.Chrome.none, repainted] {
      PaneAppearance.adopt(chrome: chrome)
      for state in ["working", "blocked", "done", "idle", "unknown"] {
        #expect(SidebarModel.dotColor(state: state) == PaneAppearance.borderColor(state: state))
      }
    }
  }

  @Test("a row says whether anything is showing its pane")
  func offScreenPanesAreMarked() {
    let roster = roster([
      tab(
        "local",
        panes: [
          pane("local", "w1:p1", onScreen: true), pane("local", "w1:p9", onScreen: false),
        ])
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:]).filter { $0.isPane }

    #expect(rows.map(\.onScreen) == [true, false])
  }

  @Test("a URL canvas nobody titled shows its page title once, after Canvas")
  func urlCanvasRowsTakeThePagesTitle() {
    func canvas(_ id: String, _ kind: CanvasInfo.Kind, given: String = "") -> Roster.Pane {
      Roster.Pane(
        key: PaneKey(daemon: "local", pane: id), place: 1, tabPress: 0, press: 1, label: id,
        onScreen: true, callsign: id,
        canvas: CanvasInfo(revision: 1, kind: kind, title: given))
    }
    let site = canvas("site", .url)
    let named = canvas("named", .url, given: "Docs")
    let notes = canvas("notes", .markdown)
    let titles = Dictionary(
      uniqueKeysWithValues: [site, named, notes].map { ($0.key, "The Page") })
    let rows = SidebarModel.rows(
      roster: roster([site, named, notes]), agents: [:], pageTitles: titles
    ).filter(\.isPane)

    #expect(rows.map(\.stateLine) == ["Canvas · The Page", "Canvas · Docs", "Canvas"])
    #expect(rows.map(\.taskLine) == ["", "", ""])
    #expect(rows.map(\.title) == ["", "", ""])
    #expect(rows.map(\.subtitle) == ["", "", ""])
    let untold = SidebarModel.rows(roster: roster([site]), agents: [:]).filter(\.isPane)
    #expect(untold.map(\.stateLine) == ["Canvas"])
    #expect(untold.map(\.taskLine) == [""])
  }

  @Test("an empty roster has no rows")
  func nothingIsNothing() {
    #expect(SidebarModel.rows(roster: Roster(tabs: []), agents: [:]).isEmpty)
  }

  @Test("a lone tab keeps its caption and its panes still have direct chords")
  @MainActor func oneTabHasAnUnnumberedCaption() throws {
    let one = tab("local", onScreen: true, color: "red", panes: [pane("local", "w1:p1")])
    let rows = SidebarModel.rows(roster: roster([one]), agents: [:])
    let numbered = tab(
      "local", press: 1, onScreen: true, color: "red",
      panes: [pane("local", "w1:p1", tabPress: 1, press: 0)])
    let two = SidebarModel.rows(
      roster: roster(
        [numbered, tab("local", "w1:t2", place: 2, press: 2, panes: [])],
        numbering: .tabs),
      agents: [:])

    #expect(rows.map(\.kind) == [.tab(press: 0), .pane(tabPress: 0, press: 1)])
    let row = try #require(rows.first)
    let after = try #require(two.first)
    let view = SidebarRowView()
    view.frame = CGRect(x: 0, y: 0, width: 200, height: SidebarModel.height(of: row))
    view.show(row)
    view.layoutSubtreeIfNeeded()
    let frame = view.firstLineFrame
    let band = view.shownBand
    let fold = try #require(view.foldControlFrame)
    #expect(view.shownKeys.isEmpty)
    #expect(frame.minX - fold.maxX < KeycapView.width, "no blank where a key would be")
    view.show(after)
    view.layoutSubtreeIfNeeded()
    #expect(view.shownKeys == [1])
    #expect(view.firstLineFrame.minX > frame.minX)
    #expect(view.shownBand == band)
  }

  @Test("a band colors the caption and outline while state colors stay on the pane")
  @MainActor func tabColorsAndStateColorsStaySeparate() throws {
    let blocked = pane("local", "w1:p1", callsign: "otter")
    let stuck = pane("local", "w1:p2", callsign: "lynx", color: "#58948a")
    let agents: [PaneKey: PaneAgent] = [blocked.key: "blocked", stuck.key: "stuck"]
    func rows(color: String, folded: Bool = false) -> [SidebarModel.Row] {
      let tab = tab("local", onScreen: true, folded: folded, color: color, panes: [blocked, stuck])
      return SidebarModel.rows(roster: roster([tab]), agents: agents)
    }
    let plain = rows(color: "")
    let colored = rows(color: "magenta")
    #expect(colored.map { $0.tabBlock?.place } == [.top, .middle, .bottom])
    #expect(colored.map(\.paneColor) == ["", "", "#58948a"])

    let view = SidebarRowView()
    view.show(plain[0])
    let neutral = try #require(view.shownTabOutline)
    #expect(view.shownBand == nil)
    #expect(view.showsFoldControl && view.shownKeys.isEmpty)
    view.show(colored[0])
    let outline = try #require(view.shownTabOutline)
    #expect(outline != neutral)
    #expect(view.shownBand != nil)
    let folded = try #require(rows(color: "magenta", folded: true).first)
    view.show(folded)
    #expect(folded.tabBlock?.place == .only)
    #expect(view.shownBand != nil && view.shownTabOutline == outline)

    for index in [1, 2] {
      view.show(plain[index])
      let state = view.shownStateColors
      #expect(state.tint != nil && state.edge != nil)
      view.show(colored[index])
      #expect(view.shownBand == nil)
      #expect(view.shownTabOutline == outline)
      #expect(view.shownStateColors.tint == state.tint)
      #expect(view.shownStateColors.edge == state.edge)
      #expect((view.shownChip != nil) == (index == 2))
    }
    view.show(plain[1])
    #expect(view.shownChip == nil)
  }

  /// The rows of one tab holding two panes, the last in `state`, each drawn 200 points wide.
  @MainActor
  private func drawnBlock(onScreen: Bool, last state: String = "idle") throws
    -> [(row: SidebarModel.Row, pixels: NSBitmapImageRep)]
  {
    let panes = [
      pane("local", "w1:p1", callsign: "otter"), pane("local", "w1:p2", callsign: "lynx"),
    ]
    let rows = SidebarModel.rows(
      roster: roster([tab("local", onScreen: onScreen, panes: panes)]),
      agents: [panes[0].key: "idle", panes[1].key: PaneAgent(state: state)])
    return try rows.map { row in
      let view = SidebarRowView()
      view.frame = CGRect(x: 0, y: 0, width: 200, height: SidebarModel.height(of: row))
      view.show(row)
      view.layoutSubtreeIfNeeded()
      let pixels = try #require(
        NSBitmapImageRep(
          bitmapDataPlanes: nil, pixelsWide: 200, pixelsHigh: Int(view.frame.height),
          bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
          colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0))
      let context = try #require(NSGraphicsContext(bitmapImageRep: pixels)?.cgContext)
      try #require(view.layer).render(in: context)
      return (row, pixels)
    }
  }

  @Test("the panel behind the tab on screen has straight sides from its first row to its last")
  @MainActor func thePanelIsOneRectangle() throws {
    let block = try drawnBlock(onScreen: true)
    #expect(block.map(\.row.panel) == [.top, .middle, .bottom])
    for (index, drawn) in block.enumerated() {
      let bottom = drawn.pixels.pixelsHigh - 1
      let joins = (index == 0 ? [] : [0, 1]) + (index == 2 ? [] : [bottom - 1, bottom])
      let side = drawn.pixels.colorAt(x: 4, y: bottom / 2)
      #expect((side?.alphaComponent ?? 0) > 0.9)
      for y in joins {
        #expect(drawn.pixels.colorAt(x: 4, y: y) == side, "row \(index), \(y) from its top")
        #expect(drawn.pixels.colorAt(x: 195, y: y) == side, "row \(index), \(y) from its top")
      }
    }
  }

  @Test(
    "a crashed last row is tinted inside its tab's outline, and leaves the outline's line whole")
  @MainActor func aTintStaysInsideTheOutline() throws {
    let calm = try #require(try drawnBlock(onScreen: false).last)
    let crashed = try #require(try drawnBlock(onScreen: false, last: "crashed").last)
    #expect(crashed.row.isTinted)
    let bottom = calm.pixels.pixelsHigh - 1
    #expect(crashed.pixels.pixelsHigh == calm.pixels.pixelsHigh)
    for y in (bottom - 2)...bottom {
      #expect(
        crashed.pixels.colorAt(x: 100, y: y) == calm.pixels.colorAt(x: 100, y: y),
        "\(bottom - y) points above the bottom")
    }
    #expect(crashed.pixels.colorAt(x: 100, y: 3) != calm.pixels.colorAt(x: 100, y: 3))
  }

  @Test("every tab has its own caption across all machines")
  func everyTabGetsACaption() {
    // Including the tabs on a daemon that only holds one. Captions in patches would read as a
    // boundary that comes and goes, which is worse than one that is always there.
    let roster = roster([
      tab(
        "local", "w1:t1", place: 1, label: "one", onScreen: true,
        panes: [pane("local", "w1:p1", place: 1)]),
      tab(
        "local", "w1:t2", place: 2, label: "two",
        panes: [pane("local", "w1:p2", place: 2)]),
      tab(
        "devenv", "w1:t1", place: 3, label: "three",
        panes: [pane("devenv", "w1:p1", place: 3)]),
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])

    let kinds: [SidebarModel.Kind] = [
      .tab(press: 0), .pane(tabPress: 0, press: 1), .tab(press: 0), .pane(tabPress: 0, press: 2),
      .tab(press: 0), .pane(tabPress: 0, press: 3),
    ]
    #expect(rows.map(\.kind) == kinds)
    #expect(rows.filter { $0.isTab }.map(\.label) == ["one", "two", "three"])
  }

  /// The window both cases below are about, at rest and then one press in.
  ///
  /// Stated once because the two cases have to be the *same* window a keystroke apart - that is
  /// what makes "nothing moved" an assertion rather than two lists that happen to agree. The
  /// first tab holds one pane, so it does not arm and its pane's chord is the one press onto
  /// the tab: ⌘1 ⌘1 would be two tab jumps rather than that pane.
  private func aWindowOfTwoTabs(armed: Bool) -> Roster {
    roster(
      [
        tab(
          "local", "w1:t1", place: 1, press: 1, onScreen: !armed,
          panes: [pane("local", "w1:p1", place: 1, tabPress: 1, press: 0)]),
        tab(
          "local", "w1:t2", place: 2, press: 2, armed: armed, onScreen: armed,
          panes: [
            pane("local", "w1:p2", place: 2, tabPress: 2, press: 1),
            pane("local", "w1:p3", place: 3, tabPress: 2, press: 2),
          ]),
      ], numbering: armed ? .panesInTab : .tabs)
  }

  /// What every row of that window carries, which is the same before and after a press.
  private var twoTabChords: [SidebarModel.Kind] {
    [
      .tab(press: 1), .pane(tabPress: 1, press: 0),
      .tab(press: 2), .pane(tabPress: 2, press: 1), .pane(tabPress: 2, press: 2),
    ]
  }

  @Test("every row carries the whole chord that reaches it")
  func everyRowDrawsItsWholeChord() {
    // What a window of two tabs looks like before anything is pressed. Every
    // pane says its own address, including the ones in the tab nothing is showing - which is
    // the case the change was for: knowing what to press to reach an agent used to cost a
    // press and a second look (kan a_2LSUoy7dd).
    let rows = SidebarModel.rows(roster: aWindowOfTwoTabs(armed: false), agents: [:])

    #expect(rows.map(\.kind) == twoTabChords)
    // Nothing is half-typed, so every press is a reference rather than a live keystroke.
    #expect(rows.contains { $0.isSecondPress } == false)
  }

  @Test("a press names a tab without moving a single number in the list")
  func aPressMarksTheArmedTabInsteadOfMoving() {
    // The same window one keystroke later. The numbers used to move here - onto the named
    // tab's panes and off everything else - which is what left a pane in an unfocused tab with
    // no readable address and made a digit mean different things depending on what you had
    // already pressed. What ⌘2 changes now is which presses are live.
    let rows = SidebarModel.rows(roster: aWindowOfTwoTabs(armed: true), agents: [:])

    #expect(rows.map(\.kind) == twoTabChords)

    // The mark is the whole of the replacement: exactly the named tab's panes say that their
    // second press is the keystroke about to be made, and nothing else in the list does. A
    // caption never can - its own press is a first press or none.
    let live = rows.filter(\.isSecondPress)
    #expect(
      live.map(\.pane) == [
        PaneKey(daemon: "local", pane: "w1:p2"), PaneKey(daemon: "local", pane: "w1:p3"),
      ])
  }

  @Test("a row can be dropped on a pane row on either machine, and on a caption")
  func aDropMayCrossMachines() throws {
    let roster = roster([
      tab(
        "local", "w1:t1", place: 1, label: "here", onScreen: true,
        panes: [pane("local", "w1:p1", place: 1), pane("local", "w1:p2", place: 2)]),
      tab(
        "devenv", "w2:t1", place: 2, label: "there",
        panes: [pane("devenv", "w2:p1", place: 3)]),
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])
    let dragged = PaneKey(daemon: "local", pane: "w1:p1")

    let sameDaemon = try #require(rows.first { $0.pane == PaneKey(daemon: "local", pane: "w1:p2") })
    let otherDaemon = try #require(
      rows.first { $0.pane == PaneKey(daemon: "devenv", pane: "w2:p1") })
    let caption = try #require(rows.first { $0.isTab })

    #expect(SidebarModel.canArrange(dragged, onto: sameDaemon))
    // Beside another machine's pane is a place in a tab's tree like any other (MIP-8).
    #expect(SidebarModel.canArrange(dragged, onto: otherDaemon))
    #expect(SidebarModel.canArrange(dragged, onto: caption))
  }

  @Test("dropping a row on itself is allowed and means nothing")
  func aDropOnItselfIsNotAnError() throws {
    // An accidental drag, which is a mistake with no cost. Refusing it would put a cursor
    // change and a log line in front of somebody who twitched, and the core answers it by
    // doing nothing.
    let roster = roster([
      tab("local", panes: [pane("local", "w1:p1", place: 1)])
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])
    let itself = PaneKey(daemon: "local", pane: "w1:p1")

    let row = try #require(rows.first { $0.isPane })

    #expect(SidebarModel.canArrange(itself, onto: row))
  }

  @Test("the number on a row is the pane's place, counting across the whole window")
  func paneNumbersCrossDaemons() {
    // The chord's half of the same fact the caption test above covers for tabs: ⌘3 is the third
    // numbered row down the sidebar, whichever machine holds it. The number comes from the core
    // rather than from the row's position here, so a shell that renumbered for itself would
    // show one number and the keyboard would mean another.
    let roster = roster([
      tab(
        "local", "w1:t1", place: 1, onScreen: true,
        panes: [pane("local", "w1:p1", place: 1), pane("local", "w1:p2", place: 2)]),
      tab("devenv", "w1:t1", place: 2, panes: [pane("devenv", "w1:p1", place: 3)]),
    ])

    let rows = SidebarModel.rows(roster: roster, agents: [:])

    #expect(
      rows.filter { $0.isPane }.map(\.kind)
        == [
          .pane(tabPress: 0, press: 1), .pane(tabPress: 0, press: 2), .pane(tabPress: 0, press: 3),
        ])
  }

  @Test("a tab caption says whether a region is showing it")
  func theTabOnScreenIsMarked() {
    // Which tab you are looking at is a different question from which pane you are typing
    // into, and in a two-region window they are two different tabs. The caption answers the
    // first; the keyboard highlight answers the second.
    let roster = roster([
      tab("local", "w1:t1", place: 1, onScreen: true, panes: [pane("local", "w1:p1")]),
      tab("local", "w1:t2", place: 2, onScreen: false, panes: [pane("local", "w1:p2")]),
    ])
    let rows = SidebarModel.rows(roster: roster, agents: [:]).filter {
      if case .tab = $0.kind { return true }
      return false
    }

    #expect(rows.map(\.onScreen) == [true, false])
  }

  @Test("a pane can be dropped on a caption from any machine, and on a machine's row from none")
  func aDropOnACaptionMayCrossMachines() throws {
    // What MIP-2 stage four is, as a gesture: dragging a devenv agent onto a laptop tab's
    // caption puts it in that tab. The pane stays on the devenv - it is a process - and what
    // changes is which tab it belongs to, which is why this one drop may cross machines where a
    // drop onto a pane row may not.
    let roster = roster(
      [
        tab(
          "local", "w1:t1", place: 1, label: "here", onScreen: true,
          panes: [pane("local", "w1:p1", place: 1)]),
        tab(
          "devenv", "w2:t1", place: 2, label: "there", panes: [pane("devenv", "w2:p1", place: 2)]),
      ],
      machines: [
        Roster.Machine(id: "local", state: "connected", panes: 1),
        Roster.Machine(id: "devenv", state: "connected", panes: 0),
      ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])
    let onDevenv = PaneKey(daemon: "devenv", pane: "w2:p1")

    let laptopCaption = try #require(rows.first { $0.isTab && $0.tab == "w1:t1" })
    #expect(SidebarModel.canArrange(onDevenv, onto: laptopCaption))

    // A machine's row names no tab, so there is nothing to ask for.
    let machine = try #require(rows.first { $0.isMachine })
    #expect(!SidebarModel.canArrange(onDevenv, onto: machine))
  }

  @Test("the human's groups take no rows in the list, whatever waits in them")
  func theHumansGroupsAreNotListed() {
    let groups = [
      SidebarModel.MessageGroup(daemon: "local", group: "review", unread: 3, toYou: 1),
      SidebarModel.MessageGroup(daemon: "local", group: "standup", unread: 0, toYou: 0),
    ]
    let roster = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let rows = SidebarModel.rows(roster: roster, agents: [:], groups: groups)
    // What waits in a group reaches the person through the Needs you strip, and every group is
    // in the Conversations menus (Fencil `conversations-menus`).
    #expect(rows.map(\.label) == ["w1:t1", "w1:p1"])
    #expect(rows == SidebarModel.rows(roster: roster, agents: [:]))
    #expect(
      ConversationsMenu.entries(groups: groups, roster: roster).map(\.title)
        == ["review (3 unread)", "standup"])
  }

  /// A hidden pane is out of every window, so it is listed apart and numbered by nothing; picking
  /// its row goes to it, which brings it back.
  @Test("hidden panes are listed under a caption of their own, after the window's tabs")
  func hiddenPanesAreListedApart() {
    let hiddenTab = tab(
      "local", "w1:t9", place: 0, panes: [pane("local", "w1:p9", place: 0, press: 0)])
    let base = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering, hidden: [hiddenTab])
    let groups = [SidebarModel.MessageGroup(daemon: "local", group: "review", unread: 0, toYou: 0)]
    let rows = SidebarModel.rows(roster: roster, agents: [:], groups: groups)

    #expect(rows.map(\.label) == ["w1:t1", "w1:p1", "Hidden", "w1:p9"])
    let caption = rows[2]
    #expect(caption.kind == .hidden(panes: 1, tally: "", collapsed: false))
    #expect(caption.isHiddenCaption && caption.isHeader && !caption.isDestination)
    #expect(caption.state.isEmpty, "an open caption's rows carry their own states")
    #expect(SidebarModel.accessories(of: caption) == [.disclosure(collapsed: false)])
    let hidden = rows[3]
    #expect(hidden.hidden && hidden.isPane && hidden.isDestination)
    #expect(hidden.kind == .pane(tabPress: 0, press: 0), "no chord reaches a hidden pane")
    #expect(!rows[1].hidden)
    #expect(roster.panes.map(\.key.pane) == ["w1:p1"], "a hidden pane is drawn by nothing")
    #expect(
      roster.pane(PaneKey(daemon: "local", pane: "w1:p9"))?.key.pane == "w1:p9",
      "a hidden pane's entry is found, so renaming its row starts from its name")
    #expect(SidebarModel.draggedTab(of: hidden) == nil)
    #expect(!SidebarModel.canArrange(PaneKey(daemon: "local", pane: "w1:p1"), onto: hidden))

    let none = SidebarModel.rows(roster: base, agents: [:])
    #expect(!none.contains { $0.isHiddenCaption }, "no caption over no hidden panes")
  }

  /// Folded, the caption stands in for its panes: it says how many there are and paints the
  /// most urgent state among them, so a hidden agent that is blocked is not lost from the list.
  @Test("a folded Hidden caption draws no panes, and says how many and the most urgent state")
  func aFoldedHiddenCaptionSummarizesItsPanes() {
    let ids = ["w1:p7", "w1:p8", "w1:p9"]
    let hiddenTab = tab(
      "local", "w1:t9", place: 0, panes: ids.map { pane("local", $0, place: 0, press: 0) })
    let base = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering, hidden: [hiddenTab])
    let key = { PaneKey(daemon: "local", pane: $0) }
    let agents: [PaneKey: PaneAgent] = [
      key("w1:p7"): "done", key("w1:p8"): "blocked", key("w1:p9"): "working",
    ]

    let rows = SidebarModel.rows(roster: roster, agents: agents, hiddenCollapsed: true)
    #expect(
      rows.map(\.label) == ["w1:t1", "w1:p1", "Hidden"], "a folded caption still drew its panes")
    let caption = rows[2]
    #expect(
      caption.kind == .hidden(panes: 3, tally: "1 blocked · 1 done · 1 working", collapsed: true))
    #expect(caption.state == "blocked", "a blocked hidden agent was lost behind the fold")
    #expect(
      SidebarModel.accessories(of: caption) == [.hiddenPanes(3), .disclosure(collapsed: true)])
    #expect(SidebarModel.summary(of: caption) == "3 hidden panes · 1 blocked · 1 done · 1 working")

    let open = SidebarModel.rows(roster: roster, agents: agents)
    #expect(open.map(\.label) == ["w1:t1", "w1:p1", "Hidden"] + ids)
    #expect(SidebarModel.summary(of: open[2]) == nil)
  }

  @Test("a folded Hidden caption counts the helpers of its panes, and says when one is blocked")
  func aFoldedHiddenCaptionCountsHelpers() {
    let helper = { (id: String, parent: String) in
      Roster.Pane(
        key: PaneKey(daemon: "local", pane: id), label: id, onScreen: false, parent: parent,
        under: parent)
    }
    let base = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering,
      hidden: [
        tab("local", "w1:t8", place: 0, panes: [pane("local", "w1:p8", place: 0, press: 0)]),
        tab(
          "local", "w1:t9", place: 0, panes: [helper("w1:h1", "w1:p8"), helper("w1:g1", "w1:h1")]),
      ])
    let key = { PaneKey(daemon: "local", pane: $0) }
    let agents: [PaneKey: PaneAgent] = [
      key("w1:p8"): "idle", key("w1:h1"): "working", key("w1:g1"): "blocked",
    ]

    let caption = SidebarModel.rows(roster: roster, agents: agents, hiddenCollapsed: true).last

    #expect(caption?.kind == .hidden(panes: 3, tally: "1 blocked · 1 working", collapsed: true))
    #expect(caption?.state == "blocked")
  }

  /// The panes and hidden helpers the helper cases share: `w1:p1` made `w1:h1` and `w1:h2`, and
  /// `w1:h1` made `w1:g1`, which the roster lists last.
  private func rosterWithHelpers() -> (roster: Roster, base: Roster, helpersTab: Roster.Tab) {
    let helper = { (id: String, parent: String) in
      Roster.Pane(
        key: PaneKey(daemon: "local", pane: id), label: id, onScreen: false,
        directory: "/src/\(id.suffix(2))", parent: parent, under: parent)
    }
    let helpersTab = tab(
      "local", "w1:t2", place: 0,
      panes: [helper("w1:h1", "w1:p1"), helper("w1:h2", "w1:p1"), helper("w1:g1", "w1:h1")])
    let base = roster([
      tab("local", panes: [pane("local", "w1:p1"), pane("local", "w1:p2", place: 2)])
    ])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering, hidden: [helpersTab])
    return (roster, base, helpersTab)
  }

  /// A hidden helper of a pane with a row is a pill on that pane's entry, as the core says who is
  /// under whom, and a helper's own helpers are pills on the same entry, in one flat list (MIP-7;
  /// Fencil `agent-list-rows`). Opened, each is listed under the entry on a line of its own,
  /// numbered by nothing. They leave the Hidden caption, which keeps only what somebody hid by
  /// hand and is gone when nobody did.
  @Test("a pane's hidden helpers, and theirs, are pills on its entry and open into one flat list")
  func helpersArePillsOnTheirParent() {
    let key = { PaneKey(daemon: "local", pane: $0) }
    let (roster, base, helpersTab) = rosterWithHelpers()
    let agents: [PaneKey: PaneAgent] = [
      key("w1:h1"): "working", key("w1:h2"): "idle",
      key("w1:g1"): agent("blocked", since: 120, now: now),
    ]

    let folded = SidebarModel.rows(roster: roster, agents: agents, now: now)
    #expect(folded.map(\.label) == ["w1:t1", "w1:p1", "w1:p2"], "helpers took rows of their own")
    let entry = folded[1]
    // Depth-first in the roster's order: a helper, then the helpers it made, then the next.
    #expect(entry.helpers.map(\.name) == ["w1:h1", "w1:g1", "w1:h2"])
    #expect(entry.helpers.map(\.state) == ["working", "blocked", "idle"])
    #expect(entry.helpers.map(\.madeBy) == ["w1:p1", "w1:h1", "w1:p1"])
    #expect(!entry.helpersOpen)
    #expect(folded[2].helpers.isEmpty)
    #expect(!folded.contains { $0.isHiddenCaption }, "only helpers were hidden")
    #expect(
      SidebarModel.details(of: entry.helpers[1]) == "w1:g1: Blocked 2m\n/src/g1\nmade by w1:h1")
    #expect(SidebarModel.details(of: entry.helpers[0]).hasPrefix("w1:h1: working\n"))
    #expect(SidebarModel.helpersSummary(entry.helpers) == "3 helpers · 1 blocked · 1 working")
    #expect(SidebarModel.details(of: entry).contains("3 helpers · 1 blocked · 1 working"))
    // The pill's hover text shows a time though the entry's own lines show none, so the entry
    // counts as timed and a minute passing draws it again.
    #expect(SidebarModel.showsTime(in: entry), "a timed helper's hover text would go stale")
    #expect(!SidebarModel.showsTime(in: folded[2]))
    let later = SidebarModel.rows(
      roster: roster, agents: agents, now: now.addingTimeInterval(60))
    #expect(SidebarModel.changes(from: folded, to: later)?.redraw == IndexSet(integer: 1))

    let open = SidebarModel.rows(roster: roster, agents: agents, helpersOpen: [key("w1:p1")])
    #expect(open.map(\.label) == ["w1:t1", "w1:p1", "w1:h1", "w1:g1", "w1:h2", "w1:p2"])
    #expect(open[1].helpersOpen && open[1].helpers.count == 3)
    for row in open[2...4] {
      #expect(row.isHelper && row.hidden && row.depth == 1, "\(row.label) is not listed flat")
      #expect(row.kind == .pane(tabPress: 0, press: 0))
      #expect(row.helpers.isEmpty, "a listed helper draws no pills of its own")
    }
    #expect(!open[1].isHelper && !open[5].isHelper)
    #expect(
      roster.helpers(of: key("w1:p1")) == ContextMenuModel.Helpers(canShow: true, canHide: false))
    #expect(roster.helpers(of: key("w1:p2")) == nil, "a pane with no helpers has nothing to offer")

    // A pane somebody hid by hand stays under the caption, which counts only it.
    let byHand = tab(
      "local", "w1:t3", place: 0, panes: [pane("local", "w1:p9", place: 0, press: 0)])
    let both = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering,
      hidden: [helpersTab, byHand])
    let rows = SidebarModel.rows(roster: both, agents: agents, hiddenCollapsed: true)
    #expect(rows.last?.kind == .hidden(panes: 1, tally: "", collapsed: true))
  }

  @Test("showing a helper tab keeps each helper line and its place under the parent")
  @MainActor func shownHelpersKeepTheirRows() throws {
    let parent = PaneKey(daemon: "local", pane: "w1:p1")
    let first = PaneKey(daemon: "local", pane: "w1:h1")
    let second = PaneKey(daemon: "remote", pane: "w1:h2")
    func rows(
      shown: PaneKey?, keyboard: PaneKey, expanded: Bool, spanning: Bool = false,
      folded: Bool = false
    ) -> [SidebarModel.Row] {
      let base = tab(
        "local", "w1:t1",
        onScreen: keyboard == parent, folded: folded,
        panes: [
          pane("local", parent.pane, onScreen: keyboard == parent),
          pane("local", "w1:p2", place: 2),
        ])
      let tabs = [first, second].enumerated().map { at, key in
        let helper = Roster.Pane(
          key: key, label: key.pane, onScreen: key == keyboard, parent: parent.pane,
          under: parent.pane, helperOrder: UInt32(at + 1))
        let id = spanning ? "w1:t2" : "w1:t\(at + 2)"
        return Roster.Tab(
          id: id, daemons: [key.daemon], place: 0, label: id,
          onScreen: key == keyboard, nestedHelpers: true,
          panes: [helper])
      }
      let (visible, hidden) = (
        tabs.filter { $0.panes[0].key == shown },
        tabs.filter { $0.panes[0].key != shown }
      )
      let roster = Roster(
        tabs: [base] + visible, hidden: hidden)
      return SidebarModel.rows(
        roster: roster, agents: [:], keyboard: keyboard,
        helpersOpen: expanded ? [parent] : [], now: now)
    }

    let hidden = rows(shown: nil, keyboard: parent, expanded: true)
    let shown = rows(shown: second, keyboard: second, expanded: true)
    #expect(shown.map(\.label) == ["w1:t1", "w1:p1", "w1:h1", "w1:h2", "w1:p2"])
    try #require(hidden.map(\.label) == shown.map(\.label))
    #expect(shown[1].helpers == hidden[1].helpers)
    #expect(shown[2].isHelper && shown[2].hidden && !shown[2].onScreen)
    #expect(shown[3].isHelper && !shown[3].hidden && shown[3].onScreen && shown[3].hasKeyboard)
    #expect(SidebarModel.changes(from: hidden, to: shown)?.remeasure == IndexSet())
    let away = rows(shown: second, keyboard: parent, expanded: true)
    #expect(away.map(\.label) == shown.map(\.label))
    let awayHelper = try #require(away.first { $0.pane == second })
    #expect(!awayHelper.hidden && !awayHelper.onScreen && !awayHelper.hasKeyboard)
    #expect(rows(shown: first, keyboard: first, expanded: true).map(\.label) == shown.map(\.label))
    let closed = rows(shown: second, keyboard: second, expanded: false)
    #expect(closed.map(\.label) == ["w1:t1", "w1:p1", "w1:p2"])
    #expect(closed.filter(\.hasKeyboard).compactMap(\.pane) == [parent])
    let settling = rows(shown: second, keyboard: second, expanded: true, spanning: true)
    #expect(settling.map(\.label) == shown.map(\.label))
    #expect(settling.first { $0.pane == second }?.hidden == false)
    let folded = rows(shown: second, keyboard: second, expanded: true, folded: true)
    let caption = try #require(folded.first)
    #expect(folded.map(\.label) == ["w1:t1"])
    #expect(caption.foldedPanes.map(\.key).suffix(2) == [first, second])
    #expect(caption.hasKeyboard)
    let view = SidebarRowView()
    view.frame = NSRect(x: 0, y: 0, width: 200, height: SidebarModel.height(of: caption))
    view.show(caption)
    view.layoutSubtreeIfNeeded()
    let marker = try #require(view.keyboardMarkFrame)
    #expect(!marker.isEmpty && view.bounds.contains(marker))
  }

  @Test("the shown helper of a hidden parent has its own numbered row")
  func shownHelperUnderHiddenParent() {
    let parent = pane("local", "w1:p1")
    let helperKey = PaneKey(daemon: "local", pane: "w1:h1")
    let helper = Roster.Pane(
      key: helperKey, place: 1, press: 1, label: "helper", onScreen: true, parent: parent.key.pane)
    let roster = Roster(
      tabs: [tab("local", "w1:t2", onScreen: true, panes: [helper])],
      hidden: [tab("local", "w1:t1", place: 0, panes: [parent])])
    let rows = SidebarModel.rows(
      roster: roster, agents: [:], keyboard: helperKey,
      hiddenCollapsed: true)
    #expect(rows.map(\.label) == ["w1:t2", "helper", "Hidden"])
    #expect(rows.filter(\.hasKeyboard).map(\.kind) == [.pane(tabPress: 0, press: 1)])
  }

  @Test("the sidebar uses the helper order shared with zeno window")
  func readsHelperOrder() throws {
    let fixture = URL(fileURLWithPath: #filePath)
      .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
      .appending(path: "corpus/snapshots/helper-list-order.txt")
    let lines = try String(contentsOf: fixture, encoding: .utf8).split(separator: "\n").dropFirst()
    let expected = lines[lines.startIndex].split(separator: " ").map(String.init)
    var parent = Zeno_RosterPane()
    parent.paneID = "parent"
    parent.label = parent.paneID
    var work = Zeno_RosterTab()
    work.tabID = "work"
    work.label = work.tabID
    work.place = 1
    work.panes = [parent]
    var roster = Zeno_RosterChanged()
    roster.tabs = [work]
    for line in lines.dropFirst() {
      let fields = line.split(separator: " ").map(String.init)
      var helper = Zeno_RosterPane()
      helper.paneID = fields[2]
      helper.label = helper.paneID
      helper.parent = parent.paneID
      helper.under = parent.paneID
      helper.helperOrder = try #require(UInt32(fields[0]))
      var part = Zeno_RosterTab()
      part.tabID = fields[1]
      part.label = part.tabID
      part.color = "blue"
      part.panes = [helper]
      if fields[3] == "shown" {
        part.nestedHelpers = true
        roster.tabs.append(part)
      } else {
        roster.hidden.append(part)
      }
    }
    let rows = SidebarModel.rows(
      roster: Roster(roster), agents: [:],
      helpersOpen: [PaneKey(daemon: "", pane: parent.paneID)])
    #expect(rows.map(\.label) == [work.label] + expected)
  }

  /// Hide Helpers takes back only a tab holding nothing but the pane's helpers, so a helper moved
  /// beside somebody's own panes does not make the item live.
  @Test("Hide Helpers is offered while a tab on screen holds nothing but the pane's helpers")
  func hideHelpersIsOfferedForATabOfHelpers() {
    let key = { PaneKey(daemon: "local", pane: $0) }
    let helper = { (id: String) in
      Roster.Pane(key: key(id), label: id, onScreen: false, parent: "w1:p1")
    }
    let mixed = roster([tab("local", panes: [pane("local", "w1:p1"), helper("w1:h1")])])
    #expect(
      mixed.helpers(of: key("w1:p1")) == ContextMenuModel.Helpers(canShow: false, canHide: false))
    let shown = roster([
      tab("local", panes: [pane("local", "w1:p1")]),
      tab("local", "w1:t2", place: 2, panes: [helper("w1:h1"), helper("w1:h2")]),
    ])
    #expect(
      shown.helpers(of: key("w1:p1")) == ContextMenuModel.Helpers(canShow: false, canHide: true))
  }

  @Test("a folded caption's dot is the most urgent state under it, and none for agents at rest")
  func theMostUrgentStateRanksAsTheCoreDoes() {
    #expect(SidebarModel.mostUrgent(["working", "done", "stuck", "blocked"]) == "blocked")
    #expect(SidebarModel.mostUrgent(["working", "done", "stuck"]) == "stuck")
    #expect(SidebarModel.mostUrgent(["working", "done", "crashed"]) == "crashed")
    #expect(SidebarModel.mostUrgent(["working", "done"]) == "done")
    #expect(SidebarModel.mostUrgent(["idle", "working"]) == "working")
    #expect(SidebarModel.mostUrgent(["idle", "waiting", "unknown", "unreachable"]) == nil)
  }

  @Test("a folded summary counts every state worth counting, working included")
  func aTallyCountsEveryStateWorthCounting() {
    #expect(
      SidebarModel.tally(["working", "done", "idle", "working", "done"]) == "2 done · 2 working")
    #expect(
      SidebarModel.tally(["working", "blocked", "error"]) == "1 blocked · 1 error · 1 working")
    #expect(SidebarModel.tally(["idle", "waiting", "unknown", "unreachable"]).isEmpty)
    #expect(SidebarModel.tally([]).isEmpty)
  }

  /// Seen on 0.24.0 (kan a_2x07yswZt): two working helpers, each with a finished helper of its own.
  /// The line under their parent took its count from the two it made and counted the most urgent
  /// state across all four, so it read `2 helpers · 2 done` while both were working. The pills
  /// count the list they draw, and say how many are working beside how many are done.
  @Test("a parent's helpers summary never reads done over helpers that are working")
  func helpersSummaryKeepsWorkingHelpersInView() {
    let key = { PaneKey(daemon: $0, pane: $1) }
    let helper = { (daemon: String, id: String, parent: String) in
      Roster.Pane(
        key: PaneKey(daemon: daemon, pane: id), label: id, onScreen: false, parent: parent,
        under: parent)
    }
    let helpersTab = tab(
      "local", "w1:t2", place: 0,
      panes: [
        helper("local", "w1:h1", "w1:p1"), helper("devenv", "w1:h2", "w1:p1"),
        helper("local", "w1:r1", "w1:h1"), helper("devenv", "w1:r2", "w1:h2"),
      ])
    let base = roster([tab("devenv", panes: [pane("devenv", "w1:p1")])])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering, hidden: [helpersTab])
    var agents: [PaneKey: PaneAgent] = [
      key("local", "w1:h1"): "working", key("devenv", "w1:h2"): "working",
      key("local", "w1:r1"): "done", key("devenv", "w1:r2"): "done",
      // A reviewer closed earlier: its last state is still held, and no roster lists it.
      key("local", "w1:r0"): "done",
    ]

    let entry = SidebarModel.rows(roster: roster, agents: agents)[1]
    #expect(entry.helpers.map(\.name) == ["w1:h1", "w1:r1", "w1:h2", "w1:r2"])
    #expect(SidebarModel.helpersSummary(entry.helpers) == "4 helpers · 2 done · 2 working")

    // States the window holds from before its daemons came back are replaced as each arrives, and
    // the entry is drawn again from what is held now.
    agents[key("local", "w1:h1")] = "done"
    agents[key("devenv", "w1:h2")] = "done"
    let stale = SidebarModel.rows(roster: roster, agents: agents)
    #expect(SidebarModel.helpersSummary(stale[1].helpers) == "4 helpers · 4 done")
    agents[key("local", "w1:h1")] = "working"
    agents[key("devenv", "w1:h2")] = "working"
    let fresh = SidebarModel.rows(roster: roster, agents: agents)
    #expect(SidebarModel.helpersSummary(fresh[1].helpers) == "4 helpers · 2 done · 2 working")
    #expect(SidebarModel.changes(from: stale, to: fresh)?.redraw == IndexSet(integer: 1))
  }

  /// A folded Hidden caption keeps the dot of the most urgent state, since a finish nobody has
  /// seen asks for somebody, and says how many are working beside it.
  @Test("a folded Hidden caption over a finished and a working agent says both")
  func aFoldedHiddenCaptionSaysWorkingBesideDone() {
    let hiddenTab = tab(
      "local", "w1:t9", place: 0,
      panes: ["w1:p8", "w1:p9"].map { pane("local", $0, place: 0, press: 0) })
    let base = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering, hidden: [hiddenTab])
    let agents: [PaneKey: PaneAgent] = [
      PaneKey(daemon: "local", pane: "w1:p8"): "done",
      PaneKey(daemon: "local", pane: "w1:p9"): "working",
    ]

    let caption = SidebarModel.rows(roster: roster, agents: agents, hiddenCollapsed: true)[2]
    #expect(caption.state == "done")
    #expect(SidebarModel.summary(of: caption) == "2 hidden panes · 1 done · 1 working")
  }

  /// The callsign is the pane's handle and stays in view through a rename, drawn ahead of the name in
  /// a style of its own; an unnamed pane shows it once, not again inside its label.
  @MainActor
  @Test("every pane row leads with its callsign, named or not, and draws it once")
  func paneRowsLeadWithTheirCallsign() throws {
    let key = { PaneKey(daemon: "local", pane: $0) }
    let named = Roster.Pane(
      key: key("w1:p1"), place: 1, label: "🤖 builder", givenName: "🤖 builder", onScreen: true,
      callsign: "otter", besideCallsign: "🤖 builder")
    let unnamed = Roster.Pane(
      key: key("w1:p2"), place: 2, label: "maple · zeno · claude", onScreen: true,
      callsign: "maple", besideCallsign: "zeno · claude")
    let uncalled = Roster.Pane(key: key("w1:p3"), place: 3, label: "zeno", onScreen: true)
    let rows = SidebarModel.rows(
      roster: roster([tab("local", panes: [named, unnamed, uncalled])]), agents: [:]
    ).filter(\.isPane)

    // The callsign alone: a name is the task line's to say, and the directory the state line's.
    let lines = rows.map { SidebarRowView.firstLine(for: $0, color: .labelColor).string }
    #expect(lines == ["otter", "maple", "zeno"])
    // A pane's header has the one line, so it keeps what the core puts beside the callsign.
    let headers = rows.map {
      SidebarRowView.firstLine(for: $0, color: .labelColor, withBeside: true).string
    }
    #expect(headers == ["otter  🤖 builder", "maple  zeno · claude", "zeno"])
    let first = SidebarRowView.firstLine(for: rows[0], color: .labelColor)
    let callsignFont = try #require(first.attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
    let labelFont = try #require(
      SidebarRowView.firstLine(for: rows[2], color: .labelColor)
        .attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
    #expect(callsignFont.isFixedPitch && !labelFont.isFixedPitch, "the callsign is not set apart")

    #expect(SidebarModel.details(of: rows[0]).contains("callsign otter"))
    #expect(!SidebarModel.details(of: rows[1]).contains("callsign"))
  }

  @Test("a quiet pane's row is marked, wherever it is listed")
  func quietPanesAreMarked() {
    let quiet = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:p1"), place: 1, press: 1, label: "w1:p1",
      onScreen: true, quiet: true)
    let rows = SidebarModel.rows(roster: roster([tab("local", panes: [quiet])]), agents: [:])
      .filter(\.isPane)

    #expect(rows.first?.quiet == true)
    #expect(SidebarModel.accessories(of: rows[0]) == [.quiet])
  }

  /// While a window shows a group's conversation, the list says which panes are in the group:
  /// on screen or hidden, and on a machine that cannot be reached, since being a member is not
  /// something the agent is doing.
  @Test("the panes of a shown conversation's members are marked, and no others")
  func conversationMembersAreMarked() {
    let hiddenTab = tab(
      "local", "w1:t9", place: 0, panes: [pane("local", "w1:p9", place: 0, press: 0)])
    let base = roster([
      tab("local", panes: [pane("local", "w1:p1"), pane("local", "w1:p2", place: 2)])
    ])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering, hidden: [hiddenTab])
    let members: Set<PaneKey> = [
      PaneKey(daemon: "local", pane: "w1:p1"), PaneKey(daemon: "local", pane: "w1:p9"),
    ]
    let agents: [PaneKey: PaneAgent] = [PaneKey(daemon: "local", pane: "w1:p9"): "unreachable"]
    let rows = SidebarModel.rows(roster: roster, agents: agents, members: members)

    let marked = rows.filter(\.member).map(\.label)
    #expect(marked == ["w1:p1", "w1:p9"])
    let byLabel = Dictionary(rows.map { ($0.label, $0) }, uniquingKeysWith: { first, _ in first })
    #expect(byLabel["w1:p1"].map(SidebarModel.accessories(of:)) == [.member])
    #expect(byLabel["w1:p9"].map(SidebarModel.accessories(of:)) == [.member])
    #expect(byLabel["w1:p2"].map(SidebarModel.accessories(of:)) == [])
    #expect(SidebarModel.details(of: byLabel["w1:p1"]!).contains("in the conversation shown"))
    #expect(
      SidebarModel.rows(roster: roster, agents: agents).allSatisfy { !$0.member },
      "a window showing its panes marks nothing")
  }

  @Test("a message arriving in a group with no row redraws nothing in the list")
  func aMessageInAGroupRedrawsNoRow() {
    let roster = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let before = SidebarModel.rows(
      roster: roster, agents: [:],
      groups: [SidebarModel.MessageGroup(daemon: "local", group: "g", unread: 0, toYou: 0)])
    let after = SidebarModel.rows(
      roster: roster, agents: [:],
      groups: [SidebarModel.MessageGroup(daemon: "local", group: "g", unread: 1, toYou: 1)])
    let changed = try? #require(SidebarModel.changes(from: before, to: after))
    #expect(changed?.redraw.isEmpty == true)
  }

  @Test("every row in the list is somewhere to go")
  func everyRowSelects() {
    // Clicking a caption shows that tab, which is the mouse's half of what ⌘N does; clicking a
    // pane row moves the keyboard there; and clicking a machine asks for a pane on it, which is
    // the only way into one holding nothing. There is no longer a row that names nothing.
    let roster = roster(
      [
        tab("local", "w1:t1", place: 1, panes: [pane("local", "w1:p1")]),
        tab("local", "w1:t2", place: 2, panes: [pane("local", "w1:p2")]),
      ],
      machines: [
        Roster.Machine(id: "local", state: "connected", panes: 2),
        Roster.Machine(id: "devenv", state: "connected", panes: 0),
      ])
    let rows = SidebarModel.rows(roster: roster, agents: [:])

    #expect(rows.allSatisfy { $0.isDestination })
    // Only the machine holding nothing gets a row: the one holding panes says so through them.
    #expect(rows.filter { $0.isMachine }.map(\.label) == ["devenv"])
  }

  /// A connected machine holding panes says nothing a row would add - until a restart stopped
  /// something there that still needs somebody.
  @Test("a machine whose restart still needs somebody gets a row saying what it cost")
  func aRestartedMachineGetsARow() {
    let restarted = "restarted: 2 panes started again, 1 agent stopped"
    let roster = roster(
      [tab("local", "w1:t1", place: 1, panes: [pane("local", "w1:p1")])],
      machines: [Roster.Machine(id: "local", state: "connected", panes: 1, restarted: restarted)])
    let rows = SidebarModel.rows(roster: roster, agents: [:]).filter { $0.isMachine }

    #expect(rows.map(\.label) == ["local"])
    #expect(rows.first?.subtitle == restarted)

    let settled = self.roster(
      [tab("local", "w1:t1", place: 1, panes: [pane("local", "w1:p1")])],
      machines: [Roster.Machine(id: "local", state: "connected", panes: 1)])
    #expect(SidebarModel.rows(roster: settled, agents: [:]).allSatisfy { !$0.isMachine })
  }

  @Test("the list takes its width, and gives it up before squeezing the panes")
  func theTerminalsWin() {
    let roomy = SidebarModel.widths(in: 960)
    #expect(roomy.sidebar == SidebarModel.width)
    #expect(roomy.sidebar + roomy.regions == 960)

    // A window too narrow for both drops the list rather than leaving a two-column terminal.
    // The terminals are what the app is for.
    let cramped = SidebarModel.widths(in: SidebarModel.width)
    #expect(cramped.sidebar == 0)
    #expect(cramped.regions == SidebarModel.width)
  }

  @Test("a list dragged wide takes at most half the window, and goes where it always went")
  func aDraggedWidthStillLeavesThePanesTheirRoom() {
    // The width it was dragged to, in a window with room for it.
    #expect(SidebarModel.widths(in: 1400, wanted: 320) == (320, 1080))
    // The same list in a window too small to give it that: half, not more, so a wide list
    // narrows with the window rather than leaving the panes a sliver.
    #expect(SidebarModel.widths(in: 500, wanted: 320) == (250, 250))
    // And it goes away below the width it always went away at, however it was dragged, so a
    // narrow window behaves the same whether or not anybody touched the list.
    #expect(SidebarModel.widths(in: 399, wanted: 140).sidebar == 0)
    #expect(SidebarModel.widths(in: 1400, shown: false, wanted: 320) == (0, 1400))
  }

  @Test("the panes beside the list start on a whole point, so their text is not resampled")
  func thePanesStartOnAWholePoint() {
    // A drag reports wherever the pointer was, and that is saved as it came.
    #expect(SidebarModel.widths(in: 1400, wanted: 261.58984375) == (261, 1139))
    // Half of an odd window is half a point.
    #expect(SidebarModel.widths(in: 501, wanted: 320) == (250, 251))
  }

  @MainActor
  @Test("dragging the list's edge asks for a width, and the list takes the one it is given")
  func theEdgeAsksAndTheLayoutAnswers() throws {
    let layout = WindowLayout(frame: NSRect(x: 0, y: 0, width: 1000, height: 400))
    let list = NSView()
    layout.attach(sidebar: list, strip: NSView())
    var asked: [CGFloat] = []
    layout.onSidebarDragged = { asked.append($0) }

    // The drag reports where the pointer is, which is the width being asked for. Nothing moves
    // yet: the list keeps the width the core last gave it until an answer arrives.
    layout.layoutSubtreeIfNeeded()
    let edge = try #require(layout.subviews.last as? SidebarEdgeView)
    let drag = try #require(
      NSEvent.mouseEvent(
        with: .leftMouseDragged, location: NSPoint(x: 312, y: 100), modifierFlags: [],
        timestamp: 0, windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
    edge.mouseDragged(with: drag)
    #expect(asked == [312])
    #expect(list.frame.width == SidebarModel.width)

    // The answer, which is what moves it - and the grip moves with the edge.
    layout.sidebarWidth = 312
    layout.layoutSubtreeIfNeeded()
    #expect(list.frame.width == 312)
    #expect(edge.frame.midX == 312)
  }

  /// The list's table follows the mouse from a press to its release, so one that reached it would
  /// take the drag.
  @MainActor
  @Test("a press on the list's edge never reaches the list under it")
  func theEdgeTakesItsPress() throws {
    final class List: NSView {
      var presses = 0
      override func mouseDown(with event: NSEvent) { presses += 1 }
    }
    let layout = WindowLayout(frame: NSRect(x: 0, y: 0, width: 1000, height: 400))
    let list = List()
    layout.attach(sidebar: list, strip: NSView())
    let window = NSWindow(
      contentRect: layout.frame, styleMask: .borderless, backing: .buffered, defer: true)
    window.isReleasedWhenClosed = false
    window.contentView = layout
    layout.layoutSubtreeIfNeeded()
    let onTheLeftHalf = NSPoint(x: SidebarModel.width - 2, y: 100)
    let press = try #require(
      NSEvent.mouseEvent(
        with: .leftMouseDown, location: onTheLeftHalf, modifierFlags: [], timestamp: 0,
        windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1,
        pressure: 1))
    let grip = try #require(layout.hitTest(onTheLeftHalf) as? SidebarEdgeView)

    grip.mouseDown(with: press)

    #expect(list.presses == 0)
  }

  @Test("the pane with the keyboard is marked, and only that one")
  func theKeyboardIsFindableInTheList() {
    // The list spans daemons and a window shows two of a dozen panes, so reading one back
    // against the other is hard. Marking the same pane in both is what joins them.
    let local = PaneKey(daemon: "local", pane: "w1:p1")
    let devenv = PaneKey(daemon: "devenv", pane: "w1:p1")
    let roster = roster([
      tab("local", panes: [Roster.Pane(key: local, label: "rad", onScreen: true)]),
      tab("devenv", place: 2, panes: [Roster.Pane(key: devenv, label: "rad", onScreen: true)]),
    ])

    let rows = SidebarModel.rows(roster: roster, agents: [:], keyboard: devenv)
    let marked = rows.filter(\.hasKeyboard)

    #expect(marked.count == 1, "more than one row claims the keyboard")
    // Two daemons hand out the same pane ids, so a list keyed on the id alone would light up
    // the laptop's row for a devenv pane.
    #expect(marked.first?.pane == devenv)
  }

  @Test("with the keyboard nowhere, no row claims it")
  func noRegionMeansNoMark() {
    let roster = roster([
      tab(
        "local",
        panes: [
          Roster.Pane(
            key: PaneKey(daemon: "local", pane: "w1:p1"), label: "rad", onScreen: false)
        ])
    ])
    #expect(
      SidebarModel.rows(roster: roster, agents: [:], keyboard: nil).allSatisfy { !$0.hasKeyboard })
  }

  @Test("a list put away gives its width to the panes, at any window size")
  func puttingItAwayIsNotTheSameAsRunningOutOfRoom() {
    // Two ways to end up with no list, and only one of them is a decision. Being asked for
    // it is remembered across launches; being too narrow is this window right now, and
    // widening the window again brings the list back because nothing about that was chosen.
    let away = SidebarModel.widths(in: 960, shown: false)
    #expect(away.sidebar == 0)
    #expect(away.regions == 960)

    let back = SidebarModel.widths(in: 960, shown: true)
    #expect(back.sidebar == SidebarModel.width)
  }

  @Test("a row carries what its agent is doing, and most rows carry nothing")
  func theSecondLineTravelsToTheRow() {
    let roster = roster([
      tab(
        "local",
        panes: [
          pane("local", "w1:p1", label: "zeno · claude", subtitle: "first working build"),
          pane("local", "w1:p2", label: "src"),
        ])
    ])

    let panes = SidebarModel.rows(roster: roster, agents: [:]).filter { $0.isPane }
    #expect(panes.map(\.subtitle) == ["first working build", ""])
  }

  @Test("a waiting agent's second line is what it waits on")
  func aWaitingAgentSaysOnWhat() {
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let roster = roster([
      tab(
        "local",
        panes: [pane("local", "w1:p1", label: "zeno · claude", subtitle: "first working build")])
    ])
    var waiting = PaneAgent(state: "waiting")
    waiting.waiting = "the full gate"
    let row = SidebarModel.rows(roster: roster, agents: [key: waiting]).first { $0.isPane }
    #expect(row?.state == "waiting")
    #expect(row?.subtitle == "waiting on the full gate")
    // Only while it waits: at work again, its title is its second line once more.
    var working = waiting
    working.state = "working"
    let back = SidebarModel.rows(roster: roster, agents: [key: working]).first { $0.isPane }
    #expect(back?.subtitle == "first working build")
  }

  @Test("a row's marks say only what there is to say, the ones asking to be looked at first")
  func marksAreThereOnlyWhenTheyAddSomething() {
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let roster = roster([tab("local", panes: [pane("local", "w1:p1")])])
    let plain = SidebarModel.rows(roster: roster, agents: [key: "working"]).first { $0.isPane }
    #expect(plain.map(SidebarModel.accessories(of:)) == [])

    var agent = PaneAgent(state: "working")
    agent.unreadable = true
    agent.rang = true
    agent.subagents = 2
    agent.contextUsed = 64
    let row = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
    #expect(
      row.map(SidebarModel.accessories(of:))
        == [.unreadable, .bell, .subagents(2), .context(64)])
    // A tab caption has no agent to have marks.
    let caption = SidebarModel.rows(
      roster: self.roster([
        tab("local", panes: [pane("local", "w1:p1")]), tab("local", "w1:t2", panes: []),
      ]),
      agents: [key: agent]
    ).first { $0.isTab }
    #expect(caption.map(SidebarModel.accessories(of:)) == [])
  }

  @Test("a pane whose machine cannot be reached says so, and what it was, and nothing current")
  func anUnreachablePaneSaysWhatItWas() {
    let key = PaneKey(daemon: "devenv", pane: "w1:p1")
    let roster = roster([tab("devenv", panes: [pane("devenv", "w1:p1")])])
    var agent = PaneAgent(state: "unreachable")
    agent.lastState = "blocked"
    agent.subagents = 2
    agent.contextUsed = 64
    agent.rang = true
    let row = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
    #expect(row?.subtitle == "unreachable · was blocked")
    #expect(row.map(SidebarModel.accessories(of:)) == [])
    #expect(
      row.map(SidebarModel.details(of:))?.contains("was blocked when last heard from") == true)
    // Drawn as nothing in particular, the way a state the window cannot vouch for is.
    #expect(row?.tier == .absent)
    #expect(row?.isTinted == false)
  }

  @Test("the context ring warms as the context fills, rather than flipping at a line")
  func theContextRingWarmsGradually() {
    let blends = stride(from: Float(0), through: 100, by: 5).map(SidebarModel.contextBlend(used:))
    #expect(blends.first == 0)
    #expect(blends.last == 1)
    // Every step moves it, which is what a threshold did not: 60% and 75% used to look alike.
    #expect(zip(blends, blends.dropFirst()).allSatisfy { $0 < $1 })
    // Calm while there is plenty left, and most of the way there by the old warning line.
    #expect(SidebarModel.contextBlend(used: 49) < 0.25)
    #expect(SidebarModel.contextBlend(used: 80) > 0.5)
    #expect(SidebarModel.contextBlend(used: -3) == 0)
    #expect(SidebarModel.contextBlend(used: 140) == 1)
  }

  @MainActor
  @Test("the context ring runs between its two ends, in light and in dark")
  func theContextRingRunsBetweenItsEnds() throws {
    defer { PaneAppearance.adopt(chrome: .none) }
    for name in [NSAppearance.Name.aqua, .darkAqua] {
      let appearance = try #require(NSAppearance(named: name))
      appearance.performAsCurrentDrawingAppearance {
        PaneAppearance.adopt(chrome: .none)
        expectSame(SidebarModel.contextColor(used: 0), SidebarModel.contextEmptyColor)
        expectSame(SidebarModel.contextColor(used: 100), SidebarModel.contextFullColor)

        // One end repainted leaves the other as shipped, the way one agent state does.
        PaneAppearance.adopt(
          chrome: Core.Chrome(
            divider: nil, focusRing: nil, agents: Core.AgentColors(), contextFull: "#00ff00"))
        expectSame(SidebarModel.contextColor(used: 100), NSColor(hex: "#00ff00")!)
        expectSame(SidebarModel.contextColor(used: 0), SidebarModel.contextEmptyColor)
      }
    }
  }

  @Test("a full context ring is not the colour of any agent state")
  func aFullRingIsNoAgentState() {
    // The ring sits beside the dot. It used to turn orange, which is `blocked`, so a nearly full
    // context could be read as an agent waiting on you.
    for state in ["working", "blocked", "waiting", "done", "idle", "unknown"] {
      #expect(SidebarModel.contextFullColor != PaneAppearance.defaultBorderColor(state: state))
    }
  }

  @Test("progress is drawn when it says how far, or that it failed, and not while it only spins")
  func progressIsDrawnWhenItSaysSomething() {
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let roster = roster([tab("local", panes: [pane("local", "w1:p1")])])
    func drawn(_ progress: PaneAgent.Progress) -> PaneAgent.Progress? {
      var agent = PaneAgent(state: "working")
      agent.progress = progress
      let row = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
      return row.flatMap(SidebarModel.progress(of:))
    }
    #expect(drawn(.init(state: "running", percent: 40))?.percent == 40)
    #expect(drawn(.init(state: "error", percent: nil))?.state == "error")
    // Some agents say this for as long as they work, which the dot already says.
    #expect(drawn(.init(state: "indeterminate", percent: nil)) == nil)
  }

  @Test("hovering a row says everything its agent said about itself")
  func detailsSayEverything() {
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let roster = roster([tab("local", panes: [pane("local", "w1:p1", label: "zeno · claude")])])
    var agent = PaneAgent(state: "blocked")
    agent.reported = true
    agent.contextUsed = 64.4
    agent.subagents = 1
    agent.model = "Opus"
    agent.costUSD = 1.5
    let row = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
    #expect(
      row.map(SidebarModel.details(of:))
        == [
          "zeno · claude", "blocked, as the agent reports", "64% of its context used",
          "1 sub-agent running", "Opus", "$1.50 so far",
        ].joined(separator: "\n"))
  }

  @Test("hovering a row whose adapter is not reporting says where to read about it")
  func detailsNameASilentAdapter() {
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let roster = roster([tab("local", panes: [pane("local", "w1:p1", label: "zeno · codex")])])
    var agent = PaneAgent(state: "idle")
    agent.adapter = "silent"
    let row = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
    #expect(
      row.map(SidebarModel.details(of:))
        == ["zeno · codex", "idle", "its adapter is not reporting (zeno docs harnesses)"]
        .joined(separator: "\n"))
    agent.adapter = "none"
    let quiet = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
    #expect(quiet.map(SidebarModel.details(of:)) == "zeno · codex\nidle")
  }

  @Test("hovering a stuck row names the program that stopped reading and what it left")
  func detailsNameAProgramThatStoppedReading() {
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let roster = roster([tab("local", panes: [pane("local", "w1:p1", label: "zeno · codex")])])
    var agent = PaneAgent(state: "stuck")
    agent.unreadInput = .init(bytes: 2817, sinceMS: 1_700_000_000_000, program: "codex", pid: 4242)
    let row = SidebarModel.rows(roster: roster, agents: [key: agent]).first { $0.isPane }
    let lines = row.map(SidebarModel.details(of:))?.split(separator: "\n").map(String.init) ?? []
    #expect(lines.prefix(2) == ["zeno · codex", "stuck"])
    // The time is the reader's own clock and locale, so only what surrounds it is pinned.
    #expect(lines.count == 3)
    #expect(lines.last?.hasPrefix("codex (pid 4242) has not read its input since ") == true)
    #expect(lines.last?.hasSuffix(" - 2817 bytes are waiting") == true)
  }

  @Test("an entry's height is its lines, never how long they are, and a caption is one line")
  func entriesAreAsTallAsTheirLines() throws {
    // The reason this is asserted rather than left to look right: a list of fifteen agents is
    // read by scanning it, and a height that varied with what an agent happened to be writing
    // would move every row below it whenever one of them wrote a longer sentence. What an entry's
    // height follows is whether it has a task line and whether it has helpers.
    let roster = roster([
      tab(
        "local",
        panes: [
          pane("local", "w1:p1", subtitle: "first working build"),
          pane("local", "w1:p2", subtitle: "a very much longer sentence about the work"),
          pane("local", "w1:p3"),
        ]),
      tab("local", "w1:t2", place: 2, panes: [pane("local", "w1:p4", place: 2)]),
    ])

    let rows = SidebarModel.rows(roster: roster, agents: [:])
    #expect(rows.filter(\.isPane).map(SidebarModel.height(of:)) == [58, 58, 42, 42])
    #expect(rows.filter(\.isTab).map(SidebarModel.height(of:)) == [20, 20])

    let key = { PaneKey(daemon: "local", pane: $0) }
    let helped = rosterWithHelpers().roster
    let folded = SidebarModel.rows(roster: helped, agents: [:])
    #expect(folded.map(SidebarModel.height(of:)) == [20, 57, 42], "pills are a line of their own")
    let open = SidebarModel.rows(roster: helped, agents: [:], helpersOpen: [key("w1:p1")])
    #expect(open.map(SidebarModel.height(of:)) == [20, 57, 22, 22, 22, 42])

    var titled = try #require(folded.first { $0.isPane })
    titled.title = "integrate the round"
    #expect(SidebarModel.height(of: titled) == 73)
  }

  @Test("the task line is the name somebody gave the pane, or else its harness's title")
  func theTaskLineIsTheNameOrElseTheTitle() {
    func row(name: String = "", title: String = "", callsign: String = "otter") -> SidebarModel.Row
    {
      SidebarModel.paneRow(
        pane(
          "local", "w1:p1", label: name.isEmpty ? "otter · zeno · claude" : name,
          subtitle: title, givenName: name, callsign: callsign),
        in: "w1:t1", agent: agent("working"), now: now, presses: (0, 1), onScreen: true)
    }
    #expect(row(name: "release-notes", title: "Draft the notes").taskLine == "release-notes")
    #expect(row(title: "Draft the notes").taskLine == "Draft the notes")
    #expect(row().taskLine == "")
    #expect(!SidebarModel.hasTaskLine(row()))
    // A pane with no callsign draws its name on line one, so the task line does not say it again.
    #expect(
      row(name: "release-notes", title: "Draft the notes", callsign: "").taskLine
        == "Draft the notes")
    #expect(row(name: "release-notes", callsign: "").taskLine == "")

    // Whichever of the two the row does not show is in its hover text.
    let both = SidebarModel.details(of: row(name: "release-notes", title: "Draft the notes"))
    #expect(both.contains("release-notes") && both.contains("Draft the notes"))

    // A waiting agent keeps its title on the task line: what it waits on is the state line's.
    var waiting = agent("waiting", waiting: "the full gate")
    waiting.contextUsed = 10
    let held = SidebarModel.paneRow(
      pane("local", "w1:p1", subtitle: "Draft the notes", callsign: "otter"), in: "w1:t1",
      agent: waiting, now: now, presses: (0, 1), onScreen: true)
    #expect(held.taskLine == "Draft the notes")
    #expect(held.stateLine == "Waiting on the full gate")
  }

  @Test("a mark arriving on an entry with no task line does not make it taller")
  func aMarkDoesNotMoveARow() throws {
    let shell = pane("local", "w1:p1", callsign: "linen")
    var rang = agent("idle")
    rang.rang = true
    rang.subagents = 2
    let before = SidebarModel.rows(roster: roster([shell]), agents: [shell.key: agent("idle")])
    let after = SidebarModel.rows(roster: roster([shell]), agents: [shell.key: rang])
    let updated = try #require(after.first { $0.pane == shell.key })
    #expect(SidebarModel.accessories(of: updated).count == 2)
    #expect(SidebarModel.changes(from: before, to: after)?.remeasure.isEmpty == true)
  }

  @Test("a rename starts from what somebody typed, not from what is drawn")
  func theGivenNameIsCarriedSeparately() {
    // `zeno · claude` is composed here from a directory and a harness, and offering it as
    // the starting text of a rename would ask somebody to delete a name they never wrote. An
    // unnamed pane starts empty; a named one starts from its name and not from its caption,
    // which for a tab may carry the workspace in front of it.
    let roster = roster([
      Roster.Tab(
        id: "w1:t1", daemons: ["local"], place: 1, label: "one · release",
        onScreen: true, givenName: "release",
        panes: [
          pane("local", "w1:p1", label: "🔥 payments spike", givenName: "🔥 payments spike"),
          pane("local", "w1:p2", label: "zeno · claude"),
        ]),
      tab("local", "w1:t2", place: 2, panes: [pane("local", "w1:p3")]),
    ])

    let rows = SidebarModel.rows(roster: roster, agents: [:])
    #expect(rows.first { $0.isTab }?.givenName == "release")
    #expect(rows.first { $0.pane?.pane == "w1:p1" }?.givenName == "🔥 payments spike")
    #expect(rows.first { $0.pane?.pane == "w1:p2" }?.givenName == "")
  }

  /// One daemon, one tab, the panes given. The shape most of the redraw cases want, where
  /// what is under test is what moved between two rosters rather than how they nest.
  private func roster(_ panes: [Roster.Pane]) -> Roster {
    roster([tab("local", panes: panes)])
  }

  /// A machine heading that has been restarted, which is the one row left whose second line comes
  /// and goes: its note says what the restart cost.
  private func machines(restarted: String) -> [Roster.Machine] {
    [
      Roster.Machine(
        id: "devenv", state: "connected", panes: 0, color: "#8d9440", restarted: restarted)
    ]
  }

  @Test("a second line arriving asks for the row to be measured again, not just drawn again")
  func aSecondLineArrivingAsksForAMeasure() {
    // The bug this pins: redrawing a row builds its view again inside the frame it already
    // had, so a row that grew a second line drew two lines in a one-line frame until
    // something unrelated reloaded the whole list. Both answers matter - the row has to be
    // drawn again because its words changed, and measured again because its height did.
    let panes = [pane("local", "w1:p1")]
    let before = SidebarModel.rows(
      roster: roster([tab("local", panes: panes)], machines: machines(restarted: "")),
      agents: [:])
    let after = SidebarModel.rows(
      roster: roster(
        [tab("local", panes: panes)], machines: machines(restarted: "restarted 2m ago")),
      agents: [:])

    let changed = SidebarModel.changes(from: before, to: after)
    #expect(changed?.redraw == IndexSet(integer: 2))
    #expect(changed?.remeasure == IndexSet(integer: 2))
  }

  @Test("a second line leaving asks for the same thing")
  func aSecondLineLeavingAsksForAMeasure() {
    // The way back matters as much as the way there: a machine that stops saying what its
    // restart cost leaves a row that would otherwise keep a two-line frame with one line in it.
    let panes = [pane("local", "w1:p1")]
    let before = SidebarModel.rows(
      roster: roster(
        [tab("local", panes: panes)], machines: machines(restarted: "restarted 2m ago")),
      agents: [:])
    let after = SidebarModel.rows(
      roster: roster([tab("local", panes: panes)], machines: machines(restarted: "")),
      agents: [:])

    let changed = SidebarModel.changes(from: before, to: after)
    #expect(changed?.redraw == IndexSet(integer: 2))
    #expect(changed?.remeasure == IndexSet(integer: 2))
  }

  @Test("an agent blinking is drawn again and never measured again")
  func aBlinkCostsNoMeasure() {
    // The property the per-row redraw was bought with, and the one a careless fix for the
    // height would spend: a state change is the most frequent thing that happens in a window
    // full of agents, and none of them can move a row. Measuring on every blink would put
    // the cost back in a different place.
    let panes = [pane("local", "w1:p1"), pane("local", "w1:p2", place: 2)]
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let before = SidebarModel.rows(roster: roster(panes), agents: [key: "idle"])
    let after = SidebarModel.rows(roster: roster(panes), agents: [key: "working"])

    let changed = SidebarModel.changes(from: before, to: after)
    #expect(changed?.redraw == IndexSet(integer: 1))
    #expect(changed?.remeasure.isEmpty == true)
  }

  @Test("a pane opening asks for the whole list, because the rows are not the same rows")
  func aPaneOpeningReloadsEverything() {
    let before = SidebarModel.rows(roster: roster([pane("local", "w1:p1")]), agents: [:])
    let after = SidebarModel.rows(
      roster: roster([pane("local", "w1:p1"), pane("local", "w1:p2", place: 2)]), agents: [:])

    #expect(SidebarModel.changes(from: before, to: after) == nil)
  }

  @Test("a row that grows a second line is drawn at the taller height")
  @MainActor func theListRedrawsTallEnough() {
    // On the view rather than the model, because the model already answered this correctly
    // while the list drew it wrong: a table keeps the height it was last told until
    // something asks again, and only the frames it settles on say whether it was asked.
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let panes = [pane("local", "w1:p1", label: "zeno · claude")]
    sidebar.apply(
      roster: roster([tab("local", panes: panes)], machines: machines(restarted: "")),
      agents: [:])
    #expect(
      sidebar.drawnRows.map(\.height) == [
        SidebarModel.oneLine, SidebarModel.entry, SidebarModel.oneLine,
      ])

    sidebar.apply(
      roster: roster(
        [tab("local", panes: panes)], machines: machines(restarted: "restarted 2m ago")),
      agents: [:])
    #expect(
      sidebar.drawnRows.map(\.height) == [
        SidebarModel.oneLine, SidebarModel.entry, SidebarModel.twoLines,
      ])
  }

  @Test("rows use the full sidebar width even when the list scrolls", arguments: [1, 30])
  @MainActor func theListDrawsAtItsRealWidth(paneCount: Int) throws {
    let sidebar = SidebarView(frame: .zero)
    sidebar.frame = NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400)
    sidebar.layoutSubtreeIfNeeded()
    let panes = (1...paneCount).map { index in
      pane("local", "w1:p\(index)", place: index, label: "zeno · claude")
    }
    sidebar.apply(roster: roster(panes), agents: [:])

    let table = try #require(tableView(in: sidebar))
    let scroll = try #require(table.enclosingScrollView)
    scroll.scrollerStyle = .legacy
    scroll.tile()
    #expect(scroll.scrollerStyle == .overlay)
    #expect(scroll.hasVerticalScroller)
    #expect(scroll.autohidesScrollers)
    #expect(sidebar.listFrame.width == SidebarModel.width)
    #expect(sidebar.rowSpace == SidebarModel.width)
    let drawn = sidebar.drawnRows
    #expect(!drawn.isEmpty)
    #expect(
      drawn.allSatisfy { $0.width == sidebar.rowSpace },
      "rows drew \(drawn.map(\.width)) wide in \(sidebar.rowSpace) of room")
    let last = table.numberOfRows - 1
    let overflows = table.rect(ofRow: last).maxY > table.visibleRect.maxY
    #expect(overflows == (paneCount > 1))
    table.scrollRowToVisible(last)
    #expect(table.visibleRect.intersects(table.rect(ofRow: last)))
  }

  @Test("a lone tab is dragged by its caption")
  func aLoneTabIsDraggedByItsCaption() {
    let rows = SidebarModel.rows(
      roster: roster([
        tab("local", "w1:t1", panes: [pane("local", "w1:p1"), pane("local", "w1:p2", place: 2)])
      ]), agents: [:])

    #expect(rows.map { SidebarModel.draggedTab(of: $0) } == ["w1:t1", nil, nil])
  }

  @Test("under a caption, only the caption takes a tab along")
  func aCaptionIsWhatMovesATab() {
    let rows = SidebarModel.rows(
      roster: roster([
        tab("local", "w1:t1", panes: [pane("local", "w1:p1")]),
        tab("local", "w1:t2", place: 2, panes: [pane("local", "w1:p2", place: 2)]),
      ]), agents: [:])

    #expect(
      rows.map { SidebarModel.draggedTab(of: $0) } == ["w1:t1", nil, "w1:t2", nil])
  }

  @Test("a focus change moves the marker in the rows already drawn, rather than rebuilding them")
  @MainActor func aFocusChangeReusesTheRows() {
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let panes = [
      pane("local", "w1:p1"), pane("local", "w1:p2", place: 2), pane("local", "w1:p3", place: 3),
    ]
    sidebar.apply(roster: roster(panes), agents: [:], keyboard: panes[0].key)
    _ = sidebar.drawnRows
    let before = panes.indices.map { sidebar.rowView(at: $0 + 1) }
    #expect(before.allSatisfy { $0 != nil })
    #expect(before.map { $0?.marksKeyboard } == [true, false, false])

    sidebar.apply(roster: roster(panes), agents: [:], keyboard: panes[1].key)

    let after = panes.indices.map { sidebar.rowView(at: $0 + 1) }
    #expect(zip(before, after).allSatisfy { $0 === $1 })
    #expect(after.map { $0?.marksKeyboard } == [false, true, false])
  }

  @Test("an overlay ring targets the card a row draws, not the table's whole row")
  @MainActor func anOverlayRowIsTheDrawnCard() throws {
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let panes = [pane("local", "w1:p1"), pane("local", "w1:p2", place: 2)]
    sidebar.apply(
      roster: roster([tab("local", "w1:t1", panes: panes)]), agents: [:], keyboard: panes[0].key)
    _ = sidebar.drawnRows
    let table = try #require(tableView(in: sidebar))

    let paneRow = try #require(sidebar.overlayRow(pane: panes[0].key))
    #expect(paneRow.view === table)
    let drawn = try #require(sidebar.rowView(at: 1))
    let mark = try #require(drawn.keyboardMarkFrame)
    #expect(paneRow.rect == table.convert(mark, from: drawn))
    let full = table.rect(ofRow: 1)
    #expect(full.contains(paneRow.rect) && paneRow.rect != full)
    #expect(paneRow.rect.minX > full.minX && paneRow.rect.maxX < full.maxX)
    #expect(!paneRow.rect.intersects(table.rect(ofRow: 0)))
    #expect(!paneRow.rect.intersects(table.rect(ofRow: 2)))

    // A tab's last row keeps clear of the outline under it, on its lower side only.
    sidebar.apply(
      roster: roster([tab("local", "w1:t1", panes: panes)]), agents: [:], keyboard: panes[1].key)
    _ = sidebar.drawnRows
    let last = try #require(sidebar.rowView(at: 2))
    let lastMark = try #require(last.keyboardMarkFrame)
    #expect(
      try #require(sidebar.overlayRow(pane: panes[1].key)).rect
        == table.convert(lastMark, from: last))

    let caption = try #require(sidebar.overlayRow(tab: "w1:t1"))
    #expect(table.rect(ofRow: 0).contains(caption.rect))
    #expect(caption.rect.minX > table.rect(ofRow: 0).minX)
  }

  @Test("a row that changes height moves the cards pointing at rows")
  @MainActor func aRowThatChangesHeightMovesOverlays() throws {
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let (withHelpers, alone, _) = rosterWithHelpers()
    let key = PaneKey(daemon: "local", pane: "w1:p1")
    let agents: [PaneKey: PaneAgent] = [key: "idle"]
    sidebar.apply(roster: withHelpers, agents: agents)
    _ = sidebar.drawnRows
    let tall = try #require(sidebar.overlayRow(pane: key)).rect.height
    var moves = 0
    sidebar.onRowsMoved = { moves += 1 }

    sidebar.apply(roster: alone, agents: agents)

    #expect(try #require(sidebar.overlayRow(pane: key)).rect.height < tall)
    #expect(moves == 1)
    sidebar.apply(roster: alone, agents: [key: "working"])
    #expect(moves == 1, "a change that moves no row asks for no layout pass")
  }

  @Test("a row shown again takes away what the row before it had")
  @MainActor func aReusedRowForgetsItsLastRow() {
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: 280, height: 400))
    let busy = pane("local", "w1:p1", givenName: "build", directory: "/Users/a/src/zeno")
    var agent = PaneAgent(state: "blocked")
    agent.sinceMS = Int64((Date().timeIntervalSince1970 - 120) * 1000)
    agent.rang = true
    agent.contextUsed = 40
    agent.progress = PaneAgent.Progress(state: "running", percent: 30)
    sidebar.apply(roster: roster([busy]), agents: [busy.key: agent])
    _ = sidebar.drawnRows
    let row = sidebar.rowView(at: 1)
    #expect(row?.shownStateLine == "Blocked 2m")
    #expect(row?.shownDirectory == "zeno")
    #expect(row?.shownIcon == "blocked")
    #expect(row?.showsTint == true)
    #expect(row?.shownMarks == 2)
    #expect(row?.shownContext == 40)
    #expect(row?.showsProgress == true)

    sidebar.apply(roster: roster([pane("local", "w1:p1")]), agents: [busy.key: "idle"])

    #expect(sidebar.rowView(at: 1) === row)
    #expect(row?.shownStateLine == nil)
    #expect(row?.shownDirectory == nil)
    #expect(row?.shownIcon == "idle")
    #expect(row?.showsTint == false)
    #expect(row?.shownMarks == 0)
    #expect(row?.shownContext == nil)
    #expect(row?.showsProgress == false)
  }

  @Test("a conversation entry has no agent state icon")
  @MainActor func aConversationHasNoStateIcon() {
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let key = PaneKey(daemon: "local", pane: "p1")
    let conversation = Roster.Pane(
      key: key, label: "seabass · review", onScreen: true, callsign: "seabass",
      conversationBody: ConversationGroup(daemon: "local", group: "review"))
    sidebar.apply(roster: roster([conversation]), agents: [:])
    _ = sidebar.drawnRows
    let row = sidebar.rowView(at: 1)
    #expect(row != nil)
    #expect(row?.shownIcon == nil)
    #expect(row?.shownStateLine == nil)
  }

  @Test("the list scrolls to the pane the keyboard moves to, and only then")
  @MainActor func theListFollowsTheKeyboard() {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 300))
    let panes = (1...20).map { pane("local", "w1:p\($0)", place: $0) }
    func apply(_ count: Int, keyboard: Int, state: String = "idle") {
      let shown = Array(panes.prefix(count))
      let agents = Dictionary(
        uniqueKeysWithValues: shown.map { ($0.key, agent(state, since: 90, now: now)) })
      sidebar.apply(roster: roster(shown), agents: agents, keyboard: panes[keyboard - 1].key)
      sidebar.layoutSubtreeIfNeeded()
    }
    func isInSight(_ number: Int) -> Bool {
      sidebar.isRowInSight(for: panes[number - 1].key)
    }
    apply(19, keyboard: 1)
    #expect(isInSight(1))
    #expect(!isInSight(19))

    apply(19, keyboard: 20)
    apply(20, keyboard: 20)
    #expect(isInSight(20), "a new pane has the keyboard before the list has its row")

    apply(20, keyboard: 1)
    #expect(isInSight(1))
    sidebar.scrollToEnd()
    apply(20, keyboard: 1, state: "working")
    #expect(!isInSight(1), "a state changing scrolled the list back")
  }

  @Test("a pane of rows has no agent state, where a shell shows its own, and says its title")
  @MainActor func aPaneOfRowsHasNoState() {
    func row(isRows: Bool) -> SidebarRowView? {
      let pane = Roster.Pane(
        key: PaneKey(daemon: "local", pane: "p1"), label: "prism · Files", onScreen: true,
        callsign: "prism", besideCallsign: "Files", isRows: isRows)
      let sidebar = SidebarView(
        frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
      sidebar.apply(roster: roster([pane]), agents: [:])
      _ = sidebar.drawnRows
      return sidebar.rowView(at: 1)
    }
    #expect(row(isRows: true) != nil)
    #expect(row(isRows: true)?.shownIcon == nil)
    #expect(row(isRows: true)?.shownStateText == "Files")
    #expect(row(isRows: false)?.shownIcon != nil)
  }

  @Test("a shell says its type's title on its task line, and an agent its own")
  func aShellSaysTheTitleOfItsType() {
    func row(agent: String = "", givenName: String = "", subtitle: String = "")
      -> SidebarModel.Row
    {
      let beside =
        !givenName.isEmpty ? givenName : agent.isEmpty ? "3 failed" : "gallery · \(agent)"
      let pane = Roster.Pane(
        key: PaneKey(daemon: "local", pane: "p1"), label: "prism · \(beside)", subtitle: subtitle,
        givenName: givenName, onScreen: true, agent: agent, callsign: "prism",
        besideCallsign: beside, directory: "/src/gallery", typeTitle: "3 failed")
      return SidebarModel.paneRow(
        pane, in: "t1", agent: PaneAgent(state: "idle"), now: Date(), presses: (0, 1),
        onScreen: true)
    }
    #expect(row().taskLine == "3 failed")
    #expect(row().namedDirectory == "gallery", "the title took the directory's place")
    #expect(row(givenName: "Tests").taskLine == "Tests")
    #expect(row(agent: "claude", subtitle: "Fix the build").taskLine == "Fix the build")
    #expect(row(agent: "claude").taskLine == "")
    #expect(row(agent: "claude").namedDirectory == "")
  }

  @Test("a canvas entry has no agent state, open or in a folded tab")
  @MainActor func aCanvasHasNoState() {
    let key = PaneKey(daemon: "local", pane: "p1")
    let canvas = Roster.Pane(
      key: key, label: "prism · Report", onScreen: true, callsign: "prism",
      canvas: CanvasInfo(revision: 1, kind: .markdown, title: "Report"))
    let sidebar = SidebarView(
      frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    sidebar.apply(roster: roster([canvas]), agents: [:])
    _ = sidebar.drawnRows
    let row = sidebar.rowView(at: 1)
    #expect(row != nil)
    #expect(row?.shownIcon == nil)
    let lines = SidebarModel.rows(roster: roster([canvas]), agents: [:]).map(\.stateLine)
    #expect(lines.contains("Canvas · Report"))
    #expect(row?.accessibilityLabel()?.contains("Canvas · Report") == true)

    let site = PaneKey(daemon: "local", pane: "p2")
    let floating = SidebarModel.rows(
      roster: Roster(
        tabs: [], machines: [], numbering: .panes,
        windowFloating: [
          Roster.Pane(
            key: site, label: "lynx", onScreen: true, callsign: "lynx",
            canvas: CanvasInfo(revision: 1, kind: .url, title: ""))
        ]), agents: [:], pageTitles: [site: "Status page"])
    #expect(floating.map(\.stateLine).contains("Canvas · Status page"))

    let folded = Roster(
      tabs: [
        Roster.Tab(
          id: "t1", place: 1, label: "work", onScreen: false, folded: true, panes: [canvas])
      ], machines: [], numbering: .panes)
    let caption = SidebarModel.rows(roster: folded, agents: [:]).first
    #expect(caption?.foldedPanes.map(\.state) == [""])
    #expect(caption.flatMap(SidebarModel.summary) == "prism")
  }

  /// Lets a test move the list's clock without waiting for it.
  private final class Clock {
    var now: Date
    init(_ now: Date) { self.now = now }
  }

  @Test(
    "what a change costs the list in redrawn rows, at one pane and at fifteen", arguments: [1, 15])
  @MainActor func redrawCost(panes count: Int) {
    let clock = Clock(now)
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 800))
    sidebar.clock = { clock.now }
    let panes = (1...count).map { pane("local", "w1:p\($0)", place: $0, directory: "/src/p\($0)") }
    func agents(lastIs state: String) -> [PaneKey: PaneAgent] {
      var agents = Dictionary(
        uniqueKeysWithValues: panes.map { ($0.key, agent("idle", since: 90, now: clock.now)) })
      agents[panes[0].key] = agent("blocked", since: 90, now: clock.now)
      if count > 1 { agents[panes[1].key] = agent("done", since: 30, now: clock.now) }
      if count > 2 { agents[panes[count - 1].key] = agent(state, since: 90, now: clock.now) }
      return agents
    }
    let timed = min(count, 2)

    sidebar.apply(roster: roster(panes), agents: agents(lastIs: "idle"))
    #expect(sidebar.redrawCount == count + 1, "the first draw is every row")
    #expect(sidebar.showsTime, "a blocked row shows a time, so the minute has to be counted")

    // The same roster and states again, as a republish that changed nothing sends them.
    let before = sidebar.redrawCount
    sidebar.apply(roster: roster(panes), agents: agents(lastIs: "idle"))
    #expect(sidebar.redrawCount == before, "an unchanged republish redrew rows")

    // One agent changes what it is doing.
    if count > 2 {
      sidebar.apply(roster: roster(panes), agents: agents(lastIs: "working"))
      #expect(sidebar.redrawCount == before + 1, "a state change redrew more than its own row")
    }

    // A minute passes: only the rows showing a time say something different, and a few
    // seconds more change nothing.
    let afterChange = sidebar.redrawCount
    clock.now = clock.now.addingTimeInterval(60)
    sidebar.tick()
    #expect(sidebar.redrawCount == afterChange + timed, "the minute redrew rows with no time")
    clock.now = clock.now.addingTimeInterval(10)
    sidebar.tick()
    #expect(sidebar.redrawCount == afterChange + timed, "ten seconds redrew a row")
  }

  @Test("a context bar kept across a reload of the colors takes the new ones")
  @MainActor func aReusedContextBarRepaints() throws {
    defer { PaneAppearance.adopt(chrome: .none) }
    PaneAppearance.adopt(chrome: .none)
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let one = pane("local", "w1:p1")
    var busy = PaneAgent(state: "working")
    busy.contextUsed = 100
    sidebar.apply(roster: roster([one]), agents: [one.key: busy])
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 1))
    let before = try #require(view.contextBarFill)

    PaneAppearance.adopt(
      chrome: Core.Chrome(
        divider: nil, focusRing: nil, agents: Core.AgentColors(), contextFull: "#00ff00"))
    // What a reload of the colors does to a row the table hands back for reuse.
    view.show(sidebar.rows[1])
    let after = try #require(view.contextBarFill)

    #expect(before != after, "the bar kept the color it was made with")
  }

  @Test("the list says whether a row shows a time, and tells the window when that may have moved")
  @MainActor func theListSaysWhenATimeIsShown() {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    var told = 0
    sidebar.onShowsTimeChanged = { told += 1 }
    let one = pane("local", "w1:p1")

    sidebar.apply(roster: roster([one]), agents: [one.key: agent("idle", since: 90)])
    #expect(!sidebar.showsTime)

    sidebar.apply(roster: roster([one]), agents: [one.key: agent("blocked", since: 90)])
    #expect(sidebar.showsTime)

    sidebar.apply(roster: roster([one]), agents: [one.key: agent("working", since: 90)])
    #expect(!sidebar.showsTime)
    #expect(told == 3)
  }

  // MARK: Folded tabs

  /// A window of two tabs, the first holding `states` and folded as the core says.
  private func foldedWindow(
    _ states: [String], folded: Bool = true
  ) -> (roster: Roster, agents: [PaneKey: PaneAgent]) {
    let panes = states.indices.map { pane("local", "w1:p\($0 + 1)", place: $0 + 1) }
    let other = pane("local", "w1:p99", place: 99)
    var agents = Dictionary(
      uniqueKeysWithValues: zip(panes.map(\.key), states).map { ($0, PaneAgent(state: $1)) })
    agents[other.key] = PaneAgent(state: "idle")
    return (
      roster(
        [
          tab("local", "w1:t1", press: 1, folded: folded, panes: panes),
          tab("local", "w1:t2", place: 2, press: 2, panes: [other]),
        ], numbering: .tabs), agents
    )
  }

  @Test("a folded tab is its caption alone, with the state of each pane it is folded over")
  func aFoldedCaptionStandsInForItsPanes() {
    let window = foldedWindow(["working", "blocked", "idle"])
    let rows = SidebarModel.rows(roster: window.roster, agents: window.agents)

    #expect(rows.filter(\.isTab).count == 2)
    #expect(rows.filter(\.isPane).count == 1, "only the other tab's pane is a row")
    let caption = rows[0]
    #expect(caption.folded && caption.isTab)
    #expect(caption.foldedPanes.map(\.state) == ["working", "blocked", "idle"])
    #expect(caption.foldedPanes.map(\.name) == ["w1:p1", "w1:p2", "w1:p3"], "the roster's order")
    #expect(rows[1].isTab && !rows[1].folded)
    #expect(SidebarModel.height(of: caption) == SidebarModel.oneLine)
  }

  @Test("an open tab draws its panes, and a fold the roster does not hold draws nothing")
  func anOpenTabIsUnchanged() {
    let window = foldedWindow(["working", "blocked"], folded: false)
    let rows = SidebarModel.rows(roster: window.roster, agents: window.agents)
    #expect(rows.filter(\.isPane).count == 3)
    #expect(rows.allSatisfy { !$0.folded && $0.foldedPanes.isEmpty })
  }

  @Test("a lone tab can fold and still shows the state of its panes")
  func aLoneTabCanFold() throws {
    let one = pane("local", "w1:p1", place: 1)
    let roster = roster([tab("local", folded: true, panes: [one])])
    let rows = SidebarModel.rows(roster: roster, agents: [one.key: PaneAgent(state: "blocked")])
    let caption = try #require(rows.first)
    #expect(rows.count == 1)
    #expect(caption.isTab && caption.folded)
    #expect(caption.foldedPanes.map(\.state) == ["blocked"])
    #expect(caption.tabBlock?.place == .only)
  }

  @Test("a folded caption's hover names each pane and its state")
  func aFoldedCaptionIsReadable() {
    let window = foldedWindow(["working", "blocked"])
    let rows = SidebarModel.rows(roster: window.roster, agents: window.agents)
    #expect(SidebarModel.summary(of: rows[0]) == "w1:p1: working\nw1:p2: blocked")
    #expect(SidebarModel.summary(of: rows[1]) == nil)
  }

  @Test("when the icons do not all fit, the urgent ones stay and the roster's order is kept")
  func foldedIconsKeepTheUrgentOnes() {
    let states = ["idle", "idle", "blocked", "working", "done", "idle"]
    #expect(SidebarModel.foldedIcons(states: states, capacity: 6).shown == [0, 1, 2, 3, 4, 5])
    #expect(SidebarModel.foldedIcons(states: states, capacity: 6).more == 0)

    let fewer = SidebarModel.foldedIcons(states: states, capacity: 3)
    #expect(fewer.shown == [0, 2, 4], "blocked and done are kept, then the first calm one")
    #expect(fewer.more == 3)

    let stuck = SidebarModel.foldedIcons(
      states: ["working", "working", "working", "stuck"], capacity: 1)
    #expect(stuck.shown == [3], "a stuck agent last in the tab still shows")

    let none = SidebarModel.foldedIcons(states: states, capacity: 0)
    #expect(none.shown.isEmpty && none.more == 6)
  }

  @Test("a state changing inside a folded tab changes its caption and nothing else")
  func aChangeInAFoldedTabRedrawsTheCaption() {
    let before = foldedWindow(["working", "idle", "idle"])
    var agents = before.agents
    agents[PaneKey(daemon: "local", pane: "w1:p2")] = PaneAgent(state: "blocked")
    let previous = SidebarModel.rows(roster: before.roster, agents: before.agents)
    let fresh = SidebarModel.rows(roster: before.roster, agents: agents)

    let changed = SidebarModel.changes(from: previous, to: fresh)
    #expect(changed?.redraw == IndexSet(integer: 0))
    #expect(changed?.remeasure.isEmpty == true)
  }

  @Test(
    "what a change inside a folded tab costs in redrawn rows, at one pane and at fifteen",
    arguments: [1, 15])
  @MainActor func foldedRedrawCost(panes count: Int) {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 800))
    let states = Array(repeating: "idle", count: count)
    let window = foldedWindow(states)
    sidebar.apply(roster: window.roster, agents: window.agents)
    let before = sidebar.redrawCount
    sidebar.apply(roster: window.roster, agents: window.agents)
    #expect(sidebar.redrawCount == before, "an unchanged republish redrew rows")

    var agents = window.agents
    agents[PaneKey(daemon: "local", pane: "w1:p1")] = PaneAgent(state: "blocked")
    sidebar.apply(roster: window.roster, agents: agents)
    #expect(sidebar.redrawCount == before + 1, "the caption is the only row that says it")
  }

  @Test(
    "a caption draws a fold control and its folded panes' icons, and the control asks to unfold")
  @MainActor func theCaptionDrawsTheFold() throws {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let window = foldedWindow(["working", "blocked", "done"])
    var asked: [(String, Bool)] = []
    sidebar.onTabFolded = { asked.append(($0, $1)) }
    sidebar.apply(roster: window.roster, agents: window.agents)
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 0))
    view.layoutSubtreeIfNeeded()

    #expect(view.showsFoldControl)
    #expect(view.foldControlIsFolded == true)
    #expect(view.shownFoldIcons == ["working", "blocked", "done"])
    #expect(view.foldedMore == nil)

    view.pressFoldControl()
    #expect(asked.count == 1)
    #expect(asked.first?.0 == "w1:t1")
    #expect(asked.first?.1 == false, "folded already, so the press asks to unfold")

    // The other tab is open, so its control asks to fold.
    let open = try #require(sidebar.rowView(at: 1))
    #expect(open.foldControlIsFolded == false)
    open.pressFoldControl()
    #expect(asked.last?.0 == "w1:t2")
    #expect(asked.last?.1 == true)
  }

  @Test(
    "a click on the control is the control's, and one on the rest of the caption is the caption's")
  @MainActor func theControlTakesOnlyItsOwnClicks() throws {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let window = foldedWindow(["working"])
    sidebar.apply(roster: window.roster, agents: window.agents)
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 0))
    view.layoutSubtreeIfNeeded()
    let control = try #require(view.foldControlFrame)

    func hit(_ point: NSPoint) -> NSView? {
      view.hitTest(view.convert(point, to: view.superview))
    }
    #expect(hit(NSPoint(x: control.midX, y: control.midY)) is FoldControl)
    #expect(!(hit(NSPoint(x: control.maxX + 60, y: control.midY)) is FoldControl))
  }

  @Test("widening a crowded caption until every icon fits takes its count away")
  @MainActor func wideningDropsTheCount() throws {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: 150, height: 400))
    let window = foldedWindow(Array(repeating: "idle", count: 9))
    sidebar.apply(roster: window.roster, agents: window.agents)
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 0))
    view.frame.size.width = 150
    view.layoutSubtreeIfNeeded()
    #expect(view.foldedMore != nil)

    view.frame.size.width = 400
    view.needsLayout = true
    view.layoutSubtreeIfNeeded()
    #expect(view.shownFoldIcons.count == 9)
    #expect(view.foldedMore == nil, "the old count stayed beside a full row of icons")
  }

  @Test("a folded caption with more panes than room keeps the urgent icons and counts the rest")
  @MainActor func aCrowdedCaptionCountsTheRest() throws {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: 150, height: 400))
    var states = Array(repeating: "idle", count: 9)
    states[7] = "blocked"
    let window = foldedWindow(states)
    sidebar.apply(roster: window.roster, agents: window.agents)
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 0))
    view.frame.size.width = 150
    view.layoutSubtreeIfNeeded()

    let shown = view.shownFoldIcons
    #expect(shown.count < 9)
    #expect(shown.contains("blocked"), "a blocked agent never drops out for want of room")
    #expect(view.foldedMore == "+\(9 - shown.count)")
  }

  @Test("a caption draws its press as a key, and the tab on screen sits on a panel")
  @MainActor func captionsAreKeysOnAPanel() {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let roster = roster(
      [
        tab("local", "w1:t1", press: 1, panes: [pane("local", "w1:p1", tabPress: 1, press: 1)]),
        tab(
          "local", "w1:t2", place: 2, press: 2, onScreen: true,
          panes: [pane("local", "w1:p2", place: 2, tabPress: 2, press: 1)]),
      ], numbering: .tabs)
    sidebar.apply(roster: roster, agents: [:])
    _ = sidebar.drawnRows
    let views = (0..<4).map { sidebar.rowView(at: $0) }

    // Caption, pane, caption, pane: the first tab's caption and pane carry their chords as keys.
    #expect(views[0]?.shownKeys == [1])
    #expect(views[1]?.shownKeys == [1, 1])
    #expect(views[2]?.shownKeys == [2])
    #expect(views[3]?.shownKeys == [2, 1])
    #expect(views.map { $0?.shownPanel } == [nil, nil, .top, .bottom])
  }

  /// The pane row of a window of one pane, laid out `width` wide.
  @MainActor private func paneRowView(
    _ pane: Roster.Pane, agent: PaneAgent, width: CGFloat
  ) throws -> SidebarRowView {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: width, height: 400))
    sidebar.clock = { now }
    sidebar.apply(roster: roster([pane]), agents: [pane.key: agent])
    let count = sidebar.drawnRows.count
    let views = (0..<count).compactMap { sidebar.rowView(at: $0) }
    let view = try #require(views.first { $0.shownIcon != nil })
    view.frame.size.width = width
    view.needsLayout = true
    view.layoutSubtreeIfNeeded()
    return view
  }

  @Test(
    "a blocked row keeps its directory whole beside the state and the context bar",
    arguments: [SidebarModel.width, 240, 200])
  @MainActor func theDirectoryKeepsItsWholeLastPart(width: CGFloat) throws {
    var blocked = agent("blocked", since: 120)
    blocked.contextUsed = 40
    let view = try paneRowView(
      agentPane(directory: "/Users/a/src/gallery"), agent: blocked, width: width)

    #expect(view.shownDirectory == "gallery")
    #expect(view.directoryFits == true, "the directory was cut to make room for the state")
    #expect(view.stateLineBreak == .byTruncatingTail, "a state phrase that is cut says so")
    #expect(view.shownStateLine?.hasPrefix("Blocked") == true)
  }

  @Test("a name that does not fit ends in an ellipsis, and the hover text has all of it")
  @MainActor func aCutNameSaysSo() throws {
    let name = "Zeno UI redesign with a long tail of words"
    let row = pane("local", "w1:p1", label: name, givenName: name, directory: "/src/zeno")
    let view = try paneRowView(row, agent: agent("working", since: 30), width: 200)

    #expect(view.firstLineBreak == .byTruncatingTail)
    let rows = SidebarModel.rows(roster: roster([row]), agents: [row.key: agent("working")])
    let shown = try #require(rows.first { $0.isPane })
    #expect(SidebarModel.details(of: shown).contains(name))
  }

  @Test("a long machine name is cut to leave the state and the directory their room")
  @MainActor func aLongMachineTagDoesNotTakeTheLine() throws {
    let long = "development-workstation-linux-aarch64"
    let there = pane(long, "w1:p1", givenName: "review", directory: "/Users/a/src/gallery")
    let here = pane("local", "w1:p2", place: 2, givenName: "other", directory: "/src/x")
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: 200, height: 400))
    sidebar.clock = { now }
    sidebar.apply(
      roster: roster([tab(long, panes: [there]), tab("local", place: 2, panes: [here])]),
      agents: [there.key: agent("blocked", since: 120)])
    let count = sidebar.drawnRows.count
    let views = (0..<count).compactMap { sidebar.rowView(at: $0) }
    let view = try #require(views.first { $0.shownDirectory == "gallery" })
    view.frame.size.width = 200
    view.needsLayout = true
    view.layoutSubtreeIfNeeded()

    #expect(view.directoryFits == true)
    #expect(view.shownStateLine?.hasPrefix("Blocked") == true)
    #expect((view.stateFieldWidth ?? 0) >= SidebarRowView.stateFloor)
  }

  @Test("the context bar is long enough to read before it turns red")
  @MainActor func theContextBarIsLongEnough() throws {
    var working = agent("working", since: 30)
    working.contextUsed = 20
    let view = try paneRowView(
      pane("local", "w1:p1", directory: "/src/zeno"), agent: working, width: SidebarModel.width)
    #expect(view.contextBarWidth == 32)
  }

  // MARK: The entry's lines

  /// An agent's pane as the core would send it: a callsign, a title from its harness and a
  /// directory, reached by ⌘1 then ⌘2.
  private func agentPane(
    _ daemon: String = "local", _ id: String = "w1:p1", callsign: String = "heron",
    name: String = "", title: String = "Port the colony walkthrough to the new schema",
    directory: String = "/Users/a/src/paper-engine"
  ) -> Roster.Pane {
    Roster.Pane(
      key: PaneKey(daemon: daemon, pane: id), place: 1, tabPress: 1, press: 2,
      label: name.isEmpty ? "\(callsign) · paper-engine · claude" : name, subtitle: title,
      givenName: name, onScreen: true, callsign: callsign, directory: directory)
  }

  @Test(
    "an entry's lines run top to bottom: callsign and chord, task and marks, state and directory",
    arguments: [SidebarModel.width, 280])
  @MainActor func theEntrysLinesAreInOrder(width: CGFloat) throws {
    var blocked = agent("blocked", since: 120)
    blocked.contextUsed = 40
    blocked.rang = true
    let view = try paneRowView(agentPane(), agent: blocked, width: width)

    #expect(view.bounds.height == 58)
    #expect(view.shownFirstLine == "heron")
    #expect(view.shownTaskLine == "Port the colony walkthrough to the new schema")
    #expect(view.shownStateLine?.hasPrefix("Blocked") == true)
    #expect(view.shownDirectory == "paper-engine")
    let task = try #require(view.taskLineFrame)
    let state = try #require(view.stateLineFrame)
    #expect(view.firstLineFrame.minY >= task.maxY - 1, "the task line is not under the callsign")
    #expect(task.minY >= state.maxY - 1, "the state line is not under the task line")
    #expect(state.minY >= 4, "the state line runs off the entry")

    // The icon and the chord are on the callsign's line, the chord at the far edge.
    let icon = try #require(view.iconFrame)
    #expect(abs(icon.midY - view.firstLineFrame.midY) <= 1.5)
    #expect(icon.maxX <= view.firstLineFrame.minX)
    #expect(view.shownKeys == [1, 2])
    let keys = view.keyFrames
    #expect(keys.map(\.minX) == keys.map(\.minX).sorted(), "the chord reads right to left")
    #expect(keys.last?.maxX == width - SidebarRowView.paneTrailing)
    #expect(keys.allSatisfy { abs($0.midY - view.firstLineFrame.midY) <= 1.5 })
    #expect(view.firstLineFrame.maxX <= (keys.first?.minX ?? 0))
    #expect(view.firstLineFits, "the callsign was cut")

    // The marks are on the task line, the context bar last, and the title stops short of them.
    #expect(view.shownMarks == 2)
    #expect(view.markFrames.allSatisfy { abs($0.midY - task.midY) <= 1.5 })
    #expect(view.markFrames.last?.maxX == width - SidebarRowView.paneTrailing)
    #expect(view.contextBarWidth == 32)
    #expect(task.maxX <= (view.markFrames.first?.minX ?? 0))
    #expect(view.stateFits == true)
  }

  @Test("a pane with no name and no title is two lines, with its marks at the end of the second")
  @MainActor func aPlainShellIsTwoLines() throws {
    var idle = agent("idle")
    idle.rang = true
    let view = try paneRowView(
      agentPane(callsign: "linen", title: "", directory: "/Users/a/src/atlas"), agent: idle,
      width: SidebarModel.width)

    #expect(view.bounds.height == 42)
    #expect(view.shownTaskLine == nil)
    #expect(view.shownStateLine == nil, "an idle agent's row says only where it is")
    #expect(view.shownDirectory == "atlas", "an unnamed pane's directory is on its state line")
    let directory = try #require(view.directoryFrame)
    #expect(view.shownMarks == 1)
    #expect(view.markFrames.allSatisfy { abs($0.midY - directory.midY) <= 1.5 })
    #expect(directory.maxX <= (view.markFrames.first?.minX ?? 0))
    #expect(view.firstLineToolTip?.contains("/src/atlas") == true)
  }

  private func status(_ text: String, color: String = "") -> Zeno_PaneDecoration {
    .with {
      $0.plugin = "models"
      $0.key = "model"
      $0.kind = .status
      $0.text = text
      $0.color = color
    }
  }

  @Test(
    "a plugin's status sits under the context bar, at the far edge of the state line",
    arguments: [SidebarModel.width, 280])
  @MainActor func aStatusSitsUnderTheContextBar(width: CGFloat) throws {
    var working = agent("working", since: 120)
    working.contextUsed = 40
    working.decorations = [status("opus·XH", color: "#d97757")]
    let view = try paneRowView(agentPane(), agent: working, width: width)

    #expect(view.bounds.height == 58, "the status takes no line of its own")
    #expect(view.shownStatus == "opus·XH")
    let shown = try #require(view.statusFrame)
    let directory = try #require(view.directoryFrame, "a working agent's state line is where")
    let bar = try #require(view.markFrames.last)
    #expect(shown.maxX == bar.maxX, "the status ends where the context bar does")
    #expect(abs(shown.midY - directory.midY) <= 1.5, "the status is on the state line")
    #expect(shown.maxY <= bar.minY, "the status is under the bar")
    #expect(directory.maxX <= shown.minX)
    #expect(view.statusColor != nil)

    working.decorations = []
    let plain = try paneRowView(agentPane(), agent: working, width: width)
    #expect(plain.shownStatus == nil)
    #expect(plain.bounds.height == view.bounds.height)
  }

  @Test("a status lines up at the edge with no context bar, and beside the marks with no task line")
  @MainActor func aStatusKeepsTheColumnWithoutABarOrATaskLine() throws {
    var working = agent("working")
    working.decorations = [status("sol·H")]
    let barless = try paneRowView(agentPane(), agent: working, width: SidebarModel.width)
    #expect(
      barless.statusFrame?.maxX == SidebarModel.width - SidebarRowView.paneTrailing,
      "the status keeps the column a bar would end")

    var idle = agent("idle")
    idle.rang = true
    idle.decorations = [status("neon·H")]
    let shell = try paneRowView(
      agentPane(callsign: "linen", title: "", directory: "/Users/a/src/atlas"), agent: idle,
      width: SidebarModel.width)
    #expect(shell.shownTaskLine == nil)
    let shown = try #require(shell.statusFrame)
    let mark = try #require(shell.markFrames.first)
    #expect(shown.maxX <= mark.minX, "the marks keep the far edge")
    #expect(abs(shown.midY - mark.midY) <= 1.5)
  }

  @Test("a narrow list keeps the state's word and leaves out a status that cannot be read")
  @MainActor func aNarrowListDropsTheStatus() throws {
    var blocked = agent("blocked", since: 120)
    blocked.contextUsed = 40
    blocked.decorations = [status("claude-something-very-long·XH")]
    for width: CGFloat in [200, 150, 110] {
      let view = try paneRowView(agentPane(), agent: blocked, width: width)
      if let shown = view.statusFrame {
        #expect(shown.width >= SidebarRowView.statusFloor)
        #expect(shown.maxX == width - SidebarRowView.paneTrailing)
        #expect((view.stateLineFrame?.maxX ?? 0) <= shown.minX)
      }
    }
    let tight = try paneRowView(agentPane(), agent: blocked, width: 110)
    #expect(tight.shownStatus == nil)
  }

  @Test(
    "the state is the last thing on its line to be cut, after the status and the directory",
    arguments: [200, 240, 280])
  @MainActor func theStateIsCutLast(width: CGFloat) throws {
    var crashed = agent("crashed", since: 120)
    crashed.crash = "SIGSEGV"
    var blocked = agent("blocked", since: 120)
    for (var agent, says) in [(crashed, "Crashed · SIGSEGV 2m"), (blocked, "Blocked 2m")] {
      agent.contextUsed = 40
      agent.decorations = [status("opus·XH")]
      let views = [
        try paneRowView(agentPane(), agent: agent, width: width),
        try paneRowView(agentPane(title: ""), agent: agent, width: width),
      ]
      for view in views {
        #expect(view.shownStateText?.hasPrefix(says) == true)
        #expect(view.stateFits == true, "\(says) was cut at \(width)")
        #expect(
          view.shownStateText?.hasSuffix(" · ") == (view.shownDirectory != nil),
          "a separator with nothing after it")
        if let directory = view.directoryFrame {
          #expect(directory.width >= SidebarRowView.directoryFloor)
          #expect(directory.maxX <= (view.statusFrame?.minX ?? width))
        }
      }
    }

    blocked.contextUsed = 40
    blocked.decorations = [status("opus·XH")]
    let helper = try listedHelper(blocked, width: width)
    #expect(helper.shownStateText?.hasPrefix("Blocked 2m") == true)
    #expect(helper.stateFits == true, "a helper's state was cut at \(width)")
    if let mark = helper.markFrames.first {
      #expect((helper.stateLineFrame?.maxX ?? 0) <= mark.minX)
    }
  }

  @Test("a minute passing does not change the state's width or whether the directory shows")
  @MainActor func aPassingMinuteMovesNothing() throws {
    for state in ["done", "blocked"] {
      let views = try (10..<60).map { minutes in
        var timed = agent(state, since: Double(minutes) * 60)
        timed.decorations = [status("opus·XH")]
        return try paneRowView(agentPane(), agent: timed, width: SidebarModel.width)
      }
      #expect(views[10].shownStateText?.contains("20m") == true)
      #expect(Set(views.map(\.stateFieldWidth)).count == 1, "\(state) changes width")
      #expect(Set(views.map(\.shownDirectory)).count == 1, "\(state)'s directory comes and goes")
    }
  }

  @Test("a long reason for waiting is cut, and leaves the directory and the status their room")
  @MainActor func aLongReasonGivesWay() throws {
    var waiting = agent("waiting", waiting: "the whole test suite and then the release build")
    waiting.decorations = [status("opus·H")]
    let view = try paneRowView(
      agentPane(directory: "/Users/a/src/atlas"), agent: waiting, width: SidebarModel.width)
    #expect(view.shownDirectory == "atlas")
    #expect(view.directoryFits == true)
    #expect(view.shownStatus == "opus·H")
    #expect((view.stateFieldWidth ?? 0) >= SidebarRowView.stateFloor)
  }

  @Test("a named pane's task line is its name, and its title is in the hover text")
  @MainActor func aNamedPaneShowsItsName() throws {
    let view = try paneRowView(
      agentPane(name: "release-notes"), agent: agent("working"), width: SidebarModel.width)
    #expect(view.shownFirstLine == "heron")
    #expect(view.shownTaskLine == "release-notes")
    #expect(view.firstLineToolTip?.contains("Port the colony walkthrough") == true)
  }

  @Test("the machine's tag follows the callsign, and is cut or left out before the callsign is")
  @MainActor func theMachineTagGivesWayToTheCallsign() throws {
    func entry(on daemon: String, callsign: String) throws -> SidebarRowView {
      let there = agentPane(daemon, callsign: callsign)
      let here = pane("local", "w1:p2", place: 2)
      let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
      sidebar.clock = { now }
      sidebar.apply(
        roster: roster([tab(daemon, panes: [there]), tab("local", place: 2, panes: [here])]),
        agents: [there.key: agent("blocked", since: 120)])
      let views = (0..<sidebar.drawnRows.count).compactMap { sidebar.rowView(at: $0) }
      let view = try #require(views.first { $0.shownFirstLine == callsign })
      view.frame.size.width = SidebarModel.width
      view.needsLayout = true
      view.layoutSubtreeIfNeeded()
      return view
    }

    let short = try entry(on: "devenv", callsign: "heron")
    let tag = try #require(short.machineTagFrame)
    #expect(tag.minX >= short.firstLineFrame.maxX)
    #expect(abs(tag.midY - short.firstLineFrame.midY) <= 1.5)
    #expect(tag.maxX <= (short.keyFrames.first?.minX ?? 0))

    let long = try entry(on: "development-workstation-linux-aarch64", callsign: "heron")
    let cut = try #require(long.machineTagFrame)
    #expect(long.firstLineFits, "a long machine name cut the callsign")
    #expect(cut.maxX <= (long.keyFrames.first?.minX ?? 0), "the tag ran under the chord")
    #expect(long.stateFits == true)

    // A callsign that leaves the tag no room worth reading leaves it out; hovering names it.
    let crowded = try entry(on: "devenv", callsign: "a-callsign-as-long-as-they-come")
    #expect(!crowded.showsMachineTag)
    #expect(crowded.firstLineToolTip?.contains("on devenv") == true)
  }

  // MARK: Helper pills

  /// The entry of a pane that made `states.count` helpers, in those states, `width` wide.
  @MainActor private func entryWithHelpers(_ states: [String], width: CGFloat, open: Bool = false)
    throws -> (sidebar: SidebarView, view: SidebarRowView)
  {
    let parent = agentPane()
    let helpers = states.indices.map { index in
      Roster.Pane(
        key: PaneKey(daemon: "local", pane: "w1:h\(index)"), label: "helper-\(index)",
        onScreen: false, parent: parent.key.pane, under: parent.key.pane)
    }
    let base = roster([parent])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering,
      hidden: [tab("local", "w1:t2", place: 0, panes: helpers)])
    var agents: [PaneKey: PaneAgent] = [parent.key: agent("working")]
    for (helper, state) in zip(helpers, states) { agents[helper.key] = agent(state) }
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: width, height: 600))
    if open { sidebar.helpersOpen = [parent.key] }
    sidebar.apply(roster: roster, agents: agents)
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 1))
    view.frame.size.width = width
    view.needsLayout = true
    view.layoutSubtreeIfNeeded()
    view.helperPills?.layoutSubtreeIfNeeded()
    return (sidebar, view)
  }

  @Test("each helper is a pill whose height says its state, in the order the roster lists them")
  @MainActor func helpersArePillsInOrder() throws {
    let states = ["working", "blocked", "done", "idle", "stuck", "unknown"]
    let (_, view) = try entryWithHelpers(states, width: SidebarModel.width)
    let pills = try #require(view.helperPills)

    #expect(view.bounds.height == 73)
    #expect(pills.shownStates == states, "the pills were sorted or dropped")
    #expect(pills.shownMore == nil)
    #expect(pills.shownCount == "6")
    #expect(pills.pillFrames.map(\.height) == [10, 14, 6, 10, 14, 10])
    #expect(pills.pillFrames.allSatisfy { $0.width == 6 })
    let lefts = pills.pillFrames.map(\.minX)
    #expect(zip(lefts, lefts.dropFirst()).allSatisfy { $1 - $0 == 8 }, "pills are 2 points apart")
    #expect(pills.frame.maxY <= (view.stateLineFrame?.minY ?? view.directoryFrame?.minY ?? 0) + 1)
    #expect(pills.toolTip(forPill: 1)?.hasPrefix("helper-1: ") == true)
    #expect(pills.toolTip(forPill: 1)?.hasSuffix("made by heron") == true)
  }

  @Test("more helpers than fit keep the most urgent pills, in order, and count the rest")
  @MainActor func crowdedPillsKeepTheUrgent() throws {
    var states = Array(repeating: "working", count: 30)
    states[27] = "blocked"
    states[29] = "stuck"
    let (_, view) = try entryWithHelpers(states, width: SidebarModel.width)
    let pills = try #require(view.helperPills)

    let shown = pills.shownStates
    #expect(shown.count < 30)
    #expect(shown.suffix(2) == ["blocked", "stuck"], "an asking helper dropped out for room")
    #expect(pills.shownMore == "+\(30 - shown.count)")
    #expect(pills.shownCount == "30")
    #expect((pills.pillFrames.last?.maxX ?? 0) < pills.bounds.width, "pills ran under the count")
  }

  @Test("a tinted row's state bar is drawn over its progress, in the color it has without any")
  @MainActor func progressLeavesTheStateBar() throws {
    let pane = agentPane()
    var blocked = agent("blocked")
    blocked.progress = PaneAgent.Progress(state: "running", percent: 40)
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    sidebar.apply(roster: roster([pane]), agents: [pane.key: blocked])
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 1))
    let edge = try #require(view.shownStateColors.edge)
    let layers = try #require(view.layer?.sublayers)
    let bar = try #require(layers.firstIndex { $0.backgroundColor == edge })
    let wash = try #require(layers.firstIndex { $0.masksToBounds && $0.sublayers?.count == 1 })
    #expect(view.showsProgress)
    #expect(wash < bar)
  }

  @Test("a row's progress fills its card from the left and never changes its height")
  @MainActor func progressFillsTheCard() throws {
    let plain = agentPane()
    var busy = agent("working")
    busy.progress = PaneAgent.Progress(state: "running", percent: 40)
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    sidebar.apply(roster: roster([plain]), agents: [plain.key: agent("working")])
    let without = try #require(sidebar.rows.first { $0.isPane })
    sidebar.apply(roster: roster([plain]), agents: [plain.key: busy])
    let with = try #require(sidebar.rows.first { $0.isPane })
    #expect(SidebarModel.progress(of: with) != nil)
    #expect(SidebarModel.height(of: with) == SidebarModel.height(of: without))

    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 1))
    view.layoutSubtreeIfNeeded()
    let frames = try #require(view.progressFrames)
    let card = SidebarRowView.card(in: view.bounds, at: with.tabBlock?.place)
    #expect(frames.card == card, "the wash is clipped to the card the row draws")
    #expect(frames.wash.minX == frames.card.minX)
    #expect(frames.wash.minY == frames.card.minY && frames.wash.height == frames.card.height)
    #expect(abs(frames.wash.width - frames.card.width * 0.4) < 0.5)
    #expect(frames.card.minY >= 0 && frames.card.maxY <= view.bounds.height)

    // At 1% on the narrowest list the fill would sit wholly inside the card's rounded corner.
    busy.progress = PaneAgent.Progress(state: "running", percent: 1)
    sidebar.frame.size.width = 140
    sidebar.apply(roster: roster([plain]), agents: [plain.key: busy])
    _ = sidebar.drawnRows
    let narrow = try #require(sidebar.rowView(at: 1))
    narrow.layoutSubtreeIfNeeded()
    let sliver = try #require(narrow.progressFrames)
    #expect(sliver.wash.width >= SidebarRowView.cardRadius, "the corner does not clip it away")
  }

  @Test("a listed helper draws its progress, at its own percent on a view an entry used before")
  @MainActor func aListedHelperDrawsItsProgress() throws {
    let parent = agentPane()
    let helper = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:h0"), label: "helper-0", onScreen: false,
      parent: parent.key.pane, under: parent.key.pane)
    let base = roster([parent])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering,
      hidden: [tab("local", "w1:t2", place: 0, panes: [helper])])
    var building = agent("working")
    building.progress = PaneAgent.Progress(state: "running", percent: 50)
    var busy = agent("working")
    busy.progress = PaneAgent.Progress(state: "running", percent: 90)
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    sidebar.helpersOpen = [parent.key]
    sidebar.apply(roster: roster, agents: [parent.key: busy, helper.key: building])
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 2))
    view.layoutSubtreeIfNeeded()
    let drawn = try #require(view.progressFrames)
    #expect(drawn.card.width > 100)
    #expect(abs(drawn.wash.width - drawn.card.width * 0.5) < 0.5)

    // The same view shown an entry at 90% and then the helper again, as a reused row is.
    let rows = sidebar.rows
    view.show(rows[1])
    view.layoutSubtreeIfNeeded()
    view.show(rows[2])
    view.layoutSubtreeIfNeeded()
    let again = try #require(view.progressFrames)
    #expect(abs(again.wash.width - again.card.width * 0.5) < 0.5, "it kept the entry's percent")
  }

  /// The row of one helper listed under its parent's open entry, `width` wide.
  @MainActor private func listedHelper(_ helperAgent: PaneAgent, width: CGFloat) throws
    -> SidebarRowView
  {
    let parent = agentPane()
    let helper = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "w1:h0"), label: "helper-0", onScreen: false,
      parent: parent.key.pane, under: parent.key.pane)
    let base = roster([parent])
    let roster = Roster(
      tabs: base.tabs, machines: base.machines, numbering: base.numbering,
      hidden: [tab("local", "w1:t2", place: 0, panes: [helper])])
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: width, height: 400))
    sidebar.helpersOpen = [parent.key]
    sidebar.clock = { now }
    sidebar.apply(roster: roster, agents: [parent.key: agent("working"), helper.key: helperAgent])
    _ = sidebar.drawnRows
    let view = try #require(sidebar.rowView(at: 2))
    view.frame.size.width = width
    view.needsLayout = true
    view.layoutSubtreeIfNeeded()
    return view
  }

  @Test(
    "a listed helper draws its plugin's status just left of its marks, on its one line",
    arguments: [280, 320])
  @MainActor func aListedHelperDrawsItsStatus(width: CGFloat) throws {
    var blocked = agent("blocked", since: 120)
    blocked.contextUsed = 40
    blocked.decorations = [status("neon·H")]
    let view = try listedHelper(blocked, width: width)

    #expect(view.shownStatus == "neon·H")
    let shown = try #require(view.statusFrame)
    let bar = try #require(view.markFrames.last)
    #expect(shown.maxX <= bar.minX, "the context bar keeps the far edge")
    #expect(bar.minX - shown.maxX <= 10, "the status sits just left of the marks")
    #expect(abs(shown.midY - bar.midY) <= 1.5, "the status is on the helper's one line")
    let state = try #require(view.stateLineFrame)
    #expect(state.maxX <= shown.minX)
    #expect(view.firstLineFrame.maxX <= state.minX)
  }

  @Test("a narrow list keeps a helper's callsign and state word and leaves out its status")
  @MainActor func aNarrowListDropsAHelpersStatus() throws {
    var blocked = agent("blocked", since: 120)
    blocked.contextUsed = 40
    blocked.decorations = [status("claude-something-very-long·XH")]
    for width: CGFloat in [200, 160, 120] {
      let view = try listedHelper(blocked, width: width)
      if let shown = view.statusFrame {
        let state = try #require(view.stateLineFrame)
        #expect(shown.width >= SidebarRowView.statusFloor)
        #expect(state.maxX <= shown.minX)
        #expect(state.width >= SidebarRowView.stateFloor, "the status took the state's word")
      }
    }
    let tight = try listedHelper(blocked, width: 120)
    #expect(tight.shownStatus == nil)
    #expect(tight.toolTip?.contains("claude-something-very-long·XH") == true, "hover still says it")
  }

  @Test("pressing an entry's pills asks to list its helpers, and pressing again to fold them")
  @MainActor func pressingThePillsTogglesTheList() throws {
    let (sidebar, view) = try entryWithHelpers(["working", "done"], width: SidebarModel.width)
    var asked: [Bool] = []
    sidebar.onHelpersToggled = { _, open in asked.append(open) }
    view.helperPills?.onPressed?()
    #expect(asked == [true])

    let (opened, openView) = try entryWithHelpers(
      ["working", "done"], width: SidebarModel.width, open: true)
    opened.onHelpersToggled = { _, open in asked.append(open) }
    #expect(openView.helperPills?.isOpen == true)
    openView.helperPills?.onPressed?()
    #expect(asked == [true, false])

    // Listed, each helper is one line under the entry: its name, then its state or directory.
    #expect(opened.drawnRows.map(\.height) == [SidebarModel.oneLine, 73, 22, 22])
    let helper = try #require(opened.rowView(at: 3))
    #expect(helper.shownFirstLine == "helper-1")
    #expect(helper.shownStateLine == "Done")
    #expect(helper.helperPills == nil)
    #expect(helper.shownTaskLine == nil)
  }

  @Test("a header does not say the home directory as ~ when the label says it as the user's name")
  func theHomeDirectoryIsNotRepeated() throws {
    let row = SidebarModel.paneRow(
      pane("local", "w1:p1", directory: "/Users/a", home: "/Users/a"), in: "w1:t1",
      agent: agent("idle"),
      now: Date(), presses: (0, 1), onScreen: false)
    #expect(row.directoryName == "~")
    #expect(row.namedDirectory == "")
  }

  @Test("the directory a header draws is the pane's only when somebody named the pane")
  func namedDirectoryFollowsTheName() {
    func row(_ given: String, _ directory: String) -> SidebarModel.Row {
      SidebarModel.paneRow(
        pane("local", "w1:p1", givenName: given, directory: directory), in: "w1:t1",
        agent: agent("idle"), now: Date(), presses: (0, 1), onScreen: false)
    }
    #expect(row("review", "/src/gallery").namedDirectory == "gallery")
    #expect(row("", "/src/gallery").namedDirectory == "")
    #expect(row("review", "").namedDirectory == "")
    #expect(row("", "/").namedDirectory == "/", "the core leaves the root out of the label")
    #expect(
      PaneHeaderModel.parts(width: 400, for: row("review", "/src/gallery")).directory,
      "the header's rule is the same one")
    #expect(!PaneHeaderModel.parts(width: 400, for: row("", "/src/gallery")).directory)
  }

  /// An agent as the core last said it, `seconds` before `now`.
  private func agent(
    _ state: String, since seconds: Double? = nil,
    now: Date = Date(timeIntervalSince1970: 1_000_000),
    waiting: String = "", lastState: String = ""
  ) -> PaneAgent {
    var agent = PaneAgent(state: state)
    agent.sinceMS = seconds.map { Int64((now.timeIntervalSince1970 - $0) * 1000) } ?? 0
    agent.waiting = waiting
    agent.lastState = lastState
    return agent
  }

  private let now = Date(timeIntervalSince1970: 1_000_000)

  @Test("a state asks for the person as loudly as the legend says")
  func tiersFollowTheLegend() {
    let tiers = [
      "blocked": SidebarModel.Tier.asks, "stuck": .asks, "crashed": .asks, "done": .look,
      "working": .calm,
      "waiting": .calm, "idle": .calm, "unknown": .absent, "unreachable": .absent,
      "a state nobody has invented yet": .absent,
    ]
    for (state, tier) in tiers {
      #expect(SidebarModel.Tier(state: state) == tier, "\(state)")
    }
  }

  @Test("line two says the state and how long it has held, but only where that wants somebody")
  func stateLines() {
    func line(_ agent: PaneAgent) -> String { SidebarModel.stateLine(for: agent, now: now) }

    #expect(line(agent("blocked", since: 65)) == "Blocked 1m")
    #expect(line(agent("stuck", since: 4 * 60)) == "Stuck 4m")
    #expect(line(agent("done", since: 2 * 3600)) == "Done 2h")
    var crashed = agent("crashed", since: 5 * 60)
    #expect(line(crashed) == "Crashed 5m")
    crashed.crash = "SIGSEGV"
    #expect(line(crashed) == "Crashed · SIGSEGV 5m")
    // A calm agent says nothing: the row shows only where it is.
    #expect(line(agent("working", since: 30)).isEmpty)
    #expect(line(agent("idle", since: 30)).isEmpty)
    // What a waiting agent waits on says more than any time.
    #expect(line(agent("waiting", since: 30, waiting: "its build")) == "Waiting on its build")
    #expect(line(agent("waiting")) == "Waiting")
    #expect(line(agent("unknown")) == "Unknown")
    // What follows is what the agent said before its machine went, and no time: the daemon's
    // moment is when it stopped answering.
    #expect(
      line(agent("unreachable", since: 600, lastState: "working")) == "Unreachable · was working")
    #expect(line(agent("unreachable")) == "Unreachable")
    // The core has not said when: the word without a time, not a time of 55 years.
    #expect(line(agent("blocked")) == "Blocked")
  }

  @Test("a pane with no agent shows no Unknown state label, while an agent pane keeps it")
  @MainActor func aPlainShellShowsNoUnknownLabel() {
    let shellKey = PaneKey(daemon: "local", pane: "p1")
    let agentKey = PaneKey(daemon: "local", pane: "p2")
    let unreadableKey = PaneKey(daemon: "local", pane: "p3")
    let shell = Roster.Pane(
      key: shellKey, label: "otter", onScreen: true, agent: "", callsign: "otter",
      directory: "/Users/me/src/zeno", home: "/Users/me")
    let claude = Roster.Pane(
      key: agentKey, label: "wren", onScreen: true, agent: "claude", callsign: "wren",
      directory: "/Users/me/src/zeno", home: "/Users/me")
    let unreadable = Roster.Pane(
      key: unreadableKey, label: "finch", onScreen: true, agent: "", callsign: "finch",
      directory: "/Users/me/src/zeno", home: "/Users/me")

    var unreadableAgent = PaneAgent(state: "unknown")
    unreadableAgent.unreadable = true
    let rows = SidebarModel.rows(
      roster: roster([shell, claude, unreadable]),
      agents: [shellKey: "unknown", agentKey: "unknown", unreadableKey: unreadableAgent],
      now: now
    ).filter(\.isPane)

    #expect(rows[0].state == "unknown")
    #expect(rows[0].stateLine.isEmpty)
    #expect(!SidebarModel.details(of: rows[0]).contains("unknown"))
    #expect(rows[1].stateLine == "Unknown")
    #expect(SidebarModel.details(of: rows[1]).contains("unknown"))
    #expect(rows[2].stateLine == "Unknown")

    let unreachableRows = SidebarModel.rows(
      roster: roster([shell]), agents: [shellKey: "unreachable"], now: now
    ).filter(\.isPane)
    #expect(unreachableRows[0].stateLine == "Unreachable")
  }

  @Test("how long a state has held is rounded down and never negative")
  func heldFor() {
    func held(_ seconds: Double) -> String {
      SidebarModel.heldFor(sinceMS: Int64((now.timeIntervalSince1970 - seconds) * 1000), now: now)
    }
    #expect(held(0) == "<1m")
    #expect(held(59) == "<1m")
    #expect(held(60) == "1m")
    #expect(held(3599) == "59m")
    #expect(held(3600) == "1h")
    #expect(held(86399) == "23h")
    #expect(held(86400) == "1d")
    #expect(held(-30) == "<1m", "a remote clock running ahead is not a negative time")
    #expect(SidebarModel.heldFor(sinceMS: 0, now: now).isEmpty)
  }

  @Test("a directory is shortened to its last part for the row and to ~ for the hover")
  func directoryShortening() {
    let home = "/Users/a"
    func name(_ path: String) -> String { SidebarModel.directoryName(path, home: home) }
    func full(_ path: String) -> String { SidebarModel.abbreviated(path, home: home) }

    #expect(name("/Users/a/src/zeno") == "zeno")
    #expect(name("/Users/a/src/zeno/") == "zeno", "a trailing slash is not a directory name")
    #expect(name("/Users/a") == "~")
    #expect(name("/Users/a/") == "~")
    #expect(name("/") == "/")
    #expect(name("").isEmpty)
    #expect(name("/Users/ab") == "ab", "a longer name that starts like home is not home")

    #expect(full("/Users/a/src/zeno") == "~/src/zeno")
    #expect(full("/Users/a") == "~")
    #expect(full("/Users/ab/src") == "/Users/ab/src")
    #expect(full("/srv/work") == "/srv/work")

    for unsaid in ["", "/"] {
      #expect(SidebarModel.abbreviated("/Users/a/src", home: unsaid) == "/Users/a/src")
      #expect(SidebarModel.directoryName("/Users/a", home: unsaid) == "a")
    }
  }

  @Test("a path shows ~ for the home directory on its own machine, and only that one")
  func eachMachineHasItsOwnHome() throws {
    func shown(on daemon: String, _ directory: String) throws -> [String] {
      var pane = Zeno_RosterPane()
      pane.daemonID = daemon
      pane.paneID = "p1"
      pane.directory = directory
      var helper = pane
      helper.paneID = "p2"
      helper.parent = "p1"
      helper.under = "p1"
      var tab = Zeno_RosterTab()
      tab.tabID = "t1"
      tab.panes = [pane]
      var helpers = Zeno_RosterTab()
      helpers.tabID = "t2"
      helpers.panes = [helper]
      var changed = Zeno_RosterChanged()
      changed.machines = [("local", "/Users/a"), ("devenv", "/home/me"), ("older", "")].map {
        var machine = Zeno_RosterMachine()
        machine.daemonID = $0.0
        machine.home = $0.1
        return machine
      }
      changed.tabs = [tab]
      changed.hidden = [helpers]
      changed.quickTerminal = pane
      let roster = Roster(changed)
      #expect(roster.quickTerminal?.home == roster.tabs[0].panes[0].home)
      let row = try #require(
        SidebarModel.rows(roster: roster, agents: [:]).first { $0.pane?.pane == "p1" })
      let pill = try #require(row.helpers.first)
      return [
        row.directoryName, SidebarModel.details(of: row), SidebarModel.details(of: pill),
      ].map { $0.components(separatedBy: "\n").first { $0.contains("/") || $0 == "~" } ?? $0 }
    }

    #expect(try shown(on: "devenv", "/home/me/src") == ["src", "~/src", "~/src"])
    #expect(try shown(on: "devenv", "/home/me") == ["~", "~", "~"])
    #expect(try shown(on: "devenv", "/Users/a") == ["a", "/Users/a", "/Users/a"])
    #expect(try shown(on: "local", "/home/me") == ["me", "/home/me", "/home/me"])
    #expect(try shown(on: "older", NSHomeDirectory())[1] == NSHomeDirectory())
  }

  @Test("a pane row carries its directory, tier and state line, hidden panes included")
  func rowsCarryTheSecondLine() {
    let shown = pane("local", "w1:p1", directory: "/Users/a/src/zeno")
    let roster = Roster(
      tabs: [tab("local", panes: [shown])],
      machines: [
        Roster.Machine(id: "local", state: "connected", panes: 2, color: color(of: "local"))
      ],
      numbering: .panes,
      hidden: [
        Roster.Tab(
          id: "w1:t9", daemons: ["local"], place: 0, label: "", onScreen: false,
          panes: [pane("local", "w1:p9", place: 0, directory: "/srv/quiet/")])
      ])
    let agents = [
      shown.key: agent("blocked", since: 120, now: now),
      PaneKey(daemon: "local", pane: "w1:p9"): agent("done", since: 30, now: now),
    ]

    let rows = SidebarModel.rows(roster: roster, agents: agents, now: now)
    let first = rows.first { $0.pane == shown.key }
    let second = rows.first { $0.pane?.pane == "w1:p9" }

    #expect(first?.directory == "/Users/a/src/zeno")
    #expect(first?.directoryName == "zeno")
    #expect(first?.tier == .asks)
    #expect(first?.stateLine == "Blocked 2m")
    #expect(first?.isTinted == true)
    #expect(second?.directoryName == "quiet")
    #expect(second?.tier == .look)
    #expect(second?.stateLine == "Done <1m")
    #expect(second?.isTinted == false, "only a state that asks is tinted")
    #expect(rows.filter(\.isTab).allSatisfy { $0.tier == nil }, "a caption has no tier")
  }

  @Test("only blocked and stuck rows are tinted")
  func tintPerState() {
    for state in ["working", "waiting", "idle", "done", "unknown", "unreachable"] {
      let rows = SidebarModel.rows(
        roster: roster([pane("local", "w1:p1")]),
        agents: [PaneKey(daemon: "local", pane: "w1:p1"): agent(state)])
      #expect(rows[1].isTinted == false, "\(state)")
    }
    for state in ["blocked", "stuck"] {
      let rows = SidebarModel.rows(
        roster: roster([pane("local", "w1:p1")]),
        agents: [PaneKey(daemon: "local", pane: "w1:p1"): agent(state)])
      #expect(rows[1].isTinted, "\(state)")
    }
  }

  @Test("the tab on screen and its panes are one raised panel")
  func theShowingTabIsOnAPanel() {
    let roster = roster([
      tab("local", "w1:t1", press: 1, panes: [pane("local", "w1:p1")]),
      tab(
        "local", "w1:t2", place: 2, press: 2, onScreen: true,
        panes: [pane("local", "w1:p2", place: 2), pane("local", "w1:p3", place: 3)]),
      tab("local", "w1:t3", place: 3, press: 3, onScreen: false, panes: []),
    ])

    let rows = SidebarModel.rows(roster: roster, agents: [:])

    #expect(rows.map(\.panel) == [nil, nil, .top, .middle, .bottom, nil])
  }

  @Test("an empty tab is one row, and a lone tab draws its caption and its panes on a panel")
  func panelEdgeCases() {
    let lonely = roster([
      tab("local", "w1:t1", press: 1, onScreen: true, panes: []),
      tab("local", "w1:t2", place: 2, press: 2, panes: [pane("local", "w1:p2", place: 2)]),
    ])
    #expect(SidebarModel.rows(roster: lonely, agents: [:]).map(\.panel).first == .only)

    let single = roster([tab("local", onScreen: true, panes: [pane("local", "w1:p1")])])
    #expect(SidebarModel.rows(roster: single, agents: [:]).map(\.panel) == [.top, .bottom])
  }

  @Test("a minute passing redraws the rows that show a time and no others")
  func aMinuteRedrawsOnlyTimedRows() {
    let panes = [
      pane("local", "w1:p1"), pane("local", "w1:p2", place: 2), pane("local", "w1:p3", place: 3),
    ]
    let agents = [
      panes[0].key: agent("blocked", since: 70, now: now),
      panes[1].key: agent("working", since: 70, now: now),
      panes[2].key: agent("idle", since: 70, now: now),
    ]
    let before = SidebarModel.rows(roster: roster(panes), agents: agents, now: now)
    let later = SidebarModel.rows(
      roster: roster(panes), agents: agents, now: now.addingTimeInterval(60))
    let same = SidebarModel.rows(
      roster: roster(panes), agents: agents, now: now.addingTimeInterval(10))

    #expect(SidebarModel.changes(from: before, to: later)?.redraw == IndexSet(integer: 1))
    #expect(SidebarModel.changes(from: before, to: same)?.redraw.isEmpty == true)
  }

  @Test("the list is put away below the same window width it always was, whatever its default")
  func theCutoffDidNotMoveWithTheDefault() {
    #expect(SidebarModel.width == 200)
    #expect(SidebarModel.widths(in: 399).sidebar == 0)
    #expect(SidebarModel.widths(in: 400).sidebar == 200)
    #expect(SidebarModel.widths(in: 1000).sidebar == 200)
    #expect(SidebarModel.widths(in: 500, wanted: 280).sidebar == 250)
  }

  @Test("a pane's directory crosses the seam whole, beside a label that does not carry it")
  func directoryCrossesTheSeam() {
    var pane = Zeno_RosterPane()
    pane.daemonID = "local"
    pane.paneID = "w1:p1"
    pane.label = "payments spike"
    pane.givenName = "payments spike"
    pane.directory = "/Users/a/src/zeno"
    var tab = Zeno_RosterTab()
    tab.tabID = "w1:t1"
    tab.panes = [pane]
    var changed = Zeno_RosterChanged()
    changed.tabs = [tab]

    let listed = Roster(changed).tabs[0].panes[0]

    #expect(listed.directory == "/Users/a/src/zeno")
    #expect(listed.label == "payments spike")
  }

  @Test("tab drop snaps to tab boundaries, skips no-ops, and stops before non-tab sections")
  func tabDropBoundariesAndNoOps() {
    let r = Roster(
      tabs: [
        tab("local", "t1", place: 1, panes: [pane("local", "p1")]),
        tab("local", "t2", place: 2, panes: [pane("local", "p2", place: 2)]),
        tab("local", "t3", place: 3, panes: [pane("local", "p3", place: 3)]),
      ],
      machines: [
        Roster.Machine(id: "local", state: "connected", panes: 3),
        Roster.Machine(id: "devenv", state: "connected", panes: 0),
      ],
      hidden: [tab("local", "h1", place: 0, onScreen: false, panes: [pane("local", "hp1")])],
      quickTerminal: pane("local", "qt1"))
    let rows = SidebarModel.rows(roster: r, agents: [:])
    // Tab rows: t1=[0,1], t2=[2,3], t3=[4,5], machine=6, hidden=7, hp1=8, quickTerminal=9.

    // Dragging t1 to its own position (above t1 or between t1 and t2) is a no-op.
    #expect(SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 0, operation: .above) == nil)
    #expect(SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 1, operation: .on) == nil)
    #expect(SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 2, operation: .above) == nil)

    // Dragging t1 into t2's lower half snaps before t3; past t3 or over machine/hidden snaps after t3.
    #expect(
      SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 3, operation: .on)
        == SidebarModel.TabDrop(dropRow: 4, dropOperation: .above, placement: .before("t3")))
    #expect(
      SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 6, operation: .on)
        == SidebarModel.TabDrop(dropRow: 6, dropOperation: .above, placement: .after("t3")))
    #expect(
      SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 9, operation: .on)
        == SidebarModel.TabDrop(dropRow: 6, dropOperation: .above, placement: .after("t3")))

    // Dragging t3 up to the top snaps before t1; onto t2's caption snaps before t2.
    #expect(
      SidebarModel.tabDrop(tab: "t3", in: rows, proposedRow: 0, operation: .above)
        == SidebarModel.TabDrop(dropRow: 0, dropOperation: .above, placement: .before("t1")))
    #expect(
      SidebarModel.tabDrop(tab: "t3", in: rows, proposedRow: 2, operation: .on)
        == SidebarModel.TabDrop(dropRow: 2, dropOperation: .above, placement: .before("t2")))

    // Cross-window tab can land before t1, between tabs, or after t3.
    #expect(
      SidebarModel.tabDrop(tab: "other", in: rows, proposedRow: 0, operation: .above)
        == SidebarModel.TabDrop(dropRow: 0, dropOperation: .above, placement: .before("t1")))
    #expect(
      SidebarModel.tabDrop(tab: "other", in: rows, proposedRow: 2, operation: .above)
        == SidebarModel.TabDrop(dropRow: 2, dropOperation: .above, placement: .before("t2")))
    #expect(
      SidebarModel.tabDrop(tab: "other", in: rows, proposedRow: -1, operation: .on)
        == SidebarModel.TabDrop(dropRow: 6, dropOperation: .above, placement: .after("t3")))

    // Empty window accepts a cross-window tab at the end.
    #expect(
      SidebarModel.tabDrop(tab: "other", in: [], proposedRow: 0, operation: .above)
        == SidebarModel.TabDrop(dropRow: -1, dropOperation: .on, placement: .end))
  }

  @Test("folded tab captions move smoothly in both directions")
  func foldedTabDropDirections() {
    let rows = SidebarModel.rows(
      roster: roster([
        Roster.Tab(
          id: "t1", daemons: ["local"], place: 1, label: "Tab 1", onScreen: true, folded: true,
          panes: [pane("local", "p1")]),
        Roster.Tab(
          id: "t2", daemons: ["local"], place: 2, label: "Tab 2", onScreen: false, folded: true,
          panes: [pane("local", "p2", place: 2)]),
        Roster.Tab(
          id: "t3", daemons: ["local"], place: 3, label: "Tab 3", onScreen: false, folded: true,
          panes: [pane("local", "p3", place: 3)]),
      ]), agents: [:])

    #expect(
      SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 1, operation: .on)
        == SidebarModel.TabDrop(dropRow: 2, dropOperation: .above, placement: .before("t3")))
    #expect(
      SidebarModel.tabDrop(tab: "t3", in: rows, proposedRow: 1, operation: .on)
        == SidebarModel.TabDrop(dropRow: 1, dropOperation: .above, placement: .before("t2")))
  }

  @Test("tab drop includes open helper rows in their parent tab's block")
  func tabDropSpansOpenHelpers() {
    let parent = pane("local", "p2", place: 2)
    let helper = Roster.Pane(
      key: PaneKey(daemon: "local", pane: "h1"), label: "helper", onScreen: false,
      parent: "p2", under: "p2")
    let trailing = pane("local", "p3", place: 3)
    let r = Roster(
      tabs: [
        tab("local", "t1", place: 1, panes: [pane("local", "p1")]),
        tab("local", "t2", place: 2, panes: [parent, trailing]),
      ],
      hidden: [tab("local", "ht", place: 0, onScreen: false, panes: [helper])])
    let rows = SidebarModel.rows(roster: r, agents: [:], helpersOpen: [parent.key])
    // t1=[0,1], t2=[2(caption), 3(parent), 4(helper), 5(trailing)].
    #expect(rows.count == 6)
    #expect(
      SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 6, operation: .above)
        == SidebarModel.TabDrop(dropRow: 6, dropOperation: .above, placement: .after("t2")))
    #expect(
      SidebarModel.tabDrop(tab: "t1", in: rows, proposedRow: 4, operation: .on)
        == SidebarModel.TabDrop(dropRow: 6, dropOperation: .above, placement: .after("t2")))
  }

  @Test(
    "spanning and standalone helper tabs can be picked up; hidden, machine and quick terminal rows cannot"
  )
  @MainActor func pickupRulesMatchTabReorderVerb() throws {
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    let r = Roster(
      tabs: [
        Roster.Tab(
          id: "spanning", daemons: ["local", "devenv"], place: 1, label: "Span", onScreen: true,
          panes: [pane("local", "p1"), pane("devenv", "p2", place: 2)]),
        Roster.Tab(
          id: "nested-helpers", daemons: ["local"], place: 0, label: "Helpers", onScreen: false,
          nestedHelpers: true, panes: [pane("local", "h1")]),
        Roster.Tab(
          id: "standalone-helpers", daemons: ["local"], place: 2, label: "Helpers", onScreen: false,
          nestedHelpers: false, panes: [pane("local", "h2")]),
      ],
      machines: [
        Roster.Machine(id: "local", state: "connected", panes: 3),
        Roster.Machine(id: "devenv", state: "connected", panes: 0),
      ],
      hidden: [
        tab("local", "hidden-tab", place: 0, onScreen: false, panes: [pane("local", "hp1")])
      ],
      quickTerminal: pane("local", "qt1"))
    sidebar.apply(roster: r, agents: [:])
    let table = try #require(tableView(in: sidebar))

    // Nested helpers tab is not emitted as a caption row at all.
    #expect(!sidebar.rows.contains { $0.isTab && $0.tab == "nested-helpers" })

    let spanningRow = try #require(sidebar.rows.firstIndex { $0.isTab && $0.tab == "spanning" })
    let standaloneRow = try #require(
      sidebar.rows.firstIndex { $0.isTab && $0.tab == "standalone-helpers" })
    let machineRow = try #require(sidebar.rows.firstIndex { $0.isMachine })
    let hiddenCaptionRow = try #require(sidebar.rows.firstIndex { $0.isHiddenCaption })
    let quickTerminalRow = try #require(sidebar.rows.firstIndex { $0.quickTerminal })

    #expect(sidebar.tableView(table, pasteboardWriterForRow: spanningRow) != nil)
    #expect(sidebar.tableView(table, pasteboardWriterForRow: standaloneRow) != nil)
    #expect(sidebar.tableView(table, pasteboardWriterForRow: machineRow) == nil)
    #expect(sidebar.tableView(table, pasteboardWriterForRow: hiddenCaptionRow) == nil)
    #expect(sidebar.tableView(table, pasteboardWriterForRow: quickTerminalRow) == nil)
  }

  @Test("headless sidebar drag reorders tabs and keeps pane-onto-tab-caption drops working")
  @MainActor func headlessTabAndPaneDrops() throws {
    let window1 = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 300, height: 400), styleMask: [.titled],
      backing: .buffered, defer: false)
    let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
    window1.contentView = sidebar

    let p1 = pane("local", "p1")
    let p2 = pane("local", "p2", place: 2)
    sidebar.apply(
      roster: roster([
        tab("local", "t1", place: 1, panes: [p1]),
        tab("local", "t2", place: 2, panes: [p2]),
      ]), agents: [:])
    let table = try #require(tableView(in: sidebar))

    var droppedTabs: [(String, SidebarModel.TabPlacement)] = []
    var groupedPanes: [(PaneKey, String)] = []
    var arrangedPanes: [(PaneKey, PaneKey)] = []
    sidebar.onTabDropped = { droppedTabs.append(($0, $1)) }
    sidebar.onPaneGrouped = { groupedPanes.append(($0, $1)) }
    sidebar.onPaneArranged = { arrangedPanes.append(($0, $1)) }

    // Same-window tab drag: t2 before t1.
    let sameWindowTab = FakeDraggingInfo(
      source: table,
      items: [(SidebarView.draggedTab, "t2")])
    #expect(
      sidebar.tableView(
        table, validateDrop: sameWindowTab, proposedRow: 0, proposedDropOperation: .above)
        == .move)
    #expect(
      sidebar.tableView(table, acceptDrop: sameWindowTab, row: 0, dropOperation: .above))
    #expect(droppedTabs.count == 1)
    #expect(droppedTabs[0].0 == "t2")
    #expect(droppedTabs[0].1 == .before("t1"))

    // No-op same-window tab drag: t1 above t1 is refused by validateDrop.
    let noopTab = FakeDraggingInfo(
      source: table,
      items: [(SidebarView.draggedTab, "t1")])
    #expect(
      sidebar.tableView(table, validateDrop: noopTab, proposedRow: 0, proposedDropOperation: .above)
        == [])

    // Cross-window tab drag: t9 from another window of this app dropped after t2.
    let window2 = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 300, height: 400), styleMask: [.titled],
      backing: .buffered, defer: false)
    let otherSource = NSView()
    window2.contentView = otherSource
    let crossWindowTab = FakeDraggingInfo(
      source: otherSource,
      items: [(SidebarView.draggedTab, "t9")])
    #expect(
      sidebar.tableView(
        table, validateDrop: crossWindowTab, proposedRow: 4, proposedDropOperation: .above)
        == .move)
    #expect(
      sidebar.tableView(table, acceptDrop: crossWindowTab, row: 4, dropOperation: .above))
    #expect(droppedTabs.count == 2)
    #expect(droppedTabs[1].0 == "t9")
    #expect(droppedTabs[1].1 == .after("t2"))

    // External-app tab drag (no NSView draggingSource) is refused.
    let externalTab = FakeDraggingInfo(
      source: nil,
      items: [(SidebarView.draggedTab, "t9")])
    #expect(
      sidebar.tableView(
        table, validateDrop: externalTab, proposedRow: 0, proposedDropOperation: .above)
        == [])

    // Pane row dropped on a tab caption still moves the pane into that tab.
    let paneDrag = FakeDraggingInfo(
      source: table,
      items: [(SidebarView.draggedPane, PaneDrop.payload(p1.key))])
    #expect(
      sidebar.tableView(table, validateDrop: paneDrag, proposedRow: 2, proposedDropOperation: .on)
        == .move)
    #expect(sidebar.tableView(table, acceptDrop: paneDrag, row: 2, dropOperation: .on))
    #expect(groupedPanes.count == 1)
    #expect(groupedPanes[0].0 == p1.key)
    #expect(groupedPanes[0].1 == "t2")

    // Pane row dropped on another pane row still arranges the two panes.
    #expect(
      sidebar.tableView(table, validateDrop: paneDrag, proposedRow: 3, proposedDropOperation: .on)
        == .move)
    #expect(sidebar.tableView(table, acceptDrop: paneDrag, row: 3, dropOperation: .on))
    #expect(arrangedPanes.count == 1)
    #expect(arrangedPanes[0].0 == p1.key)
    #expect(arrangedPanes[0].1 == p2.key)

    #expect(sidebar.tableView(table, acceptDrop: paneDrag, row: 0, dropOperation: .on))
    #expect(groupedPanes.count == 1, "dropping a pane on its own tab does nothing")
  }

  @Test(
    "a pane from another window highlights and drops onto a pane row or tab caption",
    arguments: ["local", "devenv"])
  @MainActor func dropsAPaneFromAnotherWindow(daemon: String) throws {
    let frame = NSRect(x: 0, y: 0, width: 300, height: 400)
    let destination = NSWindow(
      contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
    let sidebar = SidebarView(frame: frame)
    destination.contentView = sidebar
    let target = pane("local", "p2")
    sidebar.apply(roster: roster([tab("local", "t2", panes: [target])]), agents: [:])
    let paneRow = try #require(sidebar.rows.firstIndex { $0.pane == target.key })
    let caption = try #require(sidebar.rows.firstIndex { $0.isTab })
    let table = DropHighlightTable(frame: frame)

    let origin = NSWindow(
      contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
    let source = NSView(frame: frame)
    origin.contentView = source
    let dragged = PaneKey(daemon: daemon, pane: "p1")
    let items = [(SidebarView.draggedPane, PaneDrop.payload(dragged))]
    let paneDrag = FakeDraggingInfo(source: source, items: items)
    let externalDrag = FakeDraggingInfo(source: nil, items: items)

    var arrangedPanes: [PaneKey] = []
    var groupedPanes: [PaneKey] = []
    sidebar.onPaneArranged = { pane, onto in
      #expect(onto == target.key)
      arrangedPanes.append(pane)
    }
    sidebar.onPaneGrouped = { pane, tab in
      #expect(tab == "t2")
      groupedPanes.append(pane)
    }

    for row in [paneRow, caption] {
      #expect(
        sidebar.tableView(
          table, validateDrop: paneDrag, proposedRow: row,
          proposedDropOperation: .above) == .move)
      #expect(table.highlightedRow == row)
      #expect(table.highlightOperation == .on)
      #expect(sidebar.tableView(table, acceptDrop: paneDrag, row: row, dropOperation: .on))
      #expect(
        sidebar.tableView(
          table, validateDrop: externalDrag, proposedRow: row,
          proposedDropOperation: .on) == [])
      #expect(!sidebar.tableView(table, acceptDrop: externalDrag, row: row, dropOperation: .on))
    }
    #expect(arrangedPanes == [dragged])
    #expect(groupedPanes == [dragged])
  }
}

private final class DropHighlightTable: NSTableView {
  var highlightedRow: Int?
  var highlightOperation: DropOperation?

  override func setDropRow(_ row: Int, dropOperation: DropOperation) {
    highlightedRow = row
    highlightOperation = dropOperation
  }
}

final class FakeDraggingInfo: NSObject, NSDraggingInfo {
  private let source: Any?
  private let pasteboard: NSPasteboard
  let draggingLocation: NSPoint

  init(source: Any?, items: [(NSPasteboard.PasteboardType, String)], at location: NSPoint = .zero) {
    self.source = source
    draggingLocation = location
    let pb = NSPasteboard.withUniqueName()
    pb.clearContents()
    let item = NSPasteboardItem()
    for (type, value) in items {
      item.setString(value, forType: type)
    }
    pb.writeObjects([item])
    self.pasteboard = pb
    super.init()
  }

  var draggingDestinationWindow: NSWindow? { nil }
  var draggingSourceOperationMask: NSDragOperation { .move }
  var draggedImageLocation: NSPoint { .zero }
  var draggedImage: NSImage? { nil }
  var draggingPasteboard: NSPasteboard { pasteboard }
  var draggingSource: Any? { source }
  var draggingSequenceNumber: Int { 0 }
  var draggingFormation: NSDraggingFormation {
    get { .default }
    set {}
  }
  var animatesToDestination: Bool {
    get { false }
    set {}
  }
  var numberOfValidItemsForDrop: Int {
    get { 1 }
    set {}
  }
  var springLoadingHighlight: NSSpringLoadingHighlight { .none }
  func slideDraggedImage(to screenPoint: NSPoint) {}
  func enumerateDraggingItems(
    options enumOpts: NSDraggingItemEnumerationOptions, for view: NSView?,
    classes classArray: [AnyClass],
    searchOptions: [NSPasteboard.ReadingOptionKey: Any],
    using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
  ) {}
  func resetSpringLoading() {}
}

/// Whether two colours paint the same under the current drawing appearance. Compared as sRGB
/// components because a dynamic colour and the mix it resolved to are different objects, and a
/// hair of tolerance because the mix is arithmetic on fractions.
private func expectSame(
  _ actual: NSColor, _ expected: NSColor, sourceLocation: SourceLocation = #_sourceLocation
) {
  guard let actual = actual.usingColorSpace(.sRGB), let expected = expected.usingColorSpace(.sRGB)
  else {
    Issue.record("a colour with no sRGB form", sourceLocation: sourceLocation)
    return
  }
  let components = { (color: NSColor) in
    [color.redComponent, color.greenComponent, color.blueComponent, color.alphaComponent]
  }
  #expect(
    zip(components(actual), components(expected)).allSatisfy { abs($0 - $1) < 0.002 },
    "\(actual) is not \(expected)", sourceLocation: sourceLocation)
}

/// A row click chooses a pane, and the keyboard has to stay with that pane: a list that took it
/// spent the pane's keys on type-select whenever the core had nothing to publish. A click asks
/// the view under it this before anything else; a view that says yes and then refuses has
/// already cost the pane the keyboard.
@Test @MainActor func theAgentListNeverTakesTheKeyboard() throws {
  let sidebar = SidebarView(frame: NSRect(x: 0, y: 0, width: SidebarModel.width, height: 400))
  let table = try #require(tableView(in: sidebar))

  #expect(!table.acceptsFirstResponder)
}

@MainActor
private func tableView(in view: NSView) -> NSTableView? {
  if let table = view as? NSTableView { return table }
  return view.subviews.lazy.compactMap { tableView(in: $0) }.first
}

@Test("the agent list draws no selection of AppKit's behind a row's own card")
@MainActor func theListDrawsNoSystemSelection() {
  #expect(
    SidebarView(frame: .zero).selectionHighlightStyle == NSTableView.SelectionHighlightStyle.none)
}
