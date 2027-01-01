import Foundation

/// Dispatches the same reload action as the menu when a file or directory that affects the
/// config changes.
///
/// A directory sees a file replaced by a rename. A watch on the file sees writes to its existing
/// inode. Opening both after a read picks up files an editor replaced and any new includes. A
/// config file that is a link, as dotfile managers make it, has the directory of its target
/// watched too.
@MainActor
public final class ConfigWatcher {
  private var sources: [String: DispatchSourceFileSystemObject] = [:]
  private var configPaths: Set<String> = []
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
    let newPaths = Set(paths)
    let gainedPaths = !newPaths.isSubset(of: configPaths)
    configPaths = newPaths
    if started {
      watchFiles()
      if gainedPaths {
        // A newly watched file can change between the core's read and opening its watch.
        settle()
      }
    }
  }

  public func stop() {
    started = false
    pending?.cancel()
    pending = nil
    for source in sources.values { source.cancel() }
    sources = [:]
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
    var paths = configPaths
    for config in configPaths.union([path]) {
      paths.formUnion(Self.directoriesOfTargets(of: config))
    }
    let directory = URL(fileURLWithPath: path).deletingLastPathComponent()
    let plugins = directory.appendingPathComponent("plugins")
    paths.formUnion([path, directory.path, plugins.path])
    paths.formUnion(Self.files(in: directory, endingIn: [".lua"]))
    paths.formUnion(Self.paneTypes(of: directory))

    var themeDirs = [directory.appendingPathComponent("themes")]
    // Publishing an installed package replaces its link and leaves the config file alone.
    if let home = zenoHome() {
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
      paths.formUnion(Self.paneTypes(of: plugin))
    }

    var previous = sources
    sources = [:]
    for path in paths {
      if let source = previous[path], watchesCurrentFile(source, at: path) {
        sources[path] = previous.removeValue(forKey: path)
      } else {
        sources[path] = watch(path)
      }
    }
    for source in previous.values { source.cancel() }
  }

  /// The `panes/` of a plugin with the types in it, and its folders with the modules in them.
  private static func paneTypes(of plugin: URL) -> Set<String> {
    let panes = plugin.appendingPathComponent("panes")
    var paths = files(in: panes, endingIn: [".lua", ".toml"]).union([panes.path])
    let folders = FileManager.default.enumerator(
      at: panes, includingPropertiesForKeys: [.isDirectoryKey], options: .skipsHiddenFiles)
    while let found = folders?.nextObject() as? URL {
      let isFolder = (try? found.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true
      if isFolder || found.pathExtension == "lua" { paths.insert(found.path) }
    }
    return paths
  }

  private static func files(in directory: URL, endingIn endings: [String]) -> Set<String> {
    let names = (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []
    return Set(
      names.filter { name in !name.hasPrefix(".") && endings.contains { name.hasSuffix($0) } }
        .map { directory.appendingPathComponent($0).path })
  }

  /// The directory of each file a link leads to, where a target that went away comes back. When
  /// that directory went too, the nearest one above it that is still there.
  nonisolated static func directoriesOfTargets(of path: String) -> Set<String> {
    let files = FileManager.default
    var directories: Set<String> = []
    var file = URL(fileURLWithPath: path)
    // A link can lead to another link, and two can lead to each other.
    for _ in 0..<8 {
      guard let target = try? files.destinationOfSymbolicLink(atPath: file.path) else { break }
      file =
        URL(fileURLWithPath: target, relativeTo: file.deletingLastPathComponent())
        .absoluteURL
      var directory = file.deletingLastPathComponent()
      if !files.fileExists(atPath: directory.path) {
        // Taking the last component off a path that ends in `..` makes it longer.
        directory = directory.standardizedFileURL
        for _ in directory.pathComponents where !files.fileExists(atPath: directory.path) {
          directory.deleteLastPathComponent()
        }
      }
      directories.insert(directory.path)
    }
    return directories
  }

  private func watchesCurrentFile(_ source: DispatchSourceFileSystemObject, at path: String) -> Bool
  {
    // Keep queued write events on descriptors that still watch the right inode.
    var opened = stat()
    var current = stat()
    return fstat(source.handle, &opened) == 0 && stat(path, &current) == 0
      && opened.st_dev == current.st_dev && opened.st_ino == current.st_ino
  }

  private func settle() {
    pending?.cancel()
    let work = DispatchWorkItem { [weak self] in
      MainActor.assumeIsolated {
        guard let self, self.started else { return }
        self.pending = nil
        self.watchFiles()
        self.onChange()
      }
    }
    pending = work
    // A save can write and then rename. Wait until both operations have reached the filesystem.
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: work)
  }
}
