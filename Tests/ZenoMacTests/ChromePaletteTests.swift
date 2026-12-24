import AppKit
import Testing

@testable import ZenoMac

// The redesign's colors are computed, so what can go wrong is a computed color that cannot be
// read on somebody's theme. Each case here runs the one pure function against a theme and checks
// the floor for every text and surface it can pair, rather than eyeballing a screenshot of the
// two themes that happened to be to hand.

@Suite("the chrome palette keeps its text readable on any theme")
struct ChromePaletteTests {
  private func rgb(_ hex: String) -> RGB { RGB(hex: hex)! }

  private struct Theme {
    let name: String
    let terminal: ChromePalette.Terminal
  }

  /// A dark theme, a light one whose foreground is only just readable on its own background
  /// (Solarized light's is about 4:1), and the renderer's own default.
  private var themes: [Theme] {
    [
      Theme(
        name: "dark",
        terminal: .init(background: rgb("#1e1e2e"), foreground: rgb("#cdd6f4"))),
      Theme(
        name: "light",
        terminal: .init(background: rgb("#fdf6e3"), foreground: rgb("#657b83"))),
      Theme(name: "renderer default", terminal: PaneAppearance.defaultTerminal),
      oneDarkPro, catppuccinLatte,
    ]
  }

  /// Two themes people run, with their own six hues, so the personal colors are checked against
  /// the palettes they are actually drawn from rather than only against the renderer's default.
  private var oneDarkPro: Theme {
    Theme(
      name: "OneDark Pro",
      terminal: .init(
        background: rgb("#282c34"), foreground: rgb("#abb2bf"),
        hues: ["#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2"].map(rgb)))
  }

  private var catppuccinLatte: Theme {
    Theme(
      name: "catppuccin-latte",
      terminal: .init(
        background: rgb("#eff1f5"), foreground: rgb("#4c4f69"),
        hues: ["#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb", "#179299"].map(rgb)))
  }

  /// How much of its color a fill carries: the spread between its strongest and weakest
  /// component, which is zero for a gray.
  private func chroma(_ color: RGB) -> Double {
    max(color.red, color.green, color.blue) - min(color.red, color.green, color.blue)
  }

  /// AppKit supplies different fallback agent colors in light and dark appearances.
  private var statePalettes: [(name: String, agents: [String: RGB])] {
    [
      (
        "dark state colors",
        [
          "working": rgb("#4cc3e8"), "blocked": rgb("#ff9f0a"), "stuck": rgb("#ff5fae"),
          "waiting": rgb("#a5a3ff"), "done": rgb("#3dd16b"), "idle": rgb("#9497a1"),
          "unknown": rgb("#9497a1"),
        ]
      ),
      (
        "light state colors",
        [
          "working": rgb("#0b8fbf"), "blocked": rgb("#ef8100"), "stuck": rgb("#d6337f"),
          "waiting": rgb("#5b57d1"), "done": rgb("#1fa34a"), "idle": rgb("#8a8e96"),
          "unknown": rgb("#8a8e96"),
        ]
      ),
    ]
  }

  @Test(
    "every text on every surface it can sit on reaches 4.5:1, for every theme beside every list")
  func contrastFloor() {
    var checked = 0
    for theme in themes {
      for list in statePalettes {
        let palette = ChromePalette.make(
          terminal: theme.terminal, agents: list.agents)
        for (surfaceName, surface) in [
          ("list", palette.list), ("header", palette.header), ("pane", palette.pane),
        ] {
          let context = "\(theme.name) terminal, \(list.name), \(surfaceName)"
          let floor = ChromePalette.minimumContrast
          for (name, text) in [("text", surface.text), ("dim text", surface.dimText)] {
            for (under, behind) in [("background", surface.background), ("raised", surface.raised)]
            {
              #expect(
                text.contrast(with: behind) >= floor, "\(name) on \(under): \(context)")
              checked += 1
            }
          }
          for state in ChromePalette.states {
            let word = surface.stateText[state]!
            for (under, behind) in [
              ("background", surface.background), ("raised", surface.raised),
              ("its tint", surface.tint[state]!),
            ] {
              #expect(
                word.contrast(with: behind) >= floor, "\(state) word on \(under): \(context)")
              checked += 1
            }
          }
          #expect(
            surface.keycapText.contrast(with: surface.keycapFill) >= floor,
            "keycap digit: \(context)")
          checked += 1
          for (under, behind) in [
            ("background", surface.background), ("raised", surface.raised),
            ("its tint", surface.accentTint),
          ] {
            #expect(
              surface.accentText.contrast(with: behind) >= floor, "accent on \(under): \(context)")
            checked += 1
          }
        }
      }
    }
    #expect(checked > 100, "so few pairs were checked that a loop must have run empty")
  }

  @Test("named personal colors follow the terminal palette and exact hex values keep their hue")
  func personalHues() {
    let terminal = PaneAppearance.defaultTerminal
    let standard = ChromePalette.make(terminal: terminal, agents: [:])
    var changed = terminal
    changed.hues = [rgb("#117799")] + PaneAppearance.defaultHues.dropFirst()
    let rethemed = ChromePalette.make(terminal: changed, agents: [:])
    #expect(standard.personalHue("red") == rgb("#cc6666"))
    #expect(rethemed.personalHue("red") == rgb("#117799"))
    #expect(rethemed.personalHue("cyan") == standard.personalHue("cyan"))
    #expect(standard.personalHue("#117799") == rethemed.personalHue("red"))
    for invalid in ["", "none", "orange", "Red", "117799", "#ABCDEF", "#+17799", "#123"] {
      #expect(standard.personalHue(invalid) == nil)
    }
  }

  @Test("bands and chips keep their text readable on light, dark and default themes")
  func personalColorContrast() {
    for theme in themes {
      for list in statePalettes {
        let palette = ChromePalette.make(
          terminal: theme.terminal, agents: list.agents)
        for hue in [RGB.black, .white, rgb("#ab38ef"), palette.list.background] {
          for onScreen in [false, true] {
            let band = palette.tabBand(hue: hue, onScreen: onScreen)
            #expect(band.text.contrast(with: band.background) >= ChromePalette.minimumContrast)
            for tint in [nil, palette.list.tint["blocked"], palette.list.tint["stuck"]] {
              for keyboard in [false, true] {
                let surface = palette.listRowBackground(
                  raised: onScreen, tint: tint, keyboard: keyboard)
                let chip = palette.callsignChip(hue: hue, on: surface, text: palette.list.text)
                #expect(chip.background != surface)
                #expect(chip.text.contrast(with: chip.background) >= ChromePalette.minimumContrast)
              }
            }
          }
          for surface in [
            palette.header.background, palette.header.tint["blocked"]!,
            palette.header.tint["stuck"]!,
          ] {
            let chip = palette.callsignChip(hue: hue, on: surface, text: palette.header.text)
            #expect(chip.background != surface)
            #expect(chip.text.contrast(with: chip.background) >= ChromePalette.minimumContrast)
          }
        }
      }
    }
  }

  @Test("bands and chips carry their color strongly on a dark and a light theme")
  func personalColorsAreVivid() {
    var checked = 0
    for (theme, list) in [(oneDarkPro, statePalettes[0]), (catppuccinLatte, statePalettes[1])] {
      let palette = ChromePalette.make(
        terminal: theme.terminal, agents: list.agents)
      for name in ChromePalette.personalHueNames {
        let hue = palette.personalHue(name)!
        let context = "\(name) on \(theme.name) beside the \(list.name)"
        for onScreen in [false, true] {
          let surface = onScreen ? palette.list.raised : palette.list.background
          let band = palette.tabBand(hue: hue, onScreen: onScreen)
          let chip = palette.callsignChip(hue: hue, on: surface, text: palette.list.text)
          // The share of the hue's own chroma each keeps. Before, at a sixth and a quarter of
          // the way to the hue, a band kept about a sixth and read as gray.
          #expect(chroma(band.background) >= 0.3 * chroma(hue), "band: \(context)")
          #expect(chroma(chip.background) >= 0.5 * chroma(hue), "chip: \(context)")
          #expect(
            band.text.contrast(with: band.background) >= ChromePalette.minimumContrast,
            "band text: \(context)")
          #expect(
            chip.text.contrast(with: chip.background) >= ChromePalette.minimumContrast,
            "chip text: \(context)")
          checked += 1
        }
        let outline = palette.tabOutline(hue: hue)
        #expect(chroma(outline) >= 0.5 * chroma(hue), "outline: \(context)")
      }
    }
    #expect(checked == 24)
  }

  @Test("a canvas's code colors read on the page, a code block and their own diff line")
  func codeColorsAreReadable() {
    var checked = 0
    for theme in themes {
      for list in statePalettes {
        let palette = ChromePalette.make(
          terminal: theme.terminal, agents: list.agents)
        let colors = palette.codeColors()
        #expect(Set(colors.keys) == Set(ChromePalette.personalHueNames))
        // The shares markdown.css mixes: 8% of the text into a code block, 14% of a diff line's
        // hue into that block.
        let block = palette.pane.background.mixed(toward: palette.pane.text, 0.08)
        for (name, worked) in colors {
          // As the page receives it.
          let color = RGB(hex: worked.hex)!
          for (under, surface) in [
            ("page", palette.pane.background), ("code block", block),
            ("its diff line", block.mixed(toward: color, 0.14)),
          ] {
            #expect(
              color.contrast(with: surface) >= ChromePalette.minimumContrast,
              "\(name) on the \(under), \(theme.name)")
            checked += 1
          }
        }
      }
    }
    #expect(checked > 100, "so few pairs were checked that a loop must have run empty")
  }

  @Test("a decoration's own color follows the theme, keeps an exact hex, and reads on every row")
  @MainActor func decorationColors() {
    func decoration(_ color: String, tone: Zeno_PaneDecoration.Tone = .neutral)
      -> Zeno_PaneDecoration
    {
      .with {
        $0.text = "opus·XH"
        $0.color = color
        $0.tone = tone
      }
    }
    var checked = 0
    for theme in themes {
      for list in statePalettes {
        let chrome = ChromePalette.make(
          terminal: theme.terminal, agents: list.agents)
        var rows: [(surface: RGB, text: RGB)] = []
        for tint in [nil, chrome.list.tint["blocked"], chrome.list.tint["stuck"]] {
          for raised in [false, true] {
            for keyboard in [false, true] {
              let surface = chrome.listRowBackground(raised: raised, tint: tint, keyboard: keyboard)
              rows.append((surface, chrome.list.dimText))
            }
          }
        }
        rows.append((chrome.header.background, chrome.header.dimText))
        for name in ChromePalette.personalHueNames + ["#d97757", "#10b981", "#38bdf8", "#ffffff"] {
          for row in rows {
            let drawn = RGB(
              decoration(name).legibleColor(row.text.color, on: row.surface, chrome: chrome))
            #expect(
              drawn.contrast(with: row.surface) >= ChromePalette.minimumContrast - 0.05,
              "\(name) on \(row.surface.hex), \(theme.name) beside \(list.name)")
            checked += 1
          }
        }
      }
    }
    #expect(checked > 100, "so few pairs were checked that a loop must have run empty")

    let terminal = PaneAppearance.defaultTerminal
    let list = statePalettes[0]
    let standard = ChromePalette.make(
      terminal: terminal, agents: list.agents)
    var changed = terminal
    changed.hues = [rgb("#117799")] + PaneAppearance.defaultHues.dropFirst()
    let rethemed = ChromePalette.make(terminal: changed, agents: list.agents)
    let surface = standard.list.background
    let text = standard.list.dimText.color
    func drawn(_ decoration: Zeno_PaneDecoration, _ chrome: ChromePalette) -> String {
      RGB(decoration.legibleColor(text, on: surface, chrome: chrome)).hex
    }
    #expect(drawn(decoration("red"), rethemed) == drawn(decoration("#117799"), standard))
    #expect(drawn(decoration("red"), rethemed) != drawn(decoration("red"), standard))
    #expect(
      drawn(decoration("orange", tone: .warn), standard)
        == drawn(decoration("", tone: .warn), standard),
      "a color the shell cannot name falls back to the tone")
    #expect(decoration("#d97757").legibleColor(text, on: nil, chrome: standard) == text)
  }

  @Test("an inline code span's tint keeps its text readable on every surface a message is on")
  func codeSpanTintKeepsContrast() {
    // A mid-gray theme with a much lighter raised panel and a white accent, where no one ink
    // reads on every surface at the usual wash.
    var gray = ChromePalette.Overrides()
    gray.surface.raised = rgb("#737373")
    gray.surface.accent = rgb("#ffffff")
    let grayTerminal = ChromePalette.Terminal(
      background: rgb("#4f4f4f"), foreground: rgb("#ffffff"))
    let palettes =
      themes.map { ($0.name, ChromePalette.make(terminal: $0.terminal, agents: [:])) }
      + [("gray", ChromePalette.make(terminal: grayTerminal, agents: [:], overrides: gray))]
    for (name, palette) in palettes {
      let look = PaneLook(surface: palette.pane)
      for increased in [false, true] {
        let span = look.codeSpanColors(increasedContrast: increased)
        #expect(span.chips.count == 3)
        for chip in span.chips {
          #expect(
            span.text.contrast(with: chip) >= ChromePalette.minimumContrast,
            "\(name), increased contrast \(increased)")
        }
      }
    }
  }

  @Test("a progress bar's fill reads against its row and its track, failed or not")
  func progressBarContrast() {
    for theme in themes {
      let palette = ChromePalette.make(terminal: theme.terminal, agents: [:])
      for surface in [palette.list, palette.header] {
        let rows = [
          surface.background,
          palette.listRowBackground(raised: false, tint: nil, keyboard: true),
          palette.listRowBackground(raised: true, tint: nil, keyboard: false),
        ]
        for row in rows {
          for color in [surface.accent, rgb("#ff3b30"), rgb("#ff453a")] {
            let bar = ChromePalette.progressBar(color, text: surface.text, on: row)
            #expect(
              bar.fill.contrast(againstAll: [row, bar.track]) >= ChromePalette.markContrast,
              "\(theme.name), \(color.hex) on \(row.hex)")
          }
        }
      }
    }
  }

  @Test("text that reads on a row's progress wash reads on the rest of its card")
  func progressWashContrast() {
    for theme in themes {
      let palette = ChromePalette.make(terminal: theme.terminal, agents: [:])
      let surface = palette.list
      let cards =
        [
          palette.listRowBackground(raised: false, tint: nil, keyboard: false),
          palette.listRowBackground(raised: true, tint: nil, keyboard: true),
        ]
        + surface.tint.values.map {
          palette.listRowBackground(raised: true, tint: $0, keyboard: false)
        }
      for card in cards {
        for color in [surface.accent, rgb("#ff3b30"), rgb("#ff453a")] {
          let wash = ChromePalette.progressWash(color, text: surface.text, on: card)
          #expect(wash.background != card)
          for wanted in [surface.text, surface.dimText] + surface.stateText.values {
            let drawn = wanted.pushed(
              toward: surface.text, until: ChromePalette.minimumContrast, on: [wash.background])
            #expect(
              drawn.contrast(againstAll: [card, wash.background])
                >= ChromePalette.minimumContrast,
              "\(theme.name), \(wanted.hex) on \(wash.background.hex), a card of \(card.hex)")
          }
        }
      }
    }
  }

  @Test("a tint is the state's color mixed into the surface, so repainting the state repaints it")
  func tintFollowsTheAgentColor() {
    let list = statePalettes[0]
    func tint(blocked: String) -> RGB {
      var agents = list.agents
      agents["blocked"] = rgb(blocked)
      return ChromePalette.make(terminal: themes[0].terminal, agents: agents)
        .list.tint["blocked"]!
    }
    let orange = tint(blocked: "#ff9f0a")
    let green = tint(blocked: "#00ff00")

    #expect(orange != green)
    #expect(orange.red > orange.blue, "an orange tint is warm")
    #expect(green.green > green.red, "a green one is not")
    // Still the surface, mostly: a tint behind text, not a fill.
    #expect(orange.contrast(with: themes[0].terminal.background) < 1.5)
  }

  @Test("the sidebar background is the default for the pane header across themes")
  func theHeaderMatchesTheSidebar() {
    for (theme, background) in [(oneDarkPro, "#21252b"), (catppuccinLatte, "#e6e9ef")] {
      let palette = ChromePalette.make(
        terminal: theme.terminal, agents: statePalettes[0].agents,
        overrides: .init(sidebar: .init(background: rgb(background))))
      #expect(palette.header.background == palette.list.background)
      #expect(palette.header.background.hex == background)
    }
  }

  @Test("the pane surface is the terminal's own colors, and the tint is the accent in them")
  func paneIsTheTerminal() {
    for theme in themes {
      let palette = ChromePalette.make(
        terminal: theme.terminal, agents: statePalettes[0].agents)
      #expect(palette.pane.background == theme.terminal.background, "\(theme.name)")
      #expect(palette.pane.accentTint != palette.pane.background, "\(theme.name)")
      #expect(
        palette.pane.accentTint.contrast(with: palette.pane.background) < 1.5,
        "\(theme.name): a tint behind text, not a fill")
    }
  }

  @Test("body text reads on the accent's tint too, where a message to the person is drawn")
  func textOnTheAccentTint() {
    let themes =
      self.themes.map { $0.terminal } + [
        .init(background: rgb("#101010"), foreground: rgb("#808080"))
      ]
    for terminal in themes {
      for list in statePalettes {
        let palette = ChromePalette.make(
          terminal: terminal, agents: list.agents)
        for surface in [palette.list, palette.header, palette.pane] {
          for text in [surface.text, surface.dimText] {
            #expect(
              text.contrast(with: surface.accentTint) >= ChromePalette.minimumContrast,
              "\(terminal.background.hex) on \(terminal.foreground.hex)")
          }
        }
      }
    }
  }

  @Test("text whose own foreground cannot be read goes to black or white instead")
  func unreadableForegroundFallsBack() {
    let murky = ChromePalette.Terminal(background: rgb("#808080"), foreground: rgb("#888888"))
    let palette = ChromePalette.make(
      terminal: murky, agents: statePalettes[0].agents)

    #expect(palette.header.text.contrast(with: palette.header.background) >= 4.5)
    #expect(palette.header.dimText.contrast(with: palette.header.background) >= 4.5)
  }

  @Test("a mid-gray background keeps its raised panel readable too")
  func midGrayRaisedPanel() {
    let gray = ChromePalette.Terminal(background: rgb("#666666"), foreground: rgb("#ffffff"))
    let palette = ChromePalette.make(
      terminal: gray, agents: statePalettes[0].agents)

    for surface in [palette.header, palette.list] {
      for text in [surface.text, surface.dimText] {
        #expect(text.contrast(with: surface.background) >= 4.5)
        #expect(text.contrast(with: surface.raised) >= 4.5)
      }
    }
  }

  @Test("hex round-trips and contrast spans 1 to 21")
  func arithmetic() {
    #expect(rgb("#3dd16b").hex == "#3dd16b")
    #expect(RGB(hex: "3dd16b") != nil)
    #expect(RGB(hex: "#12345") == nil)
    #expect(RGB(hex: nil) == nil)
    #expect(abs(RGB.black.contrast(with: .white) - 21) < 0.001)
    #expect(abs(RGB.white.contrast(with: .white) - 1) < 0.001)
  }

  @MainActor
  @Test("the terminal's colors are the file's when it set them")
  func terminalFromTheFile() {
    defer { PaneAppearance.adopt(chrome: .none) }
    PaneAppearance.adopt(
      chrome: .none,
      pane: .init(background: "#112233", foreground: "#ddeeff"))

    #expect(PaneAppearance.terminal.background.hex == "#112233")
    #expect(PaneAppearance.terminal.foreground.hex == "#ddeeff")
  }

  @MainActor
  @Test("a palette is held until the colors change, and worked out again after")
  func paletteIsHeldUntilAdopt() {
    defer { PaneAppearance.adopt(chrome: .none) }
    let dark = NSAppearance(named: .darkAqua)!
    PaneAppearance.adopt(chrome: .none, pane: .init(background: "#101010", foreground: "#f0f0f0"))
    let before = ChromePalette.current(for: dark)

    PaneAppearance.adopt(chrome: .none, pane: .init(background: "#202080", foreground: "#f0f0f0"))
    let after = ChromePalette.current(for: dark)

    #expect(before.header.background != after.header.background)
    #expect(after.list.background.hex == "#202080")
  }

  @MainActor
  @Test("the shell adopts theme colors and clears overrides on reload")
  func adoptsTheme() {
    defer { adoptChrome(Core.read(Zeno_Appearance())) }
    let dark = NSAppearance(named: .darkAqua)!
    var message = Zeno_Appearance()
    message.background = "#123456"
    message.foreground = "#ffffff"
    message.headerColors.background = "#103254"
    message.surfaceColors.dimText = "#ddeeff"
    adoptChrome(Core.read(message))

    let themed = ChromePalette.current(for: dark)
    #expect(themed.list.background.hex == "#123456")
    #expect(themed.header.background.hex == "#103254")
    #expect(themed.pane.dimText.hex == "#ddeeff")
    #expect(PaneAppearance.terminal.background.hex == "#123456")

    adoptChrome(Core.read(Zeno_Appearance()))
    let cleared = ChromePalette.current(for: dark)
    #expect(cleared.header.background != themed.header.background)
    #expect(cleared.list.background == PaneAppearance.terminal.background)
  }

  @Test("overrides keep their colors where the text can still be read")
  func overriddenContrast() {
    let terminal = themes[0].terminal
    let palette = ChromePalette.make(
      terminal: terminal, agents: statePalettes[0].agents,
      overrides: .init(
        sidebar: .init(
          background: rgb("#333333"), raised: rgb("#cccccc"), text: .white, dimText: .black),
        header: .init(
          background: rgb("#111111"), raised: rgb("#222222"), text: .white,
          dimText: rgb("#bbbbbb"), accent: rgb("#f0b688"))))
    #expect(palette.header.raised.hex == "#222222")
    #expect(palette.header.accentText.hex == "#f0b688")
    #expect(palette.header.dimText.hex == "#bbbbbb")
    #expect(palette.list.background.hex == "#333333")
    #expect(palette.list.raised.hex != "#cccccc")
    for text in [palette.list.text, palette.list.dimText] {
      for background in [palette.list.background, palette.list.raised] + palette.list.tint.values {
        #expect(text.contrast(with: background) >= ChromePalette.minimumContrast)
      }
    }
  }

  @Test("black and white fills can keep their colors with a gray foreground")
  func contrastingFills() {
    let palette = ChromePalette.make(
      terminal: themes[0].terminal, agents: [:],
      overrides: .init(sidebar: .init(background: .black, raised: .white, text: .white)))
    #expect(palette.list.background == .black)
    #expect(palette.list.raised == .white)
    #expect(palette.list.text.contrast(with: .black) >= ChromePalette.minimumContrast)
    #expect(palette.list.text.contrast(with: .white) >= ChromePalette.minimumContrast)
  }

  @Test("the keyboard highlight keeps text readable on a near-threshold fill")
  func keyboardHighlightContrast() {
    let gray = rgb("#777777")
    let palette = ChromePalette.make(
      terminal: themes[0].terminal, agents: [:],
      overrides: .init(
        sidebar: .init(background: gray, raised: gray, text: .black, accent: .black)))
    let highlighted = palette.listRowBackground(raised: true, tint: nil, keyboard: true)
    #expect(highlighted != gray)
    #expect(palette.list.text.contrast(with: highlighted) >= ChromePalette.minimumContrast)
  }
}
