import Foundation

/// Finds a libghostty crash dump left by the previous run of Zeno.
///
/// When Zeno itself traps, libghostty's sentry-native crash handler records an envelope in its
/// cache and ends the process with `_exit(6)` before macOS writes a crash report or Zeno finishes
/// its run log. On the next launch, `ghostty_init` flushes that envelope into a `.ghosttycrash`
/// file under `~/.local/state/ghostty/crash` (or `$XDG_STATE_HOME/ghostty/crash`) on a background
/// thread. Matching the event timestamp inside the dump against the previous run's log lets the
/// next launch name the dump on stderr and in the run log.
public enum CrashDump {
  /// A dump written for a previous run whose log did not record a clean exit.
  public struct PreviousCrash: Equatable, Sendable {
    public let dump: URL
    public let previousLog: URL

    public init(dump: URL, previousLog: URL) {
      self.dump = dump
      self.previousLog = previousLog
    }
  }

  /// Information read from the previous run's log before this launch replaces `latest.jsonl`.
  public struct UncleanRun: Equatable, Sendable {
    public let log: URL
    public let lastLogged: Date
    public let launchedAt: Date
    public let alreadyReported: Set<String>

    public init(log: URL, lastLogged: Date, launchedAt: Date, alreadyReported: Set<String> = []) {
      self.log = log
      self.lastLogged = lastLogged
      self.launchedAt = launchedAt
      self.alreadyReported = alreadyReported
    }
  }

  /// Where libghostty writes `.ghosttycrash` dumps on this machine.
  public static func directory(
    environment: [String: String] = ProcessInfo.processInfo.environment
  ) -> URL {
    if let state = environment["XDG_STATE_HOME"], !state.isEmpty {
      return URL(fileURLWithPath: state, isDirectory: true)
        .appendingPathComponent("ghostty/crash", isDirectory: true)
    }
    return FileManager.default.homeDirectoryForCurrentUser
      .appendingPathComponent(".local/state/ghostty/crash", isDirectory: true)
  }

  /// Inspects `previousLog` before `startLogging()` replaces `latest.jsonl`. Returns `nil` when
  /// there is no prior log or the prior run recorded a clean exit (`app.quit` or
  /// `app.setup.failed`).
  public static func uncleanPreviousRun(
    previousLog: URL?, launchedAt: Date = Date()
  ) -> UncleanRun? {
    guard let previousLog, FileManager.default.fileExists(atPath: previousLog.path) else {
      return nil
    }
    let sample = readHeadAndTail(of: previousLog)
    if endedCleanly(sample.tail) { return nil }
    guard let lastLogged = lastLogDate(of: previousLog, head: sample.head, tail: sample.tail) else {
      return nil
    }
    return UncleanRun(
      log: previousLog,
      lastLogged: lastLogged,
      launchedAt: launchedAt,
      alreadyReported: reportedDumps(in: sample.head))
  }

  /// Searches `crashDirectory` for a `.ghosttycrash` dump whose embedded event timestamp falls
  /// between the previous run's last logged event and `launchedAt`.
  public static func findDump(
    for run: UncleanRun, crashDirectory: URL = directory()
  ) -> PreviousCrash? {
    let earliest = run.lastLogged.addingTimeInterval(-1)
    let latest = run.launchedAt.addingTimeInterval(1)

    guard
      let entries = try? FileManager.default.contentsOfDirectory(
        at: crashDirectory,
        includingPropertiesForKeys: nil,
        options: [.skipsHiddenFiles])
    else { return nil }

    var newest: (url: URL, timestamp: Date)?
    for url in entries where url.pathExtension == "ghosttycrash" {
      if run.alreadyReported.contains(url.standardizedFileURL.path) { continue }
      guard let timestamp = eventTimestamp(of: url), timestamp >= earliest, timestamp <= latest
      else { continue }
      if let current = newest {
        if timestamp > current.timestamp
          || (timestamp == current.timestamp && url.path > current.url.path)
        {
          newest = (url, timestamp)
        }
      } else {
        newest = (url, timestamp)
      }
    }
    return newest.map { PreviousCrash(dump: $0.url, previousLog: run.log) }
  }

  /// Checks for a dump after `Core.startRenderer` initializes libghostty. Because sentry flushes
  /// old runs into `.ghosttycrash` on its own background thread, retries briefly when `run` is
  /// present and no dump has appeared yet.
  @MainActor
  public static func reportAfterRendererStart(
    _ run: UncleanRun?,
    crashDirectory: URL = directory(),
    retryDelaysMs: [UInt64] = [100, 250, 500, 1000, 1000],
    onReport: @escaping @MainActor (PreviousCrash) -> Void = { report($0) }
  ) {
    guard let run else { return }
    if let crash = findDump(for: run, crashDirectory: crashDirectory) {
      onReport(crash)
      return
    }
    Task { @MainActor in
      for delayMs in retryDelaysMs {
        try? await Task.sleep(for: .milliseconds(delayMs))
        if let crash = findDump(for: run, crashDirectory: crashDirectory) {
          onReport(crash)
          return
        }
      }
    }
  }

  /// Reports a detected previous crash on stderr and in the run log.
  public static func report(_ crash: PreviousCrash?) {
    guard let crash else { return }
    FileHandle.standardError.write(
      Data("zeno: previous run ended in a crash; dump at \(crash.dump.path)\n".utf8))
    Core.warn(
      "app.previous_crash",
      [
        "dump": crash.dump.path,
        "previous_log": crash.previousLog.path,
        "impact": "the previous run ended in a crash that libghostty caught before macOS wrote a "
          + "crash report or Zeno finished its log",
        "check": "inspect the libghostty crash dump alongside previous_log",
      ])
  }

  /// Reads the crash event timestamp from the sentry envelope header at the start of a
  /// `.ghosttycrash` file.
  static func eventTimestamp(of url: URL) -> Date? {
    guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
    defer { try? handle.close() }
    guard let data = try? handle.read(upToCount: envelopeHeaderBytes), !data.isEmpty else {
      return nil
    }
    let header = String(decoding: data, as: UTF8.self)
    return parseEventTimestamp(in: header)
  }

  static func parseEventTimestamp(in header: String) -> Date? {
    let key = "\"timestamp\":"
    guard let keyRange = header.range(of: key) else { return nil }
    var cursor = keyRange.upperBound
    while cursor < header.endIndex, header[cursor].isWhitespace {
      cursor = header.index(after: cursor)
    }
    guard cursor < header.endIndex else { return nil }
    if header[cursor] == "\"" {
      let start = header.index(after: cursor)
      guard let end = header[start...].firstIndex(of: "\"") else { return nil }
      return parseISO8601(String(header[start..<end]))
    }
    var end = cursor
    while end < header.endIndex,
      header[end].isNumber || header[end] == "." || header[end] == "-" || header[end] == "+"
        || header[end] == "e" || header[end] == "E"
    {
      end = header.index(after: end)
    }
    guard let seconds = Double(header[cursor..<end]) else { return nil }
    return Date(timeIntervalSince1970: seconds)
  }

  /// Every pane's bridge logs about a kilobyte after `app.quit`, so a clean quit of a full window
  /// leaves that record well short of the end.
  private static let windowBytes = 256 * 1024
  private static let envelopeHeaderBytes = 2048

  private static func parseISO8601(_ text: String) -> Date? {
    let withFractional = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
    let plain = Date.ISO8601FormatStyle(includingFractionalSeconds: false)
    return (try? withFractional.parse(text)) ?? (try? plain.parse(text))
  }

  private static func readHeadAndTail(of url: URL) -> (head: String, tail: String) {
    guard let handle = try? FileHandle(forReadingFrom: url) else { return ("", "") }
    defer { try? handle.close() }
    let size = (try? handle.seekToEnd()) ?? 0
    try? handle.seek(toOffset: 0)
    if size <= UInt64(windowBytes * 2) {
      let all = (try? handle.readToEnd()).flatMap { String(data: $0, encoding: .utf8) } ?? ""
      return (all, all)
    }
    let headData = (try? handle.read(upToCount: windowBytes)) ?? Data()
    try? handle.seek(toOffset: size - UInt64(windowBytes))
    let tailData = (try? handle.readToEnd()) ?? Data()
    return (
      String(decoding: headData, as: UTF8.self),
      String(decoding: tailData, as: UTF8.self)
    )
  }

  private static func endedCleanly(_ tail: String) -> Bool {
    for line in tail.split(separator: "\n", omittingEmptySubsequences: true).reversed() {
      guard let event = appRecord(from: line)?["event"] as? String else { continue }
      if event == "app.quit" || event == "app.setup.failed" { return true }
    }
    return false
  }

  private static func lastLogDate(of url: URL, head: String, tail: String) -> Date? {
    for part in [tail, head] {
      for line in part.split(separator: "\n", omittingEmptySubsequences: true).reversed() {
        guard let text = appRecord(from: line)?["time"] as? String else { continue }
        if let parsed = parseISO8601(text) { return parsed }
      }
    }
    let values = try? url.resourceValues(forKeys: [.contentModificationDateKey, .creationDateKey])
    return values?.contentModificationDate ?? values?.creationDate
  }

  private static func reportedDumps(in head: String) -> Set<String> {
    var seen: Set<String> = []
    for line in head.split(separator: "\n", omittingEmptySubsequences: true) {
      guard let object = appRecord(from: line),
        object["event"] as? String == "app.previous_crash",
        let dump = object["dump"] as? String
      else { continue }
      seen.insert(URL(fileURLWithPath: dump).standardizedFileURL.path)
    }
    return seen
  }

  /// The record on `line` if the app itself wrote it. The log also holds what each daemon sent,
  /// stamped by the clock of the machine that daemon runs on.
  private static func appRecord(from line: Substring) -> [String: Any]? {
    guard line.first == "{", let data = line.data(using: .utf8),
      let record = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
      record["process"] as? String == "app"
    else { return nil }
    return record
  }
}
