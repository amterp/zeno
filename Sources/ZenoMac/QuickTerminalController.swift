import AppKit
import ZenoRenderer

@MainActor
public final class QuickTerminalController: NSObject {
  static var current: QuickTerminalController?

  typealias StartTerminal = @MainActor (SurfaceView, WindowContents.Machine, PaneTree.Leaf) -> Void

  private let startTerminal: StartTerminal
  private var panel: QuickTerminalPanel?
  private var presentation: QuickTerminalPresentation?
  private var placement: Placement?
  private var heightFraction: CGFloat = 0.5
  /// External URL launcher, overridable by tests so they never launch a real browser.
  var openExternalURL: (URL) -> Bool = { NSWorkspace.shared.open($0) }
  var makePicker: () -> PickerPanel = { PickerPanel() }
  var makeConfirm: () -> ConfirmPanel = { ConfirmPanel() }
  /// What moves the panel, overridable by tests so they never bring one on screen.
  var presenting: (QuickTerminalPanel) -> any QuickTerminalPresenting = { $0 }
  /// The questions of the plugin actions run from the panel since it was last shown.
  private var prompts: PluginPrompts?
  private var hideOnFocusLoss = true
  private lazy var heldPastes = HeldPastes { [weak self] held, answer in
    guard let panel = self?.panel, panel.isVisible else { return answer(false) }
    ConfirmSheet.ask(
      on: panel, question: "Paste text that may run commands?",
      body: "It has a line break, and the program in this pane did not ask for pasted text to "
        + "be marked as a paste, so each line may run as a command as it arrives.",
      confirm: "Paste", preview: held.text,
      then: { answer(true) }, otherwise: { answer(false) })
  }

  private struct Placement: Equatable {
    let pane: PaneKey
    let daemonSocket: String
    let linkSocket: String
    let restarts: UInt32
  }

  init(startTerminal: @escaping StartTerminal) {
    self.startTerminal = startTerminal
    super.init()
  }

  public static func start(renderer: Renderer, executable: String) {
    current = QuickTerminalController { terminal, machine, pane in
      TerminalBridge.start(
        terminal, on: machine, pane: pane, renderer: renderer, executable: executable)
    }
  }

  public static func stop() {
    guard let controller = current else { return }
    controller.endQuestions()
    controller.panel?.dismiss()
    controller.panel?.terminal?.tearDown()
    NotificationCenter.default.removeObserver(controller)
    current = nil
  }

  func apply(_ settings: Zeno_QuickTerminalSettings) {
    heightFraction = CGFloat(settings.heightFraction)
    hideOnFocusLoss = settings.hideOnFocusLoss
    panel?.heightFraction = heightFraction
    presentation?.hideOnFocusLoss = hideOnFocusLoss
  }

  func apply(_ changed: Zeno_QuickTerminalChanged) {
    guard changed.presentation >= (presentation?.revision ?? 0) else { return }
    if !changed.visible { endQuestions() }
    guard changed.hasPane, changed.hasMachine else {
      presentation?.apply(revision: changed.presentation, visible: false, hasPane: false)
      removeTerminal()
      return
    }
    if changed.visible && panel == nil { makePanel() }
    guard let panel, let presentation else { return }
    let pane = changed.pane
    let machine = changed.machine
    let key = PaneKey(daemon: machine.daemonID, pane: pane.paneID)
    let transport = Placement(
      pane: key, daemonSocket: machine.daemonSocket, linkSocket: pane.linkSocketPath,
      restarts: pane.bridgeRestarts)
    if placement != transport {
      removeTerminal()
      if !transport.daemonSocket.isEmpty && !transport.linkSocket.isEmpty {
        let terminal = makeTerminal(for: key)
        terminal.quickTerminal = (key, changed.presentation)
        panel.terminal = terminal
        placement = transport
        let leaf = PaneTree.Leaf(
          daemon: key.daemon, paneID: key.pane, linkSocketPath: transport.linkSocket,
          bridgeRestarts: transport.restarts)
        startTerminal(terminal, .init(socket: transport.daemonSocket), leaf)
        terminal.apply(windowIsKey: panel.isKeyWindow)
      }
    }
    panel.terminal?.quickTerminal = (key, changed.presentation)
    panel.terminal?.setFontSizeOffset(pane.fontSizeOffset)
    presentation.apply(revision: changed.presentation, visible: changed.visible, hasPane: true)
  }

  func hold(_ paste: HeldPaste) -> Bool {
    guard placement?.pane == paste.pane, panel?.isVisible == true else { return false }
    heldPastes.hold(paste)
    return true
  }

  func makePanel() {
    let panel = QuickTerminalPanel()
    WindowLook.current.apply(to: panel)
    let presentation = QuickTerminalPresentation(panel: presenting(panel)) { revision in
      Core.setQuickTerminal(visible: false, presentation: revision)
    }
    panel.heightFraction = heightFraction
    panel.prepareFrame()
    presentation.hideOnFocusLoss = hideOnFocusLoss
    panel.onFocusLoss = { [weak presentation] in presentation?.lostFocus() }
    self.panel = panel
    self.presentation = presentation
    NotificationCenter.default.addObserver(
      self, selector: #selector(screenParametersChanged),
      name: NSApplication.didChangeScreenParametersNotification, object: nil)
  }

  func recolor() {
    if let panel { WindowLook.current.apply(to: panel) }
    PaneLookBoard.shared.refresh()
    prompts?.recolor()
  }

  @objc private func screenParametersChanged() {
    panel?.relayout()
  }

  private func removeTerminal() {
    panel?.terminal?.tearDown()
    panel?.terminal = nil
    placement = nil
  }

  func makeTerminal(for key: PaneKey) -> SurfaceView {
    let terminal = SurfaceView(frame: .zero)
    terminal.onPointer = { pointer in
      Core.pointer(daemonID: key.daemon, paneID: key.pane, pointer)
    }
    terminal.onOpenLink = { [weak self] link in self?.open(link, from: key) }
    terminal.onCustomLinkClick = { [weak self] matched in
      guard let self, let panel,
        let request = Core.terminalLinkClick(matched, in: key, window: "")
      else { return }
      CustomLinks.follow(
        request, prompts: questions(over: panel), open: { self.open($0, from: key) },
        refused: { Self.tell("The link could not be opened", $0, on: panel) })
    }
    terminal.takeFiles(for: key, alertsOver: { [weak self] in self?.panel })
    terminal.onMenu = { [weak self, weak terminal] in
      guard let self, let terminal else { return nil }
      let menu = NSMenu()
      menu.addItem(withTitle: "Copy", action: #selector(SurfaceView.copy(_:)), keyEquivalent: "")
        .target = terminal
      menu.addItem(withTitle: "Paste", action: #selector(SurfaceView.paste(_:)), keyEquivalent: "")
        .target = terminal
      menu.addItem(.separator())
      menu.addItem(
        withTitle: "Hide Quick Terminal", action: #selector(hide), keyEquivalent: ""
      ).target = self
      return menu
    }
    return terminal
  }

  private func open(_ link: OpenedLink, from key: PaneKey) {
    open(
      link, daemon: key.daemon,
      saying: "A program in this pane linked some text to this address, which the screen does "
        + "not show.")
  }

  private func open(_ link: OpenedLink, daemon: String, saying: String) {
    guard let panel else { return }
    LinkPolicy.open(
      LinkPolicy.decide(link, onThisMachine: daemon == "local"), on: panel, daemon: daemon,
      opening: openExternalURL, saying: saying)
  }

  private func questions(over panel: NSWindow) -> PluginPrompts {
    if let prompts { return prompts }
    let made = PluginPrompts(
      window: panel, panel: makePicker(), confirming: makeConfirm(),
      openLink: { [weak self] url, daemon in
        self?.open(
          OpenedLink(kind: .hyperlink, url: url.absoluteString),
          daemon: daemon, saying: "A plugin linked some text to this address.")
      },
      refused: { [weak panel] reason in
        guard let panel else { return }
        Self.tell("Zeno couldn’t run the plugin action", reason, on: panel)
      })
    prompts = made
    return made
  }

  /// Asks what the code of the panel's own pane wants to know. False when the panel is hidden.
  func ask(_ prompt: Core.PluginPrompt, in pane: PaneKey) -> Bool {
    guard let panel, placement?.pane == pane, presentation?.visible == true else { return false }
    questions(over: panel).ask(prompt, in: pane)
    return true
  }

  func withdrawQuestion(daemonID: String, id: UInt64) {
    prompts?.withdraw(daemonID: daemonID, id: id)
  }

  func connectionLost(to daemonID: String) {
    prompts?.connectionLost(to: daemonID)
  }

  /// Ends what is being asked over the panel, as closing a window does. An action still running
  /// holds the questions it was started with, and hears the same if it asks one later.
  private func endQuestions() {
    prompts?.windowClosed()
    prompts = nil
  }

  private static func tell(_ heading: String, _ reason: String, on panel: NSWindow) {
    Beep.play()
    ConfirmSheet.tell(on: panel, heading: heading, body: reason)
  }

  @objc private func hide() {
    guard let presentation else { return }
    Core.actionUsed("core.toggle_quick_terminal", .menu)
    Core.setQuickTerminal(visible: false, presentation: presentation.revision)
  }
}
