import AppKit

/// One emphasis ring, drawn just outside its target as a glint: a light that travels clockwise
/// around a faint rim and a soft glow in the theme's accent. With Reduce Motion there is no light,
/// and the rim and glow are a Luminous Halo held still.
///
/// The light is a pile of dashes of the outline, so it covers the same distance in the same time
/// on every side. A gradient turned about the middle would run faster along the far sides of a
/// wide target. Each dash starts a step nearer the tip than the one under it and is a step
/// further along the colors, and is thin enough to see through, so the colors run together with
/// no edge between them.
final class OverlayHaloLayer: CALayer {
  let glow = OutsideGlowLayer()
  /// The background-colored stroke under the rim, drawn only with Increase Contrast, which keeps
  /// the rim readable over a terminal's text.
  let backing = OverlayHaloLayer.stroke()
  let rim = OverlayHaloLayer.stroke()
  let light = (0..<dashCount).map { _ in OverlayHaloLayer.stroke() }
  private let lightGlows = (0..<glowGroups).map { _ in CALayer() }

  static let rimWidthPt: CGFloat = 1.5
  static let contrastRimWidthPt: CGFloat = 2.5
  static let contrastBackingWidthPt: CGFloat = 5.5
  static let travelKey = "zeno.halo.travel"
  static let speedPtPerSecond: CGFloat = 180
  static let lapSeconds: ClosedRange<CGFloat> = 2.6...6

  private static let cornerPt: CGFloat = 7
  private static let rimAlpha: CGFloat = 0.34
  private static let stillRimAlpha: CGFloat = 0.95
  private static let dashCount = 36
  private static let dashAlpha: CGFloat = 0.24
  /// How much of a lap the light covers, up to a length that still reads as a light.
  private static let lightOfLap: CGFloat = 0.24
  private static let longestLightPt: CGFloat = 220
  /// Where along the light its last dash starts, in 0 to 1. The rest is the short fade ahead.
  private static let tipAt: CGFloat = 0.86
  /// The front of the light glows, in this many groups of dashes, each with one glow in the color
  /// at its middle. A blur is most of what the light costs to draw, so there is not one a dash.
  private static let glowGroups = 3
  private static let glowingDashes = 15
  private static let lightGlowRadiusPt: CGFloat = 4
  private static let lightGlowOpacity: Float = 0.65
  /// How far from the target its glow can still be seen, which is as far as the layers reach.
  private static let reachPt: CGFloat = 26

  /// The lap the light is on: how long it is, and when a light that kept this lap's speed would
  /// have set off from the top left corner.
  private var lap: (lengthPt: CGFloat, seconds: CFTimeInterval, setOff: CFTimeInterval)?
  var now: () -> CFTimeInterval = CACurrentMediaTime

  override init() {
    super.init()
    masksToBounds = true
    actions = Self.still
    for layer in [glow, backing, rim] + light.dropLast(Self.glowingDashes) + lightGlows {
      addSublayer(layer)
    }
    for (index, dash) in light.suffix(Self.glowingDashes).enumerated() {
      lightGlows[index * Self.glowGroups / Self.glowingDashes].addSublayer(dash)
    }
    for group in lightGlows {
      group.actions = Self.still
      group.shadowOffset = .zero
      group.shadowRadius = Self.lightGlowRadiusPt
      group.shadowOpacity = Self.lightGlowOpacity
    }
  }

  override init(layer: Any) { super.init(layer: layer) }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  var isTraveling: Bool { light.allSatisfy { $0.animation(forKey: Self.travelKey) != nil } }

  /// Draws a ring around `ring`, a rect in a window of `bounds`. The light keeps its place on its
  /// lap when the ring is drawn again, moved or resized.
  func draw(
    _ ring: CGRect, within bounds: CGRect, look: PaneLook, colors: [RGB], increasedContrast: Bool,
    traveling: Bool
  ) {
    let rimWidth = increasedContrast ? Self.contrastRimWidthPt : Self.rimWidthPt
    // The widest stroke, so that a target at the window's edge keeps its whole rim.
    let widest = increasedContrast ? Self.contrastBackingWidthPt : Self.rimWidthPt
    let target = ring.intersection(bounds.insetBy(dx: widest, dy: widest))
    isHidden = target.isNull || target.isEmpty
    guard !isHidden else { return stopTraveling() }
    let accent = look.surface.accentText
    let path = Self.outline(target, grownPt: widest / 2)
    // Each layer's own coordinates are the window's, so that every path can be given in them.
    let area = target.insetBy(dx: -Self.reachPt, dy: -Self.reachPt).intersection(bounds)
    for layer in [self, glow, backing, rim] + lightGlows + light {
      layer.frame = area
      layer.bounds = area
    }
    if traveling {
      glow.draw(around: target, color: accent, spreadPt: 0, radiusPt: 7, opacity: 0.3)
    } else {
      glow.draw(around: target, color: accent, spreadPt: 2, radiusPt: 7, opacity: 0.35)
    }
    let rimAlpha =
      increasedContrast ? 1 : traveling ? Self.rimAlpha : Self.stillRimAlpha
    rim.path = path
    rim.lineWidth = rimWidth
    rim.strokeColor = accent.color.withAlphaComponent(rimAlpha).cgColor
    backing.isHidden = !increasedContrast
    backing.path = path
    backing.lineWidth = Self.contrastBackingWidthPt
    backing.strokeColor = look.surface.background.color.cgColor
    for layer in light + lightGlows { layer.isHidden = !traveling }
    guard traveling else { return stopTraveling() }
    drawLight(on: path, around: target, widthPt: rimWidth + 0.5, colors: colors)
  }

  private func drawLight(
    on path: CGPath, around target: CGRect, widthPt: CGFloat, colors: [RGB]
  ) {
    let lap = Self.lengthPt(around: target, grownPt: target.minX - path.boundingBoxOfPath.minX)
    let length = min(lap * Self.lightOfLap, Self.longestLightPt)
    let seconds = min(
      max(lap / Self.speedPtPerSecond, Self.lapSeconds.lowerBound), Self.lapSeconds.upperBound)
    let setsOff = !isTraveling || abs((self.lap?.lengthPt ?? 0) - lap) > 0.01
    var doneSeconds: CFTimeInterval = 0
    if setsOff {
      let now = now()
      if isTraveling, let before = self.lap {
        let laps = (now - before.setOff) / before.seconds
        doneSeconds = (laps - laps.rounded(.down)) * seconds
      }
      self.lap = (lap, Double(seconds), now - doneSeconds)
    }
    for (index, group) in lightGlows.enumerated() {
      let middle = (CGFloat(index) + 0.5) / CGFloat(Self.glowGroups)
      let glowing = CGFloat(Self.glowingDashes) / CGFloat(Self.dashCount)
      group.shadowColor = Self.color(1 - glowing * (1 - middle), colors).cgColor
    }
    for (index, dash) in light.enumerated() {
      let along = CGFloat(index) / CGFloat(Self.dashCount - 1)
      let start = length * Self.tipAt * along
      let end = length * (Self.tipAt + (1 - Self.tipAt) * along)
      let color = Self.color(along, colors)
      dash.path = path
      dash.lineWidth = widthPt
      dash.strokeColor = color.withAlphaComponent(Self.dashAlpha).cgColor
      dash.lineDashPattern = [end - start, lap - (end - start)].map { NSNumber(value: $0) }
      dash.lineDashPhase = -start
      guard setsOff else { continue }
      let travel = CABasicAnimation(keyPath: "lineDashPhase")
      travel.fromValue = -start
      travel.toValue = -start - lap
      travel.duration = seconds
      travel.timeOffset = doneSeconds
      travel.repeatCount = .infinity
      // A window that leaves the screen and comes back finds the light still traveling.
      travel.isRemovedOnCompletion = false
      dash.add(travel, forKey: Self.travelKey)
    }
  }

  private func stopTraveling() {
    lap = nil
    for dash in light { dash.removeAnimation(forKey: Self.travelKey) }
  }

  /// The light's colors from its tail to its tip: the theme's own hues, so each theme gets its own
  /// light. On a light background the tip stays colored, since a near-black one reads as a smudge.
  static func colors(_ palette: ChromePalette, look: PaneLook) -> [RGB] {
    let accent = look.surface.accentText
    let magenta = palette.personalHue("magenta") ?? accent
    let cyan = palette.personalHue("cyan") ?? accent
    let tip = look.isDark ? look.surface.text.mixed(toward: .white, 0.7) : cyan
    return [magenta, accent, cyan, tip]
  }

  /// The color a part of the way through `colors`.
  private static func color(_ part: CGFloat, _ colors: [RGB]) -> NSColor {
    let place = part * CGFloat(colors.count - 1)
    let index = min(Int(place), colors.count - 2)
    return colors[index].mixed(toward: colors[index + 1], Double(place - CGFloat(index))).color
  }

  private static func corner(of target: CGRect) -> CGFloat {
    min(cornerPt, target.width / 2, target.height / 2)
  }

  /// The target's outline moved outward, clockwise from its top left corner.
  static func outline(_ target: CGRect, grownPt: CGFloat) -> CGPath {
    let rect = target.insetBy(dx: -grownPt, dy: -grownPt)
    let radius = corner(of: target) + grownPt
    let corners = [
      CGPoint(x: rect.maxX, y: rect.minY), CGPoint(x: rect.maxX, y: rect.maxY),
      CGPoint(x: rect.minX, y: rect.maxY), CGPoint(x: rect.minX, y: rect.minY),
    ]
    let path = CGMutablePath()
    path.move(to: CGPoint(x: rect.minX + radius, y: rect.minY))
    for (index, corner) in corners.enumerated() {
      path.addArc(
        tangent1End: corner, tangent2End: corners[(index + 1) % corners.count], radius: radius)
    }
    path.closeSubpath()
    return path
  }

  static func lengthPt(around target: CGRect, grownPt: CGFloat) -> CGFloat {
    let radius = corner(of: target) + grownPt
    return 2 * (target.width + target.height + 4 * grownPt) - 8 * radius + 2 * .pi * radius
  }

  fileprivate static func stroke() -> CAShapeLayer {
    let stroke = CAShapeLayer()
    stroke.actions = still
    stroke.fillColor = nil
    stroke.lineJoin = .round
    return stroke
  }

  fileprivate static var still: [String: any CAAction] {
    Dictionary(
      uniqueKeysWithValues: [
        "bounds", "position", "path", "strokeColor", "fillColor", "opacity", "lineWidth",
        "hidden", "shadowPath", "shadowRadius", "shadowOpacity", "shadowColor",
        "lineDashPattern", "lineDashPhase", "sublayers", "mask",
      ].map { ($0, NSNull()) })
  }
}

/// A glow in one color outside a target, and nowhere inside it.
final class OutsideGlowLayer: CALayer {
  let source = OverlayHaloLayer.stroke()
  private let hole = OverlayHaloLayer.stroke()

  override init() {
    super.init()
    actions = OverlayHaloLayer.still
    hole.fillColor = .black
    hole.fillRule = .evenOdd
    mask = hole
    // It holds still, so its blur and its mask are drawn once rather than under every frame of
    // the light. Twice the points is enough for a blur on any display.
    shouldRasterize = true
    rasterizationScale = 2
    source.shadowOffset = .zero
    addSublayer(source)
  }

  override init(layer: Any) { super.init(layer: layer) }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  func draw(
    around target: CGRect, color: RGB, spreadPt: CGFloat, radiusPt: CGFloat, opacity: Float
  ) {
    for layer in [hole, source] {
      layer.frame = bounds
      layer.bounds = bounds
    }
    let edge = OverlayHaloLayer.outline(target, grownPt: 0)
    let outside = CGMutablePath()
    outside.addRect(bounds)
    outside.addPath(edge)
    hole.path = outside
    source.path = edge
    source.fillColor = color.color.cgColor
    source.shadowColor = color.color.cgColor
    source.shadowRadius = radiusPt
    source.shadowOpacity = opacity
    source.shadowPath = OverlayHaloLayer.outline(target, grownPt: spreadPt)
  }
}
