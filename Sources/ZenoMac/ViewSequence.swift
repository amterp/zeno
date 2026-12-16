import os

/// Which view the core published last, so that one with a newer view behind it is not applied.
///
/// Every event the core sends becomes its own task on the main actor, in order. A view is the
/// whole window rather than a change to it, so applying one that a newer one has replaced does
/// nothing but cost the main thread - except where it differs from the window it replaced in a
/// pane's `bridge_restarts`, which is a surface torn down and a bridge started for a number the
/// core has already moved past. A window whose main thread had fallen minutes behind did that
/// once for every number, each new bridge taking the pane from the last, and freed a surface at
/// the moment that hung it (docs/observations/libghostty-9f9b8d1d.md, section 15).
///
/// A conversation update needs the preceding view to mount its pane, so a later view can only
/// replace it before such an update arrives.
///
/// Counted per window. A window's view says nothing about another's, so a view for one window
/// arriving behind a view for another replaces nothing.
final class ViewSequence: Sendable {
  final class View: Sendable {
    private let replaced = OSAllocatedUnfairLock(initialState: false)

    var shouldApply: Bool { replaced.withLock { !$0 } }

    fileprivate func replace() {
      replaced.withLock { $0 = true }
    }
  }

  private let replaceable = OSAllocatedUnfairLock(initialState: [String: View]())

  func next(for window: String) -> View {
    let view = View()
    replaceable.withLock { $0.updateValue(view, forKey: window)?.replace() }
    return view
  }

  func preserve(for window: String) {
    replaceable.withLock { _ = $0.removeValue(forKey: window) }
  }
}
