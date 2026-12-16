import AppKit
import SwiftUI

@MainActor
public final class SetupSheet {
  static let shared = SetupSheet()
  private var sheet: NSWindow?
  private var model: SetupModel?

  @discardableResult
  public static func open(over parent: NSWindow) -> Bool {
    shared.open(over: parent)
  }

  private func open(over parent: NSWindow) -> Bool {
    guard sheet == nil, parent.attachedSheet == nil else { return false }
    let model = SetupModel(bindings: Core.bindings())
    let width = min(680, (parent.screen?.visibleFrame.width ?? 720) - 32)
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: width, height: 510),
      styleMask: [.titled], backing: .buffered, defer: false)
    window.titleVisibility = .hidden
    window.titlebarAppearsTransparent = true
    window.isReleasedWhenClosed = false
    let host = NSHostingView(
      rootView: SetupView(model: model) { [weak parent, weak window] in
        if let parent, let window { parent.endSheet(window) }
      })
    host.sizingOptions = []
    window.contentView = host
    self.model = model
    sheet = window
    parent.beginSheet(window) { [weak self, weak window] _ in
      window?.orderOut(nil)
      self?.sheet = nil
      self?.model = nil
      do {
        try SetupLaunch.dismissed(in: InstallState.directory)
      } catch {
        Core.warn("setup.dismissal.failed", ["error": error.localizedDescription])
      }
    }
    return true
  }

  func apply(bindings: [Core.Binding]) {
    model?.bindings = bindings
  }
}

@MainActor
@Observable
final class SetupModel {
  var step: SetupStep = .welcome
  var bindings: [Core.Binding]
  var permissions: [SetupPermission: SetupPermission.Status] = [:]
  var mayAskForNotifications = false
  var themes: SetupThemes?
  var selectedTheme: String?
  var agents: [SetupAgent]?
  var agentsLoading = false
  var agentPage = 0
  var installing = Set<String>()
  var ghostty: GhosttyImport?
  var imported = false
  var writingSettings = false
  var importingMode = false
  var promptTool: MigrationTool = .ghostty
  var copied = false
  var copyFailed = false
  var feedback: Feedback?
  var showingDetails = false
  private var queuedTheme: String?
  private let command = SetupCommand()
  private let reload: @MainActor () -> Void
  let appURL: URL?

  init(
    bindings: [Core.Binding], bundleURL: URL = Bundle.main.bundleURL,
    reload: @escaping @MainActor () -> Void = {
      Core.reloadConfig(automatic: true)
    }
  ) {
    self.bindings = bindings
    self.reload = reload
    appURL = bundleURL.pathExtension == "app" ? bundleURL : nil
  }

  struct Feedback {
    let title: String
    var details: String? = nil
  }

  var configDisplayPath: String {
    let path = configPath() ?? configuredPath()
    return path.map {
      $0.replacingOccurrences(of: NSHomeDirectory() + "/", with: "~/", options: .anchored)
    } ?? "~/.zeno/config.toml"
  }

  func go(to next: SetupStep) {
    if step == next { return }
    feedback = nil
    showingDetails = false
    step = next
  }

  func loadStep() async {
    switch step {
    case .welcome, .shortcuts:
      break
    case .permissions:
      while !Task.isCancelled {
        await refreshPermissions()
        do { try await Task.sleep(for: .milliseconds(1500)) } catch { return }
      }
    case .appearance:
      do {
        let loaded: SetupThemes = try await command.run(["themes"])
        if !writingSettings {
          themes = loaded
          selectedTheme = loaded.selected
        }
      } catch {
        if step == .appearance { fail("Couldn’t read themes.", error) }
      }
    case .agents:
      guard installing.isEmpty else { return }
      await refreshAgents()
    case .importSettings:
      guard ghostty == nil else { return }
      do {
        ghostty = try await command.run(["ghostty"])
      } catch {
        if step == .importSettings { fail("Couldn’t read Ghostty settings.", error) }
      }
    }
  }

  func refreshPermissions() async {
    guard step == .permissions else { return }
    let status = await PaneNotifier.shared.authorizationStatus()
    guard step == .permissions, !Task.isCancelled else { return }
    let localHome = FileManager.default.homeDirectoryForCurrentUser
    permissions[.disk] = appURL == nil ? .check : SetupPermission.diskAccess(home: localHome)
    permissions[.screen] = appURL == nil ? .check : (CGPreflightScreenCaptureAccess() ? .on : .off)
    permissions[.developerTools] = .check
    permissions[.notifications] =
      switch status {
      case .authorized, .provisional, .ephemeral: .on
      case .denied, .notDetermined: .off
      default: .check
      }
    mayAskForNotifications = status == .notDetermined
  }

  func change(_ permission: SetupPermission) {
    if permission == .notifications && mayAskForNotifications {
      Task {
        do {
          try await PaneNotifier.shared.requestSetupAuthorization()
        } catch {
          fail("macOS couldn’t enable notifications.", error)
        }
        await refreshPermissions()
      }
    } else if !NSWorkspace.shared.open(permission.settings) {
      feedback = .init(title: "Open System Settings to change this permission.")
    }
  }

  func chooseTheme(_ theme: SetupTheme) {
    guard theme.problem == nil, selectedTheme != theme.id else { return }
    queuedTheme = theme.id
    guard !writingSettings else { return }
    writingSettings = true
    Task {
      while let name = queuedTheme {
        queuedTheme = nil
        do {
          let _: Saved = try await command.run(["theme", name])
          selectedTheme = name
          reload()
          if step == .appearance { feedback = nil }
        } catch {
          if step == .appearance { fail("Couldn’t save the theme.", error) }
        }
      }
      writingSettings = false
    }
  }

  func importGhostty() {
    guard !writingSettings, let ghostty, !ghostty.settings.rows.isEmpty else { return }
    writingSettings = true
    Task {
      defer {
        writingSettings = false
        if let name = queuedTheme, let theme = themes?.previews.first(where: { $0.id == name }) {
          queuedTheme = nil
          chooseTheme(theme)
        }
      }
      do {
        let settings = try JSONEncoder().encode(ghostty.settings)
        let _: Saved = try await command.run(["import", String(decoding: settings, as: UTF8.self)])
        imported = true
        reload()
        if step == .importSettings { feedback = nil }
      } catch {
        if step == .importSettings { fail("Couldn’t import settings.", error) }
      }
    }
  }

  func refreshAgents() async {
    guard !agentsLoading else { return }
    agentsLoading = true
    defer { agentsLoading = false }
    do {
      let rows: [SetupAgent] = try await command.run(["agents"])
      let shippedOrder = ["claude", "codex", "agy", "opencode"]
      agents = rows.sorted { left, right in
        let first = shippedOrder.firstIndex(of: left.id) ?? shippedOrder.count
        let second = shippedOrder.firstIndex(of: right.id) ?? shippedOrder.count
        return first == second
          ? left.name.localizedStandardCompare(right.name) == .orderedAscending : first < second
      }
      agentPage = min(agentPage, max(0, (rows.count - 1) / 4))
    } catch {
      if step == .agents { fail("Couldn’t check coding agents.", error) }
    }
  }

  func install(_ rows: [SetupAgent]) {
    guard installing.isEmpty, !agentsLoading, !rows.isEmpty else { return }
    installing = Set(rows.map(\.id))
    feedback = nil
    Task {
      var details: [String] = []
      var successes = 0
      for agent in rows {
        do {
          let result: Installed = try await command.run(["install", agent.id])
          successes += 1
          details.append(result.output)
        } catch {
          details.append("\(agent.name): \(error.localizedDescription)")
        }
      }
      await refreshAgents()
      installing = []
      if step == .agents {
        feedback = .init(
          title: successes == rows.count
            ? "Adapter installation finished." : "Some adapters couldn’t be installed.",
          details: details.joined(separator: "\n\n"))
      }
    }
  }

  func copyPrompt() {
    let board = NSPasteboard.general
    board.clearContents()
    copied = board.setString(promptTool.prompt, forType: .string)
    copyFailed = !copied
  }

  private func fail(_ title: String, _ error: Error) {
    feedback = .init(title: title, details: error.localizedDescription)
  }

  private struct Saved: Decodable { let saved: Bool }
  private struct Installed: Decodable { let output: String }
}

enum MigrationTool: String, CaseIterable, Identifiable {
  case ghostty = "Ghostty"
  case iterm = "iTerm2"
  case tmux = "tmux"
  case wezterm = "WezTerm"

  var id: Self { self }

  var prompt: String {
    prompt(destination: configPath() ?? configuredPath())
  }

  func prompt(destination: String?) -> String {
    let source =
      switch self {
      case .ghostty:
        "Look for `config.ghostty` or `config` in `$XDG_CONFIG_HOME/ghostty` "
          + "(or `~/.config/ghostty`) and `~/Library/Application Support/com.mitchellh.ghostty`."
      case .iterm: "Read `~/Library/Preferences/com.googlecode.iterm2.plist`."
      case .tmux: "Read `~/.tmux.conf`."
      case .wezterm: "Read `~/.config/wezterm/wezterm.lua`."
      }
    let target =
      destination.map { path in
        "`\(path.replacingOccurrences(of: NSHomeDirectory() + "/", with: "~/", options: .anchored))`"
      } ?? "Zeno’s active config file"
    return "Run `zeno docs configuration`. \(source) "
      + "Copy supported font, theme, scrollback, and keyboard shortcut settings to \(target). "
      + "Show me the diff before editing. Leave \(rawValue) unchanged."
  }
}
