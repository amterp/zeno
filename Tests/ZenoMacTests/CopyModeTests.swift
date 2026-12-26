import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

/// Fake terminal surface backing headless copy-mode tests (no GPU, no window).
@MainActor
private final class CopyFakeSurface: PaneSurface {
  var lines: [String]
  var grid: CopyGridInfo
  var mouseCaptured = false
  var cellPixelSize: (width: UInt32, height: UInt32)? = (16, 32)
  var textPixelSize: (width: UInt32, height: UInt32)? = (320, 128)
  var padding: Double = 2
  var cursorCell: NSRect = .zero

  var onSearch: (@MainActor (SearchReport) -> Void)?
  var onOpenLink: (@MainActor (OpenedLink) -> Void)?
  var onPointerShape: (@MainActor (PointerShape) -> Void)?
  var onHoverLink: (@MainActor (String?) -> Void)?
  var onCustomLinkHover: (@MainActor (CustomLinkMatch?) -> Void)?
  var onCustomLinkClick: (@MainActor (CustomLinkMatch) -> Void)?
  var onLinkRulesChanged: (@MainActor () -> Void)?
  var onPointerVisibility: (@MainActor (Bool) -> Void)?
  var onProcessExited: (@MainActor (Bool) -> Void)?
  var onCopyModeScrollbar: (@MainActor () -> Void)?

  var pressedKeys: [UInt16] = []
  var releasedKeys: [UInt16] = []
  var selection: CopyModeSelection?
  var clearedCount = 0
  var scrolledTo: [UInt64] = []
  var onBeforeScroll: (@MainActor (UInt64) -> Void)?

  init(lines: [String], rows: UInt16 = 4, cols: UInt16 = 20, alternate: Bool = false) {
    self.lines = lines
    let total = UInt64(lines.count)
    let vpTop = total > UInt64(rows) ? total - UInt64(rows) : 0
    self.grid = CopyGridInfo(
      cols: cols,
      rows: rows,
      totalRows: total,
      viewportTopRow: vpTop,
      rowsTrimmed: 0,
      cursorCol: 0,
      cursorRow: total > 0 ? total - 1 : 0,
      isAlternateScreen: alternate)
  }

  var selectedText: String? {
    guard let sel = selection else { return nil }
    var out: [String] = []
    for r in sel.startRow...sel.endRow {
      guard Int(r) < lines.count else { continue }
      let chars = Array(lines[Int(r)])
      let from = sel.rectangle || r == sel.startRow ? Int(sel.startCol) : 0
      let to = sel.rectangle || r == sel.endRow ? Int(sel.endCol) : max(0, chars.count - 1)
      guard from <= to, from < chars.count else {
        out.append("")
        continue
      }
      out.append(String(chars[from...min(to, chars.count - 1)]))
    }
    return out.joined(separator: "\n")
  }

  func copyGridInfo() -> CopyGridInfo? { grid }

  func readRowCells(historyRow: UInt64, maxCols: Int) -> (codepoints: [UInt32], flags: [UInt8]) {
    let screenRow = Int(historyRow - grid.rowsTrimmed)
    guard screenRow < lines.count else { return ([], []) }
    let chars = Array(lines[screenRow])
    var cps = [UInt32](repeating: 0, count: maxCols)
    var fl = [UInt8](repeating: 0, count: maxCols)
    for (i, ch) in chars.prefix(maxCols).enumerated() {
      cps[i] = ch.unicodeScalars.first?.value ?? 0
      fl[i] = 1
    }
    return (cps, fl)
  }

  @discardableResult
  func setSelection(
    startRow: UInt64, startCol: UInt16, endRow: UInt64, endCol: UInt16, rectangle: Bool
  ) -> Bool {
    selection = CopyModeSelection(
      startRow: startRow - grid.rowsTrimmed, startCol: startCol,
      endRow: endRow - grid.rowsTrimmed, endCol: endCol, rectangle: rectangle)
    return true
  }

  func clearSelection() {
    selection = nil
    clearedCount += 1
  }

  func scrollToRow(_ row: UInt64) {
    onBeforeScroll?(row)
    scrolledTo.append(row)
    grid.viewportTopRow = row
  }

  func setSize(width: UInt32, height: UInt32) {}
  func setContentScale(_ scale: Double) {}
  func setDisplayID(_ id: CGDirectDisplayID) {}
  func setFocus(_ focused: Bool) {}
  func setOcclusion(visible: Bool) {}
  @discardableResult func setFontSizeOffset(_ points: Int32) -> [String] { [] }
  @discardableResult func search(_ needle: String?) -> [String] { [] }
  func navigateSearch(next: Bool) {}
  func pressKey(_ event: NSEvent, committed: String?, composing: Bool) {
    pressedKeys.append(event.keyCode)
  }
  func releaseKey(_ event: NSEvent) { releasedKeys.append(event.keyCode) }
  func changeModifiers(_ event: NSEvent) {}
  func mouseMoved(to point: NSPoint, modifiers: NSEvent.ModifierFlags) {}
  func refreshPointer(at point: NSPoint, modifiers: NSEvent.ModifierFlags) {}
  func linkMatch(at point: NSPoint) -> SurfaceLink? { nil }
  var linkRuleRevision: UInt64 { 0 }
  @discardableResult
  func mouseButton(
    _ number: Int, pressed: Bool, modifiers: NSEvent.ModifierFlags, at point: NSPoint?
  ) -> Bool { false }
  func scroll(dx: Double, dy: Double, precise: Bool, momentum: UInt32) {}
  @discardableResult func perform(_ action: SurfaceAction) -> [String] { [] }
  func setPreedit(_ text: String?) {}
}

/// Forwards copy-mode steps to the real Rust core while recording every seam request.
private final class CopyModeTestDispatcher: Dispatcher, @unchecked Sendable {
  private let real = CoreDispatcher()
  var recorded: [Zeno_Request] = []

  func dispatch(_ request: [UInt8]) -> [UInt8] {
    guard let decoded = try? Zeno_Request(serializedBytes: request) else { return [] }
    recorded.append(decoded)
    if case .copyModeStep = decoded.payload {
      return real.dispatch(request)
    }
    var response = Zeno_Response()
    if case .keyDown = decoded.payload {
      var handled = Zeno_KeyHandled()
      handled.toPane = true
      response.keyHandled = handled
    } else {
      response.ok = Zeno_Ok()
    }
    return (try? response.serializedBytes()) ?? []
  }
}

@MainActor
private final class FakeFileDropInfo: NSObject, @preconcurrency NSDraggingInfo {
  let draggingPasteboard: NSPasteboard
  init(pasteboard: NSPasteboard) { self.draggingPasteboard = pasteboard }
  var draggingDestinationWindow: NSWindow? { nil }
  var draggingSourceOperationMask: NSDragOperation { .copy }
  var draggingLocation: NSPoint { .zero }
  var draggedImageLocation: NSPoint { .zero }
  var draggedImage: NSImage? { nil }
  var draggingSource: Any? { nil }
  var draggingSequenceNumber: Int { 0 }
  var draggingFormation: NSDraggingFormation = .default
  var animatesToDestination: Bool = false
  var numberOfValidItemsForDrop: Int = 1
  var springLoadingHighlight: NSSpringLoadingHighlight { .none }
  func slideDraggedImage(to screenPoint: NSPoint) {}
  override func namesOfPromisedFilesDropped(atDestination dropDestination: URL) -> [String]? { nil }
  func enumerateDraggingItems(
    options enumOpts: NSDraggingItemEnumerationOptions, for view: NSView?,
    classes classArray: [AnyClass], searchOptions: [NSPasteboard.ReadingOptionKey: Any],
    using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
  ) {}
  func resetSpringLoading() {}
}

@MainActor
private func makePane(
  surface: CopyFakeSurface, pane: PaneKey = PaneKey(daemon: "local", pane: "p-copy"),
  floating: Bool = false
) -> (PaneChrome, SurfaceView, CopyModeTestDispatcher, NSPasteboard) {
  let dispatcher = CopyModeTestDispatcher()
  seam(dispatcher)
  let view = SurfaceView(frame: NSRect(x: 0, y: 0, width: 320, height: 160))
  let board = NSPasteboard(name: NSPasteboard.Name("copy-mode-\(UUID().uuidString)"))
  board.clearContents()
  view.pasteboard = board
  view.attach(surface, typeable: true)
  let chrome = PaneChrome(frame: NSRect(x: 0, y: 0, width: 320, height: 160), content: view)
  chrome.key = pane
  chrome.attach(paneID: pane.pane)
  chrome.isFloating = floating
  chrome.layoutSubtreeIfNeeded()
  return (chrome, view, dispatcher, board)
}

@MainActor
private func key(
  _ characters: String, keyCode: UInt16, flags: NSEvent.ModifierFlags = [], repeated: Bool = false
) -> NSEvent {
  NSEvent.keyEvent(
    with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0,
    context: nil, characters: characters, charactersIgnoringModifiers: characters,
    isARepeat: repeated, keyCode: keyCode)!
}

@MainActor
private func keyUpEvent(_ characters: String, keyCode: UInt16) -> NSEvent {
  NSEvent.keyEvent(
    with: .keyUp, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
    context: nil, characters: characters, charactersIgnoringModifiers: characters,
    isARepeat: false, keyCode: keyCode)!
}

@Suite("keyboard copy mode", .ownsTheSeam)
struct CopyModeTests {
  @MainActor
  @Test("motions, selection, and yank stay out of the pane and copy to the pasteboard")
  func motionsSelectAndYank() {
    let surface = CopyFakeSurface(lines: ["alpha beta", "gamma delta", "epsilon zeta"])
    let (chrome, view, dispatcher, board) = makePane(
      surface: surface, pane: PaneKey(daemon: "devenv", pane: "p-ssh"), floating: true)
    surface.mouseCaptured = true
    surface.grid.rowsTrimmed = 400

    view.enterCopyMode()
    #expect(view.isCopyModeActive)
    #expect(chrome.copyModeOverlay.isShowing)
    #expect(chrome.copyModeOverlay.pillText.hasPrefix("COPY"))

    // Move up twice to "alpha beta", enter visual char mode, advance word, yank.
    view.keyDown(with: key("k", keyCode: 0x28))
    view.keyUp(with: keyUpEvent("k", keyCode: 0x28))
    view.keyDown(with: key("k", keyCode: 0x28))
    view.keyDown(with: key("v", keyCode: 0x09))
    #expect(chrome.copyModeOverlay.pillText.hasPrefix("VISUAL"))
    view.keyDown(with: key("e", keyCode: 0x0E))
    #expect(surface.selectedText == "alpha")

    view.keyDown(with: key("y", keyCode: 0x10))
    view.keyDown(with: key("y", keyCode: 0x10, repeated: true))
    view.keyUp(with: keyUpEvent("y", keyCode: 0x10))
    #expect(!view.isCopyModeActive)
    #expect(!chrome.copyModeOverlay.isShowing)
    #expect(board.string(forType: .string) == "alpha")

    // Cmd+C (`copy(_:)`) also copies the selection and exits copy mode.
    view.enterCopyMode()
    view.keyDown(with: key("v", keyCode: 0x09))
    view.keyDown(with: key("e", keyCode: 0x0E))
    view.copy(nil)
    #expect(!view.isCopyModeActive)
    #expect(board.string(forType: .string) == "epsilon")

    // No keyDown or keyUp reached the pane or surface while copy mode was active.
    #expect(surface.pressedKeys.isEmpty)
    #expect(surface.releasedKeys.isEmpty)
    let leaked = dispatcher.recorded.filter {
      if case .keyDown = $0.payload { return true }
      if case .keyUp = $0.payload { return true }
      return false
    }
    #expect(leaked.isEmpty)
  }

  @MainActor
  @Test(
    "ctrl+v enters block selection even when an image is on the clipboard, and Esc always leaves")
  func blockSelectBeatsImagePasteAndEscLeaves() {
    let surface = CopyFakeSurface(lines: ["abcde", "fghij"], rows: 2, cols: 10, alternate: true)
    let (chrome, view, dispatcher, board) = makePane(surface: surface)
    // Put a 1x1 PNG on the pasteboard so ctrl+v would otherwise trigger image paste.
    let img = NSImage(size: NSSize(width: 1, height: 1))
    board.writeObjects([img])

    view.enterCopyMode()
    view.keyDown(with: key("k", keyCode: 0x28))
    view.keyDown(with: key("v", keyCode: 0x09, flags: .control))
    #expect(view.isCopyModeActive)
    #expect(chrome.copyModeOverlay.pillText.hasPrefix("BLOCK"))
    #expect(surface.selection?.rectangle == true)

    let imageReqs = dispatcher.recorded.filter {
      if case .readImagePasteTarget = $0.payload { return true }
      return false
    }
    #expect(imageReqs.isEmpty)

    // Esc always leaves even with an active selection, and its keyUp is swallowed too.
    view.keyDown(with: key("\u{1B}", keyCode: 0x35))
    view.keyUp(with: keyUpEvent("\u{1B}", keyCode: 0x35))
    #expect(!view.isCopyModeActive)
    #expect(surface.selection == nil)
    #expect(!chrome.copyModeOverlay.isShowing)
    #expect(surface.releasedKeys.isEmpty)
  }

  @MainActor
  @Test("plain typing outside copy mode sends no copy-mode steps")
  func plainTypingCostsNoCopyModeSteps() {
    let surface = CopyFakeSurface(lines: ["hello"])
    let (_, view, dispatcher, _) = makePane(surface: surface)

    view.keyDown(with: key("a", keyCode: 0x00))
    let copySteps = dispatcher.recorded.filter {
      if case .copyModeStep = $0.payload { return true }
      return false
    }
    #expect(copySteps.isEmpty)
    #expect(surface.pressedKeys == [0x00])
  }

  @MainActor
  @Test("paste, non-key insertText, and file drops leave copy mode first and then deliver")
  func nonKeyTextInputsLeaveCopyModeAndDeliver() {
    let surface = CopyFakeSurface(lines: ["line0", "line1"])
    let (_, view, dispatcher, board) = makePane(surface: surface)

    // 1. Paste leaves copy mode and sends Paste.
    view.enterCopyMode()
    board.setString("pasted-text", forType: .string)
    view.paste(nil)
    #expect(!view.isCopyModeActive)
    #expect(
      dispatcher.recorded.contains {
        if case .paste(let p) = $0.payload { return p.text == "pasted-text" }
        return false
      })

    // 2. Non-key insertText (dictation / character picker) leaves copy mode and sends text.
    view.enterCopyMode()
    view.insertText("dictated", replacementRange: NSRange(location: NSNotFound, length: 0))
    #expect(!view.isCopyModeActive)
    #expect(
      dispatcher.recorded.contains {
        if case .sendText(let t) = $0.payload { return t.text == "dictated" }
        return false
      })

    // 3. Non-key setMarkedText (dictation / IME preedit) leaves copy mode first.
    view.enterCopyMode()
    view.setMarkedText(
      "pre", selectedRange: NSRange(location: 3, length: 0),
      replacementRange: NSRange(location: NSNotFound, length: 0))
    #expect(!view.isCopyModeActive)
    view.unmarkText()

    // 4. Dropped file leaves copy mode and invokes onFilesDropped.
    var dropped: [[String]] = []
    view.onFilesDropped = { dropped.append($0) }
    view.enterCopyMode()
    let dragBoard = NSPasteboard(name: NSPasteboard.Name("drag-\(UUID().uuidString)"))
    dragBoard.clearContents()
    dragBoard.writeObjects([URL(fileURLWithPath: "/tmp/sample.txt") as NSURL])
    let accepted = view.performDragOperation(FakeFileDropInfo(pasteboard: dragBoard))
    #expect(accepted)
    #expect(!view.isCopyModeActive)
    #expect(dropped == [["/tmp/sample.txt"]])
  }

  @MainActor
  @Test("slash opens FindBar and closing FindBar returns to copy mode synced to viewport")
  func slashOpensFindAndSyncsOnClose() {
    let surface = CopyFakeSurface(lines: ["r0", "r1", "r2", "r3", "r4", "r5"], rows: 3, cols: 10)
    let (chrome, view, _, _) = makePane(surface: surface)
    let bar = FindBar()
    bar.onClose = { pane in pane.terminal?.syncCopyMode(clampToViewport: true) }
    view.onCopyModeOpenFind = { bar.open(over: chrome) }

    view.enterCopyMode()
    view.keyDown(with: key("/", keyCode: 0x2C))
    #expect(bar.isShown)
    #expect(view.isCopyModeActive)

    // Simulate FindBar scrolling the viewport to row 0, then closing.
    surface.grid.viewportTopRow = 0
    bar.close()
    #expect(!bar.isShown)
    #expect(view.isCopyModeActive)
    #expect(chrome.copyModeOverlay.pillText == "COPY  3/6")
  }

  @MainActor
  @Test("tearing down a surface drops copy mode in the shell and in the core")
  func tearDownClearsCoreState() {
    let pane = PaneKey(daemon: "local", pane: "p-teardown-swift")
    let surface = CopyFakeSurface(lines: ["row0", "row1"])
    let (chrome, view, dispatcher, _) = makePane(surface: surface, pane: pane)

    view.enterCopyMode()
    #expect(view.isCopyModeActive)
    view.tearDown()
    #expect(!view.isCopyModeActive)
    #expect(!chrome.copyModeOverlay.isShowing)

    // Core must report inactive on sync (no stale entry left behind).
    let res = Core.copyModeStep(pane: pane, grid: surface.grid, kind: .syncClampToViewport(false))
    if case .effect(let eff) = res {
      #expect(!eff.active)
    } else {
      Issue.record("expected inactive effect after tearDown")
    }
    let exitSent = dispatcher.recorded.contains {
      if case .copyModeStep(let step) = $0.payload, case .exit = step.kind { return true }
      return false
    }
    #expect(exitSent)
  }

  @MainActor
  @Test("copy_mode action is registered in MenuActions under Pane and dispatches core.copy_mode")
  func copyModeMenuActionExists() async {
    let entry = MenuActions.byName["copy_mode"]
    #expect(entry?.title == "Copy Mode")
    #expect(entry?.group == .pane)

    let core = seam(RecordingDispatcher())
    let pane = PaneKey(daemon: "local", pane: "p1")
    await withCheckedContinuation { done in
      Core.speaking(for: "window-2") {
        Core.copyMode(pane: pane) { _ in done.resume() }
      }
    }
    let sent = core.sent(since: 0) {
      if case .runAction = $0.payload { true } else { false }
    }
    #expect(sent.map(\.window) == ["window-2"])
    #expect(sent.map(\.runAction.action) == ["core.copy_mode"])
  }

  @MainActor
  @Test(
    "leaving copy mode on the alternate screen returns the primary view to bottom once it comes back"
  )
  func leavingOnAlternateScreenRestoresPrimaryFollowOnReturn() {
    let surface = CopyFakeSurface(
      lines: ["r0", "r1", "r2", "r3", "r4", "r5"], rows: 3, cols: 20, alternate: false)
    let (_, view, _, _) = makePane(
      surface: surface, pane: PaneKey(daemon: "local", pane: "p-alt-hold"))

    view.enterCopyMode()
    // New output arrives; copy mode holds the primary view at row 3.
    surface.grid.totalRows = 10
    surface.grid.viewportTopRow = 7
    surface.onCopyModeScrollbar?()
    #expect(surface.scrolledTo == [3])
    #expect(surface.grid.viewportTopRow == 3)

    // Program switches to alternate screen; user leaves copy mode with `q`.
    let primary = surface.grid
    surface.grid = CopyGridInfo(
      cols: 20, rows: 3, totalRows: 3, viewportTopRow: 0, rowsTrimmed: 0,
      cursorCol: 0, cursorRow: 0, isAlternateScreen: true)
    surface.onCopyModeScrollbar?()
    view.keyDown(with: key("q", keyCode: 0x0C))
    #expect(!view.isCopyModeActive)
    // Primary screen cannot be scrolled yet, so the deferred listener stays armed.
    #expect(surface.scrolledTo == [3])
    #expect(surface.onCopyModeScrollbar != nil)

    // Another scrollbar tick while still on the alternate screen does nothing.
    surface.onCopyModeScrollbar?()
    #expect(surface.scrolledTo == [3])

    // Re-entering and leaving copy mode on the alternate screen must keep the owed return.
    view.enterCopyMode()
    #expect(view.isCopyModeActive)
    view.keyDown(with: key("q", keyCode: 0x0C))
    #expect(!view.isCopyModeActive)
    #expect(surface.onCopyModeScrollbar != nil)

    // Program exits the alternate screen; primary view jumps back to live bottom and unsubscribes.
    surface.grid = primary
    surface.onCopyModeScrollbar?()
    #expect(surface.scrolledTo == [3, UInt64(UInt32.max)])
    #expect(surface.onCopyModeScrollbar == nil)
  }

  @MainActor
  @Test(
    "an owed primary return survives re-entering copy mode and exiting alt screen while inside it")
  func owedPrimaryReturnSurvivesAltExitDuringSecondCopyMode() {
    let surface = CopyFakeSurface(
      lines: ["r0", "r1", "r2", "r3", "r4", "r5"], rows: 3, cols: 20, alternate: false)
    let (_, view, _, _) = makePane(
      surface: surface, pane: PaneKey(daemon: "local", pane: "p-alt-reenter"))

    view.enterCopyMode()
    surface.grid.totalRows = 10
    surface.grid.viewportTopRow = 7
    surface.onCopyModeScrollbar?()
    #expect(surface.scrolledTo == [3])

    let primary = surface.grid
    surface.grid = CopyGridInfo(
      cols: 20, rows: 3, totalRows: 3, viewportTopRow: 0, rowsTrimmed: 0,
      cursorCol: 0, cursorRow: 0, isAlternateScreen: true)
    surface.onCopyModeScrollbar?()
    view.keyDown(with: key("q", keyCode: 0x0C))
    #expect(!view.isCopyModeActive)

    // Re-enter copy mode on the alternate screen, then the program exits back to primary before
    // the user leaves copy mode.
    view.enterCopyMode()
    surface.grid = primary
    surface.onCopyModeScrollbar?()
    view.keyDown(with: key("q", keyCode: 0x0C))
    #expect(!view.isCopyModeActive)
    #expect(surface.scrolledTo == [3, UInt64(UInt32.max)])
  }

  @MainActor
  @Test("a page trimmed between reading the grid and scrolling is corrected once")
  func scrollCorrectsWhenRowsTrimBeforeScrollApplies() {
    let lines = (0..<20).map { "row \($0)" }
    let surface = CopyFakeSurface(lines: lines, rows: 4, cols: 20)
    surface.grid.rowsTrimmed = 100
    let (_, view, _, _) = makePane(
      surface: surface, pane: PaneKey(daemon: "local", pane: "p-trim-race"))

    view.enterCopyMode()
    // Output arrives at bottom; core decides to hold screen row 16 (history row 116).
    // Simulate scrollback dropping 5 oldest lines right before scrollToRow runs.
    var trimmedOnce = false
    surface.onBeforeScroll = { [weak surface] _ in
      guard let surface, !trimmedOnce else { return }
      trimmedOnce = true
      surface.grid.rowsTrimmed += 5
    }
    surface.grid.totalRows = 24
    surface.grid.viewportTopRow = 20
    surface.onCopyModeScrollbar?()

    // First scroll used pre-trim row 16; second read saw rowsTrimmed jumped by 5 and corrected to 11.
    #expect(surface.scrolledTo == [16, 11])
    #expect(surface.grid.viewportTopRow == 11)
  }
}
