import AppKit
import CoreGraphics
import Foundation
import Observation
import UserNotifications

public enum SetupLaunch {
  private static let completed = "onboarding-completed"
  private static let pending = "onboarding-pending"

  public static func suppressed(
    arguments: [String], environment: [String: String]
  ) -> Bool {
    arguments.contains("--no-onboarding") || environment["ZENO_NO_ONBOARDING"] == "1"
      || environment["ZENO_DAEMON_ENDS_WITH"] != nil || environment["ZENO_CONTRACT_ROOT"] != nil
  }

  public static func didDismiss(in state: URL?) -> Bool {
    guard let state else { return false }
    return FileManager.default.fileExists(atPath: state.appendingPathComponent(completed).path)
  }

  public static func shouldOpen(
    arguments: [String], environment: [String: String], bundled: Bool, state: URL?,
    files: FileManager = .default
  ) -> Bool {
    guard bundled, let state, !suppressed(arguments: arguments, environment: environment),
      launchReopensEveryWindow(arguments: arguments, environment: environment),
      launchShow(arguments: arguments) == nil
    else { return false }
    if files.fileExists(atPath: state.appendingPathComponent(completed).path) { return false }
    if files.fileExists(atPath: state.appendingPathComponent(pending).path) { return true }
    let home = zenoHome(environment: environment)
    let legacyState = home?.appendingPathComponent("state")
    let records = [
      state.appendingPathComponent("windows"),
      legacyState?.appendingPathComponent("windows"),
      legacyState?.appendingPathComponent("daemons"),
    ].compactMap { $0 }
    let priorWorkspace = records.contains { directory in
      let entries = try? files.contentsOfDirectory(atPath: directory.path)
      return entries?.contains { !$0.hasPrefix(".") } ?? false
    }
    return !priorWorkspace && configPath(environment: environment) == nil
      && strandedConfigPath(environment: environment) == nil
      && !(legacyState.map {
        files.fileExists(atPath: $0.appendingPathComponent("window.toml").path)
      }
        ?? false)
  }

  @MainActor public static func rememberPending() {
    do {
      try mark(pending, in: InstallState.directory)
    } catch {
      Core.warn("setup.pending.failed", ["error": error.localizedDescription])
    }
  }

  static func dismissed(in state: URL?) throws {
    try mark(completed, in: state)
  }

  private static func mark(_ name: String, in state: URL?) throws {
    guard let state else { return }
    try FileManager.default.createDirectory(at: state, withIntermediateDirectories: true)
    try Data().write(to: state.appendingPathComponent(name), options: .atomic)
  }
}

enum SetupStep: Int, CaseIterable, Identifiable {
  case welcome, permissions, appearance, agents, importSettings, shortcuts

  var id: Self { self }

  var title: String {
    switch self {
    case .welcome: "Welcome"
    case .permissions: "Permissions"
    case .appearance: "Appearance"
    case .agents: "Agents"
    case .importSettings: "Import"
    case .shortcuts: "Shortcuts"
    }
  }
}

enum SetupPermission: String, CaseIterable, Identifiable {
  case disk = "Full Disk Access"
  case notifications = "Notifications"
  case screen = "Screen Recording"
  case developerTools = "Developer Tools"

  var id: Self { self }

  var explanation: String {
    switch self {
    case .disk: "Lets commands and agents access protected files, including your Documents."
    case .notifications: "Get alerts when an agent needs a reply or a long command finishes."
    case .screen: "Lets tools in Zeno take screenshots of your Mac."
    case .developerTools: "Can shorten the first run of freshly compiled programs."
    }
  }

  var settings: URL {
    let route =
      switch self {
      case .disk: "com.apple.preference.security?Privacy_AllFiles"
      case .notifications: "com.apple.Notifications-Settings.extension"
      case .screen: "com.apple.preference.security?Privacy_ScreenCapture"
      case .developerTools: "com.apple.preference.security?Privacy_DevTools"
      }
    return URL(string: "x-apple.systempreferences:\(route)")!
  }

  enum Status: String {
    case on = "On"
    case off = "Off"
    case check = "Check in Settings"
  }

  static func diskAccess(home: URL) -> Status {
    let candidates = [
      "Library/Mail", "Library/Safari/Bookmarks.plist", "Library/Messages/chat.db",
    ]
    var denied = false
    for candidate in candidates {
      let descriptor = open(home.appendingPathComponent(candidate).path, O_RDONLY | O_NONBLOCK)
      if descriptor >= 0 {
        close(descriptor)
        return .on
      }
      denied = denied || errno == EACCES || errno == EPERM
    }
    return denied ? .off : .check
  }
}

struct SetupTheme: Decodable, Identifiable {
  let id: String
  var dark: Bool?
  var background: String?
  var foreground: String?
  var accent: String?
  var sidebar: String?
  var raised: String?
  var palette: [String]?
  var problem: String?

  var name: String {
    switch id {
    case "tokyo-night": "Tokyo Night"
    case "onedark-pro": "OneDark Pro"
    case "catppuccin-mocha": "Catppuccin Mocha"
    case "gruvbox-dark": "Gruvbox Dark"
    case "rose-pine": "Rosé Pine"
    case "catppuccin-latte": "Catppuccin Latte"
    default: id
    }
  }
}

struct SetupThemes: Decodable {
  let selected: String
  let previews: [SetupTheme]
}

struct SetupAgent: Decodable, Identifiable {
  enum Status: String, Decodable {
    case unavailable, installed, outdated, manual, missing, unknown

    var label: String {
      switch self {
      case .unavailable: "Not found on this Mac"
      case .installed: "Adapter installed"
      case .outdated: "Adapter needs update"
      case .manual: "Manual setup"
      case .missing: "Adapter not installed"
      case .unknown: "Adapter status unavailable"
      }
    }
  }

  let id: String
  let name: String
  let found: Bool
  let status: Status
  let manualInstructions: String?

  var canInstall: Bool {
    found && [.outdated, .missing, .unknown].contains(status)
  }
}

struct GhosttyImport: Decodable {
  let sources: [String]
  let settings: Settings
  let skipped: [String]

  struct Settings: Codable {
    var fontFamily: String?
    var fontSizePoints: Double?
    var optionAsAlt: String?
    var scrollbackBytes: Int64?
    var theme: String?

    var rows: [SetupShortcut] {
      var rows: [SetupShortcut] = []
      if let fontFamily { rows.append(.init(title: "Font", detail: fontFamily)) }
      if let fontSizePoints {
        rows.append(.init(title: "Font size", detail: "\(fontSizePoints.formatted()) pt"))
      }
      if let optionAsAlt {
        let label =
          switch optionAsAlt {
          case "left": "Left Option key"
          case "right": "Right Option key"
          case "always": "Both Option keys"
          default: "Off"
          }
        rows.append(.init(title: "Option as Alt", detail: label))
      }
      if let scrollbackBytes {
        rows.append(.init(title: "Output history", detail: "\(scrollbackBytes.formatted()) bytes"))
      }
      if let theme { rows.append(.init(title: "Theme", detail: SetupTheme(id: theme).name)) }
      return rows
    }
  }
}

struct SetupShortcut: Identifiable {
  let title: String
  let detail: String
  var id: String { title }

  @MainActor static func starter(_ bindings: [Core.Binding]) -> [Self] {
    func chord(_ action: String) -> String {
      let result = bindings.first { $0.action == action }.map(Shortcuts.spell) ?? ""
      return result.isEmpty ? "(unbound)" : result
    }
    let numbered = (1...9).map { chord(NumberedChord.action(for: $0)) }
    let defaultNumbers = zip(1...9, numbered).allSatisfy { index, chord in chord == "⌘\(index)" }
    let numbers =
      defaultNumbers
      ? "\(numbered[0])–\(numbered[8])"
      : zip(1...9, numbered).map { "\($0): \($1)" }.joined(separator: "   ")
    return [
      .init(title: "Find a pane or run an action", detail: chord("omni_bar")),
      .init(
        title: "Open a pane to the right / below",
        detail: "\(chord("split_right")) / \(chord("split_down"))"),
      .init(
        title: defaultNumbers
          ? "Hold ⌘ and press the numbers beside the pane in order" : "Jump to a numbered pane",
        detail: numbers),
      .init(title: "Go to the next pane that needs your attention", detail: chord("focus_asking")),
      .init(title: "Enlarge the current pane or restore its size", detail: chord("zoom")),
      .init(title: "Show or hide the sidebar", detail: chord("toggle_sidebar")),
      .init(title: "Open Keyboard Shortcuts", detail: chord("show_shortcuts")),
    ]
  }
}

struct SetupCommand: Sendable {
  let executable: URL

  init(executable: String = CommandLine.arguments[0]) {
    self.executable = URL(fileURLWithPath: executable).deletingLastPathComponent()
      .appendingPathComponent("zeno-cli")
  }

  func run<Answer: Decodable & Sendable>(
    _ arguments: [String], as type: Answer.Type = Answer.self
  ) async throws -> Answer {
    try await Task.detached {
      let process = Process()
      let output = Pipe()
      let errors = Pipe()
      process.executableURL = executable
      process.arguments = ["__app-setup"] + arguments
      process.standardInput = FileHandle.nullDevice
      process.standardOutput = output
      process.standardError = errors
      try process.run()
      let errorReader = Task.detached { errors.fileHandleForReading.readDataToEndOfFile() }
      let data = output.fileHandleForReading.readDataToEndOfFile()
      let error = await errorReader.value
      process.waitUntilExit()
      guard process.terminationStatus == 0 else {
        throw SetupFailure(details: String(decoding: error, as: UTF8.self))
      }
      return try JSONDecoder().decode(type, from: data)
    }.value
  }
}

struct SetupFailure: LocalizedError {
  let details: String
  var errorDescription: String? { details }
}
