import Foundation
import MusterRenderer
import Testing

@testable import MusterMac

// What a cmd-clicked link does. Each rule is here because the link is text a program printed:
// it can point at a file that runs code, at another application, or - in a devenv pane - at a
// path on a machine this Mac is not.

@Suite("a cmd-clicked link")
struct LinkPolicyTests {
  @Test("custom URLs arrive at link policy as hyperlinks", .ownsTheSeam)
  @MainActor
  func customURLsAreHyperlinks() throws {
    seam(
      RecordingDispatcher { request in
        guard case .terminalLinkClick(let click) = request.payload else { return nil }
        var opened = Muster_TerminalLinkUrl()
        opened.url = click.urlTemplate
        return .terminalLinkURL(opened)
      })
    var request = Muster_Request()
    request.terminalLinkClick.urlTemplate = "https://tracker.example/issues/PROJ-1234"
    let expanded = try Core.expandTerminalLink(request).get()
    let link = try #require(expanded)
    #expect(link.kind == .hyperlink)
    #expect(LinkPolicy.decide(link, onThisMachine: false) == .open(URL(string: link.url)!))
  }

  @Test("captured web links recognize the scheme without changing case rules")
  func webSchemes() {
    for scheme in ["http", "https", "HTTP", "HTTPS"] {
      #expect(LinkPolicy.isWebLink(OpenedLink(kind: .text, url: "\(scheme)://example.com")))
    }
    for url in ["file:///tmp/example", "vscode://example", "example.com", "mailto:me@example.com"] {
      #expect(!LinkPolicy.isWebLink(OpenedLink(kind: .text, url: url)))
    }
  }

  private func decide(_ url: String, _ kind: OpenedLink.Kind = .text, here: Bool = true)
    -> LinkPolicy.Decision
  {
    LinkPolicy.decide(OpenedLink(kind: kind, url: url), onThisMachine: here)
  }

  @Test("a web link opens, from a pane on this Mac or on a devenv")
  func aWebLinkOpensFromAnywhere() {
    let url = URL(string: "https://example.com/pr/42")!
    #expect(decide("https://example.com/pr/42") == .open(url))
    #expect(decide("https://example.com/pr/42", .hyperlink, here: false) == .open(url))
    #expect(
      decide("mailto:someone@example.com") == .open(URL(string: "mailto:someone@example.com")!))
  }

  @Test("a web link with no host, or a mail link with no address, is refused")
  func aMalformedLinkIsRefused() {
    #expect(decide("https:relative") == .refuse("the web link has no host"))
    #expect(decide("mailto:") == .refuse("the mail link has no address"))
    #expect(decide("") == .refuse("the link was empty"))
  }

  @Test("a link that hides characters is refused, whatever it points at")
  func hiddenCharactersAreRefused() {
    // A right-to-left override makes the tail of a link read backwards on screen.
    #expect(
      decide("https://example.com/\u{202E}gpj.exe")
        == .refuse("the link holds invisible or line-breaking characters"))
  }

  @Test("another app's scheme opens when it was on the screen, and asks when it was hidden")
  func aCustomSchemeAsksOnlyWhenItWasHidden() {
    let url = URL(string: "vscode://file/tmp/x")!
    #expect(decide("vscode://file/tmp/x") == .open(url))
    #expect(decide("vscode://file/tmp/x", .hyperlink) == .confirm(url))
  }

  @Test("a path opens from a pane on this Mac, and never from a devenv pane")
  func aPathIsOnlyThisMachines() throws {
    let file = FileManager.default.temporaryDirectory.appending(path: "muster-link-\(UUID()).txt")
    try "notes".write(to: file, atomically: true, encoding: .utf8)
    defer { try? FileManager.default.removeItem(at: file) }

    let resolved = file.standardizedFileURL.resolvingSymlinksInPath()
    #expect(decide(file.path) == .open(resolved))
    #expect(decide(file.absoluteString, .hyperlink) == .open(resolved))

    // The same path from a devenv pane names a file over there. Opening it here would open
    // whatever this Mac has at that path, or nothing.
    let elsewhere = LinkPolicy.Decision.refuse(
      "the path is on the machine the pane runs on, not on this Mac")
    #expect(decide(file.path, here: false) == elsewhere)
    #expect(decide(file.absoluteString, .hyperlink, here: false) == elsewhere)
  }

  @Test("a file that would run code when opened is refused")
  func anExecutableIsRefused() throws {
    let script = FileManager.default.temporaryDirectory.appending(path: "muster-link-\(UUID())")
    try "#!/bin/sh\necho hi\n".write(to: script, atomically: true, encoding: .utf8)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
    defer { try? FileManager.default.removeItem(at: script) }

    #expect(decide(script.path) == .refuse("opening the file could run code"))

    // Launch Services runs a `.command` file in a terminal whatever its permissions say.
    let command = FileManager.default.temporaryDirectory.appending(
      path: "muster-link-\(UUID()).command")
    try "echo hi\n".write(to: command, atomically: true, encoding: .utf8)
    defer { try? FileManager.default.removeItem(at: command) }
    #expect(decide(command.path) == .refuse("opening the file could run code"))
  }

  @Test("a hyperlink with no scheme is refused rather than read as a path")
  func aBareHyperlinkIsRefused() {
    #expect(decide("/etc/hosts", .hyperlink) == .refuse("the hyperlink's target has no scheme"))
  }

  @Test("a message's link that would run something is refused, whatever its text says")
  func aMessagesRunnableLinkIsRefused() throws {
    let script = FileManager.default.temporaryDirectory
      .appendingPathComponent("muster-link-\(UUID().uuidString).command")
    try "#!/bin/sh\n".write(to: script, atomically: true, encoding: .utf8)
    defer { try? FileManager.default.removeItem(at: script) }
    #expect(
      LinkPolicy.decide(messageLink: script, group: "review")
        == .refuse("opening the file could run code"))
  }

  @Test("a message's web link opens, and another application's scheme asks first")
  func aMessagesLinkIsAHyperlink() throws {
    let web = try #require(URL(string: "https://example.com/pr/42"))
    #expect(LinkPolicy.decide(messageLink: web, group: "review") == .open(web))
    let other = try #require(URL(string: "vscode://open?file=/etc/hosts"))
    #expect(
      LinkPolicy.decide(messageLink: other, group: "review") == .confirm(other),
      "an agent wrote both the text and the target, so the target is shown first")
  }

  @Test("a path in a message is on this Mac only in a group kept here")
  func aMessagesPathIsWhereItsGroupIsKept() throws {
    let path = try #require(URL(string: "file:///etc/hosts"))
    #expect(LinkPolicy.decide(messageLink: path, group: "review@devenv") != .open(path))
    #expect(!LinkPolicy.keptElsewhere("@human+otter"), "a pair group with the human is kept here")
    #expect(LinkPolicy.keptElsewhere("@human+otter@devenv"))
    #expect(!LinkPolicy.keptElsewhere("review"))
  }

  /// The daemon's and the core's reading of the same names is in
  /// corpus/conformance/participant-names.json, which the shell's drivers do not load.
  @Test("a group is kept elsewhere only when something follows its last @, and precedes it")
  func aGroupIsKeptWhereItsNameSays() {
    let kept = ["@human+p2", "a@", "@b", "@human", "review"].filter(LinkPolicy.keptElsewhere)
    #expect(kept.isEmpty)
    let elsewhere = ["review@devenv", "@human@laptop", "@human@laptop@x"]
    #expect(elsewhere.allSatisfy(LinkPolicy.keptElsewhere))
  }

  @Test("program URLs allow only clean http and https web addresses")
  func programUrlsAllowOnlyCleanWebAddresses() throws {
    let https = try #require(URL(string: "https://github.com/org/repo?tab=1"))
    #expect(LinkPolicy.decide(programUrl: "https://github.com/org/repo?tab=1") == .open(https))

    let upper = try #require(URL(string: "http://LocalHost:3000/callback"))
    #expect(LinkPolicy.decide(programUrl: "HTTP://LocalHost:3000/callback") == .open(upper))

    let ipv6 = try #require(URL(string: "http://[::1]:8080/oauth"))
    #expect(LinkPolicy.decide(programUrl: "http://[::1]:8080/oauth") == .open(ipv6))

    let ipv4 = try #require(URL(string: "http://127.0.0.1:8080/health"))
    #expect(LinkPolicy.decide(programUrl: "http://127.0.0.1:8080/health") == .open(ipv4))

    for refused in [
      "",
      "file:///etc/passwd",
      "FILE:///etc/passwd",
      "/etc/passwd",
      "./index.html",
      "javascript:alert(1)",
      "mailto:person@example.com",
      "ssh://user@host",
      "vscode://file/tmp/x",
      "https:relative",
      "https:///only-path",
      "https://good.com@evil.com/login",
      "https://good.com\\@evil.com/login",
      "https://example.com/a b",
      "https://example.com/\nfoo",
      "https://example.com/\u{202E}gpj.exe",
      "https://example.com:0/",
      "http://127.1/",
      "http://0177.0.0.1/",
      "http://0x7f000001/",
      "http://2130706433/",
      "https://example.123/",
      "https://-bad.com/",
      "https://bad-.com/",
    ] {
      guard case .refuse = LinkPolicy.decide(programUrl: refused) else {
        Issue.record("expected programUrl refusal for \(refused.debugDescription)")
        continue
      }
    }
  }
}
