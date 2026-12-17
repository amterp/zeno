import AppKit

/// The panes floating above a tab's tiles, or above whichever tab a window shows: where each is
/// drawn, which is in front, and the drag that moves or resizes one.
///
/// It holds no surfaces. Its owner puts each float's view in it and says which view is whose;
/// this places them and follows the pointer.
@MainActor
final class FloatingLayer: NSView {
  /// The floats drawn here, from the back. A minimized one is not among them.
  private(set) var floats: [FloatingPane] = []

  /// The view drawn for a float: its pane's chrome, or its placeholder while it is unreachable.
  var view: (PaneKey) -> NSView? = { _ in nil }

  /// Asks for a float's new bounds, as fractions of this layer, and hears why not when refused.
  var onBounds: ((PaneKey, CGRect, @escaping @MainActor @Sendable (String?) -> Void) -> Void)?

  var refused: (String, String) -> Void = { _, _ in }
  var windowControlArea: CGRect = .zero

  private var drag: FloatingDrag?

  override var isFlipped: Bool { true }

  /// Only a float takes a click here, so the tiles underneath stay reachable between them.
  override func hitTest(_ point: NSPoint) -> NSView? {
    let hit = super.hitTest(point)
    return hit === self ? nil : hit
  }

  /// Takes the floats to draw. A drag of a pane that no longer floats here ends.
  func show(_ floats: [FloatingPane]) {
    if let drag, !floats.contains(where: { $0.key == drag.pane }) { self.drag = nil }
    self.floats = floats
  }

  func cancelDrag() {
    drag = nil
  }

  /// Puts each float's view in the order of the stack, once every one of them is in this layer.
  func restack() {
    let overlays = floats.compactMap { view($0.key) }
    guard !subviews.elementsEqual(overlays, by: { $0 === $1 }) else { return }
    for overlay in overlays {
      addSubview(overlay, positioned: .above, relativeTo: nil)
    }
  }

  override func layout() {
    super.layout()
    place()
  }

  /// Sizes each float's view: where a drag has it for now, or where the float says.
  func place() {
    for float in floats {
      let held = view(float.key)
      held?.frame =
        drag.flatMap { $0.pane == float.key ? $0.preview : nil } ?? float.frame(in: bounds)
      (held as? PaneChrome)?.windowControlArea = windowControlArea
      held?.needsLayout = true
    }
    onPlaced?()
  }

  /// Called after the floats are placed, a drag's every step included.
  var onPlaced: (() -> Void)?

  func track(pane: PaneKey, event: NSEvent, phase: FloatingDragPhase, edges: FloatEdges) {
    let at = convert(event.locationInWindow, from: nil)
    let area = bounds
    guard area.width > 0, area.height > 0 else { return }
    if phase == .start {
      guard let float = floats.first(where: { $0.key == pane }) else { return }
      let frame = float.frame(in: area)
      drag = FloatingDrag(pane: pane, area: area, start: at, frame: frame, preview: frame)
      return
    }
    guard var drag, !drag.committing, drag.pane == pane else { return }
    guard drag.area == area else {
      self.drag = nil
      needsLayout = true
      return
    }
    drag.preview = edges.adjusted(
      drag.frame, dx: at.x - drag.start.x, dy: at.y - drag.start.y, in: area)
    self.drag = drag
    needsLayout = true
    guard phase == .end else { return }
    guard drag.preview != drag.frame, let onBounds else {
      self.drag = nil
      return
    }
    drag.committing = true
    self.drag = drag
    let id = drag.id
    let rect = drag.preview
    let normalized = CGRect(
      x: (rect.minX - area.minX) / area.width, y: (rect.minY - area.minY) / area.height,
      width: rect.width / area.width, height: rect.height / area.height)
    onBounds(pane, normalized) { [weak self] why in
      guard let self, self.drag?.id == id else { return }
      self.drag = nil
      self.needsLayout = true
      if let why { self.refused("Could not move floating pane", why) }
    }
  }
}

enum FloatingDragPhase: Equatable {
  case start, move, end
}

private struct FloatingDrag {
  let id = UUID()
  let pane: PaneKey
  let area: CGRect
  let start: CGPoint
  let frame: CGRect
  var preview: CGRect
  var committing = false
}

struct FloatEdges: OptionSet {
  let rawValue: UInt8

  static let left = FloatEdges(rawValue: 1)
  static let right = FloatEdges(rawValue: 2)
  static let top = FloatEdges(rawValue: 4)
  static let bottom = FloatEdges(rawValue: 8)

  private static func grabWidthPoints(in bounds: CGRect) -> CGFloat {
    min(10, bounds.width / 4, bounds.height / 4)
  }

  static func hit(_ point: CGPoint, in bounds: CGRect, flipped: Bool) -> FloatEdges {
    guard bounds.contains(point) else { return [] }
    let grab = grabWidthPoints(in: bounds)
    var edges: FloatEdges = []
    if point.x - bounds.minX < grab { edges.insert(.left) }
    if bounds.maxX - point.x < grab { edges.insert(.right) }
    if point.y - bounds.minY < grab { edges.insert(flipped ? .top : .bottom) }
    if bounds.maxY - point.y < grab { edges.insert(flipped ? .bottom : .top) }
    return edges
  }

  static func trackingRects(in bounds: CGRect) -> [CGRect] {
    let grab = grabWidthPoints(in: bounds)
    guard grab > 0 else { return [] }
    let xs = [bounds.minX, bounds.minX + grab, bounds.maxX - grab, bounds.maxX]
    let ys = [bounds.minY, bounds.minY + grab, bounds.maxY - grab, bounds.maxY]
    var rects: [CGRect] = []
    for column in 0..<3 {
      for row in 0..<3 where column != 1 || row != 1 {
        rects.append(
          CGRect(
            x: xs[column], y: ys[row],
            width: xs[column + 1] - xs[column], height: ys[row + 1] - ys[row]))
      }
    }
    return rects
  }

  @MainActor var cursor: NSCursor? {
    switch self {
    case .left, .right: .resizeLeftRight
    case .top, .bottom: .resizeUpDown
    case [.top, .left]: .frameResize(position: .topLeft, directions: .all)
    case [.top, .right]: .frameResize(position: .topRight, directions: .all)
    case [.bottom, .left]: .frameResize(position: .bottomLeft, directions: .all)
    case [.bottom, .right]: .frameResize(position: .bottomRight, directions: .all)
    default: nil
    }
  }

  func adjusted(_ frame: CGRect, dx: CGFloat, dy: CGFloat, in area: CGRect) -> CGRect {
    func clamp(_ value: CGFloat, _ lower: CGFloat, _ upper: CGFloat) -> CGFloat {
      min(max(value, lower), upper)
    }
    if isEmpty {
      return CGRect(
        x: clamp(frame.minX + dx, area.minX, area.maxX - frame.width),
        y: clamp(frame.minY + dy, area.minY, area.maxY - frame.height),
        width: frame.width, height: frame.height)
    }
    let minWidth = min(120, frame.width)
    let minHeight = min(80, frame.height)
    let left =
      contains(.left)
      ? clamp(frame.minX + dx, area.minX, frame.maxX - minWidth) : frame.minX
    let right =
      contains(.right)
      ? clamp(frame.maxX + dx, left + minWidth, area.maxX) : frame.maxX
    let top =
      contains(.top)
      ? clamp(frame.minY + dy, area.minY, frame.maxY - minHeight) : frame.minY
    let bottom =
      contains(.bottom)
      ? clamp(frame.maxY + dy, top + minHeight, area.maxY) : frame.maxY
    return CGRect(x: left, y: top, width: right - left, height: bottom - top)
  }
}
