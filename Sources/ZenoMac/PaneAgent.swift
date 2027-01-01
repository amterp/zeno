import Foundation

extension Zeno_ProgramStatus.State {
  fileprivate var label: String {
    switch self {
    case .idle: "idle"
    case .working: "working"
    case .done: "done"
    case .blocked: "blocked"
    case .error: "error"
    case .unspecified, .UNRECOGNIZED: ""
    }
  }
}

extension Zeno_ProgramStatus.Kind {
  fileprivate var label: String {
    switch self {
    case .permission: "permission"
    case .question: "question"
    case .auth: "auth"
    case .unspecified, .UNRECOGNIZED: ""
    }
  }
}

/// One pane's agent as the core paints it: what it is doing, and what else is known of it.
///
/// Arrives on the same message as the state, and for the same reason: the roster is stable and
/// this blinks. An agent reports how full its context is as often as its statusline redraws.
///
/// Expressible as its state alone, which is all most of what reads it wants and all a pane the
/// core has said nothing else about has.
public struct PaneAgent: Equatable, Sendable, ExpressibleByStringLiteral {
  /// What a program in the pane says of its progress (OSC 9;4).
  public struct Progress: Equatable, Sendable {
    /// `running`, `error`, `indeterminate` or `paused`.
    public var state: String
    /// From 0 to 100, when the program said.
    public var percent: Int?
  }

  public struct ProgramStatus: Equatable, Sendable {
    public var id: String
    public var state: String
    public var kind: String
    public var progressPercent: UInt32?
    public var app: String
    public var title: String
    public var message: String
    public var sinceMS: UInt64

    /// Whether this is the daemon's own reading of the shell's running command, which no
    /// program in the pane wrote.
    var isCommand: Bool { id == "@command" }

    var detail: String {
      let label = title.isEmpty ? (id.isEmpty ? app : id) : title
      var parts = [label, state, kind, message].filter { !$0.isEmpty }
      if let progressPercent { parts.append("\(progressPercent)%") }
      return parts.joined(separator: " · ")
    }
  }

  /// What the pane's program has left unread, once it has stopped reading its input.
  public struct UnreadInput: Equatable, Sendable {
    public var bytes: Int
    /// Since when, in milliseconds since the epoch.
    public var sinceMS: Int64
    /// The program holding the terminal: `codex`.
    public var program: String
    public var pid: Int
  }

  /// `working`, `blocked`, `stuck`, `waiting`, `idle`, `done`, `crashed`, `unknown` or
  /// `unreachable`.
  public var state: String
  public var programStatus: [ProgramStatus] = []
  public var displayProgramStatusID: String?
  var decorations: [Zeno_PaneDecoration] = []

  var pluginBadges: [Zeno_PaneDecoration] {
    guard state != "unreachable" else { return [] }
    let badges = decorations.filter { $0.kind == .badge }
    var shown = Array(badges.prefix(2))
    if badges.count > shown.count {
      let remaining = badges.count - shown.count
      shown.append(.with { $0.text = "+\(remaining)" })
    }
    return shown
  }

  var pluginSubtitle: Zeno_PaneDecoration? {
    state == "unreachable" ? nil : decorations.first { $0.kind == .subtitle }
  }

  /// The status of the plugin loaded last, as the daemon orders decorations: a person's own
  /// plugin's status wins over a built-in plugin's, which `models` puts on every agent.
  var pluginStatus: Zeno_PaneDecoration? {
    state == "unreachable" ? nil : decorations.last { $0.kind == .status }
  }

  var displayProgramStatus: ProgramStatus? {
    guard state != "unreachable", let id = displayProgramStatusID else { return nil }
    return programStatus.first { $0.id == id }
  }

  /// Whether what the pane shows is a command that ended with an error. An agent's own report may be
  /// from before the turn that ended, so only a command's counts.
  var commandFailed: Bool {
    displayProgramStatus.map { $0.isCommand && $0.state == "error" } ?? false
  }

  var displayState: String { displayProgramStatus?.state ?? state }

  /// The OSC 7501 record whose percentage a bar draws: the displayed one, or, on a pane that
  /// displays its agent's state rather than a record, the newest record still at work that gave
  /// a percentage.
  var progressReport: ProgramStatus? {
    guard state != "unreachable" else { return nil }
    if let shown = displayProgramStatus { return shown }
    return programStatus.last {
      ($0.state == "working" || $0.state == "blocked") && $0.progressPercent != nil
    }
  }

  var displaySinceMS: Int64 {
    displayProgramStatus.map { Int64(clamping: $0.sinceMS) } ?? sinceMS
  }
  /// What it read before its machine stopped answering, while `state` is `unreachable`; empty
  /// otherwise. Everything else here is from then too.
  public var lastState = ""
  /// When the agent last changed what it was doing, in milliseconds since the epoch, and 0 when the
  /// core does not know. Nothing earlier is known for a pane older than the window, so it is the
  /// moment this window first saw it. While `state` is `unreachable` it is when the daemon
  /// stopped answering.
  public var sinceMS: Int64 = 0
  /// Whether the state is the agent's own report rather than what Zeno read off its screen.
  public var reported = false
  /// Whether Zeno's rules have stopped reading this agent's screen.
  public var unreadable = false
  /// How much of its context window is in use, from 0 to 100, when it has said.
  public var contextUsed: Float?
  public var subagents = 0
  public var model = ""
  /// The reasoning effort its model runs at, as its harness names it, empty when it has not said.
  public var effort = ""
  public var costUSD: Double?
  /// What it ended its turn to wait on, empty when it is waiting on nothing.
  public var waiting = ""
  /// How the pane's agent ended, while `state` is `crashed`: the signal's name (`SIGSEGV`), or
  /// `exit 3` for a status of its own. Empty otherwise.
  public var crash = ""
  /// Whether the pane closes once its agent rests (`zeno pane close --after-turn`).
  public var closesAfterTurn = false
  /// The crash report the system wrote for it, when its daemon found one.
  public var crashReport = ""
  public var progress: Progress?
  /// A program in the pane rang the bell and nobody has looked at the pane since.
  public var rang = false
  /// `reporting`, `silent` (an adapter Zeno ships is not reporting), `none` (its harness has
  /// no adapter), or empty while there is nothing to say yet.
  public var adapter = ""
  /// Set while the pane's program has stopped reading its input, agent or not.
  public var unreadInput: UnreadInput?
  /// What the pane's agent is doing while the pane reads `blocked` because its type asks the
  /// person; nil while its type asks nothing.
  public var stateUnderQuestion: String?
  /// Whether the core would mark it unread: an agent it paints idle.
  public var markableUnread = false

  public init(state: String) {
    self.state = state
  }

  public init(stringLiteral state: String) {
    self.init(state: state)
  }

  init(_ changed: Zeno_PaneStateChanged) {
    self.init(state: changed.state)
    lastState = changed.lastState
    sinceMS = changed.stateSinceMs
    reported = changed.reported
    unreadable = changed.unreadable
    rang = changed.rang
    adapter = changed.adapter
    markableUnread = changed.markableUnread
    decorations = changed.decorations
    let programs = changed.programStatus
    displayProgramStatusID = programs.hasDisplayID ? programs.displayID : nil
    programStatus = programs.records.map {
      ProgramStatus(
        id: $0.id, state: $0.state.label, kind: $0.kind.label,
        progressPercent: $0.hasProgressPercent ? $0.progressPercent : nil, app: $0.app,
        title: $0.title, message: $0.message, sinceMS: $0.sinceMs)
    }
    if changed.hasFacts {
      let facts = changed.facts
      contextUsed = facts.hasContextUsed ? facts.contextUsed : nil
      subagents = Int(facts.subagents)
      model = facts.model
      effort = facts.effort
      costUSD = facts.hasCostUsd ? facts.costUsd : nil
      waiting = facts.waiting
    }
    closesAfterTurn = changed.episodes.closesAfterTurn
    if changed.episodes.hasCrash {
      let crashed = changed.episodes.crash
      crash = crashed.signal.isEmpty ? "exit \(crashed.exitStatus)" : crashed.signal
      crashReport = crashed.reportPath
    }
    if changed.hasUnreadInput {
      let unread = changed.unreadInput
      unreadInput = UnreadInput(
        bytes: Int(unread.bytes), sinceMS: unread.sinceMs, program: unread.program,
        pid: Int(unread.pid))
    }
    if changed.hasAsks { stateUnderQuestion = changed.asks.agentState }
    if changed.hasProgress {
      progress = Progress(
        state: changed.progress.state,
        percent: changed.progress.hasPercent ? Int(changed.progress.percent) : nil)
    }
  }
}
