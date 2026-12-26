import AppKit
import Testing

@testable import ZenoMac

@Suite("which closes ask first")
@MainActor
struct CloseQuestionTests {
  private static func pane(
    _ id: String, agent: String = "", label: String = "", resumesAs: String = ""
  ) -> Roster.Pane {
    Roster.Pane(
      key: PaneKey(daemon: "laptop", pane: id), label: label.isEmpty ? id : label,
      onScreen: true, agent: agent, resumesAs: resumesAs)
  }

  private static func tab(_ panes: [Roster.Pane]) -> Roster.Tab {
    Roster.Tab(id: "t1", place: 1, label: "work", onScreen: true, panes: panes)
  }

  @Test("a pane running an agent asks, and names the pane")
  func anAgentPaneAsks() {
    let question = CloseQuestion.pane(Self.pane("p1", agent: "claude", label: "zeno · claude"))
    #expect(question?.heading == "Close zeno · claude?")
    #expect(question?.confirm == "Close Pane")
  }

  @Test("the close question describes what Reopen Closed Pane can recover")
  func reopeningDependsOnTheResumeCommand() throws {
    let withoutSession = try #require(CloseQuestion.pane(Self.pane("p1", agent: "claude")))
    let withSession = try #require(
      CloseQuestion.pane(Self.pane("p1", agent: "claude", resumesAs: "claude --resume abc")))
    let interruption = "Closing this pane ends the agent and interrupts its work."
    #expect(
      withoutSession.body == interruption
        + " Reopen Closed Pane can bring back the pane as a shell."
    )
    #expect(withSession.body == interruption + " Reopen Closed Pane can resume the session.")
  }

  @Test("a plain shell closes at once")
  func aShellDoesNotAsk() {
    #expect(CloseQuestion.pane(Self.pane("p1")) == nil)
  }

  @Test("a shell with active helpers asks and names them")
  func aShellWithActiveHelpersAsks() throws {
    let helpers = [Self.pane("p2", label: "reviewer"), Self.pane("p3", label: "builder")]
    let question = try #require(CloseQuestion.pane(Self.pane("p1"), activeHelpers: helpers))
    #expect(
      question.body == "These helpers are still active and will keep running: reviewer, builder.")
  }

  @Test("a pane the roster has not listed closes at once rather than not at all")
  func anUnknownPaneDoesNotAsk() {
    #expect(CloseQuestion.pane(nil) == nil)
    #expect(CloseQuestion.tab(nil) == nil)
  }

  @Test("a tab asks when any one of its panes runs an agent, and counts them")
  func aTabAsksOnItsAgents() {
    let mixed = Self.tab([
      Self.pane("p1"), Self.pane("p2", agent: "claude"), Self.pane("p3", agent: "codex"),
    ])
    let question = CloseQuestion.tab(mixed)
    #expect(question?.heading == "Close work?")
    #expect(question?.confirm == "Close Tab")
    #expect(question?.body.contains("3 panes") == true)
    #expect(question?.body.contains("2 agents") == true)

    let single = CloseQuestion.tab(Self.tab([Self.pane("p1", agent: "claude")]))
    #expect(single?.body.contains("its pane") == true)
    #expect(single?.body.contains("the agent running in it") == true)
  }

  @Test("a tab of shells closes at once")
  func aTabOfShellsDoesNotAsk() {
    #expect(CloseQuestion.tab(Self.tab([Self.pane("p1"), Self.pane("p2")])) == nil)
    #expect(CloseQuestion.tab(Self.tab([])) == nil)
  }
}

@Suite("what a sheet's heading does with a long name")
@MainActor
struct ConfirmHeadingTests {
  @Test("a long name stays inside the sheet, wrapped, however long it is", arguments: [90, 2000])
  func aLongHeadingStaysInside(characters: Int) throws {
    let host = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 800, height: 600), styleMask: [.titled],
      backing: .buffered, defer: false)
    host.isReleasedWhenClosed = false
    let name = String(repeating: "payments ledger ", count: characters / 16 + 1)
    let sheet = ConfirmSheet.ask(
      on: host, question: "Close \(name)?", body: "Its agent ends.", confirm: "Close"
    ) {}
    defer { host.endSheet(sheet) }
    let content = try #require(sheet.contentView)
    content.layoutSubtreeIfNeeded()
    let heading = try #require(headings(in: content).first { $0.stringValue.contains("payments") })
    let frame = heading.convert(heading.bounds, to: content)
    #expect(frame.minX >= 0 && frame.maxX <= content.bounds.maxX, "\(frame)")
    #expect(heading.frame.height > heading.font!.pointSize * 2, "it did not wrap")
    #expect(content.fittingSize.height < 300, "a long name made the sheet \(content.fittingSize)")
  }

  private func headings(in view: NSView) -> [NSTextField] {
    (view as? NSTextField).map { [$0] } ?? view.subviews.flatMap(headings)
  }
}

@Suite("which keystroke confirms a sheet")
@MainActor
struct ConfirmKeyTests {
  @Test("a question takes Return only when it says so, and a tell always does")
  func returnIsPerQuestion() {
    #expect(ConfirmSheet.confirmKey(confirmOnReturn: false, cancellable: true) == "")
    #expect(ConfirmSheet.confirmKey(confirmOnReturn: true, cancellable: true) == "\r")
    #expect(ConfirmSheet.confirmKey(confirmOnReturn: false, cancellable: false) == "\r")
  }
}
