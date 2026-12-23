#if DEBUG
  import AppKit

  /// The looks an emphasis ring could take in place of `OverlayHaloLayer`'s.
  enum HaloLook {
    case halo(breathes: Bool)
    case glint(GlintHues)

    @MainActor
    func makeLayer() -> any OverlayHalo {
      switch self {
      case .halo(let breathes): HaloStudyLayer(breathes: breathes)
      case .glint(let hues): HaloGlintLayer(hues, lights: Mocks.halo.count)
      }
    }
  }

  /// The colors a traveling light runs through, from its tail to just behind its tip. They are the
  /// theme's own, so each theme gets its own light.
  enum GlintHues {
    case study
    case neighbors
    case rainbow

    func colors(accent: RGB) -> [RGB] {
      let names: [String?] =
        switch self {
        case .study: [nil, "cyan"]
        case .neighbors: ["magenta", nil, "cyan"]
        case .rainbow: ["magenta", "red", "yellow", "green", "cyan", "blue"]
        }
      // A layer is drawn by its view, on the main thread.
      let theme = MainActor.assumeIsolated {
        ChromePalette.current(for: NSApp.effectiveAppearance)
      }
      return names.map { name in name.flatMap(theme.personalHue) ?? accent }
    }
  }

  extension Mocks {
    static let halo = Mock<HaloLook>(
      "halo",
      variants: [
        .init(
          title: "Today", about: "What Zeno ships: a rim and a band, cut at the edge.", look: nil),
        .init(
          title: "Glint",
          about: "Evenly spaced lights at one steady pace, in the canvas's colors.",
          look: .glint(.study)),
        .init(
          title: "Glint, more color",
          about: "The same, from the theme's magenta through its accent to its cyan.",
          look: .glint(.neighbors)),
        .init(
          title: "Glint, rainbow", about: "The same, through all six of the theme's hues.",
          look: .glint(.rainbow)),
        .init(
          title: "Luminous halo", about: "The canvas's halo: a rim and a glow that breathe.",
          look: .halo(breathes: true)),
        .init(
          title: "Reduce Motion", about: "What the glint would become: the same halo, held still.",
          look: .halo(breathes: false)),
      ],
      countName: "Lights", counts: 1...6, count: 1,
      redraw: { view in
        guard let host = view as? OverlayHostView else { return }
        host.backdrop.dropHalos()
        host.host?.setNeedsLayout()
      },
      area: { view in
        guard let host = view as? OverlayHostView, let ring = host.backdrop.rings.first else {
          return nil
        }
        return ring.rect.insetBy(dx: -40, dy: -40).intersection(host.bounds)
      })
  }

  /// What the mocked halos share: a layer over the whole window, still unless told to move.
  class HaloMockLayer: CALayer {
    static let moveKey = "zeno.halo.move"
    static let rimWidthPt: CGFloat = 1.5
    static let cornerPt: CGFloat = 7

    override init() {
      super.init()
      masksToBounds = true
      actions = Self.still
    }

    override init(layer: Any) { super.init(layer: layer) }

    required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

    static var still: [String: any CAAction] {
      Dictionary(
        uniqueKeysWithValues: [
          "bounds", "position", "path", "strokeColor", "fillColor", "opacity", "lineWidth",
          "hidden", "colors", "shadowRadius", "shadowOpacity", "shadowColor", "lineDashPattern",
          "lineDashPhase", "sublayers", "mask",
        ].map { ($0, NSNull()) })
    }

    static func shape() -> CAShapeLayer {
      let shape = CAShapeLayer()
      shape.actions = still
      shape.fillColor = nil
      shape.lineJoin = .round
      return shape
    }

    /// The target, less what the rim needs to stay in the window: the rim goes outside the target.
    static func target(of ring: OverlayRing, within bounds: CGRect) -> CGRect {
      ring.rect.intersection(bounds.insetBy(dx: rimWidthPt, dy: rimWidthPt))
    }

    static func corner(of target: CGRect, grownPt: CGFloat) -> CGFloat {
      min(cornerPt, target.width / 2, target.height / 2) + grownPt
    }

    /// The target's outline moved outward, clockwise from its top left corner.
    static func outline(_ target: CGRect, grownPt: CGFloat) -> CGPath {
      let rect = target.insetBy(dx: -grownPt, dy: -grownPt)
      let radius = corner(of: target, grownPt: grownPt)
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
  }

  /// A glow in one color outside a target, and nowhere inside it.
  private final class OutsideGlowLayer: HaloMockLayer {
    private let hole = HaloMockLayer.shape()
    let source = HaloMockLayer.shape()

    override init() {
      super.init()
      hole.fillColor = .black
      hole.fillRule = .evenOdd
      mask = hole
      source.shadowOffset = .zero
      addSublayer(source)
    }

    override init(layer: Any) { super.init(layer: layer) }

    required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

    func draw(
      around target: CGRect, within bounds: CGRect, color: CGColor, spreadPt: CGFloat,
      radiusPt: CGFloat, opacity: Float
    ) {
      for layer in [self, hole, source] { layer.frame = bounds }
      let edge = Self.outline(target, grownPt: 0)
      let far = CGMutablePath()
      far.addRect(bounds.insetBy(dx: -60, dy: -60))
      far.addPath(edge)
      hole.path = far
      source.path = edge
      source.fillColor = color
      source.shadowColor = color
      source.shadowRadius = radiusPt
      source.shadowOpacity = opacity
      source.shadowPath = Self.outline(target, grownPt: spreadPt)
    }
  }

  /// The Luminous Halo of the emphasis study: a rim just outside the target, and a glow outside
  /// that, which grow and brighten together.
  private final class HaloStudyLayer: HaloMockLayer, OverlayHalo {
    private struct Moment {
      var glowSpreadPt: CGFloat
      /// Half the study's blur: CSS gives a blur as twice the deviation that Core Animation takes.
      var glowRadiusPt: CGFloat
      var glowOpacity: Float
      var rimAlpha: CGFloat
      var rimWhite: Double
    }

    private static let dim = Moment(
      glowSpreadPt: 1, glowRadiusPt: 6, glowOpacity: 0.28, rimAlpha: 0.88, rimWhite: 0)
    private static let bright = Moment(
      glowSpreadPt: 4, glowRadiusPt: 11, glowOpacity: 0.55, rimAlpha: 1, rimWhite: 0.24)
    private static let atRest = Moment(
      glowSpreadPt: 2, glowRadiusPt: 7, glowOpacity: 0.35, rimAlpha: 0.95, rimWhite: 0)
    private static let halfBreathSeconds: CFTimeInterval = 1.1

    private let breathes: Bool
    private let glow = OutsideGlowLayer()
    private let rim = HaloMockLayer.shape()
    private var drawn: (target: CGRect, accent: RGB)?

    init(breathes: Bool) {
      self.breathes = breathes
      super.init()
      rim.lineWidth = Self.rimWidthPt
      addSublayer(glow)
      addSublayer(rim)
    }

    override init(layer: Any) {
      breathes = (layer as? HaloStudyLayer)?.breathes ?? false
      super.init(layer: layer)
    }

    required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

    func draw(
      _ ring: OverlayRing, within bounds: CGRect, look: PaneLook, increasedContrast: Bool,
      breathing: Bool
    ) {
      frame = bounds
      let target = Self.target(of: ring, within: bounds)
      isHidden = target.isNull
      guard !isHidden else { return }
      let accent = look.surface.accentText
      let moved = drawn?.target != target || drawn?.accent != accent
      drawn = (target, accent)
      let rest = Self.atRest
      glow.draw(
        around: target, within: bounds, color: accent.color.cgColor, spreadPt: rest.glowSpreadPt,
        radiusPt: rest.glowRadiusPt, opacity: rest.glowOpacity)
      rim.frame = bounds
      rim.path = Self.outline(target, grownPt: Self.rimWidthPt / 2)
      rim.strokeColor = Self.rimColor(accent, rest)
      guard breathes, breathing else {
        for layer in [glow.source, rim] { layer.removeAnimation(forKey: Self.moveKey) }
        return
      }
      guard moved || rim.animation(forKey: Self.moveKey) == nil else { return }
      let (dim, bright) = (Self.dim, Self.bright)
      glow.source.add(
        Self.breath([
          ("shadowRadius", dim.glowRadiusPt, bright.glowRadiusPt),
          ("shadowOpacity", dim.glowOpacity, bright.glowOpacity),
          (
            "shadowPath", Self.outline(target, grownPt: dim.glowSpreadPt),
            Self.outline(target, grownPt: bright.glowSpreadPt)
          ),
        ]), forKey: Self.moveKey)
      rim.add(
        Self.breath([("strokeColor", Self.rimColor(accent, dim), Self.rimColor(accent, bright))]),
        forKey: Self.moveKey)
    }

    private static func rimColor(_ accent: RGB, _ moment: Moment) -> CGColor {
      accent.mixed(toward: .white, moment.rimWhite).color
        .withAlphaComponent(moment.rimAlpha).cgColor
    }

    private static func breath(_ changes: [(key: String, from: Any, to: Any)]) -> CAAnimation {
      let breath = CAAnimationGroup()
      breath.animations = changes.map { change in
        let animation = CABasicAnimation(keyPath: change.key)
        animation.fromValue = change.from
        animation.toValue = change.to
        animation.duration = halfBreathSeconds
        return animation
      }
      breath.duration = halfBreathSeconds
      breath.autoreverses = true
      breath.repeatCount = .infinity
      breath.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
      breath.isRemovedOnCompletion = false
      return breath
    }
  }

  /// Lights spaced evenly around a lap, running around a faint rim at one speed. With no motion it is
  /// the Luminous Halo, held still.
  ///
  /// Each light is a pile of dashes of the outline, so it covers the same distance in the same time
  /// on every side. A gradient turned about the middle would run faster along the far sides of a
  /// wide target. Each dash starts a step nearer the tip than the one under it and is a step
  /// further along the colors, and is thin enough to see through, so the colors run together with
  /// no edge between them.
  private final class HaloGlintLayer: HaloMockLayer, OverlayHalo {
    private static let dashCount = 36
    private static let dashAlpha: CGFloat = 0.24
    /// How much of a lap one light covers, up to a length that still reads as a light.
    private static let lightOfLap: CGFloat = 0.24
    private static let longestLightPt: CGFloat = 220
    /// How much of its share of the lap a light may fill, so that many stay apart.
    private static let lightOfShare: CGFloat = 0.7
    private static let speedPtPerSecond: CGFloat = 180
    private static let lapSeconds: ClosedRange<CGFloat> = 2.6...6
    /// Where along a light its last dash starts, in 0 to 1. The rest is the short fade ahead.
    private static let tipAt: CGFloat = 0.86
    private static let glowsFrom: CGFloat = 0.6

    private let hues: GlintHues
    private let lights: Int
    private let still = HaloStudyLayer(breathes: false)
    private let glow = OutsideGlowLayer()
    private let rim = HaloMockLayer.shape()
    private let dashes = (0..<dashCount).map { _ in HaloMockLayer.shape() }
    private var drawn: (target: CGRect, colors: [RGB])?

    init(_ hues: GlintHues, lights: Int) {
      self.hues = hues
      self.lights = lights
      super.init()
      for layer in [glow, rim] + dashes + [still] { addSublayer(layer) }
      for dash in dashes { dash.shadowOffset = .zero }
    }

    override init(layer: Any) {
      hues = (layer as? HaloGlintLayer)?.hues ?? .study
      lights = (layer as? HaloGlintLayer)?.lights ?? 1
      super.init(layer: layer)
    }

    required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

    func draw(
      _ ring: OverlayRing, within bounds: CGRect, look: PaneLook, increasedContrast: Bool,
      breathing: Bool
    ) {
      frame = bounds
      let target = Self.target(of: ring, within: bounds)
      isHidden = target.isNull
      still.isHidden = breathing
      for layer in [glow, rim] + dashes { layer.isHidden = !breathing }
      guard !isHidden else { return }
      guard breathing else {
        for dash in dashes { dash.removeAnimation(forKey: Self.moveKey) }
        still.draw(
          ring, within: bounds, look: look, increasedContrast: increasedContrast, breathing: false)
        return
      }
      let accent = look.surface.accentText
      glow.draw(
        around: target, within: bounds, color: accent.color.cgColor, spreadPt: 0, radiusPt: 7,
        opacity: 0.3)
      let grown = Self.rimWidthPt / 2
      let path = Self.outline(target, grownPt: grown)
      rim.frame = bounds
      rim.path = path
      rim.lineWidth = Self.rimWidthPt
      rim.strokeColor = accent.color.withAlphaComponent(0.34).cgColor

      let tip = look.isDark ? look.surface.text.mixed(toward: .white, 0.7) : look.surface.text
      let colors = hues.colors(accent: accent) + [tip]
      let moved = drawn?.target != target || drawn?.colors != colors
      drawn = (target, colors)
      let corner = Self.corner(of: target, grownPt: grown)
      let sides = 2 * (target.width + target.height + 4 * grown)
      let lap = sides - 8 * corner + 2 * .pi * corner
      let share = lap / CGFloat(lights)
      let light = min(lap * Self.lightOfLap, Self.longestLightPt, share * Self.lightOfShare)
      let seconds = min(
        max(lap / Self.speedPtPerSecond, Self.lapSeconds.lowerBound), Self.lapSeconds.upperBound)
      for (index, dash) in dashes.enumerated() {
        let along = CGFloat(index) / CGFloat(Self.dashCount - 1)
        let start = light * Self.tipAt * along
        let end = light * (Self.tipAt + (1 - Self.tipAt) * along)
        let color = Self.color(along, colors).withAlphaComponent(Self.dashAlpha).cgColor
        dash.frame = bounds
        dash.path = path
        dash.lineWidth = Self.rimWidthPt + 0.5
        dash.strokeColor = color
        dash.shadowColor = color.copy(alpha: 1)
        dash.shadowRadius = 4
        dash.shadowOpacity = along >= Self.glowsFrom ? 0.6 : 0
        // As long as one light's share of the lap, so the pattern draws them all.
        dash.lineDashPattern = [end - start, share - (end - start)].map { NSNumber(value: $0) }
        dash.lineDashPhase = -start
        guard moved || dash.animation(forKey: Self.moveKey) == nil else { continue }
        let run = CABasicAnimation(keyPath: "lineDashPhase")
        run.fromValue = -start
        run.toValue = -start - share
        run.duration = seconds / CGFloat(lights)
        run.repeatCount = .infinity
        run.isRemovedOnCompletion = false
        dash.add(run, forKey: Self.moveKey)
      }
    }

    /// The color a part of the way through `colors`.
    private static func color(_ part: CGFloat, _ colors: [RGB]) -> NSColor {
      let place = part * CGFloat(colors.count - 1)
      let index = min(Int(place), colors.count - 2)
      return colors[index].mixed(toward: colors[index + 1], Double(place - CGFloat(index))).color
    }
  }
#endif
