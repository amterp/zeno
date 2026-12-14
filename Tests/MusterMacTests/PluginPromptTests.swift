import AppKit
import Testing

@testable import MusterMac

// What a window does with a plugin's question: what it lists, what each key answers, and what
// happens to a question whose window closes. The panel is never put on screen here, so no text
// field takes the keyboard (kan a_2YAdjxmgM); SurfaceGUITests has the panel over a real window.

@Suite("a plugin's question", .ownsTheSeam)
@MainActor
struct PluginPromptTests {
  @Test("a pick lists its options, narrows them as somebody types, and answers with the one picked")
  func aPickIsNarrowedAndAnswered() async {
    let asking = Asking(["fixture.color": [.pick(1, "Which color?", ["red", "green"])]])
    asking.run("fixture.color")
    await until("the question") { asking.panel.isShown }
    #expect(asking.panel.headingTitle.stringValue == "Which color?")
    #expect(asking.panel.headingSource.stringValue == "fixture")
    #expect(asking.panel.rows.map(\.title) == ["red", "green"])

    asking.type("gre")
    #expect(asking.panel.rows.map(\.title) == ["green"])
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.given(1, "green")])
    #expect(!asking.panel.isShown)
  }

  @Test("Return on a pick that nothing matches picks nothing")
  func nothingMatches() async {
    let asking = Asking(["fixture.color": [.pick(1, "Which color?", ["red", "green"])]])
    asking.run("fixture.color")
    await until("the question") { asking.panel.isShown }
    asking.type("zebra")
    #expect(asking.panel.rows.isEmpty)
    asking.press(#selector(NSResponder.insertNewline(_:)))
    #expect(asking.panel.isShown)
    #expect(asking.answers.isEmpty)
  }

  @Test(
    "an input answers with the line typed, and an empty one counts",
    arguments: [("40", "40"), ("", ""), ("pasted\nover lines\n", "pasted over lines")])
  func anInputIsAnswered(typed: String, line: String) async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit in dollars", "20")]])
    asking.run("fixture.limit")
    await until("the question") { asking.panel.isShown }
    #expect(asking.panel.field.placeholderString == "20")
    #expect(asking.panel.rows.isEmpty)
    asking.type(typed)
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.given(1, line)])
  }

  @Test("Escape dismisses a pick and an input", arguments: [true, false])
  func escapeDismisses(pick: Bool) async {
    let asking = Asking([
      "fixture.ask": [pick ? .pick(1, "Which?", ["red"]) : .input(1, "Name it", "")]
    ])
    asking.run("fixture.ask")
    await until("the question") { asking.panel.isShown }
    asking.type("red")
    asking.press(#selector(NSResponder.cancelOperation(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.dismissed(1)])
    #expect(!asking.panel.isShown)
  }

  @Test("a question takes the keyboard from its window, and Escape gives it back")
  func theKeyboardIsTakenAndGivenBack() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit in dollars", "20")]])
    asking.window.holdsKeyboard = true
    asking.run("fixture.limit")
    await until("the question") { asking.panel.isShown }
    #expect(asking.keyboardMoves == [.toQuestion])
    asking.press(#selector(NSResponder.cancelOperation(_:)))
    #expect(asking.keyboardMoves == [.toQuestion, .toWindow])
  }

  @Test("a question leaves the keyboard in another window until somebody goes to it")
  func theKeyboardIsLeftInAnotherWindow() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit in dollars", "20")]])
    #expect(!asking.prompts.takeKeyboard(), "there is no question to take it")
    asking.run("fixture.limit")
    await until("the question") { asking.panel.isShown }
    #expect(asking.keyboardMoves.isEmpty)
    #expect(asking.prompts.takeKeyboard())
    #expect(asking.keyboardMoves == [.toQuestion])
  }

  @Test("a question outlasts losing the keyboard, where the omni bar's panel closes")
  func losingTheKeyboard() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit in dollars", "20")]])
    asking.run("fixture.limit")
    await until("the question") { asking.panel.isShown }
    let resigned = Notification(name: NSWindow.didResignKeyNotification)
    asking.panel.windowDidResignKey(resigned)
    #expect(asking.panel.isShown)
    #expect(asking.answers.isEmpty)

    let bar = offscreenPanel()
    var dismissed = 0
    bar.onDismiss = { dismissed += 1 }
    bar.show(over: asking.window, placeholder: "")
    bar.windowDidResignKey(resigned)
    bar.windowDidResignKey(resigned)
    #expect(!bar.isShown)
    #expect(dismissed == 1)
  }

  @Test("an answer that brings another question shows it")
  func oneQuestionLeadsToAnother() async {
    let asking = Asking([
      "fixture.both": [.pick(1, "Which color?", ["red"]), .input(2, "Name it", "")]
    ])
    asking.run("fixture.both")
    await until("the first question") { asking.title == "Which color?" }
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the second question") { asking.title == "Name it" }
    asking.type("otter")
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("both answers") { asking.answers.count == 2 }
    #expect(asking.answers == [.given(1, "red"), .given(2, "otter")])
    #expect(asking.refusals.isEmpty)
  }

  @Test("a question asked while another is open waits for it")
  func questionsTakeTurns() async {
    let asking = Asking([
      "fixture.one": [.input(1, "One", "")], "fixture.two": [.input(2, "Two", "")],
    ])
    asking.run("fixture.one")
    await until("the first question") { asking.title == "One" }
    asking.run("fixture.two")
    await until("the second question to wait") { asking.prompts.waiting.count == 1 }
    #expect(asking.title == "One")
    asking.press(#selector(NSResponder.cancelOperation(_:)))
    #expect(asking.title == "Two")
  }

  @Test("a window that closes ends the question it shows, the ones waiting and one on its way")
  func theWindowCloses() async {
    let asking = Asking(
      [
        "fixture.one": [.input(1, "One", ""), .input(4, "Never shown", "")],
        "fixture.two": [.input(2, "Two", "")], "fixture.late": [.input(3, "Late", "")],
      ], holding: "fixture.late")
    asking.run("fixture.one")
    await until("the first question") { asking.title == "One" }
    asking.run("fixture.two")
    await until("the second question to wait") { asking.prompts.waiting.count == 1 }
    asking.run("fixture.late")

    asking.prompts.windowClosed()
    #expect(!asking.panel.isShown)
    asking.release()
    await until("every question to end") { asking.answers.count == 4 }
    #expect(Set(asking.answers) == [.closed(1), .closed(2), .closed(3), .closed(4)])
    #expect(!asking.panel.isShown)
    #expect(asking.refusals.isEmpty)
  }

  @Test("losing a daemon's connection takes down its questions and no other daemon's")
  func theConnectionIsLost() async {
    let asking = Asking([
      "fixture.one": [.input(1, "One", "")], "fixture.two": [.input(2, "Two", "")],
      "fixture.far": [.input(3, "Far", "", daemon: "devenv")],
    ])
    asking.run("fixture.one")
    await until("the first question") { asking.title == "One" }
    for action in ["fixture.two", "fixture.far"] { asking.run(action) }
    await until("the other questions to wait") { asking.prompts.waiting.count == 2 }

    asking.prompts.connectionLost(to: "local")
    #expect(asking.title == "Far")
    asking.press(#selector(NSResponder.cancelOperation(_:)))
    await until("the answer") { !asking.answers.isEmpty }
    #expect(asking.answers == [.dismissed(3)], "the daemon has already ended the others")
    #expect(!asking.panel.isShown)
  }

  @Test("an action that fails after an answer says why")
  func aFailureIsTold() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit", ""), .failure("no such pane")]])
    asking.run("fixture.limit")
    await until("the question") { asking.panel.isShown }
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the refusal") { !asking.refusals.isEmpty }
    #expect(asking.refusals == ["no such pane"])
  }

  // An action something other than the person ran, as a canvas's page does: the person is still
  // the one asked, and whoever ran it is the one told how it ended.

  @Test(
    "an action followed for somebody else asks the person, and tells them how it ended",
    arguments: [true, false])
  func aFollowedActionIsAskedAndTold(answered: Bool) async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit", "")]])
    let ended = asking.follow(.input(1, "Limit", ""))
    await until("the question") { asking.title == "Limit" }
    #expect(ended.all.isEmpty)
    asking.type("40")
    asking.press(
      answered
        ? #selector(NSResponder.insertNewline(_:)) : #selector(NSResponder.cancelOperation(_:)))
    await until("the action to end") { !ended.all.isEmpty }
    #expect(asking.answers == [answered ? .given(1, "40") : .dismissed(1)])
    // A dismissed question does not end its action: the handler runs on without an answer.
    #expect(ended.all == [.done(text: "", json: nil)])
    #expect(asking.refusals.isEmpty)
  }

  @Test("a followed action that fails tells whoever ran it, and not the person")
  func aFollowedFailureIsNotShown() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit", ""), .failure("no such pane")]])
    let refused = Endings()
    asking.prompts.follow(.failed("fixture.limit takes a pane")) { refused.all.append($0) }
    #expect(refused.all == [.failed("fixture.limit takes a pane")])
    #expect(!asking.panel.isShown)

    let ended = asking.follow(.input(1, "Limit", ""))
    await until("the question") { asking.panel.isShown }
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the action to end") { !ended.all.isEmpty }
    #expect(ended.all == [.failed("no such pane")])
    #expect(asking.refusals.isEmpty)
  }

  @Test("losing the connection tells whoever ran a followed action that it was lost")
  func aFollowedActionLosesItsConnection() async {
    let asking = Asking([:])
    let shown = asking.follow(.input(1, "One", ""))
    let waiting = asking.follow(.input(2, "Two", ""))
    let far = asking.follow(.input(3, "Far", "", daemon: "devenv"))
    #expect(asking.prompts.waiting.count == 2)

    asking.prompts.connectionLost(to: "local")
    let lost = Core.PluginActionStep.failed(
      "the connection to local was lost while the action ran")
    #expect(shown.all == [lost])
    #expect(waiting.all == [lost])
    #expect(far.all.isEmpty)
    #expect(asking.title == "Far")
    #expect(asking.answers.isEmpty, "the daemon has already ended them")
  }

  @Test("a followed action's question is ended by its window closing")
  func aFollowedActionsWindowCloses() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit", ""), .failure("the window closed")]])
    let ended = asking.follow(.input(1, "Limit", ""))
    asking.prompts.windowClosed()
    await until("the action to end") { !ended.all.isEmpty }
    #expect(asking.answers == [.closed(1)])
    #expect(ended.all == [.failed("the window closed")])
    #expect(asking.refusals.isEmpty)
  }
}

/// How each action followed for somebody else ended.
@MainActor
private final class Endings {
  var all: [Core.PluginActionStep] = []
}

/// A panel that is never put on screen.
@MainActor
private func offscreenPanel() -> PickerPanel {
  let panel = PickerPanel()
  panel.present = { _, _ in }
  panel.giveKeyboard = { _, _ in }
  panel.retire = { _, _, _ in }
  return panel
}

/// What a handler does next: asks, or fails. One with no step left has finished.
private enum HandlerStep: Sendable {
  case pick(UInt64, String, [String])
  case input(UInt64, String, String, daemon: String = "local")
  case failure(String)

  var payload: Muster_Response.OneOf_Payload {
    var prompt = Muster_PluginPrompt()
    prompt.daemonID = "local"
    prompt.plugin = "fixture"
    switch self {
    case .pick(let id, let title, let options):
      prompt.id = id
      prompt.title = title
      prompt.pick.options = options
    case .input(let id, let title, let placeholder, let daemon):
      prompt.daemonID = daemon
      prompt.id = id
      prompt.title = title
      prompt.input.placeholder = placeholder
    case .failure(let reason):
      var failure = Muster_Failure()
      failure.reason = reason
      return .failure(failure)
    }
    return .pluginPrompt(prompt)
  }

  var id: UInt64? {
    switch self {
    case .pick(let id, _, _), .input(let id, _, _, _): id
    case .failure: nil
    }
  }
}

private enum Answer: Hashable {
  case given(UInt64, String)
  case dismissed(UInt64)
  case closed(UInt64)
}

private enum KeyboardMove: Equatable {
  case toQuestion
  case toWindow
}

/// A window that is key when the test says so: macOS makes none of a test process's windows key.
private final class StagedWindow: NSWindow {
  var holdsKeyboard = false
  override var isKeyWindow: Bool { holdsKeyboard }
}

/// One window's questions, asked by actions that take the steps given.
@MainActor
private final class Asking {
  let window = StagedWindow(
    contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.titled],
    backing: .buffered, defer: true)
  let panel = offscreenPanel()
  let prompts: PluginPrompts
  private let told = Told()
  private let core: RecordingDispatcher
  private let gate = DispatchSemaphore(value: 0)

  @MainActor
  private final class Told {
    var refusals: [String] = []
    var keyboardMoves: [KeyboardMove] = []
  }

  init(_ actions: [String: [HandlerStep]], holding held: String? = nil) {
    let gate = self.gate
    core = RecordingDispatcher { request in
      switch request.payload {
      case .runAction(let run):
        if run.action == held { gate.wait() }
        return actions[run.action]?.first?.payload
      case .answerPluginPrompt(let answered):
        for steps in actions.values {
          guard let at = steps.firstIndex(where: { $0.id == answered.id }) else { continue }
          return steps.dropFirst(at + 1).first?.payload
        }
        return nil
      case .searchPluginPrompt(let search):
        var matches = Muster_PluginPromptMatches()
        matches.options = search.options.indices
          .filter { search.query.isEmpty || search.options[$0].contains(search.query) }
          .map(UInt32.init)
        return .pluginPromptMatches(matches)
      default:
        return nil
      }
    }
    _ = seam(core)
    let told = self.told
    prompts = PluginPrompts(window: window, panel: panel) { told.refusals.append($0) }
    panel.giveKeyboard = { _, _ in told.keyboardMoves.append(.toQuestion) }
    panel.retire = { _, _, returning in if returning { told.keyboardMoves.append(.toWindow) } }
  }

  var refusals: [String] { told.refusals }
  var keyboardMoves: [KeyboardMove] { told.keyboardMoves }
  var title: String? { panel.isShown ? panel.headingTitle.stringValue : nil }

  var answers: [Answer] {
    core.requests.compactMap { request in
      guard case .answerPluginPrompt(let answered) = request.payload else { return nil }
      if answered.windowClosed { return .closed(answered.id) }
      return answered.hasAnswer ? .given(answered.id, answered.answer) : .dismissed(answered.id)
    }
  }

  func run(_ action: String) {
    prompts.run(action, daemonID: "local", pane: nil)
  }

  /// Follows an action whose first answer was `step`, as something that ran it elsewhere does.
  func follow(_ step: HandlerStep) -> Endings {
    let ended = Endings()
    prompts.follow(Core.PluginActionStep(step.payload)) { ended.all.append($0) }
    return ended
  }

  func release() {
    gate.signal()
  }

  func type(_ text: String) {
    panel.field.stringValue = text
    panel.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification))
  }

  func press(_ command: Selector) {
    _ = panel.control(panel.field, textView: NSTextView(), doCommandBy: command)
  }
}
