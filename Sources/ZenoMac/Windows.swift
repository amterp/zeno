import AppKit
import os

/// One of this process's windows, as the core's events reach it.
///
/// A protocol rather than `ZenoWindow` itself so that which window an event goes to can be
/// tested without a renderer: a real window needs a GPU and a libghostty runtime, and routing is
/// a question about names.
@MainActor
public protocol ShellWindow: AnyObject {
  /// What the core calls this window (`window-2`), which every event for it carries.
  var name: String { get }
  /// The platform window, which is how the window in front is found.
  var platformWindow: NSWindow { get }

  func apply(_ contents: WindowContents)
  func apply(_ roster: Roster)
  func apply(presentation: Presentation)
  func apply(pane: PaneKey, agent: PaneAgent)
  func apply(daemon: String, health: String, detail: String)
  func apply(appearance: Core.Appearance)
  func apply(bindings: [Core.Binding])
  func apply(problems: [Problem])
  func apply(copies: [RunningCopy])
  func apply(groups: [SidebarModel.MessageGroup])
  func apply(asking: [AskingEntry])
  func hold(_ held: HeldPaste)
  func apply(pane: PaneKey, imagePasting: Bool, error: String)
  func apply(pane: PaneKey, fileCopying: Bool, error: String)
  /// Says why files that were dropped on a pane went nowhere.
  func refuseDrop(_ error: String)
  /// Opens a link the core forwarded from a pane on an SSH machine, or says why it could not.
  func openForwarded(link url: String, error: String)
  /// Whether this window draws the banners for messages to the human now: it is the main window,
  /// and on screen.
  var drawsBanners: Bool { get }
  /// Whether this window lists the pane, which decides where a held paste is asked about.
  func lists(_ pane: PaneKey) -> Bool
  /// What the pane's agent was last said to be doing, or nil before the window has heard.
  func agent(_ pane: PaneKey) -> PaneAgent?
  func raise()
  /// Closes as its close button does, so the last window's close is still a quit.
  func close()
}

/// A window that can show a group's conversation in place of its panes. Apart from `ShellWindow`
/// because the seam's generated types are internal to this module.
@MainActor
protocol ConversationWindow: AnyObject {
  func apply(conversation: Zeno_ConversationChanged)
  func apply(conversationMembers: Zeno_ConversationMembersChanged)
  func apply(messageBox: Zeno_MessageBoxChanged)
}

@MainActor
protocol PaneQuestionWindow: AnyObject {
  /// Shows what the code of a pane's type asks, over the window that shows the pane.
  func ask(_ prompt: Core.PluginPrompt, in pane: PaneKey)
  /// Takes a question back. A window that was not asked it ignores this.
  func withdrawQuestion(daemonID: String, id: UInt64)
}

@MainActor
protocol CanvasWindow: AnyObject {
  func apply(pane: PaneKey, canvasRevision: UInt64, reset: Bool)
  func deliver(canvas pane: PaneKey, event: CanvasPageEvent)
  /// The canvas this window draws for `pane`, or nil when it draws none.
  func shownCanvas(_ pane: PaneKey) -> CanvasView?
  /// A step asked of a URL canvas, for the window drawing it. Any other window ignores it.
  func step(canvas pane: PaneKey, _ step: CanvasStep)
  /// How a forward a URL canvas asked for went, for the window drawing it.
  func forwarded(
    canvas pane: PaneKey, pageID: UInt64, asked: String, reached: String, error: String)
}

@MainActor
protocol OpenUrlWindow: AnyObject {
  func open(programUrl asked: Zeno_OpenUrlRequested)
}

@MainActor
protocol WorkspaceRefusalWindow: AnyObject {
  func workspaceChangeRefused(request: String, reason: String)
}

@MainActor
protocol CopyModeWindow: AnyObject {
  func toggleCopyMode(pane: PaneKey)
}

/// A window that draws the overlays the core publishes for it.
@MainActor
protocol OverlayWindow: AnyObject {
  func apply(overlays: Zeno_OverlaysChanged)
  func apply(submission: Zeno_OverlaySubmissionChanged)
  func apply(buttonRefused: Zeno_OverlayButtonRefused)
}

@MainActor
protocol PaneAnimatingWindow: AnyObject {
  func beginPaneAnimation(_ action: PaneAnimationAction, id: UUID)
  func endPaneAnimation(id: UUID)
  func apply(_ settings: PaneAnimationSettings)
}

/// Every window this process has open, by the name the core gave each (mip/0006-one-process.md,
/// Fencil: one-process-for-all-windows).
///
/// Holds them, rather than only knowing of them: a window is closed by taking it out of here,
/// which is what lets go of its surfaces and their bridges.
@MainActor
public enum Windows {
  private static var open: [ShellWindow] = []

  /// Takes a window on once the core has named it. Events for it are delivered from here on.
  public static func register(_ window: ShellWindow) {
    open.removeAll { $0 === window }
    open.append(window)
    if Core.windowInFront.isEmpty { cameToTheFront(window) }
  }

  /// Lets a window go, after it has closed.
  public static func remove(_ window: ShellWindow) {
    open.removeAll { $0 === window }
    EmptiedWindow.windowRemoved(window.name)
    Core.forgetLane(of: window.name)
    if Core.windowInFront == window.name {
      Core.windowInFront = inFront?.name ?? open.last?.name ?? ""
    }
  }

  public static func named(_ name: String) -> ShellWindow? {
    open.first { $0.name == name }
  }

  public static var all: [ShellWindow] { open }

  /// The window somebody is looking at: the key window, or the main one when a panel is key,
  /// taking a sheet as the window it belongs to.
  public static var inFront: ShellWindow? {
    for candidate in [NSApp.keyWindow, NSApp.mainWindow].compactMap({ $0 }) {
      var window = candidate
      while let parent = window.sheetParent { window = parent }
      if let found = open.first(where: { $0.platformWindow === window }) { return found }
    }
    return nil
  }

  /// Says a window came to the front, so a request sent from no window in particular - a menu
  /// item, a chord - is about it.
  public static func cameToTheFront(_ window: ShellWindow) {
    Core.windowInFront = window.name
  }

  /// Forgets every window, for a test that registered some.
  static func forgetAll() {
    open.removeAll()
    EmptiedWindow.forgetAll()
    Core.windowInFront = ""
  }
}

extension Core {
  /// Which window a request that names none is about.
  ///
  /// Read from whichever thread sends, and a request is sent from more than the main thread, so a
  /// lock rather than the main actor's isolation.
  private struct Addressing {
    /// The window whose code is sending, while it is (`speaking(for:_:)`).
    var speaking: [String] = []
    /// The window that came to the front last.
    var front = ""
  }

  private static let addressing = OSAllocatedUnfairLock(initialState: Addressing())

  /// The window that came to the front last, and so the one a menu item or a chord is about.
  public internal(set) static var windowInFront: String {
    get { addressing.withLock { $0.front } }
    set { addressing.withLock { $0.front = newValue } }
  }

  /// Runs `body` with every request it sends naming `window`, unless it names one itself.
  ///
  /// What a window wraps around everything it sends on its own account: its list's clicks, its
  /// context menus, its frame. A window behind another still sends - a click in a list, a frame
  /// settling - and the window in front is not the one it is about.
  @discardableResult
  public static func speaking<T>(for window: String, _ body: () throws -> T) rethrows -> T {
    // Empty is nobody in particular, which leaves the window in front to answer.
    if window.isEmpty { return try body() }
    addressing.withLock { $0.speaking.append(window) }
    defer { addressing.withLock { _ = $0.speaking.popLast() } }
    return try body()
  }

  /// Names the window a request is for when it names none: the window speaking, else the one in
  /// front. The core decides for itself when neither is known.
  static func address(_ request: inout Zeno_Request) {
    guard request.window.isEmpty else { return }
    // A log line is about the app, and names no window.
    if case .logRecord = request.payload { return }
    request.window = addressing.withLock { $0.speaking.last ?? $0.front }
  }
}

/// What the menu bar's items are aimed at: the window in front, found when an item is chosen or
/// checked rather than when the menu was built.
///
/// An explicit target rather than none, which would walk the responder chain from the surface
/// with the keyboard - and these actions are the window's, not a surface's (`AppMenu.entry`).
/// Forwarded rather than retargeted at each key change, so the menu is built once per set of
/// bindings whatever windows come and go.
public final class KeyWindowActions: NSObject, NSMenuItemValidation {
  @MainActor public static let shared = KeyWindowActions()

  /// The window an item acts on, or none when no window is open.
  @MainActor static var window: ZenoWindow? {
    (Windows.inFront ?? Windows.named(Core.windowInFront)) as? ZenoWindow
  }

  public override func responds(to selector: Selector!) -> Bool {
    super.responds(to: selector) || ZenoWindow.instancesRespond(to: selector)
  }

  public override func forwardingTarget(for selector: Selector!) -> Any? {
    guard ZenoWindow.instancesRespond(to: selector) else {
      return super.forwardingTarget(for: selector)
    }
    return MainActor.assumeIsolated { Self.window }
  }

  @MainActor @objc public func toggleQuickTerminal(_ sender: Any?) {
    Core.setQuickTerminal()
  }

  /// An item is off while there is no window for it to act on, so it is never sent to nobody.
  public func validateMenuItem(_ item: NSMenuItem) -> Bool {
    MainActor.assumeIsolated {
      if item.action == #selector(toggleQuickTerminal(_:)) { return true }
      if NSApp?.keyWindow is QuickTerminalPanel { return false }
      guard let window = Self.window else { return false }
      return window.validateMenuItem(item)
    }
  }
}
