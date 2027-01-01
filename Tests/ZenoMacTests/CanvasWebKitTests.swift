import AppKit
import Darwin
import Testing
import WebKit

@testable import ZenoMac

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
    // Web Inspector reads and runs anything in a page, so an offline page does not offer it.
    #expect(!canvas.webView.isInspectable)
    // macOS 26.4 names the same setting `securityRestrictionMode`, whose `.lockdown` is 2. The
    // shell sets the older spelling because the newer needs the 26.4 SDK; a WebKit that splits
    // the two settings fails here rather than leaving canvases with the weaker one.
    #expect(preferences.value(forKey: "securityRestrictionMode") as? Int == 2)
  }

  /// WebKit takes every drag over a web view for itself, so AppKit never offers one to the pane
  /// around it.
  @Test("a pane dragged over a canvas lands on the side of its pane the pointer is nearest")
  func aDraggedPaneReachesTheCanvasPane() async throws {
    let canvas = try await LoadedCanvas(html: "<p>Report</p>", scripts: false)
    defer { canvas.close() }
    let frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let chrome = PaneChrome(frame: frame, content: SurfaceView(frame: frame))
    chrome.attach(paneID: LoadedCanvas.pane.pane)
    chrome.key = LoadedCanvas.pane
    let window = NSWindow(
      contentRect: frame, styleMask: [.borderless], backing: .buffered, defer: true)
    window.contentView = chrome
    chrome.layoutSubtreeIfNeeded()
    chrome.content.view.addSubview(canvas.webView)
    let dragged = PaneKey(daemon: "local", pane: "p2")
    let drag = { (x: CGFloat) in
      FakeDraggingInfo(
        source: chrome, items: [(PaneDrop.type, PaneDrop.payload(dragged))],
        at: NSPoint(x: x, y: 150))
    }

    #expect(canvas.webView.draggingEntered(drag(20)) == .move)
    #expect(chrome.dropHighlight == PaneDrop.overlay(for: .left, in: chrome.bounds))
    #expect(canvas.webView.draggingUpdated(drag(380)) == .move)
    #expect(chrome.dropHighlight == PaneDrop.overlay(for: .right, in: chrome.bounds))
    canvas.webView.draggingExited(drag(380))
    #expect(chrome.dropHighlight == nil)

    var dropped: [DropSide] = []
    chrome.onPaneDropped = { pane, side in if pane == dragged { dropped.append(side) } }
    #expect(canvas.webView.prepareForDragOperation(drag(20)))
    #expect(canvas.webView.performDragOperation(drag(20)))
    #expect(dropped == [.left])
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
          fetch("zeno-canvas://another-pane/").then(
            response => String(response.status), error => error.name),
        ]).then(statuses => { result.fetched = statuses.join(" "); });
        </script>
        """,
      scripts: true)
    defer { canvas.close() }
    #expect(try await canvas.read("location.origin") == "zeno-canvas://\(LoadedCanvas.pane.pane)")
    #expect(try await canvas.read("document.URL") == "zeno-canvas://\(LoadedCanvas.pane.pane)/")
    #expect(try await canvas.read("document.documentElement.dataset.stored") == "yes")
    try await eventually("the page's fetches to settle") {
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
    try await eventually("the fragment to be reached") {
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
    let shown = try #require(URL(string: "zeno-canvas://pane/#a"))
    let stays = { (url: String) in
      WKCanvasBrowser.staysInDocument(try #require(URL(string: url)), shown: shown)
    }
    #expect(try stays("zeno-canvas://pane/#b"))
    #expect(try stays("zeno-canvas://pane/#"))
    #expect(try !stays("zeno-canvas://pane/"))
    #expect(try !stays("zeno-canvas://pane/other#b"))
    #expect(try !stays("zeno-canvas://pane/?q#b"))
    #expect(try !stays("zeno-canvas://other/#b"))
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
    #expect(try await canvas.read("document.URL") == "zeno-canvas://\(LoadedCanvas.pane.pane)/")
  }

  @Test("an unrestricted page uses the network from its pane's origin, outside Lockdown Mode")
  func unrestrictedPageUsesTheNetwork() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    let host = "http://127.0.0.1:\(server.port)"
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html><html><body>
        <img src="\(host)/image.png">
        <iframe src="\(host)/frame"></iframe>
        <iframe srcdoc="<script>parent.document.documentElement.dataset.framed = 'yes'</script>">
        </iframe>
        <form id="form"><input id="file" type="file"></form>
        <script>
        const result = document.documentElement.dataset;
        result.wasm = typeof WebAssembly;
        result.bridge = typeof window.zeno;
        result.submit = String(String(HTMLFormElement.prototype.submit).includes("[native code]"));
        fetch("\(host)/fetch").then(response => response.text())
          .then(text => { result.fetched = text; }, error => { result.fetched = error.name; });
        </script>
        </body></html>
        """,
      row: .unrestricted)
    defer { canvas.close() }
    try await eventually("the page's fetch and its frame") {
      let fetched = try? await canvas.read("document.documentElement.dataset.fetched")
      return fetched != nil && server.paths().contains("/frame")
    }
    #expect(try await canvas.read("document.documentElement.dataset.fetched") == "ok")
    #expect(Set(server.paths()).isSuperset(of: ["/image.png", "/frame", "/fetch"]))
    // What lets a dev server allow a canvas by origin, which `null` never could.
    #expect(server.header("origin", of: "/fetch") == "zeno-canvas://\(LoadedCanvas.pane.pane)")
    #expect(try await canvas.read("document.documentElement.dataset.framed") == "yes")
    #expect(try await canvas.read("document.documentElement.dataset.wasm") == "object")
    #expect(try await canvas.read("document.documentElement.dataset.submit") == "true")
    #expect(try await canvas.read("String(document.getElementById('file').disabled)") == "false")
    #expect(try await canvas.read("document.documentElement.dataset.bridge") == "object")
    let preferences = try #require(canvas.webView.configuration.defaultWebpagePreferences)
    #expect(preferences.allowsContentJavaScript)
    #expect(!preferences.isLockdownModeEnabled)
    #expect(canvas.webView.isInspectable)
    #expect(canvas.seen.refused.isEmpty)

    // The page may load anything into itself and still may not replace itself.
    _ = try await canvas.webView.callAsyncJavaScript(
      "location.href = url;", arguments: ["url": "\(host)/away"], in: nil, contentWorld: .page)
    try await eventually("the navigation to be refused") { !canvas.seen.refused.isEmpty }
    #expect(canvas.seen.refused == ["\(host)/away"])
    #expect(try await canvas.read("document.URL") == "zeno-canvas://\(LoadedCanvas.pane.pane)/")
    #expect(canvas.seen.opened.isEmpty)
  }

  @Test("a form that posts to a fragment of an unrestricted page does not replace the page")
  func formPostToAFragmentIsRefused() async throws {
    let canvas = try await LoadedCanvas(
      html: ##"<p id="x">Kept</p><form id="form" method="post" action="#"></form>"##,
      row: .unrestricted)
    defer { canvas.close() }
    _ = try await canvas.webView.callAsyncJavaScript(
      "document.getElementById('form').submit();", arguments: [:], in: nil, contentWorld: .page)
    try await eventually("the post to be refused") { !canvas.seen.refused.isEmpty }
    #expect(canvas.seen.refused == ["zeno-canvas://\(LoadedCanvas.pane.pane)/#"])
    #expect(try await canvas.read("document.getElementById('x').textContent") == "Kept")
  }

  @Test("a link inside a frame of an unrestricted page navigates the frame")
  func frameLinksBelongToTheFrame() async throws {
    let server = try LoopbackServer()
    defer { server.stop() }
    let canvas = try await LoadedCanvas(
      html: """
        <iframe srcdoc="<a id=link href=http://127.0.0.1:\(server.port)/framed>Link</a>"></iframe>
        """,
      row: .unrestricted)
    defer { canvas.close() }
    _ = try await canvas.webView.callAsyncJavaScript(
      "document.querySelector('iframe').contentDocument.getElementById('link').click();",
      arguments: [:], in: nil, contentWorld: .page)
    try await eventually("the frame to load the link") { server.paths().contains("/framed") }
    #expect(canvas.seen.refused.isEmpty)
    #expect(canvas.seen.opened.isEmpty)
  }

  /// WebKit connects to a link's server before it asks whether the navigation is allowed, and
  /// each of these is a click the page's click listener never sees: on a link outside the
  /// document, on one in a closed shadow root, and after reopening the document, which drops
  /// every listener on its window.
  @Test(
    "an offline page reaches no listener by clicking a link its click listener cannot see",
    arguments: [
      "const a = document.createElement('a'); a.href = url; a.click();",
      """
      const root = document.body.appendChild(document.createElement("div"))
        .attachShadow({mode: "closed"});
      root.innerHTML = link; root.querySelector("a").click();
      """,
      """
      document.open(); document.write(link); document.close();
      document.getElementById("link").click();
      """,
      "document.writeln(link); document.close(); document.getElementById('link').click();",
      """
      const frame = document.body.appendChild(document.createElement("iframe"));
      const open = frame.contentDocument.open, write = frame.contentDocument.write;
      open.call(document); write.call(document, link); document.close();
      document.getElementById("link").click();
      """,
    ])
  func unseenLinkClicksReachNoListener(click: String) async throws {
    let tcp = try LoopbackListener(stream: true)
    let url = "http://127.0.0.1:\(tcp.port)/link"
    let canvas = try await LoadedCanvas(html: "<p>Before</p>", scripts: true)
    defer { canvas.close() }
    _ = try await canvas.webView.callAsyncJavaScript(
      click, arguments: ["url": url, "link": #"<a id="link" href="\#(url)">Link</a>"#],
      in: nil, contentWorld: .page)
    // A connection WebKit starts speculatively can trail the click that caused it.
    try await Task.sleep(for: .milliseconds(500))
    #expect(tcp.count() == 0)
    #expect(canvas.seen.opened.isEmpty)
  }

  @Test("an offline page that reopens its document still has its link clicks intercepted")
  func reopenedDocumentKeepsItsListeners() async throws {
    let canvas = try await LoadedCanvas(html: "<p>Before</p>", scripts: true)
    defer { canvas.close() }
    _ = try await canvas.webView.callAsyncJavaScript(
      """
      document.open();
      document.write('<a id="link" href="http://127.0.0.1:9/link">Link</a>');
      document.close();
      window.addEventListener("click", event => {
        document.documentElement.dataset.prevented = String(event.defaultPrevented);
      });
      document.getElementById("link").click();
      """, arguments: [:], in: nil, contentWorld: .page)
    #expect(try await canvas.read("document.documentElement.dataset.prevented") == "true")
    #expect(canvas.seen.refused.isEmpty)
  }

  /// An empty frame's `open` and `write` are wrapped too, but they signal the frame's window
  /// and not the page's. The page's listeners come back because WebKit runs the document script
  /// again in the reopened document.
  @Test("an offline page that reopens its document with a frame's open keeps its link clicks")
  func documentReopenedThroughAFrameKeepsItsListeners() async throws {
    let canvas = try await LoadedCanvas(html: "<p>Before</p>", scripts: true)
    defer { canvas.close() }
    _ = try await canvas.webView.callAsyncJavaScript(
      """
      const frame = document.body.appendChild(document.createElement("iframe"));
      const open = frame.contentDocument.open, write = frame.contentDocument.write;
      const close = frame.contentDocument.close;
      open.call(document);
      write.call(document, '<a id="link" href="http://127.0.0.1:9/link">Link</a>');
      close.call(document);
      window.addEventListener("click", event => {
        document.documentElement.dataset.prevented = String(event.defaultPrevented);
      });
      document.getElementById("link").click();
      """, arguments: [:], in: nil, contentWorld: .page)
    #expect(try await canvas.read("document.documentElement.dataset.prevented") == "true")
    // The frame's own first document, which the shell is asked about and refuses. The frame
    // has it regardless.
    #expect(canvas.seen.refused == ["about:blank"])
  }

  /// An `<iframe>` with no `src` has a document from the start, and Zeno's scripts have run
  /// in it by the time the page's script goes on. Each row is something a page does through
  /// that document that must not cost it, or the frame, Zeno's click handling.
  @Test(
    "an offline page gains nothing from an empty frame's window",
    arguments: [
      // The frame's own `submit`, which the page-hardening script replaced there as well.
      """
      const frame = document.body.appendChild(document.createElement("iframe"));
      frame.contentWindow.HTMLFormElement.prototype.submit.call(document.getElementById("form"));
      """,
      // A form that lives in the frame, submitted there.
      """
      const frame = document.body.appendChild(document.createElement("iframe"));
      const form = frame.contentDocument.body.appendChild(
        frame.contentDocument.createElement("form"));
      form.action = document.getElementById("form").action; form.method = "post";
      form.submit();
      """,
    ])
  func emptyFrameSubmitDoesNotBreakListeners(submit: String) async throws {
    let tcp = try LoopbackListener(stream: true)
    let host = "http://127.0.0.1:\(tcp.port)"
    let html = """
      <!doctype html><html><body>
      <form id="form" action="\(host)/form" method="post"></form>
      <input id="file" type="file">
      <a id="link" href="\(host)/link">Link</a>
      <script>
      \(submit)
      </script>
      </body></html>
      """
    let canvas = try await LoadedCanvas(html: html, scripts: true)
    defer { canvas.close() }
    _ = try await canvas.asPage(
      """
      window.addEventListener("click", event => {
        document.documentElement.dataset.prevented = String(event.defaultPrevented);
      });
      document.getElementById("link").click();
      """)
    try await Task.sleep(for: .milliseconds(500))
    #expect(try await canvas.read("document.documentElement.dataset.prevented") == "true")
    #expect(try await canvas.read("String(document.getElementById('file').disabled)") == "true")
    #expect(tcp.count() == 0)
    #expect(canvas.seen.opened.isEmpty)
  }

  @Test(
    "a link in an empty frame of an offline page has its clicks intercepted",
    arguments: [
      """
      const link = inner.body.appendChild(inner.createElement("a"));
      link.id = "link"; link.href = url;
      """,
      "inner.write(html); inner.close();",
      "inner.open(); inner.write(html); inner.close();",
    ])
  func emptyFrameLinksAreIntercepted(build: String) async throws {
    let tcp = try LoopbackListener(stream: true)
    let url = "http://127.0.0.1:\(tcp.port)/link"
    let canvas = try await LoadedCanvas(html: "<p>Before</p>", scripts: true)
    defer { canvas.close() }
    _ = try await canvas.webView.callAsyncJavaScript(
      """
      const frame = document.body.appendChild(document.createElement("iframe"));
      const inner = frame.contentDocument;
      \(build)
      """, arguments: ["url": url, "html": #"<a id="link" href="\#(url)">Link</a>"#],
      in: nil, contentWorld: .page)
    // A person clicks some time after the page built the frame, never in the same task.
    try await Task.sleep(for: .milliseconds(100))
    _ = try await canvas.asPage(
      """
      const frame = document.querySelector("iframe");
      frame.contentWindow.addEventListener("click", event => {
        document.documentElement.dataset.prevented = String(event.defaultPrevented);
      });
      frame.contentDocument.getElementById("link").click();
      """)
    try await Task.sleep(for: .milliseconds(500))
    #expect(try await canvas.read("document.documentElement.dataset.prevented") == "true")
    #expect(tcp.count() == 0)
    #expect(canvas.seen.opened.isEmpty)
  }

  @Test("only an unrestricted page routes links within its own origin itself")
  func ownLinksAreThePagesOnlyWhenUnrestricted() async throws {
    let html = """
      <a id="own" href="/settings">Settings</a>
      <script>
      window.addEventListener("click", event => {
        document.documentElement.dataset.prevented = String(event.defaultPrevented);
        event.preventDefault();
      });
      </script>
      """
    for (row, prevented) in [(LoadedCanvas.Row.unrestricted, "false"), (.offline, "true")] {
      let canvas = try await LoadedCanvas(html: html, row: row)
      defer { canvas.close() }
      try await canvas.clickAsPage("own")
      #expect(
        try await canvas.read("document.documentElement.dataset.prevented") == prevented,
        "\(row)")
      #expect(canvas.seen.opened.isEmpty)
      #expect(canvas.seen.refused.isEmpty)
    }
  }

  @Test("a page is pictured in process as a PNG at full scale, once in a window never shown")
  func screenshotIsAPngOfThePage() async throws {
    let canvas = try await LoadedCanvas(
      html:
        "<style>html, body { margin: 0; height: 100%; background: #ff0000 !important; }</style>",
      scripts: false)
    defer { canvas.close() }
    await #expect(throws: CanvasRefusal.self) {
      try await canvas.browser.screenshot(fullPage: false)
    }

    // Never ordered front, which is as far behind other windows as a window can be.
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.borderless],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    defer { window.close() }
    let content = try #require(window.contentView)
    canvas.browser.view.frame = content.bounds
    content.addSubview(canvas.browser.view)

    let shot = try await canvas.browser.screenshot(fullPage: false)
    #expect(shot.png.starts(with: [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]))
    let bitmap = try #require(NSBitmapImageRep(data: shot.png))
    #expect(bitmap.pixelsWide == Int(shot.widthPx))
    #expect(bitmap.pixelsHigh == Int(shot.heightPx))
    let scale = window.backingScaleFactor
    #expect(shot.widthPx == UInt32(400 * scale))
    #expect(shot.heightPx == UInt32(300 * scale))
    let middle = try #require(
      bitmap.colorAt(x: bitmap.pixelsWide / 2, y: bitmap.pixelsHigh / 2)?.usingColorSpace(.sRGB))
    // Red, give or take converting the display's color space back to sRGB.
    #expect(middle.redComponent > 0.8, "\(middle)")
    #expect(middle.greenComponent < 0.3, "\(middle)")
    #expect(middle.blueComponent < 0.3, "\(middle)")

    // Parked under a hidden view, as a canvas in a background tab is, it is not on screen.
    let parking = NSView(frame: content.bounds)
    parking.isHidden = true
    content.addSubview(parking)
    parking.addSubview(canvas.browser.view)
    await #expect(throws: CanvasRefusal.self) {
      try await canvas.browser.screenshot(fullPage: false)
    }
  }

  /// A page 1000 CSS px tall in a view 300 pt tall: red, then green from 700 down.
  private static let tallPage = """
    <style>html, body { margin: 0; scroll-behavior: smooth; }</style>
    <div style="height: 700px; background: #ff0000"></div>
    <div id="end" style="height: 300px; background: #00ff00"></div>
    <div id="hidden" style="display: none"></div>
    """

  private func inWindow(_ canvas: LoadedCanvas) throws -> NSWindow {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.borderless],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let content = try #require(window.contentView)
    canvas.browser.view.frame = content.bounds
    content.addSubview(canvas.browser.view)
    return window
  }

  @Test("a full-page picture holds what is out of view and leaves the page where it was")
  func fullPageScreenshotHoldsTheWholePage() async throws {
    let canvas = try await LoadedCanvas(html: Self.tallPage, scripts: false)
    defer { canvas.close() }
    let window = try inWindow(canvas)
    defer { window.close() }
    let scale = window.backingScaleFactor

    for zoom in [1.0, 1.5] {
      canvas.browser.setZoom(zoom)
      let before = try await canvas.browser.scroll(to: .y(cssPx: 100))
      let shot = try await canvas.browser.screenshot(fullPage: true)
      #expect(shot.widthPx == UInt32(400 * scale), "at zoom \(zoom)")
      #expect(shot.heightPx == UInt32(1000 * zoom * scale), "at zoom \(zoom)")
      let bitmap = try #require(NSBitmapImageRep(data: shot.png))
      #expect(bitmap.pixelsHigh == Int(shot.heightPx))
      for (share, red) in [(0.02, true), (0.68, true), (0.72, false), (0.98, false)] {
        let color = try #require(
          bitmap.colorAt(x: bitmap.pixelsWide / 2, y: Int(Double(bitmap.pixelsHigh) * share))?
            .usingColorSpace(.sRGB))
        #expect((color.redComponent > 0.8) == red, "\(color) at \(share), zoom \(zoom)")
        #expect((color.greenComponent > 0.8) == !red, "\(color) at \(share), zoom \(zoom)")
      }
      #expect(await canvas.browser.scrollPosition() == NSPoint(x: 0, y: before.yCssPx))
    }
  }

  /// WebKit's PDF of a page this tall comes in two pieces, cut at 14,400 points. The blue band lies
  /// across the cut.
  @Test("a full-page picture of a very tall page has every part in its place")
  func fullPageScreenshotJoinsThePiecesOfATallPage() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <style>html, body { margin: 0; }</style>
        <div style="height: 14300px; background: #ff0000"></div>
        <div style="height: 200px; background: #0000ff"></div>
        <div style="height: 3500px; background: #00ff00"></div>
        """, scripts: false)
    defer { canvas.close() }
    let window = try inWindow(canvas)
    defer { window.close() }
    let scale = Int(window.backingScaleFactor)

    let shot = try await canvas.browser.screenshot(fullPage: true)
    #expect(shot.heightPx == UInt32(18000 * scale))
    let bitmap = try #require(NSBitmapImageRep(data: shot.png))
    let bands: [(y: Int, rgb: [Bool])] = [
      (5, [true, false, false]), (14290, [true, false, false]), (14310, [false, false, true]),
      (14395, [false, false, true]), (14405, [false, false, true]), (14490, [false, false, true]),
      (14510, [false, true, false]), (17995, [false, true, false]),
    ]
    for (y, rgb) in bands {
      let color = try #require(
        bitmap.colorAt(x: bitmap.pixelsWide / 2, y: y * scale)?.usingColorSpace(.sRGB))
      let shown = [color.redComponent, color.greenComponent, color.blueComponent].map { $0 > 0.8 }
      #expect(shown == rgb, "\(color) at \(y)")
    }
  }

  @Test("a page too large for one picture is refused by its size")
  func fullPageScreenshotHasALimit() async throws {
    let canvas = try await LoadedCanvas(
      html: "<div style='height: 400000px'></div>", scripts: false)
    defer { canvas.close() }
    let window = try inWindow(canvas)
    defer { window.close() }
    let refusal = await #expect(throws: CanvasRefusal.self) {
      try await canvas.browser.screenshot(fullPage: true)
    }
    #expect(refusal?.reason.contains("zeno canvas scroll") == true)
  }

  @Test("a scroll lands at once, stops at the page's ends, and says where the page is")
  func scrollsToAPlaceOrByPages() async throws {
    let canvas = try await LoadedCanvas(html: Self.tallPage, scripts: false)
    defer { canvas.close() }
    let window = try inWindow(canvas)
    defer { window.close() }
    let browser = canvas.browser

    let steps: [(CanvasScrollTarget, Double)] = [
      (.pages(1), 300), (.pages(0.5), 450), (.pages(-1), 150), (.y(cssPx: 40.0), 40),
      (.y(cssPx: .greatestFiniteMagnitude), 700), (.pages(3), 700), (.pages(-9), 0),
      (.selector("#end"), 700), (.y(cssPx: 0), 0),
    ]
    for (target, y) in steps {
      let at = try await browser.scroll(to: target)
      #expect(at == CanvasScrolled(yCssPx: y, heightCssPx: 1000, visibleCssPx: 300), "\(target)")
    }

    _ = try await browser.scroll(to: .y(cssPx: 120))
    for selector in ["#nowhere", "1200px", "#hidden"] {
      let refusal = await #expect(throws: CanvasRefusal.self) {
        try await browser.scroll(to: .selector(selector))
      }
      #expect(refusal?.reason.contains(selector) == true)
    }
    #expect(await browser.scrollPosition() == NSPoint(x: 0, y: 120))
  }

  @Test("the canvas browser exposes the JavaScript dialog callbacks to WebKit")
  func exposesDialogCallbacks() {
    let browser = WKCanvasBrowser(websiteData: nil)
    let selectors = [
      #selector(
        WKUIDelegate.webView(
          _:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:)),
      #selector(
        WKUIDelegate.webView(
          _:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:)),
      #selector(
        WKUIDelegate.webView(
          _:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:)),
    ]
    for selector in selectors {
      #expect(browser.responds(to: selector), "Missing \(NSStringFromSelector(selector))")
    }
  }

  @Test("only an unrestricted page's dialogs reach the person")
  func dialogsFollowThePolicy() async throws {
    let html = """
      <script>
      const result = document.documentElement.dataset;
      alert("saved");
      result.confirmed = String(confirm("discard?"));
      result.prompted = String(prompt("name?", "untitled"));
      </script>
      """
    let asked = RecordingDialogs()
    let unrestricted = try await LoadedCanvas(html: html, row: .unrestricted, dialogs: asked)
    defer { unrestricted.close() }
    #expect(asked.calls == ["alert saved", "confirm discard?", "prompt name? untitled"])
    #expect(try await unrestricted.read("document.documentElement.dataset.confirmed") == "true")
    #expect(try await unrestricted.read("document.documentElement.dataset.prompted") == "typed")

    let unasked = RecordingDialogs()
    let offline = try await LoadedCanvas(html: html, row: .offline, dialogs: unasked)
    defer { offline.close() }
    #expect(unasked.calls.isEmpty)
    #expect(try await offline.read("document.documentElement.dataset.confirmed") == "false")
    #expect(try await offline.read("document.documentElement.dataset.prompted") == "null")
  }

  @Test("a page's repeated dialogs offer to stop them, for that document and no longer")
  func repeatedDialogsCanBeStopped() async throws {
    let html = """
      <script>
      const result = document.documentElement.dataset;
      alert("one");
      result.confirmed = String(confirm("two?"));
      alert("three");
      result.prompted = String(prompt("four?", "untitled"));
      result.agreed = String(confirm("five?"));
      </script>
      """
    let asked = RecordingDialogs()
    asked.stopsWhenOffered = true
    let canvas = try await LoadedCanvas(html: html, row: .unrestricted, dialogs: asked)
    defer { canvas.close() }
    // The first is never offered with the choice. The second is, and once taken the rest are
    // answered as dismissed without a sheet.
    #expect(asked.calls == ["alert one", "confirm two?"])
    #expect(asked.offered == [false, true])
    #expect(try await canvas.read("document.documentElement.dataset.confirmed") == "true")
    #expect(try await canvas.read("document.documentElement.dataset.prompted") == "null")
    #expect(try await canvas.read("document.documentElement.dataset.agreed") == "false")

    // The choice was about that document: the next one asks again, from the start.
    asked.stopsWhenOffered = false
    try await canvas.browser.load(
      CanvasPage(
        revision: 1, kind: .html, title: nil,
        html: "<script>alert('again'); alert('more')</script>",
        policy: LoadedCanvas.Row.unrestricted.policy, callsign: "", opener: ""),
      for: LoadedCanvas.pane, generation: 2)
    #expect(asked.calls.suffix(2) == ["alert again", "alert more"])
    #expect(asked.offered.suffix(2) == [false, true])
  }

  @Test("a dialog offers to stop the rest only soon after the one before it was answered")
  func dialogLimitCountsFromTheLastAnswer() {
    let start = ContinuousClock.now
    var limit = CanvasDialogLimit()
    #expect(!limit.offersStop(at: start))
    limit.answered(at: start + .seconds(60), stop: false)
    #expect(limit.offersStop(at: start + .seconds(61)))
    #expect(!limit.offersStop(at: start + .seconds(60) + CanvasDialogLimit.repeatWindow))
    #expect(!limit.stopped)
    limit.answered(at: start + .seconds(90), stop: true)
    #expect(limit.stopped)
  }

  @Test("only a page kept off the network has its context menu taken from it")
  func contextMenuFollowsThePolicy() async throws {
    let html = """
      <p id="x">Text</p>
      <script>
      const event = new MouseEvent("contextmenu", {bubbles: true, cancelable: true});
      x.dispatchEvent(event);
      document.documentElement.dataset.taken = String(event.defaultPrevented);
      </script>
      """
    for (row, taken) in [(LoadedCanvas.Row.unrestricted, "false"), (.offline, "true")] {
      let canvas = try await LoadedCanvas(html: html, row: row)
      defer { canvas.close() }
      #expect(try await canvas.read("document.documentElement.dataset.taken") == taken, "\(row)")
    }
  }

  /// The row with every permission off, which the core gives an HTML page under `no-scripts`
  /// and a Markdown or image page under any setting. The browser goes by the policy alone.
  @Test("a page with nothing allowed reaches no listener and cannot be inspected")
  func nothingAllowedReachesNoListener() async throws {
    let tcp = try LoopbackListener(stream: true)
    let host = "http://127.0.0.1:\(tcp.port)"
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html><html><head><link rel="stylesheet" href="\(host)/style.css"></head><body>
        <p id="x">Static</p>
        <img src="\(host)/image.png"><iframe src="\(host)/frame"></iframe>
        <script src="\(host)/script.js"></script>
        <script>x.textContent = "Scripted";</script>
        <a id="link" href="\(host)/link">Link</a>
        </body></html>
        """,
      row: .nothing)
    defer { canvas.close() }
    try await canvas.clickAsPage("link")
    try await Task.sleep(for: .milliseconds(500))
    #expect(tcp.count() == 0)
    #expect(try await canvas.read("document.getElementById('x').textContent") == "Static")
    let preferences = try #require(canvas.webView.configuration.defaultWebpagePreferences)
    #expect(!preferences.allowsContentJavaScript)
    #expect(!canvas.webView.isInspectable)
    #expect(canvas.seen.opened.isEmpty)
  }

  /// Every way a page with scripts tries to reach a listener. A control view without Zeno's rules reaches the same kind of listener, so a zero here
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
    try await eventually("the page to settle every attempt") {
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

  @Test("an unrestricted page is told which canvas it is, in an object it cannot change")
  func bridgeInfoIsFrozen() async throws {
    let canvas = try await LoadedCanvas(
      html: "<p>Page</p>", row: .unrestricted, title: "Test results", callsign: "sage",
      opener: "otter")
    defer { canvas.close() }
    let info = try await canvas.asPage(
      """
      const zeno = window.zeno;
      return JSON.stringify([
        zeno.info, Object.keys(zeno), Object.isFrozen(zeno), Object.isFrozen(zeno.info),
      ]);
      """)
    #expect(
      info == """
        [{"callsign":"sage","opener":"otter","pane":"\(LoadedCanvas.pane.pane)","revision":1,\
        "title":"Test results"},["info","on","post","action"],true,true]
        """)

    let kept = try await canvas.asPage(
      """
      const zeno = window.zeno;
      try { window.zeno = {post() {}}; } catch {}
      try { delete window.zeno; } catch {}
      let redefined = "redefined";
      try {
        Object.defineProperty(window, "zeno", {value: 1});
      } catch (error) {
        redefined = error.name;
      }
      try { zeno.post = 1; zeno.info.pane = "another"; } catch {}
      return [
        window.zeno === zeno, redefined, typeof zeno.post, zeno.info.pane,
        // The token that says a message is this document's is not the page's to read.
        typeof globalThis.zenoCanvasDocument,
      ].join(" ");
      """)
    #expect(kept == "true TypeError function \(LoadedCanvas.pane.pane) undefined")
    #expect(canvas.bridge.calls.isEmpty)
  }

  @Test("a canvas no pane opened tells its page so")
  func bridgeInfoWithoutAnOpener() async throws {
    let canvas = try await LoadedCanvas(html: "<p>Page</p>", row: .unrestricted, callsign: "sage")
    defer { canvas.close() }
    #expect(try await canvas.asPage("return String(window.zeno.info.opener);") == "null")
  }

  @Test("a page's post and its action reach the shell and resolve with what it answers")
  func bridgeCallsRoundTrip() async throws {
    // The calls are made by the page's own script, while it loads.
    let canvas = try await LoadedCanvas(
      html: """
        <script>
        (async () => {
          const result = document.documentElement.dataset;
          // Nothing the page replaces afterwards changes what the bridge sends.
          JSON.stringify = () => '{"forged":true}';
          JSON.parse = () => "forged";
          Object.freeze = value => value;
          const posted = await window.zeno.post(
            "Tests pass.", {group: "team", delivery: "when_idle"});
          const plain = await window.zeno.post("Again.");
          const ran = await window.zeno.action(
            "fixture.greet", {pane: "otter", args: {word: "hi"}});
          const bare = await window.zeno.action("fixture.greet");
          result.answers = [
            posted.group, posted.seq, plain.seq, ran.text, ran.json.heard[1], bare.text,
            String(bare.json), Object.isFrozen(posted), Object.isFrozen(ran),
          ].join("|");
        })().catch(error => { document.documentElement.dataset.answers = String(error); });
        </script>
        """,
      row: .unrestricted,
      answering: { call in
        switch call {
        case .post(_, let group, _):
          return .posted(group: group ?? "sage+otter", seq: group == nil ? 8 : 7)
        case .action(_, let args, _):
          return args.isEmpty
            ? .ran(text: "", json: nil) : .ran(text: "hello", json: #"{"heard":[1,2]}"#)
        }
      })
    defer { canvas.close() }
    try await eventually("the page's calls to settle") {
      (try? await canvas.read("document.documentElement.dataset.answers")) != nil
    }
    #expect(
      try await canvas.read("document.documentElement.dataset.answers")
        == "team|7|8|hello|2||null|true|true")
    #expect(
      canvas.bridge.calls == [
        .post(body: "Tests pass.", group: "team", delivery: "when_idle"),
        .post(body: "Again.", group: nil, delivery: nil),
        .action(id: "fixture.greet", argsJSON: #"{"word":"hi"}"#, pane: "otter"),
        .action(id: "fixture.greet", argsJSON: "", pane: nil),
      ])
  }

  @Test("a refusal rejects the page's Promise with an Error whose message is the sentence")
  func bridgeRefusalRejects() async throws {
    let canvas = try await LoadedCanvas(
      html: "<p>Page</p>", row: .unrestricted,
      answering: { _ in .refused("opening pane p9w3r07bsd is closed") })
    defer { canvas.close() }
    let rejected = try await canvas.asPage(
      """
      try {
        await window.zeno.post("Anybody there?");
        return "posted";
      } catch (error) {
        return [error instanceof Error, error.name, error.message].join("|");
      }
      """)
    #expect(rejected == "true|Error|opening pane p9w3r07bsd is closed")
    #expect(canvas.bridge.calls.count == 1)
  }

  @Test(
    "a call the page gets wrong, or that asks for more than a canvas may, never leaves the browser",
    arguments: [
      ("window.zeno.post(5)", "TypeError|the message must be a string"),
      ("window.zeno.post('x', {group: 5})", "TypeError|group must be a string"),
      ("window.zeno.post('x', {delivery: {}})", "TypeError|delivery must be a string"),
      (
        "window.zeno.post('x'.repeat(1048577))",
        "Error|the message is 1048577 bytes, over the 1048576 a message may be"
      ),
      ("window.zeno.action(7)", "TypeError|the action's id must be a string"),
      ("window.zeno.action('')", "Error|the action's id is empty"),
      ("window.zeno.action('fixture.greet', {pane: 3})", "TypeError|pane must be a string"),
      (
        "window.zeno.action('fixture.greet', {args: () => 1})",
        "TypeError|args must be a JSON object"
      ),
      ("window.zeno.action('fixture.greet', {args: [1]})", "Error|args must be a JSON object"),
      ("window.zeno.action('fixture.greet', {args: 'word'})", "Error|args must be a JSON object"),
      (
        "window.zeno.action('fixture.greet', {args: {filler: 'x'.repeat(65536)}})",
        "Error|the action's arguments are 65549 bytes, over the 65536 a canvas may pass"
      ),
      (
        "window.zeno.action('core.split_right')",
        "Error|core.split_right is one of Zeno's own actions, and a canvas runs plugin actions only"
      ),
      // Straight to the handler, around `window.zeno`.
      (
        "window.webkit.messageHandlers.zenoCanvasBridge.postMessage({token: 'forged', call: 'post', body: 'x'})",
        "Error|this document is no longer the canvas's page"
      ),
      (
        "window.webkit.messageHandlers.zenoCanvasBridge.postMessage('post')",
        "Error|this document is no longer the canvas's page"
      ),
    ])
  func bridgeMisuseIsRefused(call: String, refusal: String) async throws {
    let canvas = try await LoadedCanvas(html: "<p>Page</p>", row: .unrestricted)
    defer { canvas.close() }
    let rejected = try await canvas.asPage(
      """
      try {
        await \(call);
        return "carried out";
      } catch (error) {
        return [error?.name, error?.message ?? error].join("|");
      }
      """)
    #expect(rejected == refusal)
    #expect(canvas.bridge.calls.isEmpty)
  }

  /// A frame at the page's own origin can use its parent's `window.zeno`, as any script the
  /// page runs can. What no frame can do is reach the handler as itself.
  @Test("a frame has no window.zeno, and its own message to the handler is refused")
  func framesHaveNoBridge() async throws {
    let probe = """
      (async () => {
        let direct = "carried out";
        try {
          await window.webkit.messageHandlers.zenoCanvasBridge.postMessage(
            {token: "forged", call: "post", body: "from a frame"});
        } catch (error) {
          direct = String(error?.message ?? error);
        }
        return [typeof window.zeno, direct].join("|");
      })()
      """
    let foreign = Data(
      "<script>\(probe).then(found => parent.postMessage(found, '*'));</script>".utf8
    )
    .base64EncodedString()
    let canvas = try await LoadedCanvas(
      html: """
        <script>
        addEventListener("message", event => {
          document.documentElement.dataset.foreign = String(event.data);
        });
        </script>
        <iframe id="own" srcdoc="<p>Framed</p>"></iframe>
        <iframe src="data:text/html;base64,\(foreign)"></iframe>
        """,
      row: .unrestricted, answering: { _ in .posted(group: "sage+otter", seq: 3) })
    defer { canvas.close() }
    let own = try await canvas.asPage(
      """
      const frame = document.getElementById("own").contentWindow;
      const found = await frame.eval(probe);
      const through = await frame.eval('parent.zeno.post("through the page")');
      return [found, through.seq].join("|");
      """, ["probe": probe])
    #expect(own == "undefined|window.zeno is for the canvas's page, not a frame in it|3")
    try await eventually("the other frame's answer") {
      (try? await canvas.read("document.documentElement.dataset.foreign")) != nil
    }
    #expect(
      try await canvas.read("document.documentElement.dataset.foreign")
        == "undefined|window.zeno is for the canvas's own page")
    #expect(canvas.bridge.calls == [.post(body: "through the page", group: nil, delivery: nil)])
  }

  @Test(
    "a page without the unrestricted policy has neither window.zeno nor its handler",
    arguments: [true, false])
  func bridgeIsAbsentUnlessUnrestricted(scripts: Bool) async throws {
    let row = scripts ? LoadedCanvas.Row.offline : .nothing
    let canvas = try await LoadedCanvas(
      html: "<p>Page</p>", row: row, callsign: "sage", opener: "otter")
    defer { canvas.close() }
    let found = try await canvas.asPage(
      """
      return [
        typeof window.zeno, typeof window.webkit?.messageHandlers?.zenoCanvasBridge,
      ].join(" ");
      """)
    #expect(found == "undefined undefined", "\(row)")
    #expect(canvas.bridge.calls.isEmpty)
  }

  @Test(
    "a script that does not parse, throws or leaves a Promise rejected is reported as that",
    arguments: [true, false])
  func scriptErrorsAreReported(unrestricted: Bool) async throws {
    let row: LoadedCanvas.Row = unrestricted ? .unrestricted : .offline
    // An offline page has no window.zeno: collecting its errors does not depend on one.
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html>
        <p>page</p>
        <script>
        let = ;
        </script>
        <script>
        function boom() { throw new TypeError("thrown"); }
        boom();
        </script>
        <script>
        function read() { JSON.parse("{"); }
        read();
        </script>
        <script>JSON.parse("{");</script>
        <script>
        const added = document.createElement("script");
        added.textContent = "let = ;";
        document.head.appendChild(added);
        </script>
        <script>Promise.reject(new RangeError("no data"));</script>
        <script>Promise.reject("plain words");</script>
        <script>document.documentElement.dataset.bridge = typeof window.zeno;</script>
        """, row: row)
    defer { canvas.close() }
    try await eventually("all seven failures to be reported") { canvas.failures.all.count >= 7 }
    let failures = canvas.failures.all
    #expect(failures.count == 7, "\(failures)")
    #expect(failures.allSatisfy { $0.source.isEmpty }, "each is in the canvas's own document")

    #expect(failures[0].kind == .parse)
    #expect(failures[0].message.hasPrefix("SyntaxError:"), "\(failures[0])")
    #expect(failures[0].line == 4, "the line of the document as written")
    #expect(
      failures[1] == .init(kind: .exception, message: "TypeError: thrown", line: 7, column: 48))
    // A SyntaxError a running script threw is an exception, not a script that failed to parse.
    #expect(failures[2].kind == .exception)
    #expect(failures[2].message.hasPrefix("SyntaxError: JSON Parse error"), "\(failures[2])")
    #expect(failures[2].line == 11)
    // Two things WebKit 22625 does that nothing here can improve on. It withholds what a
    // built-in threw when a script called it at its top level, as it does for a script from
    // another origin. And a script that the page added itself and that does not parse arrives
    // with the adding script's stack, which is what an exception looks like.
    #expect(failures[3] == .init(kind: .exception, message: "Script error."))
    #expect(failures[4].kind == .exception)
    #expect(failures[4].message.hasPrefix("SyntaxError:"), "\(failures[4])")
    #expect(
      failures[5...].map(\.kind) == [.rejection, .rejection], "after the scripts that ran")
    #expect(failures[5].message == "RangeError: no data")
    #expect(failures[6].message == "plain words")
    #expect(
      try await canvas.read("document.documentElement.dataset.bridge")
        == (row == .unrestricted ? "object" : "undefined"))
  }

  @Test(
    "a script file that is missing, or that an offline page may not fetch, is reported as a load",
    arguments: [true, false])
  func scriptLoadFailuresAreReported(unrestricted: Bool) async throws {
    let row: LoadedCanvas.Row = unrestricted ? .unrestricted : .offline
    let server = try LoopbackServer()
    defer { server.stop() }
    server.pages["/lib.js"] = .init(
      body: "document.documentElement.dataset.lib = 'ran';", type: "text/javascript")
    let remote = "http://127.0.0.1:\(server.port)/lib.js"
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html>
        <script src="missing.js"></script>
        <script src="/"></script>
        <script src="\(remote)"></script>
        <img src="missing.png">
        <script>document.documentElement.dataset.done = "yes";</script>
        """, row: row)
    defer { canvas.close() }
    try await eventually("the page to finish") {
      (try? await canvas.read("document.documentElement.dataset.done")) == "yes"
    }
    let own = "zeno-canvas://\(LoadedCanvas.pane.pane)/"
    let missing = own + "missing.js"
    // The document's own URL is served once, so asked for again as a script it is not found.
    let expected = unrestricted ? [missing, own] : [missing, own, remote]
    try await eventually("each script that did not load to be reported") {
      canvas.failures.all.count >= expected.count
    }
    #expect(
      canvas.failures.all
        == expected.map { .init(kind: .load, message: "could not load \($0)", source: $0) },
      "only scripts, and only those that did not load")
    let ran = try await canvas.read("document.documentElement.dataset.lib")
    #expect(ran == (unrestricted ? "ran" : nil), "an offline page fetched nothing")
  }

  @Test(
    "a page that reopened its document still has its script errors reported",
    arguments: [true, false])
  func scriptErrorsAreReportedAfterReopening(unrestricted: Bool) async throws {
    // Reopening a document removes every listener on its window, Zeno's world's included.
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html>
        <script>
        window.addEventListener("load", () => {
          // The written document loads too, and this window is still its window.
          if (window.rewritten) return;
          window.rewritten = true;
          document.open();
          document.write(
            "<p>written again</p><script>throw new Error('after reopening');<\\/script>");
          document.close();
        });
        </script>
        """, row: unrestricted ? .unrestricted : .offline)
    defer { canvas.close() }
    try await eventually("the failure after reopening") { !canvas.failures.all.isEmpty }
    #expect(canvas.failures.all.map(\.message) == ["Error: after reopening"])
    #expect(try await canvas.read("document.querySelector('p').textContent") == "written again")
  }

  @Test(
    "a script failing inside a document.write that implicitly reopens the document is reported",
    arguments: [true, false])
  func scriptErrorsAreReportedInsideImplicitDocumentWriteReopen(unrestricted: Bool) async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html>
        <script>
        window.addEventListener("load", () => {
          if (window.rewritten) return;
          window.rewritten = true;
          document.write(
            "<p>written directly</p><script>throw new Error('inside implicit reopen');<\\/script>");
          document.close();
        });
        </script>
        """, row: unrestricted ? .unrestricted : .offline)
    defer { canvas.close() }
    try await eventually("the failure inside implicit document.write reopen") {
      !canvas.failures.all.isEmpty
    }
    #expect(canvas.failures.all.map(\.message) == ["Error: inside implicit reopen"])
    #expect(try await canvas.read("document.querySelector('p').textContent") == "written directly")
  }

  @Test("only a real failure of the page's own main frame is reported")
  func onlyTheMainFramesRealFailuresAreReported() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html>
        <iframe srcdoc="<script>throw new Error('in a frame')</script>"></iframe>
        <img src="data:image/png;base64,broken">
        <script>
        const handlers = window.webkit?.messageHandlers ?? {};
        document.documentElement.dataset.handler = typeof handlers.zenoCanvasScriptError;
        window.dispatchEvent(new ErrorEvent("error", {
          message: "forged", lineno: 1, colno: 1, filename: location.href,
          error: new SyntaxError("forged"),
        }));
        Promise.reject(new Error("handled")).catch(() => {});
        try { throw new Error("caught"); } catch {}
        window.addEventListener("load", () => setTimeout(() => { throw new Error("last"); }, 50));
        </script>
        """, row: .unrestricted)
    defer { canvas.close() }
    try await eventually("the one real failure to be reported") {
      canvas.failures.all.contains { $0.message == "Error: last" }
    }
    #expect(canvas.failures.all.map(\.message) == ["Error: last"])
    // The page's own world has no way to say a script failed but to fail.
    #expect(try await canvas.read("document.documentElement.dataset.handler") == "undefined")
  }

  /// Why the collector takes every `unhandledrejection` while it takes only a trusted `error`:
  /// WebKit 22625 marks the first as untrusted even when it raised the event itself.
  @Test("WebKit marks its own error events as trusted and its own rejection events as not")
  func webKitsOwnRejectionEventsAreUntrusted() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <!doctype html>
        <script>
        const seen = document.documentElement.dataset;
        window.addEventListener("error", event => { seen.error = String(event.isTrusted); });
        window.addEventListener("unhandledrejection", event => {
          seen.rejection = String(event.isTrusted);
        });
        Promise.reject(new Error("nothing handles this"));
        throw new Error("nothing catches this");
        </script>
        """, row: .unrestricted)
    defer { canvas.close() }
    try await eventually("both events") {
      (try? await canvas.read("document.documentElement.dataset.rejection")) != nil
    }
    #expect(try await canvas.read("document.documentElement.dataset.error") == "true")
    #expect(try await canvas.read("document.documentElement.dataset.rejection") == "false")
  }

  @Test("a page whose scripts are off, or that Zeno built itself, reports nothing")
  func nothingIsCollectedWhereNoAuthoredScriptRuns() async throws {
    let throwing = "<!doctype html><script>throw new Error('ran')</script><p id=shown>page</p>"
    let off = try await LoadedCanvas(html: throwing, row: .nothing)
    defer { off.close() }
    // A Markdown page never has its scripts on. Were one ever to, its errors would still be
    // Zeno's own page's, and not for the author of the document.
    let built = try await LoadedCanvas(html: throwing, row: .offline, kind: .markdown)
    defer { built.close() }
    for canvas in [off, built] {
      #expect(try await canvas.read("document.getElementById('shown').textContent") == "page")
      try await Task.sleep(for: .milliseconds(200))
      #expect(canvas.failures.all.isEmpty)
    }
  }

  @Test("a script error counts only from the shown page, cut to what is kept of one")
  func admitsOnlyThePagesOwnScriptErrors() {
    typealias Sender = WKCanvasBrowser.BridgeSender
    let here = LoadedCanvas.pane
    func admit(
      _ body: Any, from sender: Sender = Sender(host: LoadedCanvas.pane.pane),
      pane shown: PaneKey? = LoadedCanvas.pane, token: String? = "shown"
    ) -> CanvasScriptError? {
      WKCanvasBrowser.admitScriptError(body, from: sender, pane: shown, token: token)
    }
    let body: [String: Any] = [
      "token": "shown", "kind": "parse", "message": "SyntaxError: Unexpected token '='",
      "line": 4, "column": 5, "source": "",
    ]
    let parse = CanvasScriptError(
      kind: .parse, message: "SyntaxError: Unexpected token '='", line: 4, column: 5)
    #expect(admit(body) == parse)

    #expect(admit(body, from: Sender(isMainFrame: false, host: here.pane)) == nil)
    #expect(admit(body, from: Sender(isThisWebView: false, host: here.pane)) == nil)
    #expect(admit(body, from: Sender(scheme: "https", host: here.pane)) == nil)
    #expect(admit(body, from: Sender(host: "another-pane")) == nil)
    #expect(admit(body, pane: nil) == nil)
    #expect(admit(body, token: nil) == nil, "no document is shown or loading")
    #expect(admit(body.merging(["token": "the last document's"]) { $1 }) == nil)
    #expect(admit(body.merging(["kind": "warning"]) { $1 }) == nil)
    #expect(admit(body.merging(["message": 7]) { $1 }) == nil)
    #expect(admit("not an object") == nil)

    let odd = admit(
      body.merging(["kind": "rejection", "line": -3, "column": "five", "source": 9]) { $1 })
    #expect(odd == CanvasScriptError(kind: .rejection, message: parse.message))
    let long = admit(
      body.merging([
        "message": String(repeating: "é", count: 600),
        "source": "https://example.com/" + String(repeating: "a", count: 3000),
      ]) { $1 })
    #expect(long?.message == String(repeating: "é", count: 512), "1024 bytes of UTF-8")
    #expect(long?.source.utf8.count == 2048)
  }

  @Test("a message to the bridge counts only from the shown page, within a canvas's limits")
  func admitsOnlyThePagesOwnCalls() {
    typealias Sender = WKCanvasBrowser.BridgeSender
    let pane = LoadedCanvas.pane
    func admit(
      _ body: Any, from sender: Sender = Sender(host: LoadedCanvas.pane.pane),
      pane shown: PaneKey? = LoadedCanvas.pane,
      token: String? = "shown", bridgeEnabled: Bool = true
    ) -> Result<CanvasBridgeCall, WKCanvasBrowser.BridgeRefusal> {
      WKCanvasBrowser.admit(
        body, from: sender, pane: shown, token: token, bridgeEnabled: bridgeEnabled)
    }
    func refusal(_ reason: String) -> Result<CanvasBridgeCall, WKCanvasBrowser.BridgeRefusal> {
      .failure(.init(reason: reason))
    }
    let post: [String: Any] = ["token": "shown", "call": "post", "body": "Tests pass."]
    func action(_ id: Any = "fixture.greet", args: Any = "") -> [String: Any] {
      ["token": "shown", "call": "action", "id": id, "args": args, "pane": NSNull()]
    }

    #expect(admit(post) == .success(.post(body: "Tests pass.", group: nil, delivery: nil)))
    #expect(
      admit(post.merging(["group": "team", "delivery": "when_idle"]) { $1 })
        == .success(.post(body: "Tests pass.", group: "team", delivery: "when_idle")))
    #expect(
      admit(action(args: #"{"word":"hi"}"#).merging(["pane": "otter"]) { $1 })
        == .success(.action(id: "fixture.greet", argsJSON: #"{"word":"hi"}"#, pane: "otter")))
    #expect(admit(action()) == .success(.action(id: "fixture.greet", argsJSON: "", pane: nil)))

    // Where it came from.
    let notThePage = refusal("window.zeno is for the canvas's own page")
    #expect(admit(post, bridgeEnabled: false) == refusal("this canvas has no window.zeno"))
    #expect(admit(post, from: Sender(isThisWebView: false, host: pane.pane)) == notThePage)
    #expect(admit(post, from: Sender(scheme: "https", host: pane.pane)) == notThePage)
    #expect(admit(post, from: Sender(scheme: "", host: "")) == notThePage)
    #expect(admit(post, from: Sender(host: "p2another")) == notThePage)
    #expect(admit(post, pane: nil) == notThePage)
    #expect(
      admit(post, from: Sender(isMainFrame: false, host: pane.pane))
        == refusal("window.zeno is for the canvas's page, not a frame in it"))

    // Which document sent it.
    let stale = refusal("this document is no longer the canvas's page")
    #expect(admit(post, token: "newer") == stale)
    #expect(admit(post, token: nil) == stale)
    #expect(admit(post.filter { $0.key != "token" }) == stale)
    #expect(admit(post.merging(["token": 5]) { $1 }) == stale)
    #expect(admit("post") == stale)

    // What it asks for.
    #expect(
      admit(post.merging(["call": "info"]) { $1 }) == refusal("window.zeno has post and action"))
    #expect(admit(post.merging(["body": 5]) { $1 }) == refusal("the message must be a string"))
    #expect(admit(post.merging(["group": 5]) { $1 }) == refusal("group must be a string"))
    #expect(admit(post.merging(["delivery": true]) { $1 }) == refusal("delivery must be a string"))
    let most = String(repeating: "x", count: WKCanvasBrowser.largestPostBytes)
    #expect(
      admit(post.merging(["body": most]) { $1 })
        == .success(.post(body: most, group: nil, delivery: nil)))
    // Bytes, not characters: this is one character under the limit and one byte over it.
    #expect(
      admit(post.merging(["body": String(most.dropLast(2)) + "é"]) { $1 })
        == .success(.post(body: String(most.dropLast(2)) + "é", group: nil, delivery: nil)))
    #expect(
      admit(post.merging(["body": String(most.dropLast()) + "é"]) { $1 })
        == refusal("the message is 1048577 bytes, over the 1048576 a message may be"))

    #expect(admit(action("")) == refusal("the action's id is empty"))
    #expect(admit(action(7)) == refusal("the action's id must be a string"))
    #expect(
      admit(action("core.split_right"))
        == refusal(
          "core.split_right is one of Zeno's own actions, and a canvas runs plugin actions only"))
    for args in ["[1]", "{", "5", #""word""#] {
      #expect(admit(action(args: args)) == refusal("args must be a JSON object"), "\(args)")
    }
    #expect(admit(action(args: ["word": "hi"])) == refusal("args must be a JSON object"))
    #expect(
      admit(action().merging(["pane": 3]) { $1 }) == refusal("pane must be a string"))
    let filler = String(repeating: "x", count: WKCanvasBrowser.largestArgsBytes - 13)
    let largest = #"{"filler":""# + filler + #""}"#
    #expect(
      admit(action(args: largest))
        == .success(.action(id: "fixture.greet", argsJSON: largest, pane: nil)))
    #expect(
      admit(action(args: #"{"filler":"x"# + filler + #""}"#))
        == refusal("the action's arguments are 65537 bytes, over the 65536 a canvas may pass"))
  }

  @Test("an unrestricted page with a hanging image finishes at DOMContentLoaded and reports errors")
  func hangingImageDoesNotHidePage() async throws {
    let server = try HangingServer()
    defer { server.stop() }
    let html = """
      <!doctype html>
      <p id="msg">readable</p>
      <img src="http://127.0.0.1:\(server.port)/hang.png">
      <script>throw new Error("early");</script>
      """
    let started = ContinuousClock.now
    let canvas = try await LoadedCanvas(html: html, row: .unrestricted, readyTimeoutMs: 10_000)
    defer { canvas.close() }
    #expect(started.duration(to: .now) < .seconds(5), "finished at DOMContentLoaded, not timeout")
    #expect(try await canvas.read("document.getElementById('msg').textContent") == "readable")
    try await eventually("the early script error") { !canvas.failures.all.isEmpty }
    #expect(canvas.failures.all.map(\.message) == ["Error: early"])
  }

  @Test("an unrestricted page with a hanging stylesheet and no blocking script finishes promptly")
  func hangingStylesheetWithoutBlockingScriptDoesNotHidePage() async throws {
    let server = try HangingServer()
    defer { server.stop() }
    let html = """
      <!doctype html>
      <link rel="stylesheet" href="http://127.0.0.1:\(server.port)/hang.css">
      <p id="msg">styled later</p>
      """
    let started = ContinuousClock.now
    let canvas = try await LoadedCanvas(html: html, row: .unrestricted, readyTimeoutMs: 10_000)
    defer { canvas.close() }
    #expect(started.duration(to: .now) < .seconds(5), "finished at DOMContentLoaded, not timeout")
    #expect(try await canvas.read("document.getElementById('msg').textContent") == "styled later")
  }

  @Test("a blocking script that never answers is bounded by readyTimeoutMs and shows what parsed")
  func hangingBlockingScriptShowsAfterReadyTimeout() async throws {
    let server = try HangingServer()
    defer { server.stop() }
    let html = """
      <!doctype html>
      <p id="above">visible above</p>
      <script src="http://127.0.0.1:\(server.port)/hang.js"></script>
      <p id="below">blocked below</p>
      """
    let canvas = try await LoadedCanvas(html: html, row: .unrestricted, readyTimeoutMs: 250)
    defer { canvas.close() }
    #expect(
      try await canvas.read("document.getElementById('above').textContent") == "visible above")
  }

  @Test("window.zeno delivers JSON, unsubscribes, and reports listener failures")
  func canvasEventsReachJavaScript() async throws {
    let canvas = try await LoadedCanvas(
      html: """
        <p id="value"></p>
        <script>
          const value = document.getElementById("value");
          const stop = window.zeno.on("update", data => {
            value.textContent = JSON.stringify(data);
            stop();
          });
          window.zeno.on("update", () => { throw new Error("listener failed"); });
          window.zeno.on("update", () => Promise.reject(new Error("async listener failed")));
          window.zeno.on("update", () => {
            value.dataset.count = Number(value.dataset.count || 0) + 1;
          });
          window.zeno.on("other", () => { value.textContent = "wrong event"; });
        </script>
        """, row: .unrestricted)
    defer { canvas.close() }

    let data = #"{"text":"</script><script>throw Error('injected')</script>","value":null}"#
    canvas.browser.deliver(.init(revision: 1, name: "update", dataJSON: data))
    try await eventually("both listener errors and the following listener") {
      let count = try? await canvas.read("document.getElementById('value').dataset.count")
      return count == "1" && canvas.failures.all.count == 2
    }
    #expect(try await canvas.read("document.getElementById('value').textContent") == data)
    #expect(canvas.failures.all.map(\.message).contains { $0.contains("listener failed") })
    #expect(canvas.failures.all.map(\.message).contains { $0.contains("async listener failed") })

    canvas.browser.deliver(.init(revision: 1, name: "update", dataJSON: "false"))
    try await eventually("the remaining listener") {
      (try? await canvas.read("document.getElementById('value').dataset.count")) == "2"
    }
    #expect(try await canvas.read("document.getElementById('value').textContent") == data)
  }

  @Test(
    "a page that is rewritten keeps the keyboard, and one loading takes it from nobody",
    arguments: [
      "<input>", "<input autofocus>", "<input id='f'><script>f.focus()</script>",
      "<input id='f'><script>window.focus(); f.focus(); f.select()</script>",
    ], [true, false])
  func aRewrittenPageKeepsTheKeyboard(body: String, pageHasIt: Bool) async throws {
    let window = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    let canvas = try await LoadedCanvas(
      html: "<input>", row: .unrestricted, readyTimeoutMs: 10_000)
    defer { canvas.close() }
    let elsewhere = NSTextView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
    window.contentView?.addSubview(elsewhere)
    window.contentView?.addSubview(canvas.browser.view)
    let shown = try #require(canvas.browser.focusTarget as? WKWebView)
    #expect(window.makeFirstResponder(pageHasIt ? shown : elsewhere))
    var beforeSwap: NSResponder?
    canvas.browser.onBeforeSwap = { _, _ in beforeSwap = window.firstResponder }

    let page = CanvasPage(
      revision: 2, kind: .html, title: nil, html: body,
      policy: LoadedCanvas.Row.unrestricted.policy)
    try await canvas.browser.load(page, for: LoadedCanvas.pane, generation: 1)

    let swapped = try #require(canvas.browser.focusTarget as? WKWebView)
    #expect(swapped !== shown)
    #expect(beforeSwap === (pageHasIt ? shown : elsewhere))
    // Answered after what the page asked of the window before it.
    _ = try await canvas.read("document.readyState")
    #expect(window.firstResponder === (pageHasIt ? swapped : elsewhere))
  }

  @Test("a page that focuses a field by itself takes the keyboard from nobody")
  func aPageTakesTheKeyboardFromNobody() async throws {
    let window = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    let canvas = try await LoadedCanvas(
      html: "<input id='f'>",
      row: .unrestricted, readyTimeoutMs: 10_000)
    defer { canvas.close() }
    let elsewhere = NSTextView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
    window.contentView?.addSubview(elsewhere)
    window.contentView?.addSubview(canvas.browser.view)
    let page = try #require(canvas.browser.focusTarget as? WKWebView)
    #expect(window.makeFirstResponder(elsewhere))

    let focused = try await page.callAsyncJavaScript(
      "window.focus(); f.focus(); return document.activeElement.id", arguments: [:], in: nil,
      contentWorld: .page)
    #expect(focused as? String == "f")
    _ = try await canvas.read("document.readyState")
    #expect(window.firstResponder === elsewhere)
  }

  @Test(
    "a replacement page stays behind the shown one, keeps focus off autofocus, and cancels cleanly")
  func stagingReplacementKeepsShownPageAndCancelsCleanly() async throws {
    let server = try HangingServer()
    defer { server.stop() }
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    let canvas = try await LoadedCanvas(
      html: "<p id='v'>rev 1</p><script>localStorage.setItem('kept', 'yes');</script>",
      row: .unrestricted, readyTimeoutMs: 10_000)
    defer { canvas.close() }
    window.contentView?.addSubview(canvas.browser.view)
    let shownView = try #require(canvas.browser.focusTarget as? WKWebView)
    window.makeFirstResponder(shownView)

    let rev2 = CanvasPage(
      revision: 2, kind: .html, title: nil,
      html:
        "<input id='f' autofocus><script src='http://127.0.0.1:\(server.port)/hang.js'></script>",
      policy: LoadedCanvas.Row.unrestricted.policy)
    let loadRev2 = Task { @MainActor in
      try await canvas.browser.load(rev2, for: LoadedCanvas.pane, generation: 1)
    }
    try await eventually("the hanging script connection") { server.acceptedCount() >= 1 }
    #expect(canvas.browser.focusTarget === shownView)
    #expect(canvas.browser.view.subviews.count == 2)
    let staging = try #require(canvas.browser.view.subviews.first)
    #expect(staging !== shownView, "staging sits behind the shown view")
    #expect(!staging.acceptsFirstResponder)
    #expect(!staging.isAccessibilityElement())
    #expect(staging.accessibilityChildren()?.isEmpty == true)
    #expect(staging.hitTest(NSPoint(x: 10, y: 10)) == nil)
    let responder = window.firstResponder as? NSView
    #expect(responder === shownView || responder?.isDescendant(of: shownView) == true)

    canvas.browser.cancelLoad()
    do {
      try await loadRev2.value
      Issue.record("expected cancelled load to throw")
    } catch is CancellationError {}
    #expect(canvas.browser.view.subviews == [shownView])
    #expect(try await canvas.read("document.getElementById('v').textContent") == "rev 1")

    var paintedGreenBeforeSwap = false
    var stagingBehindBeforeSwap = false
    canvas.browser.onBeforeSwap = { view, snapshot in
      stagingBehindBeforeSwap = canvas.browser.view.subviews.first === view
      if let snapshot, let tiff = snapshot.tiffRepresentation,
        let rep = NSBitmapImageRep(data: tiff),
        let color = rep.colorAt(x: rep.pixelsWide / 2, y: rep.pixelsHigh / 2)?
          .usingColorSpace(.sRGB)
      {
        paintedGreenBeforeSwap = color.greenComponent > 0.8 && color.redComponent < 0.2
      }
    }
    let rev3 = CanvasPage(
      revision: 3, kind: .html, title: nil,
      html: "<style>html,body{background:#00ff00;margin:0;height:100%}</style><p id='v'>rev 3</p>",
      policy: LoadedCanvas.Row.unrestricted.policy)
    try await canvas.browser.load(rev3, for: LoadedCanvas.pane, generation: 1)
    #expect(stagingBehindBeforeSwap)
    #expect(paintedGreenBeforeSwap, "staging view painted its green frame before swapping in front")
    let swapped = try #require(canvas.browser.focusTarget as? WKWebView)
    #expect(swapped !== shownView)
    #expect(canvas.browser.view.subviews == [swapped])
    let text =
      try await swapped.callAsyncJavaScript(
        "return document.getElementById('v').textContent;", arguments: [:], in: nil,
        contentWorld: .world(name: "Zeno Canvas WebKit Test")) as? String
    let kept =
      try await swapped.callAsyncJavaScript(
        "return localStorage.getItem('kept');", arguments: [:], in: nil,
        contentWorld: .world(name: "Zeno Canvas WebKit Test")) as? String
    #expect(text == "rev 3")
    #expect(kept == "yes", "localStorage survives same-policy writes")
  }

  @Test(
    "the ready message handler stays in Zeno's isolated world and out of the page's",
    arguments: [true, false])
  func readyHandlerIsInvisibleToPage(unrestricted: Bool) async throws {
    let canvas = try await LoadedCanvas(
      html: "<p>ready</p>", row: unrestricted ? .unrestricted : .offline)
    defer { canvas.close() }
    let handlerType = try await canvas.asPage(
      "return typeof window.webkit?.messageHandlers?.\(WKCanvasBrowser.readyMessage);")
    #expect(handlerType == "undefined")
    let zenoType = try await canvas.asPage("return typeof window.zeno;")
    #expect(zenoType == (unrestricted ? "object" : "undefined"))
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
    <img src="zeno-canvas://another-pane/image.png">
    <iframe src="\(host)/frame"></iframe>
    <iframe src="zeno-canvas://another-pane/"></iframe>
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
  let bridge: Bridge
  let failures: Failures

  /// The script errors the browser let through, in order.
  final class Failures {
    var all: [CanvasScriptError] = []
  }

  /// The calls the page's `window.zeno` made that the browser let through, in order.
  final class Bridge {
    var calls: [CanvasBridgeCall] = []
  }

  /// The navigations the browser refused and the links it handed out to open, in order.
  final class Seen {
    var refused: [String] = []
    var opened: [String] = []
  }

  /// The rows of the core's policy that differ in what the shell must do. `offline` and
  /// `nothing` are what these tests always ran under, as scripts on and scripts off.
  enum Row {
    case unrestricted
    case offline
    case nothing

    var policy: CanvasPolicy {
      CanvasPolicy(
        loadSchemes: ["zeno-canvas", "data", "blob", "about"], scriptsEnabled: self != .nothing,
        externalLinkSchemes: ["http", "https", "mailto"], allowNetwork: self == .unrestricted,
        lockdownMode: self == .offline, bridgeEnabled: self == .unrestricted)
    }
  }

  init(html: String, scripts: Bool) async throws {
    try await self.init(html: html, row: scripts ? .offline : .nothing)
  }

  /// `answering` is what the shell answers each call the page's `window.zeno` makes.
  init(
    html: String, row: Row, dialogs: any CanvasDialogs = RecordingDialogs(),
    title: String? = nil, callsign: String = "", opener: String = "",
    kind: CanvasPage.Kind = .html,
    readyTimeoutMs: Int = WKCanvasBrowser.defaultReadyTimeoutMs,
    answering: @escaping (CanvasBridgeCall) -> CanvasBridgeAnswer = { _ in
      .refused("the test staged no answer")
    }
  ) async throws {
    let browser = WKCanvasBrowser(dialogs: dialogs, readyTimeoutMs: readyTimeoutMs)
    let seen = Seen()
    let bridge = Bridge()
    browser.onBridgeCall = { call, reply in
      bridge.calls.append(call)
      reply(answering(call))
    }
    self.bridge = bridge
    let failures = Failures()
    browser.onScriptError = { error, revision in
      #expect(revision == 1)
      failures.all.append(error)
    }
    self.failures = failures
    browser.onBlockedNavigation = { seen.refused.append($0?.absoluteString ?? "nil") }
    browser.onLink = { _, url in seen.opened.append(url.absoluteString) }
    self.seen = seen
    browser.view.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let policy = row.policy
    do {
      try await browser.prepare(policy)
      try await browser.load(
        CanvasPage(
          revision: 1, kind: kind, title: title, html: html, policy: policy,
          callsign: callsign, opener: opener),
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
      contentWorld: .world(name: "Zeno Canvas WebKit Test")) as? String
  }

  /// The string a function body returns when run in the page's own world, as its scripts run.
  func asPage(_ body: String, _ arguments: [String: Any] = [:]) async throws -> String? {
    try await webView.callAsyncJavaScript(
      body, arguments: arguments, in: nil, contentWorld: .page) as? String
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

/// Answers each dialog at once, as a person agreeing would, and keeps what was asked.
@MainActor
final class RecordingDialogs: CanvasDialogs {
  var calls: [String] = []
  /// Whether each dialog in `calls` came with the offer to stop the page's dialogs.
  var offered: [Bool] = []
  /// Take the offer to stop the page's dialogs the first time it is made.
  var stopsWhenOffered = false

  private func stops(_ offersStop: Bool) -> Bool {
    offered.append(offersStop)
    return offersStop && stopsWhenOffered
  }

  func alert(
    _ message: String, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (Bool) -> Void
  ) {
    calls.append("alert \(message)")
    done(stops(offersStop))
  }

  func confirm(
    _ message: String, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (Bool, Bool) -> Void
  ) {
    calls.append("confirm \(message)")
    done(true, stops(offersStop))
  }

  func prompt(
    _ message: String, defaultText: String?, offersStop: Bool, in window: NSWindow?,
    done: @escaping @MainActor (String?, Bool) -> Void
  ) {
    calls.append("prompt \(message) \(defaultText ?? "nil")")
    done("typed", stops(offersStop))
  }

  func chooseFiles(
    multiple: Bool, directories: Bool, in window: NSWindow?,
    done: @escaping @MainActor ([URL]?) -> Void
  ) {
    calls.append("files")
    done(nil)
  }
}

/// Accepts TCP connections on 127.0.0.1 and holds them open without answering, to simulate a
/// resource on a dead or stalled server.
private final class HangingServer {
  let port: UInt16
  private var descriptor: Int32
  private var clients: [Int32] = []

  init() throws {
    let descriptor = socket(AF_INET, SOCK_STREAM, 0)
    guard descriptor >= 0 else { throw POSIXError(.EIO) }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    var length = socklen_t(MemoryLayout<sockaddr_in>.size)
    let ready = withUnsafeMutablePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
        bind(descriptor, address, length) == 0 && listen(descriptor, 64) == 0
          && fcntl(descriptor, F_SETFL, O_NONBLOCK) == 0
          && getsockname(descriptor, address, &length) == 0
      }
    }
    guard ready else {
      close(descriptor)
      throw POSIXError(.EADDRNOTAVAIL)
    }
    self.descriptor = descriptor
    port = UInt16(bigEndian: address.sin_port)
  }

  func acceptedCount() -> Int {
    while true {
      let client = accept(descriptor, nil, nil)
      guard client >= 0 else { break }
      clients.append(client)
    }
    return clients.count
  }

  func stop() {
    for client in clients { close(client) }
    clients.removeAll()
    if descriptor >= 0 {
      close(descriptor)
      descriptor = -1
    }
  }

  deinit { stop() }
}
