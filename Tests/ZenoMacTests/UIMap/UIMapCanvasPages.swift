import AppKit
import WebKit
import ZenoRenderer

@testable import ZenoMac

/// The pages the map's canvases show.
enum MapCanvas {
  private struct Conformance: Decodable {
    struct Case: Decodable {
      struct Expect: Decodable {
        struct Policy: Decodable {
          var loadSchemes: [String]
          var externalLinkSchemes: [String]
          var scriptsEnabled: Bool
          var allowNetwork: Bool
        }
        var html: String?
        var policy: Policy?
      }
      var name: String
      var expect: Expect
    }
    var cases: [Case]
  }

  private struct Missing: Error { var name: String }

  /// A page as the core's conformance cases say it renders one. They leave its style out, so it is
  /// put back from the file the core compiles in.
  static func conformance(_ name: String, _ change: (String) -> String = { $0 }) throws
    -> Zeno_CanvasRendered
  {
    let file = MapTool.root.appendingPathComponent("corpus/conformance/canvas.json")
    let decoder = JSONDecoder()
    decoder.keyDecodingStrategy = .convertFromSnakeCase
    let all = try decoder.decode(Conformance.self, from: Data(contentsOf: file)).cases
    guard let found = all.first(where: { $0.name.hasPrefix(name) }), let html = found.expect.html,
      let policy = found.expect.policy
    else { throw Missing(name: name) }
    let isImage = html.contains("Canvas image")
    let style = try String(
      contentsOfFile: MapTool.path(
        "crates/zeno-core/src/canvas/\(isImage ? "image" : "markdown").css"), encoding: .utf8)
    return .with {
      $0.revision = 1
      $0.kind = isImage ? .image : .markdown
      $0.html = change(
        html.replacingOccurrences(of: "<style></style>", with: "<style>\(style)</style>"))
      $0.loadSchemes = policy.loadSchemes
      $0.externalLinkSchemes = policy.externalLinkSchemes
      $0.scriptsEnabled = policy.scriptsEnabled
      $0.allowNetwork = policy.allowNetwork
    }
  }

  /// A page an agent wrote, run with its scripts as an unrestricted canvas runs it.
  static func html(_ html: String) -> Zeno_CanvasRendered {
    .with {
      $0.revision = 1
      $0.kind = .html
      $0.html = html
      $0.loadSchemes = ["zeno-canvas", "data", "blob", "about"]
      $0.externalLinkSchemes = ["http", "https", "mailto"]
      $0.scriptsEnabled = true
      $0.bridgeEnabled = true
      $0.callsign = "cedar"
      $0.opener = "maple"
    }
  }

  static let htmlPage = MapPageSource(
    page: CanvasPage(
      revision: 1, kind: .html, title: "Orders", html: orders,
      policy: CanvasPolicy(
        loadSchemes: ["about"], scriptsEnabled: true, externalLinkSchemes: ["https"])))

  static func url(_ url: URL) -> MapPageSource {
    MapPageSource(
      page: CanvasPage(
        revision: 1, kind: .url, title: "", html: "", url: url.absoluteString,
        policy: CanvasPolicy(
          loadSchemes: ["about"], scriptsEnabled: true, externalLinkSchemes: ["https"],
          allowNetwork: true, allowNavigation: true, persistentStore: true)))
  }

  static let orders = """
    <!doctype html><meta charset="utf-8"><title>Orders</title><style>
    :root { color-scheme: light dark }
    body { font: 14px -apple-system; margin: 24px; }
    td, th { text-align: left; padding: 7px 28px 7px 0; border-bottom: 1px solid #8884; }
    </style><h2>Orders</h2><table>
    <tr><th>Order<th>Customer<th>Total<th>Status
    <tr><td>1042<td>North Shop<td>$84.00<td>Packed
    <tr><td>1041<td>Corner Books<td>$19.50<td>Sent
    <tr><td>1040<td>Harbor Cafe<td>$212.75<td>Refunded</table>
    """

  static let chart = """
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 480 300"><rect width="480" height="300"
    fill="#f4f5f8"/><g fill="#4f46e5"><rect x="50" y="160" width="50" height="100"/><rect x="130"
    y="120" width="50" height="140"/><rect x="210" y="140" width="50" height="120"/><rect x="290"
    y="70" width="50" height="190"/><rect x="370" y="95" width="50" height="165"/></g><path
    d="M30 260H450" stroke="#1d1f23" stroke-width="2"/><text x="30" y="40" font-size="20"
    font-family="sans-serif" fill="#1d1f23">Orders by day</text></svg>
    """
}

/// Hands a canvas one page, or nothing.
struct MapPageSource: CanvasPageSource {
  struct Unavailable: Error {}
  var page: CanvasPage?

  @MainActor func observeRevisions(
    for pane: PaneKey, receive: @escaping (UInt64, Bool) -> Void
  ) -> @MainActor () -> Void { {} }

  func page(for pane: PaneKey, revision: UInt64) async throws -> CanvasPage {
    guard let page else { throw Unavailable() }
    return page
  }
}

/// A canvas's web view showing a page of ours, whose news about loading the map writes. A site on
/// the web cannot be asked to fail, or to stay half loaded, for a picture.
@MainActor
final class MapBrowser: CanvasBrowser {
  enum Failure: Error { case prepare, load, contentLost }

  private let web = WKWebView(frame: .zero)
  private let page: String?
  var failure: Failure?
  private var version: CanvasDocumentVersion?

  init(page: String?) { self.page = page }

  var view: NSView { web }
  var focusTarget: NSView? { web }
  var onLink: ((UInt64, URL) -> Void)?
  var onBlockedNavigation: ((URL?) -> Void)?
  var onContentLost: ((CanvasDocumentVersion) -> Void)?
  var onBridgeCall: ((CanvasBridgeCall, @escaping CanvasBridgeReply) -> Void)?
  var onScriptError: ((CanvasScriptError, UInt64) -> Void)?
  var onWebState: ((CanvasWebState) -> Void)?
  var onWebNotice: ((CanvasWebNotice) -> Void)?
  var redirect: ((URL) -> CanvasRedirect)?

  func open(_ url: URL, inPlaceOf waited: URL?) {
    if case .to(let there) = redirect?(url) ?? .go { _ = redirect?(there) }
  }

  func prepare(_ policy: CanvasPolicy) async throws {
    if failure == .prepare { throw Failure.prepare }
  }

  func load(_ page: CanvasPage, for pane: PaneKey, generation: UInt64) async throws {
    if failure == .load { throw Failure.load }
    version = CanvasDocumentVersion(revision: page.revision, generation: generation)
    let blank = "<!doctype html><style>:root { color-scheme: light dark }</style>"
    web.loadHTMLString(self.page ?? blank, baseURL: nil)
    if page.policy.allowNavigation, let url = page.url.flatMap(URL.init(string:)) {
      open(url, inPlaceOf: nil)
    }
  }

  func loseContent() { version.map { onContentLost?($0) } }

  func step(_ step: CanvasStep) {}
  func deliver(_ event: CanvasPageEvent) {}
  func screenshot(fullPage: Bool) async throws -> CanvasScreenshot {
    throw CanvasRefusal(reason: "not asked for by the map")
  }
  func scroll(to target: CanvasScrollTarget) async throws -> CanvasScrolled {
    throw CanvasRefusal(reason: "not asked for by the map")
  }
  func cancelLoad() {}
  func scrollPosition() async -> NSPoint? { nil }
  func update(appearance: CanvasAppearance, scrollTo: NSPoint?) {}
  func scroll(_ movement: CanvasScroll) {}
  func selectAll() {}
  func find(_ text: String, forward: Bool, then: @escaping @MainActor @Sendable (Bool) -> Void) {}
  func clearFind() {}
  func setZoom(_ zoom: CGFloat) {}
  func discardPage() {}
  func tearDown() { web.stopLoading() }
}

extension MapScene {
  /// An agent with a canvas beside it.
  @MainActor static func withCanvas(_ canvas: CanvasInfo) -> MapScene {
    let lead = key("p1")
    let shown = key("p9")
    var scene = MapScene.quiet.sized(1100, 640)
    scene.roster = Roster(
      tabs: [
        Roster.Tab(
          id: "t1", daemons: [laptop], place: 1, press: 1, label: "atlas", onScreen: true,
          panes: [
            pane(lead, 1, "otter", harness: "claude", beside: "atlas · claude"),
            pane(shown, 2, "wren", beside: canvas.title).copy(canvas: canvas),
          ])
      ],
      machines: [Roster.Machine(id: laptop, state: "connected", panes: 2)], numbering: .panes)
    scene.contents = contents(
      .split(
        axis: .columns, ratio: 0.45, first: leaf(lead),
        second: .pane(
          PaneTree.Leaf(
            daemon: laptop, paneID: shown.pane, linkSocketPath: nil, canvas: canvas))),
      keyboard: lead)
    return scene
  }
}
