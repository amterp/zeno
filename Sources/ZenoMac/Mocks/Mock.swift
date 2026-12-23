#if DEBUG
  import AppKit

  /// A piece of the window that can be drawn in several looks while a person chooses one
  /// (docs/mocks.md). Debug builds only.
  ///
  /// The shipping code asks `look` which one to draw, and nil means its own. The variants are
  /// drawn by code that could ship, so choosing one means making it the default and deleting the
  /// rest, never drawing it again.
  @MainActor
  final class Mock<Look>: MockChoices {
    struct Variant {
      let title: String
      let about: String
      /// Nil for what Zeno ships.
      let look: Look?
    }

    let name: String
    let variants: [Variant]
    let countName: String?
    private(set) var count: Int
    let counts: ClosedRange<Int>
    private let redraw: (NSView) -> Void
    private let area: (NSView) -> CGRect?
    private(set) var chosen = 0

    var look: Look? { variants[chosen].look }

    /// `redraw` is handed each view of each window when another variant is chosen. `area` says
    /// where in a view the piece is drawn, or nil for a view that does not draw it. With a
    /// `countName`, the panel also has a counter that the looks may read, from `counts`.
    init(
      _ name: String, variants: [Variant], countName: String? = nil,
      counts: ClosedRange<Int> = 1...1, count: Int = 1, redraw: @escaping (NSView) -> Void,
      area: @escaping (NSView) -> CGRect?
    ) {
      self.name = name
      self.variants = variants
      self.countName = countName
      self.counts = counts
      self.count = count
      self.redraw = redraw
      self.area = area
    }

    func place() -> (window: NSWindow, areaPt: CGRect)? {
      for window in NSApp.windows where window.isVisible {
        guard let content = window.contentView, let frame = content.superview else { continue }
        var found: CGRect?
        visit(content) { view in
          guard let area = area(view) else { return }
          var rect = frame.convert(area, from: view)
          if !frame.isFlipped { rect.origin.y = frame.bounds.height - rect.maxY }
          found = found.map { $0.union(rect) } ?? rect
        }
        if let found { return (window, found.intersection(frame.bounds)) }
      }
      return nil
    }

    var choices: [(title: String, about: String)] { variants.map { ($0.title, $0.about) } }

    func choose(_ index: Int) {
      guard variants.indices.contains(index) else { return }
      chosen = index
      redrawAll()
    }

    func setCount(_ wanted: Int) {
      count = min(max(wanted, counts.lowerBound), counts.upperBound)
      redrawAll()
    }

    private func redrawAll() {
      for window in NSApp.windows {
        if let content = window.contentView { visit(content, redraw) }
      }
    }

    private func visit(_ view: NSView, _ body: (NSView) -> Void) {
      body(view)
      for child in view.subviews { visit(child, body) }
    }
  }

  /// A mock with its look's type left out, for the controls.
  @MainActor
  protocol MockChoices: AnyObject {
    var name: String { get }
    var choices: [(title: String, about: String)] { get }
    var chosen: Int { get }
    func choose(_ index: Int)
    /// What the panel's counter counts, or nil for a mock without one.
    var countName: String? { get }
    var counts: ClosedRange<Int> { get }
    var count: Int { get }
    func setCount(_ wanted: Int)
    /// The window the piece is drawn in and where, from the window's top left corner, or nil
    /// while none draws it.
    func place() -> (window: NSWindow, areaPt: CGRect)?
  }

  /// Every mock open for a decision. `./dev --mock <name>` finds one here, and its sample panes in
  /// `tools/mocks/<name>/`.
  @MainActor
  enum Mocks {
    static let all: [any MockChoices] = [halo, progress]
  }
#endif
