import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

private let windowSource = "Sources/ZenoMac/ZenoWindow.swift"

extension MapScreen {
  private static let empty = "Empty window"
  private static let sizes = "Sizes and crowds"
  private static let layers = "Floating and quick terminal"
  private static let moves = "Mid-gesture"
  private static let themes = "Themes"
  private static let trouble = "Waiting and lost connections"

  private static let names = [
    "otter", "heron", "lynx", "badger", "finch", "wren", "moth", "vole", "newt", "kestrel",
    "stoat", "robin", "marten", "plover", "shrew",
  ]

  // MARK: Empty

  static let windowEmpty: [MapScreen] = [
    emptyWindow(
      "empty", "No panes", when: "You close the last pane. The window says how to open another."),
    emptyWindow(
      "empty-unbound", "No panes, with the New Tab shortcut removed",
      when:
        "You removed the New Tab shortcut in your config, so the window names the menu instead.",
      newTab: Core.Binding(action: "new_tab", key: "", modifiers: [])),
    emptyWindow(
      "empty-connecting", "Connecting to a machine",
      when: "You open Zeno and the only machine with panes is still connecting.",
      connecting: ["devenv"]),
    emptyWindow(
      "empty-connecting-several", "Connecting to three machines",
      when: "You open Zeno and several machines are still connecting.",
      connecting: ["devenv", "build-box", "gpu-box"]),
  ]

  private static let newTab = Core.Binding(action: "new_tab", key: "KeyT", modifiers: ["super"])

  private static func emptyWindow(
    _ name: String, _ title: String, when: String,
    connecting: [String] = [], newTab: Core.Binding = newTab
  ) -> MapScreen {
    MapScreen(
      id: "window.\(name)", group: empty, title: title, when: when,
      sources: ["Sources/ZenoMac/EmptyWindow.swift"], leadsTo: ["window.one-pane"]
    ) { stage in
      var scene = MapScene().sized(900, 560)
      scene.roster = Roster(
        tabs: [],
        machines: [Roster.Machine(id: MapScene.laptop, state: "connected", panes: 0)]
          + connecting.map { Roster.Machine(id: $0, state: "disconnected", panes: 0) })
      let shell = stage.themedWindow(scene)
      shell.apply(bindings: [newTab])
      for machine in connecting { shell.apply(daemon: machine, health: "connecting", detail: "") }
      shell.apply(WindowContents(tab: nil, tree: nil, keyboard: nil))
      // The message waits a quarter of a second, so that a launch does not flash it.
      try await stage.turn(milliseconds: 450)
      return try await stage.picture(of: shell.window)
    }
  }

  // MARK: Sizes

  static let windowSizes: [MapScreen] = [
    MapScreen(
      id: "window.fifteen-panes", group: sizes, title: "Fifteen panes in one tab",
      when: "You split one tab into fifteen panes on a laptop screen.",
      sources: [windowSource, "Sources/ZenoMac/TabView.swift"]
    ) { stage in
      let panes = names.enumerated().map { index, name in
        MapPane("p\(index + 1)", name, MapScene.claude(state(at: index), minutesAgo: 5))
      }
      let rows = stride(from: 0, to: 15, by: 5).compactMap {
        MapScene.columns(panes[$0..<$0 + 5].map(\.leaf))
      }
      let scene = MapScene.holding(
        [MapTab(label: "atlas", panes: panes)], tree: MapScene.rows(rows))
      return try await stage.picture(of: stage.themedWindow(scene.sized(1440, 900)).window)
    },
    MapScreen(
      id: "window.many-tabs", group: sizes, title: "Many tabs",
      when: "You have twelve tabs open, more than the list can show at once.",
      sources: [windowSource, "Sources/ZenoMac/Sidebar.swift"]
    ) { stage in
      let labels = [
        "atlas", "checkout", "docs", "release 1.5", "load tests", "review", "dotfiles", "notes",
        "infra", "search", "billing", "scratch",
      ]
      let tabs = labels.enumerated().map { index, label in
        MapTab(
          label: label,
          panes: (0...(index % 3)).map { place in
            let name = names[(index * 2 + place) % names.count]
            return MapPane(
              "t\(index)p\(place)", name, MapScene.claude(state(at: index + place)))
          })
      }
      return try await stage.picture(of: stage.themedWindow(.holding(tabs)).window)
    },
    MapScreen(
      id: "window.too-narrow", group: sizes, title: "Too narrow for the agent list",
      when: "You shrink the window until the agent list no longer fits. It hides by itself.",
      sources: [windowSource, "Sources/ZenoMac/Sidebar.swift"], leadsTo: ["window.narrow"]
    ) { stage in
      try await stage.picture(of: stage.themedWindow(MapScene.busy.sized(390, 480)).window)
    },
    MapScreen(
      id: "window.wide-list", group: sizes, title: "Wide agent list",
      when: "You drag the edge of the agent list to make room for long titles.",
      sources: [windowSource]
    ) { stage in
      let shell = stage.themedWindow(.busy)
      shell.apply(presentation: Presentation(sidebar: true, sidebarWidth: 420))
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "window.two-machines", group: sizes, title: "One tab across two machines",
      when: "You split a pane from an SSH machine beside one from your Mac, in the same tab.",
      sources: [windowSource, "Sources/ZenoMac/TabView.swift"],
      leadsTo: ["window.machine-lost", "window.placeholder"]
    ) { stage in
      try await stage.picture(of: stage.themedWindow(spanning(MapScene.claude("working"))).window)
    },
  ]

  private static func state(at index: Int) -> String {
    ["working", "idle", "working", "blocked", "done", "working", "idle"][index % 7]
  }

  private static func spanning(_ remote: PaneAgent) -> MapScene {
    .holding([
      MapTab(
        label: "atlas",
        panes: [
          MapPane("p1", "otter", MapScene.claude("working", context: 42)),
          MapPane("r1", "kestrel", remote) {
            $0.daemon = MapScene.devenv
            $0.directory = "/home/me/api"
          },
        ])
    ])
  }

  // MARK: Floating

  static let windowLayers: [MapScreen] = [
    MapScreen(
      id: "window.floating", group: layers, title: "Panes floating over a tab",
      when: "You open two floating panes over a tab. They stay with that tab.",
      sources: ["Sources/ZenoMac/FloatingLayer.swift", "Sources/ZenoMac/PaneChrome.swift"],
      leadsTo: ["window.floating-minimized"]
    ) { stage in
      try await floating(stage, minimized: false)
    },
    MapScreen(
      id: "window.floating-minimized", group: layers, title: "Floating pane minimized",
      when: "You minimize one of the two floating panes. Only its row in the list is left.",
      sources: ["Sources/ZenoMac/FloatingLayer.swift"], leadsTo: ["window.floating"]
    ) { stage in
      try await floating(stage, minimized: true)
    },
    MapScreen(
      id: "window.floating-over-window", group: layers, title: "Pane floating over the window",
      when: "You float a pane over the window. It stays put when you change tabs.",
      sources: ["Sources/ZenoMac/FloatingLayer.swift"], leadsTo: ["sidebar.floating"]
    ) { stage in
      let float = MapPane("f1", "finch", MapScene.claude("blocked", minutesAgo: 2)) {
        $0.isMinimized = false
      }
      var scene = MapScene.holding(
        [MapTab(label: "atlas", panes: work())], floating: [float])
      scene.contents = WindowContents(
        tab: "t1", tree: MapScene.columns(work().map(\.leaf)), keyboard: float.key,
        machines: [MapScene.laptop: .init(socket: nil)],
        windowFloating: [
          FloatingPane(
            key: float.key, leaf: float.leaf,
            bounds: CGRect(x: 0.45, y: 0.5, width: 0.5, height: 0.44), minimized: false)
        ], tabTileCount: 2)
      return try await stage.picture(of: stage.themedWindow(scene).window)
    },
    MapScreen(
      id: "window.quick-terminal", group: layers, title: "Quick terminal",
      when: "You press the quick terminal's shortcut in any app. A shell slides down from the "
        + "top of the screen, over whatever was there.",
      sources: ["Sources/ZenoMac/QuickTerminalPanel.swift"], leadsTo: ["sidebar.quick-terminal"]
    ) { stage in
      let shell = stage.themedWindow(.busy)
      let panel = QuickTerminalPanel()
      stage.own(panel)
      panel.appearance = stage.theme.appearance
      let terminal = SurfaceView(frame: .zero)
      panel.setFrame(NSRect(x: 0, y: 0, width: 1280, height: 400), display: false)
      panel.contentView?.subviews.first?.frame = NSRect(x: 0, y: 0, width: 1280, height: 400)
      panel.terminal = terminal
      MockTerminal.paint(panel, palette: stage.theme.palette)
      let drawn = try await stage.picture(of: panel)
      return try await stage.picture(
        of: shell.window, under: drawn, at: .top(0), cornerRadiusPt: 0)
    },
  ]

  private static func work() -> [MapPane] {
    [
      MapPane("p1", "otter", MapScene.claude("working", context: 42)),
      MapPane("p2", "heron", MapScene.claude("idle", minutesAgo: 12)),
    ]
  }

  private static func floating(_ stage: MapStage, minimized: Bool) async throws
    -> NSBitmapImageRep
  {
    let floats = [
      MapPane("f1", "finch", MapScene.claude("working")) {
        $0.isMinimized = minimized
        $0.isOnScreen = !minimized
      },
      MapPane("f2", "wren", MapScene.claude("done", minutesAgo: 3)) { $0.isMinimized = false },
    ]
    let bounds = [
      CGRect(x: 0.08, y: 0.12, width: 0.5, height: 0.45),
      CGRect(x: 0.42, y: 0.42, width: 0.5, height: 0.45),
    ]
    var scene = MapScene.holding([MapTab(label: "atlas", panes: work() + floats)])
    scene.contents = WindowContents(
      tab: "t1", tree: MapScene.columns(work().map(\.leaf)), keyboard: floats[1].key,
      machines: [MapScene.laptop: .init(socket: nil)],
      floating: zip(floats, bounds).map {
        FloatingPane(
          key: $0.key, leaf: $0.leaf, bounds: $1, minimized: $0.isMinimized == true)
      }, tabTileCount: 2)
    return try await stage.picture(of: stage.themedWindow(scene).window)
  }

  // MARK: Mid-gesture

  static let windowMoves: [MapScreen] = [
    MapScreen(
      id: "window.chord-numbers", group: moves, title: "Numbers over the panes",
      when: "You hold cmd, press 1 for a tab and pause. Each pane shows the number that picks it.",
      sources: [windowSource, "Sources/ZenoMac/PaneChrome.swift"],
      leadsTo: ["sidebar.chord-half-typed"]
    ) { stage in
      var tabs = [
        MapTab(label: "atlas", panes: work() + [MapPane("p3", "lynx", MapScene.claude("done"))])
      ]
      tabs[0].isArmed = true
      tabs.append(MapTab(label: "docs", panes: [MapPane("d1", "wren", MapScene.claude("idle"))]))
      let shell = stage.themedWindow(.holding(tabs, numbering: .panesInTab))
      try await stage.turn(milliseconds: 300)
      return try await stage.picture(of: shell.window)
    },
    animated(
      "split-midway", "Halfway through a split",
      when: "You split a pane downward. The new pane slides up from the bottom edge.",
      style: .push, isClosing: false),
    animated(
      "close-midway", "Halfway through closing a pane",
      when: "You close a pane and its neighbor slides over to take the room.", style: .push,
      isClosing: true),
    animated(
      "split-bloom", "Halfway through a split, bloom style",
      when: "You chose the bloom animation in your config, then split a pane.", style: .bloom,
      isClosing: false),
  ]

  private static func animated(
    _ name: String, _ title: String, when: String, style: PaneAnimationSettings.Style,
    isClosing: Bool
  ) -> MapScreen {
    MapScreen(
      id: "window.\(name)", group: moves, title: title, when: when,
      sources: ["Sources/ZenoMac/TabView.swift", "Sources/ZenoMac/PaneAnimation.swift"]
    ) { stage in
      let few = work()
      let many = few + [MapPane("p3", "lynx", MapScene.agent("idle")) { $0.harness = "" }]
      @MainActor func scene(_ panes: [MapPane]) -> MapScene {
        let right = MapScene.rows(panes.dropFirst().map(\.leaf))!
        return .holding(
          [MapTab(label: "atlas", panes: panes)], keyboard: panes.last?.key,
          tree: .split(axis: .columns, ratio: 0.5, first: panes[0].leaf, second: right))
      }
      let (before, after) = isClosing ? (scene(many), scene(few)) : (scene(few), scene(many))
      let shell = stage.themedWindow(before)
      let tab = try #require(shell.window.contentView?.descendants(TabView.self).first)
      var settings = PaneAnimationSettings()
      settings.style = style
      tab.reduceMotion = { false }
      tab.animationSettings = settings
      let startedSeconds = 1_000.0
      tab.animationTimeSeconds = { startedSeconds }
      shell.beginPaneAnimation(isClosing ? .close(many[2].key) : .split(.down), id: UUID())
      for (key, agent) in after.agents { shell.apply(pane: key, agent: agent) }
      if !isClosing { shell.apply(after.roster) }
      shell.apply(try #require(after.contents))
      if isClosing { shell.apply(after.roster) }
      stage.settle(shell.window)
      MockTerminal.paint(shell.window, palette: stage.theme.palette)
      // Both styles ease out steeply, so a sixth of the time is about half of the motion.
      let durationSeconds = Double(style == .push ? settings.pushMs : settings.bloomMs) / 1000
      tab.animate(at: startedSeconds + durationSeconds * (style == .push ? 0.15 : 0.2))
      // Drawn at once: `picture(of:)` waits, and the display's own clock would move the panes on.
      return try SheetCapture.draw(shell.window)
    }
  }

  // MARK: Themes

  static let windowThemes: [MapScreen] = [
    themed(
      "theme-custom", "Custom theme",
      when: "You set colors of your own for the terminal, the agent list, the headers, the "
        + "dividers and the agent states.",
      dark: MapColors(
        background: "#1a1b26", foreground: "#c0caf5", sidebar: "#13141c", header: "#24283b",
        accent: "#bb9af7", divider: "#414868", working: "#7dcfff", blocked: "#ff9e64",
        hues: ["#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff"]),
      light: MapColors(
        background: "#eff1f5", foreground: "#4c4f69", sidebar: "#dce0e8", header: "#e6e9ef",
        accent: "#8839ef", divider: "#bcc0cc", working: "#209fb5", blocked: "#fe640b",
        hues: ["#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb", "#179299"])),
    themed(
      "theme-split", "Agent list the opposite of the terminal",
      when: "Your theme gives the agent list a light color beside a dark terminal, or the "
        + "reverse.",
      dark: MapColors(
        background: "#1d1f21", foreground: "#c5c8c6", sidebar: "#f2efe6",
        sidebarText: "#2b2b2b"),
      light: MapColors(
        background: "#fdf6e3", foreground: "#3b4252", sidebar: "#22252b",
        sidebarText: "#e8e8e8")),
  ]

  /// The colors a config file or a theme package sets.
  private struct MapColors {
    var background, foreground, sidebar: String
    var sidebarText: String?
    var header: String?
    var accent: String?
    var divider: String?
    var working: String?
    var blocked: String?
    var hues: [String] = []

    var chrome: Core.Chrome {
      var agents = Core.AgentColors()
      agents.working = working
      agents.blocked = blocked
      return Core.Chrome(
        divider: divider, focusRing: accent, agents: agents,
        colors: .init(
          sidebar: .init(
            background: RGB(hex: sidebar), text: RGB(hex: sidebarText), accent: RGB(hex: accent)),
          header: .init(background: RGB(hex: header), accent: RGB(hex: accent))))
    }

    var pane: ZenoRenderer.Appearance {
      ZenoRenderer.Appearance(
        background: background, foreground: foreground,
        palette: hues.isEmpty ? [] : [background] + hues)
    }

    @MainActor
    func terminal(over plain: MockTerminalPalette) -> MockTerminalPalette {
      func hue(_ index: Int, _ fallback: NSColor) -> NSColor {
        hues.indices.contains(index) ? NSColor(hex: hues[index]) ?? fallback : fallback
      }
      return MockTerminalPalette(
        background: NSColor(hex: background) ?? plain.background,
        foreground: NSColor(hex: foreground) ?? plain.foreground, dim: plain.dim,
        red: hue(0, plain.red), green: hue(1, plain.green), yellow: hue(2, plain.yellow),
        blue: hue(3, plain.blue), magenta: hue(4, plain.magenta), cyan: hue(5, plain.cyan))
    }
  }

  private static func themed(
    _ name: String, _ title: String, when: String, dark: MapColors, light: MapColors
  ) -> MapScreen {
    MapScreen(
      id: "window.\(name)", group: themes, title: title, when: when,
      sources: ["Sources/ZenoMac/ChromePalette.swift", "Sources/ZenoMac/WindowLook.swift"],
      leadsTo: ["window.busy"]
    ) { stage in
      let colors = stage.theme == .dark ? dark : light
      PaneAppearance.adopt(chrome: colors.chrome, pane: colors.pane)
      DividerView.repaint(with: colors.divider)
      defer { DividerView.repaint(with: nil) }
      let shell = stage.themedWindow(.busy)
      WindowLook.current.apply(to: shell.window)
      let root = try #require(shell.window.contentView)
      for grid in root.descendants(MockTerminalView.self) { grid.removeFromSuperview() }
      MockTerminal.paint(shell.window, palette: colors.terminal(over: stage.theme.palette))
      return try await stage.picture(of: shell.window)
    }
  }

  // MARK: Trouble

  static let windowTrouble: [MapScreen] = [
    MapScreen(
      id: "window.tab-loading", group: trouble, title: "Tab not described yet",
      when: "You switch to a tab whose machine has not said yet how its panes are arranged.",
      sources: [windowSource, "Sources/ZenoMac/TabView.swift"], leadsTo: ["window.two-machines"]
    ) { stage in
      var scene = spanning(MapScene.claude("working"))
      scene.contents = WindowContents(tab: "t1", tree: nil, keyboard: nil)
      let shell = stage.themedWindow(scene.sized(1000, 600))
      try await stage.turn(milliseconds: 450)
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "window.placeholder", group: trouble, title: "Machine down when the window opened",
      when: "You open Zeno while an SSH machine is off. Its pane keeps its place in the tab.",
      sources: ["Sources/ZenoMac/PlaceholderView.swift"], leadsTo: ["window.machine-lost"]
    ) { stage in
      let mine = MapPane("p1", "otter", MapScene.claude("working", context: 42))
      let scene = MapScene.holding(
        [MapTab(label: "atlas", panes: [mine])],
        tree: .split(
          axis: .columns, ratio: 0.5, first: mine.leaf,
          second: .unreachable(.init(daemon: MapScene.devenv, paneID: "w1t4k9zq2m:p3"))),
        machines: [
          Roster.Machine(id: MapScene.laptop, state: "connected", panes: 1),
          Roster.Machine(id: MapScene.devenv, state: "disconnected", panes: 0, color: "#3dd16b"),
        ])
      let shell = stage.themedWindow(scene.sized(1000, 600))
      shell.apply(daemon: MapScene.laptop, health: "connected", detail: "")
      shell.apply(daemon: MapScene.devenv, health: "disconnected", detail: "")
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "window.machine-lost", group: trouble, title: "Connection lost while working",
      when: "The VPN drops while an agent works on an SSH machine. A warning sits beside the "
        + "traffic lights.",
      sources: [windowSource, "Sources/ZenoMac/WindowLook.swift"],
      leadsTo: ["window.status", "window.machine-lost-no-sidebar"]
    ) { stage in
      try await stage.picture(of: lost(stage, sidebar: true).window)
    },
    MapScreen(
      id: "window.machine-lost-no-sidebar", group: trouble,
      title: "Connection lost with the agent list hidden",
      when: "The VPN drops while the agent list is hidden.",
      sources: [windowSource, "Sources/ZenoMac/WindowLook.swift"], leadsTo: ["window.status"]
    ) { stage in
      try await stage.picture(of: lost(stage, sidebar: false).window)
    },
    MapScreen(
      id: "window.status", group: trouble, title: "What the warning says",
      when: "You click the warning beside the traffic lights.",
      sources: ["Sources/ZenoMac/WindowLook.swift", "Sources/ZenoMac/PaneChrome.swift"],
      leadsTo: ["window.machine-lost"]
    ) { stage in
      let shell = lost(stage, sidebar: true)
      let strip = try #require(
        shell.window.contentView?.descendants(WindowDragStrip.self).first)
      let button = try #require(strip.descendants(NSButton.self).first)
      let sheet = try stage.sheet {
        _ = button.target?.perform(button.action, with: button)
      }
      let drawn = try await stage.picture(of: sheet)
      return try await stage.picture(of: shell.window, under: drawn, at: .top(60), dimmed: true)
    },
  ]

  private static func lost(_ stage: MapStage, sidebar: Bool) -> ZenoWindow {
    var scene = spanning(MapScene.claude("unreachable") { $0.lastState = "working" })
    scene.sidebar = sidebar
    let shell = stage.themedWindow(scene.sized(1000, 600))
    shell.apply(daemon: MapScene.laptop, health: "connected", detail: "")
    shell.apply(daemon: MapScene.devenv, health: "disconnected", detail: "")
    stage.settle(shell.window)
    return shell
  }
}
