import AppKit
import MusterRenderer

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
  /// What `window.muster.info` says of the canvas, for a page that gets the bridge: its
  /// callsign, and the pane that opened it, which is empty when no pane did.
  var callsign = ""
  var opener = ""
}

/// What a canvas's page asks for through `window.muster`.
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
  static func resolved(_ appearance: NSAppearance, terminal: MusterRenderer.Appearance)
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
      "--muster-background": background.hex,
      "--muster-foreground": foreground.hex,
      "--muster-accent": accent.hex,
      "--muster-font": "system-ui",
      "--muster-mono": fontFamily.map {
        let escaped = $0.replacingOccurrences(of: "\\", with: "\\\\")
          .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\", monospace"
      } ?? "monospace",
    ]
    for (name, color) in codeColors {
      css["--muster-\(name)"] = color.hex
    }
    return css
  }
}

@MainActor
protocol CanvasBrowser: AnyObject {
  var view: NSView { get }
  var focusTarget: NSView? { get }
  var onLink: ((UInt64, URL) -> Void)? { get set }
  var onBlockedNavigation: ((URL?) -> Void)? { get set }
  var onContentLost: ((CanvasDocumentVersion) -> Void)? { get set }
  /// A call the page made through `window.muster`, already checked to come from the page this
  /// browser shows. The reply is called once.
  var onBridgeCall: ((CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)? { get set }

  func prepare(_ policy: CanvasPolicy) async throws
  func load(_ page: CanvasPage, for pane: PaneKey, generation: UInt64) async throws
  func scrollPosition() async -> NSPoint?
  func update(appearance: CanvasAppearance, scrollTo: NSPoint?)
  func scroll(_ movement: CanvasScroll)
  func selectAll()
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
  private let source: any CanvasPageSource
  private let browser: any CanvasBrowser
  private let now: () -> ContinuousClock.Instant
  private let openLink: (URL) -> Void
  private let errorLabel = NSTextField(wrappingLabelWithString: "")
  private var stopObserving: (@MainActor () -> Void)?
  private var work: Task<Void, Never>?
  private var latest: UInt64?
  private var generation: UInt64 = 0
  private var processRecovery: ProcessRecovery?
  private var displayed: (revision: UInt64, kind: CanvasPage.Kind, policy: CanvasPolicy)?
  private var metadata: CanvasInfo?
  private var terminalAppearance: MusterRenderer.Appearance
  private var style: CanvasAppearance
  private var fontOffset: Int32 = 0
  private var closed = false

  var view: NSView { self }
  var onClick: (@MainActor () -> Void)?
  var onMenu: (@MainActor () -> NSMenu?)?
  var onTitleChanged: ((String) -> Void)?
  var sendKey: ((NSEvent) -> Bool)?
  /// Carries out a call this canvas's page made through `window.muster`.
  var onBridgeCall: ((PaneKey, CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)?
  private(set) var title: String

  init(
    pane: PaneKey, revision: UInt64, title: String, source: any CanvasPageSource,
    terminalAppearance: MusterRenderer.Appearance, browser: any CanvasBrowser = WKCanvasBrowser(),
    now: @escaping () -> ContinuousClock.Instant = { .now },
    openLink: @escaping (URL) -> Void = { NSWorkspace.shared.open($0) }
  ) {
    self.pane = pane
    self.source = source
    self.browser = browser
    self.now = now
    self.title = title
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

    stopObserving = source.observeRevisions(for: pane) { [weak self] revision, reset in
      self?.request(revision, reset: reset)
    }
    request(revision)
  }

  required init?(coder: NSCoder) {
    fatalError("muster builds its views in code")
  }

  override var acceptsFirstResponder: Bool { true }

  override func layout() {
    super.layout()
    browser.view.frame = bounds
    errorLabel.frame = bounds.insetBy(dx: min(16, bounds.width / 4), dy: 0)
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

  /// Whether a right-click over this pane belongs to its page rather than to Muster's pane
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
    if !browser.view.isHidden, let target = browser.focusTarget {
      if current !== target, current?.isDescendant(of: target) != true {
        window.makeFirstResponder(target)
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

  func setFontSizeOffset(_ points: Int32) -> [String] {
    fontOffset = points
    updateZoom()
    return []
  }

  func perform(_ action: SurfaceAction) {
    guard displayed != nil, errorLabel.isHidden else { return }
    switch action {
    case .selectAll: browser.selectAll()
    case .scrollToTop: browser.scroll(.top)
    case .scrollToBottom: browser.scroll(.bottom)
    case .scrollPageUp: browser.scroll(.pageUp)
    case .scrollPageDown: browser.scroll(.pageDown)
    case .jumpToPreviousPrompt, .jumpToNextPrompt: break
    }
  }

  func apply(terminalAppearance: MusterRenderer.Appearance) {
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
    onBridgeCall = nil
    browser.tearDown()
  }

  func request(_ revision: UInt64, reset: Bool = false) {
    guard !closed else { return }
    if reset {
      processRecovery = nil
      invalidateDocument()
    } else if let latest, revision <= latest {
      return
    }
    latest = revision
    fetchIfIdle()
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
    hideBrowser()
  }

  private func fetchIfIdle() {
    guard !closed, work == nil, let revision = latest else { return }
    if let processRecovery, processRecovery.revision == revision, processRecovery.exhausted {
      return
    }
    let source = self.source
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
      if latest == requested { failed("Could not read the canvas page.") }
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
      // The page fetched carries no title, and `window.muster.info` tells the page its own.
      var titled = page
      titled.title = title(for: page)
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
    browser.update(appearance: style, scrollTo: scroll)
    errorLabel.isHidden = true
    browser.view.isHidden = false
    if let window, window.firstResponder === self { focus(in: window) }
    updateTitle(title(for: page))
    guard isLatest(page.revision, generation: generation) else { return }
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
    return page.title ?? title
  }

  private func updateTitle(_ title: String) {
    guard self.title != title else { return }
    self.title = title
    onTitleChanged?(title)
  }

  private func activated(_ url: URL, revision: UInt64) {
    guard !closed, errorLabel.isHidden, let displayed, displayed.revision == revision,
      let scheme = url.scheme?.lowercased(),
      displayed.policy.externalLinkSchemes.contains(where: { $0.lowercased() == scheme })
    else {
      blocked(url)
      return
    }
    openLink(url)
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
    hideBrowser()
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
    // A hidden page is one being replaced or one that failed. Its scripts must not keep running
    // while its replacement is fetched, or at all if that fetch fails: the replacement may be the
    // same document under a stricter `canvas_policy`.
    browser.discardPage()
  }
}
