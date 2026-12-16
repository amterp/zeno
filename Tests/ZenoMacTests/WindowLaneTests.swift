import Foundation
import Testing

@testable import ZenoMac

/// What somebody does in a window while a daemon is slow to answer the request before it.
///
/// Each test holds one request inside the core, as a stalled daemon would, and then acts as a
/// person would in the meantime. The hold fails the test if it is ever reached on the main
/// thread.
@Suite("a window's actions while a daemon is slow", .ownsTheSeam)
@MainActor
struct WindowLaneTests {
  private let a = PaneKey(daemon: "local", pane: "pane-a")
  private let b = PaneKey(daemon: "local", pane: "pane-b")

  @Test("Close Pane closes the pane the keyboard was on, whatever is clicked before it is sent")
  func closePaneKeepsItsPane() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isCompact })
    seam(core)
    defer { core.releaseAll() }
    Core.compactPane(daemonID: "remote", paneID: "slow")
    await until("the slow compact reaching the core") { core.sent.count == 1 }

    Core.closePane()
    core.keyboard = (b, "tab-1")
    Core.focus(shownPane: b.pane, daemonID: b.daemon)
    core.release()

    await until("the close being sent") { core.sent.contains { $0.payload.isClosePane } }
    let close = core.sent.first { $0.payload.isClosePane }?.closePane
    #expect(close?.paneID == a.pane)
    #expect(close?.daemonID == a.daemon)
  }

  @Test("Close Tab closes the tab the keyboard was in, whatever tab is shown before it is sent")
  func closeTabKeepsItsTab() async {
    let core = HeldCore(keyboard: a, tab: "tab-a", holding: { $0.payload.isCompact })
    seam(core)
    defer { core.releaseAll() }
    Core.compactPane(daemonID: "remote", paneID: "slow")
    await until("the slow compact reaching the core") { core.sent.count == 1 }

    Core.closeTab()
    core.keyboard = (b, "tab-b")
    Core.focus(tab: "tab-b")
    core.release()

    await until("the close being sent") { core.sent.contains { $0.payload.isCloseTab } }
    #expect(core.sent.first { $0.payload.isCloseTab }?.closeTab.tabID == "tab-a")
  }

  @Test("an action waiting on a new pane is dropped once the keyboard is moved by hand")
  func aWaitingActionIsDroppedAfterAClick() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isSplit })
    seam(core)
    defer { core.releaseAll() }
    Core.split(side: "right")
    await until("the slow split reaching the core") { core.sent.count == 1 }

    var answered = false
    var why: String?
    Core.closePane {
      why = $0
      answered = true
    }
    core.keyboard = (b, "tab-1")
    Core.focus(shownPane: b.pane, daemonID: b.daemon)
    core.release()

    await until("the close being answered") { answered }
    #expect(why?.contains("Close Pane was not carried out") == true)
    #expect(!core.sent.contains { $0.payload.isClosePane })
    #expect(core.logged.contains { $0.event == "action.dropped" })
  }

  @Test("Close Pane straight after a split closes the pane the split made")
  func anActionFollowsTheSplitBeforeIt() async {
    let made = PaneKey(daemon: "local", pane: "pane-made")
    let core = HeldCore(keyboard: a, holding: { $0.payload.isSplit })
    seam(core)
    defer { core.releaseAll() }
    Core.split(side: "right")
    await until("the slow split reaching the core") { core.sent.count == 1 }

    Core.closePane()
    #expect(!core.sent.contains { $0.payload.isClosePane })
    core.keyboard = (made, "tab-1")
    core.release()

    await until("the close being sent") { core.sent.contains { $0.payload.isClosePane } }
    #expect(core.sent.first { $0.payload.isClosePane }?.closePane.paneID == made.pane)
  }

  @Test(
    "an action for the keyboard's pane or tab never leaves naming none", arguments: Relative.all)
  func relativeActionsAreSentNamed(action: Relative) async {
    let core = HeldCore(keyboard: a, tab: "tab-a")
    seam(core)
    action.act()
    await until("\(action.name) being sent") { !core.sent.isEmpty }
    #expect(core.sent.count == 1)
    #expect(core.sent.first.map(action.target) == action.expected)
  }

  @Test(
    "an action for the keyboard's pane is not sent when no pane has it", arguments: Relative.all)
  func relativeActionsNeedAKeyboard(action: Relative) async {
    let core = HeldCore(keyboard: nil)
    seam(core)
    action.act()
    await settled()
    #expect(core.sent.isEmpty)
    #expect(core.logged.contains { $0.event == "action.dropped" })
  }

  @Test(
    "a pane brought on screen takes the keyboard only if it was not moved meanwhile",
    arguments: Revealing.allCases, [false, true])
  func aLateAnswerDoesNotTakeTheKeyboardBack(revealing: Revealing, clicked: Bool) async {
    let shown = PaneKey(daemon: "remote", pane: "pane-shown")
    let core = HeldCore(
      keyboard: a, hidden: [shown.pane], holding: { revealing.isFirstRequest($0) },
      answering: { request in
        guard case .reopenPane = request.payload else { return nil }
        var reopened = Zeno_Reopened()
        reopened.daemonID = shown.daemon
        reopened.paneID = shown.pane
        return .reopened(reopened)
      })
    seam(core)
    defer { core.releaseAll() }
    Core.speaking(for: "origin") { revealing.act(shown) }
    await until("the slow request reaching the core") { core.sent.count == 1 }
    #expect(core.sent.first.map(revealing.takesFocus) == false)

    // Not as the window that asked: a click on a pane is counted whichever window sent it,
    // since the core focuses a pane in the window holding it.
    if clicked { Core.focus(shownPane: b.pane, daemonID: b.daemon) }
    let before = core.sent.count
    core.release()
    await until("the slow request returning") { core.answered >= 1 }
    await settled()

    let after = core.sent.dropFirst(before)
    if clicked {
      #expect(after.isEmpty, "a late answer took the keyboard off the pane clicked")
    } else {
      #expect(after.count == 1)
      #expect(after.first.map(revealing.focuses(shown)) == true)
      #expect(after.first?.window == "origin")
    }
  }

  @Test("a numbered press and the input around it reach the core in the order they were made")
  func numberedPressesStayInOrder() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isCompact })
    seam(core)
    defer { core.releaseAll() }
    Core.compactPane(daemonID: "remote", paneID: "slow")
    await until("the slow compact reaching the core") { core.sent.count == 1 }

    Core.pressNumberedChord(2)
    Core.send(text: "x")
    Core.pressNumberedChord(3)
    Core.perform(.clearScreen, key: nil)
    Core.pressNumberedChord(4)

    #expect(
      core.sent.dropFirst().map(\.payload.kind) == [
        "press 2", "text", "press 3", "perform", "press 4",
      ])
  }

  @Test("an action that waits its turn ends the numbered chord before it, at once")
  func aQueuedActionEndsTheChord() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isCompact })
    seam(core)
    defer { core.releaseAll() }
    Core.compactPane(daemonID: "remote", paneID: "slow")
    await until("the slow compact reaching the core") { core.sent.count == 1 }

    Core.quietPane(daemonID: a.daemon, paneID: a.pane)
    #expect(core.sent.count == 1, "no press was made, so there was no chord to end")

    Core.pressNumberedChord(2)
    Core.quietPane(daemonID: a.daemon, paneID: a.pane)
    Core.pressNumberedChord(3)
    #expect(core.sent.dropFirst().map(\.payload.kind) == ["press 2", "end chord", "press 3"])
  }

  @Test("Restart Agent starts in turn and holds nothing behind it")
  func restartDoesNotHoldTheLane() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isCompact || $0.payload.isRestart })
    seam(core)
    defer { core.releaseAll() }
    Core.compactPane(daemonID: "remote", paneID: "slow")
    await until("the slow compact reaching the core") { core.sent.count == 1 }
    Core.restartAgent(daemonID: a.daemon, paneID: a.pane, window: "") { _ in }
    Core.quietPane(daemonID: b.daemon, paneID: b.pane)
    #expect(core.sent.count == 1, "the restart passed the action before it")

    core.release()
    await until("the action after the restart being answered") { core.answered == 2 }
    // The restart and the action after it leave on threads of their own, so which of the two the
    // core hears first is not the lane's to say.
    #expect(core.sent.first?.payload.kind == "compact")
    #expect(Set(core.sent.dropFirst().map(\.payload.kind)) == ["restart", "quiet"])
  }

  @Test(
    "Reconnect SSH holds nothing behind it, from the menu or a warning's button",
    arguments: [false, true])
  func reconnectingDoesNotHoldTheLane(fromWarning: Bool) async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isReconnect })
    seam(core)
    defer { core.releaseAll() }
    if fromWarning {
      var request = Zeno_Request()
      request.reconnectSsh.daemonID = "remote"
      let remedy = Problem.Remedy(title: "Reconnect SSH", request: request)
      Core.remedy(
        of: Problem(key: "ssh-slow:remote", severity: .warning, detail: "slow", remedy: remedy))
    } else {
      Core.reconnectSSH { _ in }
    }
    await until("the reconnect reaching the core") { core.sent.count == 1 }

    // Close Pane follows the keyboard, so it also waits for anything that may move it.
    Core.closePane()
    await until("the close being sent") { core.sent.contains { $0.payload.isClosePane } }
  }

  @Test("a reopen holds only what would act on the pane it brings back")
  func reopenHoldsOnlyWhatFollowsTheKeyboard() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isReopen })
    seam(core)
    defer { core.releaseAll() }
    Core.reopenPane(pane: "", window: "") { _ in }
    await until("the reopen reaching the core") { core.sent.count == 1 }

    Core.quietPane(daemonID: b.daemon, paneID: b.pane)
    await until("the action that names its pane") { core.sent.count == 2 }
    Core.closePane()
    // Nothing to wait for: the lane is holding the close, and sending it is the failure.
    try? await Task.sleep(nanoseconds: 20_000_000)
    #expect(core.sent.count == 2, "Close Pane waits for the pane the reopen brings back")

    core.release()
    await until("the close being sent") { core.sent.contains { $0.payload.isClosePane } }
  }

  @Test("a reopen answered late leaves the keyboard on the pane a later split made")
  func aLateReopenDoesNotTakeTheKeyboardFromASplit() async {
    let core = HeldCore(
      keyboard: a, holding: { $0.payload.isReopen },
      answering: { request in
        guard case .reopenPane = request.payload else { return nil }
        var reopened = Zeno_Reopened()
        reopened.daemonID = "local"
        reopened.paneID = "pane-back"
        return .reopened(reopened)
      })
    seam(core)
    defer { core.releaseAll() }
    Core.reopenPane(pane: "", window: "") { _ in }
    await until("the reopen reaching the core") { core.sent.count == 1 }
    Core.split(side: "right")
    await until("the split being answered") { core.answered == 1 }

    core.release()
    await settled()
    #expect(!core.sent.contains { $0.payload.takesKeyboard })
  }

  @Test("a pane shown after a reopen takes the keyboard, though the reopen answers first")
  func aLaterShowTakesTheKeyboardFromAnEarlierReopen() async {
    let shown = PaneKey(daemon: "remote", pane: "pane-shown")
    let core = HeldCore(
      keyboard: a, hidden: [shown.pane], holding: { $0.payload.isShowPane },
      answering: { request in
        guard case .reopenPane = request.payload else { return nil }
        var reopened = Zeno_Reopened()
        reopened.daemonID = "local"
        reopened.paneID = "pane-back"
        return .reopened(reopened)
      })
    seam(core)
    defer { core.releaseAll() }
    Core.reopenPane(pane: "", window: "") { _ in }
    Core.showPane(daemonID: shown.daemon, paneID: shown.pane)
    await until("the reopened pane taking the keyboard") {
      core.sent.contains { $0.focusPane.paneID == "pane-back" }
    }

    core.release()
    await settled()
    #expect(core.sent.last?.focusPane.paneID == shown.pane)
  }

  @Test("what a located Close Pane sends keeps its turn ahead of what was asked after it")
  func aLocatedCloseKeepsItsTurn() async {
    let made = PaneKey(daemon: "local", pane: "pane-made")
    let core = HeldCore(keyboard: a, holding: { $0.payload.isSplit })
    seam(core)
    defer { core.releaseAll() }
    Core.split(side: "right")
    await until("the slow split reaching the core") { core.sent.count == 1 }

    Core.keyboardPlace(for: "Close Pane") { place, _ in
      if let place { Core.closePane(daemonID: place.pane.daemon, paneID: place.pane.pane) }
    }
    Core.quietPane(daemonID: b.daemon, paneID: b.pane)
    core.keyboard = (made, "tab-1")
    core.release()
    await settled()
    #expect(core.sent.map(\.payload.kind) == ["split", "close pane", "quiet"])
    #expect(core.sent.first { $0.payload.isClosePane }?.closePane.paneID == made.pane)
  }

  @Test("the window's own Close Pane asks where the keyboard is in its turn")
  func theKeyboardIsLocatedInTurn() async {
    let made = PaneKey(daemon: "local", pane: "pane-made")
    let core = HeldCore(keyboard: a, holding: { $0.payload.isSplit })
    seam(core)
    defer { core.releaseAll() }

    var places: [WindowLane.KeyboardPlace?] = []
    var refusals: [String] = []
    let note: @MainActor @Sendable (WindowLane.KeyboardPlace?, String?) -> Void = { place, why in
      places.append(place)
      if let why { refusals.append(why) }
    }
    Core.keyboardPlace(for: "Close Pane", then: note)
    #expect(places.map { $0?.pane } == [a], "nothing ahead of it, so it is answered at the press")

    Core.split(side: "right")
    await until("the slow split reaching the core") { core.sent.count == 1 }
    Core.keyboardPlace(for: "Close Pane", then: note)
    #expect(places.count == 1, "the pane a split is making is not known yet")
    core.keyboard = (made, "tab-1")
    core.release()
    await settled()
    #expect(places.last??.pane == made)

    Core.split(side: "right")
    await until("the second split reaching the core") { core.sent.count == 2 }
    Core.keyboardPlace(for: "Close Pane", then: note)
    Core.focus(shownPane: b.pane, daemonID: b.daemon)
    core.release()
    await settled()
    #expect(places.count == 3 && places.last! == nil)
    #expect(refusals.count == 1)
    #expect(!core.sent.contains { $0.payload.isClosePane })
  }

  @Test("a pane floating over the window in no tab can be acted on, but has no tab to act on")
  func aFloatInNoTabHasAPaneButNoTab() async {
    let core = HeldCore(keyboard: a, tab: "")
    seam(core)
    var places: [WindowLane.KeyboardPlace?] = []
    var refusals: [String] = []
    let note: @MainActor @Sendable (WindowLane.KeyboardPlace?, String?) -> Void = { place, why in
      places.append(place)
      if let why { refusals.append(why) }
    }

    Core.keyboardPlace(for: "Return to Splits", then: note)
    Core.keyboardPlace(for: "Rename Tab", forTab: true, then: note)
    Core.closeTab()
    await settled()

    #expect(places.map { $0?.pane } == [a, nil])
    #expect(refusals.count == 1 && refusals.first?.contains("no tab") == true)
    #expect(!core.sent.contains { $0.payload.isCloseTab })
  }

  @Test("a closed window's waiting actions are not carried out")
  func aClosedWindowForgetsItsActions() async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isCompact })
    seam(core)
    defer { core.releaseAll() }
    Core.speaking(for: "origin") {
      Core.compactPane(daemonID: "remote", paneID: "slow")
      Core.closePane(daemonID: a.daemon, paneID: a.pane)
    }
    await until("the slow compact reaching the core") { core.sent.count == 1 }

    Core.forgetLane(of: "origin")
    core.release()
    await until("the compact being answered") { core.answered == 1 }
    try? await Task.sleep(nanoseconds: 20_000_000)
    #expect(!core.sent.contains { $0.payload.isClosePane })
  }

  @Test(
    "every daemon-waiting action returns at once and answers on the main actor",
    arguments: Waiting.all)
  func actionsLeaveTheMainThread(action: Waiting) async {
    // The keyboard a shown pane takes afterwards is asked for on the main actor, and waits on no
    // daemon in the core.
    let core = HeldCore(keyboard: a, holding: { !$0.payload.isRead && !$0.payload.takesKeyboard })
    seam(core)
    defer { core.releaseAll() }
    var answered = false
    Core.speaking(for: "origin") {
      action.act {
        MainActor.preconditionIsolated()
        answered = true
      }
    }
    await until("\(action.name) reaching the core") { core.sent.count == 1 }
    #expect(!answered)
    #expect(core.sent.first?.window == "origin")
    core.releaseAll()
    await until("\(action.name) being answered") { answered }
  }

  @Test("a pane its daemon must bring on screen is gone to off the main thread, guarded")
  func goingToAPaneThatWaitsLeavesTheMainThread() async {
    let waits = PaneKey(daemon: "remote", pane: "pane-waits")
    let core = HeldCore(
      keyboard: a, hidden: [waits.pane],
      holding: {
        if case .focusPane(let focus) = $0.payload { !focus.withoutWaiting } else { false }
      })
    seam(core)
    defer { core.releaseAll() }
    core.movesByHand = 3

    Core.focus(daemonID: waits.daemon, paneID: waits.pane)
    await until("the focus reaching the core off the main thread") { core.sent.count == 2 }
    let (asked, sent) = (core.sent[0].focusPane, core.sent[1])
    #expect(asked.withoutWaiting && asked.paneID == waits.pane)
    #expect(sent.focusPane.paneID == waits.pane && !sent.focusPane.withoutWaiting)
    #expect(sent.hasKeyboardUnlessMovedSince && sent.keyboardUnlessMovedSince == 3)
    #expect(core.answered == 1, "the focus that waits was answered before the person let go")
  }

  @Test("a pane the core can reach without its daemon is focused at once, and only once")
  func aPaneThatNeedsNoDaemonIsFocusedInline() async {
    let core = HeldCore(keyboard: a)
    seam(core)
    Core.focus(shownPane: b.pane, daemonID: b.daemon)
    await settled()
    #expect(core.sent.count == 1)
    #expect(core.sent.first?.focusPane.withoutWaiting == true)
    #expect(core.sent.first?.focusPane.paneID == b.pane)
  }

  @Test(
    "stepping the agent list onto a row its daemon must bring back goes there off the main thread",
    arguments: [false, true])
  func rosterStepsLeaveTheMainThreadOnlyWhenTheyMustWait(waits: Bool) async {
    let helper = PaneKey(daemon: "remote", pane: "pane-helper")
    let core = HeldCore(
      keyboard: a,
      holding: { if case .focusPane = $0.payload { true } else { false } },
      answering: { request in
        guard waits, case .focusRosterRelative = request.payload else { return nil }
        var found = Zeno_FocusWaits()
        found.daemonID = helper.daemon
        found.paneID = helper.pane
        found.keyboardUnlessMovedSince = 5
        return .focusWaits(found)
      })
    seam(core)
    defer { core.releaseAll() }
    // A move by hand after the step, which the step's own count must not take in.
    core.movesByHand = 6

    #expect(Core.focus(rosterStep: "next"))
    #expect(core.sent.first?.focusRosterRelative.withoutWaiting == true)
    if waits {
      await until("the helper being gone to off the main thread") { core.sent.count == 2 }
      let sent = core.sent[1]
      #expect(sent.focusPane.paneID == helper.pane && sent.focusPane.daemonID == helper.daemon)
      #expect(sent.hasKeyboardUnlessMovedSince && sent.keyboardUnlessMovedSince == 5)
    } else {
      await settled()
      #expect(core.sent.count == 1, "a step onto a visible row was sent again")
    }
  }

  @Test("a roster step pressed while one waits on its daemon starts from where that one lands")
  func aRosterStepWaitsBehindOneThatWaits() async {
    let helper = PaneKey(daemon: "remote", pane: "pane-helper")
    let core = HeldCore(
      keyboard: a,
      holding: { if case .focusPane = $0.payload { true } else { false } },
      answering: { request in
        guard case .focusRosterRelative(let step) = request.payload, step.withoutWaiting
        else { return nil }
        var found = Zeno_FocusWaits()
        found.daemonID = helper.daemon
        found.paneID = helper.pane
        return .focusWaits(found)
      })
    seam(core)
    defer { core.releaseAll() }

    #expect(Core.focus(rosterStep: "next"))
    await until("the helper being gone to") { core.sent.count == 2 }
    core.movesByHand = 4
    #expect(Core.focus(rosterStep: "next"))
    core.movesByHand = 5
    #expect(core.sent.count == 2, "the second step was sent before the first had landed")

    core.release()
    await until("the second step being sent") { core.sent.count == 3 }
    #expect(core.sent[2].focusRosterRelative.direction == "next")
    #expect(!core.sent[2].focusRosterRelative.withoutWaiting)
    #expect(core.sent[2].keyboardUnlessMovedSince == 4, "the step did not carry its press's count")
    await until("the second step being answered") { core.answered == 3 }
    await settled()

    #expect(Core.focus(rosterStep: "next"))
    #expect(core.sent.count >= 4)
    #expect(core.sent[3].focusRosterRelative.withoutWaiting, "a later step was not sent at once")
  }

  @Test("Show Helpers is one request, taking the keyboard as the core sees fit")
  func showHelpersIsOneRequest() async {
    let core = HeldCore(keyboard: a)
    seam(core)
    core.movesByHand = 9
    var answered = false
    Core.showHelpers(daemonID: "remote", paneID: "parent") { _ in answered = true }
    await until("Show Helpers being answered") { answered }
    await settled()
    #expect(core.sent.count == 1)
    let sent = core.sent.first
    #expect(sent?.showHelpers.paneID == "parent" && sent?.showHelpers.takeFocus == true)
    #expect(sent?.keyboardUnlessMovedSince == 9)
  }

  @Test(
    "an action the core moves the keyboard for carries the moves counted at its press",
    arguments: Guarded.all)
  func aLateMoveCarriesItsPress(action: Guarded) async {
    let core = HeldCore(keyboard: a, holding: { $0.payload.isCompact })
    seam(core)
    defer { core.releaseAll() }
    Core.compactPane(daemonID: "remote", paneID: "slow")
    await until("the slow compact reaching the core") { core.sent.count == 1 }

    core.movesByHand = 7
    action.act()
    // A click while it waits its turn: the core counts it, and the press is what decides.
    core.movesByHand = 8
    core.release()

    await until("\(action.name) being sent") { core.sent.count == 2 }
    let sent = core.sent[1]
    #expect(action.isIt(sent))
    #expect(sent.hasKeyboardUnlessMovedSince)
    #expect(sent.keyboardUnlessMovedSince == 7)
  }
}

// MARK: - what the tests do

/// An action the core moves the keyboard for once its daemon has answered.
struct Guarded: Sendable, CustomTestStringConvertible {
  let name: String
  let act: @MainActor @Sendable () -> Void
  let isIt: @Sendable (Zeno_Request) -> Bool

  var testDescription: String { name }

  static let all: [Guarded] = [
    Guarded(
      name: "Split", act: { Core.split(side: "right") },
      isIt: { if case .splitPane(let split) = $0.payload { split.takeFocus } else { false } }),
    Guarded(
      name: "New Floating Pane", act: { Core.newFloating { _ in } },
      isIt: { if case .splitPane(let split) = $0.payload { split.hasFloating } else { false } }),
    Guarded(
      name: "New Tab", act: { Core.createTab() },
      isIt: { if case .createTab(let create) = $0.payload { create.takeFocus } else { false } }),
    Guarded(
      name: "Go to What Is Asking", act: { Core.focusAsking { _ in } },
      isIt: { if case .focusAsking = $0.payload { true } else { false } }),
    Guarded(
      name: "Show Helpers",
      act: { Core.showHelpers(daemonID: "remote", paneID: "parent") },
      isIt: { if case .showHelpers(let show) = $0.payload { show.takeFocus } else { false } }),
    Guarded(
      name: "Show Helpers", act: { Core.showHelpers(daemonID: "remote", paneID: "parent") },
      isIt: { if case .showHelpers(let show) = $0.payload { show.takeFocus } else { false } }),
    Guarded(
      name: "Open Conversation", act: { Core.openConversation(daemonID: "local", group: "g") },
      isIt: { if case .showConversation = $0.payload { true } else { false } }),
  ]
}

/// An action sent for "the keyboard's" pane or tab, and where the request names it.
struct Relative: Sendable, CustomTestStringConvertible {
  let name: String
  let act: @MainActor @Sendable () -> Void
  let target: @Sendable (Zeno_Request) -> String
  let expected: String

  var testDescription: String { name }

  private static func pane(
    _ name: String, _ act: @escaping @MainActor @Sendable () -> Void,
    _ target: @escaping @Sendable (Zeno_Request) -> (String, String)
  ) -> Relative {
    Relative(
      name: name, act: act,
      target: {
        let (daemon, pane) = target($0)
        return "\(daemon)/\(pane)"
      }, expected: "local/pane-a")
  }

  private static func tab(
    _ name: String, _ act: @escaping @MainActor @Sendable () -> Void,
    _ target: @escaping @Sendable (Zeno_Request) -> String
  ) -> Relative {
    Relative(name: name, act: act, target: target, expected: "tab-a")
  }

  static let all: [Relative] = [
    pane("Close Pane", { Core.closePane() }, { ($0.closePane.daemonID, $0.closePane.paneID) }),
    pane("Hide Pane", { Core.hidePane() }, { ($0.hidePane.daemonID, $0.hidePane.paneID) }),
    pane(
      "Compact Agent", { Core.compactPane() },
      { ($0.compactPane.daemonID, $0.compactPane.paneID) }),
    pane(
      "Clear Context", { Core.clearAgent() },
      { ($0.clearAgent_p.daemonID, $0.clearAgent_p.paneID) }),
    pane("Quiet Pane", { Core.quietPane() }, { ($0.quietPane.daemonID, $0.quietPane.paneID) }),
    pane("Zoom", { Core.zoom() }, { ($0.zoomPane.daemonID, $0.zoomPane.paneID) }),
    pane(
      "Equalize Panes", { Core.equalizePanes() },
      { ($0.equalizePanes.daemonID, $0.equalizePanes.paneID) }),
    pane(
      "Resize Pane", { Core.resize(direction: "left") },
      { ($0.resizePane.daemonID, $0.resizePane.paneID) }),
    pane(
      "Rename Pane", { Core.renamePane(name: "n") },
      { ($0.renamePane.daemonID, $0.renamePane.paneID) }),
    pane(
      "Move Pane to New Tab", { Core.movePaneToNewTab() },
      { ($0.arrangePane.daemonID, $0.arrangePane.paneID) }),
    tab("Close Tab", { Core.closeTab() }, { $0.closeTab.tabID }),
    tab("Hide Tab", { Core.hideTab() }, { $0.hideTab.tabID }),
    tab("Rename Tab", { Core.renameTab(name: "n") }, { $0.renameTab.tabID }),
    tab("Move Tab", { Core.moveTab(to: "window-2") }, { $0.moveTab.tabID }),
  ]
}

/// A way of bringing a pane on screen with the keyboard on it.
enum Revealing: CaseIterable, Sendable {
  case showPane, reopen, restoreFloat

  @MainActor func act(_ pane: PaneKey) {
    switch self {
    case .showPane: Core.showPane(daemonID: pane.daemon, paneID: pane.pane)
    case .reopen: Core.reopenPane(pane: pane.pane, window: "") { _ in }
    case .restoreFloat: Core.changeFloating(.restore, pane: pane) { _ in }
    }
  }

  func isFirstRequest(_ request: Zeno_Request) -> Bool {
    switch (self, request.payload) {
    case (.showPane, .showPane), (.reopen, .reopenPane),
      (.restoreFloat, .setFloatingPane):
      true
    default: false
    }
  }

  func takesFocus(_ request: Zeno_Request) -> Bool {
    switch request.payload {
    case .showPane(let show): show.takeFocus
    case .reopenPane(let reopen): reopen.takeFocus
    case .setFloatingPane: false
    default: true
    }
  }

  /// Whether a request is the one that puts the keyboard on the pane brought back.
  func focuses(_ pane: PaneKey) -> @Sendable (Zeno_Request) -> Bool {
    { request in
      switch (self, request.payload) {
      case (_, .focusPane(let focus)): focus.paneID == pane.pane && focus.daemonID == pane.daemon
      default: false
      }
    }
  }
}

/// An action whose answer can wait on a daemon.
struct Waiting: Sendable, CustomTestStringConvertible {
  let name: String
  let act: @MainActor @Sendable (@escaping @MainActor @Sendable () -> Void) -> Void

  var testDescription: String { name }

  private static let pane = PaneKey(daemon: "remote", pane: "pane-r")

  static let all: [Waiting] = [
    Waiting(name: "Resize") { done in
      Core.resize(direction: "left", daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Zoom") { done in
      Core.zoom(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Equalize") { done in Core.equalizePanes { _ in done() } },
    Waiting(name: "Rename Pane") { done in
      Core.renamePane(name: "n", daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Compact") { done in
      Core.compactPane(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Clear Context") { done in
      Core.clearAgent(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Mark Unread") { done in
      Core.markUnread(pane: pane) { _ in done() }
    },
    Waiting(name: "Hide Pane") { done in
      Core.hidePane(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Show Pane") { done in
      Core.showPane(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Show Helpers") { done in
      Core.showHelpers(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Hide Helpers") { done in
      Core.hideHelpers(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Quiet") { done in
      Core.quietPane(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Close Pane") { done in
      Core.closePane(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Remove from Tab") { done in
      Core.removeFromTab(daemonID: pane.daemon, paneID: pane.pane) { _ in done() }
    },
    Waiting(name: "Pane Color") { done in
      Core.setPaneColor("blue", pane: pane, window: "") { _ in done() }
    },
    Waiting(name: "Rename Tab") { done in
      Core.renameTab(name: "n", tabID: "tab-r") { _ in done() }
    },
    Waiting(name: "Close Tab") { done in Core.closeTab(tabID: "tab-r") { _ in done() } },
    Waiting(name: "Hide Tab") { done in Core.hideTab(tabID: "tab-r") { _ in done() } },
    Waiting(name: "Move Tab") { done in
      Core.moveTab("tab-r", to: "window-2") { _ in done() }
    },
    Waiting(name: "Tab Color") { done in
      Core.setTabColor("blue", tabID: "tab-r", window: "") { _ in done() }
    },
    Waiting(name: "Arrange onto a pane") { done in
      Core.arrange(pane: pane, onto: PaneKey(daemon: "remote", pane: "other")) { _ in done() }
    },
    Waiting(name: "Arrange into a tab") { done in
      Core.arrange(pane: pane, intoTab: "tab-r") { _ in done() }
    },
    Waiting(name: "Move Pane to New Tab") { done in
      Core.movePaneToNewTab(pane) { _ in done() }
    },
    Waiting(name: "Upgrade") { done in Core.upgradeZeno { _ in done() } },
    Waiting(name: "Restart Agent") { done in
      Core.restartAgent(daemonID: pane.daemon, paneID: pane.pane, window: "") { _ in done() }
    },
    Waiting(name: "Reopen Pane") { done in
      Core.reopenPane(pane: pane.pane, window: "") { _ in done() }
    },
  ]
}

// MARK: - the core they act on

/// A core that records what it is asked, says where the keyboard is, and holds the requests a
/// test names until the test lets each go.
private final class HeldCore: Dispatcher, @unchecked Sendable {
  private let lock = NSLock()
  private var recorded: [Zeno_Request] = []
  private var returned = 0
  private var place: (PaneKey, String)?
  private let hidden: [String]
  private let gate = DispatchSemaphore(value: 0)
  private let holding: @Sendable (Zeno_Request) -> Bool
  private let answering: @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload?

  init(
    keyboard: PaneKey?, tab: String = "tab-1", hidden: [String] = [],
    holding: @escaping @Sendable (Zeno_Request) -> Bool = { _ in false },
    answering: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = { _ in nil }
  ) {
    place = keyboard.map { ($0, tab) }
    self.hidden = hidden
    self.holding = holding
    self.answering = answering
  }

  var keyboard: (PaneKey, String)? {
    get { lock.withLock { place } }
    set { lock.withLock { place = newValue } }
  }

  /// What the core answers a `ReadKeyboardMoves` with.
  var movesByHand: UInt64 {
    get { lock.withLock { moves } }
    set { lock.withLock { moves = newValue } }
  }
  private var moves: UInt64 = 0

  /// Everything asked that is neither a log record nor a read.
  var sent: [Zeno_Request] {
    lock.withLock { recorded }.filter { !$0.payload.isRead && !$0.payload.isLog }
  }

  var logged: [Zeno_LogRecord] {
    lock.withLock { recorded }.compactMap {
      if case .logRecord(let record) = $0.payload { record } else { nil }
    }
  }

  /// How many of the requests `sent` counts have been answered.
  var answered: Int { lock.withLock { returned } }

  func dispatch(_ bytes: [UInt8]) -> [UInt8] {
    var response = Zeno_Response()
    response.ok = Zeno_Ok()
    guard let request = try? Zeno_Request(serializedBytes: bytes) else { return [] }
    lock.withLock { recorded.append(request) }
    if case .readKeyboardMoves = request.payload {
      var moves = Zeno_KeyboardMoves()
      moves.byHand = movesByHand
      response.keyboardMoves = moves
      return (try? response.serializedBytes()) ?? []
    }
    if case .readWindow = request.payload {
      if let (pane, tab) = keyboard {
        response.payload = windowShowing(keyboard: pane, tab: tab, hidden: hidden)
      } else {
        response.window = Zeno_Window()
      }
      return (try? response.serializedBytes()) ?? []
    }
    if case .focusPane(let focus) = request.payload, focus.withoutWaiting,
      hidden.contains(focus.paneID)
    {
      var waits = Zeno_FocusWaits()
      waits.daemonID = focus.daemonID
      waits.paneID = focus.paneID
      waits.keyboardUnlessMovedSince = movesByHand
      response.focusWaits = waits
      lock.withLock { returned += 1 }
      return (try? response.serializedBytes()) ?? []
    }
    if holding(request) {
      if Thread.isMainThread {
        Issue.record("a daemon wait reached the main thread: \(request.payload.kind)")
      } else {
        gate.wait()
      }
    }
    if let payload = answering(request) { response.payload = payload }
    if !request.payload.isLog { lock.withLock { returned += 1 } }
    return (try? response.serializedBytes()) ?? []
  }

  func release() { gate.signal() }

  func releaseAll() {
    for _ in 0..<64 { gate.signal() }
  }
}

extension Zeno_Request.OneOf_Payload? {
  fileprivate var kind: String {
    switch self {
    case .pressNumberedChord(let chord): "press \(chord.press)"
    case .endNumberedChord: "end chord"
    case .sendText: "text"
    case .performOnPane: "perform"
    case .compactPane: "compact"
    case .restartAgent: "restart"
    case .quietPane: "quiet"
    case .closePane: "close pane"
    case .splitPane: "split"
    case .readWindow, .readKeyboardMoves: "read"
    case .logRecord: "log"
    default: "other"
    }
  }

  fileprivate var isRead: Bool { kind == "read" }
  fileprivate var isLog: Bool { kind == "log" }
  fileprivate var isCompact: Bool { kind == "compact" }
  fileprivate var isRestart: Bool { kind == "restart" }
  fileprivate var isQuiet: Bool { kind == "quiet" }
  fileprivate var isClosePane: Bool { kind == "close pane" }
  fileprivate var isCloseTab: Bool { if case .closeTab = self { true } else { false } }
  fileprivate var isSplit: Bool { if case .splitPane = self { true } else { false } }
  fileprivate var isReopen: Bool { if case .reopenPane = self { true } else { false } }
  fileprivate var isReconnect: Bool { if case .reconnectSsh = self { true } else { false } }
  fileprivate var isShowPane: Bool { if case .showPane = self { true } else { false } }
  fileprivate var takesKeyboard: Bool {
    switch self {
    case .focusPane: true
    default: false
    }
  }
}
