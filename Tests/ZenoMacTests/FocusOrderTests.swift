import AppKit
import Foundation
import Testing

@testable import ZenoMac

// Where the keyboard is after every step of a person acting while a daemon is slow, across each
// order the answers can legally arrive in.
//
// The test holds each request that waits on a daemon and lets it go when the scenario says, so the
// order of a reply, a click and a window event is the test's to choose and never a race. After
// every step the oracle compares where the keyboard went with where the person last asked it to
// be, worked out from what the test did as them: a brief jump to a pane and back is caught, where
// a check of the final state alone passes it.

// MARK: - the person's intent

/// A pane and the window it is in.
struct FocusPlace: Equatable, CustomStringConvertible {
  var pane: PaneKey
  var window: String

  var description: String { "\(pane.pane) in \(window)" }
}

/// Where the person means the keyboard to be, from what they did and in the order they did it.
///
/// Every press is an ask; a click lands at once, and an action that waits on a daemon lands when
/// its answer does. The keyboard belongs wherever the latest press that has landed put it, so an
/// answer to an earlier press never takes it from a later one.
struct FocusIntent {
  struct Ticket: Hashable { fileprivate let order: Int }

  private var landed: [Int: FocusPlace]
  private var presses = 1

  init(start: FocusPlace) {
    landed = [0: start]
  }

  /// A click or a keyboard move: where the person put the keyboard, at once.
  mutating func moveByHand(to place: FocusPlace) {
    landed[presses] = place
    presses += 1
  }

  /// An action whose answer decides where the keyboard goes.
  mutating func press() -> Ticket {
    defer { presses += 1 }
    return Ticket(order: presses)
  }

  /// The answer to `ticket` has arrived, and would put the keyboard at `place`.
  mutating func lands(_ ticket: Ticket, on place: FocusPlace) {
    landed[ticket.order] = place
  }

  var expected: FocusPlace { landed[landed.keys.max()!]! }
}

// MARK: - the core

/// The core's half of the keyboard contract, kept to what the shell relies on.
///
/// A request that moves the keyboard by hand, such as a click or a step through the list, adds
/// one to a count. A request that carries the count from its press moves the keyboard only if the
/// count has not changed since, and adds nothing. A move to a pane in another window asks the shell
/// to raise that window, or to reopen it when it is closed, carrying the count it was checked
/// against. Requests named in `held` wait, as a slow daemon would make them, until the test lets
/// each one go.
private final class KeyboardCore: Dispatcher, @unchecked Sendable {
  private let lock = NSLock()
  private var place: PaneKey
  private var moves: UInt64 = 0
  private var visited: [PaneKey] = []
  private var emitted: [Zeno_Event] = []
  private var recorded: [Zeno_Request] = []
  private var parked: [(kind: String, gate: DispatchSemaphore)] = []
  private var finishedByKind: [String: Int] = [:]
  private var log: [String] = []
  private var closed = false

  /// The agent list's order, which a step walks.
  let roster: [PaneKey]
  /// Panes a daemon has to bring on screen before the keyboard can reach them.
  let waits: Set<PaneKey>
  /// The window holding each pane; any other is in `window-1`.
  let windows: [PaneKey: String]
  let closedWindows: Set<String>
  /// What a split, a new tab or Go to What Is Asking reaches.
  let made: PaneKey
  let asking: PaneKey
  private let held: Set<String>

  init(
    keyboard: PaneKey, roster: [PaneKey] = [], waits: Set<PaneKey> = [],
    windows: [PaneKey: String] = [:], closedWindows: Set<String> = [],
    made: PaneKey = PaneKey(daemon: "local", pane: "made"),
    asking: PaneKey = PaneKey(daemon: "local", pane: "asking"), held: Set<String>
  ) {
    place = keyboard
    self.roster = roster
    self.waits = waits
    self.windows = windows
    self.closedWindows = closedWindows
    self.made = made
    self.asking = asking
    self.held = held
  }

  var keyboard: PaneKey { lock.withLock { place } }

  /// Every pane the keyboard moved to, in order.
  var trail: [PaneKey] { lock.withLock { visited } }

  /// How many requests are waiting on their daemon.
  var waiting: Int { lock.withLock { parked.count } }

  /// When each held request reached the core and when it was answered, as "sent <kind>" and
  /// "answered <kind>", in order.
  var timeline: [String] { lock.withLock { log } }

  /// How many requests of `kind` the core has answered.
  func finished(_ kind: String) -> Int { lock.withLock { finishedByKind[kind, default: 0] } }

  var sent: [Zeno_Request] { lock.withLock { recorded } }

  /// The events the core has sent and the shell not yet received, which the test delivers.
  func takeEvents() -> [Zeno_Event] {
    lock.withLock {
      defer { emitted = [] }
      return emitted
    }
  }

  var eventsWaiting: Bool { lock.withLock { !emitted.isEmpty } }

  /// Lets the oldest held request of `kind` go.
  func release(_ kind: String) {
    let gate = lock.withLock { () -> DispatchSemaphore? in
      guard let index = parked.firstIndex(where: { $0.kind == kind }) else { return nil }
      return parked.remove(at: index).gate
    }
    if let gate { gate.signal() } else { Issue.record("no \(kind) was waiting to be let go") }
  }

  /// Lets every held request go, and holds none that arrive later, so nothing waits past the test.
  func releaseAll() {
    let gates = lock.withLock {
      closed = true
      defer { parked = [] }
      return parked.map(\.gate)
    }
    for gate in gates { gate.signal() }
  }

  /// The shell opened a closed window to show `pane`, which takes the keyboard there.
  func opened(showing pane: PaneKey) {
    lock.withLock {
      place = pane
      visited.append(pane)
    }
  }

  func dispatch(_ bytes: [UInt8]) -> [UInt8] {
    guard let request = try? Zeno_Request(serializedBytes: bytes) else { return [] }
    var response = Zeno_Response()
    response.ok = Zeno_Ok()
    if case .logRecord = request.payload { return (try? response.serializedBytes()) ?? [] }
    lock.withLock { recorded.append(request) }
    let kind = kind(of: request)
    // The core picks the row a step goes to when the step reaches it, before any daemon wait.
    let row = lock.withLock { () -> PaneKey? in
      guard case .focusRosterRelative(let step) = request.payload else { return nil }
      return self.row(after: place, direction: step.direction)
    }
    if let kind, held.contains(kind) {
      if Thread.isMainThread {
        Issue.record("a daemon wait reached the main thread: \(kind)")
      } else {
        let gate = DispatchSemaphore(value: 0)
        let waits = lock.withLock { () -> Bool in
          log.append("sent \(kind)")
          if !closed { parked.append((kind, gate)) }
          return !closed
        }
        if waits { gate.wait() }
      }
    }
    lock.withLock {
      if let payload = answer(request, row: row) { response.payload = payload }
      if let kind {
        finishedByKind[kind, default: 0] += 1
        log.append("answered \(kind)")
      }
    }
    return (try? response.serializedBytes()) ?? []
  }

  /// The name `held` and `release` know a request by.
  private func kind(of request: Zeno_Request) -> String? {
    switch request.payload {
    case .splitPane: "split"
    case .createTab: "new tab"
    case .focusAsking: "asking"
    case .focusPane(let focus) where !focus.withoutWaiting: "go to pane"
    case .focusRosterRelative(let step) where !step.withoutWaiting: "queued step"
    default: nil
    }
  }

  private func row(after pane: PaneKey, direction: String) -> PaneKey? {
    guard let index = roster.firstIndex(of: pane) else { return nil }
    let offset = direction == "previous" ? roster.count - 1 : 1
    return roster[(index + offset) % roster.count]
  }

  /// Carries out `request` under the lock; a step goes to `row`, picked when it arrived.
  private func answer(_ request: Zeno_Request, row: PaneKey?) -> Zeno_Response.OneOf_Payload? {
    let since = request.hasKeyboardUnlessMovedSince ? request.keyboardUnlessMovedSince : nil
    switch request.payload {
    case .readKeyboardMoves:
      var counted = Zeno_KeyboardMoves()
      counted.byHand = moves
      return .keyboardMoves(counted)
    case .readWindow:
      return windowShowing(keyboard: place)
    case .splitPane(let split) where split.takeFocus:
      move(to: made, since: since)
    case .createTab(let create) where create.takeFocus:
      move(to: made, since: since)
    case .focusAsking:
      move(to: asking, since: since)
    case .focusPane(let focus):
      let pane = PaneKey(daemon: focus.daemonID, pane: focus.paneID)
      if focus.withoutWaiting {
        moves += 1
        if waits.contains(pane) { return focusWaits(pane) }
        move(to: pane, since: nil)
      } else {
        move(to: pane, since: since)
      }
    case .focusRosterRelative(let step):
      guard let next = row else { return nil }
      if step.withoutWaiting {
        moves += 1
        if waits.contains(next) { return focusWaits(next) }
        move(to: next, since: nil)
      } else {
        move(to: next, since: since)
      }
    default:
      break
    }
    return nil
  }

  private func focusWaits(_ pane: PaneKey) -> Zeno_Response.OneOf_Payload {
    var found = Zeno_FocusWaits()
    found.daemonID = pane.daemon
    found.paneID = pane.pane
    found.keyboardUnlessMovedSince = moves
    return .focusWaits(found)
  }

  /// Moves the keyboard, unless it carries a count somebody has moved the keyboard since. A move
  /// by hand without one is counted by its caller. A pane in a closed window is not reached until
  /// the shell opens the window.
  private func move(to pane: PaneKey, since: UInt64?) {
    if let since, since != moves { return }
    let from = windows[place] ?? "window-1"
    let to = windows[pane] ?? "window-1"
    var event = Zeno_Event()
    if closedWindows.contains(to), to != from {
      event.reopenWindow.name = to
      event.reopenWindow.show = pane.pane
      if let since { event.reopenWindow.keyboardUnlessMovedSince = since }
      emitted.append(event)
      return
    }
    place = pane
    visited.append(pane)
    guard to != from else { return }
    event.window = to
    event.raiseWindow = Zeno_RaiseWindow()
    if let since { event.raiseWindow.keyboardUnlessMovedSince = since }
    emitted.append(event)
  }
}

// MARK: - the oracle

/// Runs a scenario a step at a time and checks, after each, that the keyboard went nowhere but
/// where the person meant it to be, and that no window came forward that they had left.
@MainActor
private final class FocusOracle {
  let core: KeyboardCore
  private(set) var intent: FocusIntent
  /// Every window that came forward, in order: by a click, or by the shell raising or opening it.
  private var fronts: [String]
  private var checkedMoves = 0
  private var checkedFronts = 0
  private let previousOpen: ((Core.WindowAsked) -> Void)?
  private var standIns: [StandIn] = []

  init(core: KeyboardCore, start: FocusPlace, otherWindows: [String] = []) {
    self.core = core
    intent = FocusIntent(start: start)
    fronts = [start.window]
    checkedFronts = 1
    previousOpen = Core.openWindowAsked
    Windows.forgetAll()
    for name in [start.window] + otherWindows {
      let window = StandIn(name)
      Windows.register(window)
      standIns.append(window)
    }
    seam(core)
    Core.openWindowAsked = { [unowned self] asked in
      fronts.append(asked.name)
      core.opened(showing: PaneKey(daemon: "local", pane: asked.show))
    }
  }

  func finish() {
    core.releaseAll()
    Core.openWindowAsked = previousOpen
    Windows.forgetAll()
  }

  /// A click on a visible pane: the keyboard goes there at once, and its window comes forward.
  func click(_ place: FocusPlace) {
    intent.moveByHand(to: place)
    fronts.append(place.window)
    Core.focus(shownPane: place.pane.pane, daemonID: place.pane.daemon)
    check("click \(place)")
  }

  /// An action whose answer decides where the keyboard goes, landing when `reply` lets it go.
  /// One that waits on its daemon is checked once the core holds it; one that waits its turn in
  /// the window's lane has not reached the core yet.
  func press(_ name: String, waitsOnDaemon: Bool = true, _ act: () -> Void) async
    -> FocusIntent.Ticket
  {
    let ticket = intent.press()
    let before = core.waiting
    act()
    if waitsOnDaemon {
      await until("\(name) waiting on its daemon") { core.waiting > before }
    }
    check("press \(name)")
    return ticket
  }

  /// Lets the held request `kind` go, whose answer would put the keyboard at `place` were nothing
  /// pressed since, and waits for the window's lane to send what was waiting behind it. An answer
  /// that only asks for a closed window to open lands nowhere yet.
  func reply(_ kind: String, for ticket: FocusIntent.Ticket, landingOn place: FocusPlace?) async {
    let before = core.finished(kind)
    if let place { intent.lands(ticket, on: place) }
    core.release(kind)
    await until("the \(kind) being answered") { core.finished(kind) > before }
    await until("the lane sending what waited behind the \(kind)") {
      Core.lanesAreIdle || core.waiting > 0
    }
    check("reply to \(kind)")
  }

  /// Hands the shell the window events the core has sent, which land `ticket` on `place` when
  /// they are what takes the keyboard there.
  func deliverEvents(landing ticket: FocusIntent.Ticket? = nil, on place: FocusPlace? = nil) {
    if let ticket, let place { intent.lands(ticket, on: place) }
    for event in core.takeEvents() { Core.deliver(event) }
    check("deliver window events")
  }

  /// Watches the window registry for raises, which `StandIn` records.
  private func noteRaises() {
    for window in standIns {
      let raises = window.applied.filter { $0 == "raise" }.count
      let seen = raisesSeen[window.name, default: 0]
      for _ in seen..<raises { fronts.append(window.name) }
      raisesSeen[window.name] = raises
    }
  }
  private var raisesSeen: [String: Int] = [:]

  /// Every move and every window brought forward since the last check, against where the person
  /// means the keyboard to be now.
  private func check(_ what: String) {
    noteRaises()
    let expected = intent.expected
    let moved = core.trail.dropFirst(checkedMoves)
    checkedMoves = core.trail.count
    for pane in moved where pane != expected.pane {
      Issue.record(
        "after \(what), the keyboard visited \(pane.pane) while it belonged on \(expected)")
    }
    #expect(core.keyboard == expected.pane, "after \(what), the keyboard is not on \(expected)")
    let raised = fronts.dropFirst(checkedFronts)
    checkedFronts = fronts.count
    for window in raised where window != expected.window {
      Issue.record(
        "after \(what), \(window) came forward while the keyboard belonged on \(expected)")
    }
    if !core.eventsWaiting {
      #expect(fronts.last == expected.window, "after \(what), \(expected.window) is not in front")
    }
  }
}

// MARK: - the scenarios

/// An action the core moves the keyboard for once its daemon answers, and what it reaches.
enum FocusLateAction: String, CaseIterable, CustomTestStringConvertible, Sendable {
  case split = "Split"
  case newTab = "New Tab"
  case asking = "Go to What Is Asking"

  var testDescription: String { rawValue }

  var kind: String {
    switch self {
    case .split: "split"
    case .newTab: "new tab"
    case .asking: "asking"
    }
  }

  @MainActor func act() {
    switch self {
    case .split: Core.split(side: "right")
    case .newTab: Core.createTab()
    case .asking: Core.focusAsking { _ in }
    }
  }
}

/// Which of a reply and a click reaches the core first.
enum FocusReplyOrder: String, CaseIterable, CustomTestStringConvertible, Sendable {
  case replyFirst = "reply before click"
  case clickFirst = "click before reply"

  var testDescription: String { rawValue }
}

/// Where a click lands in a queued pair of steps through the agent list.
enum FocusStepClick: String, CaseIterable, CustomTestStringConvertible, Sendable {
  case none = "no click"
  case beforeFirstLands = "click before the first step lands"
  case beforeSecondLands = "click after the first step lands, before the second"

  var testDescription: String { rawValue }
}

/// Which window a late focus reaches, and whether the shell hears of it before a click.
enum FocusWindowOrder: String, CaseIterable, CustomTestStringConvertible, Sendable {
  case raiseThenClick = "raise before click"
  case clickThenRaise = "click before raise"
  case reopenThenClick = "reopen before click"
  case clickThenReopen = "click before reopen"

  var testDescription: String { rawValue }
  var reopens: Bool { self == .reopenThenClick || self == .clickThenReopen }
  var clickFirst: Bool { self == .clickThenRaise || self == .clickThenReopen }
}

@Suite("the keyboard follows the person across every order replies arrive in", .ownsTheSeam)
@MainActor
struct FocusOrderTests {
  private let a = FocusPlace(pane: PaneKey(daemon: "local", pane: "pane-a"), window: "window-1")
  private let b = FocusPlace(pane: PaneKey(daemon: "local", pane: "pane-b"), window: "window-1")

  @Test(
    "a late answer moves the keyboard only if no click came after its press",
    arguments: FocusLateAction.allCases, FocusReplyOrder.allCases)
  func aLateAnswerYieldsToALaterClick(action: FocusLateAction, order: FocusReplyOrder) async {
    let core = KeyboardCore(keyboard: a.pane, held: [action.kind])
    let oracle = FocusOracle(core: core, start: a)
    defer { oracle.finish() }
    let reached = FocusPlace(
      pane: action == .asking ? core.asking : core.made, window: "window-1")

    let ticket = await oracle.press(action.rawValue) { action.act() }
    switch order {
    case .replyFirst:
      await oracle.reply(action.kind, for: ticket, landingOn: reached)
      oracle.click(b)
    case .clickFirst:
      oracle.click(b)
      await oracle.reply(action.kind, for: ticket, landingOn: reached)
    }
  }

  @Test(
    "a step queued behind one that waits does not step on from a pane clicked meanwhile",
    arguments: FocusStepClick.allCases)
  func aQueuedStepYieldsToAClick(click: FocusStepClick) async {
    let helper = PaneKey(daemon: "remote", pane: "pane-helper")
    let after = PaneKey(daemon: "local", pane: "pane-c")
    let core = KeyboardCore(
      keyboard: a.pane, roster: [a.pane, helper, after, b.pane], waits: [helper],
      held: ["go to pane", "queued step"])
    let oracle = FocusOracle(core: core, start: a)
    defer { oracle.finish() }

    let first = await oracle.press("Step in Roster") {
      #expect(Core.focus(rosterStep: "next"))
    }
    let second = await oracle.press("Step in Roster again", waitsOnDaemon: false) {
      #expect(Core.focus(rosterStep: "next"))
    }

    if click == .beforeFirstLands { oracle.click(b) }
    await oracle.reply(
      "go to pane", for: first, landingOn: FocusPlace(pane: helper, window: "window-1"))
    #expect(core.waiting == 1, "the second step was not sent once the first had landed")
    if click == .beforeSecondLands { oracle.click(b) }
    await oracle.reply(
      "queued step", for: second, landingOn: FocusPlace(pane: after, window: "window-1"))
    #expect(
      core.timeline == [
        "sent go to pane", "answered go to pane", "sent queued step", "answered queued step",
      ],
      "the second step reached the core before the first had landed")
  }

  @Test(
    "a window a late focus raises or reopens comes forward only if no click came after",
    arguments: FocusWindowOrder.allCases)
  func aLateRaiseYieldsToAClick(order: FocusWindowOrder) async {
    let elsewhere = PaneKey(daemon: "local", pane: "pane-elsewhere")
    let window = order.reopens ? "window-3" : "window-2"
    let core = KeyboardCore(
      keyboard: a.pane, waits: [elsewhere], windows: [elsewhere: window],
      closedWindows: order.reopens ? [window] : [], held: ["go to pane"])
    let oracle = FocusOracle(core: core, start: a, otherWindows: order.reopens ? [] : [window])
    defer { oracle.finish() }

    let ticket = await oracle.press("Go to Pane") {
      Core.focus(daemonID: elsewhere.daemon, paneID: elsewhere.pane)
    }
    let there = FocusPlace(pane: elsewhere, window: window)
    await oracle.reply("go to pane", for: ticket, landingOn: order.reopens ? nil : there)
    #expect(core.eventsWaiting, "the core asked for no window to come forward")
    let landing = order.reopens ? ticket : nil
    if order.clickFirst {
      oracle.click(b)
      oracle.deliverEvents(landing: landing, on: there)
    } else {
      oracle.deliverEvents(landing: landing, on: there)
      oracle.click(b)
    }
    if order == .clickThenReopen {
      let dropped = core.sent.filter { if case .notReopened = $0.payload { true } else { false } }
      #expect(dropped.count == 1, "the core was not told the reopen was dropped")
    }
  }

  @Test("the intent is the latest press that has landed, whatever order the landings come in")
  func theIntentFollowsPresses() {
    var intent = FocusIntent(start: a)
    let first = intent.press()
    let second = intent.press()
    intent.lands(second, on: b)
    #expect(intent.expected == b)
    intent.lands(first, on: FocusPlace(pane: PaneKey(daemon: "local", pane: "x"), window: "w"))
    #expect(intent.expected == b, "an earlier press's answer took the keyboard from a later one")
    intent.moveByHand(to: a)
    #expect(intent.expected == a)
  }
}
