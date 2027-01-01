import AppKit
import ZenoRenderer

struct CanvasPolicy: Equatable, Sendable {
  let loadSchemes: [String]
  let scriptsEnabled: Bool
  let externalLinkSchemes: [String]
  var allowNetwork = false
  var lockdownMode = false
  var bridgeEnabled = false
  var allowNavigation = false
  var persistentStore = false
}

public struct CanvasInfo: Equatable, Sendable {
  public enum Kind: Equatable, Sendable {
    case markdown
    case html
    case image
    case url
  }

  public let revision: UInt64
  public let kind: Kind?
  public let title: String
}

struct CanvasPage: Sendable {
  typealias Kind = CanvasInfo.Kind

  let revision: UInt64
  let kind: Kind
  var title: String?
  let html: String
  /// Where the web view goes, for a URL canvas that may load. `html` is empty then.
  var url: String?
  let policy: CanvasPolicy
  /// What `window.zeno.info` says of the canvas, for a page that gets the bridge: its
  /// callsign, and the pane that opened it, which is empty when no pane did.
  var callsign = ""
  var opener = ""
  /// The identity of the daemon whose machine the page's `localhost` means, or empty for the
  /// canvas's own.
  var daemon = ""
}

/// What a canvas's page asks for through `window.zeno`.
enum CanvasBridgeCall: Equatable, Sendable {
  case post(body: String, group: String?, delivery: String?)
  /// `argsJSON` is a JSON object as text, or empty for no arguments.
  case action(id: String, argsJSON: String, pane: String?)
}

/// How a page's call ended, which settles the Promise the page holds.
enum CanvasBridgeAnswer: Equatable, Sendable {
  case posted(group: String, seq: UInt64)
  /// What the action printed, and what its handler returned as data, as JSON text.
  case ran(text: String, json: String?)
  case refused(String)
}

typealias CanvasBridgeReply = @MainActor (CanvasBridgeAnswer) -> Void

struct CanvasPageEvent: Equatable {
  let revision: UInt64
  let name: String
  let dataJSON: String
}

/// A PNG of what a canvas's web view shows, or of its whole page, at the display's scale.
struct CanvasScreenshot: Equatable, Sendable {
  let png: Data
  let widthPx: UInt32
  let heightPx: UInt32
}

/// Where a program asked a canvas's page to scroll to.
enum CanvasScrollTarget: Equatable, Sendable {
  /// From the top. Past the end means the end.
  case y(cssPx: Double)
  /// The first element this CSS selector matches goes to the top of the view.
  case selector(String)
  /// Views to move down, or up when negative.
  case pages(Double)
}

/// Where a canvas's page is, how tall it is, and how much of it shows at once.
struct CanvasScrolled: Equatable, Sendable {
  let yCssPx: Double
  let heightCssPx: Double
  let visibleCssPx: Double
}

/// Why a canvas was not pictured or scrolled, in words for the program that asked.
struct CanvasRefusal: Error, Equatable {
  let reason: String
}

struct CanvasDocumentVersion {
  let revision: UInt64
  let generation: UInt64
}

protocol CanvasPageSource: Sendable {
  @MainActor
  func observeRevisions(
    for pane: PaneKey, receive: @escaping (UInt64, Bool) -> Void
  ) -> @MainActor () -> Void

  func page(for pane: PaneKey, revision: UInt64) async throws -> CanvasPage
}

/// One of the four things a URL canvas's strip does, as the core names them.
enum CanvasStep: Equatable, Sendable {
  case focusURL
  case reload
  case back
  case forward
}

/// What a URL canvas's web view is showing, as it changes.
struct CanvasWebState: Equatable {
  var url: URL?
  var title = ""
  var canGoBack = false
  var canGoForward = false
  var isLoading = false
}

/// Something a URL canvas's web view has to say about a load.
enum CanvasWebNotice: Equatable {
  /// A page arrived from this address, which ends whatever was said before it.
  case committed(URL?)
  case failed(String, URL?)
  /// A download, or a file WebKit draws nothing for.
  case unshowable(URL?)
}

/// What becomes of a navigation in a URL canvas's main frame.
enum CanvasRedirect: Equatable {
  case go
  case to(URL)
  /// Not yet: whoever said so calls `open` once it knows where.
  case wait
}

/// How the core answered a canvas asking to have a page's port forwarded.
enum CanvasForwardAnswer: Equatable, Sendable {
  /// The canvas is on this machine, or the address is no loopback one: it loads as it is.
  case direct
  /// A forward is being made; `forwarded` says how it went.
  case forwarding
  case refused(String)
}

/// A host and port, as two URLs are compared for being the same server.
struct CanvasAuthority: Hashable {
  let host: String
  let port: Int

  init(host: String, port: Int) {
    self.host = host
    self.port = port
  }

  init?(_ url: URL) {
    guard let scheme = url.scheme?.lowercased(), let host = url.host(percentEncoded: false)
    else { return nil }
    self.host = host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
    self.port = url.port ?? (scheme == "https" ? 443 : 80)
  }

  /// The hosts `zeno_core::open_url::loopback_link` forwards, which is the rule the core
  /// applies to what it is asked.
  var isLoopback: Bool { ["localhost", "127.0.0.1", "::1"].contains(host) }

  var description: String { host.contains(":") ? "[\(host)]:\(port)" : "\(host):\(port)" }

  func replacing(authorityOf url: URL) -> URL? {
    guard var parts = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return nil }
    parts.host = host.contains(":") ? "[\(host)]" : host
    parts.port = port
    return parts.url
  }
}

enum CanvasScroll: String {
  case top
  case bottom
  case pageUp
  case pageDown
}

struct CanvasAppearance: Equatable {
  let background: RGB
  let foreground: RGB
  let accent: RGB
  let fontFamily: String?
  let fontSize: Double
  /// The terminal's six named hues by name, as fenced code in a Markdown canvas is colored.
  let codeColors: [String: RGB]

  @MainActor
  static func resolved(_ appearance: NSAppearance, terminal: ZenoRenderer.Appearance)
    -> CanvasAppearance
  {
    let chrome = ChromePalette.current(for: appearance)
    let colors = chrome.pane
    return CanvasAppearance(
      background: colors.background, foreground: colors.text, accent: colors.accentText,
      fontFamily: terminal.fontFamily, fontSize: Double(terminal.fontSize ?? 13),
      codeColors: chrome.codeColors())
  }

  var css: [String: String] {
    var css = [
      "--zeno-background": background.hex,
      "--zeno-foreground": foreground.hex,
      "--zeno-accent": accent.hex,
      "--zeno-font": "system-ui",
      "--zeno-mono": fontFamily.map {
        let escaped = $0.replacingOccurrences(of: "\\", with: "\\\\")
          .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\", ui-monospace, monospace"
      } ?? "ui-monospace, monospace",
    ]
    for (name, color) in codeColors {
      css["--zeno-\(name)"] = color.hex
    }
    return css
  }
}

extension CanvasBrowser {
  func open(_ url: URL) { open(url, inPlaceOf: nil) }
}

@MainActor
protocol CanvasBrowser: AnyObject {
  var view: NSView { get }
  var focusTarget: NSView? { get }
  var onLink: ((UInt64, URL) -> Void)? { get set }
  var onBlockedNavigation: ((URL?) -> Void)? { get set }
  var onContentLost: ((CanvasDocumentVersion) -> Void)? { get set }
  /// A call the page made through `window.zeno`, already checked to come from the page this
  /// browser shows. The reply is called once.
  var onBridgeCall: ((CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)? { get set }
  /// A script of the page failed, with the revision of the document whose page it is. Already
  /// checked to come from the page this browser shows or is loading.
  var onScriptError: ((CanvasScriptError, UInt64) -> Void)? { get set }
  var onWebState: ((CanvasWebState) -> Void)? { get set }
  var onWebNotice: ((CanvasWebNotice) -> Void)? { get set }
  /// Asked about each web navigation of a URL canvas's main frame before it starts.
  var redirect: ((URL) -> CanvasRedirect)? { get set }

  /// Takes a URL canvas's page to `url`. Nothing for any other page.
  /// Goes to `url`. Where the browser was told to hold a navigation to `waited`, this is that
  /// navigation going ahead, at `url`, as the request it was.
  func open(_ url: URL, inPlaceOf waited: URL?)
  /// Reload stops a page that is still loading. Nothing for a page that is not a URL canvas's.
  func step(_ step: CanvasStep)
  func prepare(_ policy: CanvasPolicy) async throws
  func load(_ page: CanvasPage, for pane: PaneKey, generation: UInt64) async throws
  func deliver(_ event: CanvasPageEvent)
  /// A picture of the page shown, taken in this process: it needs no Screen Recording
  /// permission, and works while the window is behind others.
  func screenshot(fullPage: Bool) async throws -> CanvasScreenshot
  /// Scrolls the page shown, at once rather than smoothly, and says where it is then. Throws,
  /// having moved nothing, for a selector that matches nothing.
  func scroll(to target: CanvasScrollTarget) async throws -> CanvasScrolled
  /// Cancels an in-flight `load` without disturbing the page already shown.
  func cancelLoad()
  func scrollPosition() async -> NSPoint?
  func update(appearance: CanvasAppearance, scrollTo: NSPoint?)
  func scroll(_ movement: CanvasScroll)
  func selectAll()
  func find(_ text: String, forward: Bool, then: @escaping @MainActor @Sendable (Bool) -> Void)
  func clearFind()
  func setZoom(_ zoom: CGFloat)
  /// Stop the page and drop it. The next `load` starts a new one under that page's policy.
  func discardPage()
  func tearDown()
}

@MainActor
final class CanvasView: NSView, PaneContent {
  private struct ProcessRecovery {
    let revision: UInt64
    var loadedAt: ContinuousClock.Instant?
    var exhausted = false
  }

  let pane: PaneKey
  private var source: any CanvasPageSource
  private var sourceGeneration: UInt64 = 0
  private let browser: any CanvasBrowser
  private let now: () -> ContinuousClock.Instant
  var openLink: (URL) -> Void
  let errorLabel = NSTextField(wrappingLabelWithString: "")
  /// Whether files dropped on the pane are for its type, rather than for the page.
  var takesDrops = false
  var onFilesDropped: (@MainActor ([String]) -> Void)?
  var onPaneFilesDropped: (@MainActor ([PaneFile]) -> Void)?
  /// What the pane's type says. The pane's header shows it over any page, cut to what fits, and
  /// this view shows it whole for as long as there is no page.
  var typeNotice: TypeNotice? {
    didSet { if typeNotice != oldValue { showEmpty() } }
  }
  let strip = CanvasStrip(frame: .zero)
  let errorBanner = CanvasErrorBanner(frame: .zero)
  /// What the scripts of the HTML page being loaded or shown have failed with, and the revision
  /// of its document. The errors are nil for an HTML page drawn with its scripts off, which the
  /// daemon is told too: it may hold a report from when the same revision's scripts ran. All
  /// of it is nil for any other page.
  private var scriptErrors: (revision: UInt64, errors: CanvasScriptErrors?)?
  /// Whether the page `scriptErrors` is about has finished loading, which is when the daemon
  /// is first told of it.
  private var reportsScriptErrors = false
  private var scriptErrorReportIsDue = false
  private var errorBannerDismissed = false
  private var web = CanvasWebState()
  /// The title the canvas was given, which is empty when it was given none.
  private var documentTitle: String
  /// The last address the page was asked to go to, which is what it is at until it says.
  private var address: URL?
  private var noticeAddress: URL?
  /// The address of the page shown, nil until one has arrived.
  private var shownPage: URL?
  /// Where each loopback server the page asked for is reached on this Mac.
  private var forwards: [CanvasAuthority: CanvasAuthority] = [:]
  /// The address whose forward is being made, which the page goes to once it is.
  private var awaitingForward: URL?
  /// The address whose forward was not made, which Reload asks for again: the web view never
  /// went there, so its own reload would not.
  private var unforwarded: URL?
  /// The forwards this canvas gave back, by their end on this Mac, with the address each stood
  /// for. The web view's history still holds those ends, and Back to one means that address.
  private var released: [CanvasAuthority: CanvasAuthority] = [:]
  /// Set once the core has said this canvas's loopback addresses are this Mac's own.
  private var loadsLoopbackDirectly = false
  /// The `daemon` of the page that the forwards are for.
  private var pageDaemon = ""
  /// Given with each ask for a forward, and back with its answer. It changes whenever the forwards
  /// are forgotten, and no two canvases share one, so that an answer about an earlier page is
  /// told apart.
  private(set) var pageID = CanvasView.nextPageID()
  private static var lastPageID: UInt64 = 0
  private var stopObserving: (@MainActor () -> Void)?
  private var work: Task<Void, Never>?
  private var loading = false
  /// The newest revision this view was told of, which is 0 before the canvas's first write.
  private var latest: UInt64?
  /// Whether the newest page could not be read from its daemon, which leaves the error on
  /// screen: no later revision is coming to replace it.
  private var readFailed = false
  private var generation: UInt64 = 0
  private var processRecovery: ProcessRecovery?
  private var displayed: (revision: UInt64, kind: CanvasPage.Kind, policy: CanvasPolicy)?
  private var metadata: CanvasInfo?
  private var pendingEvents: [CanvasPageEvent] = []
  private static let pendingEventLimit = 32
  private var terminalAppearance: ZenoRenderer.Appearance
  private var style: CanvasAppearance
  private var fontOffset: Int32 = 0
  private var closed = false
  private var findText = ""
  private var findGeneration: UInt64 = 0

  var view: NSView { self }
  var onClick: (@MainActor () -> Void)?
  var onMenu: (@MainActor () -> NSMenu?)?
  var onTitleChanged: ((String) -> Void)?
  var onFindResult: ((Bool?) -> Void)?
  /// Told the title a URL canvas's page gives itself while that is what `title` shows, and nil
  /// once it is not. Only this view knows it, and the agent list draws it too.
  var onPageTitleChanged: ((String?) -> Void)?
  /// Offers Zeno a key before the page or the address field gets it, and says whether they do.
  var sendKey: ((NSEvent) -> Bool)?
  /// Carries out a call this canvas's page made through `window.zeno`.
  var onBridgeCall: ((PaneKey, CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)?
  /// Tells the canvas's daemon what the scripts of the page drawn for a revision failed with,
  /// which is what `zeno canvas read --json` then prints. Every error so far each time, and
  /// none at all for a page that loaded clean.
  var reportScriptErrors: ((PaneKey, UInt64, CanvasScriptErrors?) -> Void)?
  /// Sends a step through the core, so that the strip, a chord, the menu and `zeno canvas
  /// reload` all arrive the same way. With none set, as in a test, the step is taken here.
  var requestStep: ((CanvasStep) -> Void)?
  /// Asks the core to forward a loopback address of a canvas on an SSH machine. With none set
  /// every address loads as it is.
  var forward: ((URL, UInt64, @escaping @MainActor (CanvasForwardAnswer) -> Void) -> Void)?
  /// What the header shows: the title the canvas was given, else the page's own, else its host.
  private(set) var title: String
  /// Whether `title` came from the page rather than from whoever opened the canvas.
  private(set) var titleIsFromPage = false

  var isEditingAddress: Bool { strip.isEditing }

  /// Whether a URL canvas's page is shown, with its strip.
  var showsWebPage: Bool { !strip.isHidden }

  init(
    pane: PaneKey, revision: UInt64, title: String, source: any CanvasPageSource,
    terminalAppearance: ZenoRenderer.Appearance, browser: any CanvasBrowser = WKCanvasBrowser(),
    now: @escaping () -> ContinuousClock.Instant = { .now },
    openLink: @escaping (URL) -> Void = { _ in }
  ) {
    self.pane = pane
    self.source = source
    self.browser = browser
    self.now = now
    self.title = title
    self.documentTitle = title
    self.terminalAppearance = terminalAppearance
    self.style = .resolved(
      NSApp?.effectiveAppearance ?? .currentDrawing(), terminal: terminalAppearance)
    self.openLink = openLink
    super.init(frame: .zero)
    // Until its first page has loaded the browser has nothing to draw, and what showed through
    // was the window behind the pane: black for a moment on every new canvas.
    wantsLayer = true
    layer?.backgroundColor = style.background.color.cgColor
    browser.view.isHidden = true
    addSubview(browser.view)
    errorLabel.alignment = .center
    errorLabel.isHidden = true
    addSubview(errorLabel)
    strip.isHidden = true
    addSubview(strip)
    errorBanner.isHidden = true
    addSubview(errorBanner)
    errorBanner.onDismiss = { [weak self] in
      self?.errorBannerDismissed = true
      self?.showErrorBanner()
    }
    strip.onStep = { [weak self] step in self?.ask(step) }
    strip.onAddress = { [weak self] typed in self?.go(toTyped: typed) }
    strip.onLeaveField = { [weak self] in self?.focusPage() }
    strip.onOpenOutside = { [weak self] in
      guard let self, let url = self.web.url ?? self.address else { return }
      self.openOutside(url)
    }
    strip.onNoticeAction = { [weak self] in
      guard let self, let url = self.noticeAddress else { return }
      self.openOutside(url)
    }
    browser.onWebState = { [weak self] state in self?.apply(web: state) }
    browser.onWebNotice = { [weak self] notice in self?.apply(notice: notice) }
    browser.redirect = { [weak self] url in self?.redirect(url) ?? .go }

    browser.onLink = { [weak self] revision, url in self?.activated(url, revision: revision) }
    browser.onBlockedNavigation = { [weak self] url in self?.blocked(url) }
    browser.onContentLost = { [weak self] lost in self?.recoverWebContent(lost) }
    browser.onBridgeCall = { [weak self] call, reply in
      guard let self, !self.closed, let carryOut = self.onBridgeCall else {
        reply(.refused("this canvas has closed"))
        return
      }
      carryOut(self.pane, call, reply)
    }

    browser.onScriptError = { [weak self] error, revision in
      self?.scriptFailed(error, revision: revision)
    }

    registerForDraggedTypes([.fileURL, FileDrag.type])
    setPageSource(source)
    request(revision)
  }

  func setPageSource(_ source: any CanvasPageSource) {
    stopObserving?()
    self.source = source
    sourceGeneration &+= 1
    stopObserving = source.observeRevisions(for: pane) { [weak self] revision, reset in
      self?.request(revision, reset: reset)
    }
    if readFailed { fetchIfIdle() }
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override var acceptsFirstResponder: Bool { true }

  override func layout() {
    super.layout()
    let stripHeight = strip.isHidden ? 0 : min(strip.height, bounds.height)
    strip.frame = NSRect(
      x: 0, y: bounds.maxY - stripHeight, width: bounds.width, height: stripHeight)
    // Never beside the strip: that is a URL canvas's, whose page's errors are its site's.
    let bannerHeight = errorBanner.isHidden ? 0 : min(CanvasErrorBanner.height, bounds.height)
    errorBanner.frame = NSRect(
      x: 0, y: bounds.maxY - bannerHeight, width: bounds.width, height: bannerHeight)
    browser.view.frame = NSRect(
      x: 0, y: 0, width: bounds.width, height: bounds.height - stripHeight - bannerHeight)
    errorLabel.frame = bounds.insetBy(dx: min(16, bounds.width / 4), dy: 0)
  }

  // Files dropped for the pane's type. The page's own view passes on the drags this one takes.

  /// Whether what is dragged is files that the pane's type gets.
  func takesDrag(_ info: NSDraggingInfo) -> Bool {
    guard !closed, takesDrops else { return false }
    return !paneFiles(info).isEmpty || !SurfaceView.droppedPaths(info.draggingPasteboard).isEmpty
  }

  override func draggingEntered(_ info: NSDraggingInfo) -> NSDragOperation {
    takesDrag(info) ? .copy : []
  }

  override func draggingUpdated(_ info: NSDraggingInfo) -> NSDragOperation {
    takesDrag(info) ? .copy : []
  }

  override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
    guard takesDrag(info) else { return false }
    let files = paneFiles(info)
    if files.isEmpty {
      onFilesDropped?(SurfaceView.droppedPaths(info.draggingPasteboard))
    } else {
      onPaneFilesDropped?(files)
    }
    return true
  }

  /// The view inside a canvas's page that `responder` is, or is inside of. Nil for anything
  /// else, the canvas view itself included: that one holds the keyboard while no page is shown.
  static func pageView(holding responder: NSResponder?) -> NSView? {
    guard let view = responder as? NSView else { return nil }
    var current = view.superview
    while let ancestor = current {
      if ancestor is CanvasView { return view }
      current = ancestor.superview
    }
    return nil
  }

  /// Whether a right-click over this pane belongs to its page rather than to Zeno's pane
  /// menu: a page allowed the network gets WebKit's own menu, with Copy and Inspect Element.
  var pageTakesContextMenu: Bool {
    displayed?.policy.allowNetwork == true && errorLabel.isHidden && !browser.view.isHidden
  }

  func contains(_ view: NSView?) -> Bool {
    guard let view else { return false }
    return view === self || view.isDescendant(of: self)
  }

  func focus(in window: NSWindow) {
    let current = window.firstResponder as? NSView
    // Somebody typing an address keeps the keyboard: this runs whenever the window is redrawn.
    if !strip.isHidden, let current, current === strip.field || current.isDescendant(of: strip) {
      return
    }
    if !browser.view.isHidden, let target = browser.focusTarget {
      if current !== target, current?.isDescendant(of: target) != true {
        window.giveKeyboard(to: target)
      }
    } else if current !== self {
      window.makeFirstResponder(self)
    }
  }

  func apply(windowIsKey: Bool) {}
  func apply(windowIsVisible: Bool) {}
  func apply(parked: Bool) {}
  func apply(covered: Bool) {}
  func matchBackingScale() {}

  func find(_ text: String) {
    if text.isEmpty {
      findGeneration &+= 1
      if !findText.isEmpty { browser.clearFind() }
      findText = ""
      return
    }
    findText = text
    stepFind(forward: true)
  }

  func stepFind(forward: Bool) {
    guard !findText.isEmpty, !browser.view.isHidden, !showsWebPage || !web.isLoading else { return }
    findGeneration &+= 1
    let generation = findGeneration
    browser.find(findText, forward: forward) { [weak self] found in
      guard let self, !closed, generation == findGeneration else { return }
      onFindResult?(found)
    }
  }

  func setFontSizeOffset(_ points: Int32) -> [String] {
    fontOffset = points
    updateZoom()
    return []
  }

  func perform(_ action: SurfaceAction) {
    guard displayed != nil, errorLabel.isHidden else { return }
    switch action {
    case .selectAll:
      if let editor = strip.field.currentEditor() {
        editor.selectAll(nil)
      } else {
        browser.selectAll()
      }
    case .scrollToTop: browser.scroll(.top)
    case .scrollToBottom: browser.scroll(.bottom)
    case .scrollPageUp: browser.scroll(.pageUp)
    case .scrollPageDown: browser.scroll(.pageDown)
    case .jumpToPreviousPrompt, .jumpToNextPrompt: break
    }
  }

  func apply(terminalAppearance: ZenoRenderer.Appearance) {
    self.terminalAppearance = terminalAppearance
    adoptAppearance()
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    adoptAppearance()
  }

  private func adoptAppearance() {
    let resolved = CanvasAppearance.resolved(effectiveAppearance, terminal: terminalAppearance)
    guard style != resolved else { return }
    style = resolved
    layer?.backgroundColor = style.background.color.cgColor
    browser.update(appearance: style, scrollTo: nil)
    updateZoom()
  }

  private func updateZoom() {
    let base = max(1, style.fontSize)
    browser.setZoom(max(1, base + Double(fontOffset)) / base)
  }

  func tearDown() {
    guard !closed else { return }
    closed = true
    stopObserving?()
    stopObserving = nil
    work?.cancel()
    work = nil
    displayed = nil
    pendingEvents.removeAll()
    onPageTitleChanged?(nil)
    onPageTitleChanged = nil
    onBridgeCall = nil
    reportScriptErrors = nil
    requestStep = nil
    forward = nil
    browser.tearDown()
  }

  func request(_ revision: UInt64, reset: Bool = false) {
    guard !closed else { return }
    if reset {
      resetDocument()
    } else if let latest, revision <= latest {
      return
    }
    latest = revision
    showEmpty()
    pendingEvents.removeAll { $0.revision < revision }
    if loading { browser.cancelLoad() }
    fetchIfIdle()
  }

  private func showEmpty() {
    guard !closed, latest == 0 else { return }
    errorLabel.stringValue = typeNotice?.text ?? ""
    errorLabel.isHidden = typeNotice == nil
  }

  /// A picture of the page this canvas shows, once it shows one.
  func screenshot(fullPage: Bool) async throws -> CanvasScreenshot {
    try await askOfPage { try await browser.screenshot(fullPage: fullPage) }
  }

  func scroll(to target: CanvasScrollTarget) async throws -> CanvasScrolled {
    try await askOfPage { try await browser.scroll(to: target) }
  }

  private func askOfPage<Answer: Sendable>(
    _ ask: () async throws -> Answer
  ) async throws -> Answer {
    guard !closed else { throw CanvasRefusal(reason: "the canvas closed") }
    guard latest != 0 else {
      throw CanvasRefusal(reason: "nothing is written to the canvas yet")
    }
    guard displayed != nil else {
      throw CanvasRefusal(
        reason: readFailed
          ? "the canvas could not show its page, so there is no page to picture or scroll"
          : "the canvas is still loading its page; ask again once it shows")
    }
    let answer = try await ask()
    guard !closed else { throw CanvasRefusal(reason: "the canvas closed") }
    return answer
  }

  func receive(_ event: CanvasPageEvent) {
    guard !closed, let latest, event.revision >= latest else { return }
    if let displayed, event.revision == displayed.revision {
      if displayed.policy.scriptsEnabled && displayed.policy.bridgeEnabled {
        browser.deliver(event)
      }
    } else if pendingEvents.count < Self.pendingEventLimit {
      pendingEvents.append(event)
    }
  }

  /// Discards the old page even when no window is ready to fetch its replacement.
  func resetDocument() {
    guard !closed else { return }
    processRecovery = nil
    latest = nil
    invalidateDocument()
  }

  /// The canvas's daemon can be reached again. A page that could not be read while it was away
  /// is asked for again, since the daemon sends a revision only when it changes. A page on
  /// screen says again what its scripts failed with: a report sent while the daemon was away
  /// went nowhere, and each report carries every error so far.
  func daemonReturned() {
    guard !closed else { return }
    if readFailed { fetchIfIdle() }
    sendScriptErrors()
  }

  private func recoverWebContent(_ lost: CanvasDocumentVersion) {
    guard !closed, lost.generation == generation, let revision = latest else { return }
    invalidateDocument()
    if lost.revision == revision {
      if let recovery = processRecovery, recovery.revision == revision,
        recovery.loadedAt.map({ $0.duration(to: now()) < .seconds(30) }) ?? true
      {
        processRecovery?.exhausted = true
        failed("The canvas web content stopped.")
        return
      }
      processRecovery = ProcessRecovery(revision: revision)
    }
    errorLabel.isHidden = true
    fetchIfIdle()
  }

  private func invalidateDocument() {
    generation &+= 1
    displayed = nil
    pendingEvents.removeAll()
    forgetForwards()
    awaitingForward = nil
    unforwarded = nil
    hideBrowser()
  }

  private static func nextPageID() -> UInt64 {
    lastPageID += 1
    return lastPageID
  }

  private func forgetForwards() {
    forwards = [:]
    released = [:]
    loadsLoopbackDirectly = false
    pageID = Self.nextPageID()
  }

  private func fetchIfIdle() {
    guard !closed, work == nil, let revision = latest, revision > 0 else { return }
    if let processRecovery, processRecovery.revision == revision, processRecovery.exhausted {
      return
    }
    readFailed = false
    let source = self.source
    let sourceGeneration = self.sourceGeneration
    let pane = self.pane
    let generation = self.generation
    let started = ContinuousClock.now
    let fetch = Task.detached { try await source.page(for: pane, revision: revision) }
    work = Task { [weak self] in
      let result = await withTaskCancellationHandler {
        await fetch.result
      } onCancel: {
        fetch.cancel()
      }
      guard let self, !Task.isCancelled else { return }
      if case .failure = result, self.sourceGeneration != sourceGeneration {
        self.work = nil
        self.fetchIfIdle()
        return
      }
      await self.render(result, requested: revision, generation: generation, started: started)
    }
  }

  private func render(
    _ result: Result<CanvasPage, any Error>, requested: UInt64, generation: UInt64,
    started: ContinuousClock.Instant
  ) async {
    var handled = requested
    defer {
      work = nil
      if self.generation != generation || (latest.map { $0 > handled } ?? false) { fetchIfIdle() }
    }
    guard self.generation == generation else { return }
    guard case .success(let page) = result, page.revision >= requested else {
      if latest == requested {
        readFailed = true
        failed("Could not read the canvas page.")
      }
      return
    }
    guard let latest, page.revision >= latest else { return }
    self.latest = page.revision
    handled = page.revision

    let scroll = displayed?.kind == page.kind ? await browser.scrollPosition() : nil
    guard isLatest(page.revision, generation: generation) else { return }
    do {
      try await browser.prepare(page.policy)
    } catch {
      if isLatest(page.revision, generation: generation) {
        failed("Could not install the canvas content rules.")
      }
      return
    }
    guard isLatest(page.revision, generation: generation) else { return }
    updateZoom()
    do {
      // The page fetched carries no title, and `window.zeno.info` tells the page its own.
      var titled = page
      titled.title = title(for: page)
      let showsWeb = page.url != nil && page.policy.allowNavigation
      if showsWeb {
        // The core lets go of the forwards of the last page's machine, and the same port on
        // this one's is another server. A revision that was never shown may have been on a
        // machine of its own, and then the forwards are gone too.
        let skipped = displayed.map { page.revision > $0.revision + 1 } ?? false
        if pageDaemon != page.daemon || skipped {
          pageDaemon = page.daemon
          forgetForwards()
        }
        startWebPage(at: page.url.flatMap(URL.init(string:)))
      } else {
        // The core let go of the forwards when the canvas stopped being a URL canvas.
        forgetForwards()
      }
      setStrip(shown: showsWeb)
      collectScriptErrors(of: page)
      loading = true
      defer { loading = false }
      try await browser.load(titled, for: pane, generation: generation)
    } catch {
      if isLatest(page.revision, generation: generation) {
        failed("Could not display the canvas page.")
      }
      return
    }
    guard !closed, self.generation == generation else { return }

    if processRecovery?.revision == page.revision {
      // WebKit can finish navigation before it decodes or paints everything in the page.
      processRecovery?.loadedAt = now()
    } else {
      processRecovery = nil
    }
    // Keep track of what WebKit displayed even if another revision arrived during navigation.
    displayed = (page.revision, page.kind, page.policy)
    if scriptErrors?.revision == page.revision {
      reportsScriptErrors = true
      sendScriptErrors()
    }
    browser.update(appearance: style, scrollTo: scroll)
    errorLabel.isHidden = true
    browser.view.isHidden = false
    stepFind(forward: true)
    if let window, window.firstResponder === self { focus(in: window) }
    updateTitle(title(for: page))
    needsLayout = true
    guard isLatest(page.revision, generation: generation) else { return }
    if page.policy.scriptsEnabled && page.policy.bridgeEnabled {
      for event in pendingEvents where event.revision == page.revision {
        browser.deliver(event)
      }
    }
    pendingEvents.removeAll { $0.revision <= page.revision }
    let duration = started.duration(to: .now).components
    Core.info(
      "canvas.loaded",
      [
        "pane": pane.pane,
        "revision": String(page.revision),
        "bytes": String(page.html.utf8.count),
        "ms": String(duration.seconds * 1000 + duration.attoseconds / 1_000_000_000_000_000),
      ])
  }

  /// Starts over for the page about to load: what the last page's scripts did says nothing of
  /// this one's, and a banner the person dismissed was that page's.
  private func collectScriptErrors(of page: CanvasPage) {
    let authored = page.kind == .html && page.url == nil
    let none = page.policy.scriptsEnabled ? CanvasScriptErrors() : nil
    scriptErrors = authored ? (page.revision, none) : nil
    reportsScriptErrors = false
    errorBannerDismissed = false
    showErrorBanner()
  }

  private func scriptFailed(_ error: CanvasScriptError, revision: UInt64) {
    guard !closed, let collected = scriptErrors, collected.revision == revision,
      var errors = collected.errors, errors.add(error)
    else { return }
    scriptErrors = (revision, errors)
    showErrorBanner()
    guard reportsScriptErrors, !scriptErrorReportIsDue else { return }
    // A page can fail many times in one turn of its event loop, and each report carries
    // every error so far, so one report after the burst says all of it.
    scriptErrorReportIsDue = true
    Task { @MainActor [weak self] in
      guard let self else { return }
      self.scriptErrorReportIsDue = false
      self.sendScriptErrors()
    }
  }

  private func sendScriptErrors() {
    guard !closed, reportsScriptErrors, let collected = scriptErrors else { return }
    reportScriptErrors?(pane, collected.revision, collected.errors)
    // The count alone: what the errors say is the page's own text, and stays out of the log.
    Core.info(
      "canvas.script_errors",
      [
        "pane": pane.pane, "revision": String(collected.revision),
        "scripts": collected.errors == nil ? "off" : "on",
        "count": String(collected.errors?.errors.count ?? 0),
        "errors_truncated": String(collected.errors?.truncated ?? false),
      ])
  }

  private func showErrorBanner() {
    let errors = scriptErrors?.errors ?? nil
    let shown = errors.map { !$0.errors.isEmpty } == true && !errorBannerDismissed
    if shown, let errors { errorBanner.show(errors) }
    guard errorBanner.isHidden == shown else { return }
    errorBanner.isHidden = !shown
    needsLayout = true
  }

  private func isLatest(_ revision: UInt64, generation: UInt64) -> Bool {
    !closed && self.generation == generation && latest == revision
  }

  func apply(canvas info: CanvasInfo) {
    let restored = metadata.map { info.revision < $0.revision } ?? false
    metadata = info
    guard let displayed else { return }
    if displayed.revision == info.revision || (!restored && displayed.revision > info.revision) {
      updateTitle(info.title)
    }
  }

  /// The title the canvas has once `page` is shown: the newest this view was told, unless that
  /// is for a revision after the page's.
  private func title(for page: CanvasPage) -> String {
    if let metadata, metadata.revision <= page.revision { return metadata.title }
    return page.title ?? documentTitle
  }

  private func updateTitle(_ given: String) {
    documentTitle = given
    showTitle()
  }

  private func showTitle() {
    var shown = documentTitle
    var fromPage = false
    if documentTitle.isEmpty, showsWebPage {
      fromPage = !web.title.isEmpty
      shown = fromPage ? web.title : (web.url ?? address).flatMap(logical)?.host ?? ""
    }
    guard title != shown || titleIsFromPage != fromPage else { return }
    title = shown
    titleIsFromPage = fromPage
    onTitleChanged?(shown)
    onPageTitleChanged?(fromPage ? shown : nil)
  }

  private func setStrip(shown: Bool) {
    guard strip.isHidden == shown else { return }
    strip.isHidden = !shown
    needsLayout = true
    showTitle()
  }

  /// A step asked of this canvas, from wherever it was asked.
  func perform(step: CanvasStep) {
    guard !closed, showsWebPage else { return }
    switch step {
    case .focusURL:
      if let window { strip.focusField(in: window) }
    case .reload:
      if let unforwarded {
        browser.open(unforwarded, inPlaceOf: unforwarded)
      } else {
        browser.step(.reload)
      }
    case .back, .forward:
      browser.step(step)
    }
  }

  /// Loads the page again from its address, whatever it was doing: the reload step stops a
  /// page that is still loading.
  func reloadPage() {
    guard !closed, showsWebPage, let url = unforwarded ?? web.url ?? address else { return }
    browser.open(url)
  }

  private func ask(_ step: CanvasStep) {
    if let requestStep { requestStep(step) } else { perform(step: step) }
  }

  private func focusPage() {
    guard let window, let target = browser.focusTarget else { return }
    window.giveKeyboard(to: target)
  }

  /// What somebody typed in the address field becomes a web address: one with no scheme gets
  /// `https://`, or `http://` for a server on this machine, which rarely has a certificate.
  static func address(typed: String) -> URL? {
    let text = typed.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !text.isEmpty, !text.contains(" ") else { return nil }
    let candidates =
      text.range(of: #"\A[A-Za-z][A-Za-z0-9+.-]*://"#, options: .regularExpression) != nil
      ? [text] : ["https://\(text)", "http://\(text)"]
    let urls = candidates.compactMap(URL.init(string:)).filter {
      WKCanvasBrowser.isWeb($0) && !($0.host ?? "").isEmpty
    }
    guard let first = urls.first else { return nil }
    if urls.count > 1, CanvasAuthority(first)?.isLoopback == true { return urls[1] }
    return first
  }

  private func go(toTyped typed: String) {
    guard showsWebPage, let url = Self.address(typed: typed) else {
      Beep.play()
      return
    }
    address = url
    strip.field.abortEditing()
    focusPage()
    browser.open(url)
  }

  /// A new document's page: nothing of the last one's load is kept but its forwards, which a
  /// reload of the same server reuses.
  private func startWebPage(at url: URL?) {
    web = CanvasWebState()
    address = url
    shownPage = nil
    awaitingForward = nil
    unforwarded = nil
    show(notice: nil)
    releaseUnusedForwards()
    showWeb()
  }

  private func apply(web state: CanvasWebState) {
    guard !closed else { return }
    let loadingChanged = web.isLoading != state.isLoading
    web = state
    showWeb()
    showTitle()
    if loadingChanged, showsWebPage {
      if state.isLoading {
        findGeneration &+= 1
        onFindResult?(nil)
      } else {
        stepFind(forward: true)
      }
    }
  }

  private func showWeb() {
    let shown = (web.url ?? address).flatMap(logical)
    strip.show(
      address: shown?.absoluteString ?? "", canGoBack: web.canGoBack,
      canGoForward: web.canGoForward, isLoading: web.isLoading)
  }

  private func show(notice text: String?, browserAddress: URL? = nil) {
    noticeAddress = browserAddress
    let before = strip.height
    strip.show(notice: text, offersBrowser: browserAddress != nil)
    if strip.height != before { needsLayout = true }
  }

  private func apply(notice: CanvasWebNotice) {
    guard !closed, showsWebPage else { return }
    switch notice {
    case .committed(let url):
      shownPage = url
      if awaitingForward == nil { show(notice: nil) }
      releaseUnusedForwards()
    case .failed(let why, let url):
      show(notice: "This page did not load: \(why)", browserAddress: url ?? address)
    case .unshowable(let url):
      show(
        notice: "A canvas does not download files or show this kind of file.",
        browserAddress: url)
    }
  }

  /// The address the page asked for, where `url` is that address as this Mac reaches it
  /// through a forward: what the address field shows, since it is what the page means.
  private func logical(_ url: URL) -> URL? {
    guard let authority = CanvasAuthority(url),
      let asked = forwards.first(where: { $0.value == authority })?.key ?? released[authority]
    else { return url }
    return asked.replacing(authorityOf: url)
  }

  /// A page on an SSH machine means that machine by `localhost`, so each such address is
  /// forwarded and the page sent to the forward's end here instead.
  private func redirect(_ url: URL) -> CanvasRedirect {
    address = url
    // The page is going somewhere, so a forward still being made for another address no
    // longer decides where.
    if awaitingForward != nil || unforwarded != nil {
      awaitingForward = nil
      unforwarded = nil
      show(notice: nil)
    }
    guard let forward, !loadsLoopbackDirectly, let authority = CanvasAuthority(url),
      authority.isLoopback, !forwards.values.contains(authority)
    else { return .go }
    if let here = forwards[authority], let there = here.replacing(authorityOf: url) {
      return .to(there)
    }
    if let meant = released[authority], let asked = meant.replacing(authorityOf: url) {
      return .to(asked)
    }
    awaitingForward = url
    show(notice: "Forwarding \(authority.description)…")
    let asked = pageID
    forward(url, asked) { [weak self] answer in
      guard let self, !self.closed, self.pageID == asked, self.awaitingForward == url
      else { return }
      switch answer {
      case .forwarding:
        break
      case .direct:
        self.loadsLoopbackDirectly = true
        self.awaitingForward = nil
        self.show(notice: nil)
        self.browser.open(url, inPlaceOf: url)
      case .refused(let why):
        self.awaitingForward = nil
        self.unforwarded = url
        self.show(notice: why)
      }
    }
    return .wait
  }

  /// Gives the forwards back once neither the page shown nor the one it is going to is on its
  /// machine's loopback. The page shown counts until another arrives: a download or a failed load
  /// leaves it where it is, still using its forward.
  private func releaseUnusedForwards() {
    guard !forwards.isEmpty, awaitingForward == nil,
      let address, let next = CanvasAuthority(address), !next.isLoopback,
      shownPage.flatMap(CanvasAuthority.init)?.isLoopback != true
    else { return }
    // An end here with the number of the port it stood for needs no translating back, and after
    // this the port may be another canvas's forward, so going there has to ask again.
    for (meant, here) in forwards where meant != here { released[here] = meant }
    forwards = [:]
    // Asking about an address that needs no forward is how a canvas gives its forwards back.
    // The site alone, since the core refuses to be asked about some addresses a page can have.
    var site = URLComponents()
    site.scheme = address.scheme
    site.host = address.host(percentEncoded: false)
    site.port = address.port
    site.path = "/"
    if let site = site.url { forward?(site, pageID) { _ in } }
  }

  /// How a forward this canvas asked for went: `asked` is the address it asked about, and
  /// `reached` is that address as this Mac reaches it, or empty with `error` saying why not.
  func forwarded(pageID: UInt64, asked: String, reached: String, error: String) {
    // With no web page shown, the core has given back or is giving back this canvas's forwards.
    guard !closed, showsWebPage, pageID == self.pageID, let asked = URL(string: asked)
    else { return }
    let waiting = awaitingForward == asked
    if waiting { awaitingForward = nil }
    guard error.isEmpty, let reached = URL(string: reached),
      let there = CanvasAuthority(asked), let here = CanvasAuthority(reached)
    else {
      if waiting {
        unforwarded = asked
        show(notice: error.isEmpty ? "The page's port was not forwarded." : error)
      }
      return
    }
    forwards[there] = here
    released[here] = nil
    guard waiting else { return releaseUnusedForwards() }
    show(notice: nil)
    browser.open(reached, inPlaceOf: asked)
  }

  private func activated(_ url: URL, revision: UInt64) {
    guard !closed, errorLabel.isHidden, let displayed, displayed.revision == revision,
      let scheme = url.scheme?.lowercased(),
      displayed.policy.externalLinkSchemes.contains(where: { $0.lowercased() == scheme })
    else {
      blocked(url)
      return
    }
    openOutside(url)
  }

  /// A forwarded page's links name the forward's end on this Mac. What opens them forwards the
  /// port they name, so it is given the address on the canvas's machine.
  private func openOutside(_ url: URL) {
    openLink(logical(url) ?? url)
  }

  private func blocked(_ url: URL?) {
    Core.info(
      "canvas.blocked",
      [
        "pane": pane.pane, "scheme": url?.scheme ?? "", "host": url?.host ?? "",
      ])
  }

  private func failed(_ reason: String) {
    guard !closed else { return }
    pendingEvents.removeAll()
    hideBrowser()
    setStrip(shown: false)
    errorLabel.stringValue = reason
    errorLabel.isHidden = false
    Core.warn("canvas.failed", ["pane": pane.pane, "reason": reason])
  }

  private func hideBrowser() {
    if let window, let current = window.firstResponder as? NSView,
      current !== self, contains(current)
    {
      window.makeFirstResponder(self)
    }
    browser.view.isHidden = true
    findGeneration &+= 1
    onFindResult?(nil)
    scriptErrors = nil
    reportsScriptErrors = false
    showErrorBanner()
    // A hidden page is one being replaced or one that failed. Its scripts must not keep running
    // while its replacement is fetched, or at all if that fetch fails: the replacement may be the
    // same document under a stricter `canvas_policy`.
    browser.discardPage()
  }
}
