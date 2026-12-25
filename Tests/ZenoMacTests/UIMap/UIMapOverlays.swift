import AppKit
import ZenoRenderer

@testable import ZenoMac

/// The banners and overlay cards a window shows.
@MainActor
struct MapOverlays {
  var banners: [Zeno_Banner] = []
  /// Banners past the three the core sends, which it only counts.
  var bannersHeldBack = 0
  /// What is written in the reply field of the banner at `replyAt`.
  var reply = ""
  var replyAt = 0
  var targets: [Zeno_OverlayTarget] = []
  var cards: [Zeno_OverlayCardView] = []
  /// Where a link the pointer is on is drawn, for a card that points at one.
  var link: MapLink?
  /// Runs once the cards are drawn, to write or press something in one.
  var then: @MainActor (OverlayHost) -> Void = { _ in }
}

extension MapStage {
  /// A window with banners and cards over it, placed as the core places them.
  func window(
    _ scene: MapScene, over overlays: MapOverlays,
    groups: [SidebarModel.MessageGroup] = [], prepare: (ZenoWindow) -> Void = { _ in }
  ) async throws -> ZenoWindow {
    let shell = window(scene)
    let host = shell.overlays
    host.reduceMotion = { true }
    host.announce = { _ in }
    host.draftStore = OverlayDrafts()
    host.requests = OverlayRequests(
      layout: { MapOverlayPlacer.place($0, cards: overlays.cards, targets: overlays.targets) },
      respond: { _, _ in nil })
    let board = BannerBoard.shared
    board.take(bindings: [mapSendChord])
    PaneLookBoard.shared.refresh()
    if let link = overlays.link {
      let anchor = MapLinkAnchor(window: shell, link: link)
      keep(anchor)
      host.targets = anchor
      host.hostAction = { _ in link.pinnedButton }
    }
    if !groups.isEmpty { shell.apply(groups: groups) }
    prepare(shell)

    if !overlays.banners.isEmpty {
      board.apply(.with { $0.shown = overlays.banners.map(\.beforeSending) })
      shell.banners.show(true)
    }
    if !overlays.cards.isEmpty {
      shell.apply(
        overlays: .with {
          $0.revision = 1
          $0.targets = overlays.targets
          $0.cards = overlays.cards
        })
    }
    host.layoutNow()
    try await turn()
    if !overlays.banners.isEmpty {
      // Written once the field is drawn, as a person does: it grows with a change to its text.
      if !overlays.reply.isEmpty {
        board.setReply(overlays.reply, for: overlays.banners[overlays.replyAt].beforeSending)
        try await turn()
      }
      board.apply(
        .with {
          $0.shown = overlays.banners
          $0.folded = UInt32(overlays.bannersHeldBack)
        })
    }
    overlays.then(host)
    // A text field asks for its height only once SwiftUI has drawn it.
    for _ in 0..<3 {
      try await turn(milliseconds: 80)
      host.layoutNow()
    }
    return shell
  }

  /// A picture of one card or banner, with some of the window around it.
  func picture(of card: String, in shell: ZenoWindow, marginPt: CGFloat = 28) async throws
    -> NSBitmapImageRep
  {
    guard let chrome = shell.overlays.chrome(for: card), !chrome.isHidden else {
      throw MapMissing(what: "card \(card)")
    }
    return try await picture(of: chrome, marginPt: marginPt)
  }

  /// A picture of the first banner of a window that shows these.
  func picture(
    ofBanner banner: Zeno_Banner, reply: String = "", groups: [SidebarModel.MessageGroup] = []
  ) async throws -> NSBitmapImageRep {
    let shell = try await window(
      .busy.sized(1000, 700), over: MapOverlays(banners: [banner], reply: reply), groups: groups)
    return try await picture(of: BannerHost.id(of: banner), in: shell)
  }
}

struct MapMissing: Error, CustomStringConvertible {
  let what: String
  var description: String { "\(what) is not on screen" }
}

extension Zeno_Banner {
  /// The banner as it stood while its reply was being written.
  fileprivate var beforeSending: Zeno_Banner {
    guard hasSent else { return self }
    var banner = self
    banner.clearSent()
    banner.replyable = true
    return banner
  }
}

/// A link in a pane's terminal text, by the line and columns the stand-in terminal draws it at.
struct MapLink {
  let pane: PaneKey
  let line: Int
  let columns: Range<Int>
  /// The card's own button, once a click has pinned it.
  var pinnedButton: String?

  var rect: CGRect {
    let font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    let columnPt = font.maximumAdvancement.width
    return CGRect(
      x: 6 + CGFloat(columns.lowerBound) * columnPt, y: 4 + CGFloat(line) * 15,
      width: CGFloat(columns.count) * columnPt, height: 15)
  }
}

/// Says where a link is, which only a real terminal can answer, and leaves the rest to the window.
@MainActor
private final class MapLinkAnchor: OverlayTargets {
  private let window: ZenoWindow
  private let link: MapLink

  init(window: ZenoWindow, link: MapLink) {
    self.window = window
    self.link = link
  }

  func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  {
    let grid = window.window.contentView?.descendants(SurfaceView.self)
      .first { $0.pane == link.pane }?.descendants(MockTerminalView.self).first
    guard target.role == .terminalMatch, let grid else {
      return window.overlayPlace(of: target, in: root)
    }
    return (.view(grid, rect: link.rect), [])
  }

  func overlaySafeRect(in root: NSView) -> CGRect { window.overlaySafeRect(in: root) }

  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] {
    window.overlayReserved(in: root)
  }
}
