import AppKit

/// The panes floating above a tab's tiles, or above whichever tab a window shows: where each is
/// drawn, which is in front, and the drag that moves or resizes one.
///
/// Not a view: a float's view stays where a tile's is and only its place in the order changes, so
/// that a pane being floated or tiled keeps the keyboard and whatever is half typed into it.
@MainActor
final class FloatingLayer {
  /// The floats drawn here, from the back. A minimized one is not among them.
  private(set) var floats: [FloatingPane] = []

  /// What the floats are laid out in, and what a drag is measured in.
  weak var area: NSView?

  /// Asks for a float's new bounds, as fractions of the area, and hears why not when refused.
  var onBounds: ((PaneKey, CGRect, @escaping @MainActor @Sendable (String?) -> Void) -> Void)?

  var refused: (String, String) -> Void = { _, _ in }

  private var drag: FloatingDrag?

  /// Takes the floats to draw. A drag of a pane that no longer floats here ends.
  func show(_ floats: [FloatingPane]) {
    if let drag, !floats.contains(where: { $0.key == drag.pane }) { self.drag = nil }
    self.floats = floats
  }

  func cancelDrag() {
    drag = nil
  }

  /// Where a drag has a float for now, or where the float says.
  func frame(of float: FloatingPane, in bounds: CGRect) -> CGRect {
    if let drag, drag.pane == float.key { return drag.preview }
    return float.frame(in: bounds)
  }

  func track(pane: PaneKey, event: NSEvent, phase: FloatingDragPhase, edges: FloatEdges) {
    guard let view = self.area else { return }
    let at = view.convert(event.locationInWindow, from: nil)
    let area = view.bounds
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
      view.needsLayout = true
      return
    }
    drag.preview = edges.adjusted(
      drag.frame, dx: at.x - drag.start.x, dy: at.y - drag.start.y, in: area)
    self.drag = drag
    view.needsLayout = true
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
      self.area?.needsLayout = true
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
