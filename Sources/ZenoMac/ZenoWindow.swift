import AppKit
import ZenoRenderer

/// The window, and everything hanging under it.
///
/// The shell's whole contribution to what is on screen. It holds no truth: the tab's tree,
/// every pane and which one has the keyboard arrive from the core as a whole view, and this
/// applies it. What it does own is what only an OS layer can - a real window, real surfaces,
/// the responder chain, and a title.
///
/// A class rather than top-level code in the executable, because everything here has been
/// wrong at least once and an executable's entry point is not reachable from a test
/// (`docs/testing.md`, thin shell).
@MainActor
public final class ZenoWindow: NSObject {
  public let window: NSWindow
  /// What the core calls this window (`window-2`), once it has opened it. Every event for it
  /// carries the name, and everything it sends on its own account gives it (`speaking`).
  public internal(set) var name = ""

  /// Told once this window has closed, so whatever opened it can let go of it and its
  /// arrangement.
  public var onClosed: ((ZenoWindow) -> Void)?
  private let renderer: Renderer
  private let executable: String
  private let sidebar = SidebarView(frame: .zero)

  /// The one timer that redraws how long each state has held, for as long as anything shows one.
  /// The window's rather than the list's: a folded tab takes its rows off screen and leaves its
  /// panes' headers drawing a time.
  private lazy var minute = MinuteTicker(
    needed: { [weak self] in
      guard let self else { return false }
      return sidebar.showsTime || headers.showsTime
    },
    tick: { [weak self] in
      self?.sidebar.tick()
      self?.headers.tick()
    })

  /// Each pane's header, kept joined to the roster and the agents.
  private lazy var headers = PaneHeaders { [weak self] key in self?.surfaces.chrome(for: key) }
  private let shortcuts = ShortcutsPanel()
  private let split = WindowLayout(frame: NSRect(x: 0, y: 0, width: 960, height: 600))
  private let empty = EmptyWindowView(frame: .zero)

  /// The tab on screen. Implicitly unwrapped for the reason `surfaces` is, which it is built
  /// from: non-nil from the end of `init` onwards.
  private var tabView: TabView!

  /// Every pane's surface, held for as long as its daemon holds the pane rather than for as
  /// long as the tab on screen is showing it.
  ///
  /// Implicitly unwrapped because it cannot be built any earlier: it parks panes inside the
  /// content view and starts them through this window, so it needs both a view hierarchy and
  /// a `self` to capture - and neither exists until `super.init` has run. Non-nil from the end
  /// of `init` onwards.
  private var surfaces: PaneSurfaces!
  private lazy var canvasPages = CoreCanvasPageSource(window: name)

  private struct PendingCanvas {
    let canvas: CanvasView
    let destination: String
    let expiry: Task<Void, Never>
  }

  private static var pendingCanvases: [PaneKey: PendingCanvas] = [:]

  /// Whether this window was opened with no daemon behind it on purpose.
  ///
  /// The one empty window that is not worth explaining a way out of, because there is none:
  /// `--renderer-check` proves the renderer paints and nothing here can make it a pane.
  private var rendererCheck = false

  /// Everything the attached daemons hold, whether or not this window is showing it.
  ///
  /// Held here rather than only in the sidebar because it is half of what the sidebar draws
  /// and the other half arrives separately: a roster and an agent state land in either
  /// order, and whichever is second has to be able to redraw with both.
  private var roster = Roster(tabs: [])

  /// The modifiers a numbered chord is held with, so that letting go of them can end one.
  ///
  /// Cached from the bindings rather than asked for per event: this is read on every modifier
  /// the keyboard reports, which is several a second while somebody types, and the answer only
  /// moves when the config file does.
  private var chordModifiers: NSEvent.ModifierFlags = []

  /// Every pane's last known agent state, whether or not it is on screen.
  ///
  /// Held here rather than only in the chrome because the two arrive in either order: a pane
  /// created by a split is described by the daemon before its surface exists here, and a
  /// chrome built afterwards would otherwise render as `unknown` until that agent next moved.
  ///
  /// Keyed by daemon as well as pane, because this map spans machines and two daemons hand out
  /// the same pane ids - one keyed by pane alone would let a devenv agent paint a border on
  /// the laptop.
  private var agents: [PaneKey: PaneAgent] = [:]

  /// The machines the panes on screen run on, by daemon.
  var machines: [String: WindowContents.Machine] = [:]

  /// What each daemon last said about itself.
  ///
  /// Per daemon, because health is per connection: a devenv behind a dropped VPN says nothing
  /// about the laptop beside it, and one window-wide state would report the loss of both.
  private var health: [String: DaemonHealth] = [:]
  /// The chords this window was last given, which the empty window's hint names.
  private var bindings: [Core.Binding] = []

  private struct DaemonHealth {
    let state: String
    let detail: String
  }

  /// The pane the keyboard feeds, with the daemon that hands out its id.
  ///
  /// The list spans daemons and a bare pane id does not:
  /// two daemons hand out the same ones, so a sidebar keyed on the id alone would light up a
  /// devenv row for a laptop pane.
  private var keyboardKey: PaneKey?

  private var tabTileCount = 0
  private var problem: String?

  /// Everything the core says is wrong with this window. Held so the title can count them when
  /// the roster - which is where they are actually readable - is not on screen.
  private var outstanding: [Problem] = []

  /// The surface the keyboard is on, or nil when nothing is rendering yet.
  ///
  /// Only a live surface can say how big a cell is, and only the pane a chord happened on has
  /// the right answer: the font size is one window-wide setting, but a pane whose surface has
  /// not been sized yet has no measurement at all.
  private var keyboardSurface: SurfaceView? {
    guard let keyboardKey else { return nil }
    return tabView.chrome(for: keyboardKey)?.terminal
  }

  /// How big the tab on screen is, or nil before it has been laid out.
  ///
  /// The tab rather than the pane, because a resize moves a divider by a share of what that
  /// divider splits, and with one split on an axis the thing being split is the whole tab.
  /// Measuring the focused pane instead would report about half the extent and so ask for
  /// about twice the distance.
  private var keyboardRegionSize: (width: Float, height: Float)? {
    guard let tabView else { return nil }
    let size = tabView.bounds.size
    guard size.width > 0, size.height > 0 else { return nil }
    return (width: Float(size.width), height: Float(size.height))
  }

  /// The find bar, once somebody has asked for one. Built on demand and kept afterwards, so
  /// that closing it and opening it again returns to the needle it was last used with.
  private var findBar: FindBar?
  lazy var omniBar = OmniBar(owner: self)
  lazy var pluginPrompts = PluginPrompts(
    window: window, willShow: { [weak self] in self?.omniBar.close() },
    openLink: { [weak self] in self?.open(cardLink: $0, daemon: $1) },
    isOnScreen: { [weak self] pane in
      guard let self else { return false }
      // The omni bar is drawn in the same place, and somebody is typing in it.
      return !omniBar.isShown && tabView.onScreen.contains(pane)
    },
    hasKeyboard: { [weak self] pane in
      self.map { $0.keyboardKey == pane && $0.isFirstResponder(inside: pane) } ?? false
    },
    refused: { [weak self] in self?.tell("Zeno couldn’t run the plugin action", $0) })

  /// The banners for messages to the human, drawn over the panes while this is the main window.
  let banners = BannerHost()

  /// The overlays the core publishes for this window, over everything else in it.
  let overlays = OverlayHost()

  /// Transient notice shown when a program asks Zeno to open a URL (`zeno open`).
  let openUrlNotice = OpenUrlNoticeView(frame: .zero)

  /// The running copies, where no sidebar shows them.
  let floatingCopies = FloatingCopiesView(frame: .zero)

  /// External URL launcher, overridable by tests so they never launch a real browser.
  var openExternalURL: (URL) -> Bool = { NSWorkspace.shared.open($0) }

  private var focusedConversation: ConversationPaneView? {
    keyboardChrome()?.content as? ConversationPaneView
  }

  private var visibleConversations: [ConversationPaneView] {
    tabView.onScreen.compactMap { tabView.chrome(for: $0)?.content as? ConversationPaneView }
  }

  /// Where the window is when it is not full-screen, which is the only rectangle worth writing
  /// down. macOS reports a full-screen window's frame as the whole display, so a window that
  /// went full-screen and quit would otherwise come back the size of somebody's monitor with no
  /// way to get its old size back.
  private var settledFrame: NSRect?

  /// Whether the window is on its way into, or already in, the platform's full-screen.
  ///
  /// Set in `windowWillEnterFullScreen` rather than read from the style mask, because the
  /// resize that grows the window to the whole display arrives before the mask says so - and
  /// that resize is exactly the one whose rectangle must not be kept.
  private var fullScreen = false

  /// Reports where the window has settled, one request at a time.
  private lazy var frames = WindowFrameSender()

  /// Where the core last put the window, or where it opened, until it is somewhere else. A
  /// report from exactly there is not a person's move.
  private var placed: NSRect?

  /// Whether the core's frame is being applied this instant, when the moves it causes are not
  /// reported one by one.
  private var placing = false

  /// Whether the window moved or resized before it had a name. A nameless report would be
  /// addressed to the window in front, so it waits for the name, and goes once the window is on
  /// screen: a frame from before `show()` is AppKit's default rectangle, not a place.
  private var frameAwaitsName = false

  /// Asks for the agent list's width while its edge is dragged, one request at a time: a drag
  /// reports a width per frame of motion, and each one ends in a file write.
  private lazy var sidebarWidths = LatestRequestSender<Void>(
    what: "set_sidebar_width", queue: "zeno.sidebar-width", dispatcher: Core.dispatcher,
    read: { response in readResponse(response).map { _ in () } })

  /// Pastes a daemon held, asked about on this window one at a time.
  ///
  /// This window rather than whichever shows the pane, because it is the window the paste was
  /// made in: a paste goes from a window to its own core, and the daemon answers the core that
  /// sent it. The pane may be on another tab by now, and a yes still lands in it, since the
  /// confirmed paste names it.
  private lazy var heldPastes = HeldPastes { [weak self] held, answer in
    guard let self else { return answer(false) }
    ConfirmSheet.ask(
      on: self.window,
      question: "Paste text that may run commands?",
      body: "It has a line break, and the program in this pane did not ask for pasted text to "
        + "be marked as a paste, so each line may run as a command as it arrives.",
      confirm: "Paste", preview: held.text,
      then: { answer(true) }, otherwise: { answer(false) })
  }

  /// The smallest a window gets: room for the agent list at its default width and one readable
  /// pane, and less than half of a 13-inch MacBook's screen at its largest text setting.
  static let smallestSizePoints = NSSize(width: 480, height: 300)

  /// `frame`, or when it is smaller than a window gets, the smallest one with the same top left
  /// corner, moved onto the screen it is mostly on. AppKit holds a person's drag to `minSize` but
  /// not `setFrame(_:display:)`.
  static func atLeastSmallest(_ frame: NSRect, screens: [NSRect]) -> NSRect {
    let size = NSSize(
      width: max(frame.width, smallestSizePoints.width),
      height: max(frame.height, smallestSizePoints.height))
    guard size != frame.size else { return frame }
    var grown = NSRect(origin: NSPoint(x: frame.minX, y: frame.maxY - size.height), size: size)
    let area = { (screen: NSRect) in
      let shared = screen.intersection(grown)
      return shared.width * shared.height
    }
    if let screen = screens.max(by: { area($0) < area($1) }), area(screen) > 0 {
      grown.origin.x = max(screen.minX, min(grown.minX, screen.maxX - size.width))
      grown.origin.y = min(max(grown.minY, screen.minY), screen.maxY - size.height)
    }
    return grown
  }

  public init(renderer: Renderer, executable: String) {
    self.renderer = renderer
    self.executable = executable
    let keyboard = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 960, height: 600),
      styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
      backing: .buffered,
      defer: false)
    window = keyboard
    // Kept by this object for as long as it lives, rather than released by AppKit on close as a
    // window made in code is by default: this object outlives the close by a moment, tearing its
    // surfaces down, and a released window it still points at would be freed twice.
    keyboard.isReleasedWhenClosed = false
    keyboard.minSize = Self.smallestSizePoints
    super.init()
    keyboard.onModifiersChanged = { [weak self] held in
      self?.speaking { self?.apply(held: held) }
    }
    // Not through `focusBack` and `focusForward`, which beep at either end of the history: a
    // mouse button there does nothing, as a browser's does.
    // The conversation's own chords, Escape to leave above all, wherever in it the keyboard is
    // and before any view of it sees them; with no conversation shown it takes nothing.
    keyboard.onKeyDown = { [weak self] event in
      guard let self else { return false }
      return speaking { focusedConversation?.host.handles(event) ?? false }
    }
    keyboard.actionsRead = { [weak self] in self?.focusedConversation?.actionsRead ?? [] }
    keyboard.onHistoryButton = { [weak self] forward in
      BoundAction.report(BoundAction.record(mouse: forward ? "focus_forward" : "focus_back"))
      self?.speaking { Core.focusHistory(forward: forward) }
    }
    // A window narrowed until the roster will not fit takes the problems area with it.
    split.onSidebarVisibilityChanged = { [weak self] in
      self?.applyTitle()
      self?.placeCopies()
    }
    split.onSidebarDragged = { [weak self] width in
      self?.speaking { self?.sidebarWidths.send(Core.setSidebarWidth(width)) }
    }
    let bindings = Core.bindings()
    self.bindings = bindings
    applyEmptyMessage()
    chordModifiers = NumberedChord.modifiers(bindings)
    window.contentView = split
    WindowLook.current.apply(to: window)
    window.delegate = self
    // After the content view, because a parked pane waits inside the window rather than
    // outside every hierarchy - a surface is handed to libghostty as a view, and keeping that
    // view in a window for its whole life is the only state this has ever run in.
    surfaces = PaneSurfaces(
      parkedIn: split,
      makeContent: { [weak self] pane in self?.makeContent(for: pane) ?? SurfaceView(frame: .zero)
      },
      startPane: { [weak self] machine, terminal, pane in
        self?.startTerminal(terminal, on: machine, pane: pane)
      })
    tabView = TabView(frame: NSRect(x: 0, y: 0, width: 960, height: 600), surfaces: surfaces)
    tabView.animationSettings = Core.paneAnimationSettings
    NSWorkspace.shared.notificationCenter.addObserver(
      self, selector: #selector(accessibilityDisplayChanged(_:)),
      name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
    split.attach(sidebar: sidebar, strip: tabView)
    tabView.attach(empty: empty)
    tabView.refused = { [weak self] in self?.tell($0, $1) }
    tabView.onFloatingBounds = { [weak self] pane, tab, bounds, then in
      self?.speaking { Core.changeFloating(.bounds(bounds), pane: pane, tab: tab, then: then) }
    }
    // With no tab named: the core finds the window the pane floats over.
    tabView.onWindowFloatBounds = { [weak self] pane, bounds, then in
      self?.speaking { Core.changeFloating(.bounds(bounds), pane: pane, then: then) }
    }
    split.attach(openUrlNotice: openUrlNotice)
    split.attach(floatingCopies: floatingCopies)
    for copies in [sidebar.copies, floatingCopies.copies] {
      copies.onCancel = { Core.cancelCopy(id: $0) }
    }
    apply(copies: Copies.running)
    split.attach(overlays: overlays.view)
    attachOverlays()
    banners.overlays = overlays
    banners.show(window.isMainWindow)
    banners.onLink = { [weak self] url, daemon, group in
      self?.open(messageLink: url, daemon: daemon, group: group)
    }
    banners.identify = { [weak self] callsign in
      guard let self else { return nil }
      return BannerAuthor.find(callsign: callsign, roster: roster, agents: agents)
    }
    banners.conversationName = { [weak self] daemon, group in
      guard let self else { return nil }
      return OneToOne.name(daemon: daemon, group: group, groups: sidebar.groups, roster: roster)
    }
    banners.onLeave = { [weak self] in
      guard let self else { return }
      keyboardChrome()?.takeKeyboard(in: window)
    }
    BannerBoard.shared.take(bindings: bindings)
    surfaces.window(key: window.isKeyWindow)
    // Named rather than left to the default, because `show` toggles into full-screen for a
    // window that quit from it and a default is a thing that can move.
    window.collectionBehavior.insert(.fullScreenPrimary)
    // Where a window with nothing written down about it opens. `show` puts back a saved
    // rectangle over the top of this.
    window.center()
    // Everything the list sends is about this window, which need not be the one in front: a
    // click in a window's list is that window's, whichever window had the keyboard.
    sidebar.clock = { [weak self] in self?.minute.clock() ?? Date() }
    sidebar.onShowsTimeChanged = { [weak self] in self?.minute.reconsider() }
    headers.clock = { [weak self] in self?.minute.clock() ?? Date() }
    headers.onShowsTimeChanged = { [weak self] in self?.minute.reconsider() }
    sidebar.onPanePicked = { [weak self] pane in
      self?.speaking { Core.focus(daemonID: pane.daemon, paneID: pane.pane) }
    }
    sidebar.onTabPicked = { [weak self] tab in
      self?.speaking { Core.focus(tab: tab) }
    }
    // A machine's row is the way into one holding nothing: it asks for a tab there, which on a
    // machine with none is a workspace with a pane in it. The same request `zeno tab new
    // --daemon <id>` sends.
    sidebar.onMachinePicked = { [weak self] daemon in
      guard let self else { return }
      speaking {
        Core.createTab(daemonID: daemon) { [weak self] why in
          if let why { self?.tell(TabRefusal.create, why) }
        }
      }
    }
    // The same request a message's notification, its banner and `zeno msg open` send.
    sidebar.onGroupPicked = { [weak self] daemon, group in
      self?.speaking { Core.openConversation(daemonID: daemon, group: group) }
    }
    sidebar.groups = Core.messageGroups
    sidebar.onHiddenToggled = { [weak self] collapsed in
      self?.speaking { Core.setHiddenCollapsed(collapsed) }
    }
    sidebar.onNeedsYouToggled = { [weak self] folded in
      self?.speaking { Core.setNeedsYouFolded(folded) }
    }
    // The core keeps each tab's fold and sends it back on the roster; this only asks.
    sidebar.onTabFolded = { [weak self] tab, folded in
      self?.speaking { Core.setTabFolded(tab, folded: folded) }
    }
    // The core keeps which entries list their helpers and sends it back on the roster, so the
    // walk down the list (`next_in_roster`) steps through the rows this list draws.
    sidebar.onHelpersToggled = { [weak self] parent, open in
      self?.speaking { Core.setHelpersOpen(parent, open: open) }
    }
    sidebar.onPaneArranged = { [weak self] pane, onto in
      guard let self else { return }
      Self.dropPane(pane, onto: onto, in: name) { [weak self] why in
        if let why { self?.tell(PaneRefusal.move, why) }
      }
    }
    sidebar.onPaneGrouped = { [weak self] pane, tab in
      guard let self else { return }
      Self.dropPane(pane, intoTab: tab, in: name) { [weak self] why in
        if let why { self?.tell(PaneRefusal.move, why) }
      }
    }
    // The same request `zeno tab move` and `zeno tab reorder` send, naming this window by
    // naming none - and so naming it outright here, since during a cross-window drag the window
    // in front is the one the tab is leaving.
    sidebar.onTabDropped = { [weak self] tab, placement in
      let (before, after): (String, String) =
        switch placement {
        case .before(let anchor): (anchor, "")
        case .after(let anchor): ("", anchor)
        case .end: ("", "")
        }
      Core.info("tab.dropped", ["tab": tab, "before": before, "after": after])
      guard let self else { return }
      Self.dropTab(tab, before: before, after: after, in: name) { [weak self] why in
        if let why { self?.tell(TabRefusal.move, why) }
      }
    }
    // Both halves name their subject outright rather than leaving it to whatever has the
    // keyboard: the row somebody double-clicked is very often a pane the window is not showing,
    // which is what the list is for.
    sidebar.onRowRenamed = { [weak self] row in
      guard let self else { return }
      if let pane = row.pane {
        rename(pane: pane)
      } else if row.isTab {
        rename(tab: row.tab)
      }
    }
    sidebar.onRowMenu = { [weak self] row in self?.menu(for: row) }
    sidebar.onHelpersMenu = { [weak self] row in self?.helpersMenu(for: row) }
    sidebar.onConversationMenu = { [weak self] conversation in
      self?.groupMenu(daemon: conversation.daemon, group: conversation.group)
    }
    sidebar.onProblemRemedied = { [weak self] problem in
      // A restart ends the agent, so it asks first, as the menus' Restart Agent does.
      if case .restartAgent(let restart) = problem.remedy?.request.payload {
        self?.confirmRestart(PaneKey(daemon: restart.daemonID, pane: restart.paneID))
      } else {
        self?.speaking {
          Core.remedy(of: problem) { done in
            if !done { Beep.play() }
          }
        }
      }
    }
    surfaces.menu = { [weak self] pane, side in self?.menu(forPane: pane, splitSide: side) }
    surfaces.refused = { [weak self] in self?.tell($0, $1) }
    surfaces.keepCanvas = { [weak self] pane in self?.keepOrMoveCanvas(pane) ?? false }
    applyTitle()
  }

  /// Takes on the name the core opened this window as, and from then on receives the events
  /// that carry it. Says whether there was one, which is whether a session is behind the window.
  @discardableResult
  public func opened(as name: String?) -> Bool {
    guard let name, !name.isEmpty else { return false }
    self.name = name
    Windows.register(self)
    if frameAwaitsName, window.isVisible { reportFrame() }
    frameAwaitsName = false
    claimPendingCanvases()
    if window.isKeyWindow { Windows.cameToTheFront(self) }
    return true
  }

  /// Opens the window where it was left.
  ///
  /// The frame is applied before the window is on screen rather than after, because the core's
  /// events arrive a run-loop turn later and a window that jumps from the middle of the display
  /// to its real size is a jump somebody sees on every launch. That is the same split
  /// `Core.appearance()` makes against `AppearanceChanged`.
  ///
  /// The screens go with the question because only this layer can ask the platform for them.
  /// Where the window lands is the core's answer: a rectangle saved on a display that is gone
  /// comes back fitted to one that is here. `frame` is a place a person has just chosen, which
  /// comes before any other.
  public func show(at frame: CGRect? = nil) {
    let screens = NSScreen.screens.map(\.visibleFrame)
    let restoring =
      frame.map { Core.WindowFrame(rect: $0, fullScreen: false) }
      ?? speaking { Core.windowFrame(screens: screens) }
    if let saved = restoring.rect {
      let rect = Self.atLeastSmallest(saved, screens: screens)
      window.setFrame(rect, display: false)
      settledFrame = rect
    }
    // A window opening somewhere unexpected is a thing people report and cannot otherwise
    // evidence: what was saved, what the screens were, and what came back are three answers a
    // screenshot cannot give. The full-screen half is here because nothing else records it -
    // a space that fails to open leaves a window at its ordinary size and says nothing.
    Core.info(
      "window.frame.restored",
      [
        "frame": restoring.rect.map(described) ?? "(none)",
        "full_screen": String(restoring.fullScreen),
        "screens": screens.map(described).joined(separator: " "),
      ])
    window.makeKeyAndOrderFront(nil)
    // AppKit reports occlusion only when it changes, and a window that opens covered never does.
    surfaces.window(visible: window.occlusionState.contains(.visible))
    // Where it actually opened, rather than where it wished to. A first launch has no saved
    // rectangle at all and a restored one may have been fitted to a different display, so
    // without this the core would hold neither until somebody moved the window. Nobody moved
    // it here, so a frame the workstation's daemon records for it stands.
    placed = frame == nil ? window.frame : nil
    reportFrame()
    // After that report, so the rectangle the window comes back out to is on the record before
    // the space takes it. The delegate reports the full-screen itself.
    if restoring.fullScreen {
      window.toggleFullScreen(nil)
    }
  }

  /// Renders what the core says this window is showing.
  ///
  /// Whole-view and idempotent, so applying the same one twice is applying it once. Panes that
  /// survive keep their surfaces, and a pane that goes off screen is handed back rather than
  /// torn down - a surface belongs to its pane, and outlives every tab that shows it
  /// (`architecture.md`, a surface belongs to its pane).
  public func apply(_ contents: WindowContents) {
    if contents.keyboard == nil, let previous = keyboardKey, isFirstResponder(inside: previous) {
      window.makeFirstResponder(nil)
    }
    // Before the tab applies, so what is left over waits off screen with its bridge running,
    // which is what makes returning to a tab free rather than the half-second its machine takes
    // to open another ssh session. A tree not described yet keeps what the tab has.
    let keeping = contents.tab == nil ? [] : tabView.onScreenInTab
    machines = contents.machines
    tabView.apply(contents) { covered in
      surfaces.park(
        everythingBut: (contents.panes ?? keeping).union(contents.windowFloatingPanes)
          .union(covered))
    }
    // After the surfaces exist, because a surface is what carries a size. Every pane every
    // time: the core sends the whole view, so this is idempotent by the same argument the rest
    // of this function is - and the surface itself skips a number it already has, which is what
    // stops a publish per agent transition from reflowing the window.
    for leaf in contents.leaves {
      guard let content = tabView.chrome(for: leaf.key)?.content else { continue }
      report(content.setFontSizeOffset(leaf.fontSizeOffset))
      if let info = leaf.canvas, let canvas = content as? CanvasView { canvas.apply(canvas: info) }
    }
    // A pane this view just made has no header yet; one that has its row ignores it.
    headers.refreshAll()

    if let previous = keyboardKey, previous != contents.keyboard {
      surfaces.chrome(for: previous)?.terminal?.exitCopyMode()
    }
    keyboardKey = contents.keyboard
    sidebar.activeZoom = contents.tab.map { ($0, contents.zoomedPaneIDs) }
    tabTileCount = contents.tabTileCount
    applyConversationMembers()
    sidebar.apply(roster: roster, agents: agents, keyboard: keyboardKey)
    empty.apply(showing: contents.tab != nil && (contents.tree != nil || contents.floating.isEmpty))
    applyTitle()
    overlays.setNeedsLayout()
    pluginPrompts.placesChanged()
  }

  /// Whether what a pane draws has this window's keyboard, and not a bar or a field beside it.
  private func isFirstResponder(inside pane: PaneKey) -> Bool {
    guard let view = surfaces.chrome(for: pane)?.content.view,
      let responder = window.firstResponder as? NSView
    else { return false }
    return responder.isDescendant(of: view)
  }

  func ask(_ prompt: Core.PluginPrompt, in pane: PaneKey) {
    pluginPrompts.ask(prompt, in: pane)
  }

  func withdrawQuestion(daemonID: String, id: UInt64) {
    pluginPrompts.withdraw(daemonID: daemonID, id: id)
  }

  func omniBarMoved() {
    overlays.setNeedsLayout()
    if !omniBar.isShown { pluginPrompts.placesChanged() }
  }

  private func makeContent(for pane: PaneTree.Leaf) -> any PaneContent {
    if let group = pane.conversation {
      let view = ConversationPaneView(
        group: group, requests: .core(window: { [weak self] in self?.name ?? "" }, pane: pane.key))
      view.host.take(bindings: bindings)
      view.host.mayTakeKeyboard = { [weak self] in self?.keyboardKey == pane.key }
      view.host.onLink = { [weak self] url, group in
        self?.open(messageLink: url, daemon: group.daemon, group: group.group)
      }
      view.host.thread.onMessagesMoved = { [weak self] in self?.overlays.messagesMoved() }
      return view
    }
    guard let info = pane.canvas else { return SurfaceView(frame: .zero) }
    return makeCanvas(for: pane.key, showing: info)
  }

  func makeCanvas(for pane: PaneKey, showing info: CanvasInfo) -> CanvasView {
    if let canvas = Self.takePendingCanvas(pane) {
      adopt(canvas, showing: info)
      return canvas
    }
    for case let origin as ZenoWindow in Windows.all where origin !== self {
      if let canvas = origin.takeCanvas(pane) {
        adopt(canvas, showing: info)
        return canvas
      }
    }
    let canvas = CanvasView(
      pane: pane, revision: info.revision, title: info.title, source: canvasPages,
      terminalAppearance: Core.appearance().pane)
    bindCanvas(canvas)
    return canvas
  }

  private func bindCanvas(_ canvas: CanvasView) {
    let pane = canvas.pane
    canvas.openLink = { [weak self] url in self?.open(canvasLink: url, in: pane) }
    canvas.sendKey = { [weak self, unowned canvas] event in
      self?.speaking {
        Core.sendCanvasKey(event, to: pane, inAddressField: canvas.isEditingAddress)
      } ?? false
    }
    canvas.onFilesDropped = { [weak self] paths in
      FileDrag.tell(Core.dropFiles(paths, on: pane, at: nil), over: self?.window)
    }
    canvas.onPaneFilesDropped = { [weak self] files in
      FileDrag.tell(Core.dropFiles(files, on: pane, at: nil), over: self?.window)
    }
    canvas.onBridgeCall = { [weak self] pane, call, reply in
      guard let self else { return reply(.refused("this canvas's window has closed")) }
      self.carryOut(call, from: pane, reply: reply)
    }
    canvas.onPageTitleChanged = { [weak self] title in
      self?.sidebar.apply(pageTitle: title, for: pane)
    }
    canvas.reportScriptErrors = { [weak self] pane, revision, errors in
      guard let self else { return }
      Core.reportCanvasScriptErrors(errors, of: pane, revision: revision, window: self.name)
    }
    canvas.requestStep = { [weak self] step in
      self?.speaking {
        Core.canvasNavigate(step.wire, pane: pane) { [weak self] refused in
          self?.beepUnless(refused == nil)
        }
      }
    }
    canvas.forward = { [weak self] url, pageID, answered in
      guard let self else { return answered(.refused("this canvas's window has closed")) }
      Core.canvasForward(url, from: pane, pageID: pageID, window: self.name, then: answered)
    }
  }

  private func adopt(_ canvas: CanvasView, showing info: CanvasInfo) {
    bindCanvas(canvas)
    canvas.setPageSource(canvasPages)
    canvas.apply(canvas: info)
    if canvas.titleIsFromPage { sidebar.apply(pageTitle: canvas.title, for: canvas.pane) }
    canvas.request(info.revision)
  }

  private func takeCanvas(_ pane: PaneKey) -> CanvasView? {
    guard let chrome = surfaces.chrome(for: pane), chrome.canvas != nil else { return nil }
    findBar?.close(over: chrome)
    sidebar.apply(pageTitle: nil, for: pane)
    return surfaces.takeCanvas(pane)
  }

  private static func takePendingCanvas(_ pane: PaneKey) -> CanvasView? {
    let pending = pendingCanvases.removeValue(forKey: pane)
    pending?.expiry.cancel()
    return pending?.canvas
  }

  static func resetPendingCanvas(_ pane: PaneKey) {
    pendingCanvases[pane]?.canvas.resetDocument()
  }

  static func deliverToPendingCanvas(_ pane: PaneKey, event: CanvasPageEvent) {
    pendingCanvases[pane]?.canvas.receive(event)
  }

  private func claimPendingCanvases() {
    for (pane, pending) in Self.pendingCanvases where pending.destination == name {
      guard let canvas = Self.takePendingCanvas(pane) else { continue }
      if let info = Core.canvas(pane, in: name) {
        adopt(canvas, showing: info)
        surfaces.park(canvas)
      } else {
        canvas.tearDown()
      }
    }
  }

  private func keepOrMoveCanvas(_ pane: PaneKey) -> Bool {
    let windows = Windows.all.compactMap { $0 as? ZenoWindow }
    // The source can lose its roster entry before the destination receives a view or roster.
    // Read the core's current placement before tearing down a canvas that disappeared here.
    for destination in windows {
      guard let info = Core.canvas(pane, in: destination.name) else { continue }
      if destination === self { return true }
      guard destination.surfaces.chrome(for: pane) == nil, let canvas = takeCanvas(pane)
      else { return false }
      destination.adopt(canvas, showing: info)
      destination.surfaces.park(canvas)
      return true
    }
    // Workspace sync may publish the departure before asking AppKit to open the destination.
    guard let destination = Core.unopenedCanvasWindow(pane, from: name),
      let canvas = takeCanvas(pane)
    else { return false }
    Self.takePendingCanvas(pane)?.tearDown()
    let expiry = Task { @MainActor in
      // A saved tab can belong to a window that never opens.
      try? await Task.sleep(for: .seconds(10))
      guard !Task.isCancelled else { return }
      Self.pendingCanvases.removeValue(forKey: pane)?.canvas.tearDown()
    }
    Self.pendingCanvases[pane] = PendingCanvas(
      canvas: canvas, destination: destination, expiry: expiry)
    return true
  }

  /// Carries out what a canvas's page asked for through `window.zeno`. A question its action
  /// asks is drawn over this window like any plugin's, and the page hears how the action
  /// ended, whatever the answer was.
  private func carryOut(
    _ call: CanvasBridgeCall, from pane: PaneKey, reply: @escaping CanvasBridgeReply
  ) {
    // Held until the answer comes, as for an action the person ran: a question that arrives
    // after this window has closed still has to be answered.
    let prompts = pluginPrompts
    Core.canvasBridge(call, from: pane, window: name) { answer in
      if case .canvasBridgePosted(let posted) = answer {
        return reply(.posted(group: posted.group, seq: posted.seq))
      }
      prompts.follow(Core.PluginActionStep(answer)) { ended in
        switch ended {
        case .done(let text, let json): reply(.ran(text: text, json: json))
        case .failed(let reason), .undelivered(let reason): reply(.refused(reason))
        case .asks: break
        }
      }
    }
  }

  public func apply(pane: PaneKey, agent: PaneAgent) {
    let rangBefore = agents[pane]?.rang
    agents[pane] = agent
    for conversation in visibleConversations {
      conversation.host.members.apply(pane: pane, agent: agent)
    }
    banners.refreshAuthors()
    // Whether or not it is on screen. A pane parked off screen keeps its header drawn, so the
    // tab somebody switches back to is right on its first frame rather than on the agent's next
    // transition.
    headers.apply(pane: pane, agent: agent)
    if Self.bellBouncesDock(
      rang: agent.rang, rangBefore: rangBefore, appActive: NSApp.isActive,
      quiet: namedPane(pane)?.quiet ?? false)
    {
      NSApp.requestUserAttention(.informationalRequest)
    }
    sidebar.apply(roster: roster, agents: agents, keyboard: keyboardKey)
  }

  /// One Dock bounce per bell nobody heard, as Terminal and Ghostty do for a bell in the
  /// background: informational, so it stops by itself rather than until Zeno is clicked. Never
  /// for a quiet pane, whose bell only marks its row, a mark seen by looking, nor for the first
  /// state a window hears of a pane (`rangBefore` nil): a window that has just opened is told of
  /// bells that rang before it did.
  nonisolated static func bellBouncesDock(
    rang: Bool, rangBefore: Bool?, appActive: Bool, quiet: Bool
  ) -> Bool {
    rang && rangBefore == false && !appActive && !quiet
  }

  /// Everything the daemons hold, whether or not this window is showing it.
  ///
  /// The list is the half of the founding desideratum the window cannot carry on its own: a
  /// pane off screen has no border to colour, and it is the one most likely to have
  /// finished while nobody was looking.
  public func apply(_ roster: Roster) {
    self.roster = roster
    dropQuestionAboutNothing()
    let panes = Set(roster.panes.map(\.key))
    for case let other as ZenoWindow in Windows.all where other !== self {
      pluginPrompts.takeOver(from: other.pluginPrompts, for: panes)
    }
    surfaces.apply(roster)
    sidebar.helpersOpen = Set(
      (roster.panes + roster.hiddenPanes).filter(\.helpersOpen).map(\.key))
    sidebar.apply(roster: roster, agents: agents, keyboard: keyboardKey)
    headers.apply(roster: roster, agents: agents)
    banners.refreshAuthors()
    for conversation in visibleConversations { conversation.host.members.apply(roster: roster) }
    omniBar.refresh()
    applyBadges()
  }

  /// The sheet last raised about a pane or a tab, and whether any window still holds that.
  private var question: (sheet: NSWindow, isHere: () -> Bool)?
  private var questionGoing: Task<Void, Never>?
  private var closingPanes = Set<PaneKey>()

  /// How long what a sheet asks about has to be missing before the sheet goes. A pane moving to
  /// another window is in neither's roster for a moment, and one whose daemon restarts is in none
  /// until it is back.
  static let missingBeforeSheetGoes: Duration = .seconds(2)

  /// How long a numbered chord has to be held before the numbers appear over the panes.
  ///
  /// It exists to stop a tab jump you make and finish in one motion from flashing the numbers
  /// on the way past. Settled by driving it rather than by argument, and zero and 50ms were
  /// both tried and rejected on the way here: below about a tenth of a second the flash is
  /// still there, and a flash is worse than a wait nobody notices.
  ///
  /// The reveal goes through `asyncAfter` whatever this is, so it lands a runloop turn after
  /// the roster that caused it rather than inside it. That stays true at zero, which is what
  /// makes taking the delay away again a change of one constant rather than of a code path.
  private static let badgeDelay: TimeInterval = 0.12

  /// Whether a chord is being typed right now, which is not yet whether the badges are drawn.
  private var badgesWanted = false
  private var badgesShown = false

  /// Which arming the pending reveal belongs to, so a chord that ends inside the delay cancels
  /// it rather than flashing a moment later over a window that has moved on.
  private var badgeGeneration = 0

  /// Reveals or hides the numbers over the panes, following the chord being typed.
  ///
  /// One timer for the window rather than one per pane: fifteen panes revealing themselves on
  /// fifteen independent deadlines is fifteen chances to disagree about what moment it is.
  private func applyBadges() {
    let wanted = roster.numbering.isHalfTyped
    guard wanted != badgesWanted else {
      // The chord has not started or ended, but the panes under it may have. Redrawn so a pane
      // that opened mid-gesture carries its number.
      drawBadges()
      return
    }
    badgesWanted = wanted
    badgeGeneration += 1
    guard wanted else {
      badgesShown = false
      drawBadges()
      return
    }
    drawBadges()
    let arming = badgeGeneration
    DispatchQueue.main.asyncAfter(deadline: .now() + ZenoWindow.badgeDelay) { [weak self] in
      guard let self, self.badgeGeneration == arming else { return }
      self.badgesShown = true
      self.drawBadges()
    }
  }

  /// Hands every pane the press that would reach it now, or zero while none would.
  ///
  /// The press comes off the roster, which is the same field the agent list draws - so the
  /// digit over a pane and the second digit beside its row are one answer rather than two.
  ///
  /// Gated on the tab being armed rather than on the press being non-zero, because a pane row
  /// carries its whole chord whether or not anything has been pressed. A first press does put
  /// the tab it named on screen, so in practice the panes with badges are the ones visible -
  /// but a window that drew badges because a pane happened to carry a number would be one
  /// closed tab away from drawing them for a gesture nobody made.
  private func drawBadges() {
    for tab in roster.tabs {
      let reached = badgesShown && tab.armed
      for pane in tab.panes {
        surfaces.chrome(for: pane.key)?.apply(badge: reached ? pane.press : 0)
      }
    }
  }

  /// Takes what the keyboard is holding, and ends a numbered chord that was still being typed.
  ///
  /// Only while a press has named a tab -
  /// so an idle window makes no round trip for the ⌘ every other shortcut is held with.
  private func apply(held: NSEvent.ModifierFlags) {
    guard NumberedChord.ends(numbering: roster.numbering, held: held, chord: chordModifiers)
    else { return }
    Core.endNumberedChord()
  }

  /// What the window should be showing of itself, as the core decided it.
  ///
  /// Applied rather than toggled: the core holds the answer and sends it whole, including
  /// once at startup, so this window never has a default of its own to disagree with.
  public func apply(presentation: Presentation) {
    sidebar.needsYouFolded = presentation.needsYouFolded
    split.sidebarShown = presentation.sidebar
    split.sidebarWidth = presentation.sidebarWidth
    if sidebar.hiddenCollapsed != presentation.hiddenCollapsed {
      sidebar.hiddenCollapsed = presentation.hiddenCollapsed
      sidebar.apply(roster: roster, agents: agents, keyboard: keyboardKey)
    }
    overlays.setNeedsLayout()
  }

  /// Says so when the renderer would not size a pane's text.
  ///
  /// Nothing in the suite can catch this: the actions are named by string, and validating one
  /// needs a live surface. So a version bump that renamed them shows up here rather than as a
  /// chord that quietly does nothing.
  private func report(_ refused: [String]) {
    guard !refused.isEmpty else { return }
    Core.warn(
      "renderer.action.refused",
      [
        "actions": refused.joined(separator: ", "),
        "impact": "the text in this pane is whatever size it already was, and the chord that "
          + "asked will keep doing nothing",
        "check": "whether libghostty renamed these between deps/ghostty.pin bumps; Zeno "
          + "names them as strings and nothing else can tell",
      ])
  }

  /// Repaints the window after the config file was read again.
  ///
  /// The panes are libghostty's to repaint and the chrome is Zeno's, which is the same split
  /// the launch path makes - the core sends one answer and the shell hands each half to whoever
  /// draws it. `adoptChrome` is that launch path's own call, used here rather than repeated, so
  /// the two cannot end up applying different subsets of it.
  public func apply(appearance: Core.Appearance) {
    WindowLook.current.apply(to: window)
    for divider in dividers() {
      divider.recolor()
    }
    // The rings and the roster's dots are drawn from the same table, so both have to be told.
    // Nothing else repaints them: a border is applied when a state changes, and a saved file
    // changes no state.
    for chrome in surfaces.chromes {
      chrome.recolor()
      (chrome.content as? CanvasView)?.apply(terminalAppearance: appearance.pane)
    }
    sidebar.reloadColors()
    // The conversation and the banner draw in the terminal's colors, which are what changed.
    PaneLookBoard.shared.refresh()
    omniBar.recolor()
    pluginPrompts.recolor()
    overlays.refresh()
  }

  /// Takes the chords the config file now says, after it was read again. The menu bar, which is
  /// where the platform dispatches a chord from, is the app's and is rebuilt once beside this.
  public func apply(bindings: [Core.Binding]) {
    // The empty window names a chord, so a rebind has to reach it too. A window sitting empty
    // while somebody edits the config file is exactly when a stale hint would be read.
    self.bindings = bindings
    applyEmptyMessage()
    shortcuts.apply(bindings: bindings)
    omniBar.apply(bindings: bindings, hasPane: keyboardKey != nil)
    // Rebinding the nine onto another modifier moves which release ends a two-stage chord, and
    // a stale answer here is a gesture that either never ends or ends on the wrong key.
    chordModifiers = NumberedChord.modifiers(bindings)
    for chrome in surfaces.chromes {
      (chrome.content as? ConversationPaneView)?.host.take(bindings: bindings)
    }
    overlays.refresh()
  }

  /// Every divider on screen.
  private func dividers() -> [DividerView] {
    var found: [DividerView] = []
    var pending: [NSView] = [split]
    while let view = pending.popLast() {
      if let divider = view as? DividerView { found.append(divider) }
      pending.append(contentsOf: view.subviews)
    }
    return found
  }

  public func apply(daemon: String, health state: String, detail: String) {
    let returned = state == "connected" && health[daemon].map { $0.state != "connected" } == true
    health[daemon] = DaemonHealth(state: state, detail: detail)
    if state != "connected" { pluginPrompts.connectionLost(to: daemon) }
    if returned {
      for chrome in surfaces.chromes {
        guard let canvas = chrome.content as? CanvasView, canvas.pane.daemon == daemon else {
          continue
        }
        canvas.daemonReturned()
      }
    }
    applyTitle()
    applyEmptyMessage()
  }

  /// What the empty window says, which names the daemons still being attached.
  private func applyEmptyMessage() {
    let connecting = health.filter { $0.value.state == "connecting" }.keys.sorted()
    empty.apply(EmptyWindow.message(bindings: bindings, connecting: connecting))
  }

  /// A window with no daemon behind it: one surface running the user's shell.
  ///
  /// Not a degenerate case of the above, and deliberately not made to look like one. There is
  /// no pane, no core-published view and no control stream to put keystrokes on, so this
  /// renders and swallows the keyboard - which the title says, because a terminal that
  /// ignores you and does not explain itself is the worst thing this app could ship.
  public func showRendererCheck() {
    rendererCheck = true
    let terminal = SurfaceView(frame: tabView.bounds)
    let chrome = PaneChrome(frame: tabView.bounds, content: terminal)
    tabView.addSubview(chrome)
    chrome.autoresizingMask = [.width, .height]
    tabView.layoutSubtreeIfNeeded()
    TerminalBridge.attachSurface(
      to: terminal, renderer: renderer, paneID: nil,
      command: ProcessInfo.processInfo.environment["SHELL"],
      typeable: false)
    applyTitle()
  }

  /// Opens a link somebody cmd-clicked in a pane, on this Mac, if `LinkPolicy` allows it.
  ///
  /// A web link in a devenv pane opens here like one in a laptop pane: the browser is on this
  /// machine, and the address means the same from either.
  ///
  /// Except a link to a port on the loopback of a devenv (`http://localhost:3000`), which means
  /// that machine's port and not this one's: the core forwards the port here first and answers
  /// with where to open it (`openForwarded`).
  private func open(_ link: OpenedLink, onThisMachine: Bool, pane: PaneKey) {
    let decision = LinkPolicy.decide(link, onThisMachine: onThisMachine)
    if !onThisMachine, case .open(let url) = decision, LinkPolicy.isWebLink(link) {
      switch Core.openPaneLink(url.absoluteString, in: pane) {
      case .success(true): return
      case .success(false): break
      case .failure(let failure):
        Beep.play()
        failure.show(
          title: "The link could not be opened", in: window, loggedAs: "pane_link.refused")
        return
      }
    }
    LinkPolicy.open(
      decision, on: window, daemon: pane.daemon, opening: openExternalURL,
      saying: "A program in this pane linked some text to this address, which the screen does "
        + "not show.")
  }

  /// Opens a link from a canvas's page. Judged as a hyperlink, whose target the page's text need
  /// not show.
  private func open(canvasLink url: URL, in pane: PaneKey) {
    speaking {
      open(
        OpenedLink(kind: .hyperlink, url: url.absoluteString),
        onThisMachine: machines[pane.daemon]?.remote != true, pane: pane)
    }
  }

  func openTerminalLink(_ request: Zeno_Request, onThisMachine: Bool, pane: PaneKey) {
    speaking {
      CustomLinks.follow(
        request, prompts: pluginPrompts,
        open: { open($0, onThisMachine: onThisMachine, pane: pane) },
        refused: { tell("The link could not be opened", $0) })
    }
  }

  /// Opens a link in a message, in a banner or a conversation, if `LinkPolicy` allows it.
  func open(messageLink url: URL, daemon: String, group: String) {
    LinkPolicy.open(
      LinkPolicy.decide(messageLink: url, group: group), on: window, daemon: daemon,
      opening: openExternalURL,
      saying: "A message in \(group) linked some text to this address, which the message does "
        + "not show.")
  }

  /// Gives a terminal its surface and starts the bridge that paints it.
  private func startTerminal(
    _ terminal: SurfaceView, on machine: WindowContents.Machine?, pane: PaneTree.Leaf
  ) {
    headers.refresh(pane.key)
    let onThisMachine = machine?.remote != true
    let key = pane.key
    terminal.onOpenLink = { [weak self] link in
      self?.open(link, onThisMachine: onThisMachine, pane: key)
    }
    terminal.onCustomLinkClick = { [weak self, weak terminal] matched in
      // A Cmd-click on a rule that pins its card pins it; the card's button follows the link.
      if terminal?.linkMatchClicked(matched) == true { return }
      self?.followCustomLink(matched, pane: key, onThisMachine: onThisMachine)
    }
    terminal.onFollowLinkMatch = { [weak self] matched in
      self?.followCustomLink(matched, pane: key, onThisMachine: onThisMachine)
    }
    terminal.pane = key
    terminal.onLinkMatchChanged = { [weak self] in self?.overlays.refresh() }
    terminal.takeFiles(for: key, alertsOver: { [weak self] in self?.window })
    TerminalBridge.start(
      terminal, on: machine, pane: pane, renderer: renderer, executable: executable)
  }

  private func followCustomLink(_ matched: CustomLinkMatch, pane: PaneKey, onThisMachine: Bool) {
    guard let request = Core.terminalLinkClick(matched, in: pane, window: name) else { return }
    openTerminalLink(request, onThisMachine: onThisMachine, pane: pane)
  }

  /// Says why this window is showing nothing, when it was asked to show something.
  ///
  /// The core has already explained itself on stderr and in the log. This is the part a user
  /// who is looking at the window can see, and without it an empty window titled as the
  /// renderer check reads as though the pane they named was fine.
  public func report(problem: String) {
    self.problem = problem
    applyTitle()
  }

  /// Asks whether to send a paste the pane's daemon held, and sends it on a yes.
  public func hold(_ held: HeldPaste) {
    heldPastes.hold(held)
  }

  public func apply(pane: PaneKey, imagePasting: Bool, error: String) {
    surfaces.chrome(for: pane)?.showImagePaste(imagePasting)
    if !error.isEmpty { ImagePasteFailure.show(error, in: window) }
  }

  public func apply(pane: PaneKey, fileCopying: Bool, error: String) {
    surfaces.chrome(for: pane)?.showFileCopy(fileCopying)
    if !error.isEmpty { refuseDrop(error) }
  }

  public func refuseDrop(_ error: String) {
    PaneActionFailure(error).show(
      title: FileDrag.notDropped, in: window, loggedAs: "file_drop.refused")
  }

  public func openForwarded(link url: String, error: String) {
    guard error.isEmpty, let link = URL(string: url) else {
      Beep.play()
      PaneActionFailure(error.isEmpty ? "the forwarded link was malformed" : error).show(
        title: "The link could not be opened", in: window, loggedAs: "pane_link.refused")
      return
    }
    NSWorkspace.shared.open(link)
  }

  /// Comes to the front, with its window made key.
  public func raise() {
    if window.isMiniaturized { window.deminiaturize(nil) }
    window.makeKeyAndOrderFront(nil)
  }

  public func close() {
    window.performClose(nil)
  }

  /// The human's groups, which the list draws under its tabs.
  public func apply(groups: [SidebarModel.MessageGroup]) {
    sidebar.groups = groups
    sidebar.apply(roster: roster, agents: agents, keyboard: keyboardKey)
    banners.refreshAuthors()
  }

  public func apply(asking: [AskingEntry]) {
    sidebar.asking = asking
  }

  public func apply(copies: [RunningCopy]) {
    sidebar.apply(copies: copies)
    floatingCopies.copies.show(copies)
    placeCopies()
  }

  private func placeCopies() {
    floatingCopies.isHidden = split.sidebarVisible || floatingCopies.copies.rows.isEmpty
  }

  /// Everything wrong with the window, for the roster to say properly and the title to count.
  ///
  /// Both, because the roster is the only one that can carry a sentence and it is not always on
  /// screen. A window narrowed below the width a list needs would otherwise report a broken
  /// config exactly the way Zeno used to: not at all.
  public func apply(problems: [Problem]) {
    outstanding = problems
    sidebar.apply(problems: problems)
    applyTitle()
  }

  /// The daemon whose health the title should report, which is the unhappiest one.
  ///
  /// A window showing two daemons has two answers and one title bar. Reporting the worst
  /// names a session that is not being kept up to date; reporting anything else would let a
  /// stale devenv sit behind a title that says everything is fine, which is the failure the
  /// health state exists to prevent.
  ///
  /// Nothing attached is disconnected rather than fine, because a window with no daemon
  /// behind it is not a healthy window.
  private var worstHealth: (daemon: String, state: String, detail: String) {
    let ranked = ["connected": 0, "": 0, "connecting": 1, "stale": 1, "disconnected": 2]
    guard
      let worst = health.max(by: { (ranked[$0.value.state] ?? 3) < (ranked[$1.value.state] ?? 3) })
    else {
      return ("", "disconnected", "")
    }
    return (worst.key, worst.value.state, worst.value.detail)
  }

  private func applyTitle() {
    let (daemon, state, detail) = worstHealth
    window.title = PaneAppearance.title(
      hasPane: keyboardKey != nil,
      health: state, detail: detail, daemon: daemon,
      problem: problem, rendererCheck: rendererCheck,
      unseenProblems: split.sidebarVisible ? 0 : outstanding.count)
    var notices = [problem].compactMap { $0 }
    if rendererCheck {
      notices.append("Renderer check. Keyboard input is disconnected.")
    }
    if !health.isEmpty,
      let daemonStatus = PaneAppearance.daemonStatus(health: state, detail: detail, daemon: daemon)
    {
      notices.append(daemonStatus)
    }
    if !split.sidebarVisible { notices.append(contentsOf: outstanding.map(\.detail)) }
    split.statusText = notices.isEmpty ? nil : notices.joined(separator: "\n\n")
  }
}

/// Whether anybody is looking at this window.
///
/// The only input to agent state that no daemon can supply. `done` is `idle` on a pane nobody
/// looked at, and no daemon can see a window's focus - so without this, a window sitting behind
/// a browser while an agent finishes would report `idle`: "nothing needs you", at the one
/// moment something does. The core decides what this means; this only says it happened.
///
/// Key window rather than app activation, because the question is whether this window was
/// being looked at. An app can be frontmost with this window behind its own settings sheet,
/// and the agent that finished underneath was no more seen than if the app were hidden.
extension ZenoWindow: NSMenuItemValidation {
  /// Greys out Send Message unless a banner's reply field or the message box holds the keyboard,
  /// Leave Conversation unless a conversation is shown, and every action about the keyboard's
  /// pane while one covers it.
  ///
  /// While a sheet is up, greys out every action on what is under it. AppKit still presses a menu
  /// item's chord then, so a second Close Pane would queue a second sheet that closes the pane
  /// after the first is answered, and the omni bar would take the keyboard from behind the sheet.
  ///
  /// Greys out Select Pane Asking while nothing asks, so the menu says there is nowhere to go
  /// before anybody tries, and Compact Agent while the keyboard's pane has no agent its daemon
  /// can compact. AppKit asks as the menu opens and as the item's chord is pressed; both answers
  /// are ones the core already sent, so validating asks it nothing. Every other item this window
  /// targets is always available.
  ///
  /// Quiet Pane is checked while the keyboard's pane is quiet.
  public func validateMenuItem(_ item: NSMenuItem) -> Bool {
    let keyboard = namedPane(keyboardKey)
    if item.action == #selector(quietPane(_:)) {
      item.state = keyboard?.quiet == true ? .on : .off
    }
    if let action = item.action, Self.typeActions.contains(action) {
      item.isHidden = keyboard?.typeRestarts != true
      item.allowsKeyEquivalentWhenHidden = true
    }
    if isUnderSheet, let action = item.action, !Self.sheetless.contains(action) {
      return action == #selector(selectAllInPane(_:)) && textBeingEdited != nil
    }
    if item.action == #selector(runBoundPluginAction(_:)),
      let actionID = BoundAction.name(of: item),
      actionID == "tour.start"
    {
      return !SetupSheet.shared.isPresented
        && speaking { Core.hasPluginAction(actionID) }
    }
    if item.action == #selector(toggleFloatingPane(_:)) { return tabView.topFloat != nil }
    if item.action == #selector(restoreFloatingPane(_:)) {
      return tabView.lastMinimizedFloat != nil
    }
    switch item.action {
    case #selector(addPaneToZoom(_:)): return zoomMenu(for: keyboardKey)?.canAdd ?? false
    case #selector(removePaneFromZoom(_:)): return zoomMenu(for: keyboardKey)?.canRemove ?? false
    case #selector(unzoomTab(_:)): return zoomMenu(for: keyboardKey)?.canUnzoom ?? false
    default: break
    }
    return Self.isAvailable(
      item.action, keyboard: keyboard,
      replying: overlays.holdsKeyboard || focusedConversation?.host.holdsKeyboard == true,
      conversationFocused: focusedConversation != nil,
      urlCanvasFocused: keyboardKey.flatMap(webCanvas) != nil,
      markableUnread: keyboardKey.flatMap { agents[$0]?.markableUnread } ?? false)
  }

  /// Whether a sheet covers this window, which keeps the menus, chords and lists off what is under
  /// it.
  var isUnderSheet: Bool { window.attachedSheet != nil }

  /// The actions that touch nothing a sheet covers.
  private static let sheetless: Set<Selector> = [
    #selector(newWindow(_:)), #selector(reopenWindow(_:)), #selector(reloadConfig(_:)),
  ]

  /// The pane's canvas, while it shows a URL canvas's page.
  func webCanvas(_ pane: PaneKey) -> CanvasView? {
    guard let canvas = surfaces.chrome(for: pane)?.content as? CanvasView, canvas.showsWebPage
    else { return nil }
    return canvas
  }

  /// `keyboard` is the roster's row for the pane the keyboard is on, if the roster has one.
  static func isAvailable(
    _ action: Selector?, keyboard: Roster.Pane? = nil, replying: Bool = false,
    conversationFocused: Bool = false, urlCanvasFocused: Bool = false, markableUnread: Bool = false
  ) -> Bool {
    if conversationFocused, let action, terminalActions.contains(action) { return false }
    return switch action {
    case #selector(canvasFocusURL(_:)), #selector(canvasReload(_:)), #selector(canvasBack(_:)),
      #selector(canvasForward(_:)):
      urlCanvasFocused
    case #selector(sendMessage(_:)): replying
    case #selector(closeConversation(_:)): conversationFocused
    case #selector(focusPaneAsking(_:)): Core.anythingAsking
    case #selector(compactAgent(_:)): keyboard?.compactable ?? false
    case #selector(clearAgent(_:)): keyboard?.clearable ?? false
    case #selector(restartAgent(_:)): !(keyboard?.resumesAs.isEmpty ?? true)
    case #selector(restartPaneType(_:)), #selector(startPaneTypeOver(_:)):
      keyboard?.typeRestarts ?? false
    case #selector(markUnread(_:)): markableUnread
    case #selector(floatPane(_:)), #selector(floatPaneInWindow(_:)):
      keyboard != nil && keyboard?.floatingMinimized == nil
    case #selector(tilePane(_:)), #selector(minimizeFloatingPane(_:)),
      #selector(raiseFloatingPane(_:)), #selector(lowerFloatingPane(_:)):
      keyboard?.floatingMinimized == false
    default: true
    }
  }
}

extension ZenoWindow {
  static let typeActions: Set<Selector> = [
    #selector(restartPaneType(_:)), #selector(startPaneTypeOver(_:)),
  ]

  static let terminalActions: Set<Selector> = [
    #selector(restartPaneType(_:)), #selector(startPaneTypeOver(_:)),
    #selector(compactAgent(_:)), #selector(clearAgent(_:)), #selector(restartAgent(_:)),
    #selector(markUnread(_:)),
    #selector(find(_:)), #selector(findNext(_:)),
    #selector(findPrevious(_:)), #selector(scrollToTop(_:)), #selector(scrollToBottom(_:)),
    #selector(scrollPageUp(_:)), #selector(scrollPageDown(_:)),
    #selector(jumpToPreviousPrompt(_:)), #selector(jumpToNextPrompt(_:)),
    #selector(clearScreen(_:)), #selector(resetTerminal(_:)), #selector(increaseFontSize(_:)),
    #selector(decreaseFontSize(_:)), #selector(resetFontSize(_:)),
  ]
}

extension ZenoWindow: ConversationWindow {
  private func conversationHost(daemon: String, group: String) -> ConversationHost? {
    visibleConversations.first { $0.group == ConversationGroup(daemon: daemon, group: group) }?.host
  }

  func apply(conversation changed: Zeno_ConversationChanged) {
    conversationHost(daemon: changed.daemonID, group: changed.group)?.thread.apply(changed)
  }

  func apply(conversationMembers changed: Zeno_ConversationMembersChanged) {
    conversationHost(daemon: changed.daemonID, group: changed.group)?.members
      .apply(changed, agents: agents, roster: roster)
    applyConversationMembers()
    sidebar.apply(roster: roster, agents: agents, keyboard: keyboardKey)
  }

  private func applyConversationMembers() {
    sidebar.conversationMembers = focusedConversation?.host.members.panes ?? []
  }

  func apply(messageBox changed: Zeno_MessageBoxChanged) {
    conversationHost(daemon: changed.daemonID, group: changed.group)?.box.apply(changed)
  }
}

extension ZenoWindow: PaneAnimatingWindow {
  func beginPaneAnimation(_ action: PaneAnimationAction, id: UUID) {
    tabView.beginPaneAnimation(action, id: id)
  }

  func endPaneAnimation(id: UUID) {
    tabView.endPaneAnimation(id: id)
  }

  func apply(_ settings: PaneAnimationSettings) {
    tabView.animationSettings = settings
  }

  @objc private func accessibilityDisplayChanged(_ notification: Notification) {
    tabView.respectReduceMotion()
    // An emphasis ring already showing reads Reduce Motion and Increase Contrast when drawn.
    overlays.refresh()
  }
}

extension ZenoWindow: CopyModeWindow {
  func toggleCopyMode(pane: PaneKey) {
    guard let chrome = surfaces.chrome(for: pane), let terminal = chrome.terminal else { return }
    terminal.onCopyModeOpenFind = { [weak self, weak chrome] in
      guard let self, let chrome else { return }
      (self.findBar ?? self.makeFindBar()).open(over: chrome)
    }
    terminal.toggleCopyMode()
  }
}

extension ZenoWindow: PaneQuestionWindow {}

extension ZenoWindow: CanvasWindow {
  func apply(pane: PaneKey, canvasRevision: UInt64, reset: Bool) {
    guard surfaces.chrome(for: pane)?.content is CanvasView else { return }
    canvasPages.publish(pane: pane, revision: canvasRevision, reset: reset)
  }

  func deliver(canvas pane: PaneKey, event: CanvasPageEvent) {
    surfaces.chrome(for: pane)?.canvas?.receive(event)
  }

  /// A canvas in a background tab or hidden is parked under a hidden view in this window, and is
  /// not shown.
  func shownCanvas(_ pane: PaneKey) -> CanvasView? {
    guard let chrome = surfaces.chrome(for: pane), !chrome.isHiddenOrHasHiddenAncestor else {
      return nil
    }
    return chrome.canvas
  }

  func step(canvas pane: PaneKey, _ step: CanvasStep) {
    (surfaces.chrome(for: pane)?.content as? CanvasView)?.perform(step: step)
  }

  func forwarded(
    canvas pane: PaneKey, pageID: UInt64, asked: String, reached: String, error: String
  ) {
    (surfaces.chrome(for: pane)?.content as? CanvasView)?
      .forwarded(pageID: pageID, asked: asked, reached: reached, error: error)
  }

  /// Clear Website Data, at the foot of the menu of a URL canvas and of its row. Every URL
  /// canvas of the install shares one store, so the item says it clears them all.
  func addingWebsiteData(for pane: PaneKey, to menu: NSMenu) -> NSMenu {
    guard namedPane(pane)?.canvas?.kind == .url else { return menu }
    let item = NSMenuItem(
      title: "Clear Website Data…", action: #selector(clearWebsiteData(_:)), keyEquivalent: "")
    item.target = self
    // The last block is a separator and Close Pane, which stays at the foot.
    menu.insertItem(item, at: max(0, menu.items.count - 2))
    return menu
  }

  @objc func clearWebsiteData(_ sender: Any?) {
    ConfirmSheet.ask(
      on: window, question: "Clear website data?",
      body: "Removes the cookies, storage and caches of every URL canvas, in every window, "
        + "which signs you out of the sites they show.",
      confirm: "Clear Website Data", confirmOnReturn: false,
      then: {
        Task { @MainActor in
          await CanvasWebsiteData.install?.clear()
          for window in Windows.all { (window as? ZenoWindow)?.reloadWebCanvases() }
        }
      })
  }

  /// Reloads every URL canvas this window holds, on screen or not, so none goes on showing a
  /// page as the person its cookies named.
  func reloadWebCanvases() {
    for pane in roster.panes + roster.hiddenPanes where pane.canvas?.kind == .url {
      webCanvas(pane.key)?.reloadPage()
    }
  }
}

extension ZenoWindow: OpenUrlWindow {
  func open(programUrl asked: Zeno_OpenUrlRequested) {
    switch LinkPolicy.decide(programUrl: asked.url) {
    case .open(let url):
      let origin = asked.origin.isEmpty ? OpenUrlNotice.origin(from: url) : asked.origin
      if openExternalURL(url) {
        openUrlNotice.show(origin: origin, source: asked.source)
        Core.info(
          "open_url.opened",
          [
            "window": name,
            "daemon": asked.daemonID,
            "pane": asked.paneID,
            "origin": origin,
          ])
      } else {
        Core.warn(
          "open_url.launch_failed",
          [
            "window": name,
            "daemon": asked.daemonID,
            "pane": asked.paneID,
            "origin": origin,
            "impact": "macOS did not open the URL in a browser",
          ])
      }
    case .confirm:
      Beep.play()
      Core.warn(
        "open_url.refused",
        [
          "daemon": asked.daemonID,
          "pane": asked.paneID,
          "reason": "only http:// and https:// URLs may open automatically",
          "impact": "no browser was opened",
        ])
    case .refuse(let reason):
      Beep.play()
      Core.warn(
        "open_url.refused",
        [
          "daemon": asked.daemonID,
          "pane": asked.paneID,
          "reason": reason,
          "impact": "no browser was opened",
        ])
    }
  }
}

extension ZenoWindow: ShellWindow {
  public var platformWindow: NSWindow { window }

  // Visible as well as main: a window closing or being minimized can still be main for a moment.
  public var drawsBanners: Bool {
    banners.isShown && window.isVisible && !window.isMiniaturized
  }

  public func lists(_ pane: PaneKey) -> Bool {
    roster.panes.contains { $0.key == pane }
  }

  public func agent(_ pane: PaneKey) -> PaneAgent? { agents[pane] }

  /// Runs `body` with what it sends naming this window, which need not be the one in front.
  @discardableResult
  func speaking<T>(_ body: () throws -> T) rethrows -> T {
    try Core.speaking(for: name, body)
  }

  static func dropPane(
    _ pane: PaneKey, onto: PaneKey, in window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    let emptied = EmptiedWindow.byMoving(pane, to: window)
    Core.speaking(for: window) {
      Core.arrange(pane: pane, onto: onto) { why in
        if why == nil { emptied?.finish() }
        then(why)
      }
    }
  }

  static func dropPane(
    _ pane: PaneKey, intoTab tab: String, in window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    let emptied = EmptiedWindow.byMoving(pane, to: window)
    Core.speaking(for: window) {
      Core.arrange(pane: pane, intoTab: tab) { why in
        if why == nil { emptied?.finish() }
        then(why)
      }
    }
  }

  static func dropTab(
    _ tab: String, before: String, after: String, in window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    let emptied = EmptiedWindow.byMoving(tab: tab, to: window)
    Core.speaking(for: window) {
      Core.moveTab(tab, to: "", before: before, after: after) { why in
        if why == nil { emptied?.finish() }
        then(why)
      }
    }
  }
}

extension NSView {
  /// The name of the window this view is drawn in, or empty before it has one.
  var shellWindowName: String {
    (window?.delegate as? ShellWindow)?.name ?? ""
  }
}

extension ZenoWindow: NSWindowDelegate {
  /// Closes this window, or quits when it is the last one open.
  ///
  /// The last window closing is a quit (mip/0006-one-process.md, section 4; Fencil:
  /// quitting-is-not-closing): otherwise it would be
  /// marked closed, and the next launch would have nothing to open. Any other window tells the
  /// core it has closed, which keeps its tabs for a reopen, after saying once more where it was -
  /// the frame sender answers on a queue of its own, and a report still on its way when the window
  /// closed would land on a closed window and be refused.
  public func windowShouldClose(_ sender: NSWindow) -> Bool {
    let others = Windows.all.filter { $0 !== self }
    guard !others.isEmpty else {
      Core.info("window.close.quits", ["window": name])
      NSApp.terminate(nil)
      return false
    }
    // A window that never got a name has nothing in the core to close, and a request from it
    // would be addressed to the window in front.
    if !name.isEmpty {
      speaking {
        Core.setWindowFrameNow(frameReport())
        Core.closeWindow()
      }
    }
    Windows.remove(self)
    return true
  }

  /// Lets go of every pane's surface, which ends its bridge: the panes stay in their tabs, and
  /// the window that shows those tabs next starts bridges of its own.
  public func windowWillClose(_ notification: Notification) {
    CustomColorPanel.shared.sourceClosed(window)
    pluginPrompts.windowClosed()
    overlays.windowClosed()
    minute.stop()
    tabView.finishAnimation()
    NSWorkspace.shared.notificationCenter.removeObserver(self)
    surfaces.releaseAll()
    onClosed?(self)
    // A closed window kept as this object's is still on a screen as far as AppKit knows, and
    // would go on hearing about display changes it no longer has anything to do with.
    window.delegate = nil
  }

  public func windowDidBecomeKey(_ notification: Notification) {
    if !name.isEmpty { Windows.cameToTheFront(self) }
    speaking { Core.windowFocused(true) }
    surfaces.window(key: true)
  }

  public func windowDidResignKey(_ notification: Notification) {
    speaking { Core.windowFocused(false) }
    surfaces.window(key: false)
  }

  /// The banners follow the window in front: one stack on screen, with each reply's words.
  public func windowDidBecomeMain(_ notification: Notification) {
    banners.show(true)
    openUrlNotice.windowBecameVisible()
  }

  public func windowDidResignMain(_ notification: Notification) {
    banners.show(false)
  }

  /// Hidden, minimized, covered, or on a locked screen. What Ghostty's own window does, so that a
  /// window nobody can see stops drawing.
  public func windowDidChangeOcclusionState(_ notification: Notification) {
    let visible = window.occlusionState.contains(.visible)
    surfaces.window(visible: visible)
    if visible {
      openUrlNotice.windowBecameVisible()
    } else {
      tabView.finishAnimation()
    }
  }

  public func windowDidMove(_ notification: Notification) {
    reportFrame()
  }

  /// Said in the log because nothing else says it: a pane whose grid halved after a laptop woke
  /// left a run log with no record of which display its window was on.
  public func windowDidChangeBackingProperties(_ notification: Notification) {
    let before = notification.userInfo?[NSWindow.oldScaleFactorUserInfoKey] as? CGFloat
    Core.info(
      "window.scale.changed",
      [
        "window": name, "from": before.map { String(describing: $0) } ?? "(unknown)",
        "to": String(describing: window.backingScaleFactor),
        "screen": window.screen?.localizedName ?? "(none)",
      ])
  }

  /// Asks every pane to match the new screen's scale, which AppKit does not always report as a
  /// backing change of its own. On the next turn, as Ghostty does it: the window's scale may
  /// not have moved yet when this arrives.
  public func windowDidChangeScreen(_ notification: Notification) {
    Core.info(
      "window.screen.changed",
      [
        "window": name, "screen": window.screen?.localizedName ?? "(none)",
        "scale": String(describing: window.backingScaleFactor),
      ])
    DispatchQueue.main.async { [weak self] in
      self?.surfaces.matchBackingScale()
      self?.overlays.setNeedsLayout()
    }
  }

  public func windowDidResize(_ notification: Notification) {
    reportFrame()
  }

  public func windowWillEnterFullScreen(_ notification: Notification) {
    fullScreen = true
    split.fullScreen = true
    reportFrame()
  }

  public func windowDidExitFullScreen(_ notification: Notification) {
    fullScreen = false
    split.fullScreen = false
    // AppKit brings the window out at the frame it had going in. One the core sent while it
    // was full-screen could not be applied then, and is applied now.
    if let placed, window.frame != placed {
      put(at: placed)
    }
    reportFrame()
  }

  /// A full-screen transition that was started and did not happen - a space macOS declined to
  /// make, or one somebody escaped out of. Without this the window would be remembered as
  /// full-screen and come back into a space it never entered.
  public func windowDidFailToEnterFullScreen(_ window: NSWindow) {
    fullScreen = false
    split.fullScreen = false
    reportFrame()
  }
}

extension ZenoWindow {
  /// Tells the core where the window is, keeping the last size it had outside full-screen.
  ///
  /// The sender coalesces reports, so a drag costs one round trip at a time and always ends on
  /// the position the gesture finished at.
  private func reportFrame() {
    if placing { return }
    if name.isEmpty {
      frameAwaitsName = true
      return
    }
    speaking { frames.send(frameReport()) }
  }

  private func frameReport() -> Zeno_Request {
    if !fullScreen { settledFrame = window.frame }
    let report = Displays.frameReport(rect: settledFrame, fullScreen: fullScreen, placed: placed)
    // A later return to this rectangle is the user's move once the window has left it.
    if placed != settledFrame {
      placed = nil
    }
    return report
  }

  /// Moves the window and remembers where it landed. Its own moves say nothing on the way:
  /// AppKit may settle on a rectangle a little off the one asked for, and that one is where
  /// it was put.
  private func put(at rect: NSRect) {
    placing = true
    window.setFrame(
      Self.atLeastSmallest(rect, screens: NSScreen.screens.map(\.visibleFrame)), display: true)
    placing = false
    placed = window.frame
    settledFrame = window.frame
  }
}

extension ZenoWindow: WorkspaceRefusalWindow {
  func workspaceChangeRefused(request: String, reason: String) {
    if request == "move_tab" {
      tell(TabRefusal.move, reason)
    }
  }
}

extension ZenoWindow: PaneDragSource {
  var isFullScreen: Bool { fullScreen }

  func windowSize(for pane: PaneKey) -> CGSize {
    guard let drawn = tabView.chrome(for: pane)?.bounds.size else { return window.frame.size }
    let around = CGSize(
      width: window.frame.width - tabView.bounds.width,
      height: window.frame.height - tabView.bounds.height)
    return CGSize(width: drawn.width + around.width, height: drawn.height + around.height)
  }

  func move(topLeft: CGPoint) { window.setFrameTopLeftPoint(topLeft) }
}

extension ZenoWindow: PlacedWindow {
  var frameForDisplayReport: (name: String, frame: NSRect)? {
    guard !name.isEmpty, !fullScreen, window.isVisible else { return nil }
    return (name, window.frame)
  }

  /// Puts the window where the workstation's daemon has it, already fitted to the displays.
  ///
  /// One report follows, marked as nobody's doing because the window is where `placed` says, so
  /// the core has the platform's rectangle for the arrangement file. A window that is
  /// full-screen keeps its space and takes the rectangle when it leaves.
  func place(at rect: NSRect, fullScreen wanted: Bool) {
    if fullScreen {
      placed = rect
      settledFrame = rect
    } else {
      put(at: rect)
    }
    if wanted != fullScreen {
      // The delegate reports the change of space once it has happened.
      window.toggleFullScreen(nil)
    } else {
      reportFrame()
    }
  }
}

/// A rectangle as one field of a log line.
private func described(_ rect: NSRect) -> String {
  "\(Int(rect.origin.x)),\(Int(rect.origin.y)) \(Int(rect.width))x\(Int(rect.height))"
}

// What the menu's items do. Every one of them is a request to the core and nothing else:
// the shell asks, the daemon answers, and the window changes when the view that comes back
// says it did (architecture.md, one action path).
extension ZenoWindow {
  @objc public func splitRight(_ sender: Any?) {
    split(side: "right")
  }

  @objc public func newFloatingPane(_ sender: Any?) {
    speaking {
      Core.newFloating { [weak self] why in
        if let why { self?.tell("Could not open floating pane", why) }
      }
    }
  }

  @objc public func toggleFloatingPane(_ sender: Any?) {
    guard let float = tabView.topFloat else { return }
    changeFloating(float.minimized ? .restore : .minimize, pane: float.key)
  }

  @objc public func floatPane(_ sender: Any?) {
    changeKeyboardFloating(.float, title: "Float Pane")
  }

  @objc public func floatPaneInWindow(_ sender: Any?) {
    let refused = "Could not float pane in window"
    atKeyboard("Float Pane in Window", refused: refused) { [weak self] place in
      self?.speaking {
        Core.floatInWindow(place.pane) { [weak self] why in
          if let why { self?.tell(refused, why) }
        }
      }
    }
  }

  @objc public func tilePane(_ sender: Any?) {
    changeKeyboardFloating(.tile, title: "Return to Splits")
  }

  @objc public func minimizeFloatingPane(_ sender: Any?) {
    changeKeyboardFloating(.minimize, title: "Minimize Floating Pane")
  }

  @objc public func restoreFloatingPane(_ sender: Any?) {
    if let float = tabView.lastMinimizedFloat { changeFloating(.restore, pane: float.key) }
  }

  @objc public func raiseFloatingPane(_ sender: Any?) {
    changeKeyboardFloating(.front, title: "Bring to Front")
  }

  @objc public func lowerFloatingPane(_ sender: Any?) {
    changeKeyboardFloating(.back, title: "Send to Back")
  }

  private func changeKeyboardFloating(_ action: Core.FloatingAction, title: String) {
    atKeyboard(title, refused: "Could not change floating pane") { [weak self] place in
      self?.changeFloating(action, pane: place.pane)
    }
  }

  private func changeFloating(_ action: Core.FloatingAction, pane: PaneKey) {
    speaking {
      Core.changeFloating(action, pane: pane) { [weak self] why in
        if let why { self?.tell("Could not change floating pane", why) }
      }
    }
  }

  /// Acts on the keyboard's pane and tab as the core places them once the actions before this
  /// one are answered, not as this window last drew them: a navigation or split just before
  /// this has not been drawn yet. For an action that names its pane before it sends, because it
  /// asks the person about that pane first or sends it by name.
  private func atKeyboard(
    _ title: String, refused: String, forTab: Bool = false,
    _ act: @escaping @MainActor @Sendable (WindowLane.KeyboardPlace) -> Void
  ) {
    let invocation = Core.currentInvocation
    speaking {
      Core.keyboardPlace(for: title, forTab: forTab) { [weak self] place, why in
        if let place { Core.continuing(invocation) { act(place) } }
        if let why { self?.tell(refused, why) }
      }
    }
  }

  @objc public func splitDown(_ sender: Any?) {
    split(side: "down")
  }

  @objc public func splitLeft(_ sender: Any?) {
    split(side: "left")
  }

  @objc public func splitUp(_ sender: Any?) {
    split(side: "up")
  }

  func split(side: String, onto daemon: String = "") {
    speaking {
      Core.split(side: side, newPaneDaemonID: daemon) {
        [weak self] why in
        if let why { self?.tell(PaneRefusal.split, why) }
      }
    }
  }

  @objc public func newTab(_ sender: Any?) {
    speaking {
      Core.createTab {
        [weak self] why in
        if let why { self?.tell(TabRefusal.create, why) }
      }
    }
  }

  /// Closes the tab the keyboard is in, and every pane in it - after asking, when one of them
  /// runs an agent, on the same terms as Close Pane (`CloseQuestion`).
  @objc public func closeTab(_ sender: Any?) {
    atKeyboard("Close Tab", refused: TabRefusal.close, forTab: true) { [weak self] place in
      self?.close(tab: place.tab)
    }
  }

  /// Takes the tab the keyboard is in out of the window with every pane in it, their agents still
  /// running. It asks nothing first: showing any of its panes brings the tab back whole.
  @objc public func hideTab(_ sender: Any?) {
    speaking {
      Core.hideTab { [weak self] why in
        if let why { self?.tell(TabRefusal.hide, why) }
      }
    }
  }

  /// Closes a tab by its id, asking first when it holds an agent. The one place both the keyboard
  /// and the tab's context menu close a tab through, so a way of closing one cannot skip the
  /// question. The close names the tab asked about, so a focus change while the sheet is up
  /// cannot send it to another.
  func close(tab: String) {
    let roster = roster.tabs.first { $0.id == tab }
    let closeIt = { [weak self] in
      guard let self else { return }
      speaking {
        Core.closeTab(tabID: tab) { [weak self] why in
          if let why { self?.tell(TabRefusal.close, why) }
        }
      }
    }
    ask(CloseQuestion.tab(roster), while: Self.holds(tab: tab), then: closeIt)
  }

  /// Asks before ending the pane's own agent. The daemon reports any active helpers when the
  /// close reaches it, including helpers that have no open window.
  func close(pane: PaneKey) {
    guard !isUnderSheet, closingPanes.insert(pane).inserted else { return }
    askToClose(pane: pane, question: CloseQuestion.pane(namedPane(pane)), accepting: [])
  }

  private func askToClose(pane: PaneKey, question: CloseQuestion?, accepting helpers: [String]) {
    ask(
      question, while: Self.holds(pane: pane),
      otherwise: { [weak self] in self?.closingPanes.remove(pane) },
      then: { [weak self] in self?.requestClose(pane: pane, acceptedHelpers: helpers) })
  }

  private func requestClose(pane: PaneKey, acceptedHelpers: [String]) {
    speaking {
      Core.closePane(
        daemonID: pane.daemon, paneID: pane.pane, acceptedHelpers: acceptedHelpers,
        confirmHelpers: { [weak self] helpers in
          guard let self else { return }
          let question = CloseQuestion.activeHelpers(
            helpers.map(\.name), pane: namedPane(pane)?.label ?? pane.pane)
          askToClose(pane: pane, question: question, accepting: helpers.map(\.paneID))
        }
      ) { [weak self] why in
        self?.closingPanes.remove(pane)
        if let why { self?.tell(PaneRefusal.close, why) }
      }
    }
  }

  private func ask(
    _ question: CloseQuestion?, while isHere: @escaping () -> Bool,
    otherwise cancelled: @escaping () -> Void = {},
    then act: @escaping () -> Void
  ) {
    guard let question else { return act() }
    guard !isUnderSheet else { return cancelled() }
    raise(while: isHere) {
      ConfirmSheet.ask(
        on: window, question: question.heading, body: question.body, confirm: question.confirm,
        confirmOnReturn: true, afterDismissal: true, then: act, otherwise: cancelled)
    }
  }

  /// Raises a sheet about a pane or a tab, unless one is up already: AppKit would keep the second
  /// for after the first, when what it asks about may have changed. It is taken down once `isHere`
  /// says that the pane or tab has gone.
  private func raise(while isHere: @escaping () -> Bool, _ sheet: () -> NSWindow) {
    guard !isUnderSheet else { return }
    questionGoing?.cancel()
    questionGoing = nil
    question = (sheet(), isHere)
  }

  private func dropQuestionAboutNothing() {
    guard let question, !question.isHere() else {
      questionGoing?.cancel()
      questionGoing = nil
      return
    }
    guard questionGoing == nil else { return }
    questionGoing = Task { [weak self] in
      try? await Task.sleep(for: Self.missingBeforeSheetGoes)
      guard let self, !Task.isCancelled else { return }
      self.questionGoing = nil
      guard self.question?.sheet === question.sheet, !question.isHere() else { return }
      self.question = nil
      if self.window.attachedSheet === question.sheet { self.window.endSheet(question.sheet) }
    }
  }

  private static var rosters: [Roster] {
    Windows.all.compactMap { ($0 as? ZenoWindow)?.roster }
  }

  private static func holds(pane: PaneKey) -> () -> Bool {
    { rosters.contains { $0.pane(pane) != nil } }
  }

  private static func holds(tab: String) -> () -> Bool {
    { rosters.contains { ($0.tabs + $0.hidden).contains { $0.id == tab } } }
  }

  /// Pulls the pane the keyboard is on out of its split and into a tab of its own.
  ///
  /// Which pane that is is the core's, like every other item here. The pane keeps running - this
  /// is one `pane.move`, not a tab made and a pane started and one of them thrown away.
  @objc public func movePaneToNewTab(_ sender: Any?) {
    speaking {
      Core.movePaneToNewTab { [weak self] why in
        if let why { self?.tell(PaneRefusal.moveToNewTab, why) }
      }
    }
  }

  /// Names the pane the keyboard is on, having asked what to call it.
  ///
  /// The pane is the one whose name the sheet starts with, so moving the keyboard while the
  /// sheet is up cannot send the name to another.
  @objc public func renamePane(_ sender: Any?) {
    atKeyboard("Rename Pane", refused: PaneRefusal.rename) { [weak self] place in
      self?.rename(pane: place.pane)
    }
  }

  /// Compacts the agent in the pane the keyboard is on. Which pane that is is the core's.
  @objc public func compactAgent(_ sender: Any?) {
    speaking {
      Core.compactPane { [weak self] why in
        if let why { self?.tell(PaneRefusal.compact, why) }
      }
    }
  }

  /// Clears the context of the agent in the pane the keyboard is on. Which pane that is is the
  /// core's, as compacting's is.
  @objc public func clearAgent(_ sender: Any?) {
    speaking {
      Core.clearAgent { [weak self] why in
        if let why { self?.tell(PaneRefusal.clear, why) }
      }
    }
  }

  /// Restarts the agent in the pane the keyboard is on, once asked. Named before it is sent,
  /// unlike compacting, because the sheet has to name it.
  @objc public func restartAgent(_ sender: Any?) {
    atKeyboard("Restart Agent", refused: PaneRefusal.restart) { [weak self] place in
      self?.confirmRestart(place.pane)
    }
  }

  @objc public func restartPaneType(_ sender: Any?) { runTypeAction("restart_pane_type") }

  /// As `restartPaneType`, once what the type saved is forgotten.
  @objc public func startPaneTypeOver(_ sender: Any?) { runTypeAction("start_pane_type_over") }

  private func runTypeAction(_ action: String) {
    speaking {
      Core.runTypeAction(action) { [weak self] why in
        if let why { self?.tell(PaneRefusal.restartType, why) }
      }
    }
  }

  @objc public func markUnread(_ sender: Any?) {
    speaking {
      Core.markUnread { [weak self] why in
        if let why { self?.tell(PaneRefusal.markUnread, why) }
      }
    }
  }

  /// Hides the pane the keyboard is on.
  @objc public func hidePane(_ sender: Any?) {
    speaking {
      Core.hidePane { [weak self] why in
        if let why { self?.tell(PaneRefusal.hide, why) }
      }
    }
  }

  /// Brings back the pane closed most recently, with the keyboard on it.
  @objc public func reopenPane(_ sender: Any?) {
    reopen("")
  }

  /// Brings back a closed pane, by its id or callsign or else the one closed most recently, with
  /// the keyboard on it.
  func reopen(_ pane: String) {
    Core.reopenPane(pane: pane, window: name) { [weak self] refused in
      if let refused { self?.tell(PaneRefusal.reopen, refused) }
    }
  }

  /// Makes the pane the keyboard is on quiet, or lets it notify again.
  @objc public func quietPane(_ sender: Any?) {
    speaking {
      Core.quietPane { [weak self] why in
        if let why { self?.tell(PaneRefusal.quiet, why) }
      }
    }
  }

  /// Shows a request the core refused, whose reason would otherwise reach only stderr.
  func tell(_ heading: String, _ reason: String) {
    Beep.play()
    ConfirmSheet.tell(on: window, heading: heading, body: reason)
  }

  /// Answers a refused step or adjustment with the platform's beep alone. These are chords held
  /// down and repeated, and a sheet for each refused repeat would stack up in front of the window.
  func beepUnless(_ taken: Bool) {
    if !taken { Beep.play() }
  }

  /// Names the tab the keyboard's pane is in, having asked what to call it.
  @objc public func renameTab(_ sender: Any?) {
    atKeyboard("Rename Tab", refused: TabRefusal.rename, forTab: true) { [weak self] place in
      self?.rename(tab: place.tab)
    }
  }

  /// Opens the find bar over the pane the keyboard is on, or closes the one already up over it.
  ///
  /// The bar follows the keyboard rather than staying where it was opened: a find is about a
  /// pane, and one hanging over a pane nobody is searching would count matches in another.
  @objc public func find(_ sender: Any?) {
    // The omni bar holds the keyboard in a panel of its own, over where the find bar opens. Find
    // asked for from there means to search, also when the find bar is already up.
    let asksToSearch = omniBar.isShown
    if asksToSearch { omniBar.close() }
    find(toggling: !asksToSearch)
  }

  /// Opens the find bar, or with `toggling` closes one that is up.
  func find(toggling: Bool) {
    guard let chrome = keyboardChrome() else {
      // The renderer check, and a window whose every pane closed. Nothing to search and
      // nothing worth interrupting somebody about - the menu item is there because the menu
      // is built from the core's whole action list, not from what is currently possible.
      Core.warn(
        "find.noPane",
        [
          "impact": "the find bar did not open, because no pane has this window's keyboard.",
          "check": "whether this is the renderer check, or a window whose panes have all "
            + "exited - the attach records above say which",
        ])
      return
    }
    guard chrome.supportsFind else { return }
    let bar = findBar ?? makeFindBar()
    if toggling { bar.toggle(over: chrome) } else { bar.open(over: chrome) }
  }

  func pluginActionsChanged() {
    omniBar.refresh()
    SetupSheet.shared.refreshTourAvailability()
  }

  @objc public func runBoundPluginAction(_ sender: NSMenuItem) {
    runBoundPluginAction(sender, during: NSApp.currentEvent)
  }

  /// `event` is whatever AppKit is delivering: a key down for a chord, a mouse up for a menu
  /// click. Only a key event has `isARepeat`; AppKit raises on reading it from any other.
  func runBoundPluginAction(_ sender: NSMenuItem, during event: NSEvent?) {
    guard event.map({ $0.type == .keyDown && $0.isARepeat }) != true,
      let id = BoundAction.name(of: sender),
      id.contains("."), !id.hasPrefix("core.")
    else { return }
    let binding = sender.representedObject as? Core.Binding
    runPluginAction(id, argsJSON: binding?.argsJSON ?? "")
  }

  @objc public func runConfiguredSplit(_ sender: NSMenuItem) {
    guard let binding = sender.representedObject as? Core.Binding,
      let machine = binding.splitMachine
    else { return }
    split(side: String(binding.shortAction.dropFirst("split_".count)), onto: machine)
  }

  func runPluginAction(_ id: String, daemonID: String = "") {
    runPluginAction(id, daemonID: daemonID, argsJSON: "")
  }

  private func runPluginAction(_ id: String, daemonID: String = "", argsJSON: String) {
    if isUnderSheet || (id == "tour.start" && SetupSheet.shared.isPresented) { return }
    let pane = keyboardKey.flatMap { key in
      daemonID.isEmpty || daemonID == key.daemon ? key.pane : nil
    }
    speaking {
      pluginPrompts.run(
        id, daemonID: daemonID, pane: pane, selection: keyboardSelection, argsJSON: argsJSON)
    }
  }

  /// The text selected in the pane with the keyboard, or an empty string.
  var keyboardSelection: String { selection(in: keyboardKey) }

  private func selection(in pane: PaneKey?) -> String {
    pane.flatMap { surfaces.chrome(for: $0)?.terminal?.selectedText } ?? ""
  }

  /// Opens the omni bar over this window, or closes it if it is open. A plugin's question is in
  /// its place until it is answered, and gets the keyboard.
  @objc public func showOmniBar(_ sender: Any?) {
    if !pluginPrompts.takeKeyboard() { toggleOmniBar(query: "") }
  }

  /// The omni bar listing actions alone, as if `>` had been typed in it.
  @objc public func showOmniBarActions(_ sender: Any?) {
    if !pluginPrompts.takeKeyboard() { toggleOmniBar(query: ">") }
  }

  /// Opening the bar is an action only the shell carries out, so a person's opening of it is
  /// begun with the core before and confirmed once the bar is up, which is what lets a guide
  /// credit it.
  private func toggleOmniBar(query: String) {
    let opening = !omniBar.isShown
    let invocation = opening ? speaking { Core.beginShellAction("core.omni_bar") } : nil
    omniBar.toggle(query: query, hasPane: keyboardKey != nil)
    if let invocation, omniBar.isShown {
      speaking { Core.confirmShellEffect(.omniBarOpened, invocation: invocation) }
    }
  }

  /// Sends the reply in the banner whose field holds the keyboard. The field matches the chord
  /// itself; this is the menu item, for somebody who picks it with the pointer.
  @objc public func sendMessage(_ sender: Any?) {
    if let host = focusedConversation?.host, host.holdsKeyboard {
      host.box.send()
    } else if banners.holdsKeyboard {
      banners.sendFocused()
    } else {
      overlays.sendFocused()
    }
  }

  @objc public func closeConversation(_ sender: Any?) {
    guard focusedConversation != nil, let pane = keyboardKey else { return }
    speaking { Core.closeConversation(pane: pane) }
  }

  @objc public func findNext(_ sender: Any?) {
    if let chrome = keyboardChrome(), !chrome.supportsFind { return }
    findBar?.step(forward: true)
  }

  @objc public func findPrevious(_ sender: Any?) {
    if let chrome = keyboardChrome(), !chrome.supportsFind { return }
    findBar?.step(forward: false)
  }

  /// Moves the keyboard into the window's next overlay card or fold, which no card does on
  /// its own.
  @objc public func focusOverlay(_ sender: Any?) {
    beepUnless(overlays.enterNext())
  }

  @objc public func copyMode(_ sender: Any?) {
    speaking {
      Core.copyMode { [weak self] why in
        self?.beepUnless(why == nil)
      }
    }
  }

  private func makeFindBar() -> FindBar {
    let bar = FindBar()
    bar.onRefused = { [weak self] refused in self?.reportUnsearched(refused) }
    bar.onClose = { chrome in chrome.terminal?.syncCopyMode(clampToViewport: true) }
    bar.onMoved = { [weak self] in self?.overlays.setNeedsLayout() }
    findBar = bar
    return bar
  }

  /// Says so when the renderer would not search for what was typed.
  ///
  /// Separate from `report` because the consequence is different and so is what to check: the
  /// pane is fine, and the find bar will count nothing in it however much there is to find.
  private func reportUnsearched(_ refused: [String]) {
    guard !refused.isEmpty else { return }
    Core.warn(
      "renderer.action.refused",
      [
        "actions": refused.joined(separator: ", "),
        "impact": "find searched nothing, so the bar shows no count and nothing is marked, "
          + "whatever the pane holds",
        "check": "whether libghostty renamed its search actions between deps/ghostty.pin "
          + "bumps; Zeno names them as strings and nothing else can tell",
      ])
  }

  /// The chrome of the pane this window's keyboard feeds.
  func keyboardChrome() -> PaneChrome? {
    guard let key = keyboardKey else { return nil }
    return surfaces.chrome(for: key)
  }

  /// Runs the sheet, and sends what came back.
  ///
  /// Shared by the menu items and by a double-click in the list, so that all three are one
  /// path rather than three that drift. Nothing is drawn optimistically: the request goes out
  /// and the name appears when the daemon's answer comes back as the next roster.
  private func askToName(
    subject: String, current: String, while isHere: @escaping () -> Bool,
    then send: @escaping (String) -> Void
  ) {
    raise(while: isHere) {
      RenameSheet.ask(on: window, subject: subject, current: current, then: send)
    }
  }

  /// Names a pane, having asked what to call it - the pane named rather than the keyboard's,
  /// for a row double-clicked or a menu opened on a pane somebody is not typing into.
  func rename(pane: PaneKey) {
    askToName(
      subject: "pane", current: namedPane(pane)?.givenName ?? "", while: Self.holds(pane: pane)
    ) { [weak self] name in
      self?.speaking {
        Core.renamePane(name: name, daemonID: pane.daemon, paneID: pane.pane) {
          [weak self] why in
          if let why { self?.tell(PaneRefusal.rename, why) }
        }
      }
    }
  }

  func rename(tab: String) {
    let current = roster.tabs.first { $0.id == tab }?.givenName ?? ""
    askToName(subject: "tab", current: current, while: Self.holds(tab: tab)) { [weak self] name in
      self?.speaking {
        Core.renameTab(name: name, tabID: tab) { [weak self] why in
          if let why { self?.tell(TabRefusal.rename, why) }
        }
      }
    }
  }

  /// The machines are asked for as the menu opens, because one can attach or drop between one
  /// right-click and the next.
  func menu(forPane pane: PaneKey, splitSide: DropSide = .right) -> NSMenu? {
    let menu = ContextMenus.pane(
      pane, surface: surfaces.chrome(for: pane)?.terminal,
      machines: speaking { Core.machines() }.map(\.daemon), splitSide: splitSide,
      canCompact: namedPane(pane)?.compactable ?? false,
      canClear: namedPane(pane)?.clearable ?? false,
      canRestart: !(namedPane(pane)?.resumesAs.isEmpty ?? true),
      canMarkUnread: agents[pane]?.markableUnread ?? false,
      typeRestarts: namedPane(pane)?.typeRestarts ?? false,
      quiet: namedPane(pane)?.quiet ?? false, window: name,
      floatingMinimized: namedPane(pane)?.floatingMinimized, zoom: zoomMenu(for: pane),
      rename: { [weak self] in self?.rename(pane: $0) },
      restart: { [weak self] in self?.confirmRestart($0) },
      close: { [weak self] in self?.close(pane: $0) },
      refused: { [weak self] in self?.tell($0, $1) })
    return addingPluginActions(
      .pane, to: addingWebsiteData(for: pane, to: addingConversations(with: pane, to: menu)),
      pane: pane)
  }

  /// The menu of a group, from the envelope on its agent's row.
  private func groupMenu(daemon: String, group: String) -> NSMenu {
    ContextMenus.groupRow(
      daemon: daemon, group: group, window: name,
      refused: { [weak self] why in self?.tell("Couldn’t leave \(group)", why) },
      delete: { [weak self] in self?.confirmDelete(daemon: daemon, group: group) })
  }

  /// A right-clicked row's menu. A machine's row has none: clicking it already makes a tab
  /// there, and its name is the config file's to change.
  func menu(for row: SidebarModel.Row) -> NSMenu? {
    switch row.kind {
    case .pane where row.hidden:
      guard let pane = row.pane else { return nil }
      let menu = ContextMenus.hiddenRow(
        pane, quiet: row.quiet, helpers: roster.helpers(of: pane), window: name,
        color: colorMenu(namedPane(pane)?.color ?? "", title: "Pane Color: \(row.label)"),
        rename: { [weak self] in self?.rename(pane: $0) },
        close: { [weak self] in self?.close(pane: $0) },
        refused: { [weak self] in self?.tell($0, $1) })
      return addingPluginActions(
        .agentRow, to: addingConversations(with: pane, to: menu), pane: pane)
    case .pane:
      guard let pane = row.pane else { return nil }
      let entry = namedPane(pane)
      let menu = ContextMenus.agentRow(
        pane, canCompact: entry?.compactable ?? false,
        canClear: entry?.clearable ?? false, canRestart: !(entry?.resumesAs.isEmpty ?? true),
        canMarkUnread: row.agent?.markableUnread ?? false,
        typeRestarts: entry?.typeRestarts ?? false, quiet: row.quiet,
        helpers: roster.helpers(of: pane), window: name,
        color: colorMenu(entry?.color ?? "", title: "Pane Color: \(row.label)"),
        floatingMinimized: entry?.floatingMinimized, zoom: zoomMenu(for: pane),
        rename: { [weak self] in self?.rename(pane: $0) },
        restart: { [weak self] in self?.confirmRestart($0) },
        close: { [weak self] in self?.close(pane: $0) },
        refused: { [weak self] in self?.tell($0, $1) })
      return addingPluginActions(
        .agentRow,
        to: addingWebsiteData(for: pane, to: addingConversations(with: pane, to: menu)),
        pane: pane)
    case .tab:
      let tab = roster.tabs.first { $0.id == row.tab }
      let menu = ContextMenus.tab(
        row.tab, firstPane: tab?.panes.first?.key,
        machines: speaking { Core.machines() }.map(\.daemon),
        window: name, color: colorMenu(tab?.color ?? "", title: "Tab Color: \(row.label)"),
        rename: { [weak self] in self?.rename(tab: $0) },
        close: { [weak self] in self?.close(tab: $0) },
        refused: { [weak self] in self?.tell($0, $1) })
      return addingPluginActions(.tab, to: menu, tab: row.tab)
    case .machine, .hidden:
      return nil
    }
  }

  private func addingPluginActions(
    _ kind: Zeno_ContextMenuKind, to menu: NSMenu, pane: PaneKey? = nil, tab: String = ""
  ) -> NSMenu {
    let actions = speaking {
      Core.contextMenuActions(
        kind, pane: pane, tab: tab, hasSelection: !selection(in: pane).isEmpty)
    }
    ContextMenus.addPluginActions(actions, to: menu) { [weak self] action in
      guard let self, !self.isUnderSheet else { return }
      self.speaking {
        self.pluginPrompts.run(
          action.id, daemonID: action.daemonID, pane: action.pane, tab: action.tab,
          selection: self.selection(in: pane))
      }
    }
    return menu
  }

  private func zoomMenu(for key: PaneKey?) -> ContextMenuModel.Zoom? {
    guard let key, let tab = roster.tabs.first(where: { $0.panes.contains { $0.key == key } }),
      let pane = tab.panes.first(where: { $0.key == key })
    else { return nil }
    let active = sidebar.activeZoom?.tab == tab.id
    let paneIDs = active ? (sidebar.activeZoom?.paneIDs ?? []) : tab.zoomedPaneIDs
    let count = active ? tabTileCount : tab.tabTileCount
    let inZoom = paneIDs.contains(key.pane)
    return ContextMenuModel.Zoom(
      canAdd: count > 1 && pane.floatingMinimized == nil && !inZoom,
      canRemove: inZoom, canUnzoom: !paneIDs.isEmpty)
  }

  private func colorMenu(_ current: String, title: String) -> ContextMenus.ColorMenu {
    let palette = ChromePalette.current(for: sidebar.effectiveAppearance)
    return ContextMenus.ColorMenu(current: current, palette: palette) { [weak self] initial, save in
      guard let self else { return }
      CustomColorPanel.shared.open(for: window, title: title, color: initial, save: save)
    }
  }

  /// The groups a Conversations menu lists in this window: every one the person is in, or with
  /// `pane` the conversations with that pane's agent.
  func hiddenPanes() -> [HiddenPanesMenu.Entry] {
    HiddenPanesMenu.entries(roster: roster, states: agents.mapValues(\.state))
  }

  func conversations(with pane: PaneKey? = nil) -> [ConversationsMenu.Entry] {
    ConversationsMenu.entries(groups: sidebar.groups, roster: roster, pane: pane)
  }

  /// Carries out a pick from a Conversations menu, with the requests a group's row used to send.
  func perform(_ choice: ConversationsMenu.Choice, on entry: ConversationsMenu.Entry) {
    switch choice {
    case .open:
      speaking { Core.openConversation(daemonID: entry.daemon, group: entry.group) }
    case .leave:
      speaking {
        Core.leaveGroup(daemonID: entry.daemon, group: entry.group) { [weak self] why in
          if let why { self?.tell("Couldn’t leave \(entry.group)", why) }
        }
      }
    case .delete:
      confirmDelete(daemon: entry.daemon, group: entry.group)
    }
  }

  /// Adds Conversations to a pane's or an agent row's menu, above its last block, when the
  /// person has a conversation with that pane's agent.
  private func addingConversations(with pane: PaneKey, to menu: NSMenu) -> NSMenu {
    let item = ConversationsMenu.item(conversations(with: pane)) { [weak self] choice, entry in
      self?.perform(choice, on: entry)
    }
    guard let item else { return menu }
    // The last block is a separator and Close Pane, which stays at the foot.
    menu.insertItem(item, at: max(0, menu.items.count - 2))
    return menu
  }

  /// The menu for a right-click on the pills of a pane's entry: what can be done with its helpers
  /// together.
  func helpersMenu(for row: SidebarModel.Row) -> NSMenu? {
    guard let parent = row.pane, let helpers = roster.helpers(of: parent) else { return nil }
    return ContextMenus.helpersRow(
      parent, helpers: helpers, window: name, close: { [weak self] in self?.close(pane: $0) },
      refused: { [weak self] in self?.tell($0, $1) })
  }

  /// Asks before deleting a group: its log goes for every member, unread messages included,
  /// and nothing brings it back. Return confirms, which was the owner's choice for this question.
  func confirmDelete(daemon: String, group: String) {
    ConfirmSheet.ask(
      on: window, question: "Delete \(group)?",
      body: "Deletes the group and its log for every member, unread messages included, on the "
        + "machine that keeps it, and lets each member go. To stop seeing it yourself, Leave "
        + "Group instead.",
      confirm: "Delete Group", confirmOnReturn: true,
      then: { [weak self] in
        self?.speaking {
          Core.deleteGroup(daemonID: daemon, group: group) { [weak self] why in
            if let why { self?.tell("Couldn’t delete \(group)", why) }
          }
        }
      })
  }

  /// Restarts a pane's agent, asking first while that ends work or loses input
  /// (`RestartQuestion`): what comes back is its session resumed, not the agent as it was this
  /// moment. The question says what it will run, which is what the daemon decided from the flags
  /// the agent was started with.
  func confirmRestart(_ pane: PaneKey?) {
    guard let pane, let row = namedPane(pane), !row.resumesAs.isEmpty else {
      tell(
        PaneRefusal.restart,
        "Zeno knows no session to resume for that pane's agent: it has reported none, or its "
          + "harness has no way to resume one (`zeno docs harnesses`).")
      return
    }
    let ask = { [weak self] (hasDraft: Bool) in
      guard let self else { return }
      raise(while: Self.holds(pane: pane)) {
        ConfirmSheet.ask(
          on: window, question: "Restart the agent in \(row.label)?",
          body: RestartQuestion.body(hasDraft: hasDraft),
          confirm: "Restart Agent", preview: row.resumesAs
        ) { [weak self] in
          guard let self else { return }
          Core.restartAgent(
            daemonID: pane.daemon, paneID: pane.pane, window: self.name, refuseWithDraft: false
          ) { [weak self] outcome in
            if case .refused(let refused) = outcome { self?.tell(PaneRefusal.restart, refused) }
          }
        }
      }
    }
    guard
      RestartQuestion.asks(agents[pane], optionHeld: NSEvent.modifierFlags.contains(.option))
    else {
      Core.restartAgent(
        daemonID: pane.daemon, paneID: pane.pane, window: self.name, refuseWithDraft: true
      ) { [weak self] outcome in
        switch outcome {
        case .restarted: break
        case .promptHasDraft: ask(true)
        case .refused(let refused): self?.tell(PaneRefusal.restart, refused)
        }
      }
      return
    }
    ask(false)
  }

  /// This window's roster entry for a pane, if it has one.
  func namedPane(_ key: PaneKey?) -> Roster.Pane? {
    key.flatMap(roster.pane)
  }

  /// Closes the pane the keyboard is on, after asking when it runs an agent (`CloseQuestion`).
  ///
  /// The pane is named before anything is sent, unlike most items, because the question has to
  /// name it and the close has to go to it.
  @objc public func closePane(_ sender: Any?) {
    atKeyboard("Close Pane", refused: PaneRefusal.close) { [weak self] place in
      self?.close(pane: place.pane)
    }
  }

  // Each of the four reports the cell it is resizing by and the tab it is resizing inside,
  // because `resize_step` is a distance and what moves is a share of the tab. Only a live
  // surface can say how many points a cell is, and only the window can say how wide the tab it
  // drew is.
  @objc public func resizePaneLeft(_ sender: Any?) {
    resizePane("left")
  }

  @objc public func resizePaneRight(_ sender: Any?) {
    resizePane("right")
  }

  @objc public func resizePaneUp(_ sender: Any?) {
    resizePane("up")
  }

  private func resizePane(_ direction: String) {
    speaking {
      Core.resize(
        direction: direction, cell: keyboardSurface?.cellPointSize, region: keyboardRegionSize
      ) { [weak self] taken in self?.beepUnless(taken) }
    }
  }

  @objc public func resizePaneDown(_ sender: Any?) {
    resizePane("down")
  }

  @objc public func zoomPane(_ sender: Any?) {
    runZoomAction("zoom")
  }

  @objc public func addPaneToZoom(_ sender: Any?) { runZoomAction("add_pane_to_zoom") }
  @objc public func removePaneFromZoom(_ sender: Any?) { runZoomAction("remove_pane_from_zoom") }
  @objc public func unzoomTab(_ sender: Any?) { runZoomAction("unzoom_tab") }

  private func runZoomAction(_ action: String) {
    speaking {
      Core.runCoreAction(action, title: MenuActions.byName[action]?.title ?? action) {
        [weak self] why in self?.beepUnless(why == nil)
      }
    }
  }

  @objc public func equalizePanes(_ sender: Any?) {
    speaking { Core.equalizePanes { [weak self] taken in self?.beepUnless(taken) } }
  }

  @objc public func scrollToTop(_ sender: Any?) { performInPane(.scrollToTop) }
  @objc public func scrollToBottom(_ sender: Any?) { performInPane(.scrollToBottom) }
  @objc public func scrollPageUp(_ sender: Any?) { performInPane(.scrollPageUp) }
  @objc public func scrollPageDown(_ sender: Any?) { performInPane(.scrollPageDown) }
  @objc public func jumpToPreviousPrompt(_ sender: Any?) {
    performInPane(.jumpToPreviousPrompt)
  }
  @objc public func jumpToNextPrompt(_ sender: Any?) { performInPane(.jumpToNextPrompt) }
  /// The pane's text, unless a field the person is typing in has the keyboard - the rename
  /// sheet, the find bar - in which case that field's. The menu item targets this window
  /// directly, so without this a field never hears cmd+A.
  @objc public func selectAllInPane(_ sender: Any?) {
    if let textBeingEdited {
      textBeingEdited.selectAll(sender)
    } else if !isUnderSheet {
      performInPane(.selectAll)
    }
  }

  /// The text the person is typing in: the sheet's while one covers this window, and otherwise
  /// that of whichever window has the keyboard.
  private var textBeingEdited: NSText? {
    Self.textBeingEdited(by: (window.attachedSheet ?? NSApp.keyWindow)?.firstResponder)
  }

  /// The text a field holds while the person types in it, given what has the keyboard: the field
  /// editor AppKit makes first responder for a text field. A pane's surface is never one.
  static func textBeingEdited(by firstResponder: NSResponder?) -> NSText? {
    firstResponder as? NSText
  }

  // The two the pane's daemon carries out, handed the keystroke that asked when one did: a menu
  // item's action runs inside the key event it was chosen by.
  @objc public func clearScreen(_ sender: Any?) {
    beepUnless(
      Core.perform(.clearScreen, key: Self.chord(choosing: sender, in: NSApp.currentEvent)))
  }
  @objc public func resetTerminal(_ sender: Any?) {
    beepUnless(
      Core.perform(.resetTerminal, key: Self.chord(choosing: sender, in: NSApp.currentEvent)))
  }

  /// The event, when it is the chord on the item that was chosen. Only that keystroke is the
  /// action's own: the Return that picked it from the omni bar, or from a menu walked with the
  /// keyboard, is a key the daemon would otherwise hand to the program in the pane.
  static func chord(choosing sender: Any?, in event: NSEvent?) -> NSEvent? {
    guard let item = sender as? NSMenuItem else { return nil }
    return BoundAction.chord(matching: event, for: item)
  }

  private func performInPane(_ action: SurfaceAction) {
    guard let chrome = keyboardChrome() else { return }
    if let canvas = chrome.content as? CanvasView {
      canvas.perform(action)
    } else {
      chrome.terminal?.perform(action)
    }
  }

  @objc public func increaseFontSize(_ sender: Any?) {
    beepUnless(Core.adjustFontSize("larger"))
  }

  @objc public func decreaseFontSize(_ sender: Any?) {
    beepUnless(Core.adjustFontSize("smaller"))
  }

  @objc public func resetFontSize(_ sender: Any?) {
    beepUnless(Core.adjustFontSize("reset"))
  }

  @objc public func reloadConfig(_ sender: Any?) {
    Core.reloadConfig()
  }

  /// Opens a new SSH connection to the machine of the pane the keyboard is on, or to the only one
  /// there is.
  @objc public func reconnectSSH(_ sender: Any?) {
    speaking {
      Core.reconnectSSH { [weak self] refused in
        if let refused { self?.tell("No SSH machine was reconnected", refused) }
      }
    }
  }

  @objc public func canvasFocusURL(_ sender: Any?) { stepCanvas(.focusURL) }
  @objc public func canvasReload(_ sender: Any?) { stepCanvas(.reload) }
  @objc public func canvasBack(_ sender: Any?) { stepCanvas(.back) }
  @objc public func canvasForward(_ sender: Any?) { stepCanvas(.forward) }

  /// Steps the URL canvas the keyboard is on. The core refuses any other pane, which is a beep:
  /// these are chords somebody may press out of a browser's habit.
  private func stepCanvas(_ step: Zeno_CanvasStep) {
    speaking {
      Core.canvasNavigate(step) { [weak self] refused in
        self?.beepUnless(refused == nil)
      }
    }
  }

  @objc public func toggleQuickTerminal(_ sender: Any?) {
    Core.setQuickTerminal()
  }

  @objc public func toggleSidebar(_ sender: Any?) {
    Core.toggleSidebar()
  }

  /// Opens the list of what this window does. Answered here rather than by the core: the
  /// list is built from what the core already publishes, and a window is a shell's to open.
  /// Opens another window in this app, onto tabs of its own.
  ///
  /// The app's to do rather than this window's (`WindowOpening`): a window does not make windows,
  /// and the core's answer is a name only the app keeps track of.
  @objc public func newWindow(_ sender: Any?) {
    Core.openWindowAsked?(Core.WindowAsked(name: "", show: "", fresh: true))
  }

  /// Opens the most recently closed window again, onto the tabs it kept.
  @objc public func reopenWindow(_ sender: Any?) {
    Core.openWindowAsked?(Core.WindowAsked(name: "", show: "", fresh: false))
  }

  /// Closes this window as its close button does, so both go through the same check: the last
  /// window closing is a quit.
  @objc public func closeWindow(_ sender: Any?) {
    close()
  }

  @discardableResult
  public func openSetup() -> Bool {
    SetupSheet.open(
      over: window,
      tourAvailable: { [weak self] in
        self?.speaking { Core.hasPluginAction("tour.start") } ?? false
      },
      startTour: { [weak self] in
        self?.runPluginAction("tour.start")
      })
  }

  @objc public func setUpZeno(_ sender: Any?) {
    openSetup()
  }

  @objc public func showShortcuts(_ sender: Any?) {
    shortcuts.show(bindings: Core.bindings())
  }

  /// Quits, ending the sessions this window is attached to rather than leaving them running.
  ///
  /// Asks first, and the asking is the feature. Leaving sessions running is the default, the
  /// promise, and what every other way out of Zeno does; this is the one action in the app
  /// that ends processes holding somebody's work, and until now the only way to do it was
  /// `pgrep` and a signal - which cost a working agent once, because the daemon holding it
  /// looked exactly like the scratch ones beside it.
  ///
  /// What the sheet is told comes from the core rather than from anything accumulated here, so
  /// the machines it names are the ones `zeno window` would name.
  @objc public func quitAndCloseSessions(_ sender: Any?) {
    let machines = Core.machines()
    ConfirmSheet.ask(
      on: window,
      question: QuitSummary.question(machines: machines),
      body: QuitSummary.body(machines: machines),
      confirm: "Quit and Close Sessions"
    ) {
      // Set, then quit through the one path out. The core does the stopping while this
      // window's bridges are still alive, which is the same reason quitting is synchronous
      // at all.
      Core.closeSessionsOnQuit()
      // Canceling now would leave a later, ordinary quit ending every session.
      Copies.quitAgreed = true
      NSApp.terminate(nil)
    }
  }

  /// Runs the upgrade in a tab of its own, or says in a sheet why there is nothing to run: a
  /// refusal from a menu has nowhere else a person would see it.
  @objc public func upgradeZeno(_ sender: Any?) {
    speaking {
      Core.upgradeZeno { [weak self] refused in
        guard let self, let refused else { return }
        ConfirmSheet.tell(on: window, heading: "zeno can’t upgrade itself here", body: refused)
      }
    }
  }

  @objc public func focusNextTab(_ sender: Any?) {
    beepUnless(Core.focus(tabStep: "next"))
  }

  @objc public func focusPreviousTab(_ sender: Any?) {
    beepUnless(Core.focus(tabStep: "previous"))
  }

  /// Presses the numbered chord this item was made for.
  ///
  /// One method for all nine, reading the digit off the item's tag. Nine methods differing by
  /// a digit is nine places for one of them to drift, and the number is data anyway.
  @objc public func pressNumberedChord(_ sender: Any?) {
    guard let item = sender as? NSMenuItem, item.tag > 0 else { return }
    Core.pressNumberedChord(item.tag)
  }

  @objc public func focusPaneAsking(_ sender: Any?) {
    speaking { Core.focusAsking { went in if !went { Beep.play() } } }
  }

  // A beep at either end of the history, for the same reason. The mouse buttons skip these and
  // stay silent there, as a browser's do.
  @objc public func focusBack(_ sender: Any?) {
    if !Core.focusHistory(forward: false) {
      Beep.play()
    }
  }

  @objc public func focusForward(_ sender: Any?) {
    if !Core.focusHistory(forward: true) {
      Beep.play()
    }
  }

  @objc public func focusNextPane(_ sender: Any?) {
    beepUnless(Core.focus(step: "next"))
  }

  @objc public func focusPreviousPane(_ sender: Any?) {
    beepUnless(Core.focus(step: "previous"))
  }

  @objc public func focusNextInRoster(_ sender: Any?) {
    beepUnless(Core.focus(rosterStep: "next"))
  }

  @objc public func focusPreviousInRoster(_ sender: Any?) {
    beepUnless(Core.focus(rosterStep: "previous"))
  }

  @objc public func focusPaneLeft(_ sender: Any?) {
    beepUnless(Core.focus(step: "left"))
  }

  @objc public func focusPaneRight(_ sender: Any?) {
    beepUnless(Core.focus(step: "right"))
  }

  @objc public func focusPaneUp(_ sender: Any?) {
    beepUnless(Core.focus(step: "up"))
  }

  @objc public func focusPaneDown(_ sender: Any?) {
    beepUnless(Core.focus(step: "down"))
  }
}

// MARK: Overlays

extension ZenoWindow: OverlayWindow, OverlayTargets {
  func apply(overlays changed: Zeno_OverlaysChanged) {
    overlays.apply(changed)
    if changed.cards.isEmpty, omniBar.isShown { omniBar.limitHeight(to: nil) }
  }

  func apply(submission changed: Zeno_OverlaySubmissionChanged) {
    overlays.receive(changed)
  }

  func apply(buttonRefused refused: Zeno_OverlayButtonRefused) {
    overlays.receive(buttonRefused: refused)
  }

  fileprivate func attachOverlays() {
    overlays.targets = self
    overlays.windowName = { [weak self] in self?.name ?? "" }
    overlays.hostAction = { target in
      target.role == .terminalMatch
        ? LinkMatchTracker.holding(target.matchHandle)?.hostActionTitle : nil
    }
    overlays.onHostAction = { target in
      Core.invoked(by: OverlayHost.input(of: NSApp.currentEvent)) {
        LinkMatchTracker.holding(target.matchHandle)?.activate()
      }
    }
    overlays.onDismissLink = { handle in LinkMatchTracker.holding(handle)?.end(.dismissed) }
    overlays.onOpenLink = { [weak self] url, daemon in self?.open(cardLink: url, daemon: daemon) }
    split.onLaidOut = { [weak self] in self?.overlays.setNeedsLayout() }
    tabView.onGeometryChanged = { [weak self] in self?.overlays.setNeedsLayout() }
    sidebar.onRowsMoved = { [weak self] in self?.overlays.setNeedsLayout() }
  }

  /// The panes' area, below the band the traffic lights take when the sidebar is folded away.
  func overlaySafeRect(in root: NSView) -> CGRect {
    var rect = root.convert(tabView.bounds, from: tabView)
    let controls = tabView.windowControlArea
    if !controls.isEmpty {
      let band = min(rect.height, controls.maxY)
      rect.origin.y += band
      rect.size.height -= band
    }
    return rect
  }

  func overlayReserved(in root: NSView) -> [Zeno_OverlayReserved] {
    var reserved: [Zeno_OverlayReserved] = []
    if let bar = findBar?.frame(in: root) {
      reserved.append(OverlayGeometry.reserved(bar, for: .editor))
    }
    guard let picker = omniBarRect(in: root) else { return reserved }
    omniBar.limitHeight(
      to: OmniBar.heightLimitPoints(
        leavingRoomFor: overlays.windowChromeCardFootprint, beside: picker,
        within: overlaySafeRect(in: root)))
    reserved.append(OverlayGeometry.reserved(omniBarRect(in: root) ?? picker, for: .sheet))
    return reserved
  }

  func overlayPaneHeaders(in root: NSView) -> [CGRect] {
    tabView.onScreen.compactMap { pane in
      guard let header = tabView.chrome(for: pane)?.header, !header.isHiddenOrHasHiddenAncestor
      else { return nil }
      return OverlayGeometry.uncovered(
        root.convert(header.bounds, from: header), by: covers(over: pane, in: root))
    }
  }

  private func omniBarRect(in root: NSView) -> CGRect? {
    omniBar.frameOnScreen.map { root.convert(window.convertFromScreen($0), from: nil) }
  }

  func overlayPlace(of target: Zeno_OverlayTarget, in root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  {
    let pane = PaneKey(daemon: target.daemonID, pane: target.paneID)
    switch target.role {
    case .paneHeader, .paneBody, .pane:
      guard let chrome = tabView.chrome(for: pane) else { return (.absent(absence(of: pane)), []) }
      let isHeader = target.role == .paneHeader
      let body = chrome.content.view
      let view = isHeader ? chrome.header : body
      // A zoomed-away tile and a header too small to draw are both still there, folded.
      guard !view.isHiddenOrHasHiddenAncestor, view.bounds.width > 0, view.bounds.height > 0
      else { return (.absent(.folded), []) }
      return (.view(view, paneBody: body), covers(over: pane, in: root))
    case .sidebarRow:
      guard split.sidebarVisible else { return (.absent(.hidden), []) }
      guard let row = sidebar.overlayRow(pane: pane) else {
        return (.absent(lists(pane) ? .folded : .gone), [])
      }
      return (.view(row.view, rect: row.rect), [])
    case .tab:
      guard split.sidebarVisible else { return (.absent(.hidden), []) }
      guard let row = sidebar.overlayRow(tab: target.tabID) else {
        let listed = roster.tabs.contains { $0.id == target.tabID }
        return (.absent(listed ? .folded : .gone), [])
      }
      return (.view(row.view, rect: row.rect), [])
    case .windowChrome:
      let height = max(split.chromeBandHeightPoints, PaneHeaderModel.height)
      return (.rect(CGRect(x: 0, y: 0, width: root.bounds.width, height: height)), [])
    case .windowOmniBar:
      guard let rect = omniBarRect(in: root) else { return (.absent(.hidden), []) }
      return (.rect(rect), [])
    case .terminalMatch:
      guard let anchor = LinkMatchTracker.holding(target.matchHandle)?.owner?.linkMatchAnchor,
        anchor.view.window === window
      else { return (.absent(.gone), []) }
      let holder = (anchor.view as? SurfaceView)?.pane
      return (
        .view(anchor.view, rect: anchor.rect), holder.map { covers(over: $0, in: root) } ?? []
      )
    case .window:
      return (.rect(overlaySafeRect(in: root)), [])
    case .message:
      let group = ConversationGroup(daemon: target.daemonID, group: target.group)
      return messagePlace(target.number, in: group, root: root)
    case .unspecified, .UNRECOGNIZED:
      return (.absent(.gone), [])
    }
  }

  /// Where a message is apart from its banner, which the core places: its line in a conversation
  /// on screen, or else its group's card in the sidebar.
  private func messagePlace(_ number: UInt64, in group: ConversationGroup, root: NSView)
    -> (place: OverlayGeometry.Place, covers: [CGRect])
  {
    for pane in tabView.onScreen {
      guard let conversation = tabView.chrome(for: pane)?.content as? ConversationPaneView,
        conversation.group == group, let hosting = conversation.host.hosting,
        let rect = conversation.host.rect(ofMessage: number)
      else { continue }
      return (.view(hosting, rect: rect), covers(over: pane, in: root))
    }
    guard split.sidebarVisible, let card = sidebar.needsYou.view(ofGroup: group) else {
      return (.absent(.hidden), [])
    }
    return (.view(card), [])
  }

  /// A link in a card's text, under the policy for the machine that published the card: one
  /// this window does not know is treated as another machine, so no path on it opens here.
  fileprivate func open(cardLink url: URL, daemon: String) {
    let local = machines[daemon].map { $0.remote != true } ?? false
    LinkPolicy.open(
      LinkPolicy.decide(
        OpenedLink(kind: .hyperlink, url: url.absoluteString), onThisMachine: local),
      on: window, daemon: daemon, opening: openExternalURL,
      saying: "A card linked some text to this address, which the card does not show.")
  }

  /// Why a pane this tab is not drawing is not there: in another tab of this window, in this
  /// tab but zoomed away, or not in this window at all.
  private func absence(of pane: PaneKey) -> Zeno_OverlayVisibility {
    guard let tab = roster.tabs.first(where: { $0.panes.contains { $0.key == pane } }) else {
      return .gone
    }
    return tab.onScreen ? .folded : .hidden
  }

  private func covers(over pane: PaneKey, in root: NSView) -> [CGRect] {
    tabView.panes(over: pane).map { root.convert($0.bounds, from: $0) }
  }
}

/// The sidebar down the left, and everything else to the right of it.
///
/// Its own view rather than arithmetic inside the window, so that the one number here - how
/// much width the list takes - is a pure function a test can call. The list is as wide as it was
/// last dragged, and the regions get what is left.
@MainActor
final class WindowLayout: NSView {
  private var sidebar: NSView?
  private var strip: NSView?
  private weak var overlays: NSView?

  /// The band across the top of the window that the traffic lights and the drag strip take,
  /// as tall as the last layout made it.
  private(set) var chromeBandHeightPoints: CGFloat = 0

  /// Called after each layout, when the sidebar may have folded or the window changed size.
  var onLaidOut: (() -> Void)?
  private let edge = SidebarEdgeView()
  private let dragStrip = WindowDragStrip(frame: .zero)

  var fullScreen = false {
    didSet { needsLayout = true }
  }

  var statusText: String? {
    get { dragStrip.statusText }
    set {
      guard newValue != dragStrip.statusText else { return }
      dragStrip.statusText = newValue
      needsLayout = true
    }
  }

  /// How wide the core says the list is. Mirrored like `sidebarShown`: a drag asks for a width
  /// and this changes when the answer arrives.
  var sidebarWidth = SidebarModel.width {
    didSet { needsLayout = true }
  }

  /// Called while the list's edge is dragged, with the width being asked for.
  var onSidebarDragged: ((CGFloat) -> Void)? {
    get { edge.onDrag }
    set { edge.onDrag = newValue }
  }

  /// Whether the core says the list belongs on screen. Mirrored, never decided: the answer
  /// is written down beside the arrangement and comes back on the next launch.
  var sidebarShown = true {
    didSet { needsLayout = true }
  }

  /// Whether the list is actually on screen, which is not the same question as `sidebarShown`.
  ///
  /// A window narrowed until the list will not fit hides it without anybody deciding to, and
  /// something that can only be reported in the list needs to know the difference - otherwise a
  /// small window is a window that says nothing, which is the bug the problems area exists to
  /// fix.
  private(set) var sidebarVisible = true

  /// Called when the list appears or disappears, whoever caused it.
  var onSidebarVisibilityChanged: (() -> Void)?

  override var isFlipped: Bool { true }

  func attach(sidebar: NSView, strip: NSView) {
    self.sidebar = sidebar
    self.strip = strip
    addSubview(sidebar)
    addSubview(strip)
    addSubview(dragStrip)
    // Last, so it is on top of both: it straddles the line between them.
    addSubview(edge)
    needsLayout = true
  }

  /// The overlays, over everything else and as big as the window: they pass every click that
  /// misses a card through to what is under them.
  func attach(overlays: NSView) {
    self.overlays = overlays
    addSubview(overlays)
    needsLayout = true
  }

  /// Transient notice for `zeno open`, anchored at the bottom right of the pane area so it
  /// stays clear of the bottom-left hover link banner and of the message stack's default corner.
  func attach(openUrlNotice: NSView) {
    guard let strip else { return }
    openUrlNotice.translatesAutoresizingMaskIntoConstraints = false
    addSubview(openUrlNotice)
    NSLayoutConstraint.activate([
      openUrlNotice.trailingAnchor.constraint(equalTo: strip.trailingAnchor, constant: -12),
      openUrlNotice.bottomAnchor.constraint(equalTo: strip.bottomAnchor, constant: -12),
      openUrlNotice.leadingAnchor.constraint(
        greaterThanOrEqualTo: strip.leadingAnchor, constant: 12),
    ])
  }

  /// At the bottom left of the panes, above where a hovered link is shown.
  func attach(floatingCopies: NSView) {
    guard let strip else { return }
    floatingCopies.translatesAutoresizingMaskIntoConstraints = false
    addSubview(floatingCopies)
    NSLayoutConstraint.activate([
      floatingCopies.leadingAnchor.constraint(equalTo: strip.leadingAnchor, constant: 12),
      floatingCopies.bottomAnchor.constraint(equalTo: strip.bottomAnchor, constant: -36),
    ])
  }

  /// The framed views are placed before Auto Layout solves, since the open-URL notice is pinned
  /// to `strip`: placed after, it would be solved against the frame it had before a resize,
  /// until some later pass.
  override func layout() {
    let (listWidth, regionWidth) = SidebarModel.widths(
      in: bounds.width, shown: sidebarShown, wanted: sidebarWidth)
    sidebar?.frame = CGRect(x: 0, y: 0, width: listWidth, height: bounds.height)
    sidebar?.isHidden = listWidth == 0
    edge.frame = CGRect(
      x: listWidth - SidebarEdgeView.reach, y: 0, width: SidebarEdgeView.reach * 2,
      height: bounds.height)
    edge.isHidden = listWidth == 0
    window?.invalidateCursorRects(for: edge)
    strip?.frame = CGRect(x: listWidth, y: 0, width: regionWidth, height: bounds.height)
    strip?.needsLayout = true
    let visible = listWidth > 0
    if visible != sidebarVisible {
      sidebarVisible = visible
      onSidebarVisibilityChanged?()
    }
    let controls = trafficLights()
    let statusXPoints = controls.isNull ? 0 : controls.maxX + WindowDragStrip.paddingPoints
    let reservedWidthPoints =
      statusXPoints + (statusText == nil ? 0 : WindowDragStrip.statusWidthPoints)
    let headerHeightPoints =
      reservedWidthPoints == 0
      ? 0
      : max(
        PaneHeaderModel.height + PaneAppearance.inset, controls.isNull ? 0 : controls.maxY)
    // The list clears the whole title bar, not just the buttons in it: AppKit insets a scroll view
    // that reaches into it, and rows scrolled up are then drawn behind the buttons.
    let aboveListPoints =
      controls.isNull ? headerHeightPoints : max(headerHeightPoints, titlebarHeightPoints)
    dragStrip.frame = CGRect(
      x: 0, y: 0, width: visible && !controls.isNull ? listWidth : reservedWidthPoints,
      height: visible ? aboveListPoints : headerHeightPoints)
    dragStrip.placeStatus(after: statusXPoints)
    (sidebar as? SidebarView)?.windowHeaderHeightPoints = visible ? aboveListPoints : 0
    (strip as? TabView)?.windowControlArea = visible ? .zero : dragStrip.frame

    chromeBandHeightPoints = max(
      headerHeightPoints, controls.isNull ? 0 : controls.maxY)
    overlays?.frame = bounds
    super.layout()
    onLaidOut?()
  }

  private var titlebarHeightPoints: CGFloat {
    guard let window else { return 0 }
    return max(0, bounds.height - window.contentLayoutRect.maxY)
  }

  private func trafficLights() -> CGRect {
    guard let window, !fullScreen else { return .null }
    let controls: [NSWindow.ButtonType] = [.closeButton, .miniaturizeButton, .zoomButton]
    return controls.reduce(into: CGRect.null) { area, type in
      guard let button = window.standardWindowButton(type), !button.isHiddenOrHasHiddenAncestor
      else { return }
      area = area.union(convert(button.bounds, from: button))
    }
  }
}

/// The line between the agent list and the panes, as something to drag.
///
/// Invisible: the list and the panes already meet at a line, and this only gives it a grip. It
/// reaches a few points either side of that line so the pointer does not have to find a single
/// pixel, and it is laid out over both views so it wins the cursor there.
///
/// Like `DividerView`, a drag asks rather than moves: it reports the width the pointer is asking
/// for, and the list moves when the core answers with the width it settled on.
@MainActor
final class SidebarEdgeView: NSView {
  /// How far the grip reaches either side of the line, in points.
  static let reach: CGFloat = 3

  var onDrag: ((CGFloat) -> Void)?

  override func resetCursorRects() {
    addCursorRect(bounds, cursor: .resizeLeftRight)
  }

  /// Takes the press. AppKit otherwise passes it to the list under the grip's left half, whose
  /// table follows the mouse until the release and so takes the whole drag.
  override func mouseDown(with event: NSEvent) {}

  override func mouseDragged(with event: NSEvent) {
    guard let superview else { return }
    onDrag?(superview.convert(event.locationInWindow, from: nil).x)
  }
}
