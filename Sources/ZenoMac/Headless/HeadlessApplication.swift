import AppKit

/// The application object of a headless Zeno: active as far as Zeno can tell, and never made so.
@MainActor
final class HeadlessApplication: NSApplication {
  /// The synthetic event being handled, which AppKit would only know of had it read one from the
  /// window server.
  var handling: NSEvent?

  override var isActive: Bool { true }
  override var keyWindow: NSWindow? { HeadlessScreen.shared.key }
  override var mainWindow: NSWindow? { HeadlessScreen.shared.main }
  override var currentEvent: NSEvent? { handling ?? super.currentEvent }
  override var orderedWindows: [NSWindow] { HeadlessScreen.shared.windows.reversed() }

  /// A control that tracks the mouse itself reads the events after its press from here.
  override func nextEvent(
    matching mask: NSEvent.EventTypeMask, until expiration: Date?, inMode mode: RunLoop.Mode,
    dequeue: Bool
  ) -> NSEvent? {
    let event = super.nextEvent(matching: mask, until: expiration, inMode: mode, dequeue: dequeue)
    if dequeue, handling != nil, let event, let window = event.window {
      handling = event
      HeadlessScreen.shared.noticed(event, in: window)
    }
    return event
  }

  override func activate(ignoringOtherApps flag: Bool) {
    Headless.swallowed("activation", ["would": "bring Zeno in front of every other app"])
  }

  override func activate() {
    Headless.swallowed("activation", ["would": "ask to bring Zeno to the front"])
  }

  override func requestUserAttention(_ kind: NSApplication.RequestUserAttentionType) -> Int {
    Headless.swallowed(
      "dock_attention", ["kind": kind == .criticalRequest ? "critical" : "informational"])
    return 0
  }

  override func hide(_ sender: Any?) {
    Headless.swallowed("hide", [:])
  }

  override func runModal(for window: NSWindow) -> NSApplication.ModalResponse {
    Headless.swallowed("modal_window", ["title": window.title, "answered": "abort"])
    return .abort
  }
}

/// Ends a headless Zeno that has a window on the person's screen, which none should ever have.
///
/// Asks the window server rather than AppKit, so it also catches a window shown by a method
/// nobody thought to replace. On a queue of its own, because an open menu holds the main thread.
enum HeadlessWatch {
  private static let queue = DispatchQueue(label: "zeno.headless.watch", qos: .userInitiated)
  nonisolated(unsafe) private static var timer: DispatchSourceTimer?

  static func start() {
    let timer = DispatchSource.makeTimerSource(queue: queue)
    timer.schedule(deadline: .now() + 0.2, repeating: 1)
    timer.setEventHandler {
      let shown = windowsOnScreen()
      guard !shown.isEmpty else { return }
      Core.error(
        "headless.window_shown",
        [
          "windows": shown.joined(separator: "; "),
          "impact": "this headless Zeno ended itself, because a window of its own reached the "
            + "person's screen",
          "check": "which AppKit call showed it, and replace that call in HeadlessIntercepts",
        ])
      FileHandle.standardError.write(
        Data("zeno: a headless window reached the screen, so this Zeno ended itself\n".utf8))
      _exit(70)
    }
    self.timer = timer
    timer.resume()
  }

  /// This process's windows on screen, as the window server lists them. It needs no permission:
  /// only their titles would.
  static func windowsOnScreen() -> [String] {
    let listed =
      CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]]
    return (listed ?? []).filter {
      $0[kCGWindowOwnerPID as String] as? Int32 == ProcessInfo.processInfo.processIdentifier
    }.map { window in
      let layer = window[kCGWindowLayer as String] as? Int ?? 0
      return "window \(window[kCGWindowNumber as String] ?? "?") on layer \(layer)"
    }
  }
}
