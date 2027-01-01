import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

// The seam and the input events, recorded rather than crossed.
//
// One home for both, because three suites want them and three copies of a decoder is three
// places to fix when the seam changes shape. What a suite still owns is its own fixtures - the
// view it builds and the gesture it drives.

/// Records what a view asked of the thing rendering it, and answers with a fixed selection.
///
/// What a selection of `cells` holds in a grid of `rows`, a cell to each code point.
func selectionText(of rows: [String], columns: Int, cells: ClosedRange<Int>, asBlock: Bool)
  -> String
{
  let (left, right) = (cells.lowerBound % columns, cells.upperBound % columns)
  var lines = ((cells.lowerBound / columns)...(cells.upperBound / columns)).map { line in
    var held = String.UnicodeScalarView()
    for (column, scalar) in rows[line].unicodeScalars.enumerated()
    where cells.contains(line * columns + column) && (!asBlock || left <= column && column <= right)
    {
      held.append(scalar)
    }
    while held.last == " " { held.removeLast() }
    return String(held)
  }
  while lines.last == "" { lines.removeLast() }
  return lines.joined(separator: "\n")
}

/// Here rather than in one suite because a real `Surface` wants a GPU, a window and a
/// libghostty runtime, so every suite about what the shell decides needs one of these - and
/// two copies would drift the moment `PaneSurface` grows a method.
@MainActor
final class RecordingSurface: PaneSurface {
  var positions: [NSPoint] = []
  /// Every button pressed or released, by AppKit's number for it.
  var buttons: [(number: Int, pressed: Bool)] = []
  var selectedText: String?
  var selectedCells: ClosedRange<Int>?
  var onProcessExited: (@MainActor (Bool) -> Void)?
  /// Every offset asked for, in order, so a test can tell "sized once" from "sized twice".
  var fontSizeOffsets: [Int32] = []
  /// In backing pixels, as libghostty answers. Nil is a surface nothing has sized yet.
  var cellPixelSize: (width: UInt32, height: UInt32)?
  var textPixelSize: (width: UInt32, height: UInt32)?
  var padding: Double = 0
  /// Every needle it was asked to search for, `nil` for an end, so a test can tell one from
  /// none.
  var searches: [String?] = []
  /// Every step through a search, `true` for next.
  var navigations: [Bool] = []
  var onSearch: (@MainActor (SearchReport) -> Void)?
  var onOpenLink: (@MainActor (OpenedLink) -> Void)?
  var onPointerShape: (@MainActor (PointerShape) -> Void)?
  var onHoverLink: (@MainActor (String?) -> Void)?
  var onCustomLinkHover: (@MainActor (CustomLinkMatch?) -> Void)?
  var onCustomLinkClick: (@MainActor (CustomLinkMatch) -> Void)?
  var onLinkRulesChanged: (@MainActor () -> Void)?
  var onPointerVisibility: (@MainActor (Bool) -> Void)?
  /// What this surface will not do, for the tests about a renderer that refuses.
  var refuses: [String] = []
  /// Every wheel it was handed, as the deltas and flags the surface was given.
  var scrolls: [(dx: Double, dy: Double, precise: Bool, momentum: UInt32)] = []
  /// Every key it was handed, by keycode, with what came with it.
  var presses: [(keyCode: UInt16, committed: String?, composing: Bool)] = []
  var releases: [UInt16] = []
  /// The modifiers held after each change it was told about.
  var modifierChanges: [NSEvent.ModifierFlags] = []
  /// Every composition it was asked to draw, `nil` for a clear.
  var preedits: [String?] = []
  var cursorCell: NSRect = .zero
  /// The grid as copy mode and a link card's checks read it. Nil is a surface with no grid.
  var gridInfo: CopyGridInfo?
  func copyGridInfo() -> CopyGridInfo? { gridInfo }
  /// The text of each row on screen, a cell to each code point.
  var rows: [String] = []
  func readRowCells(historyRow: UInt64, maxCols: Int) -> (codepoints: [UInt32], flags: [UInt8]) {
    let cells = rows[Int(historyRow)].unicodeScalars.prefix(maxCols).map(\.value)
    return (cells, cells.map { _ in 0 })
  }

  func text(ofCells cells: ClosedRange<Int>, asBlock: Bool) -> String? {
    selectionText(of: rows, columns: Int(gridInfo?.cols ?? 0), cells: cells, asBlock: asBlock)
  }

  init(selection: String? = nil) { selectedText = selection }

  /// Every size it was given, in backing pixels, in order.
  var sizes: [(width: UInt32, height: UInt32)] = []
  func setSize(width: UInt32, height: UInt32) { sizes.append((width, height)) }
  /// Every content scale it was told, in order.
  var contentScales: [Double] = []
  func setContentScale(_ scale: Double) { contentScales.append(scale) }
  var displayIDs: [CGDirectDisplayID] = []
  func setDisplayID(_ id: CGDirectDisplayID) { displayIDs.append(id) }
  /// Every focus it was given, in order.
  var focuses: [Bool] = []
  func setFocus(_ focused: Bool) { focuses.append(focused) }
  /// Every visibility it was told, in order.
  var occlusions: [Bool] = []
  func setOcclusion(visible: Bool) { occlusions.append(visible) }
  func setFontSizeOffset(_ points: Int32) -> [String] {
    fontSizeOffsets.append(points)
    return []
  }
  func search(_ needle: String?) -> [String] {
    searches.append(needle)
    return refuses
  }
  func navigateSearch(next: Bool) { navigations.append(next) }
  func mouseMoved(to point: NSPoint, modifiers: NSEvent.ModifierFlags) { positions.append(point) }
  /// Every time it was asked to look again for the link under a still pointer.
  var pointerRefreshes: [PointerRefresh] = []
  struct PointerRefresh: Equatable {
    let point: NSPoint
    let modifiers: NSEvent.ModifierFlags
  }
  func refreshPointer(at point: NSPoint, modifiers: NSEvent.ModifierFlags) {
    pointerRefreshes.append(PointerRefresh(point: point, modifiers: modifiers))
  }
  /// Whether a button is the program's, as it is once the program has asked for the mouse.
  var consumesButtons = false
  var mouseCaptured = false
  var linkRuleRevision: UInt64 = 0
  var linkAtPoint: (NSPoint) -> OpenedLink? = { _ in nil }
  var customLinkAtPoint: (NSPoint) -> CustomLinkMatch? = { _ in nil }
  func linkMatch(at point: NSPoint) -> SurfaceLink? {
    customLinkAtPoint(point).map(SurfaceLink.custom) ?? linkAtPoint(point).map(SurfaceLink.url)
  }
  func mouseButton(
    _ number: Int, pressed: Bool, modifiers: NSEvent.ModifierFlags, at point: NSPoint?
  ) -> Bool {
    if let point { mouseMoved(to: point, modifiers: modifiers) }
    buttons.append((number, pressed))
    return consumesButtons
  }
  func scroll(dx: Double, dy: Double, precise: Bool, momentum: UInt32) {
    scrolls.append((dx, dy, precise, momentum))
  }
  func pressKey(_ event: NSEvent, committed: String?, composing: Bool) {
    presses.append((event.keyCode, committed, composing))
  }
  func releaseKey(_ event: NSEvent) { releases.append(event.keyCode) }
  func changeModifiers(_ event: NSEvent) { modifierChanges.append(event.modifierFlags) }
  func setPreedit(_ text: String?) { preedits.append(text) }
  /// Every surface-local action it was asked to carry out.
  var performed: [SurfaceAction] = []
  func perform(_ action: SurfaceAction) -> [String] {
    performed.append(action)
    return refuses
  }
}

/// Answers every request with `ok`, or with what the test says instead, and keeps what it was
/// asked.
///
/// Locked, because not every request arrives on the thread that asked for it: a divider
/// position leaves on a background queue, so a test reading this while one is in flight would
/// otherwise be racing an array it is appending to.
final class RecordingDispatcher: Dispatcher, @unchecked Sendable {
  private let lock = NSLock()
  private var recorded: [Zeno_Request] = []

  /// The answer to a request, when `ok` is not the one the test is about. Nil answers `ok`.
  private let answer: @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload?

  init(
    answering answer: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = {
      _ in nil
    }
  ) {
    self.answer = answer
  }

  /// What was asked, less the count of keyboard moves an action reads at its press to send with
  /// itself, which is part of how it is sent rather than something it asks for.
  var requests: [Zeno_Request] {
    lock.withLock { recorded }.filter { !$0.isKeyboardMovesRead }
  }

  func dispatch(_ request: [UInt8]) -> [UInt8] {
    var response = Zeno_Response()
    response.ok = Zeno_Ok()
    if let decoded = try? Zeno_Request(serializedBytes: request) {
      lock.withLock { recorded.append(decoded) }
      if let payload = answer(decoded) { response.payload = payload }
    }
    return (try? response.serializedBytes()) ?? []
  }
}

extension Zeno_Request {
  var isKeyboardMovesRead: Bool {
    if case .readKeyboardMoves = payload { true } else { false }
  }
}

extension RecordingDispatcher {
  /// What the gesture sent, of the kind the test is about.
  ///
  /// Filtered rather than taken whole, because a gesture is not the only thing that reaches the
  /// recorder between two marks. Reads answered once for the life of the process - the
  /// divider's colour is one, and it fires the first time anything lays a divider out - land in
  /// whichever test happens to get there first, which is a different one on every run. Counting
  /// requests made those tests fail one run in four for a reason that had nothing to do with
  /// what they assert.
  func sent(since mark: Int, of kind: (Zeno_Request) -> Bool) -> [Zeno_Request] {
    requests.dropFirst(mark).filter(kind)
  }
}

/// A window's worth of pane surfaces, parked nowhere in particular.
///
/// Here rather than in one suite because both the region suite and the pane-action suite build
/// a region, and a region cannot be built without one. `startPane` defaults to doing nothing,
/// which is what a suite about what a region decides wants: a real one needs a GPU, a
/// libghostty runtime and a subprocess.
@MainActor
func paneSurfaces(
  startPane: @escaping PaneSurfaces.StartPane = { _, _, _ in }
) -> PaneSurfaces {
  PaneSurfaces(parkedIn: NSView(frame: .zero), startPane: startPane)
}

/// Points the seam at a fresh recorder, for the length of this test.
@MainActor
func recorder() -> RecordingDispatcher {
  seam(RecordingDispatcher())
}

/// Waits for something the main thread will do on its own, or says what it was waiting for.
///
/// For the one path that does not answer inline: a divider position goes to a background queue
/// and comes back on the main actor, so a test that asserted straight after asking would be
/// racing the round trip it started.
///
/// Shorter than the Rust suite's minute, because a wait that gives up here records a failure
/// and lets its test go on to the next one: a broken build pays for every wait it reaches.
///
/// Every test shares the main thread, and so does what is waited for. Time the thread spent on
/// other tests is therefore hardly counted: on a busy machine a wait can be given its second look
/// after the whole allowance has passed.
///
/// `state` says how things stand when it gives up, for a wait whose name does not tell why.
@MainActor
func until(
  _ what: String, within seconds: Double = 20, state: @autoclosure @MainActor () -> String = "",
  _ ready: @MainActor () -> Bool
) async {
  let mostPerLook = 0.1
  var waited = 0.0
  var looked = Date()
  while waited < seconds {
    if ready() {
      recordIfSlow(what, waited: waited, allowance: seconds)
      return
    }
    try? await Task.sleep(nanoseconds: 1_000_000)
    waited += min(Date().timeIntervalSince(looked), mostPerLook)
    looked = Date()
  }
  let state = state()
  Issue.record(
    "timed out after \(seconds)s waiting for \(what)\(state.isEmpty ? "" : ": \(state)")")
}

/// Adds a wait that used more than half its allowance to the file `ZENO_SLOW_WAITS` names, as
/// `zeno_harness` does for the Rust suite, so that the gate names it before it times out.
private func recordIfSlow(_ what: String, waited: TimeInterval, allowance: TimeInterval) {
  guard waited > allowance / 2,
    let path = ProcessInfo.processInfo.environment["ZENO_SLOW_WAITS"],
    var line = try? JSONSerialization.data(withJSONObject: [
      "binary": "ZenoMacTests", "test": Test.current?.name ?? "unknown test",
      "waited_for": what, "waited_ms": Int(waited * 1000), "allowance_ms": Int(allowance * 1000),
    ])
  else { return }
  line.append(UInt8(ascii: "\n"))
  let record = open(path, O_WRONLY | O_APPEND | O_CREAT, 0o644)
  guard record >= 0 else { return }
  _ = line.withUnsafeBytes { write(record, $0.baseAddress, $0.count) }
  close(record)
}

/// A wheel notch, at the position the caller says.
///
/// Wheel events have no public constructor, so this goes through CGEvent, which does. The
/// location matters wherever a test drives a view hierarchy rather than one view: AppKit
/// hit-tests `scrollWheel` to whatever is under it.
func wheel(
  deltaY: CGFloat, at location: NSPoint = .zero, modifiers: CGEventFlags = []
) -> NSEvent? {
  guard
    let event = CGEvent(
      scrollWheelEvent2Source: nil, units: .line, wheelCount: 1, wheel1: 0, wheel2: 0, wheel3: 0)
  else { return nil }
  event.setDoubleValueField(.scrollWheelEventPointDeltaAxis1, value: Double(deltaY))
  event.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1, value: Double(deltaY))
  event.location = CGPoint(x: location.x, y: location.y)
  event.flags = modifiers
  return NSEvent(cgEvent: event)
}

/// One test at a time may point the seam somewhere.
///
/// `Core.dispatcher` is one mutable global for the process, so a test that swaps it is writing
/// where every other test reads. On the face of it these tests are all `@MainActor` and so never
/// truly concurrent - but swift-testing runs them as tasks, and a task that awaits gives the
/// actor up, so a test with a single `await` in it can have another test's recorder installed
/// underneath it and go on asserting against the wrong core. That is what made the find test in
/// kan a_2JrhrSBOx flaky, and its symptom is the expensive kind: a failure that reads as the
/// feature under test being broken (kan a_2LMRCjcSV).
///
/// A gate rather than a per-task value, because the value is not the only thing that has to be
/// exclusive: what a test drives reaches the global from background queues and from views that
/// took it as a default argument long before, and none of those inherit a task-local. What is
/// held is the seam itself, for the length of one test.
///
/// Not an actor, because releasing has to be callable from a `defer` - which cannot await - so
/// that a test which throws still hands the seam back.
///
/// The cost is nothing that was really being spent. These tests share one actor already, so
/// what serializing takes away is interleaving at suspension points rather than parallelism -
/// and interleaving is the bug rather than the throughput.
private final class SeamGate: @unchecked Sendable {
  static let shared = SeamGate()

  private let lock = NSLock()
  private var held = false
  private var waiting: [CheckedContinuation<Void, Never>] = []

  func acquire() async {
    await withCheckedContinuation { continuation in
      lock.lock()
      if held {
        waiting.append(continuation)
        lock.unlock()
      } else {
        held = true
        lock.unlock()
        continuation.resume()
      }
    }
  }

  /// Synchronous, so the trait below can release from a `defer` and a test that throws still
  /// hands the seam back.
  func release() {
    lock.lock()
    if waiting.isEmpty {
      held = false
      lock.unlock()
      return
    }
    let next = waiting.removeFirst()
    lock.unlock()
    next.resume()
  }
}

/// Whether this test holds the seam, which is what `seam(_:)` refuses without.
///
/// A task-local rather than a flag on the gate, so the answer is about *this* test rather than
/// about whether some test somewhere is inside a scope.
enum SeamScope {
  @TaskLocal static var held = false
}

/// Gives one test the seam to itself, and puts back whatever was there before.
///
/// Applied as `@Test(.ownsTheSeam)`, or once on a suite whose tests all point the seam
/// somewhere. Restoring matters as much as the exclusion: outside every scope the global is the
/// real core again, so a test that reaches the seam without meaning to talks to the core rather
/// than to some other test's recorder and its assertions about "what was sent" stay its own.
struct OwnsTheSeam: TestTrait, SuiteTrait, TestScoping {
  /// So one annotation on a suite covers the suites inside it.
  var isRecursive: Bool { true }

  /// Nothing is scoped around a suite as a whole - only around each test in it. A suite-level
  /// scope would hold the gate for the length of the suite and then be asked for again by every
  /// test inside it, which is one test waiting on itself.
  func scopeProvider(for test: Test, testCase: Test.Case?) -> Self? {
    testCase == nil ? nil : self
  }

  func provideScope(
    for test: Test, testCase: Test.Case?, performing function: @Sendable () async throws -> Void
  ) async throws {
    try await withTheSeam { try await function() }
  }
}

extension Trait where Self == OwnsTheSeam {
  static var ownsTheSeam: Self { OwnsTheSeam() }
}

/// Runs something with the seam to itself, and puts back what it found.
///
/// What the trait above is made of, called directly only by the tests about the mechanism.
///
/// Reentrant, because an annotation on a suite and on a test inside it is an ordinary thing to
/// write and one test waiting for itself is not an ordinary thing to debug. The inner run skips
/// the gate - the same task is already holding it - and still puts back what it found, so a
/// scope always ends where it started however many it is inside.
func withTheSeam<Answer>(_ body: @Sendable () async throws -> Answer) async rethrows -> Answer {
  let alreadyHeld = SeamScope.held
  if !alreadyHeld {
    await SeamGate.shared.acquire()
  }
  let found = Core.dispatcher
  defer {
    Core.dispatcher = found
    if !alreadyHeld {
      SeamGate.shared.release()
    }
  }
  return try await SeamScope.$held.withValue(true) { try await body() }
}

/// Points the seam at this core for the rest of the test.
///
/// The one door, so that a test which swaps the global without saying so is found by the suite
/// rather than by a flake three weeks later. Recorded as an issue rather than trapped: the test
/// that forgot is the one that should fail, and taking the process down with it would destroy
/// every other test's output as well.
@MainActor
@discardableResult
func seam<Sender: Dispatcher>(_ sender: Sender) -> Sender {
  if !SeamScope.held {
    Issue.record(
      """
      This test points `Core.dispatcher` somewhere without holding the seam, so another test \
      running beside it can replace what it installed - and what fails then is whichever test \
      loses the race, reading as a broken feature rather than as a broken suite (kan \
      a_2LMRCjcSV). Add `.ownsTheSeam` to this test, or to the suite it is in.
      """)
  }
  Core.dispatcher = sender
  // A request an earlier test left queued belongs to the core that test installed.
  Core.forgetLanes()
  return sender
}

/// Waits until every action a window sent off the main thread has been answered.
@MainActor
func settled() async {
  await until("the windows' actions being answered") { Core.lanesAreIdle }
}

/// What the core answers a window read with: where the keyboard is, and which panes are hidden.
func windowShowing(keyboard: PaneKey, tab: String = "tab-1", hidden: [String] = [])
  -> Zeno_Response.OneOf_Payload
{
  var window = Zeno_Window()
  window.view.tabID = tab
  window.view.tree = .with {
    $0.pane = .with { leaf in
      leaf.daemonID = keyboard.daemon
      leaf.pane = .with { $0.paneID = keyboard.pane }
    }
  }
  window.view.keyboardPaneID = keyboard.pane
  if !hidden.isEmpty {
    window.roster.hidden = [
      .with { tab in tab.panes = hidden.map { id in .with { $0.paneID = id } } }
    ]
  }
  return .window(window)
}

/// Something dragged over a view, as AppKit describes it to the view.
@MainActor
final class FakeDrop: NSObject, @preconcurrency NSDraggingInfo {
  let draggingPasteboard: NSPasteboard
  let draggingSource: Any?
  let draggingLocation: NSPoint
  init(pasteboard: NSPasteboard, from source: NSView? = nil, at location: NSPoint = .zero) {
    draggingPasteboard = pasteboard
    draggingSource = source
    draggingLocation = location
  }
  var draggingDestinationWindow: NSWindow? { nil }
  var draggingSourceOperationMask: NSDragOperation { .copy }
  var draggedImageLocation: NSPoint { .zero }
  var draggedImage: NSImage? { nil }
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
