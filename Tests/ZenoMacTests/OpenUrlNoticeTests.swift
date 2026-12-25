import AppKit
import Foundation
import Testing

@testable import ZenoMac

@Suite("zeno open transient notice")
struct OpenUrlNoticeTests {
  @Test("origin omits default ports and strips path, query, and fragment")
  func originStripsSecretsAndDefaultPorts() throws {
    let https = try #require(URL(string: "https://GitHub.com:443/login?token=secret#frag"))
    #expect(OpenUrlNotice.origin(from: https) == "https://github.com")

    let http = try #require(URL(string: "http://localhost:3000/callback?code=abc"))
    #expect(OpenUrlNotice.origin(from: http) == "http://localhost:3000")

    let ipv6 = try #require(URL(string: "http://[::1]:8080/oauth?state=xyz"))
    #expect(OpenUrlNotice.origin(from: ipv6) == "http://[::1]:8080")
  }

  @Test("format keeps origin separate from capped source, strips bidi/control, and counts bursts")
  func formatAndSanitize() {
    let first = OpenUrlNotice.format(origin: "https://github.com", source: "otter@devenv")
    #expect(
      first
        == OpenUrlNotice.State(
          originText: "Opened https://github.com", detailText: "from otter@devenv", count: 1))
    #expect(first.text == "Opened https://github.com from otter@devenv")

    let second = OpenUrlNotice.format(
      origin: "https://example.com", source: "otter@devenv", priorCount: first.count)
    #expect(
      second
        == OpenUrlNotice.State(
          originText: "Opened https://example.com",
          detailText: "from otter@devenv (+1)", count: 2))

    let outside = OpenUrlNotice.format(origin: "https://example.com", source: "")
    #expect(
      outside
        == OpenUrlNotice.State(
          originText: "Opened https://example.com", detailText: "", count: 1))

    // A 100-character pane name ending in a spoofed domain cannot displace or rewrite the origin.
    let longSpoof = String(repeating: "a", count: 80) + "accounts.google.com"
    let capped = OpenUrlNotice.format(origin: "https://evil.test", source: longSpoof)
    #expect(capped.originText == "Opened https://evil.test")
    #expect(!capped.detailText.contains("accounts.google.com"))
    #expect(capped.detailText.hasSuffix("…"))

    let spoofed = OpenUrlNotice.format(
      origin: "https://evil.test\nspoof", source: "otter\u{202E}ok")
    #expect(!spoofed.text.contains("\n"))
    #expect(!spoofed.text.contains("\u{202E}"))
  }

  @MainActor
  @Test("notice view holds timer while hidden, starts when visible, and ignores clicks")
  func noticeViewBehavior() {
    let view = OpenUrlNoticeView(frame: .zero)
    #expect(view.shownText == nil)
    #expect(view.hitTest(NSPoint(x: 5, y: 5)) == nil)

    // Hidden/minimized window holds the notice pending until visibility returns.
    view.show(origin: "https://github.com", source: "otter@devenv", windowVisible: false)
    #expect(view.shownOriginText == "Opened https://github.com")
    #expect(view.shownText == "Opened https://github.com from otter@devenv")
    #expect(view.awaitingVisibility)

    view.windowBecameVisible()
    #expect(!view.awaitingVisibility)

    view.show(origin: "https://docs.rs", source: "otter@devenv", windowVisible: true)
    #expect(view.shownOriginText == "Opened https://docs.rs")
    #expect(view.shownText == "Opened https://docs.rs from otter@devenv (+1)")
    #expect(!view.awaitingVisibility)

    view.dismiss()
    #expect(view.shownText == nil)
  }

  /// Zeno's theme sets the window's appearance, which need not be macOS's.
  @MainActor
  @Test(
    "a link's address and an opened link's notice are painted for their window's appearance",
    arguments: [NSAppearance.Name.aqua, .darkAqua])
  func noticesFollowTheirWindow(_ name: NSAppearance.Name) throws {
    let window = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
      backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.appearance = NSAppearance(named: name)
    let notice = OpenUrlNoticeView(frame: .zero)
    notice.show(origin: "https://docs.rs", source: "otter", windowVisible: true)
    let banner = LinkBanner(frame: .zero)
    banner.url = "https://docs.rs"
    for view in [notice, banner] {
      window.contentView?.addSubview(view)
      view.viewDidChangeEffectiveAppearance()
      let painted = try #require(view.layer?.backgroundColor.flatMap { NSColor(cgColor: $0) })
      let brightness = try #require(painted.usingColorSpace(.sRGB)).brightnessComponent
      #expect(name == .aqua ? brightness > 0.6 : brightness < 0.4, "\(view): \(brightness)")
    }
  }
}
