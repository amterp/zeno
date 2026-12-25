import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

private let stripSources = [
  "Sources/ZenoMac/NeedsYouStrip.swift", "Sources/ZenoMac/NeedsYou.swift",
]

@MainActor
private func asking(
  _ pane: String, _ callsign: String, _ alert: String, minutesAgo: Double, subtitle: String = ""
) -> AskingEntry {
  AskingEntry(
    .with {
      $0.daemonID = MapScene.laptop
      $0.paneID = pane
      $0.alert = alert
      $0.sinceMs = MapScene.msAgo(minutes: minutesAgo)
      $0.callsign = callsign
      $0.label = callsign
      $0.subtitle = subtitle
    })
}

@MainActor
private func message(_ group: String, _ preview: String) -> AskingEntry {
  AskingEntry(
    .with {
      $0.daemonID = MapScene.laptop
      $0.group = group
      $0.alert = "message"
      $0.preview = preview
    })
}

@MainActor private let question = "Run npm run migrate against the staging database?"

@MainActor
private func everyKind() -> [AskingEntry] {
  [
    asking("p2", "heron", "blocked", minutesAgo: 7, subtitle: question),
    asking("p3", "lynx", "stuck", minutesAgo: 3),
    message("release-crew", "Both suites are green. Shall I tag 1.5 now, or wait for the docs?"),
    asking("p5", "finch", "done", minutesAgo: 12),
    asking("p8", "kestrel", "done", minutesAgo: 1),
    asking("p6", "wren", "notified", minutesAgo: 2),
  ]
}

extension MapScreen {
  private static let strip = "Needs you"

  static let sidebarNeedsYou: [MapScreen] = [
    needsYou(
      "needs-you-one", "One agent asking",
      when: "A single agent is blocked. A card under the list says what it wants.",
      leadsTo: ["sidebar.needs-you-many"]
    ) { [asking("p2", "heron", "blocked", minutesAgo: 7, subtitle: question)] },
    needsYou(
      "needs-you-many", "Every reason to be asked",
      when: "Agents are blocked, stuck, done and failed, one sent a notification and a group "
        + "wrote to you.",
      leadsTo: ["sidebar.needs-you-folded"], heightPt: 850
    ) { everyKind() },
    needsYou(
      "needs-you-scrolling", "More cards than fit",
      when: "Many agents ask at once in a short window. The cards scroll in under half the list.",
      heightPt: 520
    ) { everyKind() },
    needsYou(
      "needs-you-folded", "Folded",
      when: "You click the Needs You heading. One line keeps an icon for each and a count.",
      leadsTo: ["sidebar.needs-you-many"], isFolded: true
    ) { everyKind() },
    needsYou(
      "needs-you-narrow", "Narrow list",
      when: "You drag the list to its narrowest while agents are asking.", widthPt: 160,
      heightPt: 850
    ) { everyKind() },
    needsYou(
      "needs-you-elsewhere", "Agent in another window",
      when: "The agent asking is in another Zeno window, so its card has no number to press."
    ) { [asking("w2p1", "badger", "blocked", minutesAgo: 22, subtitle: "Delete the old branch?")] },
    MapScreen(
      id: "sidebar.needs-you-looking", group: strip, title: "Agent you are already looking at",
      when:
        "You go to a blocked agent's pane and have not answered it. Its card stays until you do.",
      sources: stripSources, leadsTo: ["sidebar.needs-you-one"]
    ) { stage in
      let blocked = MapScene.key("p3")
      var scene = MapScene.busy
      scene.contents = MapScene.contents(
        try #require(scene.contents?.tree), keyboard: blocked)
      let shell = stage.themedWindow(scene)
      try stage.show(.approval, in: stage.chrome(blocked, in: shell))
      shell.apply(asking: [asking("p3", "lynx", "blocked", minutesAgo: 7, subtitle: question)])
      return try await stage.picture(of: shell.window)
    },
  ]

  /// The foot of the agent list, with the cards for `entries` and the last rows above them.
  private static func needsYou(
    _ name: String, _ title: String, when: String, leadsTo: [String] = [], widthPt: CGFloat = 260,
    heightPt: CGFloat = 690, isFolded: Bool = false,
    _ entries: @escaping @MainActor () -> [AskingEntry]
  ) -> MapScreen {
    MapScreen(
      id: "sidebar.\(name)", group: strip, title: title, when: when, sources: stripSources,
      leadsTo: leadsTo
    ) { stage in
      let panes = everyState()
      let scene = MapScene.holding(
        [MapTab(label: "atlas", panes: panes)], keyboard: panes[0].key, tree: panes[0].leaf)
      let shell = stage.list(
        scene, widthPt: widthPt, heightPt: heightPt, needsYouFolded: isFolded)
      shell.apply(
        pane: MapScene.key("w2p1"), agent: MapScene.claude("blocked", minutesAgo: 22))
      shell.apply(groups: [
        .init(daemon: MapScene.laptop, group: "release-crew", unread: 4, toYou: 1)
      ])
      shell.apply(asking: entries())
      stage.settle(shell.window)
      let strip = try stage.sidebar(of: shell).needsYou
      let at = try stage.place(strip.bounds, of: strip)
      let above: CGFloat = 90
      let whole = try await stage.picture(of: shell.window)
      return try stage.crop(
        whole,
        to: CGRect(x: 0, y: at.minY - above, width: at.width, height: at.height + above))
    }
  }
}
