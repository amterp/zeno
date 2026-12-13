import AppKit

/// The questions plugins ask the person at one window, with `ui.pick` and `ui.input`
/// (`docs/contracts.md`, section 5.9).
///
/// A question is the answer to running an action, or to the question before it, so this is what
/// runs a plugin's action for a window. One question is shown at a time and the rest wait, since
/// each holds its handler suspended until it is answered.
///
/// A question ends when it is answered, when Escape dismisses it, when its window closes, or when
/// its daemon's connection is lost. It outlasts losing the keyboard, so somebody can go and look up
/// what it asks for.
@MainActor
final class PluginPrompts {
  private let panel: PickerPanel
  private weak var window: NSWindow?
  private let willShow: () -> Void
  private let refused: (String) -> Void
  private var shown: Core.PluginPrompt?
  private(set) var waiting: [Core.PluginPrompt] = []
  /// The options listed for what is typed, as positions in the pick's own.
  private var listed: [Int] = []
  private var windowHasClosed = false

  /// `willShow` is called as a question goes up, and `refused` with why an action failed.
  init(
    window: NSWindow, panel: PickerPanel = PickerPanel(), willShow: @escaping () -> Void = {},
    refused: @escaping (String) -> Void
  ) {
    self.window = window
    self.panel = panel
    self.willShow = willShow
    self.refused = refused
    panel.closesOnLosingTheKeyboard = false
    panel.onQuery = { [weak self] query in self?.list(query) ?? [] }
    panel.onPick = { [weak self] row in self?.pick(row) }
    panel.onText = { [weak self] text in self?.answer(.given(text)) }
    panel.onDismiss = { [weak self] in self?.answer(.dismissed) }
  }

  func run(_ action: String, daemonID: String, pane: String?, tab: String? = nil) {
    // Held until the answer comes: a question that arrives after its window has closed still has
    // to be answered, or its handler waits until Muster quits.
    Core.runPluginAction(action, daemonID: daemonID, pane: pane, tab: tab) { self.took($0) }
  }

  /// Gives an open question the keyboard. False when there is none.
  func takeKeyboard() -> Bool {
    guard shown != nil else { return false }
    panel.takeKeyboard()
    return true
  }

  /// Its window is closing, which ends every question it was asked.
  func windowClosed() {
    windowHasClosed = true
    panel.close(returningKeyboard: false)
    let open = [shown].compactMap { $0 } + waiting
    shown = nil
    waiting = []
    for prompt in open { send(.windowClosed, to: prompt) }
  }

  /// The connection to a daemon ended, and the daemon ended its questions with it.
  func connectionLost(to daemonID: String) {
    waiting.removeAll { $0.daemonID == daemonID }
    guard shown?.daemonID == daemonID else { return }
    shown = nil
    panel.close(returningKeyboard: panel.holdsKeyboard)
    showNext()
  }

  private func took(_ step: Core.PluginActionStep) {
    switch step {
    case .done:
      break
    case .failed(let reason):
      if !windowHasClosed { refused(reason) }
    case .asks(let prompt) where windowHasClosed:
      send(.windowClosed, to: prompt)
    case .asks(let prompt):
      waiting.append(prompt)
      showNext()
    }
  }

  private func showNext() {
    guard shown == nil, !waiting.isEmpty, let window else { return }
    let prompt = waiting.removeFirst()
    shown = prompt
    willShow()
    let heading = PickerPanel.Heading(title: prompt.title, source: prompt.plugin)
    // Somebody typing in another window by now keeps their keyboard.
    let takingKeyboard = window.isKeyWindow
    switch prompt.asks {
    case .pick:
      panel.show(
        over: window, placeholder: "Type to narrow the list", heading: heading,
        takingKeyboard: takingKeyboard)
    case .input(let placeholder):
      panel.show(
        over: window, placeholder: placeholder, heading: heading, takesText: true,
        takingKeyboard: takingKeyboard)
    }
  }

  private func list(_ query: String) -> [PickerRow] {
    guard case .pick(let options)? = shown?.asks else { return [] }
    listed = Core.searchPluginPrompt(query: query, options: options)
      .filter(options.indices.contains)
    return listed.map { PickerRow(title: options[$0]) }
  }

  private func pick(_ row: Int) {
    guard case .pick(let options)? = shown?.asks, listed.indices.contains(row) else { return }
    answer(.given(options[listed[row]]))
  }

  private func answer(_ answer: Core.PluginAnswer) {
    guard let prompt = shown else { return }
    shown = nil
    send(answer, to: prompt)
    showNext()
  }

  private func send(_ answer: Core.PluginAnswer, to prompt: Core.PluginPrompt) {
    Core.answerPluginPrompt(prompt, answer) { self.took($0) }
  }
}
