import AppKit
import Testing
import WebKit
import ZenoRenderer
import os

@testable import ZenoMac

private let canvasPane = PaneKey(daemon: "local", pane: "canvas")
private let canvasPolicy = CanvasPolicy(
  loadSchemes: ["data", "blob", "about"], scriptsEnabled: false,
  externalLinkSchemes: ["http", "https", "mailto"])

private func page(_ revision: UInt64, kind: CanvasPage.Kind = .markdown) -> CanvasPage {
  CanvasPage(
    revision: revision, kind: kind, title: "Page \(revision)", html: "<p>Revision \(revision)</p>",
    policy: canvasPolicy)
}

private func scriptedPage(_ revision: UInt64) -> CanvasPage {
  CanvasPage(
    revision: revision, kind: .html, title: "Page \(revision)", html: "<script></script>",
    policy: CanvasPolicy(
      loadSchemes: ["data", "blob", "about"], scriptsEnabled: true,
      externalLinkSchemes: ["http", "https", "mailto"], lockdownMode: true))
}

/// What a canvas told its daemon of one page's scripts.
private struct ScriptErrorReport: Equatable {
  var revision: UInt64
  var errors: [CanvasScriptError]?
  var more = false
}

/// Lets what is already queued on the main actor run, for checking that nothing more follows.
@MainActor
private func settle() async {
  for _ in 0..<5 { await Task.yield() }
  try? await Task.sleep(for: .milliseconds(20))
}

private let webPolicy = CanvasPolicy(
  loadSchemes: [], scriptsEnabled: true, externalLinkSchemes: ["http", "https", "mailto"],
  allowNetwork: true, allowNavigation: true, persistentStore: true)

private func webPage(_ revision: UInt64, _ url: String) -> CanvasPage {
  CanvasPage(revision: revision, kind: .url, title: nil, html: "", url: url, policy: webPolicy)
}

extension CanvasView {
  /// An answer about the page the canvas shows now.
  fileprivate func forwarded(asked: String, reached: String, error: String) {
    forwarded(pageID: pageID, asked: asked, reached: reached, error: error)
  }
}

private func address(_ text: String) throws -> URL {
  try #require(URL(string: text))
}

@Suite("canvas view", .ownsTheSeam)
@MainActor
struct CanvasViewTests {
  enum CanvasMoveOrder: CaseIterable {
    case destinationFirst, sourceFirst, destinationOpensLast, canvasClosesBeforeDestinationOpens
    case policyResetsBeforeDestinationOpens
  }

  @Test("moving a canvas between windows keeps its live page", arguments: CanvasMoveOrder.allCases)
  func movesLiveCanvas(order: CanvasMoveOrder) async throws {
    _ = NSApplication.shared
    let renderer = try sharedRenderer(installAsCurrent: false)
    let revision = OSAllocatedUnfairLock(initialState: UInt64(1))
    let destinationHasCanvas = OSAllocatedUnfairLock(initialState: true)
    let resetsWhilePending = order == .policyResetsBeforeDestinationOpens
    let scriptsEnabled = OSAllocatedUnfairLock(initialState: resetsWhilePending)
    let destinationOpensLast =
      order == .destinationOpensLast || order == .canvasClosesBeforeDestinationOpens
      || resetsWhilePending
    let destinationName = "window-canvas-destination"
    let originName = "window-canvas-origin"
    let info = CanvasInfo(revision: 1, kind: .html, title: "Document")
    let wireRoster = Zeno_RosterChanged.with {
      $0.tabs = [
        .with {
          $0.tabID = "canvas-tab"
          $0.panes = [
            .with {
              $0.daemonID = canvasPane.daemon
              $0.paneID = canvasPane.pane
              $0.canvas = .with {
                $0.kind = .html
                $0.revision = 1
                $0.title = info.title
              }
            }
          ]
        }
      ]
    }
    let recording = seam(
      RecordingDispatcher { request in
        switch request.payload {
        case .readWindow:
          return .window(
            .with {
              if request.window == destinationName && destinationHasCanvas.withLock({ $0 }) {
                $0.roster = wireRoster
              } else if destinationOpensLast && request.window == originName {
                $0.windows = [
                  .with {
                    $0.name = destinationName
                    $0.tabs = wireRoster.tabs
                  }
                ]
              }
            })
        case .canvasPage:
          let current = revision.withLock { $0 }
          return .canvasRendered(
            .with {
              $0.kind = .html
              $0.revision = current
              $0.html = "<input id='value' value='Document \(current)'>"
              $0.loadSchemes = ["zeno-canvas", "data", "blob", "about"]
              $0.scriptsEnabled = scriptsEnabled.withLock { $0 }
            })
        default: return nil
        }
      })
    func pageRequests() -> [String] {
      recording.requests.compactMap { request in
        if case .canvasPage = request.payload { return request.window }
        return nil
      }
    }
    let previousWindow = Core.windowInFront
    let origin = ZenoWindow(renderer: renderer, executable: "/unused")
    let destination = ZenoWindow(renderer: renderer, executable: "/unused")
    origin.opened(as: originName)
    if !destinationOpensLast { destination.opened(as: destinationName) }
    defer {
      for window in [origin, destination] {
        Windows.remove(window)
        window.windowWillClose(Notification(name: NSWindow.willCloseNotification))
        window.window.delegate = nil
        window.window.close()
      }
      Core.windowInFront = previousWindow
    }

    let showing = WindowContents(
      tab: "canvas-tab",
      tree: .pane(
        .init(
          daemon: canvasPane.daemon, paneID: canvasPane.pane,
          linkSocketPath: nil, canvas: info)),
      keyboard: canvasPane)
    let empty = WindowContents(tab: nil, tree: nil, keyboard: nil)
    let roster = Roster(wireRoster)
    origin.apply(showing)
    origin.apply(roster)
    try await eventually("the origin to focus its loaded page") {
      origin.window.firstResponder is WKWebView
    }
    let originalCanvas = try #require(origin.keyboardChrome()?.content as? CanvasView)
    let originalPage = try #require(origin.window.firstResponder as? WKWebView)
    _ = try await originalPage.callAsyncJavaScript(
      "document.getElementById('value').value = 'Live state';",
      arguments: [:], in: nil, contentWorld: .defaultClient)

    if order == .destinationFirst { destination.apply(showing) }
    origin.apply(empty)
    origin.apply(Roster(tabs: []))
    var discardedBeforeOpening = false
    if resetsWhilePending {
      #expect(originalPage.configuration.defaultWebpagePreferences.allowsContentJavaScript)
      scriptsEnabled.withLock { $0 = false }
      Core.deliver(
        .with {
          $0.canvasChanged = .with {
            $0.daemonID = canvasPane.daemon
            $0.paneID = canvasPane.pane
            $0.revision = info.revision
            $0.reset = true
          }
        })
      discardedBeforeOpening = originalPage.superview == nil
      #expect(pageRequests() == [originName])
    }
    if order == .canvasClosesBeforeDestinationOpens {
      #expect(originalPage.superview != nil)
      destinationHasCanvas.withLock { $0 = false }
      destination.opened(as: destinationName)
      #expect(originalPage.superview == nil)
      #expect(pageRequests() == [originName])
      return
    }
    if destinationOpensLast { destination.opened(as: destinationName) }
    destination.apply(roster)
    if order != .destinationFirst { destination.apply(showing) }

    let movedCanvas = try #require(destination.keyboardChrome()?.content as? CanvasView)
    try #require(movedCanvas === originalCanvas)
    if resetsWhilePending {
      try #require(discardedBeforeOpening)
      try await eventually("the destination to load the reset page") {
        destination.window.firstResponder is WKWebView
      }
      let resetPage = try #require(destination.window.firstResponder as? WKWebView)
      #expect(resetPage !== originalPage)
      #expect(!resetPage.configuration.defaultWebpagePreferences.allowsContentJavaScript)
      #expect(pageRequests() == [originName, destinationName])
      return
    }
    #expect(originalPage.window === destination.window)
    let value =
      try await originalPage.callAsyncJavaScript(
        "return document.getElementById('value').value;",
        arguments: [:], in: nil, contentWorld: .defaultClient) as? String
    #expect(value == "Live state")
    #expect(pageRequests() == [originName])

    revision.withLock { $0 = 2 }
    destination.apply(pane: canvasPane, canvasRevision: 2, reset: false)
    await until("the moved canvas to request a revision") {
      pageRequests() == [originName, destinationName]
    }
  }

  @Test("the find bar selects canvas text with scripts off")
  func findInCanvas() async throws {
    _ = NSApplication.shared
    _ = recorder()
    let source = TestCanvasSource()
    let browser = WKCanvasBrowser()
    let canvas = CanvasView(
      pane: canvasPane, revision: 1, title: "Opening", source: source,
      terminalAppearance: Appearance(), browser: browser, openLink: { _ in })
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    window.isReleasedWhenClosed = false
    let chrome = PaneChrome(frame: try #require(window.contentView).bounds, content: canvas)
    window.contentView?.addSubview(chrome)
    let bar = FindBar()
    defer {
      bar.close()
      canvas.tearDown()
      window.close()
    }

    await until("the first canvas page request") { source.requested == [1] }
    try source.answer(
      1,
      with: CanvasPage(
        revision: 1, kind: .html, title: "Loaded",
        html: #"<p id="first">Aster</p><p id="second">Aster</p>"#,
        policy: CanvasPolicy(
          loadSchemes: ["zeno-canvas", "data", "blob", "about"], scriptsEnabled: false,
          externalLinkSchemes: ["http", "https", "mailto"])))
    await until("the canvas page to load") { canvas.title == "Loaded" }
    let webView = try #require(browser.focusTarget as? WKWebView)
    func selectedParagraph() async -> String? {
      try? await webView.callAsyncJavaScript(
        "return getSelection().anchorNode?.parentElement?.id;",
        arguments: [:], in: nil, contentWorld: .defaultClient) as? String
    }

    bar.toggle(over: chrome)
    try #require(bar.isShown)
    bar.typed("aster")
    try await eventually("the first match") { await selectedParagraph() == "first" }
    bar.step(forward: true)
    try await eventually("the next match") { await selectedParagraph() == "second" }
    bar.step(forward: false)
    try await eventually("the previous match") { await selectedParagraph() == "first" }
    bar.typed("orchid")
    await until("the no-match message") { bar.state.counter == "No matches" }
    bar.typed("aster")
    try await eventually("a selected match before closing") { await selectedParagraph() != nil }
    bar.close()
    try await eventually("the find selection to clear") { await selectedParagraph() == nil }
  }

  @Test("canvas find arrows move up to earlier matches and down to later matches")
  func findArrowsMatchPageDirection() async throws {
    _ = NSApplication.shared
    _ = recorder()
    let source = TestCanvasSource()
    let browser = WKCanvasBrowser()
    let canvas = CanvasView(
      pane: canvasPane, revision: 1, title: "Opening", source: source,
      terminalAppearance: Appearance(), browser: browser, openLink: { _ in })
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    window.isReleasedWhenClosed = false
    let chrome = PaneChrome(frame: try #require(window.contentView).bounds, content: canvas)
    window.contentView?.addSubview(chrome)
    let bar = FindBar()
    defer {
      bar.close()
      canvas.tearDown()
      window.close()
    }

    await until("the first canvas page request") { source.requested == [1] }
    try source.answer(
      1,
      with: CanvasPage(
        revision: 1, kind: .html, title: "Long page",
        html: """
          <p id="first">Aster</p>
          <div style="height: 2000px"></div>
          <p id="middle">Aster</p>
          <div style="height: 2000px"></div>
          <p id="last">Aster</p>
          """,
        policy: CanvasPolicy(
          loadSchemes: ["zeno-canvas", "data", "blob", "about"], scriptsEnabled: false,
          externalLinkSchemes: ["http", "https", "mailto"])))
    await until("the canvas page to load") { canvas.title == "Long page" }
    let webView = try #require(browser.focusTarget as? WKWebView)
    func selectedParagraph() async -> String? {
      try? await webView.callAsyncJavaScript(
        "return getSelection().anchorNode?.parentElement?.id;",
        arguments: [:], in: nil, contentWorld: .defaultClient) as? String
    }

    bar.toggle(over: chrome)
    bar.typed("aster")
    try await eventually("the first match") { await selectedParagraph() == "first" }
    // Return / cmd+G stays Next and moves to the middle hit.
    bar.step(forward: true)
    try await eventually("the middle match") { await selectedParagraph() == "middle" }

    // Upper arrow moves earlier on the page; lower arrow moves later.
    bar.stepArrow(up: true)
    try await eventually("the earlier match on up arrow") { await selectedParagraph() == "first" }
    bar.stepArrow(up: false)
    try await eventually("back to middle on down arrow") { await selectedParagraph() == "middle" }
    bar.stepArrow(up: false)
    try await eventually("the later match on down arrow") { await selectedParagraph() == "last" }
    bar.stepArrow(up: true)
    try await eventually("back to middle on up arrow") { await selectedParagraph() == "middle" }

    // Return / cmd+G and Shift+Return / cmd+shift+G still step Next and Previous.
    bar.step(forward: true)
    try await eventually("next match via Return") { await selectedParagraph() == "last" }
    bar.step(forward: false)
    try await eventually("previous match via Shift+Return") {
      await selectedParagraph() == "middle"
    }
  }

  @Test("a hidden canvas keeps its view and loads revisions without starting a terminal")
  func paneLifetime() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    let window = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    let container = try #require(window.contentView)
    let store = PaneSurfaces(
      parkedIn: container, makeContent: { _ in canvas },
      startPane: { _, _, _ in Issue.record("a canvas asked for a terminal") })
    defer { store.releaseAll() }
    let tab = TabView(frame: container.bounds, surfaces: store)
    container.addSubview(tab)
    let contents = WindowContents(
      tab: "t1", tree: .pane(.init(paneID: canvasPane.pane, linkSocketPath: nil)),
      keyboard: canvasPane)
    tab.apply(contents)
    let chrome = try #require(tab.chrome(for: canvasPane))
    #expect(chrome.header.shownIcon == "canvas")
    #expect(chrome.header.shownName == "Opening")
    #expect(window.firstResponder === canvas)

    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the initial title") { chrome.header.shownName == "Page 1" }
    #expect(window.firstResponder === browser.view)

    store.park(everythingBut: [])
    tab.apply(.init(tab: nil, tree: nil, keyboard: nil))
    let hidden = Roster.Tab(
      id: "t1", place: 1, label: "Hidden", onScreen: false,
      panes: [
        .init(
          key: canvasPane, label: "Canvas", onScreen: false,
          canvas: CanvasInfo(revision: 2, kind: .markdown, title: "Page 2"))
      ])
    store.apply(Roster(tabs: [], hidden: [hidden]))
    #expect(store.parked == [canvasPane])
    source.notify(2)
    await until("a page request while parked") { source.requested == [1, 2] }
    try source.answer(
      2, with: CanvasPage(revision: 2, kind: .markdown, title: nil, html: "", policy: canvasPolicy))
    await until("the parked title") { chrome.header.shownName == "Page 2" }

    tab.apply(contents)
    #expect(tab.chrome(for: canvasPane) === chrome)
    #expect(window.firstResponder === browser.view)
    #expect(browser.loads.map(\.revision) == [1, 2])

    store.park(everythingBut: [])
    tab.apply(.init(tab: nil, tree: nil, keyboard: nil))
    store.apply(Roster(tabs: []))
    #expect(store.chrome(for: canvasPane) == nil)
    #expect(browser.teardowns == 1)
    #expect(browser.view.window == nil)
  }

  @Test("only the latest revision reaches the browser while a page fetch is in flight")
  func coalescesPageFetches() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await until("the initial page request") { source.requested == [1] }
    canvas.request(2)
    canvas.request(3)
    #expect(source.requested == [1])

    try source.answer(1, with: page(1))
    await until("the latest page request") { source.requested == [1, 3] }
    #expect(browser.loads.isEmpty)
    try source.answer(3, with: page(3))
    await until("the latest title") { canvas.title == "Page 3" }
    #expect(browser.loads.map(\.revision) == [3])
  }

  @Test("an attachment reset discards the old reply and keeps one fetch in flight")
  func restoresOlderRevision() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await until("the initial page request") { source.requested == [1] }
    canvas.apply(canvas: CanvasInfo(revision: 1, kind: .markdown, title: "Page 1"))
    try source.answer(1, with: page(1))
    await until("the initial page") { canvas.title == "Page 1" }

    source.notify(4)
    await until("the request on the old attachment") { source.requested == [1, 4] }
    canvas.apply(canvas: CanvasInfo(revision: 4, kind: .markdown, title: "Old attachment"))
    source.notify(2, reset: true)
    #expect(browser.view.isHidden)
    #expect(source.requested == [1, 4])
    try source.answer(4, with: page(4))
    await until("the reset request") { source.requested == [1, 4, 2] }
    #expect(browser.loads.map(\.revision) == [1])
    try source.answer(
      2, with: CanvasPage(revision: 2, kind: .markdown, title: nil, html: "", policy: canvasPolicy))
    await until("the restored page") { !browser.view.isHidden }
    #expect(canvas.title == "Page 1")
    #expect(browser.loads.map(\.revision) == [1, 2])

    var restored = Zeno_RosterPane()
    restored.canvas.revision = 2
    restored.canvas.kind = .markdown
    restored.canvas.title = "Restored"
    let info = try #require(Roster.Pane(restored, homes: [:]).canvas)
    canvas.apply(canvas: info)
    #expect(canvas.title == "Restored")
  }

  @Test("a reset stops the page at once, and a replacement that cannot be read starts none")
  func resetStopsThePage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1, kind: .html))
    await until("the initial page") { !browser.view.isHidden }
    #expect(browser.installed == canvasPolicy)

    // What a saved change of `canvas_policy` sends an open HTML canvas.
    source.notify(1, reset: true)
    #expect(browser.view.isHidden)
    #expect(browser.installed == nil)
    #expect(browser.discards == 1)
    await until("the reset request") { source.requested == [1, 1] }
    try source.fail(1)
    await until("the failed read") { browser.discards == 2 }
    #expect(browser.installed == nil)
    #expect(browser.loads.map(\.revision) == [1])
  }

  @Test("a leaf keeps canvas metadata even when its kind is newer than this shell")
  func recognizesCanvasLeaves() throws {
    var pane = Zeno_ViewPane()
    pane.paneID = canvasPane.pane
    var info = Zeno_CanvasInfo()
    info.revision = 12
    info.kind = .UNRECOGNIZED(42)
    info.title = "Canvas title"
    pane.canvas = info
    var branch = Zeno_ViewTreePane()
    branch.daemonID = "remote"
    branch.pane = pane
    var tree = Zeno_ViewTree()
    tree.pane = branch
    let leaf = try #require(PaneTree(tree).leaves.first)
    #expect(leaf.key == PaneKey(daemon: "remote", pane: canvasPane.pane))
    #expect(leaf.canvas == CanvasInfo(revision: 12, kind: nil, title: "Canvas title"))
  }

  @Test("the live page source addresses the pane and uses the returned policy and revision")
  func decodesARealSeamRequest() async throws {
    let dispatcher = RecordingDispatcher { request in
      guard case .canvasPage = request.payload else { return nil }
      #expect(!Thread.isMainThread)
      var reply = Zeno_CanvasRendered()
      reply.revision = 5
      reply.kind = .image
      reply.html = "<p>From the canvas renderer</p>"
      reply.loadSchemes = ["data", "about"]
      reply.externalLinkSchemes = ["https"]
      // Alternating, so that two fields read from each other's place would show.
      reply.allowNetwork = true
      reply.bridgeEnabled = true
      reply.persistentStore = true
      return .canvasRendered(reply)
    }
    let source = CoreCanvasPageSource(window: "window-2", dispatcher: dispatcher)
    let browser = TestCanvasBrowser()
    let remote = PaneKey(daemon: "remote", pane: "canvas")
    let canvas = CanvasView(
      pane: remote, revision: 3, title: "Opening", source: source,
      terminalAppearance: Appearance(), browser: browser, openLink: { _ in })
    defer { canvas.tearDown() }
    await until("the core's page") { browser.loads.count == 1 }
    let request = try #require(dispatcher.requests.first)
    #expect(request.window == "window-2")
    #expect(request.canvasPage.daemonID == remote.daemon)
    #expect(request.canvasPage.paneID == remote.pane)
    let rendered = try #require(browser.loads.first)
    #expect(browser.panes == [remote])
    #expect(rendered.revision == 5)
    #expect(rendered.kind == .image)
    #expect(rendered.html == "<p>From the canvas renderer</p>")
    #expect(
      rendered.policy
        == CanvasPolicy(
          loadSchemes: ["data", "about"], scriptsEnabled: false, externalLinkSchemes: ["https"],
          allowNetwork: true, lockdownMode: false, bridgeEnabled: true, allowNavigation: false,
          persistentStore: true))
  }

  @Test("a call from the page is carried out for the canvas's pane, and refused once it closes")
  func forwardsBridgeCalls() throws {
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(TestCanvasSource(), browser)
    let heard = Heard<CanvasBridgeAnswer>()
    let carried = Heard<PaneKey>()
    let call = CanvasBridgeCall.action(id: "fixture.greet", argsJSON: "", pane: nil)
    let fromPage = try #require(browser.onBridgeCall)

    // Nothing carries a call out until the window says how.
    fromPage(call) { heard.all.append($0) }
    canvas.onBridgeCall = { pane, asked, reply in
      #expect(asked == call)
      carried.all.append(pane)
      reply(.ran(text: "hello", json: nil))
    }
    fromPage(call) { heard.all.append($0) }
    canvas.tearDown()
    fromPage(call) { heard.all.append($0) }

    #expect(carried.all == [canvasPane])
    let closed = CanvasBridgeAnswer.refused("this canvas has closed")
    #expect(heard.all == [closed, .ran(text: "hello", json: nil), closed])
  }

  @Test("a page's script errors are reported once it has loaded, and again as they happen")
  func reportsScriptErrors() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    let reports = Heard<ScriptErrorReport>()
    canvas.reportScriptErrors = { pane, revision, errors in
      #expect(pane == canvasPane)
      reports.all.append(
        .init(revision: revision, errors: errors?.errors, more: errors?.truncated ?? false))
    }
    let failed = try #require(browser.onScriptError)
    let parse = CanvasScriptError(kind: .parse, message: "SyntaxError: Unexpected token '='")
    let thrown = CanvasScriptError(kind: .exception, message: "TypeError: thrown", line: 7)

    // A script that does not parse fails while the page is still loading. Nothing is said of
    // a page until it has loaded, and then all of it at once.
    browser.holdNavigation = true
    await until("the first page request") { source.requested == [1] }
    try source.answer(1, with: scriptedPage(1))
    await until("the page to be loading") { browser.isLoading }
    failed(parse, 1)
    #expect(reports.all.isEmpty)
    try browser.finishNavigation()
    await until("the loaded page's report") { !reports.all.isEmpty }
    #expect(reports.all == [.init(revision: 1, errors: [parse])])

    // A burst is one report, a repeat is not another error, and neither is one from a page
    // that is no longer the one shown.
    failed(thrown, 1)
    failed(thrown, 1)
    failed(parse, 1)
    failed(CanvasScriptError(kind: .exception, message: "from the page before"), 0)
    await until("the burst's report") { reports.all.count == 2 }
    await settle()
    #expect(reports.all.last == .init(revision: 1, errors: [parse, thrown]))
    #expect(reports.all.count == 2)

    // A page that loads clean says so, which is how a reader tells it from one not yet drawn.
    source.notify(2)
    await until("the second page request") { source.requested == [1, 2] }
    try source.answer(2, with: scriptedPage(2))
    await until("the clean page's report") { reports.all.count == 3 }
    #expect(reports.all.last == .init(revision: 2, errors: []))

    // Twenty are kept, and one more report says there were more.
    for line in 1...25 {
      failed(CanvasScriptError(kind: .exception, message: "one of many", line: UInt32(line)), 2)
    }
    await until("the report of many") { reports.all.count == 4 }
    await settle()
    #expect(reports.all.count == 4)
    #expect(reports.all.last?.errors?.count == 20)
    #expect(reports.all.last?.more == true)

    // A Markdown page is Zeno's own, and nothing is collected or said of it.
    source.notify(3)
    await until("the third page request") { source.requested == [1, 2, 3] }
    try source.answer(3, with: page(3))
    await until("the Markdown page") { browser.loads.count == 3 }
    failed(thrown, 3)
    await settle()
    #expect(reports.all.count == 4)
    #expect(canvas.errorBanner.isHidden)

    // An HTML page drawn with its scripts off says so: the daemon may hold a report from when
    // the same revision's scripts ran, as after a change of policy.
    source.notify(4)
    await until("the fourth page request") { source.requested == [1, 2, 3, 4] }
    try source.answer(4, with: page(4, kind: .html))
    await until("the report of scripts off") { reports.all.count == 5 }
    #expect(reports.all.last == .init(revision: 4, errors: nil))
    failed(thrown, 4)
    await settle()
    #expect(reports.all.count == 5)
    #expect(canvas.errorBanner.isHidden)
  }

  @Test("a page's script errors are reported again when its daemon returns")
  func reportsScriptErrorsAgainWhenTheDaemonReturns() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    let reports = Heard<ScriptErrorReport>()
    canvas.reportScriptErrors = { _, revision, errors in
      reports.all.append(
        .init(revision: revision, errors: errors?.errors, more: errors?.truncated ?? false))
    }
    let failed = try #require(browser.onScriptError)
    let thrown = CanvasScriptError(kind: .exception, message: "TypeError: thrown", line: 7)

    // Nothing is said of a page that has not loaded, whatever its daemon does.
    browser.holdNavigation = true
    await until("the first page request") { source.requested == [1] }
    try source.answer(1, with: scriptedPage(1))
    await until("the page to be loading") { browser.isLoading }
    canvas.daemonReturned()
    await settle()
    #expect(reports.all.isEmpty)

    try browser.finishNavigation()
    await until("the loaded page's report") { reports.all.count == 1 }
    failed(thrown, 1)
    await until("the error's report") { reports.all.count == 2 }

    // The report that went out while the daemon was away reached nobody.
    canvas.daemonReturned()
    #expect(reports.all.count == 3)
    #expect(reports.all.last == .init(revision: 1, errors: [thrown]))
  }

  @Test("a banner over the page counts its script errors until dismissed or the page changes")
  func showsScriptErrorsInABanner() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    canvas.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    let failed = try #require(browser.onScriptError)
    let banner = canvas.errorBanner
    await until("the first page request") { source.requested == [1] }
    try source.answer(1, with: scriptedPage(1))
    await until("the page to load") { !browser.view.isHidden }
    canvas.layoutSubtreeIfNeeded()
    #expect(banner.isHidden)
    #expect(browser.view.frame.height == 300)

    // What a page says is its own words: a line break in them does not make a second line.
    failed(
      CanvasScriptError(
        kind: .parse, message: "SyntaxError: Unexpected\n token '='\u{202E}", line: 12), 1)
    #expect(!banner.isHidden)
    #expect(
      banner.label.stringValue == "1 script error: SyntaxError: Unexpected token '=' (line 12)")
    canvas.layoutSubtreeIfNeeded()
    #expect(banner.frame == NSRect(x: 0, y: 300 - CanvasErrorBanner.height, width: 400, height: 24))
    #expect(
      browser.view.frame.height == 300 - CanvasErrorBanner.height, "beside the page, not over it")
    failed(CanvasScriptError(kind: .exception, message: "TypeError: thrown"), 1)
    #expect(banner.label.stringValue.hasPrefix("2 script errors: SyntaxError: Unexpected"))
    // Drawn by AppKit rather than by calling `updateLayer`, which is what a person sees.
    banner.display()
    #expect(banner.layer?.backgroundColor?.alpha ?? 0 > 0, "the banner is tinted")

    // Dismissed is for this page: its later errors do not bring the banner back.
    banner.dismiss.performClick(nil)
    #expect(banner.isHidden)
    failed(CanvasScriptError(kind: .exception, message: "another"), 1)
    #expect(banner.isHidden)
    canvas.layoutSubtreeIfNeeded()
    #expect(browser.view.frame.height == 300)

    // The next page starts with none, and its own errors are shown.
    source.notify(2)
    await until("the second page request") { source.requested == [1, 2] }
    try source.answer(2, with: scriptedPage(2))
    await until("the second page") { browser.loads.count == 2 && !browser.view.isHidden }
    #expect(banner.isHidden)
    let elsewhere = CanvasScriptError(
      kind: .rejection, message: "Error: no data", line: 3, source: "https://example.com/js/app.js")
    failed(elsewhere, 2)
    #expect(banner.label.stringValue == "1 script error: Error: no data (app.js line 3)")
    for line in 1...25 {
      failed(CanvasScriptError(kind: .exception, message: "many", line: UInt32(line)), 2)
    }
    #expect(banner.label.stringValue.hasPrefix("20+ script errors: Error: no data"))

    // A page that is replaced takes its banner with it while the next one is fetched.
    source.notify(3, reset: true)
    #expect(banner.isHidden)
  }

  @Test("the page a browser loads carries the canvas's title, for window.zeno.info")
  func loadsThePageWithItsTitle() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    await until("the initial page request") { source.requested == [1] }
    // The page the core renders carries no title: the view knows it from the pane's metadata.
    try source.answer(
      1, with: CanvasPage(revision: 1, kind: .html, title: nil, html: "", policy: canvasPolicy))
    await until("the page to load") { browser.loads.count == 1 }
    #expect(browser.loads.first?.title == "Opening")
  }

  @Test("a page's call is sent for its pane and window, off the main thread")
  func sendsBridgeCalls() async throws {
    let dispatcher = seam(
      RecordingDispatcher { request in
        guard case .canvasBridgeCall(let asked) = request.payload else { return nil }
        #expect(!Thread.isMainThread)
        guard case .post = asked.call else { return nil }
        var posted = Zeno_CanvasBridgePosted()
        posted.group = "sage+otter"
        posted.seq = 4
        return .canvasBridgePosted(posted)
      })
    let remote = PaneKey(daemon: "remote", pane: "canvas")
    let heard = Heard<Zeno_Response.OneOf_Payload?>()
    Core.canvasBridge(
      .post(body: "Tests pass.", group: "team", delivery: "when_idle"), from: remote,
      window: "window-2"
    ) { heard.all.append($0) }
    Core.canvasBridge(
      .action(id: "fixture.greet", argsJSON: #"{"word":"hi"}"#, pane: "otter"), from: remote,
      window: "window-2"
    ) { heard.all.append($0) }
    Core.canvasBridge(
      .action(id: "fixture.greet", argsJSON: "", pane: nil), from: canvasPane, window: "window-2"
    ) { heard.all.append($0) }
    await until("every answer") { heard.all.count == 3 }

    // The three leave on a concurrent queue, so they are told apart by what they hold.
    let sent = dispatcher.requests.filter { $0.window == "window-2" }.map(\.canvasBridgeCall)
    #expect(sent.count == 3)
    let post = try #require(sent.first { !$0.post.body.isEmpty })
    #expect(post.daemonID == "remote")
    #expect(post.paneID == "canvas")
    #expect(post.post.body == "Tests pass.")
    #expect(post.post.group == "team")
    #expect(post.post.delivery == "when_idle")
    let named = try #require(sent.first { $0.action.hasPane })
    #expect(named.daemonID == "remote")
    #expect(named.action.action == "fixture.greet")
    #expect(named.action.argsJson == #"{"word":"hi"}"#)
    #expect(named.action.pane == "otter")
    let plain = try #require(sent.first { $0.daemonID == "local" })
    #expect(plain.action.argsJson.isEmpty)
    #expect(!plain.action.hasPane)
    #expect(
      heard.all.contains { answer in
        guard case .canvasBridgePosted(let posted) = answer else { return false }
        return posted.group == "sage+otter" && posted.seq == 4
      })
  }

  @Test("only a view inside a canvas counts as its page holding the keyboard")
  func findsThePageView() {
    let canvas = makeCanvas(TestCanvasSource(), TestCanvasBrowser())
    defer { canvas.tearDown() }
    let inner = NSView()
    canvas.subviews.first?.addSubview(inner)
    #expect(CanvasView.pageView(holding: inner) === inner)
    #expect(CanvasView.pageView(holding: canvas) == nil)
    #expect(CanvasView.pageView(holding: NSView()) == nil)
    #expect(CanvasView.pageView(holding: nil) == nil)
  }

  @Test("a canvas key carries its pane across both press and release")
  func addressesCanvasKeys() throws {
    let dispatcher = seam(
      RecordingDispatcher { request in
        var handled = Zeno_CanvasKeyHandled()
        if case .keyUp = request.payload { handled.toView = true }
        return .canvasKeyHandled(handled)
      })
    let down = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, characters: " ", charactersIgnoringModifiers: " ", isARepeat: false,
        keyCode: 49))
    let up = try #require(
      NSEvent.keyEvent(
        with: .keyUp, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
        context: nil, characters: " ", charactersIgnoringModifiers: " ", isARepeat: false,
        keyCode: 49))
    Core.speaking(for: "window-2") {
      #expect(!Core.sendCanvasKey(down, to: canvasPane))
      #expect(Core.sendCanvasKey(up, to: canvasPane))
      #expect(!Core.sendCanvasKey(down, to: canvasPane, inAddressField: true))
    }

    let requests = dispatcher.requests
    #expect(requests.map(\.window) == ["window-2", "window-2", "window-2"])
    let pressed = try #require(requests.first?.keyDown)
    let released = try #require(requests.dropFirst().first?.keyUp)
    #expect(!pressed.canvasTarget.inAddressField)
    #expect(requests.last?.keyDown.canvasTarget.inAddressField == true)
    #expect(pressed.canvasTarget.daemonID == canvasPane.daemon)
    #expect(pressed.canvasTarget.paneID == canvasPane.pane)
    #expect(released.canvasTarget == pressed.canvasTarget)
    #expect(pressed.key.action == "press")
    #expect(released.key.action == "release")
  }

  @Test("canvas events wait for their revision and disappear when it is replaced or disabled")
  func eventsFollowTheDocument() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    let policy = CanvasPolicy(
      loadSchemes: ["zeno-canvas"], scriptsEnabled: true, externalLinkSchemes: [],
      allowNetwork: true, bridgeEnabled: true)
    func html(_ revision: UInt64) -> CanvasPage {
      CanvasPage(
        revision: revision, kind: .html, title: "Page \(revision)", html: "", policy: policy)
    }
    let beforeWrite = CanvasPageEvent(revision: 1, name: "old", dataJSON: "null")
    let whileLoading = CanvasPageEvent(revision: 2, name: "queued", dataJSON: "1")
    let afterLoad = CanvasPageEvent(revision: 2, name: "live", dataJSON: "2")
    canvas.receive(beforeWrite)
    canvas.request(2)
    canvas.receive(whileLoading)
    await until("the fetch to advance to revision 2") { source.requested.contains(1) }
    try source.answer(1, with: html(1))
    await until("the new fetch") { source.requested.contains(2) }
    browser.holdNavigation = true
    try source.answer(2, with: html(2))
    await until("the new page to load") { browser.isLoading }
    #expect(browser.delivered.isEmpty)
    canvas.receive(beforeWrite)
    try browser.finishNavigation()
    await until("the queued event to arrive") { browser.delivered == [whileLoading] }
    canvas.receive(afterLoad)
    #expect(browser.delivered == [whileLoading, afterLoad])

    canvas.request(3)
    let disabled = CanvasPageEvent(revision: 3, name: "disabled", dataJSON: "true")
    canvas.receive(disabled)
    await until("the scripts-disabled revision request") { source.requested.contains(3) }
    try source.answer(3, with: page(3, kind: .html))
    await until("the scripts-disabled revision to load") { canvas.title == "Page 3" }
    canvas.receive(disabled)
    #expect(browser.delivered == [whileLoading, afterLoad])
  }

  @Test("a screenshot is refused until the page shows, then is the browser's picture")
  func screenshotWaitsForThePage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await #expect(throws: CanvasRefusal.self) { try await canvas.screenshot(fullPage: false) }
    canvas.request(1)
    await until("the fetch") { source.requested.contains(1) }
    browser.holdNavigation = true
    try source.answer(1, with: page(1, kind: .html))
    await until("the page to load") { browser.isLoading }
    await #expect(throws: CanvasRefusal.self) { try await canvas.screenshot(fullPage: false) }
    #expect(browser.screenshots == 0)

    try browser.finishNavigation()
    await until("the page to show") { canvas.title == "Page 1" }
    #expect(try await canvas.screenshot(fullPage: false) == browser.shot)
    #expect(browser.screenshots == 1)
    #expect(try await canvas.screenshot(fullPage: true) == browser.fullShot)
    #expect(browser.screenshots == 2)

    // A canvas closed while its picture is being taken does not hand that picture out.
    browser.holdScreenshot = true
    let taking = Task { try await canvas.screenshot(fullPage: false) }
    await until("the picture to start") { browser.screenshots == 3 }
    canvas.tearDown()
    browser.finishScreenshot()
    await #expect(throws: CanvasRefusal.self) { try await taking.value }

    await #expect(throws: CanvasRefusal.self) { try await canvas.screenshot(fullPage: false) }
    #expect(browser.screenshots == 3)
  }

  @Test("a canvas with nothing written asks for no page until the first write")
  func anEmptyCanvasAsksForNothing() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser, revision: 0)
    defer { canvas.tearDown() }
    source.notify(0, reset: true)
    canvas.daemonReturned()
    await #expect(throws: CanvasRefusal(reason: "nothing is written to the canvas yet")) {
      try await canvas.screenshot(fullPage: false)
    }

    source.notify(1)
    await until("the fetch") { !source.requested.isEmpty }
    #expect(source.requested == [1])
    try source.answer(1, with: page(1, kind: .html))
    await until("the page to show") { canvas.title == "Page 1" }
  }

  @Test("files dropped on a canvas go to its type, when that takes files")
  func aTypeTakesFilesDroppedOnItsCanvas() {
    let canvas = makeCanvas(TestCanvasSource(), TestCanvasBrowser(), revision: 0)
    defer { canvas.tearDown() }
    var paths: [[String]] = []
    var files: [[PaneFile]] = []
    canvas.onFilesDropped = { paths.append($0) }
    canvas.onPaneFilesDropped = { files.append($0) }
    let fromFinder = FakeDrop(pasteboard: board([NSURL(fileURLWithPath: "/tmp/a b.txt")]))
    let file = PaneFile(machine: "devenv", path: "/srv/log", isFolder: false, link: "")
    let carried = board([FileDrag.writer(for: file)])
    let fromAPane = FakeDrop(pasteboard: carried, from: NSView())
    #expect(canvas.draggingEntered(fromFinder) == [])
    #expect(!canvas.performDragOperation(fromFinder))

    canvas.takesDrops = true
    #expect(canvas.draggingEntered(fromFinder) == .copy)
    #expect(canvas.performDragOperation(fromFinder))
    #expect(canvas.performDragOperation(fromAPane))
    #expect(!canvas.performDragOperation(FakeDrop(pasteboard: carried)), "another app's")
    #expect(!canvas.performDragOperation(FakeDrop(pasteboard: board(["text" as NSString]))))
    #expect(paths == [["/tmp/a b.txt"]])
    #expect(files == [[file]])
  }

  @Test("a type's notice stands in its canvas until the first page shows")
  func anEmptyCanvasSaysWhatItsTypeSays() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser, revision: 0)
    defer { canvas.tearDown() }
    #expect(canvas.errorLabel.isHidden)

    canvas.typeNotice = TypeNotice(text: "preview.lua:3: no such command", isFault: true)
    #expect(!canvas.errorLabel.isHidden)
    #expect(canvas.errorLabel.stringValue == "preview.lua:3: no such command")
    canvas.typeNotice = nil
    #expect(canvas.errorLabel.isHidden)

    canvas.typeNotice = TypeNotice(text: "preview.lua:3: no such command", isFault: true)
    source.notify(1)
    await until("the fetch") { !source.requested.isEmpty }
    try source.answer(1, with: page(1, kind: .html))
    await until("the page to show") { canvas.title == "Page 1" }
    #expect(canvas.errorLabel.isHidden)
    canvas.typeNotice = TypeNotice(text: "preview.lua:9: it failed again", isFault: true)
    #expect(canvas.errorLabel.isHidden, "a page stays up under its type's fault")
  }

  @Test("a scroll is refused until the page shows, then says where the browser's page is")
  func scrollWaitsForThePage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await #expect(throws: CanvasRefusal.self) { try await canvas.scroll(to: .pages(1)) }
    canvas.request(1)
    await until("the fetch") { source.requested.contains(1) }
    try source.answer(1, with: page(1, kind: .html))
    await until("the page to show") { canvas.title == "Page 1" }
    let at = try await canvas.scroll(to: .selector("#a"))
    #expect(at == CanvasScrolled(yCssPx: 5, heightCssPx: 900, visibleCssPx: 300))
    #expect(browser.scrolls == [.selector("#a")])
  }

  @Test("the browser sees only the latest HTML when a revision arrives during rule installation")
  func supersedesPendingRuleInstall() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    browser.holdRules = true
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the rule compilation") { browser.isInstallingRules }
    #expect(browser.loads.isEmpty)
    canvas.request(2)

    try browser.finishRules()
    await until("the latest page request") { source.requested == [1, 2] }
    #expect(browser.loads.isEmpty)
    #expect(browser.installed == nil)
    try source.answer(2, with: page(2))
    await until("the latest title") { canvas.title == "Page 2" }
    #expect(browser.loads.map(\.revision) == [2])
  }

  @Test("a content rule failure shows an error before WebKit sees any HTML")
  func ruleFailureDoesNotLoadPage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    browser.holdRules = true
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the rule compilation") { browser.isInstallingRules }
    try browser.finishRules(error: TestCanvasError.failed)
    let message = canvas.subviews.compactMap { $0 as? NSTextField }.first
    await until("an error in place of the browser") { message?.isHidden == false }

    #expect(browser.view.isHidden)
    #expect(browser.loads.isEmpty)
    #expect(canvas.title == "Opening")
    #expect(message?.stringValue == "Could not install the canvas content rules.")
  }

  @Test("the title follows the actual page and focus survives an error and recovery")
  func showsCompletedNavigationAndRecovers() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    let bounds = NSRect(x: 0, y: 0, width: 400, height: 300)
    let window = NSWindow(
      contentRect: bounds, styleMask: [.titled], backing: .buffered, defer: true)
    window.contentView?.addSubview(canvas)
    canvas.focus(in: window)

    browser.holdNavigation = true
    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("a pending navigation") { browser.isLoading }
    try browser.finishNavigation()
    await until("the title of the actual page") { canvas.title == "Page 1" }
    #expect(window.firstResponder === browser.view)

    browser.holdRules = true
    canvas.request(3)
    await until("the newest page request") { source.requested == [1, 3] }
    try source.answer(3, with: page(3))
    await until("the rule compilation") { browser.isInstallingRules }
    try browser.finishRules(error: TestCanvasError.failed)
    await until("an error in place of the browser") { browser.view.isHidden }
    #expect(window.firstResponder === canvas)

    canvas.request(4)
    await until("the recovery request") { source.requested == [1, 3, 4] }
    try source.answer(4, with: page(4))
    await until("the recovered page") { canvas.title == "Page 4" }
    #expect(!browser.view.isHidden)
    #expect(window.firstResponder === browser.view)
  }

  @Test("a newer revision cancels an in-flight navigation instead of waiting for it")
  func cancelsInFlightNavigationOnNewerRevision() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    browser.holdNavigation = true
    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("a pending navigation") { browser.isLoading }

    canvas.request(2)
    canvas.request(3)
    await until("the newest page request after cancelling the hung load") {
      source.requested == [1, 3]
    }
    try source.answer(3, with: page(3))
    await until("the newest page shown") { canvas.title == "Page 3" }
    #expect(!browser.view.isHidden)
    #expect(browser.loads.map(\.revision) == [1, 3])
  }

  @Test("a page that could not be read is read again when its daemon returns, and no other is")
  func readsAgainWhenTheDaemonReturns() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    let message = canvas.subviews.compactMap { $0 as? NSTextField }.first

    await until("the first page request") { source.requested == [1] }
    try source.fail(1)
    await until("an error in place of the page") { message?.isHidden == false }
    #expect(message?.stringValue == "Could not read the canvas page.")

    // The daemon comes back holding the same revision, so it announces nothing.
    canvas.daemonReturned()
    await until("the page asked for again") { source.requested == [1, 1] }
    try source.answer(1, with: page(1))
    await until("the page in place of the error") { !browser.view.isHidden }
    #expect(message?.isHidden == true)
    #expect(canvas.title == "Page 1")

    // A page on screen stays as it is: reading it again would cost it its scroll and state.
    canvas.daemonReturned()
    await settle()
    #expect(source.requested == [1, 1])
    #expect(browser.loads.count == 1)
  }

  @Test("external opening follows the displayed page's revision and link policy")
  func approvedLinksOpenOutside() async throws {
    let recorder = recorder()
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    var opened: [URL] = []
    let canvas = makeCanvas(source, browser, open: { opened.append($0) })
    defer { canvas.tearDown() }
    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the displayed page") { canvas.title == "Page 1" }

    let allowed = try #require(URL(string: "https://example.com/allowed"))
    let other = try #require(URL(string: "other://example.com/private?token=redact"))
    browser.onLink?(0, allowed)
    browser.onLink?(1, other)
    browser.onLink?(1, allowed)
    #expect(opened == [allowed])

    let blocked = recorder.requests.map(\.logRecord).filter { $0.event == "canvas.blocked" }
    #expect(
      blocked.last?.fields == [
        "pane": canvasPane.pane, "scheme": "other", "host": "example.com",
      ])
  }

  @Test("same-kind writes keep scroll, and appearance changes update the displayed page")
  func keepsScrollAndAppliesStyle() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the displayed page") { canvas.title == "Page 1" }

    browser.scroll = NSPoint(x: 3, y: 100)
    canvas.request(2)
    await until("the second page request") { source.requested == [1, 2] }
    try source.answer(2, with: page(2))
    await until("the second title") { canvas.title == "Page 2" }
    #expect(browser.updates.last?.scroll == NSPoint(x: 3, y: 100))

    canvas.request(3)
    await until("the third page request") { source.requested == [1, 2, 3] }
    try source.answer(3, with: page(3, kind: .image))
    await until("the third title") { canvas.title == "Page 3" }
    #expect(browser.updates.last?.scroll == nil)

    canvas.apply(terminalAppearance: Appearance(fontFamily: nil, fontSize: 10))
    #expect(browser.updates.last?.style.css["--zeno-mono"] == "ui-monospace, monospace")

    canvas.apply(terminalAppearance: Appearance(fontFamily: "Menlo", fontSize: 10))
    _ = canvas.setFontSizeOffset(2)
    #expect(
      browser.updates.last?.style.css["--zeno-mono"] == "\"Menlo\", ui-monospace, monospace")
    // Fenced code in a Markdown page is colored with these.
    for name in ChromePalette.personalHueNames {
      #expect(
        browser.updates.last?.style.css["--zeno-\(name)"]?.hasPrefix("#") == true, "\(name)")
    }
    #expect(browser.zoom == 1.2)
    #expect(browser.loads.map(\.revision) == [1, 2, 3])
  }

  @Test("a right-click is Zeno's pane menu unless the page shown is allowed the network")
  func rightClickFollowsThePolicy() async throws {
    var unrestricted = canvasPolicy
    unrestricted.allowNetwork = true
    for (policy, asksZeno) in [(canvasPolicy, 1), (unrestricted, 0)] {
      let source = TestCanvasSource()
      let browser = TestCanvasBrowser()
      let canvas = makeCanvas(source, browser)
      defer { canvas.tearDown() }
      let bounds = NSRect(x: 0, y: 0, width: 400, height: 300)
      let window = KeyboardWindow(
        contentRect: bounds, styleMask: [.titled], backing: .buffered, defer: true)
      canvas.frame = bounds
      try #require(window.contentView).addSubview(canvas)
      var clicks = 0
      var menus = 0
      canvas.onClick = { clicks += 1 }
      // No menu to show, so nothing pops up: being asked for one is what is counted.
      canvas.onMenu = {
        menus += 1
        return nil
      }
      let rightClick = try #require(
        NSEvent.mouseEvent(
          with: .rightMouseDown, location: NSPoint(x: 200, y: 150), modifierFlags: [],
          timestamp: 0, windowNumber: window.windowNumber, context: nil, eventNumber: 0,
          clickCount: 1, pressure: 1))

      // Before any page is shown there is no page to take the click.
      #expect(!canvas.pageTakesContextMenu)
      await until("the initial page request") { source.requested == [1] }
      try source.answer(
        1,
        with: CanvasPage(revision: 1, kind: .html, title: nil, html: "", policy: policy))
      await until("the displayed page") { !browser.view.isHidden }
      window.sendEvent(rightClick)
      #expect(clicks == 1, "the click focuses the pane either way")
      #expect(menus == asksZeno)
      #expect(canvas.pageTakesContextMenu == (asksZeno == 0))
    }
  }

  @Test("a page may take the keyboard for a click on it, and not for one beside it")
  func onlyAClickOnThePageGivesItTheKeyboard() throws {
    let canvas = makeCanvas(TestCanvasSource(), TestCanvasBrowser())
    defer { canvas.tearDown() }
    let window = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    canvas.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    try #require(window.contentView).addSubview(canvas)
    let page = WKWebView(frame: NSRect(x: 200, y: 0, width: 200, height: 300))
    canvas.addSubview(page)
    var granted: [Bool] = []
    canvas.onClick = { granted.append(window.makeFirstResponder(page)) }
    for x in [100, 300] {
      let click = try #require(
        NSEvent.mouseEvent(
          with: .leftMouseDown, location: NSPoint(x: x, y: 150), modifierFlags: [], timestamp: 0,
          windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1,
          pressure: 1))
      window.sendEvent(click)
    }
    #expect(granted == [false, true])
  }

  @Test("window key routing follows the canvas's actual first responder")
  func keysFollowAppKitFocus() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    let bounds = NSRect(x: 0, y: 0, width: 400, height: 300)
    let window = KeyboardWindow(
      contentRect: bounds, styleMask: [.titled], backing: .buffered, defer: true)
    let container = try #require(window.contentView)
    canvas.frame = bounds
    container.addSubview(canvas)
    canvas.focus(in: window)
    #expect(window.firstResponder === canvas)

    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the displayed page") { canvas.title == "Page 1" }
    #expect(window.firstResponder === browser.view)

    let event = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
        windowNumber: window.windowNumber, context: nil, characters: " ",
        charactersIgnoringModifiers: " ",
        isARepeat: false, keyCode: 49))
    var offered = 0
    canvas.sendKey = { _ in
      offered += 1
      return false
    }
    window.sendEvent(event)
    #expect(offered == 1)
    #expect(browser.keys == 0)

    canvas.sendKey = { _ in
      offered += 1
      return true
    }
    window.sendEvent(event)
    #expect(offered == 2)
    #expect(browser.keys == 1)

    let other = CanvasTestResponder(frame: .zero)
    container.addSubview(other)
    window.makeFirstResponder(other)
    window.sendEvent(event)
    #expect(offered == 2)

    var clicks = 0
    canvas.onClick = { clicks += 1 }
    let click = try #require(
      NSEvent.mouseEvent(
        with: .leftMouseDown, location: NSPoint(x: 100, y: 100), modifierFlags: [],
        timestamp: 0, windowNumber: window.windowNumber, context: nil, eventNumber: 1,
        clickCount: 1, pressure: 1))
    window.sendEvent(click)
    #expect(clicks == 1)

    canvas.perform(.selectAll)
    canvas.perform(.scrollPageDown)
    canvas.perform(.jumpToNextPrompt)
    #expect(browser.selections == 1)
    #expect(browser.movements == [.pageDown])
  }

  @Test("the scheme rules block by default and encode only exact exceptions")
  func ruleTranslation() throws {
    let text = try WKCanvasBrowser.ruleJSON(allowing: ["data", "BLOB", "about", "data"])
    let json = try JSONSerialization.jsonObject(with: Data(text.utf8))
    let rules = try #require(json as? [[String: [String: String]]])
    #expect(rules.first?["action"]?["type"] == "block")
    #expect(
      rules.dropFirst().map { $0["trigger"]?["url-filter"] } == ["^about:", "^blob:", "^data:"])
    #expect(throws: (any Error).self) {
      try WKCanvasBrowser.ruleJSON(allowing: ["*"])
    }
  }

  @Test("WebKit compiles the generated load rules without opening a window")
  func compilesRealContentRules() async throws {
    let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
    defer { try? FileManager.default.removeItem(at: folder) }
    let store = try #require(WKContentRuleListStore(url: folder))
    let json = try WKCanvasBrowser.ruleJSON(allowing: canvasPolicy.loadSchemes)
    let rules = try await store.compileContentRuleList(
      forIdentifier: "canvas", encodedContentRuleList: json)
    #expect(rules?.identifier == "canvas")
  }

  @Test("each WebKit process loss gets one reload attempt", arguments: [false, true])
  func reloadsAfterContentLoss(finishBeforeCrash: Bool) async throws {
    let recorder = seam(RecordingDispatcher())
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    var time = ContinuousClock.now
    let canvas = makeCanvas(source, browser, now: { time })
    defer { canvas.tearDown() }

    await until("the first canvas request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the canvas to display the first page") { canvas.title == "Page 1" }

    browser.loseContent()
    #expect(browser.view.isHidden)
    #expect(!recorder.requests.contains { $0.logRecord.event == "canvas.failed" })
    await until("the current page to be requested again") { source.requested == [1, 1] }
    try source.answer(1, with: page(1))
    await until("the recovered page to be shown") { !browser.view.isHidden }
    #expect(browser.loads.map(\.revision) == [1, 1])

    time = time.advanced(by: .seconds(31))
    browser.holdNavigation = !finishBeforeCrash
    browser.loseContent()
    await until("a later crash to get its own recovery") { source.requested == [1, 1, 1] }
    try source.answer(1, with: page(1))
    if finishBeforeCrash {
      await until("the retry to render") { !browser.view.isHidden }
    } else {
      await until("the retry to reach WebKit") { browser.isLoading }
    }
    browser.loseContent()
    if browser.isLoading { try browser.finishNavigation() }
    #expect(browser.view.isHidden)
    #expect(recorder.requests.contains { $0.logRecord.event == "canvas.failed" })
    source.notify(2)
    await until("the next revision to be fetched") { source.requested == [1, 1, 1, 2] }
    try source.answer(2, with: page(2))
    await until("the next revision to replace the error") { canvas.title == "Page 2" }
    #expect(!browser.view.isHidden)
  }

  @Test("a previous page's crash does not spend the next page's retry", arguments: [false, true])
  func preservesRetryAfterEarlierContentLoss(reset: Bool) async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }

    await until("the first canvas request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("the initial page to display") { canvas.title == "Page 1" }

    let next: UInt64 = reset ? 1 : 2
    source.notify(next, reset: reset)
    await until("the next document request") { source.requested == [1, next] }
    browser.loseContent()
    try source.answer(next, with: page(next))
    if !reset {
      await until("the dead browser's pending request to be replaced") {
        source.requested == [1, next, next]
      }
      try source.answer(next, with: page(next))
    }
    await until("the replacement page to display") {
      browser.loads.count == 2 && !browser.view.isHidden
    }

    let requested = source.requested
    browser.loseContent()
    await until("the replacement page to get its own retry") {
      source.requested == requested + [next]
    }
    try source.answer(next, with: page(next))
    await until("the retried page to display") {
      browser.loads.count == 3 && !browser.view.isHidden
    }
  }

  @Test("a new canvas shows its own background, not the browser, until its first page loads")
  func backgroundBeforeTheFirstPage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    let background = CanvasAppearance.resolved(
      canvas.effectiveAppearance, terminal: Appearance()
    ).background.color.cgColor
    #expect(canvas.layer?.backgroundColor == background)
    #expect(browser.view.isHidden)

    browser.holdNavigation = true
    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: page(1))
    await until("a pending navigation") { browser.isLoading }
    #expect(browser.view.isHidden)
    try browser.finishNavigation()
    await until("the loaded page") { !browser.view.isHidden }
    #expect(canvas.layer?.backgroundColor == background)
  }

  @Test("only a URL canvas's page has the strip, and its title is the given one, then its own")
  func stripAndTitle() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser, title: "")
    defer { canvas.tearDown() }
    canvas.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
    var titles: [String] = []
    canvas.onTitleChanged = { titles.append($0) }
    #expect(!canvas.showsWebPage)

    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "https://example.invalid/docs"))
    await until("the page") { browser.loads.count == 1 }
    canvas.layoutSubtreeIfNeeded()
    #expect(canvas.showsWebPage)
    #expect(browser.view.frame.height == 300 - CanvasStrip.rowHeight)
    #expect(browser.opened == [try address("https://example.invalid/docs")])
    #expect(canvas.strip.field.stringValue == "https://example.invalid/docs")
    #expect(canvas.title == "example.invalid")
    #expect(!canvas.titleIsFromPage)
    #expect(!canvas.strip.back.isEnabled)

    browser.onWebState?(
      CanvasWebState(
        url: try address("https://example.invalid/docs/next"), title: "Docs", canGoBack: true))
    #expect(canvas.title == "Docs")
    #expect(canvas.titleIsFromPage)
    #expect(canvas.strip.field.stringValue == "https://example.invalid/docs/next")
    #expect(canvas.strip.back.isEnabled)
    #expect(!canvas.strip.forward.isEnabled)

    canvas.apply(canvas: CanvasInfo(revision: 1, kind: .url, title: "Staging"))
    #expect(canvas.title == "Staging")
    #expect(!canvas.titleIsFromPage)
    #expect(titles == ["example.invalid", "Docs", "Staging"])

    // What the core renders in a URL canvas's place under a policy that refuses it.
    source.notify(2)
    await until("the refusal's request") { source.requested == [1, 2] }
    try source.answer(
      2,
      with: CanvasPage(
        revision: 2, kind: .url, title: nil, html: "<p>refused</p>", policy: canvasPolicy))
    await until("the refusal") { browser.loads.count == 2 }
    canvas.layoutSubtreeIfNeeded()
    #expect(!canvas.showsWebPage)
    #expect(browser.view.frame.height == 300)
    #expect(browser.opened.count == 1)
  }

  @Test("the strip's buttons, a step from the core and a typed address all move the page")
  func stepsAndAddress() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    let window = KeyboardWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: true)
    try #require(window.contentView).addSubview(canvas)
    defer { canvas.tearDown() }

    canvas.perform(step: .reload)
    #expect(browser.steps.isEmpty)
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "https://example.invalid/"))
    await until("the page") { browser.loads.count == 1 }

    canvas.strip.onStep?(.back)
    canvas.perform(step: .forward)
    #expect(browser.steps == [.back, .forward])
    var asked: [CanvasStep] = []
    canvas.requestStep = { asked.append($0) }
    canvas.strip.onStep?(.reload)
    #expect(asked == [.reload])
    #expect(browser.steps == [.back, .forward])

    func isAddressForKeypadEnter(_ responder: NSResponder?) -> Bool? {
      guard case .canvas(let target) = KeypadEnter.place(of: responder) else { return nil }
      return target.inAddressField
    }
    #expect(isAddressForKeypadEnter(browser.view) == false)
    #expect(isAddressForKeypadEnter(canvas) == false, "a canvas whose page did not load")
    let enter = try #require(
      NSEvent.keyEvent(
        with: .keyDown, location: .zero, modifierFlags: [.control, .numericPad], timestamp: 0,
        windowNumber: 0, context: nil, characters: "\u{3}", charactersIgnoringModifiers: "\u{3}",
        isARepeat: false, keyCode: KeypadEnter.keyCode))
    #expect(
      KeypadEnter.read(enter, by: canvas) === enter,
      "the page may have the keyboard by the time the key is up")
    canvas.perform(step: .focusURL)
    #expect(canvas.strip.isEditing)
    canvas.focus(in: window)
    #expect(canvas.strip.isEditing)
    #expect(isAddressForKeypadEnter(window.firstResponder) == true)
    #expect(KeypadEnter.read(enter, by: window.firstResponder).keyCode == 0x24)
    canvas.strip.field.stringValue = "half typed"
    let left = canvas.strip.control(
      canvas.strip.field, textView: NSTextView(),
      doCommandBy: #selector(NSResponder.cancelOperation(_:)))
    #expect(left)
    #expect(canvas.strip.field.stringValue == "https://example.invalid/")
    #expect(window.firstResponder === browser.view)

    canvas.strip.onAddress?("example.invalid/x")
    canvas.strip.onAddress?("localhost:3000/app")
    canvas.strip.onAddress?("not an address")
    #expect(
      browser.opened.map(\.absoluteString) == [
        "https://example.invalid/", "https://example.invalid/x", "http://localhost:3000/app",
      ])
    #expect(CanvasView.address(typed: "ftp://example.invalid/") == nil)
    #expect(CanvasView.address(typed: "zeno-canvas://pane/") == nil)
    #expect(
      CanvasView.address(typed: " HTTPS://Example.invalid/a ")?.absoluteString
        == "HTTPS://Example.invalid/a")
  }

  @Test("a loopback address of a canvas on another machine loads through a forward")
  func forwardsLoopback() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser, title: "")
    defer { canvas.tearDown() }
    var asked: [String] = []
    canvas.forward = { url, _, answered in
      asked.append(url.absoluteString)
      answered(.forwarding)
    }
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "http://localhost:3000/app"))
    await until("the page") { browser.loads.count == 1 }
    #expect(asked == ["http://localhost:3000/app"])
    #expect(browser.opened.isEmpty)
    #expect(canvas.strip.notice.stringValue == "Forwarding localhost:3000…")
    #expect(!canvas.strip.notice.isHidden)

    canvas.forwarded(
      asked: "http://localhost:3000/app", reached: "http://localhost:51234/app", error: "")
    #expect(browser.opened.map(\.absoluteString) == ["http://localhost:51234/app"])
    #expect(canvas.strip.notice.isHidden)
    browser.onWebState?(CanvasWebState(url: try address("http://localhost:51234/app")))
    // The field and the title name the server the page means, not the forward's end.
    #expect(canvas.strip.field.stringValue == "http://localhost:3000/app")
    #expect(canvas.title == "localhost")

    browser.open(try address("http://localhost:3000/other"))
    browser.open(try address("http://localhost:51234/third"))
    #expect(
      browser.opened.map(\.absoluteString).suffix(2) == [
        "http://localhost:51234/other", "http://localhost:51234/third",
      ])
    #expect(asked.count == 1)

    browser.open(try address("http://127.0.0.1:4000/"))
    #expect(asked.count == 2)
    canvas.forwarded(
      asked: "http://127.0.0.1:4000/", reached: "", error: "could not forward port 4000: refused")
    #expect(canvas.strip.notice.stringValue == "could not forward port 4000: refused")
    #expect(browser.opened.count == 3)

    // Reload asks again for a forward that was not made: the web view never went there.
    canvas.perform(step: .reload)
    #expect(asked.count == 3)
    #expect(asked.last == "http://127.0.0.1:4000/")
    #expect(browser.steps.isEmpty)

    // A forward that lands after the page has gone elsewhere takes it nowhere.
    browser.open(try address("https://example.invalid/away"))
    #expect(canvas.strip.notice.isHidden)
    canvas.forwarded(
      asked: "http://127.0.0.1:4000/", reached: "http://127.0.0.1:52000/", error: "")
    #expect(browser.opened.last?.absoluteString == "https://example.invalid/away")
    canvas.perform(step: .reload)
    #expect(browser.steps == [.reload])

    // A document somewhere else gives the forwards back, by asking about an address that
    // needs none.
    source.notify(2)
    await until("the next request") { source.requested == [1, 2] }
    try source.answer(2, with: webPage(2, "https://example.invalid/"))
    await until("the next page") { browser.loads.count == 2 }
    #expect(asked.last == "https://example.invalid/")
    #expect(browser.opened.last?.absoluteString == "https://example.invalid/")

    // Back to a page that was reached through a forward since given back asks for the address
    // it stood for, not for that local port on the other machine.
    let before = asked.count
    browser.open(try address("http://localhost:51234/app"))
    #expect(asked.count == before + 1)
    #expect(asked.last == "http://localhost:3000/app")
  }

  @Test("a page forwarded to its own port here is forwarded again once its forward was given back")
  func returnsToAPageForwardedToItsOwnPort() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asked: [String] = []
    canvas.forward = { url, _, answered in
      asked.append(url.absoluteString)
      answered(.forwarding)
    }
    let page = "http://localhost:3000/app"
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, page))
    await until("the page") { browser.loads.count == 1 }
    canvas.forwarded(asked: page, reached: page, error: "")
    #expect(browser.opened.map(\.absoluteString) == [page])

    source.notify(2)
    await until("the next request") { source.requested == [1, 2] }
    try source.answer(2, with: webPage(2, "https://example.invalid/"))
    await until("the next page") { browser.loads.count == 2 }
    #expect(asked == [page, "https://example.invalid/"])

    browser.open(try address(page))
    #expect(asked == [page, "https://example.invalid/", page])
    #expect(browser.opened.count == 2, "the page waits for a forward of its own")
    // Another canvas may hold that port here by now, so the new forward can end elsewhere.
    canvas.forwarded(asked: page, reached: "http://localhost:51234/app", error: "")
    #expect(browser.opened.last?.absoluteString == "http://localhost:51234/app")
  }

  @Test("a page of another machine uses no forward of the last one, and asks whose loopback it is")
  func forwardsAreOfOneMachine() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asked: [String] = []
    var answers: [CanvasForwardAnswer] = [.forwarding, .direct, .forwarding]
    canvas.forward = { url, _, answered in
      asked.append(url.absoluteString)
      answered(answers.removeFirst())
    }
    let page = "http://localhost:3000/app"
    for (revision, daemon) in [(1, "d1"), (2, ""), (3, "d1")] as [(UInt64, String)] {
      if revision > 1 { source.notify(revision) }
      await until("the page's request") { source.requested.last == revision }
      var shown = webPage(revision, page)
      shown.daemon = daemon
      try source.answer(revision, with: shown)
      await until("the page") { browser.loads.count == Int(revision) }
      #expect(asked.count == Int(revision))
      if revision == 1 {
        canvas.forwarded(asked: page, reached: "http://localhost:51234/app", error: "")
      }
    }
  }

  @Test("an answer about the last machine's port takes no page of another machine there")
  func ignoresAnAnswerAboutAnEarlierPage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var askedBy: [UInt64] = []
    canvas.forward = { _, pageID, answered in
      askedBy.append(pageID)
      answered(.forwarding)
    }
    let page = "http://localhost:3000/app"
    for (revision, daemon) in [(1, "d1"), (2, "d2")] as [(UInt64, String)] {
      if revision > 1 { source.notify(revision) }
      await until("the page's request") { source.requested.last == revision }
      var shown = webPage(revision, page)
      shown.daemon = daemon
      try source.answer(revision, with: shown)
      await until("the page") { browser.loads.count == Int(revision) }
    }
    try #require(askedBy.count == 2)
    canvas.forwarded(
      pageID: askedBy[0], asked: page, reached: "http://localhost:51111/app", error: "")
    #expect(browser.opened.isEmpty)
    #expect(canvas.strip.notice.stringValue == "Forwarding localhost:3000…")
    canvas.forwarded(
      pageID: askedBy[1], asked: page, reached: "http://localhost:52222/app", error: "")
    #expect(browser.opened.map(\.absoluteString) == ["http://localhost:52222/app"])
  }

  @Test("a page asks for its forward again when a document before it was never shown")
  func asksAgainAfterADocumentItNeverShowed() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asks = 0
    canvas.forward = { _, _, answered in
      asks += 1
      answered(.forwarding)
    }
    let page = "http://localhost:3000/app"
    for (shown, revision) in ([1, 2, 4] as [UInt64]).enumerated() {
      if revision > 1 { source.notify(revision) }
      await until("the page's request") { source.requested.last == revision }
      try source.answer(revision, with: webPage(revision, page))
      await until("the page") { browser.loads.count == shown + 1 }
      if revision == 1 {
        canvas.forwarded(asked: page, reached: "http://localhost:51234/app", error: "")
      }
      #expect(asks == (revision == 4 ? 2 : 1), "revision \(revision)")
    }
  }

  @Test(
    "a canvas gives its forwards back once a page somewhere else has replaced the forwarded one")
  func givesForwardsBackOnLeaving() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asked: [String] = []
    canvas.forward = { url, _, answered in
      asked.append(url.absoluteString)
      answered(.forwarding)
    }
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "http://localhost:3000/app"))
    await until("the page") { browser.loads.count == 1 }
    let reached = try address("http://localhost:51234/app")
    canvas.forwarded(
      asked: "http://localhost:3000/app", reached: reached.absoluteString, error: "")
    browser.onWebNotice?(.committed(reached))
    browser.open(try address("http://localhost:4000/"))
    canvas.forwarded(
      asked: "http://localhost:4000/", reached: "http://localhost:51235/", error: "")
    browser.onWebNotice?(.committed(try address("http://localhost:51235/")))
    asked = []

    // The page shown stays until the next one arrives, and a download never does.
    let elsewhere = try address("https://user@example.invalid/away?token=abc")
    browser.open(elsewhere)
    browser.onWebNotice?(.unshowable(elsewhere))
    #expect(asked.isEmpty)
    browser.open(elsewhere)
    browser.onWebNotice?(.committed(elsewhere))
    #expect(asked == ["https://example.invalid/"])
    browser.open(try address("https://example.invalid/more"))
    browser.onWebNotice?(.committed(try address("https://example.invalid/more")))
    #expect(asked.count == 1, "there is nothing left to give back")

    browser.open(reached)
    #expect(asked.last == "http://localhost:3000/app")
    // The forward arrives after the person has gone elsewhere again.
    browser.open(elsewhere)
    asked = []
    canvas.forwarded(
      asked: "http://localhost:3000/app", reached: reached.absoluteString, error: "")
    #expect(asked == ["https://example.invalid/"])
  }

  @Test("a forward that arrives once the canvas shows no web page is asked for again later")
  func forwardArrivesWithNoWebPage() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asked: [String] = []
    canvas.forward = { url, _, answered in
      asked.append(url.absoluteString)
      answered(.forwarding)
    }
    let page = "http://localhost:3000/app"
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, page))
    await until("the page") { browser.loads.count == 1 }
    // What a canvas_policy that allows no URL canvas shows in the page's place.
    source.notify(2)
    await until("the refusal's request") { source.requested == [1, 2] }
    var refusal = webPage(2, page)
    refusal.url = nil
    try source.answer(2, with: refusal)
    await until("the refusal") { browser.loads.count == 2 }
    canvas.forwarded(asked: page, reached: "http://localhost:51234/app", error: "")

    source.notify(3)
    await until("the page's next request") { source.requested == [1, 2, 3] }
    try source.answer(3, with: webPage(3, page))
    await until("the page again") { browser.loads.count == 3 }
    #expect(asked == [page, page])
    #expect(browser.opened.isEmpty, "that port here may be another canvas's by now")
  }

  @Test("toggling canvas_policy off and back on before refetching asks for a fresh forward")
  func rapidPolicyToggleDropsStaleForwards() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asked: [String] = []
    canvas.forward = { url, _, answered in
      asked.append(url.absoluteString)
      answered(.forwarding)
    }
    let page = "http://localhost:3000/app"
    await until("the initial page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, page))
    await until("the initial page") { browser.loads.count == 1 }
    canvas.forwarded(asked: page, reached: "http://localhost:51234/app", error: "")
    #expect(browser.opened.map(\.absoluteString) == ["http://localhost:51234/app"])

    // Simulate canvas_policy turning off (which releases forwards and sends reset) and back on
    // again before the first reset fetch completes.
    source.notify(1, reset: true)
    await until("the off-policy refetch") { source.requested == [1, 1] }
    source.notify(1, reset: true)
    try source.answer(1, with: webPage(1, page))
    await until("the on-policy refetch") { source.requested == [1, 1, 1] }
    try source.answer(1, with: webPage(1, page))
    await until("the reloaded page") { browser.loads.count == 2 }
    #expect(
      asked == [page, page], "must ask for a fresh forward instead of reusing the closed one")
    #expect(browser.opened.count == 1, "must wait for the fresh forward")
  }

  @Test("a forwarded page's links open at the address its machine knows them by")
  func opensOutsideByTheAddressThePageMeans() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    var outside: [String] = []
    let canvas = makeCanvas(source, browser, open: { outside.append($0.absoluteString) })
    defer { canvas.tearDown() }
    canvas.forward = { _, _, answered in answered(.forwarding) }
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "http://localhost:3000/app"))
    await until("the page") { browser.loads.count == 1 }
    canvas.forwarded(
      asked: "http://localhost:3000/app", reached: "http://localhost:51234/app", error: "")
    browser.onWebState?(CanvasWebState(url: try address("http://localhost:51234/app")))

    browser.onLink?(1, try address("http://localhost:51234/docs?q=1#top"))
    browser.onLink?(1, try address("http://localhost:4000/"))
    canvas.strip.onOpenOutside?()
    browser.onWebNotice?(.unshowable(try address("http://localhost:51234/file.zip")))
    canvas.strip.onNoticeAction?()
    #expect(
      outside == [
        "http://localhost:3000/docs?q=1#top", "http://localhost:4000/",
        "http://localhost:3000/app", "http://localhost:3000/file.zip",
      ])
  }

  @Test("a canvas on this machine is told so once and loads its loopback addresses as they are")
  func localLoopback() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    let canvas = makeCanvas(source, browser)
    defer { canvas.tearDown() }
    var asked = 0
    canvas.forward = { _, _, answered in
      asked += 1
      answered(.direct)
    }
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "http://localhost:3000/app"))
    await until("the page") { browser.loads.count == 1 }
    browser.open(try address("http://localhost:4000/"))
    #expect(
      browser.opened.map(\.absoluteString) == [
        "http://localhost:3000/app", "http://localhost:4000/",
      ])
    #expect(asked == 1)
    #expect(canvas.strip.notice.isHidden)
  }

  @Test("a load that fails or cannot be shown is said under the strip, with a way outside")
  func notices() async throws {
    let source = TestCanvasSource()
    let browser = TestCanvasBrowser()
    var outside: [String] = []
    let canvas = makeCanvas(source, browser, open: { outside.append($0.absoluteString) })
    defer { canvas.tearDown() }
    await until("the page request") { source.requested == [1] }
    try source.answer(1, with: webPage(1, "https://example.invalid/"))
    await until("the page") { browser.loads.count == 1 }

    browser.onWebNotice?(.unshowable(try address("https://example.invalid/file.zip")))
    #expect(!canvas.strip.notice.isHidden)
    #expect(!canvas.strip.noticeAction.isHidden)
    canvas.strip.onNoticeAction?()
    browser.onWebNotice?(.committed(try address("https://example.invalid/")))
    #expect(canvas.strip.notice.isHidden)
    browser.onWebNotice?(.failed("The server could not be found.", nil))
    #expect(
      canvas.strip.notice.stringValue == "This page did not load: The server could not be found.")
    canvas.strip.onNoticeAction?()
    canvas.strip.onOpenOutside?()
    #expect(
      outside == [
        "https://example.invalid/file.zip", "https://example.invalid/", "https://example.invalid/",
      ])
  }

  @Test("the four URL canvas actions are offered only while a URL canvas has the keyboard")
  func actionsNeedAURLCanvas() {
    for action in [
      #selector(ZenoWindow.canvasFocusURL(_:)), #selector(ZenoWindow.canvasReload(_:)),
      #selector(ZenoWindow.canvasBack(_:)), #selector(ZenoWindow.canvasForward(_:)),
    ] {
      #expect(!ZenoWindow.isAvailable(action))
      #expect(ZenoWindow.isAvailable(action, urlCanvasFocused: true))
    }
  }

  private func board(_ items: [any NSPasteboardWriting]) -> NSPasteboard {
    let board = NSPasteboard.withUniqueName()
    board.clearContents()
    board.writeObjects(items)
    return board
  }

  private func makeCanvas(
    _ source: TestCanvasSource, _ browser: TestCanvasBrowser,
    now: @escaping () -> ContinuousClock.Instant = { .now },
    title: String = "Opening", revision: UInt64 = 1,
    open: @escaping (URL) -> Void = { _ in }
  ) -> CanvasView {
    CanvasView(
      pane: canvasPane, revision: revision, title: title, source: source,
      terminalAppearance: Appearance(), browser: browser, now: now, openLink: open)
  }
}

/// What a callback was told, in order.
@MainActor
private final class Heard<Told> {
  var all: [Told] = []
}

private enum TestCanvasError: Error {
  case failed
}

private final class TestCanvasSource: CanvasPageSource, @unchecked Sendable {
  @MainActor private var receiver: ((UInt64, Bool) -> Void)?
  private let lock = NSLock()
  private var requests: [UInt64] = []
  private var replies: [UInt64: CheckedContinuation<CanvasPage, any Error>] = [:]

  @MainActor init() {}

  var requested: [UInt64] { lock.withLock { requests } }

  @MainActor
  func observeRevisions(
    for pane: PaneKey, receive: @escaping (UInt64, Bool) -> Void
  ) -> @MainActor () -> Void {
    receiver = receive
    return { [weak self] in self?.receiver = nil }
  }

  func page(for pane: PaneKey, revision: UInt64) async throws -> CanvasPage {
    try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation { continuation in
        lock.withLock {
          if Task.isCancelled {
            continuation.resume(throwing: CancellationError())
          } else {
            requests.append(revision)
            replies[revision] = continuation
          }
        }
      }
    } onCancel: {
      let reply = lock.withLock { replies.removeValue(forKey: revision) }
      reply?.resume(throwing: CancellationError())
    }
  }

  func answer(_ requested: UInt64, with page: CanvasPage) throws {
    let reply = lock.withLock { replies.removeValue(forKey: requested) }
    try #require(reply).resume(returning: page)
  }

  func fail(_ requested: UInt64) throws {
    let reply = lock.withLock { replies.removeValue(forKey: requested) }
    try #require(reply).resume(throwing: TestCanvasError.failed)
  }

  @MainActor
  func notify(_ revision: UInt64, reset: Bool = false) { receiver?(revision, reset) }
}

@MainActor
private final class CanvasTestResponder: NSView {
  var keys = 0
  override var acceptsFirstResponder: Bool { true }
  override func keyDown(with event: NSEvent) { keys += 1 }
}

@MainActor
private final class TestCanvasBrowser: CanvasBrowser {
  private let responder = CanvasTestResponder(frame: .zero)
  var view: NSView { responder }
  var focusTarget: NSView? { installed == nil ? nil : responder }
  var onLink: ((UInt64, URL) -> Void)?
  var onBlockedNavigation: ((URL?) -> Void)?
  var onContentLost: ((CanvasDocumentVersion) -> Void)?
  var onBridgeCall: ((CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)?
  var onScriptError: ((CanvasScriptError, UInt64) -> Void)?
  var onWebState: ((CanvasWebState) -> Void)?
  var onWebNotice: ((CanvasWebNotice) -> Void)?
  var redirect: ((URL) -> CanvasRedirect)?
  var opened: [URL] = []
  var steps: [CanvasStep] = []
  private var version: CanvasDocumentVersion?

  /// As the web view does: a page goes where it is sent unless the view redirects it.
  func open(_ url: URL, inPlaceOf waited: URL?) {
    var url = url
    for _ in 0..<10 {
      switch redirect?(url) ?? .go {
      case .go: return opened.append(url)
      case .to(let elsewhere): url = elsewhere
      case .wait: return
      }
    }
    Issue.record("the view redirected \(url) in a loop")
  }

  func step(_ step: CanvasStep) { steps.append(step) }

  func deliver(_ event: CanvasPageEvent) { delivered.append(event) }

  var shot = CanvasScreenshot(png: Data([0x89, 0x50, 0x4E, 0x47]), widthPx: 2, heightPx: 1)
  var fullShot = CanvasScreenshot(png: Data([0x89, 0x50, 0x4E, 0x47]), widthPx: 2, heightPx: 9)
  var scrolls: [CanvasScrollTarget] = []
  func scroll(to target: CanvasScrollTarget) async throws -> CanvasScrolled {
    scrolls.append(target)
    return CanvasScrolled(yCssPx: 5, heightCssPx: 900, visibleCssPx: 300)
  }

  var screenshots = 0
  var holdScreenshot = false
  private var screenshotReply: CheckedContinuation<Void, Never>?
  func screenshot(fullPage: Bool) async throws -> CanvasScreenshot {
    screenshots += 1
    if fullPage { return fullShot }
    if holdScreenshot { await withCheckedContinuation { screenshotReply = $0 } }
    return shot
  }

  func finishScreenshot() {
    screenshotReply?.resume()
    screenshotReply = nil
  }

  var holdRules = false
  private var ruleReply: CheckedContinuation<Void, any Error>?
  private var prepared: CanvasPolicy?
  var isInstallingRules: Bool { ruleReply != nil }
  var installed: CanvasPolicy?
  var holdNavigation = false
  var isLoading: Bool { pendingNavigation != nil }
  private var pendingNavigation: CheckedContinuation<Void, any Error>?
  var loads: [CanvasPage] = []
  var delivered: [CanvasPageEvent] = []
  var panes: [PaneKey] = []
  var scroll: NSPoint?
  var updates: [(style: CanvasAppearance, scroll: NSPoint?)] = []
  var zoom: CGFloat = 1
  var teardowns = 0
  var discards = 0
  var movements: [CanvasScroll] = []
  var selections = 0
  var keys: Int { responder.keys }

  func prepare(_ policy: CanvasPolicy) async throws {
    if holdRules {
      holdRules = false
      try await withCheckedThrowingContinuation { (reply: CheckedContinuation<Void, any Error>) in
        ruleReply = reply
      }
    }
    prepared = policy
  }

  func finishRules(error: (any Error)? = nil) throws {
    let reply = try #require(ruleReply)
    ruleReply = nil
    if let error {
      reply.resume(throwing: error)
    } else {
      reply.resume()
    }
  }

  func load(_ page: CanvasPage, for pane: PaneKey, generation: UInt64) async throws {
    panes.append(pane)
    #expect(installed == page.policy || prepared == page.policy)
    installed = page.policy
    loads.append(page)
    version = CanvasDocumentVersion(revision: page.revision, generation: generation)
    if page.policy.allowNavigation, let url = page.url.flatMap(URL.init(string:)) { open(url) }
    if holdNavigation {
      holdNavigation = false
      try await withCheckedThrowingContinuation { (reply: CheckedContinuation<Void, any Error>) in
        pendingNavigation = reply
      }
    }
  }

  func loseContent() {
    guard let version else { return }
    self.version = nil
    onContentLost?(version)
  }

  func finishNavigation() throws {
    let reply = try #require(pendingNavigation)
    pendingNavigation = nil
    reply.resume()
  }

  func cancelLoad() {
    guard let reply = pendingNavigation else { return }
    pendingNavigation = nil
    reply.resume(throwing: CancellationError())
  }

  func scrollPosition() async -> NSPoint? { scroll }

  func update(appearance: CanvasAppearance, scrollTo: NSPoint?) {
    updates.append((appearance, scrollTo))
  }

  func setZoom(_ zoom: CGFloat) { self.zoom = zoom }
  func find(_ text: String, forward: Bool, then: @escaping @MainActor @Sendable (Bool) -> Void) {
    then(false)
  }
  func clearFind() {}
  func scroll(_ movement: CanvasScroll) { movements.append(movement) }
  func selectAll() { selections += 1 }

  func discardPage() {
    discards += 1
    installed = nil
    version = nil
    pendingNavigation?.resume(throwing: CancellationError())
    pendingNavigation = nil
  }

  func tearDown() {
    teardowns += 1
    ruleReply?.resume(throwing: CancellationError())
    ruleReply = nil
    pendingNavigation?.resume(throwing: CancellationError())
    pendingNavigation = nil
  }
}
