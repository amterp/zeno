import Foundation

/// Dispatches the same reload action as the menu when a file or directory that affects the
/// config changes.
///
/// A directory sees a file replaced by a rename. A watch on the file sees writes to its existing
/// inode. Opening both after a read picks up files an editor replaced and any new includes.
@MainActor
public final class ConfigWatcher {
  private var sources: [DispatchSourceFileSystemObject] = []
  private var configPaths: [String] = []
  private var started = false
  private var pending: DispatchWorkItem?
  private let onChange: @MainActor () -> Void
  private let path: String

  public init(path: String, onChange: @escaping @MainActor () -> Void) {
    self.path = path
    self.onChange = onChange
  }

  @discardableResult
  public func start() -> Bool {
    stop()
    started = true
    watchFiles()
    return !sources.isEmpty
  }

  public func updateConfigPaths(_ paths: [String]) {
    configPaths = paths
    if started {
      watchFiles()
    }
  }

  public func stop() {
    started = false
    pending?.cancel()
    pending = nil
    for source in sources { source.cancel() }
    sources = []
  }

  isolated deinit {
    stop()
  }

  private func watch(_ path: String) -> DispatchSourceFileSystemObject? {
    let descriptor = open(path, O_EVTONLY)
    guard descriptor >= 0 else { return nil }
    let source = DispatchSource.makeFileSystemObjectSource(
      fileDescriptor: descriptor, eventMask: [.write, .extend, .rename, .delete, .attrib],
      queue: .main)
    source.setEventHandler { [weak self] in self?.settle() }
    // The cancel handler closes the descriptor after the source has stopped using it.
    source.setCancelHandler { close(descriptor) }
    source.resume()
    return source
  }

  private func watchFiles() {
    var paths = Set(configPaths)
    let directory = URL(fileURLWithPath: path).deletingLastPathComponent()
    let plugins = directory.appendingPathComponent("plugins")
    paths.formUnion([path, directory.path, plugins.path])
    let beside = (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []
    for name in beside where name.hasSuffix(".lua") && !name.hasPrefix(".") {
      paths.insert(directory.appendingPathComponent(name).path)
    }

    var themeDirs = [directory.appendingPathComponent("themes")]
    // Publishing an installed package replaces its link and leaves the config file alone.
    if let home = musterHome() {
      paths.insert(home.appendingPathComponent("packages").path)
      let homeThemes = home.appendingPathComponent("themes")
      if homeThemes.standardizedFileURL.path != themeDirs[0].standardizedFileURL.path {
        paths.insert(home.path)
        themeDirs.append(homeThemes)
      }
    }
    for themes in themeDirs {
      paths.insert(themes.path)
      let themeNames = (try? FileManager.default.contentsOfDirectory(atPath: themes.path)) ?? []
      for name in themeNames where !name.hasPrefix(".") && name.lowercased().hasSuffix(".toml") {
        paths.insert(themes.appendingPathComponent(name).path)
      }
    }
    let names = (try? FileManager.default.contentsOfDirectory(atPath: plugins.path)) ?? []
    for name in names where !name.hasPrefix(".") {
      let plugin = plugins.appendingPathComponent(name)
      paths.insert(plugin.path)
      paths.insert(plugin.appendingPathComponent("init.lua").path)
      paths.insert(plugin.appendingPathComponent("plugin.toml").path)
    }

    let previous = sources
    sources = paths.compactMap(watch)
    for source in previous { source.cancel() }
  }

  private func settle() {
    pending?.cancel()
    let work = DispatchWorkItem { [weak self] in
      MainActor.assumeIsolated {
        guard let self, self.started else { return }
        self.pending = nil
        self.onChange()
      }
    }
    pending = work
    // A save can write and then rename. Wait until both operations have reached the filesystem.
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: work)
  }
}
