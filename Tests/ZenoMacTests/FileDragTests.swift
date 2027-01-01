import AppKit
import Testing
import UniformTypeIdentifiers
import ZenoRenderer

@testable import ZenoMac

// Files dragged out of a pane by the `file://` links a program printed.
//
// Which machine a link means and the copying are the core's. What is left here is telling a drag
// from a click, which links go with it, and what is put on the pasteboard for a pane and for the
// Finder.

private let far = PaneFile(
  machine: "devenv", path: "/srv/logs/run 1.txt", isFolder: false, link: "/tmp/link.sock")
private let near = PaneFile(machine: "", path: "/tmp/notes", isFolder: true, link: "")

@MainActor private func board(_ files: [PaneFile]) -> NSPasteboard {
  let board = NSPasteboard(name: NSPasteboard.Name("file-drag-\(UUID().uuidString)"))
  board.clearContents()
  board.writeObjects(files.map(FileDrag.writer))
  return board
}

@Suite("dragging a file's link", .ownsTheSeam)
@MainActor
struct FileDragTests {
  private let surface = RecordingSurface()
  private let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
  private let asked = Asked()

  private final class Asked {
    var urls: [[String]] = []
    var answer: FileLinks.Answer?
    var drags: [[NSDraggingItem]] = []
    var rows: [Int] = []
    var late: (@MainActor () -> Void)?
  }

  /// A pane of ten-point cells: `a.txt b.txt` on its first row, each word a link, and `c.txt` on
  /// its second.
  init() {
    seam(RecordingDispatcher { _ in nil })
    surface.rows = ["a.txtb.txt", "c.txt     "]
    surface.gridInfo = CopyGridInfo(
      cols: 10, rows: 2, totalRows: 2, viewportTopRow: 0, rowsTrimmed: 0, cursorCol: 0,
      cursorRow: 0, isAlternateScreen: false)
    surface.cellPixelSize = (20, 20)
    surface.linkAtPoint = { point in
      let name: String? =
        switch (Int(point.y / 10), Int(point.x / 10)) {
        case (0, 0..<5): "a.txt"
        case (0, 5..<10): "b.txt"
        case (1, 0..<5): "c.txt"
        default: nil
        }
      return name.map { OpenedLink(kind: .hyperlink, url: "file://box/\($0)") }
    }
    view.attach(surface, typeable: true)
    view.findFiles = { [asked] urls, answer in
      asked.urls.append(urls)
      asked.answer = answer
    }
    view.beginDrag = { [asked] _, items, _ in asked.drags.append(items) }
    view.findRowFile = { [asked] row, answer in
      asked.rows.append(row)
      asked.answer = answer
    }
    view.afterRowWait = { [asked] in asked.late = $0 }
  }

  private func plain(_ type: NSEvent.EventType, _ x: CGFloat, _ y: CGFloat) -> NSEvent {
    mouse(type, x, y, [])
  }

  private func mouse(
    _ type: NSEvent.EventType, _ x: CGFloat, _ y: CGFloat,
    _ modifiers: NSEvent.ModifierFlags = .command
  ) -> NSEvent {
    NSEvent.mouseEvent(
      with: type, location: NSPoint(x: x, y: 100 - y), modifierFlags: modifiers, timestamp: 0,
      windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
  }

  @Test("a press that never moves is the click it was, given to the surface on release")
  func aClickIsStillAClick() {
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5))
    #expect(surface.buttons.isEmpty)
    view.mouseDragged(with: mouse(.leftMouseDragged, 7, 5))
    asked.answer?(.success([far]))
    view.mouseUp(with: mouse(.leftMouseUp, 7, 5))
    #expect(surface.buttons.map(\.pressed) == [true, false])
    #expect(asked.drags.isEmpty)
  }

  @Test("a press that moves drags the file once it is found, and the surface hears nothing")
  func aDragWaitsForItsFile() {
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5))
    #expect(asked.urls == [["file://box/a.txt"]])
    view.mouseDragged(with: mouse(.leftMouseDragged, 30, 5))
    #expect(asked.drags.isEmpty)
    asked.answer?(.success([far]))
    #expect(asked.drags.map(\.count) == [1])
    #expect(surface.buttons.isEmpty)
  }

  @Test("letting go before the file is found neither drags nor clicks")
  func aDragLetGoEarlyDoesNothing() {
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5))
    view.mouseDragged(with: mouse(.leftMouseDragged, 30, 5))
    view.mouseUp(with: mouse(.leftMouseUp, 30, 5))
    asked.answer?(.success([far]))
    #expect(asked.drags.isEmpty)
    #expect(surface.buttons.isEmpty)
  }

  @Test("without ⌘, or off a file's link, a press is the surface's at once")
  func otherPressesAreUntouched() {
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5, []))
    view.mouseUp(with: mouse(.leftMouseUp, 5, 5, []))
    view.mouseDown(with: mouse(.leftMouseDown, 80, 15))
    #expect(surface.buttons.map(\.pressed) == [true, false, true])
    #expect(asked.urls.isEmpty)
  }

  @Test("every selected link goes when the pressed one is selected, and it alone when not")
  func aSelectionGoesTogether() {
    surface.selectedText = "b.txt\nc.txt"
    surface.selectedCells = 5...14
    view.mouseDown(with: mouse(.leftMouseDown, 55, 5))
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5))
    #expect(asked.urls == [["file://box/b.txt", "file://box/c.txt"], ["file://box/a.txt"]])
  }

  /// The links that go with a press on `cell` of `rows`, ten cells wide with a link on each five,
  /// when `cells` are those from the first selected to the last.
  private func dragged(
    _ cell: Int, _ cells: ClosedRange<Int>, _ selected: String,
    of rows: [String] = ["a.txta.txt", "c.txtd.txt"]
  ) -> [String] {
    FileDrag.links(
      with: cell,
      in: FileDrag.Selection(
        cells: cells, columns: 10, rowsOnScreen: rows.count, text: selected,
        textOf: { selectionText(of: rows, columns: 10, cells: $0, asBlock: $1) }),
      row: { rows[$0].unicodeScalars.map(\.value) }, link: { "\($0)-\($1 / 5)" })
  }

  @Test("a block selection leaves out the links beside it, whatever they are called")
  func aBlockSelectionLeavesOutItsNeighbors() {
    #expect(dragged(10, 0...14, "a.txt\nc.txt") == ["0-0", "1-0"])
    #expect(dragged(5, 0...14, "a.txt\nc.txt") == [], "a link beside the block")
    #expect(dragged(5, 5...19, "a.txt\nd.txt") == ["0-1", "1-1"])
    let blank = ["a.txta.txt", "c.txtd.txt", "          "]
    #expect(dragged(0, 0...24, "a.txt\nc.txt", of: blank) == ["0-0", "1-0"], "a blank last row")
    let symbol = ["a.txt→    ", "c.txt     "]
    #expect(dragged(10, 0...14, "a.txt\nc.txt", of: symbol) == ["0-0", "1-0"])
    #expect(dragged(5, 0...14, "a.txt\nc.txt", of: symbol) == [])
  }

  @Test("a selection partly off screen drags what is on screen, unless it is a block")
  func aSelectionScrolledPartlyOff() {
    #expect(dragged(0, 0...14, "z.txt\na.txta.txt\nc.txt") == ["0-0", "0-1", "1-0"])
    #expect(dragged(5, 5...19, "a.txt\nc.txtd.txt\nz.txt") == ["0-1", "1-0", "1-1"])
    #expect(dragged(5, 0...19, "z.txt\na.txt\nd.txt") == [])
    let apart = ["a.txtb.txt", "     c.txt"]
    #expect(dragged(5, 0...19, "a.txt\nb.txt\nc.txt", of: apart) == [])
  }

  @Test("a refused drag keeps its press, so the surface hears no release it was not pressed for")
  func aRefusedDragIsOverAtItsRelease() {
    var reported = 0
    view.onPointer = { _ in reported += 1 }
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5))
    asked.answer?(.failure(PaneActionFailure("there is no file /a.txt on devenv")))
    view.mouseDragged(with: mouse(.leftMouseDragged, 30, 5))
    view.mouseDragged(with: mouse(.leftMouseDragged, 40, 5))
    view.mouseUp(with: mouse(.leftMouseUp, 40, 5))
    #expect(surface.buttons.isEmpty && reported == 0)
    #expect(asked.drags.isEmpty)

    view.mouseDown(with: mouse(.leftMouseDown, 80, 15))
    view.mouseUp(with: mouse(.leftMouseUp, 80, 15))
    #expect(surface.buttons.map(\.pressed) == [true, false])
  }

  @Test("a press on a row is the surface's at once, and a drag takes the row's file")
  func aRowIsDraggedByItsFile() {
    view.holdsRows = true
    view.mouseDown(with: plain(.leftMouseDown, 5, 15))
    #expect(surface.buttons.map(\.pressed) == [true])
    #expect(asked.rows == [1])
    view.mouseDragged(with: plain(.leftMouseDragged, 30, 15))
    #expect(asked.drags.isEmpty)
    asked.answer?(.success([near]))
    #expect(asked.drags.map(\.count) == [1])
    #expect(surface.buttons.map(\.pressed) == [true, false], "the drag takes the release")
    asked.late?()
    #expect(!surface.positions.contains(NSPoint(x: 30, y: 15)), "no text was selected")
  }

  @Test("a row with no file, and one whose file is late, selects text from the press on")
  func aRowWithNoFileSelectsText() {
    view.holdsRows = true
    for late in [false, true] {
      surface.positions = []
      view.mouseDown(with: plain(.leftMouseDown, 5, 5))
      view.mouseDragged(with: plain(.leftMouseDragged, 30, 5))
      view.mouseDragged(with: plain(.leftMouseDragged, 40, 5))
      #expect(!surface.positions.contains(NSPoint(x: 40, y: 5)))
      if late { asked.late?() } else { asked.answer?(.success([])) }
      #expect(surface.positions.last == NSPoint(x: 40, y: 5))
      asked.answer?(.success([near]))
      view.mouseDragged(with: plain(.leftMouseDragged, 50, 5))
      #expect(surface.positions.last == NSPoint(x: 50, y: 5))
      view.mouseUp(with: plain(.leftMouseUp, 50, 5))
    }
    #expect(asked.drags.isEmpty)
    #expect(surface.buttons.map(\.pressed) == [true, false, true, false])
  }

  @Test("a row let go before its file is found, or whose file cannot be dragged, selects nothing")
  func aRowPressThatComesToNothingSelectsNothing() {
    view.holdsRows = true
    let refused = Result<[PaneFile], PaneActionFailure>.failure(
      PaneActionFailure("devenv is not attached"))
    for found in [nil, refused] {
      view.mouseDown(with: plain(.leftMouseDown, 5, 5))
      view.mouseDragged(with: plain(.leftMouseDragged, 30, 5))
      if let found { asked.answer?(found) }
      view.mouseDragged(with: plain(.leftMouseDragged, 40, 5))
      view.mouseUp(with: plain(.leftMouseUp, 40, 5))
      if found == nil { asked.answer?(.success([near])) }
    }
    #expect(asked.drags.isEmpty)
    #expect(surface.positions.allSatisfy { $0 == NSPoint(x: 5, y: 5) })
    #expect(surface.buttons.map(\.pressed) == [true, false, true, false])
  }

  @Test("a press with a key held, a second click, and a pane that holds no rows ask for no file")
  func otherPressesOnRowsSelectText() {
    view.mouseDown(with: plain(.leftMouseDown, 5, 5))
    view.holdsRows = true
    view.mouseDown(with: mouse(.leftMouseDown, 5, 15, .shift))
    view.mouseDragged(with: mouse(.leftMouseDragged, 30, 15, .shift))
    #expect(surface.positions.last == NSPoint(x: 30, y: 15))
    #expect(asked.rows.isEmpty)
  }

  @Test("rows take files for their type, with the cell, and not back onto the row they left")
  func rowsTakeFilesForTheirType() {
    var dropped: [SurfaceView.Cell?] = []
    view.onPaneFilesDropped = { dropped.append($1) }
    view.holdsRows = true
    let carried = board([near])
    let onItsRow = FakeDrop(pasteboard: carried, from: view, at: NSPoint(x: 5, y: 85))
    let below = FakeDrop(pasteboard: carried, from: view, at: NSPoint(x: 5, y: 75))
    #expect(view.draggingEntered(onItsRow) == [])
    #expect(!view.performDragOperation(onItsRow))

    view.takesDrops = true
    #expect(view.draggingEntered(onItsRow) == .copy)
    #expect(view.performDragOperation(onItsRow))
    #expect(dropped == [SurfaceView.Cell(row: 1, column: 0)])

    view.mouseDown(with: plain(.leftMouseDown, 5, 15))
    asked.answer?(.success([near]))
    view.mouseDragged(with: plain(.leftMouseDragged, 30, 15))
    #expect(asked.drags.count == 1)
    #expect(view.draggingEntered(onItsRow) == [])
    #expect(view.draggingEntered(below) == .copy)
  }

  @Test("a link in a pane that holds rows is not dropped back onto itself")
  func aLinkAmongRowsIsNotDroppedOnItself() {
    view.onPaneFilesDropped = { _, _ in }
    view.holdsRows = true
    view.takesDrops = true
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5, .command))
    asked.answer?(.success([near]))
    view.mouseDragged(with: mouse(.leftMouseDragged, 30, 5, .command))
    #expect(asked.drags.count == 1)
    let carried = board([near])
    let onItself = FakeDrop(pasteboard: carried, from: view, at: NSPoint(x: 5, y: 95))
    let onAnother = FakeDrop(pasteboard: carried, from: view, at: NSPoint(x: 75, y: 95))
    #expect(view.draggingEntered(onItself) == [])
    #expect(view.draggingEntered(onAnother) == .copy)
  }

  @Test("a press whose release never came takes no part in the next one")
  func aPressWithNoReleaseIsForgotten() {
    view.holdsRows = true
    view.mouseDown(with: plain(.leftMouseDown, 5, 15))
    view.mouseDown(with: mouse(.leftMouseDown, 5, 5, .command))
    view.mouseUp(with: mouse(.leftMouseUp, 5, 5, .command))
    #expect(surface.positions.last == NSPoint(x: 5, y: 5))
  }

  @Test("a pane takes files dragged from this app, and not back onto the link they came from")
  func aPaneTakesFilesFromThisApp() {
    var dropped: [[PaneFile]] = []
    view.onPaneFilesDropped = { files, _ in dropped.append(files) }
    let carried = board([far, near])
    let other = NSView()

    #expect(view.performDragOperation(FakeDrop(pasteboard: carried, from: other)))
    #expect(dropped == [[far, near]])
    #expect(!view.performDragOperation(FakeDrop(pasteboard: board([far]))), "another app's")

    view.mouseDown(with: mouse(.leftMouseDown, 5, 5))
    let onItsLink = FakeDrop(pasteboard: carried, from: view, at: NSPoint(x: 15, y: 95))
    let elsewhere = FakeDrop(pasteboard: carried, from: view, at: NSPoint(x: 15, y: 50))
    #expect(view.draggingEntered(onItsLink) == [])
    #expect(view.draggingEntered(elsewhere) == .copy)
  }
}

@Test @MainActor func aFileOnThisMacIsDraggedAsItselfAndOneElsewhereAsAPromise() throws {
  let carried = board([far, near])
  #expect(FileDrag.files(on: carried) == [far, near])
  let items = try #require(carried.pasteboardItems)
  #expect(items[0].string(forType: .fileURL) == nil)
  #expect(items[1].string(forType: .fileURL) == "file:///tmp/notes/")

  let promise = try #require(FileDrag.writer(for: far) as? NSFilePromiseProvider)
  #expect(promise.fileType == UTType.plainText.identifier)
  #expect(
    FilePromises.shared.filePromiseProvider(promise, fileNameForType: promise.fileType)
      == "run 1.txt")
}

@Test(.ownsTheSeam) @MainActor
func aPromisedFileArrivesUnderItsNameAndNeverReplacesOne() async throws {
  let folder = FileManager.default.temporaryDirectory
    .appendingPathComponent("file-drag-\(UUID().uuidString)", isDirectory: true)
  try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
  defer { try? FileManager.default.removeItem(at: folder) }
  let recorder = RecordingDispatcher { _ in nil }
  seam(recorder)
  let destination = folder.appendingPathComponent("run 1.txt")

  func asked() -> [Zeno_FetchPaneFile] {
    recorder.requests.compactMap { request in
      if case .fetchPaneFile(let fetch) = request.payload { return fetch }
      return nil
    }
  }
  func fetch(_ says: (Zeno_FetchPaneFile) -> Zeno_PaneFileFetched) async throws -> (any Error)? {
    let (before, running) = (asked().count, FileFetches.count)
    var ended: (any Error)??
    FileFetches.begin(far, to: destination) { ended = .some($0) }
    #expect(FileFetches.count == running + 1, "a quit asks about it from the start")
    await until("the file to be asked for") { asked().count > before }
    let fetching = try #require(asked().last)
    FileFetches.apply(says(fetching))
    await until("the file to be placed") { ended != nil }
    #expect(FileFetches.count == running)
    #expect(!FileManager.default.fileExists(atPath: fetching.directory))
    return try #require(ended)
  }
  func copied(_ text: String) -> (Zeno_FetchPaneFile) -> Zeno_PaneFileFetched {
    { asked in
      var fetched = Zeno_PaneFileFetched()
      fetched.fetchID = asked.fetchID
      fetched.path = asked.directory + "/run 1.txt"
      try? text.write(toFile: fetched.path, atomically: false, encoding: .utf8)
      return fetched
    }
  }

  #expect(try await fetch(copied("first")) == nil)
  #expect(try await fetch(copied("second")) == nil)
  #expect(try String(contentsOf: destination, encoding: .utf8) == "first")
  let numbered = folder.appendingPathComponent("run 1 2.txt")
  #expect(try String(contentsOf: numbered, encoding: .utf8) == "second")

  let canceled = try await fetch { asked in
    var fetched = Zeno_PaneFileFetched()
    fetched.fetchID = asked.fetchID
    fetched.canceled = true
    return fetched
  }
  #expect((canceled as? CocoaError)?.code == .userCancelled)
}
