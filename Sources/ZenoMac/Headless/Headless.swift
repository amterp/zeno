import AppKit
import os

/// A Zeno whose windows are never shown: the whole app, with a home and daemon of its own, that
/// puts nothing on the person's screen and takes neither their keyboard nor their clipboard.
///
/// For running Zeno where a person is working, many at a time. Its windows lay out and draw as
/// shown ones do, `HeadlessScreen` stands in for the window server, and whatever would have
/// reached the person is written to the run log instead (`docs/cli/headless.md`).
public enum Headless {
  /// What asks for one. An argument rather than an environment variable, which every daemon and
  /// pane it started would inherit.
  public static let flag = "--headless"

  private static let on = OSAllocatedUnfairLock(initialState: false)

  public static var isOn: Bool { on.withLock { $0 } }

  /// What points a launch at files outside its home. A headless launch drops them, since one
  /// inherited from a pane or a shell would reach another Zeno's files.
  private static let overrides = [
    "ZENO_CONFIG", "ZENO_STATE", "ZENO_TAB_HOLDERS", "ZENO_COMMANDS", "ZENO_COMMAND_SOCKET",
    "ZENO_LOG_FILE",
  ]

  /// Makes this process headless, or says why it may not be. Before `NSApplication.shared` is
  /// first asked for, because the application object is made once and for good.
  @MainActor public static func begin(home named: String?) -> String? {
    // By the rule the rest of the launch goes by, so that what is checked here is what is used.
    let home = zenoHome(environment: ["ZENO_HOME": named ?? ""])
    if let refusal = refusal(home: home, personal: personalHomes()) { return refusal }
    guard let home else { return nil }
    do {
      try mark(home)
    } catch {
      return "--headless could not mark \(home.path) as a headless home: "
        + error.localizedDescription
    }
    for name in overrides { unsetenv(name) }
    on.withLock { $0 = true }
    HeadlessIntercepts.install()
    return nil
  }

  /// The application object for this launch: AppKit's own, or one that never activates.
  @MainActor public static func application() -> NSApplication {
    guard isOn else {
      let app = NSApplication.shared
      app.setActivationPolicy(.regular)
      return app
    }
    let app = HeadlessApplication.shared
    app.setActivationPolicy(.prohibited)
    HeadlessWatch.start()
    return app
  }

  /// Records something the person would have seen or heard from a shown Zeno.
  static func swallowed(_ what: String, _ fields: [String: String]) {
    Core.info("headless.swallowed", fields.merging(["what": what]) { $1 })
  }

  // MARK: Which homes

  /// Why a headless Zeno may not use `home`, or nil when it may.
  ///
  /// `personal` is every spelling of the everyday Zeno's home. A home inside or around one is
  /// refused with it, as is a home a shown Zeno has used: either would hand this process that
  /// Zeno's daemon, windows and command link.
  static func refusal(
    home: URL?, personal: [URL], files: FileManager = .default
  ) -> String? {
    guard let home, !home.path.isEmpty else {
      return "--headless needs a home of its own: set ZENO_HOME, or pass --home <directory>"
    }
    let resolved = resolve(home)
    for mine in personal.map(resolve) where contains(mine, resolved) || contains(resolved, mine) {
      return "--headless will not use \(home.path), which is or overlaps the everyday Zeno's "
        + "home, \(mine.path). Give it a directory of its own with ZENO_HOME"
    }
    let state = home.appendingPathComponent("state", isDirectory: true)
    if files.fileExists(atPath: state.path), !isMarked(home, files: files) {
      return "--headless will not use \(home.path): a Zeno with windows has used it. Give it a "
        + "directory of its own with ZENO_HOME"
    }
    return nil
  }

  /// Why a launch with windows may not use `home`, or nil when it may.
  public static func refusalToShow(home: URL?) -> String? {
    guard let home, isMarked(home) else { return nil }
    return "\(home.path) belongs to a headless Zeno, so no window was opened. Start it with "
      + "\(flag), or use another ZENO_HOME"
  }

  /// `$HOME` and the account's own home directory, which differ under a changed `$HOME`.
  static func personalHomes(
    environment: [String: String] = ProcessInfo.processInfo.environment
  ) -> [URL] {
    let account = getpwuid(getuid()).flatMap { $0.pointee.pw_dir }.map { String(cString: $0) }
    return [environment["HOME"], account].compactMap { $0 }.filter { !$0.isEmpty }
      .map { URL(fileURLWithPath: $0).appendingPathComponent(".zeno", isDirectory: true) }
  }

  /// The mark a headless home carries. The CLI reads it too (`opening.rs`), since a pane outlives
  /// the app and `zeno window new` with none running would start one that shows itself.
  static func marker(_ home: URL) -> URL {
    home.appendingPathComponent("state/headless")
  }

  private static func isMarked(_ home: URL, files: FileManager = .default) -> Bool {
    files.fileExists(atPath: marker(home).path)
  }

  private static func mark(_ home: URL) throws {
    let marker = marker(home)
    try FileManager.default.createDirectory(
      at: marker.deletingLastPathComponent(), withIntermediateDirectories: true)
    try Data().write(to: marker)
  }

  /// Follows symlinks through the part of the path that exists, so a home about to be created
  /// under a link is judged by where it will really be.
  private static func resolve(_ url: URL) -> URL {
    var existing = url.standardizedFileURL
    var rest: [String] = []
    while !FileManager.default.fileExists(atPath: existing.path), existing.path != "/" {
      rest.insert(existing.lastPathComponent, at: 0)
      existing.deleteLastPathComponent()
    }
    let base = existing.resolvingSymlinksInPath()
    return rest.reduce(base) { $0.appendingPathComponent($1) }.standardizedFileURL
  }

  /// Compared without case, as the Mac's file system does unless formatted otherwise.
  private static func contains(_ outer: URL, _ inner: URL) -> Bool {
    let outer = outer.pathComponents.map { $0.lowercased() }
    return inner.pathComponents.map { $0.lowercased() }.starts(with: outer)
  }
}
