import Foundation

/// Notices that the config file, the `init.lua` beside it or a plugin in the `plugins/` beside
/// it was saved, and asks for them to be read again.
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
  private var pluginsSource: DispatchSourceFileSystemObject?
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
    pluginsSource?.cancel()
    pluginsSource = nil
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

  /// Watches the files as they are now, and `plugins/`, whose saves its own directory sees. One
  /// not there yet is watched once the directory says it has arrived. A save inside a plugin's
  /// own directory changes no entry of `plugins/`, so `muster reload` pushes that.
  private func watchFiles() {
    for source in fileSources { source.cancel() }
    let directory = URL(fileURLWithPath: path).deletingLastPathComponent()
    let files = [path, directory.appendingPathComponent("init.lua").path]
    fileSources = files.compactMap { watch($0, for: [.write, .extend, .delete, .rename]) }
    pluginsSource?.cancel()
    pluginsSource = watch(
      directory.appendingPathComponent("plugins").path, for: [.write, .rename, .delete])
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
