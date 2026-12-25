import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

/// One window state on the contact sheet: what is staged, and how it is captioned.
@MainActor
struct SheetVariant {
  enum Theme {
    case dark, light

    var pane: ZenoRenderer.Appearance {
      switch self {
      case .dark: ZenoRenderer.Appearance(background: "#1d1f21", foreground: "#c5c8c6")
      case .light: ZenoRenderer.Appearance(background: "#fdf6e3", foreground: "#3b4252")
      }
    }

    var grid: MockTerminalPalette {
      switch self {
      case .dark: .dark
      case .light: .light
      }
    }
  }

  let slug: String
  let caption: String
  let theme: Theme
  let sizePt: CGSize
  var sidebar = true
  /// How far round its lap to hold the light, in 0 to 1.
  var lightAt: CGFloat?
  /// How far into a push animation's duration to draw it, from 0 to 1, or nil for no animation.
  /// The push eases out steeply, so 0.15 of its time is about half of its motion.
  var animationTimeFraction: Double? = nil
  var motion = Motion.split

  enum Motion { case split, zoom, unzoom, float, move }

  static let standard = CGSize(width: 1280, height: 800)
  static let narrow = CGSize(width: 760, height: 560)

  static let all: [SheetVariant] = [
    SheetVariant(
      slug: "dark-standard",
      caption: "Dark, standard width: sidebar, split, header pill, progress, colored tab and pane",
      theme: .dark, sizePt: standard),
    SheetVariant(
      slug: "dark-narrow", caption: "Dark, narrow width: header truncation, buttons, sidebar",
      theme: .dark, sizePt: narrow),
    SheetVariant(
      slug: "light-standard", caption: "Light, standard width: chrome contrast, headers, sidebar",
      theme: .light, sizePt: standard),
    SheetVariant(
      slug: "sidebar-hidden", caption: "Sidebar hidden: traffic lights in the top-left header",
      theme: .dark, sizePt: standard, sidebar: false),
    SheetVariant(
      slug: "halo-top", caption: "The ring with its light on the top edge, a card and a spotlight",
      theme: .dark, sizePt: standard, lightAt: 0),
    SheetVariant(
      slug: "halo-far", caption: "The ring with its light half a lap further on",
      theme: .dark, sizePt: standard, lightAt: 0.5),
    SheetVariant(
      slug: "split-start", caption: "Push animation at the start of a split to the right",
      theme: .dark, sizePt: standard, animationTimeFraction: 0),
    SheetVariant(
      slug: "split-midway", caption: "Push animation midway through a split to the right",
      theme: .dark, sizePt: standard, animationTimeFraction: 0.15),
    SheetVariant(
      slug: "split-end", caption: "Push animation at the end of a split to the right",
      theme: .dark, sizePt: standard, animationTimeFraction: 1),
    SheetVariant(
      slug: "zoom-midway", caption: "The top right pane midway through covering its tab",
      theme: .dark, sizePt: standard, animationTimeFraction: 0.15, motion: .zoom),
    SheetVariant(
      slug: "unzoom-midway", caption: "The same pane midway back to its place",
      theme: .dark, sizePt: standard, animationTimeFraction: 0.15, motion: .unzoom),
    SheetVariant(
      slug: "float-midway", caption: "The same pane midway from its split to floating",
      theme: .dark, sizePt: standard, animationTimeFraction: 0.15, motion: .float),
    SheetVariant(
      slug: "move-midway", caption: "The left pane midway to the right edge, over the others",
      theme: .dark, sizePt: standard, animationTimeFraction: 0.15, motion: .move),
  ]

  /// Stages this variant in a fresh window, draws it, and tears the window down.
  func draw(renderer: Renderer) async throws -> SheetTile {
    // A window takes process-wide settings: the theme, and the chord its banners send with.
    let (chrome, pane) = (PaneAppearance.configured, PaneAppearance.configuredPane)
    let sendChord = BannerBoard.shared.sendChord
    defer {
      PaneAppearance.adopt(chrome: chrome, pane: pane)
      BannerBoard.shared.take(bindings: sendChord.map { [$0] } ?? [])
    }
    PaneAppearance.adopt(chrome: .none, pane: theme.pane)
    let scene = SheetScene(variant: self)
    // Everything but an overlay layout is answered `ok`, which is all a window that only draws
    // needs. A layout is asked for on the main thread, as the window lays its cards out.
    seam(
      RecordingDispatcher { request in
        guard case .layoutOverlays(let asked) = request.payload else { return nil }
        return MainActor.assumeIsolated { .overlayLayout(SheetScene.overlayLayout(for: asked)) }
      })
    let shell = ZenoWindow(renderer: renderer, executable: "/unused")
    // Closed with its delegate in place, so that the window stops its minute ticker, finishes
    // the pane animation and releases its surfaces as it does in the app.
    defer { shell.window.close() }
    shell.window.setContentSize(sizePt)
    try await scene.stage(in: shell)
    #expect(!shell.window.isVisible, "the sheet draws windows that were never put on screen")
    let haloSamplePt = try lightAt.map { try holdLight(at: $0, in: shell) }
    let image = try SheetCapture.draw(shell.window)
    return SheetTile(
      slug: slug, caption: caption, sizePt: sizePt, image: image, haloSamplePt: haloSamplePt)
  }

  private func holdLight(at part: CGFloat, in shell: ZenoWindow) throws -> CGRect {
    let backdrop = shell.overlays.view.backdrop
    let halo = try #require(backdrop.halos.first)
    try halo.holdLight(at: part)

    // The rim's top edge, where a light at the start of its lap is at its brightest.
    let rim = try #require(halo.rim.path).boundingBoxOfPath
    let sample = CGRect(x: rim.minX + 130, y: rim.minY - 0.5, width: 50, height: 1)
    let content = try #require(shell.window.contentView)
    let inContent = backdrop.convert(sample, to: content)
    return CGRect(
      x: inContent.minX - content.bounds.minX,
      y: content.isFlipped
        ? inContent.minY - content.bounds.minY : content.bounds.maxY - inContent.maxY,
      width: inContent.width, height: inContent.height)
  }
}

/// The panes, the roster and the agents one variant shows, and what the stand-in core answers.
@MainActor
final class SheetScene {
  let variant: SheetVariant
  static let daemon = "laptop"
  let lead = PaneKey(daemon: daemon, pane: "p1")
  let builder = PaneKey(daemon: daemon, pane: "p2")
  let reviewer = PaneKey(daemon: daemon, pane: "p3")
  let shell = PaneKey(daemon: daemon, pane: "p4")
  let added = PaneKey(daemon: daemon, pane: "p5")

  init(variant: SheetVariant) { self.variant = variant }

  func stage(in shell: ZenoWindow) async throws {
    let palette = variant.theme.grid
    shell.apply(presentation: Presentation(sidebar: variant.sidebar))
    shell.apply(roster)
    for (key, agent) in agents { shell.apply(pane: key, agent: agent) }

    let tab = try #require(shell.window.contentView?.descendants(TabView.self).first)
    tab.reduceMotion = { false }
    tab.animationSettings = PaneAnimationSettings()
    let started = 1_000.0
    tab.animationTimeSeconds = { started }

    let zoomed = contents(tree: leaf(builder), zoomed: [builder.pane])
    shell.apply(contents(tree: tree))
    if variant.motion == .unzoom { shell.apply(zoomed) }
    settle(shell.window)
    MockTerminal.paint(shell.window, palette: palette)

    if let fraction = variant.animationTimeFraction {
      switch variant.motion {
      case .split:
        shell.beginPaneAnimation(.split(.right), id: UUID())
        shell.apply(roster(with: added))
        shell.apply(contents(tree: splitTree))
      case .zoom:
        shell.beginPaneAnimation(.rearrange(), id: UUID())
        shell.apply(zoomed)
      case .unzoom:
        shell.beginPaneAnimation(.rearrange(), id: UUID())
        shell.apply(contents(tree: tree))
      case .float:
        shell.beginPaneAnimation(.rearrange(moved: builder), id: UUID())
        shell.apply(
          contents(
            tree: .split(axis: .columns, ratio: 0.5, first: leaf(lead), second: bottomRight),
            floating: [
              FloatingPane(
                key: builder, leaf: leaf(builder),
                bounds: CGRect(x: 0.2, y: 0.2, width: 0.6, height: 0.6), minimized: false)
            ]))
      case .move:
        shell.beginPaneAnimation(.rearrange(moved: lead, side: .right), id: UUID())
        shell.apply(
          contents(
            tree: .split(
              axis: .columns, ratio: 0.5,
              first: .split(axis: .rows, ratio: 0.5, first: leaf(builder), second: bottomRight),
              second: leaf(lead))))
      }
      settle(shell.window)
      MockTerminal.paint(shell.window, palette: palette)
      if fraction == 1 {
        tab.finishAnimation()
      } else {
        tab.animate(at: started + fraction * timingSeconds)
      }
    }

    // The top-left header's drag pill and menu button show while the pointer is over its name.
    if let header = topLeftHeader(in: shell.window) {
      header.hover(at: NSPoint(x: 24, y: header.bounds.midY))
    }

    if variant.lightAt != nil {
      shell.overlays.reduceMotion = { false }
      shell.overlays.apply(overlays)
      shell.overlays.layoutNow()
    }
    settle(shell.window)
  }

  private var timingSeconds: Double {
    Double(PaneAnimationSettings().pushMs) / 1000
  }

  private func settle(_ window: NSWindow) {
    window.contentView?.needsLayout = true
    window.layoutIfNeeded()
    window.contentView?.layoutSubtreeIfNeeded()
  }

  private func topLeftHeader(in window: NSWindow) -> PaneHeaderView? {
    let headers = window.contentView?.descendants(PaneHeaderView.self).filter { !$0.isHidden } ?? []
    return headers.min { a, b in
      let pa = a.convert(a.bounds, to: nil)
      let pb = b.convert(b.bounds, to: nil)
      return (pa.minX - pa.maxY) < (pb.minX - pb.maxY)
    }
  }

  // MARK: - The window's contents

  private func leaf(_ key: PaneKey) -> PaneTree {
    .pane(PaneTree.Leaf(daemon: key.daemon, paneID: key.pane, linkSocketPath: nil))
  }

  /// Lead on the left; builder over reviewer and shell on the right.
  var tree: PaneTree {
    .split(
      axis: .columns, ratio: 0.5, first: leaf(lead),
      second: .split(
        axis: .rows, ratio: 0.5, first: leaf(builder), second: bottomRight))
  }

  private var bottomRight: PaneTree {
    .split(axis: .columns, ratio: 0.5, first: leaf(reviewer), second: leaf(shell))
  }

  /// The same, with the shell split to the right.
  var splitTree: PaneTree {
    .split(
      axis: .columns, ratio: 0.5, first: leaf(lead),
      second: .split(
        axis: .rows, ratio: 0.5, first: leaf(builder),
        second: .split(
          axis: .columns, ratio: 0.5, first: leaf(reviewer),
          second: .split(axis: .columns, ratio: 0.5, first: leaf(shell), second: leaf(added)))))
  }

  private func contents(
    tree: PaneTree, floating: [FloatingPane] = [], zoomed: Set<String> = []
  ) -> WindowContents {
    WindowContents(
      tab: "t1", tree: tree, keyboard: zoomed.isEmpty ? lead : builder,
      machines: [Self.daemon: .init(socket: nil)], floating: floating, zoomedCount: zoomed.count,
      tabTileCount: zoomed.isEmpty ? tree.leaves.count : 4, zoomedPaneIDs: zoomed)
  }

  private func pane(
    _ key: PaneKey, place: Int, callsign: String, name: String = "", agent: String = "",
    beside: String, directory: String, color: String = ""
  ) -> Roster.Pane {
    Roster.Pane(
      key: key, place: place, tabPress: 1, press: place, label: name.isEmpty ? callsign : name,
      givenName: name, onScreen: true, agent: agent, callsign: callsign, besideCallsign: beside,
      directory: directory, home: "/Users/me", color: color)
  }

  var roster: Roster { roster(with: nil) }

  func roster(with extra: PaneKey?) -> Roster {
    var work = [
      pane(
        lead, place: 1, callsign: "otter", agent: "claude", beside: "zeno · claude",
        directory: "/Users/me/src/zeno", color: "cyan"),
      pane(
        builder, place: 2, callsign: "heron", name: "Release build", agent: "codex",
        beside: "Release build", directory: "/Users/me/src/zeno"),
      pane(
        reviewer, place: 3, callsign: "lynx", agent: "claude",
        beside: "zeno · reviewing the overlay",
        directory: "/Users/me/src/zeno-review"),
      pane(shell, place: 4, callsign: "moth", beside: "zsh", directory: "/Users/me/src/zeno"),
    ]
    if let extra {
      work.append(
        pane(extra, place: 5, callsign: "wren", beside: "zsh", directory: "/Users/me/src/zeno"))
    }
    let side = [
      pane(
        PaneKey(daemon: Self.daemon, pane: "p6"), place: 6, callsign: "badger", agent: "claude",
        beside: "dotfiles · claude", directory: "/Users/me/dotfiles"),
      pane(
        PaneKey(daemon: Self.daemon, pane: "p7"), place: 7, callsign: "finch", agent: "gemini",
        beside: "notes · gemini", directory: "/Users/me/notes"),
    ]
    let devenv = [
      Roster.Pane(
        key: PaneKey(daemon: "devenv", pane: "p1"), place: 8, tabPress: 3, press: 1,
        label: "kestrel", onScreen: false, agent: "claude", callsign: "kestrel",
        besideCallsign: "api · claude", directory: "/home/me/api", home: "/home/me")
    ]
    return Roster(
      tabs: [
        Roster.Tab(
          id: "t1", daemons: [Self.daemon], place: 1, press: 1, label: "zeno", onScreen: true,
          color: "magenta", panes: work),
        Roster.Tab(
          id: "t2", daemons: [Self.daemon], place: 2, press: 2, label: "side projects",
          onScreen: false, panes: side),
        Roster.Tab(
          id: "t3", daemons: ["devenv"], place: 3, press: 3, label: "devenv", onScreen: false,
          panes: devenv),
      ],
      machines: [
        Roster.Machine(id: Self.daemon, state: "connected", panes: 8),
        Roster.Machine(id: "devenv", state: "connected", panes: 1, color: "green"),
      ],
      numbering: .panes)
  }

  var agents: [PaneKey: PaneAgent] {
    let minute: Int64 = 60_000
    let now = Int64(Date().timeIntervalSince1970 * 1000)
    var lead = PaneAgent(state: "working")
    lead.sinceMS = now - 4 * minute
    lead.contextUsed = 0.42
    lead.model = "fable"
    var builder = PaneAgent(state: "working")
    builder.sinceMS = now - 2 * minute
    builder.contextUsed = 0.18
    builder.programStatus = [
      PaneAgent.ProgramStatus(
        id: "build", state: "working", kind: "", progressPercent: 62, app: "cargo",
        title: "cargo build --release", message: "linking zeno-daemon", sinceMS: 0)
    ]
    builder.displayProgramStatusID = "build"
    var reviewer = PaneAgent(state: "blocked")
    reviewer.sinceMS = now - 7 * minute
    reviewer.contextUsed = 0.81
    var shell = PaneAgent(state: "idle")
    shell.sinceMS = now - 30 * minute
    var badger = PaneAgent(state: "done")
    badger.sinceMS = now - 12 * minute
    var finch = PaneAgent(state: "stuck")
    finch.sinceMS = now - 3 * minute
    var kestrel = PaneAgent(state: "waiting")
    kestrel.sinceMS = now - minute
    return [
      self.lead: lead, self.builder: builder, self.reviewer: reviewer, self.shell: shell,
      added: PaneAgent(state: "idle"),
      PaneKey(daemon: Self.daemon, pane: "p6"): badger,
      PaneKey(daemon: Self.daemon, pane: "p7"): finch,
      PaneKey(daemon: "devenv", pane: "p1"): kestrel,
    ]
  }

  // MARK: - Overlays

  private var overlays: Zeno_OverlaysChanged {
    var target = Zeno_OverlayTarget()
    target.id = "review"
    target.role = .paneBody
    target.daemonID = reviewer.daemon
    target.paneID = reviewer.pane

    var card = Zeno_OverlayCardView()
    card.id = "c1"
    card.target = target.id
    card.generation = 1
    card.answerable = true
    card.provenance = "lynx on laptop"
    var content = Zeno_OverlayCardContent()
    content.title = "Review the ring"
    content.tone = .warning
    var paragraph = Zeno_MarkdownBlock()
    var run = Zeno_MarkdownRun()
    run.text = "Is the ring around this pane legible over dense terminal text?"
    paragraph.paragraph.runs = [run]
    content.body = [paragraph]
    var looks = Zeno_OverlayCardButton()
    looks.id = "ok"
    looks.label = "Looks right"
    var fix = Zeno_OverlayCardButton()
    fix.id = "fix"
    fix.label = "Needs work"
    content.actions = [looks, fix]
    card.content = content

    var changed = Zeno_OverlaysChanged()
    changed.revision = 1
    changed.targets = [target]
    changed.cards = [card]
    return changed
  }

  /// Rings the reviewer's pane, spotlights it, and puts the card in the lead pane beside it, as
  /// the core would.
  static func overlayLayout(for asked: Zeno_LayoutOverlays) -> Zeno_OverlayLayout {
    var layout = Zeno_OverlayLayout()
    layout.revision = asked.revision
    layout.layoutEpoch = asked.layoutEpoch
    guard let target = asked.targets.first, let measured = asked.measured.first else {
      return layout
    }
    let pane = OverlayGeometry.rect(target.visibleRect)
    let size = CGSize(width: measured.widthPt, height: measured.heightPt)
    let card = CGRect(
      x: pane.minX - size.width - 24, y: pane.midY - size.height / 2, width: size.width,
      height: size.height)
    var placement = Zeno_OverlayPlacement()
    placement.id = measured.id
    placement.presentation = .shown
    placement.rect = OverlayGeometry.wire(card)
    var tip = Zeno_OverlayPoint()
    tip.xPt = pane.minX
    tip.yPt = pane.midY
    placement.arrowTip = tip
    placement.side = .left
    placement.ring = OverlayGeometry.wire(pane)
    layout.placements = [placement]
    layout.spotlight.card = measured.id
    layout.spotlight.cutout = OverlayGeometry.wire(pane)
    return layout
  }
}

extension NSView {
  /// Every view under this one of a type, this one included, in drawing order.
  func descendants<View: NSView>(_ type: View.Type) -> [View] {
    var found: [View] = []
    var pending: [NSView] = [self]
    while !pending.isEmpty {
      let view = pending.removeFirst()
      if let match = view as? View { found.append(match) }
      pending.append(contentsOf: view.subviews)
    }
    return found
  }
}
