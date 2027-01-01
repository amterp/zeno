import AppKit
import Testing

@testable import ZenoMac

// Where a window is, as the shell says it to the core and the core says it back. AppKit measures
// from the primary display's bottom left and the workstation's daemon keeps frames from its top
// left, so every rectangle crossing the seam for the daemon is converted here, and a frame the
// core sends is applied without being reported back as a person's move.

/// A laptop's built-in display with a larger one above it and to its left, which puts part of
/// the desktop at negative x in both spaces and above the primary display's top.
@MainActor private let laptop = Display(
  id: "laptop", name: "Built-in", frame: NSRect(x: 0, y: 0, width: 1512, height: 982),
  visibleFrame: NSRect(x: 0, y: 70, width: 1512, height: 880), scale: 2, primary: true)
@MainActor private let desk = Display(
  id: "desk", name: "Studio", frame: NSRect(x: -2560, y: 982, width: 2560, height: 1440),
  visibleFrame: NSRect(x: -2560, y: 982, width: 2560, height: 1415), scale: 1, primary: false)

@Suite("where a window is, across the seam", .ownsTheSeam)
@MainActor
struct DisplaysTests {
  @Test("a rectangle converts to the top-left space and back to itself")
  func aRectangleConvertsBothWays() {
    let space = ScreenSpace(primaryHeight: 982)
    let low = NSRect(x: 100, y: 82, width: 800, height: 600)
    // Its top edge is 300 below the primary display's top: 982 - (82 + 600).
    #expect(space.topLeft(low) == NSRect(x: 100, y: 300, width: 800, height: 600))
    #expect(space.platform(space.topLeft(low)) == low)

    let above = NSRect(x: -2000, y: 1200, width: 1000, height: 700)
    // Above the primary display, so its top is at a negative y from that display's top.
    #expect(space.topLeft(above) == NSRect(x: -2000, y: -918, width: 1000, height: 700))
    #expect(space.platform(space.topLeft(above)) == above)
  }

  @Test("displays are reported from the primary display's top left")
  func displaysAreReportedFromTheTopLeft() {
    let window = NSRect(x: -2000, y: 1200, width: 1000, height: 700)
    let report = Core.reportDisplaysRequest([laptop, desk], frames: [("window-1", window)])
      .reportDisplays
    let sent = report.displays
    #expect(report.windows.map(\.name) == ["window-1"])
    #expect(read(report.windows[0].frame) == ScreenSpace(primaryHeight: 982).topLeft(window))

    #expect(sent.map(\.id) == ["laptop", "desk"])
    #expect(sent.map(\.primary) == [true, false])
    #expect(sent.map(\.scale) == [2, 1])
    #expect(read(sent[0].frame) == NSRect(x: 0, y: 0, width: 1512, height: 982))
    // The menu bar's 32 points are at the top in this space, not the bottom.
    #expect(read(sent[0].visibleFrame) == NSRect(x: 0, y: 32, width: 1512, height: 880))
    #expect(read(sent[1].frame) == NSRect(x: -2560, y: -1440, width: 2560, height: 1440))
  }

  @Test("a frame report carries the platform's rectangle, the top-left one and its display")
  func aFrameReportCarriesBothRectangles() {
    let rect = NSRect(x: -2000, y: 1200, width: 1000, height: 700)
    let set = Core.setWindowFrame(rect: rect, fullScreen: false, displays: [laptop, desk])
      .setWindowFrame

    #expect(read(set.frame.rect) == rect)
    #expect(read(set.topLeft) == NSRect(x: -2000, y: -918, width: 1000, height: 700))
    #expect(set.displayID == "desk")
    #expect(!set.bySystem)
  }

  @Test("a window across two displays is on the one holding most of it")
  func aWindowIsOnTheDisplayHoldingMostOfIt() {
    let mostlyLaptop = NSRect(x: 100, y: 500, width: 800, height: 600)
    #expect(Displays.holding(mostlyLaptop, among: [laptop, desk])?.id == "laptop")
    let nowhere = NSRect(x: 9000, y: 9000, width: 100, height: 100)
    #expect(Displays.holding(nowhere, among: [laptop, desk]) == nil)
  }

  @Test("with no display known a frame report gives the daemon no rectangle")
  func noDisplaysNoTopLeft() {
    let set = Core.setWindowFrame(
      rect: NSRect(x: 0, y: 0, width: 10, height: 10), fullScreen: false, displays: []
    ).setWindowFrame
    #expect(!set.hasTopLeft)
    #expect(!set.hasDisplayID)
  }

  @Test("a frame the core sends moves the window it names, in the platform's coordinates")
  func aFrameFromTheCoreMovesItsWindow() {
    Windows.forgetAll()
    let recorder = recorder()
    Displays.take([laptop, desk], at: nil)
    defer {
      Displays.take([], at: nil)
      Windows.forgetAll()
    }
    let first = Placeable("window-1")
    let second = Placeable("window-2")
    Windows.register(first)
    Windows.register(second)
    let mark = recorder.requests.count

    var changed = Zeno_WindowFrameChanged()
    changed.frame = wire(NSRect(x: 100, y: 300, width: 800, height: 600))
    changed.fullScreen = true
    var event = Zeno_Event()
    event.window = "window-2"
    event.windowFrameChanged = changed
    Core.deliver(event)

    #expect(first.placed.isEmpty)
    #expect(
      second.placed == [
        Placed(rect: NSRect(x: 100, y: 82, width: 800, height: 600), fullScreen: true)
      ])
    // Applying a frame is the window's to report, marked as nobody's move. Nothing here says
    // the window moved on the core's behalf.
    let frames = recorder.sent(since: mark) {
      if case .setWindowFrame = $0.payload { true } else { false }
    }
    #expect(frames.isEmpty)
  }

  @Test("a window's report of being where the core put it is nobody's move")
  func beingWhereTheCorePutItIsNobodysMove() {
    let placed = NSRect(x: 100, y: 82, width: 800, height: 600)

    #expect(frameMovedByNobody(rect: placed, placed: placed, rearranging: false))
    // Dragged somewhere else, or never placed at all: a person did that.
    let dragged = placed.offsetBy(dx: 40, dy: 0)
    #expect(!frameMovedByNobody(rect: dragged, placed: placed, rearranging: false))
    #expect(!frameMovedByNobody(rect: placed, placed: nil, rearranging: false))
  }

  @Test("a move just after the displays change is the platform's, and later ones a person's")
  func aMoveAroundADisplayChangeIsThePlatforms() {
    _ = recorder()
    let changed = Date(timeIntervalSince1970: 1_000)
    Displays.take([laptop], at: changed)
    defer { Displays.take([], at: nil) }

    #expect(Displays.rearranging(at: changed.addingTimeInterval(0.5)))
    #expect(!Displays.rearranging(at: changed.addingTimeInterval(Displays.rearrangingFor + 1)))
    #expect(
      frameMovedByNobody(
        rect: NSRect(x: 0, y: 0, width: 10, height: 10), placed: nil, rearranging: true))

    // The displays as they are when the app starts are no change.
    Displays.take([laptop], at: nil)
    #expect(!Displays.rearranging(at: changed.addingTimeInterval(0.5)))
  }

  @Test("the displays the shell takes are sent to the core")
  func takingDisplaysReportsThem() {
    let recorder = recorder()
    defer { Displays.take([], at: nil) }
    let mark = recorder.requests.count

    Displays.take([laptop, desk], at: nil)

    let reports = recorder.sent(since: mark) {
      if case .reportDisplays = $0.payload { true } else { false }
    }
    #expect(reports.map { $0.reportDisplays.displays.map(\.id) } == [["laptop", "desk"]])
    #expect(Displays.current == [laptop, desk])
  }

  @Test("a geometry burst reports only the final set of displays")
  func changingGeometryReportsAfterItSettles() async {
    let recorder = recorder()
    Displays.take([laptop], at: nil)
    defer { Displays.take([], at: nil) }
    let mark = recorder.requests.count
    let tall = Display(
      id: "tall", name: "Tall", frame: NSRect(x: 1512, y: 0, width: 1080, height: 1920),
      visibleFrame: NSRect(x: 1512, y: 0, width: 1080, height: 1895), scale: 1, primary: false)
    let wide = Display(
      id: "wide", name: "Wide", frame: NSRect(x: 2592, y: 0, width: 1920, height: 1080),
      visibleFrame: NSRect(x: 2592, y: 0, width: 1920, height: 1055), scale: 1, primary: false)
    let docked = [laptop, desk, tall, wide]
    func reports() -> [Zeno_ReportDisplays] {
      recorder.sent(since: mark) {
        if case .reportDisplays = $0.payload { true } else { false }
      }.map(\.reportDisplays)
    }

    for count in 2...docked.count {
      let connected = Array(docked.prefix(count))
      Displays.take(connected, at: Date())
      #expect(Displays.current == connected)
    }
    #expect(reports().isEmpty)
    await until("the docked displays to be reported") { !reports().isEmpty }
    #expect(reports() == [Core.reportDisplaysRequest(docked).reportDisplays])
  }

  @Test("a 120 Hz work-area burst does not report every tick or mark moves as system moves")
  func aWorkAreaBurstDoesNotRearrangeWindows() async {
    let recorder = recorder()
    Displays.take([laptop, desk], at: nil)
    defer { Displays.take([], at: nil) }
    let mark = recorder.requests.count
    let start = Date(timeIntervalSince1970: 1_000)
    for tick in 0..<240 {
      let inset = CGFloat(tick % 70)
      let laptopWithDock = Display(
        id: laptop.id, name: laptop.name, frame: laptop.frame,
        visibleFrame: laptop.visibleFrame.insetBy(dx: 0, dy: inset / 2),
        scale: laptop.scale, primary: laptop.primary)
      Displays.take([laptopWithDock, desk], at: start.addingTimeInterval(Double(tick) / 120))
    }

    func reports() -> [Zeno_Request] {
      recorder.sent(since: mark) {
        if case .reportDisplays = $0.payload { true } else { false }
      }
    }
    #expect(reports().isEmpty)
    #expect(!Displays.rearranging(at: start.addingTimeInterval(2)))

    await until("the final work area to be reported") { !reports().isEmpty }
    #expect(
      reports().map(\.reportDisplays) == [
        Core.reportDisplaysRequest(Displays.current).reportDisplays
      ])
  }

  @Test("Quartz marks unplug and replug moves before AppKit reports the new displays")
  func aMoveBeforeTheScreenNotificationUsesTheLiveCoordinateSpace() async {
    let recorder = recorder()
    Displays.take([laptop, desk], at: nil)
    defer {
      Displays.configurationBegan(at: nil)
      Displays.take([], at: nil)
    }
    let deskAsPrimary = Display(
      id: desk.id, name: desk.name, frame: NSRect(x: 0, y: 0, width: 2560, height: 1440),
      visibleFrame: NSRect(x: 0, y: 0, width: 2560, height: 1415), scale: desk.scale,
      primary: true)
    let began = Date(timeIntervalSince1970: 1_000)
    let movedAt = began.addingTimeInterval(0.004)
    let notifiedAt = movedAt.addingTimeInterval(0.010)
    let moved = NSRect(x: 100, y: 200, width: 800, height: 600)
    Displays.configurationBegan(at: began)

    let unplugged = Displays.frameReport(
      rect: moved, fullScreen: false, placed: nil, at: movedAt, readDisplays: { [deskAsPrimary] }
    ).setWindowFrame
    #expect(Displays.current == [laptop, desk])
    #expect(!Displays.rearranging(at: movedAt))
    #expect(unplugged.bySystem)
    #expect(unplugged.displayID == desk.id)
    #expect(read(unplugged.topLeft) == NSRect(x: 100, y: 640, width: 800, height: 600))

    Displays.take([deskAsPrimary], at: notifiedAt)
    let repluggedAt = began.addingTimeInterval(5)
    Displays.configurationBegan(at: repluggedAt)
    let replugged = Displays.frameReport(
      rect: moved, fullScreen: false, placed: nil, at: repluggedAt.addingTimeInterval(0.004),
      readDisplays: { [laptop, desk] }
    ).setWindowFrame
    #expect(replugged.bySystem)
    #expect(replugged.displayID == laptop.id)
    #expect(read(replugged.topLeft) == NSRect(x: 100, y: 182, width: 800, height: 600))

    let mark = recorder.requests.count
    Displays.take([laptop, desk], at: repluggedAt.addingTimeInterval(0.014))
    let awaitingDisplays = Displays.frameReport(
      rect: moved, fullScreen: false, placed: nil,
      at: repluggedAt.addingTimeInterval(Displays.rearrangingFor + 1)
    ).setWindowFrame
    #expect(awaitingDisplays.bySystem)
    await until("the core to have the replugged displays") {
      recorder.sent(since: mark) {
        if case .reportDisplays = $0.payload { true } else { false }
      }.count == 1
    }

    let dragged = Displays.frameReport(
      rect: moved, fullScreen: false, placed: nil,
      at: repluggedAt.addingTimeInterval(Displays.rearrangingFor + 1)
    ).setWindowFrame
    #expect(!dragged.bySystem)
    #expect(dragged.topLeft == replugged.topLeft)
  }

  @Test("a system move leaves out the top-left frame while AppKit still returns the old screens")
  func anUnconfirmedCoordinateSpaceCannotReachTheCore() {
    _ = recorder()
    Displays.take([laptop, desk], at: nil)
    defer {
      Displays.configurationBegan(at: nil)
      Displays.take([], at: nil)
    }
    let began = Date(timeIntervalSince1970: 1_000)
    Displays.configurationBegan(at: began)
    let moved = NSRect(x: 100, y: 200, width: 800, height: 600)

    let report = Displays.frameReport(
      rect: moved, fullScreen: true, placed: nil, at: began.addingTimeInterval(0.004),
      readDisplays: { [laptop, desk] }
    ).setWindowFrame
    #expect(report.bySystem)
    #expect(!report.hasTopLeft)
    #expect(!report.hasDisplayID)
    #expect(read(report.frame.rect) == moved)
    #expect(report.frame.fullScreen)
  }
}

private func read(_ rect: Zeno_WindowRect) -> NSRect {
  NSRect(x: rect.x, y: rect.y, width: rect.width, height: rect.height)
}

private func wire(_ rect: NSRect) -> Zeno_WindowRect {
  var wire = Zeno_WindowRect()
  wire.x = Double(rect.origin.x)
  wire.y = Double(rect.origin.y)
  wire.width = Double(rect.width)
  wire.height = Double(rect.height)
  return wire
}

private struct Placed: Equatable {
  let rect: NSRect
  let fullScreen: Bool
}

/// A window that records where it was told to go.
@MainActor
private final class Placeable: ShellWindow, PlacedWindow {
  let name: String
  let platformWindow = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: 10, height: 10), styleMask: [.titled],
    backing: .buffered, defer: true)
  var placed: [Placed] = []

  init(_ name: String) {
    self.name = name
  }

  func place(at rect: NSRect, fullScreen: Bool) {
    placed.append(Placed(rect: rect, fullScreen: fullScreen))
  }

  func apply(_ contents: WindowContents) {}
  func apply(_ roster: Roster) {}
  func apply(presentation: Presentation) {}
  func apply(pane: PaneKey, agent: PaneAgent) {}
  func apply(daemon: String, health: String, detail: String) {}
  func apply(appearance: Core.Appearance) {}
  func apply(bindings: [Core.Binding]) {}
  func apply(problems: [Problem]) {}
  func apply(copies: [RunningCopy]) {}
  func apply(groups: [SidebarModel.MessageGroup]) {}
  func apply(asking: [AskingEntry]) {}
  func hold(_ held: HeldPaste) {}
  func apply(pane: PaneKey, imagePasting: Bool, error: String) {}
  func apply(pane: PaneKey, fileCopying: Bool, error: String) {}
  func refuseDrop(_ error: String) {}
  func openForwarded(link url: String, error: String) {}
  var drawsBanners: Bool { false }
  func lists(_ pane: PaneKey) -> Bool { false }
  func agent(_ pane: PaneKey) -> PaneAgent? { nil }
  func raise() {}
  func close() {}
}
