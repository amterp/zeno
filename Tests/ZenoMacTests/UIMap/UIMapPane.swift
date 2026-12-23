import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let paneScreens: [MapScreen] =
    paneHeaderStates + paneHeaderDetails + paneBorders + paneZoom + paneDrags + paneFind
    + paneCopyMode + paneNotices
}

private let headerSources = [
  "Sources/ZenoMac/PaneHeader.swift", "Sources/ZenoMac/PaneChrome.swift",
]

extension MapStage {
  /// A window whose first tab holds these panes, sized so that together they are `widthPt` wide.
  func panes(
    _ panes: [MapPane], widthPt: CGFloat = 720, heightPt: CGFloat = 360, keyboard: PaneKey? = nil,
    tree: PaneTree? = nil
  ) -> ZenoWindow {
    let scene = MapScene.holding(
      [MapTab(label: "atlas", panes: panes)], keyboard: keyboard, tree: tree)
    return themedWindow(scene.sized(widthPt + SidebarModel.width, heightPt))
  }
}

/// The header of one pane and the first lines under it.
@MainActor
private func header(
  _ name: String, group: String, _ title: String, when: String, leadsTo: [String] = [],
  widthPt: CGFloat = 720, script: MapScript? = nil,
  _ subject: @escaping @MainActor () -> MapPane
) -> MapScreen {
  MapScreen(
    id: "panes.\(name)", group: group, title: title, when: when, sources: headerSources,
    leadsTo: leadsTo
  ) { stage in
    let pane = subject()
    let shell = stage.panes([pane], widthPt: widthPt)
    let chrome = try stage.chrome(pane.key, in: shell)
    if let script { try stage.show(script, in: chrome) }
    return try await stage.pictureOfHeader(pane.key, in: shell, depthPt: script == nil ? 90 : 190)
  }
}

@MainActor
private func badge(_ text: String, _ tone: Zeno_PaneDecoration.Tone) -> Zeno_PaneDecoration {
  .with {
    $0.plugin = "review"
    $0.key = text
    $0.kind = .badge
    $0.text = text
    $0.tone = tone
  }
}

extension MapScreen {
  private static let states = "Header in each state"
  private static let details = "Header details"
  private static let borders = "Borders and colors"
  private static let zoom = "Zoom"

  // MARK: States

  static let paneHeaderStates: [MapScreen] = [
    MapScreen(
      id: "panes.every-state", group: states, title: "Every state side by side",
      when: "A tab holds an agent in each state Zeno can show. This is for comparing the headers.",
      sources: headerSources, leadsTo: ["panes.header-blocked", "panes.header-crashed"]
    ) { stage in
      let panes = everyState()
      let shell = stage.panes(
        panes, heightPt: 860, keyboard: panes[0].key, tree: MapScene.rows(panes.map(\.leaf)))
      let first = try stage.chrome(panes[0].key, in: shell)
      let origin = try stage.place(first.bounds, of: first).minX
      let whole = try await stage.picture(of: shell.window)
      return try stage.crop(whole, to: CGRect(x: origin, y: 0, width: 720, height: 860))
    },
    header(
      "header-working", group: states, "Working", when: "An agent is in the middle of a turn."
    ) { MapPane("p1", "otter", MapScene.claude("working", context: 42)) },
    header(
      "header-blocked", group: states, "Blocked",
      when: "An agent stopped to ask you something. Its question is in the terminal under it.",
      script: .approval
    ) { MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 7, context: 81)) },
    header(
      "header-stuck", group: states, "Stuck",
      when: "The agent's program has stopped reading what you type."
    ) { MapPane("p1", "otter", MapScene.claude("stuck", minutesAgo: 3)) },
    header(
      "header-waiting", group: states, "Waiting",
      when: "An agent ended its turn to wait for work it started, and said what."
    ) { MapPane("p1", "otter", MapScene.claude("waiting") { $0.waiting = "the staging deploy" }) },
    header(
      "header-done", group: states, "Done",
      when: "An agent finished while you were looking at something else."
    ) { MapPane("p1", "otter", MapScene.claude("done", minutesAgo: 12)) },
    header(
      "header-idle", group: states, "Idle", when: "An agent has finished and you have seen it."
    ) { MapPane("p1", "otter", MapScene.claude("idle", minutesAgo: 95)) },
    header(
      "header-crashed", group: states, "Crashed",
      when: "The agent's program died and left you at the shell it was started from.",
      script: .crash
    ) {
      MapPane("p1", "otter", MapScene.claude("crashed", minutesAgo: 2) { $0.crash = "SIGSEGV" })
    },
    header(
      "header-command-error", group: states, "Shell command failed",
      when: "A command that ran for a while in a plain shell ended with an error.", script: .build
    ) {
      MapPane(
        "p1", "moth", MapScene.command("error", "cargo build --release", message: "exit 101")
      ) { $0.harness = "" }
    },
    header(
      "header-unknown", group: states, "Unknown",
      when: "Zeno has not been able to tell what the agent is doing."
    ) { MapPane("p1", "otter", PaneAgent(state: "unknown")) },
    header(
      "header-unreachable", group: states, "Unreachable",
      when: "The connection to the pane's machine dropped. The last text it drew stays."
    ) {
      MapPane("p1", "kestrel", MapScene.claude("unreachable") { $0.lastState = "working" }) {
        $0.daemon = MapScene.devenv
        $0.directory = "/home/me/api"
      }
    },
  ]

  // MARK: Details

  static let paneHeaderDetails: [MapScreen] = [
    header(
      "header-named", group: details, "Named pane",
      when: "You rename a pane. Its header then has room for the directory too."
    ) {
      MapPane("p1", "otter", MapScene.claude("working", context: 42)) { $0.name = "Release build" }
    },
    header(
      "header-plugins", group: details, "Plugin badges",
      when: "Plugins put badges on the pane beside the agent's callsign."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") {
          $0.decorations += [badge("PR open", .ok), badge("CI", .error)]
        })
    },
    header(
      "header-progress", group: details, "Progress at 62 percent",
      when: "A program in the pane reports how far along it is. A line fills along the header."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") { $0.progress = .init(state: "running", percent: 62) })
    },
    header(
      "header-progress-failed", group: details, "Progress failed",
      when: "The program reports that what it was doing failed."
    ) {
      MapPane(
        "p1", "otter", MapScene.claude("idle") { $0.progress = .init(state: "error", percent: 62) })
    },
    header(
      "header-plugin-progress", group: details, "Progress from a plugin",
      when: "A plugin reports a deploy's progress, with words of its own, in place of the model."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") {
          $0.decorations.append(
            .with {
              $0.plugin = "deploy"
              $0.key = "deploy"
              $0.kind = .status
              $0.text = "Deploying to staging 35%"
              $0.tone = .info
              $0.progressPercent = 35
            })
        })
    },
    MapScreen(
      id: "panes.header-narrow", group: details, title: "Narrower and narrower",
      when: "You split a pane until its header has to drop things: the directory first, then the "
        + "context bar, then most of the name.",
      sources: headerSources
    ) { stage in
      let widths: [CGFloat] = [440, 340, 250, 170, 110]
      let panes = widths.indices.map { index in
        MapPane(
          "p\(index + 1)", ["otter", "heron", "lynx", "badger", "finch"][index],
          MapScene.claude("blocked", minutesAgo: 7, context: 81)
        ) { $0.name = "Release build for 1.5" }
      }
      var tree = panes.last!.leaf
      var held = widths.last!
      for (pane, width) in zip(panes, widths).reversed().dropFirst() {
        held += width + PaneTree.dividerThickness
        tree = .split(
          axis: .columns, ratio: width / (held - PaneTree.dividerThickness), first: pane.leaf,
          second: tree)
      }
      let shell = stage.panes(panes, widthPt: held, keyboard: panes[0].key, tree: tree)
      let whole = try await stage.picture(of: shell.window)
      return try stage.crop(
        whole, to: CGRect(x: SidebarModel.width, y: 0, width: held, height: 110))
    },
    MapScreen(
      id: "panes.header-hover", group: details, title: "Pointer over the name",
      when: "You rest the pointer on the name in a top row header. A pill marks the part that "
        + "drags the pane, and the menu button appears.",
      sources: headerSources, leadsTo: ["panes.header-menu-hover"]
    ) { stage in
      try await hovered(stage, over: \.identity)
    },
    MapScreen(
      id: "panes.header-menu-hover", group: details, title: "Pointer over the menu button",
      when: "You move the pointer onto the three dots that open the pane's menu.",
      sources: headerSources
    ) { stage in
      try await hovered(stage, over: \.menuButton)
    },
    MapScreen(
      id: "panes.short", group: details, title: "Panes too short for a header",
      when: "You squeeze two panes under 60 points tall. They give up their headers to keep "
        + "a few lines of text.",
      sources: headerSources
    ) { stage in
      let panes = [
        MapPane("p1", "otter", MapScene.claude("working")),
        MapPane("p2", "heron", MapScene.claude("blocked")),
        MapPane("p3", "moth", MapScene.agent("idle")) { $0.harness = "" },
      ]
      let tree = PaneTree.split(
        axis: .rows, ratio: 0.7, first: panes[0].leaf,
        second: .split(axis: .rows, ratio: 0.5, first: panes[1].leaf, second: panes[2].leaf))
      let shell = stage.panes(panes, tree: tree)
      let whole = try await stage.picture(of: shell.window)
      return try stage.crop(
        whole, to: CGRect(x: SidebarModel.width, y: 0, width: 720, height: 360))
    },
  ]

  private struct Spots {
    let header: PaneHeaderView
    @MainActor var identity: NSPoint { NSPoint(x: 60, y: header.bounds.midY) }
    @MainActor var menuButton: NSPoint {
      NSPoint(x: header.menuButton.frame.midX, y: header.bounds.midY)
    }
  }

  private static func hovered(_ stage: MapStage, over spot: KeyPath<Spots, NSPoint>) async throws
    -> NSBitmapImageRep
  {
    let pane = MapPane("p1", "otter", MapScene.claude("working", context: 42))
    let shell = stage.panes([pane])
    let header = try stage.chrome(pane.key, in: shell).header
    let point = Spots(header: header)[keyPath: spot]
    header.hover(at: point)
    if header.pressTarget(at: point) == .menuButton,
      let moved = NSEvent.mouseEvent(
        with: .mouseMoved, location: header.convert(point, to: nil), modifierFlags: [],
        timestamp: 0, windowNumber: shell.window.windowNumber, context: nil, eventNumber: 0,
        clickCount: 0, pressure: 0)
    {
      header.menuButton.mouseEntered(with: moved)
    }
    return try await stage.pictureOfHeader(pane.key, in: shell)
  }

  // MARK: Borders and colors

  static let paneBorders: [MapScreen] = [
    MapScreen(
      id: "panes.focus", group: borders, title: "Focused beside unfocused",
      when: "Two panes sit side by side and you are typing into the left one.",
      sources: ["Sources/ZenoMac/PaneChrome.swift"]
    ) { stage in
      try await pair(
        stage, MapPane("p1", "otter", MapScene.claude("working")),
        MapPane("p2", "heron", MapScene.claude("idle")))
    },
    MapScreen(
      id: "panes.asking-pair", group: borders, title: "Blocked beside stuck",
      when: "Two panes both want you, and you are typing into the blocked one.",
      sources: ["Sources/ZenoMac/PaneChrome.swift", "Sources/ZenoMac/PaneHeader.swift"]
    ) { stage in
      try await pair(
        stage, MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 7)),
        MapPane("p2", "heron", MapScene.claude("stuck", minutesAgo: 3)))
    },
    MapScreen(
      id: "panes.colors", group: borders, title: "Colored panes",
      when: "You give each pane a color. The callsign sits on a chip of that color.",
      sources: headerSources
    ) { stage in
      let colors = ["red", "green", "yellow", "blue", "magenta", "cyan", "#ff7a00"]
      let names = ["otter", "heron", "lynx", "badger", "finch", "wren", "moth"]
      let panes = zip(names, colors).enumerated().map { index, pair in
        MapPane("p\(index + 1)", pair.0, MapScene.claude(index == 1 ? "blocked" : "working")) {
          $0.color = pair.1
        }
      }
      let shell = stage.panes(
        panes, heightPt: 600, tree: MapScene.rows(panes.map(\.leaf)))
      let whole = try await stage.picture(of: shell.window)
      return try stage.crop(
        whole, to: CGRect(x: SidebarModel.width, y: 0, width: 720, height: 600))
    },
  ]

  private static func pair(_ stage: MapStage, _ first: MapPane, _ second: MapPane) async throws
    -> NSBitmapImageRep
  {
    let shell = stage.panes([first, second], widthPt: 900, heightPt: 300)
    let whole = try await stage.picture(of: shell.window)
    return try stage.crop(whole, to: CGRect(x: SidebarModel.width, y: 0, width: 900, height: 300))
  }

  // MARK: Zoom

  static let paneZoom: [MapScreen] = [
    MapScreen(
      id: "panes.zoomed", group: zoom, title: "One pane zoomed",
      when: "You zoom a pane, which covers the others in its tab. Clicking the arrows in its "
        + "header puts them back.",
      sources: headerSources, leadsTo: ["window.busy"]
    ) { stage in
      try await zoomed(stage, showing: 1)
    },
    MapScreen(
      id: "panes.zoomed-pair", group: zoom, title: "Two panes zoomed together",
      when: "You pick two of a tab's three panes and zoom them.", sources: headerSources
    ) { stage in
      try await zoomed(stage, showing: 2)
    },
    MapScreen(
      id: "panes.zoom-selection", group: zoom, title: "Choosing panes to zoom",
      when: "You cmd-click two headers to pick their panes. A thin outline marks each.",
      sources: headerSources, leadsTo: ["panes.zoomed-pair", "sidebar.zoom-selection"]
    ) { stage in
      let panes = trio().map { pane in
        var pane = pane
        pane.isZoomSelected = pane.id != "p2"
        return pane
      }
      let shell = stage.panes(panes, widthPt: 900, heightPt: 300, keyboard: panes[1].key)
      let whole = try await stage.picture(of: shell.window)
      return try stage.crop(
        whole, to: CGRect(x: SidebarModel.width, y: 0, width: 900, height: 300))
    },
  ]

  private static func trio() -> [MapPane] {
    [
      MapPane("p1", "otter", MapScene.claude("working")),
      MapPane("p2", "heron", MapScene.claude("idle")),
      MapPane("p3", "lynx", MapScene.claude("done", minutesAgo: 6)),
    ]
  }

  private static func zoomed(_ stage: MapStage, showing count: Int) async throws
    -> NSBitmapImageRep
  {
    var scene = MapScene.holding([MapTab(label: "atlas", panes: trio())])
    scene.contents = zoomedContents(trio(), showing: count)
    let shell = stage.themedWindow(scene.sized(900 + SidebarModel.width, 400))
    return try await stage.picture(of: shell.window)
  }
}
