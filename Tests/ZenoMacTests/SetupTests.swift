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
  @Test("every step fits the sheet without an AppKit scroll view")
  func stepsFit() {
    _ = NSApplication.shared
    let bindings = (1...9).map {
      Core.Binding(action: "numbered_chord_\($0)", key: "ArrowRight", modifiers: ["control"])
    }
    let model = SetupModel(
      bindings: bindings, bundleURL: URL(fileURLWithPath: "/test/Zeno.app"), reload: {})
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
    model.ghostty = GhosttyImport(
      sources: ["/scratch/.config/ghostty/config"],
      settings: .init(
        fontFamily: "JetBrains Mono", fontSizePoints: 14, optionAsAlt: "left",
        scrollbackBytes: 20_000_000, theme: "rose-pine"),
      skipped: ["Keyboard shortcuts"])
    func containsScrollView(_ view: NSView) -> Bool {
      view is NSScrollView || view.subviews.contains(where: containsScrollView)
    }

    for step in SetupStep.allCases {
      for prompt in step == .importSettings ? [false, true] : [false] {
        model.step = step
        model.importingMode = prompt
        model.promptTool = .iterm
        let setup = SetupView(model: model, dismiss: {})
        let host = NSHostingView(rootView: setup.content.frame(width: 580, alignment: .leading))
        let size = host.fittingSize
        host.frame.size = size
        host.layoutSubtreeIfNeeded()
        #expect(size.width <= 580, "\(step.title): \(size)")
        #expect(size.height > 0 && size.height <= 360, "\(step.title): \(size)")
        #expect(!containsScrollView(host), "\(step.title) contains an NSScrollView")
      }
    }
  }
}
