import AppKit
import SwiftUI
import Testing
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let setupScreens: [MapScreen] = sheetScreens + tourScreens

  /// The setup sheet at one of its steps. `state` is applied after the step has done its own
  /// loading, which asks this Mac about itself, so that no picture shows what it answered.
  private static func setup(
    _ name: String, _ step: SetupStep, _ title: String, when: String, leadsTo: [String] = [],
    tour: Bool = true, bindings: [Core.Binding]? = nil, overWindow: Bool = false,
    isChecking: Bool = false,
    _ state: @escaping @MainActor (SetupModel) throws -> Void = { _ in }
  ) -> MapScreen {
    MapScreen(
      id: "setup.\(name)", group: "Setup: \(step.title)", title: title, when: when,
      sources: [
        "Sources/ZenoMac/SetupView.swift", "Sources/ZenoMac/SetupSheet.swift",
        "Sources/ZenoMac/SetupState.swift",
      ],
      leadsTo: leadsTo
    ) { stage in
      let given = bindings ?? MapCore.defaultBindings
      // The test's home is a scratch folder, whose path the sheet would show.
      setenv("ZENO_CONFIG", NSHomeDirectory() + "/.zeno/config.toml", 1)
      defer { unsetenv("ZENO_CONFIG") }
      let icon = NSApp.applicationIconImage
      NSApp.applicationIconImage = NSImage(contentsOfFile: MapTool.path("packaging/Zeno.icns"))
      defer { NSApp.applicationIconImage = icon }

      let model = SetupModel(
        bindings: given, bundleURL: URL(fileURLWithPath: "/Applications/Zeno.app"),
        tourAvailable: tour,
        saveTheme: { id in
          switch id {
          case "tokyo-night": return
          case "onedark-pro": throw SetupFailure(details: "Permission denied")
          default: try await Task.sleep(for: .seconds(60))
          }
        }, reload: {})
      model.go(to: step)
      // The theme already in use.
      if step == .appearance { model.chooseTheme(SetupTheme(id: "tokyo-night")) }
      model.agentsLoading = isChecking
      let view = SetupView(model: model, dismiss: {}, startTour: {})
      let size = CGSize(width: SetupSheet.widthPoints, height: SetupSheet.heightPoints)
      let sheet = stage.bareWindow(sizePt: size)
      model.appearance.look.apply(to: sheet)
      let host = NSHostingView(rootView: view)
      host.sizingOptions = []
      sheet.contentView = host
      stage.settle(sheet)
      try await stage.turn(milliseconds: 350)
      model.feedback = nil
      try state(model)
      stage.settle(sheet)
      try await stage.turn(milliseconds: 200)
      guard overWindow else { return try SheetCapture.draw(sheet) }
      let shell = stage.window(.quiet.sized(1000, 660))
      stage.front(shell.window)
      shell.window.beginSheet(sheet) { _ in }
      defer { shell.window.endSheet(sheet) }
      return try await stage.pictureWithOverlays(of: shell.window)
    }
  }

  private static func agent(
    _ id: String, _ name: String, _ status: SetupAgent.Status, found: Bool = true,
    instructions: String? = nil
  ) -> SetupAgent {
    SetupAgent(
      id: id, name: name, found: found, status: status, manualInstructions: instructions)
  }

  private static let found = [
    agent("claude", "Claude Code", .missing), agent("codex", "Codex", .outdated),
    agent("agy", "Antigravity", .installed),
    agent("opencode", "OpenCode", .unavailable, found: false),
  ]

  private static func themes() throws -> SetupThemes {
    try JSONDecoder().decode(
      SetupThemes.self, from: MapTool.zeno(["__app-setup", "themes"]))
  }

  private static func ghostty(_ sources: [String], rows: String, skipped: String = "[]") throws
    -> GhosttyImport
  {
    let paths = String(decoding: try JSONEncoder().encode(sources), as: UTF8.self)
    return try JSONDecoder().decode(
      GhosttyImport.self,
      from: Data(
        #"{"sources": \#(paths), "settings": {}, "skipped": \#(skipped), "rows": \#(rows)}"#.utf8))
  }

  private static func fullGhostty() throws -> GhosttyImport {
    try ghostty(
      [NSHomeDirectory() + "/.config/ghostty/config"],
      rows: """
        [{"title": "Font", "detail": "JetBrains Mono, 14 pt"},
         {"title": "Colors", "detail": "Rosé Pine, custom background and palette"},
         {"title": "Cursor", "detail": "Bar, steady"},
         {"title": "Terminal behavior", "detail": "4 pt padding, 20 MB history, left Option as Alt"},
         {"title": "Keyboard shortcuts", "detail": "Split right"}]
        """,
      skipped: #"["Window decoration", "Background image", "Keyboard shortcut for full-screen"]"#)
  }

  private static var sheetScreens: [MapScreen] {
    permissionScreens + themeScreens + agentScreens + importScreens + lastScreens
  }

  private static var permissionScreens: [MapScreen] {
    func all(_ disk: SetupPermission.Status, _ other: SetupPermission.Status)
      -> [SetupPermission: SetupPermission.Status]
    { [.disk: disk, .notifications: other, .screen: other, .developerTools: .check] }
    return [
      setup(
        "welcome", .welcome, "Welcome",
        when: "You open Zeno for the first time, or choose Set Up Zeno in the Help menu.",
        leadsTo: ["setup.permissions", "window.one-pane"], overWindow: true),
      setup(
        "permissions", .permissions, "Nothing allowed yet",
        when: "You press Get Started on a Mac where Zeno has no permission.",
        leadsTo: ["setup.permissions-changed", "setup.themes"]
      ) {
        $0.permissions = all(.off, .off)
        $0.mayAskForNotifications = true
      },
      setup(
        "permissions-refused", .permissions, "Notifications refused",
        when: "You told macOS not to allow notifications, so Zeno can only open Settings."
      ) {
        $0.permissions = all(.off, .off)
        $0.mayAskForNotifications = false
      },
      setup(
        "permissions-changed", .permissions, "Restart needed",
        when: "You opened Settings for a permission that takes effect after Zeno restarts.",
        leadsTo: ["setup.permissions-on"]
      ) {
        $0.permissions = all(.on, .off)
        $0.change(.screen, open: { _ in true })
        $0.change(.developerTools, open: { _ in true })
      },
      setup(
        "permissions-on", .permissions, "Everything allowed",
        when: "Every permission Zeno can check is on.", leadsTo: ["setup.themes"]
      ) {
        $0.permissions = all(.on, .on)
        $0.mayAskForNotifications = false
      },
      setup(
        "permissions-no-settings", .permissions, "Settings did not open",
        when: "You press Open Settings and System Settings does not open."
      ) {
        $0.permissions = all(.off, .off)
        $0.change(.disk, open: { _ in false })
      },
    ]
  }

  private static var themeScreens: [MapScreen] {
    [
      setup(
        "themes", .appearance, "Choose a theme", when: "You continue to Appearance.",
        leadsTo: ["setup.themes-preview", "setup.agents"]
      ) { $0.themes = try themes() },
      setup(
        "themes-preview", .appearance, "Trying a dark theme",
        when: "You click Gruvbox Dark. The sheet takes its colors at once.",
        leadsTo: ["setup.agents"]
      ) { model in
        let themes = try themes()
        model.themes = themes
        model.chooseTheme(try #require(themes.previews.first { $0.id == "gruvbox-dark" }))
      },
      setup(
        "themes-preview-light", .appearance, "Trying a light theme",
        when: "You click Catppuccin Latte.", leadsTo: ["setup.agents"]
      ) { model in
        let themes = try themes()
        model.themes = themes
        model.chooseTheme(try #require(themes.previews.first { $0.id == "catppuccin-latte" }))
      },
      setup(
        "themes-loading", .appearance, "Themes loading", when: "The themes are still being read."
      ),
      setup(
        "themes-failed", .appearance, "Themes could not be read",
        when: "Zeno could not read its themes. Details says why."
      ) { $0.feedback = .init(title: "Couldn’t read themes.", details: "exit 1") },
      setup(
        "themes-not-saved", .appearance, "A theme was not saved",
        when: "You click a theme and your config file cannot be written."
      ) { model in
        let themes = try themes()
        model.themes = themes
        model.chooseTheme(try #require(themes.previews.first { $0.id == "onedark-pro" }))
      },
    ]
  }

  private static var agentScreens: [MapScreen] {
    [
      setup(
        "agents", .agents, "Agents found",
        when: "Zeno found coding agents. One needs its adapter, one an update, one is ready.",
        leadsTo: ["setup.agents-installing", "setup.import"]
      ) { $0.agents = found },
      setup(
        "agents-checking", .agents, "Looking for agents",
        when: "You continue to Agents and Zeno is still looking.", leadsTo: ["setup.agents"],
        isChecking: true),
      setup(
        "agents-none", .agents, "No agents on this Mac",
        when: "No coding agent Zeno knows is installed.", leadsTo: ["setup.import"]
      ) { model in
        model.agents = found.map { agent($0.id, $0.name, .unavailable, found: false) }
      },
      setup(
        "agents-no-adapters", .agents, "No adapters", when: "Zeno has no adapter to offer."
      ) { $0.agents = [] },
      setup(
        "agents-installing", .agents, "Installing",
        when: "You press Install All Adapters.",
        leadsTo: ["setup.agents-installed", "setup.agents-failed"]
      ) {
        $0.agents = found
        $0.installing = ["claude", "codex"]
      },
      setup(
        "agents-installed", .agents, "Installed", when: "Every adapter was installed.",
        leadsTo: ["setup.import"]
      ) { model in
        model.agents = found.map { $0.found ? agent($0.id, $0.name, .installed) : $0 }
        model.feedback = .init(
          title: "Adapter installation finished.", details: "claude: installed")
      },
      setup(
        "agents-failed", .agents, "Some were not installed",
        when: "One adapter could not be installed. Details says why.",
        leadsTo: ["setup.agents-installing"]
      ) {
        $0.agents = [agent("claude", "Claude Code", .installed)] + found.dropFirst()
        $0.feedback = .init(
          title: "Some adapters couldn’t be installed.", details: "Codex: no network")
      },
      setup(
        "agents-many", .agents, "More than one page of agents",
        when: "Packages add agents of their own, one is set up by hand, and the list has pages."
      ) {
        $0.agents =
          found.dropLast() + [
            agent("pi", "Pi", .manual, instructions: "Link the extension."),
            agent("aider", "Aider", .unknown),
            agent("long", "Atlas Internal Support and Release Agent", .missing),
          ]
        $0.agentPage = 0
      },
      setup(
        "agents-second-page", .agents, "The second page", when: "You press Next."
      ) {
        $0.agents =
          found + [
            agent("aider", "Aider", .unknown),
            agent("pi", "Pi", .manual, instructions: "Link the extension."),
            agent("long", "Atlas Internal Support and Release Agent", .missing),
          ]
        $0.agentPage = 1
      },
      setup(
        "agents-check-failed", .agents, "The check failed",
        when: "Zeno could not look for coding agents."
      ) { $0.feedback = .init(title: "Couldn’t check coding agents.", details: "exit 1") },
    ]
  }

  private static var importScreens: [MapScreen] {
    [
      setup(
        "import", .importSettings, "Ghostty settings found",
        when: "You continue to Import and you use Ghostty.",
        leadsTo: ["setup.import-done", "setup.import-prompt", "setup.shortcuts"]
      ) { $0.ghostty = try fullGhostty() },
      setup(
        "import-done", .importSettings, "Imported", when: "You press Import Settings.",
        leadsTo: ["setup.shortcuts"]
      ) {
        $0.ghostty = try fullGhostty()
        $0.imported = true
      },
      setup(
        "import-failed", .importSettings, "Not imported",
        when: "You press Import Settings and your config file cannot be written."
      ) {
        $0.ghostty = try fullGhostty()
        $0.feedback = .init(title: "Couldn’t import settings.", details: "Permission denied")
      },
      setup(
        "import-nothing-useful", .importSettings, "Nothing to import",
        when: "Your Ghostty config sets nothing Zeno has."
      ) {
        $0.ghostty = try ghostty(
          [NSHomeDirectory() + "/.config/ghostty/config"], rows: "[]",
          skipped: #"["Window decoration"]"#)
      },
      setup(
        "import-none", .importSettings, "No Ghostty", when: "You do not use Ghostty.",
        leadsTo: ["setup.import-prompt", "setup.shortcuts"]
      ) { $0.ghostty = try ghostty([], rows: "[]") },
      setup(
        "import-loading", .importSettings, "Looking for Ghostty",
        when: "Zeno is still looking for a Ghostty config."),
      setup(
        "import-unreadable", .importSettings, "Ghostty could not be read",
        when: "Your Ghostty config is there and cannot be read."
      ) { $0.feedback = .init(title: "Couldn’t read Ghostty settings.", details: "exit 1") },
      setup(
        "import-prompt", .importSettings, "Ask an agent",
        when: "You choose Ask an Agent, for a terminal Zeno cannot read itself.",
        leadsTo: ["setup.import-copied", "setup.import-copy-failed"]
      ) {
        $0.importingMode = true
        $0.promptTool = .iterm
      },
      setup(
        "import-copied", .importSettings, "Prompt copied", when: "You press Copy Prompt."
      ) {
        $0.importingMode = true
        $0.promptTool = .iterm
        $0.copied = true
      },
      setup(
        "import-copy-failed", .importSettings, "Copy failed",
        when: "You press Copy Prompt and the clipboard refuses it."
      ) {
        $0.importingMode = true
        $0.promptTool = .iterm
        $0.copyFailed = true
      },
    ]
  }

  private static var lastScreens: [MapScreen] {
    [
      setup(
        "shortcuts", .shortcuts, "Last page, with the tour",
        when: "You reach the last page and the tour can be started from it.",
        leadsTo: ["setup.tour-welcome", "window.one-pane"]),
      setup(
        "shortcuts-no-tour", .shortcuts, "Last page, without the tour",
        when: "The tour's plugin is turned off.", leadsTo: ["window.one-pane"], tour: false),
      setup(
        "shortcuts-restart", .shortcuts, "Last page, restart needed",
        when: "You changed a permission earlier that needs Zeno to restart."
      ) { $0.change(.screen, open: { _ in true }) },
      setup(
        "shortcuts-custom", .shortcuts, "Last page, your own shortcuts",
        when: "Your config file takes one shortcut away and changes the numbered ones.",
        bindings: MapCore.defaultBindings.map {
          if $0.action == "zoom" {
            return Core.Binding(action: $0.action, key: "", modifiers: [])
          }
          guard $0.action.hasPrefix("numbered_chord") else { return $0 }
          return Core.Binding(action: $0.action, key: $0.key, modifiers: ["control", "alt"])
        }),
    ]
  }
}
