import AppKit
import SwiftUI
import Testing

@testable import ZenoMac

@Suite("First-run setup")
struct SetupTests {
  @Test("only fresh interactive installs show setup automatically")
  func firstRun() throws {
    let directory = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-setup-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
    defer { try? FileManager.default.removeItem(at: directory) }
    let home = directory.appendingPathComponent("zeno")
    let state = home.appendingPathComponent("state/release")
    let environment = ["HOME": directory.path, "ZENO_HOME": home.path]
    func eligible(_ arguments: [String] = [], extra: [String: String] = [:], bundled: Bool = true)
      -> Bool
    {
      SetupLaunch.shouldOpen(
        arguments: arguments, environment: environment.merging(extra) { _, extra in extra },
        bundled: bundled, state: state)
    }
    #expect(eligible())
    #expect(!eligible(bundled: false))
    #expect(!eligible(["--no-onboarding"]))
    #expect(launchRequest(arguments: ["--no-onboarding"]) == .open)
    #expect(!eligible(["--renderer-check"]))
    #expect(!eligible(["--fresh"]))
    #expect(!eligible(["otter"]))
    #expect(!eligible(extra: ["ZENO_NO_ONBOARDING": "1"]))
    #expect(!eligible(extra: ["ZENO_DAEMON_ENDS_WITH": "1"]))
    #expect(!eligible(extra: ["ZENO_STATE": ""]))
    let workspace = state.appendingPathComponent("windows")
    try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: true)
    try Data().write(to: workspace.appendingPathComponent("window-1.toml"))
    #expect(!eligible())
    let config = home.appendingPathComponent("config.toml")
    try Data().write(to: config)
    #expect(!eligible())
    try Data().write(to: state.appendingPathComponent("onboarding-pending"))
    #expect(eligible())
    try SetupLaunch.dismissed(in: state)
    #expect(!eligible())
  }

  @MainActor
  @Test("relaunch resumes the visible setup step until the sheet is dismissed")
  func resumesSetup() throws {
    let home = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-setup-\(UUID().uuidString)", isDirectory: true)
    defer { try? FileManager.default.removeItem(at: home) }
    let state = home.appendingPathComponent("state/release")
    func launchShowsSetup() -> Bool {
      SetupLaunch.shouldOpen(
        arguments: [], environment: ["ZENO_HOME": home.path], bundled: true, state: state)
    }

    let setup = SetupModel(bindings: [], state: state, reload: {})
    #expect(setup.step == .welcome)
    setup.go(to: .permissions)
    try Data().write(to: home.appendingPathComponent("config.toml"))
    #expect(launchShowsSetup())
    #expect(SetupModel(bindings: [], state: state, reload: {}).step == .permissions)

    try SetupLaunch.dismissed(in: state)
    #expect(!launchShowsSetup())
    let reopened = SetupModel(bindings: [], state: state, reload: {})
    #expect(reopened.step == .welcome)
    reopened.go(to: .shortcuts)
    #expect(launchShowsSetup())
    #expect(SetupModel(bindings: [], state: state, reload: {}).step == .shortcuts)
    try SetupLaunch.dismissed(in: state)
    #expect(!launchShowsSetup())
    #expect(SetupLaunch.savedStep(in: state) == nil)
  }

  @Test("notification settings opens the app page before falling back to the list")
  func notificationSettings() {
    let root = "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
    let notifications = SetupPermission.notifications
    #expect(
      notifications.settings(bundleIdentifier: nil).absoluteString == "\(root)?id=dev.amterp.zeno")
    #expect(
      notifications.settings(bundleIdentifier: "dev.test.zeno").absoluteString
        == "\(root)?id=dev.test.zeno")
    var opened: [URL] = []
    #expect(
      notifications.openSettings { url in
        opened.append(url)
        return url.query == nil
      })
    #expect(opened == [notifications.settings, URL(string: root)!])
    opened = []
    #expect(
      notifications.openSettings { url in
        opened.append(url)
        return true
      })
    #expect(opened == [notifications.settings])
  }

  @MainActor
  @Test("the flat permission list labels the optional grants and explains when to restart")
  func permissionRows() {
    #expect(
      SetupPermission.allCases.map(\.title) == [
        "Full Disk Access", "Notifications", "Screen Recording (optional)",
        "Developer Tools (optional)",
      ])
    let setup = SetupModel(bindings: [], reload: {})
    setup.go(to: .permissions)
    setup.permissions[.screen] = .off
    setup.change(.screen, open: { _ in false })
    #expect(setup.permissionStatus(.screen) == .off)
    #expect(setup.permissionRestartReminder == nil)
    setup.change(.disk, open: { _ in true })
    #expect(setup.permissionRestartReminder == nil)
    setup.change(.screen, open: { _ in true })
    #expect(setup.permissionStatus(.screen) == .restart)
    #expect(setup.permissionStatus(.developerTools) == .check)
    setup.change(.developerTools, open: { _ in true })
    #expect(setup.permissionStatus(.developerTools) == .restart)
    setup.go(to: .shortcuts)
    #expect(setup.permissionRestartReminder?.contains("quit and reopen Zeno") == true)
  }

  @MainActor
  @Test("the starter shortcuts reflect rebinds and unbound actions")
  func usesActiveBindings() {
    var bindings = [
      Core.Binding(action: "omni_bar", key: "KeyK", modifiers: ["super"]),
      Core.Binding(action: "split_right", key: "KeyR", modifiers: ["control"]),
    ]
    bindings += (1...9).map {
      Core.Binding(action: "numbered_chord_\($0)", key: "Digit\($0)", modifiers: ["super"])
    }
    var rows = SetupShortcut.starter(bindings)
    #expect(rows[0].detail == "⌘K")
    #expect(rows[1].detail == "⌃R / (unbound)")
    #expect(rows[2].title == "Hold ⌘ and press the numbers beside the pane in order")
    bindings.removeAll { $0.action == "numbered_chord_1" }
    bindings.append(.init(action: "numbered_chord_1", key: "KeyJ", modifiers: ["alt"]))
    rows = SetupShortcut.starter(bindings)
    #expect(rows[2].title == "Jump to a numbered pane")
    #expect(rows[2].detail.contains("1: ⌥J"))
  }

  @Test("the migration prompt points to both Ghostty locations and Zeno’s active config")
  func promptUsesConfigurationLocations() {
    let prompt = MigrationTool.ghostty.prompt(destination: "/scratch/custom/zeno.toml")
    #expect(prompt.contains("~/.config/ghostty"))
    #expect(prompt.contains("Application Support/com.mitchellh.ghostty"))
    #expect(prompt.contains("/scratch/custom/zeno.toml"))
  }

  @MainActor
  @Test("theme tiles recolor setup immediately and update its native appearance")
  func previewsTheme() throws {
    _ = NSApplication.shared
    let tokyo = SetupTheme(
      id: "tokyo-night", dark: true, background: "#1a1b26", foreground: "#c0caf5",
      accent: "#7aa2f7", sidebar: "#16161e", raised: "#24283b")
    let latte = SetupTheme(
      id: "catppuccin-latte", dark: false, background: "#eff1f5", foreground: "#4c4f69",
      accent: "#8839ef", sidebar: "#e6e9ef", raised: "#dce0e8")
    let dark = try #require(SetupAppearance(preview: tokyo))
    let light = try #require(SetupAppearance(preview: latte))
    let setup = SetupModel(bindings: [], appearance: dark, saveTheme: { _ in }, reload: {})
    let window = NSWindow(contentRect: .zero, styleMask: [.titled], backing: .buffered, defer: true)

    #expect(setup.appearance == dark)
    setup.apply(appearance: light)
    #expect(setup.appearance == light)
    setup.chooseTheme(tokyo)
    #expect(setup.appearance == dark)
    dark.look.apply(to: window)
    #expect(window.appearance?.name == .darkAqua)
    setup.chooseTheme(latte)
    #expect(setup.selectedTheme == latte.id)
    #expect(setup.appearance.colors.background.hex == "#e6e9ef")
    #expect(setup.appearance.colors.raised.hex == "#dce0e8")
    #expect(setup.appearance.colors.accent.hex == "#8839ef")
    #expect(setup.appearance.colors.dimText.contrast(with: light.colors.raised) >= 4.5)
    setup.appearance.look.apply(to: window)
    #expect(window.appearance?.name == .aqua)
    #expect(RGB(window.backgroundColor).hex == "#e6e9ef")
  }

  @MainActor
  @Test("every step fits the sheet without an AppKit scroll view")
  func stepsFit() throws {
    _ = NSApplication.shared
    let bindings = (1...9).map {
      Core.Binding(action: "numbered_chord_\($0)", key: "ArrowRight", modifiers: ["control"])
    }
    let model = SetupModel(
      bindings: bindings, bundleURL: URL(fileURLWithPath: "/test/Zeno.app"), tourAvailable: true,
      reload: {})
    model.themes = SetupThemes(
      selected: "tokyo-night",
      previews: [
        "tokyo-night", "onedark-pro", "catppuccin-mocha", "gruvbox-dark", "rose-pine",
        "catppuccin-latte",
      ].map { SetupTheme(id: $0) })
    model.agents = [
      .init(
        id: "claude", name: "Claude Code", found: true, status: .missing, manualInstructions: nil),
      .init(id: "codex", name: "Codex", found: true, status: .outdated, manualInstructions: nil),
      .init(
        id: "agy", name: "Antigravity", found: true, status: .installed, manualInstructions: nil),
      .init(
        id: "opencode", name: "OpenCode", found: true, status: .manual,
        manualInstructions: "Link it."),
    ]
    let ghostty = """
      {
        "sources": ["/scratch/.config/ghostty/config"],
        "settings": {
          "fontFamily": "JetBrains Mono", "fontSizePoints": 14, "optionAsAlt": "left",
          "scrollbackBytes": 20000000, "theme": "rose-pine", "cursorStyle": "bar",
          "cursorBlink": false, "panePaddingPoints": 4, "clipboardWrite": "deny",
          "colors": {"background": "#112233"}, "palette": {"0": "#010203"},
          "keymap": {"core.split_right": "super+d"}
        },
        "skipped": ["Window decoration", "Background image", "Keyboard shortcut for full-screen"],
        "rows": [
          {"title": "Font", "detail": "JetBrains Mono, 14 pt"},
          {"title": "Colors", "detail": "Rosé Pine, custom background and palette"},
          {"title": "Cursor", "detail": "Bar, steady"},
          {"title": "Terminal behavior", "detail": "4 pt padding, 20 MB history, left Option as Alt"},
          {"title": "Keyboard shortcuts", "detail": "Split right"}
        ]
      }
      """
    model.ghostty = try JSONDecoder().decode(GhosttyImport.self, from: Data(ghostty.utf8))
    model.change(.screen, open: { _ in true })
    model.change(.developerTools, open: { _ in true })
    func containsScrollView(_ view: NSView) -> Bool {
      view is NSScrollView || view.subviews.contains(where: containsScrollView)
    }

    for step in SetupStep.allCases {
      for prompt in step == .importSettings ? [false, true] : [false] {
        model.go(to: step)
        model.importingMode = prompt
        model.promptTool = .iterm
        let setup = SetupView(model: model, dismiss: {}, startTour: {})
        let host = NSHostingView(rootView: setup.content.frame(width: 580, alignment: .leading))
        let size = host.fittingSize
        host.frame.size = size
        host.layoutSubtreeIfNeeded()
        #expect(size.width <= 580, "\(step.title): \(size)")
        #expect(size.height > 0 && size.height <= 360, "\(step.title): \(size)")
        #expect(!containsScrollView(host), "\(step.title) contains an NSScrollView")

        for widthPoints in [SetupSheet.widthPoints, 624] {
          let sheet = NSHostingView(rootView: setup.frame(width: widthPoints))
          let sheetSize = sheet.fittingSize
          #expect(sheetSize.width <= widthPoints, "\(step.title): \(sheetSize)")
          #expect(sheetSize.height <= SetupSheet.heightPoints, "\(step.title): \(sheetSize)")
          sheet.frame.size = NSSize(width: widthPoints, height: SetupSheet.heightPoints)
          sheet.layoutSubtreeIfNeeded()
          #expect(!containsScrollView(sheet), "\(step.title) sheet contains an NSScrollView")
        }
      }
    }
  }
}
