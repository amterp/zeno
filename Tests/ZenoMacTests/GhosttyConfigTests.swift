import Foundation
import GhosttyKit
import Testing

@testable import ZenoMac
@testable import ZenoRenderer

// What libghostty makes of a config file Zeno wrote, asserted against the real library rather
// than believed. This is the mechanism the whole appearance vocabulary rests on: there is no
// setter in the C API, so handing over a file is how Zeno says what a pane should look like
// (docs/observations/libghostty-9f9b8d1d.md section 9). A pin bump that changes any of this
// should fail here rather than in a window.
//
// The oracle is two-sided, and needs to be. Every key the C API can read back is checked against
// the value Zeno meant; for the several it can write but not read - `selection-background` is a
// union and `window-padding-x` a struct, and ghostty_config_get answers only for types with a C
// representation - what stands in is a diagnostics count of zero. That is a real check rather
// than a consolation, because a key libghostty does not know and a value it cannot parse both
// land there, which is exactly what a wrong translation produces.
//
// Serialized, and one ghostty_init for the whole suite: ghostty_init assigns process-global state
// (src/global.zig, `var state: ?GlobalState`), so two of them racing is two tests fighting over
// one global.

@Suite(.serialized) struct GhosttyConfigTests {
  static let ready: Bool = {
    var argv: [UnsafeMutablePointer<CChar>?] = [strdup("zeno")]
    return argv.withUnsafeMutableBufferPointer { buffer in
      ghostty_init(UInt(buffer.count), buffer.baseAddress!) == GHOSTTY_SUCCESS
    }
  }()

  /// A config built from lines Zeno wrote, the way the shell would build one.
  func loaded(_ lines: [String]) throws -> ghostty_config_t {
    #expect(Self.ready)
    let path = FileManager.default.temporaryDirectory
      .appendingPathComponent("zeno-probe-\(UUID().uuidString).conf")
    try lines.joined(separator: "\n").write(to: path, atomically: true, encoding: .utf8)
    defer { try? FileManager.default.removeItem(at: path) }

    let config = ghostty_config_new()!
    path.path.withCString { ghostty_config_load_file(config, $0) }
    ghostty_config_finalize(config)
    return config
  }

  @MainActor
  @Test func customLinkRegistrationReportsTheInvalidPattern() throws {
    let config = try loaded([])
    defer { ghostty_config_free(config) }

    #expect(registerCustomLinkPatterns(["(é)", "REF-[0-9]+"], in: config) == nil)
    let message = try #require(registerCustomLinkPatterns(["(ok)", "("], in: config))
    #expect(message.contains("rule 2"))
    let named = registerCustomLinkPatterns(
      ["(ok)", "("], labels: ["[[links]] rule 1", "plugin `issues` link rule `id`"], in: config)
    #expect(named?.contains("plugin `issues` link rule `id`") == true)
    #expect(registerCustomLinkPatterns(Array(repeating: "REF", count: 64), in: config) == nil)
    #expect(registerCustomLinkPatterns(Array(repeating: "REF", count: 65), in: config) != nil)
    #expect(registerCustomLinkPatterns([], in: config) == nil)
  }

  @Test func customLinkPayloadCopiesSizedTextAndPreservesMissingGroups() {
    var bytes = Array("é\0!".utf8CString)
    let match = bytes.withUnsafeBufferPointer { text in
      let textBytes = ghostty_link_bytes_s(ptr: text.baseAddress, len_bytes: 4)
      let groups = [
        ghostty_link_bytes_s(ptr: text.baseAddress, len_bytes: 2),
        ghostty_link_bytes_s(ptr: nil, len_bytes: 0),
        ghostty_link_bytes_s(ptr: text.baseAddress, len_bytes: 0),
      ]
      return groups.withUnsafeBufferPointer { captures in
        CustomLinkMatch(
          ghostty_link_match_s(
            kind: GHOSTTY_ACTION_OPEN_URL_KIND_CUSTOM, rule_index: 1, text: textBytes,
            captures: captures.baseAddress, capture_count: captures.count))
      }
    }
    bytes[0] = 0

    #expect(match.ruleIndex == 1)
    #expect(match.text == "é\0!")
    #expect(match.captures == ["é", nil, ""])
    #expect(Array(match.textBytes) == [0xc3, 0xa9, 0, 0x21])
  }

  @Test func aFileZenoWroteDecidesWhatASurfaceLooksLike() throws {
    let config = try loaded([
      "background = #123456",
      "foreground = #abcdef",
      "cursor-style = bar",
      "cursor-style-blink = false",
      "font-size = 17",
      "font-family = Menlo",
      "selection-background = #414868",
      "window-padding-x = 4",
      "palette = 1=#ff0000",
      "palette = 9=#00ff00",
    ])
    defer { ghostty_config_free(config) }

    #expect(color(config, "background") == "#123456")
    #expect(color(config, "foreground") == "#abcdef")
    #expect(name(config, "cursor-style") == "bar")
    #expect(flag(config, "cursor-style-blink") == false)
    #expect(float(config, "font-size") == 17)
    #expect(palette(config, 1) == "#ff0000")
    #expect(palette(config, 9) == "#00ff00")
    #expect(ghostty_config_diagnostics_count(config) == 0)

    // Not every key can be read back: `selection-background` is a union and `window-padding-x`
    // a plain struct, and ghostty_config_get answers only for types with a C representation
    // (src/config/c_get.zig). They applied - the diagnostics count above is what says so.
    #expect(color(config, "selection-background") == nil)
    #expect(count(config, "window-padding-x") == nil)
  }

  // The translation itself, end to end: a Zeno appearance, through `ghosttyConfiguration`, into
  // the real library, read back out. Nothing here asserts the intermediate lines - what those
  // should say is libghostty's business, and pinning them would be pinning our own guess twice.

  @Test func everythingZenoCanBeAskedForReachesTheRenderer() throws {
    let config = try loaded(
      ghosttyConfiguration(
        Appearance(
          fontFamily: "Menlo", fontSize: 17,
          background: "#282c34", foreground: "#ffffff",
          cursor: "#f5e0dc", cursorText: "#1e1e2e",
          selectionBackground: "#414868", selectionForeground: "#c0caf5",
          bold: "#e5c07b",
          palette: (0..<16).map { String(format: "#%02x0000", $0) },
          cursorStyle: .bar, cursorBlink: false,
          panePadding: 4, scrollMultiplier: 2)))
    defer { ghostty_config_free(config) }

    // Zero is what covers selection-background, selection-foreground and both paddings, which
    // cannot be read back. A misspelled key or an unusable value would show up here.
    #expect(ghostty_config_diagnostics_count(config) == 0)

    #expect(float(config, "font-size") == 17)
    #expect(color(config, "background") == "#282c34")
    #expect(color(config, "foreground") == "#ffffff")
    #expect(name(config, "cursor-style") == "bar")
    #expect(flag(config, "cursor-style-blink") == false)
    #expect(palette(config, 0) == "#000000")
    #expect(palette(config, 15) == "#0f0000")

    // The other five are write-only through this API and the count above is what covers them:
    // `font-family` is a RepeatableString, and `cursor-color`, `cursor-text` and both selection
    // colours are `?TerminalColor` - a union, which has no C representation.
    for unreadable in [
      "font-family", "cursor-color", "cursor-text", "selection-background", "bold-color",
    ] {
      #expect(color(config, unreadable) == nil, "\(unreadable) became readable")
    }
  }

  @Test func theLibraryOnThisPinKnowsWhatBoldColorIs() throws {
    // The check the card asked for before building this: a key ghostty gained after
    // deps/ghostty.pin would land in the generated file and be silently ignored, and there is
    // nothing in a window that would say so. A non-zero count here is that, caught at the pin
    // rather than by somebody wondering why their bold text is the same colour it was.
    //
    // `bold-color` is a union like the selection colours, so it cannot be read back and the
    // count is the whole oracle - which is exactly the case it was designed for.
    let config = try loaded(ghosttyConfiguration(Appearance(bold: "#e5c07b")))
    defer { ghostty_config_free(config) }

    #expect(ghostty_config_diagnostics_count(config) == 0)
    #expect(ghosttyConfiguration(Appearance(bold: "#e5c07b")).contains("bold-color = #e5c07b"))
  }

  @Test func hollowIsZenosWordAndBlockHollowIsGhosttys() throws {
    // The one name that differs, and the reason the translation is a function rather than a
    // pass-through. A person writes `hollow` because that is what Zeno calls it; libghostty
    // would refuse that value, which is what the diagnostics count catches.
    let config = try loaded(ghosttyConfiguration(Appearance(cursorStyle: .hollow)))
    defer { ghostty_config_free(config) }

    #expect(ghostty_config_diagnostics_count(config) == 0)
    #expect(name(config, "cursor-style") == "block_hollow")
  }

  @Test func anAppearanceNobodyConfiguredChangesNothingAboutHowAPaneLooks() throws {
    // Somebody who wrote no appearance gets whatever the renderer would have painted anyway:
    // what the file still says is how a surface behaves, never how it looks.
    let lines = ghosttyConfiguration(Appearance())
    let config = try loaded(lines)
    defer { ghostty_config_free(config) }
    let defaults = try loaded([])
    defer { ghostty_config_free(defaults) }

    #expect(
      lines == [
        "keybind = clear", "clipboard-read = deny", "clipboard-write = deny",
        "right-click-action = context-menu", "middle-click-action = ignore",
      ])
    #expect(ghostty_config_diagnostics_count(config) == 0)
    #expect(color(config, "background") == color(defaults, "background"))
  }

  @Test func aSurfaceHasNoBindingsOfItsOwn() throws {
    // Every key a surface sees has already been given to the pane's program. A Ghostty binding
    // firing on it too - ⌘V pasting from underneath Zeno's own paste - is one keystroke acting
    // twice. Measured against the library's defaults, so this fails if `clear` stops clearing
    // rather than only if the line goes missing.
    let config = try loaded(ghosttyConfiguration(Appearance()))
    defer { ghostty_config_free(config) }
    let defaults = try loaded([])
    defer { ghostty_config_free(defaults) }

    #expect(isBound(defaults, "paste_from_clipboard"))
    #expect(!isBound(config, "paste_from_clipboard"))
  }

  @Test func aSurfaceNeverTouchesTheClipboard() throws {
    // A program's OSC 52 reaches the pane's daemon as well as its surface, and the daemon's is
    // the one Zeno applies, under Zeno's own setting. A surface that also acted would write
    // the clipboard twice, or ignore somebody who said deny.
    let config = try loaded(ghosttyConfiguration(Appearance()))
    defer { ghostty_config_free(config) }

    #expect(name(config, "clipboard-read") == "deny")
    #expect(name(config, "clipboard-write") == "deny")
  }

  @Test func aSurfaceLeavesARightClickToThePanesMenu() throws {
    // `context-menu` is the one right-click action libghostty does not report consumed, so it is
    // the only one under which AppKit asks for the pane's menu; every other action took the menu
    // away. The middle click pastes into a surface whose writes the bridge drops. Both buttons
    // still reach the pane's program through its daemon when it asked for the mouse.
    let config = try loaded(ghosttyConfiguration(Appearance()))
    defer { ghostty_config_free(config) }

    #expect(name(config, "right-click-action") == "context-menu")
    #expect(name(config, "middle-click-action") == "ignore")
  }

  @Test func theWheelScalesOnBothKindsOfDevice() throws {
    // Zeno's one number scales what the device reported, and Ghostty's defaults are one row
    // per trackpad row and three per wheel notch - so both scale, and 1 is exactly the defaults.
    // The struct cannot be read back through the C API, so the count is what says it parsed.
    for (multiplier, line) in [
      (1.0, "mouse-scroll-multiplier = precision:1,discrete:3"),
      (1.5, "mouse-scroll-multiplier = precision:1.5,discrete:4.5"),
      (0.25, "mouse-scroll-multiplier = precision:0.25,discrete:0.75"),
    ] {
      let lines = ghosttyConfiguration(Appearance(scrollMultiplier: multiplier))
      let config = try loaded(lines)
      defer { ghostty_config_free(config) }

      #expect(lines.contains(line))
      #expect(ghostty_config_diagnostics_count(config) == 0, "\(line) did not parse")
    }
    #expect(
      !ghosttyConfiguration(Appearance()).contains { $0.hasPrefix("mouse-scroll-multiplier") })
  }

  @Test func aSurfaceIsGivenTheScrollbackLimitItsDaemonKeepsTo() throws {
    for bytes: UInt64 in [0, 2_000_000, 50_000_000, 1 << 40] {
      let lines = ghosttyConfiguration(Appearance(scrollbackBytes: bytes))
      let config = try loaded(lines)
      defer { ghostty_config_free(config) }

      #expect(lines.contains("scrollback-limit-bytes = \(bytes)"))
      #expect(ghostty_config_diagnostics_count(config) == 0, "\(bytes) did not parse")
    }
    // Ghostty's own default rather than a number of Zeno's, when the core names none.
    #expect(
      !ghosttyConfiguration(Appearance()).contains { $0.hasPrefix("scrollback-limit-bytes") })
  }

  @Test func theCoresScrollbackLimitReachesTheSurfaceConfig() {
    var answer = Zeno_Appearance()
    #expect(Core.read(answer).pane.scrollbackBytes == nil)
    answer.scrollbackBytes = 0
    #expect(Core.read(answer).pane.scrollbackBytes == 0, "zero is a limit, not an absence")
    answer.scrollbackBytes = 2_000_000
    #expect(
      ghosttyConfiguration(Core.read(answer).pane).contains("scrollback-limit-bytes = 2000000"))
  }

  @Test func hidingThePointerWhileTypingIsHandedOnOnlyWhenAskedFor() throws {
    let asked = try loaded(ghosttyConfiguration(Appearance(hidePointerWhileTyping: true)))
    defer { ghostty_config_free(asked) }
    #expect(flag(asked, "mouse-hide-while-typing") == true)

    // Ghostty's own default, which is off, rather than Zeno writing one down.
    #expect(
      !ghosttyConfiguration(Appearance()).contains { $0.hasPrefix("mouse-hide-while-typing") })
  }

  @Test func surfacesNoDisplayShowsDoNotWaitForOne() throws {
    var unshown = Appearance()
    unshown.followsDisplay = false
    let config = try loaded(ghosttyConfiguration(unshown))
    defer { ghostty_config_free(config) }
    #expect(ghostty_config_diagnostics_count(config) == 0)
    #expect(flag(config, "window-vsync") == false)

    let shown = try loaded(ghosttyConfiguration(Appearance()))
    defer { ghostty_config_free(shown) }
    #expect(flag(shown, "window-vsync") == true)
  }

  @Test func aSizeSomebodyWroteAsAWholeNumberStaysOne() {
    // Cosmetic, and worth a line anyway: this file is what somebody reads when a colour does not
    // take, and `font-size = 13.0` beside a config that says `size = 13` is one more thing to
    // wonder about at that moment.
    #expect(ghosttyConfiguration(Appearance(fontSize: 13)).contains("font-size = 13"))
    #expect(ghosttyConfiguration(Appearance(fontSize: 13.5)).contains("font-size = 13.5"))
  }

  @Test func paddingIsOneNumberAndTwoAxes() {
    // One key in Zeno and two in libghostty, matching `resize_step`: which side of a pane the
    // space is on is not a distinction anybody has asked for.
    let lines = ghosttyConfiguration(Appearance(panePadding: 0))
    #expect(lines.contains("window-padding-x = 0"))
    #expect(lines.contains("window-padding-y = 0"))
  }

  @Test func aValueLibghosttyCannotParseIsADiagnosticToo() throws {
    // This is what makes a zero diagnostics count an oracle for the keys that cannot be read
    // back. If only unknown *keys* were reported, `cursor-style = wobble` would pass silently
    // and the count would prove nothing about the values.
    let config = try loaded(["cursor-style = wobble"])
    defer { ghostty_config_free(config) }

    #expect(ghostty_config_diagnostics_count(config) >= 1)
    if ghostty_config_diagnostics_count(config) >= 1 {
      let first = ghostty_config_get_diagnostic(config, 0)
      print("BAD VALUE: \(String(cString: first.message))")
    }
  }

  @Test func nothingOnDiskIsNotAFailure() throws {
    // The case where a person named no appearance at all, which has to leave libghostty's own
    // defaults in place rather than producing an unusable config.
    let config = try loaded([])
    defer { ghostty_config_free(config) }
    #expect(color(config, "background") != nil)
    #expect(ghostty_config_diagnostics_count(config) == 0)
  }

  @Test func aKeyLibghosttyDoesNotKnowIsADiagnosticRatherThanAFailure() throws {
    let config = try loaded(["background = #123456", "not-a-ghostty-key = 1"])
    defer { ghostty_config_free(config) }

    #expect(ghostty_config_diagnostics_count(config) >= 1)
    if ghostty_config_diagnostics_count(config) >= 1 {
      let first = ghostty_config_get_diagnostic(config, 0)
      print("DIAGNOSTIC: \(String(cString: first.message))")
    }
    // Everything else still applied, which is what makes a diagnostic worth logging rather than
    // treating as fatal.
    #expect(color(config, "background") == "#123456")
  }

  @Test func aSecondFileReplacesTheFirst() throws {
    // What a reload is: a fresh handle read from a fresh file, handed to ghostty_app_update_config.
    let first = try loaded(["background = #111111"])
    defer { ghostty_config_free(first) }
    let second = try loaded(["background = #222222"])
    defer { ghostty_config_free(second) }

    #expect(color(first, "background") == "#111111")
    #expect(color(second, "background") == "#222222")
  }

  @Test func theTerminalsColorsAreReadBackWhetherOrNotTheFileSetThem() throws {
    let set = try loaded(
      ghosttyConfiguration(Appearance(background: "#112233", foreground: "#ddeeff")))
    defer { ghostty_config_free(set) }
    #expect(
      terminalColors(of: set) == TerminalColors(background: "#112233", foreground: "#ddeeff"))

    // A file that sets neither is the owner's, and what a header is drawn from then is
    // libghostty's own default - not nothing.
    let bare = try loaded(ghosttyConfiguration(Appearance()))
    defer { ghostty_config_free(bare) }
    #expect(
      terminalColors(of: bare) == TerminalColors(background: "#282c34", foreground: "#ffffff"))
  }

  @Test func hueNamesReadTheEffectiveANSIPalette() throws {
    let config = try loaded(["palette = 1=#112233", "palette = 6=#445566"])
    defer { ghostty_config_free(config) }
    #expect(
      terminalHues(of: config)
        == ["#112233", "#b5bd68", "#f0c674", "#81a2be", "#b294bb", "#445566"])
  }

  @Test func personalColorConformance() throws {
    let conformance = try Conformance.load("personal-colors.json")
    let ansi = (0..<16).map { String(format: "#%02x0000", $0) }
    let config = try loaded(ansi.enumerated().map { "palette = \($0.offset)=\($0.element)" })
    defer { ghostty_config_free(config) }

    var terminal = PaneAppearance.defaultTerminal
    terminal.hues = terminalHues(of: config).compactMap { RGB(hex: $0) }
    let palette = ChromePalette.make(terminal: terminal, agents: [:])

    let names = conformance.cases.filter { $0.expect.ansiIndex != nil }.map(\.given)
    #expect(ChromePalette.personalHueNames == names, "named colors in personal-colors.json")
    for test in conformance.cases {
      try #require(!test.why.isEmpty, "personal-colors.json: \(test.name) needs a reason")
      let expected: String?
      if let index = test.expect.ansiIndex {
        try #require(ansi.indices.contains(index), "invalid ANSI slot in \(test.name)")
        expected = ansi[index]
      } else {
        expected = test.expect.hex
      }
      #expect(
        palette.personalHue(test.given)?.hex == expected,
        "personal-colors.json: \(test.name). \(test.why) Input: \(test.given.debugDescription)")
    }
  }
}

private struct Conformance: Decodable {
  struct Case: Decodable {
    struct Expected: Decodable {
      let ansiIndex: Int?
      let hex: String?
    }

    let name: String
    let why: String
    let given: String
    let expect: Expected
  }

  let cases: [Case]

  static func load(_ file: String) throws -> Self {
    let path = URL(fileURLWithPath: #filePath)
      .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
      .appendingPathComponent("corpus/conformance").appendingPathComponent(file)
    let suite = try JSONDecoder().decode(Self.self, from: Data(contentsOf: path))
    try #require(!suite.cases.isEmpty, "\(file) has no cases")
    return suite
  }
}

// Readers for the C API's several shapes. `ghostty_config_get` writes through a void pointer whose
// type is decided by the key, so a mismatch reads garbage rather than failing (an f32 read as an
// f64 comes back as -1.0000002441229299, which is how this list got written).

private func float(_ config: ghostty_config_t, _ key: String) -> Float? {
  var out: Float = -1
  let got = key.withCString { ghostty_config_get(config, &out, $0, UInt(strlen($0))) }
  return got ? out : nil
}

private func count(_ config: ghostty_config_t, _ key: String) -> UInt32? {
  var out: UInt32 = 0
  let got = key.withCString { ghostty_config_get(config, &out, $0, UInt(strlen($0))) }
  return got ? out : nil
}

private func flag(_ config: ghostty_config_t, _ key: String) -> Bool? {
  var out = false
  let got = key.withCString { ghostty_config_get(config, &out, $0, UInt(strlen($0))) }
  return got ? out : nil
}

private func name(_ config: ghostty_config_t, _ key: String) -> String? {
  var out: UnsafePointer<CChar>?
  let got = key.withCString { ghostty_config_get(config, &out, $0, UInt(strlen($0))) }
  guard got, let out else { return nil }
  return String(cString: out)
}

private func color(_ config: ghostty_config_t, _ key: String) -> String? {
  var out = ghostty_config_color_s()
  let got = key.withCString { ghostty_config_get(config, &out, $0, UInt(strlen($0))) }
  return got ? String(format: "#%02x%02x%02x", out.r, out.g, out.b) : nil
}

/// Whether any key triggers an action. An action with none answers an empty trigger: a physical
/// key that is unidentified, with no modifiers.
private func isBound(_ config: ghostty_config_t, _ action: String) -> Bool {
  let trigger = action.withCString { ghostty_config_trigger(config, $0, UInt(strlen($0))) }
  return trigger.tag != GHOSTTY_TRIGGER_PHYSICAL || trigger.key.physical != GHOSTTY_KEY_UNIDENTIFIED
    || trigger.mods != GHOSTTY_MODS_NONE
}

private func palette(_ config: ghostty_config_t, _ index: Int) -> String? {
  var out = ghostty_config_palette_s()
  let got = "palette".withCString { ghostty_config_get(config, &out, $0, UInt(strlen($0))) }
  guard got else { return nil }
  let entry = withUnsafeBytes(of: out.colors) { raw in
    raw.bindMemory(to: ghostty_config_color_s.self)[index]
  }
  return String(format: "#%02x%02x%02x", entry.r, entry.g, entry.b)
}
