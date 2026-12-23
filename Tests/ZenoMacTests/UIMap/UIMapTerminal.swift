import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

/// Colored text for a stand-in terminal, one entry a line.
@MainActor
struct MapScript {
  enum Ink {
    case text, dim, red, green, yellow, blue, magenta, cyan
  }

  struct Span {
    let text: String
    var ink = Ink.text
    var bold = false
  }

  var lines: [[Span]]

  init(_ lines: [[Span]]) { self.lines = lines }

  static func plain(_ text: String) -> [Span] { [Span(text: text)] }

  static func prompt(_ command: String) -> [Span] {
    [
      Span(text: "~/src/atlas", ink: .cyan, bold: true), Span(text: " on ", ink: .dim),
      Span(text: "main ", ink: .magenta), Span(text: "❯ ", ink: .green, bold: true),
      Span(text: command),
    ]
  }

  static let checkoutTests = MapScript([
    prompt("npm test -- checkout"),
    [Span(text: " RUN ", ink: .blue, bold: true), Span(text: " checkout/total.test.ts")],
    [Span(text: "  ✓ ", ink: .green), Span(text: "adds the total of an empty cart")],
    [Span(text: "  ✓ ", ink: .green), Span(text: "adds tax to the total")],
    [Span(text: "  ✗ ", ink: .red), Span(text: "rounds the total to whole cents")],
    [Span(text: "      expected ", ink: .dim), Span(text: "total 19.99", ink: .green)],
    [Span(text: "      received ", ink: .dim), Span(text: "total 19.98999", ink: .red)],
    plain(""),
    [Span(text: "      at ", ink: .dim), Span(text: "src/checkout/total.ts:41:17", ink: .cyan)],
    plain(""),
    [
      Span(text: "Tests  ", bold: true), Span(text: "1 failed", ink: .red),
      Span(text: ", 2 passed"),
    ],
    [Span(text: "Report ", bold: true), Span(text: "https://ci.example.com/atlas/runs/1842")],
    prompt(""),
  ])

  static let approval = MapScript([
    [Span(text: "> ", ink: .dim), Span(text: "Run the migration against the staging database")],
    plain(""),
    [
      Span(text: "⏺ ", ink: .green), Span(text: "Bash", bold: true),
      Span(text: "(npm run migrate)"),
    ],
    [Span(text: "  ⎿  ", ink: .dim), Span(text: "Waiting for your answer", ink: .dim)],
    plain(""),
    [Span(text: "Do you want to proceed?", bold: true)],
    [Span(text: "❯ 1. Yes", ink: .cyan)],
    plain("  2. Yes, and don't ask again for npm run migrate"),
    plain("  3. No, and tell the agent what to do differently"),
  ])

  static let crash = MapScript([
    [Span(text: "⏺ ", ink: .green), Span(text: "Read", bold: true), Span(text: "(src/cart.ts)")],
    [Span(text: "  ⎿  ", ink: .dim), Span(text: "Read 212 lines", ink: .dim)],
    plain(""),
    [Span(text: "Segmentation fault: 11", ink: .red, bold: true)],
    prompt(""),
  ])

  static let build = MapScript([
    prompt("cargo build --release"),
    [Span(text: "   Compiling ", ink: .green, bold: true), Span(text: "atlas-core v1.4.0")],
    [Span(text: "error[E0308]", ink: .red, bold: true), Span(text: ": mismatched types")],
    [Span(text: "  --> ", ink: .blue), Span(text: "core/src/cart.rs:88:14")],
    [Span(text: "error", ink: .red, bold: true), Span(text: ": could not compile `atlas-core`")],
    prompt(""),
  ])
}

/// A pane's surface that holds a script of text and answers what a real one is asked about it: the
/// grid, a search, and a selection. The harness's `MockTerminalSurface` answers none of these.
@MainActor
final class MapTerminalSurface: PaneSurface {
  static let cell = CGSize(width: 8, height: 16)

  let script: MapScript
  /// Rows of scrollback above the first line of the script.
  let rowsAbove: UInt64
  private let scale: CGFloat
  fileprivate weak var grid: MapTerminalView?
  fileprivate(set) var needle: String?
  fileprivate var match: Int?
  fileprivate var selection: CopyModeSelection?

  init(_ script: MapScript, rowsAbove: UInt64, scale: CGFloat) {
    self.script = script
    self.rowsAbove = rowsAbove
    self.scale = scale
  }

  var onSearch: (@MainActor (SearchReport) -> Void)?
  var onOpenLink: (@MainActor (OpenedLink) -> Void)?
  var onPointerShape: (@MainActor (PointerShape) -> Void)?
  var onHoverLink: (@MainActor (String?) -> Void)?
  var onCustomLinkHover: (@MainActor (CustomLinkMatch?) -> Void)?
  var onCustomLinkClick: (@MainActor (CustomLinkMatch) -> Void)?
  var onLinkRulesChanged: (@MainActor () -> Void)?
  var onPointerVisibility: (@MainActor (Bool) -> Void)?
  var onProcessExited: (@MainActor (Bool) -> Void)?
  var mouseCaptured: Bool { false }
  var linkRuleRevision: UInt64 { 0 }
  var cursorCell: NSRect { .zero }
  var selectedText: String? { nil }
  var cellPixelSize: (width: UInt32, height: UInt32)? {
    (UInt32(Self.cell.width * scale), UInt32(Self.cell.height * scale))
  }
  var textPixelSize: (width: UInt32, height: UInt32)? { nil }
  var padding: Double { 6 }

  func setSize(width: UInt32, height: UInt32) {}
  func setContentScale(_ scale: Double) {}
  func setDisplayID(_ id: CGDirectDisplayID) {}
  func setFocus(_ focused: Bool) {}
  func setOcclusion(visible: Bool) {}
  func setFontSizeOffset(_ points: Int32) -> [String] { [] }
  func pressKey(_ event: NSEvent, committed: String?, composing: Bool) {}
  func releaseKey(_ event: NSEvent) {}
  func changeModifiers(_ event: NSEvent) {}
  func mouseMoved(to point: NSPoint, modifiers: NSEvent.ModifierFlags) {}
  func refreshPointer(at point: NSPoint, modifiers: NSEvent.ModifierFlags) {}
  func linkMatch(at point: NSPoint) -> SurfaceLink? { nil }
  func mouseButton(
    _ number: Int, pressed: Bool, modifiers: NSEvent.ModifierFlags, at point: NSPoint?
  ) -> Bool { false }
  func scroll(dx: Double, dy: Double, precise: Bool, momentum: UInt32) {}
  func perform(_ action: SurfaceAction) -> [String] { [] }
  func setPreedit(_ text: String?) {}

  // MARK: Search

  func search(_ needle: String?) -> [String] {
    self.needle = needle
    match = nil
    grid?.needsDisplay = true
    if let needle, !needle.isEmpty { onSearch?(.total(matches(of: needle).count)) }
    return []
  }

  func navigateSearch(next: Bool) {
    guard let needle else { return }
    let count = matches(of: needle).count
    guard count > 0 else { return }
    match = match.map { ($0 + (next ? 1 : count - 1)) % count } ?? 0
    grid?.needsDisplay = true
    onSearch?(.selected(match))
  }

  fileprivate func matches(of needle: String) -> [(row: Int, column: Int)] {
    script.lines.enumerated().flatMap { row, spans in
      let text = spans.map(\.text).joined()
      var found: [(Int, Int)] = []
      var from = text.startIndex
      while let range = text.range(
        of: needle, options: .caseInsensitive, range: from..<text.endIndex)
      {
        found.append((row, text.distance(from: text.startIndex, to: range.lowerBound)))
        from = range.upperBound
      }
      return found
    }
  }

  // MARK: Copy mode

  func copyGridInfo() -> CopyGridInfo? {
    CopyGridInfo(
      cols: 100, rows: UInt16(script.lines.count),
      totalRows: rowsAbove + UInt64(script.lines.count), viewportTopRow: rowsAbove, rowsTrimmed: 0,
      cursorCol: 0, cursorRow: rowsAbove + UInt64(script.lines.count) - 1,
      isAlternateScreen: false)
  }

  func readRowCells(historyRow: UInt64, maxCols: Int) -> (codepoints: [UInt32], flags: [UInt8]) {
    guard historyRow >= rowsAbove, historyRow - rowsAbove < UInt64(script.lines.count) else {
      return ([], [])
    }
    let text = script.lines[Int(historyRow - rowsAbove)].map(\.text).joined()
    var codepoints = [UInt32](repeating: 0, count: maxCols)
    var flags = [UInt8](repeating: 0, count: maxCols)
    for (column, scalar) in text.unicodeScalars.prefix(maxCols).enumerated() {
      codepoints[column] = scalar.value
      flags[column] = 1
    }
    return (codepoints, flags)
  }

  func setSelection(
    startRow: UInt64, startCol: UInt16, endRow: UInt64, endCol: UInt16, rectangle: Bool
  ) -> Bool {
    selection = CopyModeSelection(
      startRow: startRow, startCol: startCol, endRow: endRow, endCol: endCol, rectangle: rectangle)
    grid?.needsDisplay = true
    return true
  }

  func clearSelection() {
    selection = nil
    grid?.needsDisplay = true
  }
}

/// Draws a `MapTerminalSurface`, on the grid of cells the surface reports.
@MainActor
final class MapTerminalView: NSView {
  private let surface: MapTerminalSurface
  private let palette: MockTerminalPalette

  init(frame: NSRect, surface: MapTerminalSurface, palette: MockTerminalPalette) {
    self.surface = surface
    self.palette = palette
    super.init(frame: frame)
    surface.grid = self
  }

  required init?(coder: NSCoder) { fatalError("built in code") }

  override var isFlipped: Bool { true }

  override func draw(_ dirtyRect: NSRect) {
    palette.background.setFill()
    bounds.fill()
    drawSelection()
    drawMatches()
    for (row, spans) in surface.script.lines.enumerated() {
      var column = 0
      for span in spans {
        let attributes: [NSAttributedString.Key: Any] = [
          .font: NSFont.monospacedSystemFont(ofSize: 12.5, weight: span.bold ? .bold : .regular),
          .foregroundColor: color(span.ink),
        ]
        for character in span.text {
          (String(character) as NSString).draw(
            at: frame(row: row, column: column).origin, withAttributes: attributes)
          column += 1
        }
      }
    }
  }

  private func frame(row: Int, column: Int, columns: Int = 1) -> CGRect {
    let cell = MapTerminalSurface.cell
    return CGRect(
      x: surface.padding + CGFloat(column) * cell.width,
      y: surface.padding + CGFloat(row) * cell.height,
      width: CGFloat(columns) * cell.width, height: cell.height)
  }

  private func drawMatches() {
    guard let needle = surface.needle, !needle.isEmpty else { return }
    for (index, found) in surface.matches(of: needle).enumerated() {
      palette.yellow.withAlphaComponent(index == surface.match ? 0.75 : 0.3).setFill()
      frame(row: found.row, column: found.column, columns: needle.count).fill(using: .sourceOver)
    }
  }

  private func drawSelection() {
    guard let selection = surface.selection else { return }
    palette.blue.withAlphaComponent(0.4).setFill()
    for row in surface.script.lines.indices {
      let screenRow = surface.rowsAbove + UInt64(row)
      guard (selection.startRow...selection.endRow).contains(screenRow) else { continue }
      let whole = Int(bounds.width / MapTerminalSurface.cell.width)
      let from =
        selection.rectangle || screenRow == selection.startRow ? Int(selection.startCol) : 0
      let to =
        selection.rectangle || screenRow == selection.endRow ? Int(selection.endCol) : whole
      frame(row: row, column: from, columns: max(1, to - from + 1)).fill(using: .sourceOver)
    }
  }

  private func color(_ ink: MapScript.Ink) -> NSColor {
    switch ink {
    case .text: palette.foreground
    case .dim: palette.dim
    case .red: palette.red
    case .green: palette.green
    case .yellow: palette.yellow
    case .blue: palette.blue
    case .magenta: palette.magenta
    case .cyan: palette.cyan
    }
  }
}

extension MapStage {
  /// Puts a script in a pane in place of the text `window(_:)` gave it.
  @discardableResult
  func show(_ script: MapScript, in chrome: PaneChrome, rowsAbove: UInt64 = 0) throws
    -> MapTerminalSurface
  {
    let terminal = try #require(chrome.terminal, "the pane is not a terminal")
    for old in terminal.descendants(MockTerminalView.self) { old.removeFromSuperview() }
    let surface = MapTerminalSurface(
      script, rowsAbove: rowsAbove, scale: terminal.window?.backingScaleFactor ?? 2)
    terminal.attach(surface, typeable: true)
    let grid = MapTerminalView(frame: terminal.bounds, surface: surface, palette: theme.palette)
    grid.autoresizingMask = [.width, .height]
    terminal.addSubview(grid, positioned: .below, relativeTo: nil)
    return surface
  }
}
