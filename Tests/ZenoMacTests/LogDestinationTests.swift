import Foundation
import Testing

@testable import ZenoMac

// Where a run's log goes. An isolated run that writes beside the person's own mixes two runs'
// records in one directory, and two isolated runs at once fight over `latest.jsonl`.

@Test func aRunLogsBesideThePersonsOtherRuns() {
  #expect(
    logDirectory(environment: ["HOME": "/home/a"])
      == FileManager.default.homeDirectoryForCurrentUser
      .appendingPathComponent("Library/Logs/zeno", isDirectory: true))
}

@Test func zenoHomeMovesTheRunLog() {
  #expect(
    logDirectory(environment: ["ZENO_HOME": "/scratch", "HOME": "/home/a"])
      == URL(fileURLWithPath: "/scratch/logs", isDirectory: true))
}

@Test func anEmptyZenoHomeMovesNothing() {
  // The same reading `zenoHome(environment:)` gives it: set and empty is unset.
  #expect(
    logDirectory(environment: ["ZENO_HOME": "", "HOME": "/home/a"])
      == FileManager.default.homeDirectoryForCurrentUser
      .appendingPathComponent("Library/Logs/zeno", isDirectory: true))
}
