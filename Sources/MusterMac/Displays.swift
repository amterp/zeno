import AppKit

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

/// The displays this machine has, as the core was last told.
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

  public private(set) static var current: [Display] = []
  private static var changedAt: Date?
  private static var watching: NSObjectProtocol?

  static var space: ScreenSpace { space(of: current) }

  nonisolated static func space(of displays: [Display]) -> ScreenSpace {
    let primary = displays.first(where: \.primary) ?? displays.first
    return ScreenSpace(primaryHeight: primary?.frame.height ?? 0)
  }

  /// Tells the core the displays now, and again whenever they change.
  public static func watch() {
    take(read(), at: nil)
    guard watching == nil else { return }
    watching = NotificationCenter.default.addObserver(
      forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
    ) { _ in
      MainActor.assumeIsolated { take(read(), at: Date()) }
    }
  }

  /// Takes a new set of displays: kept for the frame reports that follow, and sent to the core.
  static func take(_ displays: [Display], at changed: Date?) {
    current = displays
    changedAt = changed
    Core.info(
      "displays.reported",
      [
        "count": String(displays.count),
        "primary_height": String(Int(space.primaryHeight)),
      ])
    Core.reportDisplays(displays)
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
    let number =
      screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID
    guard let number else { return screen.localizedName }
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

/// What a window was last told to be (`WindowFrameChanged`), for telling its own report of
/// having done so from a person moving it.
struct Placement: Equatable {
  let rect: NSRect
  let fullScreen: Bool

  /// Whether a frame report is of a move nobody made: the window is exactly where the core
  /// put it, or the platform is rearranging windows around a change of displays.
  static func bySystem(
    rect: NSRect?, fullScreen: Bool, placed: Placement?, rearranging: Bool
  ) -> Bool {
    if let placed, let rect, placed == Placement(rect: rect, fullScreen: fullScreen) {
      return true
    }
    return rearranging
  }
}
