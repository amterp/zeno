import AppKit
import ZenoRenderer

@testable import ZenoMac

// What messages say, spelled the way the core would send it: a message's Markdown already parsed,
// and the banners and conversations that carry it.

/// Markdown as the core parses it.
enum MapMarkdown {
  /// A paragraph of text with `code`, **strong**, _emphasis_ and [links](https://example.com).
  static func text(_ source: String) -> Zeno_MarkdownBlock {
    .with { $0.paragraph = paragraph(source) }
  }

  static func bullets(_ items: String...) -> Zeno_MarkdownBlock { list(items, numbered: false) }

  static func steps(_ items: String...) -> Zeno_MarkdownBlock { list(items, numbered: true) }

  static func code(_ text: String, language: String = "") -> Zeno_MarkdownBlock {
    .with {
      $0.code.language = language
      $0.code.text = text
    }
  }

  static func table(_ rows: [[String]]) -> Zeno_MarkdownBlock {
    .with {
      $0.table.rows = rows.map { cells in .with { $0.cells = cells.map(paragraph) } }
    }
  }

  private static func list(_ items: [String], numbered: Bool) -> Zeno_MarkdownBlock {
    .with {
      $0.list.numbered = numbered
      $0.list.start = 1
      $0.list.items = items.map { item in .with { $0.blocks = [text(item)] } }
    }
  }

  private static func paragraph(_ source: String) -> Zeno_MarkdownParagraph {
    let marks = /`([^`]+)`|\*\*([^*]+)\*\*|\b_([^_]+)_\b|\[([^\]]+)\]\(([^)]+)\)/
    var runs: [Zeno_MarkdownRun] = []
    var rest = source[...]
    while let found = rest.firstMatch(of: marks) {
      let before = rest[..<found.range.lowerBound]
      if !before.isEmpty { runs.append(.with { $0.text = String(before) }) }
      runs.append(
        .with { run in
          if let code = found.1 { (run.text, run.code) = (String(code), true) }
          if let strong = found.2 { (run.text, run.strong) = (String(strong), true) }
          if let emphasis = found.3 { (run.text, run.emphasis) = (String(emphasis), true) }
          if let label = found.4, let link = found.5 {
            (run.text, run.link) = (String(label), String(link))
          }
        })
      rest = rest[found.range.upperBound...]
    }
    if !rest.isEmpty { runs.append(.with { $0.text = String(rest) }) }
    return .with { $0.runs = runs }
  }
}

/// A time of day on a day this many days before today, in milliseconds since the Unix epoch.
func mapTimeMs(_ hour: Int, _ minute: Int, _ second: Int = 12, daysAgo: Int = 0) -> UInt64 {
  let calendar = Calendar(identifier: .gregorian)
  let midnight = calendar.startOfDay(for: Date())
  let day = calendar.date(byAdding: .day, value: -daysAgo, to: midnight) ?? midnight
  let time = calendar.date(bySettingHour: hour, minute: minute, second: second, of: day) ?? day
  return UInt64(time.timeIntervalSince1970 * 1000)
}

/// A day this many days before today, as a thread's divider says it.
func mapDay(daysAgo: Int) -> String {
  String(
    BannerTime.exact(atMs: mapTimeMs(12, 0, daysAgo: daysAgo)).prefix(10))
}

/// What the core says when a post is refused, or its answer never comes.
enum MapSendFailure {
  static let refused = "devenv is not connected, so nothing was sent; it is reconnecting on its own"
  static let unanswered =
    "laptop did not answer (no answer came in time); it may still have done it, in which case the "
    + "group leaves the window's list of the human's groups"
  static let unknown =
    unanswered + ". It may have been posted; it was not sent again, since a second send could "
    + "post it twice. Open the conversation to see whether it landed."
}

let mapSendChord = Core.Binding(
  action: "send_message", key: "Enter", modifiers: ["super"], inTextField: true)
