import AppKit
import ZenoRenderer

/// A color as three sRGB components from 0 to 1.
///
/// The palette below is arithmetic on colors - mixing them and measuring contrast between them -
/// and that wants plain numbers rather than `NSColor`, whose dynamic colors have no components
/// until somebody says which appearance to resolve them in.
public struct RGB: Equatable, Sendable {
  public var red: Double
  public var green: Double
  public var blue: Double

  public init(red: Double, green: Double, blue: Double) {
    self.red = red
    self.green = green
    self.blue = blue
  }

  /// `#rrggbb`, as the core and libghostty spell a color. Nil for anything else.
  public init?(hex: String?) {
    guard let hex else { return nil }
    let digits = hex.hasPrefix("#") ? String(hex.dropFirst()) : hex
    guard digits.count == 6, let value = UInt32(digits, radix: 16) else { return nil }
    self.init(
      red: Double((value >> 16) & 0xff) / 255, green: Double((value >> 8) & 0xff) / 255,
      blue: Double(value & 0xff) / 255)
  }

  public static let black = RGB(red: 0, green: 0, blue: 0)
  public static let white = RGB(red: 1, green: 1, blue: 1)

  public var hex: String {
    let byte = { (component: Double) in Int((min(max(component, 0), 1) * 255).rounded()) }
    return String(format: "#%02x%02x%02x", byte(red), byte(green), byte(blue))
  }

  /// This color `amount` of the way toward `other`: 0 is this one, 1 is the other.
  public func mixed(toward other: RGB, _ amount: Double) -> RGB {
    RGB(
      red: red + (other.red - red) * amount, green: green + (other.green - green) * amount,
      blue: blue + (other.blue - blue) * amount)
  }

  /// WCAG's relative luminance.
  public var luminance: Double {
    let linear = { (component: Double) in
      component <= 0.04045 ? component / 12.92 : pow((component + 0.055) / 1.055, 2.4)
    }
    return 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
  }

  /// WCAG's contrast ratio between two colors, from 1 to 21.
  public func contrast(with other: RGB) -> Double {
    let (high, low) = (max(luminance, other.luminance), min(luminance, other.luminance))
    return (high + 0.05) / (low + 0.05)
  }

  /// The least contrast this color has with any of `surfaces`.
  func contrast(againstAll surfaces: [RGB]) -> Double {
    surfaces.map { contrast(with: $0) }.min() ?? 21
  }

  /// This color moved toward `target` until it reaches `minimum` contrast against every one of
  /// `surfaces`, or all the way to `target` if it never does.
  ///
  /// When `target` itself falls short - a terminal whose foreground is close to its background -
  /// the move goes toward whichever of black and white contrasts more instead, since text that
  /// cannot be read is worse than text that is not the terminal's color.
  func pushed(toward target: RGB, until minimum: Double, on surfaces: [RGB]) -> RGB {
    var goal = target
    if goal.contrast(againstAll: surfaces) < minimum {
      goal =
        RGB.black.contrast(againstAll: surfaces) >= RGB.white.contrast(againstAll: surfaces)
        ? .black : .white
    }
    var amount = 0.0
    var color = self
    while color.contrast(againstAll: surfaces) < minimum, amount < 1 {
      amount = min(amount + 0.02, 1)
      color = mixed(toward: goal, amount)
    }
    return color
  }
}

/// Resolves theme colors and keeps text readable on the backgrounds where it appears.
public struct ChromePalette: Equatable, Sendable {
  /// WCAG's floor for body text.
  public static let minimumContrast = 4.5
  /// WCAG's floor for a mark that is not text, such as a progress bar's fill against its row.
  public static let markContrast = 3.0
  /// How far a progress bar's unfilled track is mixed from its row toward the row's text.
  static let progressTrackAmount = 0.16

  /// A progress bar's unfilled track on `background`, and its fill: `color` pushed toward `text`
  /// until it reaches `markContrast` against both the row and the track beside it.
  static func progressBar(_ color: RGB, text: RGB, on background: RGB) -> (track: RGB, fill: RGB) {
    let track = background.mixed(toward: text, progressTrackAmount)
    return (track, color.pushed(toward: text, until: markContrast, on: [background, track]))
  }

  /// How opaque the wash is that fills an agent's row as far as its progress.
  static let progressWashAmount = 0.22

  /// The color of the wash that shows progress on a row's `card`, in the same color as a
  /// progress bar there, and what the card looks like under it.
  static func progressWash(_ color: RGB, text: RGB, on card: RGB) -> (fill: RGB, background: RGB) {
    let fill = progressBar(color, text: text, on: card).fill
    return (fill, card.mixed(toward: fill, progressWashAmount))
  }

  /// How far a tint is mixed from its surface toward the state's color.
  static let tintAmount = 0.14
  /// How far a raised panel and a header sit from the surface they stand on, toward its text.
  static let raisedAmount = 0.06
  static let keycapFillAmount = 0.08
  static let keycapEdgeAmount = 0.26
  static let keyboardHighlightOpacity = 0.22
  /// How far a pane header's hover fill moves from the header's color toward its text, and how
  /// far its hairline edge does.
  static let headerHoverAmount = 0.10
  static let headerHoverEdgeAmount = 0.22

  /// The terminal's colors, as the config file or libghostty's default has them.
  public struct Terminal: Equatable, Sendable {
    public var background: RGB
    public var foreground: RGB
    public var hues: [RGB]

    public init(background: RGB, foreground: RGB, hues: [RGB] = []) {
      self.background = background
      self.foreground = foreground
      self.hues = hues
    }
  }

  /// The states a pane is painted in with a tint or a colored word, by the backend's own
  /// spelling. `crashed` is the one with no agent in it, and no color of its own in the config.
  public static let states = [
    "working", "blocked", "stuck", "waiting", "done", "idle", "unknown", "crashed",
  ]

  struct SurfaceOverrides: Equatable, Sendable {
    var background: RGB?
    var raised: RGB?
    var text: RGB?
    var dimText: RGB?
    var accent: RGB?
  }

  struct Overrides: Equatable, Sendable {
    var sidebar = SurfaceOverrides()
    var header = SurfaceOverrides()
    var surface = SurfaceOverrides()
  }

  /// What is drawn on one background: the agent list's, or a pane header's.
  public struct Surface: Equatable, Sendable {
    public var background: RGB
    /// A panel standing a little above `background`: the tab on screen, in the list.
    public var raised: RGB
    public var text: RGB
    /// Secondary text, at the same contrast floor.
    public var dimText: RGB
    /// The background of something marked with a state: `background` with the state's color in it.
    public var tint: [String: RGB]
    /// A state's word or glyph as text, readable on `background`, `raised` and its own `tint`.
    public var stateText: [String: RGB]
    public var keycapFill: RGB
    public var keycapEdge: RGB
    public var keycapText: RGB
    public var accent: RGB
    /// The accent mixed into `background`: what a message to the person sits on.
    public var accentTint: RGB
    /// The accent as text or a bar, readable on `background`, `raised` and `accentTint`.
    public var accentText: RGB

    func stateTint(over background: RGB, color: RGB) -> RGB {
      ChromePalette.readableFill(
        background.mixed(toward: color, ChromePalette.tintAmount), over: background, behind: text)
    }
  }

  public var list: Surface
  public var header: Surface
  /// The pane area: what the group conversation and the message banner are drawn on.
  public var pane: Surface
  private var hues: [RGB]

  static let personalHueNames = ["red", "green", "yellow", "blue", "magenta", "cyan"]

  struct PersonalFill: Equatable {
    let background: RGB
    let text: RGB
  }

  func personalHue(_ color: String) -> RGB? {
    if let index = Self.personalHueNames.firstIndex(of: color) {
      return hues[index]
    }
    guard color.utf8.count == 7, color.hasPrefix("#"),
      color.utf8.dropFirst().allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
    else { return nil }
    return RGB(hex: color)
  }

  /// How far a tab's band, a pane's callsign chip and a tab's outline are mixed from the surface
  /// under them toward the color a person chose. Strong enough to read as that color rather than
  /// as a tinted gray; `personalFill` keeps the text readable by choosing it, not by weakening the
  /// fill.
  static let tabBandAmount = 0.40
  /// What a canvas's code colors aim for: a little over the floor, since the page receives each
  /// as `#rrggbb`, and rounding a component can cost a few hundredths.
  static let codeContrast = minimumContrast + 0.05
  static let callsignChipAmount = 0.60
  static let tabOutlineAmount = 0.75

  func tabOutline(hue: RGB?) -> RGB {
    guard let hue else { return list.keycapEdge }
    return list.keycapEdge.mixed(toward: hue, Self.tabOutlineAmount)
      .pushed(toward: list.text, until: 1.25, on: [list.background, list.raised])
  }

  func tabBand(hue: RGB, onScreen: Bool) -> PersonalFill {
    Self.personalFill(
      hue: hue, on: onScreen ? list.raised : list.background,
      text: onScreen ? list.text : list.dimText, amount: Self.tabBandAmount)
  }

  func listRowBackground(raised: Bool, tint: RGB?, keyboard: Bool, text: RGB? = nil) -> RGB {
    let background = tint ?? (raised ? list.raised : list.background)
    guard keyboard else { return background }
    return Self.readableFill(
      background.mixed(toward: list.accent, Self.keyboardHighlightOpacity),
      over: background, behind: text ?? list.text)
  }

  func callsignChip(hue: RGB, on background: RGB, text: RGB) -> PersonalFill {
    Self.personalFill(hue: hue, on: background, text: text, amount: Self.callsignChipAmount)
  }

  /// The six named hues as a canvas's code is colored with them, by name, each readable on the
  /// page, on a code block and on a diff line tinted with it.
  ///
  /// The blocks' own shares are the canvas stylesheet's (`markdown.css`): a code block is the
  /// page with 8% of its text color, and a diff line that block with 14% of the line's hue.
  func codeColors() -> [String: RGB] {
    let block = pane.background.mixed(toward: pane.text, 0.08)
    var colors: [String: RGB] = [:]
    for name in Self.personalHueNames {
      guard let hue = personalHue(name) else { continue }
      // A diff line is tinted with the very color being worked out, so moving the color moves
      // the line under it: repeat until the color reads on the line its own move made. Each
      // pass moves less than the last, and a handful settle every theme tested.
      var color = hue
      for _ in 0..<16 {
        let surfaces = [pane.background, block, block.mixed(toward: color, 0.14)]
        if color.contrast(againstAll: surfaces) >= Self.codeContrast { break }
        color = color.pushed(toward: pane.text, until: Self.codeContrast, on: surfaces)
      }
      colors[name] = color
    }
    return colors
  }

  /// `surface` mixed `amount` of the way toward `hue`, with text that reads on it.
  ///
  /// The text is the surface's own while it still reads, and black or white once the color is
  /// strong enough that it does not: a vivid yellow chip on a dark list takes dark text rather
  /// than being washed out to suit light text. One of black and white always reaches 4.5:1 -
  /// the worst case, a fill whose contrast with both is equal, is about 4.58:1 - so the fill
  /// never has to give up its color for the text.
  private static func personalFill(hue: RGB, on surface: RGB, text: RGB, amount: Double)
    -> PersonalFill
  {
    let fill = surface.mixed(toward: hue, amount)
      .pushed(toward: text, until: 1.12, on: [surface])
    if text.contrast(with: fill) >= minimumContrast {
      return PersonalFill(background: fill, text: text)
    }
    let black = RGB.black.contrast(with: fill) >= RGB.white.contrast(with: fill)
    return PersonalFill(background: fill, text: black ? .black : .white)
  }

  /// The derived chrome colors for a terminal and its agent states.
  ///
  /// `agents` is the states' colors as they are painted now, by state name; a state missing
  /// from it takes the `unknown` one, or gray.
  public static func make(
    terminal: Terminal, agents: [String: RGB]
  ) -> ChromePalette {
    make(terminal: terminal, agents: agents, overrides: .init())
  }

  static func make(
    terminal: Terminal, agents: [String: RGB], overrides: Overrides
  ) -> ChromePalette {
    let hues = terminal.hues.count == 6 ? terminal.hues : PaneAppearance.defaultHues
    let accent = hues[3]
    let sidebarBackground = overrides.sidebar.background ?? terminal.background
    return ChromePalette(
      list: surface(
        background: sidebarBackground, text: terminal.foreground,
        agents: agents, accent: accent, overrides: overrides.sidebar),
      header: surface(
        background: sidebarBackground,
        text: terminal.foreground, agents: agents, accent: accent, overrides: overrides.header),
      pane: surface(
        background: terminal.background, text: terminal.foreground, agents: agents,
        accent: accent, overrides: overrides.surface),
      hues: hues)
  }

  private static func surface(
    background base: RGB, text foreground: RGB, agents: [String: RGB], accent defaultAccent: RGB,
    overrides: SurfaceOverrides
  ) -> Surface {
    let background = overrides.background ?? base
    let foreground = overrides.text ?? foreground
    let accent = overrides.accent ?? defaultAccent
    var raised = overrides.raised ?? background.mixed(toward: foreground, raisedAmount)
    var text = foreground.pushed(
      toward: foreground, until: minimumContrast, on: [background, raised])
    if text.contrast(againstAll: [background, raised]) < minimumContrast {
      if let neutral = grayBetween(background, raised) {
        text = foreground.pushed(
          toward: neutral, until: minimumContrast, on: [background, raised])
      } else {
        text = foreground.pushed(toward: foreground, until: minimumContrast, on: [background])
        raised = readableFill(raised, over: background, behind: text)
      }
    }
    var tint: [String: RGB] = [:]
    var stateText: [String: RGB] = [:]
    for state in states {
      let color = agents[state] ?? agents["unknown"] ?? RGB(red: 0.5, green: 0.5, blue: 0.5)
      let tinted = readableFill(
        background.mixed(toward: color, tintAmount), over: background, behind: text)
      tint[state] = tinted
      stateText[state] = color.pushed(
        toward: text, until: minimumContrast, on: [background, raised, tinted])
    }
    // Body text also sits on the accent's tint, which is where a message to the person is drawn.
    let accentTint = readableFill(
      background.mixed(toward: accent, tintAmount), over: background, behind: text)
    let dim = (overrides.dimText ?? text.mixed(toward: background, 0.3)).pushed(
      toward: text, until: minimumContrast,
      on: [background, raised, accentTint] + Array(tint.values))
    let keycapFill = readableFill(
      background.mixed(toward: text, keycapFillAmount), over: background, behind: text)
    return Surface(
      background: background, raised: raised, text: text, dimText: dim, tint: tint,
      stateText: stateText, keycapFill: keycapFill,
      keycapEdge: background.mixed(toward: text, keycapEdgeAmount),
      keycapText: text.pushed(toward: text, until: minimumContrast, on: [keycapFill]),
      accent: accent, accentTint: accentTint,
      accentText: accent.pushed(
        toward: text, until: minimumContrast, on: [background, raised, accentTint]))
  }

  /// Finds a readable gray when text needs to be lighter than one fill and darker than the other.
  private static func grayBetween(_ first: RGB, _ second: RGB) -> RGB? {
    let low = (min(first.luminance, second.luminance) + 0.05) * minimumContrast - 0.05
    let high = (max(first.luminance, second.luminance) + 0.05) / minimumContrast - 0.05
    guard low <= high else { return nil }
    let luminance = (low + high) / 2
    let component = 1.055 * pow(luminance, 1 / 2.4) - 0.055
    return RGB(red: component, green: component, blue: component)
  }

  private static func readableFill(_ fill: RGB, over background: RGB, behind text: RGB) -> RGB {
    var candidate = fill
    for _ in 0..<8 {
      if text.contrast(with: candidate) >= minimumContrast { return candidate }
      candidate = candidate.mixed(toward: background, 0.5)
    }
    return background
  }
}

/// Where the palette's inputs come from in the running app.
extension PaneAppearance {
  // ANSI indexes 1–6 of the pinned renderer's default palette.
  static let defaultHues = ["#cc6666", "#b5bd68", "#f0c674", "#81a2be", "#b294bb", "#8abeb7"]
    .compactMap { RGB(hex: $0) }

  /// libghostty's own default colors, for a pane when neither the file nor a renderer says.
  static let defaultTerminal = ChromePalette.Terminal(
    background: RGB(hex: "#282c34") ?? .black, foreground: RGB(hex: "#ffffff") ?? .white)

  /// What the terminal paints with: the config file's `background` and `foreground`, and for one
  /// it left out, what libghostty reads back for it.
  @MainActor
  static var terminal: ChromePalette.Terminal {
    let read = Renderer.current?.terminalColors()
    let hues = Renderer.current?.terminalHues() ?? []
    let configured = configuredPane.palette
    return ChromePalette.Terminal(
      background: RGB(hex: configuredPane.background) ?? RGB(hex: read?.background)
        ?? defaultTerminal.background,
      foreground: RGB(hex: configuredPane.foreground) ?? RGB(hex: read?.foreground)
        ?? defaultTerminal.foreground,
      hues: defaultHues.enumerated().map { index, fallback in
        let slot = index + 1
        return (hues.indices.contains(index) ? RGB(hex: hues[index]) : nil)
          ?? (configured.indices.contains(slot) ? RGB(hex: configured[slot]) : nil)
          ?? fallback
      })
  }
}

extension ChromePalette {
  @MainActor private static var resolved: [Bool: ChromePalette] = [:]

  /// The palette for a list drawn in `appearance`, worked out once until the colors change.
  ///
  /// Held rather than derived per row: a row is shown again on every state change, and this is
  /// thirty color mixes. Forgotten when the config file is read again (`PaneAppearance.adopt`),
  /// which is the only time the terminal's colors or the agent colors move.
  @MainActor
  public static func current(for appearance: NSAppearance) -> ChromePalette {
    let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
    if let held = resolved[dark] { return held }
    var agents: [String: RGB] = [:]
    appearance.performAsCurrentDrawingAppearance {
      for state in ChromePalette.states {
        agents[state] = RGB(PaneAppearance.borderColor(state: state))
      }
    }
    let palette = make(
      terminal: PaneAppearance.terminal, agents: agents,
      overrides: PaneAppearance.configured.colors)
    resolved[dark] = palette
    return palette
  }

  @MainActor
  static func forgetResolved() {
    resolved = [:]
  }
}

extension RGB {
  /// An `NSColor` as sRGB components, in whichever appearance is current when this is called.
  init(_ color: NSColor) {
    let srgb = color.usingColorSpace(.sRGB) ?? NSColor.gray.usingColorSpace(.sRGB)!
    self.init(
      red: Double(srgb.redComponent), green: Double(srgb.greenComponent),
      blue: Double(srgb.blueComponent))
  }

  public var color: NSColor {
    NSColor(srgbRed: red, green: green, blue: blue, alpha: 1)
  }
}
