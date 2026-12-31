import AppKit
import Testing
import os

@testable import ZenoMac

// Every way a person can rearrange panes, and the request each one becomes.
//
// The seam is recorded rather than crossed, so what these assert on is the message that would
// have reached the core - which is the same message the CLI and an agent will send. A gesture
// wired to the wrong one of these is invisible on screen until you try it: a split that
// resizes, a close that focuses.

/// The divider positions that reached the core since a mark.
private func ratios(_ recorder: RecordingDispatcher, since mark: Int) -> [Zeno_Request] {
  recorder.sent(since: mark) {
    if case .setSplitRatio = $0.payload { true } else { false }
  }
}

@Suite("pane actions cross the seam", .ownsTheSeam)
struct PaneActionTests {
  @MainActor
  @Test("a new tab names neither a pane nor a directory, and means both")
  func aNewTabMeansHere() async {
    // Everything empty is the message a keybinding sends: the pane the keyboard is on, and
    // the directory that pane is in. Both are resolved in the core, so a menu item, the CLI
    // and an agent get the same answer rather than three.
    let recorder = recorder()

    Core.createTab()
    await until("the new tab request") { recorder.requests.count == 1 }

    #expect(recorder.requests.count == 1)
    guard case .createTab(let create) = recorder.requests.first?.payload else {
      Issue.record("a new tab sent \(String(describing: recorder.requests.first?.payload))")
      return
    }
    #expect(create.paneID.isEmpty)
    #expect(create.cwd.isEmpty)
    #expect(create.daemonID.isEmpty)
  }

  @MainActor
  @Test("evening out a tab names no pane, so it means the keyboard's tab")
  func equalizeMeansHere() async {
    let keyboard = PaneKey(daemon: "laptop", pane: "p1")
    let recorder = seam(
      RecordingDispatcher { request in
        if case .readWindow = request.payload { windowShowing(keyboard: keyboard) } else { nil }
      })

    Core.equalizePanes()

    await settled()
    guard case .equalizePanes(let even) = recorder.requests.last?.payload else {
      Issue.record("expected an EqualizePanes, got \(recorder.requests.map(\.payload))")
      return
    }
    // Named before it leaves the main thread, so a tab shown while it waits is not evened out.
    #expect(even.daemonID == keyboard.daemon)
    #expect(even.paneID == keyboard.pane)
    #expect(even.scope.isEmpty)
  }

  @MainActor
  @Test("Select Pane Asking is greyed out while the core says nothing asks, asking it nothing")
  func theAskingItemFollowsWhatTheCoreSaid() {
    let asking = #selector(ZenoWindow.focusPaneAsking(_:))
    let core = seam(RecordingDispatcher())
    defer { Core.deliver(askingChanged(true)) }

    Core.deliver(askingChanged(false))
    #expect(!ZenoWindow.isAvailable(asking))
    Core.deliver(askingChanged(true))
    #expect(ZenoWindow.isAvailable(asking))
    #expect(ZenoWindow.isAvailable(#selector(ZenoWindow.zoomPane(_:))))
    #expect(core.requests.isEmpty, "validating a menu item asked the core something")
  }

  @MainActor
  @Test("Compact Agent in the menu bar follows the keyboard pane's row, asking the core nothing")
  func theCompactItemFollowsTheKeyboardsPane() {
    let compact = #selector(ZenoWindow.compactAgent(_:))
    let core = seam(RecordingDispatcher())
    let pane = PaneKey(daemon: "laptop", pane: "p1w3r07bsd")

    #expect(!ZenoWindow.isAvailable(compact), "no pane has the keyboard")
    #expect(
      !ZenoWindow.isAvailable(
        compact, keyboard: Roster.Pane(key: pane, label: "shell", onScreen: true)))
    #expect(
      ZenoWindow.isAvailable(
        compact,
        keyboard: Roster.Pane(key: pane, label: "claude", onScreen: true, compactable: true)))
    #expect(core.requests.isEmpty, "validating a menu item asked the core something")
  }

  @MainActor
  @Test("Restart Agent in the menu bar is offered only where the keyboard's pane can resume")
  func theRestartItemFollowsTheKeyboardsPane() {
    let restart = #selector(ZenoWindow.restartAgent(_:))
    let core = seam(RecordingDispatcher())
    let pane = PaneKey(daemon: "laptop", pane: "p1w3r07bsd")

    #expect(!ZenoWindow.isAvailable(restart), "no pane has the keyboard")
    #expect(
      !ZenoWindow.isAvailable(
        restart, keyboard: Roster.Pane(key: pane, label: "claude", onScreen: true)))
    #expect(
      ZenoWindow.isAvailable(
        restart,
        keyboard: Roster.Pane(
          key: pane, label: "claude", onScreen: true, resumesAs: "claude --resume s-1")))
    #expect(core.requests.isEmpty, "validating a menu item asked the core something")
  }

  @MainActor
  @Test(
    "the items that restart a pane's type are offered only where the type runs code",
    arguments: [
      #selector(ZenoWindow.restartPaneType(_:)), #selector(ZenoWindow.startPaneTypeOver(_:)),
    ])
  func theTypeItemsFollowTheKeyboardsPane(item: Selector) {
    let core = seam(RecordingDispatcher())
    let pane = PaneKey(daemon: "laptop", pane: "p1w3r07bsd")

    #expect(!ZenoWindow.isAvailable(item), "no pane has the keyboard")
    #expect(
      !ZenoWindow.isAvailable(
        item, keyboard: Roster.Pane(key: pane, label: "shell", onScreen: true)))
    #expect(
      ZenoWindow.isAvailable(
        item,
        keyboard: Roster.Pane(key: pane, label: "editor", onScreen: true, typeRestarts: true)))
    #expect(core.requests.isEmpty, "validating a menu item asked the core something")
  }

  @MainActor
  @Test("Compact Agent from the menu bar names no pane, so it means the keyboard's")
  func compactMeansHere() async {
    let keyboard = PaneKey(daemon: "laptop", pane: "p1")
    let recorder = seam(
      RecordingDispatcher { request in
        if case .readWindow = request.payload { windowShowing(keyboard: keyboard) } else { nil }
      })

    Core.compactPane()

    await settled()
    guard case .compactPane(let compact) = recorder.requests.last?.payload else {
      Issue.record("expected a CompactPane, got \(recorder.requests.map(\.payload))")
      return
    }
    // Named before it leaves the main thread, so a pane selected while it waits is not compacted.
    #expect(compact.daemonID == keyboard.daemon)
    #expect(compact.paneID == keyboard.pane)
    #expect(compact.focus.isEmpty)
  }

  @MainActor
  @Test("clicking a pane asks for the keyboard rather than taking it")
  func aClickIsARequest() {
    // Which pane the keyboard feeds is the core's answer, so a click asks and the view that
    // comes back moves the responder. A view that focused itself would disagree with the core
    // the moment the core refused - and then keystrokes would go somewhere else than the
    // ring says.
    let recorder = recorder()
    let started = TabView(
      frame: NSRect(x: 0, y: 0, width: 400, height: 300), surfaces: paneSurfaces())
    let key = PaneKey(daemon: "devenv", pane: "w1:p1")
    started.apply(
      WindowContents(
        tab: "w1:t1",
        tree: .pane(.init(daemon: "devenv", paneID: "w1:p1", linkSocketPath: "/tmp/a.sock")),
        keyboard: key))
    let before = recorder.requests.count

    started.chrome(for: key)?.content.view.mouseDown(with: click())

    let sent = recorder.sent(since: before) {
      if case .focusPane = $0.payload { true } else { false }
    }
    #expect(sent.map { $0.focusPane.paneID } == ["w1:p1"])
    // And it says which `w1:p1`. Both daemons hand out that id, so a click that named only
    // the pane would be answered by whichever machine the core searched first - which is a
    // keyboard landing on the wrong machine, silently.
    #expect(sent.map { $0.focusPane.daemonID } == ["devenv"])
  }

  @MainActor
  @Test("a divider in a zoomed split names the drawn path and the tab, with no daemon")
  func aDragAcrossMachinesNamesTheTab() async throws {
    let recorder = recorder()
    let tab = TabView(frame: NSRect(x: 0, y: 0, width: 400, height: 300), surfaces: paneSurfaces())
    tab.apply(
      WindowContents(
        tab: "w1:t1",
        tree: .split(
          axis: .columns, ratio: 0.5,
          first: .pane(.init(daemon: "local", paneID: "w1:p1", linkSocketPath: "/tmp/a.sock")),
          second: .pane(.init(daemon: "devenv", paneID: "w1:p2", linkSocketPath: "/tmp/b.sock"))),
        keyboard: PaneKey(daemon: "local", pane: "w1:p1"), zoomedCount: 2, tabTileCount: 3,
        zoomedPaneIDs: ["w1:p1", "w1:p2"]))
    let before = recorder.requests.count

    tab.layoutSubtreeIfNeeded()
    #expect(tab.onScreen.map(\.pane).sorted() == ["w1:p1", "w1:p2"])
    let divider = try #require(tab.subviews.compactMap { $0 as? DividerView }.first)
    divider.onDrag?(0.3)

    // Awaited, because a divider position leaves on a background queue rather than inline -
    // that is what keeps a drag from stalling the main thread once per frame.
    await until("the divider position to reach the core") {
      !ratios(recorder, since: before).isEmpty
    }
    let sent = ratios(recorder, since: before)
    #expect(sent.map { $0.setSplitRatio.daemonID } == [""])
    #expect(sent.map { $0.setSplitRatio.tabID } == ["w1:t1"])
    #expect(sent.map { $0.setSplitRatio.path } == [[]])
  }

  @MainActor
  @Test("a split names the side the new pane lands on")
  func aSplitAsksForASide() async {
    // All four, and the shell cannot tell which of them its daemon can do in one request:
    // that belongs in the core rather than in a menu item.
    let recorder = recorder()

    Core.split(side: "right")
    Core.split(side: "down")
    Core.split(side: "left")
    Core.split(side: "up")
    await until("all four split requests") { recorder.requests.count == 4 }

    #expect(recorder.requests.map { $0.splitPane.side } == ["right", "down", "left", "up"])
    // Empty means the pane the keyboard feeds, which is what a keybinding means. A menu that
    // named a pane would be naming one it had to track.
    #expect(recorder.requests.allSatisfy { $0.splitPane.paneID.isEmpty })
    // Zero is the daemon's own default share, which is what a keybinding wants.
    #expect(recorder.requests.allSatisfy { $0.splitPane.ratio == 0 })
  }

  @MainActor
  @Test("dragging a divider names it by the turns down to it")
  func aDragCarriesThePath() async {
    // A divider has no id - it is a position in a shape that changes under it - so the path
    // is the whole address. A wrong one silently resizes a different split.
    let recorder = recorder()
    let before = recorder.requests.count

    // Handed the recorder rather than left to find it. `Core.dispatcher` is one global that
    // every test here swaps, and this send is answered on another thread - so a sender that
    // read the global would deliver into whichever test got there next.
    SplitRatioSender(dispatcher: recorder)
      .send(tab: "w1:t1", path: [true, false], ratio: 0.25)

    await until("the divider position to reach the core") {
      !ratios(recorder, since: before).isEmpty
    }
    let sent = ratios(recorder, since: before)
    #expect(sent.count == 1)
    #expect(sent[0].setSplitRatio.tabID == "w1:t1")
    #expect(sent[0].setSplitRatio.path == [true, false])
    #expect(abs(sent[0].setSplitRatio.ratio - 0.25) < 0.001)
  }

  @MainActor
  @Test("a drag sends the position the pointer reached, not every one it passed")
  func aDragCoalescesBehindTheRoundTrip() async {
    // The reason this request leaves through a sender at all. A drag produces about a hundred
    // mouse-moved events a second and each send is a round trip, so sending them one after
    // another queues the gesture behind itself and the divider lags the pointer. One in flight,
    // the latest position remembered, and everything asked for while a request was out
    // collapses into the position the pointer is at now.
    let recorder = recorder()
    let sender = SplitRatioSender(dispatcher: recorder)
    let before = recorder.requests.count

    for ratio in [0.3, 0.4, 0.5, 0.6, 0.7] {
      sender.send(tab: "w1:t1", path: [], ratio: ratio)
    }

    // Two rather than five: the first goes straight out, and the four asked for while it was
    // out become one carrying the last of them.
    await until("the drag to run out of positions to send") {
      ratios(recorder, since: before).count >= 2
    }
    let sent = ratios(recorder, since: before)
    #expect(sent.count == 2)
    // Never an abandoned position. Whatever else is dropped, where the pointer ended up is
    // where the divider has to be, or a gesture ends somewhere the user did not leave it.
    #expect(sent.last.map { abs($0.setSplitRatio.ratio - 0.7) < 0.001 } == true)
  }

  @MainActor
  @Test("a divider position the core refuses beeps, once for a run of refusals")
  func aRefusedDividerBeeps() async {
    let failure = {
      var failure = Zeno_Failure()
      failure.reason = "the tab's tree has no split at [First]"
      return failure
    }()
    let recorder = RecordingDispatcher(answering: { _ in .failure(failure) })
    let sender = SplitRatioSender(dispatcher: recorder)
    var beeps = 0
    var answered = 0
    sender.onRefused = { beeps += 1 }
    sender.onAnswered = { answered += 1 }

    sender.send(tab: "w1:t1", path: [true], ratio: 0.3)
    await until("the first position to be answered") { answered >= 1 }
    sender.send(tab: "w1:t1", path: [true], ratio: 0.4)
    await until("the second position to be answered") { answered >= 2 }

    #expect(beeps == 1)
  }

  @MainActor
  @Test("stepping the keyboard asks for a direction, not a pane")
  func steppingIsResolvedByTheCore() {
    // The shell does not get to decide what is next: the order is the tab's tree, which is
    // daemon truth. A shell that picked would also have to agree with the CLI about what
    // "next" means, and nothing would make it.
    let recorder = recorder()

    Core.focus(step: "next")
    Core.focus(step: "previous")

    #expect(recorder.requests.map { $0.focusRelative.direction } == ["next", "previous"])
  }

  @MainActor
  @Test("every direction the core knows is a word the shell can send")
  func everyDirectionCrossesTheSeam() {
    // The core refuses a direction it does not know, by name, and a refused focus is a dead
    // key - the failure this project has spent the most time on. Asserted as the words rather
    // than a count so that a spelling drifting on one side shows up here.
    let recorder = recorder()

    for direction in ["next", "previous", "left", "right", "up", "down"] {
      Core.focus(step: direction)
    }

    #expect(
      recorder.requests.map { $0.focusRelative.direction }
        == ["next", "previous", "left", "right", "up", "down"])
  }
}

@Suite("the menu is where a macOS keybinding lives", .ownsTheSeam, .serialized)
struct AppMenuTests {
  /// What the core publishes, as it publishes it.
  ///
  /// A fixture rather than the core's own answer, because these test the translation and not
  /// the policy: which chord each action ships on is the core's, pinned in
  /// `corpus/conformance/bindings.json`. What is checked here is that a published binding
  /// becomes a menu item AppKit will actually dispatch.
  ///
  /// Drift between the two lists - an action the core has and this shell does not - is caught
  /// against the core's own answer, by `everyBoundChordIsAKeyEquivalent`.
  static let published: [Core.Binding] = [
    Core.Binding(action: "new_tab", key: "KeyT", modifiers: ["super"]),
    Core.Binding(action: "split_right", key: "KeyD", modifiers: ["super"]),
    Core.Binding(action: "split_down", key: "KeyD", modifiers: ["shift", "super"]),
    Core.Binding(action: "close_pane", key: "KeyW", modifiers: ["super"]),
    Core.Binding(action: "next_pane", key: "BracketRight", modifiers: ["super"]),
    Core.Binding(action: "previous_pane", key: "BracketLeft", modifiers: ["super"]),
    Core.Binding(action: "focus_left", key: "ArrowLeft", modifiers: ["alt", "super"]),
    Core.Binding(action: "focus_right", key: "ArrowRight", modifiers: ["alt", "super"]),
    Core.Binding(action: "focus_up", key: "ArrowUp", modifiers: ["alt", "super"]),
    Core.Binding(action: "focus_down", key: "ArrowDown", modifiers: ["alt", "super"]),
    Core.Binding(
      action: "resize_left", key: "ArrowLeft", modifiers: ["shift", "control", "super"]),
    Core.Binding(
      action: "resize_right", key: "ArrowRight", modifiers: ["shift", "control", "super"]),
    Core.Binding(action: "resize_up", key: "ArrowUp", modifiers: ["shift", "control", "super"]),
    Core.Binding(
      action: "resize_down", key: "ArrowDown", modifiers: ["shift", "control", "super"]),
    Core.Binding(action: "zoom", key: "Enter", modifiers: ["shift", "super"]),
  ]

  @MainActor
  @Test("every published action becomes an item something can carry out")
  func paneItemsAreWired() {
    // A menu item whose target does not implement its selector renders grayed out and does
    // nothing, and the compiler has nothing to say about it.
    let items = AppMenu.paneItems(AppMenuTests.published)
    #expect(items.count == AppMenuTests.published.count)
    for item in items {
      #expect(!item.key.isEmpty)
      #expect(item.modifiers.contains(.command))
      #expect(ZenoWindow.instancesRespond(to: item.action))
    }
    // And no two items are the same action or the same chord. Four directional items written
    // one after another is exactly where a copy-paste points two titles at one selector, and
    // the symptom is a key that quietly moves the wrong way rather than one that does nothing.
    let actions = Set(items.map { NSStringFromSelector($0.action) })
    #expect(actions.count == items.count)
    let chords = Set(items.map { "\($0.modifiers.rawValue):\($0.key)" })
    #expect(chords.count == items.count)
  }

  @MainActor
  @Test("every chord the core binds is a key equivalent in the menu")
  func everyBoundChordIsAKeyEquivalent() throws {
    // The core's own answer rather than the fixture above, because this is the guarantee that
    // keeps a chord from the pane: the core hands a pane every key that reaches it, and none
    // of its window actions is in the pane's keymap (`keymap.rs`, `KeymapAction`). On macOS the
    // menu takes a chord before any view sees it, so a bound action with no key equivalent
    // here would be typed into the program instead.
    let bound = Core.bindings().filter { !$0.key.isEmpty }
    try #require(bound.contains { $0.action == "split_right" }, "the core published no chords")

    var items: [String: NSMenuItem] = [:]
    func collect(_ menu: NSMenu) {
      for item in menu.items {
        if let name = item.representedObject as? String { items[name] = item }
        if let submenu = item.submenu { collect(submenu) }
      }
    }
    collect(AppMenu.build(target: ZenoWindow.self, bindings: Core.bindings()))

    for binding in bound {
      let chord = "\(binding.modifiers.joined(separator: "+"))+\(binding.key)"
      let item = items[binding.action]
      #expect(item != nil, "\(binding.action) is bound to \(chord) and has no menu item")
      #expect(
        menuKeyEquivalent(forKeyNamed: binding.key) != nil,
        "\(binding.action)'s \(chord) has no key equivalent AppKit can express")
      // A text field's action is matched by the field, and has to leave its chord to a pane
      // whenever no such field holds the keyboard. A URL canvas's is matched by the core.
      if binding.hasNoKeyEquivalent {
        #expect(item?.keyEquivalent == "", "\(binding.action) would take \(chord) from a pane")
        continue
      }
      #expect(item?.keyEquivalent == menuKeyEquivalent(forKeyNamed: binding.key), "\(chord)")
      #expect(item?.keyEquivalentModifierMask == menuModifiers(binding.modifiers), "\(chord)")
    }
  }

  @MainActor
  @Test("every bindable menu and omni bar action has an ID from the keymap")
  func bindableMenuAndOmniBarActionsHaveIDs() throws {
    let bindings = Core.bindings()
    let ids = Set(bindings.map { "core.\($0.shortAction)" })
    try #require(ids.contains("core.split_down"))
    for item in AppMenu.paneItems(bindings) where item.group != .plugins {
      #expect(ids.contains("core.\(item.name)"))
    }
    let actions = OmniBar.offered(bindings: bindings, machines: ["local", "build"]) { _, _ in true }
    try #require(actions.contains { $0.offered.split?.daemon == "build" })
    for action in actions {
      #expect(ids.contains(action.offered.actionID))
    }
    for side in [DropSide.right, .down, .left, .up] {
      let entries = ContextMenuModel.pane(
        machines: ["local", "build"], splitSide: side, hasSelection: false, canPaste: false)
      let menu = ContextMenu.build(entries, subject: [:]) { _ in }
      let machines = try #require(
        menu.item(withTitle: "Split \(side.rawValue.capitalized)")?.submenu)
      #expect(machines.items.count == 2)
      for item in machines.items {
        let name = try #require(BoundAction.name(of: item))
        #expect(ids.contains("core.\(name)"))
      }
    }
  }

  @MainActor
  @Test("the two ways out of Zeno sit together, and only one of them has a chord")
  func quittingIsAPair() {
    // The choice the card asked to be made visible. Leaving sessions running has always been
    // the behaviour and was never said anywhere, so nobody could rely on it and nobody could
    // ask for the other thing.
    let menu = AppMenu.build(
      target: ZenoWindow.self,
      bindings: AppMenuTests.published + [
        Core.Binding(action: "quit_and_close_sessions", key: "", modifiers: [])
      ])
    let app = menu.items.first?.submenu
    let titles = app?.items.map(\.title) ?? []

    #expect(titles == ["Quit Zeno, Leaving Sessions Running", "Quit Zeno and Close Sessions…"])
    // ⌘Q stays on the one that costs nothing. The destructive item ships unbound, because the
    // reflex it exists to interrupt is a keystroke.
    #expect(app?.items.first?.keyEquivalent == "q")
    #expect(app?.items.last?.keyEquivalent == "")
    // And the ellipsis is a promise: it asks before it does anything.
    #expect(app?.items.last?.title.hasSuffix("…") == true)
  }

  @MainActor
  @Test("upgrading sits above the two ways out, which stay last as the platform puts them")
  func upgradingSitsAboveQuitting() {
    let menu = AppMenu.build(
      target: ZenoWindow.self,
      bindings: AppMenuTests.published + [
        Core.Binding(action: "quit_and_close_sessions", key: "", modifiers: []),
        Core.Binding(action: "upgrade_zeno", key: "", modifiers: []),
      ])
    let titles = menu.items.first?.submenu?.items.map(\.title) ?? []

    #expect(
      titles == [
        "Upgrade Zeno", "", "Quit Zeno, Leaving Sessions Running",
        "Quit Zeno and Close Sessions…",
      ])
  }

  @MainActor
  @Test("Help offers the tour under one name, whether it starts or goes on")
  func helpOffersStartZenoTour() throws {
    let menu = AppMenu.build(
      target: ZenoWindow.self,
      bindings: [
        Core.Binding(action: "set_up_zeno", key: "", modifiers: []),
        Core.Binding(action: "show_shortcuts", key: "Slash", modifiers: ["super"]),
      ])
    let help = try #require(menu.items.first { $0.submenu?.title == "Help" }?.submenu)
    #expect(help.items.map(\.title) == ["Set Up Zeno…", "Zeno Tour", "Zeno Shortcuts"])
    let tour = help.items[1]
    #expect(tour.action == #selector(ZenoWindow.runBoundPluginAction(_:)))
    #expect(tour.representedObject as? String == "tour.start")
    #expect(tour.keyEquivalent.isEmpty)
  }

  @MainActor
  @Test("a bound plugin action runs from a menu click, and not from a held-down key")
  func boundPluginActionFromAMenuClick() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer(installAsCurrent: false)
    let recording = recorder()
    let zeno = ZenoWindow(renderer: renderer, executable: "/unused")
    zeno.opened(as: "window-menu-click")
    defer {
      Windows.remove(zeno)
      zeno.window.delegate = nil
      zeno.window.close()
    }
    let item = NSMenuItem(
      title: "Zeno Tour", action: #selector(ZenoWindow.runBoundPluginAction(_:)),
      keyEquivalent: "")
    item.representedObject = "tour.start"
    let mark = recording.requests.count
    let tours = {
      recording.sent(since: mark) {
        if case .runAction(let run) = $0.payload { return run.action == "tour.start" }
        return false
      }.count
    }
    // Reading `isARepeat` from this event raises, and AppKit swallowed that, so a click on the
    // Help menu's item did nothing at all.
    let click = try #require(
      NSEvent.mouseEvent(
        with: .leftMouseUp, location: .zero, modifierFlags: [], timestamp: 0,
        windowNumber: zeno.window.windowNumber, context: nil, eventNumber: 0, clickCount: 1,
        pressure: 0))
    let key = { (held: Bool) in
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0,
        windowNumber: zeno.window.windowNumber, context: nil, characters: "t",
        charactersIgnoringModifiers: "t", isARepeat: held, keyCode: 17)
    }

    zeno.runBoundPluginAction(item, during: click)
    await until("a menu click to run tour.start") { tours() == 1 }

    zeno.runBoundPluginAction(item, during: try #require(key(true)))
    zeno.runBoundPluginAction(item, during: nil)
    await until("an event-less pick to run tour.start") { tours() == 2 }

    zeno.runBoundPluginAction(item, during: try #require(key(false)))
    await until("a chord to run tour.start") { tours() == 3 }
    await settled()
    #expect(tours() == 3, "a held-down chord ran the action again")

    let args = #"{"minutes":20}"#
    let binding = Core.Binding(
      action: "wake.snooze", key: "KeyT", modifiers: ["super"], argsJSON: args)
    item.representedObject = binding
    zeno.runBoundPluginAction(item, during: click)
    await until("the configured arguments to reach the plugin") {
      recording.sent(since: mark) {
        if case .runAction(let run) = $0.payload {
          return run.action == "wake.snooze" && run.argsJson == args
        }
        return false
      }.count == 1
    }
  }

  @MainActor
  @Test("a window stops shrinking at the smallest size, and one placed smaller gets that size")
  func smallestWindow() throws {
    _ = NSApplication.shared
    _ = recorder()
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    defer {
      zeno.window.delegate = nil
      zeno.window.close()
    }
    let smallest = ZenoWindow.smallestSizePoints
    #expect(zeno.window.minSize == smallest)
    #expect(SidebarModel.widths(in: smallest.width).sidebar == SidebarModel.width)

    zeno.place(at: NSRect(x: 40, y: 300, width: 100, height: 80), fullScreen: false)
    #expect(zeno.window.frame.size == smallest)
  }

  @MainActor
  @Test("a frame too small to use grows down and right, and stays on its screen")
  func growingASmallFrame() {
    let screens = [
      NSRect(x: 0, y: 0, width: 1440, height: 900), NSRect(x: 1440, y: 0, width: 1000, height: 800),
    ]
    func grown(_ x: CGFloat, _ y: CGFloat, _ width: CGFloat, _ height: CGFloat) -> NSRect {
      ZenoWindow.atLeastSmallest(
        NSRect(x: x, y: y, width: width, height: height), screens: screens)
    }
    #expect(grown(10, 20, 720, 850) == NSRect(x: 10, y: 20, width: 720, height: 850))
    #expect(grown(100, 500, 100, 80) == NSRect(x: 100, y: 280, width: 480, height: 300))
    #expect(grown(100, 500, 100, 400) == NSRect(x: 100, y: 500, width: 480, height: 400))
    #expect(grown(2400, 0, 100, 80) == NSRect(x: 1960, y: 0, width: 480, height: 300))
  }

  @MainActor
  @Test("a window opening reports only its own frame, and a closed one stops listening")
  func openingWindowReportsOnlyItsOwnFrame() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer(installAsCurrent: false)
    let recording = recorder()
    let previousWindow = Core.windowInFront
    let front = ZenoWindow(renderer: renderer, executable: "/unused")
    front.opened(as: "window-front")
    Windows.cameToTheFront(front)
    let opening = ZenoWindow(renderer: renderer, executable: "/unused")
    defer {
      for zeno in [front, opening] {
        Windows.remove(zeno)
        zeno.window.delegate = nil
        zeno.window.close()
      }
      Core.windowInFront = previousWindow
    }
    let mark = recording.requests.count
    let frames = {
      recording.sent(since: mark) {
        if case .setWindowFrame = $0.payload { true } else { false }
      }
    }

    // AppKit moves a window it is still building, before the core has named it. Unnamed, the
    // report would be addressed to the window in front and overwrite its saved frame.
    opening.window.setFrame(NSRect(x: 40, y: 40, width: 960, height: 600), display: false)
    opening.windowDidMove(Notification(name: NSWindow.didMoveNotification))
    opening.windowDidResize(Notification(name: NSWindow.didResizeNotification))
    opening.opened(as: "window-opening")
    await settled()
    #expect(frames().isEmpty, "a window off screen reported a frame")

    opening.show()
    await until("the opened window's frame") { !frames().isEmpty }
    await settled()
    #expect(frames().map(\.window).allSatisfy { $0 == "window-opening" })

    opening.window.performClose(nil)
    #expect(opening.window.delegate == nil, "a closed window still hears about its screen")

    // The launch's window is on screen before the core answers with its name, and says where
    // it opened once it has one.
    let launching = ZenoWindow(renderer: renderer, executable: "/unused")
    defer {
      Windows.remove(launching)
      launching.window.delegate = nil
      launching.window.close()
    }
    let launchMark = recording.requests.count
    let launchFrames = {
      recording.sent(since: launchMark) {
        if case .setWindowFrame = $0.payload { true } else { false }
      }
    }
    launching.show()
    await settled()
    #expect(launchFrames().isEmpty, "a window with no name reported a frame")
    launching.opened(as: "window-launch")
    await until("the launch window's frame") { !launchFrames().isEmpty }
    #expect(launchFrames().map(\.window) == ["window-launch"])
  }

  @MainActor
  @Test("SetupSheet dismisses completely before running startTour")
  func startTourRunsAfterSheetDismissal() async {
    _ = NSApplication.shared
    let parent = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 600),
      styleMask: [.titled], backing: .buffered, defer: false)
    parent.isReleasedWhenClosed = false
    defer {
      if SetupSheet.shared.isPresented {
        SetupSheet.shared.finish(startTour: false)
      }
      parent.close()
    }

    var startedAfterDismissal = false
    var ranCount = 0
    let opened = SetupSheet.open(
      over: parent,
      tourAvailable: { true },
      startTour: {
        ranCount += 1
        startedAfterDismissal = !SetupSheet.shared.isPresented && parent.attachedSheet == nil
      })
    #expect(opened)
    #expect(SetupSheet.shared.isPresented)
    #expect(ranCount == 0)

    SetupSheet.shared.finish(startTour: true)
    await until("setup sheet runs startTour after dismissal") { ranCount == 1 }
    #expect(startedAfterDismissal)
    #expect(!SetupSheet.shared.isPresented)
    #expect(parent.attachedSheet == nil)
  }

  /// The Edit menu's own items go to whatever holds the keyboard. Select All is the window's, so
  /// a sheet that turns off the window's actions has to leave it on.
  @MainActor
  @Test(
    "the keys that edit text work in a sheet's field",
    arguments: ["Undo", "Redo", "Cut", "Copy", "Paste", "Select All"])
  func editingInASheet(title: String) throws {
    _ = NSApplication.shared
    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    zeno.opened(as: "window-sheet-edit-test")
    defer {
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }
    let bindings = [Core.Binding(action: "select_all", key: "KeyA", modifiers: ["super"])]
    let items = AppMenu.build(target: zeno, bindings: bindings).items
      .compactMap(\.submenu).flatMap(\.items)
    let item = try #require(items.first { $0.title == title })

    RenameSheet.ask(on: zeno.window, subject: "pane", current: "otter") { _ in }
    let sheet = try #require(zeno.window.attachedSheet)
    defer { zeno.window.endSheet(sheet) }
    let editor = try #require(sheet.firstResponder as? NSText)

    if title == "Select All" {
      #expect(item.target === zeno)
      #expect(zeno.validateMenuItem(item))
      editor.selectedRange = NSRange(location: 0, length: 0)
      zeno.selectAllInPane(item)
      #expect(editor.selectedRange == NSRange(location: 0, length: 5))
    } else {
      #expect(item.target !== zeno, "a sheet turns off what the window validates")
    }
  }

  @MainActor
  @Test("a sheet turns off the actions on what is under it, and only those")
  func actionsUnderASheet() async throws {
    _ = NSApplication.shared
    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    zeno.opened(as: "window-sheet-test")
    defer {
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }
    func isOn(_ action: Selector) -> Bool {
      zeno.validateMenuItem(NSMenuItem(title: "", action: action, keyEquivalent: ""))
    }
    let covered = [
      #selector(ZenoWindow.closePane(_:)), #selector(ZenoWindow.closeTab(_:)),
      #selector(ZenoWindow.closeWindow(_:)), #selector(ZenoWindow.renamePane(_:)),
      #selector(ZenoWindow.showOmniBar(_:)), #selector(ZenoWindow.splitRight(_:)),
    ]
    #expect(covered.allSatisfy(isOn))

    RenameSheet.ask(on: zeno.window, subject: "pane", current: "") { _ in }
    #expect(covered.filter(isOn).isEmpty)
    let submenus: [any NSMenuItemValidation] = [
      MoveTabMenu.shared, HiddenPanesMenu.shared, RecentlyClosedMenu.shared,
      ConversationsMenuItem(title: "") {},
    ]
    let picked = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    Core.windowInFront = zeno.name
    #expect(submenus.filter { $0.validateMenuItem(picked) }.isEmpty)
    #expect(isOn(#selector(ZenoWindow.newWindow(_:))))
    #expect(isOn(#selector(ZenoWindow.reloadConfig(_:))))

    let sheet = try #require(zeno.window.attachedSheet)
    let selectAll = #selector(ZenoWindow.selectAllInPane(_:))
    sheet.makeFirstResponder(nil)
    #expect(!isOn(selectAll), "with no field in use it would select in the pane behind")
    zeno.window.endSheet(sheet)
    await until("the sheet closes") { zeno.window.attachedSheet == nil }
    #expect(covered.allSatisfy(isOn))
    Core.windowInFront = zeno.name
    #expect(submenus.allSatisfy { $0.validateMenuItem(picked) })

    let pane = PaneKey(daemon: "laptop", pane: "p1")
    let holding = Roster(
      tabs: [
        Roster.Tab(
          id: "t1", place: 1, label: "work", onScreen: true,
          panes: [Roster.Pane(key: pane, label: "alpha · claude", onScreen: true, agent: "claude")])
      ], machines: [], numbering: .panes)
    zeno.apply(holding)
    zeno.close(pane: pane)
    let question = try #require(zeno.window.attachedSheet)
    zeno.close(pane: pane)
    zeno.rename(pane: pane)
    #expect(zeno.window.sheets == [question], "a second question waited behind the first")
    zeno.apply(holding)
    #expect(zeno.window.attachedSheet === question)
    zeno.apply(Roster(tabs: [], hidden: holding.tabs))
    try await Task.sleep(for: ZenoWindow.missingBeforeSheetGoes + .milliseconds(200))
    #expect(zeno.window.attachedSheet === question, "a hidden pane can still be closed")
    zeno.apply(Roster(tabs: [], machines: [], numbering: .panes))
    await until("the question about a pane that has gone closes") { zeno.window.sheets.isEmpty }
  }

  @MainActor
  @Test("Setup and global tour dispatch honor plugin availability and modal sheet ordering")
  func tourSetupAndSheetGuards() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer(installAsCurrent: false)
    let tourInstalled = OSAllocatedUnfairLock(initialState: false)
    let recording = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .searchOmniBar:
          let items: [Zeno_OmniBarItem] =
            tourInstalled.withLock({ $0 })
            ? [
              .with {
                $0.pluginAction = .with {
                  $0.id = "tour.start"
                  $0.title = "Start Zeno Tour"
                }
              }
            ]
            : []
          return .omniBarResults(.with { $0.items = items })
        default:
          return nil
        }
      })

    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(renderer: renderer, executable: "/unused")
    zeno.opened(as: "window-tour-test")
    defer {
      if SetupSheet.shared.isPresented {
        SetupSheet.shared.finish(startTour: false)
      }
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }

    let menuItem = NSMenuItem(
      title: "Zeno Tour", action: #selector(ZenoWindow.runBoundPluginAction(_:)),
      keyEquivalent: "")
    menuItem.representedObject = "tour.start"

    // Disabled plugin: Help item is disabled and first-run setup hides Start Zeno Tour.
    #expect(!zeno.validateMenuItem(menuItem))
    #expect(zeno.openSetup())
    #expect(SetupSheet.shared.currentModel?.tourAvailable == false)
    SetupSheet.shared.finish(startTour: false)
    await until("disabled setup sheet closes") {
      !SetupSheet.shared.isPresented && zeno.window.attachedSheet == nil
    }

    // Enabled plugin: Help item enables, first-run setup offers Start Zeno Tour, and a global
    // tour.start binding cannot fire while the sheet is attached.
    tourInstalled.withLock { $0 = true }
    #expect(zeno.validateMenuItem(menuItem))
    #expect(zeno.openSetup())
    #expect(SetupSheet.shared.currentModel?.tourAvailable == true)
    #expect(!zeno.validateMenuItem(menuItem))

    let markDuringSheet = recording.requests.count
    GlobalHotkeys.dispatch(
      "tour.start", frontWindow: { zeno }, isAppActive: true, activate: {},
      toggleQuickTerminal: {})
    await settled()
    let duringSheet = recording.sent(since: markDuringSheet) {
      if case .runAction(let run) = $0.payload { return run.action == "tour.start" }
      return false
    }
    #expect(duringSheet.isEmpty, "global tour.start must not run while a sheet is attached")

    // Choosing Start Zeno Tour dismisses Setup first, then dispatches tour.start.
    SetupSheet.shared.finish(startTour: true)
    await until("setup sheet finishes and dispatches tour.start") {
      !SetupSheet.shared.isPresented
        && zeno.window.attachedSheet == nil
        && recording.sent(since: markDuringSheet) {
          if case .runAction(let run) = $0.payload { return run.action == "tour.start" }
          return false
        }.count == 1
    }

    // Reopening via Help -> Set Up Zeno wires the same availability and Done does not start tour.
    let markHelp = recording.requests.count
    zeno.setUpZeno(nil)
    #expect(SetupSheet.shared.isPresented)
    #expect(SetupSheet.shared.currentModel?.tourAvailable == true)
    SetupSheet.shared.finish(startTour: false)
    await until("help setup sheet closes") {
      !SetupSheet.shared.isPresented && zeno.window.attachedSheet == nil
    }
    await settled()
    let afterDone = recording.sent(since: markHelp) {
      if case .runAction(let run) = $0.payload { return run.action == "tour.start" }
      return false
    }
    #expect(afterDone.isEmpty, "Done/Skip Setup must not start the tour")
  }

  @MainActor
  @Test("the menu's upgrade is the request `zeno upgrade` sends, and hands back a refusal")
  func upgradingIsOneRequest() async {
    let recorder = recorder()

    let upgraded: String? = await withCheckedContinuation { done in
      Core.upgradeZeno { done.resume(returning: $0) }
    }
    #expect(upgraded == nil)
    guard case .upgradeZeno = recorder.requests.last?.payload else {
      Issue.record("an upgrade sent \(String(describing: recorder.requests.last?.payload))")
      return
    }

    var failure = Zeno_Failure()
    failure.reason =
      "Zeno was not upgraded: /Applications/Zeno.app/Contents/Resources/install-release is "
      + "missing or not executable in this bundle."
    let refusing = failure
    _ = seam(RecordingDispatcher(answering: { _ in .failure(refusing) }))
    let refused: String? = await withCheckedContinuation { done in
      Core.upgradeZeno { done.resume(returning: $0) }
    }
    #expect(refused == failure.reason)
  }

  @MainActor
  @Test("the item that ends sessions is not filed under a menu about windows")
  func quittingIsNotInTheWindowMenu() {
    let items = AppMenu.paneItems([
      Core.Binding(action: "quit_and_close_sessions", key: "", modifiers: [])
    ])
    #expect(items.count == 1)
    #expect(items[0].group == .app)
    #expect(ZenoWindow.instancesRespond(to: items[0].action))
  }

  @MainActor
  @Test("a rebound chord moves the menu item, which is what rebinding means on macOS")
  func rebindingMovesTheItem() {
    // The whole point of the menu being built from the core: a config file that moves an
    // action moves its key equivalent, because on macOS the key equivalent is the binding.
    let items = AppMenu.paneItems([
      Core.Binding(action: "split_right", key: "Backslash", modifiers: ["control"])
    ])

    #expect(items.count == 1)
    #expect(items[0].title == "Split Right")
    #expect(items[0].key == "\\")
    #expect(items[0].modifiers == [.control])
  }

  @MainActor
  @Test("an unbound action keeps its item and loses its shortcut")
  func unbindingLeavesTheAction() {
    // Somebody who unbound ⌘W wanted the shortcut back, not the action gone - and a menu is
    // also where you look when you have forgotten what something is called.
    let items = AppMenu.paneItems([Core.Binding(action: "close_pane", key: "", modifiers: [])])

    #expect(items.count == 1)
    #expect(items[0].title == "Close Pane")
    #expect(items[0].key.isEmpty)
  }

  @MainActor
  @Test("an action this shell has never heard of is left out rather than guessed at")
  func anUnknownActionIsSkipped() {
    // A core one version ahead. A menu missing a line is recoverable; a crash at launch is
    // not, and neither is an item pointed at a selector nobody implements.
    let items = AppMenu.paneItems([
      Core.Binding(action: "teleport", key: "KeyT", modifiers: ["super"]),
      Core.Binding(action: "zoom", key: "Enter", modifiers: ["shift", "super"]),
    ])

    #expect(items.map(\.title) == ["Zoom Pane"])
  }

  @MainActor
  @Test("the keys AppKit needs are the ones it gets")
  func keyEquivalentsAreWhatAppKitWants() {
    // AppKit takes a character rather than a key code, and it spells shift as a capital in
    // this field - so a capital here plus .shift in the mask is an item needing shift twice.
    #expect(menuKeyEquivalent(forKeyNamed: "KeyD") == "d")
    #expect(menuKeyEquivalent(forKeyNamed: "Digit1") == "1")
    #expect(menuKeyEquivalent(forKeyNamed: "ArrowLeft") == "\u{F702}")
    #expect(menuKeyEquivalent(forKeyNamed: "Enter") == "\r")
    #expect(menuKeyEquivalent(forKeyNamed: "BracketRight") == "]")
    // No character to put on a menu. An empty key equivalent is an item with no shortcut,
    // which is the honest rendering of a chord AppKit cannot express.
    #expect(menuKeyEquivalent(forKeyNamed: "AudioVolumeUp") == nil)
  }

  @MainActor
  @Test("the menu carries quit, copy, paste and the panes")
  func theMenuBarIsComplete() {
    // Without a menu at all, ⌘V is inert no matter what any view implements and the app
    // cannot be quit normally.
    let menu = AppMenu.build(target: NSApplication.shared, bindings: AppMenuTests.published)

    let titles = menu.items.compactMap { $0.submenu?.items.map(\.title) }.flatMap { $0 }
    #expect(titles.contains("Quit Zeno, Leaving Sessions Running"))
    #expect(titles.contains("Paste"))
    #expect(titles.contains("Split Right"))
    // Copy went missing for as long as a pane's selection was believed to live in the
    // daemon. Reading a terminal's output back out is an hourly need, and without this the
    // answer was retyping it.
    #expect(titles.contains("Copy"))
  }

  @MainActor
  @Test("the Edit menu's items go through the responder chain, but Undo and Redo to the field")
  func editItemsWalkTheChain() {
    // A target here would be whichever object built the menu, and the selection belongs to
    // the focused surface or the text field being typed in. Nil is what makes AppKit walk
    // down to it. Undo and Redo are the exception: the chain's own undo is the window's.
    let menu = AppMenu.build(target: NSApplication.shared, bindings: AppMenuTests.published)
    let edit = menu.items.compactMap(\.submenu).first { $0.title == "Edit" }

    let titles = ["Undo", "Redo", "Cut", "Copy", "Paste"]
    let items = edit?.items.filter { titles.contains($0.title) } ?? []
    #expect(items.map(\.title) == titles)
    #expect(items.prefix(2).allSatisfy { $0.target === TextUndo.shared })
    #expect(items.dropFirst(2).allSatisfy { $0.target == nil })
  }

  @MainActor
  @Test("the Edit menu takes Undo, Redo and Cut only while text is being edited")
  func editMenuGivesUpTextOnlyChords() throws {
    func press(_ characters: String, _ flags: NSEvent.ModifierFlags) throws -> NSEvent {
      try #require(
        NSEvent.keyEvent(
          with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0,
          context: nil, characters: characters, charactersIgnoringModifiers: characters,
          isARepeat: false, keyCode: 0))
    }
    let textOnly = [
      try press("z", .command), try press("Z", [.command, .shift]), try press("x", .command),
    ]
    for event in textOnly {
      #expect(!EditMenu.takes(event, editing: false))
      #expect(EditMenu.takes(event, editing: true))
    }
    // Copy and Paste are a pane's actions as much as a field's.
    #expect(EditMenu.takes(try press("c", .command), editing: false))
    #expect(EditMenu.takes(try press("v", .command), editing: false))
    // A chord that only shares the letter is not one of them.
    #expect(EditMenu.takes(try press("z", [.command, .option]), editing: false))

    let app = NSApplication.shared
    let (before, help, editing) = (app.mainMenu, app.helpMenu, EditMenu.editedText)
    let canvas = EditMenu.editedCanvas
    defer {
      (app.mainMenu, app.helpMenu, EditMenu.editedText) = (before, help, editing)
      EditMenu.editedCanvas = canvas
    }
    AppMenu.install(target: NSObject(), bindings: [])
    EditMenu.editedText = { nil }
    EditMenu.editedCanvas = { nil }
    #expect(app.mainMenu?.performKeyEquivalent(with: try press("x", .command)) == false)
    // A field in a canvas's page is text being edited too.
    let page = NSView()
    EditMenu.editedCanvas = { page }
    #expect(app.mainMenu?.performKeyEquivalent(with: try press("x", .command)) == true)
    EditMenu.editedCanvas = { nil }
    let field = NSTextView()
    EditMenu.editedText = { field }
    #expect(app.mainMenu?.performKeyEquivalent(with: try press("z", .command)) == true)
  }

  @MainActor
  @Test("clear_screen carries the keystroke that asked for it, and a menu pick carries none")
  func clearScreenCarriesItsKey() throws {
    // On the alternate screen the daemon hands that key to the program, as Ghostty does, and it
    // can only if the key arrived with the request. A click on the menu item has no key to hand.
    let recorder = recorder()
    let before = recorder.requests.count
    let press = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: .command, timestamp: 0, windowNumber: 0,
        context: nil, characters: "k", charactersIgnoringModifiers: "k", isARepeat: false,
        keyCode: 0x28))
    let click = try #require(
      NSEvent.mouseEvent(
        with: .leftMouseUp, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, eventNumber: 0, clickCount: 1, pressure: 0))

    Core.perform(.clearScreen, key: press)
    Core.perform(.clearScreen, key: click)
    Core.perform(.resetTerminal, key: nil)

    let sent = recorder.sent(since: before) {
      if case .performOnPane = $0.payload { true } else { false }
    }.map(\.performOnPane)
    try #require(sent.count == 3)
    #expect(sent[0].action == .clear(Zeno_PerformOnPane.ClearScreen()))
    #expect(sent[0].key.key == "KeyK")
    #expect(sent[0].key.modifiers.contains("super"))
    #expect(!sent[1].hasKey, "a click is not a keystroke")
    #expect(sent[2].action == .resetTerminal(Zeno_PerformOnPane.ResetTerminal()))
    #expect(!sent[2].hasKey)
  }

  @MainActor
  @Test("select all goes to a field being typed in, and otherwise to the pane")
  func selectAllGoesToTheFieldBeingTypedIn() {
    // The menu item targets the window, so a field in a sheet or the find bar never heard cmd+A.
    // Asked of the responder rather than by making a field first responder in a window: that
    // starts the input method, whose remote view answers off the main thread and brought the
    // whole suite down in AppKit (kan a_2YAdjxmgM). A text view is what AppKit's field editor is.
    #expect(ZenoWindow.textBeingEdited(by: NSTextView()) != nil, "a field being typed in")
    #expect(ZenoWindow.textBeingEdited(by: NSView()) == nil, "a pane's surface is no field")
    #expect(ZenoWindow.textBeingEdited(by: nil) == nil, "nothing has the keyboard")
  }

  @Test("a bell bounces the Dock once, in the background, and never for a quiet pane")
  func aBellBouncesTheDock() {
    #expect(
      ZenoWindow.bellBouncesDock(rang: true, rangBefore: false, appActive: false, quiet: false))
    #expect(
      !ZenoWindow.bellBouncesDock(rang: true, rangBefore: true, appActive: false, quiet: false))
    #expect(
      !ZenoWindow.bellBouncesDock(rang: true, rangBefore: false, appActive: true, quiet: false))
    #expect(
      !ZenoWindow.bellBouncesDock(rang: true, rangBefore: false, appActive: false, quiet: true))
    #expect(
      !ZenoWindow.bellBouncesDock(rang: true, rangBefore: nil, appActive: false, quiet: false),
      "a window that has just opened is told of a bell that rang before")
  }

  @MainActor
  @Test("a rename sends the name, and an empty one asks for the name to be taken away")
  func renamingSendsWhatWasTyped() async {
    let keyboard = PaneKey(daemon: "laptop", pane: "p1")
    let recorder = seam(
      RecordingDispatcher { request in
        if case .readWindow = request.payload {
          windowShowing(keyboard: keyboard, tab: "t1")
        } else {
          nil
        }
      })
    let before = recorder.requests.count

    Core.renamePane(name: "🔥 payments spike")
    Core.renamePane(name: "")
    Core.renameTab(name: "release")

    await settled()
    let panes = recorder.sent(since: before) {
      if case .renamePane = $0.payload { true } else { false }
    }
    #expect(panes.map { $0.renamePane.name } == ["🔥 payments spike", ""])
    // Naming no pane means the pane the keyboard feeds, the same as every other item here, and
    // the request that leaves names it. A row double-clicked in the list names its pane instead,
    // because it is very often a pane no region is showing.
    #expect(
      panes.allSatisfy {
        $0.renamePane.paneID == keyboard.pane && $0.renamePane.daemonID == keyboard.daemon
      })

    let tabs = recorder.sent(since: before) {
      if case .renameTab = $0.payload { true } else { false }
    }
    #expect(tabs.map { $0.renameTab.name } == ["release"])
    #expect(tabs.map { $0.renameTab.tabID } == ["t1"])
  }

  @MainActor
  @Test("a row double-clicked in the list names its own pane, not whatever has the keyboard")
  func renamingFromTheListNamesItsSubject() async {
    // The rows worth naming are the ones nothing is showing - that is what the list is for -
    // so a rename that meant "the focused pane" would rename the wrong one every time.
    let recorder = recorder()
    let before = recorder.requests.count

    Core.renamePane(name: "flaky test hunt", daemonID: "devenv", paneID: "w1:p7")

    await settled()
    let sent = recorder.sent(since: before) {
      if case .renamePane = $0.payload { true } else { false }
    }
    #expect(sent.map { $0.renamePane.daemonID } == ["devenv"])
    #expect(sent.map { $0.renamePane.paneID } == ["w1:p7"])
  }
}

private func click() -> NSEvent {
  NSEvent.mouseEvent(
    with: .leftMouseDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
    context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
}

private func askingChanged(_ asking: Bool) -> Zeno_Event {
  var changed = Zeno_AskingChanged()
  changed.asking = asking
  var event = Zeno_Event()
  event.askingChanged = changed
  return event
}
