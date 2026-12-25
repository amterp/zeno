import AppKit

/// A borderless panel over a window that can take the keyboard, which AppKit refuses one by
/// default. What a plugin asks and the omni bar are drawn in these.
@MainActor
final class KeyPanel: NSPanel {
  /// Offered each key pressed while the panel has the keyboard, before the menu and the view
  /// holding it. True takes the key.
  var onKeyDown: (NSEvent) -> Bool = { _ in false }

  override var canBecomeKey: Bool { true }

  override func performKeyEquivalent(with event: NSEvent) -> Bool {
    if event.type == .keyDown, onKeyDown(event) { return true }
    return super.performKeyEquivalent(with: event)
  }

  override func sendEvent(_ event: NSEvent) {
    if event.type == .keyDown, onKeyDown(event) { return }
    super.sendEvent(event)
  }

  /// One to be shown over `parent`, holding `content` with its corners rounded.
  static func over(_ parent: NSWindow?, size: NSSize, content: NSView) -> KeyPanel {
    // A nonactivating window is used while another app is active, so what opens over it has to
    // show and take the keyboard then too.
    let usedInactive = parent?.styleMask.contains(.nonactivatingPanel) == true
    let panel = KeyPanel(
      contentRect: NSRect(origin: .zero, size: size),
      styleMask: usedInactive ? [.borderless, .nonactivatingPanel] : [.borderless],
      backing: .buffered, defer: false)
    panel.isFloatingPanel = true
    panel.hidesOnDeactivate = !usedInactive
    if usedInactive, let parent { panel.collectionBehavior = parent.collectionBehavior }
    panel.hasShadow = true
    panel.isOpaque = false
    content.wantsLayer = true
    content.layer?.cornerRadius = 10
    content.layer?.masksToBounds = true
    panel.contentView = content
    return panel
  }

  /// Takes the colors of `surface`. The window itself stays clear, since a color of its own would
  /// fill in the corners its content rounds off.
  func wear(_ surface: ChromePalette.Surface) {
    backgroundColor = .clear
    contentView?.layer?.backgroundColor = surface.background.color.cgColor
    contentView?.layer?.borderColor = surface.keycapEdge.color.cgColor
    contentView?.layer?.borderWidth = 1
  }

  static func present(_ panel: NSPanel, over window: NSWindow) {
    window.addChildWindow(panel, ordered: .above)
    panel.orderFront(nil)
  }

  static func giveKeyboard(_ panel: NSPanel, to view: NSView) {
    panel.makeKeyAndOrderFront(nil)
    panel.makeFirstResponder(view)
  }

  static func retire(_ panel: NSPanel, from window: NSWindow?, returningKeyboard: Bool) {
    window?.removeChildWindow(panel)
    panel.orderOut(nil)
    if returningKeyboard { window?.makeKey() }
  }
}
