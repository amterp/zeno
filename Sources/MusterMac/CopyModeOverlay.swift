import AppKit
import MusterRenderer

/// Selection range returned by the core copy-mode engine in screen coordinates.
public struct CopyModeSelection: Equatable, Sendable {
  public let startRow: UInt64
  public let startCol: UInt16
  public let endRow: UInt64
  public let endCol: UInt16
  public let rectangle: Bool
}

/// Rendered state and surface actions returned by one copy-mode step.
public struct CopyModeEffect: Equatable, Sendable {
  public let active: Bool
  public let cursorScreenRow: UInt64
  public let cursorCol: UInt16
  public let cursorWide: Bool
  public let viewportTopRow: UInt64
  public let totalRows: UInt64
  public let modeLabel: String
  public let selection: CopyModeSelection?
  public let clearSelection: Bool
  public let scrollToRow: UInt64?
  public let copySelection: Bool
  public let openFind: Bool

  init(_ wire: Muster_CopyModeEffect) {
    self.active = wire.active
    self.cursorScreenRow = wire.cursorScreenRow
    self.cursorCol = UInt16(clamping: wire.cursorCol)
    self.cursorWide = wire.cursorWide
    self.viewportTopRow = wire.viewportTopRow
    self.totalRows = wire.totalRows
    self.modeLabel = wire.modeLabel
    self.selection =
      wire.hasSelection
      ? CopyModeSelection(
        startRow: wire.selection.startRow,
        startCol: UInt16(clamping: wire.selection.startCol),
        endRow: wire.selection.endRow,
        endCol: UInt16(clamping: wire.selection.endCol),
        rectangle: wire.selection.rectangle)
      : nil
    self.clearSelection = wire.clearSelection_p
    self.scrollToRow = wire.hasScrollToRow ? wire.scrollToRow : nil
    self.copySelection = wire.copySelection
    self.openFind = wire.openFind
  }
}

enum CopyModeStepResult: Equatable {
  case needRow(UInt64)
  case effect(CopyModeEffect)
}

/// Draws the keyboard copy-mode cursor and status pill over a terminal surface.
///
/// Transparent to mouse events so pointer clicks and drags continue to reach the view below.
@MainActor
final class CopyModeOverlay: NSView {
  private let cursorLayer = CALayer()
  private let pill = NSView(frame: .zero)
  private let pillLabel = NSTextField(labelWithString: "")

  private var effect: CopyModeEffect?
  private var cellSize: (width: CGFloat, height: CGFloat)?
  private var surfacePadding: CGFloat = 2
  private var surfaceRows: UInt16 = 0

  override var isFlipped: Bool { true }

  override init(frame: NSRect) {
    super.init(frame: frame)
    isHidden = true
    wantsLayer = true
    layer?.actions = ["bounds": NSNull(), "position": NSNull()]
    cursorLayer.actions = [
      "bounds": NSNull(), "position": NSNull(), "hidden": NSNull(),
      "backgroundColor": NSNull(), "borderColor": NSNull(),
    ]
    cursorLayer.borderWidth = 1.5
    cursorLayer.cornerRadius = 1.5
    cursorLayer.isHidden = true
    layer?.addSublayer(cursorLayer)

    pill.wantsLayer = true
    pill.layer?.cornerRadius = 4
    pill.layer?.borderWidth = 1
    pillLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .semibold)
    pillLabel.lineBreakMode = .byTruncatingTail
    pill.addSubview(pillLabel)
    addSubview(pill)
    applyColors()
  }

  required init?(coder: NSCoder) {
    fatalError("muster builds its views in code")
  }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  var isShowing: Bool { !isHidden }
  var cursorFrame: CGRect? { cursorLayer.isHidden ? nil : cursorLayer.frame }
  var pillText: String { pillLabel.stringValue }

  func update(
    effect: CopyModeEffect?,
    cellSize: (width: CGFloat, height: CGFloat)?,
    padding: CGFloat,
    rows: UInt16
  ) {
    self.effect = effect
    self.cellSize = cellSize
    self.surfacePadding = padding
    self.surfaceRows = rows
    guard let effect, effect.active else {
      isHidden = true
      cursorLayer.isHidden = true
      return
    }
    isHidden = false
    let total = max(UInt64(1), effect.totalRows)
    let line = min(effect.cursorScreenRow + 1, total)
    pillLabel.stringValue = "\(effect.modeLabel)  \(line)/\(total)"
    applyColors()
    needsLayout = true
    layoutSubtreeIfNeeded()
  }

  func recolor() {
    applyColors()
  }

  private func applyColors() {
    let accent = PaneAppearance.focusColor
    cursorLayer.backgroundColor = accent.withAlphaComponent(0.55).cgColor
    cursorLayer.borderColor = accent.cgColor
    pill.layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.92).cgColor
    pill.layer?.borderColor = accent.withAlphaComponent(0.75).cgColor
    pillLabel.textColor = .labelColor
  }

  override func layout() {
    super.layout()
    guard let effect, effect.active else {
      cursorLayer.isHidden = true
      return
    }
    if let cellSize, cellSize.width > 0, cellSize.height > 0, surfaceRows > 0 {
      let vpTop = effect.viewportTopRow
      let vpEnd = vpTop &+ UInt64(surfaceRows)
      if effect.cursorScreenRow >= vpTop && effect.cursorScreenRow < vpEnd {
        let visRow = CGFloat(effect.cursorScreenRow - vpTop)
        let x = surfacePadding + CGFloat(effect.cursorCol) * cellSize.width
        let y = surfacePadding + visRow * cellSize.height
        let width = cellSize.width * (effect.cursorWide ? 2 : 1)
        cursorLayer.frame = CGRect(x: x, y: y, width: width, height: cellSize.height)
        cursorLayer.isHidden = false
      } else {
        cursorLayer.isHidden = true
      }
    } else {
      cursorLayer.isHidden = true
    }

    pillLabel.sizeToFit()
    let padX: CGFloat = 7
    let padY: CGFloat = 3
    let pillW = pillLabel.frame.width + padX * 2
    let pillH = pillLabel.frame.height + padY * 2
    let margin: CGFloat = 8
    pill.frame = CGRect(
      x: max(margin, bounds.width - pillW - margin),
      y: max(margin, bounds.height - pillH - margin),
      width: pillW,
      height: pillH)
    pillLabel.frame = CGRect(
      x: padX, y: padY, width: pillLabel.frame.width, height: pillLabel.frame.height)
  }
}
