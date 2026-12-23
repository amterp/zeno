import AppKit
import ObjectiveC
import Testing
import ZenoRenderer

@testable import ZenoMac

/// A pane as a scene lists it, with the labels the core would give it.
///
/// `Roster.Pane` is made whole and never changed, and most screens differ from an ordinary pane in
/// one or two fields.
@MainActor
struct MapPane {
  var id: String
  var callsign: String
  var daemon = MapScene.laptop
  var harness = "claude"
  /// What somebody named it, or empty.
  var name = ""
  /// What its harness titles its session, or empty.
  var title = ""
  var directory = "/Users/me/src/atlas"
  var color = ""
  var isQuiet = false
  var isOnScreen = true
  var isZoomSelected = false
  var showsHelpers = false
  /// The id of the pane that made it as its helper, which it is listed under.
  var madeBy = ""
  var isMinimized: Bool?
  var canvas: CanvasInfo?
  var conversation: ConversationGroup?
  /// What its agent is doing. Nil leaves it unread, as a pane nothing was said about.
  var agent: PaneAgent?

  init(_ id: String, _ callsign: String, _ agent: PaneAgent? = nil) {
    self.id = id
    self.callsign = callsign
    self.agent = agent
  }

  init(
    _ id: String, _ callsign: String, _ agent: PaneAgent?, _ change: (inout MapPane) -> Void
  ) {
    self.init(id, callsign, agent)
    change(&self)
  }

  var key: PaneKey { PaneKey(daemon: daemon, pane: id) }

  private var home: String { daemon == MapScene.laptop ? "/Users/me" : "/home/me" }

  private var besideCallsign: String {
    if !name.isEmpty { return name }
    if let canvas { return canvas.title }
    if let conversation { return conversation.group }
    let last = directory == home ? "~" : directory.split(separator: "/").last.map(String.init) ?? ""
    return harness.isEmpty ? last : "\(last) · \(harness)"
  }

  func listed(tab: Int, press: Int) -> Roster.Pane {
    let isAgent = !harness.isEmpty && canvas == nil && conversation == nil
    return Roster.Pane(
      key: key, place: press, tabPress: press == 0 ? 0 : tab, press: press,
      label: name.isEmpty ? callsign : name, subtitle: title, givenName: name,
      onScreen: isOnScreen, compactable: isAgent, clearable: isAgent,
      agent: isAgent ? harness : "", resumesAs: isAgent ? "\(harness) --resume 4f1c" : "",
      quiet: isQuiet, callsign: callsign, besideCallsign: besideCallsign, directory: directory,
      home: home, parent: madeBy, under: madeBy, helpersOpen: showsHelpers, canvas: canvas,
      conversationBody: conversation, color: color, floatingMinimized: isMinimized,
      zoomSelected: isZoomSelected)
  }

  var leaf: PaneTree {
    .pane(
      PaneTree.Leaf(
        daemon: daemon, paneID: id, linkSocketPath: nil, canvas: canvas,
        conversation: conversation, zoomSelected: isZoomSelected))
  }
}

/// A tab as a scene lists it.
@MainActor
struct MapTab {
  var label: String
  var panes: [MapPane]
  var isFolded = false
  var color = ""
  var isArmed = false
}

extension MapScene {
  /// A window of these tabs, showing the first with its panes in columns, or in `tree`.
  static func holding(
    _ tabs: [MapTab], keyboard: PaneKey? = nil, tree: PaneTree? = nil,
    numbering: Roster.Numbering? = nil, hidden: [MapPane] = [], floating: [MapPane] = [],
    quickTerminal: MapPane? = nil, machines: [Roster.Machine]? = nil
  ) -> MapScene {
    let takesTwoPresses = tabs.count > 1
    let listed = tabs.enumerated().map { index, tab in
      var press = 0
      return Roster.Tab(
        id: "t\(index + 1)", daemons: Array(Set(tab.panes.map(\.daemon))).sorted(),
        place: index + 1, press: takesTwoPresses && index < 9 ? index + 1 : 0, armed: tab.isArmed,
        label: tab.label, onScreen: index == 0, givenName: tab.label, folded: tab.isFolded,
        color: tab.color,
        panes: tab.panes.map { pane in
          var pane = pane
          if index > 0 { pane.isOnScreen = false }
          if pane.madeBy.isEmpty { press += 1 }
          let reaches = pane.madeBy.isEmpty && press <= 9 && index < 9
          return pane.listed(tab: takesTwoPresses ? index + 1 : 0, press: reaches ? press : 0)
        }, tabTileCount: tab.panes.count)
    }
    let all = tabs.flatMap(\.panes) + hidden + floating + [quickTerminal].compactMap { $0 }
    let held = Dictionary(grouping: all, by: \.daemon)
    var scene = MapScene()
    scene.roster = Roster(
      tabs: listed,
      machines: machines
        ?? held.keys.sorted { $0 == laptop || $1 != laptop && $0 < $1 }.map {
          Roster.Machine(
            id: $0, state: "connected", panes: held[$0]?.count ?? 0,
            color: $0 == laptop ? "" : "#3dd16b")
        },
      numbering: numbering ?? (takesTwoPresses ? .tabs : .panes),
      hidden: hidden.isEmpty
        ? []
        : [
          Roster.Tab(
            id: "hidden", place: 0, label: "", onScreen: false,
            panes: hidden.map { pane in
              var pane = pane
              pane.isOnScreen = false
              return pane.listed(tab: 0, press: 0)
            })
        ],
      quickTerminal: quickTerminal?.listed(tab: 0, press: 0),
      windowFloating: floating.map { $0.listed(tab: 0, press: 0) })
    for pane in all { scene.agents[pane.key] = pane.agent }
    let shown = tabs.first?.panes.filter(\.isOnScreen) ?? []
    if let tree = tree ?? columns(shown.map(\.leaf)) {
      scene.contents = contents(tree, keyboard: keyboard ?? shown.first?.key ?? key("p1"))
    }
    return scene
  }

  static func columns(_ trees: [PaneTree]) -> PaneTree? { evenly(trees, .columns) }
  static func rows(_ trees: [PaneTree]) -> PaneTree? { evenly(trees, .rows) }

  private static func evenly(_ trees: [PaneTree], _ axis: SplitAxis) -> PaneTree? {
    guard let first = trees.first else { return nil }
    guard let rest = evenly(Array(trees.dropFirst()), axis) else { return first }
    return .split(axis: axis, ratio: 1 / CGFloat(trees.count), first: first, second: rest)
  }

  /// The model and effort the built-in `models` plugin puts on every agent.
  static func model(_ text: String = "opus·H", color: String = "#d97757") -> Zeno_PaneDecoration {
    .with {
      $0.plugin = "models"
      $0.key = "model"
      $0.kind = .status
      $0.text = text
      $0.color = color
    }
  }

  /// An ordinary Claude Code agent: a state, its context and its model.
  static func claude(
    _ state: String, minutesAgo: Double = 4, context: Float? = 34,
    _ change: (inout PaneAgent) -> Void = { _ in }
  ) -> PaneAgent {
    agent(state, minutesAgo: minutesAgo, context: context, model: "opus") {
      $0.effort = "high"
      $0.decorations = [model()]
      change(&$0)
    }
  }

  /// A shell whose command the daemon is reporting on.
  static func command(
    _ state: String, _ command: String, message: String = "", minutesAgo: Double = 1
  ) -> PaneAgent {
    var shell = PaneAgent(state: "idle")
    shell.sinceMS = msAgo(minutes: minutesAgo)
    shell.programStatus = [
      PaneAgent.ProgramStatus(
        id: "@command", state: state, kind: "", progressPercent: nil, app: "", title: command,
        message: message, sinceMS: UInt64(msAgo(minutes: minutesAgo)))
    ]
    shell.displayProgramStatusID = "@command"
    return shell
  }
}

/// A drag over a view, as AppKit describes one, with no pointer moving.
final class MapDrag: NSObject, NSDraggingInfo {
  private let source: NSView
  private let pasteboard = NSPasteboard.withUniqueName()
  private let location: NSPoint

  /// `location` is in the window's coordinates.
  init(
    _ type: NSPasteboard.PasteboardType, _ value: String, from source: NSView, at location: NSPoint
  ) {
    self.source = source
    self.location = location
    super.init()
    let item = NSPasteboardItem()
    item.setString(value, forType: type)
    pasteboard.clearContents()
    pasteboard.writeObjects([item])
  }

  var draggingDestinationWindow: NSWindow? { source.window }
  var draggingSourceOperationMask: NSDragOperation { .move }
  var draggingLocation: NSPoint { location }
  var draggedImageLocation: NSPoint { location }
  var draggedImage: NSImage? { nil }
  var draggingPasteboard: NSPasteboard { pasteboard }
  var draggingSource: Any? { source }
  var draggingSequenceNumber: Int { 1 }
  var draggingFormation = NSDraggingFormation.default
  var animatesToDestination = false
  var numberOfValidItemsForDrop = 1
  var springLoadingHighlight: NSSpringLoadingHighlight { .none }
  func slideDraggedImage(to screenPoint: NSPoint) {}
  func enumerateDraggingItems(
    options enumOpts: NSDraggingItemEnumerationOptions, for view: NSView?,
    classes classArray: [AnyClass], searchOptions: [NSPasteboard.ReadingOptionKey: Any],
    using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
  ) {}
  func resetSpringLoading() {}
}

extension MapStage {
  /// Does something as an app on a Mac in this theme's appearance would.
  ///
  /// Several views resolve a color once, outside any drawing, in the appearance of the app rather
  /// than their window's. Under a test that is whatever this Mac is set to.
  func inTheme<Result>(_ act: () -> Result) -> Result { drawing(in: theme.appearance, act) }

  func drawing<Result>(in appearance: NSAppearance?, _ act: () -> Result) -> Result {
    guard let appearance else { return act() }
    var result: Result?
    appearance.performAsCurrentDrawingAppearance { result = act() }
    return result!
  }

  /// `window(_:)`, in this theme's appearance.
  func themedWindow(_ scene: MapScene) -> ZenoWindow { inTheme { window(scene) } }

  func sidebar(of shell: ZenoWindow) throws -> SidebarView {
    try #require(shell.window.contentView?.descendants(SidebarView.self).first)
  }

  func chrome(_ key: PaneKey, in shell: ZenoWindow) throws -> PaneChrome {
    try #require(
      shell.window.contentView?.descendants(PaneChrome.self).first { $0.key == key },
      "the window shows no pane \(key.pane)")
  }

  /// Where a rectangle of a view is in its window's picture, in points from the top left.
  func place(_ rect: CGRect, of view: NSView) throws -> CGRect {
    let content = try #require(view.window?.contentView)
    var found = content.convert(rect, from: view)
    if !content.isFlipped { found.origin.y = content.bounds.height - found.maxY }
    return found
  }

  /// The agent list's rows, from the first caption to the last row, at the list's full width.
  func pictureOfRows(in shell: ZenoWindow) async throws -> NSBitmapImageRep {
    let sidebar = try sidebar(of: shell)
    let whole = try await picture(of: shell.window)
    let table = try #require(sidebar.descendants(NSTableView.self).first)
    let rows = try place(
      table.rect(ofRow: 0).union(table.rect(ofRow: table.numberOfRows - 1)), of: table)
    return try crop(
      whole,
      to: CGRect(x: 0, y: rows.minY - 6, width: sidebar.frame.width, height: rows.height + 12))
  }

  /// The top of a pane: its header and `depthPt` of the terminal under it.
  func pictureOfHeader(_ key: PaneKey, in shell: ZenoWindow, depthPt: CGFloat = 90) async throws
    -> NSBitmapImageRep
  {
    let chrome = try chrome(key, in: shell)
    let pane = try place(chrome.bounds, of: chrome)
    let whole = try await picture(of: shell.window)
    return try crop(
      whole, to: CGRect(x: pane.minX, y: pane.minY, width: pane.width, height: depthPt))
  }

  /// A picture with a tooltip on it, its corner at `point`, from the text the view would show.
  ///
  /// macOS draws a tooltip in a window of its own, as it does a menu, so its box is drawn here.
  func adding(tooltip text: String, at point: CGPoint, to base: NSBitmapImageRep) throws
    -> NSBitmapImageRep
  {
    let words = NSAttributedString(
      string: text,
      attributes: [.font: NSFont.toolTipsFont(ofSize: 11), .foregroundColor: NSColor.labelColor])
    let limit = CGSize(width: 340, height: CGFloat.greatestFiniteMagnitude)
    let size = words.boundingRect(with: limit, options: [.usesLineFragmentOrigin]).size
    let box = CGRect(
      x: point.x, y: point.y, width: ceil(size.width) + 12, height: ceil(size.height) + 8)
    let whole = CGSize(
      width: max(base.size.width, box.maxX + 12), height: max(base.size.height, box.maxY + 12))
    return try paint(sizePt: whole) { bounds in
      theme.palette.background.setFill()
      bounds.fill()
      base.draw(
        in: NSRect(
          x: 0, y: bounds.height - base.size.height, width: base.size.width,
          height: base.size.height))
      let frame = NSRect(
        x: box.minX, y: bounds.height - box.maxY, width: box.width, height: box.height)
      NSColor.windowBackgroundColor.setFill()
      frame.fill()
      NSColor.separatorColor.setStroke()
      NSBezierPath(rect: frame.insetBy(dx: 0.5, dy: 0.5)).stroke()
      words.draw(
        with: frame.insetBy(dx: 6, dy: 4), options: [.usesLineFragmentOrigin])
    }
  }

  /// A picture with an image centered on a point, as macOS draws what is being dragged.
  func adding(dragged image: NSImage, at point: CGPoint, to base: NSBitmapImageRep) throws
    -> NSBitmapImageRep
  {
    try paint(sizePt: base.size) { bounds in
      base.draw(in: bounds)
      image.draw(
        in: NSRect(
          x: point.x - image.size.width / 2,
          y: bounds.height - point.y - image.size.height / 2, width: image.size.width,
          height: image.size.height))
    }
  }

  /// The sheet that `act` puts on a window, kept off the screen.
  ///
  /// AppKit orders a sheet in even on a window that is not on screen, so the call that begins one
  /// only hands it over while `act` runs.
  func sheet(_ act: () -> Void) throws -> NSWindow {
    let selector = #selector(NSWindow.beginSheet(_:completionHandler:))
    let method = try #require(class_getInstanceMethod(NSWindow.self, selector))
    var raised: NSWindow?
    let take: @convention(block) (NSWindow, NSWindow, AnyObject?) -> Void = { _, sheet, _ in
      raised = sheet
    }
    let original = method_setImplementation(method, imp_implementationWithBlock(take))
    defer { method_setImplementation(method, original) }
    act()
    let sheet = try #require(raised, "nothing raised a sheet")
    sheet.isReleasedWhenClosed = false
    sheet.appearance = theme.appearance
    own(sheet)
    return sheet
  }
}
