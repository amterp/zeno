import AppKit
import MusterRenderer
import UniformTypeIdentifiers

/// What to do with a link somebody cmd-clicked in a pane.
///
/// A link is text a program printed, so it may point anywhere - including at a file that runs
/// code when opened, or at a custom scheme that hands its contents to another application. The
/// rules are Ghostty's (`UntrustedURL` in its macOS app, at the pinned commit), with one of
/// Muster's own: a pane may be on another machine, where a path names a file there, and opening
/// the same path here would open something else or nothing.
///
/// Pure apart from reading a file's attributes, and separate from the window so that every rule
/// is a case a test can reach.
public enum LinkPolicy {
  static func isWebLink(_ link: OpenedLink) -> Bool {
    guard let scheme = URL(string: link.url)?.scheme?.lowercased() else { return false }
    return scheme == "http" || scheme == "https"
  }

  public enum Decision: Equatable, Sendable {
    /// Open it with whatever this Mac opens it with.
    case open(URL)
    /// Show it and ask first: a custom scheme hands the link to another application, and an
    /// OSC 8 hyperlink's target is not the text on the screen.
    case confirm(URL)
    /// Leave it, for this reason.
    case refuse(String)
  }

  /// `onThisMachine` is false for a pane on an ssh machine: a web address opens the same from
  /// anywhere, and a path does not.
  public static func decide(_ link: OpenedLink, onThisMachine: Bool) -> Decision {
    let text = link.url
    guard !text.isEmpty else { return .refuse("the link was empty") }
    // Characters that render as nothing, as a line break, or as a reversal of the text around
    // them let a link look like something other than what it opens.
    guard !text.unicodeScalars.contains(where: isUnsafeCharacter) else {
      return .refuse("the link holds invisible or line-breaking characters")
    }

    guard let url = URL(string: text), let scheme = url.scheme?.lowercased(), !scheme.isEmpty
    else {
      // No scheme: a path on the screen, which libghostty has already resolved against the
      // pane's directory. An OSC 8 target must say what it is, so a bare one is malformed.
      guard link.kind == .text else { return .refuse("the hyperlink's target has no scheme") }
      guard onThisMachine else { return elsewhere }
      return file(URL(filePath: NSString(string: text).standardizingPath))
    }

    switch scheme {
    case "http", "https":
      // `https:relative` has a scheme and no host, and consumers resolve it differently.
      guard let host = url.host, !host.isEmpty else { return .refuse("the web link has no host") }
      return .open(url)
    case "mailto":
      guard let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
        !parts.path.isEmpty
      else { return .refuse("the mail link has no address") }
      return .open(url)
    case "file":
      guard onThisMachine else { return elsewhere }
      return file(url)
    default:
      // Text on the screen is what the reader sees they are opening; a hyperlink's target is not.
      return link.kind == .text ? .open(url) : .confirm(url)
    }
  }

  /// A link in a message an agent posted: in a banner or a conversation.
  ///
  /// Always judged as a hyperlink, whose target the text does not show: an agent writes the text
  /// and the target alike, and `[Run it now](file:///tmp/x.command)` reads as anything it likes.
  /// A path names a file on this Mac only in a group kept here; one copied from another machine
  /// (`review@devenv`) has messages written there (mine).
  public static func decide(messageLink url: URL, group: String) -> Decision {
    decide(
      OpenedLink(kind: .hyperlink, url: url.absoluteString),
      onThisMachine: !keptElsewhere(group))
  }

  /// Strict policy for a URL asked for by a program (`muster open` / `BROWSER=muster-open`).
  ///
  /// Only `http://` and `https://` URLs with a non-empty host and no userinfo, whitespace,
  /// control, or invisible formatting characters are allowed. Local/remote paths, `file://`,
  /// `mailto:`, `javascript:`, and custom schemes are all refused without confirmation.
  public static func decide(programUrl text: String) -> Decision {
    guard !text.isEmpty else { return .refuse("the URL was empty") }
    guard text.utf8.count <= 8192 else { return .refuse("the URL is too long") }
    guard
      !text.unicodeScalars.contains(where: {
        isUnsafeCharacter($0) || CharacterSet.whitespacesAndNewlines.contains($0)
      })
    else {
      return .refuse("the URL holds whitespace, control, or invisible characters")
    }
    guard let colon = text.firstIndex(of: ":") else {
      return .refuse("muster open only opens http:// and https:// URLs")
    }
    let scheme = text[..<colon].lowercased()
    if scheme == "file" {
      return .refuse(
        "muster open refuses file:// URLs; it only opens http:// and https:// URLs")
    }
    guard scheme == "http" || scheme == "https" else {
      return .refuse("muster open only opens http:// and https:// URLs")
    }
    let afterColon = text[text.index(after: colon)...]
    guard afterColon.hasPrefix("//") else {
      return .refuse("the web URL must start with \(scheme)://")
    }
    let afterSlashes = afterColon.dropFirst(2)
    let authorityEnd =
      afterSlashes.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" })
      ?? afterSlashes.endIndex
    let authority = afterSlashes[..<authorityEnd]
    guard !authority.isEmpty else { return .refuse("the web URL has no host") }
    guard !authority.contains("\\") else {
      return .refuse("the URL authority must not contain backslashes")
    }
    guard !authority.contains("@") else {
      return .refuse("the URL must not contain userinfo")
    }
    let normalized = scheme + ":" + afterColon
    guard let url = URL(string: normalized),
      let parsedScheme = url.scheme?.lowercased(),
      parsedScheme == "http" || parsedScheme == "https",
      let host = url.host, !host.isEmpty
    else {
      return .refuse("the URL is not a valid http:// or https:// web address")
    }
    if url.user != nil || url.password != nil {
      return .refuse("the URL must not contain userinfo")
    }
    if let port = url.port, port == 0 {
      return .refuse("the URL port is invalid")
    }
    guard isSafeProgramHost(host) else {
      return .refuse("the URL uses an invalid or non-canonical host")
    }
    return .open(url)
  }

  /// Mirrors `muster_core::open_url` hostname validation so WHATWG and Foundation agree on the
  /// target host (rejecting shorthand/octal/hex/integer IPv4s, numeric TLDs, and invalid labels).
  private static func isSafeProgramHost(_ host: String) -> Bool {
    if host.contains(":") {
      // IPv6 literal already parsed by Foundation; require hex digits and colons only.
      return host.unicodeScalars.allSatisfy { scalar in
        let v = scalar.value
        return (v >= 0x30 && v <= 0x39)
          || (v >= 0x41 && v <= 0x46)
          || (v >= 0x61 && v <= 0x66)
          || v == 0x3A || v == 0x2E
      }
    }
    guard !host.isEmpty, host.utf8.count <= 253, !host.hasPrefix("."), !host.contains("..") else {
      return false
    }
    guard
      host.utf8.allSatisfy({ b in
        (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A)
          || b == 0x2E || b == 0x2D || b == 0x5F
      })
    else { return false }
    let trimmed = host.hasSuffix(".") ? String(host.dropLast()) : host
    let labels = trimmed.split(separator: ".", omittingEmptySubsequences: false)
    guard !labels.isEmpty else { return false }
    for label in labels {
      guard !label.isEmpty, !label.hasPrefix("-"), !label.hasSuffix("-") else { return false }
    }
    if let last = labels.last, isNumericHostLabel(last) {
      return isCanonicalIPv4(host)
    }
    return true
  }

  private static func isNumericHostLabel(_ label: Substring) -> Bool {
    guard !label.isEmpty else { return false }
    if label.utf8.allSatisfy({ $0 >= 0x30 && $0 <= 0x39 }) { return true }
    let lower = label.lowercased()
    if lower.hasPrefix("0x") {
      let hex = lower.dropFirst(2)
      return !hex.isEmpty
        && hex.utf8.allSatisfy { b in
          (b >= 0x30 && b <= 0x39) || (b >= 0x61 && b <= 0x66)
        }
    }
    return false
  }

  private static func isCanonicalIPv4(_ host: String) -> Bool {
    guard !host.hasSuffix(".") else { return false }
    let parts = host.split(separator: ".", omittingEmptySubsequences: false)
    guard parts.count == 4 else { return false }
    for part in parts {
      guard !part.isEmpty, part.utf8.allSatisfy({ $0 >= 0x30 && $0 <= 0x39 }),
        !(part.count > 1 && part.hasPrefix("0")),
        let value = UInt16(part), value <= 255
      else { return false }
    }
    return true
  }

  /// Whether a group's name says it is kept on another machine: something, an @, and a machine,
  /// the daemon's own rule (`muster_msg::split_machine`), so `@human+otter` is kept here.
  static func keptElsewhere(_ group: String) -> Bool {
    guard let at = group.lastIndex(of: "@") else { return false }
    return at != group.startIndex && group.index(after: at) != group.endIndex
  }

  private static let elsewhere = Decision.refuse(
    "the path is on the machine the pane runs on, not on this Mac")

  /// A file on this Mac, if it is one that opening cannot run.
  static func file(_ url: URL) -> Decision {
    guard url.isFileURL, url.query == nil, url.fragment == nil else {
      return .refuse("the file link is malformed")
    }
    if let host = url.host, !host.isEmpty, host.caseInsensitiveCompare("localhost") != .orderedSame
    {
      return .refuse("the file link names another host")
    }
    // The object the path resolves to, not the spelling: a harmless name can be a symlink to an
    // executable, and `..` can walk anywhere.
    let resolved = url.standardizedFileURL.resolvingSymlinksInPath()
    guard
      let facts = try? resolved.resourceValues(forKeys: [
        .contentTypeKey, .isDirectoryKey, .isExecutableKey, .isRegularFileKey,
      ]),
      facts.isDirectory == true || facts.isRegularFile == true
    else { return .refuse("the path is not a file or folder this Mac can open") }
    if unsafeExtensions.contains(resolved.pathExtension.lowercased())
      || facts.contentType.map({ type in unsafeTypes.contains { type.conforms(to: $0) } }) == true
      || (facts.isDirectory != true && facts.isExecutable == true)
    {
      return .refuse("opening the file could run code")
    }
    return .open(resolved)
  }

  private static func isUnsafeCharacter(_ scalar: Unicode.Scalar) -> Bool {
    switch scalar.value {
    case 0x00...0x1F, 0x7F...0x9F: true  // C0 and C1 controls, line breaks among them
    case 0x061C, 0x200B...0x200F, 0x202A...0x202E, 0x2066...0x2069: true  // direction, zero width
    case 0x2028...0x2029, 0x2060, 0xFEFF: true  // line separators, word joiner, BOM
    default: false
    }
  }

  /// Extensions Launch Services runs or installs, whatever their executable bit says.
  private static let unsafeExtensions: Set<String> = [
    "action", "app", "applescript", "class", "command", "desktop", "inetloc", "jar",
    "mobileconfig", "mpkg", "pkg", "scpt", "terminal", "tool", "url", "webloc", "workflow",
  ]

  /// Types that cover files with a missing or misleading extension.
  private static let unsafeTypes: [UTType] = [.application, .executable, .script]
}

@MainActor
extension LinkPolicy {
  static func open(
    _ decision: Decision, on window: NSWindow, daemon: String,
    opening: (URL) -> Bool = { NSWorkspace.shared.open($0) }, saying why: String
  ) {
    switch decision {
    case .open(let url):
      _ = opening(url)
    case .confirm(let url):
      let handler =
        NSWorkspace.shared.urlForApplication(toOpen: url)
        .map { FileManager.default.displayName(atPath: $0.path) } ?? "whichever app handles it"
      ConfirmSheet.ask(
        on: window, question: "Open this link?",
        body: "\(why) It opens in \(handler).",
        confirm: "Open Link", preview: url.absoluteString,
        then: { NSWorkspace.shared.open(url) })
    case .refuse(let reason):
      NSSound.beep()
      // The link itself is left out: it is text a program printed, and may carry a token.
      Core.warn(
        "link.refused",
        [
          "daemon": daemon,
          "reason": reason,
          "impact": "a link did not open",
          "check": "whether the link is a path on another machine, or a file that would run "
            + "code; copy it and open it by hand if it is what you meant",
        ])
    }
  }
}
