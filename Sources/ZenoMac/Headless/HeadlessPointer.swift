import AppKit

/// Hands a headless window's mouse events to its views, which AppKit does only for a window the
/// window server knows about.
///
/// In AppKit's own order: a press brings its window forward and gives it the keyboard, the view
/// under the pointer gets the press, and that view gets everything up to the release wherever the
/// pointer goes. Hover follows tracking areas.
@MainActor
enum HeadlessPointer {
  private struct Press {
    let view: NSView
    /// The view's own and those around it, which AppKit offers a press before the view.
    let recognizers: [NSGestureRecognizer]
  }

  private static var press: Press?
  private static var hovered: [(area: NSTrackingArea, view: NSView)] = []

  /// Whether this took the event. A key or anything else is still AppKit's.
  static func deliver(_ event: NSEvent, in window: NSWindow) -> Bool {
    if let drag = HeadlessDrag.current,
      event.type == .leftMouseDragged || event.type == .leftMouseUp
    {
      drag.pointerMoved(released: event.type == .leftMouseUp)
      return true
    }
    switch event.type {
    case .leftMouseDown, .rightMouseDown, .otherMouseDown: pressed(event, in: window)
    case .leftMouseDragged:
      pass(event, { $0.mouseDragged(with: $1) }, { $0.mouseDragged(with: $1) })
    case .rightMouseDragged:
      pass(event, { $0.rightMouseDragged(with: $1) }, { $0.rightMouseDragged(with: $1) })
    case .otherMouseDragged:
      pass(event, { $0.otherMouseDragged(with: $1) }, { $0.otherMouseDragged(with: $1) })
    case .leftMouseUp: pass(event, { $0.mouseUp(with: $1) }, { $0.mouseUp(with: $1) })
    case .rightMouseUp: pass(event, { $0.rightMouseUp(with: $1) }, { $0.rightMouseUp(with: $1) })
    case .otherMouseUp: pass(event, { $0.otherMouseUp(with: $1) }, { $0.otherMouseUp(with: $1) })
    case .mouseMoved: hover(event, in: window)
    case .scrollWheel: view(at: event.locationInWindow, in: window)?.scrollWheel(with: event)
    default: return false
    }
    return true
  }

  /// Ends a press whose release a control read for itself.
  static func released() { press = nil }

  static func view(at point: NSPoint, in window: NSWindow) -> NSView? {
    // The frame view, which also holds the title bar. Its coordinates are the window's.
    (window.contentView?.superview ?? window.contentView)?.hitTest(point)
  }

  private static func pressed(_ event: NSEvent, in window: NSWindow) {
    guard let view = view(at: event.locationInWindow, in: window) else { return }
    if event.type == .leftMouseDown {
      let hadKeyboard = window.isKeyWindow
      window.orderFront(nil)
      let panel = window as? NSPanel
      if panel?.becomesKeyOnlyIfNeeded != true || view.needsPanelToBecomeKey { window.makeKey() }
      if !hadKeyboard, window.isKeyWindow, !view.acceptsFirstMouse(for: event) { return }
      if view.acceptsFirstResponder { window.makeFirstResponder(view) }
      if event.modifierFlags.contains(.control), let menu = view.menu(for: event) {
        NSMenu.popUpContextMenu(menu, with: event, for: view)
        return
      }
    }
    let around = sequence(first: view, next: \.superview)
    press = Press(
      view: view, recognizers: around.flatMap(\.gestureRecognizers).filter(\.isEnabled))
    switch event.type {
    case .leftMouseDown: pass(event, { $0.mouseDown(with: $1) }, { $0.mouseDown(with: $1) })
    case .rightMouseDown:
      pass(event, { $0.rightMouseDown(with: $1) }, { $0.rightMouseDown(with: $1) })
    default: pass(event, { $0.otherMouseDown(with: $1) }, { $0.otherMouseDown(with: $1) })
    }
  }

  private static func pass(
    _ event: NSEvent, _ toRecognizer: (NSGestureRecognizer, NSEvent) -> Void,
    _ toView: (NSView, NSEvent) -> Void
  ) {
    guard let press else { return }
    for recognizer in press.recognizers { toRecognizer(recognizer, event) }
    toView(press.view, event)
  }

  private static func hover(_ event: NSEvent, in window: NSWindow) {
    let point = event.locationInWindow
    let under = areas(in: window.contentView?.superview ?? window.contentView).filter {
      area, view in
      let rect = area.options.contains(.inVisibleRect) ? view.visibleRect : area.rect
      return view.convert(rect, to: nil).contains(point)
    }
    let before = hovered
    hovered = under
    for (area, _) in before where !under.contains(where: { $0.area === area }) {
      if area.options.contains(.mouseEnteredAndExited),
        let left = crossing(.mouseExited, area, event)
      {
        (area.owner as? NSResponder)?.mouseExited(with: left)
      }
    }
    for (area, _) in under {
      let owner = area.owner as? NSResponder
      if area.options.contains(.mouseEnteredAndExited),
        !before.contains(where: { $0.area === area }),
        let entered = crossing(.mouseEntered, area, event)
      {
        owner?.mouseEntered(with: entered)
      }
      if area.options.contains(.mouseMoved) { owner?.mouseMoved(with: event) }
    }
  }

  private static func areas(in root: NSView?) -> [(area: NSTrackingArea, view: NSView)] {
    guard let root, !root.isHidden else { return [] }
    return root.trackingAreas.map { ($0, root) } + root.subviews.flatMap { areas(in: $0) }
  }

  private static func crossing(
    _ type: NSEvent.EventType, _ area: NSTrackingArea, _ event: NSEvent
  ) -> NSEvent? {
    NSEvent.enterExitEvent(
      with: type, location: event.locationInWindow, modifierFlags: event.modifierFlags,
      timestamp: event.timestamp, windowNumber: event.windowNumber, context: nil,
      eventNumber: event.eventNumber, trackingNumber: Int(bitPattern: ObjectIdentifier(area)),
      userData: nil)
  }
}
