import AppKit

/// Where something an overlay names is on screen, in the core's terms: logical points in the
/// window's own coordinates, origin at the top left (`LayoutOverlays`).
///
/// Pure arithmetic over views and rects, so a test can check clipping and covering without a
/// window on screen.
@MainActor
enum OverlayGeometry {
  /// Where a target is, as the window found it.
  enum Place {
    /// Drawn by `view`, and only `rect` of it, in the view's own coordinates, when set: a sidebar
    /// row is a slice of its table, a match the cell under the pointer.
    case view(NSView, rect: CGRect? = nil, paneBody: NSView? = nil)
    /// Already measured in the root's coordinates, such as the window's safe area.
    case rect(CGRect)
    /// Not drawn, and why: never a last-known rect.
    case absent(Zeno_OverlayVisibility)
  }

  /// The visible part of `place` in `root`, after every clipping ancestor and `covers`, and how
  /// visible that is.
  static func geometry(
    id: String, of place: Place, in root: NSView, covers: [CGRect] = []
  ) -> Zeno_OverlayTargetGeometry {
    var geometry = Zeno_OverlayTargetGeometry()
    geometry.id = id
    let full: CGRect
    let clipped: CGRect?
    var paneBodyRect: CGRect?
    switch place {
    case .absent(let because):
      geometry.visibility = because
      return geometry
    case .rect(let rect):
      full = rect.standardized
      clipped = full.intersection(root.bounds).nonEmpty
    case .view(let view, let part, let paneBody):
      // The root is the overlay layer, a sibling of what it points at, so sharing its window is
      // what makes the two comparable.
      guard view.window != nil, view.window === root.window, !view.isHiddenOrHasHiddenAncestor
      else {
        geometry.visibility = .hidden
        return geometry
      }
      let local = part ?? view.bounds
      full = root.convert(local, from: view).standardized
      clipped =
        root.convert(local.intersection(view.visibleRect), from: view).standardized
        .intersection(root.bounds).nonEmpty
      if let paneBody {
        if paneBody === view && part == nil {
          paneBodyRect = clipped
        } else if !paneBody.isHiddenOrHasHiddenAncestor {
          let visible = paneBody.bounds.intersection(paneBody.visibleRect)
          paneBodyRect =
            root.convert(visible, from: paneBody).standardized
            .intersection(root.bounds).nonEmpty
        }
      }
    }
    guard let clipped else {
      geometry.visibility = .hidden
      return geometry
    }
    guard let shown = uncovered(clipped, by: covers) else {
      geometry.visibility = .covered
      return geometry
    }
    geometry.visibility = nearlyEqual(shown, full) ? .visible : .clipped
    geometry.visibleRect = wire(shown)
    if let paneBodyRect { geometry.paneBodyRect = wire(paneBodyRect) }
    return geometry
  }

  /// The biggest part of `rect` that none of `covers` overlaps, or nil when they hide all of it.
  ///
  /// One rectangle rather than the exact region, because the core places against a rectangle.
  /// Each cover splits every piece left into the strips above, below and beside it, so a part a
  /// later cover leaves alone is still found; only the largest few pieces are kept between
  /// covers, which bounds the work.
  static func uncovered(_ rect: CGRect, by covers: [CGRect]) -> CGRect? {
    let area = { (rect: CGRect) in rect.width * rect.height }
    var pieces = [rect]
    for cover in covers {
      pieces = pieces.flatMap { piece -> [CGRect] in
        let overlap = piece.intersection(cover)
        guard !overlap.isNull, overlap.width > 0, overlap.height > 0 else { return [piece] }
        return [
          CGRect(
            x: piece.minX, y: piece.minY, width: piece.width, height: overlap.minY - piece.minY),
          CGRect(
            x: piece.minX, y: overlap.maxY, width: piece.width, height: piece.maxY - overlap.maxY),
          CGRect(
            x: piece.minX, y: piece.minY, width: overlap.minX - piece.minX, height: piece.height),
          CGRect(
            x: overlap.maxX, y: piece.minY, width: piece.maxX - overlap.maxX, height: piece.height),
        ].filter { $0.width >= 1 && $0.height >= 1 }
      }
      pieces = Array(pieces.sorted { area($0) > area($1) }.prefix(8))
    }
    return pieces.first
  }

  /// The height of the tallest band of `rect` that reaches across it and that none of `taken`
  /// enters.
  static func tallestGap(in rect: CGRect, clearOf taken: [CGRect]) -> CGFloat {
    var tallest: CGFloat = 0
    var top = rect.minY
    for blocker in taken.compactMap({ $0.intersection(rect).nonEmpty }).sorted(by: {
      $0.minY < $1.minY
    }) {
      tallest = max(tallest, blocker.minY - top)
      top = max(top, blocker.maxY)
    }
    return max(tallest, rect.maxY - top)
  }

  static func reserved(_ rect: CGRect, for layer: Zeno_OverlayLayer) -> Zeno_OverlayReserved {
    var reserved = Zeno_OverlayReserved()
    reserved.rect = wire(rect)
    reserved.layer = layer
    return reserved
  }

  static func wire(_ rect: CGRect) -> Zeno_OverlayRect {
    var wired = Zeno_OverlayRect()
    wired.xPt = Double(rect.minX)
    wired.yPt = Double(rect.minY)
    wired.widthPt = Double(rect.width)
    wired.heightPt = Double(rect.height)
    return wired
  }

  static func rect(_ wired: Zeno_OverlayRect) -> CGRect {
    CGRect(x: wired.xPt, y: wired.yPt, width: wired.widthPt, height: wired.heightPt)
  }

  static func point(_ wired: Zeno_OverlayPoint) -> CGPoint {
    CGPoint(x: wired.xPt, y: wired.yPt)
  }

  private static func nearlyEqual(_ a: CGRect, _ b: CGRect) -> Bool {
    abs(a.minX - b.minX) < 0.5 && abs(a.minY - b.minY) < 0.5 && abs(a.width - b.width) < 0.5
      && abs(a.height - b.height) < 0.5
  }
}

extension CGRect {
  /// Nil for an empty or null rect, which is how "nothing of it shows" reads in an optional.
  fileprivate var nonEmpty: CGRect? {
    isNull || width <= 0 || height <= 0 ? nil : self
  }
}
