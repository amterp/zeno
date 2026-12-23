import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let sidebarScreens: [MapScreen] =
    sidebarStates + sidebarDetails + sidebarHelpers + sidebarGroups + sidebarMachines
    + sidebarGestures + sidebarNeedsYou
}

private let rowSources = [
  "Sources/ZenoMac/SidebarRow.swift", "Sources/ZenoMac/Sidebar.swift",
]

/// A picture of the agent list holding one tab: the pane a screen is about, then a quiet neighbor.
@MainActor
func mapRow(
  _ name: String, group: String, _ title: String, when: String, leadsTo: [String] = [],
  widthPt: CGFloat = 260, isSelected: Bool = false, _ subject: @escaping @MainActor () -> MapPane
) -> MapScreen {
  MapScreen(
    id: "sidebar.\(name)", group: group, title: title, when: when,
    sources: rowSources + ["Sources/ZenoMac/StateIcon.swift"], leadsTo: leadsTo
  ) { stage in
    let pane = subject()
    let neighbor = MapPane("p2", "heron", MapScene.claude("idle", minutesAgo: 30, context: 12)) {
      $0.directory = "/Users/me/src/atlas-docs"
    }
    let scene = MapScene.holding(
      [MapTab(label: "atlas", panes: [pane, neighbor])],
      keyboard: isSelected ? pane.key : neighbor.key)
    return try await stage.pictureOfRows(in: stage.list(scene, widthPt: widthPt))
  }
}

extension MapStage {
  /// A window for a picture of its agent list at a width.
  func list(
    _ scene: MapScene, widthPt: CGFloat = 260, heightPt: CGFloat = 640,
    hiddenCollapsed: Bool = false, needsYouFolded: Bool = false
  ) -> ZenoWindow {
    let shell = themedWindow(scene.sized(widthPt + 640, heightPt))
    shell.apply(
      presentation: Presentation(
        sidebar: true, sidebarWidth: widthPt, hiddenCollapsed: hiddenCollapsed,
        needsYouFolded: needsYouFolded))
    settle(shell.window)
    return shell
  }
}

/// One pane in every state the list can draw.
@MainActor
func everyState() -> [MapPane] {
  let states: [(String, String, PaneAgent)] = [
    ("otter", "fix checkout totals", MapScene.claude("working")),
    ("heron", "run the migration", MapScene.claude("blocked", minutesAgo: 7, context: 81)),
    ("lynx", "review the cart API", MapScene.claude("stuck", minutesAgo: 3)),
    (
      "badger", "ship the release",
      MapScene.claude("waiting", minutesAgo: 1) { $0.waiting = "the deploy" }
    ),
    ("finch", "tidy the changelog", MapScene.claude("done", minutesAgo: 12)),
    ("wren", "", MapScene.claude("idle", minutesAgo: 95)),
    ("moth", "", MapScene.claude("crashed", minutesAgo: 2) { $0.crash = "SIGSEGV" }),
    ("kestrel", "", MapScene.command("error", "npm run build", message: "exit 1")),
    ("newt", "", PaneAgent(state: "unknown")),
    ("vole", "", MapScene.claude("unreachable") { $0.lastState = "working" }),
  ]
  return states.enumerated().map { index, state in
    MapPane("p\(index + 1)", state.0, state.2) {
      $0.title = state.1
      if state.0 == "kestrel" { $0.harness = "" }
    }
  }
}

extension MapScreen {
  private static let states = "Agent states"

  private static let sidebarStates: [MapScreen] = [
    MapScreen(
      id: "sidebar.every-state", group: states, title: "Every state side by side",
      when: "A tab holds an agent in each state Zeno can show. This is for comparing the shapes, "
        + "colors and words.",
      sources: rowSources + ["Sources/ZenoMac/StateIcon.swift"],
      leadsTo: ["sidebar.blocked", "sidebar.done", "sidebar.crashed"]
    ) { stage in
      let panes = everyState()
      let scene = MapScene.holding(
        [MapTab(label: "atlas", panes: panes)], keyboard: panes[5].key, tree: panes[5].leaf)
      return try await stage.pictureOfRows(in: stage.list(scene, heightPt: 760))
    },
    mapRow(
      "working", group: states, "Working",
      when: "An agent is in the middle of a turn. The row says where it is and nothing else."
    ) { MapPane("p1", "otter", MapScene.claude("working")) },
    mapRow(
      "working-selected", group: states, "Working, with the keyboard",
      when: "You are typing into this agent's pane.", isSelected: true
    ) { MapPane("p1", "otter", MapScene.claude("working")) },
    mapRow(
      "blocked", group: states, "Blocked",
      when: "An agent stopped to ask you something, such as permission to run a command."
    ) { MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 7)) },
    mapRow(
      "blocked-selected", group: states, "Blocked, with the keyboard",
      when: "You go to the agent that is asking, and have not answered it yet.", isSelected: true
    ) { MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 7)) },
    mapRow(
      "stuck", group: states, "Stuck",
      when: "The agent's program has stopped reading what is typed into it.",
      leadsTo: ["sidebar.tooltip-stuck"]
    ) { MapPane("p1", "otter", MapScene.claude("stuck", minutesAgo: 3)) },
    mapRow(
      "waiting", group: states, "Waiting on something it named",
      when: "An agent ended its turn to wait for work it started itself, and said what."
    ) {
      MapPane("p1", "otter", MapScene.claude("waiting") { $0.waiting = "the staging deploy" })
    },
    mapRow(
      "waiting-unnamed", group: states, "Waiting, with no reason given",
      when: "An agent is waiting on work of its own and did not say on what."
    ) { MapPane("p1", "otter", MapScene.claude("waiting")) },
    mapRow(
      "done", group: states, "Done and not looked at",
      when: "An agent finished its turn while you were looking at something else."
    ) { MapPane("p1", "otter", MapScene.claude("done", minutesAgo: 12)) },
    mapRow(
      "idle", group: states, "Idle",
      when: "An agent has finished and you have already seen it."
    ) { MapPane("p1", "otter", MapScene.claude("idle", minutesAgo: 95)) },
    mapRow(
      "crashed", group: states, "Crashed on a signal",
      when: "The agent's program was killed by a signal.", leadsTo: ["sidebar.tooltip-crashed"]
    ) {
      MapPane("p1", "otter", MapScene.claude("crashed", minutesAgo: 2) { $0.crash = "SIGSEGV" })
    },
    mapRow(
      "crashed-exit", group: states, "Ended with an error code",
      when: "The agent's program quit by itself and reported a failure."
    ) {
      MapPane("p1", "otter", MapScene.claude("crashed", minutesAgo: 2) { $0.crash = "exit 3" })
    },
    mapRow(
      "unknown", group: states, "Unknown",
      when: "Zeno has not been able to tell what the agent is doing."
    ) { MapPane("p1", "otter", PaneAgent(state: "unknown")) },
    mapRow(
      "unreachable", group: states, "Unreachable",
      when: "The connection to the agent's machine dropped. The row keeps what it was doing."
    ) {
      MapPane("p1", "kestrel", MapScene.claude("unreachable") { $0.lastState = "working" }) {
        $0.daemon = MapScene.devenv
        $0.directory = "/home/me/api"
      }
    },
    mapRow(
      "command-running", group: states, "Shell running a command",
      when: "A command in a plain shell has been running for a while."
    ) {
      MapPane("p1", "moth", MapScene.command("working", "cargo build --release")) {
        $0.harness = ""
      }
    },
    mapRow(
      "command-done", group: states, "Shell command finished",
      when: "A long command in a shell finished while you were elsewhere."
    ) {
      MapPane("p1", "moth", MapScene.command("done", "cargo build --release")) { $0.harness = "" }
    },
    mapRow(
      "command-error", group: states, "Shell command failed",
      when: "A long command in a shell ended with an error while you were elsewhere."
    ) {
      MapPane("p1", "moth", MapScene.command("error", "npm run build", message: "exit 1")) {
        $0.harness = ""
      }
    },
    mapRow(
      "shell", group: states, "Plain shell",
      when: "A pane holds a shell with nothing running in it."
    ) { MapPane("p1", "moth", MapScene.agent("idle")) { $0.harness = "" } },
  ]
}
