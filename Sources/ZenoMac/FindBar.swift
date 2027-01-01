import AppKit
import SwiftUI
import ZenoRenderer

// The bar itself is ported from ghostty's own macOS app - `SurfaceSearchOverlay` in
// macos/Sources/Ghostty/Surface View/SurfaceView.swift, MIT, Mitchell Hashimoto and Ghostty
// contributors, see NOTICE. The layout, the corner-snapping drag, the button style, the return
// behavior and the counter are theirs. Libghostty searches terminal history and reports its
// counts. WebKit selects and reveals matches in canvas pages. A list in a pane of rows is searched
// by its daemon, which has the items that are off the screen. Zeno's keymap opens and steps
// the same bar in all of them, and Escape closes it and returns focus to the pane.
//
// **This was the first file in `Sources/` to import SwiftUI, and here is what that cost** -
// worth reading before hosting another SwiftUI view. The hosting view's layer background has
// to be forced clear, because a GPU surface sits underneath it. And the bar puts the keyboard in
// its own field through AppKit, by finding the field among the hosting view's subviews, because
// `@FocusState` did not reliably take it from a pane's surface: cmd+f often left the keyboard in
// the pane. None of that is an argument against SwiftUI - it is as native as AppKit and
// sometimes the better answer (`docs/architecture.md`) - but it is the bill, and it comes due
// per hosted view rather than once.

/// What the find bar is showing.
///
/// The needle and the result reported by the terminal or canvas.
@MainActor
final class FindState: ObservableObject {
  @Published var needle: String = ""

  /// How many matches there are, and which one is selected counting from zero. Nil is not
  /// known yet, which is what every needle starts as.
  @Published var total: Int?
  @Published var selected: Int?
  @Published var canvasMatch: Bool?

  /// "3/47" on a match, "-/47" before one is selected, and nothing before anything is counted.
  /// Ghostty's own counter, and a "?" where it has a place but no total yet.
  var counter: String {
    if let selected { return "\(selected + 1)/\(total.map(String.init) ?? "?")" }
    if let total { return "-/\(total)" }
    return canvasMatch == false ? "No matches" : ""
  }
}

/// Which pieces of the find bar fit in a pane of `containerWidth` points without hiding the
/// insertion point. The counter goes first, then the buttons, so the text field stays inside the
/// pane at any width.
struct FindBarLayout: Equatable {
  let outerPadding: CGFloat
  let innerPadding: CGFloat
  let showCounter: Bool
  let showButtons: Bool
  let maxBarWidth: CGFloat
  let fieldTrailingPadding: CGFloat
  let maxFieldWidth: CGFloat

  init(containerWidth: CGFloat) {
    outerPadding = containerWidth < 120 ? 4 : 8
    innerPadding = containerWidth < 120 ? 4 : 8
    showCounter = containerWidth >= 240
    showButtons = containerWidth >= 160
    maxBarWidth = max(0, containerWidth - 2 * outerPadding)
    fieldTrailingPadding = showCounter ? 68 : 8
    maxFieldWidth = min(180, max(0, maxBarWidth - 2 * innerPadding))
  }
}

/// Labels and tooltips for the find bar's icon buttons.
enum FindBarControl: CaseIterable {
  case above
  case below
  case close

  var label: String {
    switch self {
    case .above: "Match above"
    case .below: "Match below"
    case .close: "Close find"
    }
  }

  var symbol: String {
    switch self {
    case .above: "chevron.up"
    case .below: "chevron.down"
    case .close: "xmark"
    }
  }
}

/// The bar drawn over a pane.
struct FindBarView: View {
  @ObservedObject var state: FindState

  /// Called whenever the needle changes, which is once per keystroke.
  let onNeedle: (String) -> Void
  let onStep: (_ forward: Bool) -> Void
  let onArrow: (_ up: Bool) -> Void
  let onClose: () -> Void
  /// Called with where the bar is drawn in this view, each time that changes.
  let onMove: (CGRect) -> Void

  @State private var corner: Corner = .topRight
  @State private var dragOffset: CGSize = .zero
  @State private var barSize: CGSize = .zero

  private nonisolated static let space = "find bar's pane"

  var body: some View {
    GeometryReader { geometry in
      let layout = FindBarLayout(containerWidth: geometry.size.width)
      HStack(spacing: 4) {
        TextField("Find", text: $state.needle)
          .textFieldStyle(.plain)
          .frame(minWidth: 0, idealWidth: layout.maxFieldWidth, maxWidth: layout.maxFieldWidth)
          .padding(.leading, 8)
          .padding(.trailing, layout.fieldTrailingPadding)
          .padding(.vertical, 6)
          .background(Color.primary.opacity(0.1))
          .cornerRadius(6)
          .overlay(alignment: .trailing) {
            if layout.showCounter {
              Text(state.counter)
                .font(.caption)
                .foregroundColor(.secondary)
                .monospacedDigit()
                .lineLimit(1)
                .padding(.trailing, 8)
            }
          }
          .onChange(of: state.needle) { _, needle in onNeedle(needle) }
          .onSubmit { onStep(true) }
          // One press, where Ghostty's first escape only hands the pane the keyboard and a
          // second closes the bar: closing hands it back too, so the second press bought
          // nothing but a bar left over the pane.
          .onExitCommand { onClose() }
          .onKeyPress(.return, phases: .down) { press in
            guard press.modifiers.contains(.shift) else { return .ignored }
            onStep(false)
            return .handled
          }

        if layout.showButtons {
          // Never focusable, with Full Keyboard Access on too: a button holding the keyboard is
          // typing that goes nowhere, and the field is the only thing here anybody types into.
          Button(action: { onArrow(true) }) { Image(systemName: FindBarControl.above.symbol) }
            .buttonStyle(FindButtonStyle())
            .focusable(false)
            .help(FindBarControl.above.label)
            .accessibilityLabel(FindBarControl.above.label)
          Button(action: { onArrow(false) }) { Image(systemName: FindBarControl.below.symbol) }
            .buttonStyle(FindButtonStyle())
            .focusable(false)
            .help(FindBarControl.below.label)
            .accessibilityLabel(FindBarControl.below.label)
          Button(action: onClose) { Image(systemName: FindBarControl.close.symbol) }
            .buttonStyle(FindButtonStyle())
            .focusable(false)
            .help(FindBarControl.close.label)
            .accessibilityLabel(FindBarControl.close.label)
        }
      }
      .padding(layout.innerPadding)
      .background(.background)
      .clipShape(RoundedRectangle(cornerRadius: 8))
      .shadow(radius: 4)
      .onGeometryChange(for: CGRect.self) { bar in
        bar.frame(in: .named(Self.space))
      } action: { frame in
        barSize = frame.size
        onMove(frame)
      }
      .padding(layout.outerPadding)
      .offset(dragOffset)
      .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: corner.alignment)
      .gesture(
        DragGesture()
          .onChanged { drag in dragOffset = drag.translation }
          .onEnded { drag in
            let centre = centre(of: corner, in: geometry.size, padding: layout.outerPadding)
            let dropped = CGPoint(
              x: centre.x + drag.translation.width, y: centre.y + drag.translation.height)
            withAnimation(.easeOut(duration: 0.2)) {
              corner = closestCorner(to: dropped, in: geometry.size)
              dragOffset = .zero
            }
          }
      )
    }
    .coordinateSpace(.named(Self.space))
  }

  enum Corner {
    case topLeft, topRight, bottomLeft, bottomRight

    var alignment: Alignment {
      switch self {
      case .topLeft: return .topLeading
      case .topRight: return .topTrailing
      case .bottomLeft: return .bottomLeading
      case .bottomRight: return .bottomTrailing
      }
    }
  }

  private func centre(of corner: Corner, in container: CGSize, padding: CGFloat) -> CGPoint {
    let halfWidth = barSize.width / 2 + padding
    let halfHeight = barSize.height / 2 + padding
    switch corner {
    case .topLeft: return CGPoint(x: halfWidth, y: halfHeight)
    case .topRight: return CGPoint(x: container.width - halfWidth, y: halfHeight)
    case .bottomLeft: return CGPoint(x: halfWidth, y: container.height - halfHeight)
    case .bottomRight:
      return CGPoint(x: container.width - halfWidth, y: container.height - halfHeight)
    }
  }

  private func closestCorner(to point: CGPoint, in container: CGSize) -> Corner {
    if point.x < container.width / 2 {
      return point.y < container.height / 2 ? .topLeft : .bottomLeft
    }
    return point.y < container.height / 2 ? .topRight : .bottomRight
  }
}

/// Ghostty's search button: secondary until the pointer is on it.
struct FindButtonStyle: ButtonStyle {
  @State private var isHovered = false

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .foregroundStyle(isHovered || configuration.isPressed ? .primary : .secondary)
      .padding(.horizontal, 2)
      .frame(height: 26)
      .background(
        RoundedRectangle(cornerRadius: 6).fill(background(pressed: configuration.isPressed))
      )
      .onHover { hovering in isHovered = hovering }
  }

  private func background(pressed: Bool) -> Color {
    if pressed { return Color.primary.opacity(0.2) }
    if isHovered { return Color.primary.opacity(0.1) }
    return Color.clear
  }
}

/// Says when the keyboard moves in its window, however it does: asked for, clicked or tabbed to.
private final class FindHostingView: NSHostingView<FindBarView> {
  var onFirstResponder: (@MainActor () -> Void)?
  private var watching: NSKeyValueObservation?

  override func viewDidMoveToWindow() {
    super.viewDidMoveToWindow()
    watching = window?.observe(\.firstResponder) { [weak self] _, _ in
      MainActor.assumeIsolated { self?.onFirstResponder?() }
    }
  }
}

/// The find bar, and the only thing outside this file that knows one exists.
///
/// Owns the hosted view and the state it draws, and drives the search of the pane it is over.
/// Everything AppKit is here and everything SwiftUI is above, so the window deals with a
/// hosting view exactly nowhere.
@MainActor
public final class FindBar {
  let state = FindState()
  private lazy var hosting: FindHostingView = {
    let view = FindHostingView(
      rootView: FindBarView(
        state: state,
        onNeedle: { [weak self] needle in self?.typed(needle) },
        onStep: { [weak self] forward in self?.step(forward: forward) },
        onArrow: { [weak self] up in self?.stepArrow(up: up) },
        onClose: { [weak self] in self?.close() },
        onMove: { [weak self] frame in
          self?.barFrame = frame
          self?.onMoved?()
        }
      ))
    // The pane draws itself with a GPU layer underneath this, so anything opaque here would
    // be a rectangle of window colour over a terminal. Only the bar itself paints.
    view.layer?.backgroundColor = .clear
    // In a pane at the top of the window the bar would otherwise be drawn clear of the title bar,
    // which its pane's header already is, and lower than it says it is.
    view.safeAreaRegions = []
    view.onFirstResponder = { [weak self] in
      if self?.holdsKeyboard == true { self?.keepKeyboard() }
    }
    return view
  }()

  /// Says so when the renderer would not search for a needle.
  ///
  /// The same shape as the window's report about font sizing, and reported the same way,
  /// because it fails the same way: the action is named by a string libghostty parses, so a
  /// version that renamed it is a find that quietly counts nothing.
  public var onRefused: (@MainActor ([String]) -> Void)?
  public var onClose: (@MainActor (PaneChrome) -> Void)?
  /// Called when the bar opens, closes or is drawn somewhere else.
  var onMoved: (@MainActor () -> Void)?

  /// Where the bar is drawn in its hosting view, which covers the whole pane.
  private var barFrame: CGRect = .zero

  /// Where the bar is drawn in `view`, or nil while it is closed or its pane is out of sight.
  func frame(in view: NSView) -> CGRect? {
    guard chrome != nil, !barFrame.isEmpty, !hosting.bounds.isEmpty, hosting.window != nil,
      hosting.window === view.window,
      !hosting.isHiddenOrHasHiddenAncestor
    else { return nil }
    return view.convert(barFrame, from: hosting)
  }

  /// How long a needle shorter than `shortNeedle` waits before it is searched for.
  ///
  /// Ghostty's own figures. One or two characters match nearly everything in a pane's history,
  /// and typing a longer needle passes through them on the way - so each one waits to see
  /// whether another character follows before costing a search of the whole history.
  static let debounce: Duration = .milliseconds(300)
  static let shortNeedle = 3

  /// The pane the bar is over, which is also the one being searched.
  ///
  /// Weak because a pane can close under an open find bar, and a bar holding the last view of
  /// a dead pane alive would keep a libghostty surface alive with it.
  private weak var chrome: PaneChrome?

  /// A short needle waiting out the debounce, cancelled by whatever is typed next.
  private(set) var waiting: Task<Void, Never>?

  /// Searches the list in a pane of rows.
  var findInList: ListFinds.Finder = ListFinds.find

  /// Who has the items of the pane the bar is over: its daemon, for a list, or else its content.
  private enum Searches: Equatable {
    case content
    /// The newest thing asked of the daemon, by its number, or 0 when no answer is waited for.
    case list(asked: Int)
  }

  private var searches = Searches.content
  private var listFindsAsked = 0
  /// What the terminal itself counted in a pane of rows, for one that turns out to have no list.
  private var counted: (total: Int?, selected: Int?) = (nil, nil)

  public init() {}

  /// What asking to find means: the bar over this pane with the keyboard in its field, or, if
  /// the bar is already over this pane, the bar gone and the keyboard back in the pane.
  ///
  /// A bar over some other pane is not "asking again" - the keyboard has moved, and the bar
  /// follows it.
  public func toggle(over chrome: PaneChrome) {
    guard chrome.supportsFind else { return }
    if self.chrome === chrome {
      close()
      return
    }
    show(over: chrome)
    focusField()
  }

  /// Opens the bar over `chrome` and focuses its field without closing if already open there.
  public func open(over chrome: PaneChrome) {
    guard chrome.supportsFind else { return }
    if self.chrome !== chrome {
      show(over: chrome)
    }
    focusField()
  }

  /// Shows the bar over a pane, moving it there if it was over another one.
  ///
  /// The needle survives the move and is searched for again, because a find bar that follows
  /// the keyboard to a second pane is being asked the same question about a different pane -
  /// and a counter left over from the first would be a count of matches that are not there.
  public func show(over chrome: PaneChrome) {
    guard self.chrome !== chrome, chrome.supportsFind else { return }
    self.chrome?.overlay = nil
    // The pane being left keeps its marks otherwise, which would be two panes looking searched
    // and one of them counted.
    leave()
    chrome.overlay = hosting
    self.chrome = chrome
    if chrome.isRows { searches = .list(asked: 0) }
    chrome.terminal?.onSearch = { [weak self] report in self?.apply(report) }
    chrome.canvas?.onFindResult = { [weak self] found in self?.state.canvasMatch = found }
    if !state.needle.isEmpty {
      search(state.needle)
    }
    onMoved?()
  }

  /// Takes a needle as it is typed, once per keystroke.
  func typed(_ needle: String) {
    waiting?.cancel()
    waiting = nil
    // The counts belong to the needle before this one, and would be drawn against this one
    // until the renderer answered.
    state.total = nil
    state.selected = nil
    state.canvasMatch = nil
    counted = (nil, nil)
    if case .list = searches { searches = .list(asked: 0) }
    guard chrome?.terminal != nil, !needle.isEmpty, needle.count < FindBar.shortNeedle else {
      search(needle)
      return
    }
    waiting = Task { [weak self] in
      try? await Task.sleep(for: FindBar.debounce)
      guard !Task.isCancelled else { return }
      self?.search(needle)
    }
  }

  /// Goes to the next match, or the previous one.
  ///
  /// Nothing with no bar up: the chords work with the keyboard back in the pane, which means
  /// they can be pressed with no bar at all.
  public func step(forward: Bool) {
    if stepList(forward: forward, otherwise: { [weak self] in self?.step(forward: forward) }) {
      return
    }
    chrome?.terminal?.navigateSearch(next: forward)
    chrome?.canvas?.stepFind(forward: forward)
  }

  /// Steps in the direction of an arrow button: up moves earlier (older in terminal scrollback,
  /// higher on a canvas page) and down moves later.
  public func stepArrow(up: Bool) {
    if stepList(forward: !up, otherwise: { [weak self] in self?.stepArrow(up: up) }) { return }
    chrome?.terminal?.navigateSearch(next: up)
    chrome?.canvas?.stepFind(forward: !up)
  }

  /// Has the list of a pane of rows go to its next match. False when the bar searches no list.
  private func stepList(forward: Bool, otherwise: @escaping @MainActor () -> Void) -> Bool {
    guard case .list = searches, !state.needle.isEmpty else { return false }
    if waiting != nil {
      waiting?.cancel()
      waiting = nil
      search(state.needle)
    }
    let from = state.selected
    if let from, let total = state.total, total > 0 {
      // The next press may come before the answer, and goes on from here.
      state.selected = (from + (forward ? 1 : total - 1)) % total
    }
    ask(ListFind(text: state.needle, step: .init(forward: forward, from: from))) { otherwise() }
    return true
  }

  /// Asks the pane's daemon to search its list. `otherwise` is called when there is none.
  private func ask(_ find: ListFind, otherwise: @escaping @MainActor () -> Void = {}) {
    guard let pane = chrome?.key else { return }
    listFindsAsked += 1
    let number = listFindsAsked
    searches = .list(asked: number)
    findInList(find, pane) { [weak self] answer in
      guard let self, self.searches == .list(asked: number), !find.text.isEmpty else { return }
      switch answer {
      case .success(let found?):
        self.state.total = found.matching
        self.state.selected = found.at
      case .success(nil):
        self.searches = .content
        (self.state.total, self.state.selected) = self.counted
        otherwise()
      case .failure(let failure):
        self.state.total = nil
        self.state.selected = nil
        Core.warn(
          "find.listNotSearched",
          [
            "why": failure.reason,
            "impact": "the find bar shows no count for the list, which may not have moved",
            "check": "whether the pane's type is broken, or its machine or its file is slow",
          ])
      }
    }
  }

  /// Takes the bar down, and ends the search with it.
  ///
  /// The pane gets the keyboard back if the bar had it. Removing a view that holds the keyboard
  /// leaves it with the window itself, where typing goes nowhere until somebody clicks. If it is
  /// somewhere else - another pane, clicked into before the bar was closed - it stays there.
  public func close() {
    let closed = chrome
    if holdsKeyboard, let content = chrome?.content, let window = content.view.window {
      content.focus(in: window)
    }
    chrome?.overlay = nil
    leave()
    onMoved?()
    if let closed { onClose?(closed) }
  }

  func close(over chrome: PaneChrome) {
    if self.chrome === chrome { close() }
  }

  /// Puts the keyboard in the bar's field, selecting what is already typed there so that typing
  /// replaces it - which taking the keyboard does for a text field by itself.
  ///
  /// A plugin's question stays open in a panel of its own, which keeps the keys until this window
  /// takes them. Asking to find takes them; coming back to the pane does not.
  @discardableResult
  private func focusField(takingKeyWindow: Bool = true) -> Bool {
    guard let window = hosting.window else { return false }
    // SwiftUI builds the field on its first layout, which may not have happened yet for a bar
    // added to the pane a moment ago.
    hosting.layoutSubtreeIfNeeded()
    guard let field = FindBar.field(in: hosting) else {
      Core.warn(
        "find.noField",
        [
          "impact": "the find bar opened without the keyboard in its field, so typing goes to "
            + "the pane rather than the search",
          "check": "whether a macOS update stopped drawing SwiftUI's TextField as an "
            + "NSTextField; the bar finds its field by that class",
        ])
      return false
    }
    if takingKeyWindow, window.childWindows?.contains(where: \.isKeyWindow) == true {
      window.makeKey()
    }
    return window.makeFirstResponder(field)
  }

  /// Has the pane give the field the keyboard again when somebody leaves the pane and comes back.
  private func keepKeyboard() {
    chrome?.returnKeyboardToOverlay = { [weak self] in
      self?.focusField(takingKeyWindow: false) ?? false
    }
  }

  private static func field(in view: NSView) -> NSTextField? {
    if let field = view as? NSTextField, field.isEditable { return field }
    for subview in view.subviews {
      if let field = field(in: subview) { return field }
    }
    return nil
  }

  /// Whether the keyboard is in the bar. While the field is being typed in, what AppKit calls
  /// first responder is the window's shared field editor, standing in for the field.
  var holdsKeyboard: Bool {
    chrome?.overlayHasFocus ?? false
  }

  /// Whether the bar is on screen. For a test; nothing else asks.
  public var isShown: Bool { chrome != nil }

  private func search(_ needle: String) {
    if let canvas = chrome?.canvas {
      canvas.find(needle)
      return
    }
    guard let terminal = chrome?.terminal else { return }
    // The terminal of a pane of rows searches too, which marks the matches on screen.
    let refused = terminal.search(needle)
    if !refused.isEmpty { onRefused?(refused) }
    if chrome?.isRows == true { ask(ListFind(text: needle)) }
  }

  private func apply(_ report: SearchReport) {
    switch report {
    case .total(let total): counted.total = total
    case .selected(let selected): counted.selected = selected
    }
    if searches == .content { (state.total, state.selected) = counted }
  }

  /// Ends the search of the pane the bar is over, and stops listening to it.
  private func leave() {
    waiting?.cancel()
    waiting = nil
    if case .list = searches { ask(ListFind(text: "")) }
    searches = .content
    counted = (nil, nil)
    chrome?.terminal?.onSearch = nil
    chrome?.terminal?.search(nil)
    chrome?.canvas?.onFindResult = nil
    chrome?.canvas?.find("")
    chrome = nil
    state.total = nil
    state.selected = nil
    state.canvasMatch = nil
  }
}

/// What the find bar asks of the list in a pane of rows.
struct ListFind: Equatable {
  struct Step: Equatable {
    var forward: Bool
    /// The match to go on from, counted from zero. Nil begins with the item the list is at.
    var from: Int?
  }

  /// Empty ends the search before it.
  var text: String
  /// Nil only counts.
  var step: Step?
}

struct ListFound: Equatable {
  var matching: Int
  /// Which match the list went to, counted from zero.
  var at: Int?
}

/// Searches of lists, which their daemons answer when they are done.
@MainActor
enum ListFinds {
  /// Nil when the pane shows no list.
  typealias Answer = @MainActor (Result<ListFound?, PaneActionFailure>) -> Void
  typealias Finder = @MainActor (ListFind, PaneKey, @escaping Answer) -> Void
  private static var waiting: [UInt64: Answer] = [:]
  private static var last: UInt64 = 0

  static func find(_ find: ListFind, in pane: PaneKey, answer: @escaping Answer) {
    last += 1
    waiting[last] = answer
    if let failure = Core.findInList(find, in: pane, id: last) {
      waiting.removeValue(forKey: last)?(.failure(failure))
    }
  }

  static func apply(_ searched: Zeno_ListSearched) {
    guard let answer = waiting.removeValue(forKey: searched.requestID) else { return }
    guard searched.error.isEmpty else {
      answer(.failure(PaneActionFailure(searched.error)))
      return
    }
    guard searched.hasList_p else {
      answer(.success(nil))
      return
    }
    answer(
      .success(
        ListFound(
          matching: Int(searched.matching), at: searched.hasAt ? Int(searched.at) : nil)))
  }
}
