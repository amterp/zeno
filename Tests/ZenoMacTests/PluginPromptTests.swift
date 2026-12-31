import AppKit
import Testing

@testable import ZenoMac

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

  @Test("the name of the plugin asking is shown whole")
  func thePluginsNameFits() async throws {
    let asking = Asking(["fixture.restart": [.pick(1, "Restart?", ["now"])]])
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    let source = asking.panel.headingSource
    #expect(source.stringValue == "fixture")
    // AppKit gives an expansion frame to a label whose text is cut short.
    let expansion = try #require(source.cell).expansionFrame(withFrame: source.bounds, in: source)
    #expect(expansion == .zero)
  }

  // A pick of several. Its ticks are the window's until Return, so what a filter hides stays ticked.

  @Test("a pick of several lists its sections and details, with the plugin's own choices ticked")
  func aPickOfSeveralIsListed() async {
    let asking = Asking(["fixture.restart": [.services(1)]])
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    #expect(
      asking.panel.lines == [
        .heading("Suggested"), .row(0), .row(1), .heading("All services"), .row(2),
      ])
    #expect(asking.panel.rows.map(\.title) == ["Checkout", "Pricing", "Accounts"])
    #expect(asking.panel.rows.map(\.aside) == ["changed in the last commit", "", ""])
    #expect(asking.panel.rows.map(\.isTicked) == [true, true, false])
    #expect(asking.panel.selection.index == 0)
  }

  @Test("Tab ticks the highlighted row, a filter keeps every tick, and Return answers with them")
  func ticksOutlastAFilter() async {
    let asking = Asking(["fixture.restart": [.services(1)]])
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    asking.press(#selector(NSResponder.moveDown(_:)))
    asking.press(#selector(NSResponder.insertTab(_:)))
    #expect(asking.panel.rows.map(\.isTicked) == [true, false, false])
    #expect(asking.panel.selection.index == 1, "the highlight stays where it was")

    asking.type("Acc")
    #expect(asking.panel.lines == [.heading("All services"), .row(0)])
    asking.press(#selector(NSResponder.insertTab(_:)))
    asking.type("")
    #expect(asking.panel.rows.map(\.isTicked) == [true, false, true])

    asking.type("zebra")
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.picked(1, ["checkout-api", "accounts"])])
    #expect(!asking.panel.isShown)
  }

  @Test("a click ticks a row and leaves the list open, and one on a heading does nothing")
  func aClickTicks() async {
    let asking = Asking(["fixture.restart": [.services(1)]])
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    asking.panel.click(line: 3)
    #expect(asking.panel.rows.map(\.isTicked) == [true, true, false])
    asking.panel.click(line: 4)
    #expect(asking.panel.rows.map(\.isTicked) == [true, true, true])
    #expect(asking.panel.selection.index == 2)
    #expect(asking.panel.isShown)
  }

  @Test(
    "accepting with nothing ticked answers with none, which is not dismissing",
    arguments: [true, false])
  func nothingTicked(accepted: Bool) async {
    let asking = Asking(["fixture.restart": [.services(1)]])
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    asking.panel.click(line: 1)
    asking.panel.click(line: 2)
    asking.press(
      accepted
        ? #selector(NSResponder.insertNewline(_:)) : #selector(NSResponder.cancelOperation(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [accepted ? .picked(1, []) : .dismissed(1)])
  }

  @Test("one question's ticks are not the next one's")
  func ticksStartAnew() async {
    let asking = Asking(["fixture.restart": [.services(1), .services(2)]])
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    asking.panel.click(line: 4)
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the second question") { asking.panel.isShown && asking.answers.count == 1 }
    #expect(asking.panel.rows.map(\.isTicked) == [true, true, false])
  }

  @Test("a pick of one answers with the id, shows no checkbox, and starts where the core says")
  func aPickOfOneAnswersWithItsID() async {
    let asking = Asking(["fixture.restart": [.services(1, multiple: false)]], highlighting: 2)
    asking.run("fixture.restart")
    await until("the question") { asking.panel.isShown }
    #expect(asking.panel.rows.map(\.isTicked) == [nil, nil, nil])
    #expect(asking.panel.selection.index == 2)
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.given(1, "accounts")])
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

  @Test(
    "text the plugin never got stays up, to be copied or discarded", arguments: [true, false])
  func undeliveredTextIsKept(copying: Bool) async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit", ""), .undelivered("It stopped.")]])
    asking.run("fixture.limit")
    await until("the question") { asking.panel.isShown }
    asking.type("20 dollars")
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the text to be kept") { asking.confirming.isShown }
    let kept = asking.confirming.question
    #expect(kept.heading == .init(title: "Limit", source: "fixture"))
    #expect(kept.asked.body.first?.paragraph.runs.map(\.text) == ["It stopped."])
    #expect(kept.asked.body.last?.code.text == "20 dollars")

    asking.prompts.connectionLost(to: "local")
    #expect(asking.confirming.isShown, "the text went with the connection")
    if copying { asking.confirming.confirm() } else { asking.confirming.dismiss() }
    #expect(!asking.confirming.isShown)
    #expect(asking.copied == (copying ? ["20 dollars"] : []))
    #expect(asking.answers == [.given(1, "20 dollars")], "the kept text was sent as an answer")
    #expect(asking.refusals.isEmpty)
  }

  @Test("a pick the plugin never got is only told, since nothing was typed")
  func anUndeliveredPick() async {
    let asking = Asking([
      "fixture.color": [.pick(1, "Which color?", ["red"]), .undelivered("It stopped.")]
    ])
    asking.run("fixture.color")
    await until("the question") { asking.panel.isShown }
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the refusal") { !asking.refusals.isEmpty }
    #expect(asking.refusals == ["It stopped."])
    #expect(!asking.confirming.isShown)
  }

  @Test("whoever ran a followed action hears that its question's answer was not delivered")
  func anUndeliveredAnswerOfAFollowedAction() async {
    let asking = Asking(["fixture.limit": [.input(1, "Limit", ""), .undelivered("It stopped.")]])
    let ended = asking.follow(.input(1, "Limit", ""))
    asking.type("20")
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the text to be kept") { asking.confirming.isShown }
    #expect(ended.all == [.failed("It stopped.")])
  }

  @Test("a confirm answers yes to Return, and shows who asks what")
  func aConfirmIsConfirmed() async {
    let asking = Asking(["fixture.restart": [.confirm(1, "Restart 3?", .ordinary)]])
    asking.window.holdsKeyboard = true
    asking.run("fixture.restart")
    await until("the question") { asking.confirming.isShown }
    #expect(!asking.panel.isShown)
    #expect(asking.confirming.question.heading == .init(title: "Restart 3?", source: "fixture"))
    #expect(asking.confirming.takes(key("\r")))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.confirmed(1, "")])
    #expect(!asking.confirming.isShown)
    #expect(asking.keyboardMoves == [.toQuestion, .toWindow])
  }

  @Test("Escape dismisses a confirm, and other keys leave it up")
  func aConfirmIsDismissed() async {
    let asking = Asking(["fixture.restart": [.confirm(1, "Restart 3?", .ordinary)]])
    asking.run("fixture.restart")
    await until("the question") { asking.confirming.isShown }
    #expect(!asking.confirming.takes(key("y")))
    #expect(asking.confirming.takes(key("\r", isARepeat: true)), "held since before it opened")
    #expect(asking.confirming.isShown)
    #expect(asking.confirming.takes(key("\u{1b}")))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.dismissed(1)])
  }

  @Test("an error's confirm takes Command-Return, and Return alone does nothing")
  func anErrorsConfirm() async {
    let asking = Asking(["fixture.drop": [.confirm(1, "Drop it?", .guarded)]])
    asking.run("fixture.drop")
    await until("the question") { asking.confirming.isShown }
    #expect(asking.confirming.takes(key("\r")))
    #expect(asking.confirming.isShown)
    #expect(asking.confirming.takes(key("\r", .command)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.confirmed(1, "")])
  }

  @Test("a confirm that has a word typed is off until the word matches exactly")
  func aTypedConfirm() async {
    let asking = Asking(["fixture.drop": [.confirm(1, "Drop it?", .typed("production"))]])
    asking.run("fixture.drop")
    await until("the question") { asking.confirming.isShown }
    for typed in ["", "produc", "Production", "production "] {
      asking.typeToConfirm(typed)
      #expect(!asking.confirming.question.canConfirm, "\(typed)")
      #expect(asking.confirming.takes(key("\r")))
      asking.confirming.confirm()
      #expect(asking.confirming.isShown, "\(typed)")
    }
    asking.typeToConfirm("production")
    #expect(asking.confirming.takes(key("\r")))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.answers == [.confirmed(1, "production")])
  }

  @Test(
    "an accented word confirms however its accents are spelled, in the plugin's own spelling",
    arguments: [("cafe\u{301}", "caf\u{e9}"), ("caf\u{e9}", "cafe\u{301}")])
  func anAccentedWord(word: String, typed: String) async throws {
    let asking = Asking(["fixture.drop": [.confirm(1, "Drop it?", .typed(word))]])
    asking.run("fixture.drop")
    await until("the question") { asking.confirming.isShown }
    asking.typeToConfirm(typed)
    #expect(asking.confirming.takes(key("\r")))
    await until("the answer") { asking.answers.count == 1 }
    let sent = try #require(asking.answers.first)
    guard case .confirmed(_, let answer) = sent else {
      Issue.record("expected a yes, got \(sent)")
      return
    }
    #expect(Array(answer.utf8) == Array(word.utf8))
  }

  @Test("a confirm takes its turn with the other questions, and ends with its window")
  func aConfirmTakesItsTurn() async {
    let asking = Asking([
      "fixture.restart": [
        .confirm(1, "Restart?", .ordinary), .input(2, "Why?", ""),
        .confirm(3, "Sure?", .typed("yes")),
      ]
    ])
    asking.run("fixture.restart")
    await until("the first question") { asking.confirming.isShown }
    asking.confirming.confirm()
    await until("the second question") { asking.title == "Why?" }
    #expect(!asking.confirming.isShown)
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the third question") { asking.confirming.isShown }
    #expect(asking.confirming.question.typed.isEmpty)
    asking.prompts.windowClosed()
    #expect(!asking.confirming.isShown)
    await until("the answers") { asking.answers.count == 3 }
    #expect(asking.answers == [.confirmed(1, ""), .given(2, ""), .closed(3)])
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

// What the code of a pane's type asks. The pane is `files`, and `other` is one beside it.

private let files = PaneKey(daemon: "local", pane: "files")
private let other = PaneKey(daemon: "local", pane: "other")

@Suite("a question of a pane's type", .ownsTheSeam)
@MainActor
struct PaneQuestionTests {
  @Test(
    "it takes the keyboard only from its own pane",
    arguments: [(files, [KeyboardMove.toQuestion]), (other, []), (nil, [])])
  func keyboard(at held: PaneKey?, moves: [KeyboardMove]) throws {
    let asking = Asking([:])
    asking.window.holdsKeyboard = true
    asking.show([files, other], keyboard: held)
    try asking.ask(.input(1, "New name", ""), in: files)
    #expect(asking.title == "New name")
    #expect(asking.keyboardMoves == moves)
  }

  @Test("it leaves the keyboard in another window")
  func anotherWindowIsKey() throws {
    let asking = Asking([:])
    asking.show([files], keyboard: files)
    try asking.ask(.input(1, "New name", ""), in: files)
    #expect(asking.title == "New name")
    #expect(asking.keyboardMoves.isEmpty)
  }

  @Test("it waits for its tab to come forward, and holds up no other pane's question")
  func waitsForItsTab() async throws {
    let asking = Asking([:])
    asking.show([other])
    try asking.ask(.input(1, "Hidden", ""), in: files)
    #expect(asking.title == nil)
    try asking.ask(.input(2, "Shown", ""), in: other)
    #expect(asking.title == "Shown")
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the answer") { asking.answers.count == 1 }
    #expect(asking.title == nil)

    asking.show([files])
    #expect(asking.title == "Hidden")
    asking.show([other])
    #expect(asking.title == "Hidden", "one that is up stays up when the tab changes")
  }

  @Test("two of one pane are shown one after the other")
  func oneAtATime() async throws {
    let asking = Asking([:])
    asking.show([files])
    try asking.ask(.input(1, "First", ""), in: files)
    try asking.ask(.input(2, "Second", ""), in: files)
    #expect(asking.title == "First")
    asking.press(#selector(NSResponder.cancelOperation(_:)))
    #expect(asking.title == "Second")
    asking.press(#selector(NSResponder.insertNewline(_:)))
    await until("the answers") { asking.answers.count == 2 }
    #expect(asking.answers == [.dismissed(1), .given(2, "")])
  }

  @Test("a withdrawn one goes, shown or waiting, and answers nothing")
  func withdrawn() throws {
    let asking = Asking([:])
    asking.show([files])
    try asking.ask(.input(1, "First", ""), in: files)
    try asking.ask(.input(2, "Second", ""), in: files)
    try asking.ask(.input(3, "Third", ""), in: files)
    asking.prompts.withdraw(daemonID: "devenv", id: 1)
    #expect(asking.title == "First", "another daemon's question of the same number")
    asking.prompts.withdraw(daemonID: "local", id: 2)
    asking.prompts.withdraw(daemonID: "local", id: 1)
    #expect(asking.title == "Third")
    asking.prompts.withdraw(daemonID: "local", id: 3)
    #expect(asking.title == nil)
    #expect(asking.answers.isEmpty)
  }

  @Test("a withdrawal never takes a plugin action's question")
  func actionsAreNotWithdrawn() {
    let asking = Asking([:])
    _ = asking.follow(.input(1, "Limit", ""))
    asking.prompts.withdraw(daemonID: "local", id: 1)
    #expect(asking.title == "Limit")
  }

  @Test("text typed for one that is withdrawn is kept to copy")
  func typedTextIsKept() throws {
    let asking = Asking([:])
    asking.show([files])
    try asking.ask(.input(1, "Commit message", ""), in: files)
    asking.type("fix: a long message")
    asking.prompts.withdraw(daemonID: "local", id: 1)
    #expect(asking.title == nil)
    #expect(asking.confirming.isShown)
    asking.confirming.confirm()
    #expect(asking.copied == ["fix: a long message"])
    #expect(asking.answers.isEmpty)
  }

  @Test("an answer that finds the question gone alerts nobody")
  func aLateAnswer() async throws {
    let asking = Asking([
      "": [.confirm(1, "Delete?", .ordinary), .undelivered("no question 1 is open")]
    ])
    asking.show([files])
    try asking.ask(.confirm(1, "Delete?", .ordinary), in: files)
    asking.confirming.confirm()
    await until("the answer") { asking.answers.count == 1 }
    try asking.ask(.input(2, "Next", ""), in: files)
    #expect(asking.title == "Next")
    #expect(asking.refusals.isEmpty)
  }

  @Test("one that waits follows its tab to another window, and one that is up stays")
  func followsItsTab() throws {
    let from = Asking([:])
    let to = Asking([:])
    from.show([other])
    try from.ask(.input(1, "Up", ""), in: other)
    try from.ask(.input(2, "Waiting", ""), in: files)
    to.show([files, other])
    to.prompts.takeOver(from: from.prompts, for: [files, other])
    #expect(from.title == "Up")
    #expect(from.prompts.waiting.isEmpty)
    #expect(to.title == "Waiting")
  }

  @Test("one that waits goes with its tab to a window that keeps the tab in the back", .ownsTheSeam)
  func followsItsTabBehind() throws {
    _ = NSApplication.shared
    let recording = seam(RecordingDispatcher())
    defer { withExtendedLifetime(recording) {} }
    let renderer = try sharedRenderer(installAsCurrent: false)
    let windows = ["window-from", "window-to"].map { name in
      let zeno = ZenoWindow(renderer: renderer, executable: "/unused")
      zeno.opened(as: name)
      return zeno
    }
    defer {
      for zeno in windows {
        Windows.remove(zeno)
        zeno.windowWillClose(Notification(name: NSWindow.willCloseNotification))
        zeno.window.delegate = nil
        zeno.window.close()
      }
    }
    let prompt = try #require(
      Core.PluginPrompt(
        .with {
          $0.daemonID = files.daemon
          $0.id = 1
          $0.title = "Waiting"
          $0.input = .init()
        }))
    windows[0].ask(prompt, in: files)
    #expect(windows[0].pluginPrompts.waiting.count == 1)
    let pane = Roster.Pane(key: files, label: "files", onScreen: false)
    let tab = Roster.Tab(id: "t1", place: 1, label: "work", onScreen: false, panes: [pane])
    windows[1].apply(Roster(tabs: [tab], machines: [], numbering: .panes))
    #expect(windows[0].pluginPrompts.waiting.isEmpty)
    #expect(windows[1].pluginPrompts.waiting.map(\.title) == ["Waiting"])
  }

  @Test("its window closing ends it, whether it was shown, waiting or still on its way")
  func windowCloses() async throws {
    let asking = Asking([:])
    asking.show([files])
    try asking.ask(.input(1, "Up", ""), in: files)
    try asking.ask(.input(2, "Waiting", ""), in: other)
    asking.prompts.windowClosed()
    try asking.ask(.input(3, "Late", ""), in: files)
    await until("the answers") { asking.answers.count == 3 }
    #expect(Set(asking.answers) == [.closed(1), .closed(2), .closed(3)])
  }
}

/// How each action followed for somebody else ended.
@MainActor
private final class Endings {
  var all: [Core.PluginActionStep] = []
}

/// A panel that is never put on screen.
@MainActor
func offscreenPanel() -> PickerPanel {
  let panel = PickerPanel()
  panel.present = { _, _ in }
  panel.giveKeyboard = { _, _ in }
  panel.retire = { _, _, _ in }
  return panel
}

/// A confirm panel that is never put on screen.
@MainActor
private func offscreenConfirm() -> ConfirmPanel {
  let panel = ConfirmPanel()
  panel.present = { _, _ in }
  panel.giveKeyboard = { _, _ in }
  panel.retire = { _, _, _ in }
  return panel
}

private func key(
  _ characters: String, _ held: NSEvent.ModifierFlags = [], isARepeat: Bool = false
) -> NSEvent {
  NSEvent.keyEvent(
    with: .keyDown, location: .zero, modifierFlags: held, timestamp: 0, windowNumber: 0,
    context: nil, characters: characters, charactersIgnoringModifiers: characters,
    isARepeat: isARepeat, keyCode: 0)!
}

/// The kinds of confirm the core sends.
private enum Confirming: Sendable {
  case ordinary
  /// An error, which the core says Return alone does not confirm.
  case guarded
  case typed(String)
}

/// What a handler does next: asks, or fails. One with no step left has finished.
private enum HandlerStep: Sendable {
  case pick(UInt64, String, [String])
  case services(UInt64, multiple: Bool = true)
  case input(UInt64, String, String, daemon: String = "local")
  case confirm(UInt64, String, Confirming)
  case failure(String)
  case undelivered(String)

  var payload: Zeno_Response.OneOf_Payload {
    var prompt = Zeno_PluginPrompt()
    prompt.daemonID = "local"
    prompt.plugin = "fixture"
    switch self {
    case .pick(let id, let title, let options):
      prompt.id = id
      prompt.title = title
      prompt.pick.options = options.map { option($0, $0) }
    case .services(let id, let multiple):
      prompt.id = id
      prompt.title = "Restart which services?"
      prompt.pick.multiple = multiple
      prompt.pick.options = [
        option(
          "checkout-api", "Checkout", detail: "changed in the last commit", section: "Suggested",
          selected: multiple),
        option("pricing", "Pricing", section: "Suggested", selected: multiple),
        option("accounts", "Accounts", section: "All services"),
      ]
    case .input(let id, let title, let placeholder, let daemon):
      prompt.daemonID = daemon
      prompt.id = id
      prompt.title = title
      prompt.input.placeholder = placeholder
    case .confirm(let id, let title, let kind):
      prompt.id = id
      prompt.title = title
      prompt.confirm = .with {
        $0.label = "Restart 3"
        $0.returnConfirms = true
        switch kind {
        case .ordinary: break
        case .guarded:
          $0.tone = .error
          $0.returnConfirms = false
        case .typed(let word):
          $0.tone = .error
          $0.typeToConfirm = word
        }
      }
    case .failure(let reason):
      var failure = Zeno_Failure()
      failure.reason = reason
      return .failure(failure)
    case .undelivered(let reason):
      return .pluginAnswerUndelivered(.with { $0.reason = reason })
    }
    return .pluginPrompt(prompt)
  }

  var id: UInt64? {
    switch self {
    case .pick(let id, _, _), .services(let id, _), .input(let id, _, _, _), .confirm(let id, _, _):
      id
    case .failure, .undelivered: nil
    }
  }
}

private func option(
  _ id: String, _ label: String, detail: String = "", section: String = "", selected: Bool = false
) -> Zeno_PluginPickOption {
  .with {
    $0.id = id
    $0.label = label
    $0.detail = detail
    $0.section = section
    $0.selected = selected
  }
}

private enum Answer: Hashable {
  case given(UInt64, String)
  case picked(UInt64, [String])
  case confirmed(UInt64, String)
  case dismissed(UInt64)
  case closed(UInt64)
}

enum KeyboardMove: Equatable {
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
  let confirming = offscreenConfirm()
  let prompts: PluginPrompts
  private let told = Told()
  private let core: RecordingDispatcher
  private let gate = DispatchSemaphore(value: 0)

  @MainActor
  private final class Told {
    var refusals: [String] = []
    var copied: [String] = []
    var keyboardMoves: [KeyboardMove] = []
    var onScreen: Set<PaneKey> = []
    var keyboard: PaneKey?
  }

  init(_ actions: [String: [HandlerStep]], holding held: String? = nil, highlighting: UInt32 = 0) {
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
        var matches = Zeno_PluginPromptMatches()
        let options = search.pick.options
        matches.options = options.indices
          .filter { search.query.isEmpty || options[$0].label.contains(search.query) }
          .map(UInt32.init)
        if !matches.options.isEmpty { matches.highlighted = highlighting }
        return .pluginPromptMatches(matches)
      default:
        return nil
      }
    }
    _ = seam(core)
    let told = self.told
    prompts = PluginPrompts(
      window: window, panel: panel, confirming: confirming, copy: { told.copied.append($0) },
      isOnScreen: { told.onScreen.contains($0) }, hasKeyboard: { told.keyboard == $0 },
      refused: { told.refusals.append($0) })
    panel.giveKeyboard = { _, _ in told.keyboardMoves.append(.toQuestion) }
    panel.retire = { _, _, returning in if returning { told.keyboardMoves.append(.toWindow) } }
    confirming.giveKeyboard = panel.giveKeyboard
    confirming.retire = panel.retire
  }

  var refusals: [String] { told.refusals }
  var copied: [String] { told.copied }
  var keyboardMoves: [KeyboardMove] { told.keyboardMoves }
  var title: String? { panel.isShown ? panel.headingTitle.stringValue : nil }

  var answers: [Answer] {
    core.requests.compactMap { request in
      guard case .answerPluginPrompt(let answered) = request.payload else { return nil }
      if answered.windowClosed { return .closed(answered.id) }
      if answered.hasPicked { return .picked(answered.id, answered.picked.ids) }
      if answered.confirmed { return .confirmed(answered.id, answered.answer) }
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

  /// Asks as the code of a pane's type does.
  func ask(_ step: HandlerStep, in pane: PaneKey) throws {
    guard case .pluginPrompt(let wire) = step.payload else { return }
    prompts.ask(try #require(Core.PluginPrompt(wire)), in: pane)
  }

  /// Brings the tab of `panes` forward, with the keyboard in one of them or in none.
  func show(_ panes: Set<PaneKey>, keyboard: PaneKey? = nil) {
    told.onScreen = panes
    told.keyboard = keyboard
    prompts.placesChanged()
  }

  func release() {
    gate.signal()
  }

  func type(_ text: String) {
    panel.field.stringValue = text
    panel.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification))
  }

  func typeToConfirm(_ text: String) {
    confirming.field.stringValue = text
    confirming.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification))
  }

  func press(_ command: Selector) {
    _ = panel.control(panel.field, textView: NSTextView(), doCommandBy: command)
  }
}
