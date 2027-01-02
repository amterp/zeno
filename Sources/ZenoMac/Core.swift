import AppKit
import CZeno
import Foundation
import SwiftProtobuf
import ZenoRenderer
import os

// The shell's side of the seam. Everything the shell asks of the core goes through here,
// and every request it builds is a message from proto/zeno.proto - so a shell operation
// the schema cannot express shows up as a missing message rather than hiding as a call
// into another Swift module (mip/0001-portable-core.md, Fencil: shell-core-seam,
// protobuf-schema-split).
//
// Logging is the whole of what crosses today. Deliberately: it is high-volume and its
// failures are visible and cheap, which makes it the right first passenger for a boundary
// nothing has ridden yet.

public enum Core {
  private static let conversationActions = DispatchQueue(
    label: "zeno.conversationActions", qos: .userInitiated)
  @MainActor private static var lanes: [String: WindowLane] = [:]
  @MainActor public static var configRead: (@MainActor ([String]) -> Void)?
  @MainActor private(set) static var paneAnimationSettings = PaneAnimationSettings()
  /// Swapped for a recorder in tests. Background requests capture it before leaving the main
  /// thread, so changing it cannot redirect an in-flight request or its diagnostic records.
  nonisolated(unsafe) public static var dispatcher: Dispatcher = CoreDispatcher()

  /// Hands the core what it cannot work out for itself, and starts listening for what it
  /// decides on its own.
  ///
  /// `logPath` nil turns logging off, which is what a release build does unless asked.
  public static func start(
    logPath: String?, configPath: String? = nil, configMayBeAbsent: Bool = false,
    daemon: DaemonLocation? = nil,
    statePath: String? = nil, commandSocketPath: String? = nil, commandsPath: String? = nil,
    daemonRecordsPath: String? = nil, tabHoldersPath: String? = nil, telemetryPath: String? = nil,
    show: String? = nil, upgrade: Upgrading.Plan? = nil, process: String = "app"
  ) {
    zeno_set_event_callback(coreEventArrived)

    var startup = Zeno_Startup()
    startup.logPath = logPath ?? ""
    startup.configPath = configPath ?? ""
    startup.configMayBeAbsent = configMayBeAbsent
    startup.daemonPath = daemon?.binary ?? ""
    startup.daemonDataPath = daemon?.data ?? ""
    startup.remoteDaemonsPath = daemon?.remote ?? ""
    startup.statePath = statePath ?? ""
    startup.commandSocketPath = commandSocketPath ?? ""
    startup.commandsPath = commandsPath ?? ""
    startup.daemonRecordsPath = daemonRecordsPath ?? ""
    startup.tabHoldersPath = tabHoldersPath ?? ""
    startup.telemetryDir = telemetryPath ?? ""
    startup.show = show ?? ""
    switch upgrade {
    case .run(let command): startup.upgradeCommand = command
    case .refused(let why): startup.upgradeRefused = why
    case nil: break
    }
    startup.locale = platformLocale() ?? ""
    startup.logLevel = ProcessInfo.processInfo.environment["ZENO_LOG_LEVEL"] ?? ""
    startup.process = process
    var request = Zeno_Request()
    request.startup = startup
    send(request)
    watchForTermination()
    stayResponsive()
  }

  /// The arrangements of this install's windows that were open when Zeno last ended, focused
  /// longest ago first, for a launch to open again.
  ///
  /// Asked before `start`, because the answer decides what `Startup` is told: the first of them
  /// is the first window. The core reads the record of which window holds each tab, which is its
  /// own, and needs no session to do it.
  public static func reopening(tabHoldersPath: String?) -> [String] {
    guard let tabHoldersPath else { return [] }
    var read = Zeno_ReadReopening()
    read.tabHoldersPath = tabHoldersPath
    var request = Zeno_Request()
    request.readReopening = read
    guard case .reopening(let reopening) = send(request) else { return [] }
    return reopening.arrangements
  }

  /// What claiming the app came to (mip/0006-one-process.md, section 5; Fencil:
  /// one-process-for-all-windows).
  public enum AppClaim: Equatable {
    /// This process is the app of its install, and keeps its state in this directory - or
    /// nowhere, when there is no Zeno home.
    case claimed(stateDirectory: String?)
    /// Another process of this install already is, and was handed what this launch was asked to
    /// do. Nothing is left for this one.
    case handedOver
    /// Another process is the app and could not be handed anything; the reason says why and what
    /// to do.
    case refused(String)
  }

  /// Makes this process the one app of its install under `home`, or hands `asking` to the app
  /// that already is.
  ///
  /// Asked before `start`, like `reopening`: the answer decides whether this launch runs at all,
  /// and where its windows' state is kept.
  public static func claimApp(
    home: String?, commandSocketPath: String?, asking: WindowAsked, alone: Bool = false
  ) -> AppClaim {
    var ask = Zeno_AskForWindow()
    ask.fresh = asking.fresh
    ask.name = asking.name
    ask.show = asking.show
    ask.any = asking.any
    ask.daemon = asking.daemon
    ask.tab = asking.tab
    var claim = Zeno_ClaimApp()
    claim.home = home ?? ""
    claim.commandSocketPath = commandSocketPath ?? ""
    claim.ask = ask
    claim.alone = alone
    var request = Zeno_Request()
    request.claimApp = claim
    switch send(request) {
    case .appClaim(let answer) where answer.claimed:
      return .claimed(stateDirectory: answer.stateDirectory.isEmpty ? nil : answer.stateDirectory)
    case .appClaim:
      return .handedOver
    case .failure(let failure):
      return .refused(failure.reason)
    default:
      let reason = "the core answered a claim on the app with something it should not have"
      FileHandle.standardError.write(Data("zeno: \(reason)\n".utf8))
      return .refused(reason)
    }
  }

  /// Moves the arrangements and the record every install shared into this install's own state
  /// directory, when this is the release and nothing has been moved yet.
  public static func adoptOldState(home: String?) {
    guard let home else { return }
    var adopt = Zeno_AdoptOldState()
    adopt.home = home
    var request = Zeno_Request()
    request.adoptOldState = adopt
    send(request)
  }

  /// Keeps macOS from napping this process for as long as it runs.
  ///
  /// A window nobody can see, which includes every window while the screen is locked, is
  /// napped: every thread of the process drops to the background priority, 4, below a build
  /// running at nice 10. This process answers the command socket that agents drive the window
  /// through, and reads every daemon's answers and events, and agents do that most while
  /// nobody is watching. Napped under a build, a `zeno pane read` took thirteen seconds and
  /// then timed out, because the daemon's answer sat waiting for this process to read it.
  ///
  /// Idle system sleep stays allowed: this asks only that the work be run, not that the Mac
  /// stay awake for it.
  private static func stayResponsive() {
    responsive = ProcessInfo.processInfo.beginActivity(
      options: .userInitiatedAllowingIdleSystemSleep,
      reason: "Zeno answers the agents in its panes, which drive it while nobody is looking")
  }

  /// Held for the process's lifetime: ending the activity is what lets the nap back in.
  nonisolated(unsafe) private static var responsive: NSObjectProtocol?

  /// Tells the core when this process is going away.
  ///
  /// The one thing about its own lifetime the core cannot see: it is a dylib, and a dylib does
  /// not get to notice its host terminating. What it does about it - handing every pane back at
  /// the size its daemon draws it at, because the daemon holds a pane at its controller's
  /// geometry and never lets go - has to happen while this window's bridges are still alive to
  /// relay it, so this is sent synchronously and the core answers when it is done.
  ///
  /// Registered here rather than in the app delegate, because this is the shell's one edge onto
  /// the core and the delegate is deliberately a thing that decides nothing.
  ///
  /// `willTerminate` rather than a window closing: quitting is what leaves a session behind,
  /// and ⌘Q does not close windows on the way out.
  private static func watchForTermination() {
    NotificationCenter.default.addObserver(
      forName: NSApplication.willTerminateNotification, object: nil, queue: .main
    ) { _ in
      quitting(closeSessions: closingSessions)
    }
  }

  /// Whether this quit is the one that ends the sessions too.
  ///
  /// Set by the menu item that asks, and read by the observer above, because between the two
  /// is `NSApp.terminate` and there is nothing to carry a value through it. It is not a second
  /// way to quit: there is one path out and this says which of two things it does on the way.
  nonisolated(unsafe) private static var closingSessions = false

  /// Ends the sessions this window is attached to as part of quitting, rather than leaving
  /// them running.
  ///
  /// Answered when the daemons have stopped, which is why it is worth setting a flag rather
  /// than sending a second message: the shell is holding its own termination open on the reply
  /// either way, and one path out is what stops a quit that half-happened.
  public static func closeSessionsOnQuit() {
    closingSessions = true
  }

  static func quitting(closeSessions: Bool) {
    var quitting = Zeno_Quitting()
    quitting.closeSessions = closeSessions
    var request = Zeno_Request()
    request.quitting = quitting
    send(request)
  }

  /// Every machine this window is attached to, and what each is holding.
  ///
  /// Asked rather than accumulated from events, because it is read once at the moment somebody
  /// is deciding whether to end them - and a picture assembled from four event streams would be
  /// a second answer that can disagree with `zeno window`.
  public static func machines() -> [Machine] {
    var request = Zeno_Request()
    request.readWindow = Zeno_ReadWindow()
    guard case .window(let answer) = send(request) else { return [] }
    return answer.daemons.map {
      Machine(
        daemon: $0.daemonID, host: $0.host, socket: $0.socket,
        startedByZeno: $0.startedByZeno, panes: Int($0.panes), directories: $0.directories)
    }
  }

  /// Every other window, open or closed, as somebody picking where a tab goes would name it.
  public static func otherWindows() -> [OtherWindow] {
    var request = Zeno_Request()
    request.readWindow = Zeno_ReadWindow()
    guard case .window(let answer) = send(request) else { return [] }
    return answer.windows.map { OtherWindow(name: $0.name, pid: $0.pid, tabs: $0.tabs.count) }
  }

  /// Another window, open or closed.
  public struct OtherWindow: Equatable, Sendable {
    /// What names it when it is closed, and what a move is sent with either way.
    public let name: String
    /// Zero once it has closed.
    public let pid: UInt32
    public let tabs: Int

    /// How a menu says it: by name, which `zeno tab move --window` takes. Not by pid, which
    /// windows in one process share.
    public var title: String {
      let held = tabs == 1 ? "1 tab" : "\(tabs) tabs"
      return pid == 0 ? "\(name) (closed, \(held))" : "\(name) (\(held))"
    }
  }

  /// Hands a tab to a window or reorders it within one. An empty tab means the one this window is
  /// showing, and an empty window means this one.
  @MainActor
  public static func moveTab(
    _ tab: String = "", to window: String, before: String = "", after: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var moved = Zeno_MoveTab()
    moved.tabID = tab
    moved.window = window
    moved.before = before
    moved.after = after
    var request = Zeno_Request()
    request.moveTab = moved
    act(
      "Move Tab", request,
      pin: tab.isEmpty ? { $0.moveTab.tabID = $1.tab } : nil, pinsTab: true,
      movesKeyboard: true
    ) { then(refusal($0)) }
  }

  /// One machine this window is attached to.
  public struct Machine: Equatable, Sendable {
    public let daemon: String
    /// Where it runs, or empty for this machine.
    public let host: String
    public let socket: String
    public let startedByZeno: Bool
    public let panes: Int
    public let directories: [String]

    public init(
      daemon: String, host: String, socket: String, startedByZeno: Bool, panes: Int,
      directories: [String]
    ) {
      self.daemon = daemon
      self.host = host
      self.socket = socket
      self.startedByZeno = startedByZeno
      self.panes = panes
      self.directories = directories
    }
  }

  /// Whether records may carry what the user actually typed.
  ///
  /// Read here rather than asked of the core, because it is a process-wide privacy switch
  /// and the bridges read the same variable. Off unless `ZENO_LOG_INPUT=1`, in debug
  /// builds too: a log of every keystroke is a keylogger no matter who wrote it, and this
  /// one lands in a file that gets attached to bug reports.
  public static let includesInput = ProcessInfo.processInfo.environment["ZENO_LOG_INPUT"] == "1"

  /// Points this window's keyboard at a daemon-owned pane, and answers the window's name.
  ///
  /// Everything that follows is pushed rather than returned: the core opens a socket for
  /// every pane in that pane's tab and publishes the whole view, which is what builds the
  /// surfaces. So the answer here is only whether there is anything to show at all - nil
  /// means the window renders nothing and ignores the keyboard, and the core has already said
  /// why on stderr and in the log.
  @discardableResult
  public static func attach(paneID: String) -> String? {
    var attach = Zeno_AttachPane()
    attach.paneID = paneID
    var request = Zeno_Request()
    request.attachPane = attach
    guard case .attached(let attached) = send(request) else { return nil }
    return attached.window
  }

  /// Opens a window onto whatever the daemons hold, and answers its name: the window `Startup`
  /// described when `arrangement` is nil, which is what a bare `zeno` means, or another one
  /// remembered there.
  ///
  /// The same shape as `attach`: everything about what ends up on screen is pushed, so the
  /// answer here is only whether there is a session behind this window at all. Nil means it
  /// renders nothing, and the core has already said why on stderr and in the log.
  @discardableResult
  public static func open(
    arrangement: String? = nil, show: String? = nil, daemon: String = "", tab: String = ""
  ) -> String? {
    var open = Zeno_OpenWindow()
    open.statePath = arrangement ?? ""
    open.show = show ?? ""
    open.daemon = daemon
    open.tab = tab
    var request = Zeno_Request()
    request.openWindow = open
    guard case .opened(let opened) = send(request) else { return nil }
    return opened.window
  }

  /// A press, with everything the core needs to decide what it meant, and whether the pane's
  /// program got it - as the key itself or as text an input method committed.
  ///
  /// False for anything else the core answers, a refusal included: a key the program did not
  /// get is one the pane's surface must not act on either.
  ///
  /// Internal, like every generated type: the seam's vocabulary is the shell's business
  /// and stops at this module's edge.
  static func send(
    keyDown key: Zeno_KeyEvent,
    wasComposing: Bool,
    committed: String?,
    stillComposing: Bool,
    quickTerminal: UInt64? = nil
  ) -> Bool {
    var down = Zeno_KeyDown()
    down.key = key
    down.wasComposing = wasComposing
    if let committed { down.committed = committed }
    down.stillComposing = stillComposing
    return handled(down, quickTerminal: quickTerminal)?.toPane ?? false
  }

  /// Gives a press to the pane's type if the type takes it, and says whether it did.
  static func offerToType(_ key: Zeno_KeyEvent, quickTerminal: UInt64? = nil) -> Bool {
    var down = Zeno_KeyDown()
    down.key = key
    down.beforeInputMethod = true
    return handled(down, quickTerminal: quickTerminal)?.toType ?? false
  }

  private static func handled(_ down: Zeno_KeyDown, quickTerminal: UInt64?) -> Zeno_KeyHandled? {
    let answer: Zeno_Response.OneOf_Payload?
    if let quickTerminal {
      answer = quickTerminalInput(.keyDown(down), presentation: quickTerminal)
    } else {
      var request = Zeno_Request()
      request.keyDown = down
      // A chord the core dispatches is the person's gesture, so the press carries it.
      answer = invoked(by: .keyboard) { send(request) }
    }
    guard case .keyHandled(let handled) = answer else { return nil }
    return handled
  }

  static func send(keyUp key: Zeno_KeyEvent, quickTerminal: UInt64? = nil) {
    var up = Zeno_KeyUp()
    up.key = key
    if let quickTerminal {
      quickTerminalInput(.keyUp(up), presentation: quickTerminal)
    } else {
      var request = Zeno_Request()
      request.keyUp = up
      send(request)
    }
  }

  @discardableResult
  static func quickTerminalInput(
    _ input: Zeno_QuickTerminalInput.OneOf_Input, presentation: UInt64
  ) -> Zeno_Response.OneOf_Payload? {
    var request = Zeno_Request()
    request.quickTerminalInput = .with {
      $0.presentation = presentation
      $0.input = input
    }
    return send(request)
  }

  static func sendCanvasKey(
    _ event: NSEvent, to pane: PaneKey, inAddressField: Bool = false
  ) -> Bool {
    var target = Zeno_CanvasKeyTarget()
    target.daemonID = pane.daemon
    target.paneID = pane.pane
    target.inAddressField = inAddressField
    var request = Zeno_Request()
    switch event.type {
    case .keyDown:
      var down = Zeno_KeyDown()
      down.key = event.zenoKeyEvent(
        action: event.isARepeat ? "repeated" : "press", isComposing: false)
      down.canvasTarget = target
      request.keyDown = down
    case .keyUp:
      var up = Zeno_KeyUp()
      up.key = event.zenoKeyEvent(action: "release", isComposing: false)
      up.canvasTarget = target
      request.keyUp = up
    default:
      return false
    }
    guard case .canvasKeyHandled(let handled) = send(request) else { return false }
    return handled.toView
  }

  static func readCanvasPage(_ pane: PaneKey, window: String, through dispatcher: Dispatcher)
    throws -> CanvasPage
  {
    var page = Zeno_CanvasPage()
    page.daemonID = pane.daemon
    page.paneID = pane.pane
    var request = Zeno_Request()
    request.window = window
    request.canvasPage = page
    guard case .canvasRendered(let rendered) = send(request, through: dispatcher),
      let kind = CanvasInfo.Kind(rendered.kind)
    else { throw CanvasPageUnavailable() }
    return CanvasPage(
      revision: rendered.revision, kind: kind, title: nil, html: rendered.html,
      url: rendered.url.isEmpty ? nil : rendered.url,
      policy: CanvasPolicy(
        loadSchemes: rendered.loadSchemes, scriptsEnabled: rendered.scriptsEnabled,
        externalLinkSchemes: rendered.externalLinkSchemes, allowNetwork: rendered.allowNetwork,
        lockdownMode: rendered.lockdownMode, bridgeEnabled: rendered.bridgeEnabled,
        allowNavigation: rendered.allowNavigation, persistentStore: rendered.persistentStore),
      callsign: rendered.callsign, opener: rendered.opener, daemon: rendered.daemon)
  }

  /// Carries out what a canvas's page asked for through `window.zeno`, off the main thread:
  /// an action can wait on its daemon for as long as its handler runs.
  @MainActor
  static func canvasBridge(
    _ call: CanvasBridgeCall, from pane: PaneKey, window: String,
    then: @escaping @MainActor @Sendable (Zeno_Response.OneOf_Payload?) -> Void
  ) {
    var asked = Zeno_CanvasBridgeCall()
    asked.daemonID = pane.daemon
    asked.paneID = pane.pane
    switch call {
    case .post(let body, let group, let delivery):
      var post = Zeno_CanvasBridgeCall.Post()
      post.body = body
      if let group { post.group = group }
      if let delivery { post.delivery = delivery }
      asked.post = post
    case .action(let id, let argsJSON, let target):
      var action = Zeno_CanvasBridgeCall.Action()
      action.action = id
      action.argsJson = argsJSON
      if let target { action.pane = target }
      asked.action = action
    }
    var request = Zeno_Request()
    request.window = window
    request.canvasBridgeCall = asked
    sendLater(request, then: then)
  }

  /// Tells the canvas's daemon what the scripts of the page drawn for `revision` failed with,
  /// off the main thread, or with no `errors` that its scripts did not run. Nothing waits on
  /// the answer, and the pane has drawn its own banner: a refusal means the canvas has closed,
  /// its daemon is too old to keep the report, or its daemon could not be reached, which
  /// leaves the daemon with the report before this one until the page fails again or reloads.
  @MainActor
  static func reportCanvasScriptErrors(
    _ errors: CanvasScriptErrors?, of pane: PaneKey, revision: UInt64, window: String
  ) {
    var report = Zeno_ReportCanvasScriptErrors()
    report.daemonID = pane.daemon
    report.paneID = pane.pane
    report.revision = revision
    if let errors { report.scriptErrors = wire(errors) }
    var request = Zeno_Request()
    request.window = window
    request.reportCanvasScriptErrors = report
    sendLater(request, queue: canvasScriptErrorReports) { _ in }
  }

  private static func wire(_ errors: CanvasScriptErrors) -> Zeno_CanvasScriptErrors {
    var wire = Zeno_CanvasScriptErrors()
    wire.truncated = errors.truncated
    wire.errors = errors.errors.map { error in
      var reported = Zeno_CanvasScriptError()
      switch error.kind {
      case .parse: reported.kind = .parse
      case .exception: reported.kind = .exception
      case .rejection: reported.kind = .rejection
      case .load: reported.kind = .load
      }
      reported.message = error.message
      reported.line = error.line
      reported.column = error.column
      reported.source = error.source
      return reported
    }
    return wire
  }

  /// One at a time: each report replaces the last, so two sent out of order would leave the
  /// daemon holding the older.
  /// Answers the core's ask for a picture of a canvas, off the main thread.
  @MainActor
  static func canvasScreenshotTaken(
    asked: UInt64, _ taken: Result<CanvasScreenshot, CanvasRefusal>
  ) {
    var answer = Zeno_CanvasScreenshotTaken()
    answer.asked = asked
    switch taken {
    case .success(let shot):
      var screenshot = Zeno_CanvasScreenshot()
      screenshot.png = shot.png
      screenshot.widthPx = shot.widthPx
      screenshot.heightPx = shot.heightPx
      answer.screenshot = screenshot
    case .failure(let refusal):
      answer.refusal = refusal.reason
    }
    var request = Zeno_Request()
    request.canvasScreenshotTaken = answer
    sendLater(request) { _ in }
  }

  /// Answers the core's ask to scroll a canvas, off the main thread.
  @MainActor
  static func canvasScrollAnswered(
    asked: UInt64, _ result: Result<CanvasScrolled, CanvasRefusal>
  ) {
    var answer = Zeno_CanvasScrollAnswered()
    answer.asked = asked
    switch result {
    case .success(let at):
      var scrolled = Zeno_CanvasScrolled()
      scrolled.yCssPx = at.yCssPx
      scrolled.heightCssPx = at.heightCssPx
      scrolled.visibleCssPx = at.visibleCssPx
      answer.scrolled = scrolled
    case .failure(let refusal):
      answer.refusal = refusal.reason
    }
    var request = Zeno_Request()
    request.canvasScrollAnswered = answer
    sendLater(request) { _ in }
  }

  /// Does `ask` with the canvas `pane`, which at most one window draws, and only that one has the
  /// page.
  @MainActor
  private static func askShownCanvas<Answer: Sendable>(
    _ pane: PaneKey, _ ask: (CanvasView) async throws -> Answer
  ) async -> Result<Answer, CanvasRefusal> {
    guard
      let canvas = Windows.all.lazy.compactMap({ ($0 as? CanvasWindow)?.shownCanvas(pane) }).first
    else {
      return .failure(
        CanvasRefusal(
          reason: "no window shows canvas \(pane.pane): it is hidden, or in a tab no window has "
            + "open. Show it with `zeno pane show` and ask again"))
    }
    do {
      return .success(try await ask(canvas))
    } catch let refusal as CanvasRefusal {
      return .failure(refusal)
    } catch {
      return .failure(CanvasRefusal(reason: error.localizedDescription))
    }
  }

  /// Answers the core's ask for a picture of a window, off the main thread.
  @MainActor
  static func windowScreenshotTaken(
    asked: UInt64, _ taken: Result<WindowScreenshot, WindowScreenshotRefusal>
  ) {
    var answer = Zeno_WindowScreenshotTaken()
    answer.asked = asked
    switch taken {
    case .success(let shot):
      var screenshot = Zeno_WindowScreenshot()
      screenshot.png = shot.png
      screenshot.widthPx = shot.widthPx
      screenshot.heightPx = shot.heightPx
      screenshot.widthPoints = shot.widthPoints
      screenshot.heightPoints = shot.heightPoints
      answer.screenshot = screenshot
    case .failure(let refusal):
      answer.refusal = refusal.reason
    }
    var request = Zeno_Request()
    request.windowScreenshotTaken = answer
    sendLater(request) { _ in }
  }

  /// Answers the core's ask to give a window some input, off the main thread.
  @MainActor
  static func inputAnswered(asked: UInt64, _ given: Result<String, InputRefusal>) {
    var answer = Zeno_InputAnswered()
    answer.asked = asked
    switch given {
    case .success(let took):
      answer.given.took = took
      answer.given.menu = SyntheticInput.openMenuItems.map { item in
        var described = Zeno_InputMenuItem()
        described.title = item.title
        described.enabled = item.isEnabled
        described.checked = item.state != .off
        described.hasSubmenu_p = item.hasSubmenu
        return described
      }
    case .failure(let refusal):
      answer.refusal = refusal.reason
    }
    var request = Zeno_Request()
    request.inputAnswered = answer
    sendLater(request) { _ in }
  }

  private static let canvasScriptErrorReports = DispatchQueue(
    label: "dev.amterp.zeno.canvas-script-errors", qos: .utility)

  /// Asks for the port a URL canvas's page names on its own machine to be forwarded here. Off
  /// the main thread, and `CanvasForwarded` says later how a forward went: making one waits on
  /// the machine's SSH connection.
  @MainActor
  static func canvasForward(
    _ url: URL, from pane: PaneKey, pageID: UInt64, window: String,
    then: @escaping @MainActor @Sendable (CanvasForwardAnswer) -> Void
  ) {
    var forward = Zeno_CanvasForward()
    forward.daemonID = pane.daemon
    forward.paneID = pane.pane
    forward.url = url.absoluteString
    forward.pageID = pageID
    var request = Zeno_Request()
    request.window = window
    request.canvasForward = forward
    sendLater(request) { payload in
      switch payload {
      case .canvasForwarding(let answer): then(answer.forwarding ? .forwarding : .direct)
      case .failure(let failure): then(.refused(failure.reason))
      default: then(.refused("The page's port was not forwarded."))
      }
    }
  }

  private struct CanvasPageUnavailable: Error {}

  public static func send(text: String) {
    var send = Zeno_SendText()
    send.text = text
    var request = Zeno_Request()
    request.sendText = send
    Core.send(request)
  }

  /// The clipboard, on its way to a pane: the one with the keyboard, or for a paste its daemon
  /// held and somebody has since said yes to, the pane that held it - the keyboard may have
  /// moved while they read the question.
  public static func paste(text: String, confirmedFor pane: PaneKey? = nil) {
    var paste = Zeno_Paste()
    paste.text = text
    if let pane {
      paste.confirmed = true
      paste.daemonID = pane.daemon
      paste.paneID = pane.pane
    }
    var request = Zeno_Request()
    request.paste = paste
    send(request)
  }

  static func imagePasteTarget(key: Zeno_KeyEvent) -> PaneKey? {
    var request = Zeno_Request()
    request.readImagePasteTarget.key = key
    guard case .imagePasteTarget(let target) = send(request), !target.paneID.isEmpty else {
      return nil
    }
    return PaneKey(daemon: target.daemonID, pane: target.paneID)
  }

  /// Whether the keypad's Enter is Return at `place`. So it is when the core cannot say.
  static func keypadEnterIsReturn(
    _ key: Zeno_KeyEvent, at place: Zeno_ReadKeypadEnter.OneOf_Place
  ) -> Bool {
    var request = Zeno_Request()
    request.readKeypadEnter.key = key
    request.readKeypadEnter.place = place
    guard case .keypadEnterRead(let read) = send(request) else { return true }
    return read.isReturn
  }

  static func prepareImagePaste(target: PaneKey?) throws -> UInt64 {
    var request = Zeno_Request()
    var prepare = Zeno_PrepareImagePaste()
    if let target {
      prepare.daemonID = target.daemon
      prepare.paneID = target.pane
    }
    request.prepareImagePaste = prepare
    switch send(request) {
    case .imagePastePrepared(let prepared): return prepared.uploadID
    case .failure(let failure): throw ImagePasteFailure(failure.reason)
    default: throw ImagePasteFailure("the image paste could not be started")
    }
  }

  /// Asks the core to forward a link somebody cmd-clicked in a pane on an SSH machine, and says
  /// whether it is doing so: true means PaneLinkOpened says where to open it, false that the
  /// link is the shell's to open as it is.
  static func openPaneLink(_ url: String, in pane: PaneKey) -> Result<Bool, PaneActionFailure> {
    var request = Zeno_Request()
    request.openPaneLink.daemonID = pane.daemon
    request.openPaneLink.paneID = pane.pane
    request.openPaneLink.url = url
    switch send(request) {
    case .paneLinkOpening(let opening): return .success(opening.forwarding)
    case .failure(let failure): return .failure(PaneActionFailure(failure.reason))
    default: return .success(false)
    }
  }

  /// Files dropped on a pane, by their paths on this Mac. The core types their escaped paths
  /// into it, copying them to the pane's machine first when that is an SSH machine, or hands the
  /// files to the pane's type when it takes them.
  static func dropFiles(_ paths: [String], on pane: PaneKey, at cell: SurfaceView.Cell?)
    -> PaneActionFailure?
  {
    dropFiles(on: pane, at: cell) { $0.paths = paths }
  }

  /// Files dragged out of a pane onto this one, from any machine a window shows.
  static func dropFiles(_ files: [PaneFile], on pane: PaneKey, at cell: SurfaceView.Cell?)
    -> PaneActionFailure?
  {
    dropFiles(on: pane, at: cell) { $0.files = files.map(\.message) }
  }

  private static func dropFiles(
    on pane: PaneKey, at cell: SurfaceView.Cell?, naming: (inout Zeno_DropFiles) -> Void
  ) -> PaneActionFailure? {
    var request = Zeno_Request()
    request.dropFiles.daemonID = pane.daemon
    request.dropFiles.paneID = pane.pane
    if let cell {
      request.dropFiles.row = UInt32(cell.row)
      request.dropFiles.col = UInt32(cell.column)
    }
    naming(&request.dropFiles)
    if case .failure(let failure) = send(request) { return PaneActionFailure(failure.reason) }
    return nil
  }

  /// Asks which files `file://` links in a pane name. `FileLinks` is told.
  static func resolvePaneFiles(_ urls: [String], in pane: PaneKey, id: UInt64)
    -> PaneActionFailure?
  {
    var request = Zeno_Request()
    request.resolvePaneFiles.requestID = id
    request.resolvePaneFiles.daemonID = pane.daemon
    request.resolvePaneFiles.urls = urls
    if case .failure(let failure) = send(request) { return PaneActionFailure(failure.reason) }
    return nil
  }

  /// Asks which file a row of a pane stands for, counted from 0. `FileLinks` is told.
  static func resolveRowFile(_ row: Int, in pane: PaneKey, id: UInt64) -> PaneActionFailure? {
    var request = Zeno_Request()
    request.resolvePaneFiles.requestID = id
    request.resolvePaneFiles.daemonID = pane.daemon
    request.resolvePaneFiles.paneID = pane.pane
    request.resolvePaneFiles.row = UInt32(row)
    if case .failure(let failure) = send(request) { return PaneActionFailure(failure.reason) }
    return nil
  }

  /// Looks for a text in the list a pane shows, on screen or not. `ListFinds` is told.
  static func findInList(_ find: ListFind, in pane: PaneKey, id: UInt64) -> PaneActionFailure? {
    var request = Zeno_Request()
    request.findInList.requestID = id
    request.findInList.daemonID = pane.daemon
    request.findInList.paneID = pane.pane
    request.findInList.text = find.text
    if let step = find.step {
      request.findInList.forward = step.forward
      if let from = step.from { request.findInList.from = UInt64(from) }
    }
    if case .failure(let failure) = send(request) { return PaneActionFailure(failure.reason) }
    return nil
  }

  /// Copies a pane's file into a directory on this Mac. `FileFetches` is told.
  static func fetchPaneFile(_ file: PaneFile, id: UInt64, into directory: URL)
    -> PaneActionFailure?
  {
    var request = Zeno_Request()
    request.fetchPaneFile.fetchID = id
    request.fetchPaneFile.file = file.message
    request.fetchPaneFile.directory = directory.path
    if case .failure(let failure) = send(request) { return PaneActionFailure(failure.reason) }
    return nil
  }

  static func cancelCopy(id: String) {
    var request = Zeno_Request()
    request.cancelCopy.id = id
    send(request)
  }

  static func completeImagePaste(id: UInt64, png: Data = Data(), error: String = "") {
    var request = Zeno_Request()
    request.pasteImage.uploadID = id
    request.pasteImage.png = png
    request.pasteImage.error = error
    send(request)
  }

  /// A wheel or trackpad turn over a pane, as the pane's surface was given it.
  ///
  /// The surface scrolls its own history; this is for the pane's daemon, which decides from the
  /// program's modes whether the program gets arrow keys, a mouse report or nothing. Carried
  /// whole rather than turned into lines here, because the daemon scales it by
  /// `scroll_multiplier` and a shell that did the arithmetic would be a second place that lives.
  public struct Wheel: Equatable, Sendable {
    /// Positive is right and up, the same numbers the surface was handed.
    public let dx: Double
    public let dy: Double
    /// A trackpad's pixel deltas rather than a wheel's notches.
    public let precise: Bool
    /// The platform's momentum phase, in libghostty's numbering.
    public let momentum: UInt32
    public let modifiers: [String]
    /// Where the pointer is, in the pixels the pane's terminal reports its size in: backing
    /// pixels from the surface's top left.
    public let x: Double
    public let y: Double
  }

  /// Tells a pane's daemon about a wheel over it. The pane under the pointer rather than the
  /// focused one, so both ids: two daemons hand out the same pane ids.
  public static func wheel(daemonID: String, paneID: String, _ wheel: Wheel) {
    var sent = Zeno_Wheel()
    sent.daemonID = daemonID
    sent.paneID = paneID
    sent.dx = wheel.dx
    sent.dy = wheel.dy
    sent.precise = wheel.precise
    sent.momentum = wheel.momentum
    sent.modifiers = wheel.modifiers
    sent.x = wheel.x
    sent.y = wheel.y
    var request = Zeno_Request()
    request.wheel = sent
    send(request)
  }

  /// A button pressed or released over a pane, or the pointer moving over it.
  ///
  /// Sent for every one, whether or not the program asked for the mouse: the daemon holds the
  /// program's mouse modes and applies them, shift included, and the shell cannot see either.
  public struct Mouse: Equatable, Sendable {
    public enum Action: String, Sendable {
      case press, release, motion
    }

    /// The button pressed or released, or for motion the one held. Only the three a terminal
    /// reports have names.
    public enum Button: String, Sendable {
      case none, left, right, middle
    }

    public let action: Action
    public let button: Button
    public let modifiers: [String]
    /// Where the pointer is, in the same pixels as a wheel's.
    public let x: Double
    public let y: Double
  }

  /// Tells a pane's daemon about the mouse over it, on the same terms as a wheel.
  public static func mouse(daemonID: String, paneID: String, _ mouse: Mouse) {
    var sent = Zeno_Mouse()
    sent.daemonID = daemonID
    sent.paneID = paneID
    sent.action = mouse.action.rawValue
    sent.button = mouse.button.rawValue
    sent.modifiers = mouse.modifiers
    sent.x = mouse.x
    sent.y = mouse.y
    var request = Zeno_Request()
    request.mouse = sent
    send(request)
  }

  /// What the pointer did over a pane: everything the pane's daemon is told about it, as one
  /// value so a gesture travels from a view to the core along one path.
  public enum Pointer: Equatable, Sendable {
    case wheel(Wheel)
    case mouse(Mouse)
  }

  public static func pointer(daemonID: String, paneID: String, _ pointer: Pointer) {
    switch pointer {
    case .wheel(let turned): wheel(daemonID: daemonID, paneID: paneID, turned)
    case .mouse(let moved): mouse(daemonID: daemonID, paneID: paneID, moved)
    }
  }

  // What the user can do to a pane. None of these changes a window: they ask the daemon, and
  // the window changes when the view that comes back says it did. An empty pane id means the
  // one this window's keyboard feeds, which is what a keybinding means.

  /// Splits the focused pane, putting the new one on the named side of it.
  ///
  /// All four sides, whatever the daemon behind it offers: which of them cost one request and
  /// which cost two is the core's problem and never this one's.
  ///
  /// A ratio of zero means the daemon's own default, which is what a keybinding wants; a
  /// drag-to-split would say.
  /// `newPaneDaemonID` puts the new pane on another machine, in the split pane's tab; empty
  /// keeps it on the split pane's own.
  @MainActor
  public static func split(
    side: String, ratio: Float = 0, daemonID: String = "", paneID: String = "",
    newPaneDaemonID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var split = Zeno_SplitPane()
    split.daemonID = daemonID
    split.paneID = paneID
    split.newPaneDaemonID = newPaneDaemonID
    split.side = side
    split.ratio = ratio
    // Said outright, because the field defaults to false and false is what a script means. This
    // is a chord or a menu item: somebody made a pane and is looking at it, so the keyboard goes
    // there. Left unset, every split in the window would leave the cursor behind.
    split.takeFocus = true
    var request = Zeno_Request()
    request.splitPane = split
    act("Split", request, movesKeyboard: true, guardsKeyboard: true) { then(refusal($0)) }
  }

  enum FloatingAction: Sendable {
    case float, tile, minimize, restore, front, back
    case bounds(CGRect)
  }

  @MainActor
  static func newFloating(
    pane: PaneKey? = nil, then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var split = Zeno_SplitPane()
    split.paneID = pane?.pane ?? ""
    split.daemonID = pane?.daemon ?? ""
    split.side = "right"
    split.floating = .init()
    split.takeFocus = true
    var request = Zeno_Request()
    request.splitPane = split
    act("New Floating Pane", request, movesKeyboard: true, guardsKeyboard: true) {
      then(refusal($0))
    }
  }

  @MainActor
  static func changeFloating(
    _ action: FloatingAction, pane: PaneKey, tab: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var set = Zeno_SetFloatingPane()
    set.paneID = pane.pane
    set.daemonID = pane.daemon
    set.tabID = tab
    switch action {
    case .float: set.float = .init()
    case .tile: set.tile = .init()
    case .minimize: set.minimized = true
    case .restore: set.minimized = false
    case .front: set.stackPosition = .front
    case .back: set.stackPosition = .back
    case .bounds(let rect):
      var bounds = Zeno_FloatingBounds()
      bounds.xFraction = Float(rect.minX)
      bounds.yFraction = Float(rect.minY)
      bounds.widthFraction = min(Float(rect.width), 1 - bounds.xFraction)
      bounds.heightFraction = min(Float(rect.height), 1 - bounds.yFraction)
      set.bounds = bounds
    }
    var request = Zeno_Request()
    request.setFloatingPane = set
    let keyboard = KeyboardClaim()
    act("The floating pane change", request, movesKeyboard: true) { outcome in
      // A float brought back from its pill is the pane somebody asked to work in.
      if case .restore = action, case .answered(.ok, keyboardUnmoved: true) = outcome {
        keyboard.take(pane)
      }
      then(refusal(outcome))
    }
  }

  /// Floats a pane over its window, above whichever tab the window shows. Asked as the action
  /// rather than the request, so that where an unplaced float goes stays the core's to say.
  @MainActor
  static func floatInWindow(
    _ pane: PaneKey, then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var asked = Zeno_RunAction()
    asked.action = "core.float_pane_in_window"
    asked.daemonID = pane.daemon
    asked.pane = pane.pane
    var request = Zeno_Request()
    request.runAction = asked
    act("Float Pane in Window", request, movesKeyboard: true) { then(refusal($0)) }
  }

  /// Makes a tab beside a pane, with one pane in it, and shows it.
  ///
  /// An empty cwd means that pane's own directory, which is what somebody pressing the key
  /// mid-task means. The core resolves it, so the CLI and an agent get the same default.
  @MainActor
  public static func createTab(
    daemonID: String = "", paneID: String = "", cwd: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var create = Zeno_CreateTab()
    create.daemonID = daemonID
    create.paneID = paneID
    create.cwd = cwd
    // Said outright for the same reason a split says it, and with the same consequence if it
    // were left alone: the field defaults to false because false is what a script means, and
    // cmd+T is somebody making a tab to work in.
    create.takeFocus = true
    var request = Zeno_Request()
    request.createTab = create
    act("New Tab", request, movesKeyboard: true, guardsKeyboard: true) { then(refusal($0)) }
  }

  /// Calls a pane what somebody wants to call it, and answers why not if it was refused - a name
  /// another pane on that machine already holds, most often.
  ///
  /// An empty name takes the name away, leaving the pane going by the word its daemon drew -
  /// one spelling for "no name" rather than two that draw the same.
  @MainActor
  public static func renamePane(
    name: String, daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var rename = Zeno_RenamePane()
    rename.daemonID = daemonID
    rename.paneID = paneID
    rename.name = name
    var request = Zeno_Request()
    request.renamePane = rename
    act(
      "Rename Pane", request,
      pin: paneID.isEmpty
        ? {
          $0.renamePane.daemonID = $1.pane.daemon
          $0.renamePane.paneID = $1.pane.pane
        } : nil
    ) { then(refusal($0)) }
  }

  @MainActor
  static func setPaneColor(
    _ color: String, pane: PaneKey, window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var set = Zeno_SetPaneColor()
    set.daemonID = pane.daemon
    set.paneID = pane.pane
    set.color = color
    var request = Zeno_Request()
    request.setPaneColor = set
    request.window = window
    act("The pane's color", request) { then(refusal($0)) }
  }

  /// Compacts the context of the agent in a pane, at its next idle, empty prompt. No focus: the
  /// CLI's `pane compact` is where one is given.
  @MainActor
  public static func compactPane(
    daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var compact = Zeno_CompactPane()
    compact.daemonID = daemonID
    compact.paneID = paneID
    var request = Zeno_Request()
    request.compactPane = compact
    act(
      "Compact Agent", request,
      pin: paneID.isEmpty
        ? {
          $0.compactPane.daemonID = $1.pane.daemon
          $0.compactPane.paneID = $1.pane.pane
        } : nil
    ) { then(refusal($0)) }
  }

  /// Clears the context of the agent in a pane, at its next idle, empty prompt. No prompt to
  /// follow: the CLI's `pane clear --then` is where one is given.
  @MainActor
  public static func clearAgent(
    daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var clear = Zeno_ClearAgent()
    clear.daemonID = daemonID
    clear.paneID = paneID
    var request = Zeno_Request()
    request.clearAgent_p = clear
    act(
      "Clear Context", request,
      pin: paneID.isEmpty
        ? {
          $0.clearAgent_p.daemonID = $1.pane.daemon
          $0.clearAgent_p.paneID = $1.pane.pane
        } : nil
    ) { then(refusal($0)) }
  }

  /// Starts what a pane's type runs again, by the name of one of `ContextMenuModel.typeActions`.
  @MainActor
  static func runTypeAction(
    _ action: String, pane: PaneKey? = nil,
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    runCoreAction(
      action, title: MenuActions.byName[action]?.title ?? action, pane: pane,
      movesKeyboard: false, then: then)
  }

  @MainActor
  static func markUnread(
    pane: PaneKey? = nil, then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    runCoreAction(
      "mark_unread", title: "Mark as Unread", pane: pane, movesKeyboard: false, then: then)
  }

  /// What came of asking the daemon to restart an agent.
  public enum RestartOutcome: Equatable, Sendable {
    case restarted
    /// Stopped before ending the agent because its prompt held unsent text.
    case promptHasDraft
    case refused(String)
  }

  /// Restarts the agent in a pane, in its session, and calls `then` on the main thread with the
  /// core's refusal, or nil once the daemon has typed the resume.
  ///
  /// Its answer waits on a program ending and a shell drawing its prompt, which takes seconds. So
  /// it starts after the window's earlier actions and the actions after it do not wait for it.
  @MainActor
  public static func restartAgent(
    daemonID: String, paneID: String, window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    restartAgent(daemonID: daemonID, paneID: paneID, window: window, refuseWithDraft: false) {
      switch $0 {
      case .restarted: then(nil)
      case .promptHasDraft: then("The prompt holds text that has not been sent.")
      case .refused(let why): then(why)
      }
    }
  }

  @MainActor
  public static func restartAgent(
    daemonID: String, paneID: String, window: String, refuseWithDraft: Bool,
    then: @escaping @MainActor @Sendable (RestartOutcome) -> Void
  ) {
    var restart = Zeno_RestartAgent()
    restart.daemonID = daemonID
    restart.paneID = paneID
    restart.refuseWithDraft = refuseWithDraft
    var request = Zeno_Request()
    request.restartAgent = restart
    request.window = window
    act("Restart Agent", request, detached: true) { outcome in
      if case .answered(.restarted(let restarted), _) = outcome, restarted.promptHasDraft {
        then(.promptHasDraft)
      } else if let why = refusal(outcome) {
        then(.refused(why))
      } else {
        then(.restarted)
      }
    }
  }

  /// Brings back a pane closed on a machine this window shows: `pane` by its callsign or id, or
  /// the one closed most recently when empty. The keyboard goes to it unless the person has put
  /// it somewhere else since asking. The pane starts only once what ran in it has ended, which
  /// can take a few seconds, so later actions that name their pane do not wait for it; `then` gets
  /// the core's refusal, if it refused.
  @MainActor
  public static func reopenPane(
    pane: String, window: String, then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var reopen = Zeno_ReopenPane()
    reopen.pane = pane
    var request = Zeno_Request()
    request.reopenPane = reopen
    request.window = window
    let keyboard = KeyboardClaim(window: window)
    act("Reopen Pane", request, movesKeyboard: true, detached: true) { outcome in
      if case .answered(.reopened(let reopened), keyboardUnmoved: true) = outcome {
        keyboard.take(PaneKey(daemon: reopened.daemonID, pane: reopened.paneID))
      }
      then(refusal(outcome))
    }
  }

  /// Every closed pane a reopen can still bring back on a machine the front window shows, newest
  /// first.
  public static func closedPanes() -> [ClosedPane] {
    var request = Zeno_Request()
    request.readClosedPanes = Zeno_ReadClosedPanes()
    guard case .closedPanes(let answer) = send(request) else { return [] }
    return answer.panes.map {
      ClosedPane(
        id: $0.paneID, callsign: $0.callsign, label: $0.label, agent: $0.agent, cwd: $0.cwd,
        home: $0.home, closedWithParent: $0.closedWithParent, parentCallsign: $0.parentCallsign,
        conversationGroup: $0.conversationGroup)
    }
  }

  /// What the omni bar finds for `query`, best first: panes in every window, then the
  /// `actions` it was handed, each a name and a menu title.
  public static func searchOmniBar(
    query: String, actions: [(name: String, title: String)], hasSelection: Bool = false
  ) -> [OmniBarItem] {
    var search = Zeno_SearchOmniBar()
    search.query = query
    search.hasSelection_p = hasSelection
    search.actions = actions.map {
      var action = Zeno_OmniBarAction()
      action.name = $0.name
      action.title = $0.title
      return action
    }
    var request = Zeno_Request()
    request.searchOmniBar = search
    guard case .omniBarResults(let answer) = send(request) else { return [] }
    return answer.items.compactMap { item in
      switch item.item {
      case .pane(let pane):
        return .pane(
          OmniBarPane(
            daemonID: pane.daemonID, paneID: pane.paneID, callsign: pane.callsign,
            title: pane.title, place: pane.place, state: pane.state, subtitle: pane.subtitle,
            agent: pane.agent, directory: pane.directory, home: pane.home))
      case .action(let name):
        return .action(name)
      case .pluginAction(let action):
        return .pluginAction(
          OmniBarPluginAction(
            id: action.id, title: action.title, daemonID: action.daemonID,
            sourceTitle: action.sourceTitle))
      case nil:
        return nil
      }
    }
  }

  /// Whether a plugin action with `id` (such as `"tour.start"`) is currently registered for this
  /// window.
  public static func hasPluginAction(_ id: String) -> Bool {
    searchOmniBar(query: ">", actions: []).contains { item in
      if case .pluginAction(let action) = item { return action.id == id }
      return false
    }
  }

  public enum OmniBarItem: Equatable, Sendable {
    case pane(OmniBarPane)
    /// An action, by the config file's name for it.
    case action(String)
    case pluginAction(OmniBarPluginAction)

    func identifies(_ other: OmniBarItem) -> Bool {
      switch (self, other) {
      case (.pane(let lhs), .pane(let rhs)):
        lhs.daemonID == rhs.daemonID && lhs.paneID == rhs.paneID
      case (.action(let lhs), .action(let rhs)):
        lhs == rhs
      case (.pluginAction(let lhs), .pluginAction(let rhs)):
        lhs.daemonID == rhs.daemonID && lhs.id == rhs.id
      default:
        false
      }
    }
  }

  public struct OmniBarPluginAction: Equatable, Sendable {
    var id: String
    var title: String
    var daemonID: String
    var sourceTitle: String
  }

  public struct ContextMenuAction: Equatable, Sendable {
    let title: String
    let id: String
    let daemonID: String
    let pane: String?
    let tab: String?
  }

  static func contextMenuActions(
    _ menu: Zeno_ContextMenuKind, pane: PaneKey? = nil, tab: String = "",
    hasSelection: Bool = false
  ) -> [ContextMenuAction] {
    var read = Zeno_ReadContextMenuActions()
    read.menu = menu
    read.daemonID = pane?.daemon ?? ""
    read.paneID = pane?.pane ?? ""
    read.tabID = tab
    read.hasSelection_p = hasSelection
    var request = Zeno_Request()
    request.readContextMenuActions = read
    guard case .contextMenuActions(let answer) = send(request) else { return [] }
    return answer.items.compactMap { item in
      guard item.hasRun else { return nil }
      let run = item.run
      return ContextMenuAction(
        title: item.title, id: run.action, daemonID: run.daemonID,
        pane: run.pane.isEmpty ? nil : run.pane, tab: run.tab.isEmpty ? nil : run.tab)
    }
  }

  /// What a plugin's action asks the person, with `ui.pick`, `ui.input` or `ui.confirm`.
  struct PluginPrompt: Equatable, Sendable {
    enum Asks: Equatable, Sendable {
      case pick(Zeno_PluginPick)
      case input(placeholder: String)
      case confirm(Zeno_PluginConfirm)
    }

    var daemonID: String
    var id: UInt64
    var plugin: String
    var title: String
    var asks: Asks
  }

  enum PluginAnswer: Equatable, Sendable {
    case given(String)
    /// The ids ticked in a pick that takes several.
    case picked([String])
    /// Yes to a confirm, with what was typed in its field.
    case confirmed(typed: String)
    case dismissed
    case windowClosed
  }

  /// How a run of a plugin's action stands.
  enum PluginActionStep: Equatable, Sendable {
    /// What the action printed, and what its handler returned as data, as JSON text.
    case done(text: String, json: String?)
    case asks(PluginPrompt)
    case failed(String)
    /// The plugin never got the answer to its question.
    case undelivered(String)

    init(_ answer: Zeno_Response.OneOf_Payload?) {
      switch answer {
      case .ok(let ok): self = .done(text: ok.note, json: ok.hasResultJson ? ok.resultJson : nil)
      case .pluginPrompt(let prompt):
        self =
          PluginPrompt(prompt).map(Self.asks)
          ?? .failed("The action asked a question this version of Zeno cannot show.")
      case .pluginAnswerUndelivered(let undelivered): self = .undelivered(undelivered.reason)
      case .failure(let failure): self = .failed(failure.reason)
      case .unanswered(let unanswered): self = .failed(unanswered.reason)
      default: self = .failed("Zeno did not receive an action result.")
      }
    }
  }

  @MainActor
  static func runPluginAction(
    _ id: String, daemonID: String, pane: String?, tab: String? = nil, selection: String = "",
    argsJSON: String = "",
    then: @escaping @MainActor @Sendable (PluginActionStep) -> Void
  ) {
    var asked = Zeno_RunAction()
    asked.action = id
    asked.daemonID = daemonID
    asked.pane = pane ?? ""
    asked.tab = tab ?? ""
    asked.selection = selection
    asked.argsJson = argsJSON
    var request = Zeno_Request()
    request.runAction = asked
    sendLater(request) { then(PluginActionStep($0)) }
  }

  /// Answers what a plugin's action asked, which runs the action on from there.
  @MainActor
  static func answerPluginPrompt(
    _ prompt: PluginPrompt, _ answer: PluginAnswer,
    then: @escaping @MainActor @Sendable (PluginActionStep) -> Void
  ) {
    var answered = Zeno_AnswerPluginPrompt()
    answered.daemonID = prompt.daemonID
    answered.id = prompt.id
    switch answer {
    case .given(let text): answered.answer = text
    case .picked(let ids): answered.picked.ids = ids
    case .confirmed(let typed):
      answered.confirmed = true
      answered.answer = typed
    case .dismissed: break
    case .windowClosed: answered.windowClosed = true
    }
    var request = Zeno_Request()
    request.answerPluginPrompt = answered
    sendLater(request) { then(PluginActionStep($0)) }
  }

  /// The options of a pick that match `query`, as positions in its own, in the order to list them;
  /// and which of those listed to highlight.
  static func searchPluginPrompt(
    query: String, pick: Zeno_PluginPick
  ) -> (listed: [Int], highlighted: Int?) {
    var search = Zeno_SearchPluginPrompt()
    search.query = query
    search.pick = pick
    var request = Zeno_Request()
    request.searchPluginPrompt = search
    guard case .pluginPromptMatches(let matches) = send(request) else {
      return (Array(pick.options.indices), 0)
    }
    return (
      matches.options.map(Int.init), matches.hasHighlighted ? Int(matches.highlighted) : nil
    )
  }

  public struct OmniBarPane: Equatable, Sendable {
    public var daemonID: String
    public var paneID: String
    public var callsign: String
    /// The name somebody gave it, or its directory and harness.
    public var title: String
    /// Where it is: `Tab 2`, `window-2 · Tab 1`, `hidden`.
    public var place: String
    public var state: String
    public var subtitle: String
    public var agent: String
    public var directory: String
    /// The home directory on its machine; empty when its daemon has not said.
    public var home: String
  }

  /// A closed pane its machine remembers for a reopen.
  public struct ClosedPane: Equatable, Sendable {
    public let id: String
    public let callsign: String
    /// The name somebody gave it; empty for none.
    public let label: String
    /// The agent it ran; empty for none.
    public let agent: String
    public let cwd: String
    /// The home directory on its machine; empty when its daemon has not said.
    public let home: String
    /// Its daemon closed it because its parent had closed, so Reopen Closed Pane passes over it
    /// while a pane somebody closed is remembered.
    public var closedWithParent = false
    /// The callsign of the pane that made it; empty when its daemon does not remember that pane.
    public var parentCallsign = ""
    /// When the closed pane was a conversation, the group it showed; empty otherwise.
    public var conversationGroup = ""

    /// How a menu says it: by its name and callsign, then what it ran and where, and the parent
    /// it closed with.
    public var title: String {
      let called = label.isEmpty ? callsign : "\(label) (\(callsign))"
      let title: String
      if !conversationGroup.isEmpty {
        title = "\(called) - Conversation, \(conversationGroup)"
      } else {
        let ran = agent.isEmpty ? "shell" : agent
        title = "\(called) - \(ran) in \(SidebarModel.abbreviated(cwd, home: home))"
      }
      guard closedWithParent else { return title }
      return "\(title), closed with \(parentCallsign.isEmpty ? "its parent" : parentCallsign)"
    }
  }

  /// Takes a pane out of every window into the hidden list, its agent still running. Naming no
  /// pane means the keyboard's.
  @MainActor
  public static func hidePane(
    daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var hide = Zeno_HidePane()
    hide.daemonID = daemonID
    hide.paneID = paneID
    var request = Zeno_Request()
    request.hidePane = hide
    act(
      "Hide Pane", request,
      pin: paneID.isEmpty
        ? {
          $0.hidePane.daemonID = $1.pane.daemon
          $0.hidePane.paneID = $1.pane.pane
        } : nil,
      movesKeyboard: true
    ) { then(refusal($0)) }
  }

  /// Brings a hidden pane back into this window with the hidden tab holding it. The keyboard goes
  /// to it unless the person has put it somewhere else since asking.
  @MainActor
  public static func showPane(
    daemonID: String, paneID: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var show = Zeno_ShowPane()
    show.daemonID = daemonID
    show.paneID = paneID
    var request = Zeno_Request()
    request.showPane = show
    let keyboard = KeyboardClaim()
    act("Show Pane", request, movesKeyboard: true) { outcome in
      if case .answered(.ok, keyboardUnmoved: true) = outcome {
        keyboard.take(PaneKey(daemon: daemonID, pane: paneID))
      }
      then(refusal(outcome))
    }
  }

  /// Brings a pane's hidden helpers into this window together, in the tab they share. The
  /// keyboard goes to the first of them brought back unless the person has put it somewhere else
  /// since asking, which the core checks as it moves the keyboard.
  @MainActor
  static func showHelpers(
    daemonID: String, paneID: String,
    notice: Zeno_DismissBanner? = nil,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var show = Zeno_ShowHelpers()
    show.daemonID = daemonID
    show.paneID = paneID
    show.takeFocus = true
    if let notice { show.notice = notice }
    var request = Zeno_Request()
    request.showHelpers = show
    act("Show Helpers", request, movesKeyboard: true, guardsKeyboard: true) {
      then(refusal($0))
    }
  }

  /// Sends a pane's helpers back out of every window, their agents still running.
  @MainActor
  public static func hideHelpers(
    daemonID: String, paneID: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var hide = Zeno_HideHelpers()
    hide.daemonID = daemonID
    hide.paneID = paneID
    var request = Zeno_Request()
    request.hideHelpers = hide
    act("Hide Helpers", request, movesKeyboard: true) { then(refusal($0)) }
  }

  /// Makes a pane quiet if it is not and lets it notify if it is, as a menu item means. Naming
  /// no pane means the keyboard's.
  @MainActor
  public static func quietPane(
    daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var quiet = Zeno_QuietPane()
    quiet.daemonID = daemonID
    quiet.paneID = paneID
    var request = Zeno_Request()
    request.quietPane = quiet
    act(
      "Quiet Pane", request,
      pin: paneID.isEmpty
        ? {
          $0.quietPane.daemonID = $1.pane.daemon
          $0.quietPane.paneID = $1.pane.pane
        } : nil
    ) { then(refusal($0)) }
  }

  /// Takes a pane on a machine that is not answering out of its tab, without closing it: what a
  /// placeholder's Remove from Tab sends. Nil when the core did it, or why it did not.
  @MainActor
  public static func removeFromTab(
    daemonID: String, paneID: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var remove = Zeno_RemoveFromTab()
    remove.daemonID = daemonID
    remove.paneID = paneID
    var request = Zeno_Request()
    request.removeFromTab = remove
    act("Remove from Tab", request, movesKeyboard: true) { then(refusal($0)) }
  }

  /// Calls a tab what somebody wants to call it, and answers why not if it was refused - by an
  /// older daemon, or a machine that has gone.
  ///
  /// An empty tab id means the tab the keyboard's pane is in, which is what a menu item means -
  /// there is no other way for one to point at a tab. No machine goes with it: a Zeno tab may
  /// hold panes on two, and the core renames every half of one.
  @MainActor
  public static func renameTab(
    name: String, tabID: String = "",
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var rename = Zeno_RenameTab()
    rename.tabID = tabID
    rename.name = name
    var request = Zeno_Request()
    request.renameTab = rename
    act(
      "Rename Tab", request,
      pin: tabID.isEmpty ? { $0.renameTab.tabID = $1.tab } : nil, pinsTab: true
    ) { then(refusal($0)) }
  }

  @MainActor
  static func setTabColor(
    _ color: String, tabID: String, window: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var set = Zeno_SetTabColor()
    set.tabID = tabID
    set.color = color
    var request = Zeno_Request()
    request.setTabColor = set
    request.window = window
    act("The tab's color", request) { then(refusal($0)) }
  }

  /// Grows the focused pane against its neighbour, by the daemon's own step.
  ///
  /// A direction rather than a divider: which one moves is a question about a tree the person
  /// pressing the key is not looking at, and only the daemon holds the rectangles to answer it.
  /// `cell` is how big one cell is on the surface the chord happened on and `region` how big
  /// the whole region is, both in points and both needed to read a `resize_step`: the daemon
  /// moves a divider by a share of what it divides, so a distance has nothing to be a share of
  /// until something measures the region. Omitting either means "could not measure", which the
  /// core answers with the daemon's own step rather than a guess.
  @MainActor
  public static func resize(
    direction: String, amount: Float = 0, cell: (width: Float, height: Float)? = nil,
    region: (width: Float, height: Float)? = nil,
    daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (Bool) -> Void = { _ in }
  ) {
    var resize = Zeno_ResizePane()
    resize.daemonID = daemonID
    resize.paneID = paneID
    resize.direction = direction
    resize.amount = amount
    resize.cellWidth = cell?.width ?? 0
    resize.cellHeight = cell?.height ?? 0
    resize.regionWidth = region?.width ?? 0
    resize.regionHeight = region?.height ?? 0
    var request = Zeno_Request()
    request.resizePane = resize
    act(
      "Resize Pane", request,
      pin: paneID.isEmpty
        ? {
          $0.resizePane.daemonID = $1.pane.daemon
          $0.resizePane.paneID = $1.pane.pane
        } : nil
    ) { then(refusal($0) == nil) }
  }

  /// One of Ghostty's binding actions the pane's daemon carries out, on the pane with the
  /// keyboard.
  public enum PaneAction: Sendable {
    case clearScreen
    case resetTerminal
  }

  /// Asks the keyboard pane's daemon to carry out `action`, handing it the key whose binding
  /// asked for it: on the alternate screen clear_screen leaves that key to the program.
  @discardableResult
  public static func perform(_ action: PaneAction, key: NSEvent?) -> Bool {
    var perform = Zeno_PerformOnPane()
    switch action {
    case .clearScreen: perform.clear = Zeno_PerformOnPane.ClearScreen()
    case .resetTerminal: perform.resetTerminal = Zeno_PerformOnPane.ResetTerminal()
    }
    if let key, key.type == .keyDown {
      perform.key = key.zenoKeyEvent(
        action: key.isARepeat ? "repeated" : "press", isComposing: false)
    }
    var request = Zeno_Request()
    request.performOnPane = perform
    return refusal(send(request)) == nil
  }

  /// Makes the focused pane fill its tab, or puts it back.
  @MainActor
  public static func zoom(
    daemonID: String = "", paneID: String = "",
    then: @escaping @MainActor @Sendable (Bool) -> Void = { _ in }
  ) {
    var zoom = Zeno_ZoomPane()
    zoom.daemonID = daemonID
    zoom.paneID = paneID
    var request = Zeno_Request()
    request.zoomPane = zoom
    act(
      "Zoom", request,
      pin: paneID.isEmpty
        ? {
          $0.zoomPane.daemonID = $1.pane.daemon
          $0.zoomPane.paneID = $1.pane.pane
        } : nil,
      movesKeyboard: true
    ) { then(refusal($0) == nil) }
  }

  @MainActor
  static func selectZoom(_ mode: Zeno_ZoomSelection.Mode, pane: PaneKey? = nil) {
    var request = Zeno_Request()
    request.zoomSelection = .with {
      $0.mode = mode
      $0.daemonID = pane?.daemon ?? ""
      $0.paneID = pane?.pane ?? ""
    }
    send(request)
  }

  @MainActor
  static func toggleZoomMember(_ pane: PaneKey) {
    var request = Zeno_Request()
    request.zoomPane = .with {
      $0.mode = .toggleMember
      $0.daemonID = pane.daemon
      $0.paneID = pane.pane
    }
    act("Toggle Zoom Membership", request) { answer in
      if refusal(answer) != nil { Beep.play() }
    }
  }

  @MainActor
  static func copyMode(
    pane: PaneKey? = nil, then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    runCoreAction("copy_mode", title: "Copy Mode", pane: pane, movesKeyboard: false, then: then)
  }

  @MainActor
  static func runCoreAction(
    _ action: String, title: String, pane: PaneKey? = nil, movesKeyboard: Bool = true,
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var request = Zeno_Request()
    request.runAction = .with {
      $0.action = "core.\(action)"
      $0.daemonID = pane?.daemon ?? ""
      $0.pane = pane?.pane ?? ""
    }
    act(
      title, request,
      pin: pane == nil
        ? {
          $0.runAction.daemonID = $1.pane.daemon
          $0.runAction.pane = $1.pane.pane
        } : nil,
      movesKeyboard: movesKeyboard
    ) { then(refusal($0)) }
  }

  private static let quickTerminalActions = DispatchQueue(
    label: "zeno.quick-terminal", qos: .userInitiated)

  @MainActor
  static func setQuickTerminal(visible: Bool? = nil, presentation: UInt64? = nil) {
    var request = Zeno_Request()
    request.setQuickTerminal = .with {
      if let visible { $0.visible = visible }
      if let presentation { $0.presentation = presentation }
    }
    sendLater(request, queue: quickTerminalActions) { answer in
      if let why = refusal(answer) {
        warn("quick_terminal.refused", ["reason": why])
        Beep.play()
      }
    }
  }

  static func reportGlobalHotkeyProblems(_ quickTerminal: String, _ globalKeymap: String) {
    var request = Zeno_Request()
    request.reportGlobalHotkeyProblems = .with {
      $0.quickTerminal = quickTerminal
      $0.globalKeymap = globalKeymap
    }
    send(request)
  }

  /// Gives every pane in the keyboard's tab the same area, the request `zeno pane resize
  /// --equalize` sends. Says whether the core did it.
  @MainActor
  public static func equalizePanes(then: @escaping @MainActor @Sendable (Bool) -> Void = { _ in }) {
    var request = Zeno_Request()
    request.equalizePanes = Zeno_EqualizePanes()
    act(
      "Equalize Panes", request,
      pin: {
        $0.equalizePanes.daemonID = $1.pane.daemon
        $0.equalizePanes.paneID = $1.pane.pane
      },
      then: { then(refusal($0) == nil) })
  }

  /// Carries out a problem's remedy: the request it named, sent as it came. Says whether the
  /// core did it.
  @MainActor
  public static func remedy(
    of problem: Problem, then: @escaping @MainActor @Sendable (Bool) -> Void = { _ in }
  ) {
    guard let remedy = problem.remedy else { return then(false) }
    info(
      "problems.remedy",
      ["key": problem.key, "remedy": remedy.title, "request": name(of: remedy.request)])
    // Moves no keyboard, and is answered only once the old connection has ended.
    let reconnects = if case .reconnectSsh = remedy.request.payload { true } else { false }
    act(remedy.title, remedy.request, movesKeyboard: !reconnects, detached: reconnects) {
      then(refusal($0) == nil)
    }
  }

  /// What Zeno should look like, as the config file decided.
  ///
  /// A value of the shell's own rather than the generated message, on the same terms as
  /// `bindings()`: the seam's vocabulary stops at this module's edge. Split in two here
  /// because two different pieces of code paint it - the renderer fills a pane, and Zeno
  /// draws the line between two of them - which is a fact about the shell and the reason the
  /// core answers with one message rather than two.
  public struct Appearance: Sendable {
    /// What a pane looks like, in the renderer seam's vocabulary.
    public let pane: ZenoRenderer.Appearance
    /// What Zeno paints around a pane rather than inside it.
    public let chrome: Chrome
    var linkRules: Zeno_TerminalLinkRules? = nil
  }

  @MainActor private static var activeLinkRules: [Zeno_TerminalLinkRule] = []
  @MainActor private(set) static var linkRulesRevision: UInt64 = 0
  /// The `TerminalLinkRules.revision` the renderer's registered rules came from, which a match
  /// is reported against. Not `linkRulesRevision`, which moves even when registering fails.
  @MainActor private(set) static var activeLinkRulesRevision: UInt64 = 0

  @MainActor
  public static func startRenderer(appearance: Appearance, configPath: String) throws -> Renderer {
    activeLinkRules = []
    linkRulesRevision = 0
    let proposed = proposedLinkRules(appearance.linkRules)
    let renderer = try Renderer(
      appearance: rendererAppearance(appearance.pane, rules: proposed ?? []),
      configPath: configPath)
    if let proposed {
      finishLinkRegistration(proposed, problem: renderer.linkRegistrationProblem)
    }
    return renderer
  }

  @MainActor
  static func applyTerminalAppearance(_ appearance: Appearance, to renderer: Renderer) {
    let proposed = proposedLinkRules(appearance.linkRules)
    let applied = renderer.apply(
      appearance: rendererAppearance(appearance.pane, rules: proposed ?? activeLinkRules),
      keepingLinkRulesOnFailure: proposed != nil,
      linkRuleTargetsChanged: proposed != nil)
    if let proposed, applied || renderer.linkRegistrationProblem != nil {
      finishLinkRegistration(proposed, problem: renderer.linkRegistrationProblem)
    }
  }

  @MainActor
  private static func proposedLinkRules(_ candidate: Zeno_TerminalLinkRules?)
    -> [Zeno_TerminalLinkRule]?
  {
    guard let candidate, candidate.revision > linkRulesRevision else { return nil }
    linkRulesRevision = candidate.revision
    if !candidate.refusal.isEmpty {
      reportLinkRules(candidate.refusal)
      return nil
    }
    if let failed = candidate.failures.first(where: { failure in
      !failure.detail.isEmpty || activeLinkRules.contains { $0.plugin == failure.plugin }
    }) {
      let reason =
        failed.detail.isEmpty
        ? "could not load its replacement" : "could not register \(failed.detail)"
      reportLinkRules("Plugin `\(failed.plugin)` \(reason). The previous link rules stay active.")
      return nil
    }
    return candidate.rules
  }

  private static func rendererAppearance(
    _ appearance: ZenoRenderer.Appearance, rules: [Zeno_TerminalLinkRule]
  ) -> ZenoRenderer.Appearance {
    var appearance = appearance
    appearance.customLinkPatterns = rules.map(\.pattern)
    appearance.customLinkLabels = rules.map(\.label)
    appearance.followsDisplay = !Headless.isOn
    return appearance
  }

  @MainActor
  static func finishLinkRegistration(_ rules: [Zeno_TerminalLinkRule], problem: String?) {
    if problem == nil {
      activeLinkRules = rules
      activeLinkRulesRevision = linkRulesRevision
    }
    reportLinkRules(problem)
  }

  private static func reportLinkRules(_ problem: String?) {
    var request = Zeno_Request()
    request.reportLinkRules.problem = problem ?? ""
    send(request)
  }

  /// The registered rule a match names by its place in the list, or nil for one from a list
  /// since replaced.
  @MainActor
  static func linkRule(_ index: Int) -> Zeno_TerminalLinkRule? {
    activeLinkRules.indices.contains(index) ? activeLinkRules[index] : nil
  }

  /// Puts rules in place as though the renderer had registered them, for the tests that hover.
  @MainActor
  static func useLinkRules(_ rules: [Zeno_TerminalLinkRule], revision: UInt64) {
    activeLinkRules = rules
    activeLinkRulesRevision = revision
  }

  @MainActor
  static func linkPreview(_ match: CustomLinkMatch) -> String? {
    guard activeLinkRules.indices.contains(match.ruleIndex) else { return nil }
    let rule = activeLinkRules[match.ruleIndex]
    let useURL = !rule.hasPreview
    guard !useURL || rule.hasURL else { return nil }
    var expand = Zeno_ExpandLinkPreview()
    expand.template = useURL ? rule.url : rule.preview
    expand.url = useURL
    expand.text = match.textBytes
    expand.captures = linkCaptures(match.captureBytes.prefix(9))
    var request = Zeno_Request()
    request.expandLinkPreview = expand
    guard case .terminalLinkPreview(let preview) = send(request), preview.hasText else {
      return nil
    }
    return preview.text
  }

  private static func linkCaptures(_ captures: some Sequence<Data?>)
    -> [Zeno_ExpandLinkPreview.Capture]
  {
    captures.map { bytes in
      var capture = Zeno_ExpandLinkPreview.Capture()
      if let bytes { capture.value = bytes }
      return capture
    }
  }

  @MainActor
  static func terminalLinkClick(_ matched: CustomLinkMatch, in pane: PaneKey, window: String)
    -> Zeno_Request?
  {
    guard activeLinkRules.indices.contains(matched.ruleIndex) else { return nil }
    let rule = activeLinkRules[matched.ruleIndex]
    var click = Zeno_TerminalLinkClick()
    click.daemonID = pane.daemon
    click.paneID = pane.pane
    click.matched.text = matched.textBytes
    if rule.hasURL {
      click.urlTemplate = rule.url
      click.matched.captures = linkCaptures(matched.captureBytes.prefix(9))
    } else if rule.hasAction {
      click.action = rule.action
      click.matched.captures = linkCaptures(matched.captureBytes)
    } else {
      return nil
    }
    var request = Zeno_Request()
    request.window = window
    request.terminalLinkClick = click
    return request
  }

  // MARK: Overlays

  /// Asks the core where each card goes, given where everything is. Nil when it would not say,
  /// which leaves what is drawn as it was.
  @MainActor
  static func layoutOverlays(_ layout: Zeno_LayoutOverlays) -> Zeno_OverlayLayout? {
    var request = Zeno_Request()
    request.layoutOverlays = layout
    guard case .overlayLayout(let answer) = send(request) else { return nil }
    return answer
  }

  /// Tells the core what the person did with a card, or whether it can be seen. A press carries
  /// the person's invocation; a presentation report is the window's own and carries none. Nil
  /// when the core took it, or why it refused: the card is no longer this window's to answer.
  @MainActor
  @discardableResult
  static func respond(toOverlay response: Zeno_OverlayResponse, input: Zeno_HumanInput?)
    -> String?
  {
    var request = Zeno_Request()
    request.overlayResponse = response
    let answer = input.map { input in invoked(by: input) { send(request) } } ?? send(request)
    if case .failure(let failure) = answer { return failure.reason }
    return nil
  }

  /// Starts, pins or ends a link rule's card for a match under the pointer. False when the core
  /// refused it, which leaves the hover to the rule's line preview.
  @MainActor
  @discardableResult
  static func linkMatchOverlay(_ change: Zeno_LinkMatchOverlay) -> Bool {
    var request = Zeno_Request()
    request.linkMatchOverlay = change
    switch send(request) {
    case .failure, nil: return false
    default: return true
    }
  }

  /// A person invoked an action the shell carries out alone, under the invocation running now.
  /// Answers with that invocation's id, for `confirmShellEffect` once the effect happens; nil
  /// when no person's gesture is running.
  @MainActor
  @discardableResult
  static func beginShellAction(_ action: String) -> String? {
    guard let invocation = currentInvocation else { return nil }
    var request = Zeno_Request()
    request.beginShellAction.action = action
    send(request)
    return invocation.id
  }

  /// The effect a `beginShellAction` began has happened, such as the omni bar presenting.
  @MainActor
  static func confirmShellEffect(_ effect: Zeno_OverlayConfirmedEffect, invocation: String) {
    var request = Zeno_Request()
    request.confirmOverlayEffect.effect = effect
    request.confirmOverlayEffect.invocation = invocation
    send(request)
  }

  // MARK: Invocations

  /// Which gesture of the person's is running, so what it sends can say it was theirs.
  private struct Invocations {
    var running: [Zeno_HumanInvocation] = []
    var count: UInt64 = 0
  }

  private static let invocations = OSAllocatedUnfairLock(initialState: Invocations())

  /// Runs `body` as a person's gesture by `input`: a key, a menu item, a click or an
  /// accessibility action. Every request it sends carries the one invocation, and nothing a
  /// program, a restore or the core's own echo sends ever does.
  @discardableResult
  static func invoked<T>(by input: Zeno_HumanInput, _ body: () throws -> T) rethrows -> T {
    // The outermost gesture is the one the person made: a menu item run from a key equivalent
    // is the key's.
    if currentInvocation != nil { return try body() }
    invocations.withLock { state in
      state.count &+= 1
      var invocation = Zeno_HumanInvocation()
      invocation.id = "i\(state.count)"
      invocation.input = input
      state.running.append(invocation)
    }
    defer { invocations.withLock { _ = $0.running.popLast() } }
    return try body()
  }

  /// Runs `body` under a gesture already made, for the part of an action that waits on an
  /// answer before it can send: the request it sends then is still the person's.
  @discardableResult
  static func continuing<T>(_ invocation: Zeno_HumanInvocation?, _ body: () throws -> T) rethrows
    -> T
  {
    guard let invocation, currentInvocation == nil else { return try body() }
    invocations.withLock { $0.running.append(invocation) }
    defer { invocations.withLock { _ = $0.running.popLast() } }
    return try body()
  }

  static var currentInvocation: Zeno_HumanInvocation? {
    invocations.withLock { $0.running.last }
  }

  /// Marks a request with the gesture running, unless it is one the window sends on its own
  /// account whatever the person did: a log line, a report, a layout pass.
  static func tagInvocation(_ request: inout Zeno_Request) {
    guard !request.hasInvocation, let invocation = currentInvocation else { return }
    switch request.payload {
    case .logRecord, .actionUsed, .syncTelemetry, .readKeyboardMoves, .layoutOverlays,
      .linkMatchOverlay, .reportLinkRules, .expandLinkPreview, .reportDisplays,
      .reportCanvasScriptErrors, .reportGlobalHotkeyProblems, .confirmOverlayEffect, nil:
      return
    default:
      request.invocation = invocation
    }
  }

  static func expandTerminalLink(_ request: Zeno_Request) -> Result<
    OpenedLink?, PaneActionFailure
  > {
    switch send(request) {
    case .terminalLinkURL(let opened) where opened.hasURL:
      return .success(OpenedLink(kind: .hyperlink, url: opened.url))
    case .failure(let failure):
      return .failure(PaneActionFailure(failure.reason))
    default:
      return .success(nil)
    }
  }

  @MainActor
  static func runTerminalLinkAction(
    _ request: Zeno_Request,
    then: @escaping @MainActor @Sendable (PluginActionStep) -> Void
  ) {
    sendLater(request) { then(PluginActionStep($0)) }
  }

  /// The colours no renderer paints: the line between two regions, the ring saying which pane
  /// has the keyboard, the five agent states, and the two ends of a row's context ring.
  ///
  /// Grouped rather than separate fields on `Appearance`, because they go to one place - the
  /// window's own chrome - and arrive together on one event. Every one is nil for "the file
  /// said nothing", and every one has a different answer to what that means: the platform's
  /// separator, the platform's accent, the legend `PaneAppearance` holds, and the ring's
  /// defaults in `SidebarModel`.
  public struct Chrome: Sendable {
    public let divider: String?
    public let focusRing: String?
    public let agents: AgentColors
    public let contextEmpty: String?
    public let contextFull: String?
    let colors: ChromePalette.Overrides
    /// Whether the theme says the window is dark, or nil to go by the colors painted.
    let dark: Bool?

    init(
      divider: String?, focusRing: String?, agents: AgentColors, contextEmpty: String? = nil,
      contextFull: String? = nil, colors: ChromePalette.Overrides = .init(), dark: Bool? = nil
    ) {
      self.divider = divider
      self.focusRing = focusRing
      self.agents = agents
      self.contextEmpty = contextEmpty
      self.contextFull = contextFull
      self.colors = colors
      self.dark = dark
    }

    public static let none = Chrome(divider: nil, focusRing: nil, agents: AgentColors())

    /// Which ends of the context ring a person repainted, for the run log, on the terms
    /// `AgentColors.described` gives.
    var describedContext: String {
      let named = [("empty", contextEmpty), ("full", contextFull)].filter { $0.1 != nil }.map(\.0)
      return named.isEmpty ? "(default)" : named.joined(separator: " ")
    }
  }

  /// The agent states as `#rrggbb`, or nil each for the one Zeno ships.
  public struct AgentColors: Sendable {
    public var working: String?
    public var blocked: String?
    public var stuck: String?
    public var waiting: String?
    public var done: String?
    public var idle: String?
    public var unknown: String?

    /// Which states a person repainted, for the run log. The states rather than the values,
    /// because what a reader is asking when a colour looks wrong is whether the file reached
    /// Zeno at all - and seven hex triples on a log line answers that no better than seven
    /// words do.
    var described: String {
      let named = [
        ("working", working), ("blocked", blocked), ("stuck", stuck), ("waiting", waiting),
        ("done", done), ("idle", idle), ("unknown", unknown),
      ].filter { $0.1 != nil }.map(\.0)
      return named.isEmpty ? "(default)" : named.joined(separator: " ")
    }
  }

  /// What Zeno paints itself with.
  ///
  /// Everything absent when the core did not answer, which is a core that failed to start -
  /// the caller falls back to the renderer's and the platform's own rather than refusing to
  /// draw.
  public static func appearance() -> Appearance {
    var request = Zeno_Request()
    request.readAppearance = Zeno_ReadAppearance()
    guard case .appearance(let answer) = send(request) else {
      return Appearance(pane: ZenoRenderer.Appearance(), chrome: .none)
    }
    return read(answer)
  }

  /// One decoding for the launch-time read and the reload event, so the two cannot drift.
  static func read(_ answer: Zeno_Appearance) -> Appearance {
    // Empty is how a string field says "nothing was named", so it becomes nil rather than an
    // empty family name or a colour of no digits.
    let named = { (value: String) in value.isEmpty ? nil : value }
    let surface = { (colors: Zeno_ChromeSurface) in
      ChromePalette.SurfaceOverrides(
        background: RGB(hex: colors.background), raised: RGB(hex: colors.raised),
        text: RGB(hex: colors.text), dimText: RGB(hex: colors.dimText),
        accent: RGB(hex: colors.accent))
    }
    return Appearance(
      pane: ZenoRenderer.Appearance(
        fontFamily: named(answer.fontFamily),
        // Zero likewise, and it cannot collide with a size somebody meant: the core refuses
        // anything below one point.
        fontSize: answer.fontSize == 0 ? nil : answer.fontSize,
        background: named(answer.background),
        foreground: named(answer.foreground),
        cursor: named(answer.cursor),
        cursorText: named(answer.cursorText),
        selectionBackground: named(answer.selectionBackground),
        selectionForeground: named(answer.selectionForeground),
        bold: named(answer.bold),
        palette: answer.palette,
        cursorStyle: ZenoRenderer.Appearance.CursorStyle(rawValue: answer.cursorStyle),
        cursorBlink: answer.hasCursorBlink ? answer.cursorBlink : nil,
        panePadding: answer.hasPanePadding ? answer.panePadding : nil,
        scrollMultiplier: answer.scrollMultiplier,
        hidePointerWhileTyping: answer.hidePointerWhileTyping,
        scrollbackBytes: answer.hasScrollbackBytes ? answer.scrollbackBytes : nil
      ),
      chrome: Chrome(
        divider: named(answer.dividerColor),
        focusRing: named(answer.focusRingColor),
        agents: AgentColors(
          working: named(answer.agentColors.working),
          blocked: named(answer.agentColors.blocked),
          stuck: named(answer.agentColors.stuck),
          waiting: named(answer.agentColors.waiting),
          done: named(answer.agentColors.done),
          idle: named(answer.agentColors.idle),
          unknown: named(answer.agentColors.unknown)),
        contextEmpty: named(answer.contextEmptyColor),
        contextFull: named(answer.contextFullColor),
        colors: ChromePalette.Overrides(
          sidebar: surface(answer.sidebarColors), header: surface(answer.headerColors),
          surface: surface(answer.surfaceColors)),
        dark: answer.hasDark ? answer.dark : nil),
      linkRules: answer.hasLinkRules ? answer.linkRules : nil)
  }

  /// How big the window should be, and whether it should be full-screen.
  ///
  /// A value of the shell's own rather than the generated message, on the same terms as
  /// `Appearance`. `rect` is nil for a window that has never settled anywhere, which is a
  /// first launch and the caller's cue to open wherever it would have.
  public struct WindowFrame: Sendable {
    public let rect: NSRect?
    public let fullScreen: Bool
  }

  /// Where this window should open, given the screens this machine has.
  ///
  /// Asked rather than waited for, because the answer is needed before the window is on screen
  /// and an event arrives a run-loop turn later - the same split `appearance()` makes. The
  /// screens go with the question because only the shell can ask the platform for them; where
  /// the window lands is the core's answer, already fitted to them.
  ///
  /// Nothing at all when the core did not answer, which is a core that failed to start. The
  /// window then opens where a first launch does rather than not at all.
  public static func windowFrame(screens: [NSRect]) -> WindowFrame {
    var read = Zeno_ReadWindowFrame()
    read.screens = screens.map(rect)
    var request = Zeno_Request()
    request.readWindowFrame = read
    guard case .windowFrame(let answer) = send(request) else {
      return WindowFrame(rect: nil, fullScreen: false)
    }
    return WindowFrame(
      rect: answer.hasRect
        ? NSRect(
          x: answer.rect.x, y: answer.rect.y, width: answer.rect.width, height: answer.rect.height)
        : nil,
      fullScreen: answer.fullScreen)
  }

  /// Says where the window has settled, so the next launch can put it back.
  ///
  /// Sent through `WindowFrameSender` rather than from here, because a drag produces one of
  /// these per frame of animation and each one ends in a file write. This builds the request;
  /// the sender decides when it goes.
  /// Asks for the agent list at this width. Built here and sent by the window's
  /// `LatestRequestSender`, for the reason `setWindowFrame` is.
  static func setSidebarWidth(_ width: CGFloat) -> Zeno_Request {
    var set = Zeno_SetSidebarWidth()
    set.width = Double(width)
    var request = Zeno_Request()
    request.setSidebarWidth = set
    return request
  }

  /// Folds the agent list's Hidden caption, or opens it. The list folds when the core's
  /// presentation says so, not before.
  public static func setHiddenCollapsed(_ collapsed: Bool) {
    var set = Zeno_SetHiddenCollapsed()
    set.collapsed = collapsed
    var request = Zeno_Request()
    request.setHiddenCollapsed = set
    send(request)
  }

  public static func setTabFolded(_ tab: String, folded: Bool) {
    var set = Zeno_SetTabFolded()
    set.tabID = tab
    set.folded = folded
    var request = Zeno_Request()
    request.setTabFolded = set
    send(request)
  }

  /// Lists a pane's helpers under its row in the agent list, or puts them back to pills. The
  /// list changes when the core's roster says so, not before.
  public static func setHelpersOpen(_ parent: PaneKey, open: Bool) {
    var set = Zeno_SetHelpersOpen()
    set.daemonID = parent.daemon
    set.paneID = parent.pane
    set.open = open
    var request = Zeno_Request()
    request.setHelpersOpen = set
    send(request)
  }

  public static func setNeedsYouFolded(_ folded: Bool) {
    var set = Zeno_SetNeedsYouFolded()
    set.folded = folded
    var request = Zeno_Request()
    request.setNeedsYouFolded = set
    send(request)
  }

  /// `displays` are what the rectangle is measured against for the workstation's daemon, which
  /// keeps it from the primary display's top left. `bySystem` marks a move nobody made, which
  /// the daemon is not told (`SetWindowFrame.by_system`).
  static func setWindowFrame(
    rect: NSRect?, fullScreen: Bool, displays: [Display], bySystem: Bool = false
  ) -> Zeno_Request {
    var frame = Zeno_WindowFrame()
    if let rect { frame.rect = self.rect(rect) }
    frame.fullScreen = fullScreen
    var set = Zeno_SetWindowFrame()
    set.frame = frame
    // With no display to measure from there is no top left to give, and the daemon keeps the
    // frame it has.
    if let rect, !displays.isEmpty {
      set.topLeft = self.rect(Displays.space(of: displays).topLeft(rect))
      if let display = Displays.holding(rect, among: displays) {
        set.displayID = display.id
      }
    }
    set.bySystem = bySystem
    var request = Zeno_Request()
    request.setWindowFrame = set
    return request
  }

  /// Tells the core which displays this machine has, each measured from the primary display's
  /// top left.
  @MainActor static func reportDisplays(_ displays: [Display]) {
    let frames = Windows.all.compactMap { ($0 as? ZenoWindow)?.frameForDisplayReport }
    send(reportDisplaysRequest(displays, frames: frames))
  }

  static func reportDisplaysRequest(
    _ displays: [Display], frames: [(name: String, frame: NSRect)] = []
  ) -> Zeno_Request {
    let space = Displays.space(of: displays)
    var report = Zeno_ReportDisplays()
    report.displays = displays.map { display in
      var wire = Zeno_ReportDisplays.Display()
      wire.id = display.id
      wire.name = display.name
      wire.frame = rect(space.topLeft(display.frame))
      wire.visibleFrame = rect(space.topLeft(display.visibleFrame))
      wire.scale = Double(display.scale)
      wire.primary = display.primary
      return wire
    }
    var request = Zeno_Request()
    report.windows = frames.map { name, frame in
      var window = Zeno_ReportDisplays.Window()
      window.name = name
      window.frame = rect(space.topLeft(frame))
      return window
    }
    request.reportDisplays = report
    return request
  }

  private static func rect(_ rect: NSRect) -> Zeno_WindowRect {
    var wire = Zeno_WindowRect()
    wire.x = Double(rect.origin.x)
    wire.y = Double(rect.origin.y)
    wire.width = Double(rect.size.width)
    wire.height = Double(rect.size.height)
    return wire
  }

  /// Tells the core what this machine makes of the font family the config named.
  ///
  /// A report rather than a question: the shell can see whether the font is here and the core
  /// decides whether that is worth telling anybody. Sent at launch and again on every reload, so
  /// a corrected family clears the problem the way a corrected config does - which is the only
  /// acknowledgement a fix ever gets.
  public static func reportFontFamily(_ family: String?) {
    var report = Zeno_ReportFontFamily()
    report.family = family ?? ""
    let found = InstalledFont.look(up: report.family)
    report.found = found.found
    report.monospaced = found.monospaced
    var request = Zeno_Request()
    request.reportFontFamily = report
    send(request)
  }

  /// Makes the text in every pane bigger or smaller, or puts it back.
  ///
  /// A direction rather than a size, matching `toggleSidebar`: what a chord means is "one more
  /// than whatever I have", and the shell does not hold what it has.
  @discardableResult
  public static func adjustFontSize(_ change: String) -> Bool {
    var adjust = Zeno_AdjustFontSize()
    adjust.change = change
    var request = Zeno_Request()
    request.adjustFontSize = adjust
    return refusal(send(request)) == nil
  }

  /// Reads the config file again, and makes the window match it.
  ///
  /// Nothing comes back on this call: what changed arrives as the events the core sends, the
  /// same way a view does. So the file watcher and the menu item are one path rather than two.
  public static func reloadConfig(automatic: Bool = false) {
    var request = Zeno_Request()
    var reload = Zeno_ReloadConfig()
    reload.automatic = automatic
    request.reloadConfig = reload
    send(request)
  }

  public static func toggleSidebar() {
    var request = Zeno_Request()
    request.toggleSidebar = Zeno_ToggleSidebar()
    send(request)
  }

  @MainActor
  public static func closePane(
    daemonID: String = "", paneID: String = "",
    acceptedHelpers: [String] = [],
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    closePane(
      daemonID: daemonID, paneID: paneID, acceptedHelpers: acceptedHelpers,
      confirmHelpers: nil, then: then)
  }

  @MainActor
  static func closePane(
    daemonID: String, paneID: String, acceptedHelpers: [String],
    confirmHelpers: (@MainActor @Sendable ([Zeno_Failure.ActiveHelper]) -> Void)?,
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var close = Zeno_ClosePane()
    close.daemonID = daemonID
    close.paneID = paneID
    close.acceptedHelpers = acceptedHelpers
    var request = Zeno_Request()
    request.closePane = close
    act(
      "Close Pane", request,
      pin: paneID.isEmpty
        ? {
          $0.closePane.daemonID = $1.pane.daemon
          $0.closePane.paneID = $1.pane.pane
        } : nil,
      movesKeyboard: true
    ) { outcome in
      if let confirmHelpers, case .answered(.failure(let failure), _) = outcome,
        !failure.activeHelpers.isEmpty
      {
        confirmHelpers(failure.activeHelpers)
      } else {
        then(refusal(outcome))
      }
    }
  }

  /// Reports that nothing is painting a pane any more.
  ///
  /// An observation rather than a request. The shell is the only thing that can see its own
  /// subprocess end, and the core is the only thing that can find out what that means - most
  /// often that the daemon no longer holds the pane, which it does not always announce.
  public static func bridgeExited(daemonID: String, paneID: String, processAlive: Bool) {
    var exited = Zeno_BridgeExited()
    exited.daemonID = daemonID
    exited.paneID = paneID
    exited.processAlive = processAlive
    var request = Zeno_Request()
    request.bridgeExited = exited
    send(request)
  }

  /// Reports that the window acted on the number a view carried for a pane's bridge.
  ///
  /// Sent whether or not the surface could be built, because the core times its next ask from
  /// this and asking again is how a surface that failed is tried again. Not sent for a surface
  /// deferred for want of a socket: that one is built on the republish that brings the socket.
  public static func bridgeStarted(daemonID: String, paneID: String, bridgeRestarts: UInt32) {
    var started = Zeno_BridgeStarted()
    started.daemonID = daemonID
    started.paneID = paneID
    started.bridgeRestarts = bridgeRestarts
    var request = Zeno_Request()
    request.bridgeStarted = started
    send(request)
  }

  /// One of Zeno's actions and the chord asking for it.
  ///
  /// The core's vocabulary, in the shell's own type: the generated messages stop at this
  /// module's edge like every other one, so a menu builder never sees a protobuf.
  public struct Binding: Sendable {
    public let action: String
    public let key: String
    public let modifiers: [String]
    public let argsJSON: String?
    /// The action is one a view of Zeno's takes itself while it holds the keyboard: sending
    /// from the message box or a banner's reply, or leaving the conversation. It gets no menu key
    /// equivalent.
    public let inTextField: Bool
    /// The action is one only a URL canvas answers. It gets no menu key equivalent, so that its
    /// chord stays a terminal's in every other pane, and the core matches the chord on a key a
    /// URL canvas hands it.
    public let inURLCanvas: Bool

    /// Whether the menu leaves this action's chord to the view that matches it.
    public var hasNoKeyEquivalent: Bool { inTextField || inURLCanvas }

    var shortAction: String {
      action.hasPrefix("core.") ? String(action.dropFirst("core.".count)) : action
    }

    var splitMachine: String? {
      guard action.hasPrefix("core.split_"), let argsJSON,
        let args = try? JSONSerialization.jsonObject(with: Data(argsJSON.utf8)) as? [String: Any]
      else { return nil }
      return args["machine"] as? String
    }

    public init(
      action: String, key: String, modifiers: [String], inTextField: Bool = false,
      inURLCanvas: Bool = false, argsJSON: String? = nil
    ) {
      self.action = action
      self.key = key
      self.modifiers = modifiers
      self.inTextField = inTextField
      self.inURLCanvas = inURLCanvas
      self.argsJSON = argsJSON
    }
  }

  /// Every action and its chord, as the config file left them.
  ///
  /// Empty when the core will not answer, which is a menu with no pane shortcuts rather than
  /// a launch that fails - the core has already said why in the log, and a window somebody
  /// can click around is worth more than one that refuses to open.
  public static func bindings() -> [Binding] {
    var request = Zeno_Request()
    request.readBindings = Zeno_ReadBindings()
    guard case .bindings(let answer) = send(request) else { return [] }
    return read(answer)
  }

  /// One decoding for the launch-time read and the reload event, on the same terms as
  /// `read(_:)` for appearance.
  static func read(_ answer: Zeno_Bindings) -> [Binding] {
    answer.bindings.map(read)
      + answer.withArguments.map { read($0.binding, argsJSON: $0.argsJson) }
  }

  private static func read(_ binding: Zeno_Binding) -> Binding {
    read(binding, argsJSON: nil)
  }

  private static func read(_ binding: Zeno_Binding, argsJSON: String?) -> Binding {
    Binding(
      action: binding.action, key: binding.key, modifiers: binding.modifiers,
      inTextField: binding.inTextField, inURLCanvas: binding.inURLCanvas, argsJSON: argsJSON)
  }

  /// Points this window's keyboard at a pane the window is drawing: a click on it.
  ///
  /// Sent at once and waited for, so what is typed next reaches the pane clicked. A minimized
  /// float, or one under another float, is reached as `focus(daemonID:paneID:)` reaches it.
  @MainActor
  public static func focus(shownPane paneID: String, daemonID: String) {
    focus(PaneKey(daemon: daemonID, pane: paneID))
  }

  /// Points this window's keyboard at a pane wherever it is: a row, a banner, a notification.
  @MainActor
  public static func focus(daemonID: String, paneID: String) {
    focus(PaneKey(daemon: daemonID, pane: paneID))
  }

  /// Focuses a pane at once, when the core can without asking its daemon. A pane whose daemon
  /// has to bring its tab back, restore it or raise it first is gone to off the main thread.
  @MainActor
  private static func focus(_ pane: PaneKey) {
    var focus = Zeno_FocusPane()
    focus.daemonID = pane.daemon
    focus.paneID = pane.pane
    focus.withoutWaiting = true
    var request = Zeno_Request()
    request.focusPane = focus
    if case .focusWaits(let waits) = sendMovingKeyboard(request, ofAnyWindow: true) {
      goToPane(waits)
    }
  }

  /// Goes to a pane its daemon has to bring on screen first, through the lane. The core moves the
  /// keyboard once the daemon has answered, unless somebody has moved it since the press that
  /// the core answered `waits` to.
  @MainActor
  private static func goToPane(
    _ waits: Zeno_FocusWaits, then: @escaping @MainActor @Sendable () -> Void = {}
  ) {
    var focus = Zeno_FocusPane()
    focus.daemonID = waits.daemonID
    focus.paneID = waits.paneID
    var request = Zeno_Request()
    request.focusPane = focus
    request.keyboardUnlessMovedSince = waits.keyboardUnlessMovedSince
    act("Go to Pane", request, movesKeyboard: true) { _ in then() }
  }

  /// Shows a group to the human: its banner's Open Conversation, the folded banners' count, the
  /// sidebar's row and the operating system's notification all come here, so what showing a
  /// group means changes in one place.
  @MainActor
  public static func openConversation(daemonID: String, group: String) {
    var show = Zeno_ShowConversation()
    show.daemonID = daemonID
    show.group = group
    var request = Zeno_Request()
    request.showConversation = show
    act("Open Conversation", request, movesKeyboard: true, guardsKeyboard: true) { _ in }
  }

  static func openFold(_ group: ConversationGroup, first: UInt64) {
    var open = Zeno_OpenFold()
    open.daemonID = group.daemon
    open.group = group.group
    open.first = first
    var request = Zeno_Request()
    request.openFold = open
    send(request)
  }

  static func showWholeMessage(_ group: ConversationGroup, seq: UInt64) {
    var whole = Zeno_ShowWholeMessage()
    whole.daemonID = group.daemon
    whole.group = group.group
    whole.seq = seq
    var request = Zeno_Request()
    request.showWholeMessage = whole
    send(request)
  }

  /// Hands the core the message box as the person left it, and answers with the draft as the
  /// core keeps it, which the box shows in place of its own. Nil when the core did not answer.
  static func saveDraft(_ group: ConversationGroup, _ edit: DraftEdit) -> Zeno_MessageBoxDraft? {
    var save = Zeno_SaveDraft()
    save.daemonID = group.daemon
    save.group = group.group
    save.text = edit.text
    save.cursor = UInt32(clamping: edit.cursor)
    save.to = edit.to
    save.againstDelivery = edit.againstDelivery
    save.unaddress = edit.unaddress
    save.complete = edit.complete
    var request = Zeno_Request()
    request.saveDraft = save
    guard case .draft(let draft) = send(request) else { return nil }
    return draft
  }

  /// Picks one of the answers question #`question` offers, by its place from 0, for the message
  /// box to send with its words, or with `nil` takes the pick back. Answered with the draft, as
  /// `saveDraft` is; nil when it was refused.
  static func pickConversationAnswer(
    _ group: ConversationGroup, question: UInt64, answer: UInt32?
  ) -> Zeno_MessageBoxDraft? {
    var pick = Zeno_PickConversationAnswer()
    pick.daemonID = group.daemon
    pick.group = group.group
    pick.question = question
    if let answer { pick.answer = answer }
    var request = Zeno_Request()
    request.pickConversationAnswer = pick
    let answered = send(request)
    if case .draft(let draft) = answered { return draft }
    info(
      "conversation.pick.refused",
      [
        "daemon": group.daemon, "group": group.group, "question": "\(question)",
        "reason": refusal(answered) ?? "no answer",
        "impact":
          "nothing was picked; the message box keeps its draft. Usually the question was answered "
          + "in the same moment, and the thread redraws without its buttons",
      ])
    return nil
  }

  /// Posts the window's draft for the group as the human.
  ///
  /// Off the main thread, like `replyToBanner`: the answer waits on the daemon keeping the post.
  /// What came of it reaches the message box as the core's next word about it. Names its window
  /// outright, since the sending thread is not the one a window speaks on.
  @MainActor
  static func postFromConversation(
    _ group: ConversationGroup, window: String,
    then: @escaping @MainActor @Sendable () -> Void
  ) {
    var post = Zeno_PostFromConversation()
    post.daemonID = group.daemon
    post.group = group.group
    var request = Zeno_Request()
    request.postFromConversation = post
    request.window = window
    sendLater(request, queue: conversationActions) { _ in then() }
  }

  /// Says how much of a conversation has been on screen: the newest message whose start was, and
  /// whether the end of the thread is now.
  static func conversationSeen(_ group: ConversationGroup, through: UInt64, atEnd: Bool) {
    var seen = Zeno_ConversationSeen()
    seen.daemonID = group.daemon
    seen.group = group.group
    seen.through = through
    seen.atEnd = atEnd
    var request = Zeno_Request()
    request.conversationSeen = seen
    _ = send(request)
  }

  @MainActor
  static func loadEarlier(_ group: ConversationGroup) {
    var earlier = Zeno_LoadEarlier()
    earlier.daemonID = group.daemon
    earlier.group = group.group
    var request = Zeno_Request()
    request.loadEarlier = earlier
    sendLater(request, queue: conversationActions) { _ in }
  }

  @MainActor
  static func pauseGroup(_ group: ConversationGroup, paused: Bool) {
    var pause = Zeno_PauseGroup()
    pause.daemonID = group.daemon
    pause.group = group.group
    pause.paused = paused
    var request = Zeno_Request()
    request.pauseGroup = pause
    sendLater(request, queue: conversationActions) { _ in }
  }

  @MainActor
  static func closeConversation(pane: PaneKey) {
    var request = Zeno_Request()
    var close = Zeno_CloseConversation()
    close.daemonID = pane.daemon
    close.paneID = pane.pane
    request.closeConversation = close
    act("Close Conversation", request, movesKeyboard: true) { _ in }
  }

  /// Asks for a new SSH connection to the machine of the pane the keyboard is on, or to the only
  /// one there is: nil once it has begun, or the core's reason when it has not.
  @MainActor
  public static func reconnectSSH(then: @escaping @MainActor @Sendable (String?) -> Void) {
    var request = Zeno_Request()
    request.reconnectSsh = Zeno_ReconnectSsh()
    act("Reconnect SSH", request, detached: true) { then(refusal($0)) }
  }

  /// Steps a URL canvas's page: `pane`, or the canvas the keyboard is on when none is named.
  /// Nil once the window drawing it has been told, or the core's reason, as when the pane is
  /// not a URL canvas.
  @MainActor
  static func canvasNavigate(
    _ step: Zeno_CanvasStep, pane: PaneKey? = nil,
    then: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    var navigate = Zeno_CanvasNavigate()
    navigate.step = step
    if let pane {
      navigate.daemonID = pane.daemon
      navigate.paneID = pane.pane
    }
    var request = Zeno_Request()
    request.canvasNavigate = navigate
    act("Canvas step", request) { then(refusal($0)) }
  }

  /// Sends one copy-mode step to the core. Row cells cross the seam here and are never logged.
  @MainActor
  static func copyModeStep(
    pane: PaneKey, grid: CopyGridInfo, kind: Zeno_CopyModeStep.OneOf_Kind
  ) -> CopyModeStepResult? {
    var step = Zeno_CopyModeStep()
    step.daemonID = pane.daemon
    step.paneID = pane.pane
    step.grid = protoGrid(grid)
    step.kind = kind
    var request = Zeno_Request()
    request.copyModeStep = step
    guard case .copyModeResult(let result) = send(request) else { return nil }
    switch result.outcome {
    case .needRow(let row):
      return .needRow(row)
    case .effect(let effect):
      return .effect(CopyModeEffect(effect))
    case nil:
      return nil
    }
  }

  private static func protoGrid(_ grid: CopyGridInfo) -> Zeno_CopyGridInfo {
    var wire = Zeno_CopyGridInfo()
    wire.cols = UInt32(grid.cols)
    wire.rows = UInt32(grid.rows)
    wire.totalRows = grid.totalRows
    wire.viewportTopRow = grid.viewportTopRow
    wire.rowsTrimmed = grid.rowsTrimmed
    wire.cursorCol = UInt32(grid.cursorCol)
    wire.cursorRow = grid.cursorRow
    wire.isAlternateScreen = grid.isAlternateScreen
    return wire
  }

  /// Upgrades the app, as `zeno upgrade` does: nil once the upgrade's tab is open, or the
  /// core's reason when there is nothing here to upgrade with.
  @MainActor
  public static func upgradeZeno(then: @escaping @MainActor @Sendable (String?) -> Void) {
    var request = Zeno_Request()
    request.upgradeZeno = Zeno_UpgradeZeno()
    act("Upgrade Zeno", request, movesKeyboard: true) { then(refusal($0)) }
  }

  /// Replies to the message a banner shows, as the human, to its author.
  ///
  /// Off the main thread, like `restartAgent`: the answer waits on the daemon keeping the post,
  /// and on one that never answers, on the group's log as well. What came of it reaches the
  /// banners as the core's next word about them: a kept reply takes its banner down, and a refused
  /// or unknown one keeps it with the human's words. So the answer is only logged.
  @MainActor
  public static func replyToBanner(
    daemonID: String, group: String, seq: UInt64, body: String,
    then: @escaping @MainActor @Sendable () -> Void = {}
  ) {
    var reply = Zeno_ReplyToBanner()
    reply.daemonID = daemonID
    reply.group = group
    reply.seq = seq
    reply.body = body
    var request = Zeno_Request()
    request.replyToBanner = reply
    sendLater(request, queue: conversationActions) { _ in then() }
  }

  /// Takes a banner down without reading its group.
  public static func dismissBanner(daemonID: String, group: String, seq: UInt64) {
    var dismiss = Zeno_DismissBanner()
    dismiss.daemonID = daemonID
    dismiss.group = group
    dismiss.seq = seq
    var request = Zeno_Request()
    request.dismissBanner = dismiss
    send(request)
  }

  /// Says whether the human is writing a reply in a banner, which keeps the group's next message
  /// from replacing the one they are answering.
  public static func holdBanner(daemonID: String, group: String, seq: UInt64, held: Bool) {
    var hold = Zeno_HoldBanner()
    hold.daemonID = daemonID
    hold.group = group
    hold.seq = seq
    hold.held = held
    var request = Zeno_Request()
    request.holdBanner = hold
    send(request)
  }

  /// Picks one of the answers the question in a banner offers, by its place from 0, or with
  /// `nil` takes the pick back. Sends nothing: the pick goes with the banner's reply.
  public static func pickBannerAnswer(daemonID: String, group: String, seq: UInt64, answer: UInt32?)
  {
    var pick = Zeno_PickBannerAnswer()
    pick.daemonID = daemonID
    pick.group = group
    pick.seq = seq
    if let answer { pick.answer = answer }
    var request = Zeno_Request()
    request.pickBannerAnswer = pick
    send(request)
  }

  /// Takes the human out of a group, which takes it off the sidebar: `zeno msg leave --group G`
  /// from their own shell. Returns any refusal reason on the main thread.
  @MainActor
  public static func leaveGroup(
    daemonID: String, group: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var leave = Zeno_LeaveGroup()
    leave.daemonID = daemonID
    leave.group = group
    var request = Zeno_Request()
    request.leaveGroup = leave
    sendLater(request) { then(refusal($0)) }
  }

  /// Deletes a group and its log for every member, on the machine that keeps it: `zeno msg
  /// group delete G` from the human's own shell. Returns any refusal reason on the main thread.
  @MainActor
  public static func deleteGroup(
    daemonID: String, group: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var delete = Zeno_DeleteGroup()
    delete.daemonID = daemonID
    delete.group = group
    var request = Zeno_Request()
    request.deleteGroup = delete
    sendLater(request) { then(refusal($0)) }
  }

  /// The core's reason for refusing a request, for a window to show the person who asked. No
  /// answer at all is not a refusal: the request may still have happened.
  private static func refusal(_ payload: Zeno_Response.OneOf_Payload?) -> String? {
    guard case .failure(let failure) = payload else { return nil }
    return failure.reason
  }

  /// Steps the keyboard one pane along: `next` or `previous`.
  ///
  /// A direction rather than a pane, because the shell does not get to decide what is next -
  /// the order is the tab's tree, which is the daemon's.
  @MainActor
  @discardableResult
  public static func focus(step: String) -> Bool {
    var relative = Zeno_FocusRelative()
    relative.direction = step
    var request = Zeno_Request()
    request.focusRelative = relative
    return refusal(sendMovingKeyboard(request)) == nil
  }

  /// Steps the keyboard one tab along: `next` or `previous`.
  ///
  /// The other axis to stepping panes. That one walks what the window is showing; this walks
  /// every tab every attached daemon holds, which is the only keyboard path to a tab no region
  /// has on screen.
  @MainActor
  @discardableResult
  public static func focus(tabStep: String) -> Bool {
    var relative = Zeno_FocusTabRelative()
    relative.direction = tabStep
    var request = Zeno_Request()
    request.focusTabRelative = relative
    return refusal(sendMovingKeyboard(request)) == nil
  }

  /// Moves the keyboard one row along the agent list, across tabs: `next` or `previous`. A row
  /// whose pane its daemon must bring on screen first, such as a helper in a hidden tab, is gone
  /// to off the main thread.
  @MainActor
  public static func focus(rosterStep: String) -> Bool {
    var relative = Zeno_FocusRosterRelative()
    relative.direction = rosterStep
    var request = Zeno_Request()
    request.focusRosterRelative = relative
    address(&request)
    let lane = lane(for: request.window)
    if lane.rosterStepsWaiting > 0 {
      lane.rosterStepsWaiting += 1
      act("Step in Roster", request, movesKeyboard: true, guardsKeyboard: true) { _ in
        lane.rosterStepsWaiting -= 1
      }
      return true
    }
    request.focusRosterRelative.withoutWaiting = true
    let answer = sendMovingKeyboard(request)
    if case .focusWaits(let waits) = answer {
      lane.rosterStepsWaiting += 1
      goToPane(waits) { lane.rosterStepsWaiting -= 1 }
    }
    return refusal(answer) == nil
  }

  /// Does what one of ⌘1 to ⌘9 does, counting from one.
  ///
  /// What that reaches is the core's to say, because it depends on the press before this one -
  /// so the menu item sends the digit and nothing else.
  ///
  /// Sent at once and waited for, like the keystrokes around it: the core ends a chord at the
  /// next thing that changes anything, and can only tell which came next from the order they
  /// reach it.
  @MainActor
  public static func pressNumberedChord(_ press: Int) {
    var chord = Zeno_PressNumberedChord()
    chord.press = UInt32(max(0, press))
    var request = Zeno_Request()
    request.pressNumberedChord = chord
    address(&request)
    lane(for: request.window).numberedChordMayBeArmed = true
    sendMovingKeyboard(request)
  }

  /// Goes to what is most urgently asking for somebody: a pane, or the conversation of a group
  /// where a message waits for the human. False only when nothing was asking: a refusal has
  /// already been logged by `send`, and is not the same answer.
  @MainActor
  static func focusAsking(then: @escaping @MainActor @Sendable (Bool) -> Void) {
    var request = Zeno_Request()
    request.focusAsking = Zeno_FocusAsking()
    act("Go to What Is Asking", request, movesKeyboard: true, guardsKeyboard: true) { outcome in
      guard case .answered(.asking(let went), _) = outcome else { return then(true) }
      then(!went.paneID.isEmpty || !went.group.isEmpty)
    }
  }

  /// Whether anything is asking for somebody now, which is whether `focusAsking` would go
  /// anywhere, as the core last said (`AskingChanged`). True until it has said: an item left
  /// enabled beeps when there turns out to be nothing, where one greyed out by mistake hides the
  /// way to an agent that is waiting.
  @MainActor public internal(set) static var anythingAsking = true

  /// Puts the keyboard back on the pane it was on before, or forward again. False when the
  /// keyboard did not move: there was nowhere to go, or the core refused the step.
  @MainActor
  @discardableResult
  public static func focusHistory(forward: Bool) -> Bool {
    var request = Zeno_Request()
    request.focusHistory.forward = forward
    guard case .went(let went) = sendMovingKeyboard(request) else { return false }
    return !went.paneID.isEmpty
  }

  /// Takes back a numbered chord that named a tab, because the gesture is over.
  ///
  /// What letting go of the modifier means. The core decides what that costs; this side only
  /// decides that the hand has finished, which is the one half of it only a shell can see.
  @MainActor
  public static func endNumberedChord() {
    var request = Zeno_Request()
    request.endNumberedChord = Zeno_EndNumberedChord()
    address(&request)
    lane(for: request.window).numberedChordMayBeArmed = false
    send(request)
  }

  /// Closes the tab the window's keyboard is in, and every pane in it.
  ///
  /// Naming no tab means the keyboard's, which is what a menu item means. Unlike going to a tab,
  /// closing one has a sensible "the one I am already in" - that is exactly what somebody
  /// picking this is asking for.
  @MainActor
  public static func closeTab(
    tabID: String = "", then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var close = Zeno_CloseTab()
    close.tabID = tabID
    var request = Zeno_Request()
    request.closeTab = close
    act(
      "Close Tab", request,
      pin: tabID.isEmpty ? { $0.closeTab.tabID = $1.tab } : nil, pinsTab: true,
      movesKeyboard: true
    ) { then(refusal($0)) }
  }

  /// Takes a tab out of every window with every pane in it, their agents still running. Naming
  /// no tab means the one the window's keyboard is in.
  @MainActor
  public static func hideTab(
    tabID: String = "", then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var hide = Zeno_HideTab()
    hide.tabID = tabID
    var request = Zeno_Request()
    request.hideTab = hide
    act(
      "Hide Tab", request,
      pin: tabID.isEmpty ? { $0.hideTab.tabID = $1.tab } : nil, pinsTab: true,
      movesKeyboard: true
    ) { then(refusal($0)) }
  }

  /// Takes the pane the window's keyboard is on into a tab of its own.
  ///
  /// The same request a drag sends, with the other destination set. Naming no pane means the
  /// keyboard's, which is what a menu item means and what the core reads an empty id as - a drag
  /// says which pane because the row it started on knows, and a menu item has no row.
  @MainActor
  public static func movePaneToNewTab(
    _ pane: PaneKey? = nil, then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var arrange = Zeno_ArrangePane()
    if let pane {
      arrange.daemonID = pane.daemon
      arrange.paneID = pane.pane
    }
    arrange.newTab = true
    var request = Zeno_Request()
    request.arrangePane = arrange
    act(
      "Move Pane to New Tab", request,
      pin: pane == nil
        ? {
          $0.arrangePane.daemonID = $1.pane.daemon
          $0.arrangePane.paneID = $1.pane.pane
        } : nil,
      movesKeyboard: true
    ) { then(refusal($0)) }
  }

  /// Puts one pane where another is: dropping a row on a row, or a pane on a pane's side.
  ///
  /// Both ends are named because a drag names two panes by definition. With no side, whether
  /// this becomes an exchange or a move into another tab is the core's to decide from where they
  /// are - the shell knows which rows were involved and nothing about the tree they sit in. A
  /// side is a drop on a pane's edge, which says exactly where.
  @MainActor
  public static func arrange(
    pane: PaneKey, onto: PaneKey, side: DropSide? = nil,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var arrange = Zeno_ArrangePane()
    arrange.daemonID = pane.daemon
    arrange.paneID = pane.pane
    arrange.ontoPaneID = onto.pane
    arrange.side = side?.rawValue ?? ""
    var request = Zeno_Request()
    request.arrangePane = arrange
    act("Move Pane", request, movesKeyboard: true) { then(refusal($0)) }
  }

  /// Puts a pane into a tab, which is what dropping its row on a caption means.
  ///
  /// The one arrangement that may cross machines: a tab is Zeno's grouping rather than a
  /// daemon's, so a pane joining one from another machine changes which tab it is in and moves
  /// no process anywhere.
  @MainActor
  public static func arrange(
    pane: PaneKey, intoTab tab: String,
    then: @escaping @MainActor @Sendable (String?) -> Void = { _ in }
  ) {
    var arrange = Zeno_ArrangePane()
    arrange.daemonID = pane.daemon
    arrange.paneID = pane.pane
    arrange.tabID = tab
    var request = Zeno_Request()
    request.arrangePane = arrange
    act("Move Pane", request, movesKeyboard: true) { then(refusal($0)) }
  }

  /// Brings a named tab on screen, which is what clicking its caption means.
  ///
  /// Named rather than numbered: a click knows which tab it hit, and the numbers name panes.
  /// No machine goes with it - a Zeno tab may hold panes on two, so it belongs to neither.
  @MainActor
  public static func focus(tab: String) {
    var focus = Zeno_FocusTab()
    focus.tabID = tab
    var request = Zeno_Request()
    request.focusTab = focus
    sendMovingKeyboard(request, ofAnyWindow: true)
  }

  /// Reports whether this window has the OS's focus.
  ///
  /// The one thing about attention that only the shell can see. `done` is `idle` on a pane
  /// nobody looked at, and no daemon can answer that for a window it has no view of - so the
  /// shell says what happened and the core decides what it means.
  /// Says the window has closed, and keeps its tabs for a reopen. The shell has already decided
  /// it is not the last window, which would be a quit instead.
  public static func closeWindow() {
    var request = Zeno_Request()
    request.closeWindow = Zeno_CloseWindow()
    send(request)
  }

  /// Says a window the core asked to close is still open. Named outright, since the window may be
  /// one this shell has not got.
  static func stillOpen(window: String) {
    var request = Zeno_Request()
    request.stillOpen = Zeno_StillOpen()
    request.window = window
    send(request)
  }

  /// Says where the window is, and waits for the core to have it: what a window closing says
  /// last, where the coalescing sender could still be holding a report.
  @MainActor static func setWindowFrameNow(_ report: Zeno_Request) {
    send(report)
  }

  /// Tells the daemon holding what asked that the person was shown it: Zeno's own banner or the
  /// system's notification, about a pane or, with `group`, a message (MIP-10, section 4).
  static func shown(
    daemonID: String, paneID: String = "", group: String = "", as shownAs: Zeno_AttentionShownAs,
    why: String
  ) {
    var shown = Zeno_AttentionShown()
    shown.daemonID = daemonID
    shown.paneID = paneID
    shown.group = group
    shown.shownAs = shownAs
    shown.why = why
    var request = Zeno_Request()
    request.attentionShown = shown
    send(request)
  }

  @MainActor private static var applyingWorkspaceWindowChange = false

  @MainActor private static func applyWindowChange(byWorkspace: Bool, _ apply: () -> Void) {
    let wasApplying = applyingWorkspaceWindowChange
    applyingWorkspaceWindowChange = wasApplying || byWorkspace
    defer { applyingWorkspaceWindowChange = wasApplying }
    apply()
  }

  @MainActor public static func windowFocused(_ focused: Bool) {
    var focus = Zeno_WindowFocus()
    focus.focused = focused
    focus.byWorkspace = applyingWorkspaceWindowChange
    var request = Zeno_Request()
    request.windowFocus = focus
    send(request)
  }

  // Moving a divider is deliberately not here. It is the one request a drag produces a hundred
  // times a second, so it goes through `SplitRatioSender` - which keeps one in flight and sends
  // the latest position when that returns, rather than blocking the main thread per frame.

  public static func trace(_ event: String, _ fields: [String: String] = [:]) {
    record("trace", event, fields)
  }

  public static func debug(_ event: String, _ fields: [String: String] = [:]) {
    record("debug", event, fields)
  }

  public static func info(_ event: String, _ fields: [String: String] = [:]) {
    record("info", event, fields)
  }

  public static func warn(_ event: String, _ fields: [String: String] = [:]) {
    record("warn", event, fields)
  }

  public static func error(_ event: String, _ fields: [String: String] = [:]) {
    record("error", event, fields)
  }

  /// Says which action the person picked, for the usage records. It runs nothing.
  static func actionUsed(_ action: String, _ source: Zeno_ActionSource) {
    var used = Zeno_ActionUsed()
    used.action = action
    used.source = source
    var request = Zeno_Request()
    request.actionUsed = used
    send(request)
  }

  private static func record(
    _ level: String, _ event: String, _ fields: [String: String],
    through dispatcher: Dispatcher? = nil
  ) {
    var log = Zeno_LogRecord()
    log.level = level
    log.event = event
    log.fields = fields
    var request = Zeno_Request()
    request.logRecord = log
    if let dispatcher {
      send(request, through: dispatcher)
    } else {
      send(request)
    }
  }

  @MainActor
  static func lane(for window: String) -> WindowLane {
    if let lane = lanes[window] { return lane }
    let lane = WindowLane()
    lanes[window] = lane
    return lane
  }

  /// Whether every window's daemon-waiting actions have been answered or dropped.
  @MainActor
  static var lanesAreIdle: Bool { lanes.values.allSatisfy(\.isIdle) }

  /// Forgets a closed window's queued actions: nobody is left to have meant them, and a window
  /// opened later under the same name must not carry them out.
  @MainActor
  static func forgetLane(of window: String) {
    lanes[window] = nil
  }

  /// Where a window's keyboard is once the actions before this one have been answered, for an
  /// action that must ask the person about that pane before sending anything. `then` gets the
  /// place, or why it cannot be known. `forTab` is for an action about the keyboard's tab, which
  /// a pane floating over the window with no tab on screen does not have.
  @MainActor
  static func keyboardPlace(
    for title: String, forTab: Bool = false,
    then: @escaping @MainActor @Sendable (WindowLane.KeyboardPlace?, String?) -> Void
  ) {
    act(
      title, Zeno_Request(), pin: { _, _ in }, pinsTab: forTab, locatesOnly: true,
      then: { outcome in
        if case .located(let place) = outcome {
          then(place, nil)
        } else {
          then(nil, refusal(outcome))
        }
      })
  }

  /// Forgets every window's queued actions, for a test that points the seam somewhere new.
  @MainActor
  static func forgetLanes() {
    lanes.removeAll()
  }

  /// Sends a request that can wait on a daemon through its window's lane (`WindowLane`).
  ///
  /// `pin` is for a request that means the keyboard's pane or tab: it names that pane or tab in
  /// the request before the request leaves the main actor. `guardsKeyboard` is for one the core
  /// moves the keyboard for once its daemon answers: it carries the count of moves by hand at
  /// the press, and the core leaves the keyboard alone if somebody has moved it since. The
  /// lane's own check comes too late for these, since the core has moved the keyboard by the
  /// time the answer reaches the main actor.
  @MainActor
  private static func act(
    _ title: String, _ request: Zeno_Request,
    pin: ((inout Zeno_Request, WindowLane.KeyboardPlace) -> Void)? = nil, pinsTab: Bool = false,
    movesKeyboard: Bool = false, guardsKeyboard: Bool = false, detached: Bool = false,
    locatesOnly: Bool = false,
    then: @escaping @MainActor @Sendable (WindowLane.Outcome) -> Void
  ) {
    var named = request
    address(&named)
    tagInvocation(&named)
    let (window, dispatcher) = (named.window, self.dispatcher)
    if guardsKeyboard, let moves = keyboardMovesByHand(through: dispatcher) {
      named.keyboardUnlessMovedSince = moves
    }
    let lane = lane(for: window)
    let animationWindow: PaneAnimatingWindow? =
      if PaneAnimationAction(named) != nil,
        let candidate = Windows.named(window) as? PaneAnimatingWindow,
        paneAnimationSettings.timing(
          reduceMotion: NSWorkspace.shared.accessibilityDisplayShouldReduceMotion)
          != nil
      {
        candidate
      } else {
        nil
      }
    let animationID = animationWindow.map { _ in UUID() }
    // This request reaches the core later than the press it follows, so the chord that press
    // began is ended here, in the order the person made them.
    if lane.numberedChordMayBeArmed {
      lane.numberedChordMayBeArmed = false
      var end = Zeno_Request()
      end.endNumberedChord = Zeno_EndNumberedChord()
      end.window = window
      send(end, through: dispatcher)
    }
    lane.enqueue(
      WindowLane.Action(
        request: named, pin: pin, pinsTab: pinsTab, movesKeyboard: movesKeyboard,
        detached: detached,
        locatesOnly: locatesOnly,
        onSend: { [weak animationWindow] sent in
          if let animationID, let action = PaneAnimationAction(sent) {
            animationWindow?.beginPaneAnimation(action, id: animationID)
          }
        },
        title: title,
        keyboard: { keyboardPlace(window: window, through: dispatcher) },
        dispatch: { request in
          let answer = send(request, through: dispatcher)
          // The view resolving this request must run before the lane clears its animation.
          if animationID != nil { views.preserve(for: window) }
          return answer
        },
        then: { [weak animationWindow] outcome in
          if let animationID { animationWindow?.endPaneAnimation(id: animationID) }
          if case .dropped(let why) = outcome {
            record(
              "warn", "action.dropped",
              ["request": name(of: named), "window": window, "reason": why],
              through: dispatcher)
          }
          then(outcome)
        }))
  }

  private static func refusal(_ outcome: WindowLane.Outcome) -> String? {
    switch outcome {
    case .answered(let payload, _): refusal(payload)
    case .dropped(let why): why
    case .located: nil
    }
  }

  /// What a window is showing, read from the core now: it waits on no daemon.
  private static func read(window: String, through dispatcher: Dispatcher) -> Zeno_Window? {
    var request = Zeno_Request()
    request.readWindow = Zeno_ReadWindow()
    request.window = window
    guard case .window(let answer) = send(request, through: dispatcher) else { return nil }
    return answer
  }

  static func roster(of window: String) -> Roster? {
    guard let shown = read(window: window, through: dispatcher), shown.hasRoster else { return nil }
    return Roster(shown.roster)
  }

  static func canvas(_ pane: PaneKey, in window: String) -> CanvasInfo? {
    roster(of: window)?.panes.first { $0.key == pane }?.canvas
  }

  static func unopenedCanvasWindow(_ pane: PaneKey, from window: String) -> String? {
    guard let shown = read(window: window, through: dispatcher) else { return nil }
    for other in shown.windows where other.pid == 0 {
      for row in other.tabs.lazy.flatMap({ $0.panes })
      where row.daemonID == pane.daemon && row.paneID == pane.pane {
        if case .canvas? = row.kind { return other.name }
      }
    }
    return nil
  }

  private static func keyboardPlace(window: String, through dispatcher: Dispatcher)
    -> WindowLane.KeyboardPlace?
  {
    guard let shown = read(window: window, through: dispatcher), shown.hasView else { return nil }
    let contents = WindowContents(shown.view)
    guard let pane = contents.keyboard else { return nil }
    return WindowLane.KeyboardPlace(pane: pane, tab: contents.tab ?? "")
  }

  /// How many requests have moved a keyboard by hand, as the core counts them now. Waits on no
  /// daemon.
  private static func keyboardMovesByHand(through dispatcher: Dispatcher) -> UInt64? {
    var request = Zeno_Request()
    request.readKeyboardMoves = Zeno_ReadKeyboardMoves()
    guard case .keyboardMoves(let moves) = send(request, through: dispatcher) else { return nil }
    return moves.byHand
  }

  /// Whether nobody has moved a keyboard by hand since the core counted `since`, for an event the
  /// core sent once its own check passed: a click can still land before the event reaches the
  /// main actor. No count, or a core that cannot say, is unmoved.
  @MainActor
  private static func keyboardUnmoved(since: UInt64?) -> Bool {
    guard let since, let now = keyboardMovesByHand(through: dispatcher) else { return true }
    return now == since
  }

  /// Sends, at once, a request by which the person moves a window's keyboard themselves.
  @MainActor
  @discardableResult
  private static func sendMovingKeyboard(_ request: Zeno_Request, ofAnyWindow: Bool = false)
    -> Zeno_Response.OneOf_Payload?
  {
    var named = request
    address(&named)
    tagInvocation(&named)
    // A pane or tab named outright is focused in whichever window holds it, which need not be
    // the window asking. Every window is counted as moved: one counted wrongly drops a waiting
    // request or leaves the keyboard where it is, and one missed closes the wrong pane.
    if ofAnyWindow {
      for lane in lanes.values { lane.noteInlineMove() }
    }
    lane(for: named.window).noteInlineMove()
    return send(named, through: dispatcher)
  }

  /// The keyboard for a pane a request is bringing on screen: the window and core it was asked
  /// of, kept from the press to take the keyboard with once the daemon has answered.
  ///
  /// The request itself is sent without taking the keyboard, because its answer can arrive
  /// seconds later and the core would move the keyboard then, off whatever the person has
  /// clicked since. The answer's completion takes it only when the lane says the keyboard is
  /// unmoved, in the same step on the main actor, so no click can fall between the two.
  @MainActor
  private struct KeyboardClaim: Sendable {
    private let window: String
    private let dispatcher: Dispatcher
    /// The count of keyboard moves by hand at the press, so that the core makes the move only
    /// if none came between the lane's check and its own.
    private let movesAtPress: UInt64?

    init(window: String = "") {
      var named = Zeno_Request()
      named.window = window
      Core.address(&named)
      self.window = named.window
      dispatcher = Core.dispatcher
      movesAtPress = Core.keyboardMovesByHand(through: dispatcher)
    }

    func take(_ pane: PaneKey) {
      var focus = Zeno_FocusPane()
      focus.daemonID = pane.daemon
      focus.paneID = pane.pane
      var request = Zeno_Request()
      request.focusPane = focus
      request.window = window
      if let movesAtPress { request.keyboardUnlessMovedSince = movesAtPress }
      Core.send(request, through: dispatcher)
    }
  }

  /// Sends a request that waits on a daemon and has nothing to do with any window's keyboard.
  @MainActor
  private static func sendLater(
    _ request: Zeno_Request,
    queue: DispatchQueue = .global(qos: .userInitiated),
    then: @escaping @MainActor @Sendable (Zeno_Response.OneOf_Payload?) -> Void
  ) {
    var named = request
    address(&named)
    tagInvocation(&named)
    let (sent, dispatcher) = (named, self.dispatcher)
    queue.async {
      let answer = send(sent, through: dispatcher)
      DispatchQueue.main.async { then(answer) }
    }
  }

  /// Sends a request and reports a refusal to somewhere that is not the log.
  ///
  /// stderr, because the thing most likely to be refused is a log record, and reporting
  /// that failure into the log would be reporting it into the void.
  @discardableResult
  private static func send(_ request: Zeno_Request) -> Zeno_Response.OneOf_Payload? {
    var named = request
    address(&named)
    tagInvocation(&named)
    return send(named, through: dispatcher)
  }

  /// The same, addressed to one core rather than to whichever the global names.
  ///
  /// Taken as an argument so that a view holding a dispatcher can send through the one it was
  /// given. Everything else calls the overload above and gets the global, which is the only
  /// core a shipped window ever has.
  @discardableResult
  private static func send(_ request: Zeno_Request, through dispatcher: Dispatcher)
    -> Zeno_Response.OneOf_Payload?
  {
    guard let encoded = try? request.serializedBytes() as [UInt8] else {
      FileHandle.standardError.write(
        Data("zeno: a request could not be encoded, so the core never saw it.\n".utf8))
      return nil
    }
    let response = dispatcher.dispatch(encoded)
    guard !response.isEmpty, let decoded = try? Zeno_Response(serializedBytes: response) else {
      FileHandle.standardError.write(
        Data(
          """
          zeno: the core did not answer a request, so whatever it was asking for did not \
          happen. Later requests may still work - this is one failure, not a dead core - \
          but the run log is now incomplete. Its own error is above.

          """.utf8))
      return nil
    }
    if case .failure(let failure) = decoded.payload {
      FileHandle.standardError.write(Data("zeno: \(failure.reason)\n".utf8))
      // And into the run log, because a bug report is the log file and a refusal that only
      // reached a terminal nobody kept is a refusal nobody can read. Not for a log record:
      // a refused record reported as a record is a loop.
      if case .logRecord = request.payload {
      } else {
        record(
          "error", "core.refused", ["request": name(of: request), "reason": failure.reason],
          through: dispatcher)
      }
    }
    // A warning rather than an error, because the change may well have happened: its daemon took
    // the request and never answered.
    if case .unanswered(let unanswered) = decoded.payload {
      FileHandle.standardError.write(Data("zeno: \(unanswered.reason)\n".utf8))
      record(
        "warn", "core.unanswered", ["request": name(of: request), "reason": unanswered.reason],
        through: dispatcher)
    }
    return decoded.payload
  }

  /// Which request was refused, in the schema's own words.
  ///
  /// The reason says what went wrong and this says what the user was trying to do, and a log
  /// line needs both: "no daemon holds a pane called w9:p99" reads very differently under an
  /// attach than under a split.
  private static func name(of request: Zeno_Request) -> String {
    switch request.payload {
    case .startup: return "startup"
    case .logRecord: return "log"
    case .actionUsed: return "action_used"
    case .syncTelemetry: return "sync_telemetry"
    case .attachPane: return "attach_pane"
    case .openWindow: return "open_window"
    case .createTab: return "create_tab"
    case .keyDown: return "key_down"
    case .keyUp: return "key_up"
    case .sendText: return "send_text"
    case .performOnPane: return "perform_on_pane"
    case .paste: return "paste"
    case .wheel: return "wheel"
    case .mouse: return "mouse"
    case .splitPane: return "split_pane"
    case .setFloatingPane: return "set_floating_pane"
    case .setWindowFloat: return "set_window_float"
    case .closePane: return "close_pane"
    case .closeAfterTurn: return "close_after_turn"
    case .reattachPane: return "reattach_pane"
    case .reconnectSsh: return "reconnect_ssh"
    case .focusPane: return "focus_pane"
    case .focusAsking: return "focus_asking"
    case .readAsking: return "read_asking"
    case .readKeyboardMoves: return "read_keyboard_moves"
    case .notReopened: return "not_reopened"
    case .layoutOverlays: return "layout_overlays"
    case .overlayResponse: return "overlay_response"
    case .confirmOverlayEffect: return "confirm_overlay_effect"
    case .linkMatchOverlay: return "link_match_overlay"
    case .beginShellAction: return "begin_shell_action"
    case .closeWindow: return "close_window"
    case .askToCloseWindow: return "ask_to_close_window"
    case .stillOpen: return "still_open"
    case .leaveGroup: return "leave_group"
    case .deleteGroup: return "delete_group"
    case .replyToBanner: return "reply_to_banner"
    case .dismissBanner: return "dismiss_banner"
    case .holdBanner: return "hold_banner"
    case .pickBannerAnswer: return "pick_banner_answer"
    case .pickConversationAnswer: return "pick_conversation_answer"
    case .showConversation: return "show_conversation"
    case .attentionShown: return "attention_shown"
    case .closeConversation: return "close_conversation"
    case .openFold: return "open_fold"
    case .showWholeMessage: return "show_whole_message"
    case .postFromConversation: return "post_from_conversation"
    case .saveDraft: return "save_draft"
    case .loadEarlier: return "load_earlier"
    case .conversationSeen: return "conversation_seen"
    case .pauseGroup: return "pause_group"
    case .readReopening: return "read_reopening"
    case .askForWindow: return "ask_for_window"
    case .claimApp: return "claim_app"
    case .adoptOldState: return "adopt_old_state"
    case .focusHistory: return "focus_history"
    case .upgradeZeno: return "upgrade_zeno"
    case .focusRelative: return "focus_relative"
    case .setSplitRatio: return "set_split_ratio"
    case .windowFocus: return "window_focus"
    case .readBindings: return "read_bindings"
    case .readAppearance: return "read_appearance"
    case .expandLinkPreview: return "expand_link_preview"
    case .terminalLinkClick: return "terminal_link_click"
    case .reportLinkRules: return "report_link_rules"
    case .readWindow: return "read_window"
    case .readPane: return "read_pane"
    case .findPane: return "find_pane"
    case .readDaemons: return "read_daemons"
    case .watchPanes: return "watch_panes"
    case .readWindowFrame: return "read_window_frame"
    case .setWindowFrame: return "set_window_frame"
    case .reportDisplays: return "report_displays"
    case .setSidebarWidth: return "set_sidebar_width"
    case .setHiddenCollapsed: return "set_hidden_collapsed"
    case .setTabFolded: return "set_tab_folded"
    case .setHelpersOpen: return "set_helpers_open"
    case .setNeedsYouFolded: return "set_needs_you_folded"
    case .reportFontFamily: return "report_font_family"
    // The kind, never the text: what somebody types into their own terminal is theirs.
    case .sendToPane: return "send_to_pane"
    case .adjustFontSize: return "adjust_font_size"
    case .reloadConfig: return "reload_config"
    case .moveTab: return "move_tab"
    case .bridgeExited: return "bridge_exited"
    case .bridgeStarted: return "bridge_started"
    case .resizePane: return "resize_pane"
    case .equalizePanes: return "equalize_panes"
    case .zoomPane: return "zoom_pane"
    case .zoomSelection: return "zoom_selection"
    case .toggleSidebar: return "toggle_sidebar"
    case .setQuickTerminal: return "set_quick_terminal"
    case .reportGlobalHotkeyProblems: return "report_global_hotkey_problems"
    case .quickTerminalInput: return "quick_terminal_input"
    case .focusTabRelative: return "focus_tab_relative"
    case .focusRosterRelative: return "focus_roster_relative"
    case .focusPaneAt: return "focus_pane_at"
    case .pressNumberedChord: return "press_numbered_chord"
    case .focusTab: return "focus_tab"
    case .arrangePane: return "arrange_pane"
    // The kind of request, never the name it carried. A name is text a person wrote about
    // their own work, and this line ends up in a file destined for a bug report.
    case .renamePane: return "rename_pane"
    case .compactPane: return "compact_pane"
    case .clearAgent_p: return "clear_agent"
    case .markUnread: return "mark_unread"
    case .markSeen: return "mark_seen"
    case .runLua: return "run_lua"
    case .relayDaemonControl: return "relay_daemon_control"
    case .restartAgent: return "restart_agent"
    case .restartType: return "restart_type"
    case .findInList: return "find_in_list"
    case .reopenPane: return "reopen_pane"
    case .readClosedPanes: return "read_closed_panes"
    case .searchOmniBar: return "search_omni_bar"
    case .readContextMenuActions: return "read_context_menu_actions"
    case .listActions: return "list_actions"
    case .runAction: return "run_action"
    case .answerPluginPrompt: return "answer_plugin_prompt"
    case .searchPluginPrompt: return "search_plugin_prompt"
    case .capturePane: return "capture_pane"
    case .openPanePort: return "open_pane_port"
    case .openPaneLink: return "open_pane_link"
    case .dropFiles: return "drop_files"
    case .resolvePaneFiles: return "resolve_pane_files"
    case .fetchPaneFile: return "fetch_pane_file"
    case .cancelCopy: return "cancel_copy"
    case .readImagePasteTarget: return "read_image_paste_target"
    case .readKeypadEnter: return "read_keypad_enter"
    case .prepareImagePaste: return "prepare_image_paste"
    case .pasteImage: return "paste_image"
    case .hidePane: return "hide_pane"
    case .showPane: return "show_pane"
    case .showHelpers: return "show_helpers"
    case .hideHelpers: return "hide_helpers"
    case .adoptHelpers: return "adopt_helpers"
    case .quietPane: return "quiet_pane"
    case .paneCompaction: return "pane_compaction"
    case .setPanePluginSettings: return "set_pane_plugin_settings"
    case .removeFromTab: return "remove_from_tab"
    case .renameTab: return "rename_tab"
    case .closeTab: return "close_tab"
    case .hideTab: return "hide_tab"
    case .openCanvas: return "open_canvas"
    case .openURL: return "open_url"
    case .writeCanvas: return "write_canvas"
    case .readCanvas: return "read_canvas"
    case .emitCanvas: return "emit_canvas"
    case .screenshotCanvas: return "screenshot_canvas"
    case .canvasScreenshotTaken: return "canvas_screenshot_taken"
    case .scrollCanvas: return "scroll_canvas"
    case .canvasScrollAnswered: return "canvas_scroll_answered"
    case .screenshotWindow: return "screenshot_window"
    case .windowScreenshotTaken: return "window_screenshot_taken"
    case .sendInput: return "send_input"
    case .inputAnswered: return "input_answered"
    case .canvasPage: return "canvas_page"
    case .canvasBridgeCall: return "canvas_bridge_call"
    case .reportCanvasScriptErrors: return "report_canvas_script_errors"
    case .canvasNavigate: return "canvas_navigate"
    case .canvasForward: return "canvas_forward"
    case .copyMode: return "copy_mode"
    case .copyModeStep: return "copy_mode_step"
    case .setTabColor: return "set_tab_color"
    case .setPaneColor: return "set_pane_color"
    case .endNumberedChord: return "end_numbered_chord"
    case .quitting: return "quitting"
    case nil: return "(none)"
    }
  }

  /// What the app does when the core asks for a window: one somebody closed, onto one of its
  /// tabs, or a new one somebody outside the app asked for. Set by the app at launch.
  @MainActor public static var openWindowAsked: ((WindowAsked) -> Void)?

  /// The human's groups as the core last listed them, about the whole app rather than one
  /// window: kept so a window opened later starts with them.
  @MainActor public private(set) static var messageGroups: [SidebarModel.MessageGroup] = []

  /// A window the core asked for (`ReopenWindow`).
  public struct WindowAsked: Equatable, Sendable {
    /// The window by name, or empty for the most recently closed one - unless `fresh`.
    public let name: String
    /// A pane's name or a tab's, to go to once it is open.
    public let show: String
    /// A new window onto tabs of its own.
    public let fresh: Bool
    /// Any window will do: the one in front comes forward, and one opens only when none is open.
    public let any: Bool
    /// For a fresh window: the machine its first tab is asked of, and a tab to open onto instead.
    public let daemon: String
    public let tab: String
    /// Where a person put it, or nil for wherever the core says.
    public let frame: CGRect?

    public init(
      name: String, show: String, fresh: Bool, any: Bool = false, daemon: String = "",
      tab: String = "", frame: CGRect? = nil
    ) {
      self.name = name
      self.show = show
      self.fresh = fresh
      self.any = any
      self.daemon = daemon
      self.tab = tab
      self.frame = frame
    }
  }

  /// The window an event about one window is for: the one it names, or the window in front when
  /// it names none, which only a core that predates naming them sends.
  @MainActor private static func window(for event: Zeno_Event) -> ShellWindow? {
    event.window.isEmpty ? Windows.inFront ?? Windows.all.last : Windows.named(event.window)
  }

  /// The windows an event is for: the one it names, or every window when it names none, which is
  /// how the core sends what every window shows alike - an agent's state, the appearance.
  @MainActor private static func windows(for event: Zeno_Event) -> [ShellWindow] {
    event.window.isEmpty ? Windows.all : Windows.named(event.window).map { [$0] } ?? []
  }

  /// What applying one event cost the main thread, for the line that records it.
  ///
  /// Two numbers because they answer different questions. `ms` is how long input and drawing
  /// waited; `cpu_ms` is the work itself, which stays true on a loaded machine where `ms` also
  /// counts the time the thread was not running.
  private struct ApplyCost {
    let wall = ContinuousClock.now
    let cpu = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)

    var fields: [String: String] {
      let elapsed = ContinuousClock.now - wall
      let ms =
        Double(elapsed.components.seconds) * 1000
        + Double(elapsed.components.attoseconds) / 1e15
      let cpuMs = Double(clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - cpu) / 1e6
      return ["ms": String(format: "%.2f", ms), "cpu_ms": String(format: "%.3f", cpuMs)]
    }
  }

  /// An event the core sent unasked, already back on the main thread.
  ///
  /// Annotated rather than merely called from a main-actor task, so that touching a view
  /// from here is checked rather than assumed. The hop happens in `coreEventArrived`.
  ///
  /// `pasteboard` is where a program's clipboard write lands, and is a parameter so a test can
  /// hand over one of its own rather than overwriting whatever the developer last copied.
  @MainActor static func deliver(_ event: Zeno_Event, pasteboard: NSPasteboard = .general) {
    switch event.payload {
    case .configRead(let read):
      configRead?(read.watchedConfigPaths)
    case .paneAnimationSettings(let settings):
      paneAnimationSettings = PaneAnimationSettings(settings)
      for case let window as PaneAnimatingWindow in Windows.all {
        window.apply(paneAnimationSettings)
      }
    case .quickTerminalChanged(let changed):
      QuickTerminalController.current?.apply(changed)
    case .quickTerminalSettings(let settings):
      QuickTerminalController.current?.apply(settings)
    case .globalHotkeySettings(let settings):
      GlobalHotkeys.shared.apply(
        quickTerminal: settings.hasQuickTerminal ? read(settings.quickTerminal) : nil,
        globalKeymap: settings.globalKeymap.map(read))
    case .paneTypeable(let typeable):
      info("pane.typeable", ["daemon": typeable.daemonID, "pane": typeable.paneID])
    case .paneStateChanged(let changed):
      let cost = ApplyCost()
      for window in windows(for: event) {
        window.apply(
          pane: PaneKey(daemon: changed.daemonID, pane: changed.paneID), agent: PaneAgent(changed))
      }
      // Debug rather than info: one per agent transition, which is the busiest thing here.
      debug("pane_state.received", cost.fields.merging(["state": changed.state]) { $1 })
    case .backendHealth(let backend):
      for window in windows(for: event) {
        window.apply(daemon: backend.daemonID, health: backend.state, detail: backend.detail)
        (window as? ZenoWindow)?.pluginActionsChanged()
      }
      if backend.state != "connected" {
        QuickTerminalController.current?.connectionLost(to: backend.daemonID)
      }
    case .pluginActionsChanged:
      for window in windows(for: event) {
        (window as? ZenoWindow)?.pluginActionsChanged()
      }
    case .viewChanged(let changed):
      // The shape is already in the log beside this line, written by the core when it
      // published. What is recorded here is that it crossed, and how many surfaces the window
      // was asked for - the part the core cannot see.
      //
      // After applying rather than before, so the line can say what applying cost: this is
      // main-thread time that input and drawing wait behind, once per publish.
      let contents = WindowContents(changed)
      let cost = ApplyCost()
      window(for: event)?.apply(contents)
      info(
        "view.received",
        cost.fields.merging(
          [
            "machines": String(contents.machines.count),
            "panes": String(contents.tree?.leaves.count ?? 0),
            "keyboard": contents.keyboard?.pane ?? "",
          ]
        ) { $1 })
    case .appearanceChanged(let changed):
      let appearance = read(changed.appearance)
      info(
        "appearance.received",
        [
          "divider": appearance.chrome.divider ?? "(platform)",
          "focus_ring": appearance.chrome.focusRing ?? "(accent)",
          "agents": appearance.chrome.agents.described,
          "context": appearance.chrome.describedContext,
        ])
      // Once for the app, since the renderer and the chrome colours are the app's, then each
      // window repaints what it draws with them.
      if let renderer = Renderer.current { applyTerminalAppearance(appearance, to: renderer) }
      adoptChrome(appearance)
      for window in windows(for: event) {
        window.apply(appearance: appearance)
      }
      QuickTerminalController.current?.recolor()
      // The family may have changed with everything else, and the answer to whether this
      // machine has it can only be looked up here.
      reportFontFamily(appearance.pane.fontFamily)
    case .bindingsChanged(let changed):
      let bindings = read(changed.bindings)
      info("bindings.received", ["actions": String(bindings.count)])
      // One menu bar for the app, aimed at whichever window is in front.
      AppMenu.install(target: KeyWindowActions.shared, bindings: bindings)
      BannerBoard.shared.take(bindings: bindings)
      SetupSheet.shared.apply(bindings: bindings)
      for window in windows(for: event) {
        window.apply(bindings: bindings)
      }
    case .rosterChanged(let changed):
      let roster = Roster(changed)
      let cost = ApplyCost()
      if let target = window(for: event) {
        target.apply(roster)
        EmptiedWindow.rosterArrived(for: target, roster: roster)
      }
      info(
        "roster.received",
        cost.fields.merging(
          [
            "panes": String(roster.panes.count),
            "on_screen": String(roster.panes.filter(\.onScreen).count),
          ]
        ) { $1 })
    case .paneFilesResolved(let resolved):
      FileLinks.apply(resolved)
    case .listSearched(let searched):
      ListFinds.apply(searched)
    case .paneFileFetched(let fetched):
      FileFetches.apply(fetched)
    case .copiesChanged(let changed):
      Copies.apply(
        changed.copies.map {
          RunningCopy(
            id: $0.id, title: $0.title, machine: $0.machine,
            progress: $0.hasProgress ? $0.progress : nil, stalled: $0.stalled,
            endsWithApp: $0.endsWithApp)
        })
    case .problemsChanged(let changed):
      let problems = changed.problems.map {
        Problem(
          key: $0.key, severity: Problem.Severity($0.severity), detail: $0.detail,
          remedy: $0.hasRemedy
            ? Problem.Remedy(title: $0.remedy.title, request: $0.remedy.request) : nil)
      }
      // Counted rather than quoted. The detail is already in the core's own warning beside
      // this line, and a run log that repeated every refusal twice would be harder to read
      // for no new fact.
      info(
        "problems.received",
        [
          "count": String(problems.count),
          "errors": String(problems.filter { $0.severity == .error }.count),
        ])
      for window in windows(for: event) {
        window.apply(problems: problems)
      }
    case .askingChanged(let changed):
      anythingAsking = changed.asking
    case .askingListChanged(let changed):
      window(for: event)?.apply(asking: changed.entries.map(AskingEntry.init))
    case .attentionChanged(let changed):
      // Straight on, because the decision was made before it crossed: the core holds the
      // unread set, knows what this window is showing, and holds the file's answer about
      // which states are worth interrupting for. Filtering here would be re-deriving it
      // from two halves the shell does not have.
      let pane = PaneKey(daemon: changed.daemonID, pane: changed.paneID)
      PaneNotifier.shared.apply(
        daemon: changed.daemonID, pane: changed.paneID, state: changed.state,
        label: changed.label, subtitle: changed.subtitle, noteTitle: changed.noteTitle,
        noteBody: changed.noteBody, group: changed.group, count: changed.count,
        from: changed.from, said: changed.said, helpersOf: changed.helpersOf,
        messageSeq: changed.messageSeq,
        failed: { Windows.all.contains { $0.agent(pane)?.commandFailed == true } })
    case .presentationChanged(let changed):
      let presentation = Presentation(
        sidebar: changed.sidebar, sidebarWidth: CGFloat(changed.sidebarWidth),
        hiddenCollapsed: changed.hiddenCollapsed, needsYouFolded: changed.needsYouFolded)
      info(
        "presentation.received",
        [
          "sidebar": String(presentation.sidebar), "width": String(changed.sidebarWidth),
          "hidden_collapsed": String(changed.hiddenCollapsed),
        ])
      window(for: event)?.apply(presentation: presentation)
    case .imagePasteChanged(let changed):
      window(for: event)?.apply(
        pane: PaneKey(daemon: changed.daemonID, pane: changed.paneID),
        imagePasting: changed.pasting, error: changed.error)
    case .fileDropChanged(let changed):
      Copies.dropChanged(copying: changed.copying)
      window(for: event)?.apply(
        pane: PaneKey(daemon: changed.daemonID, pane: changed.paneID),
        fileCopying: changed.copying, error: changed.error)
    case .fileDropRefused(let refused):
      window(for: event)?.refuseDrop(refused.error)
    case .paneLinkOpened(let opened):
      window(for: event)?.openForwarded(link: opened.url, error: opened.error)
    case .pasteHeld(let held):
      // The kind and the size, never the text: it is somebody's clipboard.
      info(
        "paste.held",
        ["daemon": held.daemonID, "pane": held.paneID, "bytes": String(held.text.utf8.count)])
      // Asked in the window listing the pane, which is the one it was pasted in.
      let pane = PaneKey(daemon: held.daemonID, pane: held.paneID)
      let paste = HeldPaste(pane: pane, text: held.text)
      if QuickTerminalController.current?.hold(paste) == true { break }
      guard
        let window = Windows.all.first(where: { $0.lists(pane) }) ?? Windows.inFront
          ?? Windows.all.last
      else {
        warn(
          "paste.held.unasked",
          [
            "pane": held.paneID,
            "impact": "the paste was not sent and nobody was asked about it, so it is gone; "
              + "pasting again asks again",
            "check": "whether this window was closing when the daemon answered",
          ])
        break
      }
      window.hold(paste)
    case .clipboardWrite(let write):
      // No check here: the core sends this only when `clipboard_write` allows it.
      pasteboard.clearContents()
      pasteboard.setString(write.text, forType: .string)
      // The size, never the text: a program writing the clipboard is often copying a secret.
      debug(
        "clipboard.written",
        ["daemon": write.daemonID, "pane": write.paneID, "bytes": String(write.text.utf8.count)])
    case .windowFrameChanged(let changed):
      guard changed.hasFrame, let window = window(for: event) as? PlacedWindow else { break }
      let rect = Displays.space.platform(
        NSRect(
          x: changed.frame.x, y: changed.frame.y, width: changed.frame.width,
          height: changed.frame.height))
      // A window that moved with nobody touching it is a thing people report, and this line
      // is the only record that the core asked for it.
      info(
        "window.frame.applied",
        [
          "window": event.window,
          "frame":
            "\(Int(rect.origin.x)),\(Int(rect.origin.y)) \(Int(rect.width))x\(Int(rect.height))",
          "full_screen": String(changed.fullScreen),
        ])
      window.place(at: rect, fullScreen: changed.fullScreen)
    case .workspaceChangeRefused(let refused):
      (window(for: event) as? WorkspaceRefusalWindow)?.workspaceChangeRefused(
        request: refused.request, reason: refused.reason)
    case .reopenWindow(let reopen):
      // Going to a tab a closed window holds is going to that window, and opening one is
      // starting an app.
      guard
        keyboardUnmoved(
          since: reopen.hasKeyboardUnlessMovedSince ? reopen.keyboardUnlessMovedSince : nil)
      else {
        info("window.reopen.outdated", ["window": reopen.name, "show": reopen.show])
        var notReopened = Zeno_Request()
        notReopened.notReopened.name = reopen.name
        notReopened.notReopened.keyboardUnlessMovedSince = reopen.keyboardUnlessMovedSince
        send(notReopened)
        break
      }
      info("window.reopen", ["window": reopen.name, "show": reopen.show])
      applyWindowChange(byWorkspace: reopen.byWorkspace) {
        openWindowAsked?(
          WindowAsked(
            name: reopen.name, show: reopen.show, fresh: reopen.fresh, any: reopen.any,
            daemon: reopen.daemon, tab: reopen.tab))
      }
    case .groupsChanged(let changed):
      messageGroups = changed.groups.map {
        SidebarModel.MessageGroup(
          daemon: $0.daemonID, group: $0.group, unread: Int($0.unread), toYou: Int($0.toYou),
          partnerPane: $0.hasPartnerPane
            ? PaneKey(daemon: $0.partnerPane.daemonID, pane: $0.partnerPane.paneID) : nil,
          memberPanes: $0.memberPanes.map { PaneKey(daemon: $0.daemonID, pane: $0.paneID) })
      }
      info("groups.received", ["count": String(messageGroups.count)])
      for window in windows(for: event) {
        window.apply(groups: messageGroups)
      }
    case .bannersChanged(let changed):
      BannerBoard.shared.apply(changed)
      info("banners.received", ["shown": String(changed.shown.count)])
    case .conversationChanged(let changed):
      let cost = ApplyCost()
      (window(for: event) as? ConversationWindow)?.apply(conversation: changed)
      info(
        "conversation.received",
        cost.fields.merging(["group": changed.group, "rows": String(changed.rows.count)]) { $1 })
    case .conversationMembersChanged(let changed):
      (window(for: event) as? ConversationWindow)?.apply(conversationMembers: changed)
    case .messageBoxChanged(let changed):
      (window(for: event) as? ConversationWindow)?.apply(messageBox: changed)
    case .shutWindow(let change):
      // `zeno window close`: closed as its close button closes it, so a window closing says
      // where it was and tells the core, whichever way it was asked.
      info("window.shut", ["window": event.window])
      let shut = window(for: event)
      applyWindowChange(byWorkspace: change.byWorkspace) { shut?.close() }
      // A close that did not happen - a sheet up in the window disables its close button - is
      // said, or the core would count this window as closing for good.
      if shut == nil || Windows.all.contains(where: { $0 === shut }) {
        stillOpen(window: event.window)
      }
    case .raiseWindow(let change):
      // Somebody went to one of this window's tabs from another window, or from a terminal. The
      // tab is already on screen; this is the window coming forward to show it.
      //
      // The deprecated call on purpose. macOS 14's `activate()` succeeds only when the active app
      // yields, and a terminal running `zeno tab focus` never does - so the tab changed inside
      // this window while it stayed behind. This one still forces it forward.
      guard
        keyboardUnmoved(
          since: change.hasKeyboardUnlessMovedSince ? change.keyboardUnlessMovedSince : nil)
      else {
        info("window.raise.outdated", ["window": event.window])
        break
      }
      info("window.raised", ["window": event.window])
      applyWindowChange(byWorkspace: change.byWorkspace) {
        NSApp.activate(ignoringOtherApps: true)
        window(for: event)?.raise()
      }
    case .paneQuestion(let asked):
      guard let prompt = PluginPrompt(asked.prompt) else { break }
      let pane = PaneKey(daemon: prompt.daemonID, pane: asked.paneID)
      if asked.inQuickTerminal {
        if QuickTerminalController.current?.ask(prompt, in: pane) == true { break }
      } else if let window = window(for: event) as? PaneQuestionWindow {
        window.ask(prompt, in: pane)
        break
      }
      // The window went while the question was on its way.
      answerPluginPrompt(prompt, .windowClosed) { _ in }
    case .paneQuestionWithdrawn(let withdrawn):
      for window in Windows.all {
        (window as? PaneQuestionWindow)?.withdrawQuestion(
          daemonID: withdrawn.daemonID, id: withdrawn.id)
      }
      QuickTerminalController.current?.withdrawQuestion(
        daemonID: withdrawn.daemonID, id: withdrawn.id)
    case .canvasChanged(let changed):
      let pane = PaneKey(daemon: changed.daemonID, pane: changed.paneID)
      if changed.reset { ZenoWindow.resetPendingCanvas(pane) }
      for window in windows(for: event) {
        (window as? CanvasWindow)?.apply(
          pane: pane, canvasRevision: changed.revision, reset: changed.reset)
      }
    case .canvasEvent(let sent):
      let pane = PaneKey(daemon: sent.daemonID, pane: sent.paneID)
      let received = CanvasPageEvent(
        revision: sent.revision, name: sent.name, dataJSON: sent.dataJson)
      ZenoWindow.deliverToPendingCanvas(pane, event: received)
      for window in windows(for: event) {
        (window as? CanvasWindow)?.deliver(canvas: pane, event: received)
      }
    case .canvasStepRequested(let asked):
      // The event names no window: the pane is drawn by one, and only it has a page to step.
      guard let step = CanvasStep(asked.step) else { break }
      let pane = PaneKey(daemon: asked.daemonID, pane: asked.paneID)
      for window in Windows.all {
        (window as? CanvasWindow)?.step(canvas: pane, step)
      }
    case .takeCanvasScreenshot(let asked):
      let pane = PaneKey(daemon: asked.daemonID, pane: asked.paneID)
      Task { @MainActor in
        let taken = await askShownCanvas(pane) {
          try await $0.screenshot(fullPage: asked.fullPage)
        }
        canvasScreenshotTaken(asked: asked.asked, taken)
      }
    case .scrollCanvasPage(let asked):
      let pane = PaneKey(daemon: asked.daemonID, pane: asked.paneID)
      Task { @MainActor in
        let scrolled = await askShownCanvas(pane) { canvas in
          guard let target = CanvasScrollTarget(asked.target) else {
            throw CanvasRefusal(reason: "the ask did not say where to scroll")
          }
          return try await canvas.scroll(to: target)
        }
        canvasScrollAnswered(asked: asked.asked, scrolled)
      }
    case .takeWindowScreenshot(let asked):
      let window = Windows.named(event.window)?.platformWindow
      Task { @MainActor in
        let taken: Result<WindowScreenshot, WindowScreenshotRefusal>
        if let window {
          do {
            taken = .success(try await WindowPicture.take(of: window))
          } catch let refusal as WindowScreenshotRefusal {
            taken = .failure(refusal)
          } catch {
            taken = .failure(WindowScreenshotRefusal(reason: error.localizedDescription))
          }
        } else {
          taken = .failure(WindowScreenshotRefusal(reason: "no window \(event.window) is open"))
        }
        windowScreenshotTaken(asked: asked.asked, taken)
      }
    case .giveInput(let asked):
      let window = Windows.named(event.window)?.platformWindow
      Task { @MainActor in
        inputAnswered(
          asked: asked.asked,
          Result { () throws(InputRefusal) in
            guard let window else {
              throw InputRefusal(reason: "no window \(event.window) is open")
            }
            return try SyntheticInput.give(
              asked.input.input, to: window, named: asked.windowNamed)
          })
      }
    case .copyModeRequested(let asked):
      let pane = PaneKey(daemon: asked.daemonID, pane: asked.paneID)
      for window in Windows.all {
        (window as? CopyModeWindow)?.toggleCopyMode(pane: pane)
      }
    case .canvasForwarded(let forwarded):
      let pane = PaneKey(daemon: forwarded.daemonID, pane: forwarded.paneID)
      for window in Windows.all {
        (window as? CanvasWindow)?.forwarded(
          canvas: pane, pageID: forwarded.pageID, asked: forwarded.logicalURL,
          reached: forwarded.url, error: forwarded.error)
      }
    case .openURLRequested(let asked):
      let isVisible: (ShellWindow) -> Bool = {
        $0.platformWindow.isVisible && !$0.platformWindow.isMiniaturized
      }
      let preferred = window(for: event)
      let target =
        (preferred.flatMap { isVisible($0) ? $0 as? OpenUrlWindow : nil })
        ?? (Windows.inFront.flatMap { isVisible($0) ? $0 as? OpenUrlWindow : nil })
        ?? Windows.all.first(where: { isVisible($0) && $0 is OpenUrlWindow }).flatMap {
          $0 as? OpenUrlWindow
        }
        ?? (preferred as? OpenUrlWindow)
        ?? (Windows.all.last as? OpenUrlWindow)
      guard let target else {
        warn(
          "open_url.no_window",
          [
            "daemon": asked.daemonID,
            "pane": asked.paneID,
            "origin": asked.origin,
            "impact": "no browser was opened because no Zeno window is open",
          ])
        break
      }
      target.open(programUrl: asked)
    case .overlaysChanged(let changed):
      (window(for: event) as? OverlayWindow)?.apply(overlays: changed)
      info(
        "overlays.received",
        ["revision": String(changed.revision), "cards": String(changed.cards.count)])
    case .overlaySubmissionChanged(let changed):
      (window(for: event) as? OverlayWindow)?.apply(submission: changed)
      info("overlays.submission", ["card": changed.card, "state": "\(changed.state)"])
    case .overlayButtonRefused(let refused):
      (window(for: event) as? OverlayWindow)?.apply(buttonRefused: refused)
      info(
        "overlays.button_refused",
        ["card": refused.card, "generation": String(refused.generation), "reason": refused.reason])
    case nil:
      break
    }
  }
}

/// The C callback, at file scope because `@convention(c)` needs a function that captures
/// nothing.
///
/// Called from whichever core thread noticed - never the main thread - so the bytes are
/// copied here, while they are still valid, and everything else happens after the hop.
/// Nothing in this function may touch AppKit.
private func coreEventArrived(_ bytes: UnsafePointer<UInt8>?, _ length: Int) {
  guard let bytes, length > 0 else { return }
  let copied = Data(bytes: bytes, count: length)
  guard let event = try? Zeno_Event(serializedBytes: copied) else { return }
  guard case .viewChanged = event.payload else {
    switch event.payload {
    case .conversationChanged, .conversationMembersChanged, .messageBoxChanged:
      views.preserve(for: event.window)
    default: break
    }
    DispatchQueue.main.async { Core.deliver(event) }
    return
  }
  // Skipped where it stands rather than moved up to the newest, so every other event keeps its
  // place between the views it arrived between.
  let view = views.next(for: event.window)
  DispatchQueue.main.async {
    guard view.shouldApply else {
      Core.debug("view.skipped", ["why": "a newer view arrived before this one was applied"])
      return
    }
    Core.deliver(event)
  }
}

/// Every view the core has sent, so a main thread that fell behind applies only each window's
/// newest.
private let views = ViewSequence()

extension Core.PluginPrompt {
  /// Nil for a kind of question this version cannot show.
  init?(_ prompt: Zeno_PluginPrompt) {
    switch prompt.asks {
    case .pick(let pick): asks = .pick(pick)
    case .input(let input): asks = .input(placeholder: input.placeholder)
    case .confirm(let confirm): asks = .confirm(confirm)
    case nil: return nil
    }
    daemonID = prompt.daemonID
    id = prompt.id
    plugin = prompt.plugin
    title = prompt.title
  }
}
