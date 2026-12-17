import AppKit
import ZenoRenderer

// A link rule's card under the pointer (Fencil `programmable-link-rules`).
//
// The renderer says which rule's match is under the pointer and nothing else: no cell range, and
// no word when the text under a still pointer is replaced. So each hover gets a handle that binds
// the surface, the rule revision, what the renderer reported at the sampled point and the grid it
// reported it in, and the handle ends the moment any of those may have changed. A card never
// outlives the text it describes, and a Cmd-click on a pinned card's match is only ever followed
// through the card's own button, after checking the handle again.

/// What the renderer reports at one point of a surface, copied out of it so nothing of the
/// renderer's is held between callbacks.
struct LinkMatchSample: Equatable {
  var match: CustomLinkMatch?
  var grid: Grid?

  /// The parts of a surface's grid that move what is under a still point.
  struct Grid: Equatable {
    var cols: UInt16
    var rows: UInt16
    var viewportTopRow: UInt64
    var totalRows: UInt64
    var rowsTrimmed: UInt64
    var alternateScreen: Bool

    init(_ info: CopyGridInfo) {
      cols = info.cols
      rows = info.rows
      viewportTopRow = info.viewportTopRow
      totalRows = info.totalRows
      rowsTrimmed = info.rowsTrimmed
      alternateScreen = info.isAlternateScreen
    }
  }

  init(match: CustomLinkMatch?, grid: CopyGridInfo?) {
    self.match = match
    self.grid = grid.map(Grid.init)
  }
}

@MainActor
final class LinkMatchTracker {
  struct Live: Equatable {
    let handle: String
    let pane: PaneKey
    let rule: Zeno_TerminalLinkRule
    /// The renderer's rule revision at the hover, which a re-registration moves.
    let rendererRevision: UInt64
    /// Where the pointer was, in the surface's own points from its top left.
    let point: NSPoint
    let sample: LinkMatchSample
    var pinned = false

    var match: CustomLinkMatch? { sample.match }
  }

  private(set) var live: Live?

  /// Sends a change to the core, and says whether it took it. A refusal leaves nothing live.
  var report: (Zeno_LinkMatchOverlay) -> Bool = { Core.linkMatchOverlay($0) }
  /// Called after every start, pin and end, so the window can redraw what depends on them.
  var onChange: () -> Void = {}

  private let serial: UInt64
  private var count: UInt64 = 0

  private static var trackers: UInt64 = 0
  private static var registry: [String: Weak] = [:]

  private struct Weak {
    weak var tracker: LinkMatchTracker?
  }

  init() {
    Self.trackers += 1
    serial = Self.trackers
  }

  /// The tracker holding `handle` live, from any window.
  static func holding(_ handle: String) -> LinkMatchTracker? {
    guard let tracker = registry[handle]?.tracker, tracker.live?.handle == handle else {
      registry[handle] = nil
      return nil
    }
    return tracker
  }

  /// The view whose surface holds the match, which answers where its anchor is and follows it.
  weak var owner: LinkMatchOwner?

  /// A hover over a match of `rule`. Keeps the live handle when it is the same match at the same
  /// sample, and otherwise ends it and starts another. False when the core would not draw the
  /// card, which leaves the caller to show the rule's line preview instead.
  @discardableResult
  func hovered(
    _ match: CustomLinkMatch, rule: Zeno_TerminalLinkRule, revision: UInt64,
    rendererRevision: UInt64, pane: PaneKey, at point: NSPoint, sample: LinkMatchSample
  ) -> Bool {
    if let live, live.match == match, live.rule == rule, live.pane == pane,
      live.rendererRevision == rendererRevision, live.sample.grid == sample.grid
    {
      return true
    }
    if let live, live.pinned { return true }
    end(.left)
    count += 1
    let handle = "lm-\(serial)-\(count)"
    var started = Zeno_LinkMatchStarted()
    started.daemonID = pane.daemon
    started.paneID = pane.pane
    started.revision = revision
    started.rule = rule.label
    started.matched.text = match.textBytes
    started.matched.captures = match.captureBytes.prefix(9).map { bytes in
      var capture = Zeno_ExpandLinkPreview.Capture()
      if let bytes { capture.value = bytes }
      return capture
    }
    var change = Zeno_LinkMatchOverlay()
    change.handle = handle
    change.started = started
    guard report(change) else { return false }
    live = Live(
      handle: handle, pane: pane, rule: rule, rendererRevision: rendererRevision, point: point,
      sample: sample)
    Self.registry[handle] = Weak(tracker: self)
    onChange()
    return true
  }

  /// The pointer left the match. A pinned card stays while the pointer crosses to it.
  func pointerLeft() {
    guard let live, !live.pinned else { return }
    end(.left)
  }

  /// A Cmd-click on `match`: pins its card when the rule pins and the click is on the live match.
  /// True when the click is the card's, so the link is not followed here.
  func clicked(_ match: CustomLinkMatch) -> Bool {
    guard var live, live.rule.pin, live.match == match else { return false }
    if live.pinned { return true }
    var change = Zeno_LinkMatchOverlay()
    change.handle = live.handle
    change.pinned = Zeno_LinkMatchPinned()
    guard report(change) else { return false }
    live.pinned = true
    self.live = live
    onChange()
    return true
  }

  /// Compares what the renderer reports now at the live point with what it reported at the
  /// hover, and ends the handle with the reason when they differ. True while it is still live.
  @discardableResult
  func revalidate(_ now: LinkMatchSample, rendererRevision: UInt64) -> Bool {
    guard let live else { return false }
    if let reason = Self.reason(
      from: live.sample, to: now, rendererRevision: rendererRevision,
      was: live.rendererRevision)
    {
      end(reason)
      return false
    }
    return true
  }

  /// Why a match sampled as `before` no longer holds as `after`, or nil when it still does.
  static func reason(
    from before: LinkMatchSample, to after: LinkMatchSample, rendererRevision: UInt64,
    was: UInt64
  ) -> Zeno_LinkMatchEndReason? {
    if rendererRevision != was { return .rulesChanged }
    if let old = before.grid, let new = after.grid {
      if old.cols != new.cols || old.rows != new.rows { return .reflowed }
      if old.alternateScreen != new.alternateScreen { return .output }
      if old.viewportTopRow != new.viewportTopRow {
        let sameHistory = old.totalRows == new.totalRows && old.rowsTrimmed == new.rowsTrimmed
        return sameHistory ? .scrolled : .output
      }
      if old.rowsTrimmed != new.rowsTrimmed { return .output }
    } else if (before.grid == nil) != (after.grid == nil) {
      return .surfaceGone
    }
    return before.match == after.match ? nil : .output
  }

  /// Ends the live handle, if any, for `reason`.
  func end(_ reason: Zeno_LinkMatchEndReason) {
    guard let live else { return }
    self.live = nil
    Self.registry[live.handle] = nil
    var change = Zeno_LinkMatchOverlay()
    change.handle = live.handle
    change.ended.reason = reason
    _ = report(change)
    onChange()
  }

  /// The pinned card's own button, by what the rule does.
  var hostActionTitle: String? {
    guard let live, live.pinned else { return nil }
    return live.rule.hasURL ? "Open" : "Run"
  }

  /// The pinned card's button was pressed: the owner checks the match again and follows it if
  /// it still holds.
  func activate() {
    guard let live, live.pinned, let owner else { return }
    guard owner.revalidateLinkMatch(), let match = self.live?.match else { return }
    owner.followLinkMatch(match)
  }
}

/// What a tracker needs of the surface view it belongs to.
@MainActor
protocol LinkMatchOwner: AnyObject {
  /// Samples the live point again and ends the handle if the match moved. True if it held.
  func revalidateLinkMatch() -> Bool
  /// Follows the match as a click would have: the URL through the link policy, or the action.
  func followLinkMatch(_ match: CustomLinkMatch)
  /// The cell under the live point, in the view's own coordinates.
  var linkMatchAnchor: (view: NSView, rect: CGRect)? { get }
}
