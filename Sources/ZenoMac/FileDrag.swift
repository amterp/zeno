import AppKit
import UniformTypeIdentifiers

/// A file or folder on one of the machines a window shows.
struct PaneFile: Codable, Equatable, Sendable {
  /// The SSH machine it is on, or empty when it is on this Mac.
  var machine: String
  var path: String
  var isFolder: Bool
  /// This Mac's end of the SSH link it was found over.
  var link: String

  var name: String { (path as NSString).lastPathComponent }

  var type: UTType {
    isFolder ? .folder : UTType(filenameExtension: (name as NSString).pathExtension) ?? .data
  }
}

extension PaneFile {
  init(_ file: Zeno_PaneFile) {
    self.init(machine: file.machine, path: file.path, isFolder: file.folder, link: file.link)
  }

  var message: Zeno_PaneFile {
    var file = Zeno_PaneFile()
    file.machine = machine
    file.path = path
    file.folder = isFolder
    file.link = link
    return file
  }
}

/// Files dragged out of a pane by the links that name them.
///
/// Each file is one pasteboard item that can be read two ways: as Zeno's own type, which another
/// pane takes, and as what any other app takes, which is a file URL for a file on this Mac and a
/// promise to copy it for one on an SSH machine. Nothing is copied until it is dropped.
@MainActor
enum FileDrag {
  nonisolated static let type = NSPasteboard.PasteboardType("dev.zeno.file")
  static let notDropped = "These files could not be dropped"

  static func writer(for file: PaneFile) -> any NSPasteboardWriting {
    let own = (try? JSONEncoder().encode(file)) ?? Data()
    guard file.machine.isEmpty else {
      let promise = PaneFilePromise(
        fileType: file.type.identifier, delegate: FilePromises.shared)
      promise.own = own
      promise.userInfo = file
      return promise
    }
    let item = NSPasteboardItem()
    item.setData(own, forType: type)
    item.setString(
      URL(fileURLWithPath: file.path, isDirectory: file.isFolder).absoluteString,
      forType: .fileURL)
    return item
  }

  static func files(on pasteboard: NSPasteboard) -> [PaneFile] {
    (pasteboard.pasteboardItems ?? []).compactMap { item in
      item.data(forType: type).flatMap { try? JSONDecoder().decode(PaneFile.self, from: $0) }
    }
  }

  /// A file's icon, name and machine, drawn at the pointer. The name is the path's own, since a
  /// program can show one name and link to another file.
  static func picture(of file: PaneFile) -> NSImage {
    let icon = NSWorkspace.shared.icon(for: file.type)
    let font = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)
    let label = NSMutableAttributedString(
      string: file.name, attributes: [.font: font, .foregroundColor: NSColor.labelColor])
    if !file.machine.isEmpty {
      label.append(
        NSAttributedString(
          string: "  \(file.machine)",
          attributes: [.font: font, .foregroundColor: NSColor.secondaryLabelColor]))
    }
    let text = label.size()
    let size = NSSize(width: 28 + ceil(text.width) + 8, height: 24)
    return NSImage(size: size, flipped: false) { bounds in
      NSColor.windowBackgroundColor.withAlphaComponent(0.9).setFill()
      NSBezierPath(roundedRect: bounds, xRadius: 6, yRadius: 6).fill()
      icon.draw(in: NSRect(x: 4, y: 2, width: 20, height: 20))
      label.draw(at: NSPoint(x: 28, y: (bounds.height - text.height) / 2))
      return true
    }
  }

  /// The `file://` links on the selected cells, each once, in reading order, or none when
  /// `pressed` is not known to be selected.
  static func links(
    with pressed: Int, in selection: Selection, row: (Int) -> [UInt32],
    link: (_ row: Int, _ column: Int) -> String?
  ) -> [String] {
    guard let isSelected = selection.membership(), isSelected(pressed) else { return [] }
    let columns = selection.columns
    var found: [String] = []
    for line in (selection.cells.lowerBound / columns)...(selection.cells.upperBound / columns) {
      for (column, codepoint) in row(line).enumerated()
      where codepoint > 0x20 && isSelected(line * columns + column) {
        if let link = link(line, column), !found.contains(link) { found.append(link) }
      }
    }
    return found
  }

  /// What a surface says of its selection, which leaves out whether it is a block.
  struct Selection {
    /// Every cell on screen from the first selected to the last, which for a block takes in cells
    /// beside it.
    let cells: ClosedRange<Int>
    let columns: Int
    let rowsOnScreen: Int
    /// All that is selected, off screen too.
    let text: String
    /// What a selection of these cells would hold, as a block or not.
    let textOf: (_ cells: ClosedRange<Int>, _ asBlock: Bool) -> String?

    /// Tells the selected cells from the rest, or nil when the text fits neither kind of
    /// selection. A block partly off screen is one such, since its sides are then not known.
    func membership() -> ((Int) -> Bool)? {
      guard columns > 0 else { return nil }
      let selected = Array(text.utf8)
      if let linear = textOf(cells, false).map({ Array($0.utf8) }) {
        let isWhole =
          switch (cells.lowerBound == 0, cells.upperBound == rowsOnScreen * columns - 1) {
          case (false, false): selected == linear
          case (true, false): selected.suffix(linear.count).elementsEqual(linear)
          case (false, true): selected.starts(with: linear)
          case (true, true): selected.contains(linear)
          }
        if isWhole { return cells.contains }
      }
      let (left, right) = (cells.lowerBound % columns, cells.upperBound % columns)
      guard left <= right, textOf(cells, true).map({ Array($0.utf8) }) == selected else {
        return nil
      }
      return { cells.contains($0) && (left...right).contains($0 % columns) }
    }
  }
}

/// A promise that also carries Zeno's own type, so that a pane can tell which file is dropped on
/// it without having the promise kept.
final class PaneFilePromise: NSFilePromiseProvider {
  var own = Data()

  override func writableTypes(for pasteboard: NSPasteboard) -> [NSPasteboard.PasteboardType] {
    [FileDrag.type] + super.writableTypes(for: pasteboard)
  }

  override func writingOptions(
    forType type: NSPasteboard.PasteboardType, pasteboard: NSPasteboard
  ) -> NSPasteboard.WritingOptions {
    type == FileDrag.type ? [] : super.writingOptions(forType: type, pasteboard: pasteboard)
  }

  override func pasteboardPropertyList(forType type: NSPasteboard.PasteboardType) -> Any? {
    type == FileDrag.type ? own : super.pasteboardPropertyList(forType: type)
  }
}

/// Keeps the promises. AppKit calls it once another app has said where a dropped file goes.
final class FilePromises: NSObject, NSFilePromiseProviderDelegate {
  @MainActor static let shared = FilePromises()

  /// Takes this app's promises off the drag pasteboard. AppKit has a quitting app keep every
  /// promise still there, and one whose drop is over can hold up the quit for good.
  @MainActor static func withdraw() {
    let pasteboard = NSPasteboard(name: .drag)
    if pasteboard.types?.contains(FileDrag.type) == true { pasteboard.clearContents() }
  }

  private let queue: OperationQueue = {
    let queue = OperationQueue()
    queue.name = "dev.zeno.file-promises"
    queue.qualityOfService = .userInitiated
    return queue
  }()

  func filePromiseProvider(
    _ provider: NSFilePromiseProvider, fileNameForType fileType: String
  ) -> String {
    (provider.userInfo as? PaneFile)?.name ?? "file"
  }

  func operationQueue(for provider: NSFilePromiseProvider) -> OperationQueue { queue }

  func filePromiseProvider(
    _ provider: NSFilePromiseProvider, writePromiseTo url: URL,
    completionHandler: @escaping (Error?) -> Void
  ) {
    guard let file = provider.userInfo as? PaneFile else {
      completionHandler(CocoaError(.fileNoSuchFile))
      return
    }
    let done = Completion(call: completionHandler)
    Task { @MainActor in
      FileFetches.begin(file, to: url) { error in
        if let error, (error as? CocoaError)?.code != .userCancelled {
          PaneActionFailure(error.localizedDescription).show(
            title: "\(file.name) was not copied", in: NSApp.mainWindow ?? NSApp.windows.first,
            loggedAs: "file_drag.not_copied")
        }
        done.call(error)
      }
    }
  }

  /// AppKit's completion handler, which may be called from any thread and does not say so.
  private struct Completion: @unchecked Sendable {
    let call: (Error?) -> Void
  }
}

/// Files being copied to where another app asked for them.
///
/// Every call that touches the destination's volume is made off the main thread, since that volume
/// can be a slow or disconnected server.
@MainActor
enum FileFetches {
  private struct Fetch {
    let isFolder: Bool
    let destination: URL
    let done: (Error?) -> Void
    /// Where it is copied to first. Nil until that directory is made.
    var staging: URL?
  }
  private static var running: [UInt64: Fetch] = [:]
  private static var last: UInt64 = 0

  static var count: Int { running.count }

  /// Copies `file` to a directory of its own and then moves it to `destination`, so that a
  /// half-copied file never has the name. A name that is taken gets a number.
  static func begin(_ file: PaneFile, to destination: URL, done: @escaping (Error?) -> Void) {
    last += 1
    let id = last
    running[id] = Fetch(isFolder: file.isFolder, destination: destination, done: done)
    Task {
      let made = await offTheMainThread {
        Result {
          try FileManager.default.url(
            for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: destination,
            create: true)
        }
      }
      switch made {
      case .success(let staging):
        running[id]?.staging = staging
        if let failure = Core.fetchPaneFile(file, id: id, into: staging) {
          finish(id, .failure(FetchFailure(errorDescription: failure.reason)))
        }
      case .failure(let error): finish(id, .failure(error))
      }
    }
  }

  static func apply(_ fetched: Zeno_PaneFileFetched) {
    if fetched.canceled {
      finish(fetched.fetchID, .failure(CocoaError(.userCancelled)))
    } else if !fetched.error.isEmpty {
      finish(fetched.fetchID, .failure(FetchFailure(errorDescription: fetched.error)))
    } else {
      finish(fetched.fetchID, .success(fetched.path))
    }
  }

  private static func finish(_ id: UInt64, _ copied: Result<String, any Error>) {
    guard let fetch = running[id] else { return }
    let (isFolder, destination, staging) = (fetch.isFolder, fetch.destination, fetch.staging)
    Task {
      let placed = await offTheMainThread {
        let placed = Result {
          try place(
            URL(fileURLWithPath: copied.get(), isDirectory: isFolder), isFolder: isFolder,
            at: destination)
        }
        if let staging { try? FileManager.default.removeItem(at: staging) }
        return placed
      }
      running[id] = nil
      switch placed {
      case .success: fetch.done(nil)
      case .failure(let error): fetch.done(error)
      }
    }
  }

  private nonisolated static func place(_ copy: URL, isFolder: Bool, at named: URL) throws {
    let suffix = isFolder || named.pathExtension.isEmpty ? "" : ".\(named.pathExtension)"
    let stem = named.lastPathComponent.dropLast(suffix.count)
    var number = 1
    while true {
      let name = number == 1 ? named.lastPathComponent : "\(stem) \(number)\(suffix)"
      do {
        return try FileManager.default.moveItem(
          at: copy, to: named.deletingLastPathComponent().appendingPathComponent(name))
      } catch CocoaError.fileWriteFileExists where number < 1000 {
        number += 1
      }
    }
  }

  private nonisolated static func offTheMainThread<T: Sendable>(
    _ work: @escaping @Sendable () -> T
  ) async -> T {
    await withCheckedContinuation { waiting in
      DispatchQueue.global(qos: .userInitiated).async { waiting.resume(returning: work()) }
    }
  }

  private struct FetchFailure: LocalizedError {
    let errorDescription: String?
  }
}

/// Which files the links in a pane name and its rows stand for, asked of the core.
@MainActor
enum FileLinks {
  /// The files in the links' order, or why there are none. Empty for a row that stands for none.
  typealias Answer = @MainActor (Result<[PaneFile], PaneActionFailure>) -> Void
  private static var waiting: [UInt64: Answer] = [:]
  private static var last: UInt64 = 0

  static func find(_ urls: [String], in pane: PaneKey, answer: @escaping Answer) {
    ask(answer) { Core.resolvePaneFiles(urls, in: pane, id: $0) }
  }

  static func find(row: Int, of pane: PaneKey, answer: @escaping Answer) {
    ask(answer) { Core.resolveRowFile(row, in: pane, id: $0) }
  }

  private static func ask(_ answer: @escaping Answer, _ send: (UInt64) -> PaneActionFailure?) {
    last += 1
    waiting[last] = answer
    if let failure = send(last) { waiting.removeValue(forKey: last)?(.failure(failure)) }
  }

  static func apply(_ resolved: Zeno_PaneFilesResolved) {
    waiting.removeValue(forKey: resolved.requestID)?(
      resolved.error.isEmpty
        ? .success(resolved.files.map(PaneFile.init))
        : .failure(PaneActionFailure(resolved.error)))
  }
}

extension NSView {
  /// The files dragged here out of a pane. Only from this app: another one could write the same
  /// type and name any file.
  func paneFiles(_ info: NSDraggingInfo) -> [PaneFile] {
    cameFromThisApp(info) ? FileDrag.files(on: info.draggingPasteboard) : []
  }
}

extension FileDrag {
  /// Tells the person that the files they dropped went nowhere, if they did not.
  static func tell(_ failure: PaneActionFailure?, over window: NSWindow?) {
    guard let failure else { return }
    Beep.play()
    failure.show(title: notDropped, in: window, loggedAs: "file_drop.refused")
  }
}

extension SurfaceView {
  /// Lets files be dragged out of this view, which shows `pane`, and dropped on it.
  func takeFiles(for pane: PaneKey, alertsOver window: @escaping @MainActor () -> NSWindow?) {
    findFiles = { FileLinks.find($0, in: pane, answer: $1) }
    findRowFile = { FileLinks.find(row: $0, of: pane, answer: $1) }
    onFilesDropped = { FileDrag.tell(Core.dropFiles($0, on: pane, at: $1), over: window()) }
    onPaneFilesDropped = { FileDrag.tell(Core.dropFiles($0, on: pane, at: $1), over: window()) }
  }
}
