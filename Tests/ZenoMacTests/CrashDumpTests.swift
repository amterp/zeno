import Foundation
import Testing

@testable import ZenoMac

@Suite("Crash dump detection")
struct CrashDumpTests {
  private func makeTempDir() throws -> URL {
    let dir = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-crash-test-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    return dir
  }

  private func write(_ text: String, to url: URL, modified: Date? = nil) throws {
    try FileManager.default.createDirectory(
      at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try Data(text.utf8).write(to: url)
    if let modified {
      try FileManager.default.setAttributes([.modificationDate: modified], ofItemAtPath: url.path)
    }
  }

  private func envelope(timestamp: String) -> String {
    "{\"event_id\":\"e7802141-e4fd-4dc3-3d0e-daec1971ebca\"}\n"
      + "{\"type\":\"event\",\"length\":128}\n"
      + "{\"event_id\":\"e7802141-e4fd-4dc3-3d0e-daec1971ebca\",\"timestamp\":\"\(timestamp)\","
      + "\"platform\":\"native\",\"level\":\"fatal\"}\n"
  }

  @Test("crash directory uses XDG_STATE_HOME when set and falls back to ~/.local/state")
  func crashDirectoryLocation() {
    let custom = CrashDump.directory(environment: ["XDG_STATE_HOME": "/tmp/custom-state"])
    #expect(custom.path == "/tmp/custom-state/ghostty/crash")

    let fallback = CrashDump.directory(environment: [:])
    #expect(fallback.path.hasSuffix("/.local/state/ghostty/crash"))
  }

  @Test("matches the event timestamp inside the dump even when the file was flushed at next launch")
  func detectsDumpByEventTimestampNotMtime() throws {
    let root = try makeTempDir()
    defer { try? FileManager.default.removeItem(at: root) }

    let crashDir = root.appendingPathComponent("crash", isDirectory: true)
    let log = root.appendingPathComponent("logs/zeno-2026-12-21_22-50-00-123.jsonl")
    let start = Date(timeIntervalSince1970: 1_766_357_400)
    let launch = start.addingTimeInterval(600)
    let iso = Date.ISO8601FormatStyle(includingFractionalSeconds: true)

    try write(
      "{\"time\":\"\(iso.format(start))\",\"process\":\"app\",\"event\":\"app.launch\"}\n"
        + "{\"time\":\"\(iso.format(start.addingTimeInterval(100)))\",\"process\":\"app\",\"event\":\"pane.focus\"}\n",
      to: log)

    // A crash from another libghostty process that happened earlier while Zeno was still alive
    // (before Zeno's last logged event) is ignored even when flushed later.
    let earlierOtherProcessDump = crashDir.appendingPathComponent("other.ghosttycrash")
    try write(
      envelope(timestamp: iso.format(start.addingTimeInterval(40))), to: earlierOtherProcessDump,
      modified: launch.addingTimeInterval(2))

    // The matching crash happened 120s into the previous run (after the last logged event at 100s),
    // with microsecond precision, and was flushed to disk after the next launch started.
    let matchingDump = crashDir.appendingPathComponent("newer.ghosttycrash")
    let crashAt = iso.format(start.addingTimeInterval(120)).replacingOccurrences(
      of: "Z", with: "446Z")
    try write(
      envelope(timestamp: crashAt), to: matchingDump, modified: launch.addingTimeInterval(3))

    let run = try #require(CrashDump.uncleanPreviousRun(previousLog: log, launchedAt: launch))
    let detected = CrashDump.findDump(for: run, crashDirectory: crashDir)
    #expect(detected?.dump.resolvingSymlinksInPath() == matchingDump.resolvingSymlinksInPath())
    #expect(detected?.previousLog.resolvingSymlinksInPath() == log.resolvingSymlinksInPath())

    // If only the earlier other-process dump exists, nothing is attributed to this run.
    try FileManager.default.removeItem(at: matchingDump)
    #expect(CrashDump.findDump(for: run, crashDirectory: crashDir) == nil)
  }

  @Test("ignores clean quits and dumps already reported by the previous run")
  func ignoresCleanQuitAndAlreadyReportedDump() throws {
    let root = try makeTempDir()
    defer { try? FileManager.default.removeItem(at: root) }

    let crashDir = root.appendingPathComponent("crash", isDirectory: true)
    let start = Date(timeIntervalSince1970: 1_766_357_400)
    let launch = start.addingTimeInterval(120)
    let iso = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
    let dump = crashDir.appendingPathComponent("crashed.ghosttycrash")
    try write(envelope(timestamp: iso.format(start.addingTimeInterval(60))), to: dump)

    let cleanLog = root.appendingPathComponent("logs/clean.jsonl")
    try write(
      "{\"time\":\"\(iso.format(start))\",\"process\":\"app\",\"event\":\"app.launch\"}\n"
        + "{\"time\":\"\(iso.format(start.addingTimeInterval(90)))\",\"process\":\"app\",\"event\":\"app.quit\"}\n",
      to: cleanLog)
    #expect(CrashDump.uncleanPreviousRun(previousLog: cleanLog, launchedAt: launch) == nil)

    let alreadyReportedLog = root.appendingPathComponent("logs/reported.jsonl")
    let escapedPath = dump.path.replacingOccurrences(of: "\\", with: "\\\\")
    try write(
      "{\"time\":\"\(iso.format(start))\",\"process\":\"app\",\"event\":\"app.launch\"}\n"
        + "{\"time\":\"\(iso.format(start.addingTimeInterval(0.01)))\",\"process\":\"app\",\"event\":\"app.previous_crash\",\"dump\":\"\(escapedPath)\"}\n",
      to: alreadyReportedLog)
    let run = try #require(
      CrashDump.uncleanPreviousRun(previousLog: alreadyReportedLog, launchedAt: launch))
    #expect(CrashDump.findDump(for: run, crashDirectory: crashDir) == nil)
  }

  @Test("a daemon whose clock runs ahead does not hide the dump")
  func daemonClockAheadStillMatches() throws {
    let root = try makeTempDir()
    defer { try? FileManager.default.removeItem(at: root) }

    let crashDir = root.appendingPathComponent("crash", isDirectory: true)
    let log = root.appendingPathComponent("logs/ahead.jsonl")
    let start = Date(timeIntervalSince1970: 1_766_357_400)
    let iso = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
    let app = iso.format(start)
    let daemon = iso.format(start.addingTimeInterval(30))
    try write(
      "{\"time\":\"\(app)\",\"process\":\"app\",\"event\":\"app.launch\"}\n"
        + "{\"time\":\"\(daemon)\",\"process\":\"daemon\",\"event\":\"daemon.pane.exited\"}\n",
      to: log)
    let dump = crashDir.appendingPathComponent("crashed.ghosttycrash")
    try write(envelope(timestamp: iso.format(start.addingTimeInterval(1))), to: dump)

    let run = try #require(
      CrashDump.uncleanPreviousRun(previousLog: log, launchedAt: start.addingTimeInterval(120)))
    let detected = CrashDump.findDump(for: run, crashDirectory: crashDir)
    #expect(detected?.dump.resolvingSymlinksInPath() == dump.resolvingSymlinksInPath())
  }

  @Test("a clean quit is found behind what the bridges of forty panes logged after it")
  func cleanQuitOfAFullWindow() throws {
    let root = try makeTempDir()
    defer { try? FileManager.default.removeItem(at: root) }

    let log = root.appendingPathComponent("logs/full.jsonl")
    let time = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
      .format(Date(timeIntervalSince1970: 1_766_357_400))
    let detail = String(repeating: "x", count: 1000)
    let bridges = (1...40).map {
      "{\"time\":\"\(time)\",\"process\":\"bridge:p\($0)\",\"event\":\"bridge.ended\",\"detail\":\"\(detail)\"}\n"
    }
    try write(
      "{\"time\":\"\(time)\",\"process\":\"app\",\"event\":\"app.quit\"}\n" + bridges.joined(),
      to: log)
    #expect(CrashDump.uncleanPreviousRun(previousLog: log) == nil)
  }

  @MainActor
  @Test("reportAfterRendererStart finds a dump written asynchronously after launch")
  func reportsDelayedDumpAfterRendererStart() async throws {
    let root = try makeTempDir()
    defer { try? FileManager.default.removeItem(at: root) }

    let crashDir = root.appendingPathComponent("crash", isDirectory: true)
    try FileManager.default.createDirectory(at: crashDir, withIntermediateDirectories: true)
    let log = root.appendingPathComponent("logs/zeno-delayed.jsonl")
    let start = Date(timeIntervalSince1970: 1_766_357_400)
    let launch = start.addingTimeInterval(300)
    let iso = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
    try write(
      "{\"time\":\"\(iso.format(start))\",\"process\":\"app\",\"event\":\"app.launch\"}\n", to: log)

    let run = try #require(CrashDump.uncleanPreviousRun(previousLog: log, launchedAt: launch))
    let dump = crashDir.appendingPathComponent("delayed.ghosttycrash")

    var reported: CrashDump.PreviousCrash?
    CrashDump.reportAfterRendererStart(
      run, crashDirectory: crashDir, retryDelaysMs: [20, 40, 80, 120]
    ) { reported = $0 }

    // Simulate sentry flushing the dump shortly after ghostty_init returns.
    try await Task.sleep(for: .milliseconds(30))
    try write(envelope(timestamp: iso.format(start.addingTimeInterval(90))), to: dump)

    for _ in 0..<20 where reported == nil {
      try await Task.sleep(for: .milliseconds(20))
    }
    #expect(reported?.dump.resolvingSymlinksInPath() == dump.resolvingSymlinksInPath())
  }

  @Test("previousRunLog reads latest.jsonl before the next run replaces it")
  func previousRunLogResolvesLatestSymlink() throws {
    let home = try makeTempDir()
    defer { try? FileManager.default.removeItem(at: home) }

    let logs = home.appendingPathComponent("logs", isDirectory: true)
    let prior = logs.appendingPathComponent("zeno-2026-12-21_22-50-00-1.jsonl")
    try write("{\"event\":\"app.launch\"}\n", to: prior)
    try FileManager.default.createSymbolicLink(
      at: logs.appendingPathComponent("latest.jsonl"), withDestinationURL: prior)

    let found = previousRunLog(environment: ["ZENO_HOME": home.path])
    #expect(found?.standardizedFileURL.path == prior.standardizedFileURL.path)
    #expect(previousRunLog(environment: ["ZENO_HOME": home.path, "ZENO_LOG": "0"]) == nil)
    #expect(
      previousRunLog(environment: ["ZENO_HOME": home.path, "ZENO_LOG_FILE": "/tmp/one.jsonl"])
        == nil)
  }
}
