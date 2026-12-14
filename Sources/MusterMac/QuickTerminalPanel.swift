import AppKit

@MainActor
protocol QuickTerminalPresenting: AnyObject {
  func show()
  func slideOut(then: @escaping @MainActor () -> Void)
  func dismiss()
}

@MainActor
final class QuickTerminalPresentation {
  private let panel: any QuickTerminalPresenting
  private let hide: (UInt64) -> Void
  private(set) var revision: UInt64 = 0
  private(set) var visible = false
  var hideOnFocusLoss = true

  init(panel: any QuickTerminalPresenting, hide: @escaping (UInt64) -> Void) {
    self.panel = panel
    self.hide = hide
  }

  func apply(revision: UInt64, visible: Bool, hasPane: Bool) {
    guard revision >= self.revision else { return }
    let wasVisible = self.visible
    let changed = revision != self.revision
    self.revision = revision
    self.visible = visible
    if !hasPane {
      panel.dismiss()
    } else if visible && (!wasVisible || changed) {
      panel.show()
    } else if !visible && (wasVisible || changed) {
      panel.slideOut { [weak self] in
        guard let self, self.revision == revision, !self.visible else { return }
        self.panel.dismiss()
      }
    }
  }

  func lostFocus() {
    if visible && hideOnFocusLoss {
      hide(revision)
    }
  }
}

@MainActor
final class QuickTerminalPanel: NSPanel, NSWindowDelegate, QuickTerminalPresenting {
  private let clip = NSView()
  private let slider = NSView()
  private static let slideDurationSeconds: TimeInterval = 0.16

  var onFocusLoss: (() -> Void)?
  var terminal: SurfaceView? {
    didSet {
      oldValue?.removeFromSuperview()
      guard let terminal else { return }
      terminal.frame = slider.bounds
      terminal.autoresizingMask = [.width, .height]
      slider.addSubview(terminal)
      terminal.apply(windowIsVisible: occlusionState.contains(.visible))
      terminal.apply(parked: !isVisible)
      if isKeyWindow {
        terminal.focus(in: self)
        terminal.apply(windowIsKey: true)
      }
    }
  }

  var heightFraction: CGFloat = 0.5 {
    didSet {
      if isVisible && heightFraction != oldValue { relayout() }
    }
  }

  override var canBecomeKey: Bool { true }
  override var canBecomeMain: Bool { false }

  init() {
    super.init(
      contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
      backing: .buffered, defer: false)
    title = "Quick Terminal"
    level = .floating
    collectionBehavior = [
      .canJoinAllSpaces, .canJoinAllApplications, .fullScreenAuxiliary, .ignoresCycle,
    ]
    animationBehavior = .none
    hidesOnDeactivate = false
    isExcludedFromWindowsMenu = true
    isOpaque = false
    hasShadow = false
    backgroundColor = .clear
    clip.wantsLayer = true
    clip.layer?.masksToBounds = true
    slider.wantsLayer = true
    clip.addSubview(slider)
    contentView = clip
    delegate = self
  }

  static func frame(on usable: CGRect, heightFraction: CGFloat) -> CGRect {
    let height = min(usable.height, max(1, floor(usable.height * heightFraction)))
    return CGRect(x: usable.minX, y: usable.maxY - height, width: usable.width, height: height)
  }

  static func screenIndex(at point: CGPoint, frames: [CGRect]) -> Int? {
    frames.firstIndex { $0.contains(point) }
  }

  func show() {
    let screens = NSScreen.screens
    let selected =
      Self.screenIndex(at: NSEvent.mouseLocation, frames: screens.map(\.frame)).map { screens[$0] }
    guard let screen = selected ?? NSScreen.main else { return }
    setFrame(on: screen)
    terminal?.apply(parked: false)
    slider.setFrameOrigin(NSPoint(x: 0, y: clip.bounds.height))
    orderFrontRegardless()
    if let terminal { terminal.focus(in: self) }
    makeKey()
    animate(toY: 0, then: {})
  }

  func prepareFrame() {
    if let screen = NSScreen.main { setFrame(on: screen) }
  }

  func slideOut(then: @escaping @MainActor () -> Void) {
    guard isVisible else {
      then()
      return
    }
    animate(toY: clip.bounds.height, then: then)
  }

  func dismiss() {
    orderOut(nil)
    terminal?.apply(parked: true)
    terminal?.apply(windowIsKey: false)
  }

  func relayout() {
    guard isVisible, let target = screen ?? NSScreen.main else { return }
    let origin = slider.frame.origin
    setFrame(on: target)
    slider.setFrameOrigin(origin)
  }

  private func setFrame(on screen: NSScreen) {
    setFrame(Self.frame(on: screen.visibleFrame, heightFraction: heightFraction), display: true)
    slider.frame = clip.bounds
  }

  private func animate(toY y: CGFloat, then: @escaping @MainActor () -> Void) {
    if NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
      slider.setFrameOrigin(NSPoint(x: 0, y: y))
      then()
      return
    }
    // The window stays at its resting frame so an animation cannot draw on the display above it.
    NSAnimationContext.runAnimationGroup { context in
      context.duration = Self.slideDurationSeconds
      slider.animator().setFrameOrigin(NSPoint(x: 0, y: y))
    } completionHandler: {
      MainActor.assumeIsolated { then() }
    }
  }

  enum ClipboardShortcut {
    case copy, paste
  }

  static func clipboardShortcut(for event: NSEvent) -> ClipboardShortcut? {
    guard event.type == .keyDown,
      event.modifierFlags.intersection([.command, .control, .option, .shift]) == .command
    else { return nil }
    switch event.charactersIgnoringModifiers?.lowercased() {
    case "c": return .copy
    case "v": return .paste
    default: return nil
    }
  }

  override func sendEvent(_ event: NSEvent) {
    // A nonactivating panel can have this app's keyboard while another app owns the menu bar.
    if NSApp?.isActive == false, let terminal, firstResponder === terminal,
      let shortcut = Self.clipboardShortcut(for: event)
    {
      switch shortcut {
      case .copy: terminal.copy(nil)
      case .paste: terminal.paste(nil)
      }
      return
    }
    super.sendEvent(event)
  }

  func windowDidBecomeKey(_ notification: Notification) {
    terminal?.apply(windowIsKey: true)
  }

  func windowDidResignKey(_ notification: Notification) {
    terminal?.apply(windowIsKey: false)
    // A sheet or a plugin's question over the panel took the keyboard, and goes if the panel does.
    if attachedSheet == nil, childWindows?.isEmpty != false { onFocusLoss?() }
  }

  func windowDidChangeOcclusionState(_ notification: Notification) {
    terminal?.apply(windowIsVisible: occlusionState.contains(.visible))
  }
}
