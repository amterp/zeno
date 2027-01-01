import Foundation
import Testing

@testable import ZenoMac

// A save that does not reach the watcher is a config that silently stops taking effect, and the
// person's only way to find out is noticing that a change did nothing. Real files, because what
// is under test is which writes the OS reports, and nothing short of the OS answers that.

/// A directory of its own holding a config file, removed when the case ends.
private struct Scratch {
  let directory: URL
  var config: URL { directory.appendingPathComponent("config.toml") }

  init() throws {
    directory = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-watcher-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    try Data("scrollback = 1\n".utf8).write(to: config)
  }

  func remove() {
    try? FileManager.default.removeItem(at: directory)
  }

  /// Writes over the file's own bytes, as `printf > config.toml` and an editor's write-in-place
  /// mode do: the file changes and the directory holding it does not.
  func writeInPlace(_ text: String, to file: URL? = nil) throws {
    let handle = try FileHandle(forWritingTo: file ?? config)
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

@MainActor
private final class Reloads {
  var count = 0
  var configPaths: () -> [String] = { [] }
  var read: () -> String? = { nil }
  private(set) var contents: String?
  private weak var watcher: ConfigWatcher?

  func watch(_ config: URL) -> ConfigWatcher {
    let watcher = ConfigWatcher(path: config.path) { [weak self] in
      guard let self else { return }
      self.contents = self.read()
      self.watcher?.updateConfigPaths(self.configPaths())
      self.count += 1
    }
    self.watcher = watcher
    watcher.updateConfigPaths(configPaths())
    return watcher
  }
}

@MainActor
@Test func aConfigWrittenInPlaceIsReadAgain() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let calls = Reloads()
  let watcher = calls.watch(scratch.config)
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
  let calls = Reloads()
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())

  try scratch.replace("scrollback = 2\n")
  await until("a replacing save to be noticed") { calls.count >= 1 }
  try scratch.writeInPlace("scrollback = 3\n")

  await until("a write in place after a replacing save to be noticed") { calls.count >= 2 }
  watcher.stop()
}

@MainActor
@Test(arguments: [false, true])
func aLinkedConfigIsReadAgainOnceItsTargetComesBack(withItsDirectory: Bool) async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let dotfiles = try Scratch()
  defer { dotfiles.remove() }
  let kept = dotfiles.directory.appendingPathComponent("zeno", isDirectory: true)
  let target = kept.appendingPathComponent("config.toml")
  let files = FileManager.default
  try files.createDirectory(at: kept, withIntermediateDirectories: true)
  try files.moveItem(at: dotfiles.config, to: target)
  try files.removeItem(at: scratch.config)
  try files.createSymbolicLink(at: scratch.config, withDestinationURL: target)
  let calls = Reloads()
  calls.read = { try? String(contentsOf: scratch.config, encoding: .utf8) }
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())

  let moved = withItsDirectory ? kept : target
  let away = dotfiles.directory.appendingPathComponent("away")
  try files.moveItem(at: moved, to: away)
  await until("the target going away to be noticed") { calls.count >= 1 && calls.contents == nil }
  try files.moveItem(at: away, to: moved)
  await until("the target coming back to be read") { calls.contents == "scrollback = 1\n" }
  try scratch.writeInPlace("scrollback = 2\n", to: target)
  await until("a later save to be read") { calls.contents == "scrollback = 2\n" }
  watcher.stop()
}

@MainActor
@Test func aLinkThroughADirectoryThatIsGoneEndsAtOneThatExists() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let config = scratch.config.path
  let root = scratch.directory.path
  try FileManager.default.removeItem(atPath: config)
  try FileManager.default.createSymbolicLink(
    atPath: config, withDestinationPath: "\(root)/gone/../missing/../config.toml.real")
  // On a thread of its own, so that a search that never ends fails here instead of hanging.
  let ended = DispatchSemaphore(value: 0)
  Thread.detachNewThread {
    _ = ConfigWatcher.directoriesOfTargets(of: config)
    ended.signal()
  }
  var hasEnded = false
  await until("the search to end", within: 5) {
    hasEnded = ended.wait(timeout: .now()) == .success
    return hasEnded
  }
  try #require(hasEnded)
  let directories = ConfigWatcher.directoriesOfTargets(of: config)
  #expect(
    directories.map { URL(fileURLWithPath: $0).lastPathComponent }
      == [scratch.directory.lastPathComponent])
}

@MainActor
@Test func aThemeSavedInThemesDirectoryTriggersReload() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let themes = scratch.directory.appendingPathComponent("themes", isDirectory: true)
  let theme = themes.appendingPathComponent("evening.toml")
  let calls = Reloads()
  let watcher = calls.watch(scratch.config)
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

@MainActor
@Test func aReplacingSaveDoesNotStopWatchingAnIncludedFile() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let layers = scratch.directory.appendingPathComponent("layers", isDirectory: true)
  let included = layers.appendingPathComponent("local.toml")
  try FileManager.default.createDirectory(at: layers, withIntermediateDirectories: true)
  try Data("option_as_alt = \"left\"\n".utf8).write(to: included)
  let calls = Reloads()
  calls.configPaths = { [layers.path, included.path] }
  calls.read = {
    let read = try? String(contentsOf: included, encoding: .utf8)
    if read == "option_as_alt = \"right\"\n" {
      // Edit the new inode after it has been read and before the watch paths are delivered.
      #expect(throws: Never.self) {
        try scratch.writeInPlace("option_as_alt = \"always\"\n", to: included)
      }
    }
    return read
  }
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())
  defer { watcher.stop() }

  try Data("option_as_alt = \"right\"\n".utf8).write(to: included, options: .atomic)
  await until("an edit during the reload of a replaced include to be noticed") {
    calls.contents == "option_as_alt = \"always\"\n"
  }
}

@MainActor
@Test func creatingAMissingOptionalIncludeAddsAWatchOnItsFile() async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let parent = scratch.directory.appendingPathComponent("settings", isDirectory: true)
  let missing = parent.appendingPathComponent("local", isDirectory: true)
  let included = missing.appendingPathComponent("local.toml")
  try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
  let calls = Reloads()
  calls.read = { try? String(contentsOf: included, encoding: .utf8) }
  calls.configPaths = {
    FileManager.default.fileExists(atPath: included.path)
      ? [missing.path, included.path]
      : [parent.path]
  }
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())
  defer { watcher.stop() }

  try FileManager.default.createDirectory(at: missing, withIntermediateDirectories: true)
  try Data("option_as_alt = \"left\"\n".utf8).write(to: included)
  await until("an optional include to be discovered") {
    calls.contents == "option_as_alt = \"left\"\n" && calls.count >= 2
  }
  try scratch.writeInPlace("option_as_alt = \"right\"\n", to: included)
  await until("an in-place edit to the optional include to be noticed") {
    calls.contents == "option_as_alt = \"right\"\n"
  }
}

@MainActor
@Test(arguments: [
  "panes/lib/deeper", "tests", "plugins/mine/panes/lib/deeper", "plugins/mine/lib/deeper",
])
func aModuleInAFolderIsReadAgainWhenItIsSaved(in place: String) async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let library = scratch.directory.appendingPathComponent(place, isDirectory: true)
  try FileManager.default.createDirectory(at: library, withIntermediateDirectories: true)
  let module = library.appendingPathComponent("names.lua")
  try Data("return {}\n".utf8).write(to: module)
  let calls = Reloads()
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())

  try scratch.writeInPlace("return { 'a' }\n", to: module)
  await until("a module saved in place to be noticed") { calls.count >= 1 }
  watcher.stop()
}

@MainActor
@Test(arguments: ["panes", "plugins/mine"])
func aModuleInALinkedFolderIsReadAgainWhenItIsSaved(in place: String) async throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  let elsewhere = try Scratch()
  defer { elsewhere.remove() }
  let files = FileManager.default
  let holder = scratch.directory.appendingPathComponent(place, isDirectory: true)
  try files.createDirectory(at: holder, withIntermediateDirectories: true)
  try files.createSymbolicLink(
    at: holder.appendingPathComponent("lib"), withDestinationURL: elsewhere.directory)
  // A link back to its own folder, which must not be followed for ever.
  try files.createSymbolicLink(
    at: elsewhere.directory.appendingPathComponent("again"),
    withDestinationURL: elsewhere.directory)
  let module = elsewhere.directory.appendingPathComponent("names.lua")
  try Data("return {}\n".utf8).write(to: module)
  let calls = Reloads()
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())

  try scratch.writeInPlace("return { 'a' }\n", to: module)
  await until("a module in a linked folder to be noticed") { calls.count >= 1 }
  watcher.stop()
}

@MainActor
@Test func aFolderOfManyFilesIsWatchedOnlyUpToTheMostPaths() throws {
  let scratch = try Scratch()
  defer { scratch.remove() }
  for number in 0...ConfigWatcher.mostPathsInOnePlugin {
    try Data().write(to: scratch.directory.appendingPathComponent("\(number).lua"))
  }
  let paths = ConfigWatcher.pluginCode(in: scratch.directory)
  #expect(paths.count == ConfigWatcher.mostPathsInOnePlugin)
}

@MainActor
@Test(arguments: ["panes", "plugins/mine/panes"], ["notes.lua", "notes.toml"])
func aPaneTypeIsReadAgainWhenItIsAddedAndWhenItIsSaved(in place: String, as name: String)
  async throws
{
  let scratch = try Scratch()
  defer { scratch.remove() }
  let panes = scratch.directory.appendingPathComponent(place, isDirectory: true)
  try FileManager.default.createDirectory(at: panes, withIntermediateDirectories: true)
  let calls = Reloads()
  let watcher = calls.watch(scratch.config)
  #expect(watcher.start())

  let type = panes.appendingPathComponent(name)
  try Data("return {}\n".utf8).write(to: type)
  await until("a new type to be noticed") { calls.count >= 1 }

  try scratch.writeInPlace("return { keys = {} }\n", to: type)
  await until("a type saved in place to be noticed") { calls.count >= 2 }
  watcher.stop()
}
