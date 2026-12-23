#if DEBUG
  import AppKit

  /// Where an entry in the agent list could draw its pane's progress, in place of flush along the
  /// card's bottom edge.
  @MainActor
  enum RowProgressLook {
    case ownLine
    case besideState
    case aroundIcon
    case cardWash

    /// How much taller an entry is while it shows progress.
    private var extraHeightPt: CGFloat { self == .ownLine ? 7 : 0 }

    /// The chosen look's extra height, for the list's measuring, which is not bound to the main
    /// actor though the list measures there.
    nonisolated static var extraHeightNowPt: CGFloat {
      guard Thread.isMainThread else { return 0 }
      return MainActor.assumeIsolated { Mocks.progress.look?.extraHeightPt ?? 0 }
    }

    /// The layers an entry draws its progress with.
    @MainActor
    struct Layers {
      let clip: CALayer
      let track: CALayer
      let bar: CALayer

      func restore() {
        clip.cornerRadius = SidebarRowView.cardRadius
        for layer in [clip, track, bar] {
          layer.opacity = 1
          layer.mask = nil
        }
      }
    }

    /// Lays the progress out for an entry with `card` around it, and takes what room it needs
    /// from the end of `stateLine`.
    func layOut(
      _ layers: Layers, filled: CGFloat, card: CGRect, icon: CGRect, stateLine: inout CGRect,
      right: CGFloat
    ) {
      switch self {
      case .ownLine:
        let left = stateLine.minX
        pill(
          layers, filled: filled,
          in: CGRect(x: left, y: card.minY + 6, width: right - left, height: 3))
      case .besideState:
        let width: CGFloat = 40
        pill(
          layers, filled: filled,
          in: CGRect(
            x: stateLine.maxX - width, y: (stateLine.midY - 2).rounded(), width: width, height: 4))
        stateLine.size.width = max(0, stateLine.width - width - SidebarRowView.edgeGap)
      case .aroundIcon:
        ring(layers, filled: filled, around: icon.insetBy(dx: -3.5, dy: -3.5))
      case .cardWash:
        layers.clip.frame = card
        layers.track.opacity = 0
        layers.bar.opacity = 0.22
        layers.bar.frame = CGRect(x: 0, y: 0, width: card.width * filled, height: card.height)
      }
    }

    private func pill(_ layers: Layers, filled: CGFloat, in frame: CGRect) {
      layers.clip.frame = frame
      layers.clip.cornerRadius = frame.height / 2
      layers.track.frame = CGRect(origin: .zero, size: frame.size)
      let width = filled > 0 ? max(frame.width * filled, frame.height) : 0
      layers.bar.frame = CGRect(x: 0, y: 0, width: width, height: frame.height)
    }

    private func ring(_ layers: Layers, filled: CGFloat, around frame: CGRect) {
      layers.clip.frame = frame
      layers.clip.cornerRadius = 0
      for (layer, end) in [(layers.track, 1), (layers.bar, filled)] {
        layer.frame = CGRect(origin: .zero, size: frame.size)
        let arc = CAShapeLayer()
        arc.frame = layer.bounds
        arc.fillColor = nil
        arc.strokeColor = .black
        arc.lineWidth = 2
        arc.lineCap = .round
        let path = CGMutablePath()
        path.addArc(
          center: CGPoint(x: frame.width / 2, y: frame.height / 2), radius: frame.width / 2 - 1,
          startAngle: .pi / 2, endAngle: .pi / 2 - 2 * .pi * end, clockwise: true)
        arc.path = path
        layer.mask = arc
      }
    }
  }

  extension Mocks {
    static let progress = Mock<RowProgressLook>(
      "progress",
      variants: [
        .init(
          title: "Today", about: "Flush along the card's bottom edge, over its border.", look: nil),
        .init(
          title: "A line of its own",
          about: "A rounded bar under the text, clear of the border. The row grows by 7 pt.",
          look: .ownLine),
        .init(
          title: "Beside the state",
          about: "A short bar at the end of the state's line. The row keeps its height.",
          look: .besideState),
        .init(
          title: "Around the icon",
          about: "A ring around the state icon. The row keeps its height.", look: .aroundIcon),
        .init(
          title: "Filling the card",
          about: "A faint color fills the row from the left. The row keeps its height.",
          look: .cardWash),
      ],
      redraw: { ($0 as? NSTableView)?.reloadData() },
      area: { ($0 as? NSTableView)?.visibleRect })
  }
#endif
