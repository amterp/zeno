import AppKit

@testable import ZenoMac

/// Places overlay cards the way the core does (`crates/zeno-core/src/overlay/layout.rs`), with its
/// default limits: cards beside a target on the side with the most room, and stacks of cards in a
/// corner that fold once they take too much of the window.
@MainActor
struct MapOverlayPlacer {
  private struct Item {
    let id: String
    let target: String
    let layer: Int
    let sequence: UInt64
    let placement: Zeno_OverlayCardView.OneOf_Placement?
    let emphasis: Zeno_OverlayCardEmphasis
    let hasContent: Bool

    var isBeside: Bool { if case .beside = placement { true } else { false } }
    var isMessage: Bool { layer == Zeno_OverlayLayer.messages.rawValue }
  }

  private struct Stack {
    var cursor: CGFloat = 0
    var hidden: UInt32 = 0
    var end: CGFloat = 0
    var widest: CGFloat = 120
    var isEmpty = true
  }

  private struct Side {
    let side: Zeno_OverlayCardSide
    let rect: CGRect
    let room: CGFloat
  }

  private static let gapPt: CGFloat = 8
  private static let messagesInsetPt = 8.0

  private let asked: Zeno_LayoutOverlays
  private let safe: CGRect
  private let items: [Item]
  private var taken: [(rect: CGRect, layer: Int)] = []
  private var coveredPt2: CGFloat = 0
  private var layout = Zeno_OverlayLayout()

  /// The banner each target that is a message stands for, by the target's id.
  private let banners: [String: String]

  static func place(
    _ asked: Zeno_LayoutOverlays, cards: [Zeno_OverlayCardView],
    targets: [Zeno_OverlayTarget] = []
  ) -> Zeno_OverlayLayout {
    var placer = MapOverlayPlacer(asked: asked, cards: cards, targets: targets)
    return placer.run()
  }

  private init(
    asked: Zeno_LayoutOverlays, cards: [Zeno_OverlayCardView], targets: [Zeno_OverlayTarget]
  ) {
    self.asked = asked
    banners = Dictionary(
      uniqueKeysWithValues: targets.filter { $0.role == .message }.map {
        ($0.id, "msg.\($0.daemonID)/\($0.group)#\($0.number)")
      })
    safe = OverlayGeometry.rect(asked.safeRect)
    let messages = asked.messageCards.enumerated().map { index, id in
      var inside = Zeno_OverlayInside()
      inside.position = .topRight
      inside.insetPt = Self.messagesInsetPt
      return Item(
        id: id, target: "window", layer: Zeno_OverlayLayer.messages.rawValue,
        sequence: UInt64(1000 - index), placement: .inside(inside), emphasis: .none,
        hasContent: true)
    }
    let plugins = cards.map {
      Item(
        id: $0.id, target: $0.target, layer: $0.layer.rawValue, sequence: $0.sequence,
        placement: $0.placement, emphasis: $0.emphasis, hasContent: $0.hasContent)
    }
    items = (messages + plugins).sorted {
      ($0.layer, $0.isBeside ? 0 : 1, UInt64.max - $0.sequence)
        < ($1.layer, $1.isBeside ? 0 : 1, UInt64.max - $1.sequence)
    }
    layout.revision = asked.revision
    layout.layoutEpoch = asked.layoutEpoch
    taken = asked.reserved.map { (OverlayGeometry.rect($0.rect), $0.layer.rawValue) }
  }

  private mutating func run() -> Zeno_OverlayLayout {
    var stacks: [String: (item: Item, stack: Stack)] = [:]
    for item in items {
      guard let target = rect(of: item.target) else { continue }
      switch item.placement {
      case .beside(let beside): attach(item, to: target, beside)
      case .inside(let inside):
        let name = "\(item.target)#\(inside.position.rawValue)"
        var stack = stacks[name]?.stack ?? Stack()
        stackUp(
          item, in: target, inside, &stack, expanded: asked.expandedStacks.contains(name))
        stacks[name] = (stacks[name]?.item ?? item, stack)
      case nil: continue
      }
    }
    for (name, entry) in stacks
    where entry.stack.hidden > 0 || asked.expandedStacks.contains(name) {
      fold(name, entry.item, entry.stack)
    }
    return layout
  }

  private func rect(of target: String) -> CGRect? {
    if let banner = banners[target],
      let shown = layout.placements.first(where: { $0.id == banner && $0.hasRect })
    {
      return OverlayGeometry.rect(shown.rect)
    }
    guard let found = asked.targets.first(where: { $0.id == target }) else {
      return target == "window" ? safe : nil
    }
    return found.hasVisibleRect ? OverlayGeometry.rect(found.visibleRect) : nil
  }

  private func size(of item: Item) -> CGSize {
    let measured = asked.measured.first { $0.id == item.id }
    return CGSize(width: measured?.widthPt ?? 0, height: measured?.heightPt ?? 0)
  }

  private func isClear(_ rect: CGRect, _ layer: Int) -> Bool {
    taken.allSatisfy { $0.layer > layer || $0.rect.intersection(rect).isEmpty }
  }

  /// Takes the room, unless plugins would then cover more than a quarter of the window.
  private mutating func take(_ rect: CGRect, for item: Item) -> Bool {
    let area = rect.width * rect.height
    let budget = safe.width * safe.height * 0.25
    guard item.isMessage || coveredPt2 + area <= budget else { return false }
    coveredPt2 += area
    taken.append((rect, item.layer))
    return true
  }

  // MARK: Beside a target

  private mutating func attach(_ item: Item, to target: CGRect, _ beside: Zeno_OverlayBeside) {
    var placement = Zeno_OverlayPlacement()
    placement.id = item.id
    placement.presentation = .shown
    if item.emphasis == .ring { placement.ring = OverlayGeometry.wire(target) }
    if item.hasContent {
      let sides = sides(of: target, size(of: item), CGFloat(beside.gapPt), item.layer)
      guard let chosen = choose(beside.side, from: sides, clearOf: paneBody(of: item.target)),
        take(chosen.rect, for: item)
      else {
        placement.presentation = .suspended
        placement.suspendedBecause = .covered
        placement.clearRing()
        layout.placements.append(placement)
        return
      }
      placement.rect = OverlayGeometry.wire(chosen.rect)
      placement.side = chosen.side
      let tip = Self.tip(of: target, chosen)
      placement.arrowTip = .with { ($0.xPt, $0.yPt) = (tip.x, tip.y) }
    }
    layout.placements.append(placement)
    if item.emphasis == .spotlight, !layout.hasSpotlight {
      layout.spotlight.card = item.id
      layout.spotlight.cutout = OverlayGeometry.wire(target.insetBy(dx: -3, dy: -3))
    }
  }

  private func paneBody(of target: String) -> CGRect? {
    asked.targets.first { $0.id == target && $0.hasPaneBodyRect }
      .map { OverlayGeometry.rect($0.paneBodyRect) }
  }

  private func choose(
    _ wanted: Zeno_OverlayCardSide, from sides: [Side], clearOf body: CGRect?
  ) -> Side? {
    let roomiest = { (sides: [Side]) in sides.max { $0.room < $1.room } }
    if wanted == .auto {
      let clear = sides.filter { side in body.map { $0.intersection(side.rect).isEmpty } ?? true }
      return roomiest(clear) ?? roomiest(sides)
    }
    let opposite: [Zeno_OverlayCardSide: Zeno_OverlayCardSide] = [
      .above: .below, .below: .above, .left: .right, .right: .left,
    ]
    return sides.first { $0.side == wanted } ?? sides.first { $0.side == opposite[wanted] }
      ?? roomiest(sides)
  }

  private func sides(of target: CGRect, _ size: CGSize, _ gap: CGFloat, _ layer: Int) -> [Side] {
    let order: [Zeno_OverlayCardSide] = [.below, .above, .right, .left]
    return order.compactMap { side -> Side? in
      let isVertical = side == .above || side == .below
      let start: CGFloat =
        switch side {
        case .above: min(target.minY - gap - size.height, safe.maxY - size.height)
        case .below: max(target.maxY + gap, safe.minY)
        case .left: min(target.minX - gap - size.width, safe.maxX - size.width)
        default: max(target.maxX + gap, safe.minX)
        }
      let length = isVertical ? size.width : size.height
      let (low, high) = isVertical ? (target.minX, target.maxX) : (target.minY, target.maxY)
      let (floor, ceiling) = isVertical ? (safe.minX, safe.maxX) : (safe.minY, safe.maxY)
      let rects = [(low + high - length) / 2, low, high - length].compactMap { wanted -> CGRect? in
        let across = min(max(wanted, floor), max(ceiling - length, floor))
        guard across + length > low && across < high else { return nil }
        return CGRect(
          origin: isVertical ? CGPoint(x: across, y: start) : CGPoint(x: start, y: across),
          size: size)
      }
      guard let rect = rects.first(where: { safe.contains($0) && isClear($0, layer) }) else {
        return nil
      }
      let room: CGFloat =
        switch side {
        case .above: safe.width * (target.minY - gap - safe.minY)
        case .below: safe.width * (safe.maxY - target.maxY - gap)
        case .left: safe.height * (target.minX - gap - safe.minX)
        default: safe.height * (safe.maxX - target.maxX - gap)
        }
      return Side(side: side, rect: rect, room: room)
    }
  }

  private static func tip(of target: CGRect, _ chosen: Side) -> CGPoint {
    let card = chosen.rect
    let x = min(max(target.midX, card.minX + 10), card.maxX - 10)
    let y = min(max(target.midY, card.minY + 10), card.maxY - 10)
    return switch chosen.side {
    case .above: CGPoint(x: x, y: target.minY)
    case .below: CGPoint(x: x, y: target.maxY)
    case .left: CGPoint(x: target.minX, y: y)
    default: CGPoint(x: target.maxX, y: y)
    }
  }

  // MARK: Stacks

  private static func growsUp(_ position: Zeno_OverlayCardPosition) -> Bool {
    [.bottomLeft, .bottomCenter, .bottomRight].contains(position)
  }

  private static func isCentered(_ position: Zeno_OverlayCardPosition) -> Bool {
    [.centerLeft, .center, .centerRight].contains(position)
  }

  private static func minX(
    _ position: Zeno_OverlayCardPosition, _ interior: CGRect, _ width: CGFloat
  ) -> CGFloat {
    switch position {
    case .topLeft, .centerLeft, .bottomLeft: interior.minX
    case .topRight, .centerRight, .bottomRight: interior.maxX - width
    default: interior.midX - width / 2
    }
  }

  private mutating func stackUp(
    _ item: Item, in container: CGRect, _ inside: Zeno_OverlayInside, _ stack: inout Stack,
    expanded: Bool
  ) {
    let interior = container.intersection(safe).insetBy(dx: inside.insetPt, dy: inside.insetPt)
    let size = size(of: item)
    var placement = Zeno_OverlayPlacement()
    placement.id = item.id
    let foldReserve: CGFloat =
      Self.isCentered(inside.position) ? 2 * (28 + Self.gapPt) : 28 + Self.gapPt
    let budget =
      item.isMessage
      ? interior.height
      : expanded
        ? max(interior.height - foldReserve, 0)
        : container.height * 0.35
    let up = Self.growsUp(inside.position)
    let centered = Self.isCentered(inside.position)
    var cursor = stack.isEmpty ? 0 : stack.cursor + Self.gapPt
    func rect() -> CGRect {
      let y =
        centered
        ? interior.midY - size.height / 2 + cursor
        : up ? interior.maxY - cursor - size.height : interior.minY + cursor
      return CGRect(
        origin: CGPoint(x: Self.minX(inside.position, interior, size.width), y: y), size: size)
    }
    while let blocker = taken.first(where: {
      $0.layer <= item.layer && !$0.rect.intersection(rect()).isEmpty
    }) {
      cursor =
        (up ? interior.maxY - blocker.rect.minY : blocker.rect.maxY - interior.minY) + Self.gapPt
      if cursor > interior.height { break }
    }
    let placed = rect()
    let fits = cursor + size.height <= budget && interior.contains(placed) && stack.hidden == 0
    guard fits, take(placed, for: item) else {
      stack.hidden += 1
      placement.presentation = .folded
      layout.placements.append(placement)
      return
    }
    placement.presentation = .shown
    placement.rect = OverlayGeometry.wire(placed)
    layout.placements.append(placement)
    stack.cursor = cursor + size.height
    stack.end = up ? placed.minY : placed.maxY
    stack.widest = max(stack.widest, size.width)
    stack.isEmpty = false
  }

  private mutating func fold(_ name: String, _ first: Item, _ stack: Stack) {
    guard case .inside(let inside) = first.placement, let container = rect(of: first.target)
    else { return }
    let interior = container.intersection(safe).insetBy(dx: inside.insetPt, dy: inside.insetPt)
    let up = Self.growsUp(inside.position)
    let height: CGFloat = 28
    let y =
      up
      ? (stack.isEmpty ? interior.maxY : stack.end - Self.gapPt) - height
      : stack.isEmpty ? interior.minY : stack.end + Self.gapPt
    layout.folds.append(
      .with {
        $0.container = first.target
        $0.position = inside.position
        $0.hidden = stack.hidden
        $0.stack = name
        $0.rect = OverlayGeometry.wire(
          CGRect(
            x: Self.minX(inside.position, interior, stack.widest), y: y, width: stack.widest,
            height: height))
      })
  }
}
