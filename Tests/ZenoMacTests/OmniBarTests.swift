import AppKit
import Testing
import os

@testable import ZenoMac

// The shell's part of the omni bar: which actions it offers, how a hit reads, and where the
// highlight goes. The ranking itself is the core's, pinned in corpus/conformance/omni_bar.json.

@Suite("the omni bar")
struct OmniBarTests {
  @Test("the highlight starts on the first row of every answer and wraps at both ends")
  func selectionWraps() {
    var selection = PickerSelection()
    selection.replace(count: 3)
    #expect(selection.index == 0)
    selection.move(by: -1)
    #expect(selection.index == 2)
    selection.move(by: 1)
    #expect(selection.index == 0)
    selection.move(by: 1)
    selection.replace(count: 5)
    #expect(selection.index == 0, "a new answer puts the highlight back on its best row")
  }

  @Test("an empty answer has nothing highlighted, and moving does nothing")
  func emptyAnswer() {
    var selection = PickerSelection()
    selection.replace(count: 0)
    selection.move(by: 1)
    #expect(selection.index == nil)
    selection.select(4)
    #expect(selection.index == nil)
  }

  @Test("a background refresh can keep a highlight or clear one that disappeared")
  func refreshPreservesTheChosenResult() {
    var selection = PickerSelection()
    selection.replace(count: 3, selected: 2)
    #expect(selection.index == 2)
    selection.replace(count: 3, selected: nil)
    #expect(selection.index == nil)
    selection.move(by: 1)
    #expect(selection.index == 0)
  }

  /// What ⌘⇧P opens: the bar with `>` already typed, so the first answer lists actions alone
  /// and the first key typed goes after it.
  @MainActor
  @Test("opened for actions, it starts with > in the field and asks for actions alone")
  func opensOnActions() {
    let picker = PickerPanel()
    picker.present = { _, _ in }
    picker.giveKeyboard = { _, _ in }
    picker.retire = { _, _, _ in }
    var asked: [String] = []
    picker.onQuery = { query in
      asked.append(query)
      return []
    }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 600, height: 400), styleMask: [.titled],
      backing: .buffered, defer: true)

    picker.show(over: window, placeholder: "", text: ">")

    #expect(asked == [">"])
    #expect(picker.field.stringValue == ">")
  }

  @MainActor
  @Test("a query that matches nothing says so, and a prompt for text does not")
  func nothingMatches() throws {
    let picker = offscreenPanel()
    var panel: NSPanel?
    picker.present = { shown, _ in panel = shown }
    picker.onQuery = { $0.isEmpty ? [PickerRow(title: "Result")] : [] }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 960, height: 600), styleMask: [.titled],
      backing: .buffered, defer: true)

    picker.show(over: window, placeholder: "")
    #expect(picker.emptyNote.isHidden)
    let oneRowHeight = try #require(panel).frame.height

    picker.show(over: window, placeholder: "", text: "zzz")
    #expect(!picker.emptyNote.isHidden)
    #expect(picker.emptyNote.stringValue == "No matches")
    #expect(panel?.frame.height == oneRowHeight, "the note has a row's room")
    #expect(picker.emptyNote.frame.maxY < picker.field.frame.minY)

    picker.show(over: window, placeholder: "", takesText: true)
    #expect(picker.emptyNote.isHidden)
    #expect(panel?.frame.height == PickerPanel.fieldHeight)
  }

  @MainActor
  @Test("the picker keeps all results when it makes room below the panel")
  func pickerMakesRoomForOverlay() throws {
    let picker = PickerPanel()
    var panel: NSPanel?
    picker.present = { shown, _ in panel = shown }
    picker.giveKeyboard = { _, _ in }
    picker.retire = { _, _, _ in }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 960, height: 600), styleMask: [.titled],
      backing: .buffered, defer: true)
    var count = 10
    var geometryChanges = 0
    picker.onQuery = { _ in (0..<count).map { PickerRow(title: "Result \($0)") } }
    picker.onGeometryChanged = { geometryChanges += 1 }

    picker.show(over: window, placeholder: "")
    let shown = try #require(panel)
    let original = shown.frame
    #expect(original.height == 452)
    #expect(geometryChanges > 0)

    geometryChanges = 0
    let pickerInWindow = CGRect(x: 180, y: 72, width: original.width, height: original.height)
    let card = CGSize(width: 308, height: 164)
    let narrow = CGRect(x: 190, y: 28, width: 770, height: 457)
    let wide = CGRect(x: 190, y: 28, width: 1000, height: 457)
    let tooShort = CGRect(x: 190, y: 28, width: 770, height: 260)
    #expect(
      OmniBar.heightLimitPoints(leavingRoomFor: card, beside: pickerInWindow, within: wide) == nil)
    #expect(
      OmniBar.heightLimitPoints(leavingRoomFor: card, beside: pickerInWindow, within: tooShort)
        == nil)
    picker.maximumHeightPoints = OmniBar.heightLimitPoints(
      leavingRoomFor: card, beside: pickerInWindow, within: narrow)
    #expect(shown.frame.height == 212)
    #expect(shown.frame.maxY == original.maxY)
    #expect(picker.rows.count == 10)
    #expect(pickerInWindow.minY + shown.frame.height + card.height <= narrow.maxY)
    #expect(geometryChanges == 1)

    count = 2
    picker.refresh { nil }
    #expect(shown.frame.height == 132)
    #expect(geometryChanges == 2)
    picker.dismiss()
    #expect(geometryChanges == 3)
  }

  @MainActor
  @Test("a short window's picker ends above its bottom edge, and follows the window's height")
  func fitsAShortWindow() throws {
    let picker = offscreenPanel()
    var panel: NSPanel?
    picker.present = { shown, _ in panel = shown }
    picker.onQuery = { _ in (0..<10).map { PickerRow(title: "Result \($0)") } }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 640, height: 420), styleMask: [.borderless],
      backing: .buffered, defer: true)

    picker.show(over: window, placeholder: "")
    let shown = try #require(panel)
    #expect(shown.frame.maxY == 420 - PickerPanel.topInset)
    #expect(shown.frame.minY >= 20, "as clear of the bottom as of the sides")
    #expect(shown.frame.minY < 20 + PickerPanel.rowHeight, "and as tall as that allows")

    window.setFrame(NSRect(x: 0, y: 0, width: 640, height: 300), display: false)
    #expect(shown.frame.maxY == 300 - PickerPanel.topInset)
    #expect(shown.frame.minY >= 20)
    window.setFrame(NSRect(x: 0, y: 0, width: 960, height: 600), display: false)
    #expect(shown.frame.height == 452, "all ten rows")
  }

  @MainActor
  @Test("a pane's state icon has the color the agent list draws that state in")
  func stateIconColor() throws {
    let picker = offscreenPanel()
    let states = StateIcon.known.sorted()
    picker.onQuery = { _ in states.map { PickerRow(title: $0, accessory: .state($0)) } }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 960, height: 600), styleMask: [.titled],
      backing: .buffered, defer: true)
    picker.show(over: window, placeholder: "")
    for name in [NSAppearance.Name.aqua, .darkAqua] {
      let appearance = try #require(NSAppearance(named: name))
      for (row, state) in states.enumerated() {
        let view = try #require(picker.tableView(NSTableView(), viewFor: nil, row: row))
        view.appearance = appearance
        let icon = try #require(view.layer?.sublayers?.compactMap { $0 as? StateIcon }.first)
        var listed: CGColor?
        appearance.performAsCurrentDrawingAppearance {
          listed = PaneAppearance.borderColor(state: state).cgColor
        }
        #expect(icon.fillColor == listed, "\(state) in \(name.rawValue)")
      }
    }
  }

  @MainActor
  @Test("a bar left open lists the panes again once their daemon is back", .ownsTheSeam)
  func listsPanesThatComeBack() throws {
    _ = NSApplication.shared
    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    zeno.opened(as: "window-restart-test")
    defer {
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }
    let picker = offscreenPanel()
    zeno.omniBar = OmniBar(owner: zeno, picker: picker)
    var found = [PickerRow(title: "helmet")]
    picker.onQuery = { _ in found }
    zeno.showOmniBar(nil)
    try #require(picker.rows.count == 1)

    found = []
    zeno.apply(Roster(tabs: []))
    #expect(picker.rows.isEmpty && !picker.emptyNote.isHidden)

    found = [PickerRow(title: "helmet"), PickerRow(title: "hound")]
    zeno.apply(Roster(tabs: []))
    #expect(picker.rows.map(\.title) == ["helmet", "hound"])
    #expect(picker.emptyNote.isHidden)
    #expect(picker.selection.index == 0, "Return goes to the first, as when the bar opened")
  }

  @MainActor
  @Test("the highlight goes with its pane: gone while it is away, back once it is", .ownsTheSeam)
  func highlightFollowsItsPane() throws {
    _ = NSApplication.shared
    func pane(_ callsign: String) -> Zeno_OmniBarItem {
      .with {
        $0.pane = .with {
          $0.daemonID = "local"
          $0.paneID = "p-\(callsign)"
          $0.callsign = callsign
        }
      }
    }
    let action = Zeno_OmniBarItem.with {
      $0.pluginAction = .with {
        $0.id = "wake.snooze"
        $0.title = "Snooze"
        $0.daemonID = "local"
      }
    }
    let found = OSAllocatedUnfairLock(initialState: [pane("helmet"), pane("hound"), action])
    let recording = seam(
      RecordingDispatcher { request in
        guard case .searchOmniBar = request.payload else { return nil }
        return .omniBarResults(.with { $0.items = found.withLock { $0 } })
      })
    defer { withExtendedLifetime(recording) {} }
    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    zeno.opened(as: "window-highlight-test")
    defer {
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }
    let picker = offscreenPanel()
    zeno.omniBar = OmniBar(owner: zeno, picker: picker)
    func press(_ command: Selector) {
      _ = picker.control(picker.field, textView: NSTextView(), doCommandBy: command)
    }
    func list(_ items: [Zeno_OmniBarItem]) {
      found.withLock { $0 = items }
      zeno.apply(Roster(tabs: []))
    }
    zeno.showOmniBar(nil)
    press(#selector(NSResponder.moveDown(_:)))
    try #require(picker.selection.index == 1)

    list([action])
    #expect(picker.selection.index == nil, "Return must not run what took the pane's place")
    press(#selector(NSResponder.insertNewline(_:)))
    #expect(picker.isShown)

    list([pane("helmet"), action])
    #expect(picker.selection.index == nil)
    list([pane("helmet"), pane("hound"), action])
    #expect(picker.selection.index == 1)

    list([])
    list([pane("helmet"), pane("hound"), action])
    #expect(picker.selection.index == 1, "nor lost with a list that emptied")

    list([action])
    zeno.omniBar.close()
    zeno.showOmniBar(nil)
    #expect(picker.selection.index == 0, "a bar opened again starts on its first row")
  }

  @MainActor
  @Test("a picker opened again starts at the top of its list")
  func opensAtTheTop() throws {
    let picker = offscreenPanel()
    var panel: NSPanel?
    picker.present = { shown, _ in panel = shown }
    picker.onQuery = { _ in (0..<30).map { PickerRow(title: "Result \($0)") } }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 960, height: 600), styleMask: [.borderless],
      backing: .buffered, defer: true)
    picker.show(over: window, placeholder: "")
    let views = try #require(panel?.contentView?.subviews)
    let scroll = try #require(views.compactMap { $0 as? NSScrollView }.first)
    scroll.documentView?.scroll(NSPoint(x: 0, y: 400))
    try #require(scroll.documentVisibleRect.minY == 400)

    picker.dismiss()
    picker.show(over: window, placeholder: "")
    #expect(scroll.documentVisibleRect.minY == 0)
  }

  @MainActor
  @Test("opening Find closes the bar and puts the keyboard in its field", .ownsTheSeam)
  func findTakesOver() async throws {
    _ = NSApplication.shared
    let recording = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .readBindings: .bindings(.with { $0.bindings = [.with { $0.action = "find" }] })
        case .searchOmniBar:
          .omniBarResults(.with { $0.items = [.with { $0.action = "core.find" }] })
        case .canvasPage: .canvasRendered(.with { $0.html = "<p>Report</p>" })
        default: nil
        }
      })
    defer { withExtendedLifetime(recording) {} }
    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    zeno.opened(as: "window-find-test")
    defer {
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }
    let picker = offscreenPanel()
    var returned: [Bool] = []
    picker.retire = { _, _, returningKeyboard in returned.append(returningKeyboard) }
    zeno.omniBar = OmniBar(owner: zeno, picker: picker)
    let pane = PaneKey(daemon: "local", pane: "p1")
    zeno.apply(
      WindowContents(
        tab: "t1",
        tree: .pane(
          .init(
            daemon: pane.daemon, paneID: pane.pane, linkSocketPath: nil,
            canvas: CanvasInfo(revision: 1, kind: .markdown, title: "Report"))),
        keyboard: pane))
    let chrome = try #require(zeno.keyboardChrome())

    zeno.showOmniBar(nil)
    try #require(zeno.omniBar.isShown)
    zeno.find(nil)
    #expect(!zeno.omniBar.isShown)
    #expect(returned == [true])
    #expect(chrome.overlay != nil)
    #expect(chrome.overlayHasFocus)

    zeno.showOmniBar(nil)
    zeno.find(nil)
    #expect(!zeno.omniBar.isShown)
    #expect(chrome.overlay != nil, "Find was asked for from the bar, not closed")
    #expect(chrome.overlayHasFocus)

    zeno.showOmniBar(nil)
    try #require(picker.rows.map(\.title) == ["Find"])
    _ = picker.control(
      picker.field, textView: NSTextView(), doCommandBy: #selector(NSResponder.insertNewline(_:)))
    #expect(!zeno.omniBar.isShown)
    #expect(chrome.overlay != nil, "picking Find is asking for it too")
    #expect(chrome.overlayHasFocus)
    zeno.find(nil)
    #expect(chrome.overlay == nil)
  }

  @MainActor
  @Test("an open bar takes the colors of a theme changed under it", .ownsTheSeam)
  func recolorsWhileOpen() throws {
    _ = NSApplication.shared
    let previousWindow = Core.windowInFront
    let zeno = ZenoWindow(
      renderer: try sharedRenderer(installAsCurrent: false), executable: "/unused")
    zeno.opened(as: "window-theme-test")
    defer {
      PaneAppearance.adopt(chrome: .none)
      Windows.remove(zeno)
      zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
      zeno.window.delegate = nil
      zeno.window.close()
      Core.windowInFront = previousWindow
    }
    let bar = offscreenPanel()
    var panel: NSPanel?
    bar.present = { shown, _ in panel = shown }
    zeno.omniBar = OmniBar(owner: zeno, picker: bar)
    func wear(background: String, foreground: String) {
      PaneAppearance.adopt(
        chrome: .none, pane: .init(background: background, foreground: foreground))
      zeno.apply(appearance: Core.Appearance(pane: .init(), chrome: .none))
    }
    wear(background: "#101010", foreground: "#f0f0f0")
    zeno.showOmniBar(nil)
    let dark = try #require(panel?.contentView?.layer?.backgroundColor)
    let darkText = bar.field.textColor

    wear(background: "#fdf6e3", foreground: "#073642")
    #expect(panel?.contentView?.layer?.backgroundColor != dark)
    #expect(bar.field.textColor != darkText)
    #expect(panel?.appearance?.name == .aqua)
    #expect(zeno.omniBar.isShown)
  }

  @MainActor
  @Test("it offers the actions the menu would enable, titled and spelled as the menu has them")
  func offersWhatTheMenuEnables() {
    let bindings = [
      Core.Binding(action: "split_right", key: "KeyD", modifiers: ["super"]),
      Core.Binding(action: "compact_pane", key: "", modifiers: []),
      Core.Binding(action: "rename_pane", key: "KeyN", modifiers: ["shift", "super"]),
      Core.Binding(action: "not_in_this_shell", key: "", modifiers: []),
    ]
    let offered = OmniBar.offered(bindings: bindings) { selector, _ in
      selector != #selector(ZenoWindow.compactAgent(_:))
    }
    #expect(offered.map(\.name) == ["core.split_right", "core.rename_pane"])
    #expect(offered[0].offered.chord == "⌘D")
    #expect(offered[1].offered.title == "Rename Pane", "the ellipsis is the menu's, not a title")
    #expect(offered[1].offered.chord == "⇧⌘N")
  }

  @MainActor
  @Test("the omni bar can offer all three core zoom commands by name")
  func offersZoomCommands() {
    let bindings = ["add_pane_to_zoom", "remove_pane_from_zoom", "unzoom_tab"].map {
      Core.Binding(action: $0, key: "", modifiers: [])
    }
    let offered = OmniBar.offered(bindings: bindings) { _, _ in true }
    #expect(
      offered.map(\.name) == [
        "core.add_pane_to_zoom", "core.remove_pane_from_zoom", "core.unzoom_tab",
      ])
    #expect(offered.map(\.offered.title) == ["Add to Zoom", "Remove from Zoom", "Unzoom Tab"])
  }

  @MainActor
  @Test("the omni bar offers Mark as Unread when the focused pane can be marked")
  func offersMarkUnread() {
    let bindings = [Core.Binding(action: "mark_unread", key: "", modifiers: [])]
    let unavailable = OmniBar.offered(bindings: bindings) { selector, _ in
      ZenoWindow.isAvailable(selector, markableUnread: false)
    }
    let available = OmniBar.offered(bindings: bindings) { selector, _ in
      ZenoWindow.isAvailable(selector, markableUnread: true)
    }
    #expect(unavailable.isEmpty)
    #expect(available.map(\.name) == ["core.mark_unread"])
    #expect(available.map(\.offered.title) == ["Mark as Unread"])
    #expect(available.map(\.offered.chord) == [""])
  }

  @MainActor
  @Test("machine splits appear alongside ordinary splits only with several machines")
  func offersSplitsOnMachines() {
    let bindings = [
      Core.Binding(action: "split_right", key: "KeyD", modifiers: ["super"]),
      Core.Binding(action: "split_down", key: "", modifiers: []),
      Core.Binding(action: "split_left", key: "", modifiers: []),
    ]
    let one = OmniBar.offered(bindings: bindings, machines: ["laptop"]) { _, _ in true }
    #expect(one.map(\.name) == ["core.split_right", "core.split_down", "core.split_left"])

    let both = OmniBar.offered(bindings: bindings, machines: ["laptop", "devenv"]) { _, _ in true }
    let machineSplits = both.dropFirst(one.count)
    #expect(
      machineSplits.map(\.offered.title) == [
        "Split Right on laptop", "Split Down on laptop",
        "Split Right on devenv", "Split Down on devenv",
      ])
    let table = Dictionary(uniqueKeysWithValues: both.map { ($0.name, $0.offered) })
    let action = table["core.split_right@devenv"]
    #expect(action?.split == OmniBar.SplitDestination(side: .right, daemon: "devenv"))
    #expect(action?.chord == "")
  }

  @MainActor
  @Test("a pane reads as its callsign and name, with what it is doing and where, and its state")
  func paneRow() {
    let pane = Core.OmniBarPane(
      daemonID: "local", paneID: "p1", callsign: "otter", title: "reviewer", place: "Tab 2",
      state: "blocked", subtitle: "", agent: "claude", directory: "/tmp/zeno", home: "/home/me")
    let row = OmniBar.row(for: .pane(pane), offered: [:])
    #expect(row.lead == "otter")
    #expect(row.title == "reviewer")
    #expect(row.detail == "/tmp/zeno · Tab 2")
    #expect(row.accessory == .state("blocked"))

    var atHome = pane
    atHome.directory = "/home/me/src"
    #expect(OmniBar.row(for: .pane(atHome), offered: [:]).detail == "~/src · Tab 2")
    atHome.directory = NSHomeDirectory()
    #expect(
      OmniBar.row(for: .pane(atHome), offered: [:]).detail == "\(NSHomeDirectory()) · Tab 2",
      "this Mac's home is not the home of a pane on another machine")

    var working = pane
    working.subtitle = "Running the gate"
    #expect(
      OmniBar.row(for: .pane(working), offered: [:]).detail == "Running the gate · Tab 2",
      "what an agent says it is doing says more than where it is")

    var canvas = pane
    canvas.state = ""
    #expect(
      OmniBar.row(for: .pane(canvas), offered: [:]).accessory == PickerRow.Accessory.none,
      "a canvas runs no agent, so its row draws no state")
  }

  @Test("a closed pane's title shows ~ for its own machine's home")
  func closedPaneTitle() {
    func title(_ cwd: String) -> String {
      Core.ClosedPane(
        id: "p1", callsign: "otter", label: "", agent: "", cwd: cwd, home: "/home/me"
      ).title
    }
    #expect(title("/home/me/src") == "otter - shell in ~/src")
    #expect(title(NSHomeDirectory()) == "otter - shell in \(NSHomeDirectory())")
  }

  @Test("Recently Closed names the parent a helper closed with")
  func closedWithParentTitle() {
    func title(withParent: Bool, parent: String) -> String {
      Core.ClosedPane(
        id: "p2", callsign: "heron", label: "", agent: "claude", cwd: "/home/me/src",
        home: "/home/me", closedWithParent: withParent, parentCallsign: parent
      ).title
    }
    #expect(
      title(withParent: true, parent: "otter") == "heron - claude in ~/src, closed with otter")
    #expect(
      title(withParent: true, parent: "") == "heron - claude in ~/src, closed with its parent")
    #expect(
      title(withParent: false, parent: "otter") == "heron - claude in ~/src",
      "a helper somebody closed comes back on its own, so its title says nothing of its parent")
  }

  @Test("Recently Closed names a closed conversation the way its pane header does")
  func closedConversationTitle() {
    let unnamed = Core.ClosedPane(
      id: "p3", callsign: "temple", label: "", agent: "", cwd: "", home: "/home/me",
      conversationGroup: "moss+orbit")
    #expect(unnamed.title == "temple - Conversation, moss+orbit")
    let named = Core.ClosedPane(
      id: "p4", callsign: "temple", label: "Review", agent: "", cwd: "", home: "/home/me",
      conversationGroup: "review")
    #expect(named.title == "Review (temple) - Conversation, review")
  }

  @MainActor
  @Test("an action reads as its menu title with its chord, or alone when it has none")
  func actionRow() {
    let offered = OmniBar.offered(
      bindings: [
        Core.Binding(action: "split_right", key: "KeyD", modifiers: ["super"]),
        Core.Binding(action: "split_left", key: "", modifiers: []),
      ],
      isAvailable: { _, _ in true })
    let table = Dictionary(uniqueKeysWithValues: offered.map { ($0.name, $0.offered) })
    #expect(OmniBar.row(for: .action("core.split_right"), offered: table).accessory == .chord("⌘D"))
    #expect(
      OmniBar.row(for: .action("core.split_left"), offered: table).accessory
        == PickerRow.Accessory.none)
    #expect(OmniBar.row(for: .action("core.split_left"), offered: table).title == "Split Left")
  }

  @MainActor
  @Test("clear screen hands the daemon its own chord, and never the Return that picked it")
  func onlyAnItemsOwnChordReachesThePane() throws {
    // On the alternate screen the daemon passes that key to the program, so a Return from the
    // omni bar would press Enter in whatever the pane is running.
    let menuItem = NSMenuItem(title: "Clear Screen", action: nil, keyEquivalent: "k")
    menuItem.keyEquivalentModifierMask = [.command, .shift]
    let chord = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [.command, .shift], timestamp: 0,
        windowNumber: 0, context: nil, characters: "K", charactersIgnoringModifiers: "k",
        isARepeat: false, keyCode: 0x28))
    let enter = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false,
        keyCode: 0x24))
    let picked = NSMenuItem(title: "Clear Screen", action: nil, keyEquivalent: "")

    #expect(ZenoWindow.chord(choosing: menuItem, in: chord) === chord)
    #expect(ZenoWindow.chord(choosing: picked, in: enter) == nil, "the omni bar's Return")
    #expect(ZenoWindow.chord(choosing: menuItem, in: enter) == nil, "a menu walked by keyboard")
    #expect(ZenoWindow.chord(choosing: nil, in: chord) == nil)
  }

  @MainActor
  @Test("a plugin action row names its daemon and its binding uses the native menu")
  func pluginActionRowAndBinding() {
    let item = Core.OmniBarItem.pluginAction(
      Core.OmniBarPluginAction(
        id: "wake.snooze", title: "Snooze", daemonID: "remote", sourceTitle: "devenv"))
    let row = OmniBar.row(for: item, offered: [:])
    #expect(row.title == "Snooze")
    #expect(row.detail == "devenv")

    let binding = Core.Binding(action: "wake.snooze", key: "KeyD", modifiers: ["super"])
    let menu = AppMenu.paneItems([binding])
    #expect(menu.first?.action == #selector(ZenoWindow.runBoundPluginAction(_:)))
    #expect(menu.first?.key == "d")
  }
}
