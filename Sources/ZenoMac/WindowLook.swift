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
    window?.performDrag(with: event)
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
