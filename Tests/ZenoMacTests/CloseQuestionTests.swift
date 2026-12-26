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
  func aShellWithActiveHelpersAsks() {
    let question = CloseQuestion.activeHelpers(["reviewer", "builder"], pane: "p1")
    #expect(
      question.body == "These helpers are still active and will keep running: reviewer, builder.")
  }

  @MainActor
  @Test(
    "a pane close confirms the helpers named by each refusal", .ownsTheSeam,
    arguments: [false, true])
  func aCloseConfirmsTheDaemonsHelpers(parentHasAgent: Bool) async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer(installAsCurrent: false)
    let parent = PaneKey(daemon: "laptop", pane: "parent")
    let recording = seam(
      RecordingDispatcher { request in
        guard case .closePane(let close) = request.payload else { return nil }
        var helper = Zeno_Failure.ActiveHelper()
        helper.paneID = "p1"
        helper.name = "reviewer"
        var later = Zeno_Failure.ActiveHelper()
        later.paneID = "p2"
        later.name = "builder"
        var refused = Zeno_Failure()
        refused.reason = "active helpers must finish before closing parent"
        switch close.acceptedHelpers {
        case []: refused.activeHelpers = [helper]
        case ["p1"]: refused.activeHelpers = [helper, later]
        case ["p1", "p2"]: return .ok(Zeno_Ok())
        default: break
        }
        return .failure(refused)
      })
    let previousWindow = Core.windowInFront
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    shell.name = "window-close-confirmation"
    defer {
      Windows.remove(shell)
      shell.window.delegate = nil
      shell.window.close()
      Core.windowInFront = previousWindow
    }
    shell.apply(
      Roster(
        tabs: [
          Roster.Tab(
            id: "t1", place: 1, label: "work", onScreen: true,
            panes: [
              Roster.Pane(
                key: parent, label: "parent", onScreen: true, agent: parentHasAgent ? "claude" : "")
            ])
        ], machines: [], numbering: .panes))

    func views(_ root: NSView) -> [NSView] {
      [root] + root.subviews.flatMap(views)
    }
    func confirm(hearing names: String) async throws {
      await until("the close question saying \(names)") {
        guard let view = shell.window.attachedSheet?.contentView else { return false }
        return views(view).compactMap { ($0 as? NSTextField)?.stringValue }.contains {
          $0.contains(names)
        }
      }
      let view = try #require(shell.window.attachedSheet?.contentView)
      let button = try #require(
        views(view).compactMap { $0 as? NSButton }.first { $0.title == "Close Pane" })
      button.performClick(nil)
    }

    func closes() -> [Zeno_ClosePane] {
      recording.requests.compactMap { request in
        guard case .closePane(let close) = request.payload else { return nil }
        return close
      }
    }

    shell.close(pane: parent)
    if parentHasAgent { try await confirm(hearing: "interrupts its work") }
    shell.close(pane: parent)
    try await confirm(hearing: "reviewer")
    shell.close(pane: parent)
    try await confirm(hearing: "reviewer, builder")
    await until("the confirmed close to be sent") { closes().count == 3 }
    await settled()
    #expect(shell.window.attachedSheet == nil)
    #expect(closes().map(\.acceptedHelpers) == [[], ["p1"], ["p1", "p2"]])
    #expect(closes().map(\.paneID) == [parent.pane, parent.pane, parent.pane])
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
