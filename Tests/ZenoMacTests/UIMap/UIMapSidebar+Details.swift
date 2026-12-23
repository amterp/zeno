import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

private let rowSources = [
  "Sources/ZenoMac/SidebarRow.swift", "Sources/ZenoMac/Sidebar.swift",
]
private let longTitle = "Move the checkout totals to integer cents and update every caller"

@MainActor
private func badge(_ text: String, _ tone: Zeno_PaneDecoration.Tone = .neutral)
  -> Zeno_PaneDecoration
{
  .with {
    $0.plugin = "review"
    $0.key = text
    $0.kind = .badge
    $0.text = text
    $0.tone = tone
  }
}

extension MapScreen {
  private static let text = "Names and titles"
  private static let marks = "Marks and meters"
  private static let progress = "Progress"

  static let sidebarDetails: [MapScreen] = [
    mapRow(
      "titled", group: text, "With the agent's title",
      when: "The agent's program gives its session a title, which the row shows under the name."
    ) { MapPane("p1", "otter", MapScene.claude("working")) { $0.title = "Fix checkout totals" } },
    mapRow(
      "named", group: text, "With a name you gave it",
      when: "You rename a pane. Your name takes the place of the agent's own title."
    ) {
      MapPane("p1", "otter", MapScene.claude("working")) {
        $0.name = "Release build"
        $0.title = "Fix checkout totals"
      }
    },
    mapRow(
      "long-text", group: text, "Long title and directory",
      when: "The title and the directory are both longer than the list is wide."
    ) {
      MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 185, context: 88)) {
        $0.title = longTitle
        $0.directory = "/Users/me/src/atlas-checkout-integer-cents-migration"
      }
    },
    mapRow(
      "long-text-narrow", group: text, "Long text in a narrow list",
      when: "You drag the list to its narrowest with a long title in it.", widthPt: 160
    ) {
      MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 185, context: 88)) {
        $0.title = longTitle
        $0.directory = "/Users/me/src/atlas-checkout-integer-cents-migration"
      }
    },
    mapRow(
      "wide", group: text, "Wide list", when: "You drag the list wide to read long titles.",
      widthPt: 420
    ) {
      MapPane("p1", "otter", MapScene.claude("blocked", minutesAgo: 185, context: 88)) {
        $0.title = longTitle
        $0.directory = "/Users/me/src/atlas-checkout-integer-cents-migration"
      }
    },
    mapRow(
      "plugin-subtitle", group: text, "Plugin text after the title",
      when: "A plugin adds a few words of its own to the row's second line."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") {
          $0.decorations.append(
            .with {
              $0.plugin = "review"
              $0.key = "ticket"
              $0.kind = .subtitle
              $0.text = "ATL-214"
              $0.tone = .info
            })
        }
      ) { $0.title = "Fix checkout totals" }
    },
    MapScreen(
      id: "sidebar.context-levels", group: marks, title: "Context filling up",
      when: "Six agents have used 5, 25, 50, 75, 90 and 100 percent of their context. The bar "
        + "reddens as it fills.",
      sources: rowSources
    ) { stage in
      let names = ["otter", "heron", "lynx", "badger", "finch", "wren"]
      let panes = zip(names, [Float(5), 25, 50, 75, 90, 100]).enumerated().map { index, pair in
        MapPane("p\(index + 1)", pair.0, MapScene.claude("working", context: pair.1))
      }
      let scene = MapScene.holding(
        [MapTab(label: "atlas", panes: panes)], keyboard: panes[0].key, tree: panes[0].leaf)
      return try await stage.pictureOfRows(in: stage.list(scene))
    },
    MapScreen(
      id: "sidebar.models", group: marks, title: "Models and efforts",
      when: "Agents from different makers run side by side. Each shows its model and effort in "
        + "its maker's color.",
      sources: rowSources + ["plugins/models/init.lua"]
    ) { stage in
      let models = [
        ("otter", "claude", "opus·XH", "#d97757"), ("heron", "codex", "astra·H", "#10b981"),
        ("lynx", "gemini", "neon·M", "#38bdf8"), ("badger", "opencode", "big-pickle", ""),
      ]
      let panes = models.enumerated().map { index, model in
        MapPane(
          "p\(index + 1)", model.0,
          MapScene.claude("working") {
            $0.decorations = [MapScene.model(model.2, color: model.3)]
          }
        ) { $0.harness = model.1 }
      }
      let scene = MapScene.holding(
        [MapTab(label: "atlas", panes: panes)], keyboard: panes[0].key, tree: panes[0].leaf)
      return try await stage.pictureOfRows(in: stage.list(scene))
    },
    mapRow(
      "bell", group: marks, "Bell rang",
      when: "A program in the pane rang the terminal bell and you have not looked since."
    ) { MapPane("p1", "otter", MapScene.claude("idle") { $0.rang = true }) },
    mapRow(
      "subagents", group: marks, "Sub-agents running",
      when: "The agent started sub-agents of its own. The number is how many are running."
    ) { MapPane("p1", "otter", MapScene.claude("working") { $0.subagents = 3 }) },
    mapRow(
      "quiet", group: marks, "Quiet pane",
      when: "You choose Quiet Pane, so nothing about this agent interrupts you."
    ) { MapPane("p1", "otter", MapScene.claude("working")) { $0.isQuiet = true } },
    mapRow(
      "unreadable", group: marks, "Screen Zeno cannot read",
      when: "The agent's program changed its screen and Zeno can no longer read a state from it."
    ) { MapPane("p1", "otter", MapScene.claude("unknown") { $0.unreadable = true }) },
    mapRow(
      "program-status", group: marks, "Status written by a program",
      when: "A program in the pane reports its own state, which Zeno marks as not its own reading."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") {
          $0.programStatus = [
            PaneAgent.ProgramStatus(
              id: "deploy", state: "blocked", kind: "permission", progressPercent: nil,
              app: "deployer", title: "Deploy to staging", message: "approve the plan",
              sinceMS: 0)
          ]
          $0.displayProgramStatusID = "deploy"
        })
    },
    mapRow(
      "badges", group: marks, "Plugin badges",
      when: "Plugins put four badges on one pane. Two are shown and the rest are counted."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") {
          $0.decorations += [
            badge("PR open", .ok), badge("Watch 2", .info), badge("CI", .error), badge("QA"),
          ]
        })
    },
    mapRow(
      "all-marks", group: marks, "Every mark at once",
      when: "A quiet agent has rung, runs sub-agents, has a screen Zeno cannot read, and carries "
        + "badges."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("blocked", minutesAgo: 9, context: 92) {
          $0.rang = true
          $0.subagents = 12
          $0.unreadable = true
          $0.decorations += [badge("PR open", .ok), badge("CI", .error)]
        }
      ) {
        $0.isQuiet = true
        $0.title = "Fix checkout totals"
        $0.color = "magenta"
      }
    },
    mapRow(
      "progress", group: progress, "Progress at 62 percent",
      when: "A program in the pane reports how far along it is."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") { $0.progress = .init(state: "running", percent: 62) })
    },
    mapRow(
      "progress-start", group: progress, "Progress just started",
      when: "The program reports one percent."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working") { $0.progress = .init(state: "running", percent: 1) })
    },
    mapRow(
      "progress-failed", group: progress, "Progress failed",
      when: "The program reports that what it was doing failed. The whole bar turns red."
    ) {
      MapPane(
        "p1", "otter", MapScene.claude("idle") { $0.progress = .init(state: "error", percent: 62) })
    },
    mapRow(
      "progress-blocked-selected", group: progress, "Progress on a blocked, selected row",
      when: "An agent asks you something while a build it started is still running.",
      isSelected: true
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("blocked", minutesAgo: 2) {
          $0.progress = .init(state: "running", percent: 62)
        })
    },
    tooltip(
      "working", "Hovering a working agent",
      when: "You rest the pointer on a row. The tooltip says everything Zeno knows of the agent."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("working", context: 42) {
          $0.reported = true
          $0.costUSD = 3.2
          $0.subagents = 2
        }
      ) {
        $0.name = "Release build"
        $0.title = "Fix checkout totals"
      }
    },
    tooltip(
      "stuck", "Hovering a stuck agent",
      when: "You rest the pointer on a stuck agent's row to see which program stopped reading."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("stuck", minutesAgo: 3) {
          $0.unreadInput = .init(
            bytes: 48, sinceMS: MapScene.msAgo(minutes: 3), program: "claude", pid: 4182)
        })
    },
    tooltip(
      "crashed", "Hovering a crashed agent",
      when: "You rest the pointer on a crashed agent's row to find its crash report."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("crashed", minutesAgo: 2) {
          $0.crash = "SIGSEGV"
          $0.crashReport = "/Users/me/Library/Logs/DiagnosticReports/claude-2026-03-04.ips"
        })
    },
    tooltip(
      "silent-adapter", "Hovering an agent that is not reporting",
      when: "The part of Zeno installed in the agent's program has said nothing, and Zeno cannot "
        + "read its screen either."
    ) {
      MapPane(
        "p1", "otter",
        MapScene.claude("unknown") {
          $0.unreadable = true
          $0.adapter = "silent"
        })
    },
  ]

  private static func tooltip(
    _ name: String, _ title: String, when: String, _ subject: @escaping @MainActor () -> MapPane
  ) -> MapScreen {
    MapScreen(
      id: "sidebar.tooltip-\(name)", group: "Tooltips", title: title, when: when,
      sources: rowSources
    ) { stage in
      let pane = subject()
      let scene = MapScene.holding([MapTab(label: "atlas", panes: [pane])])
      let shell = stage.list(scene)
      let row = try #require(stage.sidebar(of: shell).rowView(at: 1))
      let text = try #require(row.toolTip)
      let rows = try await stage.pictureOfRows(in: shell)
      return try stage.adding(tooltip: text, at: CGPoint(x: 40, y: rows.size.height - 2), to: rows)
    }
  }
}
