import AppKit
import GhosttyKit
import os

/// The renderer seam: everything libghostty-shaped lives behind this module.
///
/// The contract is deliberately small - stand up a runtime, put a surface in a view,
/// tell it when things change. `architecture.md` names the eventual shape (create a
/// surface in a region, run a pane channel into it, resize it, read its grid). This is
/// the first slice of it, and enough to prove the embedding API drives from outside
/// ghostty's own app.
public enum RendererError: Error {
  case initFailed(Int32)
  case appCreationFailed
  case surfaceCreationFailed
}

// libghostty's runtime callbacks arrive on its own threads - the renderer thread, the IO
// thread - so they must be genuinely non-isolated. Written as closures inside the
// @MainActor class below they would inherit its isolation, and Swift would compile in an
// executor check that aborts the process the first time libghostty calls one from a
// thread that is not main. That failure looks like a libghostty crash and is not one.
// File scope keeps them nonisolated, which is what @convention(c) needs anyway.

private func rendererWakeup(_ userdata: UnsafeMutableRawPointer?) {
  Task { @MainActor in Renderer.current?.tick() }
}

private let linkRulesRevision = OSAllocatedUnfairLock(initialState: UInt64(0))
private let staleLinkClickToken = OSAllocatedUnfairLock<UInt?>(initialState: nil)
private let copyModeScrollbarTokens = OSAllocatedUnfairLock<Set<UInt>>(initialState: [])

/// Takes the actions Zeno's find bar, links and pointer are built on, and declines the rest.
///
/// The counts are what the bar draws. Starting and ending a search are claimed without doing
/// anything, because Zeno's own bar is what starts and ends one - a surface never opens
/// Ghostty's. A link is claimed and handed to the surface it was clicked in, which is the one
/// place that knows which machine the pane is on. The pointer's shape and the link under it are
/// handed to their surface too, which is how a link shows it can be clicked before it is, and so
/// is whether to hide the pointer, which libghostty asks for while somebody types.
/// Everything else arrives with the feature that consumes it.
private func rendererAction(
  _ app: ghostty_app_t, _ target: ghostty_target_s, _ action: ghostty_action_s
) -> Bool {
  switch action.tag {
  case GHOSTTY_ACTION_START_SEARCH, GHOSTTY_ACTION_END_SEARCH:
    return true
  case GHOSTTY_ACTION_SEARCH_TOTAL:
    let total = action.action.search_total.total
    report(.total(total >= 0 ? Int(total) : nil), to: target)
    return true
  case GHOSTTY_ACTION_SEARCH_SELECTED:
    let selected = action.action.search_selected.selected
    report(.selected(selected >= 0 ? Int(selected) : nil), to: target)
    return true
  case GHOSTTY_ACTION_OPEN_URL:
    // Copied here, on libghostty's thread: the bytes are only libghostty's until this returns.
    let open = action.action.open_url
    let targetToken = token(of: target)
    if let targetToken, staleLinkClickToken.withLock({ $0 == targetToken }) {
      return true
    }
    if open.kind == GHOSTTY_ACTION_OPEN_URL_KIND_CUSTOM {
      if let targetToken, let match = open.custom_link {
        reportCustomLink(CustomLinkMatch(match.pointee), hover: false, token: targetToken)
      }
      return true
    }
    let url = String(
      decoding: UnsafeRawBufferPointer(start: open.url, count: Int(open.len)), as: UTF8.self)
    let kind: OpenedLink.Kind = open.kind == GHOSTTY_ACTION_OPEN_URL_KIND_OSC8 ? .hyperlink : .text
    guard let targetToken else { return false }
    Task { @MainActor in Surface.report(OpenedLink(kind: kind, url: url), token: targetToken) }
    return true
  case GHOSTTY_ACTION_MOUSE_SHAPE:
    guard let shape = PointerShape(action.action.mouse_shape),
      let token = token(of: target)
    else { return false }
    Task { @MainActor in Surface.report(shape, token: token) }
    return true
  case GHOSTTY_ACTION_MOUSE_OVER_LINK:
    // Copied here, as for OPEN_URL. Empty is the pointer leaving a link.
    let over = action.action.mouse_over_link
    guard let token = token(of: target) else { return false }
    if let match = over.custom_link {
      reportCustomLink(CustomLinkMatch(match.pointee), hover: true, token: token)
      return true
    }
    let url = String(
      decoding: UnsafeRawBufferPointer(start: over.url, count: Int(over.len)), as: UTF8.self)
    Task { @MainActor in Surface.reportHover(url.isEmpty ? nil : url, token: token) }
    return true
  case GHOSTTY_ACTION_MOUSE_VISIBILITY:
    let visibility = action.action.mouse_visibility
    guard visibility == GHOSTTY_MOUSE_VISIBLE || visibility == GHOSTTY_MOUSE_HIDDEN,
      let token = token(of: target)
    else { return false }
    let visible = visibility == GHOSTTY_MOUSE_VISIBLE
    Task { @MainActor in Surface.reportPointerVisibility(visible, token: token) }
    return true
  case GHOSTTY_ACTION_SCROLLBAR:
    guard let token = token(of: target),
      copyModeScrollbarTokens.withLock({ $0.contains(token) })
    else { return false }
    Task { @MainActor in Surface.reportCopyModeScrollbar(token: token) }
    return true
  default:
    return false
  }
}

private func reportCustomLink(_ match: CustomLinkMatch, hover: Bool, token: UInt) {
  let revision = linkRulesRevision.withLock { $0 }
  Task { @MainActor in
    // The index refers to the list that was active when Ghostty matched the link.
    guard linkRulesRevision.withLock({ $0 }) == revision else { return }
    if hover {
      Surface.reportCustomLinkHover(match, revision: revision, token: token)
    } else {
      Surface.reportCustomLinkClick(match, revision: revision, token: token)
    }
  }
}

/// The token a surface was created with, for an action aimed at one.
private func token(of target: ghostty_target_s) -> UInt? {
  guard target.tag == GHOSTTY_TARGET_SURFACE, let surface = target.target.surface else {
    return nil
  }
  return UInt(bitPattern: ghostty_surface_userdata(surface))
}

/// Hands a search's news to the surface it is about, on the main actor.
///
/// By the token the surface was created with, for the reason `rendererCloseSurface` uses it: this
/// arrives on libghostty's thread, and the surface may be freed by the time the hop lands.
private func report(_ search: SearchReport, to target: ghostty_target_s) {
  guard target.tag == GHOSTTY_TARGET_SURFACE, let surface = target.target.surface else { return }
  let token = UInt(bitPattern: ghostty_surface_userdata(surface))
  Task { @MainActor in Surface.report(search, token: token) }
}

/// Every clipboard read is refused: Zeno's config denies them, and a pane's clipboard goes
/// through the daemon rather than through a surface. Refused by name, because the result's
/// zero, which a `false` used to be, now means a read was started, and libghostty would hold
/// the request open waiting for an answer that never comes. A program turning on paste events
/// (mode 5522) asks this for the clipboard's types, and is refused the same way.
private func rendererReadClipboard(
  _ userdata: UnsafeMutableRawPointer?, _ location: ghostty_clipboard_e,
  _ state: UnsafeMutableRawPointer, _ mimes: UnsafePointer<UnsafePointer<CChar>>,
  _ mimeCount: Int, _ list: Bool
) -> ghostty_clipboard_read_result_e { GHOSTTY_CLIPBOARD_READ_UNSUPPORTED }

private func rendererConfirmReadClipboard(
  _ userdata: UnsafeMutableRawPointer?, _ confirm: UnsafePointer<ghostty_clipboard_confirm_s>,
  _ state: UnsafeMutableRawPointer, _ request: ghostty_clipboard_request_e
) {}

private func rendererWriteClipboard(
  _ userdata: UnsafeMutableRawPointer?, _ location: ghostty_clipboard_e,
  _ content: UnsafePointer<ghostty_clipboard_content_s>, _ len: Int, _ confirm: Bool
) {}

/// The surface's command has exited, which for Zeno means the pane's bridge is gone.
///
/// Worth having rather than declining, because a surface whose process ended keeps rendering
/// the last thing it painted - libghostty's own "press any key to close the window" screen,
/// among others - and nothing else in the app can tell that apart from a live pane. Every
/// keystroke after this reaches a channel with nobody on the other end.
///
/// `userdata` is the token the surface was created with, resolved on the main actor rather
/// than dereferenced here: this arrives on libghostty's thread, and a pointer to a Surface
/// that has since been freed is exactly the crash this indirection avoids.
private func rendererCloseSurface(_ userdata: UnsafeMutableRawPointer?, _ processAlive: Bool) {
  let token = UInt(bitPattern: userdata)
  Task { @MainActor in Surface.reportExit(token: token, processAlive: processAlive) }
}

/// A surface freed with `ghostty_surface_free_detached` has stopped its threads and released
/// its memory. libghostty finishes a free on the main queue, because tearing down a renderer
/// stops a display link, which is only safe there; a free that ever arrived elsewhere is moved
/// there rather than trusted.
///
/// `userdata` is the `SurfaceBeingFreed`, retained for the trip.
private func rendererSurfaceFreed(_ userdata: UnsafeMutableRawPointer?) {
  guard let userdata else { return }
  let frees = Unmanaged<SurfaceBeingFreed>.fromOpaque(userdata).takeRetainedValue().frees
  guard Thread.isMainThread else {
    DispatchQueue.main.async { MainActor.assumeIsolated { frees.ended(onMainThread: false) } }
    return
  }
  MainActor.assumeIsolated { frees.ended(onMainThread: true) }
}

/// The command a surface runs, as the C string libghostty was given.
///
/// libghostty keeps the pointer rather than a copy, and reads it on the surface's own thread after
/// `ghostty_surface_new` has returned, so it has to live as long as the surface does.
final class SurfaceCommand: Sendable {
  nonisolated(unsafe) let text: UnsafeMutablePointer<CChar>

  init(_ command: String) { text = strdup(command) }

  deinit { free(text) }
}

/// What must outlive a surface until its free has finished.
private final class SurfaceBeingFreed: Sendable {
  let frees: SurfaceFrees
  private let command: SurfaceCommand?

  init(frees: SurfaceFrees, command: SurfaceCommand?) {
    self.frees = frees
    self.command = command
  }
}

/// Surfaces freed and still finishing, and what happens to the app once they have.
///
/// A freed surface's threads stop on a thread of their own and push to the app's mailbox until
/// they do, so the app has to outlive them and keep being ticked. When the renderer goes while
/// frees are in flight, it hands the app over here instead of waiting for them: its deinit may
/// itself be running in a main-queue job, and the completions it would wait for are main-queue
/// jobs queued behind it. Every in-flight free retains this object, so it lives exactly as long
/// as it is needed.
@MainActor
final class SurfaceFrees {
  /// How many freed surfaces have not finished.
  private(set) var inFlight = 0
  /// Whether every free so far finished on the main thread, as libghostty promises.
  private(set) var endedOnMainThread = true

  private var handedOver: (tick: @MainActor () -> Void, release: @MainActor () -> Void)?
  private var ticker: DispatchSourceTimer?

  func began() { inFlight += 1 }

  func ended(onMainThread: Bool) {
    inFlight -= 1
    endedOnMainThread = endedOnMainThread && onMainThread
    if inFlight == 0 { releaseHandedOver() }
  }

  /// Takes over the app from a renderer that is going away: `release` now if no free is in
  /// flight, and otherwise `tick` until the last one ends and `release` then. Never waits.
  func release(
    ticking tick: @escaping @MainActor () -> Void, then release: @escaping @MainActor () -> Void
  ) {
    guard inFlight > 0 else {
      release()
      return
    }
    handedOver = (tick, release)
    // The wakeups libghostty sends reach `Renderer.current`, which is no longer this app, so it
    // is ticked on a timer instead: often enough that a thread blocked on a full mailbox is let
    // go promptly, and only while a free is in flight.
    let timer = DispatchSource.makeTimerSource(queue: .main)
    timer.schedule(deadline: .now(), repeating: .milliseconds(5))
    timer.setEventHandler { [self] in
      MainActor.assumeIsolated { handedOver?.tick() }
    }
    timer.resume()
    ticker = timer
  }

  private func releaseHandedOver() {
    guard let handedOver else { return }
    self.handedOver = nil
    ticker?.cancel()
    ticker = nil
    handedOver.release()
  }
}

/// One libghostty runtime. Owns the app handle every surface hangs off.
///
/// libghostty calls back when it has work to do rather than being polled, so the host's
/// whole obligation is to forward that wakeup to the main queue.
@MainActor
public final class Renderer {
  private let app: ghostty_app_t
  /// Replaced when the config file is read again, and freed with the app.
  private var config: ghostty_config_t
  /// What a surface made now is padded by, in points. Held beside the config because a
  /// surface keeps the padding it was made with, and the window has to measure a click from
  /// where that surface's text starts.
  private var padding: Double
  /// The size the configuration last asked for, or nil when it left that to libghostty.
  private var fontSize: Float?
  /// Where the derived config is written, kept so a reload writes to the same place.
  private let configPath: String
  private var customLinkPatterns: [String]

  /// Surfaces freed and still stopping their threads, which the app must outlive.
  private let frees = SurfaceFrees()

  /// Errors from loading the derived config or registering custom link rules.
  public private(set) var diagnostics: [String] = []
  public private(set) var linkRegistrationProblem: String?

  /// Stands up the runtime, painting panes the way `appearance` says.
  ///
  /// `configPath` is where the derived libghostty config is written, and is a path rather than
  /// a decision for the same reason every other path is: where a file goes is an OS question.
  /// It must be absolute - libghostty asserts that rather than refusing, so a relative one is
  /// undefined in a release build.
  public init(appearance: Appearance = Appearance(), configPath: String) throws {
    // A program name and nothing else. libghostty parses whatever argv it is handed as its own
    // configuration and as `+action` invocations, so Zeno's real arguments would be offered
    // to a parser with opinions about them - `zeno --pane w1:p1` has been reaching it all
    // along. argc 0 is not the fix: that exits the process before any error handling can say
    // why. Deliberately leaked, because libghostty keeps the pointer for the process's life.
    var argv: [UnsafeMutablePointer<CChar>?] = [strdup("zeno")]
    let rc = argv.withUnsafeMutableBufferPointer { arguments in
      ghostty_init(UInt(arguments.count), arguments.baseAddress!)
    }
    if rc != GHOSTTY_SUCCESS { throw RendererError.initFailed(rc) }

    guard let config = ghostty_config_new() else { throw RendererError.appCreationFailed }
    // Zeno's own appearance, translated. Nothing on disk belonging to another application is
    // read: there is no ghostty_config_load_default_files call here any more, so what a pane
    // looks like is decided by ~/.zeno/config.toml and nothing else.
    let lines = ghosttyConfiguration(appearance)
    if !lines.isEmpty, write(lines, to: configPath) {
      configPath.withCString { ghostty_config_load_file(config, $0) }
    }
    ghostty_config_finalize(config)
    let linkError =
      appearance.customLinkPatterns.isEmpty
      ? nil
      : registerCustomLinkPatterns(
        appearance.customLinkPatterns, labels: appearance.customLinkLabels, in: config)
    self.config = config
    self.configPath = configPath
    self.customLinkPatterns = linkError == nil ? appearance.customLinkPatterns : []
    self.padding = surfacePadding(appearance)
    self.fontSize = appearance.fontSize
    self.diagnostics = Renderer.complaints(about: config)
    self.linkRegistrationProblem = linkError
    if let linkError { diagnostics.append(linkError) }

    // Six callbacks, and a spike owes real answers to none of them.
    var runtime = ghostty_runtime_config_s(
      userdata: nil,
      supports_selection_clipboard: false,
      wakeup_cb: rendererWakeup,
      action_cb: rendererAction,
      read_clipboard_cb: rendererReadClipboard,
      confirm_read_clipboard_cb: rendererConfirmReadClipboard,
      write_clipboard_cb: rendererWriteClipboard,
      close_surface_cb: rendererCloseSurface
    )

    guard let app = ghostty_app_new(&runtime, config) else {
      ghostty_config_free(config)
      throw RendererError.appCreationFailed
    }
    self.app = app
  }

  // Isolated because both handles are main-actor state: libghostty is not thread-safe,
  // and freeing them off the main actor is exactly the kind of teardown crash that only
  // shows up on quit.
  //
  // Not while a freed surface is still finishing: it reaches the app until it has, so the app
  // goes to `frees`, which keeps ticking it and frees it after the last one. Waiting here
  // instead cannot work, since the frees finish on the main queue and this may be running in a
  // job on it. Unreachable today, because `current` holds the one renderer for the life of the
  // process, so this is here for whatever frees one first.
  isolated deinit {
    let app = app
    let config = config
    frees.release(
      ticking: { ghostty_app_tick(app) },
      then: {
        ghostty_app_free(app)
        ghostty_config_free(config)
      })
  }

  /// The one runtime this process has. libghostty's wakeup callback carries userdata,
  /// but tying it back through an `Unmanaged` pointer buys nothing while exactly one
  /// runtime exists, and costs a retain cycle to get wrong.
  public static var current: Renderer?

  /// What libghostty said about a config it was handed.
  ///
  /// Nothing here is fatal to it: an unknown key and an unparseable value each append one of
  /// these and leave the rest of the file applied.
  private static func complaints(about config: ghostty_config_t) -> [String] {
    (0..<ghostty_config_diagnostics_count(config)).map { at in
      String(cString: ghostty_config_get_diagnostic(config, at).message)
    }
  }

  fileprivate func tick() {
    ghostty_app_tick(app)
  }

  /// How many freed surfaces have not finished.
  public var freesInFlight: Int { frees.inFlight }

  /// Whether every surface freed so far finished on the main thread.
  public var freesEndedOnMainThread: Bool { frees.endedOnMainThread }

  public func setFocus(_ focused: Bool) {
    ghostty_app_set_focus(app, focused)
  }

  /// Repaints every surface from an appearance that has just been read again.
  ///
  /// The same file-and-load path a launch takes, handed to `ghostty_app_update_config`, which pushes it
  /// to every surface. Colours, cursor, font size and the wheel's multiplier take effect
  /// immediately; padding and scrollback are documented as reaching new surfaces only.
  ///
  /// Returns whether the new config took effect in full. The app can keep its accepted
  /// link rules while updating the rest of the terminal appearance.
  @discardableResult
  public func apply(
    appearance: Appearance, keepingLinkRulesOnFailure: Bool = false,
    linkRuleTargetsChanged: Bool = false
  ) -> Bool {
    let lines = ghosttyConfiguration(appearance)
    linkRegistrationProblem = nil
    guard let updated = ghostty_config_new() else { return false }
    if !lines.isEmpty, write(lines, to: configPath) {
      configPath.withCString { ghostty_config_load_file(updated, $0) }
    }
    ghostty_config_finalize(updated)
    diagnostics = Renderer.complaints(about: updated)
    var patterns = appearance.customLinkPatterns
    if !patterns.isEmpty,
      let message = registerCustomLinkPatterns(
        patterns, labels: appearance.customLinkLabels, in: updated)
    {
      linkRegistrationProblem = message
      diagnostics.append(message)
      guard keepingLinkRulesOnFailure,
        registerCustomLinkPatterns(customLinkPatterns, in: updated) == nil
      else {
        ghostty_config_free(updated)
        return false
      }
      patterns = customLinkPatterns
    }

    let rulesChanged =
      customLinkPatterns != patterns || (linkRegistrationProblem == nil && linkRuleTargetsChanged)
    if rulesChanged {
      linkRulesRevision.withLock { $0 &+= 1 }
      Surface.clearCustomLinkHovers()
    }
    ghostty_app_update_config(app, updated)
    customLinkPatterns = patterns
    ghostty_config_free(config)
    config = updated
    padding = surfacePadding(appearance)
    if appearance.fontSize != fontSize {
      fontSize = appearance.fontSize
      Surface.reapplyFontSizeOffsets()
    }
    if rulesChanged {
      // Once the caller is done, because it keeps what each rule opens and has not replaced it yet.
      Task { @MainActor in Surface.reportLinkRulesChanged() }
    }
    return linkRegistrationProblem == nil
  }

  /// The colors a pane is painted with now: what the config file set, or libghostty's own default
  /// for whichever of the two it left out.
  ///
  /// Chrome that sits beside a pane -
  /// headers, the conversation - takes its colors from these so that it follows the terminal, and
  /// the appearance Zeno holds only knows what the file said, which for a config that sets
  /// neither is nothing at all.
  public func terminalColors() -> TerminalColors? {
    ZenoRenderer.terminalColors(of: config)
  }

  public func terminalHues() -> [String] {
    ZenoRenderer.terminalHues(of: config)
  }

  /// Creates a surface that renders into `view`, running `command`.
  ///
  /// The command is the only way bytes reach a surface - libghostty exposes no way to
  /// feed one directly (see docs/observations/libghostty-9f9b8d1d.md section 2), which
  /// is why the pane bridge is a subprocess rather than a function call.
  public func makeSurface(in view: NSView, command: String?) throws -> Surface {
    var config = ghostty_surface_config_new()
    let token = Surface.nextToken()
    // A token rather than a pointer to the Surface, which does not exist yet and would
    // outlive nothing if it did: libghostty hands this back on its own thread, after the
    // surface may already have been freed.
    config.userdata = UnsafeMutableRawPointer(bitPattern: token)
    config.platform_tag = GHOSTTY_PLATFORM_MACOS
    config.platform = ghostty_platform_u(
      macos: ghostty_platform_macos_s(nsview: Unmanaged.passUnretained(view).toOpaque()))
    let scale = view.window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor
    config.scale_factor = Double(scale ?? 2)
    // Zero means "no per-surface override", so the size comes from the config the app was built
    // with - which is Zeno's, translated. This is the knob a per-pane font size would use,
    // and Zeno has no per-pane font size on purpose: a grid you read at a glance wants one.
    config.font_size = 0

    let held = command.map(SurfaceCommand.init)
    config.command = held.map { UnsafePointer($0.text) }

    guard let surface = ghostty_surface_new(app, &config) else {
      throw RendererError.surfaceCreationFailed
    }
    return Surface(surface, token: token, padding: padding, frees: frees, command: held)
  }
}

/// One rendered pane. Disposable: it owns no truth, and closing it touches no session.
@MainActor
public final class Surface {
  let surface: ghostty_surface_t
  private let token: UInt

  /// Where this surface's free is counted until it has finished.
  private let frees: SurfaceFrees
  let command: SurfaceCommand?

  /// Called when the command this surface is running exits.
  ///
  /// Its argument is whether a process is somehow still alive, which libghostty reports and
  /// Zeno has no use for beyond putting it in the log: either way this pane is not one
  /// anybody can type into any more.
  public var onProcessExited: (@MainActor (Bool) -> Void)?

  /// Called when a search this surface is running has counted its matches or moved to one.
  public var onSearch: (@MainActor (SearchReport) -> Void)?

  /// Called when somebody cmd-clicks a link in this surface, asking for it to be opened.
  ///
  /// Only reported: whether to open it, and with what, is the shell's to decide, because a link
  /// is text a program printed and may point anywhere.
  public var onOpenLink: (@MainActor (OpenedLink) -> Void)?

  public var onCustomLinkClick: (@MainActor (CustomLinkMatch) -> Void)?
  /// Nil when the pointer leaves a custom link.
  public var onCustomLinkHover: (@MainActor (CustomLinkMatch?) -> Void)?
  /// Called when the custom link rules have been replaced, so what is under the pointer may have
  /// become a link, stopped being one, or open something else.
  public var onLinkRulesChanged: (@MainActor () -> Void)?
  private var customLinkHoverRevision: UInt64?
  private var pressedLinkRevision: UInt64?
  public var linkRuleRevision: UInt64 { linkRulesRevision.withLock { $0 } }

  /// Called when the pointer over this surface should change shape: a hand over a link that a
  /// click would open, an I-beam over text, or what the program asked for.
  public var onPointerShape: (@MainActor (PointerShape) -> Void)?

  /// Called with the link under the pointer as it arrives over one, and nil as it leaves.
  public var onHoverLink: (@MainActor (String?) -> Void)?

  /// Called with false when the pointer should hide because somebody typed, and true when it
  /// should show again. Only sent with `hidePointerWhileTyping` on.
  public var onPointerVisibility: (@MainActor (Bool) -> Void)?

  /// Called when the surface's viewport or scrollback row count moves while copy mode is active.
  /// Setting nil unregisters the surface so scrollbar events cost no main-actor hop outside copy mode.
  public var onCopyModeScrollbar: (@MainActor () -> Void)? {
    didSet {
      let subscribed = onCopyModeScrollbar != nil
      copyModeScrollbarTokens.withLock { tokens in
        if subscribed { tokens.insert(token) } else { tokens.remove(token) }
      }
    }
  }

  /// The offset this surface is already drawn at.
  ///
  /// Not a second home for the answer - the core owns it - but a memo of what was last pushed
  /// through, so that being told the same number again costs nothing. It has to be here rather
  /// than beside the pane: a surface is thrown away and built again when a bridge dies, and a
  /// fresh one starts at the size the configuration named, which is exactly zero.
  private var fontSizeOffset: Int32 = 0

  /// The space between the text and the surface's top and left edges, in points.
  public let padding: Double

  init(
    _ surface: ghostty_surface_t, token: UInt, padding: Double, frees: SurfaceFrees,
    command: SurfaceCommand?
  ) {
    self.surface = surface
    self.token = token
    self.padding = padding
    self.frees = frees
    self.command = command
    Surface.living[token] = Held(surface: self)
  }

  /// Freed without waiting for its threads, which is not a nicety: they can be waiting for this
  /// thread. They hand it messages through a mailbox of 64 that only a tick drains, and block
  /// when it is full, so a main thread that fell behind and then joined them waited on itself
  /// for good - one window, for three hours (docs/observations/libghostty-0fa3d577.md,
  /// section 15). They stop on a thread of their own while this one goes back to ticking, and
  /// the rest of the free comes back to this thread once they have.
  isolated deinit {
    copyModeScrollbarTokens.withLock { _ = $0.remove(token) }
    Surface.living.removeValue(forKey: token)
    frees.began()
    let freeing = SurfaceBeingFreed(frees: frees, command: command)
    ghostty_surface_free_detached(
      surface, rendererSurfaceFreed, Unmanaged.passRetained(freeing).toOpaque())
  }

  /// A way back to a surface somebody else owns.
  ///
  /// Weak, because a strong entry here would keep every pane ever opened alive for the life
  /// of the app - and worse, would stop the `deinit` that removes it from ever running.
  private struct Held {
    weak var surface: Surface?
  }

  // Surfaces that could still be told their process exited, by the token libghostty carries
  // for them.
  private static var living: [UInt: Held] = [:]
  private static var tokens: UInt = 0

  static func nextToken() -> UInt {
    // From one, because zero is what a null userdata reads as and the two must not collide.
    tokens += 1
    return tokens
  }

  static func reportExit(token: UInt, processAlive: Bool) {
    living[token]?.surface?.onProcessExited?(processAlive)
  }

  static func report(_ search: SearchReport, token: UInt) {
    living[token]?.surface?.onSearch?(search)
  }

  static func report(_ link: OpenedLink, token: UInt) {
    guard let surface = living[token]?.surface, !surface.hasStaleLinkHover else { return }
    surface.onOpenLink?(link)
  }

  static func report(_ shape: PointerShape, token: UInt) {
    living[token]?.surface?.onPointerShape?(shape)
  }

  static func reportHover(_ url: String?, token: UInt) {
    guard let surface = living[token]?.surface else { return }
    surface.customLinkHoverRevision = nil
    surface.onHoverLink?(url)
    surface.onCustomLinkHover?(nil)
  }

  static func reportCustomLinkHover(_ match: CustomLinkMatch, revision: UInt64, token: UInt) {
    guard let surface = living[token]?.surface else { return }
    surface.customLinkHoverRevision = revision
    surface.onHoverLink?(nil)
    surface.onCustomLinkHover?(match)
  }

  fileprivate static func clearCustomLinkHovers() {
    // Clear the preview but keep its revision until Ghostty reports a new hover.
    for entry in living.values {
      entry.surface?.onCustomLinkHover?(nil)
    }
  }

  /// Moves every surface sized by hand to its offset from the size now configured. libghostty keeps
  /// such a surface's size through a config update, and each reset reflows it.
  fileprivate static func reapplyFontSizeOffsets() {
    for case let surface? in living.values.map(\.surface) where surface.fontSizeOffset != 0 {
      let points = surface.fontSizeOffset
      surface.fontSizeOffset = 0
      surface.setFontSizeOffset(points)
    }
  }

  fileprivate static func reportLinkRulesChanged() {
    for entry in living.values { entry.surface?.onLinkRulesChanged?() }
  }

  private var hasStaleLinkHover: Bool {
    guard let customLinkHoverRevision else { return false }
    return linkRuleRevision != customLinkHoverRevision
  }

  static func reportCustomLinkClick(_ match: CustomLinkMatch, revision: UInt64, token: UInt) {
    guard let surface = living[token]?.surface,
      surface.customLinkHoverRevision == nil || surface.customLinkHoverRevision == revision
    else { return }
    surface.onCustomLinkClick?(match)
  }

  static func reportPointerVisibility(_ visible: Bool, token: UInt) {
    living[token]?.surface?.onPointerVisibility?(visible)
  }

  static func reportCopyModeScrollbar(token: UInt) {
    living[token]?.surface?.onCopyModeScrollbar?()
  }

  public func setSize(width: UInt32, height: UInt32) {
    ghostty_surface_set_size(surface, width, height)
  }

  /// How many backing pixels make a point on the screen this surface is drawn on now.
  ///
  /// The scale a surface was made with is the only one libghostty knows until it is told
  /// another, and it measures its cells in it: a surface made on a 2x display and sized on a 1x
  /// one draws a grid of half the columns and half the rows. One number for both axes, because
  /// AppKit's `backingScaleFactor` is one. Telling it the scale it already has costs nothing.
  public func setContentScale(_ scale: Double) {
    ghostty_surface_set_content_scale(surface, scale, scale)
  }

  public func setDisplayID(_ id: CGDirectDisplayID) {
    ghostty_surface_set_display_id(surface, id)
  }

  public func setFocus(_ focused: Bool) {
    ghostty_surface_set_focus(surface, focused)
  }

  public func setOcclusion(visible: Bool) {
    ghostty_surface_set_occlusion(surface, visible)
  }

  /// Sizes this pane's text, in points away from what the configuration asked for.
  ///
  /// An offset rather than a size, because the size it is offsetting from may be the renderer's
  /// own - `[font] size` is optional, and nothing outside this module knows what libghostty
  /// picked. Zero puts it back, which is what makes the reset action a reset rather than a
  /// number Zeno would have to remember.
  ///
  /// Driven by a binding action rather than by rebuilding a config, which is what the API
  /// offers for this and costs no file. The string never escapes this module.
  ///
  /// Reset first, always. libghostty's own actions are relative - `increase_font_size:2` adds
  /// two points to whatever is there - so setting an offset twice would double it.
  ///
  /// A number that has not moved does nothing at all, which is not an optimisation. The core
  /// publishes the whole view on every change and a view follows every agent transition, so
  /// this is called with the number already in force many times a second - and the reset above
  /// resizes the grid, so carrying it out each time would reflow every pane in the window
  /// whenever any agent blinked.
  ///
  /// Returns the actions the renderer would not carry out, which is empty in every ordinary
  /// case. These are named by string and nothing in the suite can check the names: validating
  /// one needs a live surface, which needs a GPU and a window. So the refusal is reported
  /// rather than discarded, and a pin bump that renamed an action shows up as a log line
  /// instead of as a chord that quietly does nothing.
  @discardableResult
  public func setFontSizeOffset(_ points: Int32) -> [String] {
    guard points != fontSizeOffset else { return [] }
    fontSizeOffset = points
    var refused = act("reset_font_size", [])
    if points > 0 { refused = act("increase_font_size:\(points)", refused) }
    if points < 0 { refused = act("decrease_font_size:\(-points)", refused) }
    return refused
  }

  /// Searches this pane's screen and history for a needle, replacing any search already
  /// running, and ends the search for nil.
  ///
  /// libghostty searches and marks by itself once told what to look for, on a thread of its
  /// own, and reports its counts through `onSearch`. An empty needle stops searching, which is
  /// what Ghostty's own app sends while its field is empty.
  ///
  /// Answers with the action the renderer would not carry out, and only for a needle. libghostty
  /// reports ending a search that was not running, and emptying one, as not performed, which is
  /// no failure - while a needle refused is the action renamed under a pin bump, and the search
  /// silently finding nothing.
  @discardableResult
  public func search(_ needle: String?) -> [String] {
    let refused = act(needle.map { "search:\($0)" } ?? "end_search", [])
    return needle?.isEmpty == false ? refused : []
  }

  /// Moves to the next match of the running search, or the previous one, scrolling to it.
  ///
  /// Nothing to report either way: libghostty answers a step with no search running as not
  /// performed, which is an ordinary state rather than a refusal.
  public func navigateSearch(next: Bool) {
    _ = act(next ? "navigate_search:next" : "navigate_search:previous", [])
  }

  /// Carries out one of Ghostty's own binding actions on this surface, and answers with it if
  /// libghostty did not.
  ///
  /// Not doing one is often ordinary - there is no prompt above the first one to jump to - so
  /// the caller logs it rather than warns.
  @discardableResult
  public func perform(_ action: SurfaceAction) -> [String] {
    act(action.ghosttyName, [])
  }

  private func act(_ action: String, _ refused: [String]) -> [String] {
    let carried = action.withCString {
      ghostty_surface_binding_action(surface, $0, UInt(strlen($0)))
    }
    return carried ? refused : refused + [action]
  }

  /// Sends committed text straight into the surface's own terminal.
  ///
  /// Zeno's panes are fed by a daemon whose VT holds the real terminal modes, so nothing
  /// that reaches a user's pane may be encoded here.
  public func sendText(_ text: String) {
    text.withCString { ghostty_surface_text(surface, $0, UInt(strlen($0))) }
  }

  /// Draws what an input method is composing at the pane's cursor, or clears it with nil.
  ///
  /// Drawn only: libghostty never writes a preedit to its terminal, so a composition that is
  /// abandoned reaches nobody, and what the method commits goes to the pane the way any typed
  /// text does.
  public func setPreedit(_ text: String?) {
    guard let text, !text.isEmpty else {
      ghostty_surface_preedit(surface, nil, 0)
      return
    }
    text.withCString { ghostty_surface_preedit(surface, $0, UInt(strlen($0))) }
  }

  /// The cell under the pane's cursor, where an input method puts its candidate window: in
  /// points from the surface's top left, with `y` at the cell's bottom edge, as libghostty
  /// answers.
  public var cursorCell: NSRect {
    var x = 0.0
    var y = 0.0
    var width = 0.0
    var height = 0.0
    ghostty_surface_ime_point(surface, &x, &y, &width, &height)
    return NSRect(x: x, y: y, width: width, height: height)
  }

  /// The pane's grid dimensions, which the daemon needs in cells rather than pixels.
  public var cellSize: (columns: UInt16, rows: UInt16) {
    let size = ghostty_surface_size(surface)
    return (size.columns, size.rows)
  }

  /// How big one cell is, in backing pixels.
  ///
  /// The core needs a cell's size to read a `resize_step` written in points, and only a live
  /// surface knows it: it is the font's own measurement and it moves whenever the text is
  /// resized. Reported in the unit libghostty answers in, on the same terms as `setSize` -
  /// whoever owns the view owns the scale factor, because that is where AppKit keeps it.
  ///
  /// `nil` before the surface has been sized, which the caller reports as "could not measure"
  /// rather than papering over with a guess.
  public var cellPixelSize: (width: UInt32, height: UInt32)? {
    let size = ghostty_surface_size(surface)
    guard size.cell_width_px > 0, size.cell_height_px > 0 else { return nil }
    return (size.cell_width_px, size.cell_height_px)
  }

  /// How much of the surface its cells cover, in backing pixels: the size the pane's terminal
  /// is told it has, which is the surface less its padding and less the part of a cell that
  /// does not fit. `nil` before the surface has been sized.
  public var textPixelSize: (width: UInt32, height: UInt32)? {
    let size = ghostty_surface_size(surface)
    guard size.columns > 0, size.rows > 0 else { return nil }
    return (UInt32(size.columns) * size.cell_width_px, UInt32(size.rows) * size.cell_height_px)
  }

  // The pointer and the wheel, which libghostty turns into a selection or a scroll of its own
  // history.
  //
  // The surface holds the pane's real stream and history, so a selection it makes stays on its
  // text however the pane scrolls. What the program in the pane is owed - a mouse report, or
  // arrow keys for a wheel - is the daemon's to send, and what this surface writes back for the
  // same gesture is dropped by the bridge.

  /// Reports where the pointer is, measured from this surface's top left.
  ///
  /// Which is not where AppKit measures from, and an unflipped position selects the mirror
  /// image of the drag. The conversion is the caller's because the caller is the only one a
  /// test can reach - a surface needs a GPU and a window, and forwarding is all this does.
  public func mouseMoved(to point: NSPoint, modifiers: NSEvent.ModifierFlags) {
    ghostty_surface_mouse_pos(
      surface, Double(point.x), Double(point.y), ghosttyMods(modifiers))
  }

  /// Looks again for the link under a pointer that has not moved.
  ///
  /// By way of a position outside the surface, because libghostty ignores one less than a pixel
  /// from the last. It also shows a pointer hidden by typing, and would extend a drag.
  public func refreshPointer(at point: NSPoint, modifiers: NSEvent.ModifierFlags) {
    mouseMoved(to: NSPoint(x: -1, y: -1), modifiers: modifiers)
    mouseMoved(to: point, modifiers: modifiers)
  }

  public func link(at point: NSPoint) -> OpenedLink? {
    var kind = GHOSTTY_ACTION_OPEN_URL_KIND_UNKNOWN
    var url = ghostty_string_s()
    guard ghostty_surface_read_link(surface, point.x, point.y, &kind, &url), let text = url.ptr
    else { return nil }
    defer { ghostty_string_free(url) }
    return OpenedLink(
      kind: kind == GHOSTTY_ACTION_OPEN_URL_KIND_OSC8 ? .hyperlink : .text,
      url: String(
        decoding: UnsafeBufferPointer(
          start: UnsafeRawPointer(text).assumingMemoryBound(to: UInt8.self), count: Int(url.len)),
        as: UTF8.self))
  }

  public func linkMatch(at point: NSPoint) -> SurfaceLink? {
    guard let result = ghostty_surface_read_link_details(surface, point.x, point.y) else {
      return nil
    }
    defer { ghostty_link_match_free(result) }
    let match = result.pointee
    if match.kind == GHOSTTY_ACTION_OPEN_URL_KIND_CUSTOM {
      return .custom(CustomLinkMatch(match))
    }
    guard let url = linkText(match.text) else { return nil }
    return .url(
      OpenedLink(
        kind: match.kind == GHOSTTY_ACTION_OPEN_URL_KIND_OSC8 ? .hyperlink : .text, url: url))
  }

  /// Presses or releases a button, named by AppKit's `buttonNumber`, and says whether libghostty
  /// consumed it - which for the right button decides whether AppKit may still treat it as
  /// asking for a context menu.
  @discardableResult
  public func mouseButton(
    _ number: Int, pressed: Bool, modifiers: NSEvent.ModifierFlags, at point: NSPoint? = nil
  ) -> Bool {
    if number == 0 && pressed {
      // Sending a button's position can refresh the hover even when the pointer did not move.
      pressedLinkRevision = customLinkHoverRevision
    }
    if let point { mouseMoved(to: point, modifiers: modifiers) }
    let dropLink =
      number == 0 && !pressed
      && pressedLinkRevision.map { revision in
        linkRuleRevision != revision
      } == true
    if dropLink { staleLinkClickToken.withLock { $0 = token } }
    defer {
      if dropLink { staleLinkClickToken.withLock { $0 = nil } }
    }
    return ghostty_surface_mouse_button(
      surface, pressed ? GHOSTTY_MOUSE_PRESS : GHOSTTY_MOUSE_RELEASE, ghosttyButton(number),
      ghosttyMods(modifiers))
  }

  /// Whether the program in this pane has asked for the mouse, which is what decides whether a
  /// ctrl-click is the program's or a context menu.
  public var mouseCaptured: Bool {
    ghostty_surface_mouse_captured(surface)
  }

  /// Scrolls this surface's own history, or lets it answer as the pane's modes say.
  ///
  /// `momentum` is already in libghostty's numbering (`scrollMomentum`), because the same
  /// number goes to the daemon.
  public func scroll(dx: Double, dy: Double, precise: Bool, momentum: UInt32) {
    // ghostty_input_scroll_mods_t: precision in the low bit, the momentum phase in the three
    // above it (Ghostty.Input.swift, ScrollMods).
    let mods = ghostty_input_scroll_mods_t((precise ? 1 : 0) | (Int32(momentum) << 1))
    ghostty_surface_mouse_scroll(surface, dx, dy, mods)
  }

  /// What is selected in this pane, or nil when nothing is.
  ///
  /// Copied out rather than handed back as a pointer: libghostty owns the buffer and wants it
  /// freed before this returns, and a String is what every caller wanted anyway.
  public var selectedText: String? {
    guard ghostty_surface_has_selection(surface) else { return nil }
    var text = ghostty_text_s()
    guard ghostty_surface_read_selection(surface, &text) else { return nil }
    defer { ghostty_surface_free_text(surface, &text) }
    guard let bytes = text.text, text.text_len > 0 else { return nil }
    return String(
      decoding: UnsafeRawBufferPointer(start: bytes, count: Int(text.text_len)), as: UTF8.self)
  }

  public var selectedCells: ClosedRange<Int>? {
    guard ghostty_surface_has_selection(surface) else { return nil }
    var text = ghostty_text_s()
    guard ghostty_surface_read_selection(surface, &text) else { return nil }
    defer { ghostty_surface_free_text(surface, &text) }
    // Negative when the selection is scrolled out of view.
    guard text.tl_px_x >= 0, text.tl_px_y >= 0 else { return nil }
    let first = Int(text.offset_start)
    return first...(first + Int(text.offset_len))
  }

  public func text(ofCells cells: ClosedRange<Int>, asBlock: Bool) -> String? {
    guard let columns = copyGridInfo().map({ Int($0.cols) }), columns > 0 else { return nil }
    let point = { (cell: Int) in
      ghostty_point_s(
        tag: GHOSTTY_POINT_VIEWPORT, coord: GHOSTTY_POINT_COORD_EXACT,
        x: UInt32(cell % columns), y: UInt32(cell / columns))
    }
    var text = ghostty_text_s()
    guard
      ghostty_surface_read_text(
        surface,
        ghostty_selection_s(
          top_left: point(cells.lowerBound), bottom_right: point(cells.upperBound),
          rectangle: asBlock), &text)
    else { return nil }
    defer { ghostty_surface_free_text(surface, &text) }
    guard let bytes = text.text, text.text_len > 0 else { return "" }
    return String(
      decoding: UnsafeRawBufferPointer(start: bytes, count: Int(text.text_len)), as: UTF8.self)
  }

  public func copyGridInfo() -> CopyGridInfo? {
    var info = ghostty_copy_grid_info_s()
    guard ghostty_surface_copy_grid_info(surface, &info) else { return nil }
    return CopyGridInfo(
      cols: info.cols,
      rows: info.rows,
      totalRows: info.total_rows,
      viewportTopRow: info.viewport_top_row,
      rowsTrimmed: info.rows_trimmed,
      cursorCol: info.cursor_col,
      cursorRow: info.cursor_row,
      isAlternateScreen: info.is_alternate_screen)
  }

  public func readRowCells(historyRow: UInt64, maxCols: Int) -> (
    codepoints: [UInt32], flags: [UInt8]
  ) {
    guard maxCols > 0 else { return ([], []) }
    var codepoints = [UInt32](repeating: 0, count: maxCols)
    var flags = [UInt8](repeating: 0, count: maxCols)
    let count = codepoints.withUnsafeMutableBufferPointer { cpBuf in
      flags.withUnsafeMutableBufferPointer { flBuf in
        ghostty_surface_read_row_cells(
          surface, historyRow, cpBuf.baseAddress, flBuf.baseAddress, maxCols)
      }
    }
    if count < maxCols {
      codepoints.removeSubrange(count..<maxCols)
      flags.removeSubrange(count..<maxCols)
    }
    return (codepoints, flags)
  }

  @discardableResult
  public func setSelection(
    startRow: UInt64, startCol: UInt16, endRow: UInt64, endCol: UInt16, rectangle: Bool
  ) -> Bool {
    ghostty_surface_set_selection(surface, startRow, startCol, endRow, endCol, rectangle)
  }

  public func clearSelection() {
    ghostty_surface_clear_selection(surface)
  }

  public func scrollToRow(_ row: UInt64) {
    _ = act("scroll_to_row:\(row)", [])
  }
}

/// Active-screen dimensions, scrollback counters, and cursor position for keyboard copy mode.
public struct CopyGridInfo: Equatable, Sendable {
  public var cols: UInt16
  public var rows: UInt16
  public var totalRows: UInt64
  public var viewportTopRow: UInt64
  public var rowsTrimmed: UInt64
  public var cursorCol: UInt16
  public var cursorRow: UInt64
  public var isAlternateScreen: Bool

  /// A row counted from the first the screen ever held, which names the same text after output has
  /// trimmed the scrollback.
  public func historyRow(_ screenRow: UInt64) -> UInt64 { rowsTrimmed + screenRow }

  public init(
    cols: UInt16, rows: UInt16, totalRows: UInt64, viewportTopRow: UInt64, rowsTrimmed: UInt64,
    cursorCol: UInt16, cursorRow: UInt64, isAlternateScreen: Bool
  ) {
    self.cols = cols
    self.rows = rows
    self.totalRows = totalRows
    self.viewportTopRow = viewportTopRow
    self.rowsTrimmed = rowsTrimmed
    self.cursorCol = cursorCol
    self.cursorRow = cursorRow
    self.isAlternateScreen = isAlternateScreen
  }
}

/// The shape the pointer takes over a surface, as libghostty asks for it.
///
/// Zeno's own words for the shapes Ghostty's macOS app draws, so the shell picks the cursor
/// without knowing libghostty's enum. Ghostty draws nothing for the others, and neither does
/// Zeno: an unknown shape leaves the pointer as it was.
public enum PointerShape: Equatable, Sendable {
  case arrow, text, verticalText, link, grab, grabbing, crosshair, notAllowed, contextMenu
  case resizeLeft, resizeRight, resizeUp, resizeDown, resizeLeftRight, resizeUpDown

  init?(_ shape: ghostty_action_mouse_shape_e) {
    switch shape {
    case GHOSTTY_MOUSE_SHAPE_DEFAULT: self = .arrow
    case GHOSTTY_MOUSE_SHAPE_TEXT: self = .text
    case GHOSTTY_MOUSE_SHAPE_VERTICAL_TEXT: self = .verticalText
    case GHOSTTY_MOUSE_SHAPE_POINTER: self = .link
    case GHOSTTY_MOUSE_SHAPE_GRAB: self = .grab
    case GHOSTTY_MOUSE_SHAPE_GRABBING: self = .grabbing
    case GHOSTTY_MOUSE_SHAPE_CROSSHAIR: self = .crosshair
    case GHOSTTY_MOUSE_SHAPE_NOT_ALLOWED: self = .notAllowed
    case GHOSTTY_MOUSE_SHAPE_CONTEXT_MENU: self = .contextMenu
    case GHOSTTY_MOUSE_SHAPE_W_RESIZE: self = .resizeLeft
    case GHOSTTY_MOUSE_SHAPE_E_RESIZE: self = .resizeRight
    case GHOSTTY_MOUSE_SHAPE_N_RESIZE: self = .resizeUp
    case GHOSTTY_MOUSE_SHAPE_S_RESIZE: self = .resizeDown
    case GHOSTTY_MOUSE_SHAPE_EW_RESIZE: self = .resizeLeftRight
    case GHOSTTY_MOUSE_SHAPE_NS_RESIZE: self = .resizeUpDown
    default: return nil
    }
  }
}

/// A link somebody asked to open, as libghostty reported it.
public struct OpenedLink: Equatable, Sendable {
  public enum Kind: Equatable, Sendable {
    /// Text on the screen that looked like a URL or a path, so the target is what was shown.
    case text
    /// An OSC 8 hyperlink, whose target the program chose and the screen does not show.
    case hyperlink
  }

  public let kind: Kind
  public let url: String

  public init(kind: Kind, url: String) {
    self.kind = kind
    self.url = url
  }
}

/// What a surface's search has found, as libghostty reports it: one fact at a time.
public enum SearchReport: Equatable, Sendable {
  /// How many matches there are. Nil while libghostty does not know.
  case total(Int?)

  /// Which match is selected, counting from zero. Nil when none is.
  case selected(Int?)
}

/// A scroll's momentum phase, in libghostty's numbering.
///
/// Public because the same number goes to the pane's daemon as well as to the surface, and the
/// shell is what builds both from one event.
public func scrollMomentum(_ phase: NSEvent.Phase) -> UInt32 {
  let momentum =
    switch phase {
    case .began: GHOSTTY_MOUSE_MOMENTUM_BEGAN
    case .stationary: GHOSTTY_MOUSE_MOMENTUM_STATIONARY
    case .changed: GHOSTTY_MOUSE_MOMENTUM_CHANGED
    case .ended: GHOSTTY_MOUSE_MOMENTUM_ENDED
    case .cancelled: GHOSTTY_MOUSE_MOMENTUM_CANCELLED
    case .mayBegin: GHOSTTY_MOUSE_MOMENTUM_MAY_BEGIN
    default: GHOSTTY_MOUSE_MOMENTUM_NONE
    }
  return momentum.rawValue
}

/// Puts the derived config where libghostty can read it, and says whether it got there.
///
/// A failure is not fatal and not even unusual - a read-only home, a directory nobody created -
/// and the consequence is a window on the renderer's own defaults rather than no window. The
/// caller skips the load, and the diagnostics stay empty because nothing was ever handed over.
private func write(_ lines: [String], to path: String) -> Bool {
  let file = URL(fileURLWithPath: path)
  do {
    try FileManager.default.createDirectory(
      at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
    try (lines.joined(separator: "\n") + "\n").write(to: file, atomically: true, encoding: .utf8)
    return true
  } catch {
    return false
  }
}

/// AppKit's button numbers in libghostty's spelling, as Ghostty's app maps them
/// (Ghostty.Input.swift, `MouseButton(fromNSEventButtonNumber:)`): the back and forward buttons
/// are eight and nine, as X11 numbers them.
private func ghosttyButton(_ number: Int) -> ghostty_input_mouse_button_e {
  switch number {
  case 0: GHOSTTY_MOUSE_LEFT
  case 1: GHOSTTY_MOUSE_RIGHT
  case 2: GHOSTTY_MOUSE_MIDDLE
  case 3: GHOSTTY_MOUSE_EIGHT
  case 4: GHOSTTY_MOUSE_NINE
  case 5: GHOSTTY_MOUSE_SIX
  case 6: GHOSTTY_MOUSE_SEVEN
  case 7: GHOSTTY_MOUSE_FOUR
  case 8: GHOSTTY_MOUSE_FIVE
  case 9: GHOSTTY_MOUSE_TEN
  case 10: GHOSTTY_MOUSE_ELEVEN
  default: GHOSTTY_MOUSE_UNKNOWN
  }
}

/// A pane's background and foreground, as `#rrggbb`.
public struct TerminalColors: Equatable, Sendable {
  public let background: String
  public let foreground: String

  public init(background: String, foreground: String) {
    self.background = background
    self.foreground = foreground
  }
}

/// What `config` paints a pane's background and foreground with, or nil if libghostty will not say.
///
/// `ghostty_config_get` answers for both keys because their type has a C representation
/// (docs/observations/libghostty-9f9b8d1d.md section 9). A key left out of the config reads back as
/// libghostty's default rather than as nothing, which is what makes this the effective color.
public func terminalColors(of config: ghostty_config_t) -> TerminalColors? {
  func read(_ key: String) -> String? {
    var color = ghostty_config_color_s()
    let found = key.withCString { ghostty_config_get(config, &color, $0, UInt(strlen($0))) }
    return found ? String(format: "#%02x%02x%02x", color.r, color.g, color.b) : nil
  }
  guard let background = read("background"), let foreground = read("foreground") else {
    return nil
  }
  return TerminalColors(background: background, foreground: foreground)
}

/// The six ANSI hues from red through cyan, including the defaults for unset entries.
public func terminalHues(of config: ghostty_config_t) -> [String] {
  var palette = ghostty_config_palette_s()
  guard ghostty_config_get(config, &palette, "palette", 7) else { return [] }
  return withUnsafeBytes(of: &palette.colors) { bytes in
    bytes.bindMemory(to: ghostty_config_color_s.self).dropFirst().prefix(6).map {
      String(format: "#%02x%02x%02x", $0.r, $0.g, $0.b)
    }
  }
}
