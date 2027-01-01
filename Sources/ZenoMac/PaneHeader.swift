import AppKit

/// What a pane's header says and when it is there, decided apart from the view that draws it.
///
/// The header (Fencil `pane-headers`) is a line across the top of a pane carrying what the agent
/// list's row for it carries: the chord, the state as a shape, the callsign and name, the state's
/// word and how long it has held, and how full the agent's context is. A split then says which
/// agent is which without the list.
public enum PaneHeaderModel {
  /// A header costs one line of the pane, and nothing else: panes stay flush.
  public static let height: CGFloat = 24

  /// A pane shorter than this draws no header. `PaneTree.minimumPaneSize` is 8 points, and a header
  /// in a pane that short would leave its terminal a negative height; at 60 it leaves three lines.
  public static let minimumPaneHeight: CGFloat = 60

  /// Whether a pane of this height draws a header.
  public static func isShown(paneHeight: CGFloat) -> Bool {
    paneHeight >= minimumPaneHeight
  }

  /// Below these widths the header gives something up, the one that says least first. The chord,
  /// the icon and the callsign never go: they are what the header is for.
  static let directoryWidth: CGFloat = 360
  static let contextWidth: CGFloat = 260

  /// What a header of this width has room for.
  public struct Parts: Equatable {
    public var directory: Bool
    public var context: Bool
  }

  /// A pane's directory is on its header only when the pane is named: an unnamed one's name is its
  /// directory and harness already, and one line cannot afford saying the same thing twice. The
  /// agent list's rows keep both (Fencil `agent-list-rows`).
  public static func parts(width: CGFloat, for row: SidebarModel.Row) -> Parts {
    Parts(
      directory: width >= directoryWidth && !row.namedDirectory.isEmpty,
      context: width >= contextWidth)
  }

  /// How full the agent's context is, when it has said and its machine can be reached.
  public static func contextUsed(of row: SidebarModel.Row) -> Float? {
    for case .context(let used) in SidebarModel.accessories(of: row) { return used }
    return nil
  }

  /// Whether the header is tinted and carries a colored edge: blocked and stuck, as the rows are.
  public static func isTinted(_ row: SidebarModel.Row) -> Bool { row.isTinted }
}

/// The line across the top of a pane, which is also what the pane is dragged by.
///
/// The one place a drag in a pane is Zeno's rather than the program's: everywhere below it a drag
/// is a selection or a report to a program that asked for the mouse, and a modifier that turned it
/// into a move would be one more key a program in the pane can no longer have. A press here never
/// reaches the terminal underneath.
///
/// A header on the window's top row also sits where a titlebar would, so there it is split: the
/// pane's identity at the left drags the pane, and the rest of the line moves the window. The zoom
/// mark and the ellipsis at the right are buttons on every header.
///
/// Built once and shown many times, as a row is. Its background follows the sidebar unless
/// the theme supplies a header color.
@MainActor
final class PaneHeaderView: NSView, NSDraggingSource {
  /// The pane this drags. Nil for a chrome that has not been told which pane it is.
  var pane: PaneKey?
  var allowsZoomSelection = false

  /// Called on a press, which asks for the keyboard here as a click on the pane does - so the pane
  /// that was moved is the one being typed into, as Ghostty leaves it.
  var onPressed: (() -> Void)?

  /// Builds the pane's context menu, as a right-click on the terminal does.
  var onMenu: (@MainActor () -> NSMenu?)?

  /// Called when the zoom mark is clicked, which puts the zoomed tab back.
  var onZoomPressed: (@MainActor () -> Void)?

  /// Shows the menu the ellipsis opens, under the ellipsis. Replaceable because a real pop-up
  /// runs a modal loop a test cannot leave.
  var popUpMenu: @MainActor (NSMenu, NSView) -> Void = { menu, button in
    menu.popUp(positioning: nil, at: NSPoint(x: 0, y: -2), in: button)
  }

  /// Moves the window by a press on the header. Replaceable for the same reason as `popUpMenu`.
  var performWindowDrag: @MainActor (NSView, NSEvent) -> Void = { view, event in
    view.window?.performDrag(with: event)
  }

  /// Does what a double-click on a title bar does. Replaceable for the same reason.
  var performTitlebarDoubleClick: @MainActor (NSView) -> Void = { view in
    view.window?.titlebarDoubleClicked()
  }

  /// Whether this header sits on the top edge of the tab's pane area, where the window's titlebar
  /// would be. Floating panes are never on it: they are dragged as a whole.
  var isTopRow = false {
    didSet {
      guard isTopRow != oldValue else { return }
      needsLayout = true
      showHover()
    }
  }

  private let tintLayer = CALayer()
  private let edgeBar = CALayer()
  private let icon = StateIcon()
  private let canvasIcon = NSImageView()
  private let name = NSTextField(labelWithString: "")
  /// Everything the name can say, and the callsign and badges it starts with, when it does.
  private var wholeName = NSAttributedString()
  private var leadingIdentity: NSAttributedString?
  private(set) var callsignChip: CallsignChip?
  private let directory = NSTextField(labelWithString: "")
  private let stateWord = NSTextField(labelWithString: "")
  private var stateAttributes: [NSAttributedString.Key: Any] = [:]
  private let pluginStatus = NSTextField(labelWithString: "")
  /// A hairline along the header's bottom edge, as wide as the header, so it takes no room
  /// from anything on the line at any width.
  private let progressTrack = CALayer()
  private let progressBar = CALayer()
  /// The percentage the bar shows, and whether it shows a failure.
  private var progress: (percent: Double, failed: Bool)?
  /// What VoiceOver finds for the bar, which as two layers it would otherwise not know about.
  private lazy var progressElement: NSAccessibilityElement = {
    let element = NSAccessibilityElement()
    element.setAccessibilityRole(.progressIndicator)
    element.setAccessibilityParent(self)
    element.setAccessibilityMinValue(0)
    element.setAccessibilityMaxValue(100)
    return element
  }()
  private let grip = PaneHeaderButton(symbol: "ellipsis", pointSize: 10, label: "Pane menu")
  private let zoomIcon = PaneHeaderButton(
    symbol: "arrow.up.left.and.arrow.down.right", pointSize: 11, label: "Unzoom pane")
  /// Drawn behind the identity on a top-row header while the pointer is over it, saying that part
  /// drags the pane where the rest moves the window.
  private let identityPill = CALayer()
  /// Where the identity ends: the chord, the icon, the callsign and the name.
  private(set) var identityMaxX: CGFloat = 0
  private var keys: [KeycapView] = []
  private var contextBar: ContextBar?
  private var shown: SidebarModel.Row?
  private var focused = false
  private var canvasTitle: String?
  /// Whether the title is a web page's own, which changes as the page does and so gives way to
  /// a name somebody gave the pane.
  private var canvasTitleIsFromPage = false
  private var documentKind = "Canvas"
  private var hovering = false
  private var hoverTarget: PressTarget?
  private(set) var dragging = false
  private var handledZoomPress = false
  private var movedWindow = false
  private var titlebarPress = TitlebarPress()

  /// Whether the grip is drawn: while the pointer is over the header, and mid-drag.
  var gripShown: Bool { hovering || dragging }

  /// How many times a row that differed from the last was drawn. What the cost of a state change
  /// is measured in: one header, and none for a republish that changed nothing.
  private(set) var redrawCount = 0

  // What a test reads, which is what somebody would see rather than what was meant.
  var shownRow: SidebarModel.Row? { shown }
  var shownKeys: [Int] { keys.map(\.value) }
  var marksZoomSelection: Bool { (layer?.borderWidth ?? 0) > 0 }
  var showsZoom: Bool { !zoomIcon.isHidden }
  var showsIdentityPill: Bool { !identityPill.isHidden }
  var zoomButton: NSView { zoomIcon }
  var menuButton: NSView { grip }
  var shownIcon: String? {
    if canvasIcon.superview != nil { return "canvas" }
    return icon.superlayer == nil ? nil : icon.state
  }
  var showsTint: Bool { tintLayer.superlayer != nil }
  private(set) var tintColor: NSColor?
  /// What the whole header is painted in, under its tint.
  private(set) var fillColor: NSColor?
  var showsDirectory: Bool { directory.superview != nil && !directory.isHidden }
  var showsContext: Bool { contextBar.map { $0.superview != nil && !$0.isHidden } ?? false }
  var shownName: String { name.stringValue }
  var nameWidth: CGFloat { name.frame.width }
  var shownChip: RGB? { callsignChip?.superview == nil ? nil : callsignChip?.fill }
  var shownStateWord: String? { stateWord.superview == nil ? nil : stateWord.stringValue }
  var shownPluginStatus: String? {
    pluginStatus.superview == nil || pluginStatus.isHidden ? nil : pluginStatus.stringValue
  }
  var pluginStatusColor: NSColor? { pluginStatus.textColor }
  var shownProgress: Double? { progress?.percent }
  var showsProgressFailure: Bool { progress?.failed == true }
  var progressFrames: (track: CGRect, bar: CGRect)? {
    progressBar.superlayer == nil ? nil : (progressTrack.frame, progressBar.frame)
  }

  override func accessibilityChildren() -> [Any]? {
    let children = super.accessibilityChildren() ?? []
    return progress == nil ? children : children + [progressElement]
  }

  override init(frame: NSRect) {
    super.init(frame: frame)
    isHidden = true
    clipsToBounds = true
    wantsLayer = true
    tintLayer.actions = ["position": NSNull(), "bounds": NSNull()]
    edgeBar.actions = ["position": NSNull(), "bounds": NSNull()]
    identityPill.actions = [
      "position": NSNull(), "bounds": NSNull(), "hidden": NSNull(), "backgroundColor": NSNull(),
    ]
    identityPill.cornerRadius = 5
    identityPill.isHidden = true
    layer?.addSublayer(identityPill)
    for label in [name, directory, stateWord, pluginStatus] {
      label.lineBreakMode = .byTruncatingTail
    }
    directory.lineBreakMode = .byTruncatingMiddle
    name.font = .systemFont(ofSize: 12, weight: .regular)
    pluginStatus.font = .systemFont(ofSize: 11, weight: .regular)
    for layer in [progressTrack, progressBar] {
      layer.actions = ["position": NSNull(), "bounds": NSNull(), "backgroundColor": NSNull()]
    }
    directory.font = .systemFont(ofSize: 11, weight: .regular)
    grip.isHidden = true
    grip.onPress = { [weak self] in self?.openMenu() }
    zoomIcon.isHidden = true
    zoomIcon.onPress = { [weak self] in self?.onZoomPressed?() }
    canvasIcon.image = NSImage(systemSymbolName: "doc.richtext", accessibilityDescription: "Canvas")
    addSubview(name)
    addSubview(grip)
    addSubview(zoomIcon)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  /// Draws `row`, which is the pane's row as the list would draw it, taking away whatever the row
  /// this last showed had and this one does not.
  func show(_ row: SidebarModel.Row?) {
    guard row != shown else { return }
    shown = row
    redrawCount += 1
    draw()
  }

  func showCanvas(title: String, fromPage: Bool = false) {
    guard canvasTitle != title || canvasTitleIsFromPage != fromPage else { return }
    canvasTitle = title
    canvasTitleIsFromPage = fromPage
    redrawCount += 1
    draw()
  }

  func showConversation(title: String) {
    documentKind = "Conversation"
    canvasIcon.image = NSImage(
      systemSymbolName: "bubble.left.and.bubble.right", accessibilityDescription: documentKind)
    showCanvas(title: title)
  }

  func apply(focused: Bool) {
    self.focused = focused
    if PaneAppearance.configured.colors.header.raised != nil { recolor() }
  }

  var zoomed = false {
    didSet { if zoomed != oldValue { recolor() } }
  }

  var zoomSelected = false {
    didSet {
      guard zoomSelected != oldValue else { return }
      updateZoomOutline(ChromePalette.current(for: effectiveAppearance).header)
    }
  }

  private func updateZoomOutline(_ palette: ChromePalette.Surface) {
    layer?.borderColor = zoomSelected ? palette.accentText.color.cgColor : nil
    layer?.borderWidth = zoomSelected ? 1 : 0
  }

  private func draw() {
    // Layers keep the colors they are given, which have to be the window's rather than macOS's.
    effectiveAppearance.performAsCurrentDrawingAppearance { drawParts() }
  }

  private func drawParts() {
    for layer in [tintLayer, edgeBar, icon, progressTrack, progressBar] {
      layer.removeFromSuperlayer()
    }
    progress = nil
    leadingIdentity = nil
    wholeName = NSAttributedString()
    callsignChip?.removeFromSuperview()
    for key in keys { key.removeFromSuperview() }
    keys = []
    contextBar?.removeFromSuperview()
    contextBar = nil
    for view in [directory, stateWord, canvasIcon, pluginStatus] as [NSView] {
      view.removeFromSuperview()
    }
    guard shown != nil || canvasTitle != nil else {
      name.stringValue = ""
      zoomIcon.isHidden = true
      toolTip = nil
      fillColor = nil
      layer?.backgroundColor = nil
      needsLayout = true
      return
    }
    let chrome = ChromePalette.current(for: effectiveAppearance)
    let palette = chrome.header
    updateZoomOutline(palette)
    let overrides = PaneAppearance.configured.colors.header
    let usesRaised = focused && overrides.raised != nil
    let background = usesRaised ? palette.raised : palette.background
    let accent = overrides.accent == nil ? palette.dimText : palette.accentText
    fillColor = background.color
    layer?.backgroundColor = background.color.cgColor
    grip.tint = accent.color
    zoomIcon.tint = palette.accentText.color
    zoomIcon.isHidden = !zoomed
    paintHover(on: background, text: palette.text)
    if let row = shown, case .pane(let first, let second) = row.kind {
      for press in [first, second] where SidebarRowView.pressable(press) {
        let key = KeycapView(digit: press)
        key.show(digit: press, live: false, surface: palette)
        addSubview(key)
        keys.append(key)
      }
    }
    if let canvasTitle {
      canvasIcon.contentTintColor = accent.color
      addSubview(canvasIcon)
      name.textColor = palette.text.color
      let given = shown?.givenName ?? ""
      let title: String
      if let row = shown, row.isTitledByType {
        title = row.besideCallsign
      } else if given.isEmpty {
        title = canvasTitle
      } else if documentKind == "Conversation" || canvasTitle.isEmpty || given == canvasTitle
        || canvasTitleIsFromPage
      {
        title = given
      } else {
        title = "\(given) · \(canvasTitle)"
      }
      name.stringValue = title
      var label = title.isEmpty ? documentKind : "\(documentKind), \(title)"
      if let row = shown, !row.callsign.isEmpty {
        label = "\(row.callsign), \(label)"
        // A pane with no color of its own gets no chip, and the callsign leads the name instead,
        // as it does on an agent pane: it is what `zeno canvas` and `zeno pane` are given.
        if !showChip(for: row, on: background, chrome: chrome) {
          let callsign = SidebarRowView.firstLine(
            for: row, color: palette.text.color, includesBadges: false)
          leadingIdentity = callsign
          let text = NSMutableAttributedString(attributedString: callsign)
          if !title.isEmpty {
            text.append(
              NSAttributedString(
                string: "  \(title)",
                attributes: [
                  .font: NSFont.systemFont(ofSize: 12), .foregroundColor: palette.text.color,
                ]))
          }
          name.attributedStringValue = text
        }
      }
      wholeName = name.attributedStringValue
      if let notice = shown?.typeNotice {
        show(notice, on: background, palette: palette)
        label += "\n\(notice.text)"
      }
      describe(label)
      needsLayout = true
      return
    }
    guard let row = shown else { return }
    let tinted = PaneHeaderModel.isTinted(row)
    var layers: [CALayer] = []
    var fill = background
    tintColor = nil
    if tinted, let ordinaryTint = palette.tint[row.state] {
      let tint: RGB
      if usesRaised {
        var stateColor = RGB.black
        effectiveAppearance.performAsCurrentDrawingAppearance {
          stateColor = RGB(PaneAppearance.borderColor(state: row.state))
        }
        tint = palette.stateTint(over: background, color: stateColor)
      } else {
        tint = ordinaryTint
      }
      fill = tint
      tintColor = tint.color
      paintHover(on: fill, text: palette.text)
      tintLayer.backgroundColor = tint.color.cgColor
      layers.append(tintLayer)
    }
    if tinted {
      edgeBar.backgroundColor = PaneAppearance.borderColor(state: row.state).cgColor
      layers.append(edgeBar)
    }
    for (index, layer) in layers.enumerated() {
      self.layer?.insertSublayer(layer, at: UInt32(index))
    }

    // A pane of rows runs no agent. Its line in the list says its title, which is the name here.
    let hasState = !row.state.isEmpty
    if hasState {
      icon.show(state: row.state)
      layer?.addSublayer(icon)
    }

    if showChip(
      for: row, on: fill,
      chrome: chrome)
    {
      if let agent = row.agent, !agent.pluginBadges.isEmpty {
        let text = NSMutableAttributedString(
          attributedString: SidebarRowView.badges(
            agent, color: palette.text.color, background: fill, chrome: chrome))
        text.append(
          NSAttributedString(
            string: "  \(row.besideCallsign)",
            attributes: [
              .font: NSFont.systemFont(ofSize: 12), .foregroundColor: palette.text.color,
            ]))
        name.attributedStringValue = text
      } else {
        name.textColor = palette.text.color
        name.stringValue = row.besideCallsign
      }
    } else {
      name.attributedStringValue = SidebarRowView.firstLine(
        for: row, color: palette.text.color, withBeside: true, background: fill, chrome: chrome)
      if !row.callsign.isEmpty {
        leadingIdentity = SidebarRowView.firstLine(
          for: row, color: palette.text.color, background: fill, chrome: chrome)
      }
    }
    wholeName = name.attributedStringValue
    // A failure fills the bar in red, as the agent list's row does.
    if let shownProgress = SidebarModel.progress(of: row) {
      let failed = shownProgress.state == "error"
      progress = (failed ? 100 : Double(min(max(shownProgress.percent ?? 0, 0), 100)), failed)
      var red = RGB.black
      effectiveAppearance.performAsCurrentDrawingAppearance { red = RGB(NSColor.systemRed) }
      let colors = ChromePalette.progressBar(
        failed ? red : palette.accent, text: palette.text, on: fill)
      progressTrack.backgroundColor = colors.track.color.cgColor
      progressBar.backgroundColor = colors.fill.color.cgColor
      progressElement.setAccessibilityLabel(failed ? "Progress, failed" : "Progress")
      progressElement.setAccessibilityValue(progress?.percent ?? 0)
      progressElement.setAccessibilityValueDescription(
        failed ? "Failed" : "\(Int(progress?.percent ?? 0)) percent")
      layer?.addSublayer(progressTrack)
      layer?.addSublayer(progressBar)
    }
    if let notice = row.typeNotice {
      show(notice, on: fill, palette: palette)
    } else if let status = row.agent?.pluginStatus {
      pluginStatus.stringValue = status.text
      pluginStatus.alignment = status.hasProgressPercent ? .right : .left
      pluginStatus.textColor = status.legibleColor(
        palette.dimText.color, on: fill, chrome: chrome)
      addSubview(pluginStatus)
    }
    if hasState, !row.stateLine.isEmpty {
      let loud = row.tier == .asks || row.tier == .look
      let foreground = (loud ? palette.stateText[row.state] : nil) ?? palette.dimText
      let wordColor = foreground.pushed(
        toward: palette.text, until: ChromePalette.minimumContrast, on: [fill])
      stateAttributes = [
        .font: NSFont.systemFont(ofSize: 11, weight: loud ? .semibold : .regular),
        .foregroundColor: wordColor.color,
        .paragraphStyle: SidebarRowView.truncating(.byTruncatingTail),
      ]
      stateWord.attributedStringValue = stateText(row.stateLine)
      addSubview(stateWord)
    }
    if !row.directoryName.isEmpty {
      directory.stringValue = row.directoryName
      directory.textColor =
        palette.dimText.pushed(
          toward: palette.text, until: ChromePalette.minimumContrast, on: [fill]
        ).color
      addSubview(directory)
    }
    if let used = PaneHeaderModel.contextUsed(of: row) {
      let bar = ContextBar(used: used)
      addSubview(bar)
      contextBar = bar
    }
    // The whole of what is known, on hover and to VoiceOver, which otherwise hears a name and
    // nothing of the icon beside it.
    describe(SidebarModel.details(of: row))
    needsLayout = true
  }

  private func stateText(_ words: String) -> NSAttributedString {
    NSAttributedString(string: words, attributes: stateAttributes)
  }

  private func show(_ notice: TypeNotice, on surface: RGB, palette: ChromePalette.Surface) {
    pluginStatus.stringValue = notice.text.replacingOccurrences(of: "\n", with: " ")
    pluginStatus.alignment = .left
    var color = palette.text
    if notice.isFault {
      effectiveAppearance.performAsCurrentDrawingAppearance { color = RGB(NSColor.systemRed) }
    }
    pluginStatus.textColor =
      color.pushed(
        toward: palette.text, until: ChromePalette.minimumContrast, on: [surface]
      ).color
    addSubview(pluginStatus)
  }

  private func describe(_ details: String) {
    let label = zoomed ? "\(details), zoomed" : details
    toolTip = label
    setAccessibilityElement(true)
    setAccessibilityRole(.group)
    setAccessibilityLabel(label)
  }

  /// The hover fills of the pill and the buttons: the header's own color moved a little toward
  /// its text, so they follow every theme and tint rather than bringing a color of their own.
  private func paintHover(on surface: RGB, text: RGB) {
    let fill = surface.mixed(toward: text, ChromePalette.headerHoverAmount)
    let edge = surface.mixed(toward: text, ChromePalette.headerHoverEdgeAmount)
    identityPill.backgroundColor = fill.color.cgColor
    identityPill.borderColor = edge.color.cgColor
    for button in [grip, zoomIcon] { button.hoverFill = fill.color }
  }

  private func showChip(for row: SidebarModel.Row, on surface: RGB, chrome: ChromePalette) -> Bool {
    guard !row.callsign.isEmpty, let hue = chrome.personalHue(row.paneColor) else { return false }
    let colors = chrome.callsignChip(hue: hue, on: surface, text: chrome.header.text)
    let chip = callsignChip ?? CallsignChip()
    chip.show(
      SidebarRowView.firstLine(for: row, color: colors.text.color, includesBadges: false),
      fill: colors.background)
    callsignChip = chip
    addSubview(chip)
    return true
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    recolor()
  }

  /// Draws the header again from the colors now in force, for a config file read again or an
  /// appearance changed: what depends on them is computed per row, and one header is cheap.
  func recolor() {
    guard shown != nil || canvasTitle != nil else { return }
    draw()
  }

  // MARK: Layout

  static let padding: CGFloat = 8
  static let gripWidth: CGFloat = 18
  static let buttonHeight: CGFloat = 18
  static let edgeWidth: CGFloat = 3
  /// What a top-row header keeps free of its pane's name, when it has the width, so that there
  /// is somewhere to grab the window by.
  static let windowGrabWidth: CGFloat = 80
  static let pillInset: CGFloat = 4
  static let progressHeight: CGFloat = 2
  /// The least of what goes beside a callsign worth drawing.
  static let besideFloor: CGFloat = 24

  /// Whether a press on the line away from the identity moves the window.
  private var movesWindow: Bool { isTopRow && onFloatingDrag == nil }

  override func layout() {
    super.layout()
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    tintLayer.frame = bounds
    edgeBar.frame = CGRect(x: 0, y: 0, width: Self.edgeWidth, height: bounds.height)
    defer {
      identityPill.frame = CGRect(
        x: Self.padding - Self.pillInset, y: 3,
        width: max(0, identityMaxX - Self.padding + 2 * Self.pillInset), height: bounds.height - 6)
      identityPill.borderWidth = 1 / max(window?.backingScaleFactor ?? 2, 1)
      window?.invalidateCursorRects(for: self)
    }
    identityMaxX = 0
    guard shown != nil || canvasTitle != nil else { return }
    let parts = shown.map { PaneHeaderModel.parts(width: bounds.width, for: $0) }
    var left = Self.padding
    for key in keys {
      key.frame = CGRect(
        x: left, y: ((bounds.height - KeycapView.height) / 2).rounded(), width: KeycapView.width,
        height: KeycapView.height)
      left += KeycapView.width + SidebarRowView.keyGap
    }
    if !keys.isEmpty { left += 5 }
    icon.frame = CGRect(
      x: left, y: ((bounds.height - StateIcon.size) / 2).rounded(), width: StateIcon.size,
      height: StateIcon.size)
    canvasIcon.frame = icon.frame
    if shownIcon != nil { left += StateIcon.size + 7 }

    var right = bounds.width - Self.padding + 2
    let buttonY = ((bounds.height - Self.buttonHeight) / 2).rounded()
    grip.frame = CGRect(
      x: right - Self.gripWidth, y: buttonY, width: Self.gripWidth, height: Self.buttonHeight)
    right -= Self.gripWidth + 2
    if showsZoom {
      zoomIcon.frame = CGRect(
        x: right - Self.buttonHeight, y: buttonY, width: Self.buttonHeight,
        height: Self.buttonHeight)
      right -= Self.buttonHeight + 4
    } else {
      right -= 2
    }
    if let bar = contextBar {
      bar.isHidden = parts?.context != true
      if parts?.context == true {
        bar.frame = CGRect(
          x: right - ContextBar.width, y: (bounds.height - ContextBar.height) / 2,
          width: ContextBar.width, height: ContextBar.height)
        right -= ContextBar.width + 8
      }
    }
    // Who the pane is and what it is doing come first, and everything after them takes its share
    // of what they leave.
    let callsign = callsignWidth
    if stateWord.superview != nil, let row = shown {
      let width = layoutStateWord(
        for: row, from: left + callsign, room: right - left, right: &right)
      stateWord.isHidden = width == 0
      if !stateWord.isHidden {
        place(stateWord, x: right - width, width: width)
        right -= width + 8
      }
    }
    func share(of fraction: CGFloat) -> CGFloat {
      max(0, min((right - left) * fraction, right - left - callsign - 8))
    }
    directory.isHidden = parts?.directory != true
    if directory.superview != nil, parts?.directory == true {
      let width = min(ceil(directory.fittingSize.width), share(of: 0.35))
      place(directory, x: right - width, width: width)
      right -= width + 8
    }
    layoutProgress()
    // A plugin status carrying the percentage keeps its whole budget whatever its text says, so
    // its text stays put as the number moves. A text-only status takes only the width it needs.
    let hasStatus = pluginStatus.superview != nil
    let statusCarriesProgress =
      hasStatus && shown?.typeNotice == nil
      && shown?.agent?.pluginStatus?.hasProgressPercent == true
    let statusBudget = share(of: shown?.typeNotice == nil ? 0.35 : 0.6)
    let fitting = ceil(pluginStatus.fittingSize.width)
    let textOnlyWidth = min(fitting, statusBudget)
    if hasStatus {
      let width = statusCarriesProgress ? statusBudget : textOnlyWidth
      pluginStatus.isHidden =
        statusCarriesProgress ? width < 24 : width <= 0 || width < min(fitting, 24)
      if !pluginStatus.isHidden {
        place(pluginStatus, x: right - width, width: width)
        right -= width + 8
      }
    }
    // On the top row the identity stops at its own text, and its name stops short of the right
    // side by enough to leave the window something to be grabbed by: that is the part of the line
    // that moves it. The callsign gives up nothing for that while it fits.
    let identityRight =
      movesWindow
      ? max(left, min(right, max(right - Self.windowGrabWidth, (left + right) / 2))) : right
    if let chip = callsignChip, chip.superview != nil {
      let size = chip.fittingSize
      let width = min(size.width, max(0, right - left))
      chip.frame = CGRect(
        x: left, y: ((bounds.height - size.height) / 2).rounded(), width: width, height: size.height
      )
      left += width + 5
    }
    let leading = callsignChip?.superview == nil ? callsign : 0
    let available = max(0, identityRight - left, min(leading, right - left))
    showName(in: available)
    let nameWidth = movesWindow ? min(ceil(name.fittingSize.width), available) : available
    place(name, x: left, width: nameWidth)
    identityMaxX =
      movesWindow
      ? (nameWidth > 0 && !name.isHidden ? left + nameWidth : left - 5)
      : right
  }

  /// How wide the pane's callsign is drawn whole, as a chip or at the start of the name, or 0
  /// without one.
  private var callsignWidth: CGFloat {
    if let chip = callsignChip, chip.superview != nil { return chip.fittingSize.width }
    guard let row = shown, !row.callsign.isEmpty else { return 0 }
    return Self.labelWidth(
      of: SidebarRowView.firstLine(for: row, color: .labelColor, includesBadges: false))
  }

  private static func labelWidth(of text: NSAttributedString) -> CGFloat {
    let labelInsets: CGFloat = 4
    return ceil(text.size().width) + labelInsets
  }

  /// Chooses the words of the state and answers how wide to draw them, `right` being moved over the
  /// menu button's place when they need it.
  ///
  /// Whole beside a whole callsign while there is room for both, taking the place of the menu button
  /// while that is not drawn, and then without the time the state has held. Text of any length, such
  /// as what an agent waits on, is held to its share of the line but never to less than its first
  /// word. Only a header too narrow for the callsign and one word cuts either.
  private func layoutStateWord(
    for row: SidebarModel.Row, from callsignEnd: CGFloat, room: CGFloat, right: inout CGFloat
  ) -> CGFloat {
    let gap: CGFloat = 8
    let share = max(0, room * 0.45)
    func needed(_ words: String) -> CGFloat { Self.labelWidth(of: stateText(words)) }
    stateWord.attributedStringValue = stateText(row.stateLine)
    let whole = needed(row.stateLine)
    let goesOn = row.stateWord != row.stateLine
    let least = goesOn ? needed(row.stateWord + "…") : whole
    let untimed = needed(row.untimedStateLine)

    if right - callsignEnd - gap < least, !gripShown, !showsZoom, !showsContext {
      right += Self.gripWidth + 2
    }
    let spare = right - callsignEnd - gap
    if spare >= least { return min(whole, max(share, least), spare) }
    if spare >= untimed {
      stateWord.attributedStringValue = stateText(row.untimedStateLine)
      return untimed
    }
    return min(whole, share)
  }

  /// Draws as much of the name as `width` has room to say something with: the callsign alone, with
  /// no ellipsis after it, where what goes beside it would be cut to nothing.
  private func showName(in width: CGFloat) {
    var text = wholeName
    if let leadingIdentity, Self.labelWidth(of: wholeName) > width {
      let leading = Self.labelWidth(of: leadingIdentity)
      if width < leading, let row = shown {
        text = SidebarRowView.firstLine(
          for: row, color: name.textColor ?? .labelColor, includesBadges: false)
      } else if width < leading + Self.besideFloor {
        text = leadingIdentity
      }
    }
    if !name.attributedStringValue.isEqual(to: text) { name.attributedStringValue = text }
    name.isHidden =
      callsignChip?.superview != nil && width < min(Self.labelWidth(of: text), Self.besideFloor)
  }

  /// Along the bottom edge, under everything else on the line.
  private func layoutProgress() {
    guard let progress, progressBar.superlayer != nil else { return }
    let height = min(Self.progressHeight, bounds.height)
    progressTrack.frame = CGRect(x: 0, y: 0, width: bounds.width, height: height)
    progressBar.frame = CGRect(
      x: 0, y: 0, width: bounds.width * progress.percent / 100, height: height)
    progressElement.setAccessibilityFrameInParentSpace(progressTrack.frame)
  }

  private func place(_ label: NSTextField, x: CGFloat, width: CGFloat) {
    let height = min(bounds.height, ceil(label.fittingSize.height))
    label.frame = CGRect(
      x: x, y: ((bounds.height - height) / 2).rounded(), width: width, height: height)
  }

  // MARK: The mouse

  /// What a press at a point of the header does.
  enum PressTarget: Equatable {
    case zoomButton, menuButton
    /// Drags the pane, or a floating pane's window position.
    case pane
    /// Moves the window, on the top row away from the identity.
    case window
  }

  func pressTarget(at point: NSPoint) -> PressTarget {
    if !zoomIcon.isHidden, zoomIcon.frame.contains(point) { return .zoomButton }
    if !grip.isHidden, grip.frame.contains(point) { return .menuButton }
    guard movesWindow else { return .pane }
    return point.x < identityMaxX + Self.pillInset ? .pane : .window
  }

  /// Every point of the header is the header's but its two buttons, so that a press on a label is
  /// a press on the header and nothing under it.
  override func hitTest(_ point: NSPoint) -> NSView? {
    let local = convert(point, from: superview)
    guard bounds.contains(local) else { return nil }
    switch pressTarget(at: local) {
    case .zoomButton: return zoomIcon
    case .menuButton: return grip
    case .pane, .window: return self
    }
  }

  private func openMenu() {
    onPressed?()
    guard let menu = onMenu?() else { return }
    popUpMenu(menu, grip)
  }

  /// A press into a window that is not key still grabs, as a click into one still picks a pane.
  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    let modifiers = event.modifierFlags
    handledZoomPress =
      !modifiers.contains(.control) && !modifiers.intersection([.command, .shift]).isEmpty
    if handledZoomPress {
      if allowsZoomSelection, modifiers.contains(.command), let pane {
        Core.speaking(for: shellWindowName) { Core.selectZoom(.toggle, pane: pane) }
      }
      return
    }
    if !modifiers.contains(.control), pane != nil {
      Core.speaking(for: shellWindowName) { Core.selectZoom(.clear) }
    }
    onPressed?()
    movedWindow = pressTarget(at: convert(event.locationInWindow, from: nil)) == .window
    if movedWindow {
      if let press = titlebarPress.down(event) { performWindowDrag(self, press) }
      return
    }
    onFloatingDrag?(event, .start)
  }

  override func menu(for event: NSEvent) -> NSMenu? {
    onPressed?()
    return onMenu?()
  }

  override func mouseDragged(with event: NSEvent) {
    guard !handledZoomPress else { return }
    if movedWindow {
      if let press = titlebarPress.dragged(event) { performWindowDrag(self, press) }
      return
    }
    if let onFloatingDrag {
      onFloatingDrag(event, .move)
      return
    }
    guard !dragging, let pane, let chrome = superview else { return }
    let item = NSPasteboardItem()
    item.setString(PaneDrop.payload(pane), forType: PaneDrop.type)
    let dragged = NSDraggingItem(pasteboardWriter: item)
    let preview = Self.preview(for: chrome.bounds.size)
    let at = convert(event.locationInWindow, from: nil)
    dragged.setDraggingFrame(
      CGRect(
        x: at.x - preview.size.width / 2, y: at.y - preview.size.height / 2,
        width: preview.size.width, height: preview.size.height),
      contents: preview)
    dragging = true
    showHover()
    dragOut = (window?.delegate as? PaneDragSource).map { PaneDragOut(pane, from: $0) }
    let session = beginDraggingSession(with: [dragged], event: event, source: self)
    // A drop nowhere ends there, as Ghostty's does, rather than sliding back to remind
    // somebody of a drag they already know they abandoned.
    session.animatesToStartingPositionsOnCancelOrFail = false
  }

  /// The drag under way, for when it leaves the window.
  private(set) var dragOut: PaneDragOut?

  var onFloatingDrag: ((NSEvent, FloatingDragPhase) -> Void)? {
    didSet {
      needsLayout = true
      showHover()
    }
  }

  override func mouseUp(with event: NSEvent) {
    if handledZoomPress {
      handledZoomPress = false
      return
    }
    if movedWindow {
      movedWindow = false
      if titlebarPress.up() { performTitlebarDoubleClick(self) }
      return
    }
    onFloatingDrag?(event, .end)
  }

  func draggingSession(
    _ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext
  ) -> NSDragOperation {
    context == .withinApplication ? .move : []
  }

  func draggingSession(_ session: NSDraggingSession, movedTo screenPoint: NSPoint) {
    NSCursor.closedHand.set()
    dragOut?.moved(session)
  }

  func draggingSession(
    _ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation
  ) {
    dragging = false
    showHover()
    dragOut?.ended(session, operation: operation)
    dragOut = nil
  }

  /// An open hand where a press drags the pane, and the arrow on the buttons and where a press
  /// moves the window. Laid side by side rather than overlapping, since AppKit leaves the cursor of
  /// overlapping rects undefined.
  override func resetCursorRects() {
    for (rect, cursor) in cursorRegions() { addCursorRect(rect, cursor: cursor) }
  }

  /// Cut where the identity ends and at each button's edges, so that every region's cursor is what
  /// `pressTarget` does there: a button's own rectangle is the arrow, and the strips above and
  /// below it are whatever the line under them is.
  func cursorRegions() -> [(CGRect, NSCursor)] {
    let identityEnd = identityMaxX + Self.pillInset
    let line = { (x: CGFloat) -> NSCursor in
      self.movesWindow && x >= identityEnd ? .arrow : .openHand
    }
    let buttons = [zoomIcon.isHidden ? nil : zoomIcon.frame, grip.frame].compactMap { $0 }
    var edges = Set([bounds.minX, bounds.maxX])
    if movesWindow { edges.insert(identityEnd) }
    for frame in buttons { edges.formUnion([frame.minX, frame.maxX]) }
    let xs = edges.map { min(max($0, bounds.minX), bounds.maxX) }.sorted()
    var regions: [(CGRect, NSCursor)] = []
    for (start, end) in zip(xs, xs.dropFirst()) where end > start {
      let cursor = line(start)
      guard let button = buttons.first(where: { $0.minX <= start && $0.maxX >= end }) else {
        regions.append((CGRect(x: start, y: 0, width: end - start, height: bounds.height), cursor))
        continue
      }
      let width = end - start
      regions.append(
        (CGRect(x: start, y: button.minY, width: width, height: button.height), .arrow))
      if button.minY > 0 {
        regions.append((CGRect(x: start, y: 0, width: width, height: button.minY), cursor))
      }
      if button.maxY < bounds.height {
        regions.append(
          (
            CGRect(x: start, y: button.maxY, width: width, height: bounds.height - button.maxY),
            cursor
          ))
      }
    }
    return regions
  }

  override func updateTrackingAreas() {
    trackingAreas.forEach(removeTrackingArea)
    addTrackingArea(
      NSTrackingArea(
        rect: bounds,
        options: [.mouseEnteredAndExited, .mouseMoved, .activeAlways, .inVisibleRect],
        owner: self))
    super.updateTrackingAreas()
  }

  override func mouseEntered(with event: NSEvent) {
    hovering = true
    hover(at: event)
  }

  override func mouseMoved(with event: NSEvent) {
    hover(at: event)
  }

  override func mouseExited(with event: NSEvent) {
    hovering = false
    hoverTarget = nil
    showHover()
  }

  private func hover(at event: NSEvent) {
    hoverTarget = pressTarget(at: convert(event.locationInWindow, from: nil))
    showHover()
  }

  /// Hovers the header as a pointer at `point` would, for a test that has no pointer to move.
  func hover(at point: NSPoint?) {
    hovering = point != nil
    hoverTarget = point.map(pressTarget(at:))
    showHover()
  }

  private func showHover() {
    if grip.isHidden == gripShown { needsLayout = true }
    grip.isHidden = !gripShown
    identityPill.isHidden = !(movesWindow && hovering && hoverTarget == .pane)
  }

  /// What follows the pointer: the pane's outline at a fifth of its size.
  ///
  /// An outline rather than Ghostty's snapshot of the pane, because a terminal here draws into a
  /// Metal layer that `cacheDisplay` cannot read, and a snapshot would come out blank.
  static func preview(for size: CGSize) -> NSImage {
    let scaled = CGSize(width: max(size.width * 0.2, 24), height: max(size.height * 0.2, 16))
    return NSImage(size: scaled, flipped: false) { rect in
      let outline = NSBezierPath(roundedRect: rect.insetBy(dx: 1, dy: 1), xRadius: 4, yRadius: 4)
      PaneAppearance.focusColor.withAlphaComponent(0.25).setFill()
      outline.fill()
      PaneAppearance.focusColor.setStroke()
      outline.lineWidth = 2
      outline.stroke()
      return true
    }
  }
}

/// A small symbol on a pane's header that does one thing when clicked.
///
/// Its own view so that a press on it is never the header's, which would start a drag.
@MainActor
final class PaneHeaderButton: NSView {
  var onPress: (() -> Void)?

  var tint: NSColor? {
    didSet { image.contentTintColor = tint }
  }

  /// What it is filled with while the pointer is over it.
  var hoverFill: NSColor? {
    didSet { paint() }
  }

  private let image = NSImageView()
  private var hovering = false
  private var pressing = false

  var showsHover: Bool { hovering || pressing }

  init(symbol: String, pointSize: CGFloat, label: String) {
    super.init(frame: .zero)
    wantsLayer = true
    layer?.cornerRadius = 4
    layer?.actions = ["backgroundColor": NSNull()]
    image.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)?
      .withSymbolConfiguration(.init(pointSize: pointSize, weight: .semibold))
    image.imageScaling = .scaleNone
    addSubview(image)
    setAccessibilityElement(true)
    setAccessibilityRole(.button)
    setAccessibilityLabel(label)
    toolTip = label
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override func layout() {
    super.layout()
    image.frame = bounds
  }

  override func hitTest(_ point: NSPoint) -> NSView? {
    !isHidden && frame.contains(point) ? self : nil
  }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    pressing = true
    paint()
  }

  /// Kept from the header, which would otherwise take a drag that began here as one of its own.
  override func mouseDragged(with event: NSEvent) {}

  /// A click is a press and a release over the button, so sliding off it takes the click back.
  override func mouseUp(with event: NSEvent) {
    pressing = false
    paint()
    if bounds.contains(convert(event.locationInWindow, from: nil)) { onPress?() }
  }

  override func accessibilityPerformPress() -> Bool {
    onPress?()
    return true
  }

  override func updateTrackingAreas() {
    trackingAreas.forEach(removeTrackingArea)
    addTrackingArea(
      NSTrackingArea(
        rect: bounds, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
        owner: self))
    super.updateTrackingAreas()
  }

  override func mouseEntered(with event: NSEvent) {
    hovering = true
    paint()
  }

  override func mouseExited(with event: NSEvent) {
    hovering = false
    paint()
  }

  override var isHidden: Bool {
    didSet {
      if isHidden {
        hovering = false
        pressing = false
        paint()
      }
    }
  }

  private func paint() {
    layer?.backgroundColor = showsHover ? hoverFill?.cgColor : nil
  }
}
