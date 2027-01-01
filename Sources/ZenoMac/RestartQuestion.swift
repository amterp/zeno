import Foundation

/// Whether Restart Agent asks before it restarts.
///
/// A restart ends the agent and resumes its session, so it asks while the agent is doing
/// something or something typed at it would be lost: any state but `idle` or `done`, or input its
/// program has not read. An idle agent with nothing unread loses nothing, and a question there is
/// one somebody learns to click through. Holding Option asks anyway, to see the command first. A
/// pane the window has no state for asks, since nothing says it is safe.
///
/// Pure, as `CloseQuestion` is, so which restarts ask is tested without a sheet.
enum RestartQuestion {
  static func asks(_ agent: PaneAgent?, optionHeld: Bool) -> Bool {
    guard !optionHeld, let agent else { return true }
    // A crashed agent is already gone: a restart ends nothing and loses nothing.
    let state = agent.stateUnderQuestion ?? agent.state
    return !["idle", "done", "crashed"].contains(state) || agent.unreadInput != nil
  }

  static func body(hasDraft: Bool) -> String {
    if hasDraft {
      return "The prompt holds text you have not sent. Restarting ends the agent, discards that "
        + "typed text, and resumes its session in the same pane with the command below."
    }
    return "Ends the agent, interrupting whatever it is doing, and resumes its session in the "
      + "same pane with the command below. Anything typed while the agent was not reading "
      + "is discarded."
  }
}
