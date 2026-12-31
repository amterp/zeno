import AppKit

/// The questions plugins ask the person at one window, with `ui.pick`, `ui.input` and
/// `ui.confirm` (`docs/contracts.md`, section 5.9).
///
/// A question is the answer to running an action, or to the question before it, so this is what
/// runs a plugin's action for a window. One question is shown at a time and the rest wait, since
/// each holds its handler suspended until it is answered.
///
/// An action something other than the person started, as a canvas's page does, joins the same
/// queue with `follow`, and is told how it ended in place of the person.
///
/// The code of a pane's type asks here too, with `ask`, at the window that shows the pane. Such a
/// question waits until its pane is on screen, and takes the keyboard only from that pane.
///
/// A question ends when it is answered, when Escape dismisses it, when its window closes, when
/// its daemon's connection is lost, or when the daemon withdraws a pane's. It outlasts losing the keyboard, so somebody can go and look up
/// what it asks for. Text typed for a plugin that never got it stays up to be copied or discarded.
@MainActor
final class PluginPrompts {
  private let panel: PickerPanel
  private let confirming: ConfirmPanel
  private weak var window: NSWindow?
  private let willShow: () -> Void
  private let refused: (String) -> Void
  private let copy: (String) -> Void
  private let isOnScreen: (PaneKey) -> Bool
  private let hasKeyboard: (PaneKey) -> Bool
  /// Told how an action ended: `.done` or `.failed`, never a question.
  typealias Ended = @MainActor (Core.PluginActionStep) -> Void

  /// A question, and who hears how its action ends when that is not the person.
  private struct Question {
    let prompt: Core.PluginPrompt
    let ended: Ended?
    /// The pane whose type asks, or nil for a question of an action.
    var pane: PaneKey?
    /// What was typed in answer, once the plugin turned out not to have got it. The action has
    /// ended by then.
    var unsent: Unsent?
  }

  private struct Unsent {
    let text: String
    let reason: String
    var takesKeyboard = true
  }

  private var shown: Question?
  private var queued: [Question] = []
  var waiting: [Core.PluginPrompt] { queued.map(\.prompt) }
  /// The options listed for what is typed, as positions in the pick's own.
  private var listed: [Int] = []
  private var highlighted: Int?
  /// The options ticked in a pick that takes several, as positions in its own. Kept apart from
  /// `listed`, so that narrowing the list unticks nothing.
  private var ticked: Set<Int> = []
  private var windowHasClosed = false

  /// `willShow` is called as a question goes up, `openLink` with a link pressed in one and the
  /// daemon that asked it, `copy` with text the person copies out of a question, and `refused`
  /// with why an action failed. `isOnScreen` and `hasKeyboard` are asked of the pane whose type
  /// has a question.
  init(
    window: NSWindow, panel: PickerPanel = PickerPanel(), confirming: ConfirmPanel = ConfirmPanel(),
    willShow: @escaping () -> Void = {}, openLink: @escaping (URL, String) -> Void = { _, _ in },
    copy: @escaping (String) -> Void = { text in
      NSPasteboard.general.clearContents()
      NSPasteboard.general.setString(text, forType: .string)
    },
    isOnScreen: @escaping (PaneKey) -> Bool = { _ in true },
    hasKeyboard: @escaping (PaneKey) -> Bool = { _ in true },
    refused: @escaping (String) -> Void
  ) {
    self.window = window
    self.panel = panel
    self.confirming = confirming
    self.willShow = willShow
    self.copy = copy
    self.isOnScreen = isOnScreen
    self.hasKeyboard = hasKeyboard
    self.refused = refused
    panel.closesOnLosingTheKeyboard = false
    panel.onQuery = { [weak self] query in self?.list(query) ?? [] }
    panel.startsOn = { [weak self] in self?.highlighted }
    panel.onPick = { [weak self] row in self?.pick(row) }
    panel.onText = { [weak self] text in self?.answer(.given(text)) }
    panel.onDismiss = { [weak self] in self?.answer(.dismissed) }
    confirming.onConfirm = { [weak self] typed in self?.answer(.confirmed(typed: typed)) }
    confirming.onDismiss = { [weak self] in self?.answer(.dismissed) }
    confirming.onLink = { [weak self] url in
      guard let asked = self?.shown?.prompt else { return }
      openLink(url, asked.daemonID)
    }
  }

  func run(
    _ action: String, daemonID: String, pane: String?, tab: String? = nil, selection: String = "",
    argsJSON: String = ""
  ) {
    // Held until the answer comes: a question that arrives after its window has closed still has
    // to be answered, or its handler waits until Zeno quits.
    Core.runPluginAction(
      action, daemonID: daemonID, pane: pane, tab: tab, selection: selection, argsJSON: argsJSON
    ) {
      self.took($0, ended: nil)
    }
  }

  /// Takes on an action already run and draws its questions. A caller that supplies `ended`
  /// receives the result and handles any refusal.
  func follow(_ step: Core.PluginActionStep, ended: Ended? = nil) {
    took(step, ended: ended)
  }

  /// Asks what the code of `pane`'s type wants to know. Nobody ran an action, so nobody is told
  /// when the answer finds the question gone.
  func ask(_ prompt: Core.PluginPrompt, in pane: PaneKey) {
    let question = Question(prompt: prompt, ended: { _ in }, pane: pane)
    if windowHasClosed { return send(.windowClosed, to: question) }
    queued.append(question)
    showNext()
  }

  /// Takes back a question whose code no longer waits for the answer.
  func withdraw(daemonID: String, id: UInt64) {
    let isWithdrawn = { (question: Question) in
      question.pane != nil && question.unsent == nil
        && question.prompt.daemonID == daemonID && question.prompt.id == id
    }
    queued.removeAll(where: isWithdrawn)
    guard let asked = shown, isWithdrawn(asked) else { return }
    let hadKeyboard = panel.holdsKeyboard || confirming.holdsKeyboard
    let typed = panel.typedText
    shown = nil
    close(returningKeyboard: hadKeyboard)
    if case .input = asked.prompt.asks, !typed.isEmpty {
      let reason = "The pane stopped asking before you answered."
      keep(Unsent(text: typed, reason: reason, takesKeyboard: hadKeyboard), of: asked)
    } else {
      showNext()
    }
  }

  /// Shows a question that waited for its pane, when that is on screen now.
  func placesChanged() {
    showNext()
  }

  /// Takes over what waits at another window for panes that this one shows now, since a tab can
  /// move between windows while its question waits.
  func takeOver(from other: PluginPrompts, for panes: Set<PaneKey>) {
    let isMoving = { (question: Question) in question.pane.map(panes.contains) ?? false }
    let moving = other.queued.filter(isMoving)
    guard !moving.isEmpty else { return }
    other.queued.removeAll(where: isMoving)
    queued += moving
    showNext()
  }

  func recolor() {
    panel.recolor()
    confirming.recolor()
  }

  /// Gives an open question the keyboard. False when there is none.
  func takeKeyboard() -> Bool {
    guard shown != nil else { return false }
    panel.takeKeyboard()
    confirming.takeKeyboard()
    return true
  }

  /// Its window is closing, which ends every question it was asked.
  func windowClosed() {
    windowHasClosed = true
    close(returningKeyboard: false)
    let open = [shown].compactMap { $0 } + queued
    shown = nil
    queued = []
    for question in open where question.unsent == nil { send(.windowClosed, to: question) }
  }

  /// The connection to a daemon ended, and the daemon ended its questions with it.
  func connectionLost(to daemonID: String) {
    let isLost = { (question: Question) in
      question.prompt.daemonID == daemonID && question.unsent == nil
    }
    var lost = queued.filter(isLost)
    queued.removeAll(where: isLost)
    if let asked = shown, isLost(asked) {
      lost.append(asked)
      shown = nil
      close(returningKeyboard: panel.holdsKeyboard || confirming.holdsKeyboard)
      showNext()
    }
    for question in lost {
      question.ended?(.failed("the connection to \(daemonID) was lost while the action ran"))
    }
  }

  /// Takes down whichever panel shows the question. The other is closed already.
  private func close(returningKeyboard: Bool) {
    panel.close(returningKeyboard: returningKeyboard)
    confirming.close(returningKeyboard: returningKeyboard)
  }

  private func took(_ step: Core.PluginActionStep, ended: Ended?) {
    switch step {
    case .done:
      ended?(step)
    case .failed(let reason), .undelivered(let reason):
      if let ended {
        ended(.failed(reason))
      } else if !windowHasClosed {
        refused(reason)
      }
    case .asks(let prompt) where windowHasClosed:
      send(.windowClosed, to: Question(prompt: prompt, ended: ended))
    case .asks(let prompt):
      queued.append(Question(prompt: prompt, ended: ended))
      showNext()
    }
  }

  private func showNext() {
    guard shown == nil, let window,
      let next = queued.firstIndex(where: { question in
        question.unsent != nil || question.pane.map(isOnScreen) ?? true
      })
    else { return }
    let question = queued.remove(at: next)
    shown = question
    let prompt = question.prompt
    willShow()
    let heading = PickerPanel.Heading(title: prompt.title, source: prompt.plugin)
    // Somebody typing in another window by now keeps their keyboard.
    let mayTakeKeyboard =
      question.unsent?.takesKeyboard ?? question.pane.map(hasKeyboard) ?? true
    let takingKeyboard = window.isKeyWindow && mayTakeKeyboard
    if let unsent = question.unsent {
      confirming.show(
        Self.keeping(unsent), over: window, heading: heading, dismissLabel: "Discard",
        takingKeyboard: takingKeyboard)
      return
    }
    switch prompt.asks {
    case .pick(let pick):
      ticked = Set(pick.multiple ? pick.options.indices.filter { pick.options[$0].selected } : [])
      panel.show(
        over: window, placeholder: "Type to narrow the list", heading: heading,
        ticking: pick.multiple ? ticking : nil, rowHeight: PickerPanel.compactRowHeight,
        takingKeyboard: takingKeyboard)
    case .input(let placeholder):
      panel.show(
        over: window, placeholder: placeholder, heading: heading, takesText: true,
        takingKeyboard: takingKeyboard)
    case .confirm(let confirm):
      confirming.show(confirm, over: window, heading: heading, takingKeyboard: takingKeyboard)
    }
  }

  /// Offers text the plugin never got, with a button that copies it.
  private static func keeping(_ unsent: Unsent) -> Zeno_PluginConfirm {
    .with {
      $0.body = [
        .with { $0.paragraph.runs = [.with { $0.text = unsent.reason }] },
        .with { $0.code.text = unsent.text },
      ]
      $0.label = "Copy"
      $0.tone = .warning
      $0.returnConfirms = true
    }
  }

  private func list(_ query: String) -> [PickerRow] {
    guard case .pick(let pick)? = shown?.prompt.asks else { return [] }
    (listed, highlighted) = Core.searchPluginPrompt(query: query, pick: pick)
    return listed.map { position in
      let option = pick.options[position]
      return PickerRow(
        title: option.label, aside: option.detail, section: option.section,
        isTicked: pick.multiple ? ticked.contains(position) : nil)
    }
  }

  private var ticking: PickerPanel.Ticking {
    PickerPanel.Ticking(
      count: { [weak self] in self?.ticked.count ?? 0 },
      toggle: { [weak self] row in
        guard let self, listed.indices.contains(row) else { return }
        ticked.formSymmetricDifference([listed[row]])
      },
      accept: { [weak self] in
        guard let self, case .pick(let pick)? = shown?.prompt.asks else { return }
        answer(.picked(ticked.sorted().map { pick.options[$0].id }))
      })
  }

  private func pick(_ row: Int) {
    guard case .pick(let pick)? = shown?.prompt.asks, listed.indices.contains(row) else { return }
    answer(.given(pick.options[listed[row]].id))
  }

  private func answer(_ answer: Core.PluginAnswer) {
    guard let question = shown else { return }
    shown = nil
    if let unsent = question.unsent {
      if case .confirmed = answer { copy(unsent.text) }
    } else {
      send(answer, to: question)
    }
    showNext()
  }

  private func send(_ answer: Core.PluginAnswer, to question: Question) {
    Core.answerPluginPrompt(question.prompt, answer) { step in
      if case .undelivered(let reason) = step, case .given(let text) = answer,
        case .input = question.prompt.asks, !text.isEmpty, !self.windowHasClosed
      {
        self.keep(Unsent(text: text, reason: reason), of: question)
      } else {
        self.took(step, ended: question.ended)
      }
    }
  }

  private func keep(_ unsent: Unsent, of question: Question) {
    question.ended?(.failed(unsent.reason))
    queued.insert(Question(prompt: question.prompt, ended: nil, unsent: unsent), at: 0)
    showNext()
  }
}
