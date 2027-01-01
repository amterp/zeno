import AppKit
import Testing

@testable import ZenoMac

// Several windows in one process (mip/0006-one-process.md): which window a request names, and
// which window an event reaches. The windows here are stand-ins, since a real one needs a
// renderer; what is under test is the routing by name, which is the shell's alone.

@Suite("several windows in one process", .ownsTheSeam)
@MainActor
struct WindowsTests {
  @Test("a canvas reset reaches every registered window")
  func aCanvasResetReachesRegisteredWindows() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let first = StandIn("window-1")
    let second = StandIn("window-2")
    Windows.register(first)
    Windows.register(second)

    var changed = Zeno_CanvasChanged()
    changed.daemonID = "remote"
    changed.paneID = "p7"
    changed.revision = 2
    changed.reset = true
    var event = Zeno_Event()
    event.canvasChanged = changed
    Core.deliver(event)

    let pane = PaneKey(daemon: "remote", pane: "p7")
    for window in [first, second] {
      #expect(window.canvasChanges.count == 1)
      #expect(window.canvasChanges.first?.pane == pane)
      #expect(window.canvasChanges.first?.revision == 2)
      #expect(window.canvasChanges.first?.reset == true)
    }
  }

  @Test("groups keep both partner and member panes on other daemons")
  func groupsKeepTheirMemberPanes() {
    Windows.forgetAll()
    defer {
      var cleared = Zeno_Event()
      cleared.groupsChanged = Zeno_GroupsChanged()
      Core.deliver(cleared)
      Windows.forgetAll()
    }
    var pane = Zeno_MessageGroupPane()
    pane.daemonID = "far"
    pane.paneID = "p2"
    var group = Zeno_MessageGroup()
    group.daemonID = "home"
    group.group = "g"
    group.partnerPane = pane
    group.memberPanes = [pane]
    let local = Zeno_MessageGroupPane.with {
      $0.daemonID = "home"
      $0.paneID = "p1"
    }
    let review = Zeno_MessageGroup.with {
      $0.daemonID = "home"
      $0.group = "review"
      $0.memberPanes = [local, pane]
    }
    var groups = Zeno_GroupsChanged()
    groups.groups = [group, review]
    var event = Zeno_Event()
    event.groupsChanged = groups
    Core.deliver(event)
    let remote = PaneKey(daemon: "far", pane: "p2")
    #expect(Core.messageGroups.map(\.partnerPane) == [remote, nil])
    #expect(
      Core.messageGroups.map(\.memberPanes) == [
        [remote],
        [
          PaneKey(daemon: "home", pane: "p1"), remote,
        ],
      ])
  }

  @Test("a request names the window in front, or the window it was sent for")
  func aRequestNamesItsWindow() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let recorder = recorder()
    let first = StandIn("window-1")
    let second = StandIn("window-2")
    Windows.register(first)
    Windows.register(second)
    Windows.cameToTheFront(first)
    let mark = recorder.requests.count

    Core.toggleSidebar()
    Core.speaking(for: "window-2") { Core.toggleSidebar() }
    Core.info("windows.test", [:])

    let toggled = recorder.sent(since: mark) {
      if case .toggleSidebar = $0.payload { true } else { false }
    }
    #expect(toggled.map(\.window) == ["window-1", "window-2"])
    let logged = recorder.sent(since: mark) {
      if case .logRecord = $0.payload { true } else { false }
    }
    #expect(logged.allSatisfy { $0.window.isEmpty }, "a log line was sent as one window's")
  }

  /// The two senders that coalesce a drag go round `Core.send`, and still name their window.
  @Test("a frame reported from a window behind names that window")
  func aFrameNamesItsWindow() async {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let recorder = recorder()
    Windows.register(StandIn("window-1"))
    Windows.cameToTheFront(StandIn("window-1"))
    let frames = WindowFrameSender(dispatcher: recorder)
    var answered = false
    frames.onAnswered = { answered = true }
    let mark = recorder.requests.count

    Core.speaking(for: "window-2") {
      frames.send(
        Displays.frameReport(
          rect: NSRect(x: 0, y: 0, width: 10, height: 10), fullScreen: false, placed: nil))
    }
    await until("the frame to be answered") { answered }

    let sent = recorder.sent(since: mark) {
      if case .setWindowFrame = $0.payload { true } else { false }
    }
    #expect(sent.map(\.window) == ["window-2"])
  }

  @Test("a view reaches the window it names, and an untagged event reaches every window")
  func eventsFindTheirWindow() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let first = StandIn("window-1")
    let second = StandIn("window-2")
    Windows.register(first)
    Windows.register(second)

    var view = Zeno_Event()
    view.viewChanged = Zeno_ViewChanged()
    view.window = "window-2"
    Core.deliver(view)
    var asking = Zeno_Event()
    asking.askingListChanged = Zeno_AskingListChanged()
    asking.window = "window-2"
    Core.deliver(asking)
    var problems = Zeno_Event()
    problems.problemsChanged = Zeno_ProblemsChanged()
    Core.deliver(problems)

    #expect(first.applied == ["problems"])
    #expect(second.applied == ["view", "asking", "problems"])
  }

  @Test("a conversation's events reach the window they name")
  func conversationEventsReachTheirWindow() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let first = StandIn("window-1")
    let second = StandIn("window-2")
    Windows.register(first)
    Windows.register(second)

    for payload: Zeno_Event.OneOf_Payload in [
      .conversationChanged(Zeno_ConversationChanged()),
      .conversationMembersChanged(Zeno_ConversationMembersChanged()),
      .messageBoxChanged(Zeno_MessageBoxChanged()),
    ] {
      var event = Zeno_Event()
      event.payload = payload
      event.window = "window-2"
      Core.deliver(event)
    }

    #expect(first.applied.isEmpty)
    #expect(second.applied == ["conversation", "members", "message box"])
  }

  @Test("a view for a window this process does not have reaches no window")
  func aViewForNoWindowIsDropped() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let only = StandIn("window-1")
    Windows.register(only)

    var view = Zeno_Event()
    view.viewChanged = Zeno_ViewChanged()
    view.window = "window-9"
    Core.deliver(view)

    #expect(only.applied.isEmpty, "another window's view was drawn in this one")
  }

  /// Going to an agent in another window - a notification's click, `zeno tab focus` - brings
  /// that window forward and leaves the one in front where it is.
  @Test("a raise reaches the window it names and no other")
  func aRaiseReachesItsWindow() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    // The raise activates the app as well, which needs one.
    _ = NSApplication.shared
    let first = StandIn("window-1")
    let second = StandIn("window-2")
    Windows.register(first)
    Windows.register(second)

    var raise = Zeno_Event()
    raise.raiseWindow = Zeno_RaiseWindow()
    raise.window = "window-2"
    Core.deliver(raise)

    #expect(first.applied.isEmpty, "the window in front was raised instead")
    #expect(second.applied == ["raise"])
  }

  /// `zeno window close` closes the window it names, and leaves the one in front open.
  @Test("a close reaches the window it names and no other")
  func aCloseReachesItsWindow() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    _ = recorder()
    let first = StandIn("window-1")
    let second = StandIn("window-2")
    Windows.register(first)
    Windows.register(second)

    var shut = Zeno_Event()
    shut.shutWindow = Zeno_ShutWindow()
    shut.window = "window-2"
    Core.deliver(shut)

    #expect(first.applied.isEmpty, "the window in front was closed instead")
    #expect(second.applied == ["close"])
  }

  /// A close that did not happen is said, so the core stops counting the window as closing: one
  /// still open after its close (a sheet up in it), and one this shell has not got. A window
  /// that closed says nothing more.
  @Test("a close that did not happen is reported")
  func aCloseThatDidNotHappenIsReported() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let recorder = recorder()
    let kept = StandIn("window-1")
    let closing = StandIn("window-2", closes: true)
    Windows.register(kept)
    Windows.register(closing)

    for name in ["window-1", "window-2", "window-9"] {
      var shut = Zeno_Event()
      shut.shutWindow = Zeno_ShutWindow()
      shut.window = name
      Core.deliver(shut)
    }

    let still = recorder.sent(since: 0) {
      if case .stillOpen = $0.payload { true } else { false }
    }
    #expect(still.map(\.window) == ["window-1", "window-9"])
    #expect(closing.applied == ["close"])
  }

  @Test("a workspace reopen marks only the focus reports it causes")
  func aWorkspaceReopenMarksItsFocusReports() {
    let before = Core.openWindowAsked
    defer { Core.openWindowAsked = before }
    let recorder = recorder()
    Core.openWindowAsked = { _ in Core.windowFocused(true) }

    var event = Zeno_Event()
    event.reopenWindow.name = "window-2"
    event.reopenWindow.byWorkspace = true
    Core.deliver(event)
    Core.windowFocused(true)

    let reports = recorder.sent(since: 0) {
      if case .windowFocus = $0.payload { true } else { false }
    }
    #expect(reports.map { $0.windowFocus.byWorkspace } == [true, false])
  }

  @Test("a window the core asked to open or raise stays put once a click outdates the ask")
  func aClickOutdatesARaiseOrReopen() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let before = Core.openWindowAsked
    defer { Core.openWindowAsked = before }
    var asked: [Core.WindowAsked] = []
    Core.openWindowAsked = { asked.append($0) }
    let behind = StandIn("window-2")
    Windows.register(behind)
    // The core counted 7 when it checked; the click that came after makes it 8.
    let recorder = seam(
      RecordingDispatcher { request in
        guard case .readKeyboardMoves = request.payload else { return nil }
        var moves = Zeno_KeyboardMoves()
        moves.byHand = 8
        return .keyboardMoves(moves)
      })

    var raise = Zeno_Event()
    raise.window = "window-2"
    raise.raiseWindow.keyboardUnlessMovedSince = 7
    Core.deliver(raise)
    var outdated = Zeno_Event()
    outdated.reopenWindow.name = "window-8"
    outdated.reopenWindow.show = "p1w3r07bsd"
    outdated.reopenWindow.keyboardUnlessMovedSince = 7
    Core.deliver(outdated)

    #expect(!behind.applied.contains("raise"))
    #expect(asked.isEmpty)
    let dropped = recorder.requests.compactMap {
      if case .notReopened(let not) = $0.payload { not } else { nil }
    }
    #expect(
      dropped.map(\.name) == ["window-8"],
      "the core was not told, so it would not ask again for 10s")
    #expect(dropped.map(\.keyboardUnlessMovedSince) == [7], "it withdrew some other ask")

    var current = Zeno_Event()
    current.reopenWindow.name = "window-8"
    current.reopenWindow.keyboardUnlessMovedSince = 8
    Core.deliver(current)
    #expect(asked.map(\.name) == ["window-8"])
  }

  /// A second launch and the Dock's reopen ask for any window, which the app answers by bringing
  /// one forward rather than opening one; what reaches the app says so.
  @Test("a request for any window says so to the app")
  func anyWindowReachesTheApp() {
    let before = Core.openWindowAsked
    defer { Core.openWindowAsked = before }
    var asked: [Core.WindowAsked] = []
    Core.openWindowAsked = { asked.append($0) }

    var reopen = Zeno_Event()
    reopen.reopenWindow.any = true
    Core.deliver(reopen)
    var showing = Zeno_Event()
    showing.reopenWindow.any = true
    showing.reopenWindow.show = "p1w3r07bsd"
    Core.deliver(showing)
    var named = Zeno_Event()
    named.reopenWindow.name = "window-3"
    Core.deliver(named)
    var onto = Zeno_Event()
    onto.reopenWindow.fresh = true
    onto.reopenWindow.daemon = "devenv"
    onto.reopenWindow.tab = "t1w3r07bsd"
    Core.deliver(onto)

    #expect(
      asked == [
        Core.WindowAsked(name: "", show: "", fresh: false, any: true),
        Core.WindowAsked(name: "", show: "p1w3r07bsd", fresh: false, any: true),
        Core.WindowAsked(name: "window-3", show: "", fresh: false),
        Core.WindowAsked(name: "", show: "", fresh: true, daemon: "devenv", tab: "t1w3r07bsd"),
      ])
  }

  /// The menu bar is built once and aimed at whichever window is in front when an item is used,
  /// and an item with no window to act on is off rather than sent to nobody.
  @Test("the menu bar's target answers for the window in front")
  func theMenuBarsTarget() {
    Windows.forgetAll()
    defer { Windows.forgetAll() }
    let target = KeyWindowActions.shared
    #expect(target.responds(to: #selector(ZenoWindow.newTab(_:))))
    #expect(!target.responds(to: NSSelectorFromString("noSuchAction:")))

    let item = NSMenuItem(
      title: "New Tab", action: #selector(ZenoWindow.newTab(_:)), keyEquivalent: "")
    #expect(!target.validateMenuItem(item), "an item was on with no window to act on")
  }
}

/// A window that records what reached it.
@MainActor
final class StandIn: ShellWindow {
  let name: String
  let platformWindow = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 10, height: 10), styleMask: [.titled],
    backing: .buffered, defer: true)
  var applied: [String] = []
  var canvasChanges: [(pane: PaneKey, revision: UInt64, reset: Bool)] = []
  /// Whether closing it closes it, as a real window does when nothing holds it open.
  let closes: Bool

  init(_ name: String, closes: Bool = false) {
    self.name = name
    self.closes = closes
  }

  func apply(_ contents: WindowContents) { applied.append("view") }
  func apply(_ roster: Roster) { applied.append("roster") }
  func apply(presentation: Presentation) { applied.append("presentation") }
  func apply(pane: PaneKey, agent: PaneAgent) { applied.append("agent") }
  func apply(daemon: String, health: String, detail: String) { applied.append("health") }
  func apply(appearance: Core.Appearance) { applied.append("appearance") }
  func apply(bindings: [Core.Binding]) { applied.append("bindings") }
  func apply(problems: [Problem]) { applied.append("problems") }
  func apply(copies: [RunningCopy]) { applied.append("copies") }
  func apply(groups: [SidebarModel.MessageGroup]) { applied.append("groups") }
  func apply(asking: [AskingEntry]) { applied.append("asking") }
  func hold(_ held: HeldPaste) { applied.append("paste") }
  func apply(pane: PaneKey, imagePasting: Bool, error: String) { applied.append("image paste") }
  func apply(pane: PaneKey, fileCopying: Bool, error: String) { applied.append("file drop") }
  func refuseDrop(_ error: String) { applied.append("refused drop") }
  func openForwarded(link url: String, error: String) { applied.append("forwarded link") }
  var drawsBanners: Bool { false }
  func lists(_ pane: PaneKey) -> Bool { false }
  func agent(_ pane: PaneKey) -> PaneAgent? { nil }
  func raise() { applied.append("raise") }
  func close() {
    applied.append("close")
    if closes { Windows.remove(self) }
  }
}

extension StandIn: ConversationWindow {
  func apply(conversation: Zeno_ConversationChanged) { applied.append("conversation") }
  func apply(conversationMembers: Zeno_ConversationMembersChanged) { applied.append("members") }
  func apply(messageBox: Zeno_MessageBoxChanged) { applied.append("message box") }
}

extension StandIn: CanvasWindow {
  func deliver(canvas pane: PaneKey, event: CanvasPageEvent) {}

  func shownCanvas(_ pane: PaneKey) -> CanvasView? { nil }

  func apply(pane: PaneKey, canvasRevision: UInt64, reset: Bool) {
    canvasChanges.append((pane, canvasRevision, reset))
  }

  func step(canvas pane: PaneKey, _ step: CanvasStep) {}
  func forwarded(
    canvas pane: PaneKey, pageID: UInt64, asked: String, reached: String, error: String
  ) {}
}
