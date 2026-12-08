import Foundation
import Testing

@testable import MusterMac

// A save that does not reach the watcher is a config that silently stops taking effect, and the
// person's only way to find out is noticing that a change did nothing. Real files, because what
// is under test is which writes the OS reports, and nothing short of the OS answers that.

/// A directory of its own holding a config file, removed when the case ends.
private struct Scratch {
  let directory: URL
  var config: URL { directory.appendingPathComponent("config.toml") }

  init() throws {
    directory = FileManager.default.temporaryDirectory
      .appendingPathComponent("muster-watcher-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    try Data("scrollback = 1\n".utf8).write(to: config)
  }

  func remove() {
    try? FileManager.default.removeItem(at: directory)
  }

  /// Writes over the file's own bytes, as `printf > config.toml` and an editor's write-in-place
  /// mode do: the file changes and the directory holding it does not.
  func writeInPlace(_ text: String) throws {
    let handle = try FileHandle(forWritingTo: config)
    try handle.truncate(atOffset: 0)
    try handle.write(contentsOf: Data(text.utf8))
    try handle.close()
  }

  /// Saves the way most editors do, by writing a new file and renaming it over the old one.
  func replace(_ text: String) throws {
    let written = directory.appendingPathComponent("config.toml.tmp")
    try Data(text.utf8).write(to: written)
    _ = try FileManager.default.replaceItemAt(config, withItemAt: written)
  }
}

/// Counts the watcher's calls.
@MainActor
private final class Calls {
  var count = 0
}

@MainActor
@Test func aConfigWrittenInPlaceIsReadAgain() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let calls = Calls()
  let watcher = ConfigWatcher(path: scratch.config.path) { calls.count += 1 }
  #expect(watcher.start())

  try scratch.writeInPlace("scrollback = 2\n")

  await until("a write in place to be noticed") { calls.count >= 1 }
  watcher.stop()
}

@MainActor
@Test func aWriteInPlaceAfterAReplacingSaveIsReadAgain() async throws {
  // The replacing save leaves a new file where the watched one was, and a watch still on the old
  // one would miss every write in place after it.
  let scratch = try Scratch()
  defer { scratch.remove() }
  let calls = Calls()
  let watcher = ConfigWatcher(path: scratch.config.path) { calls.count += 1 }
  #expect(watcher.start())

  try scratch.replace("scrollback = 2\n")
  await until("a replacing save to be noticed") { calls.count >= 1 }
  try scratch.writeInPlace("scrollback = 3\n")

  await until("a write in place after a replacing save to be noticed") { calls.count >= 2 }
  watcher.stop()
}

@MainActor
@Test func aThemeSavedInThemesDirectoryTriggersReload() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let themes = scratch.directory.appendingPathComponent("themes", isDirectory: true)
  let theme = themes.appendingPathComponent("evening.toml")
  let calls = Calls()
  let watcher = ConfigWatcher(path: scratch.config.path) { calls.count += 1 }
  #expect(watcher.start())

  // Creating themes/ and adding a theme file after start() is picked up automatically.
  try FileManager.default.createDirectory(at: themes, withIntermediateDirectories: true)
  try Data("[colors]\nforeground = \"#111111\"\n".utf8).write(to: theme)
  await until("the creation of a theme file to be noticed") { calls.count >= 1 }

  // Subsequent in-place write on the theme file triggers reload.
  let handle = try FileHandle(forWritingTo: theme)
  try handle.truncate(atOffset: 0)
  try handle.write(contentsOf: Data("[colors]\nforeground = \"#222222\"\n".utf8))
  try handle.close()
  await until("an in-place theme save to be noticed") { calls.count >= 2 }

  // Atomic replacing save on the theme file also triggers reload.
  let tmp = themes.appendingPathComponent(".evening.toml.tmp")
  try Data("[colors]\nforeground = \"#333333\"\n".utf8).write(to: tmp)
  _ = try FileManager.default.replaceItemAt(theme, withItemAt: tmp)
  await until("a replacing theme save to be noticed") { calls.count >= 3 }
  watcher.stop()
}
