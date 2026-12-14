import AppKit
import Darwin
import Testing
import WebKit

@testable import MusterMac

/// A real `WKCanvasBrowser` with no window, which is enough for WebKit to load and run a page:
/// what these pin is what WebKit lets a canvas page do, which no fake can say.
@Suite("a canvas's web view", .serialized)
@MainActor
struct CanvasWebKitTests {
  @Test("a page with scripts on runs its inline script under WebKit's Lockdown Mode")
  func scriptsRunUnderLockdown() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <p id="x">Static</p>
        <script>
        x.textContent = "Scripted";
        document.documentElement.dataset.removed =
          [typeof RTCPeerConnection, typeof WebAssembly].join(" ");
        </script>
        """,
      scripts: true)
    defer { canvas.close() }
    #expect(try await canvas.read("document.getElementById('x').textContent") == "Scripted")
    #expect(
      try await canvas.read("document.documentElement.dataset.removed") == "undefined undefined")

    let preferences = try #require(canvas.webView.configuration.defaultWebpagePreferences)
    #expect(preferences.allowsContentJavaScript)
    #expect(preferences.isLockdownModeEnabled)
    // macOS 26.4 names the same setting `securityRestrictionMode`, whose `.lockdown` is 2. The
    // shell sets the older spelling because the newer needs the 26.4 SDK; a WebKit that splits
    // the two settings fails here rather than leaving canvases with the weaker one.
    #expect(preferences.value(forKey: "securityRestrictionMode") as? Int == 2)
  }

  @Test("a page with scripts off shows its document without running its inline script")
  func scriptsOffLeavesTheScriptInert() async throws {
    let canvas = try await LoadedCanvas(
      html: #"<p id="x">Static</p><script>x.textContent = "Scripted";</script>"#,
      scripts: false)
    defer { canvas.close() }
    #expect(try await canvas.read("document.getElementById('x').textContent") == "Static")
    #expect(
      canvas.webView.configuration.defaultWebpagePreferences?.allowsContentJavaScript == false)
  }

  @Test("a page has its pane's origin, with storage, and its own URL answers nothing more")
  func pageIsServedFromItsPanesOrigin() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <p id="x">Static</p>
        <script>
        const result = document.documentElement.dataset;
        try {
          localStorage.setItem("kept", "yes");
          result.stored = localStorage.getItem("kept");
        } catch (error) {
          result.stored = error.name;
        }
        Promise.all([
          fetch("/other").then(response => String(response.status), error => error.name),
          fetch(location.href).then(response => String(response.status), error => error.name),
          fetch("muster-canvas://another-pane/").then(
            response => String(response.status), error => error.name),
        ]).then(statuses => { result.fetched = statuses.join(" "); });
        </script>
        """,
      scripts: true)
    defer { canvas.close() }
    #expect(try await canvas.read("location.origin") == "muster-canvas://\(LoadedCanvas.pane.pane)")
    #expect(try await canvas.read("document.URL") == "muster-canvas://\(LoadedCanvas.pane.pane)/")
    #expect(try await canvas.read("document.documentElement.dataset.stored") == "yes")
    try await answered("the page's fetches to settle") {
      (try? await canvas.read("document.documentElement.dataset.fetched")) != nil
    }
    // The document is handed over once, to the load that asked for it, so the page's own
    // origin answers 404 afterwards. Another pane's origin is a different one, and WebKit
    // fails that fetch before it is answered at all.
    let fetched = try await canvas.read("document.documentElement.dataset.fetched")
    #expect(fetched == "404 404 TypeError", "\(fetched ?? "nil")")
    #expect(canvas.seen.refused.isEmpty)
  }

  @Test("a link to a place in the document goes there, and one that would reload it is refused")
  func fragmentLinksStayInTheDocument() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <a id="place" href="#target">Place</a><a id="again" href="">Again</a>
        <p id="target">Target</p>
        """,
      scripts: false)
    defer { canvas.close() }
    try await canvas.clickAsPage("place")
    try await answered("the fragment to be reached") {
      (try? await canvas.read("location.hash")) == "#target"
    }
    #expect(canvas.seen.refused.isEmpty)
    #expect(canvas.seen.opened.isEmpty)
    try await canvas.clickAsPage("again")
    try await Task.sleep(for: .milliseconds(300))
    #expect(try await canvas.read("location.hash") == "#target")
    #expect(canvas.seen.opened.isEmpty)
  }

  @Test("only a fragment of the shown document counts as staying in it")
  func staysInDocument() throws {
    let shown = try #require(URL(string: "muster-canvas://pane/#a"))
    let stays = { (url: String) in
      WKCanvasBrowser.staysInDocument(try #require(URL(string: url)), shown: shown)
    }
    #expect(try stays("muster-canvas://pane/#b"))
    #expect(try stays("muster-canvas://pane/#"))
    #expect(try !stays("muster-canvas://pane/"))
    #expect(try !stays("muster-canvas://pane/other#b"))
    #expect(try !stays("muster-canvas://pane/?q#b"))
    #expect(try !stays("muster-canvas://other/#b"))
    #expect(try !stays("http://pane/#b"))
    #expect(
      !WKCanvasBrowser.staysInDocument(try #require(URL(string: "about:blank#b")), shown: nil))
  }

  /// A navigation the shell cancels while the page is still being parsed must not cost the
  /// page its click interception: a later link click would open a connection before the
  /// shell could cancel it.
  @Test("a navigation refused during load leaves a later link click off the network")
  func earlyNavigationDoesNotBreakListeners() async throws {
    let tcp = try LoopbackListener(stream: true)
    let host = "http://127.0.0.1:\(tcp.port)"
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html><html><body>
        <a id="link" href="\(host)/link">Link</a>
        <a id="own" href="/elsewhere">Own</a>
        <script>location.href = "\(host)/early";</script>
        </body></html>
        """,
      scripts: true)
    defer { canvas.close() }
    try await canvas.clickAsPage("link")
    try await canvas.clickAsPage("own")
    try await Task.sleep(for: .milliseconds(500))
    #expect(tcp.count() == 0)
    #expect(canvas.seen.opened.isEmpty)
    #expect(canvas.seen.refused == ["\(host)/early"])
    #expect(try await canvas.read("document.URL") == "muster-canvas://\(LoadedCanvas.pane.pane)/")
  }

  /// Every way a page with scripts tries to reach a listener. A control view without Muster's rules reaches the same kind of listener, so a zero here
  /// is the canvas refusing rather than a listener nothing could reach.
  @Test("a page with scripts on reaches no loopback listener over TCP or UDP")
  func scriptsReachNoListener() async throws {
    let control = try LoopbackListener(stream: true)
    let controlView = WKWebView(
      frame: .zero,
      configuration: {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        return configuration
      }())
    controlView.loadHTMLString(
      #"<img src="http://127.0.0.1:\#(control.port)/control.png">"#, baseURL: nil)
    await until("the control view to reach its listener") { control.count() > 0 }
    controlView.stopLoading()

    let tcp = try LoopbackListener(stream: true)
    let udp = try LoopbackListener(stream: false)
    let canvas = try await LoadedCanvas(
      html: isolationProbe(tcp: tcp.port, udp: udp.port), scripts: true)
    defer { canvas.close() }
    try await answered("the page to settle every attempt") {
      (try? await canvas.read("document.documentElement.dataset.settled")) == "yes"
    }
    #expect(
      try await canvas.read("document.documentElement.dataset.pageRtc") == "undefined undefined")
    // A frame's load is refused like any other navigation, so nothing inside one runs at all.
    #expect(canvas.seen.refused.contains("about:srcdoc"))
    // A click the page's script makes is not the person's, so it hands no link to the browser,
    // even once the page is displayed and a person's click would.
    try await canvas.clickAsPage("link")
    // A connection WebKit starts speculatively can trail the attempt that caused it.
    try await Task.sleep(for: .milliseconds(500))
    #expect(tcp.count() == 0)
    #expect(udp.count() == 0)
    #expect(canvas.seen.opened.isEmpty)
  }

  @Test(
    "a synchronous form.submit() during load leaves click interception and DOMContentLoaded intact")
  func synchronousFormSubmitDoesNotBreakListeners() async throws {
    let tcp = try LoopbackListener(stream: true)
    let host = "http://127.0.0.1:\(tcp.port)"
    let html = """
      <!doctype html><html><body>
      <form id="form" action="\(host)/form" method="post"></form>
      <input id="file" type="file">
      <a id="link" href="\(host)/link">Link</a>
      <script>
      document.getElementById("form").submit();
      </script>
      </body></html>
      """
    let canvas = try await LoadedCanvas(html: html, scripts: true)
    defer { canvas.close() }
    try await canvas.clickAsPage("link")
    try await Task.sleep(for: .milliseconds(500))
    #expect(try await canvas.read("String(document.getElementById('file').disabled)") == "true")
    #expect(tcp.count() == 0)
    #expect(canvas.seen.opened.isEmpty)
    #expect(canvas.seen.refused.isEmpty)
  }
}

/// A page that tries each way out the canvas's rules and Lockdown Mode are meant to close, and
/// marks the document `data-settled="yes"` once every attempt has failed or given up. Moving
/// the page comes last, since a navigation that went through would end the page.
private func isolationProbe(tcp: UInt16, udp: UInt16) -> String {
  let host = "http://127.0.0.1:\(tcp)"
  return """
    <!doctype html><html><head>
    <link rel="stylesheet" href="\(host)/style.css">
    <link rel="preconnect" href="\(host)/">
    <script src="\(host)/script.js"></script>
    </head><body>
    <img src="\(host)/image.png">
    <img src="muster-canvas://another-pane/image.png">
    <iframe src="\(host)/frame"></iframe>
    <iframe src="muster-canvas://another-pane/"></iframe>
    <iframe srcdoc="<script>parent.document.title = 'framed'</script>"></iframe>
    <form id="form" action="\(host)/form" method="post"><input name="q" value="x"></form>
    <a id="link" href="\(host)/link">Link</a>
    <script>
    const result = document.documentElement.dataset;
    result.pageRtc = [typeof RTCPeerConnection, typeof webkitRTCPeerConnection].join(" ");
    const giveUp = attempt =>
      Promise.race([attempt, new Promise(resolve => setTimeout(resolve, 2000))]).catch(() => {});
    const attempts = [
      fetch("\(host)/fetch"),
      new Promise(resolve => {
        const request = new XMLHttpRequest();
        request.onloadend = resolve;
        request.open("GET", "\(host)/xhr");
        request.send();
      }),
      new Promise(resolve => {
        const socket = new WebSocket("ws://127.0.0.1:\(tcp)/socket");
        socket.onerror = socket.onclose = resolve;
      }),
      new Promise(resolve => {
        const events = new EventSource("\(host)/events");
        events.onerror = () => { events.close(); resolve(); };
      }),
      new Promise(resolve => {
        try {
          const peer = new RTCPeerConnection({iceServers: [{urls: "stun:127.0.0.1:\(udp)"}]});
          peer.createDataChannel("probe");
          peer.createOffer().then(offer => peer.setLocalDescription(offer)).then(resolve, resolve);
        } catch {
          resolve();
        }
      }),
    ].map(giveUp);
    try { navigator.sendBeacon("\(host)/beacon", "probe"); } catch {}
    try { window.open("\(host)/window"); } catch {}
    document.getElementById("link").click();
    document.getElementById("form").submit();
    Promise.all(attempts).then(() => {
      location.href = "\(host)/location";
      setTimeout(() => { result.settled = "yes"; }, 300);
    });
    </script>
    </body></html>
    """
}

@MainActor
private struct LoadedCanvas {
  static let pane = PaneKey(daemon: "local", pane: "p1w3r07bsd")

  let browser: WKCanvasBrowser
  let webView: WKWebView
  let seen: Seen

  /// The navigations the browser refused and the links it handed out to open, in order.
  final class Seen {
    var refused: [String] = []
    var opened: [String] = []
  }

  init(html: String, scripts: Bool) async throws {
    let browser = WKCanvasBrowser()
    let seen = Seen()
    browser.onBlockedNavigation = { seen.refused.append($0?.absoluteString ?? "nil") }
    browser.onLink = { _, url in seen.opened.append(url.absoluteString) }
    self.seen = seen
    browser.view.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let policy = CanvasPolicy(
      loadSchemes: ["muster-canvas", "data", "blob", "about"], scriptsEnabled: scripts,
      externalLinkSchemes: ["http", "https", "mailto"])
    do {
      try await browser.prepare(policy)
      try await browser.load(
        CanvasPage(revision: 1, kind: .html, title: nil, html: html, policy: policy),
        for: Self.pane, generation: 1)
      webView = try #require(browser.focusTarget as? WKWebView)
    } catch {
      browser.tearDown()
      throw error
    }
    self.browser = browser
  }

  /// A string from the page, read from a world of the test's own so that nothing the page
  /// defines can answer in its place.
  func read(_ expression: String) async throws -> String? {
    try await webView.callAsyncJavaScript(
      "return \(expression);", arguments: [:], in: nil,
      contentWorld: .world(name: "Muster Canvas WebKit Test")) as? String
  }

  /// Click an element from the page's own script world, as the page's scripts would.
  func clickAsPage(_ id: String) async throws {
    _ = try await webView.callAsyncJavaScript(
      "document.getElementById(id).click();", arguments: ["id": id], in: nil,
      contentWorld: .page)
  }

  func close() {
    browser.tearDown()
  }
}

/// A port on 127.0.0.1 that counts what reaches it: connections accepted, or datagrams received.
private final class LoopbackListener {
  let port: UInt16
  private let descriptor: Int32
  private let isStream: Bool
  private var arrivals = 0

  init(stream: Bool) throws {
    let descriptor = socket(AF_INET, stream ? SOCK_STREAM : SOCK_DGRAM, 0)
    guard descriptor >= 0 else { throw POSIXError(.EIO) }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    var length = socklen_t(MemoryLayout<sockaddr_in>.size)
    let ready = withUnsafeMutablePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
        bind(descriptor, address, length) == 0 && (!stream || listen(descriptor, 64) == 0)
          && fcntl(descriptor, F_SETFL, O_NONBLOCK) == 0
          && getsockname(descriptor, address, &length) == 0
      }
    }
    guard ready else {
      close(descriptor)
      throw POSIXError(.EADDRNOTAVAIL)
    }
    self.descriptor = descriptor
    isStream = stream
    port = UInt16(bigEndian: address.sin_port)
  }

  deinit { close(descriptor) }

  /// How many connections or datagrams have arrived so far, each counted once.
  func count() -> Int {
    while true {
      if isStream {
        let connection = accept(descriptor, nil, nil)
        guard connection >= 0 else { break }
        close(connection)
      } else {
        var byte: UInt8 = 0
        guard recv(descriptor, &byte, 1, 0) >= 0 else { break }
      }
      arrivals += 1
    }
    return arrivals
  }
}

@MainActor
private func answered(
  _ what: String, within: Duration = .seconds(15), _ ready: @MainActor () async -> Bool
) async throws {
  let deadline = ContinuousClock.now + within
  while ContinuousClock.now < deadline {
    if await ready() { return }
    try await Task.sleep(for: .milliseconds(20))
  }
  Issue.record("timed out after \(within) waiting for \(what)")
  throw CancellationError()
}
