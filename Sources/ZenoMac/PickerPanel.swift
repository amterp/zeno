import AppKit
import SwiftUI

/// One row a picker shows.
///
/// Generic on purpose: the omni bar fills it with panes and actions, and a plugin's `ui.pick` with
/// whatever it lists (Fencil `lua-ui-and-cli-surfaces`).
struct PickerRow: Equatable {
  enum Accessory: Equatable {
    case none
    /// An agent state, drawn as the agent list draws it.
    case state(String)
    /// A chord, spelled as the menu spells it: `⌘⇧K`.
    case chord(String)
  }

  /// Drawn first and heavier: a pane's callsign. Empty for a row with none.
  var lead: String = ""
  var title: String
  /// The dimmer second line. Empty for a one-line row.
  var detail: String = ""
  var accessory: Accessory = .none
  /// Dimmer words at the trailing edge of the title's own line.
  var aside: String = ""
  /// The heading it is listed under, drawn above the first of the rows in a run that share one.
  /// Empty for none.
  var section: String = ""
  /// Whether its checkbox is ticked. Nil for a row with no checkbox.
  var isTicked: Bool?
}

/// Which row is highlighted, in a list that is replaced on every keystroke.
///
/// A value of its own so the arithmetic is testable without a window: a new list puts the
/// highlight back on its first row, and moving past either end wraps, as Spotlight's does.
struct PickerSelection: Equatable {
  private(set) var count = 0
  private(set) var index: Int?

  mutating func replace(count: Int, selected: Int? = 0) {
    self.count = count
    index = selected.flatMap { (0..<count).contains($0) ? $0 : nil }
  }

  mutating func move(by step: Int) {
    guard count > 0 else { return }
    let from = index ?? (step > 0 ? -1 : count)
    index = ((from + step) % count + count) % count
  }

  mutating func select(_ row: Int) {
    if (0..<count).contains(row) { index = row }
  }
}

/// A search field over a list, floating at the top of a window: type to narrow, ↑ and ↓ (or ⌃P
/// and ⌃N) to move, Return to pick, Escape to leave. Or a list of checkboxes, where Tab or a click
/// ticks one and Return accepts them all. Or a field alone, where Return gives what was typed.
///
/// Knows nothing about what it lists. Whoever shows it answers each query with rows and is told
/// which one was picked, so the same panel serves the omni bar and a plugin's prompts.
@MainActor
final class PickerPanel: NSObject, NSTextFieldDelegate, NSTableViewDataSource,
  NSTableViewDelegate, NSWindowDelegate
{
  /// Rows for what is typed. Called on every keystroke, and once with "" on opening.
  var onQuery: (String) -> [PickerRow] = { _ in [] }
  /// The row to highlight in the last answer.
  var startsOn: () -> Int? = { 0 }
  /// The row picked, by its position in the last answer. The panel has closed by then.
  var onPick: (Int) -> Void = { _ in }
  /// What was typed, from a panel shown to take text. The panel has closed by then.
  var onText: (String) -> Void = { _ in }
  /// Left with nothing picked or typed. The panel has closed by then.
  var onDismiss: () -> Void = {}
  var onGeometryChanged: () -> Void = {}
  var maximumHeightPoints: CGFloat? {
    didSet {
      if isShown && maximumHeightPoints != oldValue { resize() }
    }
  }
  /// Whether it closes when the keyboard goes elsewhere, as a menu does.
  var closesOnLosingTheKeyboard = true

  /// A line above the field saying what is asked, and who asks.
  struct Heading: Equatable {
    var title: String
    var source: String
  }

  /// What a list of checkboxes asks of whoever shows it, who keeps the ticks: a row ticked may be
  /// one that what is typed no longer lists.
  struct Ticking {
    var count: () -> Int
    /// Ticks or unticks a row, by its position in the last answer.
    var toggle: (Int) -> Void
    /// Return was pressed. The panel has closed by then.
    var accept: () -> Void
  }

  /// Puts the panel on screen, gives its field the keyboard, and takes it off. Replaced in tests,
  /// which open no window and give no text field the keyboard.
  var present: @MainActor (NSPanel, NSWindow) -> Void = { KeyPanel.present($0, over: $1) }
  var giveKeyboard: @MainActor (NSPanel, NSView) -> Void = { KeyPanel.giveKeyboard($0, to: $1) }
  var retire: @MainActor (NSPanel, NSWindow?, _ returningKeyboard: Bool) -> Void = {
    KeyPanel.retire($0, from: $1, returningKeyboard: $2)
  }

  private(set) var rows: [PickerRow] = []
  /// What was typed when `rows` were asked for.
  private(set) var listedQuery: String?
  private(set) var selection = PickerSelection()

  /// A line of the list: a row, or the heading over a run of them, which nothing highlights.
  enum Line: Equatable {
    case heading(String)
    case row(Int)
  }
  private(set) var lines: [Line] = []
  /// Whether it is open. Not whether it is visible: it is hidden while Zeno is behind.
  private(set) var isShown = false

  /// Where the open panel is on screen, or nil while it is closed or hidden.
  var frameOnScreen: CGRect? {
    guard isShown, let panel, panel.isVisible else { return nil }
    return panel.frame
  }
  private var takesText = false
  private var ticking: Ticking?
  private var rowHeight = PickerPanel.rowHeight
  private var panel: KeyPanel?
  private weak var parent: NSWindow?
  private var parentResizes: (any NSObjectProtocol)?
  let field = NSTextField()
  let headingTitle = NSTextField(wrappingLabelWithString: "")
  let headingSource = NSTextField(labelWithString: "")
  /// Said in the list's place when nothing matches what is typed.
  let emptyNote = NSTextField(labelWithString: "No matches")
  private let table = NSTableView()
  private let scroll = NSScrollView()
  private let footer = NSHostingView(rootView: AnyView(EmptyView()))
  private var palette: ChromePalette.Surface?

  static let width: CGFloat = 600
  static let rowHeight: CGFloat = 40
  /// For rows of one line.
  static let compactRowHeight: CGFloat = 32
  static let sectionHeight: CGFloat = 28
  static let footerHeight: CGFloat = 36
  static let fieldHeight: CGFloat = 44
  static let visibleRows = 10
  static let headingLines = 4
  static let listInsetPoints: CGFloat = 8
  static var minimumResultsHeightPoints: CGFloat { fieldHeight + rowHeight + listInsetPoints }
  /// How far below the top of the window it opens.
  static let topInset: CGFloat = 72
  /// The least it leaves of the window at its sides, together, and below it.
  static let sideInsets: CGFloat = 40
  static let bottomInset: CGFloat = 20

  /// Opens it over `window`, empty, with the keyboard in its field unless told to leave that where
  /// it is.
  func show(
    over window: NSWindow, placeholder: String, heading: Heading? = nil, takesText: Bool = false,
    ticking: Ticking? = nil, rowHeight: CGFloat = PickerPanel.rowHeight,
    takingKeyboard: Bool = true, text: String = ""
  ) {
    parent = window
    isShown = true
    self.takesText = takesText
    self.ticking = ticking
    self.rowHeight = rowHeight
    let panel = self.panel ?? makePanel()
    field.placeholderString = placeholder
    field.stringValue = text
    field.setAccessibilityLabel(heading.map(\.title) ?? "Search")
    headingTitle.stringValue = heading?.title ?? ""
    headingTitle.isHidden = heading == nil
    headingSource.stringValue = heading?.source ?? ""
    headingSource.isHidden = heading?.source.isEmpty ?? true
    wearColors(of: window, on: panel)
    listedQuery = nil
    table.scroll(.zero)
    refresh(query: text, selected: startsOn)
    follow(window)
    present(panel, window)
    if takingKeyboard {
      giveKeyboard(panel, field)
      // Taking the keyboard selects what the field holds, so the first key typed would replace it.
      field.currentEditor()?.selectedRange = NSRange(location: (text as NSString).length, length: 0)
    }
    onGeometryChanged()
  }

  /// Keeps it inside a window that changes size under it.
  private func follow(_ window: NSWindow) {
    stopFollowing()
    parentResizes = NotificationCenter.default.addObserver(
      forName: NSWindow.didResizeNotification, object: window, queue: nil
    ) { [weak self] _ in
      MainActor.assumeIsolated { self?.resize() }
    }
  }

  private func stopFollowing() {
    if let parentResizes { NotificationCenter.default.removeObserver(parentResizes) }
    parentResizes = nil
  }

  /// Takes the colors now in force, if it is open. A closed one takes them as it opens.
  func recolor() {
    guard isShown, let panel, let parent else { return }
    wearColors(of: parent, on: panel)
    table.reloadData()
    drawFooter()
    showSelection()
  }

  private func wearColors(of window: NSWindow, on panel: KeyPanel) {
    let surface = ChromePalette.current(for: window.effectiveAppearance).list
    palette = surface
    panel.appearance = window.effectiveAppearance
    panel.wear(surface)
    field.textColor = surface.text.color
    // The field editor holds the text while somebody types, and took its color as it started.
    (field.currentEditor() as? NSTextView)?.textColor = surface.text.color
    headingTitle.textColor = surface.text.color
    headingSource.textColor = surface.dimText.color
    emptyNote.textColor = surface.dimText.color
  }

  /// Closes it with nothing picked, and gives the keyboard back to the window it opened over.
  func dismiss() {
    if close(returningKeyboard: true) { onDismiss() }
  }

  /// Closes it and tells nobody. False if it was not open.
  @discardableResult
  func close(returningKeyboard: Bool) -> Bool {
    guard isShown, let panel else { return false }
    isShown = false
    stopFollowing()
    retire(panel, parent, returningKeyboard)
    onGeometryChanged()
    return true
  }

  var holdsKeyboard: Bool { panel?.isKeyWindow ?? false }

  /// What the field holds now, whether or not somebody is still typing in it.
  var typedText: String { field.currentEditor()?.string ?? field.stringValue }

  /// Puts the keyboard in the field, if it is open and does not have it.
  func takeKeyboard() {
    guard isShown, let panel, !holdsKeyboard else { return }
    giveKeyboard(panel, field)
  }

  func refresh(keepingSelection find: () -> Int?) {
    guard isShown else { return }
    refresh(query: typedText, selected: find)
  }

  private func refresh(query: String, selected: () -> Int?) {
    let highlighted = selection.index
    rows = takesText ? [] : onQuery(query)
    emptyNote.isHidden = takesText || !rows.isEmpty
    selection.replace(count: rows.count, selected: selected())
    lines = Self.lines(for: rows)
    table.reloadData()
    drawFooter()
    // A list refreshed behind somebody scrolling it stays where they scrolled it.
    showSelection(scrolling: query != listedQuery || selection.index != highlighted)
    listedQuery = query
    resize()
  }

  static func lines(for rows: [PickerRow]) -> [Line] {
    var lines: [Line] = []
    var section = ""
    for (index, row) in rows.enumerated() {
      if row.section != section, !row.section.isEmpty { lines.append(.heading(row.section)) }
      section = row.section
      lines.append(.row(index))
    }
    return lines
  }

  private func lineHeight(_ line: Line) -> CGFloat {
    switch line {
    case .heading: Self.sectionHeight
    case .row: rowHeight
    }
  }

  private func drawFooter() {
    footer.isHidden = ticking == nil
    guard let ticking, let palette else { return }
    let look = PaneLook(surface: palette)
    footer.rootView = AnyView(
      TickingFooter(count: ticking.count(), onAccept: { [weak self] in self?.pick() })
        .environment(\.paneLook, look)
        .environment(\.colorScheme, look.colorScheme))
  }

  private func toggle() {
    guard let ticking, let index = selection.index else { return }
    ticking.toggle(index)
    refresh { index }
  }

  private func pick() {
    if let ticking {
      close(returningKeyboard: true)
      ticking.accept()
      return
    }
    if takesText {
      let text = field.stringValue.split(whereSeparator: \.isNewline).joined(separator: " ")
      close(returningKeyboard: true)
      onText(text)
      return
    }
    guard let index = selection.index else { return }
    close(returningKeyboard: true)
    onPick(index)
  }

  private func showSelection(scrolling: Bool = true) {
    guard let index = selection.index else {
      table.deselectAll(nil)
      return
    }
    guard let line = lines.firstIndex(of: .row(index)) else { return }
    table.selectRowIndexes(IndexSet(integer: line), byExtendingSelection: false)
    guard scrolling else { return }
    if line > 0, case .heading = lines[line - 1] { table.scrollRowToVisible(line - 1) }
    table.scrollRowToVisible(line)
  }

  /// As tall as its rows, up to `visibleRows` and what the window has room for, keeping its top
  /// edge where it opened.
  private func resize() {
    guard let panel, let parent else { return }
    let width = min(Self.width, parent.frame.width - Self.sideInsets)
    let inset: CGFloat = 14
    let sourceWidth =
      headingSource.isHidden ? 0 : min(Self.wholeWidth(headingSource), width / 3)
    let titleWidth = width - 2 * inset - sourceWidth - 10
    let titleHeight = headingTitle.isHidden ? 0 : headingHeight(width: titleWidth)
    let headingHeight = headingTitle.isHidden ? 0 : titleHeight + 10
    let footerHeight = ticking == nil ? 0 : Self.footerHeight
    let tallest = min(
      maximumHeightPoints ?? .infinity, parent.frame.height - Self.topInset - Self.bottomInset)
    let room = tallest - headingHeight - Self.fieldHeight - Self.listInsetPoints - footerHeight
    let heights = emptyNote.isHidden ? lines.map(lineHeight) : [rowHeight]
    let linesHeight = Self.whole(
      heights, within: min(room, CGFloat(Self.visibleRows) * Self.rowHeight))
    let listHeight = linesHeight + (heights.isEmpty ? 0 : Self.listInsetPoints)
    let height = headingHeight + Self.fieldHeight + listHeight + footerHeight
    let frame = NSRect(
      x: parent.frame.midX - width / 2,
      y: parent.frame.maxY - Self.topInset - height,
      width: width, height: height)
    let oldFrame = panel.frame
    panel.setFrame(frame, display: true)
    headingTitle.frame = NSRect(
      x: inset, y: height - titleHeight - 10, width: titleWidth, height: titleHeight)
    headingSource.frame = NSRect(
      x: width - inset - sourceWidth, y: height - 26, width: sourceWidth, height: 16)
    field.frame = NSRect(
      x: inset, y: height - headingHeight - Self.fieldHeight + 10, width: width - 2 * inset,
      height: 24)
    scroll.frame = NSRect(x: 0, y: footerHeight + 4, width: width, height: listHeight)
    footer.frame = NSRect(x: 0, y: 0, width: width, height: footerHeight)
    let noteHeight = ceil(emptyNote.intrinsicContentSize.height)
    emptyNote.frame = NSRect(
      x: inset, y: footerHeight + ((listHeight - noteHeight) / 2).rounded(),
      width: width - 2 * inset,
      height: noteHeight)
    if panel.frame != oldFrame { onGeometryChanged() }
  }

  /// The height of as many lines as fit whole, and of one however little room there is.
  static func whole(_ heights: [CGFloat], within room: CGFloat) -> CGFloat {
    var total: CGFloat = 0
    for height in heights {
      if total > 0, total + height > room { break }
      total += height
    }
    return total
  }

  /// The frame a label needs to show all its text. Its intrinsic width leaves out the padding its
  /// cell draws the text inside.
  static func wholeWidth(_ label: NSTextField) -> CGFloat {
    ceil(label.cell?.cellSize.width ?? label.intrinsicContentSize.width)
  }

  private func headingHeight(width: CGFloat) -> CGFloat {
    let unbounded = NSRect(x: 0, y: 0, width: width, height: .greatestFiniteMagnitude)
    let needed = headingTitle.cell?.cellSize(forBounds: unbounded).height ?? 0
    let line = NSLayoutManager().defaultLineHeight(for: .systemFont(ofSize: 13, weight: .semibold))
    return min(max(ceil(needed), 16), ceil(line) * CGFloat(Self.headingLines))
  }

  private func makePanel() -> KeyPanel {
    let content = NSView()
    let panel = KeyPanel.over(
      parent, size: NSSize(width: Self.width, height: Self.fieldHeight), content: content)
    panel.delegate = self

    field.isBordered = false
    field.drawsBackground = false
    field.focusRingType = .none
    field.font = .systemFont(ofSize: 18)
    field.usesSingleLineMode = true
    field.cell?.wraps = false
    field.cell?.isScrollable = true
    field.delegate = self
    content.addSubview(field)

    headingTitle.font = .systemFont(ofSize: 13, weight: .semibold)
    headingTitle.maximumNumberOfLines = Self.headingLines
    headingTitle.cell?.truncatesLastVisibleLine = true
    headingTitle.isSelectable = false
    headingSource.font = .systemFont(ofSize: 11)
    headingSource.alignment = .right
    headingSource.lineBreakMode = .byTruncatingTail
    content.addSubview(headingTitle)
    content.addSubview(headingSource)

    let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("row"))
    table.addTableColumn(column)
    table.headerView = nil
    table.rowHeight = Self.rowHeight
    table.intercellSpacing = .zero
    table.backgroundColor = .clear
    table.style = .plain
    table.selectionHighlightStyle = .none
    table.dataSource = self
    table.delegate = self
    table.target = self
    table.action = #selector(clicked)
    table.refusesFirstResponder = true
    scroll.documentView = table
    scroll.drawsBackground = false
    scroll.hasVerticalScroller = true
    scroll.autohidesScrollers = true
    table.autoresizingMask = [.width]
    content.addSubview(scroll)
    emptyNote.font = .systemFont(ofSize: 13)
    content.addSubview(emptyNote)
    footer.sizingOptions = []
    content.addSubview(footer)
    self.panel = panel
    return panel
  }

  @objc private func clicked() {
    click(line: table.clickedRow)
  }

  func click(line: Int) {
    guard lines.indices.contains(line), case .row(let row) = lines[line] else { return }
    selection.select(row)
    if ticking == nil { pick() } else { toggle() }
  }

  // MARK: The field

  func controlTextDidChange(_ notification: Notification) {
    refresh(query: field.stringValue, selected: startsOn)
  }

  /// The field editor's own commands, which is where ⌃N and ⌃P already arrive as moveDown: and
  /// moveUp: on this platform.
  func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
    switch command {
    case #selector(NSResponder.moveDown(_:)):
      move(by: 1)
    case #selector(NSResponder.moveUp(_:)):
      move(by: -1)
    case #selector(NSResponder.insertNewline(_:)):
      pick()
    case #selector(NSResponder.insertTab(_:)) where ticking != nil:
      toggle()
    case #selector(NSResponder.cancelOperation(_:)):
      dismiss()
    default:
      return false
    }
    return true
  }

  private func move(by step: Int) {
    let before = selection.index
    selection.move(by: step)
    let changed = IndexSet(
      [before, selection.index].compactMap { row in
        row.flatMap { lines.firstIndex(of: .row($0)) }
      })
    table.reloadData(forRowIndexes: changed, columnIndexes: IndexSet(integer: 0))
    showSelection()
  }

  // MARK: The list

  func numberOfRows(in tableView: NSTableView) -> Int { lines.count }

  func tableView(_ tableView: NSTableView, heightOfRow line: Int) -> CGFloat {
    lines.indices.contains(line) ? lineHeight(lines[line]) : rowHeight
  }

  func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row line: Int) -> NSView?
  {
    guard lines.indices.contains(line) else { return nil }
    let row: Int
    switch lines[line] {
    case .heading(let title):
      let view =
        tableView.makeView(withIdentifier: PickerSectionView.identifier, owner: nil)
        as? PickerSectionView ?? PickerSectionView()
      if let palette { view.show(title, surface: palette) }
      return view
    case .row(let index): row = index
    }
    let view =
      tableView.makeView(withIdentifier: PickerRowView.identifier, owner: nil) as? PickerRowView
      ?? PickerRowView()
    if let palette {
      view.show(rows[row], highlighted: row == selection.index, surface: palette)
    }
    return view
  }

  // MARK: The window

  func windowDidResignKey(_ notification: Notification) {
    if closesOnLosingTheKeyboard { dismiss() }
  }
}

/// What a list of checkboxes says under it: how many are ticked, and the keys.
private struct TickingFooter: View {
  let count: Int
  let onAccept: () -> Void

  @Environment(\.paneLook) private var look

  var body: some View {
    HStack(spacing: 14) {
      Text(count == 0 ? "None selected" : "\(count) selected")
        .font(.system(size: 13, weight: .semibold)).foregroundStyle(look.text)
      Spacer()
      hint("⇥", "select")
      Button(action: onAccept) { hint("↩", count == 0 ? "accept none" : "accept \(count)") }
        .buttonStyle(.plain)
    }
    .padding(.horizontal, 14)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .overlay(alignment: .top) { look.rule.frame(height: 1) }
  }

  private func hint(_ chord: String, _ does: String) -> some View {
    HStack(spacing: 6) {
      ChordCap(text: chord)
      Text(does).font(.system(size: 12)).foregroundStyle(look.dimText)
    }
    .contentShape(Rectangle())
  }
}

/// The heading over the rows of one section.
@MainActor
private final class PickerSectionView: NSTableCellView {
  static let identifier = NSUserInterfaceItemIdentifier("picker-section")
  private let title = NSTextField(labelWithString: "")

  init() {
    super.init(frame: .zero)
    identifier = Self.identifier
    title.font = .systemFont(ofSize: 11, weight: .semibold)
    title.lineBreakMode = .byTruncatingTail
    addSubview(title)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  func show(_ text: String, surface: ChromePalette.Surface) {
    title.stringValue = text
    title.textColor = surface.dimText.color
  }

  override func layout() {
    super.layout()
    title.frame = NSRect(x: 14, y: bounds.midY - 8, width: bounds.width - 28, height: 15)
  }
}

/// One row: a checkbox, a state icon or nothing, the lead and title on the first line, the detail
/// under them, and a chord or an aside at the trailing edge.
@MainActor
private final class PickerRowView: NSTableCellView {
  static let identifier = NSUserInterfaceItemIdentifier("picker-row")

  private let icon = StateIcon()
  private let first = NSTextField(labelWithString: "")
  private let second = NSTextField(labelWithString: "")
  private let chord = NSTextField(labelWithString: "")
  private let aside = NSTextField(labelWithString: "")
  private let checkbox = NSImageView()
  private var highlight: NSColor = .clear

  init() {
    super.init(frame: .zero)
    identifier = Self.identifier
    wantsLayer = true
    layer?.cornerRadius = 6
    layer?.addSublayer(icon)
    for label in [first, second, chord, aside] {
      label.lineBreakMode = .byTruncatingTail
      label.maximumNumberOfLines = 1
      addSubview(label)
    }
    second.font = .systemFont(ofSize: 11)
    chord.font = .systemFont(ofSize: 12)
    chord.alignment = .right
    aside.font = .systemFont(ofSize: 11)
    aside.alignment = .right
    checkbox.symbolConfiguration = .init(pointSize: 14, weight: .regular)
    addSubview(checkbox)
  }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  func show(_ row: PickerRow, highlighted: Bool, surface: ChromePalette.Surface) {
    let text = surface.text.color
    let lead = NSAttributedString(
      string: row.lead.isEmpty ? "" : row.lead + "  ",
      attributes: [.font: NSFont.systemFont(ofSize: 13, weight: .semibold), .foregroundColor: text])
    let title = NSAttributedString(
      string: row.title, attributes: [.font: NSFont.systemFont(ofSize: 13), .foregroundColor: text])
    let line = NSMutableAttributedString(attributedString: lead)
    line.append(title)
    first.attributedStringValue = line
    second.stringValue = row.detail
    second.textColor = surface.dimText.color
    chord.textColor = surface.dimText.color
    aside.stringValue = row.aside
    aside.textColor = surface.dimText.color
    checkbox.isHidden = row.isTicked == nil
    let isTicked = row.isTicked == true
    checkbox.image = NSImage(
      systemSymbolName: isTicked ? "checkmark.square.fill" : "square",
      accessibilityDescription: isTicked ? "selected" : "not selected")
    checkbox.contentTintColor = (isTicked ? surface.accentText : surface.dimText).color
    switch row.accessory {
    case .state(let state):
      icon.isHidden = false
      icon.show(state: state)
      chord.stringValue = ""
    case .chord(let spelled):
      icon.isHidden = true
      chord.stringValue = spelled
    case .none:
      icon.isHidden = true
      chord.stringValue = ""
    }
    highlight = highlighted ? surface.accentTint.color : .clear
    resolveColors()
    needsLayout = true
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    resolveColors()
  }

  private func resolveColors() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.backgroundColor = highlight.cgColor
      icon.resolve()
    }
  }

  override func layout() {
    super.layout()
    let inset: CGFloat = 14
    let iconWidth = StateIcon.size + 10
    let chordWidth: CGFloat = chord.stringValue.isEmpty ? 0 : 90
    let checkboxWidth: CGFloat = checkbox.isHidden ? 0 : 26
    let textX = inset + (icon.isHidden ? 0 : iconWidth) + checkboxWidth
    let room = bounds.width - textX - inset - chordWidth
    let asideWidth =
      aside.stringValue.isEmpty ? 0 : min(PickerPanel.wholeWidth(aside), room * 0.6)
    let textWidth = room - (asideWidth == 0 ? 0 : asideWidth + 12)
    checkbox.frame = NSRect(x: inset, y: bounds.midY - 8, width: 16, height: 16)
    aside.frame = NSRect(
      x: bounds.width - inset - chordWidth - asideWidth, y: bounds.midY - 8, width: asideWidth,
      height: 15)
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    icon.position = CGPoint(x: inset + StateIcon.size / 2, y: bounds.midY)
    CATransaction.commit()
    let twoLines = !second.stringValue.isEmpty
    first.frame = NSRect(
      x: textX, y: twoLines ? bounds.midY : bounds.midY - 9, width: textWidth, height: 18)
    second.frame = NSRect(x: textX, y: bounds.midY - 16, width: textWidth, height: 15)
    second.isHidden = !twoLines
    chord.frame = NSRect(
      x: bounds.width - inset - chordWidth, y: bounds.midY - 9, width: chordWidth, height: 18)
  }
}
