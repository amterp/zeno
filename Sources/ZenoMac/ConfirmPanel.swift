import AppKit
import SwiftUI

/// A question somebody answers with one button or dismisses, floating at the top of a window where
/// the picker does (`ui.confirm`; `docs/contracts.md`, section 5.9).
///
/// Return presses the button and Escape dismisses. A question the core says Return must not
/// confirm takes Command-Return, and one that has somebody type a word keeps its button off until
/// they have.
@MainActor
final class ConfirmPanel: NSObject, NSTextFieldDelegate {
  /// Confirmed, with what was typed. The panel has closed by then.
  var onConfirm: (String) -> Void = { _ in }
  /// Left unconfirmed. The panel has closed by then.
  var onDismiss: () -> Void = {}
  var onLink: (URL) -> Void = { _ in }

  /// Puts the panel on screen, gives it the keyboard, and takes it off. Replaced in tests, which
  /// open no window.
  var present: @MainActor (NSPanel, NSWindow) -> Void = { KeyPanel.present($0, over: $1) }
  var giveKeyboard: @MainActor (NSPanel, NSView) -> Void = { KeyPanel.giveKeyboard($0, to: $1) }
  var retire: @MainActor (NSPanel, NSWindow?, _ returningKeyboard: Bool) -> Void = {
    KeyPanel.retire($0, from: $1, returningKeyboard: $2)
  }

  static let width: CGFloat = 460
  /// The least room left under it in a window too short for all of its body.
  static let bottomInset: CGFloat = 24

  private(set) var isShown = false
  private(set) var question = ConfirmQuestion()
  let field = NSTextField()
  private var panel: KeyPanel?
  private weak var parent: NSWindow?

  func show(
    _ asked: Zeno_PluginConfirm, over window: NSWindow, heading: PickerPanel.Heading,
    dismissLabel: String = "Cancel", takingKeyboard: Bool = true
  ) {
    parent = window
    isShown = true
    question = ConfirmQuestion(asked, heading: heading, dismissLabel: dismissLabel)
    field.stringValue = ""
    field.setAccessibilityLabel("Type \(asked.typeToConfirm) to confirm")
    // Made anew for each question: its style depends on the window it opens over, and its views
    // hold what was typed into the last one.
    let hosting = NSHostingView(rootView: AnyView(EmptyView()))
    hosting.sizingOptions = []
    let panel = KeyPanel.over(
      window, size: NSSize(width: Self.width, height: 100), content: hosting)
    panel.onKeyDown = { [weak self] in self?.takes($0) ?? false }
    self.panel = panel
    draw()
    present(panel, window)
    if takingKeyboard { giveKeyboard(panel, keyboardView(in: panel)) }
  }

  /// Takes the colors now in force, if it is open.
  func recolor() {
    if isShown { draw() }
  }

  /// Closes it and tells nobody. False if it was not open.
  @discardableResult
  func close(returningKeyboard: Bool) -> Bool {
    guard isShown, let panel else { return false }
    isShown = false
    retire(panel, parent, returningKeyboard)
    self.panel = nil
    return true
  }

  var holdsKeyboard: Bool { panel?.isKeyWindow ?? false }

  func takeKeyboard() {
    guard isShown, let panel, !holdsKeyboard else { return }
    giveKeyboard(panel, keyboardView(in: panel))
  }

  func confirm() {
    guard let answer = question.answer, close(returningKeyboard: true) else { return }
    onConfirm(answer)
  }

  func dismiss() {
    if close(returningKeyboard: true) { onDismiss() }
  }

  /// Return, Command-Return and Escape, whichever view holds the keyboard. Any other key is left
  /// alone.
  func takes(_ event: NSEvent) -> Bool {
    // Return and Escape end an input method's composition first.
    if let editor = field.currentEditor() as? NSTextView, editor.hasMarkedText() { return false }
    let held = event.modifierFlags.intersection([.command, .control, .option, .shift])
    switch event.charactersIgnoringModifiers {
    case "\r", "\u{3}":
      let chord: NSEvent.ModifierFlags = question.asked.returnConfirms ? [] : .command
      // A Return held down since before the question opened is not an answer to it.
      if !event.isARepeat, held == chord || held == .command { confirm() }
      return true
    case "\u{1b}" where held.isEmpty:
      dismiss()
      return true
    default:
      return false
    }
  }

  func controlTextDidChange(_ notification: Notification) {
    question.typed = field.stringValue
  }

  private func keyboardView(in panel: NSPanel) -> NSView {
    question.asked.typeToConfirm.isEmpty ? panel.contentView ?? field : field
  }

  private func draw() {
    guard let panel, let parent, let hosting = panel.contentView as? NSHostingView<AnyView> else {
      return
    }
    let surface = ChromePalette.current(for: parent.effectiveAppearance).list
    panel.appearance = parent.effectiveAppearance
    panel.wear(surface)
    field.delegate = self
    field.isBordered = false
    field.drawsBackground = false
    field.focusRingType = .none
    field.font = .monospacedSystemFont(ofSize: 14, weight: .regular)
    field.textColor = surface.text.color
    (field.currentEditor() as? NSTextView)?.textColor = surface.text.color
    field.usesSingleLineMode = true
    field.cell?.wraps = false
    field.cell?.isScrollable = true

    let width = min(Self.width, parent.frame.width - 40)
    let room = max(parent.frame.height - PickerPanel.topInset - Self.bottomInset, 160)
    func content(heightPt: CGFloat?, field: NSTextField?) -> AnyView {
      AnyView(
        ConfirmContent(
          question: question, field: field, widthPt: width, heightPt: heightPt,
          onConfirm: { [weak self] in self?.confirm() },
          onDismiss: { [weak self] in self?.dismiss() }
        )
        .environment(
          \.openURL,
          OpenURLAction { [weak self] url in
            self?.onLink(url)
            return .handled
          }
        )
        .environment(\.paneLook, PaneLook(surface: surface))
        .environment(\.colorScheme, PaneLook(surface: surface).colorScheme)
        .foregroundStyle(Color(nsColor: surface.text.color)))
    }
    let measuring = NSHostingView(rootView: content(heightPt: nil, field: nil))
    let needed = ceil(measuring.fittingSize.height)
    hosting.rootView = content(heightPt: needed > room ? room : nil, field: field)
    let height = min(needed, room)
    panel.setFrame(
      NSRect(
        x: parent.frame.midX - width / 2,
        y: parent.frame.maxY - PickerPanel.topInset - height, width: width, height: height),
      display: true)
  }
}

/// One confirm and what has been typed into it.
@MainActor
final class ConfirmQuestion: ObservableObject {
  let asked: Zeno_PluginConfirm
  let heading: PickerPanel.Heading
  let dismissLabel: String
  @Published var typed = ""

  init(
    _ asked: Zeno_PluginConfirm = .init(),
    heading: PickerPanel.Heading = .init(title: "", source: ""), dismissLabel: String = "Cancel"
  ) {
    self.asked = asked
    self.heading = heading
    self.dismissLabel = dismissLabel
  }

  var canConfirm: Bool { answer != nil }

  /// What was typed, once it confirms. An accented letter can be one character or a letter and an
  /// accent, which look the same and compare equal here, while the daemon compares bytes. So this
  /// is what was typed in whichever of those spellings the plugin used.
  var answer: String? {
    if asked.typeToConfirm.isEmpty { return typed }
    let spellings = [
      typed, typed.precomposedStringWithCanonicalMapping,
      typed.decomposedStringWithCanonicalMapping,
    ]
    return spellings.first { $0.utf8.elementsEqual(asked.typeToConfirm.utf8) }
  }
}

/// What a confirm panel draws.
private struct ConfirmContent: View {
  @ObservedObject var question: ConfirmQuestion
  /// None while the panel is being measured, since a view is in one window at a time.
  let field: NSTextField?
  let widthPt: CGFloat
  /// The height it has to keep to in a window too short for it, where the body scrolls.
  let heightPt: CGFloat?
  let onConfirm: () -> Void
  let onDismiss: () -> Void

  @Environment(\.paneLook) private var look

  private static let paddingPt: CGFloat = 16

  var body: some View {
    VStack(alignment: .leading, spacing: 12) {
      heading
      if !question.asked.body.isEmpty { text }
      if !question.asked.typeToConfirm.isEmpty { typing }
      buttons
    }
    .padding(Self.paddingPt)
    .frame(width: widthPt, height: heightPt, alignment: .topLeading)
    .accessibilityElement(children: .contain)
    .accessibilityLabel(question.heading.title)
  }

  private var heading: some View {
    HStack(alignment: .firstTextBaseline, spacing: 8) {
      if let symbol {
        Image(systemName: symbol)
          .foregroundStyle(Color(nsColor: tone.text(on: look.surface).color))
          .accessibilityLabel(tone.spoken)
      }
      Text(question.heading.title)
        .font(.system(size: 13, weight: .semibold))
        .lineLimit(PickerPanel.headingLines)
        .fixedSize(horizontal: false, vertical: true)
      Spacer(minLength: 8)
      if !question.heading.source.isEmpty {
        Text(question.heading.source).font(.system(size: 11)).foregroundStyle(look.dimText)
      }
    }
  }

  private var tone: OverlayTone { OverlayTone(question.asked.tone) }

  /// A card's error reports something that failed. A confirm's warns of something that has not
  /// happened yet, so it wears the warning's sign in the error's color.
  private var symbol: String? {
    question.asked.tone == .error ? OverlayTone(.warning).symbol : tone.symbol
  }

  @ViewBuilder private var text: some View {
    let blocks = MarkdownBlocksView(blocks: question.asked.body).font(.system(size: 13))
    if heightPt == nil {
      blocks
    } else {
      ScrollView(.vertical) { blocks.frame(maxWidth: .infinity, alignment: .leading) }
        .scrollIndicatorsFlash(onAppear: true)
    }
  }

  private var typing: some View {
    VStack(alignment: .leading, spacing: 8) {
      (Text("Type ")
        + Text(question.asked.typeToConfirm).fontWeight(.semibold)
        .foregroundColor(look.text) + Text(" to confirm"))
        .font(.system(size: 12))
        .foregroundStyle(look.dimText)
        .fixedSize(horizontal: false, vertical: true)
      Group {
        if let field { HeldField(field: field) } else { Color.clear }
      }
      .frame(height: 20)
      .padding(.horizontal, 8)
      .padding(.vertical, 6)
      .background(RoundedRectangle(cornerRadius: 6).fill(look.raised))
      .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(look.accent))
    }
  }

  private var buttons: some View {
    TrailingRows(spacingPt: 8) {
      ConfirmButton(label: question.dismissLabel, chord: "esc", isMain: false, action: onDismiss)
      ConfirmButton(
        label: question.asked.label, chord: question.asked.returnConfirms ? "↩" : "⌘↩",
        isMain: true, action: onConfirm
      )
      .disabled(!question.canConfirm)
    }
  }
}

/// A button with the key that presses it.
private struct ConfirmButton: View {
  let label: String
  let chord: String
  let isMain: Bool
  let action: () -> Void

  @Environment(\.paneLook) private var look
  @Environment(\.isEnabled) private var isEnabled

  var body: some View {
    let filled = isMain && isEnabled
    Button(action: action) {
      HStack(spacing: 8) {
        Text(label).font(.system(size: 13, weight: .medium)).lineLimit(1)
          .foregroundStyle(filled ? onAccent : isMain ? look.dimText : look.text)
        ChordCap(text: chord)
      }
      .padding(.horizontal, 10)
      .padding(.vertical, 5)
      .background(
        RoundedRectangle(cornerRadius: 6)
          .fill(filled ? look.accent : isMain ? .clear : look.raised)
      )
      .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(look.rule))
      .contentShape(Rectangle())
      .opacity(isEnabled ? 1 : 0.6)
    }
    .buttonStyle(.plain)
    .accessibilityLabel(label)
  }

  private var onAccent: Color {
    let fill = look.surface.accentText
    let ink = [look.surface.background, look.surface.text].max {
      $0.contrast(with: fill) < $1.contrast(with: fill)
    }
    return Color(nsColor: (ink ?? look.surface.background).color)
  }
}

/// The panel's own text field among its SwiftUI views, so that the panel can hand it the keyboard.
private struct HeldField: NSViewRepresentable {
  let field: NSTextField

  func makeNSView(context: Context) -> NSTextField { field }
  func updateNSView(_ view: NSTextField, context: Context) {}
}
