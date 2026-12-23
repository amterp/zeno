import AppKit
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let windowScreens: [MapScreen] =
    [
      MapScreen(
        id: "window.busy", group: "Everyday window", title: "A working window",
        when: "You have several agents and a shell open in one tab, with other tabs behind it.",
        sources: ["Sources/ZenoMac/ZenoWindow.swift", "Sources/ZenoMac/Sidebar.swift"],
        leadsTo: ["window.no-sidebar"]
      ) { stage in
        try await stage.picture(of: stage.window(.busy).window)
      },
      MapScreen(
        id: "window.no-sidebar", group: "Everyday window", title: "Sidebar hidden",
        when: "You hide the agent list. The traffic lights move over the top left pane's header.",
        sources: ["Sources/ZenoMac/ZenoWindow.swift"], leadsTo: ["window.busy"]
      ) { stage in
        try await stage.picture(of: stage.window(.busy.with { $0.sidebar = false }).window)
      },
      MapScreen(
        id: "window.narrow", group: "Everyday window", title: "Narrow window",
        when: "You make the window small. Headers truncate and the panes give up their width.",
        sources: ["Sources/ZenoMac/ZenoWindow.swift", "Sources/ZenoMac/PaneHeader.swift"]
      ) { stage in
        try await stage.picture(of: stage.window(.busy.sized(760, 560)).window)
      },
      MapScreen(
        id: "window.one-pane", group: "Everyday window", title: "One pane",
        when: "You have a single agent open, as after a first launch.",
        sources: ["Sources/ZenoMac/ZenoWindow.swift"], leadsTo: ["window.busy"]
      ) { stage in
        try await stage.picture(of: stage.window(.quiet).window)
      },
    ] + windowEmpty + windowSizes + windowLayers + windowMoves + windowThemes + windowTrouble
}
