import AppKit

/// The window a pane is dragged from, as a drag that leaves it needs it.
@MainActor
protocol PaneDragSource: AnyObject {
  var name: String { get }
  var isFullScreen: Bool { get }
  /// The size of a window that would draw the pane about as large as it is now.
  func windowSize(for pane: PaneKey) -> CGSize
  func move(topLeft: CGPoint)
  func tell(_ heading: String, _ reason: String)
}

/// A dragged pane let go outside every Zeno window, which opens it in a window of its own.
///
/// The header and the agent list both begin such a drag, and each forwards what AppKit tells the
/// drag's source.
@MainActor
final class PaneDragOut {
  /// What letting go outside does, settled as the drag first leaves.
  enum Landing: Equatable {
    /// The tab that already holds the pane alone, or nil for one it has yet to be moved into.
    case newWindow(tab: String?)
    /// The pane is all its window has, so the window goes instead of leaving an empty one behind.
    case moveWindow
    case nothing
  }

  static let caption = "Let go to open in a new window"
  /// From the new window's top left corner to the pointer, which lands on its title bar.
  private static let grabPoints = CGSize(width: 14, height: 8)

  /// Whether a point on the screen is on no window of Zeno's that somebody can see there.
  var isOutside: @MainActor (CGPoint) -> Bool = PaneDragOut.outsideZeno
  /// AppKit ends a drag that Escape cancelled as it ends one let go over nothing. Only the first
  /// still has the button down.
  var buttonIsDown: () -> Bool = { NSEvent.pressedMouseButtons & 1 != 0 }
  var screens: () -> [CGRect] = { NSScreen.screens.map(\.visibleFrame) }

  private let pane: PaneKey
  private weak var source: PaneDragSource?
  private var landing: Landing?
  private var label = ""
  private var outside = false
  private var inside: [Picture] = []

  /// What a dragged item was drawn as before the outline replaced it.
  private struct Picture {
    let components: (() -> [NSDraggingImageComponent])?
    let size: CGSize
  }

  init(_ pane: PaneKey, from source: PaneDragSource) {
    self.pane = pane
    self.source = source
  }

  func moved(_ session: NSDraggingSession) {
    let pointer = session.draggingLocation
    let left = isOutside(pointer) && settledLanding() != .nothing
    guard left != outside else { return }
    outside = left
    // Let go inside, a row slides back to the list. Outside, there is nothing to go back to.
    session.animatesToStartingPositionsOnCancelOrFail = false
    if left { showOutline(session, at: pointer) } else { showPane(session, at: pointer) }
  }

  func ended(_ session: NSDraggingSession, operation: NSDragOperation) {
    let pointer = session.draggingLocation
    guard operation.isEmpty, !buttonIsDown(), isOutside(pointer), let source else { return }
    let corner = CGPoint(
      x: pointer.x - Self.grabPoints.width, y: pointer.y + Self.grabPoints.height)
    let landing = settledLanding()
    Core.info("pane.dragged_out", ["pane": pane.pane, "landing": "\(landing)"])
    switch landing {
    case .nothing: break
    case .moveWindow:
      let size = source.windowSize(for: pane)
      let frame = Self.frame(topLeft: corner, size: size, screens: screens())
      source.move(topLeft: CGPoint(x: frame.minX, y: frame.maxY))
    case .newWindow(let tab):
      let frame = Self.frame(
        topLeft: corner, size: source.windowSize(for: pane), screens: screens())
      Core.openWindow(onto: pane, aloneIn: tab, from: source.name, at: frame) {
        [weak source] why in
        if let why { source?.tell(PaneRefusal.openInNewWindow, why) }
      }
    }
  }

  private func settledLanding() -> Landing {
    if let landing { return landing }
    guard let source else { return .nothing }
    let held = Core.holding(pane, in: source.name)
    label = held?.label ?? ""
    let settled: Landing =
      if held?.isAllTheWindowHas == true {
        source.isFullScreen ? .nothing : .moveWindow
      } else {
        .newWindow(tab: held?.tabItIsAloneIn)
      }
    landing = settled
    return settled
  }

  /// The window's rectangle with its top left corner where asked, moved and shrunk as it takes to
  /// be whole on the screen that corner is on.
  static func frame(topLeft: CGPoint, size: CGSize, screens: [CGRect]) -> CGRect {
    let smallest = ZenoWindow.smallestSizePoints
    let wanted = CGSize(
      width: max(size.width, smallest.width), height: max(size.height, smallest.height))
    func distance(_ screen: CGRect) -> CGFloat {
      let dx = max(screen.minX - topLeft.x, 0, topLeft.x - screen.maxX)
      let dy = max(screen.minY - topLeft.y, 0, topLeft.y - screen.maxY)
      return dx * dx + dy * dy
    }
    guard let screen = screens.min(by: { distance($0) < distance($1) }) else {
      return CGRect(
        x: topLeft.x, y: topLeft.y - wanted.height, width: wanted.width, height: wanted.height)
    }
    let fitted = CGSize(
      width: min(wanted.width, screen.width), height: min(wanted.height, screen.height))
    return CGRect(
      x: max(screen.minX, min(topLeft.x, screen.maxX - fitted.width)),
      y: max(screen.minY, min(topLeft.y, screen.maxY) - fitted.height),
      width: fitted.width, height: fitted.height)
  }

  // MARK: What follows the pointer

  private func showOutline(_ session: NSDraggingSession, at pointer: CGPoint) {
    guard let source else { return }
    let size = source.windowSize(for: pane)
    let outline = Self.outline(size: size, label: label)
    inside = []
    each(session) { item in
      inside.append(
        Picture(
          components: item.imageComponentsProvider, size: item.draggingFrame.size))
      item.setDraggingFrame(
        CGRect(
          x: pointer.x - Self.grabPoints.width,
          y: pointer.y + Self.grabPoints.height - size.height,
          width: size.width, height: size.height),
        contents: outline)
    }
  }

  private func showPane(_ session: NSDraggingSession, at pointer: CGPoint) {
    var pictures = inside[...]
    each(session) { item in
      guard let picture = pictures.popFirst() else { return }
      item.draggingFrame = CGRect(
        x: pointer.x - picture.size.width / 2, y: pointer.y - picture.size.height / 2,
        width: picture.size.width, height: picture.size.height)
      item.imageComponentsProvider = picture.components
    }
  }

  private func each(_ session: NSDraggingSession, _ change: (NSDraggingItem) -> Void) {
    session.enumerateDraggingItems(
      options: [], for: nil, classes: [NSPasteboardItem.self], searchOptions: [:]
    ) { item, _, _ in change(item) }
  }

  static func outline(size: CGSize, label: String) -> NSImage {
    NSImage(size: size, flipped: true) { rect in
      let edge = NSBezierPath(roundedRect: rect.insetBy(dx: 1, dy: 1), xRadius: 10, yRadius: 10)
      NSColor.windowBackgroundColor.withAlphaComponent(0.85).setFill()
      edge.fill()
      PaneAppearance.focusColor.withAlphaComponent(0.12).setFill()
      edge.fill()
      PaneAppearance.focusColor.setStroke()
      edge.lineWidth = 2
      edge.stroke()
      let text = NSMutableAttributedString()
      if !label.isEmpty {
        text.append(
          NSAttributedString(
            string: label + "\n",
            attributes: [
              .font: NSFont.systemFont(ofSize: 13, weight: .semibold),
              .foregroundColor: NSColor.labelColor,
            ]))
      }
      text.append(
        NSAttributedString(
          string: caption,
          attributes: [
            .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor.secondaryLabelColor,
          ]))
      text.draw(in: rect.insetBy(dx: 14, dy: 12))
      return true
    }
  }

  // MARK: Where the pointer is

  /// A window on the screen, in the coordinates AppKit gives the pointer in.
  struct Shown {
    let frame: CGRect
    let isZenos: Bool
    let layer: Int
  }

  /// Whether what is in front at `point` is not Zeno's. Another app's menu bar, Dock and overlays
  /// are looked past, since they lie over windows without anybody meaning to drop on them.
  static func isOutside(_ point: CGPoint, of frontToBack: [Shown]) -> Bool {
    let hit = frontToBack.first { ($0.isZenos || $0.layer == 0) && $0.frame.contains(point) }
    return hit?.isZenos != true
  }

  private static func outsideZeno(_ point: CGPoint) -> Bool {
    let ours: [NSWindow] =
      Headless.isOn ? HeadlessScreen.shared.windows : NSApp.windows.filter(\.isVisible)
    guard ours.contains(where: { $0.frame.contains(point) }) else { return true }
    // The window server alone knows whether another app's window covers one of ours there. Nothing
    // covers a headless window, and an unanswered question leaves the drag inside.
    guard !Headless.isOn,
      let listed = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID)
        as? [[CFString: Any]],
      let top = NSScreen.screens.first?.frame.maxY
    else { return false }
    let dragged = Int(CGWindowLevelForKey(.draggingWindow))
    let windows = listed.compactMap { info -> Shown? in
      guard let bounds = info[kCGWindowBounds],
        let frame = CGRect(dictionaryRepresentation: bounds as! CFDictionary),
        let layer = info[kCGWindowLayer] as? Int, layer != dragged
      else { return nil }
      return Shown(
        frame: CGRect(
          x: frame.minX, y: top - frame.maxY, width: frame.width, height: frame.height),
        isZenos: (info[kCGWindowOwnerPID] as? Int32) == ProcessInfo.processInfo.processIdentifier,
        layer: layer)
    }
    return isOutside(point, of: windows)
  }
}

extension Core {
  /// Where a window holds a pane, as deciding what dragging it out does needs to know.
  struct Holding: Equatable {
    let label: String
    /// The tab, when nothing else is in it.
    let tabItIsAloneIn: String?
    let isAllTheWindowHas: Bool
  }

  /// Nil for a pane in none of the window's tabs: one floating over the window, or a hidden one.
  @MainActor
  static func holding(_ pane: PaneKey, in window: String) -> Holding? {
    guard let roster = roster(of: window),
      let tab = roster.tabs.first(where: { $0.panes.contains { $0.key == pane } }),
      let held = tab.panes.first(where: { $0.key == pane })
    else { return nil }
    let alone = tab.panes.count == 1
    return Holding(
      label: held.callsign.isEmpty ? held.label : held.callsign,
      tabItIsAloneIn: alone ? tab.id : nil,
      isAllTheWindowHas: alone && roster.tabs.count == 1 && roster.windowFloating.isEmpty)
  }

  /// Opens a window at `frame` with one pane in it, which keeps running throughout: the pane gets a
  /// tab of its own first, unless `tab` already is that, and the window opens onto the tab.
  ///
  /// A window that would not open leaves the pane in that tab, in the window it came from.
  @MainActor
  static func openWindow(
    onto pane: PaneKey, aloneIn tab: String?, from window: String, at frame: CGRect,
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    let open = { @MainActor @Sendable (tab: String) in
      let before = Windows.all.count
      openWindowAsked?(WindowAsked(name: "", show: "", fresh: true, tab: tab, frame: frame))
      then(Windows.all.count > before ? nil : "Zeno could not open another window.")
    }
    if let tab { return open(tab) }
    speaking(for: window) {
      movePaneToNewTab(pane) { why in
        if let why { return then(why) }
        guard let tab = holding(pane, in: window)?.tabItIsAloneIn else {
          return then("The pane is in a tab of its own, which this window no longer lists.")
        }
        open(tab)
      }
    }
  }
}

/// A window that a cross-window drag will leave empty, captured before the move so it can be
/// closed once the core accepts the drop and the window's mirror has let go of the moved item.
@MainActor
struct EmptiedWindow {
  private static var pending: [String: EmptiedWindow] = [:]

  private weak var source: ShellWindow?
  private let sourceName: String
  private let moved: Moved

  private enum Moved {
    case pane(PaneKey)
    case tab(String)
  }

  static func byMoving(_ pane: PaneKey, to destination: String) -> EmptiedWindow? {
    find(destination: destination, moved: .pane(pane))
  }

  static func byMoving(tab: String, to destination: String) -> EmptiedWindow? {
    find(destination: destination, moved: .tab(tab))
  }

  private static func find(destination: String, moved: Moved) -> EmptiedWindow? {
    guard Windows.all.count > 1 else { return nil }
    for window in Windows.all where window.name != destination {
      if let roster = Core.roster(of: window.name), isOnly(moved, in: roster) {
        return EmptiedWindow(source: window, sourceName: window.name, moved: moved)
      }
    }
    return nil
  }

  /// Closes the source window now if its roster is already empty, or waits for the empty roster
  /// update that follows an async daemon move.
  func finish() {
    guard let source, Windows.all.count > 1, Windows.all.contains(where: { $0 === source }) else {
      return
    }
    guard let roster = Core.roster(of: sourceName) else { return }
    if Self.isEmpty(roster) {
      Self.pending.removeValue(forKey: sourceName)
      source.close()
    } else if Self.isOnly(moved, in: roster) {
      Self.pending[sourceName] = self
    }
  }

  static func rosterArrived(for window: ShellWindow, roster: Roster) {
    guard let awaiting = pending[window.name] else { return }
    if isEmpty(roster) {
      pending.removeValue(forKey: window.name)
      guard Windows.all.count > 1, Windows.all.contains(where: { $0 === window }) else { return }
      window.close()
    } else if !isOnly(awaiting.moved, in: roster) {
      pending.removeValue(forKey: window.name)
    }
  }

  static func windowRemoved(_ name: String) {
    pending.removeValue(forKey: name)
  }

  static func forgetAll() {
    pending.removeAll()
  }

  private static func isEmpty(_ roster: Roster) -> Bool {
    roster.tabs.isEmpty && roster.windowFloating.isEmpty
  }

  private static func isOnly(_ moved: Moved, in roster: Roster) -> Bool {
    switch moved {
    case .pane(let pane):
      let onlyTab =
        roster.tabs.count == 1 && roster.tabs[0].panes.count == 1
        && roster.tabs[0].panes[0].key == pane && roster.windowFloating.isEmpty
      let onlyFloat =
        roster.tabs.isEmpty && roster.windowFloating.count == 1
        && roster.windowFloating[0].key == pane
      return onlyTab || onlyFloat
    case .tab(let tab):
      return roster.tabs.count == 1 && roster.tabs[0].id == tab && roster.windowFloating.isEmpty
    }
  }
}
