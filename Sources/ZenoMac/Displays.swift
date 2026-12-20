import AppKit
import Synchronization

private let displayReconfigured: CGDisplayReconfigurationCallBack = { _, flags, _ in
  if flags.contains(.beginConfigurationFlag) { Displays.configurationBegan(at: Date()) }
}

extension NSScreen {
  var directDisplayID: CGDirectDisplayID? {
    deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID
  }
}

/// Converts a rectangle between AppKit's coordinates and the workspace's.
///
/// AppKit measures from the primary display's bottom left with y going up. The workstation's
/// daemon keeps every frame in logical points from the primary display's top left with y going
/// down, which is what a shell on another platform would report too. The two differ only in y,
/// and by the primary display's height.
public struct ScreenSpace: Equatable, Sendable {
  public let primaryHeight: CGFloat

  public init(primaryHeight: CGFloat) {
    self.primaryHeight = primaryHeight
  }

  public func topLeft(_ platform: NSRect) -> NSRect {
    flipped(platform)
  }

  public func platform(_ topLeft: NSRect) -> NSRect {
    flipped(topLeft)
  }

  /// A rectangle's top edge is as far below the primary display's top in one space as its
  /// bottom edge is above the primary display's bottom in the other, so one flip goes both ways.
  private func flipped(_ rect: NSRect) -> NSRect {
    NSRect(
      x: rect.origin.x, y: primaryHeight - rect.origin.y - rect.height, width: rect.width,
      height: rect.height)
  }
}

/// One display, in AppKit's coordinates.
public struct Display: Equatable, Sendable {
  /// The platform's UUID for the display, which survives a replug and a restart.
  public let id: String
  public let name: String
  public let frame: NSRect
  /// The part windows may cover: `frame` without the menu bar and the Dock.
  public let visibleFrame: NSRect
  public let scale: CGFloat
  public let primary: Bool

  public init(
    id: String, name: String, frame: NSRect, visibleFrame: NSRect, scale: CGFloat, primary: Bool
  ) {
    self.id = id
    self.name = name
    self.frame = frame
    self.visibleFrame = visibleFrame
    self.scale = scale
    self.primary = primary
  }
}

/// The displays this machine has, as AppKit last reported them.
///
/// Read when the app starts and again each time the platform says the displays changed, and
/// kept between: a window being dragged reports its frame a hundred times a second, and each
/// report names the display it is on.
@MainActor
public enum Displays {
  /// How long after the displays change a window's move is taken as the platform's doing.
  ///
  /// macOS moves windows off a display that went away and back onto one that returned, over
  /// the moments around its notice that the displays changed. Reported as a person's move,
  /// such a move would replace the frame the workstation's daemon records, and the window
  /// would have nowhere to go back to when the display returns.
  static let rearrangingFor: TimeInterval = 2
  private static let workAreaQuietSeconds: TimeInterval = 0.1

  public private(set) static var current: [Display] = []
  private static var changedAt: Date?
  private static var watching: NSObjectProtocol?
  private static var reportTimer: Timer?
  private static var geometryAwaitingReport = false
  private static var reported: [Display] = []
  private nonisolated static let configurationBeganAt = Mutex<Date?>(nil)

  static var space: ScreenSpace { space(of: current) }

  nonisolated static func space(of displays: [Display]) -> ScreenSpace {
    let primary = displays.first(where: \.primary) ?? displays.first
    return ScreenSpace(primaryHeight: primary?.frame.height ?? 0)
  }

  /// Tells the core the displays now, and again whenever they change.
  public static func watch() {
    guard watching == nil else { return }
    let status = CGDisplayRegisterReconfigurationCallback(displayReconfigured, nil)
    if status != .success {
      Core.error("displays.watch.failed", ["error": String(status.rawValue)])
    }
    take(read(), at: nil)
    watching = NotificationCenter.default.addObserver(
      forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
    ) { _ in
      MainActor.assumeIsolated { take(read(), at: Date()) }
    }
  }

  /// Takes a new set of displays: kept for the frame reports that follow, and sent to the core.
  static func take(_ displays: [Display], at changed: Date?) {
    guard let changed else {
      current = displays
      changedAt = nil
      reportTimer?.invalidate()
      reportTimer = nil
      reportCurrent()
      return
    }
    guard current != displays else { return }
    if !sameGeometry(current, displays) {
      changedAt = changed
      geometryAwaitingReport = true
    }
    current = displays
    reportAfterQuiet()
  }

  private static func sameGeometry(_ before: [Display], _ after: [Display]) -> Bool {
    before.count == after.count
      && before.allSatisfy { old in
        after.contains {
          $0.id == old.id && $0.frame == old.frame && $0.scale == old.scale
            && $0.primary == old.primary
        }
      }
  }

  private static func reportAfterQuiet() {
    let workAreaSettles = Date().addingTimeInterval(workAreaQuietSeconds)
    let geometrySettles = changedAt?.addingTimeInterval(rearrangingFor) ?? .distantPast
    let deadline = max(workAreaSettles, geometrySettles)
    if let reportTimer {
      reportTimer.fireDate = deadline
    } else {
      let timer = Timer(fire: deadline, interval: 0, repeats: false) { _ in
        MainActor.assumeIsolated {
          reportTimer = nil
          if geometryAwaitingReport || current != reported { reportCurrent() }
        }
      }
      reportTimer = timer
      RunLoop.main.add(timer, forMode: .common)
    }
  }

  private static func reportCurrent() {
    geometryAwaitingReport = false
    reported = current
    Core.info(
      "displays.reported",
      [
        "count": String(current.count),
        "primary_height": String(Int(space.primaryHeight)),
      ])
    Core.reportDisplays(current)
  }

  // Quartz gives advance notice, while AppKit can move windows before posting its notification.
  // Store the time in the callback itself so a main-queue hop cannot reopen that gap.
  nonisolated static func configurationBegan(at time: Date?) {
    configurationBeganAt.withLock { $0 = time }
  }

  static func frameReport(
    rect: NSRect?, fullScreen: Bool, placed: NSRect?, at now: Date = Date(),
    readDisplays: @MainActor () -> [Display] = read
  ) -> Zeno_Request {
    let observedAt = changedAt ?? .distantPast
    let beforeNotice = configurationBeganAt.withLock { beganAt in
      guard let beganAt else { return false }
      return beganAt > observedAt && now.timeIntervalSince(beganAt) < rearrangingFor
    }
    var displays = current
    if beforeNotice {
      displays = readDisplays()
      // AppKit can still expose the old coordinate space. Keep the platform rectangle and
      // full-screen state, and let the next report supply a top-left rectangle once it is known.
      if sameGeometry(current, displays) { displays = [] }
    }
    let bySystem = frameMovedByNobody(
      rect: rect, placed: placed,
      rearranging: beforeNotice || geometryAwaitingReport || rearranging(at: now))
    return Core.setWindowFrame(
      rect: rect, fullScreen: fullScreen, displays: displays, bySystem: bySystem)
  }

  /// Whether the platform may still be moving windows to suit a change of displays.
  static func rearranging(at now: Date = Date()) -> Bool {
    guard let changedAt else { return false }
    return now.timeIntervalSince(changedAt) < rearrangingFor
  }

  /// The display holding most of a rectangle, if any holds some of it.
  nonisolated static func holding(_ rect: NSRect, among displays: [Display]) -> Display? {
    displays
      .map { (display: $0, shared: area($0.frame.intersection(rect))) }
      .filter { $0.shared > 0 }
      .max { $0.shared < $1.shared }?
      .display
  }

  private nonisolated static func area(_ rect: NSRect) -> CGFloat {
    rect.isNull ? 0 : rect.width * rect.height
  }

  static func read() -> [Display] {
    // The first screen is the primary one: the display whose bottom left is AppKit's origin.
    NSScreen.screens.enumerated().map { index, screen in
      Display(
        id: identity(of: screen), name: screen.localizedName, frame: screen.frame,
        visibleFrame: screen.visibleFrame, scale: screen.backingScaleFactor, primary: index == 0)
    }
  }

  private static func identity(of screen: NSScreen) -> String {
    guard let number = screen.directDisplayID else { return screen.localizedName }
    guard let uuid = CGDisplayCreateUUIDFromDisplayID(number)?.takeRetainedValue() else {
      // A display the platform gives no UUID for is still told apart from the others while
      // it is plugged in, which is all fitting a frame needs.
      return "display-\(number)"
    }
    return CFUUIDCreateString(nil, uuid) as String
  }
}

/// A window whose frame the core can set (`WindowFrameChanged`). Apart from `ShellWindow` so
/// that only a window with a frame of its own has to answer.
@MainActor
protocol PlacedWindow: AnyObject {
  /// Moves the window to a rectangle in AppKit's coordinates.
  func place(at rect: NSRect, fullScreen: Bool)
}

/// Whether a window's frame report is of a move nobody made: the window is exactly where the
/// core put it or where it opened, or the platform is rearranging windows around a change of
/// displays. Whether the window is full-screen does not enter into it: the core takes that
/// from every report, and a window changing space does not change its rectangle.
func frameMovedByNobody(rect: NSRect?, placed: NSRect?, rearranging: Bool) -> Bool {
  if let placed, let rect, placed == rect {
    return true
  }
  return rearranging
}
