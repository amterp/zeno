import Foundation

/// Sends one window's daemon-waiting requests off the main thread, in the order somebody made
/// them, with every decision about them taken on the main actor.
///
/// A request that means "the pane the keyboard is on" cannot leave the main actor saying so. The
/// core reads an empty target when the request reaches it, and a request that waited here behind
/// a slow daemon reaches it after whatever the person clicked meanwhile: a Close Pane sent that
/// way once ended the pane clicked afterwards. So an action is pinned to the keyboard's pane or
/// tab before it is sent, and one that can no longer be pinned to what the person meant is
/// dropped (`docs/architecture.md`, requests that can wait on a daemon).
@MainActor
final class WindowLane {
  /// Where a window's keyboard is.
  struct KeyboardPlace: Equatable, Sendable {
    let pane: PaneKey
    /// Empty when the keyboard is on a pane floating over the window with no tab on screen.
    let tab: String
  }

  enum Outcome: Sendable {
    /// What the core answered, or nil when it did not answer at all. `keyboardUnmoved` is whether
    /// the window's keyboard is still where it was when this was asked for: nobody moved it by
    /// hand since the press, and no action sent after this one has had an answer that moved it. Only
    /// then may the answer put the keyboard anywhere.
    case answered(Zeno_Response.OneOf_Payload?, keyboardUnmoved: Bool)
    /// Where the keyboard is, for an action that asked only that.
    case located(KeyboardPlace)
    /// Never sent, and why, in words for the person who asked.
    case dropped(String)
  }

  struct Action {
    var request: Zeno_Request
    /// Writes the keyboard's place into the request. Nil for a request that names its target, or
    /// that is safe to resolve in the core.
    var pin: ((inout Zeno_Request, KeyboardPlace) -> Void)?
    /// Whether the pin names the keyboard's tab, so a keyboard in no tab drops the action.
    var pinsTab = false
    /// Whether the keyboard can be somewhere else once this is answered.
    var movesKeyboard = false
    /// Whether later actions start without waiting for this one's answer.
    var detached = false
    /// Whether this sends nothing and only reports the keyboard's place, in its turn. For a
    /// caller that has to ask the person something about that pane before it sends.
    var locatesOnly = false
    var onSend: (@MainActor (Zeno_Request) -> Void)?
    /// What the person asked for, for the sentence that says it was dropped.
    let title: String
    let keyboard: @MainActor () -> KeyboardPlace?
    let dispatch: @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload?
    let then: @MainActor @Sendable (Outcome) -> Void
  }

  private struct Waiting {
    var action: Action
    let inlineMovesAtPress: UInt64
  }

  private var waiting: [Waiting] = []
  private var awaitingAnswer = false
  private var detachedMoversOut = 0
  private var unanswered = 0
  /// Counts the actions sent, so each knows which were sent before it.
  private var lastSent: UInt64 = 0
  /// The latest-sent action that can move the keyboard and has been answered. An answer may
  /// take the keyboard only from actions sent before its own.
  private var newestMoverAnswered: UInt64 = 0
  /// Where an action handed over now goes in `waiting`, while a located keyboard's completion
  /// runs: what that completion sends takes the turn of the action that asked.
  private var takingTurnAt: Int?

  /// Whether every action handed over has been answered or dropped.
  var isIdle: Bool { waiting.isEmpty && unanswered == 0 }

  /// How many times the person has moved this window's keyboard outside the lane: a click on a
  /// pane, a navigation chord. An action waiting to be pinned, or to take the keyboard, compares
  /// the count at its press with the count now.
  private(set) var inlineMoves: UInt64 = 0

  /// Whether a numbered press has reached the core since the chord was last ended.
  var numberedChordMayBeArmed = false

  /// Steps along the agent list sent here and not yet answered. A step pressed while one is
  /// waiting starts from where that one lands, so it waits its turn here too.
  var rosterStepsWaiting = 0

  func noteInlineMove() {
    inlineMoves &+= 1
  }

  func enqueue(_ action: Action) {
    var action = action
    if let turn = takingTurnAt {
      waiting.insert(Waiting(action: action, inlineMovesAtPress: inlineMoves), at: turn)
      takingTurnAt = turn + 1
      return
    }
    if action.pin != nil, !moverOutstanding {
      guard let place = pinned(&action) else { return }
      if action.locatesOnly { return action.then(.located(place)) }
    }
    waiting.append(Waiting(action: action, inlineMovesAtPress: inlineMoves))
    startWhatCan()
  }

  private var moverOutstanding: Bool {
    awaitingAnswerFromMover || detachedMoversOut > 0
      || waiting.contains { $0.action.movesKeyboard }
  }

  private var awaitingAnswerFromMover = false

  private func startWhatCan() {
    while !awaitingAnswer, var next = waiting.first {
      if next.action.pin != nil {
        // The reopened pane is where this would have acted.
        if detachedMoversOut > 0 { return }
        waiting.removeFirst()
        guard next.inlineMovesAtPress == inlineMoves else {
          next.action.then(
            .dropped(
              "\(next.action.title) was not carried out. The keyboard moved to another pane "
                + "before the request ahead of it was answered, so which pane this one was for "
                + "is no longer certain. Ask again with the keyboard on the pane you mean."))
          continue
        }
        guard let place = pinned(&next.action) else { continue }
        if next.action.locatesOnly {
          takingTurnAt = 0
          next.action.then(.located(place))
          takingTurnAt = nil
          continue
        }
      } else {
        waiting.removeFirst()
      }
      start(next.action, inlineMovesAtPress: next.inlineMovesAtPress)
    }
  }

  /// Names the keyboard's place in the request, or drops the action when the keyboard is nowhere.
  private func pinned(_ action: inout Action) -> KeyboardPlace? {
    guard let pin = action.pin, let place = action.keyboard() else {
      action.then(
        .dropped(
          "\(action.title) was not carried out: this window's keyboard is on no pane, so there "
            + "was nothing for it to act on."))
      return nil
    }
    guard !action.pinsTab || !place.tab.isEmpty else {
      action.then(
        .dropped(
          "\(action.title) was not carried out: this window's keyboard is on a pane floating "
            + "over the window, in no tab, so there was no tab for it to act on."))
      return nil
    }
    pin(&action.request, place)
    action.pin = nil
    return place
  }

  private func start(_ action: Action, inlineMovesAtPress: UInt64) {
    if action.detached {
      if action.movesKeyboard { detachedMoversOut += 1 }
    } else {
      awaitingAnswer = true
      awaitingAnswerFromMover = action.movesKeyboard
    }
    unanswered += 1
    lastSent &+= 1
    let sent = lastSent
    let (request, dispatch) = (action.request, action.dispatch)
    action.onSend?(request)
    let finish: @MainActor @Sendable (Zeno_Response.OneOf_Payload?) -> Void = {
      [weak self, then = action.then, detached = action.detached, moves = action.movesKeyboard]
      answer in
      if detached {
        if moves { self?.detachedMoversOut -= 1 }
      } else {
        self?.awaitingAnswer = false
        self?.awaitingAnswerFromMover = false
      }
      // Before the next action is pinned, so one that follows the keyboard sees where this
      // completion put it.
      // A lane that is gone belonged to a window that closed: its keyboard is nobody's to take.
      let unmoved =
        self.map {
          $0.inlineMoves == inlineMovesAtPress && $0.newestMoverAnswered < sent
        } ?? false
      then(.answered(answer, keyboardUnmoved: unmoved))
      if moves, let self { newestMoverAnswered = max(newestMoverAnswered, sent) }
      self?.unanswered -= 1
      self?.startWhatCan()
    }
    DispatchQueue.global(qos: .userInitiated).async {
      let answer = dispatch(request)
      DispatchQueue.main.async { finish(answer) }
    }
  }
}
