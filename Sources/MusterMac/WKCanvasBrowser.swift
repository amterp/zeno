import AppKit
import CryptoKit
import WebKit

/// The dialogs a page allowed the network may raise, each answered through `done`. Behind a
/// protocol because a sheet needs a window on screen, which no test has.
@MainActor
protocol CanvasDialogs {
  func alert(_ message: String, in window: NSWindow?, done: @escaping @MainActor () -> Void)
  func confirm(_ message: String, in window: NSWindow?, done: @escaping @MainActor (Bool) -> Void)
  func prompt(
    _ message: String, defaultText: String?, in window: NSWindow?,
    done: @escaping @MainActor (String?) -> Void)
  func chooseFiles(
    multiple: Bool, directories: Bool, in window: NSWindow?,
    done: @escaping @MainActor ([URL]?) -> Void)
}

/// Sheets on the pane's window. A page in no window is answered as if the person dismissed
/// the dialog, since there is nowhere to ask.
struct SheetCanvasDialogs: CanvasDialogs {
  func alert(_ message: String, in window: NSWindow?, done: @escaping @MainActor () -> Void) {
    guard let window else { return done() }
    let alert = NSAlert()
    alert.messageText = message
    alert.beginSheetModal(for: window) { _ in done() }
  }

  func confirm(_ message: String, in window: NSWindow?, done: @escaping @MainActor (Bool) -> Void) {
    guard let window else { return done(false) }
    let alert = NSAlert()
    alert.messageText = message
    alert.addButton(withTitle: "OK")
    alert.addButton(withTitle: "Cancel")
    alert.beginSheetModal(for: window) { done($0 == .alertFirstButtonReturn) }
  }

  func prompt(
    _ message: String, defaultText: String?, in window: NSWindow?,
    done: @escaping @MainActor (String?) -> Void
  ) {
    guard let window else { return done(nil) }
    let alert = NSAlert()
    alert.messageText = message
    alert.addButton(withTitle: "OK")
    alert.addButton(withTitle: "Cancel")
    let field = NSTextField(string: defaultText ?? "")
    field.frame = NSRect(x: 0, y: 0, width: 260, height: 24)
    alert.accessoryView = field
    alert.window.initialFirstResponder = field
    alert.beginSheetModal(for: window) {
      done($0 == .alertFirstButtonReturn ? field.stringValue : nil)
    }
  }

  func chooseFiles(
    multiple: Bool, directories: Bool, in window: NSWindow?,
    done: @escaping @MainActor ([URL]?) -> Void
  ) {
    guard let window else { return done(nil) }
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
    // WebKit handles key equivalents before AppKit tries the main menu. Decline them here so
    // the menu gets its shortcuts and any remaining key reaches KeyboardWindow.sendEvent.
    override func performKeyEquivalent(with event: NSEvent) -> Bool { false }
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
    let navigation: WKNavigation
    let completion: CheckedContinuation<Void, any Error>
  }

  /// Answers the web view's requests for `muster-canvas:` URLs. Held by the web view's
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

  let view = NSView(frame: .zero)
  private let dialogs: any CanvasDialogs
  private let world = WKContentWorld.world(name: "Muster Canvas")
  private var webView: WKWebView?
  private var policy: CanvasPolicy?
  /// A policy and the rules that hold a page to its `loadSchemes`: nil only for a policy that
  /// allows the network, which has nothing to hold it to.
  private var prepared: (policy: CanvasPolicy, rules: WKContentRuleList?)?
  private var pending: Load?
  private var displayed: Document?
  /// The page `load` is navigating to and has not yet handed to the web view.
  private var unserved: (url: URL, html: String)?
  private var allowsDocumentLoad = false
  private var zoom: CGFloat = 1
  private var background: NSColor?

  var focusTarget: NSView? { webView }
  var onLink: ((UInt64, URL) -> Void)?
  var onBlockedNavigation: ((URL?) -> Void)?
  var onContentLost: ((CanvasDocumentVersion) -> Void)?

  init(dialogs: any CanvasDialogs = SheetCanvasDialogs()) {
    self.dialogs = dialogs
  }

  private static let linkMessage = "musterCanvasLink"
  static let scheme = "muster-canvas"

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
        forIdentifier: "muster-canvas-\(digest)", encodedContentRuleList: json)
    else { throw Failure.rulesUnavailable }
    try Task.checkCancellation()
    prepared = (policy, rules)
  }

  private func install(_ policy: CanvasPolicy, rules: WKContentRuleList?) {
    let focusWindow: NSWindow? = webView.flatMap { old in
      guard let window = old.window, let responder = window.firstResponder as? NSView,
        responder === old || responder.isDescendant(of: old)
      else { return nil }
      return window
    }
    // A page continues to run under its original rules until its web view is discarded.
    discardWebView()
    let configuration = WKWebViewConfiguration()
    configuration.websiteDataStore =
      policy.allowNetwork
      ? .nonPersistent() : Self.storeWithoutPreconnect() ?? .nonPersistent()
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
    if let rules { controller.add(rules) }
    controller.add(LinkHandler(browser: self), contentWorld: world, name: Self.linkMessage)
    configuration.setURLSchemeHandler(PageServer(browser: self), forURLScheme: Self.scheme)

    let webView = CanvasWebView(frame: view.bounds, configuration: configuration)
    webView.autoresizingMask = [.width, .height]
    webView.allowsLinkPreview = false
    webView.navigationDelegate = self
    webView.uiDelegate = self
    webView.pageZoom = zoom
    // Web Inspector reads and runs anything in the page, so only a page already allowed
    // everything gets it.
    webView.isInspectable = policy.allowNetwork && policy.scriptsEnabled
    if let background { webView.underPageBackgroundColor = background }
    self.webView = webView
    self.policy = policy
    view.addSubview(webView)
    focusWindow?.makeFirstResponder(webView)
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
    if policy != page.policy {
      guard let prepared, prepared.policy == page.policy,
        prepared.rules != nil || prepared.policy.allowNetwork
      else { throw Failure.rulesUnavailable }
      install(prepared.policy, rules: prepared.rules)
      self.prepared = nil
    }
    guard let webView else { throw Failure.rulesUnavailable }
    let document = Document(version: .init(revision: page.revision, generation: generation))
    let controller = webView.configuration.userContentController
    controller.removeAllUserScripts()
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
    displayed = nil
    try await withCheckedThrowingContinuation {
      (continuation: CheckedContinuation<Void, any Error>) in
      allowsDocumentLoad = true
      unserved = (url, page.html)
      guard let navigation = webView.load(URLRequest(url: url)) else {
        allowsDocumentLoad = false
        unserved = nil
        continuation.resume(throwing: Failure.navigationFailed)
        return
      }
      pending = Load(document: document, navigation: navigation, completion: continuation)
    }
  }

  /// The event the page's world sends this one, on `visualViewport`, after a call that reopened
  /// the document: reopening drops every listener on the window, this world's included, and
  /// `visualViewport` is an event target both worlds share that reopening leaves alone.
  private static let reopenedSignal = "muster-canvas-reopened"

  private static let pageHardeningScript = """
    (() => {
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
      globalThis.musterCanvasDocument = "\(token)";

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
            token: globalThis.musterCanvasDocument,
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
      visualViewport.addEventListener("\(reopenedSignal)", listen);
      """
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
    let inMainFrame =
      webView === self.webView && action.targetFrame?.isMainFrame == true
      && !action.shouldPerformDownload
    if inMainFrame, allowsDocumentLoad, action.navigationType == .other, let url,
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
    } else if webView === self.webView, policy?.allowNetwork == true,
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
    guard webView === self.webView, let unserved, request.url == unserved.url,
      request.mainDocumentURL == unserved.url
    else { return nil }
    self.unserved = nil
    return unserved.html
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    guard let load = takeLoad(navigation) else { return }
    displayed = load.document
    load.completion.resume()
  }

  func webView(
    _ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
    withError error: any Error
  ) {
    takeLoad(navigation)?.completion.resume(throwing: Failure.navigationFailed)
  }

  func webView(
    _ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error
  ) {
    takeLoad(navigation)?.completion.resume(throwing: Failure.navigationFailed)
  }

  private func takeLoad(_ navigation: WKNavigation?) -> Load? {
    guard let pending, pending.navigation === navigation else { return nil }
    self.pending = nil
    allowsDocumentLoad = false
    unserved = nil
    return pending
  }

  func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
    guard webView === self.webView else { return }
    let interrupted = pending.flatMap { takeLoad($0.navigation) }
    let lost = interrupted?.document ?? displayed
    displayed = nil
    if let lost { onContentLost?(lost.version) }
    interrupted?.completion.resume(throwing: Failure.navigationFailed)
  }

  func webView(
    _ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
    for action: WKNavigationAction, windowFeatures: WKWindowFeatures
  ) -> WKWebView? {
    onBlockedNavigation?(action.request.url)
    return nil
  }

  /// Whether `webView` shows a page that may ask the person something. Only a page allowed
  /// the network may: for any other, a dialog is answered as dismissed without being shown.
  private func asksThePerson(_ webView: WKWebView) -> Bool {
    webView === self.webView && policy?.allowNetwork == true
  }

  func webView(
    _ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor @Sendable () -> Void
  ) {
    guard asksThePerson(webView) else { return completionHandler() }
    dialogs.alert(message, in: webView.window, done: completionHandler)
  }

  func webView(
    _ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor @Sendable (Bool) -> Void
  ) {
    guard asksThePerson(webView) else { return completionHandler(false) }
    dialogs.confirm(message, in: webView.window, done: completionHandler)
  }

  func webView(
    _ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String,
    defaultText: String?, initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor @Sendable (String?) -> Void
  ) {
    guard asksThePerson(webView) else { return completionHandler(nil) }
    dialogs.prompt(prompt, defaultText: defaultText, in: webView.window, done: completionHandler)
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
    guard let webView, let displayed else { return nil }
    let result = try? await webView.callAsyncJavaScript(
      """
      if (globalThis.musterCanvasDocument === token) return [window.scrollX, window.scrollY];
      """,
      arguments: ["token": displayed.token], in: nil, contentWorld: world)
    guard let point = result as? [Double], point.count == 2 else { return nil }
    return NSPoint(x: point[0], y: point[1])
  }

  func update(appearance: CanvasAppearance, scrollTo: NSPoint?) {
    background = appearance.background.color
    guard let webView, let displayed else { return }
    webView.underPageBackgroundColor = appearance.background.color
    var arguments: [String: Any] = ["token": displayed.token, "css": appearance.css]
    if let scrollTo {
      arguments["scroll"] = [scrollTo.x, scrollTo.y]
    } else {
      arguments["scroll"] = NSNull()
    }
    webView.callAsyncJavaScript(
      """
      if (globalThis.musterCanvasDocument !== token) return;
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
  }

  func scroll(_ movement: CanvasScroll) {
    guard let webView, let displayed else { return }
    webView.callAsyncJavaScript(
      """
      if (globalThis.musterCanvasDocument !== token) return;
      switch (movement) {
        case "top": window.scrollTo(0, 0); break;
        case "bottom": window.scrollTo(0, document.scrollingElement.scrollHeight); break;
        case "pageUp": window.scrollBy(0, -window.innerHeight); break;
        case "pageDown": window.scrollBy(0, window.innerHeight); break;
      }
      """,
      arguments: ["token": displayed.token, "movement": movement.rawValue],
      in: nil, in: world)
  }

  func selectAll() {
    guard let webView, let responder = webView.window?.firstResponder as? NSView,
      responder === webView || responder.isDescendant(of: webView)
    else { return }
    responder.tryToPerform(#selector(NSText.selectAll(_:)), with: nil)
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
  }

  private func discardWebView() {
    if let pending {
      takeLoad(pending.navigation)?.completion.resume(throwing: CancellationError())
    }
    displayed = nil
    policy = nil
    guard let webView else { return }
    self.webView = nil
    webView.configuration.userContentController.removeScriptMessageHandler(
      forName: Self.linkMessage, contentWorld: world)
    webView.navigationDelegate = nil
    webView.uiDelegate = nil
    webView.stopLoading()
    webView.removeFromSuperview()
  }
}
