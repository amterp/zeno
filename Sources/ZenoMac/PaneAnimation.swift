import AppKit

struct PaneAnimationSettings: Equatable {
  enum Style: Equatable {
    case push, bloom, instant
  }

  var style: Style = .push
  var pushMs: UInt32 = 200
  var bloomMs: UInt32 = 100

  init() {}

  init(_ settings: Zeno_PaneAnimationSettings) {
    style =
      switch settings.style {
      case .push, .UNRECOGNIZED: .push
      case .bloom: .bloom
      case .instant: .instant
      }
    pushMs = settings.pushMs
    bloomMs = settings.bloomMs
  }

  func timing(reduceMotion: Bool) -> PaneAnimationTiming? {
    let durationMs: UInt32 =
      switch style {
      case .push: pushMs
      case .bloom: bloomMs
      case .instant: 0
      }
    guard !reduceMotion, durationMs > 0 else { return nil }
    return PaneAnimationTiming(style: style, durationSeconds: Double(durationMs) / 1000)
  }
}

struct PaneAnimationTiming {
  let style: PaneAnimationSettings.Style
  let durationSeconds: TimeInterval

  func progress(at elapsedSeconds: TimeInterval) -> CGFloat {
    let remaining = 1 - min(1, max(0, elapsedSeconds / durationSeconds))
    let squared = remaining * remaining
    return CGFloat(1 - (style == .push ? squared * squared : squared * remaining))
  }
}

enum PaneAnimationAction: Equatable {
  case split(DropSide)
  case close(PaneKey)
  /// The panes already here go from where they are drawn to where the new layout has them: a
  /// resize, a zoom, a move, or a pane floated or tiled. `moved` is the pane the action was about,
  /// which is drawn over the others, and `side` is where it lands when it comes from another tab.
  case rearrange(moved: PaneKey? = nil, side: DropSide? = nil)

  init?(_ request: Zeno_Request) {
    switch request.payload {
    case .splitPane(let split) where split.hasFloating:
      self = .rearrange()
    case .splitPane(let split):
      guard let side = DropSide(rawValue: split.side) else { return nil }
      self = .split(side)
    case .closePane(let close):
      self = .close(PaneKey(daemon: close.daemonID, pane: close.paneID))
    case .resizePane, .zoomPane:
      self = .rearrange()
    case .arrangePane(let arrange):
      self = .rearrange(
        moved: PaneKey(daemon: arrange.daemonID, pane: arrange.paneID),
        side: DropSide(rawValue: arrange.side))
    case .setFloatingPane(let set):
      switch set.change {
      case .float, .tile: self = .rearrange(moved: PaneKey(daemon: set.daemonID, pane: set.paneID))
      default: return nil
      }
    case .runAction(let run) where Self.rearranging.contains(run.action):
      self = .rearrange(moved: PaneKey(daemon: run.daemonID, pane: run.pane))
    default:
      return nil
    }
  }

  private static let rearranging: Set<String> = [
    "core.zoom", "core.add_pane_to_zoom", "core.remove_pane_from_zoom", "core.unzoom_tab",
    "core.new_floating_pane", "core.float_pane", "core.float_pane_in_window", "core.tile_pane",
  ]
}

struct PaneLayoutEdit {
  enum Change {
    case split(PaneKey, beside: PaneKey, DropSide, parent: [Bool])
    case close(PaneKey, DropSide?, parent: [Bool]?)
    case rearrange(sameSplits: Bool)
  }

  let change: Change

  /// Matches requests to published layouts. A split inserts a parent at a leaf, and a close
  /// removes a leaf and promotes its sibling. Comparing paths keeps either from being mistaken
  /// for a layout that changed some other way meanwhile.
  init?(action: PaneAnimationAction, old: PaneTree?, new: PaneTree?, in area: CGRect) {
    let oldPaths = old?.tilePaths ?? [:]
    let newPaths = new?.tilePaths ?? [:]
    let oldDividers = old?.frames(in: area).dividers ?? []
    let newDividers = new?.frames(in: area).dividers ?? []

    switch action {
    case .split(let side):
      let added = Set(newPaths.keys).subtracting(oldPaths.keys)
      guard added.count == 1, let key = added.first, let path = newPaths[key],
        let second = path.last, second == side.isSecond,
        newPaths.count == oldPaths.count + 1
      else { return nil }
      let parent = Array(path.dropLast())
      guard newDividers.contains(where: { $0.path == parent && $0.axis == side.axis }),
        let beside = oldPaths.first(where: { $0.value == parent })?.key,
        oldPaths.allSatisfy({ key, path in
          newPaths[key] == (path == parent ? parent + [!second] : path)
        })
      else { return nil }
      change = .split(key, beside: beside, side, parent: parent)

    case .close(let key):
      guard let path = oldPaths[key], newPaths[key] == nil,
        newPaths.count + 1 == oldPaths.count
      else { return nil }
      guard let second = path.last else {
        change = .close(key, nil, parent: nil)
        return
      }
      let parent = Array(path.dropLast())
      let sibling = parent + [!second]
      guard let divider = oldDividers.first(where: { $0.path == parent }),
        newPaths.allSatisfy({ key, newPath in
          guard let oldPath = oldPaths[key] else { return false }
          return newPath
            == (oldPath.starts(with: sibling) ? parent + oldPath.dropFirst(sibling.count) : oldPath)
        })
      else { return nil }
      change = .close(key, DropSide(axis: divider.axis, second: second), parent: parent)

    case .rearrange:
      change = .rearrange(
        sameSplits: oldPaths == newPaths && oldDividers.count == newDividers.count
          && zip(oldDividers, newDividers).allSatisfy { old, new in
            old.path == new.path && old.axis == new.axis
          })
    }
  }

  init(closingFloat key: PaneKey) {
    change = .close(key, nil, parent: nil)
  }

  func previousDividerPath(for path: [Bool]) -> [Bool]? {
    switch change {
    case .split(_, _, _, let parent):
      return path == parent ? nil : path
    case .close(_, let side?, let parent?) where path.starts(with: parent):
      return parent + [!side.isSecond] + path.dropFirst(parent.count)
    case .rearrange(sameSplits: false):
      return nil
    default:
      return path
    }
  }
}

extension PaneTree {
  fileprivate var tilePaths: [PaneKey: [Bool]] {
    var paths: [PaneKey: [Bool]] = [:]
    addTilePaths(to: &paths, at: [])
    return paths
  }

  fileprivate func addTilePaths(to paths: inout [PaneKey: [Bool]], at path: [Bool]) {
    switch self {
    case .pane(let pane): paths[pane.key] = path
    case .unreachable(let pane): paths[pane.key] = path
    case .split(_, _, let first, let second):
      first.addTilePaths(to: &paths, at: path + [false])
      second.addTilePaths(to: &paths, at: path + [true])
    }
  }
}

extension DropSide {
  fileprivate var axis: SplitAxis {
    switch self {
    case .left, .right: .columns
    case .up, .down: .rows
    }
  }

  fileprivate var isSecond: Bool { self == .right || self == .down }

  fileprivate init(axis: SplitAxis, second: Bool) {
    self =
      switch (axis, second) {
      case (.columns, false): .left
      case (.columns, true): .right
      case (.rows, false): .up
      case (.rows, true): .down
      }
  }

  func collapsed(in frame: CGRect, keeping size: CGSize = .zero) -> CGRect {
    switch self {
    case .left:
      CGRect(x: frame.minX - size.width, y: frame.minY, width: size.width, height: frame.height)
    case .right:
      CGRect(x: frame.maxX, y: frame.minY, width: size.width, height: frame.height)
    case .up:
      CGRect(x: frame.minX, y: frame.minY - size.height, width: frame.width, height: size.height)
    case .down:
      CGRect(x: frame.minX, y: frame.maxY, width: frame.width, height: size.height)
    }
  }

  var dividerAnchor: CGPoint {
    switch self {
    case .left: CGPoint(x: 1, y: 0.5)
    case .right: CGPoint(x: 0, y: 0.5)
    case .up: CGPoint(x: 0.5, y: 1)
    case .down: CGPoint(x: 0.5, y: 0)
    }
  }

  func drawerOffset(for size: CGSize) -> CGPoint {
    switch self {
    case .left: CGPoint(x: -size.width, y: 0)
    case .up: CGPoint(x: 0, y: -size.height)
    case .right, .down: .zero
    }
  }
}

struct PaneAnimationFrame: Equatable {
  var rect: CGRect
  var opacity: CGFloat = 1
  var contentOrigin: CGPoint = .zero

  static func bloom(
    in rect: CGRect, anchor: CGPoint = CGPoint(x: 0.5, y: 0.5)
  ) -> PaneAnimationFrame {
    let missingWidth = rect.width * 0.04
    let missingHeight = rect.height * 0.04
    return PaneAnimationFrame(
      rect: CGRect(
        x: rect.minX + anchor.x * missingWidth, y: rect.minY + anchor.y * missingHeight,
        width: rect.width - missingWidth, height: rect.height - missingHeight),
      opacity: 0)
  }

  func interpolate(to other: PaneAnimationFrame, progress: CGFloat) -> PaneAnimationFrame {
    guard progress > 0 else { return self }
    guard progress < 1 else { return other }
    func between(_ start: CGFloat, _ end: CGFloat) -> CGFloat {
      start + (end - start) * progress
    }
    return PaneAnimationFrame(
      rect: CGRect(
        x: between(rect.minX, other.rect.minX), y: between(rect.minY, other.rect.minY),
        width: between(rect.width, other.rect.width),
        height: between(rect.height, other.rect.height)),
      opacity: between(opacity, other.opacity),
      contentOrigin: CGPoint(
        x: between(contentOrigin.x, other.contentOrigin.x),
        y: between(contentOrigin.y, other.contentOrigin.y)))
  }
}

/// Moving and clipping the parent leaves the terminal view at the size that the daemon will keep.
@MainActor
class PaneClipView: NSView {
  override var isFlipped: Bool { true }

  /// Under the pane while it floats, as a view of its own because this one clips. Whoever orders
  /// the panes puts it straight behind this view.
  private(set) var shadowView: PaneShadowView?

  var castsShadow = false {
    didSet {
      guard castsShadow != oldValue else { return }
      shadowView?.removeFromSuperview()
      shadowView = castsShadow ? PaneShadowView(frame: frame) : nil
    }
  }

  override init(frame: CGRect) {
    super.init(frame: frame)
    autoresizesSubviews = false
    clipsToBounds = true
    wantsLayer = true
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  /// Set on a pane drawn only until a motion ends, which is no longer one to click.
  var ignoresClicks = false

  override func hitTest(_ point: NSPoint) -> NSView? {
    guard !ignoresClicks else { return nil }
    let hit = super.hitTest(point)
    return hit === self ? nil : hit
  }

  func show(
    _ image: PaneAnimationFrame, scaledFrom size: CGSize? = nil, background: CGColor? = nil
  ) {
    if frame != image.rect { frame = image.rect }
    let visibleBounds = CGRect(origin: .zero, size: size ?? image.rect.size)
    if bounds != visibleBounds { bounds = visibleBounds }
    if alphaValue != image.opacity { alphaValue = image.opacity }
    shadowView?.frame = image.rect
    shadowView?.alphaValue = image.opacity
    if layer?.backgroundColor != background { layer?.backgroundColor = background }
    if let content = subviews.first, content.frame.origin != image.contentOrigin {
      content.setFrameOrigin(image.contentOrigin)
    }
  }

  var drawn: PaneAnimationFrame {
    PaneAnimationFrame(
      rect: frame, opacity: alphaValue, contentOrigin: subviews.first?.frame.origin ?? .zero)
  }
}

/// The shadow a floating pane casts, from a rectangle its pane covers.
@MainActor
final class PaneShadowView: NSView {
  override init(frame: CGRect) {
    super.init(frame: frame)
    wantsLayer = true
    // The view's shadow and not its layer's, which AppKit clears when light turns to dark or back.
    let cast = NSShadow()
    cast.shadowColor = NSColor.black.withAlphaComponent(0.45)
    cast.shadowBlurRadius = 9
    cast.shadowOffset = NSSize(width: 0, height: -3)
    shadow = cast
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  override var wantsUpdateLayer: Bool { true }

  override func updateLayer() {
    layer?.backgroundColor =
      ChromePalette.current(for: effectiveAppearance).pane.background.color.cgColor
  }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

@MainActor
final class DepartingPaneView: PaneClipView {
  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  init(snapshotOf pane: NSView) {
    super.init(frame: .zero)
    let content = NSView(frame: CGRect(origin: .zero, size: pane.bounds.size))
    content.wantsLayer = true
    if let layer = content.layer {
      layer.backgroundColor = pane.layer?.backgroundColor
      layer.borderColor = pane.layer?.borderColor
      layer.borderWidth = pane.layer?.borderWidth ?? 0
      if let bitmap = pane.bitmapImageRepForCachingDisplay(in: pane.bounds) {
        pane.cacheDisplay(in: pane.bounds, to: bitmap)
        layer.contents = bitmap.cgImage
      }
      // Ghostty paints into an IOSurface. AppKit's bitmap only captures the surrounding chrome.
      if let terminal = (pane as? PaneChrome)?.terminal,
        let source = terminal.layer, let image = source.contents
      {
        let pixels = CALayer()
        pixels.frame = pane.convert(terminal.bounds, from: terminal)
        pixels.contents = image
        pixels.contentsGravity = source.contentsGravity
        pixels.contentsScale = source.contentsScale
        layer.insertSublayer(pixels, at: 0)
      }
    }
    addSubview(content)
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }
}
