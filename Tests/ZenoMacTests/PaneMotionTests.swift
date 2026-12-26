import AppKit
import Testing

@testable import ZenoMac

private func local(_ pane: String) -> PaneKey { PaneKey(daemon: "local", pane: pane) }

private func leaf(_ id: String) -> PaneTree {
  .pane(.init(daemon: "local", paneID: id, linkSocketPath: "/tmp/\(id).sock", bridgeRestarts: 0))
}

private func columns(_ first: String, _ second: String, _ ratio: CGFloat = 0.5) -> PaneTree {
  .split(axis: .columns, ratio: ratio, first: leaf(first), second: leaf(second))
}

private func float(_ id: String, x: CGFloat = 0.25) -> FloatingPane {
  FloatingPane(
    key: local(id), leaf: leaf(id), bounds: CGRect(x: x, y: 0.25, width: 0.5, height: 0.5),
    minimized: false)
}

private func running(_ action: String, on pane: String) -> Zeno_Request {
  var request = Zeno_Request()
  request.runAction.action = "core.\(action)"
  request.runAction.daemonID = "local"
  request.runAction.pane = pane
  return request
}

@MainActor
extension AnimationFixture {
  fileprivate func target(_ pane: String, in tree: PaneTree) -> CGRect {
    let index = tree.leaves.firstIndex { $0.key == local(pane) } ?? 0
    return tree.frames(in: tab.bounds).panes[index].frame
  }

  /// The pane a click at `point` in the tab reaches.
  fileprivate func pane(at point: CGPoint) -> String? {
    var view = tab.hitTest(tab.convert(point, to: tab.superview))
    while let candidate = view {
      if let chrome = candidate as? PaneChrome {
        return ["a", "b", "c"].first { tab.chrome(for: local($0)) === chrome } ?? "covered"
      }
      view = candidate.superview
    }
    return nil
  }

  /// Whether `front` is drawn over `back`.
  fileprivate func draws(_ front: NSView, over back: NSView) -> Bool {
    let order = tab.subviews
    guard let above = order.firstIndex(where: { $0 === front }),
      let below = order.firstIndex(where: { $0 === back })
    else { return false }
    return above > below
  }
}

/// Between where it started and where it goes, and at neither.
private func midway(_ drawn: CGRect, _ from: CGRect, _ to: CGRect) -> Bool {
  func within(_ value: CGFloat, _ start: CGFloat, _ end: CGFloat) -> Bool {
    value >= min(start, end) - 0.001 && value <= max(start, end) + 0.001
  }
  return drawn != from && drawn != to && within(drawn.minX, from.minX, to.minX)
    && within(drawn.minY, from.minY, to.minY) && within(drawn.maxX, from.maxX, to.maxX)
    && within(drawn.maxY, from.maxY, to.maxY)
}

@Suite("zooming a pane", .ownsTheSeam)
@MainActor
struct ZoomMotionTests {
  @Test("every way of asking for a zoom animates")
  func requests() {
    var set = Zeno_Request()
    set.zoomPane = Zeno_ZoomPane()
    #expect(PaneAnimationAction(set) == .rearrange())
    for action in ["zoom", "add_pane_to_zoom", "remove_pane_from_zoom", "unzoom_tab"] {
      #expect(PaneAnimationAction(running(action, on: "a")) == .rearrange(moved: local("a")))
    }
    #expect(PaneAnimationAction(running("copy_mode", on: "a")) == nil)
  }

  @Test("grows it over its neighbors, which stay drawn until it has covered them")
  func zoomCovers() throws {
    let fixture = AnimationFixture()
    let tiled = columns("a", "b")
    fixture.show(tiled)
    let from = fixture.target("a", in: tiled)
    let neighbor = try fixture.clip("b")
    let a = try #require(fixture.recordings["a"])
    let b = try #require(fixture.recordings["b"])
    a.frameSizes = []
    b.frameSizes = []

    fixture.perform(.rearrange()) {
      fixture.show(leaf("a"), zoomed: ["a"], covered: ["b"], keyboard: "a")
    }
    let clip = try fixture.clip("a")
    #expect(clip.frame == from)
    #expect(fixture.tab.chrome(for: local("a"))?.frame.size == fixture.tab.bounds.size)
    fixture.advance(by: 0.03)
    #expect(midway(clip.frame, from, fixture.tab.bounds))
    #expect(neighbor.superview === fixture.tab && !fixture.parked.contains(local("b")))
    #expect(fixture.draws(clip, over: neighbor))
    #expect(fixture.pane(at: CGPoint(x: 10, y: 300)) == "a")
    #expect(fixture.pane(at: CGPoint(x: 790, y: 300)) == nil, "a pane on its way out took a click")

    fixture.advance(by: 0.2)
    #expect(clip.frame == fixture.tab.bounds)
    #expect(fixture.parked == [local("b")])
    #expect(neighbor.superview == nil && fixture.departures.isEmpty)
    #expect(a.frameSizes.count == 1)
    #expect(b.frameSizes.isEmpty)
  }

  @Test(
    "covers the pane it was asked from, when that is not one of those zoomed",
    arguments: [PaneAnimationSettings.Style.push, .bloom])
  func zoomedFromOutside(style: PaneAnimationSettings.Style) throws {
    let fixture = AnimationFixture(style: style)
    fixture.show(
      .split(axis: .columns, ratio: 0.5, first: columns("a", "b"), second: leaf("c")),
      keyboard: "c")
    let outside = try fixture.clip("c")

    fixture.perform(.rearrange(moved: local("c"))) {
      fixture.show(columns("a", "b"), zoomed: ["a", "b"], covered: ["c"], keyboard: "a")
    }
    fixture.advance(by: 0.03)
    for pane in ["a", "b"] {
      #expect(try fixture.draws(fixture.clip(pane), over: outside))
    }

    fixture.advance(by: 0.2)
    #expect(outside.superview == nil && fixture.parked == [local("c")])
  }

  @Test("shrinks back over its neighbors, and resizes its terminal once, at the end")
  func unzoomUncovers() throws {
    let fixture = AnimationFixture()
    let tiled = columns("a", "b")
    fixture.show(tiled)
    fixture.show(leaf("a"), zoomed: ["a"], covered: ["b"])
    let a = try #require(fixture.recordings["a"])
    let b = try #require(fixture.recordings["b"])
    let full = a.frame.size
    a.frameSizes = []
    b.frameSizes = []

    fixture.perform(.rearrange()) { fixture.show(tiled) }
    let clip = try fixture.clip("a")
    #expect(clip.frame == fixture.tab.bounds)
    fixture.advance(by: 0.1)
    #expect(midway(clip.frame, fixture.tab.bounds, fixture.target("a", in: tiled)))
    #expect(a.frame.size == full && a.frameSizes.isEmpty)
    #expect(try fixture.draws(clip, over: fixture.clip("b")))
    #expect(try fixture.clip("b").frame == fixture.target("b", in: tiled))
    #expect(fixture.pane(at: CGPoint(x: 790, y: 300)) == "b")

    fixture.advance(by: 0.11)
    fixture.tab.layoutSubtreeIfNeeded()
    #expect(clip.frame == fixture.target("a", in: tiled))
    #expect(fixture.tab.chrome(for: local("a"))?.frame.size == clip.frame.size)
    fixture.tab.chrome(for: local("a"))?.layoutSubtreeIfNeeded()
    #expect(a.frameSizes.count == 1)
    #expect(b.frameSizes.isEmpty)
  }

  @Test("turns back from where it is drawn when unzoomed partway")
  func reverses() throws {
    let fixture = AnimationFixture()
    let tiled = columns("a", "b")
    fixture.show(tiled)
    fixture.perform(.rearrange()) {
      fixture.show(leaf("a"), zoomed: ["a"], covered: ["b"])
    }
    fixture.advance(by: 0.05)
    let drawn = try fixture.clip("a").frame
    let neighbor = try #require(fixture.tab.chrome(for: local("a")))

    fixture.perform(.rearrange()) { fixture.show(tiled) }
    #expect(try fixture.clip("a").frame == drawn)
    #expect(fixture.parked.isEmpty)
    #expect(fixture.tab.chrome(for: local("a")) === neighbor)
    fixture.advance(by: 0.21)
    fixture.tab.layoutSubtreeIfNeeded()
    for pane in ["a", "b"] {
      let clip = try fixture.clip(pane)
      #expect(clip.frame == fixture.target(pane, in: tiled))
      #expect(!clip.ignoresClicks)
      #expect(fixture.tab.chrome(for: local(pane))?.frame.size == clip.frame.size)
    }
    #expect(fixture.departures.isEmpty)
  }

  @Test(
    "fades the zoomed pane in as it grows, and its picture out as it shrinks",
    arguments: [true, false])
  func blooms(zooming: Bool) throws {
    let fixture = AnimationFixture(style: .bloom)
    func expectPartway(_ frame: CGRect) {
      let full = fixture.tab.bounds
      #expect(frame.width > full.width * 0.96 && frame.width < full.width)
      #expect(frame.height > full.height * 0.96 && frame.height < full.height)
      #expect(abs(frame.midX - full.midX) < 0.01 && abs(frame.midY - full.midY) < 0.01)
    }
    let tiled = columns("a", "b")
    let zoom = { fixture.show(leaf("a"), zoomed: ["a"], covered: ["b"]) }
    fixture.show(tiled)
    if zooming {
      fixture.perform(.rearrange(), zoom)
      let clip = try fixture.clip("a")
      #expect(clip.alphaValue == 0)
      fixture.advance(by: 0.05)
      #expect(clip.alphaValue > 0 && clip.alphaValue < 1)
      expectPartway(clip.frame)
      #expect(!fixture.parked.contains(local("b")))
      fixture.advance(by: 0.06)
      #expect(clip.alphaValue == 1 && clip.frame == fixture.tab.bounds)
      #expect(fixture.parked == [local("b")])
    } else {
      zoom()
      fixture.perform(.rearrange()) { fixture.show(tiled) }
      let picture = try #require(fixture.departures.first)
      #expect(picture.frame == fixture.tab.bounds && picture.alphaValue == 1)
      #expect(try fixture.clip("a").frame == fixture.target("a", in: tiled))
      fixture.advance(by: 0.05)
      #expect(picture.alphaValue < 1)
      expectPartway(picture.frame)
      fixture.advance(by: 0.06)
    }
    #expect(fixture.departures.isEmpty)
  }

  enum Interruption: CaseIterable { case tab, close, resize, reduceMotion, publish }

  @Test(
    "leaves nothing behind when something else happens partway", arguments: Interruption.allCases)
  func interrupted(by interruption: Interruption) throws {
    let fixture = AnimationFixture()
    fixture.show(columns("a", "b"))
    let zoomed = { fixture.show(leaf("a"), zoomed: ["a"], covered: ["b"]) }
    fixture.perform(.rearrange(), zoomed)
    fixture.advance(by: 0.05)
    switch interruption {
    case .tab: fixture.show(leaf("c"), tab: "another", covered: ["a", "b"])
    case .close: fixture.perform(.close(local("a"))) { fixture.show(leaf("b")) }
    case .resize:
      fixture.tab.setFrameSize(CGSize(width: 640, height: 480))
      fixture.tab.layoutSubtreeIfNeeded()
    case .reduceMotion:
      fixture.tab.reduceMotion = { true }
      fixture.tab.respectReduceMotion()
    case .publish:
      zoomed()
      #expect(try fixture.clip("a").frame != fixture.tab.bounds, "a publish cut the zoom short")
    }
    fixture.advance(by: 0.3)
    fixture.tab.layoutSubtreeIfNeeded()
    let clip = try fixture.clip(
      interruption == .tab ? "c" : interruption == .close ? "b" : "a")
    #expect(clip.frame == fixture.tab.bounds && !clip.ignoresClicks)
    #expect(clip.subviews.first?.frame.size == clip.frame.size)
    #expect(fixture.departures.isEmpty)
    #expect(fixture.tab.subviews.compactMap { $0 as? PaneClipView } == [clip])
  }
}

@Suite("floating a pane", .ownsTheSeam)
@MainActor
struct FloatMotionTests {
  @Test("opening, floating and tiling animate, and a drag of the float's own does not")
  func requests() {
    for action in ["new_floating_pane", "float_pane", "float_pane_in_window", "tile_pane"] {
      #expect(PaneAnimationAction(running(action, on: "a")) == .rearrange(moved: local("a")))
    }
    var request = Zeno_Request()
    request.setFloatingPane.daemonID = "local"
    request.setFloatingPane.paneID = "a"
    request.setFloatingPane.float = .init()
    #expect(PaneAnimationAction(request) == .rearrange(moved: local("a")))
    request.setFloatingPane.tile = .init()
    #expect(PaneAnimationAction(request) == .rearrange(moved: local("a")))
    request.setFloatingPane.bounds = .init()
    #expect(PaneAnimationAction(request) == nil)
    var opened = Zeno_Request()
    opened.splitPane.floating = .init()
    #expect(PaneAnimationAction(opened) == .rearrange())
  }

  @Test("a new one comes out of the left edge at the size it will keep")
  func opens() throws {
    let fixture = AnimationFixture()
    fixture.show(leaf("a"))
    fixture.perform(.rearrange()) { fixture.show(leaf("a"), floating: [float("b")]) }
    let clip = try fixture.clip("b")
    let target = float("b").frame(in: fixture.tab.bounds)
    #expect(clip.frame == CGRect(x: target.minX, y: target.minY, width: 0, height: target.height))
    fixture.advance(by: 0.05)
    #expect(clip.frame.minX == target.minX && clip.frame.width < target.width)
    #expect(clip.shadowView?.frame == clip.frame)
    #expect(clip.subviews.first?.frame.maxX == clip.frame.width, "its right edge leads")
    fixture.advance(by: 0.16)
    #expect(clip.frame == target)
    #expect(fixture.recordings["b"]?.frameSizes.count == 1)
  }

  @Test("a split pane travels from its place while its neighbor fills the gap")
  func floatsATile() throws {
    let fixture = AnimationFixture()
    let tiled = columns("a", "b")
    fixture.show(tiled)
    let a = try #require(fixture.recordings["a"])
    let b = try #require(fixture.recordings["b"])
    a.frameSizes = []
    b.frameSizes = []
    let floated = { fixture.show(leaf("a"), floating: [float("b")], keyboard: "b") }
    fixture.perform(.rearrange(moved: local("b")), floated)
    let neighbor = try fixture.clip("a")
    let clip = try fixture.clip("b")
    let goal = float("b").frame(in: fixture.tab.bounds)
    #expect(clip.frame == fixture.target("b", in: tiled))
    fixture.advance(by: 0.05)
    #expect(midway(clip.frame, fixture.target("b", in: tiled), goal))
    #expect(midway(neighbor.frame, fixture.target("a", in: tiled), fixture.tab.bounds))
    #expect(fixture.draws(clip, over: neighbor))

    let drawn = clip.frame
    fixture.perform(.rearrange(moved: local("b"))) { fixture.show(tiled) }
    #expect(clip.frame == drawn, "tiled again partway, it turns back from where it is")
    #expect(fixture.draws(clip, over: neighbor))
    fixture.advance(by: 0.21)
    fixture.tab.layoutSubtreeIfNeeded()
    #expect(clip.frame == fixture.target("b", in: tiled))
    #expect(clip.shadowView == nil && clip.layer?.backgroundColor == nil)
    #expect(a.frameSizes.count == 2 && b.frameSizes.count == 2, "one resize for each of two moves")
  }

  @Test("a tab switch partway lands a pane floating over the window, and drops the tab's")
  func tabSwitch() throws {
    let fixture = AnimationFixture()
    fixture.show(columns("a", "b"))
    fixture.perform(.rearrange(moved: local("b"))) {
      fixture.show(leaf("a"), over: [float("b")])
    }
    fixture.advance(by: 0.05)
    fixture.show(leaf("c"), tab: "another", over: [float("b")], covered: ["a"])
    #expect(try fixture.clip("b").frame == float("b").frame(in: fixture.tab.bounds))
    #expect(try fixture.clip("c").frame == fixture.tab.bounds)
    #expect(fixture.parked == [local("a")])
  }

  @Test("closing fades or slides its shadow away with it", arguments: [true, false])
  func closingTakesItsShadow(push: Bool) throws {
    let fixture = AnimationFixture(style: push ? .push : .bloom)
    fixture.show(leaf("a"), floating: [float("b")])
    fixture.perform(.close(local("b"))) { fixture.show(leaf("a")) }
    let picture = try #require(fixture.departures.first)
    let shadow = try #require(picture.shadowView)
    #expect(fixture.draws(picture, over: shadow))
    fixture.advance(by: 0.05)
    #expect(shadow.frame == picture.frame && shadow.alphaValue == picture.alphaValue)
    fixture.advance(by: 0.2)
    #expect(!fixture.tab.subviews.contains { $0 is PaneShadowView })
  }

  @Test("it fades in where it lands", arguments: [true, false])
  func blooms(fromTiles: Bool) throws {
    let fixture = AnimationFixture(style: .bloom)
    fixture.show(fromTiles ? columns("a", "b") : leaf("a"))
    fixture.perform(.rearrange(moved: local("b"))) {
      fixture.show(leaf("a"), floating: [float("b")])
    }
    let clip = try fixture.clip("b")
    let goal = float("b").frame(in: fixture.tab.bounds)
    #expect(clip.alphaValue == 0 && abs(clip.frame.midX - goal.midX) < 0.001)
    #expect(try fixture.clip("a").frame == fixture.tab.bounds)
    fixture.advance(by: 0.11)
    #expect(clip.alphaValue == 1 && clip.frame == goal)
  }
}

@Suite("moving a pane", .ownsTheSeam)
@MainActor
struct MoveMotionTests {
  @Test("a drop, a menu item and a chord all animate the pane they move")
  func requests() {
    var request = Zeno_Request()
    request.arrangePane.daemonID = "local"
    request.arrangePane.paneID = "a"
    request.arrangePane.ontoPaneID = "b"
    #expect(PaneAnimationAction(request) == .rearrange(moved: local("a")))
    request.arrangePane.side = "up"
    #expect(PaneAnimationAction(request) == .rearrange(moved: local("a"), side: .up))
  }

  private func three(_ first: String, _ second: String, _ third: String) -> PaneTree {
    .split(
      axis: .columns, ratio: 0.5, first: leaf(first),
      second: .split(
        axis: .rows, ratio: 0.5, first: leaf(second), second: leaf(third)))
  }

  @Test("every pane slides to its new place, the moved one on top")
  func slides() throws {
    let fixture = AnimationFixture()
    let old = three("a", "b", "c")
    let new = three("c", "a", "b")
    fixture.show(old)
    for recording in fixture.recordings.values { recording.frameSizes = [] }
    fixture.perform(.rearrange(moved: local("a"), side: .up)) { fixture.show(new) }
    fixture.advance(by: 0.05)
    for pane in ["a", "b", "c"] {
      #expect(
        try midway(
          fixture.clip(pane).frame, fixture.target(pane, in: old), fixture.target(pane, in: new)))
    }
    #expect(try fixture.draws(fixture.clip("a"), over: fixture.clip("b")))
    #expect(try fixture.draws(fixture.clip("a"), over: fixture.clip("c")))
    let drawn = try fixture.clip("a").frame
    #expect(fixture.pane(at: CGPoint(x: drawn.midX, y: drawn.midY)) == "a")

    fixture.perform(.rearrange(moved: local("a"), side: .left)) { fixture.show(old) }
    #expect(try fixture.clip("a").frame == drawn)
    fixture.advance(by: 0.21)
    for pane in ["a", "b", "c"] {
      #expect(try fixture.clip(pane).frame == fixture.target(pane, in: old))
      #expect(fixture.recordings[pane]?.frameSizes.count ?? 0 <= 2)
    }
  }

  @Test("the moved pane fades in at its new place, over a finished layout")
  func blooms() throws {
    let fixture = AnimationFixture(style: .bloom)
    let new = columns("b", "a", 0.3)
    fixture.show(columns("a", "b", 0.3))
    fixture.perform(.rearrange(moved: local("a"), side: .right)) { fixture.show(new) }
    let clip = try fixture.clip("a")
    #expect(clip.alphaValue == 0)
    #expect(try fixture.clip("b").frame == fixture.target("b", in: new))
    #expect(try fixture.clip("b").alphaValue == 1)
    fixture.advance(by: 0.11)
    #expect(clip.alphaValue == 1 && clip.frame == fixture.target("a", in: new))
  }

  @Test("a pane from another tab opens as a split does")
  func arrives() throws {
    let fixture = AnimationFixture()
    fixture.show(leaf("a"))
    fixture.perform(.rearrange(moved: local("b"), side: .right)) {
      fixture.show(columns("a", "b"))
    }
    let clip = try fixture.clip("b")
    #expect(clip.frame.width == 0 && clip.frame.minX == fixture.tab.bounds.maxX)
    fixture.advance(by: 0.21)
    #expect(clip.frame == fixture.target("b", in: columns("a", "b")))
  }

  @Test("instant and Reduce Motion put every pane in place at once", arguments: [true, false])
  func immediate(instant: Bool) throws {
    let fixture = AnimationFixture(style: instant ? .instant : .push)
    if !instant { fixture.tab.reduceMotion = { true } }
    fixture.show(columns("a", "b"))
    let moved = columns("b", "a")
    fixture.perform(.rearrange(moved: local("a"))) { fixture.show(moved) }
    #expect(try fixture.clip("a").frame == fixture.target("a", in: moved))
    fixture.perform(.rearrange(moved: local("a"))) {
      fixture.show(leaf("b"), floating: [float("a")])
    }
    #expect(try fixture.clip("a").frame == float("a").frame(in: fixture.tab.bounds))
    fixture.perform(.rearrange()) {
      fixture.show(leaf("b"), zoomed: ["b"], covered: ["a"])
    }
    #expect(try fixture.clip("b").frame == fixture.tab.bounds)
    #expect(fixture.departures.isEmpty && fixture.parked == [local("a")])
  }
}
