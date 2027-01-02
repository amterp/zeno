import AppKit

/// The menu bar, which is where a macOS keybinding actually lives.
///
/// Not decoration, and not a second way to do things: on macOS a key equivalent is dispatched
/// from the main menu, so without an item here ⌘D is inert no matter what any view implements.
/// Putting splits here rather than matching chords in `keyDown` is what makes them the
/// platform's own keybindings - the user can rebind them in System Settings, they show the
/// shortcut they are bound to, and they keep working when that is not the one we assumed
/// (`README.md`, native feel).
///
/// The shortcuts are Ghostty's, deliberately. Somebody arriving from the terminal Zeno
/// embeds should not have to learn a second set of them for the same actions.
@MainActor
public enum AppMenu {
  /// One item, as a table rather than as a call, so a test can read what was installed.
  public struct Item {
    public let title: String
    public let action: Selector
    public let key: String
    public let modifiers: NSEvent.ModifierFlags
    public let group: MenuActions.Group

    /// Which of several near-identical items this is, for the actions that come numbered.
    public let tag: Int

    /// The core's own name for the action, as `Action::as_str` spells it.
    ///
    /// Carried onto the item so that a dispatch can say which action fired without inverting
    /// the selector table - and so a rename in the core moves the log line with it rather than
    /// leaving a second spelling here to drift.
    public let name: String
    var binding: Core.Binding? = nil
  }

  /// What Zeno does, as the core says it is bound.
  ///
  /// Built from the core rather than declared here, which is what makes rebinding one thing:
  /// a config file that moves `split_right` moves this item, and on macOS this item *is* the
  /// binding - a key equivalent on a menu item is how the platform decides what a chord means.
  ///
  /// An action with no chord is still an item. Somebody who unbound it did so to get the
  /// shortcut back, not to lose the action - and a menu is also where you look when you have
  /// forgotten what something is called.
  public static func paneItems(_ bindings: [Core.Binding]) -> [Item] {
    bindings.compactMap { binding in
      if binding.action.contains(".") && !binding.action.hasPrefix("core.") {
        return Item(
          title: binding.action,
          action: #selector(ZenoWindow.runBoundPluginAction(_:)),
          key: menuKeyEquivalent(forKeyNamed: binding.key) ?? "",
          modifiers: menuModifiers(binding.modifiers),
          group: .plugins, tag: 0, name: binding.action,
          binding: binding.argsJSON == nil ? nil : binding)
      }
      guard let described = MenuActions.byName[binding.shortAction] else {
        // A core that names an action this shell has never heard of. Skipped rather than
        // guessed at, and said out loud: the symptom otherwise is a menu quietly missing a
        // line nobody can find.
        Core.warn(
          "menu.action.unknown",
          [
            "action": binding.action,
            "impact": "that action has no menu item and no shortcut; everything else in the "
              + "menu is unaffected",
            "check": "whether this shell is older than the core it is running against",
          ])
        return nil
      }
      if let machine = binding.splitMachine {
        return Item(
          title: "\(described.title) on \(machine)",
          action: #selector(ZenoWindow.runConfiguredSplit(_:)),
          key: menuKeyEquivalent(forKeyNamed: binding.key) ?? "",
          modifiers: menuModifiers(binding.modifiers),
          group: described.group, tag: described.tag, name: binding.action, binding: binding)
      }
      // An action of a view of Zeno's - a text field, or the conversation - gets no key
      // equivalent: the menu would take its chord before any view, enabled or not, and the
      // chord has to reach a pane whenever no such view holds the keyboard. The view matches it
      // instead (`BannerReplyField`, `MessageBoxTextView`, `ConversationHost.handles`). A URL
      // canvas's actions are the same case, and the core matches their chords.
      return Item(
        title: described.title, action: described.selector,
        key: binding.hasNoKeyEquivalent ? "" : menuKeyEquivalent(forKeyNamed: binding.key) ?? "",
        modifiers: binding.hasNoKeyEquivalent ? [] : menuModifiers(binding.modifiers),
        group: described.group, tag: described.tag, name: binding.shortAction)
    }
  }

  /// Builds the smallest menu bar that makes the platform's shortcuts work.
  ///
  /// An app with no menu at all is one a person cannot quit normally, and one whose ⌘V does
  /// nothing.
  ///
  /// Copy is here beside paste, and both go through the responder chain rather than through a
  /// chord matched in `keyDown`: that is how macOS decides what these mean, so a person who
  /// has rebound either gets what they bound. A pane's selection is the surface's own - made
  /// against the grid libghostty already painted - so neither needs a daemon to agree.
  public static func build(target: AnyObject, bindings: [Core.Binding]) -> NSMenu {
    let menu = MainMenu()

    let items = paneItems(bindings)

    let appItem = NSMenuItem()
    let appMenu = LoggedMenu()
    // The platform puts quitting last, so the app's other items go above the pair.
    let quitting = ["quit_and_close_sessions"]
    let others = items.filter { $0.group == .app && !quitting.contains($0.name) }
    for item in others {
      appMenu.addItem(entry(for: item, target: target))
    }
    if !others.isEmpty { appMenu.addItem(.separator()) }
    // Named for what it leaves behind rather than just "Quit Zeno". Quitting has always left
    // every session running, which is the founding promise and stays the default - and it was
    // invisible, so nobody could rely on it and nobody could ask for the other thing. The pair
    // is what makes the choice a choice (kan a_28YghIUw2).
    appMenu.addItem(
      withTitle: "Quit Zeno, Leaving Sessions Running",
      action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
    for item in items where item.group == .app && quitting.contains(item.name) {
      appMenu.addItem(entry(for: item, target: target))
    }
    appItem.submenu = appMenu
    menu.addItem(appItem)

    let editItem = NSMenuItem()
    let editMenu = EditMenu(title: "Edit")
    // nil target: AppKit walks the responder chain, which lands on the focused surface, or on
    // the text field holding the keyboard.
    // Undo and Redo name their target: see `TextUndo`.
    let undo = editMenu.addItem(
      withTitle: "Undo", action: #selector(TextUndo.undo(_:)), keyEquivalent: "z")
    undo.target = TextUndo.shared
    // An uppercase key equivalent is AppKit's spelling of shift held.
    let redo = editMenu.addItem(
      withTitle: "Redo", action: #selector(TextUndo.redo(_:)), keyEquivalent: "Z")
    redo.target = TextUndo.shared
    editMenu.addItem(.separator())
    editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
    editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
    editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
    editItem.submenu = editMenu
    menu.addItem(editItem)

    // One menu per group, in the order the groups are declared, and none for a group nothing
    // landed in. Splitting a pane and opening a list of shortcuts are not the same kind of
    // thing, and a single menu holding both is one nobody can scan.
    for group in MenuActions.Group.allCases where group != .app {
      let inGroup = items.filter { $0.group == group }
      if inGroup.isEmpty { continue }
      let groupItem = NSMenuItem()
      let groupMenu = LoggedMenu(title: group.rawValue)
      for item in inGroup {
        groupMenu.addItem(entry(for: item, target: target))
        if item.name == "reopen_window" {
          groupMenu.addItem(ReopenWindowMenu.shared.item())
        }
        if item.name == "reopen_pane" {
          groupMenu.addItem(RecentlyClosedMenu.shared.item())
        }
        if item.name == "set_up_zeno" {
          let tour = NSMenuItem(
            title: "Zeno Tour", action: #selector(ZenoWindow.runBoundPluginAction(_:)),
            keyEquivalent: "")
          tour.target = target
          tour.representedObject = "tour.start"
          groupMenu.addItem(tour)
        }
      }
      if group == .tab {
        groupMenu.addItem(MoveTabMenu.shared.item())
      }
      if group == .window {
        groupMenu.addItem(.separator())
        groupMenu.addItem(WindowConversationsMenu.shared.item())
        groupMenu.addItem(HiddenPanesMenu.shared.item())
      }
      groupItem.submenu = groupMenu
      menu.addItem(groupItem)
    }

    return menu
  }

  /// Builds the menu bar and makes it this app's, with its Help menu named as the Help menu.
  ///
  /// Naming it is what puts macOS's menu search there: type "rename" and it points at both
  /// rename items with the chords they are on, which is the platform's own answer to "what is
  /// the shortcut for this" beside the list `show_shortcuts` opens.
  public static func install(target: AnyObject, bindings: [Core.Binding]) {
    let menu = build(target: target, bindings: bindings)
    KeycapView.apply(bindings: bindings)
    NSApp.mainMenu = menu
    NSApp.helpMenu =
      menu.items.first { $0.submenu?.title == MenuActions.Group.help.rawValue }?.submenu
  }

  /// One of Zeno's actions as a menu item.
  ///
  /// An explicit target rather than the responder chain, because the first responder is a
  /// surface and these are not a surface's business. A chain walk would also make ⌘W mean
  /// "close the window" the moment no pane has focus, which is not what it says.
  ///
  /// The action's name rides along in `representedObject`, which is what tells `LoggedMenu`
  /// this item is one of Zeno's and what to call it. Copy, Paste and the plain Quit item are
  /// built without one and write no record: they are the platform's, not the core's.
  private static func entry(for item: Item, target: AnyObject) -> NSMenuItem {
    let entry = NSMenuItem(title: item.title, action: item.action, keyEquivalent: item.key)
    entry.keyEquivalentModifierMask = item.modifiers
    entry.tag = item.tag
    entry.target = target
    if let binding = item.binding {
      entry.representedObject = binding
    } else {
      entry.representedObject = item.name
    }
    return entry
  }
}

/// A menu that writes down what was chosen before it dispatches it.
///
/// On macOS a key equivalent is dispatched from the menu, so this is the only place a bound
/// action's press exists at all: the keymap in the core never sees a chord Zeno consumes, and
/// `input.key` records only keys that reach a pane. The log then had every effect and none of
/// the causes - eight `pane.font_size` lines 100 ms apart read as a replay bug for an evening
/// before a doc comment settled that somebody had held the chord (kan a_2KHGYh7xD).
///
/// Written before the dispatch rather than after, because the record is the cause and a cause
/// that lands after its effect is not one a reader can follow.
///
/// Every menu `AppMenu.build` makes is one of these, because AppKit dispatches a key equivalent
/// through the submenu holding the item rather than through the menu bar.
@MainActor
class LoggedMenu: NSMenu {
  override func performKeyEquivalent(with event: NSEvent) -> Bool {
    // AppKit can send a key equivalent directly to its target.
    Core.invoked(by: .keyboard) { super.performKeyEquivalent(with: event) }
  }

  override func performActionForItem(at index: Int) {
    // `NSApp` is implicitly unwrapped and is nil until an application exists, so it is read as
    // the optional it is: a log line must not be the thing that ends the process. No event and
    // a menu pick are the same news anyway - nothing was pressed.
    let application: NSApplication? = NSApp
    let event = application?.currentEvent
    if items.indices.contains(index),
      let fields = BoundAction.record(item: items[index], event: event)
    {
      BoundAction.report(fields)
    }
    // A key equivalent is the keyboard's gesture, and anything else a pick from the menu.
    let input: Zeno_HumanInput = event?.type == .keyDown ? .keyboard : .menu
    Core.invoked(by: input) { super.performActionForItem(at: index) }
  }
}

/// The menu bar, which also takes a chord pressed on the numeric keypad for the same chord on
/// its main-row key.
///
/// AppKit matches a key equivalent by the character the key types, and ⌘ with the keypad's +
/// types `+`, which no item is on: Bigger Text is on ⌘=, the key + is printed above. So a keypad
/// chord no item takes is offered again as its main-row key, which follows whatever is bound
/// there, rebinds included, and leaves the keymap one chord per action. Only with ⌘ or ⌃ held:
/// a keypad key without them is typing, and belongs to the pane. The keypad's Enter types nothing,
/// so it stands for Return whatever is held.
@MainActor
final class MainMenu: LoggedMenu {
  override func performKeyEquivalent(with event: NSEvent) -> Bool {
    if super.performKeyEquivalent(with: event) { return true }
    guard let mainRow = NumpadAlias.mainRow(of: event) else { return false }
    return super.performKeyEquivalent(with: mainRow)
  }
}

/// The main-row key a numeric keypad key stands for in a chord.
enum NumpadAlias {
  /// The keypad's keys that type what a main-row key types, by name, and + on the key it is
  /// printed above. The keypad's * has no main-row key of its own, and its Enter is `KeypadEnter`'s.
  static func mainRowKey(forNumpadKeyNamed name: String) -> String? {
    switch name {
    case "NumpadAdd", "NumpadEqual": return "Equal"
    case "NumpadSubtract": return "Minus"
    case "NumpadDecimal": return "Period"
    case "NumpadDivide": return "Slash"
    default:
      guard name.hasPrefix("Numpad"), let digit = Int(name.dropFirst(6)), (0...9).contains(digit)
      else { return nil }
      return "Digit\(digit)"
    }
  }

  /// `event` as though pressed on the main-row key its keypad key stands for, or nil when it is
  /// not a keypad chord: no ⌘ or ⌃ held, or a key with no main-row counterpart.
  ///
  /// The physical key is kept, except Enter's, so anything reading the key code still sees the
  /// keypad.
  static func mainRow(of event: NSEvent) -> NSEvent? {
    if let pressed = KeypadEnter.asReturnForMenu(event) { return pressed }
    let flags = event.modifierFlags
    guard event.type == .keyDown, flags.contains(.numericPad),
      !flags.isDisjoint(with: [.command, .control]),
      let name = KeyNames.name(forMacOSKeycode: event.keyCode),
      let key = mainRowKey(forNumpadKeyNamed: name),
      let characters = menuKeyEquivalent(forKeyNamed: key)
    else { return nil }
    return NSEvent.keyEvent(
      with: .keyDown, location: event.locationInWindow,
      modifierFlags: flags.subtracting(.numericPad), timestamp: event.timestamp,
      windowNumber: event.windowNumber, context: nil, characters: characters,
      charactersIgnoringModifiers: characters, isARepeat: event.isARepeat,
      keyCode: event.keyCode)
  }
}

/// The Edit menu, which gives up Undo, Redo and Cut's chords while no text is being edited.
///
/// A key equivalent is offered to the menu before any view, enabled or not, so an item on ⌘Z
/// would take it from every pane - and a program in a pane may want it. Only a text field of
/// Zeno's has anything to undo or cut, so the menu takes those three only while one holds the
/// keyboard, and otherwise the press goes on to the pane as if the items were not there. Kept as
/// real key equivalents rather than matched by each field, so the menu shows them, a shortcut
/// remapped in System Settings is honored, and every field - reply, message box, find bar,
/// rename sheet - gets them at once. Copy and Paste are a pane's actions too, and stay as they
/// were.
@MainActor
final class EditMenu: LoggedMenu {
  /// The text being typed in, or nil while no text field holds the keyboard. Settable so a test
  /// can say without a key window.
  static var editedText: () -> NSTextView? = {
    ZenoWindow.textBeingEdited(by: NSApp.keyWindow?.firstResponder) as? NSTextView
  }

  /// The view inside a canvas's page that holds the keyboard, or nil. A field in the page keeps
  /// its own undo history and cuts its own text, so these chords are the page's while it does.
  static var editedCanvas: () -> NSView? = {
    CanvasView.pageView(holding: NSApp.keyWindow?.firstResponder)
  }

  // AppKit offers key equivalents on the main thread, though NSMenu does not say so.
  override func performKeyEquivalent(with event: NSEvent) -> Bool {
    let editing = MainActor.assumeIsolated {
      EditMenu.editedText() != nil || EditMenu.editedCanvas() != nil
    }
    guard EditMenu.takes(event, editing: editing) else { return false }
    return super.performKeyEquivalent(with: event)
  }

  /// Whether the menu may take a key press: anything but Undo's, Redo's or Cut's chord, and
  /// those only while text is being edited.
  nonisolated static func takes(_ event: NSEvent, editing: Bool) -> Bool {
    editing || !textOnly(event)
  }

  nonisolated private static func textOnly(_ event: NSEvent) -> Bool {
    let key = event.charactersIgnoringModifiers?.lowercased()
    let held = event.modifierFlags.intersection([.shift, .control, .option, .command])
    switch (key, held) {
    case ("z", [.command]), ("z", [.command, .shift]), ("x", [.command]): return true
    default: return false
    }
  }
}

/// Undo and Redo in the text field holding the keyboard.
///
/// Not left to the responder chain, where AppKit's own `undo:` is the window's: it undoes with
/// the window's undo manager, which need not be the one a text view recorded its typing with -
/// the message box keeps its own, and SwiftUI may hand a `TextEditor` another. And an undo
/// changes a text view's text without telling its delegate, so the core never heard that the
/// message box's words were taken back and a banner's reply kept the undone words. So this asks
/// the text view for the undo manager it recorded with, and tells the text view's delegate
/// afterwards, as typing would have.
@MainActor
final class TextUndo: NSObject, NSMenuItemValidation {
  static let shared = TextUndo()

  @objc func undo(_ sender: Any?) {
    if let text = EditMenu.editedText() {
      guard let history = text.undoManager, history.canUndo else { return }
      history.undo()
      text.didChangeText()
    } else if let history = EditMenu.editedCanvas()?.undoManager, history.canUndo {
      history.undo()
    }
  }

  @objc func redo(_ sender: Any?) {
    if let text = EditMenu.editedText() {
      guard let history = text.undoManager, history.canRedo else { return }
      history.redo()
      text.didChangeText()
    } else if let history = EditMenu.editedCanvas()?.undoManager, history.canRedo {
      history.redo()
    }
  }

  func validateMenuItem(_ item: NSMenuItem) -> Bool {
    let history = (EditMenu.editedText() ?? EditMenu.editedCanvas())?.undoManager
    switch item.action {
    case #selector(undo(_:)): return history?.canUndo ?? false
    case #selector(redo(_:)): return history?.canRedo ?? false
    default: return false
    }
  }
}

/// What a bound action's press looks like in the run log.
///
/// Pure, so what a dispatch records can be asserted without a menu bar or a keyboard. The two
/// things there are to go on are the item that fired and the event AppKit was dispatching -
/// AppKit does not otherwise say how an item was picked.
enum BoundAction {
  static let event = "input.bound.action"

  static func name(of item: NSMenuItem) -> String? {
    (item.representedObject as? Core.Binding)?.action ?? (item.representedObject as? String)
  }

  /// The fields for one dispatch, or nothing when the item is not one of Zeno's actions.
  ///
  /// `key` and `mods` are the two `input.bound.text` already carries, spelled by the same
  /// translation `input.key` goes through, so a reader who knows one record knows this one.
  /// They are empty rather than absent on a menu pick, so every line of this event has one
  /// shape. Nothing here is what was typed: a chord's name is not text, and the bytes an
  /// ordinary keystroke produces stay behind `ZENO_LOG_INPUT` where they were.
  static func record(item: NSMenuItem, event: NSEvent?) -> [String: String]? {
    guard let name = Self.name(of: item) else { return nil }
    let pressed = chord(matching: event, for: item)
    return [
      "action": name,
      "key": pressed.map { KeyNames.name(forMacOSKeycode: UInt16($0.keyCode)) ?? "unidentified" }
        ?? "",
      "mods": pressed?.modifierFlags.zenoNames.joined(separator: "+") ?? "",
      "repeat": pressed?.isARepeat == true ? "true" : "false",
      "source": pressed == nil ? "menu" : "chord",
    ]
  }

  /// Writes one of the records below to the run log, and counts the action as used.
  ///
  /// Holding a chord is one use however often it repeats. A mouse button is neither a chord nor
  /// a menu pick, so its actions are only logged.
  static func report(_ fields: [String: String]) {
    Core.debug(event, fields)
    let source: Zeno_ActionSource? =
      switch fields["source"] {
      case "chord": .chord
      case "menu", "context_menu": .menu
      case "omni_bar": .omniBar
      default: nil
      }
    guard let source, let action = fields["action"], fields["repeat"] != "true" else { return }
    Core.actionUsed(action, source)
  }

  /// The fields for an action a mouse button asked for, in the shape a menu pick writes: no
  /// key and no modifiers, since a button is neither.
  static func record(mouse action: String) -> [String: String] {
    ["action": action, "key": "", "mods": "", "repeat": "false", "source": "mouse"]
  }

  /// The fields for an action picked from the omni bar, in the shape a menu pick writes.
  static func record(omniBar action: String) -> [String: String] {
    ["action": action, "key": "", "mods": "", "repeat": "false", "source": "omni_bar"]
  }

  /// The fields for an action picked from a right-click menu, naming what was right-clicked:
  /// `daemon` and `pane` for a pane or an agent's row, `tab` for a tab's caption. The subject is
  /// what separates this from a menu bar pick of the same action, which acts on the keyboard's
  /// pane.
  static func record(contextMenu item: NSMenuItem, subject: [String: String]) -> [String: String]? {
    guard let name = item.representedObject as? String else { return nil }
    return subject.merging(
      ["action": name, "key": "", "mods": "", "repeat": "false", "source": "context_menu"]
    ) { _, ours in ours }
  }

  /// The keystroke that chose this item, if a keystroke did.
  ///
  /// Matched against the item's own key equivalent rather than assumed from the event's type,
  /// because Return chooses a highlighted item too and its keyDown is not the item's chord. A
  /// person who rebound the shortcut in System Settings gets what they actually pressed here,
  /// which is the whole reason the chord is read off the event rather than off the binding.
  static func chord(matching event: NSEvent?, for item: NSMenuItem) -> NSEvent? {
    guard let event, event.type == .keyDown, !item.keyEquivalent.isEmpty,
      event.modifierFlags.intersection(chordModifiers)
        == item.keyEquivalentModifierMask.intersection(chordModifiers)
    else { return nil }
    let typed = [event, NumpadAlias.mainRow(of: event)].compactMap {
      $0?.charactersIgnoringModifiers?.lowercased()
    }
    return typed.contains(item.keyEquivalent.lowercased()) ? event : nil
  }

  /// The four a chord can carry. Caps lock and the side bits are reported in `mods` and never
  /// decide whether AppKit matched an item.
  private static let chordModifiers: NSEvent.ModifierFlags = [
    .command, .option, .control, .shift,
  ]
}

/// Move Tab to Window, which lists the other windows as they are when it opens.
///
/// Not one of the core's actions, because it has no chord to be bound to: a move needs a
/// destination, and a chord cannot name one. What it sends is the same `MoveTab` that `zeno tab
/// move` and a dropped row send, so the three doors do one thing.
@MainActor
public final class MoveTabMenu: NSObject, NSMenuDelegate, NSMenuItemValidation {
  public static let shared = MoveTabMenu()

  /// A tab's own copy of the submenu, so the menu on its row moves that tab and the menu bar's
  /// moves the one on screen.
  private final class Submenu: NSMenu {
    var tab = ""
    /// The window whose tab it moves, or empty for the menu bar's, which is the window in front.
    var window = ""
  }

  /// Which tab a pick moves, where to, and from which window. An empty tab is the one the window
  /// is showing.
  private struct Destination {
    let tab: String
    let window: String
    let from: String
  }

  func item(tab: String = "", window: String = "") -> NSMenuItem {
    let item = NSMenuItem(title: "Move Tab to Window", action: nil, keyEquivalent: "")
    let submenu = Submenu(title: "Move Tab to Window")
    submenu.tab = tab
    submenu.window = window
    submenu.delegate = self
    item.submenu = submenu
    return item
  }

  /// Asked of the core each time, because windows open and close between one look and the next.
  public func menuNeedsUpdate(_ menu: NSMenu) {
    let tab = (menu as? Submenu)?.tab ?? ""
    let from = (menu as? Submenu)?.window ?? ""
    menu.removeAllItems()
    let windows = Core.speaking(for: from) { Core.otherWindows() }
    if windows.isEmpty {
      let none = NSMenuItem(title: "No Other Windows", action: nil, keyEquivalent: "")
      none.isEnabled = false
      menu.addItem(none)
      return
    }
    for window in windows {
      let item = NSMenuItem(
        title: window.title, action: #selector(move(_:)), keyEquivalent: "")
      item.target = self
      item.representedObject = Destination(tab: tab, window: window.name, from: from)
      menu.addItem(item)
    }
  }

  public func validateMenuItem(_ item: NSMenuItem) -> Bool {
    let from = (item.representedObject as? Destination)?.from ?? ""
    let window = from.isEmpty ? KeyWindowActions.window : Windows.named(from) as? ZenoWindow
    return window?.isUnderSheet != true
  }

  @objc private func move(_ sender: NSMenuItem) {
    guard let destination = sender.representedObject as? Destination else { return }
    Core.info("tab.move.picked", ["window": destination.window, "tab": destination.tab])
    let picker = destination.from.isEmpty ? Windows.inFront : Windows.named(destination.from)
    Core.speaking(for: destination.from) {
      Core.moveTab(destination.tab, to: destination.window) { [weak picker] refused in
        guard let refused else { return }
        if let window = picker as? ZenoWindow {
          window.tell(TabRefusal.move, refused)
        } else {
          Beep.play()
        }
      }
    }
  }
}

/// Hidden Panes, which lists each pane hidden from every window, by its row's label and its
/// agent's state, as it is when the menu opens; picking one brings it into this window, as
/// `zeno pane show --focus` does.
@MainActor
public final class HiddenPanesMenu: NSObject, NSMenuDelegate, NSMenuItemValidation {
  public static let shared = HiddenPanesMenu()
  static let title = "Hidden Panes"

  /// One hidden pane as the menu lists it: what its row in the agent list says, and its state.
  public struct Entry: Equatable {
    public let pane: PaneKey
    public let title: String
  }

  /// The hidden panes of a roster, in the agent list's order, each named as its row is and with
  /// its agent's state when it has one.
  public static func entries(roster: Roster, states: [PaneKey: String]) -> [Entry] {
    roster.hiddenPanes.map { pane in
      let state = states[pane.key] ?? ""
      let said = !state.isEmpty && state != "unknown"
      return Entry(pane: pane.key, title: said ? "\(pane.label) · \(state)" : pane.label)
    }
  }

  func item() -> NSMenuItem {
    let item = NSMenuItem(title: Self.title, action: nil, keyEquivalent: "")
    let submenu = NSMenu(title: Self.title)
    submenu.delegate = self
    item.submenu = submenu
    return item
  }

  /// Built each time, because panes are hidden and shown between one look and the next. The
  /// sidebar's Hidden section lists the same panes, and this reaches them while it is closed.
  public func menuNeedsUpdate(_ menu: NSMenu) {
    menu.removeAllItems()
    let entries = (Windows.inFront as? ZenoWindow)?.hiddenPanes() ?? []
    if entries.isEmpty {
      let none = NSMenuItem(title: "No Hidden Panes", action: nil, keyEquivalent: "")
      none.isEnabled = false
      menu.addItem(none)
      return
    }
    for entry in entries {
      let item = NSMenuItem(title: entry.title, action: #selector(show(_:)), keyEquivalent: "")
      item.target = self
      item.representedObject = [entry.pane.daemon, entry.pane.pane]
      menu.addItem(item)
    }
  }

  public func validateMenuItem(_ item: NSMenuItem) -> Bool {
    KeyWindowActions.window?.isUnderSheet != true
  }

  @objc private func show(_ sender: NSMenuItem) {
    guard let key = sender.representedObject as? [String], key.count == 2 else { return }
    let asked = Windows.inFront as? ZenoWindow
    Core.showPane(daemonID: key[0], paneID: key[1]) { [weak asked] why in
      if let why { asked?.tell(PaneRefusal.show, why) }
    }
  }
}

/// Recently Closed, which lists each closed pane a machine this window shows can still bring back,
/// newest first, as it is when the menu opens.
///
/// Reopen Closed Pane brings back the one closed last; this reaches any of them, as `zeno pane
/// reopen --pane NAME` does.
@MainActor
public final class RecentlyClosedMenu: NSObject, NSMenuDelegate, NSMenuItemValidation {
  public static let shared = RecentlyClosedMenu()

  func item() -> NSMenuItem {
    let item = NSMenuItem(title: "Recently Closed", action: nil, keyEquivalent: "")
    let submenu = NSMenu(title: "Recently Closed")
    submenu.delegate = self
    item.submenu = submenu
    return item
  }

  /// Asked of the core each time, because panes close and their time to be reopened runs out
  /// between one look and the next.
  public func menuNeedsUpdate(_ menu: NSMenu) {
    menu.removeAllItems()
    let closed = Core.closedPanes()
    if closed.isEmpty {
      let none = NSMenuItem(title: "No Closed Panes", action: nil, keyEquivalent: "")
      none.isEnabled = false
      menu.addItem(none)
      return
    }
    for pane in closed {
      let item = NSMenuItem(title: pane.title, action: #selector(reopen(_:)), keyEquivalent: "")
      item.target = self
      item.representedObject = pane.id
      menu.addItem(item)
    }
  }

  public func validateMenuItem(_ item: NSMenuItem) -> Bool {
    KeyWindowActions.window?.isUnderSheet != true
  }

  @objc private func reopen(_ sender: NSMenuItem) {
    guard let pane = sender.representedObject as? String else { return }
    Core.info("pane.reopen.picked", ["pane": pane])
    if let window = Windows.inFront as? ZenoWindow {
      window.reopen(pane)
    } else {
      Beep.play()
    }
  }
}

/// Reopen, which lists each closed window by name as it is when the menu opens
/// (mip/0006-one-process.md, section 4; Fencil: quitting-is-not-closing).
///
/// Reopen Closed Window brings back the one closed last; this reaches any of them, as `zeno
/// window reopen NAME` does. A closed window keeps its tabs and its agents keep running, so each
/// is listed with how many tabs it holds.
@MainActor
public final class ReopenWindowMenu: NSObject, NSMenuDelegate {
  public static let shared = ReopenWindowMenu()

  func item() -> NSMenuItem {
    let item = NSMenuItem(title: "Reopen", action: nil, keyEquivalent: "")
    let submenu = NSMenu(title: "Reopen")
    submenu.delegate = self
    item.submenu = submenu
    return item
  }

  /// The windows the submenu lists: the closed ones, in the order the core names them.
  nonisolated static func listed(_ windows: [Core.OtherWindow]) -> [Core.OtherWindow] {
    windows.filter { $0.pid == 0 }
  }

  /// Asked of the core each time, because windows close and reopen between one look and the next.
  public func menuNeedsUpdate(_ menu: NSMenu) {
    menu.removeAllItems()
    let closed = Self.listed(Core.otherWindows())
    if closed.isEmpty {
      let none = NSMenuItem(title: "No Closed Windows", action: nil, keyEquivalent: "")
      none.isEnabled = false
      menu.addItem(none)
      return
    }
    for window in closed {
      let item = NSMenuItem(title: window.title, action: #selector(reopen(_:)), keyEquivalent: "")
      item.target = self
      item.representedObject = window.name
      menu.addItem(item)
    }
  }

  @objc private func reopen(_ sender: NSMenuItem) {
    guard let name = sender.representedObject as? String else { return }
    Core.info("window.reopen.picked", ["window": name])
    Core.openWindowAsked?(Core.WindowAsked(name: name, show: "", fresh: false))
  }
}
