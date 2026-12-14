import AppKit
import Carbon
import Testing

@testable import MusterMac
@testable import MusterRenderer

@MainActor
@Suite("Quick Terminal")
struct QuickTerminalTests {
  private final class Panel: QuickTerminalPresenting {
    var shown = 0
    var dismissed = 0
    var animations: [@MainActor () -> Void] = []
    func show() { shown += 1 }
    func slideOut(then: @escaping @MainActor () -> Void) { animations.append(then) }
    func dismiss() { dismissed += 1 }
  }

  @Test("showing a new presentation supersedes a pending hide")
  func rapidToggle() throws {
    let panel = Panel()
    let presentation = QuickTerminalPresentation(panel: panel, hide: { _ in })
    presentation.apply(revision: 1, visible: true, hasPane: true)
    presentation.apply(revision: 1, visible: true, hasPane: true)
    #expect(panel.shown == 1)
    presentation.apply(revision: 2, visible: false, hasPane: true)
    let old = try #require(panel.animations.first)
    presentation.apply(revision: 3, visible: true, hasPane: true)
    old()
    presentation.apply(revision: 2, visible: false, hasPane: true)
    #expect(panel.shown == 2)
    #expect(panel.dismissed == 0)
    presentation.apply(revision: 4, visible: false, hasPane: true)
    let current = try #require(panel.animations.last)
    current()
    #expect(panel.dismissed == 1)
    presentation.apply(revision: 5, visible: true, hasPane: true)
    presentation.apply(revision: 6, visible: false, hasPane: false)
    #expect(panel.dismissed == 2)
  }

  @Test("focus loss requests a hide for the presentation that lost focus")
  func hideOnFocusLoss() {
    var hides: [UInt64] = []
    let presentation = QuickTerminalPresentation(panel: Panel()) { hides.append($0) }
    presentation.lostFocus()
    presentation.apply(revision: 1, visible: true, hasPane: true)
    presentation.lostFocus()
    presentation.apply(revision: 2, visible: false, hasPane: true)
    presentation.lostFocus()
    presentation.apply(revision: 3, visible: true, hasPane: true)
    presentation.hideOnFocusLoss = false
    presentation.lostFocus()
    #expect(hides == [1])
  }

  @Test("a custom link opens its URL and runs its plugin action over the panel", .ownsTheSeam)
  func customLinks() async throws {
    let recording = seam(
      RecordingDispatcher { request in
        guard case .terminalLinkClick(let click) = request.payload else { return nil }
        if case .urlTemplate(let template)? = click.target {
          return .terminalLinkURL(.with { $0.url = template })
        }
        return .pluginPrompt(
          .with {
            $0.daemonID = "local"
            $0.id = 7
            $0.title = "Open card?"
            $0.pick.options = ["Open"]
          })
      })
    Core.finishLinkRegistration(
      [
        .with { $0.url = "https://docs.example/card" },
        .with { $0.action = "cards.open" },
      ], problem: nil)
    defer { Core.finishLinkRegistration([], problem: nil) }
    let controller = QuickTerminalController { _, _, _ in }
    var opened: [String] = []
    controller.openExternalURL = {
      opened.append($0.absoluteString)
      return true
    }
    let picker = offscreenPanel()
    controller.makePicker = { picker }
    controller.makePanel()
    let terminal = controller.makeTerminal(for: PaneKey(daemon: "local", pane: "quick"))
    func click(rule: Int) {
      terminal.onCustomLinkClick?(
        CustomLinkMatch(ruleIndex: rule, textBytes: Data("REF-42".utf8), captureBytes: []))
    }

    click(rule: 0)
    #expect(opened == ["https://docs.example/card"])
    click(rule: 1)
    await until("the plugin's question") { picker.isShown }
    #expect(picker.headingTitle.stringValue == "Open card?")
    let clicks = recording.requests.compactMap {
      if case .terminalLinkClick(let click) = $0.payload { click.paneID } else { nil }
    }
    #expect(clicks == ["quick", "quick"])

    // Nothing is left to ask it over once the panel hides.
    controller.apply(.with { $0.presentation = 1 })
    await until("the question to be ended") {
      recording.requests.contains {
        if case .answerPluginPrompt(let ended) = $0.payload { ended.windowClosed } else { false }
      }
    }
    #expect(!picker.isShown)
  }

  @Test("the panel keeps its place while a question over it has the keyboard")
  func questionOverThePanel() {
    let panel = QuickTerminalPanel()
    var losses = 0
    panel.onFocusLoss = { losses += 1 }
    let question = NSPanel(
      contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: true)
    let resigned = Notification(name: NSWindow.didResignKeyNotification)
    panel.addChildWindow(question, ordered: .above)
    panel.windowDidResignKey(resigned)
    #expect(losses == 0)
    panel.removeChildWindow(question)
    panel.windowDidResignKey(resigned)
    #expect(losses == 1)
  }

  @Test("placement uses the chosen display's usable top and width")
  func placement() {
    let screens = [
      CGRect(x: 0, y: 0, width: 1440, height: 900),
      CGRect(x: -1920, y: 180, width: 1920, height: 1080),
    ]
    #expect(QuickTerminalPanel.screenIndex(at: CGPoint(x: 100, y: 100), frames: screens) == 0)
    #expect(QuickTerminalPanel.screenIndex(at: CGPoint(x: -1500, y: 500), frames: screens) == 1)
    #expect(QuickTerminalPanel.screenIndex(at: CGPoint(x: -500, y: 0), frames: screens) == nil)

    let usable = CGRect(x: -1920, y: 230, width: 1880, height: 1000)
    #expect(
      QuickTerminalPanel.frame(on: usable, heightFraction: 0.4)
        == CGRect(x: -1920, y: 830, width: 1880, height: 400))
    #expect(QuickTerminalPanel.frame(on: usable, heightFraction: 1) == usable)
  }

  @Test("a refused hotkey leaves the earlier chord and successful replacement releases it")
  func hotkeyReplacement() {
    var attempts: [UInt32] = []
    var releases: [UInt32] = []
    var reports: [String] = []
    var toggles = 0
    let hotkey = QuickTerminalHotkey(
      register: { _, id in
        attempts.append(id)
        if id == 2 { return .failure(.init(status: OSStatus(eventHotKeyExistsErr))) }
        return .success { releases.append(id) }
      },
      report: { reports.append($0) }, toggle: { toggles += 1 })

    func binding(_ key: String) -> Core.Binding {
      .init(action: "toggle_quick_terminal", key: key, modifiers: ["control", "alt"])
    }

    hotkey.apply(binding("Space"))
    #expect(hotkey.receive(id: 1, pressed: true))
    #expect(hotkey.receive(id: 1, pressed: true))
    #expect(toggles == 1)
    hotkey.apply(binding("KeyQ"))
    #expect(releases.isEmpty)
    #expect(reports.last?.contains("still active") == true)
    #expect(hotkey.receive(id: 1, pressed: false))
    #expect(hotkey.receive(id: 1, pressed: true))
    #expect(!hotkey.receive(id: 2, pressed: true))
    #expect(toggles == 2)
    hotkey.apply(binding("KeyG"))
    #expect(releases == [1])
    #expect(!hotkey.receive(id: 1, pressed: false))
    #expect(hotkey.receive(id: 3, pressed: true))
    #expect(toggles == 3)
    hotkey.apply(binding("KeyG"))
    #expect(attempts == [1, 2, 3])
    #expect(reports.last == "")
    hotkey.apply(nil)
    #expect(releases == [1, 3])
    #expect(!hotkey.receive(id: 3, pressed: true))
  }

  @Test("only the standard copy and paste chords are handled without the app menu")
  func clipboardShortcuts() {
    func shortcut(
      _ characters: String, _ flags: NSEvent.ModifierFlags = .command,
      _ type: NSEvent.EventType = .keyDown
    ) -> QuickTerminalPanel.ClipboardShortcut? {
      let event = NSEvent.keyEvent(
        with: type, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0,
        context: nil, characters: characters, charactersIgnoringModifiers: characters,
        isARepeat: false, keyCode: 0)!
      return QuickTerminalPanel.clipboardShortcut(for: event)
    }
    #expect(shortcut("c") == .copy)
    #expect(shortcut("v") == .paste)
    #expect(shortcut("q") == nil)
    #expect(shortcut("v", .control) == nil)
    #expect(shortcut("v", [.command, .shift]) == nil)
    #expect(shortcut("c", .command, .keyUp) == nil)
  }

  @Test("the sidebar shows the separate core row without a place or a shortcut")
  func sidebar() throws {
    var changed = Muster_RosterChanged()
    #expect(SidebarModel.rows(roster: Roster(changed), agents: [:]).isEmpty)
    changed.quickTerminal = .with {
      $0.daemonID = "local"
      $0.paneID = "p1"
      $0.label = "Quick Terminal"
      $0.callsign = "otter"
    }
    let roster = Roster(changed)
    let key = PaneKey(daemon: "local", pane: "p1")
    let rows = SidebarModel.rows(roster: roster, agents: [key: PaneAgent(state: "working")])
    let row = try #require(rows.first)
    #expect(roster.panes.isEmpty && roster.hiddenPanes.isEmpty)
    #expect(rows.count == 1)
    #expect(row.kind == .pane(tabPress: 0, press: 0))
    #expect(row.reservedPresses == 0)
    #expect(row.callsign == "otter")
    #expect(row.taskLine == "Quick Terminal")
    #expect(row.state == "working")
    #expect(!SidebarModel.canArrange(key, onto: row))
  }

  @Test("the Omni Bar offers the toggle even without a workspace pane")
  func omniBar() {
    let binding = Core.Binding(action: "toggle_quick_terminal", key: "", modifiers: [])
    let actions = OmniBar.offered(bindings: [binding]) { selector, _ in
      MusterWindow.isAvailable(selector)
    }
    #expect(actions.map(\.name) == ["core.toggle_quick_terminal"])
  }
}
