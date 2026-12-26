import Foundation

// Where the logs go, which is the one part of logging that is an OS question. The core
// writes the records; this file decides they belong in ~/Library/Logs, or in an isolated
// run's own home, and hands the path over at startup. Ports pick their own answer here and nothing below changes.

/// The run log that `latest.jsonl` points at before this launch replaces it, or nil when logging
/// is disabled, redirected to an explicit file, or has no prior run in this directory.
public func previousRunLog(
  environment: [String: String] = ProcessInfo.processInfo.environment
) -> URL? {
  if let explicit = environment["ZENO_LOG_FILE"], !explicit.isEmpty { return nil }
  guard environment["ZENO_LOG"] != "0" else { return nil }
  let directory = logDirectory(environment: environment)
  let latest = directory.appendingPathComponent("latest.jsonl")
  if let target = try? FileManager.default.destinationOfSymbolicLink(atPath: latest.path) {
    let resolved = URL(fileURLWithPath: target, relativeTo: directory).standardizedFileURL
    if FileManager.default.fileExists(atPath: resolved.path) { return resolved }
  }
  guard let names = try? FileManager.default.contentsOfDirectory(atPath: directory.path) else {
    return nil
  }
  guard let newest = names.filter({ $0.hasPrefix("zeno-") && $0.hasSuffix(".jsonl") }).sorted().last
  else { return nil }
  return directory.appendingPathComponent(newest)
}

/// Opens this run's log file and points every process Zeno spawns at it.
///
/// Returns the path, so startup can say where to look. Nil means logging is off, which only
/// `ZENO_LOG=0` asks for. On in every build, because the log records the shape of input
/// and never its content unless `ZENO_LOG_INPUT=1` says so, and every bundle before 0.9.0
/// was a debug build that logged: an optimized one going quiet would have taken away the
/// file bug reports are made of without anyone deciding to.
@discardableResult
public func startLogging() -> String? {
  let environment = ProcessInfo.processInfo.environment
  // An explicit file wins, so a bug report can be captured to a path of its own.
  if let path = environment["ZENO_LOG_FILE"], !path.isEmpty {
    return path
  }

  guard environment["ZENO_LOG"] != "0" else { return nil }

  let directory = logDirectory(environment: environment)
  guard
    (try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true))
      != nil
  else { return nil }

  let path =
    directory
    .appendingPathComponent("zeno-\(fileTimestamp())-\(getpid()).jsonl").path

  // Inherited by every bridge this app spawns, which is what puts both sides of a
  // keystroke in one timeline.
  setenv("ZENO_LOG_FILE", path, 1)

  pointLatestAt(path, in: directory)
  pruneSessions(in: directory)
  return path
}

/// Where a run's log goes when nothing names a file for it.
///
/// `~/Library/Logs/zeno`, where macOS keeps an app's logs and Console lists them. A run given
/// a home of its own with `ZENO_HOME` logs into that home instead, because it is isolated
/// everywhere else: beside the person's runs its records would mix with theirs, and it would take
/// `latest.jsonl` from them.
///
/// Takes its environment as a parameter so a test says what it is testing, as
/// `zenoHome(environment:)` does.
func logDirectory(environment: [String: String]) -> URL {
  if let home = environment["ZENO_HOME"], !home.isEmpty {
    return URL(fileURLWithPath: home, isDirectory: true)
      .appendingPathComponent("logs", isDirectory: true)
  }
  return FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent("Library/Logs/zeno", isDirectory: true)
}

/// A stable name for the newest run.
///
/// The whole point of this file is answering "I just hit a bug" without first working out
/// which of forty files was that run.
private func pointLatestAt(_ path: String, in directory: URL) {
  let latest = directory.appendingPathComponent("latest.jsonl")
  try? FileManager.default.removeItem(at: latest)
  try? FileManager.default.createSymbolicLink(
    at: latest, withDestinationURL: URL(fileURLWithPath: path))
}

/// Keeps the newest runs and drops the rest.
///
/// Every launch writes a file and nothing else ever deletes one, so without this the
/// directory grows for as long as Zeno is used.
private func pruneSessions(in directory: URL, keeping keep: Int = 20) {
  guard
    let names = try? FileManager.default.contentsOfDirectory(atPath: directory.path)
  else { return }
  let sessions = names.filter { $0.hasPrefix("zeno-") && $0.hasSuffix(".jsonl") }.sorted()
  for name in sessions.dropLast(keep) {
    try? FileManager.default.removeItem(at: directory.appendingPathComponent(name))
  }
}

/// ISO order, no colons: sorts chronologically as text, and survives a filesystem.
private func fileTimestamp() -> String {
  let formatter = DateFormatter()
  formatter.dateFormat = "yyyy-MM-dd_HH-mm-ss"
  return formatter.string(from: Date())
}
