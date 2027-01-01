import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

// What the find bar asks of the pane's surface, and what it draws from the answers.
//
// The surface searches - it holds the pane's history - so these assert on what it was asked to
// search for and on what the bar drew from what it reported, and never on a count of real
// matches, which is libghostty's to get right.

@MainActor
private func chrome(_ surface: RecordingSurface) -> PaneChrome {
  let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
  view.attach(surface, typeable: true)
  let chrome = PaneChrome(frame: NSRect(x: 0, y: 0, width: 400, height: 300), content: view)
  chrome.attach(paneID: "p1w3r07bsd")
  return chrome
}

/// A pane in an offscreen window, holding the keyboard, as it is when somebody presses cmd+f.
@MainActor
private func windowed(_ surface: RecordingSurface) -> (NSWindow, PaneChrome) {
  let window = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
    backing: .buffered, defer: true)
  let pane = chrome(surface)
  window.contentView?.addSubview(pane)
  window.makeFirstResponder(pane.content.view)
  return (window, pane)
}

@Suite("find")
struct FindTests {
  @MainActor
  @Test("the bar says where it is drawn while it is open, and when that changes")
  func theBarSaysWhereItIs() async throws {
    let bar = FindBar()
    var moves = 0
    bar.onMoved = { moves += 1 }
    let (window, pane) = windowed(RecordingSurface())
    let root = try #require(window.contentView)
    #expect(bar.frame(in: root) == nil)

    let isAtTheRightEdge = {
      root.layoutSubtreeIfNeeded()
      let body = root.convert(pane.content.view.bounds, from: pane.content.view)
      guard let drawn = bar.frame(in: root) else { return false }
      return abs(drawn.maxX - (body.maxX - 8)) < 1 && abs(drawn.maxY - (body.maxY - 8)) < 1
        && drawn.width > 200 && drawn.height > 20
    }
    bar.toggle(over: pane)
    await until("the bar to say it is in its pane's corner") { isAtTheRightEdge() }
    pane.setFrameSize(NSSize(width: 1000, height: 300))
    await until("the bar to stay compact in a wide pane") {
      root.layoutSubtreeIfNeeded()
      let body = root.convert(pane.content.view.bounds, from: pane.content.view)
      guard let drawn = bar.frame(in: root) else { return false }
      return abs(drawn.maxX - (body.maxX - 8)) < 1 && drawn.width > 200 && drawn.width < 450
    }
    pane.setFrameSize(NSSize(width: 380, height: 300))
    await until("the bar to follow its pane's edge") { isAtTheRightEdge() }

    pane.setFrameSize(NSSize(width: 220, height: 300))
    await until("the bar to narrow with its pane") {
      root.layoutSubtreeIfNeeded()
      let body = root.convert(pane.content.view.bounds, from: pane.content.view)
      guard let drawn = bar.frame(in: root) else { return false }
      return drawn.minX >= body.minX + 7 && abs(drawn.maxX - (body.maxX - 8)) < 1
    }

    pane.isHidden = true
    #expect(bar.frame(in: root) == nil, "in a tab that is not in front")
    pane.isHidden = false

    let before = moves
    bar.close()
    #expect(bar.frame(in: root) == nil)
    #expect(moves > before)
  }

  @MainActor
  @Test("a needle of three characters or more is searched for at once")
  func aLongNeedleGoesStraightOut() {
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)

    bar.typed("err")

    #expect(surface.searches == ["err"])
  }

  @MainActor
  @Test("a short needle waits, and only the last one typed is searched for")
  func shortNeedlesAreDebounced() async {
    // One or two characters match nearly everything in a pane's history, and a longer needle
    // is typed through them. Searching each would cost two searches of the whole history for
    // every needle anybody types.
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)

    bar.typed("e")
    bar.typed("er")
    #expect(surface.searches.isEmpty, "a short needle went out without waiting")

    await until("the short needle to be searched for") { !surface.searches.isEmpty }
    #expect(surface.searches == ["er"])
    // The bar holds its pane weakly, and a pane gone by the time the wait ends is searched for
    // nothing.
    withExtendedLifetime(pane) {}
  }

  @MainActor
  @Test("typing past a short needle cancels it")
  func aLongerNeedleCancelsTheWait() async {
    // Otherwise the short needle lands after the long one and replaces it, and the bar counts
    // matches of "e" under a field reading "err".
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)

    bar.typed("e")
    let short = bar.waiting
    bar.typed("err")
    await short?.value

    #expect(surface.searches == ["err"])
    // A pane gone by now would have been searched for nothing.
    withExtendedLifetime(pane) {}
  }

  @MainActor
  @Test("emptying the field stops the search at once")
  func anEmptyNeedleIsNotDebounced() {
    // An empty needle matches nothing and costs nothing, and the marks of the last one should
    // leave with the text.
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)

    bar.typed("")

    #expect(surface.searches == [""])
  }

  @MainActor
  @Test("the counter draws what the surface reported")
  func theCounterFollowsTheReports() {
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)
    bar.typed("error")
    #expect(bar.state.counter == "", "a count was drawn before the surface reported one")

    surface.onSearch?(.total(47))
    #expect(bar.state.counter == "-/47")

    surface.onSearch?(.selected(2))
    #expect(bar.state.counter == "3/47")

    // What libghostty sends while it does not know. The place is still worth showing.
    surface.onSearch?(.total(nil))
    #expect(bar.state.counter == "3/?")
  }

  @MainActor
  @Test("a new needle forgets the old one's counts")
  func aNewNeedleClearsTheCounter() {
    // Until the renderer answers, the counts on screen are for the needle before, drawn under
    // the one now in the field.
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)
    bar.typed("error")
    surface.onSearch?(.total(47))
    surface.onSearch?(.selected(2))

    bar.typed("errors")

    #expect(bar.state.counter == "")
  }

  @MainActor
  @Test("a step names its direction, and does nothing with no bar up")
  func aStepNamesItsDirection() {
    // Two actions rather than keys the bar swallows, so they work with the keyboard back in
    // the pane. Which means they can be pressed with no bar at all, and that has to cost
    // nothing.
    let surface = RecordingSurface()
    let bar = FindBar()

    bar.step(forward: true)
    #expect(surface.navigations.isEmpty)

    let pane = chrome(surface)
    bar.show(over: pane)
    bar.step(forward: true)
    bar.step(forward: false)

    #expect(surface.navigations == [true, false])
  }

  /// A bar over a pane of rows, and what it asked of the pane's list, each with its answer.
  @MainActor
  private final class Lists {
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane: PaneChrome
    var asked: [ListFind] = []
    var answers: [ListFinds.Answer] = []

    init() {
      pane = chrome(surface)
      pane.key = PaneKey(daemon: "local", pane: "p1w3r07bsd")
      pane.isRows = true
      bar.findInList = { [weak self] find, _, answer in
        self?.asked.append(find)
        self?.answers.append(answer)
      }
      bar.show(over: pane)
    }

    func type(_ needle: String) {
      bar.state.needle = needle
      bar.typed(needle)
    }

    func answer(_ matching: Int, at: Int? = nil) {
      answers.last?(.success(ListFound(matching: matching, at: at)))
    }
  }

  @MainActor
  @Test("a list is counted and stepped through by its daemon, and the terminal marks what shows")
  func aListIsSearchedByItsDaemon() {
    let list = Lists()
    list.type("error")
    #expect(list.surface.searches == ["error"])
    #expect(list.asked == [ListFind(text: "error")])
    list.surface.onSearch?(.total(2))
    #expect(list.bar.state.counter == "", "the terminal has only the rows on screen")
    list.answer(1200)
    #expect(list.bar.state.counter == "-/1200")

    list.bar.step(forward: true)
    #expect(list.asked.last == ListFind(text: "error", step: .init(forward: true)))
    list.answer(1200, at: 1199)
    list.bar.stepArrow(up: false)
    list.bar.step(forward: true)
    #expect(list.asked.last?.step == .init(forward: true, from: 0), "a press before the answer")
    list.bar.stepArrow(up: true)
    #expect(list.asked.last?.step == .init(forward: false, from: 1))
    #expect(list.bar.state.counter == "1/1200")
    #expect(list.surface.navigations.isEmpty)

    list.bar.close()
    #expect(list.asked.last == ListFind(text: ""), "a long search ends with the bar")
  }

  @MainActor
  @Test("an answer about the needle before is not drawn")
  func aLateAnswerAboutAListIsDropped() {
    let list = Lists()
    list.type("error")
    list.type("er")
    list.answers[0](.success(ListFound(matching: 5)))
    #expect(list.bar.state.counter == "")

    // Return does not wait for the needle to be long enough.
    list.bar.step(forward: true)
    #expect(list.asked.last == ListFind(text: "er", step: .init(forward: true)))
    list.answer(9, at: 3)
    #expect(list.bar.state.counter == "4/9")
  }

  @MainActor
  @Test("a pane of rows with no list is searched as a terminal is")
  func rowsWithNoListAreSearchedAsATerminal() {
    let list = Lists()
    list.type("error")
    list.surface.onSearch?(.total(2))
    list.bar.step(forward: true)
    #expect(list.surface.navigations.isEmpty)
    list.answers.last?(.success(nil))
    #expect(list.bar.state.counter == "-/2")
    #expect(list.surface.navigations == [true], "the step was not lost")
    list.bar.stepArrow(up: true)
    #expect(list.surface.navigations == [true, true])
    #expect(list.asked.count == 2)
  }

  @MainActor
  @Test("terminal arrow buttons step older on up and newer on down, with accessible labels")
  func terminalArrowsAndControlLabels() async throws {
    let surface = RecordingSurface()
    let bar = FindBar()
    let (window, pane) = windowed(surface)
    let root = try #require(window.contentView)
    bar.toggle(over: pane)
    defer { bar.close() }

    await until("the find bar controls to lay out") {
      root.layoutSubtreeIfNeeded()
      return bar.frame(in: root) != nil
    }

    bar.stepArrow(up: true)
    bar.stepArrow(up: false)
    #expect(surface.navigations == [true, false])

    #expect(FindBarControl.above.label == "Match above")
    #expect(FindBarControl.below.label == "Match below")
    #expect(FindBarControl.close.label == "Close find")
    #expect(Set(FindBarControl.allCases.map(\.label)).count == 3)
  }

  @MainActor
  @Test("a narrow pane drops the counter first and then the buttons so the field stays inside")
  func narrowPaneKeepsFieldVisible() async throws {
    let wide = FindBarLayout(containerWidth: 300)
    #expect(wide.showCounter && wide.showButtons)
    let medium = FindBarLayout(containerWidth: 200)
    #expect(!medium.showCounter && medium.showButtons && medium.fieldTrailingPadding == 8)
    let narrow = FindBarLayout(containerWidth: 90)
    #expect(!narrow.showCounter && !narrow.showButtons && narrow.maxBarWidth <= 90)

    let bar = FindBar()
    let (window, pane) = windowed(RecordingSurface())
    let root = try #require(window.contentView)
    pane.setFrameSize(NSSize(width: 90, height: 300))
    bar.toggle(over: pane)
    defer { bar.close() }

    await until("the narrow find bar to fit within the pane") {
      root.layoutSubtreeIfNeeded()
      let body = root.convert(pane.content.view.bounds, from: pane.content.view)
      guard let drawn = bar.frame(in: root), let field = Self.field(in: pane) else { return false }
      let fieldRect = root.convert(field.bounds, from: field)
      return drawn.minX >= body.minX && drawn.maxX <= body.maxX && fieldRect.minX >= body.minX
        && fieldRect.maxX <= body.maxX && fieldRect.width >= 36
    }
  }

  @MainActor
  @Test("closing ends the search, and stops listening to the pane")
  func closingEndsTheSearch() {
    // A pane still searched is a terminal with marked text in it and nothing on screen
    // explaining why.
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)
    bar.typed("error")
    surface.onSearch?(.total(3))

    bar.close()

    #expect(surface.searches.last == .some(nil), "the pane's search outlived the bar")
    #expect(bar.state.counter == "")
    #expect(!bar.isShown)
    surface.onSearch?(.total(9))
    #expect(bar.state.counter == "", "the closed bar still takes the pane's counts")
  }

  @MainActor
  @Test("closing cancels a short needle still waiting")
  func closingCancelsTheWait() async {
    let surface = RecordingSurface()
    let bar = FindBar()
    let pane = chrome(surface)
    bar.show(over: pane)
    bar.typed("e")
    let short = bar.waiting

    bar.close()
    await short?.value

    #expect(surface.searches == [nil])
    // A pane gone by now would have been searched for nothing.
    withExtendedLifetime(pane) {}
  }

  @MainActor
  @Test("following the keyboard to another pane searches it, and ends the one it left")
  func movingSearchesTheNewPane() {
    // The find bar follows the keyboard, because a find is about a pane. The pane left behind
    // would otherwise stay marked, so two panes look searched and only one is counted.
    let first = RecordingSurface()
    let second = RecordingSurface()
    let bar = FindBar()
    let firstPane = chrome(first)
    bar.show(over: firstPane)
    // The field's binding sets this before it reports the keystroke, and there is no field here.
    bar.state.needle = "error"
    bar.typed("error")

    let secondPane = chrome(second)
    bar.show(over: secondPane)

    #expect(first.searches.last == .some(nil), "the pane the bar left is still searched")
    #expect(second.searches == ["error"])
    #expect(bar.isShown)
  }

  @MainActor
  @Test("a needle the renderer would not search for is reported, not swallowed")
  func aRefusedNeedleIsReported() {
    // The failure this can have: the action is a string libghostty parses, so a version that
    // renamed it is a find that quietly counts nothing.
    let surface = RecordingSurface()
    surface.refuses = ["search:error"]
    let bar = FindBar()
    var reported: [[String]] = []
    bar.onRefused = { reported.append($0) }
    let pane = chrome(surface)
    bar.show(over: pane)

    bar.typed("error")

    #expect(reported == [["search:error"]])
  }

  @MainActor
  @Test("a surface with nothing rendering it is asked for nothing")
  func aDetachedSurfaceIsNotAsked() {
    // A pane whose bridge has not started has nothing to search. Answering with a refusal
    // there would report a renderer problem for a pane with no renderer yet, which is the
    // ordinary state at launch.
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))

    #expect(view.search("error").isEmpty)
  }

  // Where the keyboard lands. Typing after cmd+f goes to the field, and closing the bar gives it
  // back to the pane - never to the pane while the bar is up, and never to nothing at all.

  @MainActor
  @Test("asking to find puts the keyboard in the bar's field")
  func findTakesTheKeyboard() {
    let (window, pane) = windowed(RecordingSurface())
    let bar = FindBar()

    bar.toggle(over: pane)

    #expect(bar.isShown)
    #expect(
      bar.holdsKeyboard, "the keyboard stayed with \(String(describing: window.firstResponder))")
    let editor = window.firstResponder as? NSText
    let field = editor?.delegate as? NSTextField
    #expect(field?.isDescendant(of: pane) == true)
  }

  @MainActor
  @Test("asking again over the same pane closes the bar and gives the pane the keyboard")
  func findAgainCloses() {
    let surface = RecordingSurface()
    let (window, pane) = windowed(surface)
    let bar = FindBar()
    bar.toggle(over: pane)
    bar.typed("error")

    bar.toggle(over: pane)

    #expect(!bar.isShown)
    #expect(window.firstResponder === pane.content.view)
    #expect(surface.searches.last == .some(nil), "the pane's search outlived the bar")
  }

  @MainActor
  @Test("closing the bar gives the pane the keyboard, rather than leaving it with the window")
  func closingGivesTheKeyboardBack() {
    // What escape and the close button both do. A bar taken down with the keyboard in it
    // leaves the window itself as first responder, where typing goes nowhere.
    let (window, pane) = windowed(RecordingSurface())
    let bar = FindBar()
    bar.toggle(over: pane)

    bar.close()

    #expect(window.firstResponder === pane.content.view)
  }

  @MainActor
  @Test("closing the bar leaves the keyboard where it is when the bar does not have it")
  func closingLeavesAKeyboardElsewhere() {
    // Somebody who clicked into another pane and then closed the bar is typing in that pane.
    let (window, pane) = windowed(RecordingSurface())
    let other = chrome(RecordingSurface())
    window.contentView?.addSubview(other)
    let bar = FindBar()
    bar.toggle(over: pane)
    window.makeFirstResponder(other.content.view)

    bar.close()

    #expect(window.firstResponder === other.content.view)
  }

  @MainActor
  @Test("reopening puts the keyboard in the field again and selects the last needle")
  func reopeningTakesTheKeyboardAgain() {
    // The first open and every later one take different paths through SwiftUI, and the later
    // ones were where the keyboard stayed in the pane.
    let (window, pane) = windowed(RecordingSurface())
    let bar = FindBar()
    bar.toggle(over: pane)
    bar.state.needle = "error"
    bar.toggle(over: pane)

    bar.toggle(over: pane)

    #expect(bar.holdsKeyboard)
    let editor = window.firstResponder as? NSText
    #expect(editor?.string == "error")
    #expect(editor?.selectedRange == NSRange(location: 0, length: 5))
  }

  @MainActor
  @Test("following the keyboard to another pane takes the keyboard into the field there")
  func movingTakesTheKeyboard() {
    let (window, first) = windowed(RecordingSurface())
    let second = chrome(RecordingSurface())
    window.contentView?.addSubview(second)
    let bar = FindBar()
    bar.toggle(over: first)
    window.makeFirstResponder(second.content.view)

    bar.toggle(over: second)

    #expect(bar.isShown)
    #expect(bar.holdsKeyboard)
    let editor = window.firstResponder as? NSText
    let field = editor?.delegate as? NSTextField
    #expect(
      field?.isDescendant(of: second) == true,
      "the field that took it is not over this pane")
  }

  @MainActor
  @Test("a report reaches a bar that opened before the pane's surface did")
  func reportsSurviveALateSurface() {
    // The bar listens to the view, and the view is handed its surface when the bridge starts,
    // which can be after somebody pressed the chord.
    let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    let chrome = PaneChrome(frame: NSRect(x: 0, y: 0, width: 400, height: 300), content: view)
    chrome.attach(paneID: "p1w3r07bsd")
    let bar = FindBar()
    bar.show(over: chrome)
    let surface = RecordingSurface()

    view.attach(surface, typeable: true)
    surface.onSearch?(.total(5))

    #expect(bar.state.counter == "-/5")
  }

  /// Two panes side by side in one tab of an offscreen window, and what the core says as the
  /// keyboard goes to each.
  @MainActor
  private final class Tab {
    let window: NSWindow
    let view: TabView
    private let store: PaneSurfaces

    init() throws {
      window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 800, height: 300), styleMask: [.titled],
        backing: .buffered, defer: true)
      let container = try #require(window.contentView)
      store = PaneSurfaces(
        parkedIn: container, makeContent: { _ in SurfaceView(frame: .zero) },
        startPane: { _, terminal, _ in terminal.attach(RecordingSurface(), typeable: true) })
      view = TabView(frame: container.bounds, surfaces: store)
      container.addSubview(view)
    }

    func keyboard(on pane: String) throws -> PaneChrome {
      let key = PaneKey(daemon: "local", pane: pane)
      view.apply(
        WindowContents(
          tab: "t1",
          tree: .split(
            axis: .columns, ratio: 0.5, first: .pane(.init(paneID: "p1", linkSocketPath: nil)),
            second: .pane(.init(paneID: "p2", linkSocketPath: nil))),
          keyboard: key))
      view.layoutSubtreeIfNeeded()
      return try #require(view.chrome(for: key))
    }

    deinit { MainActor.assumeIsolated { store.releaseAll() } }
  }

  @MainActor
  private static func field(in view: NSView) -> NSTextField? {
    if let field = view as? NSTextField, field.isEditable { return field }
    return view.subviews.lazy.compactMap(field(in:)).first
  }

  @MainActor
  @Test("leaving a pane and coming back finds the keyboard in the bar, where it was")
  func comingBackFindsTheKeyboardInTheBar() throws {
    let tab = try Tab()
    let bar = FindBar()
    let first = try tab.keyboard(on: "p1")
    bar.toggle(over: first)

    let second = try tab.keyboard(on: "p2")
    #expect(tab.window.firstResponder === second.content.view)
    _ = try tab.keyboard(on: "p1")

    #expect(bar.holdsKeyboard, "it is with \(String(describing: tab.window.firstResponder))")
  }

  @MainActor
  @Test("coming back finds the keyboard in the pane, for somebody who had clicked into it")
  func comingBackAfterAClickFindsTheKeyboardInThePane() throws {
    let tab = try Tab()
    let bar = FindBar()
    let first = try tab.keyboard(on: "p1")
    bar.toggle(over: first)
    tab.window.makeFirstResponder(first.content.view)
    first.content.onClick?()

    _ = try tab.keyboard(on: "p2")
    _ = try tab.keyboard(on: "p1")

    #expect(tab.window.firstResponder === first.content.view)

    first.window?.makeFirstResponder(try #require(Self.field(in: first)))
    _ = try tab.keyboard(on: "p2")
    _ = try tab.keyboard(on: "p1")
    #expect(bar.holdsKeyboard, "a click back into the field is enough")
    bar.close()
    _ = try tab.keyboard(on: "p2")
    _ = try tab.keyboard(on: "p1")
    #expect(tab.window.firstResponder === first.content.view)
  }
}
