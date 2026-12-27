import AppKit
import os

/// What would be on screen in a headless Zeno, had its windows been shown: which windows, in what
/// order, which one has the keyboard, the sheets over them and the menu that is open.
///
/// AppKit's window methods report here (`HeadlessIntercepts`) instead of to the window server.
@MainActor
final class HeadlessScreen {
  static let shared = HeadlessScreen()

  struct Sheet {
    let host: NSWindow
    let sheet: NSWindow
    let ended: ((NSApplication.ModalResponse) -> Void)?
  }

  struct OpenMenu {
    let menu: NSMenu
    /// The window it was opened over.
    weak var host: NSWindow?
    /// Its top left corner, in screen coordinates.
    let corner: NSPoint
  }

  /// Back to front.
  private(set) var windows: [NSWindow] = []
  private(set) var key: NSWindow?
  private(set) var main: NSWindow?
  private(set) var sheets: [Sheet] = []
  /// Sheets asked for over a window that already had one, which AppKit shows in turn.
  private var waitingSheets: [Sheet] = []
  private var children: [(parent: NSWindow, child: NSWindow)] = []
  var menu: OpenMenu?

  struct Input {
    /// Where this Zeno's own pointer is, in screen coordinates: nowhere until input moves it. The
    /// person's is theirs, and passes over windows they cannot see.
    var pointer = NSPoint(x: -100_000, y: -100_000)
    var heldModifiers: NSEvent.ModifierFlags = []
    /// A bit for each button that is down, the left one lowest.
    var pressedButtons = 0
  }

  /// Behind a lock because AppKit answers for the mouse and keyboard on any thread, and SwiftUI
  /// asks for the modifiers on its display link's while it animates a view.
  nonisolated static let input = OSAllocatedUnfairLock(initialState: Input())

  var pointer: NSPoint {
    get { Self.input.withLock { $0.pointer } }
    set { Self.input.withLock { $0.pointer = newValue } }
  }
  var heldModifiers: NSEvent.ModifierFlags {
    get { Self.input.withLock { $0.heldModifiers } }
    set { Self.input.withLock { $0.heldModifiers = newValue } }
  }
  var pressedButtons: Int {
    get { Self.input.withLock { $0.pressedButtons } }
    set { Self.input.withLock { $0.pressedButtons = newValue } }
  }

  /// Keeps what AppKit reads of the mouse and modifiers in step with the event being handled.
  func noticed(_ event: NSEvent, in window: NSWindow) {
    pointer = window.convertPoint(toScreen: event.locationInWindow)
    heldModifiers = event.modifierFlags
    switch event.type {
    case .leftMouseDown: pressedButtons = 1
    case .rightMouseDown: pressedButtons = 2
    case .otherMouseDown: pressedButtons = 4
    case .leftMouseUp, .rightMouseUp, .otherMouseUp: pressedButtons = 0
    default: break
    }
  }

  func shows(_ window: NSWindow) -> Bool { windows.contains { $0 === window } }

  func front(_ window: NSWindow) {
    let wasShown = shows(window)
    windows.removeAll { $0 === window }
    windows.append(window)
    for (_, child) in children where parent(of: child) === window && shows(child) {
      windows.removeAll { $0 === child }
      windows.append(child)
    }
    if let sheet = sheet(on: window), sheet !== window { front(sheet) }
    if !wasShown { occlusionChanged(window) }
  }

  func back(_ window: NSWindow) {
    let wasShown = shows(window)
    windows.removeAll { $0 === window }
    windows.insert(window, at: 0)
    if !wasShown { occlusionChanged(window) }
  }

  func out(_ window: NSWindow) {
    guard shows(window) else { return }
    windows.removeAll { $0 === window }
    for (_, child) in children where parent(of: child) === window { out(child) }
    for sheet in sheets where sheet.host === window { out(sheet.sheet) }
    if menu?.host === window { menu = nil }
    if main === window {
      main = nil
      window.resignMain()
    }
    if key === window {
      key = nil
      window.resignKey()
      if let next = windows.last(where: \.canBecomeKey) { makeKey(next) }
    }
    occlusionChanged(window)
  }

  /// Takes a window off for good, with its sheets, which are answered as cancelled: a web page
  /// waits for its alert's answer.
  func closed(_ window: NSWindow) {
    let unanswered = (sheets + waitingSheets).filter { $0.host === window }
    waitingSheets.removeAll { $0.host === window }
    out(window)
    sheets.removeAll { $0.host === window }
    children.removeAll { $0.parent === window || $0.child === window }
    for sheet in unanswered { sheet.ended?(.cancel) }
  }

  /// Gives a window the keyboard, or the sheet over it, which holds it for as long as it is up.
  func makeKey(_ window: NSWindow) {
    if let sheet = sheet(on: window) { return makeKey(sheet) }
    guard window.canBecomeKey, shows(window) else { return }
    if key !== window {
      loseKey()
      // Some panels close as they lose the keyboard and hand it to the window they were over.
      // The window asked for still gets it.
      if key !== window {
        loseKey()
        guard shows(window) else { return }
        key = window
        window.becomeKey()
      }
    }
    if key === window, window.canBecomeMain, main !== window {
      let before = main
      main = window
      before?.resignMain()
      if main === window { window.becomeMain() }
    }
  }

  private func loseKey() {
    let before = key
    key = nil
    before?.resignKey()
  }

  // MARK: Children and sheets

  func add(_ child: NSWindow, to parent: NSWindow, ordered: NSWindow.OrderingMode) {
    children.removeAll { $0.child === child }
    children.append((parent, child))
    if ordered != .out { front(child) }
  }

  func remove(_ child: NSWindow, from parent: NSWindow) {
    children.removeAll { $0.child === child && $0.parent === parent }
  }

  func parent(of window: NSWindow) -> NSWindow? {
    children.first { $0.child === window }?.parent
  }

  func children(of window: NSWindow) -> [NSWindow] {
    children.filter { $0.parent === window }.map(\.child)
  }

  func sheet(on window: NSWindow) -> NSWindow? {
    sheets.last { $0.host === window }?.sheet
  }

  func host(of sheet: NSWindow) -> NSWindow? {
    sheets.first { $0.sheet === sheet }?.host
  }

  func begin(
    _ sheet: NSWindow, on host: NSWindow, isCritical: Bool = false,
    ended: ((NSApplication.ModalResponse) -> Void)?
  ) {
    if !isCritical, self.sheet(on: host) != nil {
      waitingSheets.append(Sheet(host: host, sheet: sheet, ended: ended))
      return
    }
    // As AppKit does for a sheet it shows, where one left alone would take the app's.
    sheet.appearanceSource = host
    sheet.layoutIfNeeded()
    let area = host.convertToScreen(host.contentLayoutRect)
    sheet.setFrameOrigin(
      NSPoint(x: area.midX - sheet.frame.width / 2, y: area.maxY - sheet.frame.height))
    sheets.append(Sheet(host: host, sheet: sheet, ended: ended))
    front(sheet)
    makeKey(sheet)
  }

  func end(_ sheet: NSWindow, returning code: NSApplication.ModalResponse) {
    if let at = waitingSheets.firstIndex(where: { $0.sheet === sheet }) {
      waitingSheets.remove(at: at).ended?(code)
      return
    }
    guard let at = sheets.firstIndex(where: { $0.sheet === sheet }) else { return }
    let ending = sheets.remove(at: at)
    out(sheet)
    makeKey(ending.host)
    // Before the answer is given, which can ask for another sheet: that one waits its turn.
    if self.sheet(on: ending.host) == nil,
      let next = waitingSheets.firstIndex(where: { $0.host === ending.host })
    {
      let waited = waitingSheets.remove(at: next)
      begin(waited.sheet, on: waited.host, ended: waited.ended)
    }
    ending.ended?(code)
  }

  // MARK: Menus

  /// Opens a menu at a point in a view, or on the screen over `host` or else the window with the
  /// keyboard. A menu opened from the menu bar belongs to the app rather than one window.
  func open(
    _ menu: NSMenu, at point: NSPoint, in view: NSView?, over host: NSWindow? = nil,
    fromMenuBar: Bool = false
  ) {
    menu.delegate?.menuNeedsUpdate?(menu)
    menu.update()
    let corner =
      view.flatMap { view in view.window?.convertPoint(toScreen: view.convert(point, to: nil)) }
      ?? point
    let menuHost = fromMenuBar ? nil : (view?.window ?? host ?? key)
    self.menu = OpenMenu(menu: menu, host: menuHost, corner: corner)
  }

  /// AppKit posts this when the window server says a window was covered or uncovered. The panes
  /// draw, and web pages animate, only once it says visible.
  private func occlusionChanged(_ window: NSWindow) {
    NotificationCenter.default.post(
      name: NSWindow.didChangeOcclusionStateNotification, object: window)
  }
}
