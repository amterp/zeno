import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

private let listSources = [
  "Sources/ZenoMac/Sidebar.swift", "Sources/ZenoMac/SidebarRow.swift",
]

@MainActor
private func otter() -> MapPane {
  MapPane("p1", "otter", MapScene.claude("working", context: 42)) {
    $0.title = "Fix checkout totals"
  }
}

@MainActor
private func heron() -> MapPane {
  MapPane("p2", "heron", MapScene.claude("idle", minutesAgo: 30, context: 12))
}

/// A lead with helpers in several states, one of them a helper of a helper.
@MainActor
private func lead(open: Bool, count: Int = 5) -> [MapPane] {
  let helpers: [(String, PaneAgent)] = [
    ("lynx", MapScene.claude("working", context: 22)),
    ("badger", MapScene.claude("blocked", minutesAgo: 3, context: 61)),
    ("finch", MapScene.claude("done", minutesAgo: 8, context: 35)),
    ("wren", MapScene.claude("idle", minutesAgo: 20, context: 9)),
    ("moth", PaneAgent(state: "unknown")),
  ]
  var panes = [otter()]
  panes[0].showsHelpers = open
  for index in 0..<count {
    let (name, agent) = helpers[index % helpers.count]
    panes.append(
      MapPane("h\(index)", index < helpers.count ? name : "\(name)-\(index)", agent) {
        $0.madeBy = "p1"
        $0.isOnScreen = false
      })
  }
  return panes
}

/// Another tab with one agent in it, so that the list is one of several tabs.
@MainActor
private func docs() -> MapTab {
  MapTab(
    label: "docs",
    panes: [
      MapPane("d1", "kestrel", MapScene.claude("idle", minutesAgo: 50, context: 28)) {
        $0.directory = "/Users/me/src/atlas-docs"
      }
    ])
}

@MainActor
private func list(
  _ name: String, group: String, _ title: String, when: String, leadsTo: [String] = [],
  hiddenCollapsed: Bool = false, widthPt: CGFloat = 260, sources: [String] = listSources,
  prepare: @escaping @MainActor (ZenoWindow) -> Void = { _ in },
  _ scene: @escaping @MainActor () -> MapScene
) -> MapScreen {
  MapScreen(
    id: "sidebar.\(name)", group: group, title: title, when: when, sources: sources,
    leadsTo: leadsTo
  ) { stage in
    let shell = stage.list(scene(), widthPt: widthPt, hiddenCollapsed: hiddenCollapsed)
    prepare(shell)
    return try await stage.pictureOfRows(in: shell)
  }
}

extension MapScreen {
  private static let helpers = "Helpers"
  private static let tabs = "Tabs and sections"
  private static let machines = "Machines"
  private static let gestures = "Chords and dragging"
  private static let kinds = "Other kinds of row"

  // MARK: Helpers

  static let sidebarHelpers: [MapScreen] = [
    list(
      "helpers-folded", group: helpers, "Helpers as pills",
      when: "An agent made five helper agents. Each is a small pill on its row.",
      leadsTo: ["sidebar.helpers-open"]
    ) { .holding([MapTab(label: "atlas", panes: lead(open: false) + [heron()])]) },
    list(
      "helpers-open", group: helpers, "Helpers listed",
      when: "You click the pills. Each helper gets a line under the agent that made it.",
      leadsTo: ["sidebar.helpers-folded"]
    ) { .holding([MapTab(label: "atlas", panes: lead(open: true) + [heron()])]) },
    list(
      "helpers-many", group: helpers, "More helpers than fit",
      when: "An agent made 34 helpers. The most urgent pills stay and the rest are counted."
    ) { .holding([MapTab(label: "atlas", panes: lead(open: false, count: 34) + [heron()])]) },
    list(
      "helper-selected", group: helpers, "Typing into a helper",
      when: "You click a helper in the open list, and its line takes the keyboard."
    ) {
      .holding(
        [MapTab(label: "atlas", panes: lead(open: true) + [heron()])],
        keyboard: MapScene.key("h1"))
    },
    MapScreen(
      id: "sidebar.tooltip-helper", group: helpers, title: "Hovering a helper's pill",
      when: "You rest the pointer on one pill to see which helper it is.", sources: listSources
    ) { stage in
      let shell = stage.list(
        .holding([MapTab(label: "atlas", panes: lead(open: false) + [heron()])]))
      let pills = try #require(stage.sidebar(of: shell).rowView(at: 1)?.helperPills)
      let text = try #require(pills.toolTip(forPill: 1))
      let rows = try await stage.pictureOfRows(in: shell)
      return try stage.adding(tooltip: text, at: CGPoint(x: 58, y: 100), to: rows)
    },
  ]

  // MARK: Tabs and sections

  static let sidebarGroups: [MapScreen] = [
    list(
      "tabs", group: tabs, "Several tabs",
      when: "The window holds three tabs. The one on screen is raised and named in full.",
      leadsTo: ["sidebar.tab-folded"]
    ) {
      .holding([
        MapTab(label: "atlas", panes: [otter(), heron()]), docs(),
        MapTab(
          label: "side projects",
          panes: [
            MapPane("s1", "finch", MapScene.claude("done", minutesAgo: 12)),
            MapPane("s2", "moth", MapScene.agent("idle")) { $0.harness = "" },
          ]),
      ])
    },
    list(
      "tab-folded", group: tabs, "Folded tabs",
      when: "You fold two tabs. Each caption keeps an icon for every agent inside it.",
      leadsTo: ["sidebar.tabs"]
    ) {
      .holding([
        MapTab(label: "atlas", panes: [otter(), heron()]),
        MapTab(
          label: "review",
          panes: [
            MapPane("r1", "lynx", MapScene.claude("blocked", minutesAgo: 3)),
            MapPane("r2", "finch", MapScene.claude("done", minutesAgo: 12)),
            MapPane("r3", "wren", MapScene.claude("working")),
          ], isFolded: true),
        MapTab(
          label: "load tests",
          panes: (1...14).map {
            MapPane(
              "l\($0)", "vole-\($0)",
              MapScene.claude($0 == 13 ? "blocked" : $0 % 3 == 0 ? "done" : "working"))
          }, isFolded: true),
      ])
    },
    list(
      "tab-colors", group: tabs, "Colored tabs and panes",
      when: "You give tabs and panes colors from their right-click menus."
    ) {
      let colored = ["red", "green", "yellow", "blue", "magenta", "cyan"]
      let names = ["otter", "heron", "lynx", "badger", "finch", "wren"]
      return .holding([
        MapTab(
          label: "atlas",
          panes: zip(colored, names).enumerated().map { index, pair in
            MapPane("p\(index + 1)", pair.1, MapScene.claude("working")) { $0.color = pair.0 }
          }, color: "magenta"),
        MapTab(label: "docs", panes: docs().panes, color: "cyan"),
        MapTab(
          label: "review",
          panes: [MapPane("r1", "vole", MapScene.claude("idle")) { $0.color = "#ff7a00" }],
          isFolded: true, color: "yellow"),
      ])
    },
    list(
      "long-tab-names", group: tabs, "Long tab names",
      when: "Tabs have names longer than the list is wide, one of them folded."
    ) {
      .holding([
        MapTab(label: "Integer cents migration for checkout and refunds", panes: [otter()]),
        MapTab(
          label: "Release 1.5 candidate builds and smoke tests",
          panes: [
            MapPane("r1", "lynx", MapScene.claude("blocked")),
            MapPane("r2", "finch", MapScene.claude("done")),
            MapPane("r3", "wren", MapScene.claude("working")),
          ], isFolded: true),
      ])
    },
    list(
      "many-panes", group: tabs, "More panes than chords",
      when: "A tab holds eleven panes. Only the first nine can be reached with a number."
    ) {
      let names = [
        "otter", "heron", "lynx", "badger", "finch", "wren", "moth", "vole", "newt", "kestrel",
        "stoat",
      ]
      let panes = names.enumerated().map {
        MapPane("p\($0 + 1)", $1, MapScene.claude($0 % 4 == 0 ? "working" : "idle"))
      }
      return .holding([MapTab(label: "atlas", panes: panes), docs()], tree: panes[0].leaf)
    },
    list(
      "hidden-open", group: tabs, "Hidden panes listed",
      when: "You hid three panes. They keep running and stay listed at the end.",
      leadsTo: ["sidebar.hidden-folded"]
    ) { withHidden() },
    list(
      "hidden-folded", group: tabs, "Hidden panes folded",
      when: "You click the Hidden heading. Its dot takes the color of the most urgent pane.",
      leadsTo: ["sidebar.hidden-open", "sidebar.tooltip-hidden"], hiddenCollapsed: true
    ) { withHidden() },
    MapScreen(
      id: "sidebar.tooltip-hidden", group: tabs, title: "Hovering the folded Hidden heading",
      when: "You rest the pointer on the heading to count what is hidden.", sources: listSources
    ) { stage in
      let shell = stage.list(withHidden(), hiddenCollapsed: true)
      let sidebar = try stage.sidebar(of: shell)
      let text = try #require(sidebar.rowView(at: sidebar.rows.count - 1)?.firstLineToolTip)
      let rows = try await stage.pictureOfRows(in: shell)
      return try stage.adding(
        tooltip: text, at: CGPoint(x: 60, y: rows.size.height - 4), to: rows)
    },
    MapScreen(
      id: "sidebar.tooltip-folded-tab", group: tabs, title: "Hovering a folded tab",
      when: "You rest the pointer on a folded tab to read who is in it.", sources: listSources
    ) { stage in
      let shell = stage.list(
        .holding([
          MapTab(label: "atlas", panes: [otter()]),
          MapTab(
            label: "review",
            panes: [
              MapPane("r1", "lynx", MapScene.claude("blocked")),
              MapPane("r2", "finch", MapScene.claude("done")),
              MapPane("r3", "wren", MapScene.claude("working")),
            ], isFolded: true),
        ]))
      let text = try #require(stage.sidebar(of: shell).rowView(at: 2)?.firstLineToolTip)
      let rows = try await stage.pictureOfRows(in: shell)
      return try stage.adding(
        tooltip: text, at: CGPoint(x: 60, y: rows.size.height - 4), to: rows)
    },
    list(
      "canvas", group: kinds, "Canvas",
      when: "An agent opened a document beside its terminal, which has a row of its own."
    ) {
      .holding([
        MapTab(
          label: "atlas",
          panes: [
            otter(),
            MapPane("c1", "stoat", nil) {
              $0.canvas = CanvasInfo(revision: 1, kind: .markdown, title: "Test results")
              $0.isOnScreen = false
            },
            MapPane("c2", "newt", nil) {
              $0.canvas = CanvasInfo(revision: 1, kind: .html, title: "")
              $0.isOnScreen = false
            },
          ])
      ])
    },
    list(
      "conversation", group: kinds, "Group conversation",
      when: "You open a group conversation as a pane. The agents in the group are marked.",
      prepare: markMembers
    ) { withConversation() },
    list(
      "messages", group: kinds, "Messages from an agent",
      when: "Two agents have written to you. The number beside an envelope "
        + "counts what you have not read.",
      prepare: writeToPerson
    ) { .holding([MapTab(label: "atlas", panes: [otter(), heron()])]) },
    list(
      "floating", group: kinds, "Panes floating over the window",
      when: "You float two panes over the window and minimize one. Neither is in a tab."
    ) {
      .holding(
        [MapTab(label: "atlas", panes: [otter(), heron()])],
        floating: [
          MapPane("f1", "finch", MapScene.claude("working")) { $0.isMinimized = false },
          MapPane("f2", "wren", MapScene.claude("idle", minutesAgo: 9)) {
            $0.isMinimized = true
            $0.isOnScreen = false
          },
        ])
    },
    list(
      "quick-terminal", group: kinds, "Quick terminal",
      when: "The quick terminal has been opened at least once, so its shell is listed.",
      leadsTo: ["window.quick-terminal"]
    ) {
      .holding(
        [MapTab(label: "atlas", panes: [otter(), heron()])],
        quickTerminal: MapPane("q1", "vole", MapScene.agent("idle")) {
          $0.harness = ""
          $0.name = "Quick Terminal"
          $0.directory = "/Users/me"
          $0.isOnScreen = false
        })
    },
    list(
      "zoomed", group: kinds, "While two panes are zoomed",
      when: "You zoom two of a tab's three panes. The one they cover is dimmed."
    ) {
      let panes = [otter(), heron(), MapPane("p3", "lynx", MapScene.claude("done"))]
      var scene = MapScene.holding([MapTab(label: "atlas", panes: panes)])
      scene.contents = zoomedContents(panes, showing: 2)
      return scene
    },
    list(
      "zoom-selection", group: kinds, "Choosing panes to zoom",
      when: "You cmd-click two panes to pick them for zooming together."
    ) {
      let panes = [
        otter(), heron(), MapPane("p3", "lynx", MapScene.claude("done", minutesAgo: 6)),
      ].map { pane in
        var pane = pane
        pane.isZoomSelected = pane.id != "p2"
        return pane
      }
      return .holding([MapTab(label: "atlas", panes: panes)], keyboard: panes[1].key)
    },
  ]

  /// The view of a tab with its first panes zoomed over the rest.
  static func zoomedContents(_ panes: [MapPane], showing count: Int) -> WindowContents {
    let shown = Array(panes.prefix(count))
    return WindowContents(
      tab: "t1", tree: MapScene.columns(shown.map(\.leaf)), keyboard: shown[0].key,
      machines: [MapScene.laptop: .init(socket: nil)], zoomedCount: count,
      tabTileCount: panes.count, zoomedPaneIDs: Set(shown.map(\.id)))
  }

  private static func markMembers(in shell: ZenoWindow) {
    guard let sidebar = shell.window.contentView?.descendants(SidebarView.self).first else {
      return
    }
    let scene = withConversation()
    sidebar.conversationMembers = [MapScene.key("p1"), MapScene.key("p2")]
    sidebar.apply(roster: scene.roster, agents: scene.agents, keyboard: scene.contents?.keyboard)
  }

  private static func writeToPerson(in shell: ZenoWindow) {
    shell.apply(groups: [
      .init(
        daemon: MapScene.laptop, group: "otter", unread: 3, toYou: 2,
        partnerPane: MapScene.key("p1")),
      .init(
        daemon: MapScene.laptop, group: "heron", unread: 0, toYou: 0,
        partnerPane: MapScene.key("p2")),
    ])
  }

  private static func withConversation() -> MapScene {
    .holding([
      MapTab(
        label: "atlas",
        panes: [
          otter(), heron(),
          MapPane("g1", "stoat", nil) {
            $0.conversation = ConversationGroup(daemon: MapScene.laptop, group: "release-crew")
            $0.isOnScreen = false
          },
          MapPane("p3", "lynx", MapScene.claude("done", minutesAgo: 6)) { $0.isOnScreen = false },
        ])
    ])
  }

  private static func withHidden() -> MapScene {
    .holding(
      [MapTab(label: "atlas", panes: [otter()])],
      hidden: [
        MapPane("x1", "lynx", MapScene.claude("blocked", minutesAgo: 5)),
        MapPane("x2", "finch", MapScene.claude("working")),
        MapPane("x3", "moth", MapScene.agent("idle")) { $0.harness = "" },
      ])
  }

  // MARK: Machines

  static let sidebarMachines: [MapScreen] = [
    list(
      "two-machines", group: machines, "Panes on two machines",
      when: "One tab holds a pane on your Mac and one on an SSH machine. Each row is tagged."
    ) { .holding([MapTab(label: "atlas", panes: [otter(), remote(MapScene.claude("working"))])]) },
    list(
      "machine-empty", group: machines, "Machine with no panes",
      when: "You attached an SSH machine and have not opened anything on it. Clicking its name "
        + "opens a pane there."
    ) {
      .holding(
        [MapTab(label: "atlas", panes: [otter()])],
        machines: [
          Roster.Machine(id: MapScene.laptop, state: "connected", panes: 1),
          Roster.Machine(id: MapScene.devenv, state: "connected", panes: 0, color: "#3dd16b"),
        ])
    },
    list(
      "machine-connections", group: machines, "Machines in each connection state",
      when: "Three SSH machines hold no panes. In order: connected, not heard from lately, and "
        + "disconnected."
    ) {
      .holding(
        [MapTab(label: "atlas", panes: [otter()])],
        machines: [
          Roster.Machine(id: MapScene.laptop, state: "connected", panes: 1),
          Roster.Machine(id: "devenv", state: "connected", panes: 0, ),
          Roster.Machine(id: "build-box", state: "stale", panes: 0),
          Roster.Machine(id: "gpu-box", state: "disconnected", panes: 0),
        ])
    },
    list(
      "machine-lost", group: machines, "Machine lost with agents on it",
      when: "The VPN dropped while an agent was working on the SSH machine."
    ) {
      .holding(
        [
          MapTab(
            label: "atlas",
            panes: [otter(), remote(MapScene.claude("unreachable") { $0.lastState = "working" })])
        ],
        machines: [
          Roster.Machine(id: MapScene.laptop, state: "connected", panes: 1),
          Roster.Machine(id: MapScene.devenv, state: "disconnected", panes: 1, color: "#3dd16b"),
        ])
    },
    list(
      "machine-restarted", group: machines, "Machine that restarted",
      when: "Zeno's background service on a machine restarted, and some agents did not survive."
    ) {
      .holding(
        [MapTab(label: "atlas", panes: [otter(), remote(MapScene.claude("idle"))])],
        machines: [
          Roster.Machine(id: MapScene.laptop, state: "connected", panes: 1),
          Roster.Machine(
            id: MapScene.devenv, state: "connected", panes: 1, color: "#3dd16b",
            restarted: "restarted: 3 panes started again, 1 lost, 2 agents resumed"),
        ])
    },
  ]

  private static func remote(_ agent: PaneAgent) -> MapPane {
    MapPane("r1", "kestrel", agent) {
      $0.daemon = MapScene.devenv
      $0.directory = "/home/me/api"
      $0.title = "Paginate the orders endpoint"
    }
  }

  // MARK: Chords and dragging

  static let sidebarGestures: [MapScreen] = [
    list(
      "chord-half-typed", group: gestures, "Half of a chord typed",
      when: "You hold cmd and press 1 to name a tab. The digits that can come next light up.",
      leadsTo: ["window.chord-numbers"]
    ) {
      .holding(
        [MapTab(label: "atlas", panes: [otter(), heron()], isArmed: true), docs()],
        numbering: .panesInTab)
    },
    dragging(
      "drag-onto-row", "Dragging an agent onto another",
      when: "You drag a row and hold it over another. Letting go puts the two panes side by side.",
      from: 1, to: 2),
    dragging(
      "drag-onto-tab", "Dragging an agent into a tab",
      when: "You drag a row onto a tab's caption to move the pane into that tab.", from: 1, to: 3),
    dragging(
      "drag-tab", "Dragging a tab",
      when: "You drag a tab's caption. A line shows where it will land.", from: 3, to: 0),
  ]

  /// The list with one row held over another, as the table draws the place a drop would take.
  private static func dragging(
    _ name: String, _ title: String, when: String, from: Int, to: Int
  ) -> MapScreen {
    MapScreen(
      id: "sidebar.\(name)", group: gestures, title: title, when: when, sources: listSources
    ) { stage in
      let shell = stage.list(
        .holding([MapTab(label: "atlas", panes: [otter(), heron()]), docs()]))
      let sidebar = try stage.sidebar(of: shell)
      let table = try #require(sidebar.descendants(NSTableView.self).first)
      let row = sidebar.rows[from]
      let target = table.rect(ofRow: to)
      let point = NSPoint(x: target.midX, y: row.isTab ? target.minY + 1 : target.midY)
      let drag = MapDrag(
        row.isTab ? SidebarView.draggedTab : SidebarView.draggedPane,
        row.isTab ? row.tab : PaneDrop.payload(row.pane!), from: table,
        at: table.convert(point, to: nil))
      _ = table.draggingEntered(drag)
      _ = table.draggingUpdated(drag)
      let rows = try await stage.pictureOfRows(in: shell)
      let origin = try stage.place(table.rect(ofRow: 0), of: table).minY - 6
      let at = try stage.place(CGRect(origin: point, size: .zero), of: table)
      let view = try #require(sidebar.rowView(at: from))
      let image = NSImage(size: view.bounds.size)
      if let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
        view.cacheDisplay(in: view.bounds, to: rep)
        image.addRepresentation(rep)
      }
      let faint = NSImage(size: image.size, flipped: false) { rect in
        image.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 0.6)
        return true
      }
      return try stage.adding(
        dragged: faint, at: CGPoint(x: at.minX + 150, y: at.minY - origin + 14), to: rows)
    }
  }
}
