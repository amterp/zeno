import AppKit
import CryptoKit
import WebKit

/// The dialogs a page allowed the network may raise, each answered through `done`. Behind a
/// protocol because a sheet needs a window on screen, which no test has.
///
/// With `offersStop`, an alert, a confirmation or a prompt also offers to stop the page's
/// dialogs, and the last argument to its `done` says whether the person took that.
@MainActor
protocol CanvasDialogs {
  func alert(
    _ message: String, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (_ stop: Bool) -> Void)
  func confirm(
    _ message: String, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (_ agreed: Bool, _ stop: Bool) -> Void)
  func prompt(
    _ message: String, defaultText: String?, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (_ text: String?, _ stop: Bool) -> Void)
  func chooseFiles(
    multiple: Bool, directories: Bool, in window: NSWindow?,
    done: @escaping @MainActor ([URL]?) -> Void)
}

/// When a page's dialogs come with the offer to stop them. Each one is a sheet that holds the
/// window, so a page raising them in a loop would otherwise hold it for good.
struct CanvasDialogLimit {
  /// How soon after one dialog was answered the next counts as a repeat.
  static let repeatWindow: Duration = .seconds(10)

  private var lastAnsweredAt: ContinuousClock.Instant?
  /// Whether the person chose to see no more of this document's dialogs.
  private(set) var stopped = false

  /// Whether a dialog raised at `now` offers to stop the rest: never a document's first, and
  /// then one that follows the last one's answer within `repeatWindow`. Counted from the
  /// answer, so however long the person took over one dialog, a page that raises another
  /// straight away is still caught.
  func offersStop(at now: ContinuousClock.Instant) -> Bool {
    lastAnsweredAt.map { $0.duration(to: now) < Self.repeatWindow } ?? false
  }

  mutating func answered(at now: ContinuousClock.Instant, stop: Bool) {
    lastAnsweredAt = now
    if stop { stopped = true }
  }
}

/// Sheets on the pane's window. A page in no window is answered as if the person dismissed
/// the dialog, since there is nowhere to ask.
struct SheetCanvasDialogs: CanvasDialogs {
  private static func sheet(_ message: String, offersStop: Bool) -> NSAlert {
    let alert = NSAlert()
    alert.messageText = message
    alert.showsSuppressionButton = offersStop
    alert.suppressionButton?.title = "Stop dialogs from this page"
    return alert
  }

  private static func stops(_ alert: NSAlert) -> Bool {
    alert.showsSuppressionButton && alert.suppressionButton?.state == .on
  }

  func alert(
    _ message: String, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (Bool) -> Void
  ) {
    guard let window else { return done(false) }
    let alert = Self.sheet(message, offersStop: offersStop)
    alert.beginSheetModal(for: window) { _ in done(Self.stops(alert)) }
  }

  func confirm(
    _ message: String, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (Bool, Bool) -> Void
  ) {
    guard let window else { return done(false, false) }
    let alert = Self.sheet(message, offersStop: offersStop)
    alert.addButton(withTitle: "OK")
    alert.addButton(withTitle: "Cancel")
    alert.beginSheetModal(for: window) { done($0 == .alertFirstButtonReturn, Self.stops(alert)) }
  }

  func prompt(
    _ message: String, defaultText: String?, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (String?, Bool) -> Void
  ) {
    guard let window else { return done(nil, false) }
    let alert = Self.sheet(message, offersStop: offersStop)
    alert.addButton(withTitle: "OK")
    alert.addButton(withTitle: "Cancel")
    let field = NSTextField(string: defaultText ?? "")
    field.frame = NSRect(x: 0, y: 0, width: 260, height: 24)
    alert.accessoryView = field
    alert.window.initialFirstResponder = field
    alert.beginSheetModal(for: window) {
      done($0 == .alertFirstButtonReturn ? field.stringValue : nil, Self.stops(alert))
    }
  }

  func chooseFiles(
    multiple: Bool, directories: Bool, in window: NSWindow?,
    done: @escaping @MainActor ([URL]?) -> Void
  ) {
    guard let window else { return done(nil) }
    // The open panel is another process's window, which this one could not keep off the screen.
    guard !Headless.isOn else {
      Headless.swallowed("open_panel", ["answered": "cancel"])
      return done(nil)
    }
    let panel = NSOpenPanel()
    panel.allowsMultipleSelection = multiple
    panel.canChooseDirectories = directories
    panel.canChooseFiles = true
    panel.beginSheetModal(for: window) { done($0 == .OK ? panel.urls : nil) }
  }
}

@MainActor
final class WKCanvasBrowser: NSObject, CanvasBrowser, WKNavigationDelegate, WKUIDelegate {
  private final class CanvasWebView: WKWebView {
    /// While loading behind the displayed view, this view must not take keyboard focus (such as
    /// from an `autofocus` field), pointer hits, or VoiceOver focus.
    var isStaging = false

    override var acceptsFirstResponder: Bool { !isStaging && super.acceptsFirstResponder }

    override func becomeFirstResponder() -> Bool {
      !isStaging && super.becomeFirstResponder()
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
      isStaging ? nil : super.hitTest(point)
    }

    override func isAccessibilityElement() -> Bool {
      isStaging ? false : super.isAccessibilityElement()
    }

    override func accessibilityChildren() -> [Any]? {
      isStaging ? [] : super.accessibilityChildren()
    }

    // WebKit handles key equivalents before AppKit tries the main menu. Decline them here so
    // the menu gets its shortcuts and any remaining key reaches KeyboardWindow.sendEvent.
    override func performKeyEquivalent(with event: NSEvent) -> Bool { false }

    // WebKit claims every drag over a web view, whatever it carries, so the views around this one
    // never hear of it. A dragged pane is Zeno's to place and no page's to read, and files can be
    // for the pane's type.

    override func draggingEntered(_ info: NSDraggingInfo) -> NSDragOperation {
      ownerTaking(info)?.draggingEntered(info) ?? super.draggingEntered(info)
    }

    override func draggingUpdated(_ info: NSDraggingInfo) -> NSDragOperation {
      ownerTaking(info)?.draggingUpdated(info) ?? super.draggingUpdated(info)
    }

    override func draggingExited(_ info: NSDraggingInfo?) {
      if let info, let pane = ownerTaking(info) {
        pane.draggingExited(info)
      } else {
        super.draggingExited(info)
      }
    }

    override func prepareForDragOperation(_ info: NSDraggingInfo) -> Bool {
      ownerTaking(info)?.prepareForDragOperation(info) ?? super.prepareForDragOperation(info)
    }

    override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
      ownerTaking(info)?.performDragOperation(info) ?? super.performDragOperation(info)
    }

    /// The view around this one that what is dragged is for, rather than the page.
    private func ownerTaking(_ info: NSDraggingInfo) -> NSView? {
      let isPane = info.draggingPasteboard.types?.contains(PaneDrop.type) == true
      return sequence(first: self as NSView, next: \.superview).first { view in
        isPane ? view is PaneChrome : (view as? CanvasView)?.takesDrag(info) == true
      }
    }

    /// WebKit's own menu, which a page allowed the network gets, offers downloads that pass
    /// through no navigation decision. A canvas keeps no downloads, so the items go.
    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
      super.willOpenMenu(menu, with: event)
      for item in menu.items
      where item.identifier?.rawValue.hasPrefix("WKMenuItemIdentifierDownload") == true {
        menu.removeItem(item)
      }
    }
  }

  private enum Failure: Error {
    case invalidScheme
    case rulesUnavailable
    case navigationFailed
  }

  private struct Document {
    let version: CanvasDocumentVersion
    let token = UUID().uuidString
  }

  private struct Load {
    let document: Document
    let webView: CanvasWebView
    let policy: CanvasPolicy
    let rules: WKContentRuleList?
    let navigation: WKNavigation
    let completion: CheckedContinuation<Void, any Error>
    var timeoutTask: Task<Void, Never>?
    var painting = false
  }

  /// Answers the web view's requests for `zeno-canvas:` URLs. Held by the web view's
  /// configuration, so it must not keep the browser alive.
  private final class PageServer: NSObject, WKURLSchemeHandler {
    weak var browser: WKCanvasBrowser?

    init(browser: WKCanvasBrowser) {
      self.browser = browser
    }

    func webView(_ webView: WKWebView, start task: any WKURLSchemeTask) {
      // Answered before this returns: WebKit raises an exception when a task it has stopped
      // is answered, and it cannot stop one in the middle of this call.
      let page = browser?.takePage(for: task.request, in: webView)
      guard let url = task.request.url,
        let response = HTTPURLResponse(
          url: url, statusCode: page == nil ? 404 : 200, httpVersion: "HTTP/1.1",
          headerFields: [
            "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store",
          ])
      else {
        task.didFailWithError(URLError(.badURL))
        return
      }
      task.didReceive(response)
      task.didReceive(Data((page ?? "").utf8))
      task.didFinish()
    }

    func webView(_ webView: WKWebView, stop task: any WKURLSchemeTask) {}
  }

  private final class LinkHandler: NSObject, WKScriptMessageHandler {
    weak var browser: WKCanvasBrowser?

    init(browser: WKCanvasBrowser) {
      self.browser = browser
    }

    func userContentController(
      _ controller: WKUserContentController, didReceive message: WKScriptMessage
    ) {
      browser?.receive(message)
    }
  }

  private final class ScriptErrorHandler: NSObject, WKScriptMessageHandler {
    weak var browser: WKCanvasBrowser?

    init(browser: WKCanvasBrowser) {
      self.browser = browser
    }

    func userContentController(
      _ controller: WKUserContentController, didReceive message: WKScriptMessage
    ) {
      browser?.receive(scriptError: message)
    }
  }

  private final class ReadyHandler: NSObject, WKScriptMessageHandler {
    weak var browser: WKCanvasBrowser?

    init(browser: WKCanvasBrowser) {
      self.browser = browser
    }

    func userContentController(
      _ controller: WKUserContentController, didReceive message: WKScriptMessage
    ) {
      browser?.receive(ready: message)
    }
  }

  /// Takes what a page sends through `window.zeno` and answers it, which settles the
  /// Promise the page holds.
  private final class BridgeHandler: NSObject, WKScriptMessageHandlerWithReply {
    weak var browser: WKCanvasBrowser?

    init(browser: WKCanvasBrowser) {
      self.browser = browser
    }

    func userContentController(
      _ controller: WKUserContentController, didReceive message: WKScriptMessage,
      replyHandler: @escaping @MainActor @Sendable (Any?, String?) -> Void
    ) {
      guard let browser else { return replyHandler(nil, "this canvas has closed") }
      browser.receive(bridged: message, reply: replyHandler)
    }
  }

  /// Where a message to the bridge came from, as WebKit reports it.
  struct BridgeSender: Equatable {
    var isMainFrame = true
    var isThisWebView = true
    var scheme = WKCanvasBrowser.scheme
    var host: String
  }

  /// Why a message to the bridge is not carried out, in the words its page is told.
  struct BridgeRefusal: Error, Equatable {
    let reason: String
  }

  let view = NSView(frame: .zero)
  private let dialogs: any CanvasDialogs
  private let world = WKContentWorld.world(name: "Zeno Canvas")
  private var webView: CanvasWebView?
  private var policy: CanvasPolicy?
  private var activeRules: WKContentRuleList?
  private var dataStore: WKWebsiteDataStore?
  /// A policy and the rules that hold a page to its `loadSchemes`: nil only for a policy that
  /// allows the network, which has nothing to hold it to.
  private var prepared: (policy: CanvasPolicy, rules: WKContentRuleList?)?
  private var pending: Load?
  /// Set synchronously around `staging.load(...)` in case WebKit invokes a delegate callback
  /// before `pending` is stored.
  private var loadingWebView: CanvasWebView?
  private var displayed: Document?
  /// The pane whose page this shows, which its origin names.
  private var pane: PaneKey?
  /// The page `load` is navigating to and has not yet handed to the web view.
  private var unserved: (url: URL, html: String)?
  private var allowsDocumentLoad = false
  private var zoom: CGFloat = 1
  private var background: NSColor?
  private var appearance: CanvasAppearance?
  private let websiteData: CanvasWebsiteData?
  private let readyTimeoutMs: Int
  /// Test hook called with the staging web view and its pre-swap snapshot just before swap.
  var onBeforeSwap: ((WKWebView, NSImage?) -> Void)?
  private var observations: [NSKeyValueObservation] = []
  /// The address a URL canvas last failed to reach, which Reload tries again: WebKit's own
  /// reload goes to the page still shown.
  private var unreached: URL?
  /// The navigation the view said to hold, as it was asked: a form's method and body are
  /// part of it, and going to its address afresh would send neither.
  private var held: URLRequest?
  private let now: () -> ContinuousClock.Instant
  private var dialogLimit = CanvasDialogLimit()
  /// Which document `dialogLimit` is about, counted up at each new one, so that an answer to
  /// a dialog of the page before says nothing of this page.
  private var dialogDocument: UInt64 = 0

  var focusTarget: NSView? { webView }
  var onLink: ((UInt64, URL) -> Void)?
  var onBlockedNavigation: ((URL?) -> Void)?
  var onContentLost: ((CanvasDocumentVersion) -> Void)?
  var onBridgeCall: ((CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)?
  var onScriptError: ((CanvasScriptError, UInt64) -> Void)?
  var onWebState: ((CanvasWebState) -> Void)?
  var onWebNotice: ((CanvasWebNotice) -> Void)?
  var redirect: ((URL) -> CanvasRedirect)?

  /// How long a local page may keep loading after commit before Zeno shows what has parsed
  /// so far, so a blocking script from a dead server does not hide a readable page forever.
  static let defaultReadyTimeoutMs = 3_000

  init(
    dialogs: any CanvasDialogs = SheetCanvasDialogs(),
    websiteData: CanvasWebsiteData? = .install,
    now: @escaping () -> ContinuousClock.Instant = { .now },
    readyTimeoutMs: Int = WKCanvasBrowser.defaultReadyTimeoutMs
  ) {
    self.dialogs = dialogs
    self.websiteData = websiteData
    self.now = now
    self.readyTimeoutMs = readyTimeoutMs
  }

  /// Whether the web view shows the web itself rather than a page Zeno serves it. Such a page
  /// gets nothing a local page is given: no script of Zeno's, no handler, no `zeno-canvas:`
  /// origin and no bridge.
  private var showsWeb: Bool { policy?.allowNavigation == true }

  private static let linkMessage = "zenoCanvasLink"
  static let bridgeMessage = "zenoCanvasBridge"
  private static let scriptErrorMessage = "zenoCanvasScriptError"
  static let readyMessage = "zenoCanvasReady"
  static let largestPostBytes = 1024 * 1024
  static let largestArgsBytes = 64 * 1024
  nonisolated static let scheme = "zeno-canvas"

  /// Where a pane's page is served: an origin of its own, so the page has storage and
  /// relative URLs, and a request from it names the pane it came from.
  static func documentURL(for pane: PaneKey) -> URL? {
    URL(string: "\(scheme)://\(pane.pane)/")
  }

  func prepare(_ policy: CanvasPolicy) async throws {
    if self.policy == policy || prepared?.policy == policy { return }
    if policy.allowNetwork {
      prepared = (policy, nil)
      return
    }
    guard Self.storeWithoutPreconnect() != nil else { throw Failure.rulesUnavailable }
    let json = try Self.ruleJSON(allowing: policy.loadSchemes)
    let digest = SHA256.hash(data: Data(json.utf8))
      .map { String(format: "%02x", $0) }.joined()
    guard
      let rules = try await WKContentRuleListStore.default().compileContentRuleList(
        forIdentifier: "zeno-canvas-\(digest)", encodedContentRuleList: json)
    else { throw Failure.rulesUnavailable }
    try Task.checkCancellation()
    prepared = (policy, rules)
  }

  private func makeWebView(
    _ policy: CanvasPolicy, rules: WKContentRuleList?, reusingStore: Bool
  ) -> CanvasWebView {
    let configuration = WKWebViewConfiguration()
    if policy.persistentStore, let websiteData {
      configuration.websiteDataStore = websiteData.store
    } else if reusingStore, let dataStore {
      configuration.websiteDataStore = dataStore
    } else {
      configuration.websiteDataStore =
        policy.allowNetwork
        ? .nonPersistent() : Self.storeWithoutPreconnect() ?? .nonPersistent()
    }
    let preferences: WKWebpagePreferences = configuration.defaultWebpagePreferences
    // The load rules do not cover WebRTC, and Lockdown Mode removes it, so a page kept off the
    // network runs scripts only under it. This is the setting macOS 26.4 also spells
    // `securityRestrictionMode = .lockdown`; that spelling needs the 26.4 SDK
    // (docs/observations/webkit-21624.1.16.11.4.md, section 6). It is only ever set to true,
    // so a system-wide Lockdown Mode still applies to a page whose policy does not ask for it.
    if policy.lockdownMode { preferences.isLockdownModeEnabled = true }
    preferences.allowsContentJavaScript =
      policy.scriptsEnabled && (!policy.lockdownMode || preferences.isLockdownModeEnabled)
    configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
    let controller = configuration.userContentController
    if !policy.allowNavigation {
      if let rules { controller.add(rules) }
      controller.add(LinkHandler(browser: self), contentWorld: world, name: Self.linkMessage)
      // In Zeno's own world, which the page's scripts cannot reach: a page says what went
      // wrong by failing, and has no way to call this itself.
      controller.add(
        ScriptErrorHandler(browser: self), contentWorld: world, name: Self.scriptErrorMessage)
      controller.add(ReadyHandler(browser: self), contentWorld: world, name: Self.readyMessage)
      // In the page's own world, since the page is what calls it. Every frame of the page can
      // reach a handler there, so each message is checked for where it came from.
      if policy.bridgeEnabled {
        controller.addScriptMessageHandler(
          BridgeHandler(browser: self), contentWorld: .page, name: Self.bridgeMessage)
      }
      configuration.setURLSchemeHandler(PageServer(browser: self), forURLScheme: Self.scheme)
    }

    if Headless.isOn { configuration.mediaTypesRequiringUserActionForPlayback = .all }
    let webView = CanvasWebView(frame: view.bounds, configuration: configuration)
    // Its sound would reach the person, whatever a click in the page started.
    if Headless.isOn { webView.setAllMediaPlaybackSuspended(true) }
    webView.autoresizingMask = [.width, .height]
    webView.allowsLinkPreview = false
    webView.navigationDelegate = self
    webView.uiDelegate = self
    webView.pageZoom = zoom
    // Web Inspector reads and runs anything in the page, so only a page already allowed
    // everything gets it.
    webView.isInspectable = policy.allowNetwork && policy.scriptsEnabled
    if let background { webView.underPageBackgroundColor = background }
    return webView
  }

  private func install(_ policy: CanvasPolicy, rules: WKContentRuleList?) {
    let focusWindow = focusedWindow(for: webView)
    // A page continues to run under its original rules until its web view is discarded.
    discardWebView()
    let webView = makeWebView(policy, rules: rules, reusingStore: false)
    self.webView = webView
    self.policy = policy
    self.activeRules = rules
    self.dataStore = webView.configuration.websiteDataStore
    if policy.allowNavigation {
      let report: (WKWebView) -> Void = { [weak self] webView in
        MainActor.assumeIsolated { self?.reportWebState(of: webView) }
      }
      observations = [
        webView.observe(\.url) { webView, _ in report(webView) },
        webView.observe(\.title) { webView, _ in report(webView) },
        webView.observe(\.canGoBack) { webView, _ in report(webView) },
        webView.observe(\.canGoForward) { webView, _ in report(webView) },
        webView.observe(\.isLoading) { webView, _ in report(webView) },
      ]
    }
    view.addSubview(webView)
    focusWindow?.makeFirstResponder(webView)
  }

  private func focusedWindow(for candidate: WKWebView?) -> NSWindow? {
    candidate.flatMap { old in
      guard let window = old.window, let responder = window.firstResponder as? NSView,
        responder === old || responder.isDescendant(of: old)
      else { return nil }
      return window
    }
  }

  private func reportWebState(of webView: WKWebView) {
    guard webView === self.webView, showsWeb else { return }
    onWebState?(
      CanvasWebState(
        url: webView.url, title: webView.title ?? "", canGoBack: webView.canGoBack,
        canGoForward: webView.canGoForward, isLoading: webView.isLoading))
  }

  /// A store that keeps nothing on disk and in which WebKit does not connect to a link's server
  /// while the navigation is still being decided. WebKit makes that connection before it asks
  /// whether the navigation is allowed, and no rule list stops it, so without this a link the
  /// page's click listener never sees (one outside the document, or in a closed shadow root)
  /// opens a connection the refusal comes too late for
  /// (docs/observations/webkit-22625.2.8.11.9.md). The switch is WebKit's own and private, so
  /// nothing is returned where this WebKit lacks it, and a page kept off the network is not
  /// shown there.
  static func storeWithoutPreconnect() -> WKWebsiteDataStore? {
    let allocate = NSSelectorFromString("alloc")
    let makeConfiguration = NSSelectorFromString("initNonPersistentConfiguration")
    let makeStore = NSSelectorFromString("_initWithConfiguration:")
    let key = "allowsServerPreconnect"
    guard
      let configurations = NSClassFromString("_WKWebsiteDataStoreConfiguration") as? NSObject.Type,
      configurations.instancesRespond(to: makeConfiguration),
      configurations.instancesRespond(to: NSSelectorFromString("setAllowsServerPreconnect:")),
      configurations.instancesRespond(to: NSSelectorFromString(key)),
      WKWebsiteDataStore.instancesRespond(to: makeStore),
      // `alloc` hands its one reference to the initializer, which hands it back.
      let blank = configurations.perform(allocate)?.takeUnretainedValue() as? NSObject,
      let configuration = blank.perform(makeConfiguration)?.takeRetainedValue() as? NSObject
    else { return nil }
    configuration.setValue(false, forKey: key)
    guard configuration.value(forKey: key) as? Bool == false,
      let unmade = WKWebsiteDataStore.perform(allocate)?.takeUnretainedValue() as? NSObject,
      let store = unmade.perform(makeStore, with: configuration)?.takeRetainedValue()
        as? WKWebsiteDataStore,
      !store.isPersistent
    else { return nil }
    return store
  }

  static func ruleJSON(allowing schemes: [String]) throws -> String {
    let schemes = Set(schemes.map { $0.lowercased() }).sorted()
    guard
      schemes.allSatisfy({
        $0.range(of: #"\A[a-z][a-z0-9+.-]*\z"#, options: .regularExpression) != nil
      })
    else { throw Failure.invalidScheme }

    let block = ["trigger": ["url-filter": ".*"], "action": ["type": "block"]]
    let exceptions = schemes.map { scheme in
      let escaped = NSRegularExpression.escapedPattern(for: scheme)
      return [
        "trigger": ["url-filter": "^\(escaped):"],
        "action": ["type": "ignore-previous-rules"],
      ]
    }
    let json = try JSONSerialization.data(
      withJSONObject: [block] + exceptions, options: .sortedKeys)
    return String(decoding: json, as: UTF8.self)
  }

  func load(_ page: CanvasPage, for pane: PaneKey, generation: UInt64) async throws {
    guard pending == nil, let url = Self.documentURL(for: pane) else {
      throw Failure.navigationFailed
    }
    try Task.checkCancellation()
    let document = Document(version: .init(revision: page.revision, generation: generation))
    if page.policy.allowNavigation {
      if policy != page.policy {
        guard let prepared, prepared.policy == page.policy,
          prepared.rules != nil || prepared.policy.allowNetwork
        else { throw Failure.rulesUnavailable }
        install(prepared.policy, rules: prepared.rules)
        self.prepared = nil
      }
      guard let webView else { throw Failure.rulesUnavailable }
      webView.configuration.userContentController.removeAllUserScripts()
      startDialogsOver()
      guard let address = page.url.flatMap(URL.init(string:)), Self.isWeb(address) else {
        throw Failure.navigationFailed
      }
      // Shown before it has loaded: a slow or failing site is still a page the person can
      // stop, reload or leave, and the web view says for itself how the load went.
      self.pane = pane
      displayed = document
      open(address)
      return
    }
    let samePolicy = policy == page.policy
    let rules: WKContentRuleList?
    if samePolicy {
      rules = activeRules
    } else {
      guard let prepared, prepared.policy == page.policy,
        prepared.rules != nil || prepared.policy.allowNetwork
      else { throw Failure.rulesUnavailable }
      rules = prepared.rules
      self.prepared = nil
    }
    // Load into a staging web view behind the displayed one so a slow or superseded write never
    // flashes white or shows a half-parsed page over the previous revision.
    let staging = makeWebView(page.policy, rules: rules, reusingStore: samePolicy)
    staging.isStaging = true
    let controller = staging.configuration.userContentController
    controller.addUserScript(
      WKUserScript(
        source: Self.documentScript(token: document.token, policy: page.policy),
        injectionTime: .atDocumentStart, forMainFrameOnly: false, in: world))
    if page.policy.scriptsEnabled, !page.policy.allowNetwork {
      // Programmatic form.submit() bypasses the submit event, and canceling one started during
      // load drops this isolated world's window listeners in WebKit on macOS 27.2.1, letting
      // later link clicks bypass interceptLink and start a speculative TCP connection.
      controller.addUserScript(
        WKUserScript(
          source: Self.pageHardeningScript, injectionTime: .atDocumentStart,
          forMainFrameOnly: false, in: .page))
    }
    if page.policy.bridgeEnabled {
      controller.addUserScript(
        WKUserScript(
          source: try Self.bridgeScript(token: document.token, pane: pane, page: page),
          injectionTime: .atDocumentStart, forMainFrameOnly: true, in: .page))
    }
    // Only for a document somebody wrote as a page: Zeno builds a Markdown or image page
    // itself, and nothing in one runs.
    if page.kind == .html, page.policy.scriptsEnabled {
      controller.addUserScript(
        WKUserScript(
          source: Self.scriptErrorScript, injectionTime: .atDocumentStart,
          forMainFrameOnly: true, in: world))
    }
    controller.addUserScript(
      WKUserScript(
        source: Self.readyScript(token: document.token), injectionTime: .atDocumentEnd,
        forMainFrameOnly: true, in: world))
    if let current = webView {
      view.addSubview(staging, positioned: .below, relativeTo: current)
    } else {
      view.addSubview(staging)
    }
    self.pane = pane
    startDialogsOver()
    try await withCheckedThrowingContinuation {
      (continuation: CheckedContinuation<Void, any Error>) in
      allowsDocumentLoad = true
      unserved = (url, page.html)
      loadingWebView = staging
      let navigation = staging.load(URLRequest(url: url))
      loadingWebView = nil
      guard let navigation else {
        allowsDocumentLoad = false
        unserved = nil
        tearDownWebView(staging)
        continuation.resume(throwing: Failure.navigationFailed)
        return
      }
      pending = Load(
        document: document, webView: staging, policy: page.policy, rules: rules,
        navigation: navigation, completion: continuation)
    }
  }

  func deliver(_ event: CanvasPageEvent) {
    guard let webView, let displayed, displayed.version.revision == event.revision,
      policy?.scriptsEnabled == true, policy?.bridgeEnabled == true
    else { return }
    webView.callAsyncJavaScript(
      "globalThis.zenoCanvasReceive?.(token, name, dataJSON);",
      arguments: ["token": displayed.token, "name": event.name, "dataJSON": event.dataJSON],
      in: nil, in: .page, completionHandler: nil)
  }

  func screenshot(fullPage: Bool) async throws -> CanvasScreenshot {
    guard let webView, displayed != nil else {
      throw CanvasRefusal(reason: "the canvas shows no page yet")
    }
    guard webView.window != nil, !webView.isHiddenOrHasHiddenAncestor, !webView.bounds.isEmpty
    else {
      throw CanvasRefusal(
        reason: "the canvas is not on screen in any window, so it has no picture to take")
    }
    if fullPage { return try await wholePage(of: webView) }
    let configuration = WKSnapshotConfiguration()
    configuration.afterScreenUpdates = true
    let image: NSImage = try await withCheckedThrowingContinuation { continuation in
      webView.takeSnapshot(with: configuration) { image, error in
        if let image {
          continuation.resume(returning: image)
        } else {
          let why = error?.localizedDescription ?? "it gave no reason"
          continuation.resume(
            throwing: CanvasRefusal(reason: "the web view took no picture: \(why)"))
        }
      }
    }
    return try Self.png(of: image)
  }

  /// Drawn from the web view's PDF of the page, because a snapshot leaves everything out of view
  /// blank. Making one neither scrolls the page nor lays it out again.
  private func wholePage(of webView: WKWebView) async throws -> CanvasScreenshot {
    let measured = try? await webView.callAsyncJavaScript(
      """
      const page = document.scrollingElement ?? document.documentElement;
      const overflows = page.scrollWidth > window.innerWidth;
      return [overflows ? page.scrollWidth : 0, page.scrollHeight];
      """, arguments: [:], in: nil, contentWorld: world)
    guard let css = measured as? [Double], css.count == 2, css[1] > 0 else {
      throw CanvasRefusal(reason: "the web view did not say how large its page is")
    }
    // A page no wider than its view takes the view's own width: zoomed, the page counts it in
    // whole CSS pixels and comes out a pixel short.
    let size = CGSize(
      width: max(css[0] * webView.pageZoom, webView.bounds.width),
      height: css[1] * webView.pageZoom)
    let scale = webView.window?.backingScaleFactor ?? 1
    let widthPx = (size.width * scale).rounded(.up)
    let heightPx = (size.height * scale).rounded(.up)
    guard widthPx * heightPx <= Self.mostPagePixels else {
      throw CanvasRefusal(
        reason: "the whole page is \(Int(widthPx)) by \(Int(heightPx)) px, more than the "
          + "\(Int(Self.mostPagePixels)) px one picture holds. Scroll it with "
          + "`zeno canvas scroll` and picture it a view at a time")
    }
    let configuration = WKPDFConfiguration()
    configuration.rect = CGRect(origin: .zero, size: size)
    let pdf: Data
    do {
      pdf = try await webView.pdf(configuration: configuration)
    } catch {
      throw CanvasRefusal(
        reason: "the web view took no picture of its page: \(error.localizedDescription)")
    }
    return try await Task.detached {
      try Self.png(ofPDF: pdf, widthPx: Int(widthPx), heightPx: Int(heightPx), scale: scale)
    }.value
  }

  /// Bounds the memory one picture takes, at 4 bytes a pixel, and the time to encode it, which has
  /// to end before whoever asked stops waiting.
  private static let mostPagePixels: CGFloat = 64_000_000

  private nonisolated static func png(
    ofPDF data: Data, widthPx: Int, heightPx: Int, scale: CGFloat
  ) throws -> CanvasScreenshot {
    guard let provider = CGDataProvider(data: data as CFData),
      let document = CGPDFDocument(provider), document.numberOfPages > 0,
      let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
      let context = CGContext(
        data: nil, width: widthPx, height: heightPx, bitsPerComponent: 8, bytesPerRow: 0,
        space: colorSpace, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
    else {
      throw CanvasRefusal(reason: "the web view's picture of its page could not be drawn")
    }
    context.setFillColor(.white)
    context.fill(CGRect(x: 0, y: 0, width: widthPx, height: heightPx))
    context.scaleBy(x: scale, y: scale)
    // WebKit cuts anything taller than 14,400 points, the most a PDF page holds, into several.
    var bottom = CGFloat(heightPx) / scale
    for number in 1...document.numberOfPages {
      guard let page = document.page(at: number) else {
        throw CanvasRefusal(reason: "the web view's picture of its page is missing a part")
      }
      let box = page.getBoxRect(.mediaBox)
      bottom -= box.height
      context.saveGState()
      context.translateBy(x: -box.minX, y: bottom - box.minY)
      context.clip(to: box)
      context.drawPDFPage(page)
      context.restoreGState()
    }
    guard let image = context.makeImage() else {
      throw CanvasRefusal(reason: "the web view's picture had no pixels")
    }
    return try png(of: image)
  }

  /// The image at its full pixel size, which `NSImage.size` in points would halve on a Retina
  /// display.
  static func png(of image: NSImage) throws -> CanvasScreenshot {
    guard let cgImage = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
      throw CanvasRefusal(reason: "the web view's picture had no pixels")
    }
    return try png(of: cgImage)
  }

  private nonisolated static func png(of cgImage: CGImage) throws -> CanvasScreenshot {
    let bitmap = NSBitmapImageRep(cgImage: cgImage)
    guard let png = bitmap.representation(using: .png, properties: [:]) else {
      throw CanvasRefusal(reason: "the picture could not be encoded as PNG")
    }
    return CanvasScreenshot(
      png: png, widthPx: UInt32(clamping: cgImage.width), heightPx: UInt32(clamping: cgImage.height)
    )
  }

  func cancelLoad() {
    guard let load = takePending() else { return }
    tearDownWebView(load.webView)
    load.completion.resume(throwing: CancellationError())
  }

  /// Tells the shell once the document has finished parsing (`DOMContentLoaded`), so an
  /// unrestricted page with an image or iframe that never answers is still shown promptly.
  private static func readyScript(token: String) -> String {
    """
    (() => {
      if (globalThis.zenoCanvasDocument !== "\(token)") return;
      try {
        window.webkit.messageHandlers.\(readyMessage).postMessage({token: "\(token)"});
      } catch {}
    })();
    """
  }

  /// The event the page's world sends this one, on `visualViewport`, after a call that reopened
  /// the document: reopening drops every listener on the window, this world's included, and
  /// `visualViewport` is an event target both worlds share that reopening leaves alone.
  private static let reopenedSignal = "zeno-canvas-reopened"

  private static let pageHardeningScript = """
    (() => {
      // WebKit runs this again in a document the page reopened, on the same window, where
      // everything below is already in place and cannot be defined a second time.
      const submit = Object.getOwnPropertyDescriptor(HTMLFormElement.prototype, "submit");
      if (!submit.configurable) return;
      Object.defineProperty(HTMLFormElement.prototype, "submit", {
        value: function() {},
        configurable: false,
        writable: false,
      });
      // Taken before the page's scripts can replace them.
      const apply = Reflect.apply;
      const dispatch = EventTarget.prototype.dispatchEvent;
      const Signal = Event;
      const shared = visualViewport;
      for (const name of ["open", "write", "writeln"]) {
        const native = Document.prototype[name];
        Object.defineProperty(Document.prototype, name, {
          value: function(...given) {
            try {
              return apply(native, this, given);
            } finally {
              apply(dispatch, shared, [new Signal("\(reopenedSignal)")]);
            }
          },
          configurable: false,
          writable: false,
        });
      }
    })();
    """

  /// What every page gets before its own scripts: link clicks handed to the shell, and, for a
  /// page kept off the network, the ways a document sends something out without a script.
  private static func documentScript(token: String, policy: CanvasPolicy) -> String {
    let offline = """
      for (const type of ["contextmenu", "drop", "dragover", "submit"]) {
          window.addEventListener(type, refuse, true);
        }
        window.addEventListener("DOMContentLoaded", disableFileInputs, {once: true});
      """
    return """
      (() => {
      globalThis.zenoCanvasDocument = "\(token)";
      // WebKit runs this again in a document the page reopened, where this world's globals
      // are still the first run's: its listeners are put back, and no second set is made.
      if (globalThis.zenoCanvasListens) return globalThis.zenoCanvasListens();

      // A page allowed the network may route its own links, as a single-page app does. The shell
      // still refuses a navigation that would replace the document.
      const ownsItsLinks = \(policy.allowNetwork);

      function leftToThePage(url) {
        const here = new URL(location.href);
        // Scheme and host rather than `origin`, which is "null" for a URL of a scheme the URL
        // parser does not know, whatever its host.
        if (ownsItsLinks && url.protocol === here.protocol && url.host === here.host) return true;
        if (!url.href.includes("#")) return false;
        url.hash = here.hash = "";
        return url.href === here.href;
      }

      function refuse(event) {
        event.preventDefault();
      }

      function disableFileInputs() {
        for (const control of document.querySelectorAll("input[type=file]")) {
          control.disabled = true;
        }
      }

      function interceptLink(event) {
        // A frame in a page allowed the network is a document of its own, which the shell lets
        // navigate, so its links are its own too.
        if (ownsItsLinks && window !== window.top) return;
        const anchor = event.composedPath().find(element =>
          element instanceof Element && ["a", "area"].includes(element.localName));
        if (!anchor) return;
        const href = anchor.getAttribute("href") ??
          anchor.getAttributeNS("http://www.w3.org/1999/xlink", "href");
        if (href === null) return;
        let url = null;
        try { url = new URL(href, anchor.baseURI); } catch {}
        // A link to a place in this document scrolls there and loads nothing.
        if (url !== null && leftToThePage(new URL(url.href))) return;

        event.preventDefault();
        if (url === null) return;
        if (!event.isTrusted || event.type !== "click" || event.button !== 0) return;
        try {
          window.webkit.messageHandlers.\(linkMessage).postMessage({
            token: globalThis.zenoCanvasDocument,
            url: url.href
          });
        } catch {}
      }

      // Adding a listener that is already there adds nothing, so this is safe to run again.
      function listen() {
        window.addEventListener("click", interceptLink, true);
        window.addEventListener("auxclick", interceptLink, true);
        \(policy.allowNetwork ? "" : offline)
      }

      listen();
      globalThis.zenoCanvasListens = listen;
      visualViewport.addEventListener("\(reopenedSignal)", listen);
      })();
      """
  }

  /// What tells the shell of a script that failed in the page: one that did not parse, an
  /// exception nothing caught, a rejected Promise nothing handled, and a `<script src>` that did
  /// not load. A script element's `error` does not bubble, so that one is heard while it is
  /// captured on its way to the element. WebKit gives no reason for it: a missing file, a
  /// network error and a load the policy blocks read alike. It runs in Zeno's own
  /// world after `documentScript`, whose token it sends, and only in the main frame: a frame is
  /// a document of its own.
  ///
  /// An `error` event a script made itself is not a failure and is left alone. WebKit does not
  /// mark its own `unhandledrejection` events as trusted, so those cannot be told from a
  /// script's, and all are taken: a page that wants a failure reported can cause one anyway.
  ///
  /// A script in the document that did not parse arrives as a `SyntaxError` with no stack,
  /// since nothing ran. One thrown by `JSON.parse` or `eval` has the stack of what called it.
  /// So does a script the page added itself that did not parse, which is therefore reported as
  /// an exception.
  ///
  /// WebKit runs it again in a document the page reopened, where this world's globals are
  /// still the first run's. It keeps the first run's listeners, since a second set would
  /// report every failure twice.
  private static let scriptErrorScript = """
    (() => {
      if (globalThis.zenoCanvasListensForFailures) return globalThis.zenoCanvasListensForFailures();
      const here = location.href.split("#")[0];

      function send(kind, message, line, column, source) {
        // A script that did not load keeps its URL even when it is the document's own: it has
        // no line in the document for an empty source to stand for.
        const own = kind !== "load" && typeof source === "string" && source.split("#")[0] === here;
        const from = typeof source === "string" && !own ? source : "";
        try {
          window.webkit.messageHandlers.\(scriptErrorMessage).postMessage({
            token: globalThis.zenoCanvasDocument,
            kind,
            message: String(message).slice(0, 4096),
            line: Number.isInteger(line) && line > 0 ? line : 0,
            column: Number.isInteger(column) && column > 0 ? column : 0,
            source: from.slice(0, 4096),
          });
        } catch {}
      }

      function failed(event) {
        if (!event.isTrusted || event.target !== window) return;
        const error = event.error;
        const parse = error?.name === "SyntaxError" && !error.stack;
        send(parse ? "parse" : "exception", event.message, event.lineno, event.colno,
          event.filename);
      }

      function described(reason) {
        try {
          if (typeof reason?.message === "string") {
            return (typeof reason.name === "string" ? reason.name + ": " : "") + reason.message;
          }
          return String(reason);
        } catch {
          return "a rejection whose reason could not be read";
        }
      }

      function notLoaded(event) {
        const script = event.target;
        if (!event.isTrusted || !(script instanceof HTMLScriptElement) || !script.src) return;
        send("load", "could not load " + script.src, 0, 0, script.src);
      }

      function rejected(event) {
        const reason = event.reason;
        send("rejection", described(reason), reason?.line, reason?.column, reason?.sourceURL);
      }

      // Adding a listener that is already there adds nothing, so this is safe to run again.
      function listen() {
        window.addEventListener("error", failed);
        window.addEventListener("error", notLoaded, true);
        window.addEventListener("unhandledrejection", rejected);
      }

      listen();
      globalThis.zenoCanvasListensForFailures = listen;
      visualViewport.addEventListener("\(reopenedSignal)", listen);
    })();
    """

  /// What gives a page `window.zeno`, before its own scripts run. The object and everything
  /// in it is frozen and the property cannot be redefined, so a script the page loads from
  /// elsewhere cannot stand in for it. The document's token stays inside this closure.
  static func bridgeScript(token: String, pane: PaneKey, page: CanvasPage) throws -> String {
    let info: [String: Any] = [
      "pane": pane.pane, "callsign": page.callsign,
      "opener": page.opener.isEmpty ? NSNull() : page.opener as Any,
      "title": page.title ?? "", "revision": page.revision,
    ]
    let literal = { (value: Any) in
      String(
        decoding: try JSONSerialization.data(
          withJSONObject: value, options: [.fragmentsAllowed, .sortedKeys]), as: UTF8.self)
    }
    return """
      (() => {
        // WebKit runs this again in a document the page reopened, on the same window, which
        // already has its `zeno` and cannot be given another.
        const placed = Object.getOwnPropertyDescriptor(window, "zeno");
        if (placed && !placed.configurable) return;
        const token = \(try literal(token));
        const handler = window.webkit.messageHandlers.\(bridgeMessage);
        const send = handler.postMessage.bind(handler);
        // Taken before the page's scripts can replace them.
        const {stringify, parse} = JSON;
        const {freeze, defineProperty} = Object;
        const {apply} = Reflect;
        const then = Promise.prototype.then;
        const rejected = Promise.reject.bind(Promise);
        const Failure = Error;
        const Misuse = TypeError;
        const report = window.reportError.bind(window);
        const resolved = Promise.resolve.bind(Promise);
        const listeners = new Map();

        function receive(document, event, dataJSON) {
          if (document !== token) return;
          const registered = listeners.get(event);
          if (!registered) return;
          const data = parse(dataJSON);
          for (const entry of [...registered]) {
            try {
              const answer = apply(entry.handler, undefined, [data]);
              apply(then, resolved(answer), [undefined, report]);
            } catch (error) {
              report(error);
            }
          }
        }
        defineProperty(window, "zenoCanvasReceive", {value: receive});

        // A refusal arrives as WebKit's own rejection, whose message is the sentence.
        function refused(why) {
          throw new Failure(typeof why === "string" ? why : String(why?.message ?? why));
        }

        function asked(message, answered) {
          return apply(then, send(message), [answered, refused]);
        }

        function optional(value, name) {
          if (value === undefined || value === null) return null;
          if (typeof value !== "string") throw new Misuse(name + " must be a string");
          return value;
        }

        const zeno = freeze({
          info: freeze(\(try literal(info))),
          on(event, handler) {
            if (typeof event !== "string" || !event || typeof handler !== "function")
              throw new Misuse("on needs an event name and a function");
            let registered = listeners.get(event);
            if (!registered) {
              registered = new Set();
              listeners.set(event, registered);
            }
            const entry = {handler};
            registered.add(entry);
            return () => {
              if (registered.delete(entry) && registered.size === 0) listeners.delete(event);
            };
          },
          post(body, options) {
            try {
              if (typeof body !== "string") throw new Misuse("the message must be a string");
              const {group, delivery} = options ?? {};
              return asked({
                token, call: "post", body,
                group: optional(group, "group"), delivery: optional(delivery, "delivery"),
              }, posted => freeze({group: posted.group, seq: posted.seq}));
            } catch (error) {
              return rejected(error);
            }
          },
          action(id, options) {
            try {
              if (typeof id !== "string") throw new Misuse("the action's id must be a string");
              const {pane, args} = options ?? {};
              const given = args === undefined || args === null ? "" : stringify(args);
              if (typeof given !== "string") throw new Misuse("args must be a JSON object");
              return asked({
                token, call: "action", id, args: given, pane: optional(pane, "pane"),
              }, ran => freeze({
                text: ran.text, json: ran.json === null ? null : parse(ran.json),
              }));
            } catch (error) {
              return rejected(error);
            }
          },
        });
        defineProperty(window, "zeno", {
          value: zeno, writable: false, configurable: false, enumerable: true,
        });
      })();
      """
  }

  /// Whether a message to the bridge is carried out, and as what call. A page is a document a
  /// model wrote, and every frame in it can reach the handler, so a message counts only from
  /// the main frame of this browser's own web view, at the origin of the pane it shows, holding
  /// the token of the document shown now, while that page's policy gives it the bridge. What
  /// it asks for is then held to the limits a canvas has, which the core and the daemon check
  /// again.
  static func admit(
    _ body: Any, from sender: BridgeSender, pane: PaneKey?, token: String?, bridgeEnabled: Bool
  ) -> Result<CanvasBridgeCall, BridgeRefusal> {
    func refuse(_ reason: String) -> Result<CanvasBridgeCall, BridgeRefusal> {
      .failure(BridgeRefusal(reason: reason))
    }
    guard bridgeEnabled else { return refuse("this canvas has no window.zeno") }
    guard sender.isThisWebView, let pane, sender.scheme == scheme, sender.host == pane.pane
    else { return refuse("window.zeno is for the canvas's own page") }
    guard sender.isMainFrame else {
      return refuse("window.zeno is for the canvas's page, not a frame in it")
    }
    guard let body = body as? [String: Any], let token, body["token"] as? String == token else {
      return refuse("this document is no longer the canvas's page")
    }
    /// A string, nothing, or a mistake: the page's script sends `null` for what was left out.
    func optional(_ name: String) -> Result<String?, BridgeRefusal> {
      switch body[name] {
      case nil, is NSNull: return .success(nil)
      case let text as String: return .success(text)
      default: return .failure(BridgeRefusal(reason: "\(name) must be a string"))
      }
    }
    switch body["call"] as? String {
    case "post":
      guard let text = body["body"] as? String else {
        return refuse("the message must be a string")
      }
      guard text.utf8.count <= largestPostBytes else {
        return refuse(
          "the message is \(text.utf8.count) bytes, over the \(largestPostBytes) a message may be")
      }
      return optional("group").flatMap { group in
        optional("delivery").map { .post(body: text, group: group, delivery: $0) }
      }
    case "action":
      guard let id = body["id"] as? String else {
        return refuse("the action's id must be a string")
      }
      guard !id.isEmpty else { return refuse("the action's id is empty") }
      guard !id.hasPrefix("core.") else {
        return refuse("\(id) is one of Zeno's own actions, and a canvas runs plugin actions only")
      }
      guard let args = body["args"] as? String else { return refuse("args must be a JSON object") }
      guard args.utf8.count <= largestArgsBytes else {
        return refuse(
          "the action's arguments are \(args.utf8.count) bytes, over the \(largestArgsBytes) a "
            + "canvas may pass")
      }
      guard
        args.isEmpty
          || (try? JSONSerialization.jsonObject(with: Data(args.utf8))) is [String: Any]
      else { return refuse("args must be a JSON object") }
      return optional("pane").map { .action(id: id, argsJSON: args, pane: $0) }
    default:
      return refuse("window.zeno has post and action")
    }
  }

  /// A script error as it is kept, if the message saying so counts: only from the main frame of
  /// this browser's own web view, at the origin of the pane it shows, holding the token of the
  /// document shown now. What it says is a page's own words, so each string is cut to what is
  /// kept of one.
  static func admitScriptError(
    _ body: Any, from sender: BridgeSender, pane: PaneKey?, token: String?
  )
    -> CanvasScriptError?
  {
    guard sender.isThisWebView, sender.isMainFrame, let pane, sender.scheme == scheme,
      sender.host == pane.pane, let body = body as? [String: Any], let token,
      body["token"] as? String == token,
      let kind = (body["kind"] as? String).flatMap(CanvasScriptError.Kind.init(rawValue:)),
      let message = body["message"] as? String
    else { return nil }
    func position(_ name: String) -> UInt32 {
      (body[name] as? NSNumber).flatMap { UInt32(exactly: $0.int64Value) } ?? 0
    }
    return CanvasScriptError(
      kind: kind,
      message: CanvasScriptErrors.cut(message, toBytes: CanvasScriptErrors.mostMessageBytes),
      line: position("line"), column: position("column"),
      source: CanvasScriptErrors.cut(
        body["source"] as? String ?? "", toBytes: CanvasScriptErrors.mostSourceBytes))
  }

  private func receive(ready message: WKScriptMessage) {
    guard message.name == Self.readyMessage, message.frameInfo.isMainFrame,
      let pending, message.webView === pending.webView, let pane,
      message.frameInfo.securityOrigin.protocol == Self.scheme,
      message.frameInfo.securityOrigin.host == pane.pane,
      let body = message.body as? [String: String], body["token"] == pending.document.token
    else { return }
    completePendingLoad(token: pending.document.token, waitForPaint: true)
  }

  private func receive(scriptError message: WKScriptMessage) {
    // A page's scripts run while its load is still pending, so that document counts.
    guard message.name == Self.scriptErrorMessage else { return }
    let document: Document?
    if let pending, message.webView === pending.webView {
      document = pending.document
    } else if let displayed, message.webView === webView {
      document = displayed
    } else {
      document = nil
    }
    guard let document else { return }
    let origin = message.frameInfo.securityOrigin
    let sender = BridgeSender(
      isMainFrame: message.frameInfo.isMainFrame,
      isThisWebView: true,
      scheme: origin.protocol, host: origin.host)
    guard
      let error = Self.admitScriptError(
        message.body, from: sender, pane: pane, token: document.token)
    else { return }
    onScriptError?(error, document.version.revision)
  }

  private func receive(
    bridged message: WKScriptMessage, reply: @escaping @MainActor @Sendable (Any?, String?) -> Void
  ) {
    let origin = message.frameInfo.securityOrigin
    let isPending = pending.map { message.webView === $0.webView } == true
    let isDisplayed = webView != nil && message.webView === webView
    let sender = BridgeSender(
      isMainFrame: message.frameInfo.isMainFrame,
      isThisWebView: isPending || isDisplayed,
      scheme: origin.protocol, host: origin.host)
    // A page's scripts run while its load is still pending, so that document's token counts,
    // and once a replacement is pending the previous document's calls are refused.
    let activeToken =
      isPending ? pending?.document.token : (pending == nil ? displayed?.token : nil)
    let bridgeEnabled =
      isPending ? pending?.policy.bridgeEnabled == true : policy?.bridgeEnabled == true
    let admitted = Self.admit(
      message.body, from: sender, pane: pane, token: activeToken, bridgeEnabled: bridgeEnabled)
    switch admitted {
    case .failure(let refusal):
      reply(nil, refusal.reason)
    case .success(let call):
      guard let onBridgeCall else { return reply(nil, "this canvas has closed") }
      onBridgeCall(call) { answer in
        switch answer {
        case .posted(let group, let seq):
          reply(["group": group, "seq": NSNumber(value: seq)], nil)
        case .ran(let text, let json):
          reply(["text": text, "json": json as Any? ?? NSNull()], nil)
        case .refused(let reason):
          reply(nil, reason)
        }
      }
    }
  }

  private func receive(_ message: WKScriptMessage) {
    guard message.name == Self.linkMessage, message.frameInfo.isMainFrame,
      let webView, message.webView === webView, let displayed,
      let body = message.body as? [String: String], body["token"] == displayed.token,
      let raw = body["url"], let url = URL(string: raw)
    else { return }
    onLink?(displayed.version.revision, url)
  }

  func webView(
    _ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
    preferences: WKWebpagePreferences,
    decisionHandler:
      @escaping @MainActor @Sendable (WKNavigationActionPolicy, WKWebpagePreferences)
      -> Void
  ) {
    let url = action.request.url
    if webView === self.webView, showsWeb {
      decisionHandler(decideWebNavigation(action, in: webView), preferences)
      return
    }
    let isStagingView = webView === pending?.webView || webView === loadingWebView
    let isOwnedView = webView === self.webView || isStagingView
    let activePolicy = isStagingView ? (pending?.policy ?? policy) : policy
    let inMainFrame =
      isOwnedView && action.targetFrame?.isMainFrame == true && !action.shouldPerformDownload
    if inMainFrame, isStagingView, allowsDocumentLoad, action.navigationType == .other, let url,
      url == unserved?.url
    {
      allowsDocumentLoad = false
      decisionHandler(.allow, preferences)
    } else if inMainFrame, action.navigationType != .reload,
      // A form that posts to a fragment of its own page is a load, which nothing would answer.
      action.navigationType != .formSubmitted, (action.request.httpMethod ?? "GET") == "GET",
      let url, Self.staysInDocument(url, shown: webView.url)
    {
      decisionHandler(.allow, preferences)
    } else if isOwnedView, activePolicy?.allowNetwork == true,
      action.targetFrame?.isMainFrame == false, !action.shouldPerformDownload,
      let scheme = url?.scheme?.lowercased(), Self.frameSchemes.contains(scheme)
    {
      decisionHandler(.allow, preferences)
    } else {
      onBlockedNavigation?(url)
      decisionHandler(.cancel, preferences)
    }
  }

  /// What a frame inside a page that is allowed the network may load: the web, and the
  /// documents a page makes for itself (`srcdoc`, `data:` and `blob:` URLs).
  private static let frameSchemes: Set<String> = ["http", "https", "about", "data", "blob"]

  static func isWeb(_ url: URL) -> Bool {
    ["http", "https"].contains(url.scheme?.lowercased() ?? "")
  }

  /// Where a URL canvas's page may go. The web loads in place, in this one web view: a link
  /// meant for a new window or tab opens here, since a canvas has neither. A Cmd-click and a
  /// scheme the Mac has a program for go to `onLink`, and a download is refused.
  private func decideWebNavigation(_ action: WKNavigationAction, in webView: WKWebView)
    -> WKNavigationActionPolicy
  {
    guard let url = action.request.url else { return .cancel }
    if action.shouldPerformDownload {
      onWebNotice?(.unshowable(url))
      return .cancel
    }
    guard let target = action.targetFrame else {
      openOutsideOrHere(action)
      return .cancel
    }
    guard target.isMainFrame else {
      return Self.frameSchemes.contains(url.scheme?.lowercased() ?? "") ? .allow : .cancel
    }
    guard Self.isWeb(url) else {
      // `about:blank` is where a web view starts, and a page may go back to it.
      if url.scheme?.lowercased() == "about" { return .allow }
      // Not handed to the system, as a local page's mail link is: a site's script can click
      // its own link, and nothing here tells that from a person's click.
      onBlockedNavigation?(url)
      return .cancel
    }
    if action.navigationType == .linkActivated, action.modifierFlags.contains(.command),
      let displayed
    {
      onLink?(displayed.version.revision, url)
      return .cancel
    }
    switch redirect?(url) ?? .go {
    case .go:
      return .allow
    case .to(let elsewhere):
      // The same request at another address, so a form's method and body go with it.
      var request = action.request
      request.url = elsewhere
      webView.load(request)
      return .cancel
    case .wait:
      held = action.request
      return .cancel
    }
  }

  /// A navigation that asked for a window of its own.
  private func openOutsideOrHere(_ action: WKNavigationAction) {
    guard let url = action.request.url, Self.isWeb(url) else {
      onBlockedNavigation?(action.request.url)
      return
    }
    if action.modifierFlags.contains(.command), let displayed {
      onLink?(displayed.version.revision, url)
    } else {
      webView?.load(action.request)
    }
  }

  func webView(
    _ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
    decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void
  ) {
    guard webView === self.webView, showsWeb else { return decisionHandler(.allow) }
    let attachment =
      (response.response as? HTTPURLResponse)?
      .value(forHTTPHeaderField: "Content-Disposition")?
      .lowercased().hasPrefix("attachment") == true
    guard !response.canShowMIMEType || attachment else { return decisionHandler(.allow) }
    // Allowing it would start a download or draw nothing, and a canvas keeps no downloads.
    if response.isForMainFrame { onWebNotice?(.unshowable(response.response.url)) }
    decisionHandler(.cancel)
  }

  func open(_ url: URL, inPlaceOf waited: URL?) {
    guard let webView, showsWeb, Self.isWeb(url) else { return }
    unreached = nil
    var request = URLRequest(url: url)
    if let held, let waited, held.url == waited {
      request = held
      request.url = url
    }
    held = nil
    webView.load(request)
  }

  func step(_ step: CanvasStep) {
    guard let webView, showsWeb else { return }
    switch step {
    case .focusURL:
      break
    case .reload:
      if webView.isLoading {
        webView.stopLoading()
      } else if let unreached {
        open(unreached)
      } else {
        webView.reload()
      }
    case .back:
      webView.goBack()
    case .forward:
      webView.goForward()
    }
  }

  /// A load of a URL canvas's page that ended early. A navigation Zeno or the page itself
  /// stopped is not a failure, and neither is a response refused as unshowable, which has
  /// been said already.
  private func webLoadFailed(_ error: any Error) {
    let failure = error as NSError
    let stopped =
      (failure.domain == NSURLErrorDomain && failure.code == NSURLErrorCancelled)
      || (failure.domain == "WebKitErrorDomain" && [102, 204].contains(failure.code))
    guard !stopped else { return }
    let url = failure.userInfo[NSURLErrorFailingURLErrorKey] as? URL
    unreached = url
    onWebNotice?(.failed(failure.localizedDescription, url))
  }

  func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
    if webView === self.webView, showsWeb {
      unreached = nil
      startDialogsOver()
      onWebNotice?(.committed(webView.url))
      return
    }
    guard let pending, webView === pending.webView, pending.navigation === navigation else {
      return
    }
    let token = pending.document.token
    let timeoutMs = readyTimeoutMs
    self.pending?.timeoutTask?.cancel()
    self.pending?.timeoutTask = Task { @MainActor [weak self] in
      try? await Task.sleep(for: .milliseconds(timeoutMs))
      guard !Task.isCancelled else { return }
      self?.completePendingLoad(token: token, waitForPaint: false)
    }
  }

  /// Whether going to `url` only moves within the document at `shown`: the same URL apart
  /// from a fragment, which WebKit scrolls to without loading anything.
  static func staysInDocument(_ url: URL, shown: URL?) -> Bool {
    guard let shown, url.scheme == scheme, url.fragment != nil,
      var target = URLComponents(url: url, resolvingAgainstBaseURL: false),
      var current = URLComponents(url: shown, resolvingAgainstBaseURL: false)
    else { return false }
    target.fragment = nil
    current.fragment = nil
    return target == current
  }

  /// The page for a request the web view makes of this scheme: the document `load` is
  /// navigating to, once, and nothing for any other URL.
  private func takePage(for request: URLRequest, in webView: WKWebView) -> String? {
    let isStagingView = webView === pending?.webView || webView === loadingWebView
    guard isStagingView, let unserved, request.url == unserved.url,
      request.mainDocumentURL == unserved.url
    else { return nil }
    self.unserved = nil
    return unserved.html
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    guard let pending, webView === pending.webView, pending.navigation === navigation else {
      return
    }
    completePendingLoad(token: pending.document.token, waitForPaint: true)
  }

  private func completePendingLoad(token: String, waitForPaint: Bool) {
    guard let pending, pending.document.token == token else { return }
    if !waitForPaint {
      finishPendingLoad(token: token, snapshot: nil)
      return
    }
    guard !pending.painting else { return }
    self.pending?.painting = true
    let staging = pending.webView
    let css = appearance?.css
    // Apply the current theme variables before taking the snapshot so themed pages (such as
    // Markdown) paint with the terminal's palette before swapping in front.
    let capture: @MainActor () -> Void = { [weak self] in
      guard let self, self.pending?.document.token == token else { return }
      staging.takeSnapshot(with: nil) { [weak self] image, _ in
        MainActor.assumeIsolated {
          self?.finishPendingLoad(token: token, snapshot: image)
        }
      }
    }
    if let css, !pending.policy.allowNavigation {
      staging.callAsyncJavaScript(
        """
        if (globalThis.zenoCanvasDocument !== token) return;
        for (const [name, value] of Object.entries(css)) {
          document.documentElement.style.setProperty(name, value);
        }
        """,
        arguments: ["token": token, "css": css], in: nil, in: world
      ) { _ in
        MainActor.assumeIsolated { capture() }
      }
    } else {
      capture()
    }
  }

  private func finishPendingLoad(token: String, snapshot: NSImage?) {
    guard let pending, pending.document.token == token, let load = takePending() else { return }
    onBeforeSwap?(load.webView, snapshot)
    let focusWindow = focusedWindow(for: webView)
    load.webView.isStaging = false
    if let old = webView { tearDownWebView(old) }
    webView = load.webView
    policy = load.policy
    activeRules = load.rules
    dataStore = load.webView.configuration.websiteDataStore
    displayed = load.document
    focusWindow?.makeFirstResponder(load.webView)
    load.completion.resume()
  }

  func webView(
    _ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
    withError error: any Error
  ) {
    if webView === self.webView, showsWeb { return webLoadFailed(error) }
    guard let load = takeLoad(navigation) else { return }
    tearDownWebView(load.webView)
    load.completion.resume(throwing: Failure.navigationFailed)
  }

  func webView(
    _ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error
  ) {
    if webView === self.webView, showsWeb { return webLoadFailed(error) }
    guard let load = takeLoad(navigation) else { return }
    tearDownWebView(load.webView)
    load.completion.resume(throwing: Failure.navigationFailed)
  }

  private func takePending() -> Load? {
    guard let pending else { return nil }
    self.pending = nil
    pending.timeoutTask?.cancel()
    allowsDocumentLoad = false
    unserved = nil
    return pending
  }

  private func takeLoad(_ navigation: WKNavigation?) -> Load? {
    guard let pending, pending.navigation === navigation else { return nil }
    return takePending()
  }

  func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
    if let pending, webView === pending.webView {
      let interrupted = takePending()
      if let interrupted {
        tearDownWebView(interrupted.webView)
        onContentLost?(interrupted.document.version)
        interrupted.completion.resume(throwing: Failure.navigationFailed)
      }
      return
    }
    guard webView === self.webView else { return }
    let lost = displayed
    displayed = nil
    if let lost { onContentLost?(lost.version) }
  }

  func webView(
    _ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
    for action: WKNavigationAction, windowFeatures: WKWindowFeatures
  ) -> WKWebView? {
    // Nil either way: no canvas opens a window. A URL canvas's page goes there itself instead.
    if webView === self.webView, showsWeb {
      openOutsideOrHere(action)
    } else {
      onBlockedNavigation?(action.request.url)
    }
    return nil
  }

  /// Whether `webView` shows a page that may ask the person something. Only a page allowed
  /// the network may: for any other, a dialog is answered as dismissed without being shown.
  private func asksThePerson(_ webView: WKWebView) -> Bool {
    if webView === self.webView { return policy?.allowNetwork == true }
    if let pending, webView === pending.webView { return pending.policy.allowNetwork }
    return false
  }

  /// Whether a dialog `webView`'s page raises is shown. One from a document whose dialogs the
  /// person stopped is answered as dismissed, like one from a page that may not ask.
  private func showsDialogs(_ webView: WKWebView) -> Bool {
    asksThePerson(webView) && !dialogLimit.stopped
  }

  /// A new document is on its way into the web view, and its dialogs are its own.
  private func startDialogsOver() {
    dialogLimit = CanvasDialogLimit()
    dialogDocument &+= 1
  }

  /// What a dialog's sheet calls once answered, for the document that raised it.
  private func dialogAnswer() -> @MainActor (_ stop: Bool) -> Void {
    let document = dialogDocument
    return { [weak self] stop in
      guard let self, self.dialogDocument == document else { return }
      self.dialogLimit.answered(at: self.now(), stop: stop)
    }
  }

  /// What a dialog says, led by the site saying it for a URL canvas's page: the sheet is on
  /// Zeno's window, and a site's words must not read as Zeno's.
  private func said(_ message: String, by frame: WKFrameInfo) -> String {
    showsWeb ? "\(frame.securityOrigin.host) says:\n\n\(message)" : message
  }

  // WebKit's async requirements avoid changes in how Swift imports the completion handlers.
  func webView(
    _ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
    initiatedByFrame frame: WKFrameInfo
  ) async {
    guard showsDialogs(webView) else { return }
    let answered = dialogAnswer()
    await withCheckedContinuation { continuation in
      dialogs.alert(
        said(message, by: frame), offersStop: dialogLimit.offersStop(at: now()),
        in: webView.window
      ) { stop in
        answered(stop)
        continuation.resume()
      }
    }
  }

  func webView(
    _ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
    initiatedByFrame frame: WKFrameInfo
  ) async -> Bool {
    guard showsDialogs(webView) else { return false }
    let answered = dialogAnswer()
    return await withCheckedContinuation { continuation in
      dialogs.confirm(
        said(message, by: frame), offersStop: dialogLimit.offersStop(at: now()),
        in: webView.window
      ) { agreed, stop in
        answered(stop)
        continuation.resume(returning: agreed)
      }
    }
  }

  func webView(
    _ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String,
    defaultText: String?, initiatedByFrame frame: WKFrameInfo
  ) async -> String? {
    guard showsDialogs(webView) else { return nil }
    let answered = dialogAnswer()
    return await withCheckedContinuation { continuation in
      dialogs.prompt(
        said(prompt, by: frame), defaultText: defaultText,
        offersStop: dialogLimit.offersStop(at: now()), in: webView.window
      ) { text, stop in
        answered(stop)
        continuation.resume(returning: text)
      }
    }
  }

  func webView(
    _ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor @Sendable ([URL]?) -> Void
  ) {
    guard asksThePerson(webView) else { return completionHandler(nil) }
    dialogs.chooseFiles(
      multiple: parameters.allowsMultipleSelection, directories: parameters.allowsDirectories,
      in: webView.window, done: completionHandler)
  }

  /// No canvas gets the camera or the microphone, and none is asked about.
  func webView(
    _ webView: WKWebView, requestMediaCapturePermissionFor origin: WKSecurityOrigin,
    initiatedByFrame frame: WKFrameInfo, type: WKMediaCaptureType,
    decisionHandler: @escaping @MainActor @Sendable (WKPermissionDecision) -> Void
  ) {
    decisionHandler(.deny)
  }

  func scrollPosition() async -> NSPoint? {
    guard let webView, let displayed, !showsWeb else { return nil }
    let result = try? await webView.callAsyncJavaScript(
      """
      if (globalThis.zenoCanvasDocument === token) return [window.scrollX, window.scrollY];
      """,
      arguments: ["token": displayed.token], in: nil, contentWorld: world)
    guard let point = result as? [Double], point.count == 2 else { return nil }
    return NSPoint(x: point[0], y: point[1])
  }

  func update(appearance: CanvasAppearance, scrollTo: NSPoint?) {
    self.appearance = appearance
    background = appearance.background.color
    // A site draws itself: none of Zeno's colors or fonts are set on it.
    guard let webView, let displayed, !showsWeb else { return }
    webView.underPageBackgroundColor = appearance.background.color
    var arguments: [String: Any] = ["token": displayed.token, "css": appearance.css]
    if let scrollTo {
      arguments["scroll"] = [scrollTo.x, scrollTo.y]
    } else {
      arguments["scroll"] = NSNull()
    }
    webView.callAsyncJavaScript(
      """
      if (globalThis.zenoCanvasDocument !== token) return;
      for (const [name, value] of Object.entries(css)) {
        document.documentElement.style.setProperty(name, value);
      }
      if (scroll !== null) window.scrollTo({left: scroll[0], top: scroll[1], behavior: "instant"});
      """,
      arguments: arguments, in: nil, in: world)
  }

  func setZoom(_ zoom: CGFloat) {
    self.zoom = zoom
    if let webView, webView.pageZoom != zoom { webView.pageZoom = zoom }
    if let staging = pending?.webView, staging.pageZoom != zoom { staging.pageZoom = zoom }
  }

  func scroll(_ movement: CanvasScroll) {
    guard let webView, let displayed else { return }
    webView.callAsyncJavaScript(
      """
      if (token !== null && globalThis.zenoCanvasDocument !== token) return;
      switch (movement) {
        case "top": window.scrollTo(0, 0); break;
        case "bottom": window.scrollTo(0, document.scrollingElement.scrollHeight); break;
        case "pageUp": window.scrollBy(0, -window.innerHeight); break;
        case "pageDown": window.scrollBy(0, window.innerHeight); break;
      }
      """,
      arguments: [
        "token": showsWeb ? NSNull() : displayed.token as Any, "movement": movement.rawValue,
      ],
      in: nil, in: world)
  }

  func scroll(to target: CanvasScrollTarget) async throws -> CanvasScrolled {
    guard let webView, let displayed else {
      throw CanvasRefusal(reason: "the canvas shows no page yet")
    }
    var arguments: [String: Any] = [
      "token": showsWeb ? NSNull() : displayed.token as Any, "y": NSNull(), "selector": NSNull(),
      "pages": NSNull(),
    ]
    switch target {
    case .y(let cssPx): arguments["y"] = cssPx
    case .selector(let selector): arguments["selector"] = selector
    case .pages(let pages): arguments["pages"] = pages
    }
    let answer: Any?
    do {
      answer = try await webView.callAsyncJavaScript(
        """
        if (token !== null && globalThis.zenoCanvasDocument !== token) return "changed";
        const page = document.scrollingElement ?? document.documentElement;
        if (selector !== null) {
          let found;
          try { found = document.querySelector(selector); } catch { return "invalid"; }
          if (!found) return "unmatched";
          if (found.getClientRects().length === 0) return "undrawn";
          found.scrollIntoView({block: "start", inline: "nearest", behavior: "instant"});
        } else {
          const top = pages !== null ? window.scrollY + pages * window.innerHeight : y;
          window.scrollTo({
            left: window.scrollX, top: Math.max(0, Math.min(top, page.scrollHeight)),
            behavior: "instant",
          });
        }
        return [window.scrollY, page.scrollHeight, window.innerHeight];
        """,
        arguments: arguments, in: nil, contentWorld: world)
    } catch {
      throw CanvasRefusal(
        reason: "the web view did not scroll its page: \(error.localizedDescription)")
    }
    if let at = answer as? [Double], at.count == 3 {
      return CanvasScrolled(yCssPx: at[0], heightCssPx: at[1], visibleCssPx: at[2])
    }
    let selector = if case .selector(let selector) = target { selector } else { "" }
    switch answer as? String {
    case "invalid":
      throw CanvasRefusal(
        reason: "'\(selector)' is not top, bottom, a number of pixels or a CSS selector")
    case "unmatched":
      throw CanvasRefusal(reason: "nothing on the page matches '\(selector)'; nothing moved")
    case "undrawn":
      throw CanvasRefusal(
        reason: "the page does not draw what '\(selector)' matches; nothing moved")
    default:
      throw CanvasRefusal(reason: "the canvas's page changed before it could scroll; ask again")
    }
  }

  func selectAll() {
    guard let webView, let responder = webView.window?.firstResponder as? NSView,
      responder === webView || responder.isDescendant(of: webView)
    else { return }
    responder.tryToPerform(#selector(NSText.selectAll(_:)), with: nil)
  }

  func find(_ text: String, forward: Bool, then: @escaping @MainActor @Sendable (Bool) -> Void) {
    guard let webView else { return }
    let configuration = WKFindConfiguration()
    configuration.caseSensitive = false
    configuration.backwards = !forward
    configuration.wraps = true
    webView.find(text, configuration: configuration) { then($0.matchFound) }
  }

  func clearFind() {
    // WebKit leaves its selection in place when asked to find an empty string.
    webView?.callAsyncJavaScript(
      "getSelection()?.removeAllRanges()", arguments: [:], in: nil, in: world)
  }

  func discardPage() {
    discardWebView()
  }

  func tearDown() {
    discardWebView()
    prepared = nil
    onLink = nil
    onBlockedNavigation = nil
    onContentLost = nil
    onBridgeCall = nil
    onScriptError = nil
    onWebState = nil
    onWebNotice = nil
    redirect = nil
  }

  private func tearDownWebView(_ webView: WKWebView) {
    let controller = webView.configuration.userContentController
    controller.removeScriptMessageHandler(forName: Self.linkMessage, contentWorld: world)
    controller.removeScriptMessageHandler(forName: Self.scriptErrorMessage, contentWorld: world)
    controller.removeScriptMessageHandler(forName: Self.readyMessage, contentWorld: world)
    controller.removeScriptMessageHandler(forName: Self.bridgeMessage, contentWorld: .page)
    webView.navigationDelegate = nil
    webView.uiDelegate = nil
    webView.stopLoading()
    webView.removeFromSuperview()
  }

  private func discardWebView() {
    if let load = takePending() {
      tearDownWebView(load.webView)
      load.completion.resume(throwing: CancellationError())
    }
    displayed = nil
    policy = nil
    activeRules = nil
    dataStore = nil
    unreached = nil
    held = nil
    for observation in observations { observation.invalidate() }
    observations = []
    guard let webView else { return }
    self.webView = nil
    tearDownWebView(webView)
  }
}
