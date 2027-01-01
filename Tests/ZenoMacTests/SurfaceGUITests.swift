import AppKit
import Testing
import WebKit
import os

@testable import ZenoMac
@testable import ZenoRenderer

// What a real libghostty surface does with what Zeno hands it.
//
// Search first: the claim behind find that no other test can reach. The bar draws counts it never computes:
// they come back from libghostty as runtime actions, on libghostty's threads, and reach a
// surface only through `rendererAction`'s routing by the token the surface was created with. A
// mismatch anywhere on that path - an action renamed at a pin bump, a count that never leaves
// the renderer - is a find bar that searches and counts nothing, and every other test here
// replaces the surface with a recording.
//
// Then a shift-drag, which a program can ask to be sent rather than selected with (XTSHIFTESCAPE).
// The daemon honors that in its own mouse encoding; the surface has to agree, or a shift-drag
// both selects text and reaches the program. It reads the request from the pane's own bytes,
// which the bridge writes to it unchanged and a replay restates on attach, so no test that
// replaces the surface can say whether it does.
//
// Then Ghostty's own actions Zeno hands a surface - scrolling, prompt jumps, select all - by
// the action strings libghostty parses, which only a real surface can say it still knows.
//
// Then freeing a surface while its threads wait on the main thread, which froze a window for
// three hours: only a real surface has those threads.
//
// Then a right-click, which opens the pane's menu only when the surface says it left the press
// alone. A surface configured to consume every one opened no menu in any pane through 0.13.0,
// with every test of the menu green against a recording.
//
// Then a plugin's question, which is not a surface but needs a panel on screen to check that
// key presses reach its field.
//
// No test here may need its window to be key. macOS does not activate the process `swift test`
// runs, and while the screen is locked it would activate no other either. A test makes a view the
// first responder and hands the window its events.
//
// Real surfaces: a real runtime, a real command behind a pty, and a Metal layer on a view. Two
// runtimes in one process hang, so the tests share one and take turns.
//
// **Out of the default gate**, for the reason `--contract` is: a Metal layer wants a logged-in
// session, and the gate is not allowed to need one (docs/testing.md). `./dev --contract` sets
// `ZENO_GUI_TESTS` and runs it; without that it skips, and an ordinary gate run lists it as
// skipped so that a reader can tell it exists.

/// Set by `./dev --contract`, which is the tier that has a session to draw in.
private let hasGUISession = ProcessInfo.processInfo.environment["ZENO_GUI_TESTS"] == "1"

@Suite("a real surface", .serialized, .enabled(if: hasGUISession, "needs a logged-in session"))
struct SurfaceGUITests {
  @MainActor
  @Test("counts its matches, steps through them, and says when it has ended")
  func aSearchIsCountedSteppedAndEnded() async throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    // Short-lived on purpose: a command outliving the test is a process left on somebody's
    // machine, and the surface only has to stay alive while this runs.
    //
    // A shell of its own, because libghostty runs a command as `exec -l <command>` under a login
    // shell, so a list of commands is the first one replacing the shell and the rest never
    // running. And the needle is assembled rather than written out, because a command that
    // fails puts its own text on the screen, where a search counts it.
    let surface = try renderer.makeSurface(
      in: view,
      command:
        "/bin/sh -c \"printf '%sdle\\n' nee nee; echo hay; printf '%sdle\\n' nee; sleep 10\"")
    surface.setSize(width: 800, height: 600)
    var reports: [SearchReport] = []
    surface.onSearch = { reports.append($0) }

    // Searched for afresh until it is counted, because the text reaches the surface through its
    // pty some time after the surface exists. A search of an empty screen counts nothing, and
    // asking again for the same needle is not a new search - libghostty answers nothing more.
    try await answered("the three needles to be counted") {
      surface.search(nil)
      surface.search("needle")
      return await polled(within: .milliseconds(250)) { reports.contains(.total(3)) }
    }

    // Stepping selects a match. Which one first is libghostty's business; that a second step
    // moves it is what the bar's next and previous rely on.
    reports.removeAll()
    surface.navigateSearch(next: true)
    try await answered("a step to select a match") { selected(reports) != nil }
    let first = selected(reports)
    reports.removeAll()
    surface.navigateSearch(next: true)
    try await answered("a second step to select another") { selected(reports) != nil }
    #expect(selected(reports) != first)

    // Ending clears both counts, which is what takes a stale count out of the bar.
    reports.removeAll()
    surface.search(nil)
    try await answered("the search to end") {
      reports.contains(.total(nil)) && reports.contains(.selected(nil))
    }
  }
}

extension SurfaceGUITests {
  @MainActor
  @Test("leaves a shift-drag to a program that asked for it, and selects with it otherwise")
  func aShiftDragIsTheProgramsWhenItAsked() async throws {
    #expect(try await shiftDragSelects(programAsked: false))
    #expect(try !(await shiftDragSelects(programAsked: true)))
  }

  /// Zeno names these by Ghostty's action strings, which libghostty parses when they are
  /// asked for. A string renamed at a pin bump would only leave a debug record behind, and the
  /// menu item would do nothing, so each is asked of a real surface here.
  @MainActor
  @Test("performs every one of Ghostty's actions Zeno hands a surface")
  func everySurfaceActionIsOneTheSurfacePerforms() throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    // A screen with nothing on it, so select_all selects nothing and puts nothing on the
    // clipboard of the machine running the test.
    let surface = try renderer.makeSurface(in: view, command: "/bin/sh -c \"sleep 10\"")
    surface.setSize(width: 800, height: 600)
    for action in SurfaceAction.allCases {
      #expect(surface.perform(action).isEmpty, "the surface did not perform \(action)")
    }
  }

  /// A surface's threads hand the main thread messages through one queue of 64 that only the
  /// main thread drains, and wait there when it is full. Freeing a surface joins those threads,
  /// so a main thread that let the queue fill and then freed one waited on itself for good -
  /// which is what a window under memory pressure did (docs/observations/libghostty-0fa3d577.md,
  /// section 15).
  ///
  /// The queue is filled the way seven agents filled it: titles, from a program that sets one
  /// as fast as it can, while the main actor is kept from ticking.
  @MainActor
  @Test("frees a surface whose threads are waiting on the main thread, without waiting on them")
  func aSurfaceWaitingOnTheMainThreadIsFreed() async throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    var surface: Surface? = try renderer.makeSurface(
      in: view,
      command:
        "/bin/sh -c 'i=0; while [ $i -lt 1000000 ]; do printf \"\\033]2;t%d\\007\" $i; "
        + "i=$((i+1)); done; sleep 10'")
    surface?.setSize(width: 800, height: 600)
    // Blocking rather than sleeping: a suspended test would give the main actor to the ticks
    // that drain the queue, which is the one thing this must not do.
    usleep(1_500_000)

    // A free that never returns cannot fail an assertion, so something else has to end the run.
    let returned = OSAllocatedUnfairLock(initialState: false)
    DispatchQueue.global().asyncAfter(deadline: .now() + 10) {
      if !returned.withLock({ $0 }) {
        fatalError(
          "freeing a surface has not returned in 10s: the main thread is joining a surface "
            + "thread that is waiting for the main thread to drain libghostty's app mailbox. "
            + "This is the deadlock that froze a window; see ghostty_surface_free_detached.")
      }
    }
    surface = nil
    returned.withLock { $0 = true }

    try await answered("the freed surface to finish") { renderer.freesInFlight == 0 }
    // The rest of the free destroys the renderer, which stops its display link: upstream allows
    // that only on the main thread, and off it the app can freeze when a display sleeps or wakes.
    #expect(renderer.freesEndedOnMainThread, "a surface finished freeing off the main thread")
  }

  /// libghostty holds the pointer to a surface's command and starts it on the surface's own thread,
  /// after `makeSurface` has returned. Through `login(1)`, as nearly every Mac starts it, libghostty
  /// makes a copy first and a string freed too early goes unnoticed. Without an account to log in
  /// it reads the pointer itself, so this asks how long the string lives rather than what ran.
  @MainActor
  @Test("keeps its command's string until libghostty has finished with the surface")
  func aSurfaceKeepsItsCommandUntilItIsFreed() async throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    var surface: Surface? = try renderer.makeSurface(in: view, command: "/bin/sleep 10")
    weak let command = surface?.command
    #expect(command.map { String(cString: $0.text) } == "/bin/sleep 10")

    surface = nil
    #expect(renderer.freesInFlight > 0)
    #expect(command != nil, "the string went before the surface's threads had stopped")
    try await answered("the freed surface to finish") { renderer.freesInFlight == 0 }
    #expect(command == nil, "the string outlived its surface")
  }
}

extension SurfaceGUITests {
  @MainActor
  @Test("window creation actions resolve the keyboard when their turn arrives", .ownsTheSeam)
  func windowCreationKeepsRelativeTargets() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer()
    let recording = recorder()
    let previousWindow = Core.windowInFront
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-origin"
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
      Core.windowInFront = previousWindow
    }
    shell.apply(
      WindowContents(
        tab: "old-tab", tree: nil, keyboard: PaneKey(daemon: "devenv", pane: "old-pane")))
    let before = recording.requests.count
    shell.newTab(nil)
    shell.splitRight(nil)
    shell.splitDown(nil)
    Core.windowInFront = "window-other"
    func creations() -> [Zeno_Request] {
      recording.sent(since: before) {
        switch $0.payload {
        case .createTab, .splitPane: true
        default: false
        }
      }
    }
    await until("the window's three creation requests") { creations().count == 3 }
    let sent = creations()
    #expect(sent.map(\.window) == ["window-origin", "window-origin", "window-origin"])
    #expect(sent.first?.createTab.daemonID == "")
    #expect(sent.first?.createTab.paneID == "")
    #expect(sent.dropFirst().map(\.splitPane.side) == ["right", "down"])
    #expect(
      sent.dropFirst().allSatisfy { $0.splitPane.daemonID.isEmpty && $0.splitPane.paneID.isEmpty })
  }

  @MainActor
  @Test("Delete Group takes Return, Escape cancels, and a yes names the group", .ownsTheSeam)
  func deleteGroupTakesReturn() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer()
    let recording = recorder()
    let previousWindow = Core.windowInFront
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-origin"
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
      Core.windowInFront = previousWindow
    }
    func deletions() -> [Zeno_Request] {
      recording.requests.filter { if case .deleteGroup = $0.payload { true } else { false } }
    }
    func button(_ title: String) -> NSButton? {
      func find(_ view: NSView?) -> NSButton? {
        guard let view else { return nil }
        if let button = view as? NSButton, button.title == title { return button }
        return view.subviews.lazy.compactMap(find).first
      }
      return find(shell.window.attachedSheet?.contentView)
    }

    shell.confirmDelete(daemon: "local", group: "review@devenv")
    // AppKit makes the button that took Return the sheet's default, and reads its own key
    // equivalent back as empty once it is.
    #expect(shell.window.attachedSheet?.defaultButtonCell?.title == "Delete Group")
    #expect(button("Cancel")?.keyEquivalent.unicodeScalars.map(\.value) == [27])
    button("Cancel")?.performClick(nil)
    #expect(shell.window.attachedSheet == nil)
    #expect(deletions().isEmpty)

    shell.confirmDelete(daemon: "local", group: "review@devenv")
    button("Delete Group")?.performClick(nil)
    await until("the delete request") { !deletions().isEmpty }
    #expect(deletions().map(\.deleteGroup.group) == ["review@devenv"])
    #expect(deletions().map(\.deleteGroup.daemonID) == ["local"])
  }

  @MainActor
  @Test("every way of closing a pane or tab asks when it holds an agent", .ownsTheSeam)
  func closingAsksWhenAnAgentIsInIt() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer()
    let agent = PaneKey(daemon: "laptop", pane: "p1")
    let plain = PaneKey(daemon: "laptop", pane: "p2")
    // The chords ask the core where the keyboard is, so the core here says what the window was
    // last told.
    let keyboard = OSAllocatedUnfairLock(initialState: (pane: agent, tab: "t1"))
    let recording = seam(
      RecordingDispatcher { request in
        guard case .readWindow = request.payload else { return nil }
        let place = keyboard.withLock { $0 }
        return windowShowing(keyboard: place.pane, tab: place.tab)
      })
    let previousWindow = Core.windowInFront
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-origin"
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
      Core.windowInFront = previousWindow
    }
    shell.apply(
      Roster(
        tabs: [
          Roster.Tab(
            id: "t1", place: 1, label: "work", onScreen: true,
            panes: [
              Roster.Pane(key: agent, label: "alpha · claude", onScreen: true, agent: "claude"),
              Roster.Pane(key: plain, label: "beta", onScreen: true),
            ]),
          Roster.Tab(
            id: "t2", place: 2, label: "shells", onScreen: false,
            panes: [
              Roster.Pane(
                key: PaneKey(daemon: "laptop", pane: "p3"), label: "gamma", onScreen: false)
            ]),
        ], machines: [], numbering: .panes))

    func closes() -> [Zeno_Request] {
      recording.requests.filter {
        switch $0.payload {
        case .closePane, .closeTab: true
        default: false
        }
      }
    }
    func button(_ title: String) -> NSButton? {
      func find(_ view: NSView?) -> NSButton? {
        guard let view else { return nil }
        if let button = view as? NSButton, button.title == title { return button }
        return view.subviews.lazy.compactMap(find).first
      }
      return find(shell.window.attachedSheet?.contentView)
    }
    func answer(_ title: String) {
      guard let sheet = shell.window.attachedSheet, let button = button(title) else {
        Issue.record("no sheet with a \(title) button")
        return
      }
      button.performClick(nil)
      #expect(shell.window.attachedSheet == nil || shell.window.attachedSheet !== sheet)
    }

    // The keyboard path and both menus ask, and nothing closes until the sheet is answered.
    shell.apply(WindowContents(tab: "t1", tree: nil, keyboard: agent))
    shell.closePane(nil)
    #expect(shell.window.attachedSheet != nil)
    // AppKit makes the button that took Return the sheet's default button, and a button that is
    // the default reads its own key equivalent back as empty.
    #expect(
      shell.window.attachedSheet?.defaultButtonCell?.title == "Close Pane",
      "Return confirms closing")
    #expect(button("Cancel")?.keyEquivalent.unicodeScalars.map(\.value) == [27])
    #expect(closes().isEmpty)
    answer("Cancel")
    #expect(closes().isEmpty)

    shell.menu(forPane: agent)?.performActionForItem(
      at: try #require(shell.menu(forPane: agent)?.items.firstIndex { $0.title == "Close Pane" }))
    #expect(shell.window.attachedSheet != nil)
    #expect(closes().isEmpty)
    answer("Close Pane")
    await settled()
    #expect(closes().map(\.closePane.paneID) == ["p1"])
    #expect(closes().map(\.closePane.daemonID) == ["laptop"])

    // A plain shell closes at once, by the chord and by the menu.
    keyboard.withLock { $0 = (plain, "t1") }
    shell.apply(WindowContents(tab: "t1", tree: nil, keyboard: plain))
    shell.closePane(nil)
    #expect(shell.window.attachedSheet == nil)
    await settled()
    #expect(closes().map(\.closePane.paneID) == ["p1", "p2"])

    // A tab asks when it holds an agent and not when it holds only shells.
    shell.apply(WindowContents(tab: "t1", tree: nil, keyboard: plain))
    shell.closeTab(nil)
    #expect(shell.window.attachedSheet != nil)
    #expect(button("Close Tab") != nil)
    answer("Close Tab")
    await settled()
    #expect(closes().last?.closeTab.tabID == "t1")

    keyboard.withLock { $0 = (PaneKey(daemon: "laptop", pane: "p3"), "t2") }
    shell.apply(
      WindowContents(tab: "t2", tree: nil, keyboard: PaneKey(daemon: "laptop", pane: "p3")))
    shell.closeTab(nil)
    #expect(shell.window.attachedSheet == nil)
    await settled()
    #expect(closes().last?.closeTab.tabID == "t2")
  }

  @MainActor
  @Test(
    "the window's pane actions act where the core puts the keyboard, not where it was drawn",
    .ownsTheSeam)
  func paneActionsFollowTheCoresKeyboard() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer()
    let drawn = PaneKey(daemon: "laptop", pane: "p-drawn")
    let moved = PaneKey(daemon: "laptop", pane: "p-moved")
    // The core has already moved the keyboard, as a navigation chord does before the window
    // draws the view it leads to.
    let recording = seam(
      RecordingDispatcher { request in
        guard case .readWindow = request.payload else { return nil }
        return windowShowing(keyboard: moved, tab: "t-moved")
      })
    let previousWindow = Core.windowInFront
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-origin"
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
      Core.windowInFront = previousWindow
    }
    shell.apply(
      Roster(
        tabs: [
          Roster.Tab(
            id: "t-drawn", place: 1, label: "drawn", onScreen: true, givenName: "drawn tab",
            panes: [
              Roster.Pane(
                key: drawn, label: "drawn pane", givenName: "drawn pane", onScreen: true,
                agent: "claude", resumesAs: "claude --resume drawn")
            ]),
          Roster.Tab(
            id: "t-moved", place: 2, label: "moved", onScreen: false, givenName: "moved tab",
            panes: [
              Roster.Pane(
                key: moved, label: "moved pane", givenName: "moved pane", onScreen: false,
                agent: "claude", resumesAs: "claude --resume moved")
            ]),
        ], machines: [], numbering: .panes))
    shell.apply(WindowContents(tab: "t-drawn", tree: nil, keyboard: drawn))

    let before = recording.requests.count
    shell.floatPane(nil)
    shell.tilePane(nil)
    shell.minimizeFloatingPane(nil)
    shell.raiseFloatingPane(nil)
    shell.lowerFloatingPane(nil)
    shell.floatPaneInWindow(nil)
    await settled()
    let sent = recording.sent(since: before) {
      switch $0.payload {
      case .setFloatingPane, .runAction: true
      default: false
      }
    }
    #expect(sent.count == 6)
    #expect(
      sent.map { request -> PaneKey? in
        switch request.payload {
        case .setFloatingPane(let set): PaneKey(daemon: set.daemonID, pane: set.paneID)
        case .runAction(let run): PaneKey(daemon: run.daemonID, pane: run.pane)
        default: nil
        }
      } == Array(repeating: moved, count: 6))

    func field() -> NSTextField? {
      func find(_ view: NSView?) -> NSTextField? {
        guard let view else { return nil }
        if let field = view as? NSTextField, field.isEditable { return field }
        return view.subviews.lazy.compactMap(find).first
      }
      return find(shell.window.attachedSheet?.contentView)
    }
    func dismiss() {
      if let sheet = shell.window.attachedSheet { shell.window.endSheet(sheet) }
    }

    shell.renamePane(nil)
    #expect(field()?.stringValue == "moved pane")
    dismiss()
    shell.renameTab(nil)
    #expect(field()?.stringValue == "moved tab")
    dismiss()

    shell.restartAgent(nil)
    #expect(
      shell.window.attachedSheet.map { sheet in
        func labels(_ view: NSView) -> [String] {
          ((view as? NSTextField).map { [$0.stringValue] } ?? [])
            + view.subviews.flatMap(labels)
        }
        return sheet.contentView.map(labels) ?? []
      }?.contains("Restart the agent in moved pane?") == true)
    dismiss()
  }

  @MainActor
  @Test("reports a web link with remote terminal state", arguments: [false, true], [false, true])
  func aRemoteWebLinkIsReported(hyperlink: Bool, mouseReporting: Bool) async throws {
    let renderer = try sharedRenderer()
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    let link =
      hyperlink
      ? "\\033]8;;https://example.com/zeno\\007click-me-please\\033]8;;\\007"
      : "https://example.com/zeno"
    let modes = mouseReporting ? "\\033[?1000h\\033[?1002h\\033[?1003h\\033[?1006h" : ""
    // The shell is told the grid the surface asked for, and prints once its terminal has it.
    // libghostty applies a resize about 25 ms after it is asked but writes typed keys at once,
    // so a shell answering a bare Return could print onto the grid the surface was made with,
    // which is 1x on a 1x display. The shrink to 2x would then move the link's row into
    // scrollback, out of reach of `link(at:)`, because the search below holds a pin in the
    // bottom row and libghostty trims no blank row that holds one. libghostty sets the pty's
    // size under the lock it parses output under, so what the shell prints once `stty size`
    // reports the new grid is parsed on it.
    let surface = try renderer.makeSurface(
      in: view,
      command:
        "/bin/sh -c 'read grid; n=0; until [ \"$(stty size)\" = \"$grid\" ]; do n=$((n + 1)); "
        + "[ $n -gt 300 ] && exit 1; sleep 0.01; done; "
        + "printf \"\\033[H\\033[2J\\033]7;file://devenv/home/test\\007"
        + modes + "\\033[5;12H" + link + "\\n\"; sleep 10'")
    surface.setContentScale(2)
    view.attach(surface, typeable: true)
    let grid = surface.cellSize
    surface.sendText("\(grid.rows) \(grid.columns)")
    let enter = NSEvent.keyEvent(
      with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
      context: nil, characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false,
      keyCode: 0x24)!
    surface.pressKey(enter, committed: nil, composing: false)
    var reports: [SearchReport] = []
    surface.onSearch = { reports.append($0) }
    var opened: [OpenedLink] = []
    view.onOpenLink = { opened.append($0) }
    var hovered: [String] = []
    view.onHoverLink = { if let url = $0 { hovered.append(url) } }

    try await answered("the remote link to be drawn on the \(grid.columns)x\(grid.rows) grid") {
      surface.search(nil)
      surface.search(hyperlink ? "click-me-please" : "https://example.com/zeno")
      return await polled(within: .milliseconds(250)) { reports.contains(.total(1)) }
    }
    surface.search(nil)
    _ = surface.perform(.scrollToBottom)
    var point = NSPoint.zero
    try await answered("the link and the surface's 2x cell metrics to agree") {
      guard let cell = surface.cellPixelSize else { return false }
      point = NSPoint(
        x: surface.padding + Double(cell.width) * 13.5 / 2,
        y: 300 - surface.padding - Double(cell.height) * 4.5 / 2)
      return surface.link(at: NSPoint(x: point.x, y: 300 - point.y))?.url
        == "https://example.com/zeno"
    }
    func event(_ type: NSEvent.EventType) -> NSEvent {
      NSEvent.mouseEvent(
        with: type, location: point, modifierFlags: .command, timestamp: 0,
        windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
    }
    #expect(
      surface.link(at: NSPoint(x: point.x, y: 300 - point.y))?.url == "https://example.com/zeno")
    view.mouseMoved(with: event(.mouseMoved))
    view.mouseDown(with: event(.leftMouseDown))
    view.mouseUp(with: event(.leftMouseUp))
    try await answered("a remote link to open; hovered: \(hovered)") { !opened.isEmpty }
    #expect(opened.first?.url == "https://example.com/zeno")
    #expect(opened.count == 1)
    #expect(hovered.contains("https://example.com/zeno"))
  }

  /// libghostty finds the link under a cmd-click and reports it as a runtime action, which
  /// reaches the surface only through `rendererAction`. A shell that declined that action is a
  /// link that does nothing when clicked, which is what shipped until 0.11.0.
  @MainActor
  @Test("reports a cmd-clicked hyperlink as a link to open")
  func aCmdClickedLinkIsReported() async throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    // Cleared first, so the link is on the first row whatever a login shell printed before it.
    let surface = try renderer.makeSurface(
      in: view,
      command:
        "/bin/sh -c \"printf '\\033[H\\033[2J\\033]8;;https://example.com/zeno\\007%s"
        + "\\033]8;;\\007\\n' "
        + "click-me-please; sleep 10\"")
    surface.setSize(width: 800, height: 600)
    var reports: [SearchReport] = []
    surface.onSearch = { reports.append($0) }
    var opened: [OpenedLink] = []
    surface.onOpenLink = { opened.append($0) }

    try await answered("the link to be drawn") {
      surface.search(nil)
      surface.search("click-me-please")
      return await polled(within: .milliseconds(250)) { reports.contains(.total(1)) }
    }
    surface.search(nil)

    try await answered("the cmd-click to be reported as a link") {
      surface.mouseMoved(to: NSPoint(x: 20, y: 6), modifiers: .command)
      surface.mouseButton(0, pressed: true, modifiers: .command)
      surface.mouseButton(0, pressed: false, modifiers: .command)
      return await polled(within: .milliseconds(250)) { !opened.isEmpty }
    }
    #expect(opened.first == OpenedLink(kind: .hyperlink, url: "https://example.com/zeno"))
  }

  @MainActor
  @Test("custom link rules win in order, with OSC 8 first")
  func orderedCustomLinks() async throws {
    let renderer = try sharedRenderer()
    let text = "https://example.com/issue42"
    let destination = "https://example.net/elsewhere"
    renderer.apply(
      appearance: Appearance(customLinkPatterns: [
        #"https://example\.com/(issue)([0-9]+)(x)?()"#,
        #"https://example\.com/\S+"#,
      ]))
    defer { renderer.apply(appearance: Appearance()) }
    #expect(renderer.diagnostics.isEmpty)

    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    let surface = try renderer.makeSurface(
      in: view,
      command: "/bin/sh -c 'printf \"\\033[H\\033[2J%s"
        + "\\033[2;1H\\033]8;;%s\\007%s\\033]8;;\\007\" "
        + "\"\(text)\" \"\(destination)\" \"\(text)\"; sleep 10'")
    surface.setSize(width: 800, height: 600)
    let scale = NSScreen.main?.backingScaleFactor ?? 2
    func point(row: Int) -> NSPoint? {
      guard let cell = surface.cellPixelSize else { return nil }
      return NSPoint(
        x: surface.padding + 2.5 * Double(cell.width) / scale,
        y: surface.padding + (Double(row) + 0.5) * Double(cell.height) / scale)
    }
    try await answered("both links to be available at their cells") {
      guard let plain = point(row: 0), let hyperlink = point(row: 1) else { return false }
      guard case .custom? = surface.linkMatch(at: plain) else { return false }
      return surface.linkMatch(at: hyperlink)
        == .url(OpenedLink(kind: .hyperlink, url: destination))
    }
    let plain = try #require(point(row: 0))
    let hyperlink = try #require(point(row: 1))
    guard case .custom(let match)? = surface.linkMatch(at: plain) else {
      Issue.record("expected the first custom match")
      return
    }
    #expect(match.ruleIndex == 0)
    #expect(match.text == text)
    #expect(match.captures == ["issue", "42", nil, ""])
    #expect(surface.link(at: plain) == nil)

    var hovered: CustomLinkMatch?
    var clicked: [CustomLinkMatch] = []
    var opened: [OpenedLink] = []
    surface.onCustomLinkHover = { hovered = $0 }
    surface.onCustomLinkClick = { clicked.append($0) }
    surface.onOpenLink = { opened.append($0) }
    func click(_ point: NSPoint) {
      surface.mouseMoved(to: point, modifiers: .command)
      surface.mouseButton(0, pressed: true, modifiers: .command)
      surface.mouseButton(0, pressed: false, modifiers: .command)
    }
    surface.mouseMoved(to: plain, modifiers: .command)
    try await answered("the custom hover payload") { hovered == match }
    click(plain)
    try await answered("the custom click payload") { !clicked.isEmpty }
    #expect(clicked == [match])
    #expect(opened.isEmpty)

    click(hyperlink)
    try await answered("the OSC 8 click and custom hover clear") {
      !opened.isEmpty && hovered == nil
    }
    #expect(opened == [OpenedLink(kind: .hyperlink, url: destination)])
    #expect(clicked == [match])

    renderer.apply(appearance: Appearance(customLinkPatterns: ["https", "("]))
    #expect(renderer.diagnostics.contains { $0.contains("rule 2") })
    #expect(surface.linkMatch(at: plain) == .custom(match))

    renderer.apply(appearance: Appearance())
    #expect(surface.linkMatch(at: plain) == .url(OpenedLink(kind: .text, url: text)))
  }

  @MainActor
  @Test("shows the accepted custom link preview in the pane")
  func customLinkHoverPreview() async throws {
    let renderer = try sharedRenderer()
    let revision = Core.linkRulesRevision
    func apply(_ revision: UInt64, _ rules: [Zeno_TerminalLinkRule], background: String? = nil) {
      var candidate = Zeno_TerminalLinkRules()
      candidate.revision = revision
      candidate.rules = rules
      Core.applyTerminalAppearance(
        Core.Appearance(
          pane: Appearance(background: background), chrome: .none, linkRules: candidate),
        to: renderer)
    }
    var rule = Zeno_TerminalLinkRule()
    rule.pattern = "REF-([0-9]+)"
    rule.label = "[[links]] rule 1"
    rule.url = "https://docs.example/$0"
    rule.preview = "Open issue $1"
    apply(revision + 1, [rule])
    defer { apply(revision + 3, []) }

    let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let view = SurfaceView(frame: frame)
    let chrome = PaneChrome(frame: frame, content: view)
    let surface = try renderer.makeSurface(
      in: view, command: "/bin/sh -c 'printf \"\\033[H\\033[2JREF-42\"; sleep 10'")
    let scale = NSScreen.main?.backingScaleFactor ?? 2
    view.attach(surface, typeable: false)
    surface.setSize(width: 800, height: 600)
    func point(cell: Double) -> NSPoint? {
      surface.cellPixelSize.map {
        NSPoint(
          x: surface.padding + cell * Double($0.width) / scale,
          y: surface.padding + 0.5 * Double($0.height) / scale)
      }
    }
    try await answered("the issue to be available at its cell") {
      guard let point = point(cell: 2.5) else { return false }
      guard case .custom? = surface.linkMatch(at: point) else { return false }
      return true
    }
    let issue = try #require(point(cell: 2.5))
    let blank = try #require(point(cell: 12.5))
    surface.mouseMoved(to: issue, modifiers: .command)
    try await answered("the link banner to show the preview") {
      chrome.shownLink == "Open issue 42"
    }

    var bad = rule
    bad.label = "[[links]] rule 2"
    bad.pattern = "("
    rule.preview = "Unaccepted preview"
    apply(revision + 2, [rule, bad], background: "#123456")
    #expect(renderer.linkRegistrationProblem?.contains("[[links]] rule 2") == true)
    #expect(renderer.terminalColors()?.background == "#123456")
    surface.mouseMoved(to: blank, modifiers: .command)
    try await answered("the link banner to clear off the link") { chrome.shownLink == nil }
    surface.mouseMoved(to: issue, modifiers: .command)
    try await answered("the accepted preview after a refused edit") {
      chrome.shownLink == "Open issue 42"
    }
  }

  @MainActor
  @Test("custom clicks use the clicked pane and discard replaced rules", .ownsTheSeam)
  func customLinkClick() async throws {
    let renderer = try sharedRenderer()
    let revision = Core.linkRulesRevision
    let recording = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .expandLinkPreview(let preview):
          var shown = Zeno_TerminalLinkPreview()
          shown.text = preview.template
          return .terminalLinkPreview(shown)
        case .terminalLinkClick(let click):
          var opened = Zeno_TerminalLinkUrl()
          opened.url = click.urlTemplate
          return .terminalLinkURL(opened)
        case .openPaneLink:
          var opening = Zeno_PaneLinkOpening()
          opening.forwarding = true
          return .paneLinkOpening(opening)
        default:
          return nil
        }
      })
    let pane = PaneKey(daemon: "devenv", pane: "clicked-pane")
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-clicked"
    shell.openExternalURL = { _ in
      Issue.record("the browser must wait for the SSH forward")
      return false
    }
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
    }

    func apply(_ revision: UInt64, _ url: String?) {
      var candidate = Zeno_TerminalLinkRules()
      candidate.revision = revision
      if let url {
        var rule = Zeno_TerminalLinkRule()
        rule.pattern = "REF-([0-9]+)"
        rule.url = url
        candidate.rules = [rule]
      }
      Core.applyTerminalAppearance(
        Core.Appearance(pane: Appearance(), chrome: .none, linkRules: candidate), to: renderer)
    }
    let first = "http://localhost:3000/first"
    let second = "http://localhost:3000/second"
    apply(revision + 1, first)
    defer { apply(revision + 3, nil) }

    let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let view = SurfaceView(frame: frame)
    let chrome = PaneChrome(frame: frame, content: view)
    let surface = try renderer.makeSurface(
      in: view, command: "/bin/sh -c 'printf \"\\033[H\\033[2JREF-42\"; sleep 10'")
    view.attach(surface, typeable: false)
    surface.setSize(width: 800, height: 600)
    view.onCustomLinkClick = { matched in
      guard let request = Core.terminalLinkClick(matched, in: pane, window: shell.name)
      else { return }
      shell.openTerminalLink(request, onThisMachine: false, pane: pane)
    }
    func point(_ cell: Double) -> NSPoint? {
      let scale = NSScreen.main?.backingScaleFactor ?? 2
      return surface.cellPixelSize.map {
        NSPoint(
          x: surface.padding + cell * Double($0.width) / scale,
          y: surface.padding + 0.5 * Double($0.height) / scale)
      }
    }
    func button(pressed: Bool, at point: NSPoint) {
      surface.mouseButton(0, pressed: pressed, modifiers: .command, at: point)
    }
    func forwardRequests() -> [Zeno_Request] {
      recording.requests.filter { if case .openPaneLink = $0.payload { true } else { false } }
    }

    try await answered("the issue to reach the real surface") {
      guard let issue = point(2.5), case .custom? = surface.linkMatch(at: issue) else {
        return false
      }
      return true
    }
    let issue = try #require(point(2.5))
    let blank = try #require(point(12.5))
    surface.mouseMoved(to: issue, modifiers: .command)
    try await answered("the old target to be previewed") { chrome.shownLink == first }
    button(pressed: true, at: issue)
    button(pressed: false, at: issue)
    apply(revision + 2, second)
    // libghostty ignores a position less than a pixel from the last one.
    let nudged = NSPoint(x: issue.x + 1, y: issue.y)
    button(pressed: true, at: nudged)
    try await answered("the press to refresh the hover with the replacement target") {
      chrome.shownLink == second
    }
    button(pressed: false, at: nudged)
    surface.mouseMoved(to: blank, modifiers: .command)
    try await answered("the pointer to leave the link") { chrome.shownLink == nil }
    surface.mouseMoved(to: issue, modifiers: .command)
    try await answered("the replacement target to be previewed") { chrome.shownLink == second }
    #expect(forwardRequests().isEmpty)

    button(pressed: true, at: issue)
    button(pressed: false, at: issue)
    try await answered("the clicked target to reach SSH forwarding") {
      forwardRequests().count == 1
    }
    let forwarded = try #require(forwardRequests().first)
    #expect(forwarded.window == "window-clicked")
    #expect(forwarded.openPaneLink.url == second)
    #expect(forwarded.openPaneLink.daemonID == pane.daemon)
    #expect(forwarded.openPaneLink.paneID == pane.pane)
  }

  /// Only the rules' revision says that what a card holds or loads has changed: the rules
  /// themselves arrive the same.
  @MainActor
  @Test("a match is dropped when only the card behind its rule changed", .ownsTheSeam)
  func sameLinkRulesInANewRevision() async throws {
    let renderer = try sharedRenderer()
    let revision = Core.linkRulesRevision
    func apply(_ revision: UInt64, _ rules: [Zeno_TerminalLinkRule]) {
      var candidate = Zeno_TerminalLinkRules()
      candidate.revision = revision
      candidate.rules = rules
      Core.applyTerminalAppearance(
        Core.Appearance(pane: Appearance(), chrome: .none, linkRules: candidate), to: renderer)
    }
    let rule = Zeno_TerminalLinkRule.with {
      $0.pattern = "REF-([0-9]+)"
      $0.url = "https://example.com/issue"
    }
    apply(revision + 1, [rule])
    defer { apply(revision + 3, []) }
    let surface = try renderer.makeSurface(
      in: NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300)), command: "/bin/sleep 10")
    await Task.yield()
    var told = 0
    surface.onLinkRulesChanged = { told += 1 }
    let matched = surface.linkRuleRevision

    apply(revision + 2, [rule])
    #expect(surface.linkRuleRevision > matched)
    try await answered("the pane to hear of the new card") { told == 1 }

    let current = surface.linkRuleRevision
    apply(revision + 2, [rule])
    #expect(surface.linkRuleRevision == current, "a revision already applied counts as new")
  }

  @MainActor
  @Test("the first cmd-click after a link edit opens the new target without a move", .ownsTheSeam)
  func customLinkClickAfterAnEdit() async throws {
    let renderer = try sharedRenderer()
    let revision = Core.linkRulesRevision
    seam(
      RecordingDispatcher { request in
        guard case .expandLinkPreview(let preview) = request.payload else { return nil }
        var shown = Zeno_TerminalLinkPreview()
        shown.text = preview.template
        return .terminalLinkPreview(shown)
      })
    func apply(_ revision: UInt64, _ urls: [String]) {
      var candidate = Zeno_TerminalLinkRules()
      candidate.revision = revision
      candidate.rules = urls.map { url in
        .with {
          $0.pattern = "REF-([0-9]+)"
          $0.url = url
        }
      }
      Core.applyTerminalAppearance(
        Core.Appearance(pane: Appearance(), chrome: .none, linkRules: candidate), to: renderer)
    }
    let first = "https://example.com/first"
    let second = "https://example.com/second"
    apply(revision + 1, [first])
    defer { apply(revision + 3, []) }

    let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let view = SurfaceView(frame: frame)
    let chrome = PaneChrome(frame: frame, content: view)
    let surface = try renderer.makeSurface(
      in: view, command: "/bin/sh -c 'printf \"\\033[H\\033[2JREF-42\"; sleep 10'")
    view.attach(surface, typeable: false)
    view.apply(windowIsKey: true)
    view.heldModifiers = { .command }
    surface.setSize(width: 800, height: 600)
    var clicked: [CustomLinkMatch] = []
    view.onCustomLinkClick = { clicked.append($0) }

    let scale = NSScreen.main?.backingScaleFactor ?? 2
    var issue = NSPoint.zero
    try await answered("the issue to reach the real surface") {
      guard let cell = surface.cellPixelSize else { return false }
      issue = NSPoint(
        x: surface.padding + 2.5 * Double(cell.width) / scale,
        y: surface.padding + 0.5 * Double(cell.height) / scale)
      guard case .custom? = surface.linkMatch(at: issue) else { return false }
      return true
    }
    func send(_ type: NSEvent.EventType) throws {
      let event = try #require(
        NSEvent.mouseEvent(
          with: type,
          location: view.convert(NSPoint(x: issue.x, y: view.bounds.height - issue.y), to: nil),
          modifierFlags: .command, timestamp: 0, windowNumber: 0, context: nil, eventNumber: 0,
          clickCount: 1, pressure: 1))
      switch type {
      case .leftMouseDown: view.mouseDown(with: event)
      case .leftMouseUp: view.mouseUp(with: event)
      default: view.mouseMoved(with: event)
      }
    }
    try send(.mouseMoved)
    try await answered("the old target to be previewed") { chrome.shownLink == first }

    apply(revision + 2, [second])
    try await answered("the new target to be previewed under a still pointer") {
      chrome.shownLink == second
    }
    try send(.leftMouseDown)
    try send(.leftMouseUp)
    try await answered("the first click to be taken") { !clicked.isEmpty }
    #expect(clicked.map(\.text) == ["REF-42"])
  }
}

extension SurfaceGUITests {
  @MainActor
  @Test("a link in a canvas on another machine is forwarded for that canvas", .ownsTheSeam)
  func canvasLinkOnAnotherMachine() async throws {
    let renderer = try sharedRenderer()
    let recording = seam(
      RecordingDispatcher { request in
        guard case .openPaneLink = request.payload else { return nil }
        var opening = Zeno_PaneLinkOpening()
        opening.forwarding = true
        return .paneLinkOpening(opening)
      })
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-canvas"
    var opened: [URL] = []
    shell.openExternalURL = {
      opened.append($0)
      return true
    }
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
    }
    let link = try #require(URL(string: "http://localhost:3000/docs"))
    let remote = PaneKey(daemon: "devenv", pane: "far")
    let local = PaneKey(daemon: "local", pane: "near")
    shell.machines = ["devenv": .init(socket: nil, remote: true), "local": .init(socket: nil)]

    for pane in [remote, local] {
      let canvas = shell.makeCanvas(
        for: pane, showing: CanvasInfo(revision: 1, kind: .markdown, title: "Page"))
      canvas.openLink(link)
      canvas.tearDown()
    }

    let asked = recording.requests.filter {
      if case .openPaneLink = $0.payload { true } else { false }
    }
    #expect(asked.map(\.openPaneLink.paneID) == ["far"])
    #expect(asked.map(\.openPaneLink.daemonID) == ["devenv"])
    #expect(asked.map(\.window) == ["window-canvas"])
    #expect(opened == [link], "a canvas on this machine means this machine's own port")
  }
}

extension SurfaceGUITests {
  /// The default suite never puts the panel on screen, so it cannot say whether a key press there
  /// reaches the field. `PluginPromptTests` has which window is given the keyboard.
  @MainActor
  @Test("a plugin's question puts the keyboard in its field, and Escape dismisses it", .ownsTheSeam)
  func aPluginsQuestionIsTypedInto() async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer()
    let recording = seam(
      RecordingDispatcher { request in
        guard case .runAction = request.payload else { return nil }
        var prompt = Zeno_PluginPrompt()
        prompt.daemonID = "local"
        prompt.id = 7
        prompt.plugin = "budget"
        prompt.title = "Limit in dollars"
        prompt.input.placeholder = "20"
        return .pluginPrompt(prompt)
      })
    let previousWindow = Core.windowInFront
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-origin"
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
      Core.windowInFront = previousWindow
    }
    shell.window.makeKeyAndOrderFront(nil)

    shell.runPluginAction("budget.set_limit")
    await until("the question") { shell.window.childWindows?.isEmpty == false }
    let panel = try #require(shell.window.childWindows?.first)
    #expect(panel.isVisible)

    // Going elsewhere in the window leaves it up, and the omni bar's chord goes back to it.
    shell.window.makeKey()
    panel.makeFirstResponder(nil)
    #expect(panel.isVisible)
    shell.showOmniBar(nil)
    let editor = try #require(panel.firstResponder as? NSTextView)

    editor.doCommand(by: #selector(NSResponder.cancelOperation(_:)))
    #expect(!panel.isVisible)
    func answers() -> [Zeno_AnswerPluginPrompt] {
      recording.requests.compactMap {
        if case .answerPluginPrompt(let answered) = $0.payload { answered } else { nil }
      }
    }
    await until("the dismissal") { !answers().isEmpty }
    #expect(answers().map(\.id) == [7])
    #expect(answers().first?.hasAnswer == false)
  }
}

extension SurfaceGUITests {
  @MainActor
  @Test("overlapping live terminals keep their input targets and update through the overlay")
  func aLiveTerminalFloatsOverAnother() async throws {
    let renderer = try sharedRenderer()
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 600, height: 400), styleMask: [.titled],
      backing: .buffered, defer: false)
    let container = try #require(window.contentView)
    var started: [PaneKey: Surface] = [:]
    let surfaces = PaneSurfaces(parkedIn: container) { _, view, leaf in
      if let surface = try? renderer.makeSurface(
        in: view, command: "/bin/sh -c 'printf \"%s-ready\\n\" pane; sleep 10'")
      {
        started[leaf.key] = surface
        view.attach(surface, typeable: true)
      }
    }
    let tab = TabView(frame: container.bounds, surfaces: surfaces)
    container.addSubview(tab)
    window.orderFront(nil)
    defer { window.orderOut(nil) }
    let tile = PaneKey(daemon: "local", pane: "tile")
    let float = PaneKey(daemon: "local", pane: "float")
    let tree = PaneTree.pane(.init(paneID: tile.pane, linkSocketPath: nil))
    let floating = FloatingPane(
      key: float, leaf: .pane(.init(paneID: float.pane, linkSocketPath: nil)),
      bounds: CGRect(x: 0.25, y: 0.25, width: 0.5, height: 0.5), minimized: false)
    tab.apply(WindowContents(tab: "t1", tree: tree, keyboard: float, floating: [floating]))
    let under = try #require(tab.chrome(for: tile)?.terminal)
    let over = try #require(tab.chrome(for: float)?.terminal)
    let surface = try #require(started[float])
    #expect(window.firstResponder === over)
    let exposed = under.convert(CGPoint(x: 20, y: 40), to: container)
    let overlap = over.convert(CGPoint(x: 20, y: 40), to: container)
    #expect(tab.hitTest(exposed) === under)
    #expect(tab.hitTest(overlap) === over)
    var reports: [SearchReport] = []
    surface.onSearch = { reports.append($0) }
    try await answered("the floating terminal's command output") {
      surface.search(nil)
      surface.search("pane-ready")
      return await polled(within: .milliseconds(250)) { reports.contains(.total(1)) }
    }
    let tiled = WindowContents(tab: "t1", tree: tree, keyboard: tile)
    surfaces.park(everythingBut: [tile])
    tab.apply(tiled)
    #expect(window.firstResponder === under)
    tab.apply(WindowContents(tab: "t1", tree: tree, keyboard: float, floating: [floating]))
    #expect(tab.chrome(for: float)?.terminal === over)
    #expect(started[float] === surface)
  }
}

extension SurfaceGUITests {
  /// libghostty keeps the size of a surface whose size was changed, whatever a new config says.
  @MainActor
  @Test("a new font size reaches a surface sized by hand, which keeps its difference")
  func aNewFontSizeReachesASurfaceSizedByHand() async throws {
    let renderer = try sharedRenderer()
    defer { renderer.apply(appearance: Appearance()) }
    renderer.apply(appearance: Appearance(fontSize: 12))
    let views = (0..<2).map { _ in NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300)) }
    let sized = try renderer.makeSurface(in: views[0], command: "/bin/sleep 10")
    let plain = try renderer.makeSurface(in: views[1], command: "/bin/sleep 10")
    for surface in [sized, plain] { surface.setSize(width: 800, height: 600) }
    #expect(sized.setFontSizeOffset(4).isEmpty)
    let small = sized.cellSize.columns

    renderer.apply(appearance: Appearance(fontSize: 20))

    try await answered("the sized surface to take the new size") {
      sized.cellSize.columns < small
    }
    #expect(sized.cellSize.columns < plain.cellSize.columns, "it lost its difference")
    #expect(sized.setFontSizeOffset(0).isEmpty)
    try await answered("the reset to reach the configured size") {
      sized.cellSize.columns == plain.cellSize.columns
    }
  }
}

extension SurfaceGUITests {
  /// AppKit reports a window's occlusion only when it changes, so a window that opened behind
  /// others has never reported it and its terminals still take themselves for visible.
  @MainActor
  @Test(
    "a picture of a window covered since it opened has its terminals draw a new frame",
    arguments: ["yes covered | head -5; sleep 30", "sleep 30"])
  func aPictureRedrawsATerminalNeverToldItIsCovered(command: String) async throws {
    let renderer = try sharedRenderer()
    let window = NSWindow(
      contentRect: NSRect(x: -9000, y: -9000, width: 400, height: 300), styleMask: [.borderless],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    window.contentView?.addSubview(view)
    let surface = try renderer.makeSurface(in: view, command: "/bin/sh -c '\(command)'")
    view.attach(surface, typeable: true)
    // A focused terminal redraws whenever its cursor blinks.
    surface.setFocus(false)
    window.orderBack(nil)
    defer { window.orderOut(nil) }
    try #require(!window.occlusionState.contains(.visible))
    var frame: AnyObject?
    try await answered("a frame that stays") {
      let drawn = view.layer?.contents as AnyObject?
      defer { frame = drawn }
      try? await Task.sleep(for: .milliseconds(400))
      return drawn != nil && drawn === frame && drawn === view.layer?.contents as AnyObject?
    }

    _ = try await WindowPicture.take(of: window)

    #expect(view.layer?.contents != nil)
    #expect(view.layer?.contents as AnyObject? !== frame)
  }
}

extension SurfaceGUITests {
  /// Whether a right-click opens the pane's menu is libghostty's answer, not the view's: the view
  /// asks AppKit for the menu only when the surface says it left the press alone. A surface told
  /// a right-click action that consumes every press opened no menu anywhere, and the tests that
  /// replace the surface with a recording could not see it, because a recording consumes nothing
  /// unless told to.
  @MainActor
  @Test("leaves a right-click and a ctrl-click over a shell to the pane's menu")
  func aRightClickOverAShellOpensTheMenu() async throws {
    let (view, asked) = try await surfaceView(reportingTheMouse: false)

    view.rightMouseDown(with: mouse(.rightMouseDown))
    view.rightMouseUp(with: mouse(.rightMouseUp))
    #expect(asked() == 1, "a right-click over a shell did not ask for the pane's menu")

    _ = view.menu(for: mouse(.leftMouseDown, [.control]))
    #expect(asked() == 2, "a ctrl-click over a shell did not ask for the pane's menu")
  }

  /// Ghostty's rule: a program that asked for the mouse gets a right-click and a ctrl-click, and
  /// shift gets past it to the menu.
  @MainActor
  @Test("gives a right-click to a program reporting the mouse, unless shift is held")
  func aRightClickOverAProgramIsTheProgramsUnlessShifted() async throws {
    let (view, asked) = try await surfaceView(reportingTheMouse: true)

    view.rightMouseDown(with: mouse(.rightMouseDown))
    view.rightMouseUp(with: mouse(.rightMouseUp))
    #expect(asked() == 0, "a right-click the program asked for opened the pane's menu")

    _ = view.menu(for: mouse(.leftMouseDown, [.control]))
    #expect(asked() == 0, "a ctrl-click the program asked for opened the pane's menu")

    view.rightMouseDown(with: mouse(.rightMouseDown, [.shift]))
    view.rightMouseUp(with: mouse(.rightMouseUp, [.shift]))
    #expect(asked() == 1, "a shift-right-click over the program did not ask for the pane's menu")
  }
}

/// A pane's view around a real surface, once its first row is drawn, and how many times it has
/// asked for its menu. The menu it is handed is nil, so nothing opens on the machine running this.
@MainActor
private func surfaceView(reportingTheMouse: Bool) async throws -> (SurfaceView, () -> Int) {
  let renderer = try sharedRenderer()
  let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
  let mode = reportingTheMouse ? "\\033[?1000h" : ""
  let surface = try renderer.makeSurface(
    in: view, command: "/bin/sh -c \"printf '\(mode)%s-over-me\\n' click; sleep 10\"")
  surface.setSize(width: 800, height: 600)
  view.attach(surface, typeable: true)
  var reports: [SearchReport] = []
  surface.onSearch = { reports.append($0) }
  // The mode arrives through the pty ahead of the text, so a drawn row means the surface knows
  // whether the program wants the mouse.
  try await answered("the row to be drawn") {
    surface.search(nil)
    surface.search("click-over-me")
    return await polled(within: .milliseconds(250)) { reports.contains(.total(1)) }
  }
  surface.search(nil)

  var asked = 0
  view.onMenu = {
    asked += 1
    return nil
  }
  return (view, { asked })
}

private func mouse(_ type: NSEvent.EventType, _ flags: NSEvent.ModifierFlags = []) -> NSEvent {
  NSEvent.mouseEvent(
    with: type, location: NSPoint(x: 4, y: 290), modifierFlags: flags, timestamp: 0,
    windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
}

/// Whether a shift-drag across the first row selects it, over a program reporting the mouse that
/// asked (CSI > 1 s) or declined (CSI > 0 s) to be sent shift-clicks.
@MainActor
private func shiftDragSelects(programAsked: Bool) async throws -> Bool {
  let renderer = try sharedRenderer()
  let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
  let asked = programAsked ? 1 : 0
  let surface = try renderer.makeSurface(
    in: view,
    command: "/bin/sh -c \"printf '\\033[?1000h\\033[>\(asked)s%s-over-me\\n' drag; sleep 10\"")
  surface.setSize(width: 800, height: 600)
  var reports: [SearchReport] = []
  surface.onSearch = { reports.append($0) }

  // The row is found before it is dragged over, because the bytes reach the surface through its
  // pty some time after it exists, and they carry the request ahead of the text. A drag over an
  // empty screen selects nothing either way, which would pass the half of this that expects none.
  try await answered("the row to be drawn") {
    surface.search(nil)
    surface.search("drag-over-me")
    return await polled(within: .milliseconds(250)) { reports.contains(.total(1)) }
  }
  surface.search(nil)

  surface.mouseMoved(to: NSPoint(x: 4, y: 6), modifiers: .shift)
  surface.mouseButton(0, pressed: true, modifiers: .shift)
  surface.mouseMoved(to: NSPoint(x: 90, y: 6), modifiers: .shift)
  surface.mouseButton(0, pressed: false, modifiers: .shift)
  return surface.selectedText?.isEmpty == false
}

/// The one runtime this process has, made by whichever test asks first.
@MainActor private var shared: Renderer?

@MainActor
func sharedRenderer(installAsCurrent: Bool = true) throws -> Renderer {
  let renderer = try shared ?? Renderer(configPath: NSTemporaryDirectory() + "zeno-surface.conf")
  if installAsCurrent { Renderer.current = renderer }
  shared = renderer
  return renderer
}

/// The last match libghostty reported selected, if it has reported one.
private func selected(_ reports: [SearchReport]) -> Int? {
  for report in reports.reversed() {
    if case .selected(let index) = report { return index }
  }
  return nil
}

/// Waits for something libghostty will do on its own, or records what it was waiting for.
///
/// A bounded poll that gives up the main actor each turn, because every answer here arrives as
/// a hop to it: libghostty's wakeup schedules the tick that drains the surface's mailbox, and
/// its action callback schedules the report.
@MainActor
private func answered(
  _ what: String, within: Duration = .seconds(10), _ ready: @MainActor () async -> Bool
) async throws {
  if await polled(within: within, ready) { return }
  Issue.record("timed out after \(within) waiting for \(what)")
  throw CancellationError()
}

@MainActor
private func polled(within: Duration, _ ready: @MainActor () async -> Bool) async -> Bool {
  let deadline = ContinuousClock.now + within
  while ContinuousClock.now < deadline {
    if await ready() { return true }
    try? await Task.sleep(for: .milliseconds(5))
  }
  return await ready()
}

extension SurfaceGUITests {
  /// A banner's reply field in a real window: it takes the keyboard, and the core's
  /// `send_message` chord sends from it. The default suite drives the board and never lets a
  /// text view take the keyboard, for the input-method reason the find bar's field gives.
  @MainActor
  @Test("a banner's reply field takes the keyboard and sends on ⌘↩")
  func aBannerReplySendsOnTheChord() async throws {
    let (window, host, recorder) = bannerWindow()
    let editor = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(editor)
    #expect(host.holdsKeyboard)

    editor.insertText("yes", replacementRange: NSRange(location: NSNotFound, length: 0))
    try await answered("the field's words to reach the board") {
      await polled(within: .milliseconds(250)) {
        host.board.reply(for: aBanner("g", seq: 4)) == "yes"
      }
    }
    window.sendEvent(press("\r", keyCode: 0x24, flags: .command, in: window))

    #expect(recorder.sent.last == "reply local/g#4: yes")
  }

  /// A question's answers are reached from the reply field with Tab and picked with Return,
  /// whatever the system's keyboard navigation setting; a digit typed in the field is text, since
  /// a reply may start with "1.".
  @MainActor
  @Test("Tab reaches a question's answers, Return picks one, and a digit is only text")
  func answersAreReachedWithTabAndDigitsAreText() async throws {
    let (window, host, recorder) = bannerWindow(answers: ["Run it now", "Skip it"])
    let editor = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(editor)

    editor.insertText("1. yes", replacementRange: NSRange(location: NSNotFound, length: 0))
    try await answered("the field's words to reach the board") {
      await polled(within: .milliseconds(250)) {
        host.board.reply(for: aBanner("g", seq: 4)) == "1. yes"
      }
    }
    #expect(!recorder.sent.contains { $0.hasPrefix("pick") }, "a digit picked an answer")

    window.sendEvent(press("\t", keyCode: 0x30, flags: [], in: window))
    try await answered("Tab to move the keyboard to the first answer") {
      await polled(within: .milliseconds(250)) {
        window.firstResponder !== editor && host.holdsKeyboard
      }
    }
    #expect(editor.string == "1. yes", "Tab wrote itself into the reply")
    window.sendEvent(press("\r", keyCode: 0x24, flags: [], in: window))

    #expect(recorder.sent.last == "pick local/g#4 0")
  }

  /// A question Zeno asks for a plugin, in a real window: its answers are buttons the keyboard
  /// reaches, one is picked and sent with nothing written, and words typed instead are sent as
  /// the answer.
  @MainActor
  @Test("Zeno's question takes a picked answer, and a typed one, from the keyboard")
  func zenosQuestionIsAnsweredFromItsBanner() async throws {
    let (window, host, recorder) = bannerWindow(answers: ["Yes", "No"], author: "Zeno")
    let editor = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(editor)
    window.sendEvent(press("\t", keyCode: 0x30, flags: [], in: window))
    try await answered("Tab to move the keyboard to the first answer") {
      await polled(within: .milliseconds(250)) {
        window.firstResponder !== editor && host.holdsKeyboard
      }
    }
    window.sendEvent(press("\r", keyCode: 0x24, flags: [], in: window))
    #expect(recorder.sent == ["pick local/g#4 0"])

    try await showPicked(
      aBanner("g", seq: 4, author: "Zeno", answers: ["Yes", "No"], picked: 0), in: host)
    window.makeFirstResponder(editor)
    window.sendEvent(press("\r", keyCode: 0x24, flags: .command, in: window))
    #expect(recorder.sent == ["pick local/g#4 0", "reply local/g#4: "])

    host.board.apply(bannerStack(aBanner("g", seq: 6, author: "Zeno", answers: ["Yes", "No"])))
    try await answered("the next question to be drawn") {
      replyEditor(in: host.hosting).map { $0 !== editor } ?? false
    }
    let next = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(next)
    next.insertText("raise its limit", replacementRange: NSRange(location: NSNotFound, length: 0))
    try await answered("the field's words to reach the board") {
      await polled(within: .milliseconds(250)) {
        host.board.reply(for: aBanner("g", seq: 6)) == "raise its limit"
      }
    }
    window.sendEvent(press("\r", keyCode: 0x24, flags: .command, in: window))
    #expect(
      recorder.sent == [
        "pick local/g#4 0", "reply local/g#4: ", "hold local/g#6 true",
        "reply local/g#6: raise its limit",
      ])
  }

  /// The keyboard stays on an answer once it is picked, so that is where the send chord is pressed
  /// next. Any other chord with Return in it is no pick. Return alone, bound to send, sends there as
  /// it does in the conversation, and Space picks.
  @MainActor
  @Test(
    "the send chord on a banner's picked answer sends it, Return alone included",
    arguments: [true, false])
  func theSendChordSendsFromAnAnswer(withCommand: Bool) async throws {
    let (window, host, recorder) = bannerWindow(answers: ["Run it now", "Skip it"])
    host.board.take(bindings: [
      Core.Binding(
        action: "send_message", key: "Enter", modifiers: withCommand ? ["super"] : [],
        inTextField: true)
    ])
    let editor = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(editor)
    window.sendEvent(press("\t", keyCode: 0x30, flags: [], in: window))
    try await answered("Tab to move the keyboard to the first answer") {
      window.firstResponder !== editor && host.holdsKeyboard
    }
    window.sendEvent(
      withCommand
        ? press("\r", keyCode: 0x24, flags: [], in: window)
        : press(" ", keyCode: 0x31, flags: [], in: window))
    try await showPicked(
      aBanner("g", seq: 4, answers: ["Run it now", "Skip it"], picked: 0), in: host)

    window.sendEvent(press("\r", keyCode: 0x24, flags: .option, in: window))
    #expect(recorder.sent == ["pick local/g#4 0"])
    window.sendEvent(press("\r", keyCode: 0x24, flags: withCommand ? .command : [], in: window))
    #expect(recorder.sent == ["pick local/g#4 0", "reply local/g#4: "])
  }

  /// Esc ends an input method's composition before it means anything to the banner: somebody
  /// typing Japanese into a reply presses Esc to drop a candidate, not to leave.
  @MainActor
  @Test("Esc while composing ends the composition and keeps the keyboard in the reply")
  func escapeWhileComposingEndsTheComposition() throws {
    let (window, host, _) = bannerWindow()
    var left = false
    host.onLeave = { left = true }
    let editor = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(editor)
    editor.setMarkedText(
      "か", selectedRange: NSRange(location: 1, length: 0),
      replacementRange: NSRange(location: NSNotFound, length: 0))
    #expect(editor.hasMarkedText())

    window.sendEvent(press("\u{1B}", keyCode: 0x35, flags: [], in: window))

    #expect(!editor.hasMarkedText(), "the composition is still open")
    #expect(!left, "Esc during a composition left the reply")
    #expect(host.holdsKeyboard)
  }

  /// ⌘↩ through the application's own dispatch to a pane holding the keyboard: the send chord
  /// has no menu key equivalent, so nothing takes it on the way.
  ///
  /// Dispatched in the application's order by hand - the window's views and then the main menu
  /// offered it as a key equivalent, and only a chord none claims sent on as a keystroke -
  /// because `NSApplication.sendEvent` hands a key event to the key window alone, and a test
  /// process cannot count on having one.
  @MainActor
  @Test("passes ⌘↩ through the application's dispatch to a pane", .ownsTheSeam)
  func cmdReturnReachesAPaneThroughTheApplication() {
    let app = NSApplication.shared
    let (before, help) = (app.mainMenu, app.helpMenu)
    defer { (app.mainMenu, app.helpMenu) = (before, help) }
    AppMenu.install(
      target: NSObject(),
      bindings: [
        Core.Binding(action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
      ])
    let recorder = seam(RecordingDispatcher())
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: false)
    let pane = SurfaceView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    pane.attach(RecordingSurface(), typeable: true)
    window.contentView?.addSubview(pane)
    window.makeFirstResponder(pane)

    let event = press("\r", keyCode: 0x24, flags: .command, in: window)
    let claimed =
      window.performKeyEquivalent(with: event)
      || app.mainMenu?.performKeyEquivalent(with: event) == true
    #expect(!claimed, "a key equivalent took ⌘↩ before the pane")
    if !claimed { window.sendEvent(event) }

    #expect(recorder.requests.contains { $0.keyDown.key.key == "Enter" })
  }
}

/// A window showing one banner from `otter` in `g`, offering `answers`, its requests recorded.
extension SurfaceGUITests {
  @MainActor
  @Test("Escape closes the conversation split and focus returns to the terminal")
  func escapeClosesTheConversationSplit() async throws {
    let (window, _, _, recorder) = conversationWindow()
    let parking = NSView()
    let surfaces = PaneSurfaces(
      parkedIn: parking,
      makeContent: { leaf in
        if let group = leaf.conversation {
          return ConversationPaneView(group: group, requests: recorder.requests)
        }
        return SurfaceView(frame: .zero)
      },
      startPane: { _, _, _ in })
    let tab = TabView(frame: window.contentView?.bounds ?? .zero, surfaces: surfaces)
    window.contentView?.addSubview(tab)
    let terminal = PaneKey(daemon: "local", pane: "p1")
    let conversation = PaneKey(daemon: "local", pane: "p2")
    let tree = PaneTree.pane(.init(paneID: terminal.pane, linkSocketPath: nil))
    let review = ConversationGroup(daemon: "local", group: "review")
    let split = PaneTree.split(
      axis: .columns, ratio: 0.5, first: tree,
      second: .pane(.init(paneID: conversation.pane, linkSocketPath: nil, conversation: review)))
    tab.apply(WindowContents(tab: "t1", tree: split, keyboard: conversation))
    let pane = try #require(tab.chrome(for: conversation)?.content as? ConversationPaneView)
    let surface = try #require(tab.chrome(for: terminal)?.terminal)
    pane.host.take(bindings: [
      Core.Binding(action: "close_conversation", key: "Escape", modifiers: [], inTextField: true)
    ])
    var changed = Zeno_MessageBoxChanged()
    changed.daemonID = "local"
    changed.group = "review"
    pane.host.box.apply(changed)
    window.onKeyDown = { pane.host.handles($0) }
    try await answered("the message box to take the keyboard") { pane.host.holdsKeyboard }
    #expect(!tab.isHidden)
    #expect(surface.superview != nil)

    window.sendEvent(press("\u{1B}", keyCode: 0x35, flags: [], in: window))
    #expect(recorder.sent == ["leave"])
    tab.apply(WindowContents(tab: "t1", tree: tree, keyboard: terminal))
    #expect(window.firstResponder === surface)
  }

  /// The message box takes the keyboard, and the core's `send_message` chord posts from it.
  @MainActor
  @Test("the message box takes the keyboard and posts on ⌘↩")
  func theMessageBoxPostsOnTheChord() async throws {
    let (window, _, host, recorder) = conversationWindow()
    let review = ConversationGroup(daemon: "local", group: "review")
    host.show(review) { window.contentView?.addSubview($0) }
    host.hosting?.frame = window.contentView?.bounds ?? .zero
    try await answered("the message box to take the keyboard") { host.holdsKeyboard }
    let field = try #require(window.firstResponder as? MessageBoxTextView)

    field.insertText("yes", replacementRange: NSRange(location: NSNotFound, length: 0))
    #expect(recorder.edits.last?.text == "yes", "the edit never reached the core")
    window.sendEvent(press("\r", keyCode: 0x24, flags: .command, in: window))

    #expect(recorder.sent.last == "post review")
  }

  /// Escape ends an input method's composition in the message box before it means leaving.
  @MainActor
  @Test("Escape while composing in the message box ends the composition and stays")
  func escapeWhileComposingInTheBoxStays() async throws {
    let (window, _, host, recorder) = conversationWindow()
    let review = ConversationGroup(daemon: "local", group: "review")
    host.show(review) { window.contentView?.addSubview($0) }
    host.hosting?.frame = window.contentView?.bounds ?? .zero
    try await answered("the message box to take the keyboard") { host.holdsKeyboard }
    let field = try #require(window.firstResponder as? MessageBoxTextView)
    field.setMarkedText(
      "か", selectedRange: NSRange(location: 1, length: 0),
      replacementRange: NSRange(location: NSNotFound, length: 0))
    #expect(field.hasMarkedText())

    window.sendEvent(press("\u{1B}", keyCode: 0x35, flags: [], in: window))

    #expect(!field.hasMarkedText(), "the composition is still open")
    #expect(!recorder.sent.contains("leave"), "Escape during a composition left the conversation")
    #expect(host.holdsKeyboard)
  }
}

extension SurfaceGUITests {
  /// Undo and Redo in the message box, as the Edit menu's items carry them out, on the text view
  /// holding the window's keyboard. The test names that view, since a test process cannot count
  /// on a key window.
  @MainActor
  @Test("the message box undoes and redoes what was typed, as the Edit menu asks")
  func theMessageBoxUndoesWhatWasTyped() async throws {
    let (window, _, host, recorder) = conversationWindow()
    let editing = EditMenu.editedText
    defer { EditMenu.editedText = editing }
    EditMenu.editedText = { window.firstResponder as? NSTextView }
    let review = ConversationGroup(daemon: "local", group: "review")
    host.show(review) { window.contentView?.addSubview($0) }
    host.hosting?.frame = window.contentView?.bounds ?? .zero
    try await answered("the message box to take the keyboard") { host.holdsKeyboard }
    let field = try #require(window.firstResponder as? MessageBoxTextView)
    let undo = press("z", keyCode: 0x06, flags: .command, in: window)
    #expect(EditMenu.takes(undo, editing: ZenoWindow.textBeingEdited(by: field) != nil))

    field.insertText("yes", replacementRange: NSRange(location: NSNotFound, length: 0))
    field.breakUndoCoalescing()
    try await answered("the typing to be something Undo can take back") {
      await polled(within: .milliseconds(250)) { field.undoManager?.canUndo == true }
    }

    TextUndo.shared.undo(nil)
    #expect(field.string == "")
    #expect(recorder.edits.last?.text == "", "the core still holds the undone words")
    TextUndo.shared.redo(nil)
    #expect(field.string == "yes")
    #expect(recorder.edits.last?.text == "yes")
  }

  /// Undo in a banner's reply, which SwiftUI draws as a `TextEditor`, as the Edit menu's item
  /// carries it out.
  @MainActor
  @Test("a banner's reply undoes what was typed, as the Edit menu asks")
  func aBannerReplyUndoesWhatWasTyped() async throws {
    let (window, host, _) = bannerWindow()
    let editing = EditMenu.editedText
    defer { EditMenu.editedText = editing }
    EditMenu.editedText = { window.firstResponder as? NSTextView }
    let editor = try #require(replyEditor(in: host.hosting))
    window.makeFirstResponder(editor)
    #expect(editor.allowsUndo)

    editor.insertText("yes", replacementRange: NSRange(location: NSNotFound, length: 0))
    editor.breakUndoCoalescing()
    try await answered("the field's words to reach the board") {
      await polled(within: .milliseconds(250)) {
        host.board.reply(for: aBanner("g", seq: 4)) == "yes"
      }
    }

    try await answered("the typing to be something Undo can take back") {
      await polled(within: .milliseconds(250)) { editor.undoManager?.canUndo == true }
    }
    TextUndo.shared.undo(nil)
    #expect(editor.string.isEmpty, "the undo took nothing back")
    try await answered("the undone words to leave the board") {
      await polled(within: .milliseconds(250)) {
        host.board.reply(for: aBanner("g", seq: 4)).isEmpty
      }
    }
  }
}

extension SurfaceGUITests {
  /// A question's answers in the conversation are reached from the message box with Tab, and
  /// Return picks the one holding the keyboard, which asks the core and gives the keyboard back
  /// to the box for a note or the send chord.
  @MainActor
  @Test("Tab from the message box reaches the newest question's answers, and Return picks one")
  func tabReachesAQuestionsAnswersInTheConversation() async throws {
    let (window, _, host, recorder) = conversationWindow()
    host.thread.apply(conversationWithAQuestion(44))
    let review = ConversationGroup(daemon: "local", group: "review")
    host.show(review) { window.contentView?.addSubview($0) }
    host.hosting?.frame = window.contentView?.bounds ?? .zero
    try await answered("the message box to take the keyboard") { host.holdsKeyboard }
    let field = try #require(window.firstResponder as? MessageBoxTextView)

    window.sendEvent(press("\t", keyCode: 0x30, flags: [], in: window))
    try await answered("Tab to move the keyboard to the first answer") {
      await polled(within: .milliseconds(250)) {
        guard let responder = window.firstResponder as? NSView, let hosting = host.hosting
        else { return false }
        return responder !== field && responder.isDescendant(of: hosting)
      }
    }
    #expect(field.string.isEmpty, "Tab wrote itself into the message box")
    window.sendEvent(press("\r", keyCode: 0x24, flags: [], in: window))

    #expect(recorder.picks.map(\.question) == [44])
    #expect(recorder.picks.map(\.answer) == [0])
    try await answered("the keyboard to go back to the message box") { host.holdsKeyboard }
  }

  /// A digit typed in the message box is text, never a pick, since a reply may start with "1.".
  @MainActor
  @Test("a digit typed in the message box is text, with a question in the thread")
  func aDigitInTheMessageBoxIsText() async throws {
    let (window, _, host, recorder) = conversationWindow()
    host.thread.apply(conversationWithAQuestion(44))
    let review = ConversationGroup(daemon: "local", group: "review")
    host.show(review) { window.contentView?.addSubview($0) }
    host.hosting?.frame = window.contentView?.bounds ?? .zero
    try await answered("the message box to take the keyboard") { host.holdsKeyboard }
    let field = try #require(window.firstResponder as? MessageBoxTextView)

    window.sendEvent(press("1", keyCode: 0x12, flags: [], in: window))
    window.sendEvent(press(".", keyCode: 0x2F, flags: [], in: window))

    #expect(field.string == "1.")
    #expect(recorder.picks.isEmpty, "a digit picked an answer")
    #expect(host.holdsKeyboard)
  }
}

/// The conversation `review` holding question #`seq`, which the human may answer.
private func conversationWithAQuestion(_ seq: UInt64) -> Zeno_ConversationChanged {
  var changed = Zeno_ConversationChanged()
  changed.daemonID = "local"
  changed.group = "review"
  var row = Zeno_ConversationRow()
  row.message.seq = seq
  row.message.author = "otter"
  row.message.authorName = "otter"
  row.message.answers = ["Run it now", "Skip it"]
  row.message.answerable = true
  changed.rows = [row]
  return changed
}

/// A window holding a tab and a conversation over it, as `ZenoWindow` lays them out, with the
/// conversation's requests recorded and the window's key presses offered to it first.
@MainActor
private func conversationWindow() -> (
  KeyboardWindow, TabView, ConversationHost, ConversationRecorder
) {
  let recorder = ConversationRecorder()
  let window = KeyboardWindow(
    contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.titled],
    backing: .buffered, defer: false)
  let content = NSView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
  window.contentView = content
  let surfaces = PaneSurfaces(parkedIn: content) { _, _, _ in }
  let tab = TabView(frame: content.bounds, surfaces: surfaces)
  content.addSubview(tab)
  let host = ConversationHost(requests: recorder.requests)
  host.take(bindings: [
    Core.Binding(action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true),
    Core.Binding(action: "close_conversation", key: "Escape", modifiers: [], inTextField: true),
  ])
  var opened = Zeno_MessageBoxChanged()
  opened.daemonID = "local"
  opened.group = "review"
  host.box.apply(opened)
  window.onKeyDown = { host.handles($0) }
  return (window, tab, host, recorder)
}

@MainActor
private func bannerWindow(
  answers: [String] = [], author: String = "otter"
) -> (NSWindow, BannerHost, BannerRecorder) {
  let (board, recorder) = recordedBoard()
  board.take(bindings: [
    Core.Binding(action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
  ])
  board.apply(bannerStack(aBanner("g", seq: 4, author: author, answers: answers)))
  let fixture = OverlayTestWindow()
  GUIFixtures.keep(fixture)
  let host = BannerHost(board: board)
  host.overlays = fixture.host
  host.show(true)
  fixture.host.layoutNow()
  return (fixture.window, host, recorder)
}

/// Keeps a test's overlay window alive for as long as the test runs.
@MainActor
private enum GUIFixtures {
  static var kept: [OverlayTestWindow] = []
  static func keep(_ fixture: OverlayTestWindow) { kept.append(fixture) }
}

extension BannerHost {
  /// The view its message cards are drawn in.
  var hosting: NSView { overlays?.view ?? NSView() }
}

/// Shows `banner`, whose answer has been picked, and waits for it to be drawn: until then a key
/// press is handled as if nothing were picked. The picked answer is a line of its own, so the card
/// grows.
@MainActor
private func showPicked(_ banner: Zeno_Banner, in host: BannerHost) async throws {
  let id = BannerHost.id(of: banner)
  let before = host.overlays?.hosting(for: id)?.fittingSize.height ?? 0
  host.board.apply(bannerStack(banner))
  try await answered("the picked answer to be drawn") {
    host.overlays?.layoutNow()
    return (host.overlays?.hosting(for: id)?.fittingSize.height ?? 0) > before
  }
}

/// The text view SwiftUI draws a reply field's `TextEditor` as.
@MainActor
private func replyEditor(in view: NSView) -> NSTextView? {
  OverlayHost.firstField(in: view)
}

@MainActor
private func press(
  _ characters: String, keyCode: UInt16, flags: NSEvent.ModifierFlags, in window: NSWindow
) -> NSEvent {
  NSEvent.keyEvent(
    with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
    windowNumber: window.windowNumber, context: nil, characters: characters,
    charactersIgnoringModifiers: characters, isARepeat: false, keyCode: keyCode)!
}

extension SurfaceGUITests {
  @MainActor
  @Test(
    "copy mode inspects scrollback, selects text, and survives alternate screen and mouse capture")
  func copyModeWorksOnARealSurface() async throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 160))
    let surface = try renderer.makeSurface(
      in: view,
      command:
        "/bin/sh -c \"for i in 1 2 3 4 5 6 7 8 9 10 11 12; do printf 'row-%02d alpha beta\\n' \\$i; done; printf '\\033[?1000h'; sleep 10\""
    )
    surface.setSize(width: 800, height: 320)

    try await answered("scrollback rows and mouse capture to arrive") {
      guard let info = surface.copyGridInfo() else { return false }
      return info.totalRows >= 12 && surface.mouseCaptured
    }

    let info = try #require(surface.copyGridInfo())
    let wanted = "row-01".unicodeScalars.map(\.value)
    // Not always the first row: the command runs under `login`, which can print a line of its own.
    let row = try #require(
      (0..<info.totalRows).first { row in
        surface.readRowCells(historyRow: row, maxCols: Int(info.cols)).0.starts(with: wanted)
      })
    let (_, flags) = surface.readRowCells(historyRow: row, maxCols: Int(info.cols))
    #expect((flags[0] & 1) != 0)

    // Selects even while mouse reporting is captured.
    #expect(
      surface.setSelection(startRow: row, startCol: 0, endRow: row, endCol: 5, rectangle: false))
    #expect(surface.selectedText == "row-01")
    surface.scrollToRow(row)
    surface.clearSelection()
    #expect(surface.selectedText == nil)
  }

  @MainActor
  @Test("the cells of a real selection are known, a block's and one scrolled partly off too")
  func selectedCellsAreKnownOnARealSurface() async throws {
    let renderer = try sharedRenderer()
    let view = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 160))
    // Five columns each: a name with a mark in it, wide characters, and a symbol beside them.
    let surface = try renderer.makeSurface(
      in: view,
      command:
        "/bin/sh -c \"for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do printf 'cafe\\314\\201 \\346\\227\\245\\346\\234\\254 \\342\\206\\222 z\\n'; done; printf end; sleep 10\""
    )
    surface.setSize(width: 800, height: 320)
    try await answered("the last row to arrive, with rows scrolled off above") {
      guard let info = surface.copyGridInfo(), info.viewportTopRow > 2 else { return false }
      let last = surface.readRowCells(historyRow: info.historyRow(info.totalRows - 1), maxCols: 3)
      return last.codepoints == "end".unicodeScalars.map(\.value)
    }
    let info = try #require(surface.copyGridInfo())
    let (columns, onScreen) = (Int(info.cols), Int(info.rows))
    let top = info.historyRow(info.viewportTopRow)

    /// Which of the first ten columns are known to be selected, by row on screen.
    func selected(_ rows: ClosedRange<Int>, _ sides: ClosedRange<Int>, block: Bool) throws
      -> [[Int]]?
    {
      try #require(
        surface.setSelection(
          startRow: UInt64(Int(top) + rows.lowerBound), startCol: UInt16(sides.lowerBound),
          endRow: UInt64(Int(top) + rows.upperBound), endCol: UInt16(sides.upperBound),
          rectangle: block))
      let cells = try #require(surface.selectedCells)
      let selection = FileDrag.Selection(
        cells: cells, columns: columns, rowsOnScreen: onScreen,
        text: try #require(surface.selectedText), textOf: surface.text(ofCells:asBlock:))
      return selection.membership().map { isSelected in
        (0...3).map { row in (0..<10).filter { isSelected(row * columns + $0) } }
      }
    }
    let all = Array(0..<10)
    #expect(try selected(1...2, 0...3, block: true) == [[], [0, 1, 2, 3], [0, 1, 2, 3], []])
    #expect(try selected(1...2, 5...8, block: true) == [[], [5, 6, 7, 8], [5, 6, 7, 8], []])
    #expect(try selected(1...2, 5...8, block: false) == [[], [5, 6, 7, 8, 9], Array(0...8), []])
    #expect(try selected(-2...1, 5...8, block: false) == [all, Array(0...8), [], []])
    #expect(try selected(-2...1, 5...8, block: true) == nil, "its sides are off screen")
  }

  @MainActor
  @Test("a canvas leaves shortcuts to AppKit and enables Copy for selected text", .ownsTheSeam)
  func aCanvasHandlesReadingKeys() async throws {
    let fixture = try await CanvasGUI(
      html: """
        <p>Copy from the canvas</p>
        <img id="sample" src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7">
        <div style="height: 2000px"></div>
        """)
    defer { fixture.close() }
    let (window, canvas, browser, webView) = fixture.views
    let imageWidth = try await fixture.javascript(
      "return document.querySelector('#sample').naturalWidth;")
    #expect(imageWidth as? Int == 1)
    var routed: [NSEvent.EventType] = []
    canvas.sendKey = { event in
      routed.append(event.type)
      return true
    }

    let target = CanvasMenuTarget()
    let menu = AppMenu.build(
      target: target, bindings: [.init(action: "split_right", key: "KeyA", modifiers: ["super"])])
    let split = press("a", keyCode: 0, flags: .command, in: window)
    #expect(!window.performKeyEquivalent(with: split))
    #expect(menu.performKeyEquivalent(with: split))
    #expect(target.splits == 1)
    #expect(routed.isEmpty)

    window.sendEvent(press("\u{F701}", keyCode: 125, flags: [], in: window))
    try await answered("an unbound Down key to scroll the web view") {
      (await browser.scrollPosition()?.y ?? 0) > 0
    }
    let release = try #require(
      NSEvent.keyEvent(
        with: .keyUp, location: .zero, modifierFlags: [], timestamp: 0,
        windowNumber: window.windowNumber, context: nil, characters: "\u{F701}",
        charactersIgnoringModifiers: "\u{F701}", isARepeat: false, keyCode: 125))
    window.sendEvent(release)
    #expect(routed == [.keyDown, .keyUp])

    canvas.perform(.selectAll)
    try await answered("canvas text to be selected") {
      (try? await fixture.javascript("return window.getSelection().toString();") as? String)?
        .contains("Copy from the canvas") == true
    }
    let responder = try #require(window.firstResponder as? NSView)
    #expect(responder === webView || responder.isDescendant(of: webView))
    let action = #selector(NSText.copy(_:))
    let copy = try #require(
      menu.items.compactMap(\.submenu).flatMap(\.items).first {
        $0.action == action
      })
    #expect(copy.target == nil)
    #expect(responder.responds(to: action))
    copy.target = responder
    copy.menu?.update()
    #expect(copy.isEnabled)
  }

  @MainActor
  @Test(
    "canvas mouse and keyboard links open externally and navigation is refused",
    .ownsTheSeam, arguments: [false, true])
  func aCanvasKeepsNavigationOutside(scripts: Bool) async throws {
    let recorder = seam(RecordingDispatcher())
    var opened: [URL] = []
    let fixture = try await CanvasGUI(
      scripts: scripts,
      html: """
        <p><a id="mouse" href="mailto:mouse@example.invalid">Mouse link</a></p>
        <p><a id="keyboard" href="mailto:key@example.invalid">Keyboard link</a></p>
        <form><button>Submit</button></form>
        """,
      open: { opened.append($0) })
    defer { fixture.close() }
    let (window, _, _, webView) = fixture.views
    let submission = try await fixture.javascript(
      """
      return document.querySelector('form')
        .dispatchEvent(new Event('submit', {bubbles: true, cancelable: true}));
      """)
    #expect(submission as? Bool == false)

    _ = try await fixture.javascript("document.querySelector('#keyboard').focus();")
    window.sendEvent(press("\r", keyCode: 36, flags: [], in: window))
    try await answered("the keyboard link to reach the external opener") { opened.count == 1 }

    let raw = try await fixture.javascript(
      """
      const box = document.querySelector('#mouse').getBoundingClientRect();
      return [box.left + box.width / 2, box.top + box.height / 2];
      """)
    let point = try #require(raw as? [Double])
    try #require(point.count == 2)
    let y = webView.isFlipped ? point[1] : webView.bounds.height - point[1]
    let location = webView.convert(NSPoint(x: point[0], y: y), to: nil)
    for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
      let event = try #require(
        NSEvent.mouseEvent(
          with: type, location: location, modifierFlags: [],
          timestamp: ProcessInfo.processInfo.systemUptime,
          windowNumber: window.windowNumber, context: nil, eventNumber: 1,
          clickCount: 1, pressure: type == .leftMouseDown ? 1 : 0))
      if type == .leftMouseDown {
        webView.mouseDown(with: event)
      } else {
        webView.mouseUp(with: event)
      }
    }
    try await answered("the mouse link to reach the external opener") { opened.count == 2 }
    #expect(
      opened.map(\.absoluteString) == [
        "mailto:key@example.invalid", "mailto:mouse@example.invalid",
      ])

    webView.load(URLRequest(url: try #require(URL(string: "about:blank"))))
    try await answered("a second navigation to be refused") {
      recorder.requests.contains {
        $0.logRecord.event == "canvas.blocked" && $0.logRecord.fields["scheme"] == "about"
      }
    }
    #expect(opened.count == 2)
  }
}

extension SurfaceGUITests {
  /// The page's own fields take what is typed, and nothing typed reaches the stored document:
  /// a form still cannot be submitted.
  @MainActor
  @Test(
    "typing reaches a canvas's inputs, textareas and editable regions", .ownsTheSeam,
    arguments: [false, true])
  func aCanvasTakesTyping(scripts: Bool) async throws {
    let fixture = try await CanvasGUI(
      scripts: scripts,
      html: """
        <form><input id="field"><textarea id="area"></textarea></form>
        <div id="region" contenteditable="true"></div>
        """)
    defer { fixture.close() }
    let window = fixture.views.window
    let read = [
      "#field": "return document.querySelector('#field').value;",
      "#area": "return document.querySelector('#area').value;",
      "#region": "return document.querySelector('#region').textContent;",
    ]
    for (selector, value) in read.sorted(by: { $0.key < $1.key }) {
      _ = try await fixture.javascript("document.querySelector('\(selector)').focus();")
      window.sendEvent(press("h", keyCode: 4, flags: [], in: window))
      window.sendEvent(press("i", keyCode: 34, flags: [], in: window))
      try await answered("\(selector) to hold what was typed") {
        (try? await fixture.javascript(value) as? String) == "hi"
      }
    }
    let submitted = try await fixture.javascript(
      """
      return document.querySelector('form')
        .dispatchEvent(new Event('submit', {bubbles: true, cancelable: true}));
      """)
    #expect(submitted as? Bool == false, "a typed form must still not be submitted")
  }
}

@MainActor
private final class CanvasMenuTarget: NSObject {
  var splits = 0
  @objc func splitRight(_ sender: Any?) { splits += 1 }
}

@MainActor
private struct CanvasGUI {
  let views:
    (
      window: KeyboardWindow, canvas: CanvasView, browser: WKCanvasBrowser, webView: WKWebView
    )

  init(scripts: Bool = false, html: String, open: @escaping (URL) -> Void = { _ in }) async throws {
    let browser = WKCanvasBrowser()
    let canvas = CanvasView(
      pane: PaneKey(daemon: "local", pane: "canvas"), revision: 1, title: "Loading",
      source: CanvasGUISource(html: html, scripts: scripts), terminalAppearance: Appearance(),
      browser: browser,
      openLink: open)
    let window = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = canvas
    window.makeKeyAndOrderFront(nil)
    canvas.focus(in: window)
    do {
      try await answered("WebKit to render the canvas") { canvas.title == "Canvas" }
      let webView = try #require(browser.focusTarget as? WKWebView)
      views = (window, canvas, browser, webView)
    } catch {
      canvas.tearDown()
      window.close()
      throw error
    }
  }

  func javascript(_ source: String) async throws -> Any? {
    try await views.webView.callAsyncJavaScript(
      source, arguments: [:], in: nil, contentWorld: .world(name: "Zeno Canvas GUI Test"))
  }

  func close() {
    views.canvas.tearDown()
    views.window.close()
  }
}

private struct CanvasGUISource: CanvasPageSource {
  let html: String
  let scripts: Bool

  @MainActor
  func observeRevisions(
    for pane: PaneKey, receive: @escaping (UInt64, Bool) -> Void
  ) -> @MainActor () -> Void { {} }

  func page(for pane: PaneKey, revision: UInt64) async throws -> CanvasPage {
    CanvasPage(
      revision: revision, kind: .html, title: "Canvas", html: html,
      policy: CanvasPolicy(
        loadSchemes: ["zeno-canvas", "data", "blob", "about"], scriptsEnabled: scripts,
        externalLinkSchemes: ["http", "https", "mailto"], lockdownMode: scripts))
  }
}

/// A plugin card's question in a real window, entered from the keyboard: the field and the
/// answers SwiftUI draws take the keyboard here, which the default suite never lets them do.
@MainActor
private func questionWindow(
  sendChord: Core.Binding = Core.Binding(
    action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
) throws -> (OverlayTestWindow, OverlayDraft, NSTextView) {
  let fixture = OverlayTestWindow()
  GUIFixtures.keep(fixture)
  fixture.host.sendChord = { sendChord }
  fixture.host.apply(overlaysChanged(aQuestionCard()))
  fixture.host.layoutNow()
  let draft = try #require(fixture.host.draftFor("7.3@local"))
  #expect(fixture.host.enterCard("7.3@local"))
  let field = try #require(fixture.window.firstResponder as? NSTextView)
  #expect(field !== fixture.typing, "entering the card left the keyboard where it was")
  return (fixture, draft, field)
}

@MainActor
private func type(_ text: String, into field: NSTextView, reaching draft: OverlayDraft)
  async throws
{
  let before = draft.text
  field.insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
  try await answered("the field's words to reach the draft") {
    await polled(within: .milliseconds(250)) { draft.text == before + text }
  }
}

extension SurfaceGUITests {
  /// A digit typed in a question's field is text, since a note may start with "1."; Tab and
  /// Shift-Tab reach the first and the last answer, and Space or Return picks one and only picks.
  @MainActor
  @Test(
    "a question card's digits are text, Tab and Shift-Tab reach its answers, Space or Return picks")
  func aQuestionCardsAnswersAreReachedFromItsField() async throws {
    let (fixture, draft, field) = try questionWindow()
    let window = fixture.window

    try await type("1. because", into: field, reaching: draft)
    #expect(draft.pick == nil, "a digit picked an answer")

    window.sendEvent(press("\t", keyCode: 0x30, flags: [], in: window))
    try await answered("Tab to move the keyboard to the first answer") {
      window.firstResponder !== field && fixture.host.holdsKeyboard
    }
    #expect(draft.text == "1. because", "Tab wrote itself into the note")
    window.sendEvent(press("\r", keyCode: 0x24, flags: [], in: window))
    try await answered("Return to pick the first answer") { draft.pick == "keep" }
    window.sendEvent(press(" ", keyCode: 0x31, flags: [], in: window))
    try await answered("Space to take the pick back") { draft.pick == nil }
    #expect(fixture.submits.isEmpty, "picking an answer sent it")

    window.makeFirstResponder(field)
    window.sendEvent(press("\t", keyCode: 0x30, flags: .shift, in: window))
    try await answered("Shift-Tab to move the keyboard to the last answer") {
      window.firstResponder !== field && fixture.host.holdsKeyboard
    }
    window.sendEvent(press(" ", keyCode: 0x31, flags: [], in: window))
    try await answered("Space to pick the last answer") { draft.pick == "clear" }
  }

  /// The send chord is whatever `send_message` is bound to, Return alone included, and it sends
  /// from the field and from an answer alike.
  @MainActor
  @Test("a question card sends on the send chord as bound", arguments: [true, false])
  func aQuestionCardSendsOnTheBoundChord(withCommand: Bool) async throws {
    let (fixture, draft, field) = try questionWindow(
      sendChord: Core.Binding(
        action: "send_message", key: "Enter", modifiers: withCommand ? ["super"] : [],
        inTextField: true))
    let window = fixture.window
    try await type("the disk is full", into: field, reaching: draft)
    // Any other Return is a new line, since a note may run to several.
    window.sendEvent(press("\r", keyCode: 0x24, flags: .option, in: window))
    try await answered("Option-Return to start a new line") {
      await polled(within: .milliseconds(250)) { draft.text == "the disk is full\n" }
    }
    #expect(fixture.submits.isEmpty, "a chord that is not send_message sent")

    window.sendEvent(press("\r", keyCode: 0x24, flags: withCommand ? .command : [], in: window))
    let submit = try #require(fixture.submits.last)
    #expect(fixture.submits.count == 1)
    #expect(submit.text == "the disk is full\n" && submit.choice.isEmpty)
    #expect(draft.isLocked, "the draft can change while its send is pending")
  }

  /// Esc ends an input method's composition before it means anything to the card, and only Esc
  /// with nothing being composed gives the keyboard back to where it was.
  @MainActor
  @Test("Esc in a question's field ends a composition first, then gives the keyboard back")
  func escapeInAQuestionsFieldEndsTheCompositionFirst() async throws {
    let (fixture, _, field) = try questionWindow()
    let window = fixture.window
    field.setMarkedText(
      "か", selectedRange: NSRange(location: 1, length: 0),
      replacementRange: NSRange(location: NSNotFound, length: 0))
    #expect(field.hasMarkedText())

    window.sendEvent(press("\u{1B}", keyCode: 0x35, flags: [], in: window))
    #expect(!field.hasMarkedText(), "the composition is still open")
    #expect(window.firstResponder === field, "Esc during a composition left the field")

    window.sendEvent(press("\u{1B}", keyCode: 0x35, flags: [], in: window))
    try await answered("Esc to give the keyboard back to the typing view") {
      window.firstResponder === fixture.typing
    }
  }

  /// Undo in a question's field, as the Edit menu's item carries it out, takes the words back out
  /// of the draft too.
  @MainActor
  @Test("a question's field undoes what was typed, as the Edit menu asks")
  func aQuestionsFieldUndoesWhatWasTyped() async throws {
    let (fixture, draft, field) = try questionWindow()
    let editing = EditMenu.editedText
    defer { EditMenu.editedText = editing }
    EditMenu.editedText = { fixture.window.firstResponder as? NSTextView }
    #expect(field.allowsUndo)

    try await type("keep it", into: field, reaching: draft)
    field.breakUndoCoalescing()
    try await answered("the typing to be something Undo can take back") {
      await polled(within: .milliseconds(250)) { field.undoManager?.canUndo == true }
    }
    TextUndo.shared.undo(nil)
    #expect(field.string.isEmpty, "the undo took nothing back")
    try await answered("the undone words to leave the draft") { draft.text.isEmpty }
  }

  /// A card published while somebody types into another card's field takes nothing from them:
  /// the keyboard stays in the field and the next keystroke lands in the same draft.
  @MainActor
  @Test("a card published mid-sentence never takes the keyboard from a question's field")
  func aPublishedCardNeverInterceptsTyping() async throws {
    let (fixture, draft, field) = try questionWindow()
    try await type("half a", into: field, reaching: draft)

    var another = aQuestionCard("9.1@local", generation: 1)
    another.content.title = "Another question"
    fixture.host.apply(overlaysChanged(revision: 2, aQuestionCard(), another))
    fixture.host.layoutNow()
    #expect(fixture.window.firstResponder === field, "the new card took the keyboard")

    try await type(" sentence", into: field, reaching: draft)
    #expect(draft.text == "half a sentence")
    #expect(fixture.host.draftFor("9.1@local")?.text.isEmpty ?? true)
  }
}
