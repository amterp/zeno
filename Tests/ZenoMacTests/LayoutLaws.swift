import AppKit

@testable import ZenoMac

/// Coarse laws a composed window keeps in every state it can show, checked against the views
/// themselves rather than against the arithmetic that placed them.
///
/// Each law is something a person would call broken on sight: a header under the traffic lights,
/// two labels drawn over each other, a word cut off mid-glyph, a ring around the wrong
/// place. None of them says where anything should be, so a deliberate change to spacing or order
/// leaves them alone; what they catch is a state the layout code never meant to reach.
@MainActor
enum LayoutLaws {
  struct Violation: CustomStringConvertible {
    let law: String
    let detail: String
    var description: String { "\(law): \(detail)" }
  }

  /// How far two frames may disagree before it counts, for frames that land on half points.
  nonisolated static let slackPoints: CGFloat = 0.5

  /// Every law, over everything drawn inside `root`, which should be a window's content view.
  /// `marks` is the view each of the overlay layer's rings marks, in the order they are drawn.
  static func violations(in root: NSView, marks: [NSView] = []) -> [Violation] {
    containment(in: root, marks: marks) + nonOverlap(in: root) + truncation(in: root)
  }

  // MARK: Containment

  /// Headers stay inside their pane and the window, and what a header draws stays inside it. The
  /// overlay layer's cards stay inside the window. Each ring does too, close around the view it
  /// marks and never over it, except where that view reaches the window's edge.
  static func containment(in root: NSView, marks: [NSView] = []) -> [Violation] {
    var found: [Violation] = []
    for header in shown(PaneHeaderView.self, in: root) {
      let frame = root.convert(header.bounds, from: header)
      if !within(frame, root.bounds) {
        found.append(.init(law: "containment", detail: "header \(frame) leaves the window"))
      }
      if let chrome = ancestor(PaneChrome.self, of: header) {
        let pane = root.convert(chrome.bounds, from: chrome)
        if !within(frame, pane) {
          found.append(.init(law: "containment", detail: "header \(frame) leaves its pane \(pane)"))
        }
      }
      for part in drawnParts(of: header) where !within(part.frame, header.bounds) {
        found.append(
          .init(
            law: "containment",
            detail: "\(describe(part)) \(part.frame) leaves its header \(header.bounds)"))
      }
    }
    for host in shown(OverlayHostView.self, in: root) {
      let window = root.convert(root.bounds, to: host)
      let backdrop = host.backdrop
      if backdrop.halos.count != marks.count {
        found.append(
          .init(
            law: "containment",
            detail: "\(backdrop.halos.count) rings drawn for \(marks.count) marked views"))
      }
      for (index, (halo, mark)) in zip(backdrop.halos, marks).enumerated() {
        let target = host.convert(mark.bounds, from: mark)
        let strokes = [halo.rim] + (halo.backing.isHidden ? [] : [halo.backing])
        for stroke in strokes {
          guard let path = stroke.path else {
            found.append(.init(law: "containment", detail: "ring \(index) has no path"))
            continue
          }
          let drawn = path.boundingBoxOfPath.insetBy(
            dx: -stroke.lineWidth / 2, dy: -stroke.lineWidth / 2)
          let inner = path.boundingBoxOfPath.insetBy(
            dx: stroke.lineWidth / 2, dy: stroke.lineWidth / 2)
          let widest = OverlayHaloLayer.contrastBackingWidthPt
          let kept = target.intersection(window.insetBy(dx: widest, dy: widest))
          if !within(drawn, window) || !within(kept, inner)
            || !within(drawn, target.insetBy(dx: -widest, dy: -widest))
          {
            found.append(
              .init(
                law: "containment",
                detail: "ring \(index) \(drawn) is not just outside \(target) in the window"))
          }
        }
      }
      for card in host.subviews.compactMap({ $0 as? OverlayCardChrome }) where !card.isHidden {
        if !within(card.frame, window) || !within(card.cardRect, window) {
          found.append(.init(law: "containment", detail: "card \(card.frame) leaves the window"))
        }
      }
    }
    return found
  }

  // MARK: Non-overlap

  /// What a header draws does not overlap, no header is under the traffic lights, and no table
  /// row is under a legacy scroller, which is opaque. The agent list shows no legacy scroller at
  /// all: one takes its width from every row, which the list is laid out not to give up.
  static func nonOverlap(in root: NSView) -> [Violation] {
    var found: [Violation] = []
    let controls = trafficLights(in: root)
    for header in shown(PaneHeaderView.self, in: root) {
      let parts = drawnParts(of: header)
      for (index, first) in parts.enumerated() {
        for second in parts.dropFirst(index + 1) where overlaps(first.frame, second.frame) {
          found.append(
            .init(
              law: "non-overlap",
              detail: "\(describe(first)) \(first.frame) and \(describe(second)) \(second.frame)"))
        }
      }
      let frame = root.convert(header.bounds, from: header)
      if let controls, overlaps(frame, controls) {
        found.append(
          .init(law: "non-overlap", detail: "header \(frame) under the traffic lights \(controls)"))
      }
    }
    for scroll in shown(NSScrollView.self, in: root) where scroll.scrollerStyle == .legacy {
      guard let scroller = scroll.verticalScroller, !scroller.isHiddenOrHasHiddenAncestor,
        scroller.frame.width > 0
      else { continue }
      let bar = scroll.convert(scroller.bounds, from: scroller)
      if ancestor(SidebarView.self, of: scroll) != nil {
        found.append(
          .init(law: "non-overlap", detail: "the agent list shows a legacy scroller \(bar)"))
      }
      guard let table = scroll.documentView as? NSTableView else { continue }
      for index in table.rows(in: table.visibleRect).asRange {
        guard let row = table.rowView(atRow: index, makeIfNecessary: false) else { continue }
        let frame = scroll.convert(row.bounds, from: row)
        if overlaps(frame, bar) {
          found.append(
            .init(
              law: "non-overlap", detail: "list row \(index) \(frame) under the scroller \(bar)"))
        }
      }
    }
    return found
  }

  // MARK: Truncation

  /// A one-line label too narrow for its text ends in an ellipsis rather than a cut glyph.
  ///
  /// AppKit draws an attributed string by its own paragraph style, so a run with none falls back
  /// to wrapping, which on one line clips, whatever the field's `lineBreakMode` says. A label set
  /// from a plain string carries the field's mode in the style it reads back with.
  static func truncation(in root: NSView) -> [Violation] {
    var found: [Violation] = []
    for label in shown(NSTextField.self, in: root) {
      guard !label.isEditable, label.frame.width > 0, !label.stringValue.isEmpty,
        label.cell?.wraps != true || label.maximumNumberOfLines == 1,
        label.fittingSize.width > label.frame.width + slackPoints
      else { continue }
      let text = label.attributedStringValue
      var modes: [NSLineBreakMode?] = []
      text.enumerateAttribute(.paragraphStyle, in: NSRange(location: 0, length: text.length)) {
        style, _, _ in modes.append((style as? NSParagraphStyle)?.lineBreakMode)
      }
      if let bad = modes.first(where: { !isTruncating($0) }) {
        found.append(
          .init(
            law: "truncation",
            detail:
              "\"\(label.stringValue)\" needs \(label.fittingSize.width)pt in \(label.frame.width)pt"
              + " and breaks by \(bad.map { String(describing: $0.rawValue) } ?? "no style")"))
      }
    }
    return found
  }

  private static func isTruncating(_ mode: NSLineBreakMode?) -> Bool {
    mode == .byTruncatingTail || mode == .byTruncatingMiddle || mode == .byTruncatingHead
  }

  // MARK: Reading the tree

  /// Every view of type `T` under `root` that is on screen and has a size.
  static func shown<T: NSView>(_: T.Type, in root: NSView) -> [T] {
    var found: [T] = []
    var queue = [root]
    while let view = queue.popLast() {
      guard !view.isHidden, view.alphaValue > 0 else { continue }
      if let match = view as? T, !view.bounds.isEmpty { found.append(match) }
      queue.append(contentsOf: view.subviews)
    }
    return found
  }

  /// The traffic lights' area in `root`, or nil when the window shows none.
  static func trafficLights(in root: NSView) -> CGRect? {
    guard let window = root.window else { return nil }
    let area = [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton]
      .compactMap { window.standardWindowButton($0) }
      .filter { !$0.isHiddenOrHasHiddenAncestor }
      .reduce(CGRect.null) { $0.union(root.convert($1.bounds, from: $1)) }
    return area.isNull ? nil : area
  }

  /// The views a header draws side by side: everything shown in it that takes room.
  private static func drawnParts(of header: NSView) -> [NSView] {
    header.subviews.filter { !$0.isHidden && $0.frame.width > 0 && $0.frame.height > 0 }
  }

  private static func ancestor<T: NSView>(_: T.Type, of view: NSView) -> T? {
    var next = view.superview
    while let current = next {
      if let match = current as? T { return match }
      next = current.superview
    }
    return nil
  }

  private static func describe(_ view: NSView) -> String {
    if let label = view as? NSTextField { return "\"\(label.stringValue)\"" }
    return String(describing: type(of: view))
  }

  static func within(_ inner: CGRect, _ outer: CGRect) -> Bool {
    outer.insetBy(dx: -slackPoints, dy: -slackPoints).contains(inner.standardized)
  }

  static func overlaps(_ a: CGRect, _ b: CGRect) -> Bool {
    let shared = a.intersection(b)
    return !shared.isNull && shared.width > slackPoints && shared.height > slackPoints
  }
}

// MARK: - Retained against fresh

/// The frames a tab view settled on, keyed by what each view draws rather than by its place in
/// the subview list, so a tree that reached the same state by another road compares equal.
struct SettledFrames {
  private(set) var frames: [String: CGRect] = [:]

  /// Everything shown inside `tabs`, in `root`'s coordinates, or only each pane's own frame.
  @MainActor
  init(of tabs: TabView, in root: NSView, panesOnly: Bool = false) {
    for chrome in LayoutLaws.shown(PaneChrome.self, in: tabs) {
      guard let key = chrome.key else { continue }
      let pane = "\(key.daemon)/\(key.pane)"
      record(pane, chrome, in: root)
      if panesOnly { continue }
      record("\(pane)/header", chrome.header, in: root)
      var seen: [String: Int] = [:]
      for part in chrome.header.subviews where !part.isHidden && !part.frame.isEmpty {
        let kind = String(describing: type(of: part))
        let index = seen[kind, default: 0]
        seen[kind] = index + 1
        record("\(pane)/header/\(kind)#\(index)", part, in: root)
      }
    }
    for (index, divider) in tabs.subviews.compactMap({ $0 as? DividerView })
      .filter({ !$0.isHidden }).enumerated()
    {
      record("divider#\(index)", divider, in: root)
    }
  }

  @MainActor
  private mutating func record(_ name: String, _ view: NSView, in root: NSView) {
    frames[name] = root.convert(view.bounds, from: view).standardized
  }

  /// Each view the two disagree on, by name.
  func differences(from other: SettledFrames) -> [String] {
    Set(frames.keys).union(other.frames.keys).sorted().compactMap { name in
      switch (frames[name], other.frames[name]) {
      case (let mine?, let theirs?) where Self.close(mine, theirs): return nil
      case (let mine, let theirs):
        return
          "\(name): \(mine.map { "\($0)" } ?? "absent") vs \(theirs.map { "\($0)" } ?? "absent")"
      }
    }
  }

  private static func close(_ a: CGRect, _ b: CGRect) -> Bool {
    let slack = LayoutLaws.slackPoints
    return abs(a.minX - b.minX) <= slack && abs(a.minY - b.minY) <= slack
      && abs(a.width - b.width) <= slack && abs(a.height - b.height) <= slack
  }
}

extension NSRange {
  fileprivate var asRange: Range<Int> { location..<(location + length) }
}
