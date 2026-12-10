import Testing

@testable import MusterMac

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
}
