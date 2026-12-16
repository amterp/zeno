import AppKit
import Network
import Testing
import WebKit

@testable import ZenoMac

/// A real `WKCanvasBrowser` showing a URL canvas's page, served by a listener on 127.0.0.1 that
/// the test starts: nothing here reaches the network. Each test keeps its website data in a
/// store of its own, which it removes.
@Suite("a URL canvas's web view", .serialized)
@MainActor
struct CanvasURLWebKitTests {
  @Test("a URL canvas's page is given nothing a local canvas's page is")
  func nothingOfZenos() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(body: "<!doctype html><title>Site</title><p>hello</p>")
    try await LoadedURLCanvas.with(server, "/") { canvas in
      let color = RGB(red: 0.1, green: 0.2, blue: 0.3)
      canvas.browser.update(
        appearance: CanvasAppearance(
          background: color, foreground: color, accent: color, fontFamily: nil, fontSize: 13,
          codeColors: [:]),
        scrollTo: nil)

      #expect(try await canvas.asPage("return location.href") == "\(canvas.origin)/")
      #expect(try await canvas.asPage("return typeof window.zeno") == "undefined")
      #expect(
        try await canvas.asPage(
          """
          const handlers = window.webkit?.messageHandlers;
          return String(handlers?.\(WKCanvasBrowser.bridgeMessage) === undefined
            && handlers?.zenoCanvasLink === undefined);
          """) == "true")
      #expect(
        try await canvas.asPage(
          """
          return getComputedStyle(document.documentElement).getPropertyValue("--zeno-background")
            + document.documentElement.style.cssText;
          """) == "")
      // The world Zeno's own scripts run in for a local page holds nothing for this one.
      let marked = try await canvas.webView.callAsyncJavaScript(
        "return typeof globalThis.zenoCanvasDocument;", arguments: [:], in: nil,
        contentWorld: .world(name: "Zeno Canvas"))
      #expect(marked as? String == "undefined")
      #expect(canvas.webView.configuration.userContentController.userScripts.isEmpty)
      #expect(
        canvas.webView.configuration.urlSchemeHandler(forURLScheme: WKCanvasBrowser.scheme) == nil)
      // A local canvas's origin answers nothing here.
      #expect(
        try await canvas.asPage(
          """
          try {
            await fetch("zeno-canvas://\(LoadedURLCanvas.pane.pane)/");
            return "answered";
          } catch { return "refused"; }
          """) == "refused")
    }
  }

  @Test("a link loads in place, and back, forward and reload move through what was shown")
  func navigatesInPlace() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(body: #"<!doctype html><a id="next" href="/next">next</a>"#)
    server.pages["/next"] = .init(body: "<!doctype html><title>Next</title><p>next</p>")
    try await LoadedURLCanvas.with(server, "/") { canvas in

      try await canvas.click("next")
      try await canvas.arrives(at: "/next")
      try await eventually("the page's title") { canvas.heard.states.last?.title == "Next" }
      #expect(canvas.heard.states.last?.canGoBack == true)

      canvas.browser.step(.back)
      try await canvas.arrives(at: "/")
      #expect(canvas.heard.states.last?.canGoForward == true)
      #expect(
        canvas.heard.notices.suffix(2) == [
          .committed(URL(string: "\(canvas.origin)/next")),
          .committed(URL(string: "\(canvas.origin)/")),
        ], "each page names its address as it arrives")
      canvas.browser.step(.forward)
      try await canvas.arrives(at: "/next")

      let before = server.paths().filter { $0 == "/next" }.count
      canvas.browser.step(.reload)
      try await canvas.arrives(at: "/next")
      try await eventually("the reload") {
        server.paths().filter { $0 == "/next" }.count == before + 1
      }
      #expect(canvas.heard.refused.isEmpty)
      #expect(canvas.heard.opened.isEmpty)
    }
  }

  @Test("a link or a script that asks for a new window gets its page here, and no window")
  func popupsLoadInPlace() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(
      body: #"<!doctype html><a id="blank" target="_blank" href="/blank">blank</a>"#)
    server.pages["/blank"] = .init(body: "<!doctype html><p>blank</p>")
    server.pages["/opened"] = .init(body: "<!doctype html><p>opened</p>")
    try await LoadedURLCanvas.with(server, "/") { canvas in
      let views = { canvas.browser.view.subviews.count }
      #expect(views() == 1)

      try await canvas.click("blank")
      try await canvas.arrives(at: "/blank")
      _ = try await canvas.asPage(#"window.open("/opened"); return "asked";"#)
      try await canvas.arrives(at: "/opened")
      #expect(views() == 1)
      #expect(canvas.heard.opened.isEmpty)
    }
  }

  @Test("a download and a file WebKit cannot show are refused and said, and the page stays")
  func downloadsAreRefused() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(
      body: """
        <!doctype html>
        <a id="zip" href="/file.zip">zip</a>
        <a id="attached" href="/attached">attached</a>
        <a id="saved" download href="/saved">saved</a>
        """)
    server.pages["/file.zip"] = .init(body: "PK", type: "application/zip")
    server.pages["/attached"] = .init(
      body: "<p>attached</p>", headers: ["Content-Disposition": "attachment; filename=a.html"])
    try await LoadedURLCanvas.with(server, "/") { canvas in

      for (link, path) in [("zip", "/file.zip"), ("attached", "/attached"), ("saved", "/saved")] {
        try await canvas.click(link)
        let refused = CanvasWebNotice.unshowable(URL(string: "\(canvas.origin)\(path)"))
        try await eventually("\(path) to be refused") { canvas.heard.notices.contains(refused) }
      }
      #expect(canvas.webView.url?.path == "/")
      #expect(try await canvas.asPage("return location.pathname") == "/")
    }
  }

  @Test("a page that does not load is said, and Reload tries its address again")
  func failedLoad() async throws {
    let server = try LoopbackServer()
    let dead = server.port
    server.stop()
    try await LoadedURLCanvas.with(origin: "http://127.0.0.1:\(dead)", "/gone") { canvas in
      let failures = {
        canvas.heard.notices.filter {
          if case .failed(_, let url) = $0 { return url?.path == "/gone" }
          return false
        }.count
      }
      try await eventually("the failure") { failures() == 1 }
      canvas.browser.step(.reload)
      try await eventually("the second failure") { failures() == 2 }
    }
  }

  @Test("a navigation the view redirects goes there instead, and one it holds goes nowhere")
  func redirects() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    try await LoadedURLCanvas.with(server, "/") { canvas in
      let elsewhere = try #require(URL(string: "\(canvas.origin)/elsewhere"))
      canvas.browser.redirect = { url in
        switch url.path {
        case "/asked": .to(elsewhere)
        case "/held": .wait
        default: .go
        }
      }
      canvas.browser.open(try #require(URL(string: "\(canvas.origin)/asked")))
      try await canvas.arrives(at: "/elsewhere")
      canvas.browser.open(try #require(URL(string: "\(canvas.origin)/held")))
      canvas.browser.open(try #require(URL(string: "\(canvas.origin)/after")))
      try await canvas.arrives(at: "/after")
      #expect(!server.paths().contains("/asked"))
      #expect(!server.paths().contains("/held"))
    }
  }

  @Test("a site whose certificate nothing vouches for is not shown, and the strip says so")
  func untrustedCertificate() async throws {
    let site = try await UntrustedSite()
    defer { site.stop() }
    try await LoadedURLCanvas.with(origin: "https://127.0.0.1:\(site.port)", "/") { canvas in
      try await eventually("the refusal") {
        canvas.heard.notices.contains {
          if case .failed(_, let url) = $0 { return url?.scheme == "https" }
          return false
        }
      }
      // The connection ends at the handshake: no request is sent for the site to answer, and
      // nothing of the site is drawn.
      #expect(site.requests == 0)
      #expect(canvas.webView.url?.scheme != "https")
      #expect(canvas.heard.refused.isEmpty)
    }
  }

  @Test("a form posted to an address the view redirects arrives there with its body")
  func redirectedFormKeepsItsBody() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(
      body: """
        <!doctype html>
        <form id="asked" method="post" action="/asked"><input name="k" value="v"></form>
        <form id="held" method="post" action="/held"><input name="k" value="held"></form>
        """)
    try await LoadedURLCanvas.with(server, "/") { canvas in
      let elsewhere = try #require(URL(string: "\(canvas.origin)/elsewhere"))
      var holding = false
      canvas.browser.redirect = { url in
        switch url.path {
        case "/asked":
          return .to(elsewhere)
        case "/held":
          holding = true
          return .wait
        default:
          return .go
        }
      }
      _ = try await canvas.asPage("document.getElementById('asked').submit();")
      try await canvas.arrives(at: "/elsewhere")
      #expect(server.posts(to: "/elsewhere") == ["POST k=v"])

      // A navigation the view holds, as while a forward is being made, is the same request
      // once the view says where it goes.
      canvas.webView.load(URLRequest(url: try #require(URL(string: "\(canvas.origin)/"))))
      try await eventually("the form's page again") {
        server.paths().filter { $0 == "/" }.count == 2 && !canvas.webView.isLoading
      }
      _ = try await canvas.asPage("document.getElementById('held').submit();")
      try await eventually("the held navigation") { holding }
      let reached = try #require(URL(string: "\(canvas.origin)/reached"))
      canvas.browser.open(reached, inPlaceOf: try #require(URL(string: "\(canvas.origin)/held")))
      try await canvas.arrives(at: "/reached")
      #expect(server.posts(to: "/reached") == ["POST k=held"])
      #expect(!server.paths().contains("/asked"))
      #expect(!server.paths().contains("/held"))
    }
  }

  @Test("only web addresses load: any other scheme is refused, typed or linked")
  func otherSchemes() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(
      body: #"<!doctype html><a id="mail" href="mailto:somebody@example.invalid">mail</a>"#)
    try await LoadedURLCanvas.with(server, "/") { canvas in
      canvas.browser.open(try #require(URL(string: "file:///etc/hosts")))
      canvas.browser.open(
        try #require(URL(string: "zeno-canvas://\(LoadedURLCanvas.pane.pane)/")))
      try await canvas.click("mail")
      try await eventually("the mail link to leave the page") {
        !(canvas.heard.opened + canvas.heard.refused).isEmpty
      }
      // A script clicked it, and nothing tells that from a person's click, so it opens nothing.
      #expect(canvas.heard.refused == ["mailto:somebody@example.invalid"])
      #expect(canvas.heard.opened.isEmpty)
      #expect(canvas.webView.url?.path == "/")
    }
  }

  @Test("a site's dialog names the site, and one web view gives a later page nothing it held")
  func dialogsAndPolicyChanges() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/"] = .init(body: "<!doctype html><p>site</p>")
    let dialogs = RecordingDialogs()
    let data = CanvasWebsiteData(identifier: UUID())
    do {
      // One browser, as one pane has: an HTML canvas with the bridge, written as a URL canvas,
      // then refused by a change of `canvas_policy`.
      let browser = WKCanvasBrowser(dialogs: dialogs, websiteData: data)
      defer { browser.tearDown() }
      browser.view.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
      browser.onBridgeCall = { _, _ in Issue.record("a later page reached the bridge") }
      let pane = PaneKey(daemon: "local", pane: "p1w3r07bsd")
      let local = CanvasPolicy(
        loadSchemes: ["zeno-canvas", "data", "blob", "about"], scriptsEnabled: true,
        externalLinkSchemes: ["http", "https", "mailto"], allowNetwork: true, bridgeEnabled: true)
      try await browser.prepare(local)
      try await browser.load(
        CanvasPage(revision: 1, kind: .html, title: nil, html: "<p>local</p>", policy: local),
        for: pane, generation: 1)
      let first = try #require(browser.focusTarget as? WKWebView)
      let bridged = try await first.callAsyncJavaScript(
        "return typeof window.zeno;", arguments: [:], in: nil, contentWorld: .page)
      #expect(bridged as? String == "object")

      let web = CanvasPolicy(
        loadSchemes: [], scriptsEnabled: true, externalLinkSchemes: ["http", "https", "mailto"],
        allowNetwork: true, allowNavigation: true, persistentStore: true)
      try await browser.prepare(web)
      try await browser.load(
        CanvasPage(
          revision: 2, kind: .url, title: nil, html: "", url: "http://127.0.0.1:\(server.port)/",
          policy: web),
        for: pane, generation: 1)
      let second = try #require(browser.focusTarget as? WKWebView)
      #expect(second !== first)
      try await eventually("the site") { second.url?.path == "/" && !second.isLoading }
      let probe =
        "const handlers = window.webkit?.messageHandlers; return [typeof window.zeno, "
        + "typeof handlers?.zenoCanvasBridge, typeof handlers?.zenoCanvasLink].join(' ');"
      let unbridged = try await second.callAsyncJavaScript(
        probe, arguments: [:], in: nil, contentWorld: .page)
      #expect(unbridged as? String == "undefined undefined undefined")
      #expect(second.configuration.userContentController.userScripts.isEmpty)
      _ = try await second.callAsyncJavaScript(
        #"alert("Zeno needs your password");"#, arguments: [:], in: nil, contentWorld: .page)
      #expect(dialogs.calls == ["alert 127.0.0.1 says:\n\nZeno needs your password"])

      // A second dialog offers to stop the site's dialogs, and taking that lasts until the
      // web view goes to another document.
      dialogs.stopsWhenOffered = true
      let repeated = try await second.callAsyncJavaScript(
        #"alert("again"); return String(confirm("and again?"));"#, arguments: [:], in: nil,
        contentWorld: .page)
      #expect(repeated as? String == "false")
      #expect(dialogs.calls.count == 2)
      #expect(dialogs.offered == [false, true])
      dialogs.stopsWhenOffered = false
      second.load(URLRequest(url: try #require(URL(string: "http://127.0.0.1:\(server.port)/"))))
      try await eventually("the site again") { server.paths().count == 2 && !second.isLoading }
      _ = try await second.callAsyncJavaScript(
        #"alert("a new page");"#, arguments: [:], in: nil, contentWorld: .page)
      #expect(dialogs.calls.last == "alert 127.0.0.1 says:\n\na new page")
      #expect(dialogs.offered == [false, true, false])

      let refusal = CanvasPolicy(
        loadSchemes: ["zeno-canvas", "data", "blob", "about"], scriptsEnabled: false,
        externalLinkSchemes: ["http", "https", "mailto"])
      try await browser.prepare(refusal)
      try await browser.load(
        CanvasPage(revision: 2, kind: .url, title: nil, html: "<p>refused</p>", policy: refusal),
        for: pane, generation: 2)
      let third = try #require(browser.focusTarget as? WKWebView)
      #expect(third !== second)
      #expect(third.url?.scheme == WKCanvasBrowser.scheme)
      #expect(!third.configuration.websiteDataStore.isPersistent)
      #expect(!third.configuration.defaultWebpagePreferences.allowsContentJavaScript)
      let before = server.paths().count
      browser.open(try #require(URL(string: "http://127.0.0.1:\(server.port)/again")))
      browser.step(.reload)
      try await Task.sleep(for: .milliseconds(300))
      #expect(server.paths().count == before)
    }
    await LoadedURLCanvas.remove(data)
  }

  @Test("a cookie outlives its web view in the canvases' store, until the data is cleared")
  func persistentStore() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/set"] = .init(
      body: "<!doctype html><p>set</p>", headers: ["Set-Cookie": "seen=yes; Max-Age=3600"])
    let data = CanvasWebsiteData(identifier: UUID())
    try await LoadedURLCanvas.with(server, "/set", data: data, removesData: false) { _ in }
    try await LoadedURLCanvas.with(server, "/kept", data: data) { second in
      #expect(server.header("cookie", of: "/kept") == "seen=yes")
      await data.clear()
      second.browser.open(try #require(URL(string: "\(second.origin)/cleared")))
      try await second.arrives(at: "/cleared")
      #expect(server.header("cookie", of: "/cleared") == nil)
    }
  }

  @Test("the canvases' store is named by the install's home, so two installs share none")
  func storeIdentity() {
    let one = CanvasWebsiteData.identifier(forHome: "/Users/somebody/.zeno")
    #expect(one == CanvasWebsiteData.identifier(forHome: "/Users/somebody/.zeno"))
    #expect(one != CanvasWebsiteData.identifier(forHome: "/Users/somebody/.zeno-dev"))
    #expect(UUID(uuidString: one.uuidString) == one)
  }
}

@MainActor
private struct LoadedURLCanvas {
  static let pane = PaneKey(daemon: "local", pane: "p1w3r07bsd")
  static let policy = CanvasPolicy(
    loadSchemes: [], scriptsEnabled: true, externalLinkSchemes: ["http", "https", "mailto"],
    allowNetwork: true, allowNavigation: true, persistentStore: true)

  /// What the browser told its view, in order.
  final class Heard {
    var states: [CanvasWebState] = []
    var notices: [CanvasWebNotice] = []
    var arrivedThrough = 0
    var refused: [String] = []
    var opened: [String] = []
  }

  let browser: WKCanvasBrowser
  let webView: WKWebView
  let heard = Heard()
  let origin: String

  /// Runs `body` with a canvas showing `path` of `server`, once that page has arrived.
  static func with(
    _ server: LoopbackServer, _ path: String, data: CanvasWebsiteData? = nil,
    removesData: Bool = true, _ body: @MainActor (LoadedURLCanvas) async throws -> Void
  ) async throws {
    try await with(
      origin: "http://127.0.0.1:\(server.port)", path, data: data, removesData: removesData
    ) { canvas in
      try await canvas.arrives(at: path)
      try await body(canvas)
    }
  }

  /// Runs `body` with a canvas sent to `path` of `origin`, then removes its website data: WebKit
  /// refuses to remove a store a web view still holds, so the canvas is let go of first.
  static func with(
    origin: String, _ path: String, data: CanvasWebsiteData? = nil, removesData: Bool = true,
    _ body: @MainActor (LoadedURLCanvas) async throws -> Void
  ) async throws {
    let data = data ?? CanvasWebsiteData(identifier: UUID())
    let ended: Result<Void, any Error>
    do {
      let canvas = try await LoadedURLCanvas(origin: origin, path, data: data)
      do {
        try await body(canvas)
        ended = .success(())
      } catch {
        ended = .failure(error)
      }
      canvas.browser.tearDown()
    }
    if removesData { await remove(data) }
    try ended.get()
  }

  private init(origin: String, _ path: String, data: CanvasWebsiteData) async throws {
    self.origin = origin
    browser = WKCanvasBrowser(websiteData: data)
    let heard = self.heard
    browser.onWebState = { heard.states.append($0) }
    browser.onWebNotice = { heard.notices.append($0) }
    browser.onBlockedNavigation = { heard.refused.append($0?.absoluteString ?? "nil") }
    browser.onLink = { _, url in heard.opened.append(url.absoluteString) }
    browser.onBridgeCall = { _, _ in Issue.record("a URL canvas's page reached the bridge") }
    browser.view.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    do {
      try await browser.prepare(Self.policy)
      try await browser.load(
        CanvasPage(
          revision: 1, kind: .url, title: nil, html: "", url: "\(origin)\(path)",
          policy: Self.policy, callsign: "otter", opener: "p1opener"),
        for: Self.pane, generation: 1)
      webView = try #require(browser.focusTarget as? WKWebView)
    } catch {
      browser.tearDown()
      throw error
    }
    #expect(webView.configuration.websiteDataStore.identifier == data.identifier)
  }

  func arrives(at path: String) async throws {
    let address = URL(string: "\(origin)\(path)")
    let committed = CanvasWebNotice.committed(address)
    do {
      try await eventually("a navigation to finish at \(path)") {
        heard.notices[heard.arrivedThrough...].contains(committed)
          && webView.url == address && !webView.isLoading
      }
      heard.arrivedThrough = heard.notices.count
    } catch {
      Issue.record(
        """
        WebKit URL: \(String(describing: webView.url)), isLoading: \(webView.isLoading).
        Notices since the last arrival: \(heard.notices[heard.arrivedThrough...])
        """)
      throw error
    }
  }

  /// The string a function body returns when run in the page's own world, as its scripts run.
  func asPage(_ body: String) async throws -> String? {
    try await webView.callAsyncJavaScript(body, arguments: [:], in: nil, contentWorld: .page)
      as? String
  }

  func click(_ id: String) async throws {
    _ = try await webView.callAsyncJavaScript(
      "document.getElementById(id).click();", arguments: ["id": id], in: nil,
      contentWorld: .page)
  }

  /// WebKit lets go of a store a moment after its last web view has gone.
  static func remove(_ data: CanvasWebsiteData) async {
    var refusal = ""
    for _ in 0..<200 {
      do {
        try await WKWebsiteDataStore.remove(forIdentifier: data.identifier)
        return
      } catch {
        refusal = String(describing: error)
      }
      try? await Task.sleep(for: .milliseconds(50))
    }
    Issue.record("the test's website data store \(data.identifier) was not removed: \(refusal)")
  }
}

/// An HTTPS listener on 127.0.0.1 whose certificate it signed itself, made when the test runs so
/// that no key is kept in the repository. The identity is held in memory and no keychain is
/// touched.
@MainActor
final class UntrustedSite {
  private enum Failure: Error {
    case openssl(String)
    case identity(OSStatus)
    case listener
  }

  let port: UInt16
  /// How many connections got as far as sending something over TLS, which a client that
  /// refuses the certificate never does.
  var requests: Int { heard.count }
  private let heard: Heard
  private let listener: NWListener

  @MainActor
  private final class Heard {
    var count = 0
  }

  init() async throws {
    let directory = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-untrusted-site-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: directory) }
    let key = directory.appendingPathComponent("key.pem").path
    let certificate = directory.appendingPathComponent("certificate.pem").path
    let bundle = directory.appendingPathComponent("identity.p12")
    try Self.openssl([
      "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=127.0.0.1",
      "-keyout", key, "-out", certificate,
    ])
    try Self.openssl([
      "pkcs12", "-export", "-inkey", key, "-in", certificate, "-out", bundle.path,
      "-passout", "pass:zeno",
    ])
    var imported: CFArray?
    let status = SecPKCS12Import(
      try Data(contentsOf: bundle) as CFData,
      [kSecImportExportPassphrase: "zeno", kSecImportToMemoryOnly: true] as CFDictionary,
      &imported)
    guard status == errSecSuccess,
      let first = (imported as? [[String: Any]])?.first,
      let identity = first[kSecImportItemIdentity as String],
      let wrapped = sec_identity_create(identity as! SecIdentity)
    else { throw Failure.identity(status) }

    let tls = NWProtocolTLS.Options()
    sec_protocol_options_set_local_identity(tls.securityProtocolOptions, wrapped)
    let parameters = NWParameters(tls: tls)
    parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
    listener = try NWListener(using: parameters)
    let started = AsyncStream<Bool>.makeStream()
    listener.stateUpdateHandler = { state in
      switch state {
      case .ready: started.continuation.yield(true)
      case .failed, .cancelled: started.continuation.yield(false)
      default: break
      }
    }
    let heard = Heard()
    self.heard = heard
    listener.newConnectionHandler = { connection in
      connection.start(queue: .main)
      connection.receive(minimumIncompleteLength: 1, maximumLength: 4096) { data, _, _, _ in
        MainActor.assumeIsolated {
          if data?.isEmpty == false { heard.count += 1 }
        }
        connection.cancel()
      }
    }
    listener.start(queue: .main)
    var ready = false
    for await state in started.stream {
      ready = state
      break
    }
    guard ready, let port = listener.port?.rawValue else {
      listener.cancel()
      throw Failure.listener
    }
    self.port = port
  }

  func stop() {
    listener.cancel()
  }

  private static func openssl(_ arguments: [String]) throws {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/openssl")
    process.arguments = arguments
    let said = Pipe()
    process.standardOutput = said
    process.standardError = said
    try process.run()
    let output = said.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    guard process.terminationStatus == 0 else {
      throw Failure.openssl(String(decoding: output, as: UTF8.self))
    }
  }
}
