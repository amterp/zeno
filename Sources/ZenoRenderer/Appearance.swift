/// What Zeno should look like, in Zeno's own words.
///
/// The renderer seam's half of the appearance vocabulary. Nothing here is libghostty-shaped:
/// these are the names the config file uses and the core publishes, and turning them into
/// something a renderer understands is `ghosttyConfiguration` below - the one place in Zeno
/// that knows a ghostty config key exists.
///
/// Every value is optional, and absent means the renderer's own default. Zeno names none of
/// its own: what this vocabulary is for is saying what a person changed.
public struct Appearance: Equatable, Sendable {
  /// A family name as the system knows it. Absent leaves the choice to the renderer, which is
  /// a question about the machine rather than about Zeno.
  public var fontFamily: String?
  /// In points.
  public var fontSize: Float?

  // Colours as the core spells them: `#rrggbb`, already refused if they were anything else.
  // Carried as strings rather than parsed into a colour type because nothing here looks at
  // them - the shell hands them straight on, and a second parser would be a second thing to
  // disagree with the first.
  public var background: String?
  public var foreground: String?
  public var cursor: String?
  public var cursorText: String?
  public var selectionBackground: String?
  public var selectionForeground: String?

  /// What bold text is painted in. Absent leaves bold whatever colour the text already had,
  /// which is what a terminal does - and why an agent's output, which is full of `**bold**`,
  /// reads flat without this.
  public var bold: String?

  /// The sixteen ANSI colours, or none of them. Never a partial list - the core refuses one.
  public var palette: [String]

  public var cursorStyle: CursorStyle?
  /// Absent leaves it to the program in the pane, which can ask for either and often does.
  public var cursorBlink: Bool?

  /// Blank space between a pane's text and its edges, in points. Zero is a real answer.
  public var panePadding: UInt32?

  /// How far the wheel scrolls, scaling what the device reported: 1 is the device's own answer.
  /// The core scales what reaches the pane's program by the same number, so a surface that
  /// ignored it would scroll its own history a different distance from the program's.
  public var scrollMultiplier: Double?

  /// Whether the pointer hides as soon as somebody types, until the mouse next moves.
  public var hidePointerWhileTyping: Bool

  /// The most history a surface keeps, in bytes: the limit the pane's daemon keeps to, so a
  /// reattach replays as much as the surface held. Absent leaves Ghostty's own default.
  public var scrollbackBytes: UInt64?

  public var customLinkPatterns: [String]
  public var customLinkLabels: [String] = []

  /// Whether surfaces draw in step with the display. Off for windows no display shows, whose
  /// drawing must not stop when the display sleeps.
  public var followsDisplay = true

  public init(
    fontFamily: String? = nil, fontSize: Float? = nil,
    background: String? = nil, foreground: String? = nil,
    cursor: String? = nil, cursorText: String? = nil,
    selectionBackground: String? = nil, selectionForeground: String? = nil,
    bold: String? = nil,
    palette: [String] = [],
    cursorStyle: CursorStyle? = nil, cursorBlink: Bool? = nil,
    panePadding: UInt32? = nil, scrollMultiplier: Double? = nil,
    hidePointerWhileTyping: Bool = false, scrollbackBytes: UInt64? = nil,
    customLinkPatterns: [String] = []
  ) {
    self.fontFamily = fontFamily
    self.fontSize = fontSize
    self.background = background
    self.foreground = foreground
    self.cursor = cursor
    self.cursorText = cursorText
    self.selectionBackground = selectionBackground
    self.selectionForeground = selectionForeground
    self.bold = bold
    self.palette = palette
    self.cursorStyle = cursorStyle
    self.cursorBlink = cursorBlink
    self.panePadding = panePadding
    self.scrollMultiplier = scrollMultiplier
    self.hidePointerWhileTyping = hidePointerWhileTyping
    self.scrollbackBytes = scrollbackBytes
    self.customLinkPatterns = customLinkPatterns
  }

  /// The shapes a cursor comes in, in Zeno's spelling.
  public enum CursorStyle: String, Sendable {
    case block
    case bar
    case underline
    /// An outline rather than a filled block.
    case hollow
  }
}

/// Zeno's appearance as libghostty's own configuration file.
///
/// The whole of the translation, and the only function in Zeno that knows what a ghostty
/// config key is called. The `load_*` functions set these values after `ghostty_config_new`
/// fills in defaults (docs/observations/libghostty-9f9b8d1d.md section 9). Feeding it a
/// synthesized argv works too and needs nothing on disk, but only once per process - so a file
/// is what lets a reload use the same path as a launch instead of a second one that can
/// disagree with it.
///
/// How far a surface made under `appearance` sets its text in from its top and left edges, in
/// points: `pane_padding` when the file names one, and Ghostty's own `window-padding-x` and
/// `-y` default of 2 when it does not. Unbalanced, as Ghostty's default is, so what is left
/// over after whole cells goes to the right and bottom and the top left is exactly this.
func surfacePadding(_ appearance: Appearance) -> Double {
  Double(appearance.panePadding ?? 2)
}

/// Never empty: whatever the appearance says, a surface is told it has no bindings and no
/// clipboard of its own (`embedded` below).
public func ghosttyConfiguration(_ appearance: Appearance) -> [String] {
  var lines = embedded
  func set(_ key: String, _ value: String?) {
    guard let value else { return }
    lines.append("\(key) = \(value)")
  }

  set("font-family", appearance.fontFamily)
  // Formatted without a trailing `.0`, because a size is a number somebody wrote as `13` and
  // seeing `13.0` come back in a file named after another program is one more thing to wonder
  // about while debugging.
  set("font-size", appearance.fontSize.map { $0 == $0.rounded() ? String(Int($0)) : String($0) })

  set("background", appearance.background)
  set("foreground", appearance.foreground)
  set("cursor-color", appearance.cursor)
  set("cursor-text", appearance.cursorText)
  set("selection-background", appearance.selectionBackground)
  set("selection-foreground", appearance.selectionForeground)
  // ghostty spells this one `bold-color` and also takes `bright` there, which Zeno does not
  // offer: every other key in `[colors]` is a colour, and a second spelling meaning "the bright
  // slot of whatever hue this already was" is a different setting wearing the same name.
  set("bold-color", appearance.bold)

  // One line per colour, which is how a repeatable key accumulates. Indexed from zero, matching
  // the order the core publishes them in: black through bright white.
  for (index, color) in appearance.palette.enumerated() {
    lines.append("palette = \(index)=\(color)")
  }

  // `hollow` is Zeno's word and `block_hollow` is ghostty's. The translation lives here
  // precisely so that the difference never reaches the config file a person writes.
  set(
    "cursor-style",
    appearance.cursorStyle.map { $0 == .hollow ? "block_hollow" : $0.rawValue })
  set("cursor-style-blink", appearance.cursorBlink.map(String.init))

  // One number for both axes, matching `resize_step`: which side of a pane the space is on is
  // not a distinction anybody has asked for, and two keys would be two things to keep in step.
  if let padding = appearance.panePadding {
    lines.append("window-padding-x = \(padding)")
    lines.append("window-padding-y = \(padding)")
  }

  // Ghostty scrolls a trackpad's pixels at 1 and a wheel's notches at 3 rows each by default,
  // and Zeno's number scales what the device reported - so both scale by it, and 1 is exactly
  // Ghostty's defaults.
  set(
    "mouse-scroll-multiplier",
    appearance.scrollMultiplier.map { "precision:\(decimal($0)),discrete:\(decimal($0 * 3))" })

  if appearance.hidePointerWhileTyping {
    lines.append("mouse-hide-while-typing = true")
  }

  if !appearance.followsDisplay {
    lines.append("window-vsync = false")
  }

  set("scrollback-limit-bytes", appearance.scrollbackBytes.map(String.init))

  return lines
}

/// What every surface is told whatever the appearance says, because a surface here is a view of a
/// pane rather than a terminal of its own.
///
/// No bindings: every key a surface sees has already been given to the program, and a Ghostty
/// binding firing on it underneath Zeno's would act twice on one keystroke. No clipboard: a
/// program's OSC 52 reaches the daemon too, and the daemon's is the one that is applied.
///
/// A right click is `context-menu`, Ghostty's own default, because it is the only action that
/// leaves the click to the host: every other one reports the press consumed, and AppKit then
/// never asks for the pane's menu. It selects the word or link under the pointer first, as Ghostty
/// does, which is what the menu's Copy copies. No middle click: Ghostty's pastes into a surface
/// whose writes the bridge drops.
private let embedded = [
  "keybind = clear",
  "clipboard-read = deny",
  "clipboard-write = deny",
  "right-click-action = context-menu",
  "middle-click-action = ignore",
]

/// A number as somebody would write it: no trailing `.0`, and a `.` whatever the locale.
private func decimal(_ value: Double) -> String {
  String(format: "%g", value)
}
