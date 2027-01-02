import AppKit

/// Why input was not given, in words for the program that sent it.
struct InputRefusal: Error, Equatable {
  let reason: String
}

/// A mouse and keyboard for a headless Zeno, which has neither.
///
/// Events go in where AppKit's own do, so that event monitors, the menu's shortcuts and each
/// window's own handling see one before the view it is for.
@MainActor
enum SyntheticInput {
  /// Gives one piece of input to `window`, or to the panel, sheet or menu over it, and answers
  /// with the class of the view that took it. Points are from the window's top left corner.
  ///
  /// `named` says the sender chose this window, so that input meant for it goes nowhere else.
  static func give(
    _ input: Zeno_SendInput.OneOf_Input?, to window: NSWindow, named: Bool = false
  ) throws(InputRefusal) -> String {
    // A shown Zeno has a person at its mouse and keyboard.
    guard Headless.isOn else {
      throw InputRefusal(
        reason: "this Zeno was not started with --headless, so it takes clicks and keys only from "
          + "the person using it")
    }
    try refuseUnderMenu(input, window)
    switch input {
    case .click(let click): return try self.click(click, in: window)
    case .drag(let drag): return try self.drag(drag, in: window)
    case .move(let move):
      return send(.mouseMoved, try aim(at: move.at, in: window), [])
    case .scroll(let scroll): return try self.scroll(scroll, in: window)
    case .key(let key):
      if HeadlessScreen.shared.menu == nil { try takeKeyboard(window, named: named) }
      try press(key)
      return name(of: HeadlessScreen.shared.key?.firstResponder)
    case .text(let text):
      try takeKeyboard(window, named: named)
      try enter(text)
      return name(of: HeadlessScreen.shared.key?.firstResponder)
    case .menuItem(let path):
      if HeadlessScreen.shared.menu == nil { try takeKeyboard(window, named: named) }
      return try choose(path)
    case nil: throw InputRefusal(reason: "the input was empty")
    }
  }

  // MARK: The mouse

  private struct Target {
    let window: NSWindow
    let point: NSPoint
  }

  /// The frontmost window at a point, and the point in it.
  private static func aim(at point: Zeno_InputPoint, in window: NSWindow) throws(InputRefusal)
    -> Target
  {
    let size = window.frame.size
    guard (0..<size.width).contains(point.x), (0..<size.height).contains(point.y) else {
      throw InputRefusal(
        reason: "\(point.x),\(point.y) is outside the window, which is \(Int(size.width)) by "
          + "\(Int(size.height)) points")
    }
    let onScreen = NSPoint(x: window.frame.minX + point.x, y: window.frame.maxY - point.y)
    for candidate in WindowPicture.stack(over: window).reversed()
    where candidate.frame.contains(onScreen) && !candidate.ignoresMouseEvents {
      let inside = candidate.convertPoint(fromScreen: onScreen)
      guard HeadlessPointer.view(at: inside, in: candidate) != nil else { continue }
      if candidate.attachedSheet != nil {
        throw InputRefusal(
          reason: "a sheet is over the window, so only the sheet takes a click. Answer it first")
      }
      return Target(window: candidate, point: inside)
    }
    throw InputRefusal(reason: "nothing at \(point.x),\(point.y) takes the mouse")
  }

  /// SwiftUI takes a press only from the window server, whatever its hosting view is sent. A
  /// click it lost would read as one that did nothing.
  private static func refuseSwiftUI(_ target: Target) throws(InputRefusal) {
    guard let view = HeadlessPointer.view(at: target.point, in: target.window), isSwiftUI(view)
    else { return }
    throw InputRefusal(
      reason: "SwiftUI draws what is there (\(name(of: view))), and it takes no clicks in a "
        + "headless Zeno. `zeno docs headless` says what works instead")
  }

  /// Whether SwiftUI handles a view's mouse itself, as it does for all but the AppKit controls,
  /// such as a text field, that it puts inside its own views.
  static func isSwiftUI(_ view: NSView) -> Bool {
    if view is NSControl || view is NSText { return false }
    return sequence(first: type(of: view) as AnyClass, next: { class_getSuperclass($0) })
      .contains { Bundle(for: $0).bundleIdentifier?.hasPrefix("com.apple.SwiftUI") == true }
  }

  private static func click(_ click: Zeno_InputClick, in window: NSWindow) throws(InputRefusal)
    -> String
  {
    if let open = HeadlessScreen.shared.menu { return try clickMenu(open, click, in: window) }
    let target = try aim(at: click.at, in: window)
    if click.button != .right { try refuseSwiftUI(target) }
    let flags = NSEvent.ModifierFlags(zenoNames: click.modifiers)
    let buttons: (down: NSEvent.EventType, up: NSEvent.EventType)
    switch click.button {
    case .right: buttons = (.rightMouseDown, .rightMouseUp)
    case .middle: buttons = (.otherMouseDown, .otherMouseUp)
    default: buttons = (.leftMouseDown, .leftMouseUp)
    }
    var took = ""
    holding(flags) {
      _ = send(.mouseMoved, target, flags)
      for count in 1...max(1, min(Int(click.count), 3)) {
        took = press(buttons.down, then: [(buttons.up, target.point)], target, flags, count: count)
      }
    }
    return took
  }

  private static func drag(_ drag: Zeno_InputDrag, in window: NSWindow) throws(InputRefusal)
    -> String
  {
    let from = try aim(at: drag.from, in: window)
    try refuseSwiftUI(from)
    // Outside the window too, since letting go there means something of its own.
    let end = from.window.convertPoint(
      fromScreen: NSPoint(x: window.frame.minX + drag.to.x, y: window.frame.maxY - drag.to.y))
    let steps = max(2, min(Int(drag.steps), 200))
    var path = (1...steps).map { step -> (NSEvent.EventType, NSPoint) in
      let share = CGFloat(step) / CGFloat(steps)
      return (
        .leftMouseDragged,
        NSPoint(
          x: from.point.x + (end.x - from.point.x) * share,
          y: from.point.y + (end.y - from.point.y) * share)
      )
    }
    path.append((.leftMouseUp, end))
    let flags = NSEvent.ModifierFlags(zenoNames: drag.modifiers)
    var took = ""
    guard let pane = HeadlessPointer.view(at: from.point, in: from.window) as? SurfaceView else {
      holding(flags) { took = press(.leftMouseDown, then: path, from, flags, count: 1) }
      return took
    }
    holding(flags) { took = send(.leftMouseDown, from, flags, count: 1) }
    let rest: @MainActor () -> Void = {
      holding(flags) {
        for (type, point) in path {
          if let event = mouse(type, at: point, in: from.window, flags, count: 1) {
            deliver(event, in: from.window)
          }
        }
        HeadlessPointer.released()
        HeadlessScreen.shared.pressedButtons = 0
      }
    }
    // A person holds the button until the file comes along, which takes the core's answer.
    if !pane.whenFilesAreFound(rest) { rest() }
    return took
  }

  /// Presses a button, with what follows already waiting. A control that tracks the mouse itself
  /// reads those from the queue before its `mouseDown` returns; what it leaves is sent on here.
  private static func press(
    _ down: NSEvent.EventType, then following: [(NSEvent.EventType, NSPoint)], _ target: Target,
    _ flags: NSEvent.ModifierFlags, count: Int
  ) -> String {
    for (type, point) in following {
      if let event = mouse(type, at: point, in: target.window, flags, count: count) {
        NSApp.postEvent(event, atStart: false)
      }
    }
    let took = send(down, target, flags, count: count)
    let rest = following.reduce(into: NSEvent.EventTypeMask()) {
      $0.formUnion(NSEvent.EventTypeMask(type: $1.0))
    }
    while let event = NSApp.nextEvent(
      matching: rest, until: .distantPast, inMode: .default, dequeue: true)
    {
      deliver(event, in: target.window)
    }
    HeadlessPointer.released()
    HeadlessScreen.shared.pressedButtons = 0
    return took
  }

  private static func send(
    _ type: NSEvent.EventType, _ target: Target, _ flags: NSEvent.ModifierFlags, count: Int = 0
  ) -> String {
    let took = name(of: HeadlessPointer.view(at: target.point, in: target.window))
    if let event = mouse(type, at: target.point, in: target.window, flags, count: count) {
      deliver(event, in: target.window)
    }
    return took
  }

  private static func deliver(_ event: NSEvent, in window: NSWindow) {
    HeadlessScreen.shared.noticed(event, in: window)
    handle(event) {
      // An event made without a window says so, and AppKit would drop it.
      if event.window == nil { window.sendEvent(event) } else { NSApp.sendEvent(event) }
    }
  }

  private static func handle(_ event: NSEvent, _ body: () -> Void) {
    let app = NSApp as? HeadlessApplication
    app?.handling = event
    body()
    app?.handling = nil
  }

  private static func mouse(
    _ type: NSEvent.EventType, at point: NSPoint, in window: NSWindow,
    _ flags: NSEvent.ModifierFlags, count: Int
  ) -> NSEvent? {
    NSEvent.mouseEvent(
      with: type, location: point, modifierFlags: flags,
      timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
      context: nil, eventNumber: 0, clickCount: count,
      pressure: type == .leftMouseDown || type == .leftMouseDragged ? 1 : 0)
  }

  private static func scroll(_ scroll: Zeno_InputScroll, in window: NSWindow) throws(InputRefusal)
    -> String
  {
    let target = try aim(at: scroll.at, in: window)
    guard scroll.dx.isFinite, scroll.dy.isFinite else {
      throw InputRefusal(reason: "a scroll is a number of points")
    }
    let points = { (by: Double) in Int32(max(-100_000, min(by, 100_000))) }
    let flags = NSEvent.ModifierFlags(zenoNames: scroll.modifiers)
    guard
      let wheel = CGEvent(
        scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
        wheel1: points(scroll.dy), wheel2: points(scroll.dx), wheel3: 0)
    else { throw InputRefusal(reason: "macOS made no scroll event") }
    // Made without a window, and an event with none gives its place on the main screen, measured
    // from the bottom, as its place in the window. So it is put where that comes out right.
    let height = NSScreen.screens.first?.frame.height ?? 0
    wheel.location = CGPoint(x: target.point.x, y: height - target.point.y)
    wheel.flags = CGEventFlags(rawValue: UInt64(flags.rawValue))
    guard let event = NSEvent(cgEvent: wheel) else {
      throw InputRefusal(reason: "macOS made no scroll event")
    }
    let took = name(of: HeadlessPointer.view(at: target.point, in: target.window))
    holding(flags) { deliver(event, in: target.window) }
    return took
  }

  // MARK: The keyboard

  /// Gives a window the keyboard, unless a sheet or panel over it has it, or a panel over no
  /// window, such as the quick terminal.
  private static func takeKeyboard(_ window: NSWindow, named: Bool) throws(InputRefusal) {
    if let key = HeadlessScreen.shared.key {
      if WindowPicture.stack(over: window).contains(where: { $0 === key }) { return }
      if key is NSPanel, key.parent == nil, !key.isSheet {
        guard !named else {
          throw InputRefusal(
            reason: "a panel over no window, such as the quick terminal, has the keyboard. Put it "
              + "away first, or leave out --window to type in it")
        }
        return
      }
    }
    window.makeKeyAndOrderFront(nil)
  }

  private static let modifierKeys: [(NSEvent.ModifierFlags, UInt16)] = [
    (.control, 0x3B), (.option, 0x3A), (.shift, 0x38), (.command, 0x37),
  ]

  private static func press(_ key: Zeno_InputKey) throws(InputRefusal) {
    guard
      let code = (0..<UInt16(128)).first(where: { KeyNames.name(forMacOSKeycode: $0) == key.key })
    else { throw InputRefusal(reason: "no key on a Mac's keyboard is \(key.key)") }
    let flags = NSEvent.ModifierFlags(zenoNames: key.modifiers)
    if HeadlessScreen.shared.menu != nil {
      guard code == 0x35 else {
        throw InputRefusal(
          reason: "a menu is open. Choose from it with `zeno input menu`, or close it with "
            + "`zeno input key escape`")
      }
      HeadlessScreen.shared.menu = nil
      return
    }
    let typed = characters(code, flags)
    try stroke(code, flags, typed.characters, ignoringModifiers: typed.plain)
  }

  private static func enter(_ text: String) throws(InputRefusal) {
    guard HeadlessScreen.shared.menu == nil else {
      throw InputRefusal(reason: "a menu is open, so nothing can be typed into the window")
    }
    for character in text {
      switch character {
      case "\n", "\r", "\r\n": try stroke(0x24, [], "\r", ignoringModifiers: "\r")
      case "\t": try stroke(0x30, [], "\t", ignoringModifiers: "\t")
      default:
        let typed = String(character)
        let key = layout[typed]
        try stroke(
          key?.code ?? 0, key?.shift == true ? .shift : [], typed,
          ignoringModifiers: key.map { characters($0.code, []).plain } ?? typed)
      }
    }
  }

  /// Which key types each character on this Mac's keyboard layout, alone or with shift.
  private static let layout: [String: (code: UInt16, shift: Bool)] = {
    var found: [String: (code: UInt16, shift: Bool)] = [:]
    for shift in [false, true] {
      for code in UInt16(0)..<0x33 {
        let typed = characters(code, shift ? .shift : []).characters
        if !typed.isEmpty, found[typed] == nil { found[typed] = (code, shift) }
      }
    }
    return found
  }()

  private static func characters(
    _ code: UInt16, _ flags: NSEvent.ModifierFlags
  ) -> (characters: String, plain: String) {
    let event = keyDown(code, flags)
    return (event?.characters ?? "", event?.charactersIgnoringModifiers ?? "")
  }

  /// A key as macOS makes one, though for no window.
  private static func keyDown(_ code: UInt16, _ flags: NSEvent.ModifierFlags) -> NSEvent? {
    let made = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true)
    // Which kind of key it is stays. A modifier the person is holding does not.
    let kind = made?.flags.intersection([.maskSecondaryFn, .maskNumericPad]) ?? []
    made?.flags = kind.union(CGEventFlags(rawValue: UInt64(flags.rawValue)))
    return made.flatMap { NSEvent(cgEvent: $0) }
  }

  /// The modifiers going down one at a time, what is done under them, and the modifiers coming
  /// up, as fingers do it: some of Zeno's gestures end when a modifier is let go.
  private static func holding(_ flags: NSEvent.ModifierFlags, _ body: () -> Void) {
    let modifiers = modifierKeys.filter { flags.contains($0.0) }
    var held: NSEvent.ModifierFlags = []
    for (flag, key) in modifiers {
      held.insert(flag)
      sendKey(.flagsChanged, key, held, "", "")
    }
    body()
    for (flag, key) in modifiers.reversed() {
      held.remove(flag)
      sendKey(.flagsChanged, key, held, "", "")
    }
  }

  private static func stroke(
    _ code: UInt16, _ flags: NSEvent.ModifierFlags, _ characters: String,
    ignoringModifiers plain: String
  ) throws(InputRefusal) {
    guard HeadlessScreen.shared.key != nil else {
      throw InputRefusal(reason: "no window has the keyboard")
    }
    let all = keyDown(code, flags)?.modifierFlags ?? flags
    holding(flags) {
      sendKey(.keyDown, code, all, characters, plain)
      sendKey(.keyUp, code, all, characters, plain)
    }
  }

  private static func sendKey(
    _ type: NSEvent.EventType, _ code: UInt16, _ flags: NSEvent.ModifierFlags,
    _ characters: String, _ plain: String
  ) {
    HeadlessScreen.shared.heldModifiers = flags.subtracting([.function, .numericPad])
    guard let window = HeadlessScreen.shared.key,
      let pressed = NSEvent.keyEvent(
        with: type, location: .zero, modifierFlags: flags,
        timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
        context: nil, characters: characters, charactersIgnoringModifiers: plain,
        isARepeat: false, keyCode: code)
    else { return }
    // AppKit calls no event monitor for an event handed to a window.
    let event = KeypadEnter.read(pressed, by: window.firstResponder)
    // In AppKit's order, though not by its hand: it would give the key to the window it takes to
    // have the keyboard, and it knows of none here.
    handle(event) {
      // The menu gets the key macOS made, because it matches ⇧ in no other.
      if type == .keyDown, isChord(event),
        window.performKeyEquivalent(with: event) || pressButton(for: event, in: window)
          || NSApp.mainMenu?.performKeyEquivalent(with: keyDown(code, flags) ?? event) == true
      {
        return
      }
      // A key let go under ⌘ is one no window hears of.
      if type == .keyUp, flags.contains(.command) { return }
      let first = window.firstResponder
      window.sendEvent(event)
      if type == .keyDown, ["\r", "\u{1b}"].contains(event.characters), passesOn(first),
        HeadlessScreen.shared.shows(window)
      {
        _ = pressButton(for: event, in: window)
      }
    }
  }

  /// Whether a view leaves Return and Escape to its window's buttons, as a text field does and
  /// a terminal does not.
  private static func passesOn(_ first: NSResponder?) -> Bool {
    first is NSWindow || first is NSControl || (first as? NSText)?.isFieldEditor == true
  }

  /// Presses the button a key stands for, which AppKit does only in a window it has shown.
  private static func pressButton(for event: NSEvent, in window: NSWindow) -> Bool {
    let held = event.modifierFlags.intersection([.command, .control, .option, .shift])
    func find(in view: NSView) -> NSButton? {
      if view.isHidden { return nil }
      if let button = view as? NSButton, button.isEnabled, !button.keyEquivalent.isEmpty,
        button.keyEquivalent == event.charactersIgnoringModifiers,
        button.keyEquivalentModifierMask == held
      {
        return button
      }
      return view.subviews.lazy.compactMap(find).first
    }
    guard let button = window.contentView.flatMap(find) else { return false }
    button.performClick(nil)
    return true
  }

  /// Whether AppKit offers a key to menus and buttons before the view with the keyboard.
  private static func isChord(_ event: NSEvent) -> Bool {
    !event.modifierFlags.isDisjoint(with: [.command, .control])
      || event.modifierFlags.contains(.function)
  }

  // MARK: Menus

  /// An open menu has the mouse and the keyboard of the window it is over, and is all that
  /// answers until it closes.
  private static func refuseUnderMenu(_ input: Zeno_SendInput.OneOf_Input?, _ window: NSWindow)
    throws(InputRefusal)
  {
    guard let open = HeadlessScreen.shared.menu else { return }
    if let host = open.host, !WindowPicture.stack(over: window).contains(where: { $0 === host }),
      !(host is NSPanel && host.parent == nil && !host.isSheet)
    {
      let over = Windows.all.first {
        WindowPicture.stack(over: $0.platformWindow).contains { $0 === host }
      }
      throw InputRefusal(
        reason: "a menu is open over \(over?.name ?? "another window"). Choose from it, or close "
          + "it with `zeno input key escape`, with `--window` naming that window")
    }
    switch input {
    case .drag, .move, .scroll:
      throw InputRefusal(
        reason: "a menu is open. Choose from it with `zeno input menu`, or close it with "
          + "`zeno input key escape`")
    default: break
    }
  }

  private static func clickMenu(
    _ open: HeadlessScreen.OpenMenu, _ click: Zeno_InputClick, in window: NSWindow
  ) throws(InputRefusal) -> String {
    let point = NSPoint(x: click.at.x, y: window.frame.height - click.at.y)
    guard let item = MenuPicture(open).item(at: point, in: window) else {
      HeadlessScreen.shared.menu = nil
      return "nothing: the click closed the menu"
    }
    return try choose(item)
  }

  /// Chooses an item by its title from the open menu, or from the menu bar when none is open.
  /// `Window > Conversations` names one in a submenu.
  private static func choose(_ path: String) throws(InputRefusal) -> String {
    var menu = HeadlessScreen.shared.menu?.menu ?? NSApp.mainMenu
    var chosen: NSMenuItem?
    for title in path.components(separatedBy: " > ") {
      guard let current = menu else {
        throw InputRefusal(reason: "\(chosen?.title ?? "the menu") has no items under it")
      }
      current.delegate?.menuNeedsUpdate?(current)
      current.update()
      let items = current.items.filter { !$0.isHidden && !$0.isSeparatorItem }
      guard let item = items.first(where: { self.title(of: $0) == title }) else {
        throw InputRefusal(
          reason: "the menu has no \"\(title)\". It has: "
            + items.map(self.title(of:)).joined(separator: ", "))
      }
      chosen = item
      menu = item.submenu
    }
    guard let chosen else { throw InputRefusal(reason: "no menu item was named") }
    return try choose(chosen)
  }

  /// What the person reads for an item. In the menu bar that is its menu's title, and the app's
  /// name for the first.
  private static func title(of item: NSMenuItem) -> String {
    guard item.menu === NSApp.mainMenu, let submenu = item.submenu else { return item.title }
    return submenu.title.isEmpty ? "Zeno" : submenu.title
  }

  /// What the open menu holds, without the lines between.
  static var openMenuItems: [NSMenuItem] {
    (HeadlessScreen.shared.menu?.menu.items ?? []).filter { !$0.isHidden && !$0.isSeparatorItem }
  }

  private static func choose(_ item: NSMenuItem) throws(InputRefusal) -> String {
    guard item.isEnabled else {
      throw InputRefusal(reason: "\"\(item.title)\" is dimmed, so it cannot be chosen")
    }
    let screen = HeadlessScreen.shared
    if let submenu = item.submenu {
      let fromMenuBar =
        item.menu === NSApp.mainMenu || (screen.menu != nil && screen.menu?.host == nil)
      let corner =
        screen.menu?.corner
        ?? (screen.main ?? screen.key).map { NSPoint(x: $0.frame.minX, y: $0.frame.maxY) }
      screen.open(
        submenu, at: corner ?? .zero, in: nil, over: screen.menu?.host, fromMenuBar: fromMenuBar)
      return title(of: item)
    }
    // Held across the closing, because an item does not keep its menu and a context menu has no
    // other owner once it is closed.
    let menu = item.menu
    screen.menu = nil
    if let menu { menu.performActionForItem(at: menu.index(of: item)) }
    return item.title
  }

  private static func name(of view: NSResponder?) -> String {
    // Without what a SwiftUI host is generic over, which runs to a page.
    view.map { String(String(describing: type(of: $0)).prefix { $0 != "<" }) } ?? ""
  }
}
