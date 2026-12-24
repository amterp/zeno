import AppKit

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
/// and ⌃N) to move, Return to pick, Escape to leave. Or a field alone, where Return gives what was
/// typed.
///
/// Knows nothing about what it lists. Whoever shows it answers each query with rows and is told
/// which one was picked, so the same panel serves the omni bar and a plugin's prompts.
@MainActor
final class PickerPanel: NSObject, NSTextFieldDelegate, NSTableViewDataSource,
  NSTableViewDelegate, NSWindowDelegate
{
  /// Rows for what is typed. Called on every keystroke, and once with "" on opening.
  var onQuery: (String) -> [PickerRow] = { _ in [] }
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

  /// Puts the panel on screen, gives its field the keyboard, and takes it off. Replaced in tests,
  /// which open no window and give no text field the keyboard.
  var present: @MainActor (NSPanel, NSWindow) -> Void = { panel, window in
    window.addChildWindow(panel, ordered: .above)
    panel.orderFront(nil)
  }
  var giveKeyboard: @MainActor (NSPanel, NSView) -> Void = { panel, field in
    panel.makeKeyAndOrderFront(nil)
    panel.makeFirstResponder(field)
  }
  var retire: @MainActor (NSPanel, NSWindow?, _ returningKeyboard: Bool) -> Void = {
    panel, window, returningKeyboard in
    window?.removeChildWindow(panel)
    panel.orderOut(nil)
    if returningKeyboard { window?.makeKey() }
  }

  private(set) var rows: [PickerRow] = []
  private(set) var selection = PickerSelection()
  /// Whether it is open. Not whether it is visible: it is hidden while Zeno is behind.
  private(set) var isShown = false

  /// Where the open panel is on screen, or nil while it is closed or hidden.
  var frameOnScreen: CGRect? {
    guard isShown, let panel, panel.isVisible else { return nil }
    return panel.frame
  }
  private var takesText = false
  private var panel: KeyPanel?
  private weak var parent: NSWindow?
  let field = NSTextField()
  let headingTitle = NSTextField(wrappingLabelWithString: "")
  let headingSource = NSTextField(labelWithString: "")
  /// Said in the list's place when nothing matches what is typed.
  let emptyNote = NSTextField(labelWithString: "No matches")
  private let table = NSTableView()
  private let scroll = NSScrollView()
  private var palette: ChromePalette.Surface?

  static let width: CGFloat = 600
  static let rowHeight: CGFloat = 40
  static let fieldHeight: CGFloat = 44
  static let visibleRows = 10
  static let headingLines = 4
  static let listInsetPoints: CGFloat = 8
  static var minimumResultsHeightPoints: CGFloat { fieldHeight + rowHeight + listInsetPoints }
  /// How far below the top of the window it opens.
  static let topInset: CGFloat = 72

  /// Opens it over `window`, empty, with the keyboard in its field unless told to leave that where
  /// it is.
  func show(
    over window: NSWindow, placeholder: String, heading: Heading? = nil, takesText: Bool = false,
    takingKeyboard: Bool = true, text: String = ""
  ) {
    parent = window
    isShown = true
    self.takesText = takesText
    let panel = self.panel ?? makePanel()
    field.placeholderString = placeholder
    field.stringValue = text
    field.setAccessibilityLabel(heading.map(\.title) ?? "Search")
    headingTitle.stringValue = heading?.title ?? ""
    headingTitle.isHidden = heading == nil
    headingSource.stringValue = heading?.source ?? ""
    headingSource.isHidden = heading?.source.isEmpty ?? true
    wearColors(of: window, on: panel)
    refresh(query: text)
    present(panel, window)
    if takingKeyboard {
      giveKeyboard(panel, field)
      // Taking the keyboard selects what the field holds, so the first key typed would replace it.
      field.currentEditor()?.selectedRange = NSRange(location: (text as NSString).length, length: 0)
    }
    onGeometryChanged()
  }

  /// Takes the colors now in force, if it is open. A closed one takes them as it opens.
  func recolor() {
    guard isShown, let panel, let parent else { return }
    wearColors(of: parent, on: panel)
    table.reloadData()
    showSelection()
  }

  private func wearColors(of window: NSWindow, on panel: NSPanel) {
    let surface = ChromePalette.current(for: window.effectiveAppearance).list
    palette = surface
    panel.appearance = window.effectiveAppearance
    panel.backgroundColor = surface.background.color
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
    retire(panel, parent, returningKeyboard)
    onGeometryChanged()
    return true
  }

  var holdsKeyboard: Bool { panel?.isKeyWindow ?? false }

  /// Puts the keyboard in the field, if it is open and does not have it.
  func takeKeyboard() {
    guard isShown, let panel, !holdsKeyboard else { return }
    giveKeyboard(panel, field)
  }

  func refresh(keepingSelection find: () -> Int?) {
    guard isShown else { return }
    refresh(query: field.currentEditor()?.string ?? field.stringValue, selected: find)
  }

  private func refresh(query: String, selected: () -> Int? = { 0 }) {
    rows = takesText ? [] : onQuery(query)
    emptyNote.isHidden = takesText || !rows.isEmpty
    selection.replace(count: rows.count, selected: selected())
    table.reloadData()
    showSelection()
    resize()
  }

  private func pick() {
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

  private func showSelection() {
    guard let index = selection.index else {
      table.deselectAll(nil)
      return
    }
    table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false)
    table.scrollRowToVisible(index)
  }

  /// As tall as its rows, up to `visibleRows`, keeping its top edge where it opened.
  private func resize() {
    guard let panel, let parent else { return }
    let width = min(Self.width, parent.frame.width - 40)
    let inset: CGFloat = 14
    let sourceWidth =
      headingSource.isHidden ? 0 : min(ceil(headingSource.intrinsicContentSize.width), width / 3)
    let titleWidth = width - 2 * inset - sourceWidth - 10
    let titleHeight = headingTitle.isHidden ? 0 : headingHeight(width: titleWidth)
    let headingHeight = headingTitle.isHidden ? 0 : titleHeight + 10
    let rowLimit =
      maximumHeightPoints.map {
        max(
          1, floor(($0 - headingHeight - Self.fieldHeight - Self.listInsetPoints) / Self.rowHeight))
      } ?? CGFloat(Self.visibleRows)
    let lines = emptyNote.isHidden ? rows.count : 1
    let shown = min(CGFloat(min(lines, Self.visibleRows)), rowLimit)
    let listHeight = shown * Self.rowHeight + (lines == 0 ? 0 : Self.listInsetPoints)
    let height = headingHeight + Self.fieldHeight + listHeight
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
    scroll.frame = NSRect(x: 0, y: 4, width: width, height: listHeight)
    let noteHeight = ceil(emptyNote.intrinsicContentSize.height)
    emptyNote.frame = NSRect(
      x: inset, y: ((listHeight - noteHeight) / 2).rounded(), width: width - 2 * inset,
      height: noteHeight)
    if panel.frame != oldFrame { onGeometryChanged() }
  }

  private func headingHeight(width: CGFloat) -> CGFloat {
    let unbounded = NSRect(x: 0, y: 0, width: width, height: .greatestFiniteMagnitude)
    let needed = headingTitle.cell?.cellSize(forBounds: unbounded).height ?? 0
    let line = NSLayoutManager().defaultLineHeight(for: .systemFont(ofSize: 13, weight: .semibold))
    return min(max(ceil(needed), 16), ceil(line) * CGFloat(Self.headingLines))
  }

  private func makePanel() -> KeyPanel {
    // A nonactivating window is used while another app is active, so what opens over it has to
    // show and take the keyboard then too.
    let usedInactive = parent?.styleMask.contains(.nonactivatingPanel) == true
    let panel = KeyPanel(
      contentRect: NSRect(x: 0, y: 0, width: Self.width, height: Self.fieldHeight),
      styleMask: usedInactive ? [.borderless, .nonactivatingPanel] : [.borderless],
      backing: .buffered, defer: false)
    panel.isFloatingPanel = true
    panel.hidesOnDeactivate = !usedInactive
    if usedInactive, let parent { panel.collectionBehavior = parent.collectionBehavior }
    panel.hasShadow = true
    panel.isOpaque = false
    panel.delegate = self
    let content = NSView()
    content.wantsLayer = true
    content.layer?.cornerRadius = 10
    content.layer?.masksToBounds = true
    panel.contentView = content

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
    self.panel = panel
    return panel
  }

  @objc private func clicked() {
    guard table.clickedRow >= 0 else { return }
    selection.select(table.clickedRow)
    pick()
  }

  // MARK: The field

  func controlTextDidChange(_ notification: Notification) {
    refresh(query: field.stringValue)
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
    var changed = IndexSet()
    if let before { changed.insert(before) }
    if let after = selection.index { changed.insert(after) }
    table.reloadData(forRowIndexes: changed, columnIndexes: IndexSet(integer: 0))
    showSelection()
  }

  // MARK: The list

  func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

  func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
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

/// A borderless panel that can still take the keyboard, which AppKit refuses one by default.
private final class KeyPanel: NSPanel {
  override var canBecomeKey: Bool { true }
}

/// One row: a state icon or nothing, the lead and title on the first line, the detail under them,
/// and a chord at the trailing edge.
@MainActor
private final class PickerRowView: NSTableCellView {
  static let identifier = NSUserInterfaceItemIdentifier("picker-row")

  private let icon = StateIcon()
  private let first = NSTextField(labelWithString: "")
  private let second = NSTextField(labelWithString: "")
  private let chord = NSTextField(labelWithString: "")
  private var highlight: NSColor = .clear

  init() {
    super.init(frame: .zero)
    identifier = Self.identifier
    wantsLayer = true
    layer?.cornerRadius = 6
    layer?.addSublayer(icon)
    for label in [first, second, chord] {
      label.lineBreakMode = .byTruncatingTail
      label.maximumNumberOfLines = 1
      addSubview(label)
    }
    second.font = .systemFont(ofSize: 11)
    chord.font = .systemFont(ofSize: 12)
    chord.alignment = .right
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
    switch row.accessory {
    case .state(let state):
      icon.isHidden = false
      icon.show(state: state, color: (surface.stateText[state] ?? surface.dimText).color)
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
    icon.resolve()
  }

  private func resolveColors() {
    effectiveAppearance.performAsCurrentDrawingAppearance {
      layer?.backgroundColor = highlight.cgColor
    }
  }

  override func layout() {
    super.layout()
    let inset: CGFloat = 14
    let iconWidth = StateIcon.size + 10
    let chordWidth: CGFloat = chord.stringValue.isEmpty ? 0 : 90
    let textX = inset + (icon.isHidden ? 0 : iconWidth)
    let textWidth = bounds.width - textX - inset - chordWidth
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
