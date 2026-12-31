import AppKit
import WebKit

/// A drag inside a headless Zeno, from the view it began in to the one it is dropped on.
///
/// AppKit runs a real one through the window server, with the person's own pointer.
@MainActor
final class HeadlessDrag: NSObject, @preconcurrency NSDraggingInfo {
  private(set) static var current: HeadlessDrag?

  private let session: HeadlessDraggingSession
  private weak var source: NSDraggingSource?
  /// The protocol alone, whose methods a view may leave out: `NSView` declares `draggingEnded`
  /// and does not have it.
  private weak var target: (any NSDraggingDestination)?
  private var operation: NSDragOperation = []
  private var promises: [NSFilePromiseProvider] = []

  static func begin(_ items: [NSDraggingItem], source: NSDraggingSource) -> NSDraggingSession {
    let pasteboard = NSPasteboard(name: .drag)
    pasteboard.clearContents()
    pasteboard.writeObjects(items.compactMap { $0.item as? NSPasteboardWriting })
    let session = HeadlessDraggingSession(pasteboard, items: items)
    let drag = HeadlessDrag(session, from: source)
    drag.promises = items.compactMap { $0.item as? NSFilePromiseProvider }
    current = drag
    source.draggingSession?(session, willBeginAt: HeadlessScreen.shared.pointer)
    return session
  }

  private init(_ session: HeadlessDraggingSession, from source: NSDraggingSource) {
    self.session = session
    self.source = source
  }

  func pointerMoved(released: Bool) {
    let pointer = HeadlessScreen.shared.pointer
    source?.draggingSession?(session, movedTo: pointer)
    let under = destination(at: pointer)
    if under !== target {
      target?.draggingExited?(self)
      target = under
      operation = target?.draggingEntered?(self) ?? []
    } else if let updated = target?.draggingUpdated?(self) {
      operation = updated
    }
    if released { drop() }
  }

  private func drop() {
    Self.current = nil
    var dropped: NSDragOperation = []
    if let target {
      if operation.isEmpty {
        target.draggingExited?(self)
      } else if target.prepareForDragOperation?(self) ?? true,
        target.performDragOperation?(self) ?? false
      {
        dropped = operation
        target.concludeDragOperation?(self)
      }
      target.draggingEnded?(self)
    } else if let folder = Self.finder, !promises.isEmpty {
      dropped = .copy
      for promise in promises { Self.keep(promise, in: folder) }
    }
    source?.draggingSession?(
      session, endedAt: HeadlessScreen.shared.pointer, operation: dropped)
  }

  /// The folder that stands in for a Finder window: files promised by a drag that ends outside
  /// every window are put there.
  private static var finder: URL? {
    let folder = zenoHome()?.appendingPathComponent("dropped-outside", isDirectory: true)
    guard let folder,
      (try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true))
        != nil
    else { return nil }
    return folder
  }

  /// Has a promise kept as AppKit does after a drop: its name is asked for, then the file, on the
  /// delegate's queue and under a coordinated write.
  private static func keep(_ promise: NSFilePromiseProvider, in folder: URL) {
    guard let delegate = promise.delegate else { return }
    let name = delegate.filePromiseProvider(promise, fileNameForType: promise.fileType)
    let file = folder.appendingPathComponent(name)
    nonisolated(unsafe) let writing = (promise: promise, delegate: delegate)
    (delegate.operationQueue?(for: promise) ?? .main).addOperation {
      var refused: NSError?
      NSFileCoordinator().coordinate(writingItemAt: file, options: [], error: &refused) { file in
        writing.delegate.filePromiseProvider(writing.promise, writePromiseTo: file) { error in
          Core.info(
            "headless.promise_kept",
            ["file": file.path, "error": error.map { $0.localizedDescription } ?? ""])
        }
      }
    }
  }

  /// The innermost view under a point that takes what is dragged.
  private func destination(at point: NSPoint) -> NSView? {
    let window = HeadlessScreen.shared.windows.last {
      $0.frame.contains(point) && !$0.ignoresMouseEvents
    }
    guard let window else { return nil }
    let carried = Set(draggingPasteboard.types ?? [])
    var view = HeadlessPointer.view(at: window.convertPoint(fromScreen: point), in: window)
    // WebKit answers for a web view itself, and takes a drag of any type.
    while let candidate = view, !(candidate is WKWebView),
      carried.isDisjoint(with: candidate.registeredDraggedTypes)
    {
      view = candidate.superview
    }
    return view
  }

  // MARK: What the view dropped on asks

  /// What AppKit's own `draggingUpdated` asks for, to answer as `draggingEntered` did.
  @objc(_lastDragDestinationOperation) private var lastOperation: NSDragOperation { operation }

  var draggingDestinationWindow: NSWindow? { (target as? NSView)?.window }
  var draggingSourceOperationMask: NSDragOperation {
    source?.draggingSession(session, sourceOperationMaskFor: .withinApplication) ?? []
  }
  var draggingLocation: NSPoint {
    let pointer = HeadlessScreen.shared.pointer
    return draggingDestinationWindow?.convertPoint(fromScreen: pointer) ?? pointer
  }
  var draggedImageLocation: NSPoint { draggingLocation }
  var draggedImage: NSImage? { nil }
  var draggingPasteboard: NSPasteboard { session.draggingPasteboard }
  var draggingSource: Any? { source }
  var draggingSequenceNumber: Int { session.draggingSequenceNumber }
  var draggingFormation: NSDraggingFormation = .default
  var animatesToDestination = false
  var numberOfValidItemsForDrop = 1
  var springLoadingHighlight: NSSpringLoadingHighlight { .none }
  func slideDraggedImage(to screenPoint: NSPoint) {}
  func resetSpringLoading() {}
  func enumerateDraggingItems(
    options: NSDraggingItemEnumerationOptions, for view: NSView?, classes: [AnyClass],
    searchOptions: [NSPasteboard.ReadingOptionKey: Any],
    using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
  ) {}
}

/// What a view that begins a drag is handed.
final class HeadlessDraggingSession: NSDraggingSession {
  @MainActor private static var begun = 0

  private let pasteboard: NSPasteboard
  private let number: Int
  private var formation: NSDraggingFormation = .default
  private var slidesBack = true
  private var leader = 0

  private let items: [NSDraggingItem]

  @MainActor init(_ pasteboard: NSPasteboard, items: [NSDraggingItem]) {
    self.pasteboard = pasteboard
    self.items = items
    Self.begun += 1
    number = Self.begun
    super.init()
  }

  override var draggingPasteboard: NSPasteboard { pasteboard }
  override var draggingSequenceNumber: Int { number }
  override var draggingLocation: NSPoint {
    MainActor.assumeIsolated { HeadlessScreen.shared.pointer }
  }
  override var draggingFormation: NSDraggingFormation {
    get { formation }
    set { formation = newValue }
  }
  override var animatesToStartingPositionsOnCancelOrFail: Bool {
    get { slidesBack }
    set { slidesBack = newValue }
  }
  override var draggingLeaderIndex: Int {
    get { leader }
    set { leader = newValue }
  }

  override func enumerateDraggingItems(
    options: NSDraggingItemEnumerationOptions, for view: NSView?, classes: [AnyClass],
    searchOptions: [NSPasteboard.ReadingOptionKey: Any],
    using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
  ) {
    var stop = ObjCBool(false)
    for (index, item) in items.enumerated() where !stop.boolValue { block(item, index, &stop) }
  }
}
