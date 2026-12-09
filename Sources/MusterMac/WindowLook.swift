import AppKit

/// A window's title bar, drawn in the agent list's background so that the two read as one
/// surface, and the window drawn light or dark to match.
///
/// The title bar is made transparent over the window's background color rather than letting the
/// content run under it, so the traffic lights, the drag region and everything below keep the
/// places they had.
struct WindowLook: Equatable {
  /// Nil follows the system.
  let dark: Bool?
  /// Nil is the platform's window background, which is what an unpainted agent list shows.
  let titlebar: RGB?

  /// WCAG's middle: black text and white text have the same contrast on a color this light.
  static let darkBelowLuminance = 0.179

  static func resolve(declaredDark: Bool?, sidebar: RGB?) -> WindowLook {
    WindowLook(
      dark: declaredDark ?? sidebar.map { $0.luminance < darkBelowLuminance }, titlebar: sidebar)
  }

  /// The look the config file in force gives a window.
  @MainActor
  static var current: WindowLook {
    let chrome = PaneAppearance.configured
    // A painted list's background is the same in either appearance, so which one asks is moot.
    let sidebar =
      chrome.colors.paintsSidebar
      ? ChromePalette.current(for: NSAppearance(named: .darkAqua)!).list.background : nil
    return resolve(declaredDark: chrome.dark, sidebar: sidebar)
  }

  @MainActor
  func apply(to window: NSWindow) {
    window.titlebarAppearsTransparent = true
    window.titlebarSeparatorStyle = .none
    window.appearance = dark.flatMap { NSAppearance(named: $0 ? .darkAqua : .aqua) }
    window.backgroundColor = titlebar?.color ?? .windowBackgroundColor
  }
}
