import AppKit
import WebKit

/// The numeric keypad's Enter, which is Return wherever Zeno itself reads the key.
///
/// AppKit gives the two keys different characters, so a chord or a view that looks for Return
/// misses the keypad's. A press that stands for Return is made one before any window sees it, and
/// again for the menu bar where the keyboard is in a terminal or a page, which get the key that was
/// pressed. Whether it stands for Return is the core's to say: it knows every chord.
public enum KeypadEnter {
  typealias Place = Zeno_ReadKeypadEnter.OneOf_Place

  static let keyCode: UInt16 = 0x4C

  /// What holds the keyboard. Settable so a test can say without a key window.
  @MainActor static var keyboard: () -> NSResponder? = {
    (Headless.isOn ? HeadlessScreen.shared.key : NSApp.keyWindow)?.firstResponder
  }

  /// Makes the keypad's Enter a Return for every window of the app.
  @MainActor
  public static func install() {
    NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
      guard event.keyCode == keyCode else { return event }
      let place = MainActor.assumeIsolated { placeOfAView(holding: keyboard()) }
      return place.flatMap { asReturn(event, at: $0) } ?? event
    }
  }

  /// `event` as `responder`, which has the keyboard, is to get it.
  @MainActor
  static func read(_ event: NSEvent, by responder: NSResponder?) -> NSEvent {
    placeOfAView(holding: responder).flatMap { asReturn(event, at: $0) } ?? event
  }

  /// `event` as a Return for the menu bar, which gets a key before what holds the keyboard.
  static func asReturnForMenu(_ event: NSEvent) -> NSEvent? {
    guard event.keyCode == keyCode else { return nil }
    return asReturn(event, at: MainActor.assumeIsolated { place(of: keyboard()) })
  }

  private static func standsForReturn(_ event: NSEvent, at place: Place) -> Bool {
    Core.keypadEnterIsReturn(event.zenoKeyEvent(action: "press", isComposing: false), at: place)
  }

  /// `event` as a Return with the same modifiers, or nil when it is another key or belongs to
  /// something bound to the keypad's Enter itself.
  private static func asReturn(_ event: NSEvent, at place: Place) -> NSEvent? {
    guard event.type == .keyDown, event.keyCode == keyCode, standsForReturn(event, at: place)
    else { return nil }
    return NSEvent.keyEvent(
      with: .keyDown, location: event.locationInWindow,
      modifierFlags: event.modifierFlags.subtracting([.numericPad, .function]),
      timestamp: event.timestamp, windowNumber: event.windowNumber, context: nil,
      characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: event.isARepeat,
      keyCode: 0x24)
  }

  /// Where `responder` is, when it is one of Zeno's own views. Nil for a terminal or a page, which
  /// may tell the two keys apart, and while an input method composes, which may too. Also nil for a
  /// canvas that has no page yet: the page can get the keyboard before the key is up, and the core
  /// knows the release of a key it took by which key it is.
  @MainActor
  private static func placeOfAView(holding responder: NSResponder?) -> Place? {
    if (responder as? NSTextInputClient)?.hasMarkedText() == true { return nil }
    guard !(responder is SurfaceView), !isInAPage(responder) else { return nil }
    let place = place(of: responder)
    if case .canvas(let target) = place, !target.inAddressField { return nil }
    return place
  }

  @MainActor
  static func place(of responder: NSResponder?) -> Place {
    if let surface = responder as? SurfaceView {
      // Copy mode takes every key before the pane does.
      if surface.isCopyModeActive { return .view(.init()) }
      return surface.quickTerminal.map { .quickTerminal($0.presentation) } ?? .terminal(true)
    }
    for view in viewAndItsSuperviews(responder) {
      if let canvas = view as? CanvasView {
        return .canvas(
          .with {
            $0.daemonID = canvas.pane.daemon
            $0.paneID = canvas.pane.pane
            $0.inAddressField = canvas.isEditingAddress
          })
      }
      if let reader = view as? any ReadsActions {
        return .view(.with { $0.actions = reader.actionsRead })
      }
    }
    return .view(.with { $0.actions = (responder as? KeyboardWindow)?.actionsRead() ?? [] })
  }

  @MainActor
  private static func isInAPage(_ responder: NSResponder?) -> Bool {
    viewAndItsSuperviews(responder).contains { $0 is WKWebView }
  }

  /// Innermost first, and empty when `responder` is no view.
  @MainActor
  private static func viewAndItsSuperviews(_ responder: NSResponder?) -> [NSView] {
    guard let view = responder as? NSView else { return [] }
    return Array(sequence(first: view, next: { $0.superview }))
  }
}

/// A view that reads the chords of actions which are no menu's (`Core.Binding.inTextField`),
/// wherever in it the keyboard is.
@MainActor
protocol ReadsActions: NSView {
  var actionsRead: [String] { get }
}
