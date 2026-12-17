import AppKit

/// One thing that went wrong in a canvas page's scripts, as the page's web view reported it.
/// Every string in it was chosen by the page, so it is shown as plain text and never read.
struct CanvasScriptError: Equatable, Hashable, Sendable {
  enum Kind: String, Sendable {
    /// A script that did not parse, and so never ran.
    case parse
    /// An exception no script caught.
    case exception
    /// A rejected Promise nothing handled.
    case rejection
    /// A `<script src>` that did not load.
    case load
  }

  var kind: Kind
  var message: String
  /// Where in `source`, counted from 1, or 0 when the web view did not say.
  var line: UInt32 = 0
  var column: UInt32 = 0
  /// The script's URL, or empty for the canvas's own document.
  var source = ""
}

/// The script errors of the page a canvas shows, oldest first, within what is kept of them:
/// the limits `zeno_core::canvas::ScriptErrors` holds a report to.
struct CanvasScriptErrors: Equatable, Sendable {
  static let mostErrors = 20
  static let mostMessageBytes = 1024
  static let mostSourceBytes = 2048

  private(set) var errors: [CanvasScriptError] = []
  /// The page had more errors than `errors` holds.
  private(set) var truncated = false

  /// Whether adding `error` changed anything: one that repeats an earlier error does not, and
  /// neither does one past the limit once that has been noted.
  mutating func add(_ error: CanvasScriptError) -> Bool {
    if errors.contains(error) { return false }
    if errors.count == Self.mostErrors {
      if truncated { return false }
      truncated = true
      return true
    }
    errors.append(error)
    return true
  }

  /// `text` cut to at most `bytes` of UTF-8, at a character's edge.
  static func cut(_ text: String, toBytes bytes: Int) -> String {
    guard text.utf8.count > bytes else { return text }
    var kept = String.UnicodeScalarView()
    var used = 0
    for scalar in text.unicodeScalars {
      used += UTF8.width(scalar)
      if used > bytes { break }
      kept.append(scalar)
    }
    return String(kept)
  }
}

/// Says over a canvas's page that its scripts failed: how many errors, and the first. It is a
/// view of Zeno's own beside the web view, so nothing a page does can draw it or hide it.
@MainActor
final class CanvasErrorBanner: NSView {
  static let height: CGFloat = CanvasStrip.noticeHeight

  let label = NSTextField(labelWithString: "")
  let dismiss = NSButton(
    image: NSImage(systemSymbolName: "xmark", accessibilityDescription: "Dismiss") ?? NSImage(),
    target: nil, action: nil)
  var onDismiss: (() -> Void)?

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
    label.textColor = .labelColor
    label.lineBreakMode = .byTruncatingTail
    label.usesSingleLineMode = true
    // The words are a page's: selecting or following anything in them is not offered.
    label.allowsEditingTextAttributes = false
    label.isSelectable = false
    addSubview(label)
    dismiss.isBordered = false
    dismiss.imageScaling = .scaleProportionallyDown
    dismiss.toolTip = "Dismiss"
    dismiss.setAccessibilityLabel("Dismiss script errors")
    dismiss.target = self
    dismiss.action = #selector(dismissed)
    addSubview(dismiss)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  // Without this AppKit draws the view with `draw(_:)` and never asks for `updateLayer`.
  override var wantsUpdateLayer: Bool { true }

  override func updateLayer() {
    layer?.backgroundColor = NSColor.systemRed.withAlphaComponent(0.18).cgColor
  }

  override func layout() {
    super.layout()
    let side: CGFloat = 16
    dismiss.frame = NSRect(
      x: bounds.width - side - 6, y: (bounds.height - side) / 2, width: side, height: side)
    label.frame = NSRect(
      x: 8, y: (bounds.height - 16) / 2, width: max(0, dismiss.frame.minX - 14), height: 16)
  }

  func show(_ errors: CanvasScriptErrors) {
    label.stringValue = Self.summary(of: errors)
    label.toolTip = errors.errors.first.map { Self.oneLine($0.message) }
    setAccessibilityLabel(label.stringValue)
  }

  /// "3 script errors: SyntaxError: Unexpected token '}' (line 12)": how many, and the first.
  static func summary(of errors: CanvasScriptErrors) -> String {
    guard let first = errors.errors.first else { return "" }
    let count = errors.errors.count
    let counted =
      errors.truncated
      ? "\(count)+ script errors" : count == 1 ? "1 script error" : "\(count) script errors"
    var place: [String] = []
    if let name = URL(string: first.source)?.lastPathComponent, !name.isEmpty, name != "/" {
      place.append(oneLine(name))
    }
    if first.line > 0 { place.append("line \(first.line)") }
    let located = place.isEmpty ? "" : " (\(place.joined(separator: " ")))"
    return "\(counted): \(oneLine(first.message))\(located)"
  }

  /// A page's words as one line of plain text: a line break or control character in them
  /// would otherwise let a message push the count out of sight.
  static func oneLine(_ text: String) -> String {
    var spaced = String.UnicodeScalarView()
    for scalar in text.unicodeScalars {
      switch scalar.properties.generalCategory {
      case .control, .format, .lineSeparator, .paragraphSeparator: spaced.append(" ")
      default: spaced.append(scalar)
      }
    }
    return String(spaced).split(separator: " ").joined(separator: " ")
  }

  @objc private func dismissed() { onDismiss?() }
}
