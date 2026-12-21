import AppKit

/// The window background and AppKit appearance behind the transparent titlebar.
struct WindowLook: Equatable {
  let dark: Bool
  let background: RGB

  /// WCAG's middle: black text and white text have the same contrast on a color this light.
  static let darkBelowLuminance = 0.179

  static func resolve(declaredDark: Bool?, sidebar: RGB) -> WindowLook {
    WindowLook(
      dark: declaredDark ?? (sidebar.luminance < darkBelowLuminance), background: sidebar)
  }

  /// The look the config file in force gives a window.
  @MainActor
  static var current: WindowLook {
    let chrome = PaneAppearance.configured
    let sidebar = chrome.colors.sidebar.background ?? PaneAppearance.terminal.background
    return resolve(declaredDark: chrome.dark, sidebar: sidebar)
  }

  @MainActor
  func apply(to window: NSWindow) {
    window.titlebarAppearsTransparent = true
    window.titlebarSeparatorStyle = .none
    window.titleVisibility = .hidden
    window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
    window.backgroundColor = background.color
  }
}

/// Traffic lights stay in AppKit's titlebar. This view handles dragging in the space around them.
@MainActor
final class WindowDragStrip: NSView {
  static let paddingPoints: CGFloat = 8
  static let statusWidthPoints: CGFloat = 24

  private let status = NSButton()
  var statusText: String? {
    didSet {
      status.isHidden = statusText == nil
      status.toolTip = statusText
    }
  }

  private var titlebarPress = TitlebarPress()

  override init(frame: NSRect) {
    super.init(frame: frame)
    status.isHidden = true
    status.isBordered = false
    status.image = NSImage(
      systemSymbolName: "exclamationmark.triangle", accessibilityDescription: "Window status")
    status.imagePosition = .imageOnly
    status.setAccessibilityLabel("Window status")
    status.target = self
    status.action = #selector(showStatus)
    addSubview(status)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  func placeStatus(after xPoints: CGFloat) {
    status.frame = CGRect(x: xPoints, y: 0, width: Self.statusWidthPoints, height: bounds.height)
  }

  override func mouseDown(with event: NSEvent) {
    if let press = titlebarPress.down(event) { window?.performDrag(with: press) }
  }

  override func mouseDragged(with event: NSEvent) {
    if let press = titlebarPress.dragged(event) { window?.performDrag(with: press) }
  }

  override func mouseUp(with event: NSEvent) {
    if titlebarPress.up() { window?.titlebarDoubleClicked() }
  }

  @objc private func showStatus() {
    guard let window, let statusText else { return }
    ConfirmSheet.tell(on: window, heading: "Window status", body: statusText)
  }
}

/// Keeps macOS from moving the window by whatever is drawn over it.
///
/// Under a transparent title bar macOS drags the window itself, from any point no control covers,
/// while the view under the pointer gets the same press. A plain view cannot refuse:
/// `mouseDownCanMoveWindow` is not asked. This takes no press of its own.
@MainActor
final class TitlebarDragBlocker: NSControl {
  override func hitTest(_ point: NSPoint) -> NSView? { nil }
  override func isAccessibilityElement() -> Bool { false }
}

/// Tells a double-click from a drag, for a view that stands in for a title bar.
///
/// macOS may never report the release of a press that was handed to it as a window drag, so the
/// second press of a double-click is held back until the pointer moves or the button is let go.
struct TitlebarPress {
  private static let slopPoints: CGFloat = 3
  private var second: NSEvent?

  /// The press to move the window with, or nil if it may yet be a double-click.
  mutating func down(_ event: NSEvent) -> NSEvent? {
    second = event.clickCount == 2 ? event : nil
    return second == nil ? event : nil
  }

  /// The held press, once the pointer has moved far enough to be dragging.
  mutating func dragged(_ event: NSEvent) -> NSEvent? {
    guard let press = second else { return nil }
    let from = press.locationInWindow
    let to = event.locationInWindow
    guard hypot(to.x - from.x, to.y - from.y) > Self.slopPoints else { return nil }
    second = nil
    return press
  }

  /// Whether this release ends a double-click.
  mutating func up() -> Bool {
    defer { second = nil }
    return second != nil
  }
}

/// What a double-click on a title bar does, which a person chooses in System Settings.
enum TitlebarDoubleClick {
  case zoom, minimize, nothing

  /// Fill, which no public call asks for, is taken as Zoom. That leaves no margin around the
  /// window, and a second double-click puts it back, where Fill would leave it filled.
  init(setting: String?) {
    switch setting {
    case "Minimize": self = .minimize
    case "None": self = .nothing
    default: self = .zoom
    }
  }
}

extension NSWindow {
  func titlebarDoubleClicked() {
    guard !styleMask.contains(.fullScreen) else { return }
    let setting = UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick")
    switch TitlebarDoubleClick(setting: setting) {
    case .zoom: zoom(nil)
    case .minimize: miniaturize(nil)
    case .nothing: break
    }
  }
}
