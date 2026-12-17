import AppKit
import CoreGraphics
import SwiftUI

@MainActor
public final class SetupSheet {
  static let shared = SetupSheet()
  static let widthPoints: CGFloat = 680
  static let heightPoints: CGFloat = 510
  private var sheet: NSWindow?
  private var model: SetupModel?
  private var tourAvailableCheck: (@MainActor () -> Bool)?
  private var startTourAction: (@MainActor () -> Void)?
  private var finishAction: (@MainActor (Bool) -> Void)?
  private var launchTourAfterDismiss = false

  var isPresented: Bool { sheet != nil }
  var currentModel: SetupModel? { model }

  @discardableResult
  public static func open(
    over parent: NSWindow,
    tourAvailable: @escaping @MainActor () -> Bool,
    startTour: @escaping @MainActor () -> Void
  ) -> Bool {
    shared.open(over: parent, tourAvailable: tourAvailable, startTour: startTour)
  }

  private func open(
    over parent: NSWindow,
    tourAvailable: @escaping @MainActor () -> Bool,
    startTour: @escaping @MainActor () -> Void
  ) -> Bool {
    guard sheet == nil, parent.attachedSheet == nil else { return false }
    let state = InstallState.directory
    let model = SetupModel(
      bindings: Core.bindings(), state: state, tourAvailable: tourAvailable())
    tourAvailableCheck = tourAvailable
    startTourAction = startTour
    launchTourAfterDismiss = false
    let width = min(Self.widthPoints, (parent.screen?.visibleFrame.width ?? 720) - 32)
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: width, height: Self.heightPoints),
      styleMask: [.titled], backing: .buffered, defer: false)
    model.appearance.look.apply(to: window)
    window.isReleasedWhenClosed = false
    let finish: @MainActor (Bool) -> Void = { [weak self, weak parent, weak window] start in
      guard let parent, let window else { return }
      self?.launchTourAfterDismiss = start
      do {
        try SetupLaunch.dismissed(in: state)
      } catch {
        Core.warn("setup.dismissal.failed", ["error": error.localizedDescription])
      }
      parent.endSheet(window)
    }
    finishAction = finish
    let view = SetupView(
      model: model,
      applyLook: { [weak window] look in
        if let window { look.apply(to: window) }
      },
      dismiss: { finish(false) },
      startTour: { finish(true) }
    )
    let host = NSHostingView(rootView: view)
    host.sizingOptions = []
    window.contentView = host
    self.model = model
    sheet = window
    model.rememberStep()
    parent.beginSheet(window) { [weak self, weak window] _ in
      window?.orderOut(nil)
      let runTour = self?.launchTourAfterDismiss == true ? self?.startTourAction : nil
      self?.launchTourAfterDismiss = false
      self?.tourAvailableCheck = nil
      self?.startTourAction = nil
      self?.finishAction = nil
      self?.sheet = nil
      self?.model = nil
      runTour?()
    }
    return true
  }

  func finish(startTour: Bool) {
    finishAction?(startTour)
  }

  func apply(bindings: [Core.Binding]) {
    model?.bindings = bindings
  }

  func refreshAppearance() {
    model?.apply(appearance: .current)
  }

  func refreshTourAvailability() {
    guard let check = tourAvailableCheck else { return }
    model?.tourAvailable = check()
  }
}

@MainActor
@Observable
final class SetupModel {
  private(set) var step: SetupStep
  var bindings: [Core.Binding]
  var permissions: [SetupPermission: SetupPermission.Status] = [:]
  var mayAskForNotifications = false
  private var openedRestartSettings = Set<SetupPermission>()
  var themes: SetupThemes?
  private var savedTheme: String?
  private var preview: (id: String, appearance: SetupAppearance?)?
  private var activeAppearance: SetupAppearance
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
  var tourAvailable = false
  private var queuedTheme: SetupTheme?
  private let command = SetupCommand()
  private let state: URL?
  private let saveTheme: @MainActor (String) async throws -> Void
  private let reload: @MainActor () -> Void
  let appURL: URL?

  init(
    bindings: [Core.Binding], bundleURL: URL = Bundle.main.bundleURL, state: URL? = nil,
    appearance: SetupAppearance = .current, tourAvailable: Bool = false,
    saveTheme: (@MainActor (String) async throws -> Void)? = nil,
    reload: @escaping @MainActor () -> Void = {
      Core.reloadConfig(automatic: true)
    }
  ) {
    step = SetupLaunch.savedStep(in: state) ?? .welcome
    self.bindings = bindings
    self.state = state
    activeAppearance = appearance
    self.tourAvailable = tourAvailable
    self.saveTheme =
      saveTheme ?? { name in
        let _: Saved = try await SetupCommand().run(["theme", name])
      }
    self.reload = reload
    appURL = bundleURL.pathExtension == "app" ? bundleURL : nil
  }

  var selectedTheme: String? { preview?.id ?? savedTheme }

  var appearance: SetupAppearance { preview?.appearance ?? activeAppearance }

  func apply(appearance: SetupAppearance) {
    activeAppearance = appearance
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
    rememberStep()
  }

  func rememberStep() {
    do {
      try SetupLaunch.save(step: step, in: state)
    } catch {
      Core.warn("setup.step.save.failed", ["error": error.localizedDescription])
    }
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
        if !Task.isCancelled, !writingSettings {
          themes = loaded
          savedTheme = loaded.selected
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
    // Screen Recording preflight reports the grant in force for this process.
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

  func permissionStatus(_ permission: SetupPermission) -> SetupPermission.Status {
    if openedRestartSettings.contains(permission) { return .restart }
    return permissions[permission] ?? .check
  }

  var permissionRestartReminder: String? {
    guard !openedRestartSettings.isEmpty else { return nil }
    return "If you changed an optional permission, quit and reopen Zeno to apply it."
  }

  func change(
    _ permission: SetupPermission, open: (URL) -> Bool = { NSWorkspace.shared.open($0) }
  ) {
    if permission == .notifications && mayAskForNotifications {
      Task {
        do {
          try await PaneNotifier.shared.requestSetupAuthorization()
        } catch {
          fail("macOS couldn’t enable notifications.", error)
        }
        await refreshPermissions()
      }
    } else if permission.openSettings(open) {
      if permission.needsRestartGuidance { openedRestartSettings.insert(permission) }
      feedback = nil
    } else {
      feedback = .init(title: "Open System Settings to change this permission.")
    }
  }

  func chooseTheme(_ theme: SetupTheme) {
    guard theme.problem == nil, selectedTheme != theme.id else { return }
    preview = (theme.id, SetupAppearance(preview: theme))
    queuedTheme = theme
    saveQueuedThemes()
  }

  private func saveQueuedThemes() {
    guard !writingSettings, queuedTheme != nil else { return }
    writingSettings = true
    Task {
      while let theme = queuedTheme {
        queuedTheme = nil
        do {
          try await saveTheme(theme.id)
          savedTheme = theme.id
          reload()
          // The core queues the updated appearance on the main queue during reload.
          await withCheckedContinuation { continuation in
            DispatchQueue.main.async { continuation.resume() }
          }
          if step == .appearance { feedback = nil }
        } catch {
          if step == .appearance { fail("Couldn’t save the theme.", error) }
        }
      }
      preview = nil
      writingSettings = false
    }
  }

  func importGhostty() {
    guard !writingSettings, let ghostty, !ghostty.settings.rows.isEmpty else { return }
    writingSettings = true
    Task {
      defer {
        writingSettings = false
        saveQueuedThemes()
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
