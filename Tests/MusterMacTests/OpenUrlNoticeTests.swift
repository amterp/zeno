import AppKit
import Foundation
import Testing

@testable import MusterMac

@Suite("muster open transient notice")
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

  @Test("format includes source pane, strips bidi/control spoofing, and counts rapid opens")
  func formatAndSanitize() {
    let first = OpenUrlNotice.format(origin: "https://github.com", source: "otter@devenv")
    #expect(
      first == OpenUrlNotice.State(text: "Opened https://github.com from otter@devenv", count: 1))

    let second = OpenUrlNotice.format(
      origin: "https://example.com", source: "otter@devenv", priorCount: first.count)
    #expect(
      second
        == OpenUrlNotice.State(text: "Opened https://example.com from otter@devenv (+1)", count: 2))

    let outside = OpenUrlNotice.format(origin: "https://example.com", source: "")
    #expect(outside == OpenUrlNotice.State(text: "Opened https://example.com", count: 1))

    let spoofed = OpenUrlNotice.format(
      origin: "https://evil.test\nspoof", source: "otter\u{202E}ok")
    #expect(!spoofed.text.contains("\n"))
    #expect(!spoofed.text.contains("\u{202E}"))
  }

  @MainActor
  @Test("notice view shows, counts bursts, ignores clicks, and dismisses cleanly")
  func noticeViewBehavior() {
    let view = OpenUrlNoticeView(frame: .zero)
    #expect(view.shownText == nil)
    #expect(view.hitTest(NSPoint(x: 5, y: 5)) == nil)

    view.show(origin: "https://github.com", source: "otter@devenv")
    #expect(view.shownText == "Opened https://github.com from otter@devenv")

    view.show(origin: "https://docs.rs", source: "otter@devenv")
    #expect(view.shownText == "Opened https://docs.rs from otter@devenv (+1)")

    view.dismiss()
    #expect(view.shownText == nil)
  }
}
