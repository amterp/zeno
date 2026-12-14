import AppKit

/// The row above a URL canvas's page: Back, Forward, Reload or Stop, the address, and Open in
/// Browser, with a line under it when the page has something to say. Deliberately no more than
/// that: a URL canvas is a page beside a terminal, not a browser.
@MainActor
final class CanvasStrip: NSView, NSTextFieldDelegate {
  static let rowHeight: CGFloat = 28
  static let noticeHeight: CGFloat = 24

  let back = CanvasStrip.button("chevron.left", "Back")
  let forward = CanvasStrip.button("chevron.right", "Forward")
  let reload = CanvasStrip.button("arrow.clockwise", "Reload")
  let openOutside = CanvasStrip.button("safari", "Open in Browser")
  let field = NSTextField(string: "")
  let notice = NSTextField(labelWithString: "")
  let noticeAction = NSButton(title: "Open in Browser", target: nil, action: nil)

  var onStep: ((CanvasStep) -> Void)?
  /// Enter in the address field, with what it held.
  var onAddress: ((String) -> Void)?
  /// Esc in the address field, after the address shown is back in it.
  var onLeaveField: (() -> Void)?
  var onOpenOutside: (() -> Void)?
  var onNoticeAction: (() -> Void)?

  private var address = ""
  private var isLoading = false

  override init(frame: NSRect) {
    super.init(frame: frame)
    for (button, action) in [
      (back, #selector(goBack)), (forward, #selector(goForward)),
      (reload, #selector(reloadOrStop)), (openOutside, #selector(openInBrowser)),
      (noticeAction, #selector(openNotice)),
    ] {
      button.target = self
      button.action = action
      addSubview(button)
    }
    noticeAction.bezelStyle = .inline
    noticeAction.controlSize = .small
    field.controlSize = .small
    field.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
    field.bezelStyle = .roundedBezel
    field.usesSingleLineMode = true
    field.lineBreakMode = .byTruncatingTail
    field.placeholderString = "Address"
    field.setAccessibilityLabel("Address")
    field.delegate = self
    addSubview(field)
    notice.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
    notice.textColor = .secondaryLabelColor
    notice.lineBreakMode = .byTruncatingTail
    addSubview(notice)
    show(notice: nil, offersBrowser: false)
  }

  required init?(coder: NSCoder) {
    fatalError("muster builds its views in code")
  }

  private static func button(_ symbol: String, _ label: String) -> NSButton {
    let button = NSButton(
      image: NSImage(systemSymbolName: symbol, accessibilityDescription: label) ?? NSImage(),
      target: nil, action: nil)
    button.isBordered = false
    button.toolTip = label
    button.setAccessibilityLabel(label)
    return button
  }

  var height: CGFloat { Self.rowHeight + (notice.isHidden ? 0 : Self.noticeHeight) }
  var isEditing: Bool { field.currentEditor() != nil }

  override func layout() {
    super.layout()
    let row = NSRect(
      x: 0, y: bounds.maxY - Self.rowHeight, width: bounds.width, height: Self.rowHeight)
    let side: CGFloat = 24
    var x: CGFloat = 4
    for button in [back, forward, reload] {
      button.frame = NSRect(x: x, y: row.minY + 2, width: side, height: side)
      x += side
    }
    openOutside.frame = NSRect(x: row.maxX - side - 4, y: row.minY + 2, width: side, height: side)
    field.frame = NSRect(
      x: x + 4, y: row.minY + 4, width: max(0, openOutside.frame.minX - x - 8), height: 20)
    noticeAction.sizeToFit()
    let actionWidth = noticeAction.isHidden ? 0 : noticeAction.frame.width + 8
    noticeAction.frame = NSRect(
      x: bounds.width - actionWidth, y: 3, width: max(0, actionWidth - 8), height: 18)
    notice.frame = NSRect(
      x: 8, y: 4, width: max(0, bounds.width - actionWidth - 16), height: 16)
  }

  /// What the page is at. The address is left alone while somebody is typing one.
  func show(address: String, canGoBack: Bool, canGoForward: Bool, isLoading: Bool) {
    self.address = address
    self.isLoading = isLoading
    if !isEditing { field.stringValue = address }
    back.isEnabled = canGoBack
    forward.isEnabled = canGoForward
    let label = isLoading ? "Stop" : "Reload"
    reload.image = NSImage(
      systemSymbolName: isLoading ? "xmark" : "arrow.clockwise", accessibilityDescription: label)
    reload.toolTip = label
    reload.setAccessibilityLabel(label)
  }

  func show(notice text: String?, offersBrowser: Bool) {
    notice.stringValue = text ?? ""
    notice.isHidden = text == nil
    noticeAction.isHidden = text == nil || !offersBrowser
    needsLayout = true
  }

  func focusField(in window: NSWindow) {
    window.makeFirstResponder(field)
    field.currentEditor()?.selectAll(nil)
  }

  func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
    switch command {
    case #selector(NSResponder.insertNewline(_:)):
      onAddress?(field.stringValue)
      return true
    case #selector(NSResponder.cancelOperation(_:)):
      field.abortEditing()
      field.stringValue = address
      onLeaveField?()
      return true
    default:
      return false
    }
  }

  @objc private func goBack() { onStep?(.back) }
  @objc private func goForward() { onStep?(.forward) }
  @objc private func reloadOrStop() { onStep?(.reload) }
  @objc private func openInBrowser() { onOpenOutside?() }
  @objc private func openNotice() { onNoticeAction?() }
}
