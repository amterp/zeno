import AppKit
import Testing

@testable import ZenoMac
@testable import ZenoRenderer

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
            $0.pick.options = [
              .with {
                $0.id = "open"
                $0.label = "Open"
              }
            ]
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

  @Test("its own pane's type asks over it while it shows, and not while it is hidden", .ownsTheSeam)
  func paneQuestion() async throws {
    let recording = seam(RecordingDispatcher())
    let controller = QuickTerminalController { _, _, _ in }
    let picker = offscreenPanel()
    let moved = Panel()
    controller.makePicker = { picker }
    controller.presenting = { _ in moved }
    let pane = PaneKey(daemon: "local", pane: "quick")
    let prompt = try #require(
      Core.PluginPrompt(
        .with {
          $0.daemonID = "local"
          $0.id = 7
          $0.title = "Branch name"
          $0.input = .init()
        }))
    #expect(!controller.ask(prompt, in: pane))

    var shown = Zeno_QuickTerminalChanged()
    shown.presentation = 1
    shown.visible = true
    shown.machine.daemonID = "local"
    shown.machine.daemonSocket = "/nonexistent/daemon.sock"
    shown.pane.paneID = "quick"
    shown.pane.linkSocketPath = "/nonexistent/link.sock"
    controller.apply(shown)
    #expect(!controller.ask(prompt, in: PaneKey(daemon: "local", pane: "other")))
    #expect(controller.ask(prompt, in: pane))
    #expect(picker.headingTitle.stringValue == "Branch name")

    var hidden = shown
    hidden.presentation = 2
    hidden.visible = false
    controller.apply(hidden)
    await until("the question to be ended") {
      recording.requests.contains {
        if case .answerPluginPrompt(let ended) = $0.payload { ended.windowClosed } else { false }
      }
    }
    #expect(!picker.isShown)
    #expect(!controller.ask(prompt, in: pane))
    controller.apply(.with { $0.presentation = 3 })
  }

  @Test("changing the theme recolors a plugin prompt open over the Quick Terminal", .ownsTheSeam)
  func themeChangeRecolorsPrompt() async throws {
    let _ = seam(
      RecordingDispatcher { request in
        guard case .terminalLinkClick = request.payload else { return nil }
        return .pluginPrompt(
          .with {
            $0.daemonID = "local"
            $0.id = 9
            $0.title = "Pick one"
            $0.pick.options = [
              .with {
                $0.id = "a"
                $0.label = "Alpha"
              }
            ]
          })
      })
    Core.finishLinkRegistration([.with { $0.action = "cards.open" }], problem: nil)
    let previousController = QuickTerminalController.current
    defer {
      QuickTerminalController.current = previousController
      var reset = Zeno_Event()
      reset.appearanceChanged = Zeno_AppearanceChanged()
      Core.deliver(reset)
      Core.finishLinkRegistration([], problem: nil)
    }

    // Start dark.
    var dark = Zeno_Event()
    dark.appearanceChanged.appearance.background = "#1a1b26"
    dark.appearanceChanged.appearance.foreground = "#c0caf5"
    Core.deliver(dark)

    let controller = QuickTerminalController { _, _, _ in }
    QuickTerminalController.current = controller
    let picker = offscreenPanel()
    controller.makePicker = { picker }
    controller.makePanel()
    let terminal = controller.makeTerminal(for: PaneKey(daemon: "local", pane: "quick"))
    terminal.onCustomLinkClick?(
      CustomLinkMatch(ruleIndex: 0, textBytes: Data("REF-1".utf8), captureBytes: []))
    await until("the plugin's question") { picker.isShown }
    let darkText = try #require(
      picker.field.textColor?.usingColorSpace(.sRGB)?.brightnessComponent)
    #expect(darkText > 0.5, "dark theme uses light text")

    // Switch to a light theme while the question stays open.
    var light = Zeno_Event()
    light.appearanceChanged.appearance.background = "#eff1f5"
    light.appearanceChanged.appearance.foreground = "#4c4f69"
    Core.deliver(light)

    let lightText = try #require(
      picker.field.textColor?.usingColorSpace(.sRGB)?.brightnessComponent)
    #expect(lightText < 0.5, "light theme recolors the open Quick Terminal prompt to dark text")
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
    var changed = Zeno_RosterChanged()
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
    #expect(row.callsign == "otter")
    #expect(row.taskLine == "Quick Terminal")
    #expect(row.state == "working")
    #expect(!SidebarModel.canArrange(key, onto: row))
  }

  @Test("the Omni Bar offers the toggle even without a workspace pane")
  func omniBar() {
    let binding = Core.Binding(action: "toggle_quick_terminal", key: "", modifiers: [])
    let actions = OmniBar.offered(bindings: [binding]) { selector, _ in
      ZenoWindow.isAvailable(selector)
    }
    #expect(actions.map(\.name) == ["core.toggle_quick_terminal"])
  }
}
