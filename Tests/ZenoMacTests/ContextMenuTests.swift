import AppKit
import Testing

@testable import ZenoMac

// The right-click menus on a pane, a tab, an agent row and a message group, and the request each
// item becomes.
//
// Recorded at the seam, like every other gesture: what these assert is the message the core
// would get, which is the one a chord and the CLI send. The thing worth pinning hardest is that
// every item names the pane or tab that was right-clicked. A menu item left to "the one with the
// keyboard" looks right in every demo, because the pane you right-click is usually the one you
// were typing in, and splits the wrong pane the first time it is not.

@MainActor private let laptopPane = PaneKey(daemon: "laptop", pane: "p1w3r07bsd")

@Suite("right-click menus", .ownsTheSeam)
@MainActor
struct ContextMenuTests {
  @Test("a pane's menu offers Ghostty's items and Zeno's own, in that order")
  func aPanesMenu() {
    _ = recorder()
    let menu = ContextMenus.pane(
      laptopPane, surface: nil, machines: ["laptop"], rename: { _ in })

    #expect(
      titles(menu) == [
        "Copy", "Paste", "-", "Split Right", "-",
        "Zoom Pane", "Move Pane to New Tab", "New Floating Pane", "Float Pane",
        "Float Pane in Window", "Rename Pane…",
        "Compact Agent", "Clear Context",
        "Restart Agent…", "Mark as Unread",
        "Hide Pane", "Quiet Pane", "-", "Copy Pane ID", "-", "Close Pane",
      ])
  }

  @Test("zoom menu choices carry the clicked pane and the window that opened the menu")
  func zoomChoicesArePinned() async {
    let core = recorder()
    let pane = ContextMenus.pane(
      laptopPane, surface: nil, machines: ["laptop"], window: "window-2",
      zoom: .init(canAdd: false, canRemove: true, canUnzoom: true), rename: { _ in })
    let covered = PaneKey(daemon: "devenv", pane: "covered")
    let row = ContextMenus.agentRow(
      covered, window: "window-2",
      zoom: .init(canAdd: true, canRemove: false, canUnzoom: true), rename: { _ in })

    #expect(item("Add to Zoom", in: pane)?.isEnabled == false)
    #expect(item("Remove from Zoom", in: row)?.isEnabled == false)
    choose("Add to Zoom", in: row)
    choose("Remove from Zoom", in: pane)
    choose("Unzoom Tab", in: row)
    await settled()

    let sent = core.sent(since: 0) {
      if case .runAction = $0.payload { true } else { false }
    }
    #expect(sent.map(\.window) == ["window-2", "window-2", "window-2"])
    #expect(
      sent.map(\.runAction.action) == [
        "core.add_pane_to_zoom", "core.remove_pane_from_zoom", "core.unzoom_tab",
      ])
    #expect(sent.map(\.runAction.pane) == [covered.pane, laptopPane.pane, covered.pane])
    #expect(sent.map(\.runAction.daemonID) == [covered.daemon, laptopPane.daemon, covered.daemon])
  }

  @Test("plugin actions follow all built-ins and run on the target from core")
  func pluginActions() async throws {
    let recorder = seam(
      RecordingDispatcher { request in
        guard case .readContextMenuActions(let read) = request.payload else { return nil }
        var run = Zeno_RunAction()
        run.action = "pulls.open"
        run.daemonID = "builder"
        run.tab = read.tabID
        var action = Zeno_ContextMenuAction()
        action.title = "Open pull request"
        action.run = run
        var answer = Zeno_ContextMenuActions()
        answer.items = [action]
        return .contextMenuActions(answer)
      })
    let menu = ContextMenus.tab("t1", firstPane: laptopPane, machines: [], rename: { _ in })
    let builtIns = titles(menu)
    ContextMenus.addPluginActions([], to: menu) { _ in }
    #expect(titles(menu) == builtIns)

    let actions = Core.contextMenuActions(.tab, tab: "t1")
    let read = try #require(
      recorder.requests.first {
        if case .readContextMenuActions = $0.payload { true } else { false }
      })
    #expect(read.readContextMenuActions.menu == .tab)
    #expect(read.readContextMenuActions.tabID == "t1")
    ContextMenus.addPluginActions(actions, to: menu) { action in
      Core.runPluginAction(action.id, daemonID: action.daemonID, pane: action.pane, tab: action.tab)
      { _ in }
    }
    #expect(titles(menu) == builtIns + ["-", "Open pull request"])
    choose("Open pull request", in: menu)
    await until("the plugin action to be sent") {
      recorder.requests.contains {
        if case .runAction = $0.payload { true } else { false }
      }
    }
    let request = try #require(
      recorder.requests.first {
        if case .runAction = $0.payload { true } else { false }
      })
    let ran = request.runAction
    #expect(ran.action == "pulls.open")
    #expect(ran.daemonID == "builder")
    #expect(ran.pane.isEmpty)
    #expect(ran.tab == "t1")
  }

  /// One item, named for the side of the pane nearest the click, so the menu stays short and
  /// still says where the new pane goes. One machine has nothing to choose between, and most
  /// windows never attach a second.
  @Test("one Split item names the clicked side, and lists the machines once a second attaches")
  func oneSplitForTheClickedSide() {
    _ = recorder()
    let splits = ["Split Right", "Split Down", "Split Left", "Split Up"]
    for (side, title) in zip([DropSide.right, .down, .left, .up], splits) {
      let one = ContextMenus.pane(
        laptopPane, surface: nil, machines: ["laptop"], splitSide: side, rename: { _ in })
      let two = ContextMenus.pane(
        laptopPane, surface: nil, machines: ["laptop", "devenv"], splitSide: side,
        rename: { _ in })

      #expect(titles(one).filter { $0.hasPrefix("Split") } == [title])
      #expect(item(title, in: one)?.submenu == nil)
      #expect(titles(two).filter { $0.hasPrefix("Split") } == [title])
      #expect(titles(item(title, in: two)?.submenu) == ["laptop", "devenv"])
    }
  }

  /// Every item acts on what was right-clicked and every chord on the pane with the keyboard,
  /// so a chord shown here would describe a different pane whenever those two differ.
  @Test("no item shows a chord, not even Copy and Paste")
  func noChords() {
    _ = recorder()
    let menu = ContextMenus.pane(
      laptopPane, surface: nil, machines: ["laptop", "devenv"], rename: { _ in })
    let row = ContextMenus.agentRow(laptopPane, rename: { _ in })
    let tab = ContextMenus.tab("t1", firstPane: laptopPane, machines: [], rename: { _ in })

    let onMachines = item("Split Right", in: menu)?.submenu?.items ?? []
    #expect(!onMachines.isEmpty)
    for item in [menu, row, tab].flatMap(\.items) + onMachines {
      #expect(item.keyEquivalent == "", "\(item.title) shows a chord")
    }
  }

  /// A menu bar pick and a right-click pick of the same action act on different panes, so the run
  /// log has to tell them apart, and say which pane or tab the right-click was on.
  @Test("a pick is logged as a right-click, naming what was right-clicked")
  func aPickIsLoggedWithItsSubject() {
    let recorder = recorder()
    let mark = recorder.requests.count

    choose(
      "Zoom Pane", in: ContextMenus.pane(laptopPane, surface: nil, machines: [], rename: { _ in }))
    choose("Close Tab", in: ContextMenus.tab("t1", firstPane: nil, machines: [], rename: { _ in }))

    let records = recorder.sent(since: mark) {
      if case .logRecord(let record) = $0.payload {
        record.event == BoundAction.event
      } else {
        false
      }
    }.map(\.logRecord.fields)
    #expect(records.count == 2)
    #expect(records.first?["action"] == "zoom")
    #expect(records.first?["source"] == "context_menu")
    #expect(records.first?["daemon"] == "laptop")
    #expect(records.first?["pane"] == "p1w3r07bsd")
    #expect(records.last?["action"] == "close_tab")
    #expect(records.last?["source"] == "context_menu")
    #expect(records.last?["tab"] == "t1")

    let used = recorder.sent(since: mark) {
      if case .actionUsed = $0.payload { true } else { false }
    }.map(\.actionUsed)
    #expect(used.map(\.action) == ["zoom", "close_tab"])
    #expect(used.map(\.source) == [.menu, .menu])
  }

  @Test("Copy is offered only over a selection")
  func copyNeedsASelection() {
    _ = recorder()
    let bare = surfaceView(RecordingSurface())
    let selected = surfaceView(RecordingSurface(selection: "hello"))

    #expect(
      item(
        "Copy",
        in: ContextMenus.pane(
          laptopPane, surface: bare, machines: [], rename: { _ in }))?.isEnabled
        == false)
    #expect(
      item(
        "Copy",
        in: ContextMenus.pane(
          laptopPane, surface: selected, machines: [], rename: { _ in }))?.isEnabled
        == true)
  }

  @Test("a split from the menu splits the pane that was right-clicked")
  func aSplitNamesItsPane() async {
    let recorder = recorder()
    let menu = ContextMenus.pane(
      laptopPane, surface: nil, machines: [], splitSide: .down, rename: { _ in })
    let mark = recorder.requests.count

    choose("Split Down", in: menu)
    await until("the right-clicked pane's split") {
      recorder.sent(since: mark) { if case .splitPane = $0.payload { true } else { false } }.count
        == 1
    }

    let sent = recorder.sent(since: mark) {
      if case .splitPane = $0.payload { true } else { false }
    }
    #expect(sent.count == 1)
    #expect(sent.first?.splitPane.daemonID == "laptop")
    #expect(sent.first?.splitPane.paneID == "p1w3r07bsd")
    #expect(sent.first?.splitPane.side == "down")
    #expect(sent.first?.splitPane.newPaneDaemonID == "")
    #expect(sent.first?.splitPane.takeFocus == true)
  }

  /// The card's own item: a pane made where you want it, on whichever machine, without the CLI.
  @Test("picking a machine under Split splits the pane onto that machine, on the clicked side")
  func aSplitOntoAnotherMachine() async {
    let recorder = recorder()
    let menu = ContextMenus.pane(
      laptopPane, surface: nil, machines: ["laptop", "devenv"], splitSide: .down,
      rename: { _ in })
    let mark = recorder.requests.count

    choose("devenv", in: item("Split Down", in: menu)?.submenu)
    await until("the split onto devenv") {
      recorder.sent(since: mark) { if case .splitPane = $0.payload { true } else { false } }.count
        == 1
    }

    let sent = recorder.sent(since: mark) {
      if case .splitPane = $0.payload { true } else { false }
    }
    #expect(sent.count == 1)
    #expect(sent.first?.splitPane.paneID == "p1w3r07bsd")
    #expect(sent.first?.splitPane.daemonID == "laptop")
    #expect(sent.first?.splitPane.newPaneDaemonID == "devenv")
    #expect(sent.first?.splitPane.side == "down")
  }

  /// A pane whose machine is not answering cannot be closed, so the one thing on offer is taking
  /// it out of its tab, which names the pane and its machine.
  @Test("a placeholder's menu removes its pane from its tab")
  func aPlaceholderRemovesItsPane() async {
    let recorder = recorder()
    let menu = ContextMenus.placeholder(.init(daemon: "devenv", paneID: "p1devenv00"))
    let mark = recorder.requests.count

    #expect(titles(menu) == ["Remove from Tab"])
    choose("Remove from Tab", in: menu)
    await until("the removal") {
      recorder.sent(since: mark) { if case .removeFromTab = $0.payload { true } else { false } }
        .count == 1
    }
    let sent = recorder.sent(since: mark) {
      if case .removeFromTab = $0.payload { true } else { false }
    }
    #expect(sent.first?.removeFromTab.daemonID == "devenv")
    #expect(sent.first?.removeFromTab.paneID == "p1devenv00")
  }

  @Test("zoom, move and close each name the pane that was right-clicked")
  func theRestNameTheirPane() async {
    let recorder = recorder()
    let menu = ContextMenus.pane(
      laptopPane, surface: nil, machines: [], rename: { _ in })
    let mark = recorder.requests.count

    choose("Zoom Pane", in: menu)
    choose("Move Pane to New Tab", in: menu)
    choose("Close Pane", in: menu)

    await settled()
    let sent = recorder.requests.dropFirst(mark)
    #expect(
      sent.contains { $0.zoomPane.paneID == "p1w3r07bsd" && $0.zoomPane.daemonID == "laptop" })
    #expect(
      sent.contains {
        $0.arrangePane.paneID == "p1w3r07bsd" && $0.arrangePane.daemonID == "laptop"
          && $0.arrangePane.newTab
      })
    #expect(
      sent.contains { $0.closePane.paneID == "p1w3r07bsd" && $0.closePane.daemonID == "laptop" })
  }

  @Test("with a close given, Close Pane hands the pane over and sends nothing itself")
  func closePaneIsHandedToTheWindow() {
    let recorder = recorder()
    var closed: [PaneKey] = []
    let menus = [
      ContextMenus.pane(
        laptopPane, surface: nil, machines: [], rename: { _ in }, close: { closed.append($0) }),
      ContextMenus.agentRow(
        laptopPane, rename: { _ in }, close: { closed.append($0) }),
      ContextMenus.hiddenRow(
        laptopPane, quiet: false, rename: { _ in }, close: { closed.append($0) }),
    ]
    let mark = recorder.requests.count

    for menu in menus { choose("Close Pane", in: menu) }

    #expect(closed == [laptopPane, laptopPane, laptopPane])
    #expect(
      recorder.sent(since: mark) { if case .closePane = $0.payload { true } else { false } }
        .isEmpty,
      "the window asks first, so the menu must not have closed anything itself")
  }

  @Test("with a close given, Close Tab hands the tab over and sends nothing itself")
  func closeTabIsHandedToTheWindow() {
    let recorder = recorder()
    var closed: [String] = []
    let menu = ContextMenus.tab(
      "t1w3r07bsd", firstPane: laptopPane, machines: [], rename: { _ in },
      close: { closed.append($0) })
    let mark = recorder.requests.count

    choose("Close Tab", in: menu)

    #expect(closed == ["t1w3r07bsd"])
    #expect(
      recorder.sent(since: mark) { if case .closeTab = $0.payload { true } else { false } }
        .isEmpty)
  }

  @Test("Hide Tab on a tab's menu hides that tab, not the one the keyboard is in")
  func hideTabNamesTheTab() async {
    let recorder = recorder()
    let menu = ContextMenus.tab("t1w3r07bsd", firstPane: laptopPane, machines: [], rename: { _ in })
    let mark = recorder.requests.count

    choose("Hide Tab", in: menu)

    await settled()
    let hidden = recorder.sent(since: mark) {
      if case .hideTab = $0.payload { true } else { false }
    }
    #expect(hidden.map(\.hideTab.tabID) == ["t1w3r07bsd"])
  }

  @Test("Copy Pane ID puts the id zeno takes on the clipboard")
  func copyPaneID() {
    _ = recorder()
    let board = scratchClipboard()
    defer { board.releaseGlobally() }
    let view = surfaceView(RecordingSurface())
    view.pasteboard = board

    choose(
      "Copy Pane ID",
      in: ContextMenus.pane(
        laptopPane, surface: view, machines: [], rename: { _ in }))

    #expect(board.string(forType: .string) == "p1w3r07bsd")
  }

  @Test("Rename Pane… asks about the pane that was right-clicked")
  func renameNamesItsPane() {
    _ = recorder()
    var renamed: [PaneKey] = []
    let menu = ContextMenus.agentRow(
      laptopPane, rename: { renamed.append($0) })

    choose("Rename Pane…", in: menu)

    #expect(renamed == [laptopPane])
  }

  /// Typing a compact line is the daemon's, and it can type none for a pane with no agent or an
  /// agent whose manifest gives none: a menu should not offer what it will refuse.
  @Test("Compact Agent is offered only where the pane's daemon says its agent compacts")
  func compactNeedsAnAgentThatCompacts() {
    _ = recorder()
    let menus: [(Bool) -> NSMenu] = [
      {
        ContextMenus.pane(laptopPane, surface: nil, machines: [], canCompact: $0, rename: { _ in })
      },
      { ContextMenus.agentRow(laptopPane, canCompact: $0, rename: { _ in }) },
    ]
    for menu in menus {
      #expect(item("Compact Agent", in: menu(false))?.isEnabled == false)
      #expect(item("Compact Agent", in: menu(true))?.isEnabled == true)
    }
  }

  /// Clearing is typed by the daemon too, from a line its manifest may not give.
  @Test("Clear Context is offered only where the pane's daemon says its agent clears")
  func clearNeedsAnAgentThatClears() {
    _ = recorder()
    let menus: [(Bool) -> NSMenu] = [
      { ContextMenus.pane(laptopPane, surface: nil, machines: [], canClear: $0, rename: { _ in }) },
      { ContextMenus.agentRow(laptopPane, canClear: $0, rename: { _ in }) },
    ]
    for menu in menus {
      #expect(item("Clear Context", in: menu(false))?.isEnabled == false)
      #expect(item("Clear Context", in: menu(true))?.isEnabled == true)
    }
  }

  @Test("Clear Context clears the pane that was right-clicked, with no prompt to follow")
  func clearNamesItsPane() async {
    let recorder = recorder()
    let menus = [
      ContextMenus.pane(laptopPane, surface: nil, machines: [], canClear: true, rename: { _ in }),
      ContextMenus.agentRow(laptopPane, canClear: true, rename: { _ in }),
    ]
    let mark = recorder.requests.count

    for menu in menus { choose("Clear Context", in: menu) }

    await settled()
    let sent = recorder.sent(since: mark) {
      if case .clearAgent_p = $0.payload { true } else { false }
    }.map(\.clearAgent_p)
    #expect(sent.count == 2)
    #expect(sent.allSatisfy { $0.daemonID == "laptop" && $0.paneID == "p1w3r07bsd" })
    #expect(sent.allSatisfy { $0.then.isEmpty })
  }

  @Test("both Mark as Unread items use the core's availability and the clicked pane")
  func markUnreadNamesItsPane() async {
    let recorder = recorder()
    let otherPane = PaneKey(daemon: "devenv", pane: "other")
    let paneMenu = { (can: Bool) in
      ContextMenus.pane(
        laptopPane, surface: nil, machines: [], canMarkUnread: can, rename: { _ in })
    }
    let rowMenu = { (can: Bool) in
      ContextMenus.agentRow(otherPane, canMarkUnread: can, rename: { _ in })
    }
    let mark = recorder.requests.count

    for menu in [paneMenu, rowMenu] {
      #expect(item("Mark as Unread", in: menu(false))?.isEnabled == false)
      #expect(item("Mark as Unread", in: menu(true))?.isEnabled == true)
      choose("Mark as Unread", in: menu(true))
    }

    await settled()
    let sent = recorder.sent(since: mark) {
      if case .runAction = $0.payload { true } else { false }
    }.map(\.runAction)
    #expect(sent.map(\.action) == ["core.mark_unread", "core.mark_unread"])
    #expect(sent.map(\.daemonID) == [laptopPane.daemon, otherPane.daemon])
    #expect(sent.map(\.pane) == [laptopPane.pane, otherPane.pane])
  }

  /// A restart ends the agent, so a pick asks the window, which asks the person, rather than
  /// sending anything; and it is offered only where there is a session to resume.
  @Test("Restart Agent asks the window about the pane that was right-clicked, and sends nothing")
  func restartAsksTheWindowFirst() {
    let recorder = recorder()
    var asked: [PaneKey] = []
    let menus: [(Bool) -> NSMenu] = [
      {
        ContextMenus.pane(
          laptopPane, surface: nil, machines: [], canRestart: $0, rename: { _ in },
          restart: { asked.append($0) })
      },
      {
        ContextMenus.agentRow(
          laptopPane, canRestart: $0, rename: { _ in },
          restart: { asked.append($0) })
      },
    ]
    let mark = recorder.requests.count
    for menu in menus {
      #expect(item("Restart Agent…", in: menu(false))?.isEnabled == false)
      #expect(item("Restart Agent…", in: menu(true))?.isEnabled == true)
      choose("Restart Agent…", in: menu(true))
    }
    #expect(asked == [laptopPane, laptopPane])
    let sent = recorder.sent(since: mark) {
      if case .restartAgent = $0.payload { true } else { false }
    }
    #expect(sent.isEmpty, "a menu pick restarted an agent without asking")
  }

  @Test("a pane whose type runs code offers to restart it, and each item names that pane")
  func aTypeThatRunsCodeCanBeRestarted() async {
    let core = recorder()
    let menus: [(Bool) -> NSMenu] = [
      {
        ContextMenus.pane(
          laptopPane, surface: nil, machines: [], typeRestarts: $0, rename: { _ in })
      },
      { ContextMenus.agentRow(laptopPane, typeRestarts: $0, rename: { _ in }) },
    ]
    for menu in menus {
      #expect(item("Restart Pane Type", in: menu(false)) == nil)
      #expect(item("Start Pane Type Over", in: menu(false)) == nil)
      choose("Restart Pane Type", in: menu(true))
      choose("Start Pane Type Over", in: menu(true))
    }
    await settled()

    let sent = core.sent(since: 0) {
      if case .runAction = $0.payload { true } else { false }
    }.map(\.runAction)
    let asked = ["core.restart_pane_type", "core.start_pane_type_over"]
    #expect(sent.map(\.action) == asked + asked)
    #expect(sent.allSatisfy { $0.daemonID == laptopPane.daemon && $0.pane == laptopPane.pane })
  }

  @Test("Compact Agent compacts the pane that was right-clicked, keeping nothing in particular")
  func compactNamesItsPane() async {
    let recorder = recorder()
    let menus = [
      ContextMenus.pane(laptopPane, surface: nil, machines: [], canCompact: true, rename: { _ in }),
      ContextMenus.agentRow(laptopPane, canCompact: true, rename: { _ in }),
    ]
    let mark = recorder.requests.count

    for menu in menus { choose("Compact Agent", in: menu) }

    await settled()
    let sent = recorder.sent(since: mark) {
      if case .compactPane = $0.payload { true } else { false }
    }.map(\.compactPane)
    #expect(sent.count == 2)
    #expect(sent.allSatisfy { $0.daemonID == "laptop" && $0.paneID == "p1w3r07bsd" })
    #expect(sent.allSatisfy { $0.focus.isEmpty })
  }

  @Test("an agent row offers Close Pane, whichever tab its pane is in")
  func anAgentRowsMenu() {
    _ = recorder()
    let menu = ContextMenus.agentRow(laptopPane, rename: { _ in })

    #expect(
      titles(menu) == [
        "Mark as Unread", "-",
        "Rename Pane…", "Compact Agent", "Clear Context", "Restart Agent…", "Move Pane to New Tab",
        "Hide Pane", "New Floating Pane", "Float Pane", "Float Pane in Window",
        "Quiet Pane", "-", "Copy Pane ID", "-", "Close Pane",
      ])
    #expect(item("Close Pane", in: menu)?.isEnabled == true)
  }

  /// Hiding and quieting act on the pane that was right-clicked. Quiet goes as a toggle, which is
  /// what a menu item means, and is checked while the pane is quiet.
  @Test("Hide Pane and Quiet Pane act on the pane that was right-clicked")
  func hidingAndQuietingNameTheirPane() async {
    let recorder = recorder()
    let menus = [
      ContextMenus.pane(laptopPane, surface: nil, machines: [], quiet: true, rename: { _ in }),
      ContextMenus.agentRow(laptopPane, quiet: true, rename: { _ in }),
    ]
    let mark = recorder.requests.count

    for menu in menus {
      #expect(item("Quiet Pane", in: menu)?.state == .on)
      choose("Hide Pane", in: menu)
      choose("Quiet Pane", in: menu)
    }

    await settled()
    let hidden = recorder.sent(since: mark) {
      if case .hidePane = $0.payload { true } else { false }
    }.map(\.hidePane)
    let quieted = recorder.sent(since: mark) {
      if case .quietPane = $0.payload { true } else { false }
    }.map(\.quietPane)
    #expect(hidden.count == 2 && quieted.count == 2)
    #expect(hidden.allSatisfy { $0.daemonID == "laptop" && $0.paneID == "p1w3r07bsd" })
    #expect(quieted.allSatisfy { $0.paneID == "p1w3r07bsd" && !$0.hasQuiet })
    let loud = ContextMenus.agentRow(laptopPane, rename: { _ in })
    #expect(item("Quiet Pane", in: loud)?.state == .off)
  }

  /// A hidden pane's row brings it back, with the keyboard on it, and closes it though nothing
  /// shows it: it was put away on purpose and is being looked at in the list.
  @Test("a hidden pane's row shows it, and offers Close Pane")
  func aHiddenRowsMenu() async {
    let recorder = recorder()
    let menu = ContextMenus.hiddenRow(laptopPane, quiet: false, rename: { _ in })
    let mark = recorder.requests.count

    #expect(
      titles(menu) == [
        "Show Pane", "Quiet Pane", "Rename Pane…", "-", "Copy Pane ID", "-", "Close Pane",
      ])
    #expect(item("Close Pane", in: menu)?.isEnabled == true)
    choose("Show Pane", in: menu)

    await settled()
    let shown = recorder.sent(since: mark) {
      if case .showPane = $0.payload { true } else { false }
    }.map(\.showPane)
    #expect(shown.map(\.paneID) == ["p1w3r07bsd"])
    // The keyboard follows in a request of its own, once the pane is back.
    #expect(shown.allSatisfy { $0.daemonID == "laptop" && !$0.takeFocus })
    let focused = recorder.sent(since: mark) {
      if case .focusPane = $0.payload { true } else { false }
    }.map(\.focusPane.paneID)
    #expect(focused == ["p1w3r07bsd"])
  }

  /// A parent's row brings its helpers forward together and puts them away together, each item
  /// live only when there is something for it to move; a pane with no helpers offers neither.
  @Test("a parent's row offers Show Helpers and Hide Helpers, and each names the parent")
  func aParentsRowShowsAndHidesItsHelpers() async {
    let recorder = recorder()
    let helpers = ContextMenuModel.Helpers(canShow: true, canHide: false)
    let menu = ContextMenus.agentRow(laptopPane, helpers: helpers, rename: { _ in })
    let mark = recorder.requests.count

    #expect(
      titles(menu) == [
        "Mark as Unread", "-",
        "Rename Pane…", "Compact Agent", "Clear Context", "Restart Agent…", "Move Pane to New Tab",
        "Hide Pane", "New Floating Pane", "Float Pane", "Float Pane in Window",
        "Show Helpers", "Hide Helpers", "Quiet Pane", "-", "Copy Pane ID", "-", "Close Pane",
      ])
    #expect(item("Hide Helpers", in: menu)?.isEnabled == false)
    choose("Show Helpers", in: menu)
    let line = ContextMenus.helpersRow(
      laptopPane, helpers: ContextMenuModel.Helpers(canShow: false, canHide: true))
    #expect(titles(line) == ["Show Helpers", "Hide Helpers"])
    choose("Hide Helpers", in: line)

    await settled()
    let shown = recorder.sent(since: mark) {
      if case .showHelpers = $0.payload { true } else { false }
    }.map(\.showHelpers)
    let hidden = recorder.sent(since: mark) {
      if case .hideHelpers = $0.payload { true } else { false }
    }.map(\.hideHelpers)
    // One request: the core takes the keyboard to the first helper it brings back.
    #expect(shown.map(\.paneID) == ["p1w3r07bsd"])
    #expect(shown.map(\.takeFocus) == [true])
    #expect(hidden.map(\.paneID) == ["p1w3r07bsd"] && hidden.allSatisfy { $0.daemonID == "laptop" })
    let plain = ContextMenus.agentRow(laptopPane, rename: { _ in })
    #expect(item("Show Helpers", in: plain) == nil)
  }

  /// A pick the core refuses is shown to whoever picked it, with the core's reason: a menu that
  /// closed and changed nothing would leave that reason only on stderr.
  @Test("a refused pick hands the window the core's reason")
  func aRefusedPickIsShown() async {
    _ = seam(
      RecordingDispatcher { request in
        guard case .hidePane = request.payload else { return nil }
        var failure = Zeno_Failure()
        failure.reason = "this daemon is too old to hide a pane"
        return .failure(failure)
      })
    var told: [String] = []
    let menu = ContextMenus.agentRow(
      laptopPane, rename: { _ in }, refused: { told.append("\($0): \($1)") })

    choose("Quiet Pane", in: menu)
    await settled()
    #expect(told.isEmpty, "a pick the core took was reported as refused")
    choose("Hide Pane", in: menu)
    await settled()
    #expect(told == ["The pane was not hidden: this daemon is too old to hide a pane"])
  }

  /// A new tab refused because the directory it would start in is gone was once eight presses of
  /// cmd+T that did nothing (kan a_2jzGT81IV). Making, moving and ending things say why.
  @Test("a refused split or new tab hands the window the core's reason, and a taken one does not")
  func aRefusedSplitOrNewTabIsShown() async {
    _ = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .splitPane, .createTab:
          var failure = Zeno_Failure()
          failure.reason = "could not start /bin/zsh in /gone"
          return .failure(failure)
        default: return nil
        }
      })
    var told: [String] = []
    let refused: ContextMenus.Refused = { told.append("\($0): \($1)") }

    choose(
      "Split Right",
      in: ContextMenus.pane(
        laptopPane, surface: nil, machines: ["laptop"], rename: { _ in }, refused: refused))
    choose(
      "Close Tab",
      in: ContextMenus.tab(
        "t1", firstPane: laptopPane, machines: [], rename: { _ in }, refused: refused))
    choose(
      "New Tab",
      in: ContextMenus.tab(
        "t1", firstPane: laptopPane, machines: [], rename: { _ in }, refused: refused))
    await until("both creation refusals") { told.count == 2 }
    #expect(
      told == [
        "The pane was not split: could not start /bin/zsh in /gone",
        "No tab was made: could not start /bin/zsh in /gone",
      ])
  }

  /// What the window's menu items and drops act on: the refusal for the ones that make, move or
  /// end something, and whether it was taken for the ones that only step or adjust.
  @Test("an action says whether the core refused it")
  func anActionSaysWhetherItWasRefused() async {
    _ = seam(
      RecordingDispatcher { request in
        guard case .arrangePane = request.payload else { return nil }
        var failure = Zeno_Failure()
        failure.reason = "that pane closed"
        return .failure(failure)
      })
    let arranged: String? = await withCheckedContinuation { done in
      Core.arrange(pane: laptopPane, onto: laptopPane) { done.resume(returning: $0) }
    }
    #expect(arranged == "that pane closed")
    let created: String? = await withCheckedContinuation { done in
      Core.createTab { done.resume(returning: $0) }
    }
    #expect(created == nil)
    let zoomed: Bool = await withCheckedContinuation { done in
      Core.zoom(daemonID: laptopPane.daemon, paneID: laptopPane.pane) { done.resume(returning: $0) }
    }
    #expect(zoomed)
  }

  /// A tab rename is asked for from a sheet, which closes before the answer comes: the window
  /// shows the core's reason only if the rename hands it back.
  @Test("a refused tab rename hands back the core's reason")
  func aRefusedTabRenameSaysWhy() async {
    _ = seam(
      RecordingDispatcher { request in
        guard case .renameTab = request.payload, request.renameTab.name == "release" else {
          return nil
        }
        var failure = Zeno_Failure()
        failure.reason = "the machine holding this tab is gone"
        return .failure(failure)
      })

    let renamed: String? = await withCheckedContinuation { done in
      Core.renameTab(name: "notes", tabID: "t1w3r07bsd") { done.resume(returning: $0) }
    }
    #expect(renamed == nil)
    let refused: String? = await withCheckedContinuation { done in
      Core.renameTab(name: "release", tabID: "t1w3r07bsd") { done.resume(returning: $0) }
    }
    #expect(refused == "the machine holding this tab is gone")
  }

  @Test("tab, pane and hidden pane menus show the current color beside Rename")
  func colorSubmenus() throws {
    _ = recorder()
    let palette = colorPalette()
    let red = try #require(palette.personalHue("red"))
    let tab = ContextMenus.tab(
      "t1", firstPane: nil, machines: [], color: colorMenu("", palette: palette), rename: { _ in })
    let row = ContextMenus.agentRow(
      laptopPane, color: colorMenu("red", palette: palette), rename: { _ in })
    let hidden = ContextMenus.hiddenRow(
      laptopPane, quiet: false, color: colorMenu(red.hex, palette: palette), rename: { _ in })

    for (menu, rename, checked) in [
      (tab, "Rename Tab…", "None"), (row, "Rename Pane…", "Red"),
      (hidden, "Rename Pane…", "Custom Color…"),
    ] {
      let index = try #require(titles(menu).firstIndex(of: rename))
      #expect(menu.items.dropFirst(index + 1).first?.title == "Color")
      let colors = try #require(item("Color", in: menu)?.submenu)
      #expect(
        titles(colors) == [
          "None", "-", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "-", "Custom Color…",
        ])
      #expect(colors.items.filter { $0.state == .on }.map(\.title) == [checked])
      #expect(
        colors.items.filter { $0.image != nil }.map(\.title)
          == ["Red", "Green", "Yellow", "Blue", "Magenta", "Cyan"]
          + (checked == "Custom Color…" ? [checked] : []))
    }

    guard case .submenu(_, let entries) = ContextMenuModel.color(red.hex, palette: palette) else {
      Issue.record("expected a Color submenu")
      return
    }
    #expect(entries.contains(.toggle(.setColor("red"), on: false, swatch: red)))
    #expect(entries.contains(.toggle(.pickCustomColor, on: true, swatch: red)))
  }

  @Test("color picks name their tab or pane and report a refusal to the source window")
  func colorRequests() async {
    let recorder = seam(
      RecordingDispatcher { request in
        guard case .setPaneColor = request.payload else { return nil }
        var failure = Zeno_Failure()
        failure.reason = "that pane closed"
        return .failure(failure)
      })
    var refusals: [[String]] = []
    let colors = colorMenu("blue", palette: colorPalette())
    let tab = ContextMenus.tab(
      "t1", firstPane: laptopPane, machines: [], window: "window-2", color: colors,
      rename: { _ in })
    let hidden = ContextMenus.hiddenRow(
      laptopPane, quiet: false, window: "window-3", color: colors, rename: { _ in },
      refused: { refusals.append([$0, $1]) })

    Core.speaking(for: "window-1") {
      choose("Cyan", in: item("Color", in: tab)?.submenu)
      choose("None", in: item("Color", in: hidden)?.submenu)
    }

    await settled()
    let sent = colorRequests(from: recorder)
    #expect(sent.map(\.window) == ["window-2", "window-3"])
    #expect(sent.first?.setTabColor.tabID == "t1")
    #expect(sent.first?.setTabColor.daemonID == "")
    #expect(sent.first?.setTabColor.color == "cyan")
    #expect(sent.last?.setPaneColor.paneID == laptopPane.pane)
    #expect(sent.last?.setPaneColor.daemonID == laptopPane.daemon)
    #expect(sent.last?.setPaneColor.color == "")
    #expect(refusals == [[PaneRefusal.color, "that pane closed"]])
  }

  @Test("the custom picker sends exactly once on Apply and keeps the menu's subject")
  func customColorDraft() async throws {
    let recorder = recorder()
    _ = NSApplication.shared
    let tabHost = NSWindow(
      contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: true)
    let paneHost = NSWindow(
      contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: true)
    let picker = CustomColorPanel(present: { _ in })
    let palette = colorPalette()
    let tab = ContextMenus.tab(
      "t1", firstPane: nil, machines: [], window: "window-2",
      color: ContextMenus.ColorMenu(current: "red", palette: palette) { initial, save in
        picker.open(for: tabHost, title: "Tab Color", color: initial, save: save)
      }, rename: { _ in })
    let row = ContextMenus.agentRow(
      laptopPane, window: "window-3",
      color: ContextMenus.ColorMenu(current: "", palette: palette) { initial, save in
        picker.open(for: paneHost, title: "Pane Color", color: initial, save: save)
      }, rename: { _ in })
    let tabColors = item("Color", in: tab)?.submenu
    let paneColors = item("Color", in: row)?.submenu
    let panel = NSColorPanel.shared
    defer {
      picker.sourceClosed(tabHost)
      picker.sourceClosed(paneHost)
    }

    choose("Custom Color…", in: tabColors)
    #expect(CustomColorPanel.hex(panel.color) == palette.personalHue("red")?.hex)
    let buttons = try #require((panel.accessoryView as? NSStackView)?.arrangedSubviews)
      .compactMap { $0 as? NSButton }
    let apply = try #require(buttons.first { $0.title == "Apply" })
    let cancel = try #require(buttons.first { $0.title == "Cancel" })
    let custom = NSColor(srgbRed: 0.5, green: 1, blue: 0, alpha: 1)
    panel.color = custom
    #expect(colorRequests(from: recorder).isEmpty)
    cancel.performClick(nil)
    apply.performClick(nil)

    choose("Custom Color…", in: tabColors)
    panel.close()
    apply.performClick(nil)

    choose("Custom Color…", in: tabColors)
    picker.sourceClosed(tabHost)
    apply.performClick(nil)
    await settled()
    #expect(colorRequests(from: recorder).isEmpty)

    choose("Custom Color…", in: tabColors)
    choose("Custom Color…", in: paneColors)
    #expect(CustomColorPanel.hex(panel.color) == palette.list.accent.hex)
    picker.sourceClosed(tabHost)
    panel.color = custom
    Core.speaking(for: "window-1") { apply.performClick(nil) }
    apply.performClick(nil)
    await settled()
    let sent = colorRequests(from: recorder)
    #expect(sent.count == 1)
    #expect(sent.first?.window == "window-3")
    #expect(sent.first?.setPaneColor.daemonID == laptopPane.daemon)
    #expect(sent.first?.setPaneColor.paneID == laptopPane.pane)
    #expect(sent.first?.setPaneColor.color == "#80ff00")
  }

  @Test("custom colors round sRGB channels to bytes")
  func customColorHex() {
    let color = NSColor(srgbRed: 0.499 / 255, green: 0.501 / 255, blue: 254.501 / 255, alpha: 1)
    #expect(CustomColorPanel.hex(color) == "#0001ff")
    let pattern = NSColor(patternImage: NSImage(size: NSSize(width: 1, height: 1)))
    #expect(CustomColorPanel.hex(pattern) == nil)
  }

  private func colorPalette() -> ChromePalette {
    ChromePalette.make(terminal: PaneAppearance.defaultTerminal, agents: [:])
  }

  private func colorMenu(_ current: String, palette: ChromePalette) -> ContextMenus.ColorMenu {
    ContextMenus.ColorMenu(current: current, palette: palette) { _, _ in }
  }

  private func colorRequests(from recorder: RecordingDispatcher) -> [Zeno_Request] {
    recorder.requests.filter {
      switch $0.payload {
      case .setTabColor, .setPaneColor: true
      default: false
      }
    }
  }

  /// Leaving is what takes a group off the list for the human; deleting it ends it for everyone,
  /// so the menu hands that to the window to ask first rather than sending it.
  @Test("a group row leaves the group it names, and asks before deleting it")
  func aGroupRowsMenu() async {
    let recorder = recorder()
    var deletes = 0
    let menu = ContextMenus.groupRow(
      daemon: "laptop", group: "review@devenv",
      refused: { Issue.record("Leave failed: \($0)") },
      delete: { deletes += 1 })
    let mark = recorder.requests.count

    #expect(titles(menu) == ["Leave Group", "-", "Delete Group…"])
    #expect(menu.items.allSatisfy { $0.keyEquivalent.isEmpty })
    choose("Leave Group", in: menu)
    choose("Delete Group…", in: menu)
    await until("the leave request") {
      recorder.sent(since: mark) { if case .leaveGroup = $0.payload { true } else { false } }.count
        == 1
    }

    let left = recorder.sent(since: mark) {
      if case .leaveGroup = $0.payload { true } else { false }
    }.map(\.leaveGroup)
    #expect(left.map(\.daemonID) == ["laptop"])
    #expect(left.map(\.group) == ["review@devenv"])
    let deleted = recorder.sent(since: mark) {
      if case .deleteGroup = $0.payload { true } else { false }
    }
    #expect(deleted.isEmpty, "a delete went out before anybody was asked")
    #expect(deletes == 1)
  }

  @Test("a tab's menu names the tab, and grows a new tab from that tab's pane")
  func aTabsMenu() async {
    let recorder = recorder()
    let board = scratchClipboard()
    defer { board.releaseGlobally() }
    let menu = ContextMenus.tab(
      "t1w3r07bsd", firstPane: laptopPane, machines: ["laptop", "devenv"],
      pasteboard: board, rename: { _ in })
    let mark = recorder.requests.count

    #expect(
      titles(menu) == [
        "New Tab", "New Tab on Machine", "-", "Rename Tab…", "Move Tab to Window", "Hide Tab",
        "-", "Copy Tab ID", "-", "Close Tab",
      ])
    choose("New Tab", in: menu)
    choose("devenv", in: item("New Tab on Machine", in: menu)?.submenu)
    choose("Close Tab", in: menu)
    choose("Copy Tab ID", in: menu)
    await until("both tab creation requests and the close") {
      recorder.sent(since: mark) { if case .createTab = $0.payload { true } else { false } }.count
        == 2
        && !recorder.sent(since: mark) { if case .closeTab = $0.payload { true } else { false } }
          .isEmpty
    }

    let sent = recorder.requests.dropFirst(mark)
    let created = sent.filter { if case .createTab = $0.payload { true } else { false } }
    #expect(created.map(\.createTab.paneID) == ["p1w3r07bsd", ""])
    #expect(created.map(\.createTab.daemonID) == ["laptop", "devenv"])
    #expect(sent.contains { $0.closeTab.tabID == "t1w3r07bsd" })
    #expect(board.string(forType: .string) == "t1w3r07bsd")
  }

  // --- the pane's surface ----------------------------------------------------------------

  @Test(
    "a right-click libghostty leaves to the host opens the pane's menu and asks for the keyboard")
  func aRightClickOpensTheMenu() {
    _ = recorder()
    let view = surfaceView(RecordingSurface())
    let menu = NSMenu()
    var clicks = 0
    view.onMenu = { menu }
    view.onClick = { clicks += 1 }

    #expect(view.menu(for: mouse(.rightMouseDown)) === menu)
    #expect(clicks == 1)
  }

  /// A program that asked for the mouse gets the click, as it would in Ghostty. AppKit asks for
  /// a menu only from `super.rightMouseDown`, so the surface consuming the press is the whole of
  /// the rule.
  @Test("a right-click the program asked for opens no menu")
  func aReportedRightClickIsTheProgramsAlone() {
    _ = recorder()
    let recording = RecordingSurface()
    recording.consumesButtons = true
    let view = surfaceView(recording)
    var asked = false
    view.onMenu = {
      asked = true
      return NSMenu()
    }

    view.rightMouseDown(with: mouse(.rightMouseDown))

    #expect(!asked)
    #expect(recording.buttons.map(\.number) == [1])
  }

  @Test("a ctrl-click opens the menu unless the program has the mouse")
  func aCtrlClick() {
    _ = recorder()
    let recording = RecordingSurface()
    let view = surfaceView(recording)
    view.onMenu = { NSMenu() }

    #expect(view.menu(for: mouse(.leftMouseDown, [.control])) != nil)
    #expect(view.menu(for: mouse(.leftMouseDown)) == nil)
    recording.mouseCaptured = true
    #expect(view.menu(for: mouse(.leftMouseDown, [.control])) == nil)
  }
}

private func titles(_ menu: NSMenu?) -> [String] {
  menu?.items.map { $0.isSeparatorItem ? "-" : $0.title } ?? []
}

private func item(_ title: String, in menu: NSMenu?) -> NSMenuItem? {
  menu?.items.first { $0.title == title }
}

@MainActor
private func choose(_ title: String, in menu: NSMenu?) {
  guard let menu, let index = menu.items.firstIndex(where: { $0.title == title }) else {
    Issue.record("no item called \(title) in \(titles(menu))")
    return
  }
  // A menu dispatches through `NSApp`, and without one the target is never reached.
  _ = NSApplication.shared
  menu.performActionForItem(at: index)
}

@MainActor
private func surfaceView(_ surface: RecordingSurface) -> SurfaceView {
  let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
  view.attach(surface, typeable: true)
  return view
}

private func scratchClipboard() -> NSPasteboard {
  let board = NSPasteboard(name: NSPasteboard.Name("zeno.tests.menu.\(UUID())"))
  board.clearContents()
  return board
}

private func mouse(_ type: NSEvent.EventType, _ flags: NSEvent.ModifierFlags = []) -> NSEvent {
  NSEvent.mouseEvent(
    with: type, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0,
    context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
}
