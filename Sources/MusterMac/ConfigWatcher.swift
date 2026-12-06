import Foundation

/// Notices that the config file, the `init.lua` or another `.lua` file beside it, a plugin in the
/// `plugins/` beside it, a theme in `themes/`, or an installed package changed, and asks for them
/// to be read again.
///
/// A trigger rather than a second path: what it does is dispatch the same `reload_config` action
/// the menu item and a chord dispatch, so there is one place a reload happens and one place to
/// look when it goes wrong ("one action path", `docs/architecture.md`).
///
/// **It watches the directory and the file.** Most editors save by writing a temporary file and
/// renaming it over the original, which replaces the inode - so a watch on the file alone fires
/// once, for the deletion, and then watches something nothing will ever write to again. The
/// directory sees that save. It does not see a write into the file itself, which is what
/// `printf > config.toml` and an editor's write-in-place mode do, so the file is watched as well,
/// and watched again after every change in case the change replaced it.
///
/// The debounce is not about frequency, it is about torn reads: a save is often a write followed
/// by a rename, and reading between the two gets half a file. A tenth of a second is below
/// noticing and comfortably past both.
@MainActor
public final class ConfigWatcher {
  private var directorySource: DispatchSourceFileSystemObject?
  /// Every other file and directory watched, made again after each change.
  private var fileSources: [DispatchSourceFileSystemObject] = []
  private var pending: DispatchWorkItem?
  private let onChange: @MainActor () -> Void

  /// The file whose directory is watched. Held rather than re-derived so that a reload and a
  /// watch cannot disagree about which file they are about.
  private let path: String

  public init(path: String, onChange: @escaping @MainActor () -> Void) {
    self.path = path
    self.onChange = onChange
  }

  /// Starts watching, and says whether it could.
  ///
  /// False is not an error worth stopping for - the reload action still works, and this is the
  /// convenience on top of it - but it is worth a line, because somebody whose saves stopped
  /// taking effect has no other way to find out.
  @discardableResult
  public func start() -> Bool {
    stop()
    let directory = URL(fileURLWithPath: path).deletingLastPathComponent().path
    directorySource = watch(directory, for: [.write, .rename, .delete])
    guard directorySource != nil else { return false }
    watchFiles()
    return true
  }

  public func stop() {
    pending?.cancel()
    pending = nil
    directorySource?.cancel()
    directorySource = nil
    for source in fileSources { source.cancel() }
    fileSources = []
  }

  /// Isolated, because both handles are main-actor state and cancelling a dispatch source from
  /// another thread is the kind of teardown crash that only shows up on quit - the same reason
  /// `Renderer`'s is.
  isolated deinit {
    stop()
  }

  /// Watches `path` for `events`, or nil when it cannot be opened.
  private func watch(_ path: String, for events: DispatchSource.FileSystemEvent)
    -> DispatchSourceFileSystemObject?
  {
    let descriptor = open(path, O_EVTONLY)
    guard descriptor >= 0 else { return nil }
    let source = DispatchSource.makeFileSystemObjectSource(
      fileDescriptor: descriptor, eventMask: events, queue: .main)
    source.setEventHandler { [weak self] in self?.settle() }
    // Closing is the cancel handler's, so that a descriptor is never closed while the source
    // still holds it - which is a crash rather than a leak.
    source.setCancelHandler { close(descriptor) }
    source.resume()
    return source
  }

  /// Watches the files as they are now: the config file, `init.lua` and the other `.lua` files
  /// beside it, `plugins/` and each plugin in it, `themes/` and its `.toml` files, and `packages/`.
  /// Each directory sees an editor's save by rename, and each file sees writes in place. A file or
  /// directory not there yet is watched once its parent directory says it has arrived. A file
  /// deeper in a plugin, written in place, is pushed by `muster reload`.
  private func watchFiles() {
    for source in fileSources { source.cancel() }
    let directory = URL(fileURLWithPath: path).deletingLastPathComponent()
    let plugins = directory.appendingPathComponent("plugins")
    var files = [path, directory.appendingPathComponent("init.lua").path]
    let beside = (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []
    for name in beside where name.hasSuffix(".lua") && !name.hasPrefix(".") && name != "init.lua" {
      files.append(directory.appendingPathComponent(name).path)
    }
    var directories = [plugins.path]
    var themeDirs = [directory.appendingPathComponent("themes")]
    // `muster package fetch` publishes a package by replacing its link here and leaves the config
    // file alone, so without this its plugins would wait for the next save.
    if let home = musterHome() {
      directories.append(home.appendingPathComponent("packages").path)
      let homeThemes = home.appendingPathComponent("themes")
      if homeThemes.standardizedFileURL.path != themeDirs[0].standardizedFileURL.path {
        // Watch the home directory too so creating ~/.muster/themes/ after start() is noticed
        // even when MUSTER_CONFIG points outside ~/.muster.
        directories.append(home.path)
        themeDirs.append(homeThemes)
      }
    }
    for themes in themeDirs {
      directories.append(themes.path)
      let themeNames = (try? FileManager.default.contentsOfDirectory(atPath: themes.path)) ?? []
      for name in themeNames where !name.hasPrefix(".") && name.lowercased().hasSuffix(".toml") {
        files.append(themes.appendingPathComponent(name).path)
      }
    }
    let names = (try? FileManager.default.contentsOfDirectory(atPath: plugins.path)) ?? []
    for name in names where !name.hasPrefix(".") {
      let plugin = plugins.appendingPathComponent(name)
      directories.append(plugin.path)
      files.append(plugin.appendingPathComponent("init.lua").path)
      files.append(plugin.appendingPathComponent("plugin.toml").path)
    }
    fileSources =
      files.compactMap { watch($0, for: [.write, .extend, .delete, .rename]) }
      + directories.compactMap { watch($0, for: [.write, .rename, .delete]) }
  }

  /// Waits for the writing to stop before asking anybody to read.
  private func settle() {
    pending?.cancel()
    let work = DispatchWorkItem { [weak self] in
      MainActor.assumeIsolated {
        self?.watchFiles()
        self?.onChange()
      }
    }
    pending = work
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: work)
  }
}
