import AppKit

extension Zeno_PaneDecoration {
  /// The color the plugin chose, or else its tone's, moved toward `text` until it reads on
  /// `background`. A named hue comes from `chrome`'s terminal palette, so it follows the theme.
  @MainActor
  func legibleColor(_ text: NSColor, on background: RGB?, chrome: ChromePalette?) -> NSColor {
    guard let background else { return text }
    let hue: RGB
    if let chosen = chrome?.personalHue(color) {
      hue = chosen
    } else {
      switch tone {
      case .info: hue = RGB(NSColor.systemBlue)
      case .ok: hue = RGB(NSColor.systemGreen)
      case .warn: hue = RGB(NSColor.systemOrange)
      case .error: hue = RGB(NSColor.systemRed)
      case .neutral, .unspecified, .UNRECOGNIZED: return text
      }
    }
    return hue.pushed(
      toward: RGB(text), until: ChromePalette.minimumContrast, on: [background]
    ).color
  }
}

/// One row of the agent list (Fencil `agent-list-rows`).
///
/// A pane's entry is up to four lines, so that it reads at 200 points. The first is an icon whose
/// shape says its state, its callsign and its machine's tag, with the chord that reaches it as
/// keycaps at the far edge. The task line is the name somebody gave it, or else its harness's
/// title, with the small marks and the context bar at the far edge. Then what its state wants you
/// to know - the word and how long it has held, for a state that asks for you - and the
/// directory's last part, with a plugin's status at the far edge under the context bar. Last, a pill for each of its helpers. An entry with no name and no title
/// leaves the task line out and draws its marks at the end of the state line, and one with no
/// helpers has no pills line. A blocked or stuck entry is tinted and carries a
/// colored edge. A tab's outline groups its rows, with a raised fill on the tab on screen.
///
/// Built once and shown many times. A focus change moves the keyboard marker on two rows and an
/// agent going idle repaints one, and rebuilding a row's fields and layers for that cost about a
/// millisecond of AppKit construction each - more than anything else a focus change does on the
/// main thread. So a row changing is `show` on the view already there, and the table hands a
/// view back for reuse when a whole reload or a scroll asks for one.
@MainActor
final class SidebarRowView: NSView {
  static let identifier = NSUserInterfaceItemIdentifier("sidebar-row")

  /// Behind everything: the tab on screen's panel, then a blocked or stuck row's tint, then the
  /// keyboard marker, then the colored edge.
  private let panelLayer = CALayer()
  private let outlineLayer = CAShapeLayer()
  private let tintLayer = CALayer()
  private let highlight = CALayer()
  private let zoomOutline = CALayer()
  private let edgeBar = CALayer()
  /// A state's small dot on a folded Hidden caption, where an icon would be too much.
  private let dot = CALayer()
  private let icon = StateIcon()
  /// Which machine the row is on, for the rows that are not panes. A pane says it with a tag.
  private let swatch = CALayer()
  private let name = NSTextField(labelWithString: "")
  private let chipBadges = NSTextField(labelWithString: "")
  private var callsignChip: CallsignChip?
  private var firstLineView: NSView {
    if let callsignChip, callsignChip.superview != nil { return callsignChip }
    return name
  }
  /// A machine heading's note on what its restart cost.
  private let subtitle = NSTextField(labelWithString: "")
  /// A pane's task line.
  private let taskField = NSTextField(labelWithString: "")
  /// The line under it: the state, then the directory.
  private let stateField = NSTextField(labelWithString: "")
  private let directoryField = NSTextField(labelWithString: "")
  /// What the state field says, without the separator that a directory after it needs.
  private var stateText = NSAttributedString()
  private var stateSeparator = NSAttributedString()
  /// A plugin's status, at the far edge of the state line, under the context bar.
  private let statusField = NSTextField(labelWithString: "")
  private var machineTag: MachineTag?
  private var pills: HelperPillsView?
  /// A tab caption's fold control, and while the tab is folded the icons of the panes it is over
  /// and the count of those that did not fit.
  private var foldControl: FoldControl?
  private var foldIcons: [StateIcon] = []
  private let foldMore = NSTextField(labelWithString: "")
  private var firstKey: KeycapView?
  private var secondKey: KeycapView?
  /// Whether each column of a caption's chord is reserved, so captions' labels line up down the
  /// list whether or not one has a press in it. A pane's keycaps sit at the far edge of its first
  /// line and reserve nothing.
  private var reservesFirst = false
  private var reservesSecond = false
  /// The marks at the trailing edge, left to right (`SidebarModel.accessories(of:)`).
  private var marks: [NSView] = []
  /// What `marks` draws, so a row whose marks did not change keeps the views it has.
  private var accessories: [SidebarModel.Accessory] = []
  /// The card's shape, which the progress wash fills from the left.
  private let progressClip = CALayer()
  private let progressWash = CALayer()
  /// How much of the bar is filled, from 0 to 1.
  private var progressFilled: CGFloat = 0
  /// Every layer's colour, kept to resolve again when the appearance changes: a layer holds a
  /// resolved colour, so one set once keeps light mode's in dark.
  private var layerColors: [(layer: CALayer, color: NSColor)] = []
  /// How many steps in from the list's edge the row starts.
  private var indent = 0
  private var isPaneRow = false
  /// The row this view last drew, so a change of appearance can draw it again from the palette for
  /// the new one.
  private var shown: SidebarModel.Row?

  /// Called when somebody clicks the caption's fold control, with the row it is on.
  var onFoldToggled: ((SidebarModel.Row) -> Void)?

  /// Called when somebody presses the envelope on a pane's row, with its group's daemon and name.
  var onGroupPicked: ((String, String) -> Void)?

  /// Asked for the menu of the envelope on this row's pane, which is the group's menu.
  var onConversationMenu: ((SidebarModel.Conversation) -> NSMenu?)?

  /// Called when somebody clicks the pills on a pane's entry, with the row they are on.
  var onHelpersToggled: ((SidebarModel.Row) -> Void)?

  /// Asked for the menu of the pills on this row's pane, which is its helpers' together.
  var onHelpersMenu: ((SidebarModel.Row) -> NSMenu?)?

  /// The envelope on this row, for the tests to press.
  var conversationBadge: ConversationBadge? {
    marks.compactMap { $0 as? ConversationBadge }.first
  }

  /// The pills on this row, or nil when its pane has no helpers.
  var helperPills: HelperPillsView? { pills }

  /// Whether this row carries the keyboard marker.
  var marksKeyboard: Bool { highlight.superlayer != nil }
  var keyboardMarkFrame: CGRect? { marksKeyboard ? highlight.frame : nil }
  var marksZoomSelection: Bool { zoomOutline.superlayer != nil }

  /// What a machine heading's second line says, or nil when the row has none.
  var shownSubtitle: String? { subtitle.superview == nil ? nil : subtitle.stringValue }

  /// What a pane's first line says.
  var shownFirstLine: String { name.stringValue }

  /// What a pane's task line says, or nil when the entry has none.
  var shownTaskLine: String? { taskField.superview == nil ? nil : taskField.stringValue }

  /// What a pane says of its state before its directory, without the separator, or nil for none.
  var shownStateLine: String? {
    stateField.superview == nil
      ? nil : stateField.stringValue.replacingOccurrences(of: " · ", with: "")
  }

  /// The first line's hover text.
  var firstLineToolTip: String? { name.toolTip }

  /// What the state field says, with its separator.
  var shownStateText: String? { stateField.superview == nil ? nil : stateField.stringValue }

  /// Whether the machine's tag is drawn, and where.
  var showsMachineTag: Bool { machineTag.map { $0.superview != nil && !$0.isHidden } ?? false }
  var machineTagFrame: CGRect? { showsMachineTag ? machineTag?.frame : nil }

  /// Where each of a pane's lines was laid out. Meaningful after layout.
  var firstLineFrame: CGRect { firstLineView.frame }
  var taskLineFrame: CGRect? { taskField.superview == nil ? nil : taskField.frame }
  var stateLineFrame: CGRect? { stateField.superview == nil ? nil : stateField.frame }
  var directoryFrame: CGRect? { drawsDirectory ? directoryField.frame : nil }
  private var drawsDirectory: Bool { directoryField.superview != nil && !directoryField.isHidden }
  /// What a plugin's status says, and where, or nil when the entry draws none.
  var shownStatus: String? {
    statusField.superview == nil || statusField.isHidden ? nil : statusField.stringValue
  }
  var statusFrame: CGRect? { shownStatus == nil ? nil : statusField.frame }
  var statusColor: NSColor? { shownStatus == nil ? nil : statusField.textColor }
  var iconFrame: CGRect? { icon.superlayer == nil ? nil : icon.frame }
  var keyFrames: [CGRect] { [firstKey, secondKey].compactMap { $0?.frame } }
  var markFrames: [CGRect] { marks.filter { !$0.isHidden }.map(\.frame) }

  /// Whether the first line gives the callsign all the room it asks for.
  var firstLineFits: Bool { firstLineView.frame.width >= ceil(firstLineView.fittingSize.width) }

  /// The directory a pane's entry ends in, or nil when it has none.
  var shownDirectory: String? { drawsDirectory ? directoryField.stringValue : nil }

  /// Whether a pane's entry gives its directory all the room it asks for, or nil when it has
  /// none. Meaningful after layout.
  var directoryFits: Bool? {
    drawsDirectory
      ? directoryField.frame.width >= ceil(directoryField.fittingSize.width) : nil
  }

  /// Whether the state phrase is drawn whole, or nil when the row has none. Meaningful after layout.
  var stateFits: Bool? {
    stateField.superview == nil
      ? nil : stateField.frame.width >= ceil(stateField.fittingSize.width)
  }

  /// The width the state phrase was given, or nil when the row has none.
  var stateFieldWidth: CGFloat? { stateField.superview == nil ? nil : stateField.frame.width }

  /// How the first line ends when it does not fit.
  var firstLineBreak: NSLineBreakMode? {
    let style = name.attributedStringValue.attribute(.paragraphStyle, at: 0, effectiveRange: nil)
    return (style as? NSParagraphStyle)?.lineBreakMode
  }

  /// How the state phrase ends when it does not fit, or nil when the row has none.
  var stateLineBreak: NSLineBreakMode? {
    guard stateField.superview != nil else { return nil }
    let style = stateField.attributedStringValue.attribute(
      .paragraphStyle, at: 0, effectiveRange: nil)
    return (style as? NSParagraphStyle)?.lineBreakMode
  }

  /// The width the context bar was given, or nil when the row draws none.
  var contextBarWidth: CGFloat? { marks.compactMap { $0 as? ContextBar }.first?.frame.width }

  /// The state the row's icon is drawn for, or nil when the row has no icon.
  var shownIcon: String? { icon.superlayer == nil ? nil : icon.state }

  /// Whether the row is tinted, and the place it takes in the raised panel, if it has one.
  var showsTint: Bool { tintLayer.superlayer != nil }
  var shownPanel: SidebarModel.TabBlock.Place? { panelLayer.superlayer == nil ? nil : shown?.panel }
  var shownTabOutline: CGColor? { outlineLayer.superlayer == nil ? nil : outlineLayer.strokeColor }
  var shownBand: CGColor? { shown?.isTab == true && band ? panelLayer.backgroundColor : nil }
  var shownChip: RGB? { callsignChip?.superview == nil ? nil : callsignChip?.fill }
  var shownStateColors: (tint: CGColor?, edge: CGColor?) {
    (
      showsTint ? tintLayer.backgroundColor : nil,
      edgeBar.superlayer == nil ? nil : edgeBar.backgroundColor
    )
  }
  private var band = false

  /// The digits of the keycaps drawn, left to right.
  var shownKeys: [Int] { [firstKey, secondKey].compactMap { $0?.value } }

  /// How full the context bar is, or nil when the row draws none.
  var shownContext: Float? { marks.compactMap { ($0 as? ContextBar)?.used }.first }

  /// The color the context bar is filled with, or nil when the row draws none.
  var contextBarFill: CGColor? { marks.compactMap { ($0 as? ContextBar)?.fillColor }.first }

  /// Whether the caption has a fold control, and whether it shows the tab as folded.
  var showsFoldControl: Bool { foldControl != nil }
  var foldControlIsFolded: Bool? { foldControl?.isFolded }
  var foldControlFrame: CGRect? { foldControl?.frame }
  func pressFoldControl() { foldControl?.onPressed?() }

  /// The states of the icons a folded caption draws now, in order, and how many panes did not fit
  /// (nil when all did). Meaningful after layout, which is what decides the room.
  var shownFoldIcons: [String] { foldIcons.filter { !$0.isHidden }.map(\.state) }
  var foldedMore: String? { foldMore.superview == nil ? nil : foldMore.stringValue }

  /// How many marks sit at the trailing edge, and whether progress fills the card.
  var shownMarks: Int { marks.count }
  var showsProgress: Bool { progressClip.superlayer != nil }
  /// The wash in the row's own coordinates, and the card it is clipped to.
  var progressFrames: (wash: CGRect, card: CGRect)? {
    guard showsProgress else { return nil }
    let origin = progressClip.frame.origin
    return (progressWash.frame.offsetBy(dx: origin.x, dy: origin.y), progressClip.frame)
  }

  init() {
    super.init(frame: .zero)
    identifier = SidebarRowView.identifier
    wantsLayer = true
    panelLayer.cornerRadius = Self.blockRadius
    outlineLayer.fillColor = nil
    outlineLayer.lineWidth = 1
    outlineLayer.masksToBounds = true
    tintLayer.cornerRadius = Self.cardRadius
    highlight.cornerRadius = Self.cardRadius
    highlight.borderWidth = 1.5
    zoomOutline.cornerRadius = 6
    zoomOutline.borderWidth = 1
    edgeBar.cornerRadius = 1.5
    // A square rather than a circle, and at the far edge rather than beside the name: the dot
    // by the name is the agent's state, and a second round mark in a second color beside it
    // would read as a second state.
    swatch.cornerRadius = 2
    dot.cornerRadius = SidebarRowView.dotSize / 2
    progressClip.cornerRadius = Self.cardRadius
    progressClip.masksToBounds = true
    progressWash.opacity = Float(ChromePalette.progressWashAmount)
    progressClip.addSublayer(progressWash)
    subtitle.font = .systemFont(ofSize: 10, weight: .regular)
    subtitle.textColor = .secondaryLabelColor
    // Truncated rather than wrapped, and the full text on hover. Wrapping would make a row's
    // height a function of what its agent is doing, so the list would jump under somebody
    // reading it every time an agent wrote a longer sentence. In a list whose whole value is
    // being scannable, a stable row beats a complete one.
    subtitle.lineBreakMode = .byTruncatingTail
    stateField.lineBreakMode = .byTruncatingTail
    directoryField.lineBreakMode = .byTruncatingMiddle
    directoryField.font = .systemFont(ofSize: 11, weight: .regular)
    directoryField.textColor = .secondaryLabelColor
    taskField.lineBreakMode = .byTruncatingTail
    statusField.lineBreakMode = .byTruncatingTail
    statusField.font = .systemFont(ofSize: 10, weight: .medium)
    taskField.font = .systemFont(ofSize: 12, weight: .regular)
    // Long directory names truncate rather than spilling past the row, for the same reason.
    name.lineBreakMode = .byTruncatingTail
    addSubview(name)
  }

  /// Draws `row`, taking away whatever the row this view last showed had and this one does not.
  func show(_ row: SidebarModel.Row) {
    shown = row
    let chrome = ChromePalette.current(for: effectiveAppearance)
    let palette = chrome.list
    indent = (row.isPane ? 1 : 0) + row.depth
    isPaneRow = row.isPane
    layerColors = []
    for layer in [
      panelLayer, outlineLayer, tintLayer, highlight, zoomOutline, edgeBar, dot, swatch, icon,
    ] {
      layer.removeFromSuperlayer()
    }
    callsignChip?.removeFromSuperview()
    name.isHidden = false
    progressClip.removeFromSuperlayer()
    for field in [subtitle, taskField, stateField, directoryField, statusField, chipBadges] {
      field.removeFromSuperview()
    }
    for key in [firstKey, secondKey] { key?.removeFromSuperview() }
    (firstKey, secondKey) = (nil, nil)
    machineTag?.removeFromSuperview()
    machineTag = nil
    pills?.removeFromSuperview()
    pills = nil
    foldControl?.removeFromSuperview()
    foldControl = nil
    for icon in foldIcons { icon.removeFromSuperlayer() }
    foldIcons = []
    foldMore.removeFromSuperview()
    progressFilled = 0

    // Behind everything else, in the order they stack. The keyboard marker is on the one row the
    // keyboard feeds, so a list of a dozen panes beside a window of two can be read back
    // against it.
    var backgrounds: [CALayer] = []
    let tabHue = row.tabBlock.flatMap { chrome.personalHue($0.color) }
    let bandColors =
      row.isTab ? tabHue.map { chrome.tabBand(hue: $0, onScreen: row.onScreen) } : nil
    band = bandColors != nil
    if let block = row.tabBlock {
      if let fill = bandColors?.background ?? (block.onScreen ? palette.raised : nil) {
        panelLayer.maskedCorners = Self.corners(of: block.place)
        paint(panelLayer, fill.color)
        backgrounds.append(panelLayer)
      }
      outlineLayer.strokeColor = chrome.tabOutline(hue: tabHue).color.cgColor
      backgrounds.append(outlineLayer)
    }
    let tint = row.isTinted ? palette.tint[row.state] : nil
    let card = chrome.listRowBackground(
      raised: row.panel != nil, tint: bandColors?.background ?? tint, keyboard: row.hasKeyboard,
      text: bandColors?.text)
    let progress = row.isPane ? SidebarModel.progress(of: row) : nil
    let wash = progress.map { progress in
      var red = RGB.black
      effectiveAppearance.performAsCurrentDrawingAppearance { red = RGB(NSColor.systemRed) }
      return ChromePalette.progressWash(
        progress.state == "error" ? red : palette.accent, text: palette.text, on: card)
    }
    // The wash is nearer the text's color than the card is, so text that reads on the wash reads
    // on the rest of the card too.
    let background = wash?.background ?? card
    let dim = palette.dimText.pushed(
      toward: palette.text, until: ChromePalette.minimumContrast, on: [background]
    ).color
    if let tint {
      paint(tintLayer, tint.color)
      backgrounds.append(tintLayer)
    }
    if row.hasKeyboard {
      paint(highlight, card.color)
      highlight.borderColor = palette.accent.color.cgColor
      backgrounds.append(highlight)
    }
    if row.zoomSelected {
      zoomOutline.borderColor = palette.accentText.color.cgColor
      backgrounds.append(zoomOutline)
    }
    if let progress, let wash {
      let percent = progress.state == "error" ? 100 : min(max(progress.percent ?? 0, 0), 100)
      progressFilled = CGFloat(percent) / 100
      paint(progressWash, wash.fill.color)
      backgrounds.append(progressClip)
    }
    if row.isTinted {
      paint(edgeBar, PaneAppearance.borderColor(state: row.state))
      backgrounds.append(edgeBar)
    }
    for (index, layer) in backgrounds.enumerated() {
      self.layer?.insertSublayer(layer, at: UInt32(index))
    }

    if !row.isPane, let machine = row.machine, let color = NSColor(hex: machine.color) {
      paint(swatch, color)
      layer?.addSublayer(swatch)
    }

    switch row.kind {
    case .machine, .hidden:
      name.font = .systemFont(ofSize: 10, weight: .semibold)
      name.stringValue = row.label.uppercased()
      name.textColor = dim
      // A folded Hidden caption is the only one carrying a state: the most urgent of the panes
      // it is folded over.
      if row.isHiddenCaption, !row.state.isEmpty {
        paint(dot, SidebarModel.dotColor(state: row.state))
        layer?.addSublayer(dot)
      }
      if row.isMachine, !row.subtitle.isEmpty {
        subtitle.stringValue = row.subtitle
        subtitle.textColor = dim
        addSubview(subtitle)
      }
    case .tab(let reached):
      // Its own press is the whole of its chord: a caption is somewhere you go, not a step on the
      // way to a pane. The tab on screen is named in full and the ones behind it are quieter, and
      // it sits on the raised panel - where you are looking, which in a two-region window is not
      // where you are typing and so is not the accent.
      name.font = .systemFont(ofSize: 11, weight: row.onScreen ? .semibold : .regular)
      name.stringValue = row.label
      name.textColor = bandColors?.text.color ?? (row.onScreen ? palette.text.color : dim)
      draw(tabPress: reached, press: 0, in: row, palette: palette)
      let control = FoldControl(folded: row.folded, tint: dim)
      control.onPressed = { [weak self] in
        guard let self, let shown else { return }
        onFoldToggled?(shown)
      }
      addSubview(control)
      foldControl = control
      if row.folded { drawFoldedPanes(row.foldedPanes, text: bandColors?.text.color ?? dim) }
    case .pane(let first, let second):
      draw(tabPress: first, press: second, in: row, palette: palette)
      // A pane no region is showing is reachable, not absent - dimming it says "not here yet"
      // rather than "gone", which is the difference between a row worth clicking and one that
      // looks broken.
      let color =
        row.onScreen && !row.coveredByZoom
        ? palette.text.pushed(
          toward: palette.text, until: ChromePalette.minimumContrast, on: [background]
        ).color
        : dim
      name.textColor = color
      name.attributedStringValue = Self.firstLine(
        for: row, color: color, background: background, chrome: chrome)
      if !row.callsign.isEmpty, let hue = chrome.personalHue(row.paneColor) {
        let colors = chrome.callsignChip(hue: hue, on: background, text: palette.text)
        let chip = callsignChip ?? CallsignChip()
        chip.show(
          Self.firstLine(for: row, color: colors.text.color, includesBadges: false),
          fill: colors.background)
        if let agent = row.agent, !agent.pluginBadges.isEmpty {
          chipBadges.attributedStringValue = Self.badges(
            agent, color: color, background: background, chrome: chrome)
          addSubview(chipBadges)
        }
        callsignChip = chip
        addSubview(chip)
        name.isHidden = true
      }
      if !row.state.isEmpty {
        icon.show(state: row.state, color: PaneAppearance.borderColor(state: row.state))
        layer?.addSublayer(icon)
      }
      if let machine = row.machine {
        let tag = MachineTag(name: machine.daemon, color: NSColor(hex: machine.color), text: dim)
        addSubview(tag)
        machineTag = tag
      }
      if SidebarModel.hasTaskLine(row) {
        let task = NSMutableAttributedString(
          string: row.taskLine,
          attributes: [
            .font: taskField.font ?? .systemFont(ofSize: 11),
            .foregroundColor: color,
            .paragraphStyle: Self.truncating(.byTruncatingTail),
          ])
        if let subtitle = row.agent?.pluginSubtitle {
          let length = (subtitle.text as NSString).length
          task.addAttribute(
            .foregroundColor, value: subtitle.legibleColor(color, on: background, chrome: chrome),
            range: NSRange(location: task.length - length, length: length))
        }
        taskField.attributedStringValue = task
        addSubview(taskField)
      }
      drawStateLine(of: row, palette: palette, background: background, dim: dim)
      if let status = row.agent?.pluginStatus {
        statusField.stringValue = status.text
        statusField.textColor = status.legibleColor(dim, on: background, chrome: chrome)
        statusField.toolTip = status.text
        statusField.isHidden = false
        addSubview(statusField)
      }
      if !row.isHelper, !row.helpers.isEmpty {
        let pills = HelperPillsView(helpers: row.helpers, open: row.helpersOpen, tint: dim)
        pills.onPressed = { [weak self] in
          guard let self, let shown else { return }
          onHelpersToggled?(shown)
        }
        pills.onMenu = { [weak self] in
          guard let self, let shown else { return nil }
          return onHelpersMenu?(shown)
        }
        addSubview(pills)
        self.pills = pills
      }
    }
    showMarks(SidebarModel.accessories(of: row))
    for case let badge as ConversationBadge in marks {
      let accent = palette.accentText.pushed(
        toward: palette.text, until: ChromePalette.minimumContrast, on: [background])
      badge.recolor(unread: accent.color, quiet: dim)
    }
    for case let badge as CountBadge in marks { badge.recolor(palette) }

    if row.isPane {
      // The whole of what is known, on hover and to VoiceOver, which otherwise hears a name and
      // nothing of the icon beside it.
      let details = SidebarModel.details(of: row)
      toolTip = details
      name.toolTip = details
      taskField.toolTip = details
      stateField.toolTip = details
      subtitle.toolTip = details
      setAccessibilityElement(true)
      setAccessibilityRole(.staticText)
      setAccessibilityLabel(details)
    } else if let summary = SidebarModel.summary(of: row) {
      // A folded caption stands in for the rows it hides, so it says what they would have.
      toolTip = nil
      name.toolTip = summary
      setAccessibilityElement(true)
      setAccessibilityRole(.staticText)
      setAccessibilityLabel(summary)
    } else {
      toolTip = nil
      // A machine row's subtitle is what its restart cost, which the heading has no line for.
      name.toolTip = row.subtitle.isEmpty ? row.label : "\(row.label): \(row.subtitle)"
      setAccessibilityElement(false)
      setAccessibilityRole(nil)
      setAccessibilityLabel(nil)
    }
    resolveColors()
    needsLayout = true
  }

  /// The icons of the panes a folded caption stands in for, so a blocked agent inside still shows.
  /// Laid out later, when the room is known.
  private func drawFoldedPanes(_ panes: [SidebarModel.FoldedPane], text: NSColor) {
    foldIcons = panes.filter { !$0.state.isEmpty }.map { pane in
      let icon = StateIcon()
      icon.show(state: pane.state, color: PaneAppearance.borderColor(state: pane.state))
      layer?.addSublayer(icon)
      return icon
    }
    foldMore.font = .systemFont(ofSize: 10, weight: .semibold)
    foldMore.textColor = text
    foldMore.isHidden = true
  }

  /// Which corners of the raised panel a row at `place` rounds: the top ones of its first row and
  /// the bottom ones of its last, so the rows read as one rectangle.
  private static func corners(of place: SidebarModel.TabBlock.Place) -> CACornerMask {
    let top: CACornerMask = [.layerMinXMaxYCorner, .layerMaxXMaxYCorner]
    let bottom: CACornerMask = [.layerMinXMinYCorner, .layerMaxXMinYCorner]
    switch place {
    case .top: return top
    case .bottom: return bottom
    case .middle: return []
    case .only: return top.union(bottom)
    }
  }

  /// The line saying what a pane's state wants you to know, then its directory.
  ///
  /// The state's word is in its own color for the states that ask for somebody or want a look, at
  /// a contrast the palette has checked against the tint behind it; everything else is quiet,
  /// because a calm agent's row is there to say where it is.
  private func drawStateLine(
    of row: SidebarModel.Row, palette: ChromePalette.Surface, background: RGB, dim: NSColor
  ) {
    let hasWhere = !row.directoryName.isEmpty
    if !row.stateLine.isEmpty {
      let loud = row.tier == .asks || row.tier == .look
      let color = loud ? palette.stateText[row.state] : nil
      let word =
        color?.pushed(
          toward: palette.text, until: ChromePalette.minimumContrast, on: [background]
        ).color ?? dim
      stateText = NSAttributedString(
        string: row.stateLine,
        attributes: [
          // Digits of one width, so that a minute passing does not move what follows the time, or
          // leave out a directory that the minute before had room for.
          .font: NSFont.monospacedDigitSystemFont(
            ofSize: 11, weight: loud ? .semibold : .regular),
          .foregroundColor: word, .paragraphStyle: Self.truncating(.byTruncatingTail),
        ])
      stateSeparator = NSAttributedString(
        string: " · ",
        attributes: [
          .font: NSFont.systemFont(ofSize: 11), .foregroundColor: dim,
          .paragraphStyle: Self.truncating(.byTruncatingTail),
        ])
      showState(beforeDirectory: hasWhere)
      addSubview(stateField)
    }
    if hasWhere {
      directoryField.stringValue = row.directoryName
      directoryField.textColor = dim
      directoryField.toolTip = SidebarModel.abbreviated(row.directory, home: row.home)
      addSubview(directoryField)
    }
  }

  private func showState(beforeDirectory: Bool) {
    let line = stateLine(beforeDirectory: beforeDirectory)
    if !stateField.attributedStringValue.isEqual(to: line) {
      stateField.attributedStringValue = line
    }
  }

  private func stateLine(beforeDirectory: Bool) -> NSAttributedString {
    let line = NSMutableAttributedString(attributedString: stateText)
    if beforeDirectory { line.append(stateSeparator) }
    return line
  }

  /// The width the state is given before anything else on its line: all of the state, except that
  /// one going on to a message or to what it waits on may be cut after its first word.
  private func stateReservePoints(beforeDirectory: Bool) -> CGFloat {
    guard stateField.superview != nil, stateText.length > 0, let word = shown?.stateWord else {
      return 0
    }
    let paddingPoints =
      stateField.fittingSize.width - stateField.attributedStringValue.size().width
    let whole = ceil(stateLine(beforeDirectory: beforeDirectory).size().width + paddingPoints)
    guard word != stateText.string else { return whole }
    let attributes = stateText.attributes(at: 0, effectiveRange: nil)
    let wordPoints = (word + "…" as NSString).size(withAttributes: attributes).width
    return min(whole, max(SidebarRowView.stateFloor, ceil(wordPoints + paddingPoints)))
  }

  private static func gapPoints(before mark: NSView) -> CGFloat {
    mark is ContextBar ? 8 : SidebarRowView.markGap
  }

  /// Leaves the context bar out of a line that also has the state on it when the two do not fit in
  /// `widthPoints`: the hover text says how full the context is.
  private func fitContextBar(inWidthOf widthPoints: CGFloat) {
    let marksWidthPoints = marks.reduce(0) {
      $0 + $1.fittingSize.width + Self.gapPoints(before: $1)
    }
    let fits = widthPoints - marksWidthPoints >= stateReservePoints(beforeDirectory: false)
    for case let bar as ContextBar in marks { bar.isHidden = !fits }
  }

  /// Puts the state and the directory in what `room` the line's other parts left them. The state
  /// has its reserve first, and a directory left too little to read is left out, since its hover
  /// text and the pane's header have it.
  private func layoutState(in room: CGRect, centered: (NSSize, CGFloat, CGFloat) -> CGRect) {
    let hasDirectory = directoryField.superview != nil
    let directorySize = hasDirectory ? directoryField.fittingSize : .zero
    let directoryWanted = ceil(directorySize.width)
    let reserve = stateReservePoints(beforeDirectory: hasDirectory)
    var directoryWidth = min(directoryWanted, max(0, room.width - reserve))
    directoryField.isHidden = directoryWidth < min(directoryWanted, SidebarRowView.directoryFloor)
    if directoryField.isHidden { directoryWidth = 0 }
    var x = room.minX
    if stateField.superview != nil {
      showState(beforeDirectory: hasDirectory && !directoryField.isHidden)
      let size = stateField.fittingSize
      let width = min(ceil(size.width), max(0, room.width - directoryWidth))
      stateField.frame = centered(size, x, width)
      x += width
    }
    if hasDirectory { directoryField.frame = centered(directorySize, x, directoryWidth) }
  }

  /// A pane's first line: its callsign, in a style of its own - or the whole label for a pane
  /// with no callsign. `withBeside` adds what the core puts beside the callsign, the pane's name or
  /// its directory and harness, for a pane's header, which has the one line; an entry in the list
  /// says those on lines of their own.
  ///
  /// Monospaced and semibold, because the callsign is the pane's handle rather than a
  /// description of it, and a renamed pane keeps it: it reads as the same kind of thing on every
  /// row whatever follows it. Neutral in color, since the one color a row has to give is its
  /// state's (Fencil `agent-identity-colors`).
  static func firstLine(
    for row: SidebarModel.Row, color: NSColor, withBeside: Bool = false,
    background: RGB? = nil, chrome: ChromePalette? = nil, includesBadges: Bool = true
  ) -> NSAttributedString {
    let plain: [NSAttributedString.Key: Any] = [
      .font: NSFont.systemFont(ofSize: 12, weight: .regular), .foregroundColor: color,
      .paragraphStyle: truncating(.byTruncatingTail),
    ]
    let line = NSMutableAttributedString(
      string: row.callsign.isEmpty ? row.label : row.callsign,
      attributes: row.callsign.isEmpty
        ? plain
        : [
          .font: NSFont.monospacedSystemFont(ofSize: 11.5, weight: .semibold),
          .foregroundColor: color, .paragraphStyle: truncating(.byTruncatingTail),
        ])
    if includesBadges, let agent = row.agent {
      line.append(badges(agent, color: color, background: background, chrome: chrome))
    }
    if withBeside, !row.callsign.isEmpty, !row.besideCallsign.isEmpty {
      line.append(NSAttributedString(string: "  \(row.besideCallsign)", attributes: plain))
    }
    return line
  }

  static func badges(
    _ agent: PaneAgent, color: NSColor, background: RGB?, chrome: ChromePalette?
  ) -> NSAttributedString {
    let text = NSMutableAttributedString()
    for badge in agent.pluginBadges {
      text.append(
        NSAttributedString(
          string: "  \(badge.text)",
          attributes: [
            .font: NSFont.systemFont(ofSize: 10, weight: .medium),
            .foregroundColor: badge.legibleColor(color, on: background, chrome: chrome),
            .paragraphStyle: truncating(.byTruncatingTail),
          ]))
    }
    return text
  }

  /// A paragraph style that ends a line that does not fit with an ellipsis.
  ///
  /// An attributed string carries its own paragraph style, whose default wraps by word and so
  /// overrides the field's `lineBreakMode`: in a one-line field the cut text then simply stops,
  /// with nothing to say it was cut.
  static func truncating(_ mode: NSLineBreakMode) -> NSParagraphStyle {
    let style = NSMutableParagraphStyle()
    style.lineBreakMode = mode
    return style
  }

  /// Replaces the trailing marks, unless they are the ones already drawn.
  private func showMarks(_ wanted: [SidebarModel.Accessory]) {
    guard wanted != accessories else { return }
    accessories = wanted
    for mark in marks {
      mark.removeFromSuperview()
    }
    marks = wanted.map(SidebarRowView.mark(for:))
    for mark in marks {
      addSubview(mark)
      if let badge = mark as? ConversationBadge {
        badge.onPressed = { [weak self] in
          guard let conversation = self?.shown?.conversation else { return }
          self?.onGroupPicked?(conversation.daemon, conversation.group)
        }
        badge.onMenu = { [weak self] in
          guard let conversation = self?.shown?.conversation else { return nil }
          return self?.onConversationMenu?(conversation)
        }
      }
    }
  }

  private func paint(_ layer: CALayer, _ color: NSColor) {
    layerColors.append((layer, color))
  }

  private func resolveColors() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      for (layer, color) in layerColors {
        layer.backgroundColor = color.cgColor
      }
      icon.resolve()
      for folded in foldIcons { folded.resolve() }
      // A bar kept across a reload of the config file keeps the colors it was made with otherwise.
      for case let bar as ContextBar in marks { bar.resolveColors() }
    }
  }

  /// Drawn again rather than only repainted, because what depends on the appearance here is the
  /// palette - the tint, the raised panel and the keycaps are computed for it - and a row is cheap.
  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    if let shown { show(shown) } else { resolveColors() }
  }

  /// One trailing mark, drawn small and quiet: the icon says what the agent is doing, and these
  /// only add to it.
  private static func mark(for accessory: SidebarModel.Accessory) -> NSView {
    switch accessory {
    case .unreadable:
      return symbol("eye.slash", tint: .tertiaryLabelColor, saying: "cannot read the screen")
    case .programReported:
      return symbol(
        "text.bubble", tint: .tertiaryLabelColor, saying: "state written by a program in the pane")
    case .bell:
      return symbol("bell.fill", tint: .secondaryLabelColor, saying: "the bell rang")
    case .subagents(let count):
      return CountBadge(count: count, saying: count == 1 ? "1 sub-agent" : "\(count) sub-agents")
    case .conversation(let unread, let toYou):
      return ConversationBadge(unread: unread, toYou: toYou)
    case .context(let used):
      return ContextBar(used: used)
    case .quiet:
      return symbol("bell.slash", tint: .tertiaryLabelColor, saying: "quiet")
    case .member:
      return symbol(
        "bubble.left.and.bubble.right", tint: .secondaryLabelColor,
        saying: "in the conversation shown")
    case .hiddenPanes(let count):
      return CountBadge(
        count: count, saying: count == 1 ? "1 hidden pane" : "\(count) hidden panes")
    case .disclosure(let collapsed):
      return symbol(
        collapsed ? "chevron.right" : "chevron.down", tint: .tertiaryLabelColor,
        saying: collapsed ? "show hidden panes" : "fold hidden panes")
    }
  }

  static func symbol(_ name: String, tint: NSColor, saying: String) -> NSView {
    let image = NSImage(systemSymbolName: name, accessibilityDescription: saying)?
      .withSymbolConfiguration(.init(pointSize: 9, weight: .regular))
    let view = NSImageView(image: image ?? NSImage())
    view.contentTintColor = tint
    return view
  }

  /// The chord that reaches this row, drawn as keycaps as well as the icon rather than instead of
  /// it: before a caption's name, and at the far edge of a pane's first line.
  ///
  /// The icon is what the row is for and the chord is how to get there, so a row wants both. Zero
  /// draws no key, which is what a press a row does not have carries - the tab column in a window
  /// of one tab, and both columns on a pane nothing reaches.
  ///
  /// One function for every kind of row, because a chord means one thing wherever it lands and
  /// two implementations of "draw the chord" would be two chances for them to look different
  /// depending on which row they were on.
  ///
  /// **Every press is at full contrast** (Fencil `row-whole-chord`): the tab digit repeating down a
  /// group used to recede, and was too faint to find at a glance, which is what a chord is drawn
  /// for. The second press of a chord already begun is the one the next keystroke can make, and is
  /// drawn live.
  ///
  /// A caption reserving a column draws no key in it and still advances past it, which is what
  /// keeps every caption's label on one edge.
  private func draw(
    tabPress first: Int, press second: Int, in row: SidebarModel.Row,
    palette: ChromePalette.Surface
  ) {
    let hasFirst = SidebarRowView.pressable(first)
    let hasSecond = SidebarRowView.pressable(second)
    reservesFirst = hasFirst || row.reservedPresses >= 1
    reservesSecond = hasSecond || row.reservedPresses >= 2
    if hasFirst {
      let key = KeycapView(digit: first)
      key.show(digit: first, live: false, surface: palette)
      addSubview(key)
      firstKey = key
    }
    if hasSecond {
      let key = KeycapView(digit: second)
      key.show(digit: second, live: row.isSecondPress, surface: palette)
      addSubview(key)
      secondKey = key
    }
  }

  /// Whether a press is one of the nine ⌘1 to ⌘9 name.
  ///
  /// The core sends nothing else, and this is the shell agreeing rather than deciding: a digit
  /// drawn beside a row that no key can produce would be worse than an unlabelled row.
  nonisolated static func pressable(_ press: Int) -> Bool {
    (1...9).contains(press)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  static let dotSize: CGFloat = 7
  private static let blockInset: CGFloat = 3
  private static let blockRadius: CGFloat = 6
  /// Between two trailing marks, and between the last of them and the text.
  static let markGap: CGFloat = 4
  /// The corners of the card a row draws: its highlight, its tint and its progress wash.
  static let cardRadius: CGFloat = 8
  /// A point smaller than a state dot, so the two read as different kinds of mark.
  static let swatchSize: CGFloat = 6
  static let inset: CGFloat = 8
  static let indent: CGFloat = 10
  /// Between the two keycaps of one chord: close enough to read as one address rather than as two
  /// columns that happen to be adjacent.
  static let keyGap: CGFloat = 2
  /// Where a pane row's content starts and stops, in from the list's edges: inside the raised
  /// panel and inside the tint.
  static let paneInset: CGFloat = 16
  static let paneTrailing: CGFloat = 14
  /// Where a tab caption's keys start, beside its fold control.
  static let captionInset: CGFloat = 20
  /// A pane entry's lines, top to bottom, the space between two of them and above and below them
  /// all. `SidebarModel.height(of:)` is their sum.
  static let firstLineHeight: CGFloat = 16
  static let textLineHeight: CGFloat = 15
  static let pillsLineHeight: CGFloat = 14
  static let lineGap: CGFloat = 1
  static let entryPadding: CGFloat = 5
  /// Between a line's text and what sits at its far edge.
  static let edgeGap: CGFloat = 6
  /// The least a pane's state phrase keeps of its line when it is cut.
  static let stateFloor: CGFloat = 56
  /// The least of a machine's tag worth drawing: a row too short for that much leaves it out, and
  /// its hover text still names the machine.
  static let tagFloor: CGFloat = 28
  /// The least of a plugin's status worth drawing in the list; its hover text says the rest.
  static let statusFloor: CGFloat = 24
  /// The least of a directory's name worth drawing.
  static let directoryFloor: CGFloat = 24

  /// The part of a row of `bounds` its highlight and tint fill: the card a person sees as the
  /// row, in from the list's edges, further inside a tab's raised panel.
  static func card(in bounds: CGRect, inTabBlock: Bool) -> CGRect {
    bounds.insetBy(dx: inTabBlock ? 10 : 4, dy: 1)
  }

  override func layout() {
    super.layout()
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }
    if let place = shown?.tabBlock?.place {
      layoutTabBlock(place)
    }
    let marked = Self.card(in: bounds, inTabBlock: shown?.tabBlock != nil)
    highlight.frame = marked
    zoomOutline.frame = marked.insetBy(dx: 2, dy: 2)
    if isPaneRow {
      layoutPaneRow(marked: marked)
    } else {
      layoutOtherRow()
    }
  }

  private func layoutTabBlock(_ place: SidebarModel.TabBlock.Place) {
    outlineLayer.frame = bounds
    let top = place == .top || place == .only
    let bottom = place == .bottom || place == .only
    let minX = bounds.minX + Self.blockInset
    let maxX = bounds.maxX - Self.blockInset
    let minY = bounds.minY + (bottom ? 1.5 : 0)
    let maxY = bounds.maxY - (top ? 1.5 : 0)
    guard maxX > minX, maxY > minY else {
      outlineLayer.path = nil
      panelLayer.frame = .zero
      return
    }
    panelLayer.frame = CGRect(x: minX, y: minY, width: maxX - minX, height: maxY - minY)
    // Where the outline joins another row, put its rounded end past this layer's clip.
    let strokeMinY = minY - (bottom ? 0 : Self.blockRadius)
    let strokeMaxY = maxY + (top ? 0 : Self.blockRadius)
    let stroke = CGRect(x: minX, y: strokeMinY, width: maxX - minX, height: strokeMaxY - strokeMinY)
    outlineLayer.path = CGPath(
      roundedRect: stroke, cornerWidth: Self.blockRadius, cornerHeight: Self.blockRadius,
      transform: nil)
  }

  /// Where a key column starts, advancing `left` past each column the row reserves.
  private func placeKeys(from left: inout CGFloat) {
    let top = (bounds.height - KeycapView.height) / 2
    func place(_ key: KeycapView?) {
      key?.frame = CGRect(x: left, y: top, width: KeycapView.width, height: KeycapView.height)
      left += KeycapView.width
    }
    if reservesFirst {
      place(firstKey)
      if reservesSecond { left += SidebarRowView.keyGap }
    }
    if reservesSecond { place(secondKey) }
  }

  private func layoutPaneRow(marked: CGRect) {
    tintLayer.frame = marked
    // A helper's one line is too short for the inset an entry's edge takes.
    let edgeInset: CGFloat = shown?.isHelper == true ? 3 : 7
    edgeBar.frame = CGRect(
      x: marked.minX, y: marked.minY + edgeInset, width: 3, height: marked.height - edgeInset * 2)

    let iconLeft = SidebarRowView.paneInset + CGFloat(indent - 1) * SidebarRowView.indent
    let textLeft = iconLeft + StateIcon.size + 7
    let right = bounds.width - SidebarRowView.paneTrailing

    // Lines are handed out from the top, each a slot its text is centered in.
    var top = bounds.height - SidebarRowView.entryPadding
    func slot(_ height: CGFloat) -> CGRect {
      top -= height
      defer { top -= SidebarRowView.lineGap }
      return CGRect(x: textLeft, y: top, width: max(0, right - textLeft), height: height)
    }
    func centered(_ size: NSSize, in line: CGRect, x: CGFloat, width: CGFloat) -> CGRect {
      CGRect(
        x: x, y: line.minY + ((line.height - size.height) / 2).rounded(), width: max(0, width),
        height: size.height)
    }
    layoutProgress(in: marked)
    let isHelper = shown?.isHelper ?? false
    // A helper's one line is as tall as its row, so its text sits in the middle of it.
    let first =
      isHelper
      ? CGRect(x: textLeft, y: 0, width: max(0, right - textLeft), height: bounds.height)
      : slot(SidebarRowView.firstLineHeight)
    icon.frame = CGRect(
      x: iconLeft, y: (first.midY - StateIcon.size / 2).rounded(), width: StateIcon.size,
      height: StateIcon.size)

    // The chord at the far edge of the first line, where a column of them reads down the list
    // and costs the text nothing on the lines below.
    var firstRight = right
    for key in [secondKey, firstKey] {
      guard let key else { continue }
      key.frame = CGRect(
        x: firstRight - KeycapView.width, y: (first.midY - KeycapView.height / 2).rounded(),
        width: KeycapView.width, height: KeycapView.height)
      firstRight -= KeycapView.width + SidebarRowView.keyGap
    }
    if firstKey != nil || secondKey != nil {
      firstRight -= SidebarRowView.edgeGap - SidebarRowView.keyGap
    }

    if isHelper {
      layoutHelperLine(in: first, right: firstRight)
      return
    }

    // The callsign whole, then the machine's tag in what is left: the tag is cut before the
    // callsign is, and left out when too little of it would show to read.
    let nameSize = firstLineView.fittingSize
    let firstRoom = max(0, firstRight - textLeft)
    let nameWidth = min(ceil(nameSize.width), firstRoom)
    firstLineView.frame = centered(nameSize, in: first, x: textLeft, width: nameWidth)
    var afterName = textLeft + nameWidth
    if chipBadges.superview != nil {
      let size = chipBadges.fittingSize
      let width = min(ceil(size.width), max(0, firstRight - afterName))
      chipBadges.frame = centered(size, in: first, x: afterName, width: width)
      afterName += width
    }
    if let tag = machineTag {
      let size = tag.fittingSize
      let spare = firstRight - afterName - SidebarRowView.edgeGap
      let width = spare >= SidebarRowView.tagFloor ? min(size.width, spare) : 0
      tag.isHidden = width == 0
      tag.frame = centered(
        size, in: first, x: afterName + SidebarRowView.edgeGap, width: width)
    }

    // Every mark at the far edge of a line, the context bar at the very edge so a column of bars
    // lines up down the list: the task line's when the entry has one, whose name or title ends in
    // an ellipsis and says all of itself on hover, and otherwise the state line's.
    func placeMarks(in line: CGRect) -> CGFloat {
      var lineRight = right
      for mark in marks.reversed() where !mark.isHidden {
        let size = mark.fittingSize
        mark.frame = centered(size, in: line, x: lineRight - size.width, width: size.width)
        lineRight -= size.width + Self.gapPoints(before: mark)
      }
      return lineRight
    }
    let hasTask = taskField.superview != nil
    fitContextBar(inWidthOf: hasTask ? .infinity : right - textLeft)
    if hasTask {
      let task = slot(SidebarRowView.textLineHeight)
      let taskRight = placeMarks(in: task)
      taskField.frame = centered(
        taskField.fittingSize, in: task, x: textLeft, width: taskRight - textLeft)
    }

    // The state, then the directory. The state is what the list is for, so everything else on its
    // line gives way to it. The directory's last part comes next: cut to "ga…ry" it says nothing.
    var state = slot(SidebarRowView.textLineHeight)
    if !hasTask { state.size.width = max(0, placeMarks(in: state) - textLeft) }
    // A plugin's status at the far edge, under the context bar, so the chord, the bar and the
    // status read as one column down the list. It comes before the directory, which says all of
    // itself on hover, and never takes the state's word.
    if statusField.superview != nil {
      let size = statusField.fittingSize
      let wanted = ceil(size.width)
      let room = state.width - stateReservePoints(beforeDirectory: false) - SidebarRowView.edgeGap
      let width = min(wanted, max(0, room))
      statusField.isHidden = width < min(wanted, SidebarRowView.statusFloor)
      if !statusField.isHidden {
        statusField.frame = centered(size, in: state, x: state.maxX - width, width: width)
        state.size.width -= width + SidebarRowView.edgeGap
      }
    }
    layoutState(
      in: CGRect(x: textLeft, y: state.minY, width: state.width, height: state.height)
    ) { size, x, width in centered(size, in: state, x: x, width: width) }

    if let pills {
      pills.frame = slot(SidebarRowView.pillsLineHeight)
    }

  }

  /// Over the card's whole height, clipped to its rounded corners, so a row that shows progress is
  /// as tall as one that does not and the rows below it never move.
  private func layoutProgress(in card: CGRect) {
    guard showsProgress else { return }
    progressClip.frame = card
    // A sliver of progress is as wide as the card's corner, which would otherwise clip it away.
    let filled = progressFilled > 0 ? max(card.width * progressFilled, Self.cardRadius) : 0
    progressWash.frame = CGRect(
      x: 0, y: 0, width: min(filled, card.width), height: card.height)
  }

  /// A helper listed under its parent's entry: its callsign, then its state or else its directory,
  /// with its marks at the far edge and a plugin's status just left of them, all on the one line.
  private func layoutHelperLine(in line: CGRect, right: CGFloat) {
    func centered(_ size: NSSize, x: CGFloat, width: CGFloat) -> CGRect {
      CGRect(
        x: x, y: line.minY + ((line.height - size.height) / 2).rounded(), width: max(0, width),
        height: size.height)
    }
    let nameSize = firstLineView.fittingSize
    var beforeStatePoints = ceil(nameSize.width) + SidebarRowView.edgeGap
    if chipBadges.superview != nil { beforeStatePoints += ceil(chipBadges.fittingSize.width) }
    fitContextBar(inWidthOf: right - line.minX - beforeStatePoints)
    var lineRight = right
    for mark in marks.reversed() where !mark.isHidden {
      let size = mark.fittingSize
      mark.frame = centered(size, x: lineRight - size.width, width: size.width)
      lineRight -= size.width + Self.gapPoints(before: mark)
    }
    machineTag?.isHidden = true
    let nameWidth = min(ceil(nameSize.width), max(0, lineRight - line.minX))
    firstLineView.frame = centered(nameSize, x: line.minX, width: nameWidth)
    var cursor = line.minX + nameWidth
    if chipBadges.superview != nil {
      let size = chipBadges.fittingSize
      let width = min(ceil(size.width), max(0, lineRight - cursor))
      chipBadges.frame = centered(size, x: cursor, width: width)
      cursor += width
    }
    cursor += SidebarRowView.edgeGap
    // The status on the same terms as an entry's: after the callsign and the state's word, before
    // the directory, and left out rather than cut to something unreadable.
    if statusField.superview != nil {
      let size = statusField.fittingSize
      let wanted = ceil(size.width)
      let room =
        lineRight - cursor - stateReservePoints(beforeDirectory: false) - SidebarRowView.edgeGap
      let width = min(wanted, max(0, room))
      statusField.isHidden = width < min(wanted, SidebarRowView.statusFloor)
      if !statusField.isHidden {
        statusField.frame = centered(size, x: lineRight - width, width: width)
        lineRight -= width + SidebarRowView.edgeGap
      }
    }
    layoutState(
      in: CGRect(
        x: cursor, y: line.minY, width: max(0, lineRight - cursor), height: line.height)
    ) { size, x, width in centered(size, x: x, width: width) }
  }

  private func layoutOtherRow() {
    var left = SidebarRowView.inset + CGFloat(indent) * SidebarRowView.indent
    if let control = foldControl {
      control.frame = CGRect(
        x: 4, y: (bounds.height - FoldControl.height) / 2, width: FoldControl.width,
        height: FoldControl.height)
      left = SidebarRowView.captionInset
    }
    // Keys, then dot, then label, laid out from a running left edge rather than each from
    // `left`, because a row can carry both: the chord says how to reach the row and the dot says
    // why you would want to.
    var textLeft = left
    placeKeys(from: &textLeft)
    if reservesFirst || reservesSecond { textLeft += 7 }
    if dot.superlayer != nil {
      dot.frame = CGRect(
        x: textLeft, y: (bounds.height - SidebarRowView.dotSize) / 2,
        width: SidebarRowView.dotSize, height: SidebarRowView.dotSize)
      textLeft += SidebarRowView.inset + SidebarRowView.dotSize
    }
    // The marks from the trailing edge in, each centred on the row as the dot is, so a column of
    // them reads straight down the list whatever each row's second line does.
    var right = bounds.width - SidebarRowView.inset
    if swatch.superlayer != nil {
      let size = SidebarRowView.swatchSize
      swatch.frame = CGRect(
        x: right - size, y: (bounds.height - size) / 2, width: size, height: size)
      right -= size + SidebarRowView.markGap
    }
    for mark in marks.reversed() {
      let size = mark.fittingSize
      mark.frame = CGRect(
        x: right - size.width, y: (bounds.height - size.height) / 2, width: size.width,
        height: size.height)
      right -= size.width + SidebarRowView.markGap
    }
    if !foldIcons.isEmpty { layoutFoldedIcons(from: textLeft, right: &right) }
    // Sized to the text and then centred, rather than given the whole row. A label draws its
    // text at the top of whatever frame it is handed, so a full-height frame puts the words
    // above the dot beside them - which reads as the dot being wrong rather than the text.
    let width = max(0, right - textLeft)
    let textHeight = min(bounds.height, name.fittingSize.height)
    guard subtitle.superview != nil else {
      name.frame = CGRect(
        x: textLeft, y: (bounds.height - textHeight) / 2, width: width, height: textHeight)
      return
    }
    // Two lines share the row: the pair is centred together, so a one-line row and a two-line
    // row read as the same list rather than as two lists.
    let secondHeight = min(bounds.height, subtitle.fittingSize.height)
    let top = (bounds.height - textHeight - secondHeight) / 2
    name.frame = CGRect(x: textLeft, y: top + secondHeight, width: width, height: textHeight)
    subtitle.frame = CGRect(x: textLeft, y: top, width: width, height: secondHeight)
  }
}

@MainActor
final class CallsignChip: NSView {
  private static let padding: CGFloat = 3
  private let label = NSTextField(labelWithString: "")
  private(set) var fill = RGB.black

  override init(frame: CGRect) {
    super.init(frame: frame)
    wantsLayer = true
    layer?.cornerRadius = 3
    layer?.masksToBounds = true
    addSubview(label)
  }

  convenience init() {
    self.init(frame: .zero)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  func show(_ text: NSAttributedString, fill: RGB) {
    self.fill = fill
    label.attributedStringValue = text
    layer?.backgroundColor = fill.color.cgColor
    needsLayout = true
  }

  override var fittingSize: CGSize {
    let text = label.fittingSize
    return CGSize(width: ceil(text.width) + Self.padding * 2, height: ceil(text.height))
  }

  override func layout() {
    super.layout()
    label.frame = CGRect(
      x: Self.padding, y: 0,
      width: max(0, bounds.width - Self.padding * 2), height: bounds.height)
  }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

extension SidebarRowView {
  /// Puts as many of a folded caption's icons at its trailing edge as leave the name room, and a
  /// count of the rest.
  fileprivate func layoutFoldedIcons(from textLeft: CGFloat, right: inout CGFloat) {
    let step = StateIcon.size + 4
    let nameRoom: CGFloat = 60
    let states = foldIcons.map(\.state)
    let available = max(0, right - textLeft - nameRoom)
    var fit = SidebarModel.foldedIcons(states: states, capacity: Int(available / step))
    var moreWidth: CGFloat = 0
    if fit.more > 0 {
      foldMore.stringValue = "+\(fit.more)"
      moreWidth = ceil(foldMore.fittingSize.width) + 4
      fit = SidebarModel.foldedIcons(
        states: states, capacity: Int(max(0, available - moreWidth) / step))
      foldMore.stringValue = "+\(fit.more)"
      moreWidth = ceil(foldMore.fittingSize.width) + 4
    }
    for (index, icon) in foldIcons.enumerated() { icon.isHidden = !fit.shown.contains(index) }
    if fit.more == 0 { foldMore.removeFromSuperview() }
    if fit.more > 0 {
      if foldMore.superview == nil { addSubview(foldMore) }
      foldMore.isHidden = false
      let size = foldMore.fittingSize
      foldMore.frame = CGRect(
        x: right - size.width, y: (bounds.height - size.height) / 2, width: size.width,
        height: size.height)
      right -= moreWidth
    }
    var x = right - step * CGFloat(fit.shown.count) + 4
    for index in fit.shown {
      foldIcons[index].frame = CGRect(
        x: x, y: ((bounds.height - StateIcon.size) / 2).rounded(), width: StateIcon.size,
        height: StateIcon.size)
      x += step
    }
    right -= step * CGFloat(fit.shown.count) + 4
  }
}

/// A pane's helpers on its entry: a pill each, and at the far edge how many there are with a
/// chevron that says whether they are listed under it (Fencil `helper-pills`).
///
/// A pill's height and fill say its helper's state without its color. Tall for a helper that is
/// blocked or stuck, short for one that is done, between them for the calm states; solid for the
/// three that want somebody, an outline for the calm ones and dashed for the two Zeno cannot
/// read, as `StateIcon` draws them. They stay in the order the roster lists them, so a pill keeps
/// its place while its state changes, and when they do not all fit the most urgent are the ones
/// kept (`SidebarModel.foldedIcons`).
@MainActor
final class HelperPillsView: NSView {
  static let pillWidth: CGFloat = 6
  static let pillGap: CGFloat = 2

  /// How tall a helper's pill is.
  static func pillHeight(state: String) -> CGFloat {
    switch SidebarModel.Tier(state: state) {
    case .asks: 14
    case .look: 6
    case .calm, .absent: 10
    }
  }

  let helpers: [SidebarModel.HelperPill]
  let isOpen: Bool
  var onPressed: (() -> Void)?
  var onMenu: (() -> NSMenu?)?

  private let bars: [CAShapeLayer]
  private let more = NSTextField(labelWithString: "")
  private let count = NSTextField(labelWithString: "")
  private let chevron: NSView

  /// The states of the pills drawn now, in order, and the count of those that did not fit (nil
  /// when all did). Meaningful after layout, which is what decides the room.
  var shownStates: [String] { zip(helpers, bars).filter { !$0.1.isHidden }.map(\.0.state) }
  var shownMore: String? { more.isHidden ? nil : more.stringValue }
  var pillFrames: [CGRect] { bars.filter { !$0.isHidden }.map(\.frame) }
  var shownCount: String { count.stringValue }

  init(helpers: [SidebarModel.HelperPill], open: Bool, tint: NSColor) {
    self.helpers = helpers
    isOpen = open
    bars = helpers.map { _ in CAShapeLayer() }
    chevron = SidebarRowView.symbol(
      open ? "chevron.down" : "chevron.right", tint: tint,
      saying: open ? "fold helpers" : "show helpers")
    super.init(frame: .zero)
    wantsLayer = true
    for bar in bars {
      bar.actions = ["path": NSNull(), "position": NSNull(), "bounds": NSNull()]
      layer?.addSublayer(bar)
    }
    for label in [more, count] {
      label.font = .monospacedDigitSystemFont(ofSize: 10, weight: .semibold)
      label.textColor = tint
      addSubview(label)
    }
    more.isHidden = true
    count.stringValue = String(helpers.count)
    addSubview(chevron)
    let words = SidebarModel.helpersSummary(helpers)
    setAccessibilityElement(true)
    setAccessibilityRole(.button)
    setAccessibilityLabel("\(words), \(open ? "listed" : "folded")")
    resolveColors()
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override func layout() {
    super.layout()
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    defer { CATransaction.commit() }

    let chevronSize = chevron.fittingSize
    chevron.frame = CGRect(
      x: bounds.width - chevronSize.width, y: (bounds.height - chevronSize.height) / 2,
      width: chevronSize.width, height: chevronSize.height)
    let countSize = count.fittingSize
    count.frame = CGRect(
      x: chevron.frame.minX - 1 - ceil(countSize.width),
      y: (bounds.height - countSize.height) / 2, width: ceil(countSize.width),
      height: countSize.height)

    let step = Self.pillWidth + Self.pillGap
    let states = helpers.map(\.state)
    let room = max(0, count.frame.minX - SidebarRowView.edgeGap)
    func capacity(leaving taken: CGFloat) -> Int { Int(max(0, room - taken + Self.pillGap) / step) }
    var fit = SidebarModel.foldedIcons(states: states, capacity: capacity(leaving: 0))
    var moreWidth: CGFloat = 0
    if fit.more > 0 {
      // The count's own width decides how many fit beside it, and how many fit decides the count,
      // so it is measured at its widest first.
      more.stringValue = "+\(helpers.count)"
      moreWidth = ceil(more.fittingSize.width) + 3
      fit = SidebarModel.foldedIcons(states: states, capacity: capacity(leaving: moreWidth))
      more.stringValue = "+\(fit.more)"
    }
    more.isHidden = fit.more == 0

    removeAllToolTips()
    var x: CGFloat = 0
    for (index, bar) in bars.enumerated() {
      bar.isHidden = !fit.shown.contains(index)
      guard !bar.isHidden else { continue }
      let height = Self.pillHeight(state: states[index])
      bar.frame = CGRect(
        x: x, y: ((bounds.height - height) / 2).rounded(), width: Self.pillWidth, height: height)
      draw(bar, state: states[index])
      addToolTip(
        CGRect(x: x - 1, y: 0, width: step, height: bounds.height), owner: self,
        userData: UnsafeMutableRawPointer(bitPattern: index + 1))
      x += step
    }
    if fit.more > 0 {
      let size = more.fittingSize
      more.frame = CGRect(
        x: x + 1, y: (bounds.height - size.height) / 2, width: ceil(size.width),
        height: size.height)
    }
  }

  /// One pill's shape for its state: solid, an outline, or a dashed outline.
  private func draw(_ bar: CAShapeLayer, state: String) {
    let line: CGFloat = 1.5
    switch SidebarModel.Tier(state: state) {
    case .asks, .look:
      bar.path = CGPath(
        roundedRect: bar.bounds, cornerWidth: 2, cornerHeight: 2, transform: nil)
      bar.lineWidth = 0
      bar.lineDashPattern = nil
    case .calm, .absent:
      bar.path = CGPath(
        roundedRect: bar.bounds.insetBy(dx: line / 2, dy: line / 2), cornerWidth: 1.5,
        cornerHeight: 1.5, transform: nil)
      bar.lineWidth = line
      bar.lineDashPattern = SidebarModel.Tier(state: state) == .absent ? [2, 1.5] : nil
    }
  }

  private func resolveColors() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      for (helper, bar) in zip(helpers, bars) {
        let color = PaneAppearance.borderColor(state: helper.state).cgColor
        let solid = StateIcon.isFilled(state: helper.state)
        bar.fillColor = solid ? color : nil
        bar.strokeColor = solid ? nil : color
      }
    }
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    resolveColors()
  }

  /// Every point of it is the pills', so a press on them is not a press on the row.
  override func hitTest(_ point: NSPoint) -> NSView? {
    bounds.contains(convert(point, from: superview)) ? self : nil
  }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    onPressed?()
  }

  override func menu(for event: NSEvent) -> NSMenu? {
    onMenu?()
  }

  /// What VoiceOver's press does, since it does not send the view a mouse event.
  override func accessibilityPerformPress() -> Bool {
    guard let onPressed else { return false }
    onPressed()
    return true
  }

  /// What hovering the pill at `index` says.
  func toolTip(forPill index: Int) -> String? {
    helpers.indices.contains(index) ? SidebarModel.details(of: helpers[index]) : nil
  }
}

extension HelperPillsView: NSViewToolTipOwner {
  nonisolated func view(
    _ view: NSView, stringForToolTip tag: NSView.ToolTipTag, point: NSPoint,
    userData data: UnsafeMutableRawPointer?
  ) -> String {
    let index = Int(bitPattern: data) - 1
    return MainActor.assumeIsolated { toolTip(forPill: index) ?? "" }
  }
}

/// A tab caption's fold control: a chevron that turns, in a view of its own so that a click on it
/// folds the tab and a click anywhere else on the caption still shows it.
@MainActor
final class FoldControl: NSView {
  static let width: CGFloat = 16
  static let height: CGFloat = 16

  let isFolded: Bool
  var onPressed: (() -> Void)?

  init(folded: Bool, tint: NSColor) {
    isFolded = folded
    super.init(frame: .zero)
    let words = folded ? "unfold tab" : "fold tab"
    let image = NSImage(
      systemSymbolName: folded ? "chevron.right" : "chevron.down", accessibilityDescription: words)?
      .withSymbolConfiguration(.init(pointSize: 9, weight: .semibold))
    let symbol = NSImageView(image: image ?? NSImage())
    symbol.contentTintColor = tint
    symbol.frame = CGRect(x: 2, y: 2, width: 12, height: 12)
    addSubview(symbol)
    toolTip = words
    setAccessibilityElement(true)
    setAccessibilityRole(.button)
    setAccessibilityLabel(words)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override var fittingSize: NSSize { NSSize(width: Self.width, height: Self.height) }

  /// Every point of it is the control's, so a press on the chevron is not a press on the caption.
  override func hitTest(_ point: NSPoint) -> NSView? {
    bounds.contains(convert(point, from: superview)) ? self : nil
  }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    onPressed?()
  }
}

/// The conversation with a row's agent, as an envelope with what is unread beside it, which opens
/// the conversation when pressed (Fencil `one-to-one-on-agent-row`).
///
/// Always there on a row that has one, because the row is now the only place that conversation is
/// listed: quiet with nothing unread, and in the accent color once something waits.
@MainActor
final class ConversationBadge: NSView {
  let unread: Int
  let toYou: Int
  var onPressed: (() -> Void)?

  /// Builds the menu for a right-click on the envelope: the conversation's own, Leave Group and
  /// Delete Group, which the row it sits on has no other place for.
  var onMenu: (() -> NSMenu?)?

  private let envelope = NSImageView()
  private let count = NSTextField(labelWithString: "")

  /// What the pointer and VoiceOver are told.
  static func words(unread: Int, toYou: Int) -> String {
    switch (unread, toYou) {
    case (0, _): return "Open your conversation"
    case (let unread, 0): return "Open your conversation: \(unread) unread"
    case (let unread, let toYou):
      return "Open your conversation: \(unread) unread, \(toYou) to you"
    }
  }

  init(unread: Int, toYou: Int) {
    self.unread = unread
    self.toYou = toYou
    super.init(frame: .zero)
    let image = NSImage(systemSymbolName: "envelope.fill", accessibilityDescription: nil)?
      .withSymbolConfiguration(.init(pointSize: 10, weight: .regular))
    envelope.image = image
    addSubview(envelope)
    if unread > 0 {
      count.stringValue = String(unread)
      count.font = .monospacedDigitSystemFont(ofSize: 10, weight: .semibold)
      addSubview(count)
    }
    let words = Self.words(unread: unread, toYou: toYou)
    toolTip = words
    setAccessibilityElement(true)
    setAccessibilityRole(.button)
    setAccessibilityLabel(words)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  func recolor(unread accent: NSColor, quiet: NSColor) {
    let tint = unread > 0 ? accent : quiet
    envelope.contentTintColor = tint
    count.textColor = tint
  }

  static let envelopeWidth: CGFloat = 13
  static let height: CGFloat = 14

  override var fittingSize: NSSize {
    NSSize(
      width: Self.envelopeWidth + (unread > 0 ? 2 + ceil(count.fittingSize.width) : 0),
      height: Self.height)
  }

  override func layout() {
    super.layout()
    envelope.frame = CGRect(x: 0, y: 0, width: Self.envelopeWidth, height: bounds.height)
    let text = count.fittingSize
    count.frame = CGRect(
      x: Self.envelopeWidth + 2, y: (bounds.height - text.height) / 2, width: ceil(text.width),
      height: text.height)
  }

  /// Every point of it is the badge's, so a press on it is not a press on the row.
  override func hitTest(_ point: NSPoint) -> NSView? {
    bounds.contains(convert(point, from: superview)) ? self : nil
  }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    onPressed?()
  }

  override func menu(for event: NSEvent) -> NSMenu? {
    onMenu?()
  }

  /// What VoiceOver's press does, since it does not send the view a mouse event.
  override func accessibilityPerformPress() -> Bool {
    guard let onPressed else { return false }
    onPressed()
    return true
  }
}

/// The machine a pane is on, as a small outlined tag with its color in a corner of it.
@MainActor
final class MachineTag: NSView {
  private let label = NSTextField(labelWithString: "")
  private let swatch = CALayer()
  private let color: NSColor?

  init(name: String, color: NSColor?, text: NSColor) {
    self.color = color
    super.init(frame: .zero)
    wantsLayer = true
    layer?.cornerRadius = 4
    layer?.borderWidth = 1
    swatch.cornerRadius = 1.5
    label.stringValue = name
    label.font = .systemFont(ofSize: 10.5, weight: .regular)
    label.textColor = text
    label.lineBreakMode = .byTruncatingTail
    addSubview(label)
    toolTip = "on \(name)"
    resolveColors()
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  private var showsSwatch: Bool { color != nil }

  override var fittingSize: NSSize {
    let text = label.fittingSize
    return NSSize(width: ceil(text.width) + (showsSwatch ? 17 : 10), height: 15)
  }

  override func layout() {
    super.layout()
    let text = label.fittingSize
    var left: CGFloat = 5
    if showsSwatch {
      if swatch.superlayer == nil { layer?.addSublayer(swatch) }
      swatch.frame = CGRect(x: left, y: (bounds.height - 5) / 2, width: 5, height: 5)
      left += 7
    }
    label.frame = CGRect(
      x: left, y: (bounds.height - text.height) / 2, width: max(0, bounds.width - left - 5),
      height: text.height)
  }

  private func resolveColors() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.borderColor = NSColor.separatorColor.cgColor
      swatch.backgroundColor = color?.cgColor
    }
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    resolveColors()
  }
}

/// A count drawn the way Mail draws an unread one - sub-agents running, messages unread: a number
/// in a capsule, quiet enough to skip and plain enough to read at a glance.
@MainActor
final class CountBadge: NSView {
  private let label = NSTextField(labelWithString: "")

  /// The number it shows.
  let count: Int

  init(count: Int, saying: String) {
    self.count = count
    super.init(frame: .zero)
    wantsLayer = true
    label.stringValue = String(count)
    label.font = .monospacedDigitSystemFont(ofSize: 9, weight: .semibold)
    label.alignment = .center
    addSubview(label)
    setAccessibilityLabel(saying)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override var fittingSize: NSSize {
    let text = label.fittingSize
    return NSSize(width: max(text.width + 8, 14), height: 13)
  }

  override func layout() {
    super.layout()
    layer?.cornerRadius = bounds.height / 2
    let text = label.fittingSize
    label.frame = CGRect(
      x: 0, y: (bounds.height - text.height) / 2, width: bounds.width, height: text.height)
  }

  func recolor(_ palette: ChromePalette.Surface) {
    label.textColor = palette.keycapText.color
    layer?.backgroundColor = palette.keycapFill.color.cgColor
  }
}

/// How full a row's agent's context is, as a short bar that turns red as it fills: read at a
/// glance down a column of them, where a percentage would have to be read. The percentage is on
/// hover.
@MainActor
final class ContextBar: NSView {
  /// Long enough to read a fill against its track without waiting for it to turn red.
  static let width: CGFloat = 32
  static let height: CGFloat = 4

  /// Percent, 0 to 100.
  let used: Float
  private let track = CALayer()
  private let fill = CALayer()

  /// What the fill is painted in now, for the tests.
  var fillColor: CGColor? { fill.backgroundColor }

  init(used: Float) {
    self.used = min(max(used, 0), 100)
    super.init(frame: .zero)
    wantsLayer = true
    track.cornerRadius = Self.height / 2
    fill.cornerRadius = Self.height / 2
    layer?.addSublayer(track)
    layer?.addSublayer(fill)
    let words = "\(Int(self.used.rounded()))% of its context used"
    setAccessibilityLabel(words)
    toolTip = words
    resolveColors()
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  override var fittingSize: NSSize { NSSize(width: Self.width, height: Self.height) }

  override func layout() {
    super.layout()
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    track.frame = bounds
    fill.frame = CGRect(
      x: 0, y: 0, width: bounds.width * CGFloat(used / 100), height: bounds.height)
    CATransaction.commit()
  }

  /// Its colors move from `[colors] context_empty` toward `context_full` as it fills, as the ring
  /// they replace did, so a person who repainted the ends still has them.
  func resolveColors() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      track.backgroundColor = NSColor.quaternaryLabelColor.cgColor
      fill.backgroundColor = SidebarModel.contextColor(used: used).cgColor
    }
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    resolveColors()
  }
}
