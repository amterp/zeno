import AppKit
import WebKit

/// When a half-typed numbered chord is over, decided from the keyboard alone.
///
/// ⌘2 names a tab and the press after it names a pane inside it, and the core takes the first
/// press back on anything that changes something - a keystroke, a click, another chord. What
/// that rule cannot cover is somebody who does nothing at all: ⌘2, let go, walk away. Until this
/// existed the window sat waiting for a second press with its numbers moved, and the only way
/// out was to go and click on something.
///
/// Letting go of the modifier is what a hand means by "that was the whole gesture", and only a
/// shell can see it - the core is handed requests and never a keyboard. So the watching happens
/// here and what it concludes goes back in Zeno's own vocabulary, as `EndNumberedChord`.
///
/// Pure, and separate from the window for the reason `SidebarModel` is separate from the
/// sidebar: a decision made inside `flagsChanged` is a decision no test can reach, and this one
/// has a rebound-keymap case nobody would find by driving the app.
public enum NumberedChord {
  /// The modifiers every numbered chord shares, and so the ones whose release ends a sequence.
  ///
  /// Read off the bindings rather than assumed to be ⌘, because `numbered_chord_1 = "ctrl+1"` is a
  /// thing a config file may say. The intersection rather than the union: releasing ⇧ while
  /// still holding ⌘ has not ended anything, and only a modifier that every remaining press
  /// needs can be the one that says the hand is finished.
  ///
  /// Empty when the nine are unbound, when they carry no modifier, or when they disagree about
  /// which one - and an empty answer means [`ends`] never fires, leaving the chord to end the
  /// way it always has. That is the safe direction: a chord that outlives the gesture costs a
  /// press, and one that ends early costs the gesture.
  public static func modifiers(_ bindings: [Core.Binding]) -> NSEvent.ModifierFlags {
    let numbered = bindings.filter { $0.action.hasPrefix(place) && !$0.key.isEmpty }
    guard let first = numbered.first else { return [] }
    return numbered.dropFirst().reduce(menuModifiers(first.modifiers)) { shared, binding in
      shared.intersection(menuModifiers(binding.modifiers))
    }
  }

  /// Whether letting go of these leaves a gesture that was still being typed.
  ///
  /// `held` is what the keyboard reports now, after the release. A window not in the middle of
  /// a chord answers false whatever the hand is doing, so ⌘C costs nothing.
  public static func ends(
    numbering: Roster.Numbering, held: NSEvent.ModifierFlags, chord: NSEvent.ModifierFlags
  ) -> Bool {
    guard numbering.isHalfTyped, !chord.isEmpty else { return false }
    return !held.intersection(.deviceIndependentFlagsMask).contains(chord)
  }

  /// What the nine actions are called, `numbered_chord_1` to `numbered_chord_9`, which is the one
  /// place this shell reads that name.
  static func action(for press: Int) -> String { "\(place)\(press)" }

  private static let place = "numbered_chord_"
}

/// The window, with the modifiers it is being held with reported as they move, and the mouse's
/// back and forward buttons taken before any view sees them.
///
/// A subclass for what only the window can see whole. Modifier events are not key equivalents
/// and no menu item can carry one, so the only way to see ⌘ come up is to sit in the responder
/// chain - and the window is the end of every chain in it, which a view is not: the first
/// responder here is a pane's surface, the agent list, or a find field depending on where you
/// last clicked, and three overrides that had to agree would be three chances to disagree. The
/// two buttons are the same shape: they mean the same thing over a pane, the agent list or a
/// divider, and every event passes through here first.
///
/// Deliberately *not* gated on a pane being typeable, unlike `SurfaceView`'s key handling. A
/// gesture begun in a pane that never came up still has to be able to end.
public final class KeyboardWindow: NSWindow {
  /// Called with the modifiers still held, every time the set of them changes.
  public var onModifiersChanged: ((NSEvent.ModifierFlags) -> Void)?

  /// Called with `true` for the forward button and `false` for back, as each is pressed.
  public var onHistoryButton: ((Bool) -> Void)?

  /// Offered every key press before any view, and the press goes no further when it answers
  /// true: what a chord means in a whole view of Zeno's, wherever in it the keyboard is.
  public var onKeyDown: ((NSEvent) -> Bool)?

  /// The actions whose chords `onKeyDown` takes now (`ReadsActions`).
  var actionsRead: @MainActor () -> [String] = { [] }

  public override func flagsChanged(with event: NSEvent) {
    super.flagsChanged(with: event)
    onModifiersChanged?(event.modifierFlags)
  }

  private var handled: NSEvent?
  fileprivate var isGivingKeyboard = false

  /// Refuses the keyboard to a web page that asks for it by itself, which WebKit does when the
  /// page focuses a field: somebody may be typing in another pane. A page that still loads behind
  /// the one it replaces asks too, and AppKit would take the keyboard from its holder before that
  /// page's view refused it. Only a click on the page, a key in this window and Zeno itself, by
  /// `giveKeyboard(to:)`, put it in a page. So may VoiceOver, whose request looks like the page's.
  public override func makeFirstResponder(_ responder: NSResponder?) -> Bool {
    if let page = responder as? WKWebView,
      (firstResponder as? NSView)?.isDescendant(of: page) != true
    {
      let isMeant =
        isGivingKeyboard || isHandlingInput(for: page) || NSWorkspace.shared.isVoiceOverEnabled
      guard page.acceptsFirstResponder, isMeant else { return false }
    }
    return super.makeFirstResponder(responder)
  }

  private func isHandlingInput(for page: WKWebView) -> Bool {
    switch handled?.type {
    case .keyDown, .keyUp: true
    case .leftMouseDown, .rightMouseDown, .otherMouseDown:
      handled.flatMap(view(under:))?.isDescendant(of: page) == true
    default: false
    }
  }

  private func view(under event: NSEvent) -> NSView? {
    guard let root = contentView else { return nil }
    let point = root.superview?.convert(event.locationInWindow, from: nil) ?? event.locationInWindow
    return root.hitTest(point)
  }

  /// Takes the two buttons even over a program that asked for the mouse. No program in a pane
  /// hears them anyway - a pane's daemon is told only about the first three, which is all a
  /// terminal reports - so the history costs nothing, and no program can take it from you.
  ///
  /// On the press, and the release is swallowed with it, so no view sees half a click.
  public override func sendEvent(_ event: NSEvent) {
    let outer = handled
    handled = event
    defer { handled = outer }
    if event.type == .keyDown, onKeyDown?(event) == true { return }
    if event.type == .keyDown || event.type == .keyUp,
      let canvas = Self.canvas(containing: firstResponder as? NSView),
      canvas.sendKey?(event) == false
    {
      return
    }
    if takeDocumentClick(event) { return }
    guard let forward = Self.historyDirection(for: event) else {
      super.sendEvent(event)
      return
    }
    if event.type == .otherMouseDown {
      onHistoryButton?(forward)
    }
  }

  private func takeDocumentClick(_ event: NSEvent) -> Bool {
    guard event.type == .leftMouseDown || event.type == .rightMouseDown else { return false }
    var current = view(under: event)
    while let view = current {
      if view is CanvasView || view is ConversationPaneView, let content = view as? PaneContent {
        content.onClick?()
        guard event.type == .rightMouseDown || event.modifierFlags.contains(.control) else {
          return false
        }
        if let canvas = view as? CanvasView, canvas.pageTakesContextMenu { return false }
        if let menu = content.onMenu?() { NSMenu.popUpContextMenu(menu, with: event, for: view) }
        return true
      }
      current = view.superview
    }
    return false
  }

  private static func canvas(containing view: NSView?) -> CanvasView? {
    var current = view
    while let view = current {
      if let canvas = view as? CanvasView { return canvas }
      current = view.superview
    }
    return nil
  }

  /// Whether this event is the mouse's back or forward button, and which: `true` for forward.
  ///
  /// AppKit numbers them 3 and 4, as Ghostty's app does (`MouseButton(fromNSEventButtonNumber:)`).
  public static func historyDirection(for event: NSEvent) -> Bool? {
    guard event.type == .otherMouseDown || event.type == .otherMouseUp else { return nil }
    switch event.buttonNumber {
    case 3: return false
    case 4: return true
    default: return nil
    }
  }
}

extension NSWindow {
  /// Puts the keyboard in `view`, which may be a web page.
  @discardableResult
  func giveKeyboard(to view: NSView) -> Bool {
    guard let window = self as? KeyboardWindow else { return makeFirstResponder(view) }
    let wasGiving = window.isGivingKeyboard
    window.isGivingKeyboard = true
    defer { window.isGivingKeyboard = wasGiving }
    return window.makeFirstResponder(view)
  }
}
