import AppKit
import Testing

@testable import ZenoMac

/// What the panes of the tour's practice tab show: empty shells, and the demo agent's transcript as
/// `plugins/tour/lib/demo.lua` draws it.
@MainActor
struct TourTerminal {
  private typealias Line = [MapScript.Span]
  private typealias Span = MapScript.Span

  private let columns: Int
  private var lines: [Line] = []

  static let shell = MapScript([
    [Span(text: "~ ", ink: .cyan, bold: true), Span(text: "❯", ink: .green, bold: true)]
  ])

  /// The transcript as it stands behind a card, or nil where no agent runs.
  static func demoAgent(behind card: TourCard, columns: Int, rows: Int) throws -> MapScript? {
    guard card.agent != nil else { return nil }
    let stages = [
      ["agents-starting"], ["agents"], ["agents-done", "helpers-starting"],
      ["helpers", "helpers-overdue"], ["helpers-replied", "canvas-opening"], ["canvas"],
      ["canvas-replied", "answer-starting"], ["answer", "answer-hidden"],
      ["answered", "programmable", "programmable-spotlight", "snippet", "snippet-run"],
    ]
    let stage = try #require(
      stages.firstIndex { $0.contains(card.name) }, "no transcript for the card \(card.name)")
    var terminal = TourTerminal(columns: columns)
    terminal.framed("demo, runs offline", title: "demo agent")
    if stage >= 1 { terminal.you("Audit the auth token refresh path and flag any risks") }
    if stage >= 2 {
      terminal.tool("Read", "src/auth/refresh.rs", "142 lines")
      terminal.tool("Search", "rotate_token in src/", "14 matches in 4 files")
      terminal.mark("!", .yellow, "1 risk: refresh tokens stay valid for 24h after rotation.")
      terminal.say("The 14 callers show no regressions, and 3 integration tests cover the TTL.")
      terminal.mark("✓", .green, "Done in 6s", bold: false)
    }
    if stage >= 3 {
      terminal.you("Get the TTL tests double-checked")
      terminal.tool("Helper", "ember", "started, hidden and quiet")
      terminal.tool("Message", "to ember", "Double-check the 3 TTL tests")
      terminal.say("Waiting for ember. Its reply will wake me.", .dim)
    }
    if stage >= 4 {
      terminal.woken(by: "ember", "All 3 integration tests cover the 12h TTL cleanly.")
      terminal.mark("✓", .green, "Confirmed by ember", bold: false)
    }
    if stage >= 5 {
      terminal.lines.append([])
      terminal.tool("Canvas", "cedar", "Auth Refresh Audit")
      terminal.say("Waiting for your choice in cedar.", .dim)
    }
    if stage >= 6 {
      terminal.woken(by: "cedar", "Apply 12h TTL")
      terminal.say("Got it. I will check with you before I change anything.")
    }
    if stage >= 7 {
      terminal.mark("?", .red, "Rotate token TTL from 24h to 12h?", ink: .text)
      terminal.say("Asked @human. Waiting for your answer.", .dim)
    }
    if stage >= 8 {
      terminal.you("Approve")
      terminal.tool("Edit", "src/auth/refresh.rs", "TTL set to 12h, 3 tests passing")
    }
    terminal.lines.append([])
    switch stage {
    case 1:
      terminal.lines.append([
        Span(text: "◑", ink: .cyan), Span(text: " Reading src/auth/refresh.rs "),
        Span(text: "1s", ink: .dim),
      ])
    case 7: break
    default: terminal.framed("> Give the agent a task")
    }
    return MapScript(terminal.lines.suffix(rows))
  }

  private init(columns: Int) { self.columns = columns }

  private mutating func framed(_ text: String, title: String? = nil) {
    let width = min(columns, 56)
    let titled = title.map { " \($0) " } ?? ""
    let isTitled = title != nil
    var top = [Span(text: isTitled ? "╭─" : "╭", ink: .dim)]
    if isTitled { top.append(Span(text: titled, bold: true)) }
    let rule = width - 2 - (isTitled ? titled.count + 1 : 0)
    top.append(Span(text: String(repeating: "─", count: max(0, rule)) + "╮", ink: .dim))
    lines.append(top)
    let inside = String(text.prefix(width - 4))
      .padding(toLength: width - 4, withPad: " ", startingAt: 0)
    lines.append([Span(text: "│ \(inside) │", ink: .dim)])
    lines.append([Span(text: "╰" + String(repeating: "─", count: width - 2) + "╯", ink: .dim)])
  }

  private mutating func you(_ text: String) {
    let bar = Span(text: "┃ ", ink: .cyan)
    lines.append([])
    wrapped(text, first: [bar], rest: [bar], .text, bold: true)
    lines.append([])
  }

  private mutating func tool(_ name: String, _ what: String, _ result: String) {
    wrapped(
      what, first: [Span(text: "● ", ink: .green), Span(text: name + " ", bold: true)],
      rest: [Span(text: "  ")], .text)
    wrapped(result, first: [Span(text: "  └ ", ink: .dim)], rest: [Span(text: "    ")], .dim)
  }

  private mutating func say(_ text: String, _ ink: MapScript.Ink = .text) {
    wrapped(text, first: [Span(text: "  ")], rest: [Span(text: "  ")], ink)
  }

  private mutating func mark(
    _ mark: String, _ color: MapScript.Ink, _ text: String, ink: MapScript.Ink? = nil,
    bold: Bool = true
  ) {
    lines.append([])
    wrapped(
      text, first: [Span(text: mark + " ", ink: color, bold: bold)], rest: [Span(text: "  ")],
      ink ?? color, bold: bold)
  }

  private mutating func woken(by name: String, _ text: String) {
    lines += [[], [Span(text: "◆ \(name)", ink: .magenta, bold: true)]]
    say(text)
  }

  private mutating func wrapped(
    _ text: String, first: Line, rest: Line, _ ink: MapScript.Ink, bold: Bool = false
  ) {
    var folded = [""]
    for word in text.split(separator: " ") {
      let last = folded[folded.count - 1]
      if !last.isEmpty, last.count + 1 + word.count > columns - 3 {
        folded.append(String(word))
      } else {
        folded[folded.count - 1] = last.isEmpty ? String(word) : "\(last) \(word)"
      }
    }
    for (at, line) in folded.enumerated() {
      lines.append((at == 0 ? first : rest) + [Span(text: line, ink: ink, bold: bold)])
    }
  }
}

extension MapStage {
  /// Puts what the tour's panes hold in the panes of its practice window.
  func fillPractice(_ card: TourCard, in shell: ZenoWindow) throws {
    let cell = MapTerminalSurface.cell
    let content = try #require(shell.window.contentView)
    content.layoutSubtreeIfNeeded()
    for chrome in content.descendants(PaneChrome.self) {
      guard let terminal = chrome.terminal else { continue }
      let size = terminal.bounds.size
      let isAgent = chrome.key == MapScene.key("maple")
      let transcript =
        isAgent
        ? try TourTerminal.demoAgent(
          behind: card, columns: Int((size.width - 12) / cell.width),
          rows: Int((size.height - 12) / cell.height)) : nil
      try show(transcript ?? TourTerminal.shell, in: chrome)
    }
  }
}
