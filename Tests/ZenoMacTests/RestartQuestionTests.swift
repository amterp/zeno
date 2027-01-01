import Testing

@testable import ZenoMac

@Suite("which restarts ask first")
struct RestartQuestionTests {
  @Test("an idle or finished agent with nothing unread restarts at once")
  func nothingAtRisk() {
    #expect(!RestartQuestion.asks(PaneAgent(state: "idle"), optionHeld: false))
    #expect(!RestartQuestion.asks(PaneAgent(state: "done"), optionHeld: false))
  }

  @Test("a crashed agent has nothing left to interrupt, so its restart does not ask")
  func crashedRestartsAtOnce() {
    #expect(!RestartQuestion.asks(PaneAgent(state: "crashed"), optionHeld: false))
  }

  @Test("a question of the pane's type leaves it to the agent's own state")
  func aQuestionOfTheType() {
    var agent = PaneAgent(state: "blocked")
    agent.stateUnderQuestion = "idle"
    #expect(!RestartQuestion.asks(agent, optionHeld: false))
    agent.stateUnderQuestion = "working"
    #expect(RestartQuestion.asks(agent, optionHeld: false))
  }

  @Test(
    "an agent doing anything else asks",
    arguments: [
      "working", "waiting", "blocked", "stuck", "unknown", "unreachable",
    ])
  func busyAsks(state: String) {
    #expect(RestartQuestion.asks(PaneAgent(state: state), optionHeld: false))
  }

  @Test("input the program has not read asks, even while idle")
  func unreadInputAsks() {
    var agent = PaneAgent(state: "idle")
    agent.unreadInput = .init(bytes: 12, sinceMS: 0, program: "claude", pid: 1)
    #expect(RestartQuestion.asks(agent, optionHeld: false))
  }

  @Test("holding Option asks, and a pane with no state asks")
  func optionAndUnknownAsk() {
    #expect(RestartQuestion.asks(PaneAgent(state: "idle"), optionHeld: true))
    #expect(RestartQuestion.asks(nil, optionHeld: false))
  }

  @Test("a draft confirmation explains that the unsent typed text will be discarded")
  func draftBodyExplainsTypedText() {
    let body = RestartQuestion.body(hasDraft: true)
    #expect(body.contains("not sent"))
    #expect(body.contains("discards"))
  }

  @Test(
    "restartAgent reports a prompt draft without treating it as a generic refusal", .ownsTheSeam)
  @MainActor func restartAgentReportsPromptDraft() async {
    let recorder = seam(
      RecordingDispatcher { request in
        guard case .restartAgent(let restart) = request.payload else { return nil }
        var restarted = Zeno_Restarted()
        restarted.paneID = restart.paneID
        restarted.promptHasDraft = restart.refuseWithDraft
        return .restarted(restarted)
      })
    var checked: Core.RestartOutcome?
    Core.restartAgent(
      daemonID: "local", paneID: "p1", window: "window-1", refuseWithDraft: true
    ) { checked = $0 }
    await settled()
    #expect(checked == .promptHasDraft)
    #expect(recorder.requests.last?.restartAgent.refuseWithDraft == true)

    var forced: Core.RestartOutcome?
    Core.restartAgent(
      daemonID: "local", paneID: "p1", window: "window-1", refuseWithDraft: false
    ) { forced = $0 }
    await settled()
    #expect(forced == .restarted)
    #expect(recorder.requests.last?.restartAgent.refuseWithDraft == false)
  }
}
