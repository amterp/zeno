import AppKit

/// A copy between machines that has run for over a second.
public struct RunningCopy: Equatable, Sendable {
  public let id: String
  /// What is copied: `shot.png`, or `shot.png +2`.
  public let title: String
  /// The SSH machine at the other end.
  public let machine: String
  /// From 0 to 1, or nil while its size is not known.
  public let progress: Double?
  /// Nothing has moved for a while.
  public let stalled: Bool
  /// Quitting Zeno ends it.
  public let endsWithApp: Bool
}

/// The copies the core last said are running, for the whole app.
@MainActor
public enum Copies {
  static private(set) var running: [RunningCopy] = []
  /// The drops on panes whose files are being copied, from the moment they are dropped.
  static private(set) var drops = 0

  static func apply(_ copies: [RunningCopy]) {
    running = copies
    for window in Windows.all { window.apply(copies: copies) }
  }

  static func dropChanged(copying: Bool) { drops = max(0, drops + (copying ? 1 : -1)) }

  /// What to ask before quitting ends copies, or nil when it would end none. `asked` is how many
  /// copies this app has asked for, which `copies` leaves out for their first second.
  static func quitQuestion(_ copies: [RunningCopy], asked: Int) -> String? {
    let ending = copies.filter(\.endsWithApp)
    switch max(ending.count, asked) {
    case 0: return nil
    case 1: return "Quit and stop copying\(ending.first.map { " \($0.title)" } ?? "")?"
    case let count: return "Quit and stop \(count) copies?"
    }
  }

  /// Set once somebody has agreed to a quit that ends more than copies.
  static var quitAgreed = false

  /// Whether the app may quit now, having asked if a copy would end with it.
  ///
  /// A quit asked for by signal is not asked about: whoever sent it may not be at the screen.
  public static func mayQuit() -> Bool {
    FilePromises.withdraw()
    guard !TerminationSignal.arrived, !quitAgreed,
      let question = quitQuestion(running, asked: drops + FileFetches.count)
    else { return true }
    let alert = NSAlert()
    alert.messageText = question
    alert.addButton(withTitle: "Quit")
    alert.addButton(withTitle: "Cancel")
    return alert.runModal() == .alertFirstButtonReturn
  }
}

/// Running copies as a stack of rows, each with its name, machine, progress and a button that
/// cancels it.
@MainActor
final class CopiesView: NSView {
  private static let rowHeightPoints: CGFloat = 40

  var onCancel: ((String) -> Void)?
  private(set) var rows: [CopyRow] = []

  var heightPoints: CGFloat { CGFloat(rows.count) * Self.rowHeightPoints }

  override var intrinsicContentSize: NSSize {
    NSSize(width: NSView.noIntrinsicMetric, height: heightPoints)
  }

  override var isFlipped: Bool { true }

  func show(_ copies: [RunningCopy]) {
    // By id, so that a button somebody is pressing stays the same button while its copy moves.
    let shown = Dictionary(uniqueKeysWithValues: rows.map { ($0.copy.id, $0) })
    rows = copies.map { copy in
      let row = shown[copy.id] ?? CopyRow(copy)
      row.copy = copy
      row.onCancel = { [weak self] in self?.onCancel?(copy.id) }
      return row
    }
    let kept = Set(copies.map(\.id))
    for (id, row) in shown where !kept.contains(id) { row.removeFromSuperview() }
    for row in rows where row.superview == nil { addSubview(row) }
    isHidden = rows.isEmpty
    invalidateIntrinsicContentSize()
    needsLayout = true
  }

  override func layout() {
    super.layout()
    for (index, row) in rows.enumerated() {
      row.frame = CGRect(
        x: 0, y: CGFloat(index) * Self.rowHeightPoints, width: bounds.width,
        height: Self.rowHeightPoints)
    }
  }
}

@MainActor
final class CopyRow: NSView {
  private static let insetPoints: CGFloat = 10
  /// A label draws its text this far in from its own edge.
  private static let labelInsetPoints: CGFloat = 2
  private static let barPoints: CGFloat = 2

  var onCancel: (() -> Void)?
  var copy: RunningCopy { didSet { if copy != oldValue { show() } } }

  private let title = NSTextField(labelWithString: "")
  private let machine = NSTextField(labelWithString: "")
  private let stalled = NSTextField(labelWithString: "stalled")
  private let cancel = NSButton()
  private let track = CALayer()
  private let bar = CALayer()

  init(_ copy: RunningCopy) {
    self.copy = copy
    super.init(frame: .zero)
    wantsLayer = true
    let small = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)
    for label in [title, machine, stalled] {
      label.font = small
      addSubview(label)
    }
    title.lineBreakMode = .byTruncatingMiddle
    machine.lineBreakMode = .byTruncatingTail
    machine.textColor = .secondaryLabelColor
    stalled.textColor = .systemOrange

    cancel.title = "✕"
    cancel.isBordered = false
    cancel.font = small
    cancel.target = self
    cancel.action = #selector(cancelClicked)
    // The pane being typed in keeps the keyboard.
    cancel.refusesFirstResponder = true
    addSubview(cancel)
    layer?.addSublayer(track)
    layer?.addSublayer(bar)

    setAccessibilityElement(true)
    setAccessibilityRole(.group)
    show()
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override var isFlipped: Bool { true }

  private func show() {
    title.stringValue = copy.title
    title.toolTip = copy.title
    machine.stringValue = copy.machine
    stalled.isHidden = !copy.stalled
    cancel.setAccessibilityLabel("Cancel copying \(copy.title)")
    setAccessibilityLabel("Copying \(copy.title), \(copy.machine)")
    setAccessibilityValue(
      copy.stalled ? "stalled" : copy.progress.map { "\(Int($0 * 100))%" } ?? "")
    needsLayout = true
  }

  @objc private func cancelClicked() { onCancel?() }

  override func layout() {
    super.layout()
    let inset = Self.insetPoints
    let line = title.fittingSize.height
    let close = cancel.fittingSize
    cancel.frame = CGRect(
      x: bounds.width - close.width - inset / 2, y: 4 + (line - close.height) / 2,
      width: close.width, height: close.height)
    title.frame = CGRect(
      x: inset - Self.labelInsetPoints, y: 4,
      width: max(0, cancel.frame.minX - inset * 1.5), height: line)
    let note = stalled.isHidden ? 0 : stalled.fittingSize.width
    stalled.frame = CGRect(
      x: bounds.width - inset + Self.labelInsetPoints - note, y: title.frame.maxY, width: note,
      height: line)
    machine.frame = CGRect(
      x: title.frame.minX, y: title.frame.maxY, width: max(0, bounds.width - inset * 3 - note),
      height: line)

    let whole = CGRect(
      x: inset, y: bounds.height - Self.barPoints - 4, width: max(0, bounds.width - inset * 2),
      height: Self.barPoints)
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    track.frame = whole
    bar.frame = CGRect(
      x: whole.minX, y: whole.minY, width: whole.width * (copy.progress ?? 0),
      height: whole.height)
    CATransaction.commit()
    paint()
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    paint()
  }

  private func paint() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      track.backgroundColor = NSColor.separatorColor.cgColor
      bar.backgroundColor =
        (copy.stalled ? NSColor.systemOrange : NSColor.controlAccentColor).cgColor
    }
  }
}

/// The running copies over a window whose sidebar is not on screen.
@MainActor
final class FloatingCopiesView: NSView {
  static let widthPoints: CGFloat = 220
  let copies = CopiesView(frame: .zero)

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    layer?.cornerRadius = 8
    layer?.borderWidth = 1
    isHidden = true
    copies.translatesAutoresizingMaskIntoConstraints = false
    addSubview(copies)
    NSLayoutConstraint.activate([
      copies.leadingAnchor.constraint(equalTo: leadingAnchor),
      copies.trailingAnchor.constraint(equalTo: trailingAnchor),
      copies.topAnchor.constraint(equalTo: topAnchor, constant: 2),
      copies.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -2),
      widthAnchor.constraint(equalToConstant: Self.widthPoints),
    ])
    paint()
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    paint()
  }

  private func paint() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.94).cgColor
      layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.7).cgColor
    }
  }
}
