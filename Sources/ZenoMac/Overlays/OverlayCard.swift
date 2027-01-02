import AppKit
import SwiftUI

// One overlay card, drawn the same wherever it is placed: beside a target with an arrow, or in a
// stack inside a window or pane. The core has already validated, parsed and labelled what it
// shows (`OverlayCardView`); this draws it in the terminal's colors and says what was pressed.
//
// The chrome - the rounded card and its arrow - is AppKit, and what is inside it is SwiftUI. A
// message card for the person is drawn in the same chrome with its own content (`Banners.swift`).

/// How large a card is drawn: how wide it may be, and the text, padding and buttons to match.
struct OverlayCardSize: Equatable {
  var widthPt: CGFloat
  let paddingPt: CGFloat
  let spacingPt: CGFloat
  let title: Font
  let body: Font
  let status: Font
  let footer: Font
  let buttons: ControlSize

  static let standard = OverlayCardSize(
    widthPt: 300, paddingPt: 10, spacingPt: 6, title: .callout.bold(), body: .callout,
    status: .caption, footer: .caption2, buttons: .small)
  /// For a card that is the main thing to read while it shows.
  static let guide = OverlayCardSize(
    widthPt: 440, paddingPt: 16, spacingPt: 10, title: .system(size: 17, weight: .semibold),
    body: .system(size: 14), status: .system(size: 12), footer: .system(size: 11),
    buttons: .regular)
  static let widestPt: CGFloat = 440

  /// The size for `card` in a window with `roomPt` across: large for one that guides, which
  /// points at something or stands in the middle of the window, and otherwise as wide as its
  /// code needs.
  static func preferred(
    for card: Zeno_OverlayCardView, on role: Zeno_OverlayTargetRole?, roomPt: CGFloat
  ) -> OverlayCardSize {
    let centered = role == .window && card.inside.position == .center
    var size = card.layer == .guide || centered ? guide : standard
    let code = card.content.body.map(\.codeWidthPt).max() ?? 0
    if code > 0 {
      size.widthPt = min(max(size.widthPt, code + 2 * size.paddingPt), widestPt)
    }
    return size.within(roomPt)
  }

  func within(_ roomPt: CGFloat) -> OverlayCardSize {
    var size = self
    size.widthPt = min(widthPt, max(roomPt, 0))
    return size
  }
}

/// What a card shows, read from the core's card and from what only this window knows.
struct OverlayCardModel: Equatable {
  var id: String
  var title: String
  var tone: Zeno_OverlayCardTone
  /// The chord bound to the card's shortcut action, as a menu spells it, or empty.
  var shortcut: String
  /// The same chord in words, for VoiceOver.
  var spokenShortcut: String
  var body: [Zeno_MarkdownBlock]
  var actions: [Zeno_OverlayCardButton]
  var choices: [Zeno_OverlayCardChoice]
  var composer: Zeno_OverlayCardComposer?
  var status: String
  /// Transient note shown when a button press on this card was refused.
  var buttonRefusal: String? = nil
  /// Who published it and where, drawn outside the publisher's own text.
  var provenance: String
  /// Whether this window answers it; another window draws it without its buttons.
  var answerable: Bool
  /// The pinned link's own button, Open or Run, which only the host adds.
  var hostAction: String?
  /// Whether the person moved the keyboard into the card. Only then do its controls take
  /// focus for Full Keyboard Access. No control is a default button, since a default button
  /// would take Return typed in a pane.
  var entered = false
  var size: OverlayCardSize

  init(
    _ card: Zeno_OverlayCardView, hostAction: String? = nil, size: OverlayCardSize = .standard
  ) {
    self.size = size
    id = card.id
    title = card.content.title
    tone = card.content.tone
    if card.content.hasShortcut {
      let binding = Core.Binding(
        action: card.content.shortcut.action, key: card.content.shortcut.key,
        modifiers: card.content.shortcut.modifiers)
      shortcut = Shortcuts.spell(binding)
      spokenShortcut = Shortcuts.spoken(binding)
    } else {
      shortcut = ""
      spokenShortcut = ""
    }
    body = card.content.body
    actions = card.content.actions
    choices = card.content.choices
    composer = card.content.hasComposer ? card.content.composer : nil
    status = card.content.status
    provenance = card.provenance
    answerable = card.answerable
    self.hostAction = hostAction
  }

  /// Whether the card asks for an answer: one of its choices, words in its field, or both.
  var asks: Bool { !choices.isEmpty || composer != nil }

  /// What VoiceOver says when the card first appears: its title, then its text.
  var announcement: String {
    let text = body.map(\.plainText).joined(separator: " ")
    return [OverlayTone(tone).spoken, title, text].filter { !$0.isEmpty }.joined(separator: ". ")
  }
}

/// A tone as the card draws it: a word and a symbol beside its color, so the color is never all
/// that says it.
struct OverlayTone: Equatable {
  let tone: Zeno_OverlayCardTone

  init(_ tone: Zeno_OverlayCardTone) { self.tone = tone }

  var symbol: String? {
    switch tone {
    case .info: "info.circle.fill"
    case .success: "checkmark.circle.fill"
    case .warning: "exclamationmark.triangle.fill"
    case .error, .critical: "xmark.octagon.fill"
    default: nil
    }
  }

  /// Read before the title, and empty for a neutral card.
  var spoken: String {
    switch tone {
    case .info: "Information"
    case .success: "Success"
    case .warning: "Warning"
    case .error: "Error"
    case .critical: "Zeno error"
    default: ""
    }
  }

  /// The tone's color as text on the card, which the palette keeps at 4.5:1 on `raised`.
  func text(on surface: ChromePalette.Surface) -> RGB {
    switch tone {
    case .info: surface.accentText
    case .success: surface.stateText["done"] ?? surface.text
    case .warning: surface.stateText["blocked"] ?? surface.text
    case .error, .critical: surface.stateText["stuck"] ?? surface.text
    default: surface.text
    }
  }
}

extension Zeno_MarkdownBlock {
  /// How wide the block's code is drawn with no line wrapped, and 0 for a block without any.
  var codeWidthPt: CGFloat {
    switch kind {
    case .code(let code): MarkdownBlocksView.codeWidthPt(code.text)
    case .list(let list): list.items.flatMap(\.blocks).map(\.codeWidthPt).max() ?? 0
    case .quote(let quote):
      quote.blocks.map(\.codeWidthPt).max().map {
        $0 > 0 ? $0 + MarkdownBlocksView.quoteIndentPt : 0
      } ?? 0
    default: 0
    }
  }

  /// The block's words without their markup, for a spoken summary.
  var plainText: String {
    switch kind {
    case .paragraph(let paragraph): paragraph.runs.map(\.text).joined()
    case .list(let list): list.items.flatMap(\.blocks).map(\.plainText).joined(separator: " ")
    case .quote(let quote): quote.blocks.map(\.plainText).joined(separator: " ")
    case .code(let code): code.text
    case .table(let table):
      table.rows.map { row in
        row.cells.map { $0.runs.map(\.text).joined() }.joined(separator: ", ")
      }.joined(separator: "; ")
    case nil: ""
    }
  }
}

/// What a card's presses do.
struct OverlayCardActions {
  var button: (String) -> Void = { _ in }
  var dismiss: () -> Void = {}
  var host: () -> Void = {}
  /// A link in the card's text, which the window opens under its link policy.
  var link: (URL) -> Void = { _ in }
}

/// A card's content, laid out in slots a message card can share: heading, body, status, buttons.
struct OverlayCardContent: View {
  let model: OverlayCardModel
  let actions: OverlayCardActions
  /// What is written and picked in a card that asks, kept by the host across redraws.
  var draft: OverlayDraft?
  var reply = OverlayReplyActions()
  /// The send chord as drawn on a keycap.
  var chord = ""
  /// The height the card has to keep to when it was given less than it needs, or nil.
  var heightPt: CGFloat?

  /// The least of a body worth scrolling by itself, about two lines.
  private static let leastBodyPt: CGFloat = 40

  @Environment(\.paneLook) private var look

  var body: some View {
    Group {
      if model.asks {
        AskingCardColumn(
          spacingPt: model.size.spacingPt,
          limitPt: heightPt.map { max($0 - 2 * model.size.paddingPt, 0) } ?? .infinity
        ) {
          heading
          ScrollView(.vertical) {
            column {
              text
              below
            }
            .frame(maxWidth: .infinity, alignment: .leading)
          }
          .scrollIndicators(heightPt == nil ? .hidden : .automatic)
        }
      } else if let heightPt {
        cut.frame(height: max(heightPt - 2 * model.size.paddingPt, 0), alignment: .top)
      } else {
        column {
          heading
          text
          below
        }
      }
    }
    .padding(model.size.paddingPt)
    .frame(width: model.size.widthPt, alignment: .leading)
    .fixedSize(horizontal: false, vertical: true)
    .accessibilityElement(children: .contain)
    .accessibilityLabel(model.title.isEmpty ? "Overlay" : model.title)
    .accessibilityAction(named: "Dismiss") { actions.dismiss() }
    .environment(
      \.openURL,
      OpenURLAction { url in
        actions.link(url)
        return .handled
      })
  }

  private func column(@ViewBuilder _ parts: () -> some View) -> some View {
    VStack(alignment: .leading, spacing: model.size.spacingPt, content: parts)
  }
}

/// One layout for a card that asks, cut or not: the heading stays fixed at the top and the rest
/// scrolls underneath, so cutting the card never swaps its view tree or drops keyboard focus.
private struct AskingCardColumn: Layout {
  let spacingPt: CGFloat
  let limitPt: CGFloat

  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
    guard subviews.count == 2 else { return .zero }
    let width = proposal.width ?? subviews.map { $0.sizeThatFits(.unspecified).width }.max() ?? 0
    let heading = subviews[0].sizeThatFits(ProposedViewSize(width: width, height: nil)).height
    let rest = subviews[1].sizeThatFits(ProposedViewSize(width: width, height: nil)).height
    let available = max(0, limitPt - heading - spacingPt)
    let shownRest = min(rest, available)
    let natural = heading + spacingPt + shownRest
    return CGSize(width: width, height: min(limitPt, natural))
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) {
    guard subviews.count == 2 else { return }
    let heading = min(
      bounds.height,
      subviews[0].sizeThatFits(ProposedViewSize(width: bounds.width, height: nil)).height)
    let rest = max(0, bounds.height - heading - spacingPt)
    subviews[0].place(
      at: CGPoint(x: bounds.minX, y: bounds.minY),
      proposal: ProposedViewSize(width: bounds.width, height: heading))
    subviews[1].place(
      at: CGPoint(x: bounds.minX, y: bounds.minY + heading + spacingPt),
      proposal: ProposedViewSize(width: bounds.width, height: rest))
  }
}

extension OverlayCardContent {

  /// The card in less height than it needs. The title and the close button stay put. The body
  /// scrolls, or everything under the title does when the rest leaves the body no room.
  private var cut: some View {
    ViewThatFits(in: .vertical) {
      if !model.body.isEmpty {
        column {
          heading
          scrolling { text }
            .frame(minHeight: Self.leastBodyPt, idealHeight: Self.leastBodyPt, maxHeight: .infinity)
          below
        }
      }
      column {
        heading
        scrolling {
          column {
            text
            below
          }
        }
      }
    }
  }

  private func scrolling(@ViewBuilder _ content: () -> some View) -> some View {
    ScrollView(.vertical) {
      content().frame(maxWidth: .infinity, alignment: .leading)
    }
    .scrollIndicatorsFlash(onAppear: true)
  }

  @ViewBuilder private var text: some View {
    if !model.body.isEmpty {
      MarkdownBlocksView(blocks: model.body)
        .font(model.size.body)
    }
  }

  @ViewBuilder private var below: some View {
    if !model.status.isEmpty {
      Text(model.status).font(model.size.status).foregroundStyle(look.dimText)
    }
    if model.asks, let draft {
      OverlayReplyArea(
        choices: model.choices, composer: model.composer, draft: draft,
        answerable: model.answerable, chord: chord, actions: reply)
    }
    buttons
    if let refusal = model.buttonRefusal, !refusal.isEmpty {
      Text(refusal)
        .font(model.size.status)
        .foregroundStyle(Color(nsColor: OverlayTone(.warning).text(on: look.surface).color))
    }
    if !model.provenance.isEmpty {
      Text(model.provenance)
        .font(model.size.footer)
        .foregroundStyle(look.dimText)
        .accessibilityLabel("From \(model.provenance)")
    }
  }

  private var tone: OverlayTone { OverlayTone(model.tone) }

  private var toneColor: Color { Color(nsColor: tone.text(on: look.surface).color) }

  @ViewBuilder private var heading: some View {
    HStack(alignment: .firstTextBaseline, spacing: 6) {
      if let symbol = tone.symbol {
        Image(systemName: symbol)
          .foregroundStyle(toneColor)
          .accessibilityLabel(tone.spoken)
      }
      if !model.title.isEmpty {
        Text(model.title).font(model.size.title).foregroundStyle(look.text)
          .lineLimit(heightPt == nil ? nil : 2)
          .fixedSize(horizontal: false, vertical: true)
      }
      Spacer(minLength: 4)
      if !model.shortcut.isEmpty {
        ChordCap(text: model.shortcut)
          .accessibilityLabel("Shortcut \(model.spokenShortcut)")
      }
      Button(action: actions.dismiss) {
        Image(systemName: "xmark").font(.caption.bold())
      }
      .buttonStyle(.plain)
      .foregroundStyle(look.dimText)
      .pressable(fromKeyboard: model.entered, action: actions.dismiss)
      .help("Dismiss")
      .accessibilityLabel("Dismiss")
    }
  }

  @ViewBuilder private var buttons: some View {
    let shown = model.answerable ? model.actions : []
    if !shown.isEmpty || model.hostAction != nil {
      // A card holds up to four buttons, whose labels can be wider together than the card.
      TrailingRows(spacingPt: 6) { buttonList(shown) }
        .controlSize(model.size.buttons)
    }
  }

  @ViewBuilder private func buttonList(_ shown: [Zeno_OverlayCardButton]) -> some View {
    ForEach(shown, id: \.id) { button in
      Button(button.label) { actions.button(button.id) }
        .pressable(fromKeyboard: model.entered) { actions.button(button.id) }
    }
    if let host = model.hostAction {
      Button(host, action: actions.host)
        .pressable(fromKeyboard: model.entered, action: actions.host)
    }
  }
}

/// Its views in rows from the trailing edge, each row holding as many as fit.
struct TrailingRows: Layout {
  let spacingPt: CGFloat

  private struct Row {
    var views: [(index: Int, size: CGSize)] = []
    var size = CGSize.zero
  }

  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout Void) -> CGSize {
    let rows = rows(of: subviews, widthPt: proposal.width ?? .infinity)
    let widest = rows.map(\.size.width).max() ?? 0
    let height =
      rows.map(\.size.height).reduce(0, +) + spacingPt * CGFloat(max(0, rows.count - 1))
    return CGSize(width: proposal.width ?? widest, height: height)
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout Void
  ) {
    var y = bounds.minY
    for row in rows(of: subviews, widthPt: bounds.width) {
      var x = bounds.maxX - row.size.width
      for (index, size) in row.views {
        subviews[index].place(
          at: CGPoint(x: x, y: y + (row.size.height - size.height) / 2),
          proposal: ProposedViewSize(size))
        x += size.width + spacingPt
      }
      y += row.size.height + spacingPt
    }
  }

  private func rows(of subviews: Subviews, widthPt: CGFloat) -> [Row] {
    var rows: [Row] = []
    for index in subviews.indices {
      var size = subviews[index].sizeThatFits(.unspecified)
      size.width = min(size.width, widthPt)
      let widened = (rows.last?.size.width ?? 0) + spacingPt + size.width
      if rows.isEmpty || widened > widthPt {
        rows.append(Row(views: [(index, size)], size: size))
      } else {
        rows[rows.count - 1].views.append((index, size))
        rows[rows.count - 1].size.width = widened
        rows[rows.count - 1].size.height = max(rows[rows.count - 1].size.height, size.height)
      }
    }
    return rows
  }
}

extension View {
  /// Lets the keyboard reach a button and press it with Space or Return. `focusable` gives the
  /// focus to a view around the button, so the button itself never hears the key.
  fileprivate func pressable(
    fromKeyboard reachable: Bool, action: @escaping () -> Void
  ) -> some View {
    focusable(reachable)
      .onKeyPress(keys: [.space, .return], phases: .down) { press in
        guard press.modifiers.isDisjoint(with: [.command, .control, .option, .shift]) else {
          return .ignored
        }
        action()
        return .handled
      }
  }
}

/// SwiftUI's hosting view, made unable to take the keyboard unless the person moved it here.
///
/// A card appearing, a layout pass and a click on one of its buttons all leave the keyboard in
/// the pane that had it: a card is something to read and press, not somewhere typing goes.
final class OverlayHostingView<Content: View>: NSHostingView<Content>, ReadsActions {
  /// Whether the card is answered, which the send chord does.
  var sendsReply = false
  var actionsRead: [String] { sendsReply ? ["send_message"] : [] }

  /// Whether the person entered the card from the keyboard, the one case it may hold it.
  var takesKeyboard = false
  /// Escape inside the card: the keyboard goes back where it was.
  var onEscape: (() -> Void)?
  /// Space or Return while it holds the keyboard, for a view whose one control is itself, as a
  /// fold's pill is.
  var onActivate: (() -> Void)?

  /// The window's content runs under its title bar, and SwiftUI keeps clear of the title bar: a
  /// card up there would be measured taller than what it holds and drawn with a band of nothing.
  required init(rootView: Content) {
    super.init(rootView: rootView)
    safeAreaRegions = []
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  override var acceptsFirstResponder: Bool { takesKeyboard }
  override var canBecomeKeyView: Bool { takesKeyboard }

  override func keyDown(with event: NSEvent) {
    if let onActivate, takesKeyboard, [" ", "\r"].contains(event.charactersIgnoringModifiers) {
      onActivate()
      return
    }
    super.keyDown(with: event)
  }

  /// Never passed to `super`: AppKit declares this method and does not implement it, so the call
  /// would raise.
  override func cancelOperation(_ sender: Any?) { onEscape?() }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

/// The rounded card and its arrow, around whatever content it is given.
///
/// The arrow is part of the card's outline rather than a separate shape, so the border runs
/// unbroken from the card to the tip. Its base is wherever the core clamped it to, on the edge
/// facing the target.
@MainActor
final class OverlayCardChrome: NSView {
  let content: NSView
  private let shape = CAShapeLayer()

  static let cornerRadius: CGFloat = 8
  static let arrowHalfWidth: CGFloat = 7

  /// The card's rect in this view's superview, and the arrow's tip there, if it has one.
  private(set) var cardRect: CGRect = .zero
  private(set) var arrowTip: CGPoint?
  private(set) var side: Zeno_OverlayCardSide = .unspecified

  var increasedContrast = false {
    didSet { if increasedContrast != oldValue { redraw() } }
  }

  var look = PaneLook.standard {
    didSet { if look != oldValue { redraw() } }
  }

  init(content: NSView) {
    self.content = content
    super.init(frame: .zero)
    wantsLayer = true
    // The view's shadow and not its layer's, which AppKit clears when light turns to dark or back.
    let cast = NSShadow()
    cast.shadowColor = NSColor.black.withAlphaComponent(0.25)
    cast.shadowBlurRadius = 6
    cast.shadowOffset = NSSize(width: 0, height: -2)
    shadow = cast
    layer?.addSublayer(shape)
    shape.actions = ["path": NSNull(), "fillColor": NSNull(), "strokeColor": NSNull()]
    addSubview(content)
  }

  required init?(coder: NSCoder) { fatalError("zeno builds its views in code") }

  override var isFlipped: Bool { true }

  /// Places the card at `rect` with its arrow at `tip`, both in the superview's coordinates. The
  /// view grows to hold the arrow, and the content keeps to the card.
  func place(card rect: CGRect, arrowTip tip: CGPoint?, side: Zeno_OverlayCardSide) {
    cardRect = rect
    arrowTip = tip
    self.side = side
    let bounds = tip.map { rect.union(CGRect(origin: $0, size: .zero)) } ?? rect
    frame = bounds.integral
    content.frame = CGRect(
      x: rect.minX - frame.minX, y: rect.minY - frame.minY, width: rect.width, height: rect.height)
    redraw()
  }

  /// The outline in this view's coordinates: the rounded card, with the arrow folded into the
  /// edge facing its tip.
  var outline: CGPath {
    let card = CGRect(
      x: cardRect.minX - frame.minX, y: cardRect.minY - frame.minY, width: cardRect.width,
      height: cardRect.height)
    let path = CGMutablePath()
    path.addRoundedRect(
      in: card, cornerWidth: Self.cornerRadius, cornerHeight: Self.cornerRadius)
    guard let tip = arrowTip.map({ CGPoint(x: $0.x - frame.minX, y: $0.y - frame.minY) }) else {
      return path
    }
    let half = Self.arrowHalfWidth
    let inset = Self.cornerRadius + half
    let arrow = CGMutablePath()
    switch side {
    case .above:
      let x = clamp(tip.x, card.minX + inset, card.maxX - inset)
      arrow.addLines(between: [
        CGPoint(x: x - half, y: card.maxY - 0.5), tip, CGPoint(x: x + half, y: card.maxY - 0.5),
      ])
    case .below:
      let x = clamp(tip.x, card.minX + inset, card.maxX - inset)
      arrow.addLines(between: [
        CGPoint(x: x - half, y: card.minY + 0.5), tip, CGPoint(x: x + half, y: card.minY + 0.5),
      ])
    case .left:
      let y = clamp(tip.y, card.minY + inset, card.maxY - inset)
      arrow.addLines(between: [
        CGPoint(x: card.maxX - 0.5, y: y - half), tip, CGPoint(x: card.maxX - 0.5, y: y + half),
      ])
    case .right:
      let y = clamp(tip.y, card.minY + inset, card.maxY - inset)
      arrow.addLines(between: [
        CGPoint(x: card.minX + 0.5, y: y - half), tip, CGPoint(x: card.minX + 0.5, y: y + half),
      ])
    default:
      return path
    }
    arrow.closeSubpath()
    return path.union(arrow)
  }

  private func clamp(_ value: CGFloat, _ low: CGFloat, _ high: CGFloat) -> CGFloat {
    low > high ? (low + high) / 2 : min(max(value, low), high)
  }

  private func redraw() {
    shape.frame = bounds
    shape.path = outline
    shape.fillColor = look.surface.raised.color.cgColor
    shape.strokeColor = look.surface.keycapEdge.color.cgColor
    shape.lineWidth = increasedContrast ? 2 : 1
  }

  /// A click lands on the card's own controls, or passes through where the view is only the
  /// arrow's bounding box.
  override func hitTest(_ point: NSPoint) -> NSView? {
    guard let superview else { return nil }
    let local = convert(point, from: superview)
    guard outline.contains(local) else { return nil }
    return super.hitTest(point) ?? self
  }
}

/// The count and Show button of a stack whose cards did not all fit.
struct OverlayFoldContent: View {
  let hidden: Int
  let expanded: Bool
  /// Whether the person moved the keyboard onto it, which outlines it and lets the keyboard
  /// reach its button.
  var entered = false
  let toggle: () -> Void

  @Environment(\.paneLook) private var look

  static func label(hidden: Int, expanded: Bool) -> String {
    hidden > 0 ? "\(hidden) more" : (expanded ? "Showing all" : "0 more")
  }

  static func spoken(hidden: Int, expanded: Bool) -> String {
    hidden > 0 ? "\(hidden) more overlays" : "All overlays shown"
  }

  var body: some View {
    HStack(spacing: 6) {
      Text(Self.label(hidden: hidden, expanded: expanded))
        .font(.caption)
        .foregroundStyle(look.text)
      Button(expanded ? "Hide" : "Show", action: toggle)
        .controlSize(.small)
        .focusable(entered)
    }
    .padding(.horizontal, 10)
    .padding(.vertical, 4)
    .background(Capsule(style: .circular).fill(look.raised))
    // The default, continuous capsule strokes a stray vertical line past each rounded end.
    .overlay(
      Capsule(style: .circular).strokeBorder(
        entered ? Color(nsColor: .keyboardFocusIndicatorColor) : look.rule,
        lineWidth: entered ? 2 : 1)
    )
    .fixedSize()
    .accessibilityElement(children: .combine)
    .accessibilityLabel(Self.spoken(hidden: hidden, expanded: expanded))
    .accessibilityAction(named: expanded ? "Hide" : "Show", toggle)
  }
}
