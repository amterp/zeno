import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

/// A card of the built-in tour, as `plugins/tour` publishes it.
///
/// `tools/ui-map/tour-cards.lua` walks the real plugin and prints what it publishes, so a change
/// to the tour's words or buttons reaches the map with no change here.
struct TourCard: Decodable {
  struct Target: Decodable {
    var role: String
    var position: String?
  }
  struct Body: Decodable { var markdown: String }
  struct Button: Decodable { var id, label: String }
  struct Card: Decodable {
    var title: String
    var body: Body
    var shortcut: String?
    var status: String?
    var actions: [Button]?
  }
  struct Question: Decodable {
    var body: String
    var options: [String]
  }
  struct Spec: Decodable {
    var at: Target
    var emphasis: String?
    var card: Card
  }

  var name: String
  /// The callsign of the pane it points at.
  var pane: String?
  /// The panes open in the practice tab, in order.
  var panes: [String]
  /// The hidden helper under the demo agent, if there is one.
  var helper: String?
  /// The page of the canvas open beside them, if there is one.
  var page: String?
  /// The question waiting for an answer, if there is one.
  var question: Question?
  var spec: Spec

  private struct Report: Decodable {
    struct File: Decodable { var cases: [Case] }
    struct Case: Decodable {
      var name: String
      var ok: Bool
      var error: String?
      var output: [String]?
    }
    var files: [File]
  }

  @MainActor private static var cards: [String: TourCard]?

  @MainActor static func named(_ name: String) throws -> TourCard {
    if cards == nil {
      let output = try MapTool.zeno([
        "plugin", "test", MapTool.path("plugins/tour"), MapTool.path("tools/ui-map/tour-cards.lua"),
        "--json",
      ])
      let cases = try JSONDecoder().decode(Report.self, from: output).files.flatMap(\.cases)
      for failed in cases where !failed.ok {
        Issue.record("tour-cards.lua, \(failed.name): \(failed.error ?? "failed")")
      }
      let decoder = JSONDecoder()
      let found = try cases.flatMap { $0.output ?? [] }.map {
        try decoder.decode(TourCard.self, from: Data($0.utf8))
      }
      cards = Dictionary(uniqueKeysWithValues: found.map { ($0.name, $0) })
    }
    return try #require(cards?[name], "tour-cards.lua printed no card called \(name)")
  }

  /// The card as the core hands it to the shell.
  @MainActor func view(on target: String) -> Zeno_OverlayCardView {
    .with { view in
      view.id = "tour"
      view.daemonID = MapScene.laptop
      view.generation = 1
      view.target = target
      view.provenance = "tour on \(MapScene.laptop)"
      view.answerable = true
      view.layer = .guide
      if spec.at.position != nil {
        view.inside = .with { $0.position = .center }
      } else {
        view.beside = .with { ($0.side, $0.gapPt) = (.auto, 8) }
      }
      view.emphasis =
        switch spec.emphasis {
        case "ring": .ring
        case "spotlight": .spotlight
        default: .none
        }
      view.content = .with { content in
        content.title = spec.card.title
        content.body = Self.blocks(spec.card.body.markdown)
        content.status = spec.card.status ?? ""
        content.actions = (spec.card.actions ?? []).map { button in
          .with { ($0.id, $0.label) = (button.id, button.label) }
        }
        if let action = spec.card.shortcut?.replacingOccurrences(of: "core.", with: ""),
          let bound = MapCore.defaultBindings.first(where: { $0.action == action })
        {
          content.shortcut = .with {
            ($0.action, $0.key, $0.modifiers) = (bound.action, bound.key, bound.modifiers)
          }
        }
      }
    }
  }

  /// The question as the banner the card points at.
  @MainActor var banner: Zeno_Banner? {
    question.map { question in
      .with {
        ($0.daemonID, $0.group, $0.seq) = (MapScene.laptop, "human+zeno", 1)
        $0.author = "@zeno"
        $0.atMs = mapTimeMs(14, 32, 7)
        $0.body = Self.blocks(question.body)
        $0.answers = question.options
      }
    }
  }

  /// The tour's Markdown: paragraphs with `code` in them, and fenced blocks. The core parses the
  /// whole language, and answers no request to parse some.
  private static func blocks(_ markdown: String) -> [Zeno_MarkdownBlock] {
    markdown.components(separatedBy: "```").enumerated().flatMap { at, part in
      if at % 2 == 1 {
        let lines = part.split(separator: "\n", omittingEmptySubsequences: false)
        return [
          Zeno_MarkdownBlock.with {
            $0.code = .with {
              $0.language = String(lines.first ?? "")
              $0.text = lines.dropFirst().joined(separator: "\n").trimmingCharacters(in: .newlines)
            }
          }
        ]
      }
      return part.components(separatedBy: "\n\n").compactMap { paragraph in
        let text = paragraph.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        return .with {
          $0.paragraph.runs = text.components(separatedBy: "`").enumerated().map { at, run in
            .with { ($0.text, $0.code) = (run, at % 2 == 1) }
          }
        }
      }
    }
  }
}

/// Runs this checkout's own `zeno`, which `ui-map render` builds.
enum MapTool {
  static let root = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    .deletingLastPathComponent()

  static func path(_ relative: String) -> String { root.appendingPathComponent(relative).path }

  static func zeno(_ arguments: [String]) throws -> Data {
    let process = Process()
    let output = Pipe()
    process.executableURL = root.appendingPathComponent("target/debug/zeno")
    process.arguments = arguments
    process.standardInput = FileHandle.nullDevice
    process.standardOutput = output
    try process.run()
    let data = output.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    return data
  }
}

extension MapScreen {
  private static func tour(
    _ name: String, _ title: String, when: String, card: String, leadsTo: [String] = []
  ) -> MapScreen {
    MapScreen(
      id: "setup.tour-\(name)", group: "The tour", title: title, when: when,
      sources: [
        "plugins/tour/init.lua", "Sources/ZenoMac/Overlays/OverlayCard.swift",
        "Sources/ZenoMac/Overlays/OverlayHost.swift",
      ],
      leadsTo: leadsTo.map { "setup.tour-\($0)" }
    ) { stage in
      let card = try TourCard.named(card)
      if let banner = card.banner {
        let target = Zeno_OverlayTarget.with {
          ($0.id, $0.role, $0.daemonID) = ("target", .message, banner.daemonID)
          ($0.group, $0.number) = (banner.group, banner.seq)
        }
        let shell = try await stage.window(
          MapScene.practice(card),
          over: MapOverlays(banners: [banner], targets: [target], cards: [card.view(on: "target")]))
        stage.front(shell.window)
        return try await stage.screenshot(of: shell.window)
      }
      let page = card.page
      stage.answerFromCore { request in
        switch request.payload {
        case .layoutOverlays(let asked):
          return MainActor.assumeIsolated {
            .overlayLayout(TourLayout.answer(asked, card: card))
          }
        case .canvasPage:
          return page.map { .canvasRendered(MapCanvas.html($0)) }
        default: return nil
        }
      }
      let shell = stage.window(MapScene.practice(card))
      stage.front(shell.window)
      shell.overlays.reduceMotion = { true }
      let callsign = card.pane ?? "otter"
      let key = MapScene.key(callsign)
      let target = Zeno_OverlayTarget.with {
        $0.id = "target"
        $0.daemonID = key.daemon
        $0.paneID = key.pane
        $0.tabID = "t1"
        $0.role =
          switch card.spec.at.role {
          case "pane.header": .paneHeader
          case "sidebar.row": .sidebarRow
          case "window.chrome": .windowChrome
          default: .window
          }
      }
      shell.apply(
        overlays: .with {
          ($0.revision, $0.targets, $0.cards) = (1, [target], [card.view(on: "target")])
        })
      shell.overlays.layoutNow()
      if page != nil { try await stage.turn(milliseconds: 1200) }
      try await stage.turn(milliseconds: 250)
      shell.overlays.layoutNow()
      return try await stage.screenshot(of: shell.window)
    }
  }

  static var tourScreens: [MapScreen] {
    [
      tour(
        "welcome", "Welcome",
        when: "You start the tour from setup or the Help menu. It opens a practice window.",
        card: "welcome", leadsTo: ["split", "closing", "select-a-pane"]),
      tour(
        "split", "1. Split", when: "You start the tour. Splitting the pane moves it on.",
        card: "split", leadsTo: ["sidebar", "welcome", "pane-closed", "tab-moved"]),
      tour(
        "sidebar", "2. The sidebar", when: "You split the pane.", card: "sidebar",
        leadsTo: ["zoom", "split"]),
      tour(
        "zoom", "3. Zoom", when: "You went back to the first pane from the sidebar.",
        card: "zoom", leadsTo: ["omni-bar", "sidebar"]),
      tour(
        "omni-bar", "4. Omni bar", when: "You zoomed a pane and put it back.", card: "omni-bar",
        leadsTo: ["agents-starting", "zoom"]),
      tour(
        "agents-starting", "5. Agents, starting",
        when: "You floated a pane. The card offers to start a stand-in agent.",
        card: "agents-starting", leadsTo: ["agents", "agents-failed"]),
      tour(
        "agents", "5. Agents", when: "The stand-in agent runs beside your pane.", card: "agents",
        leadsTo: ["helpers-starting", "omni-bar"]),
      tour(
        "agents-failed", "5. The agent did not start",
        when: "The stand-in agent could not be started.", card: "agents-failed",
        leadsTo: ["helpers-starting"]),
      tour(
        "helpers-starting", "6. Helpers, starting", when: "You go on from the agent.",
        card: "helpers-starting", leadsTo: ["helpers"]),
      tour(
        "helpers", "6. Helpers", when: "The agent's helper is at work, hidden under it.",
        card: "helpers", leadsTo: ["helpers-replied", "helpers-overdue"]),
      tour(
        "helpers-replied", "6. The helper replied", when: "The helper's message woke the agent.",
        card: "helpers-replied", leadsTo: ["canvas-opening"]),
      tour(
        "helpers-overdue", "6. The helper said nothing",
        when: "The helper has not replied after 15 seconds.", card: "helpers-overdue",
        leadsTo: ["helpers-starting", "canvas-opening"]),
      tour(
        "canvas-opening", "7. Canvas, opening", when: "You go on from the helper.",
        card: "canvas-opening", leadsTo: ["canvas"]),
      tour(
        "canvas", "7. Canvas",
        when: "A page opens beside the agent. Its button sends your choice and moves the tour on.",
        card: "canvas", leadsTo: ["answer-starting"]),
      tour(
        "answer-starting", "8. Answer a question, starting", when: "You go on from the canvas.",
        card: "answer-starting", leadsTo: ["answer"]),
      tour(
        "answer", "8. Answer a question", when: "The agent asks you something in a banner.",
        card: "answer", leadsTo: ["answered"]),
      tour(
        "answered", "8. The answer arrived", when: "You pick an answer on the banner.",
        card: "answered", leadsTo: ["programmable"]),
      tour(
        "programmable", "9. Programmable", when: "You go on from the question.",
        card: "programmable", leadsTo: ["programmable-spotlight", "snippet"]),
      tour(
        "programmable-spotlight", "9. Spotlight on", when: "You press Toggle Spotlight.",
        card: "programmable-spotlight", leadsTo: ["programmable", "snippet"]),
      tour(
        "snippet", "10. Run a snippet", when: "You press Next.", card: "snippet",
        leadsTo: ["snippet-run", "finish"]),
      tour(
        "snippet-run", "10. The snippet ran", when: "You press Run snippet.", card: "snippet-run",
        leadsTo: ["finish"]),
      tour(
        "finish", "Finished", when: "You finish the last step.", card: "finish",
        leadsTo: ["closing", "welcome"]),
      tour(
        "closing", "Closing the practice window", when: "You press Close practice window.",
        card: "closing"),
      tour(
        "pane-closed", "The practice pane closed",
        when: "You close the pane the tour was pointing at.", card: "pane-closed",
        leadsTo: ["split", "closing"]),
      tour(
        "tab-moved", "The practice tab moved",
        when: "You move the practice tab to another window.", card: "tab-moved",
        leadsTo: ["split"]),
      tour(
        "select-a-pane", "Another window is in front",
        when: "You start the tour from its card while another window has the keyboard.",
        card: "select-a-pane", leadsTo: ["split"]),
    ]
  }
}

/// Where one card goes, by the rules of `crates/zeno-core/src/overlay/layout.rs`. The core lays
/// out only the cards a daemon published to it.
@MainActor
private enum TourLayout {
  static func answer(_ asked: Zeno_LayoutOverlays, card: TourCard) -> Zeno_OverlayLayout {
    .with { layout in
      layout.revision = asked.revision
      layout.layoutEpoch = asked.layoutEpoch
      guard let measured = asked.measured.first, let geometry = asked.targets.first else { return }
      let safe = OverlayGeometry.rect(asked.safeRect)
      let size = CGSize(width: measured.widthPt, height: measured.heightPt)
      let target = OverlayGeometry.rect(geometry.visibleRect)
      var placement = Zeno_OverlayPlacement()
      placement.id = measured.id
      placement.presentation = .shown
      if card.spec.at.position != nil {
        placement.rect = OverlayGeometry.wire(
          CGRect(
            x: safe.midX - size.width / 2, y: safe.midY - size.height / 2, width: size.width,
            height: size.height))
      } else {
        let body = geometry.hasPaneBodyRect ? OverlayGeometry.rect(geometry.paneBodyRect) : nil
        var places = around(target, size, in: safe)
        if let body { places.removeAll { $0.rect.intersects(body) } }
        var isAttached = true
        if places.isEmpty, let body {
          places = around(target.union(body), size, in: safe)
          isAttached = false
        }
        if places.isEmpty {
          places = around(target, size, in: safe)
          isAttached = true
        }
        guard let place = places.max(by: { $0.roomPt2 < $1.roomPt2 }) else { return }
        placement.rect = OverlayGeometry.wire(place.rect)
        if isAttached {
          placement.side = place.side
          placement.arrowTip = tip(of: place, on: target)
        }
        placement.ring = OverlayGeometry.wire(target)
        if card.spec.emphasis == "spotlight" {
          layout.spotlight.card = measured.id
          layout.spotlight.cutout = OverlayGeometry.wire(target)
        }
      }
      layout.placements = [placement]
    }
  }

  private struct Place {
    var side: Zeno_OverlayCardSide
    var rect: CGRect
    var roomPt2: CGFloat
  }

  private static func around(_ target: CGRect, _ size: CGSize, in safe: CGRect) -> [Place] {
    let gap: CGFloat = 8
    let x = max(safe.minX, min(target.midX - size.width / 2, safe.maxX - size.width))
    let y = max(safe.minY, min(target.midY - size.height / 2, safe.maxY - size.height))
    let all = [
      Place(
        side: .below, rect: CGRect(origin: CGPoint(x: x, y: target.maxY + gap), size: size),
        roomPt2: safe.width * (safe.maxY - target.maxY - gap)),
      Place(
        side: .above,
        rect: CGRect(origin: CGPoint(x: x, y: target.minY - gap - size.height), size: size),
        roomPt2: safe.width * (target.minY - gap - safe.minY)),
      Place(
        side: .right, rect: CGRect(origin: CGPoint(x: target.maxX + gap, y: y), size: size),
        roomPt2: safe.height * (safe.maxX - target.maxX - gap)),
      Place(
        side: .left,
        rect: CGRect(origin: CGPoint(x: target.minX - gap - size.width, y: y), size: size),
        roomPt2: safe.height * (target.minX - gap - safe.minX)),
    ]
    return all.filter { safe.insetBy(dx: -0.5, dy: -0.5).contains($0.rect) }
  }

  private static func tip(of place: Place, on target: CGRect) -> Zeno_OverlayPoint {
    let corner: CGFloat = 20
    let x = max(place.rect.minX + corner, min(target.midX, place.rect.maxX - corner))
    let y = max(place.rect.minY + corner, min(target.midY, place.rect.maxY - corner))
    let tip: CGPoint =
      switch place.side {
      case .below: CGPoint(x: x, y: target.maxY)
      case .above: CGPoint(x: x, y: target.minY)
      case .right: CGPoint(x: target.maxX, y: y)
      default: CGPoint(x: target.minX, y: y)
      }
    return .with { ($0.xPt, $0.yPt) = (tip.x, tip.y) }
  }
}

extension MapScene {
  /// The tour's practice window, with the panes that are open at a card.
  @MainActor static func practice(_ card: TourCard) -> MapScene {
    var scene = MapScene()
    scene.sizePt = CGSize(width: 1100, height: 680)
    let canvas = card.page == nil ? nil : MapScreen.canvas(.html, "Auth Refresh Audit")
    let panes = card.panes.enumerated().map { at, callsign in
      let isCanvas = callsign == "cedar"
      let agent = callsign == "maple"
      let pane = Self.pane(
        key(callsign), at + 1, callsign,
        beside: isCanvas ? "Auth Refresh Audit" : agent ? "tour · demo-agent" : "~ · zsh",
        directory: "/Users/me")
      return isCanvas ? pane.copy(canvas: canvas) : pane
    }
    let leaves = card.panes.map { callsign in
      PaneTree.pane(
        PaneTree.Leaf(
          daemon: laptop, paneID: callsign, linkSocketPath: nil,
          canvas: callsign == "cedar" ? canvas : nil))
    }
    let tree = leaves.dropFirst().reversed().reduce(nil as PaneTree?) { rest, leaf in
      rest.map { .split(axis: .columns, ratio: 0.45, first: leaf, second: $0) } ?? leaf
    }
    scene.roster = Roster(
      tabs: [
        Roster.Tab(
          id: "t1", daemons: [laptop], place: 1, press: 1, label: "~", onScreen: true, panes: panes)
      ],
      machines: [Roster.Machine(id: laptop, state: "connected", panes: panes.count)])
    for pane in panes where pane.canvas == nil {
      scene.agents[pane.key] = agent(
        pane.callsign == "maple" ? "working" : "idle", minutesAgo: 1)
    }
    if card.name == "snippet-run" {
      scene.agents[panes[0].key]?.decorations = [
        .with {
          $0.kind = .badge
          $0.text = "Live Lua"
          $0.tone = .info
        }
      ]
    }
    scene.contents = contents(
      tree.map { .split(axis: .columns, ratio: 0.4, first: leaves[0], second: $0) } ?? leaves[0],
      keyboard: panes[0].key)
    guard let helper = card.helper else { return scene }
    let hidden = Self.pane(key(helper), 0, helper, beside: "tour · helper", onScreen: false)
      .copy(parent: "maple", under: "maple")
    return scene.hiding([(hidden, agent("working", minutesAgo: 1))])
  }
}
