import AppKit
import Testing
import WebKit
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let canvasScreens: [MapScreen] = documentScreens + webScreens + errorScreens

  // MARK: Documents in a window

  /// A canvas beside an agent, drawn by the real web view.
  private static func document(
    _ name: String, _ title: String, when: String, kind: CanvasInfo.Kind, named: String,
    leadsTo: [String] = [], page: @escaping @MainActor () throws -> Zeno_CanvasRendered,
    then: @escaping @MainActor (MapStage, ZenoWindow) async throws -> Void = { _, _ in }
  ) -> MapScreen {
    MapScreen(
      id: "canvas.\(name)", group: "Documents", title: title, when: when,
      sources: ["Sources/ZenoMac/CanvasView.swift", "Sources/ZenoMac/WKCanvasBrowser.swift"],
      leadsTo: leadsTo
    ) { stage in
      let rendered = try page()
      stage.answerFromCore {
        if case .canvasPage = $0.payload { return .canvasRendered(rendered) }
        return nil
      }
      let shell = stage.window(.withCanvas(canvas(kind, named)))
      stage.front(shell.window)
      try await stage.turn(milliseconds: 1500)
      try await then(stage, shell)
      return try await stage.screenshot(of: shell.window)
    }
  }

  private static func find(_ needle: String)
    -> @MainActor (MapStage, ZenoWindow) async throws ->
    Void
  {
    { stage, shell in
      let chrome = try #require(
        shell.window.contentView?.descendants(PaneChrome.self).first { $0.canvas != nil })
      let bar = FindBar()
      bar.open(over: chrome)
      if !needle.isEmpty {
        bar.state.needle = needle
        bar.typed(needle)
      }
      try await stage.turn(milliseconds: 900)
    }
  }

  private static var documentScreens: [MapScreen] {
    let plan: @MainActor @Sendable () throws -> Zeno_CanvasRendered = {
      try MapCanvas.conformance("Markdown keeps tables, tasks, code and raw HTML")
    }
    return [
      document(
        "markdown", "A Markdown document", when: "An agent opens a plan beside its terminal.",
        kind: .markdown, named: "Plan & review", leadsTo: ["canvas.find", "window.busy"],
        page: plan),
      document(
        "diff", "A diff", when: "The document holds a diff.", kind: .markdown, named: "Changes",
        page: { try MapCanvas.conformance("a diff block is colored line by line") }),
      document(
        "image", "An image", when: "An agent opens an image. A click shows it at its own size.",
        kind: .image, named: "Orders by day",
        page: {
          try MapCanvas.conformance("an SVG with only a viewBox is embedded as an image") {
            $0.replacing(
              /base64,[^"]*/, with: "base64," + Data(MapCanvas.chart.utf8).base64EncodedString())
          }
        }),
      document(
        "empty", "An empty document", when: "An agent opened a canvas and wrote nothing yet.",
        kind: .markdown, named: "Notes",
        page: { try MapCanvas.conformance("empty Markdown makes a blank page") }),
      document(
        "find", "The find bar, just opened", when: "You press ⌘F over a document.",
        kind: .markdown, named: "Plan & review", leadsTo: ["canvas.find-none"], page: plan,
        then: find("")),
      document(
        "find-match", "Finding text", when: "You type a word the document has.",
        kind: .markdown, named: "Plan & review", page: plan, then: find("Owner")),
      document(
        "find-none", "Nothing found", when: "You type a word the document does not have.",
        kind: .markdown, named: "Plan & review", page: plan, then: find("refund")),
      document(
        "blocked-offline", "A web page your settings do not load",
        when: "An agent opens a web page and your config file keeps canvases offline.",
        kind: .url, named: "Docs",
        page: { try MapCanvas.conformance("offline draws a refusal in place of a URL canvas") }),
    ]
  }

  // MARK: Web pages

  private static let orders = URL(string: "https://atlas.example/orders")!

  /// A URL canvas alone. The page is ours, since the map loads nothing from the web, and what the
  /// web view says about it is scripted.
  private static func web(
    _ name: String, _ title: String, when: String, at url: URL = orders,
    page: String? =
      MapCanvas.orders, leadsTo: [String] = [],
    _ act: @escaping @MainActor (MapStage, CanvasView, MapBrowser) async throws -> Void
  ) -> MapScreen {
    MapScreen(
      id: "canvas.\(name)", group: "Web pages", title: title, when: when,
      sources: ["Sources/ZenoMac/CanvasView.swift", "Sources/ZenoMac/CanvasStrip.swift"],
      leadsTo: leadsTo
    ) { stage in
      try await stage.canvas(
        MapCanvas.url(url), browser: MapBrowser(page: page), act)
    }
  }

  private static var webScreens: [MapScreen] {
    let local = URL(string: "http://localhost:3000/orders")!
    let loaded = CanvasWebState(url: orders, title: "Orders", canGoBack: true)
    return [
      web(
        "web", "A web page", when: "An agent opens a web page beside its terminal.",
        leadsTo: ["canvas.web-editing", "canvas.web-loading"]
      ) { _, _, browser in
        browser.onWebState?(CanvasWebState(url: orders, title: "Orders"))
      },
      web(
        "web-history", "Back and Forward", when: "You followed links and went back a page."
      ) { _, _, browser in
        browser.onWebState?(
          CanvasWebState(url: orders, title: "Orders", canGoBack: true, canGoForward: true))
      },
      web(
        "web-loading", "Loading", when: "The page is on its way. Reload becomes stop.", page: nil,
        leadsTo: ["canvas.web", "canvas.web-failed"]
      ) { _, _, browser in
        browser.onWebState?(CanvasWebState(url: orders, isLoading: true))
      },
      web(
        "web-editing", "Typing an address",
        when: "You click the address or press ⌘L, and type a new one.",
        leadsTo: ["canvas.web-loading"]
      ) { _, view, browser in
        browser.onWebState?(loaded)
        let window = try #require(view.window)
        view.strip.focusField(in: window)
        let editor = try #require(view.strip.field.currentEditor(), "the address took no keyboard")
        editor.selectAll(nil)
        editor.insertText("atlas.example/refunds")
      },
      web(
        "web-long-address", "A long address", when: "The address is wider than the canvas.",
        at: URL(
          string: "https://atlas.example/orders/2026/12/reports/weekly?region=north&status=open"
            + "&sort=newest&columns=customer,total,discount,refund,carrier")!
      ) { _, _, _ in },
      web(
        "web-forwarding", "Connecting to another machine",
        when: "The page is on a machine you reach over SSH, and Zeno is forwarding its port.",
        at: local, page: nil, leadsTo: ["canvas.web-forwarded", "canvas.web-not-forwarded"]
      ) { _, _, _ in },
      web(
        "web-forwarded", "Another machine's page",
        when: "The port is forwarded. The address stays the one the agent gave.", at: local
      ) { _, view, browser in
        view.forwarded(
          asked: local.absoluteString, reached: "http://localhost:61234/orders", error: "")
        browser.onWebState?(
          CanvasWebState(url: URL(string: "http://localhost:61234/orders"), title: "Orders"))
      },
      web(
        "web-not-forwarded", "The port was not forwarded",
        when: "The other machine refused the connection.", at: local, page: nil
      ) { _, view, _ in
        view.forwarded(
          asked: local.absoluteString, reached: "",
          error: "devenv refused a connection to port 3000")
      },
      web(
        "web-failed", "The page did not load",
        when: "The site cannot be found. You can open the address in your browser instead.",
        page: nil, leadsTo: ["canvas.web-loading"]
      ) { _, _, browser in
        browser.onWebState?(CanvasWebState(url: orders))
        browser.onWebNotice?(
          .failed("A server with the specified hostname could not be found.", orders))
      },
      web(
        "web-download", "A download was refused", when: "You click a link to a file."
      ) { _, _, browser in
        browser.onWebState?(loaded)
        browser.onWebNotice?(.unshowable(URL(string: "https://atlas.example/orders.zip")))
      },
    ]
  }

  // MARK: Errors

  private static func script(
    _ name: String, _ title: String, when: String, _ errors: [CanvasScriptError]
  ) -> MapScreen {
    MapScreen(
      id: "canvas.\(name)", group: "When something is wrong", title: title, when: when,
      sources: ["Sources/ZenoMac/CanvasErrorBanner.swift", "Sources/ZenoMac/CanvasView.swift"]
    ) { stage in
      try await stage.canvas(MapCanvas.htmlPage, browser: MapBrowser(page: MapCanvas.orders)) {
        _, _, browser in
        for error in errors { browser.onScriptError?(error, 1) }
      }
    }
  }

  private static func broken(
    _ name: String, _ title: String, when: String, _ source: MapPageSource,
    _ failure: MapBrowser.Failure? = nil
  ) -> MapScreen {
    MapScreen(
      id: "canvas.\(name)", group: "When something is wrong", title: title, when: when,
      sources: ["Sources/ZenoMac/CanvasView.swift"]
    ) { stage in
      let browser = MapBrowser(page: MapCanvas.orders)
      browser.failure = failure
      return try await stage.canvas(source, browser: browser) { stage, _, browser in
        guard failure == .contentLost else { return }
        // Zeno reloads a page that stops once, and gives up when it stops again.
        for _ in 0..<2 {
          browser.loseContent()
          try await stage.turn(milliseconds: 150)
        }
      }
    }
  }

  private static var errorScreens: [MapScreen] {
    let first = CanvasScriptError(
      kind: .exception, message: "TypeError: undefined is not an object (evaluating 'cart.items')",
      line: 42, column: 17)
    let others = [
      CanvasScriptError(
        kind: .load, message: "The script did not load",
        source: "https://cdn.atlas.example/chart.js"),
      CanvasScriptError(kind: .rejection, message: "Error: orders are not ready"),
    ]
    let many = (1...25).map {
      CanvasScriptError(
        kind: .exception, message: "RangeError: no order \($0)", line: UInt32($0), column: 1)
    }
    return [
      script(
        "script-error", "One script error",
        when: "A script in an agent's page failed. The agent can read this too.", [first]),
      script(
        "script-errors", "Several script errors", when: "Three things in the page failed.",
        [first] + others),
      script(
        "script-errors-many", "More errors than are kept", when: "The page failed over and over.",
        many),
      script(
        "script-error-long", "A long script error", when: "The error is wider than the canvas.",
        [
          CanvasScriptError(
            kind: .exception,
            message: "Error: the order list could not be drawn because the server answered with a "
              + "page of HTML where the script expected a list of orders in JSON",
            line: 1204, column: 88)
        ]),
      broken(
        "unreadable", "The page could not be read",
        when: "The canvas's machine did not hand over the page.", MapPageSource(page: nil)),
      broken(
        "no-rules", "Safety rules did not install",
        when: "Zeno could not set what the page may reach, so it shows nothing.",
        MapCanvas.htmlPage, .prepare),
      broken(
        "undrawable", "The page could not be drawn", when: "The web view refused the page.",
        MapCanvas.htmlPage, .load),
      broken(
        "stopped", "The page crashed twice",
        when: "The page's process stopped, and stopped again after Zeno reloaded it.",
        MapCanvas.htmlPage, .contentLost),
    ]
  }
}

/// A window with no frame that can still hold the keyboard, without which its buttons draw dim.
private final class KeyableWindow: NSWindow {
  override var canBecomeKey: Bool { true }
}

extension MapStage {
  /// One canvas in a window of its own, after its first load.
  func canvas(
    _ source: MapPageSource, browser: MapBrowser,
    _ act: @MainActor (MapStage, CanvasView, MapBrowser) async throws -> Void
  ) async throws -> NSBitmapImageRep {
    answerRequests { _ in nil }
    let window = KeyableWindow(
      contentRect: NSRect(x: 0, y: 0, width: 760, height: 460), styleMask: [.borderless],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.appearance = theme.appearance
    own(window)
    let look = ZenoRenderer.Appearance()
    let view = CanvasView(
      pane: MapScene.key("p9", on: MapScene.devenv), revision: 1, title: "Orders", source: source,
      terminalAppearance: look, browser: browser)
    view.forward = { url, answer in
      answer(CanvasAuthority(url)?.isLoopback == true ? .forwarding : .direct)
    }
    window.contentView = view
    front(window)
    settle(window)
    try await turn(milliseconds: 500)
    try await act(self, view, browser)
    settle(window)
    try await turn(milliseconds: 500)
    defer { view.tearDown() }
    return try await screenshot(of: window)
  }
}
