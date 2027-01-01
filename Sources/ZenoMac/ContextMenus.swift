import AppKit

/// What one line of a right-click menu does, before it is an `NSMenuItem`.
public enum ContextChoice: Equatable, Sendable {
  /// One of the core's actions, by the name `Action::as_str` gives it, done to the menu's
  /// subject rather than to whatever has the keyboard.
  case action(String)
  case pluginAction(Core.ContextMenuAction)
  case copy
  case paste
  case copyPaneID
  case copyTabID
  /// Split the pane on `side` (`right`, `down`, `left` or `up`), starting the new pane on
  /// this machine.
  case splitOnto(machine: String, side: String)
  /// Make a tab on this machine.
  case newTabOn(machine: String)
  /// `zeno msg leave --group G`, as the human.
  case leaveGroup
  /// `zeno msg group delete G`, as the human.
  case deleteGroup
  /// `zeno pane show --focus`, for a hidden pane's row. Not one of the core's actions: it
  /// names a pane no keyboard can be on.
  case showPane
  /// `zeno pane show --helpers-of --focus` and `pane hide --helpers-of`, for a parent's row.
  case showHelpers
  case hideHelpers
  /// Take a pane whose machine is not answering out of its tab, without closing it.
  case removeFromTab
  case setColor(String)
  case pickCustomColor
}

/// One line of a right-click menu.
public enum ContextEntry: Equatable, Sendable {
  case item(ContextChoice, enabled: Bool)
  /// An item that is on or off, drawn with a checkmark when on.
  case toggle(ContextChoice, on: Bool, swatch: RGB? = nil)
  case submenu(title: String, [ContextEntry])
  /// Move Tab to Window, which asks the core for the other windows when it opens.
  case moveTabToWindow
  case separator

  static func item(_ choice: ContextChoice) -> ContextEntry { .item(choice, enabled: true) }
}

/// What each right-click menu offers.
///
/// The entries can be tested without opening a window.
public enum ContextMenuModel {
  static func pluginSection(_ actions: [Core.ContextMenuAction]) -> [ContextEntry] {
    guard !actions.isEmpty else { return [] }
    return [.separator] + actions.map { .item(.pluginAction($0)) }
  }

  /// What a parent's row can do with its helpers (MIP-7, section 5; Fencil:
  /// helpers-shared-hidden-tab): Show while any is hidden,
  /// Hide while a tab on screen holds nothing but them.
  public struct Helpers: Equatable, Sendable {
    public let canShow: Bool
    public let canHide: Bool

    public init(canShow: Bool, canHide: Bool) {
      self.canShow = canShow
      self.canHide = canHide
    }

    var entries: [ContextEntry] {
      [.item(.showHelpers, enabled: canShow), .item(.hideHelpers, enabled: canHide)]
    }
  }

  public struct Zoom: Equatable, Sendable {
    let canAdd: Bool
    let canRemove: Bool
    let canUnzoom: Bool

    var entries: [ContextEntry] {
      [
        .item(.action("add_pane_to_zoom"), enabled: canAdd),
        .item(.action("remove_pane_from_zoom"), enabled: canRemove),
        .item(.action("unzoom_tab"), enabled: canUnzoom),
      ]
    }
  }

  /// A pane's menu, modeled on the one Ghostty's own surface opens.
  ///
  /// One Split item, on `splitSide`: the side of the pane nearest where it was right-clicked
  /// (Fencil `split-onto-machine-menu`). While one machine is attached it splits there; with
  /// more, it is a submenu of the machines to start the new pane on. The menu bar, the chords and
  /// the CLI keep all four sides.
  public static func pane(
    machines: [String], splitSide: DropSide = .right, hasSelection: Bool, canPaste: Bool,
    canCompact: Bool = false, canClear: Bool = false, canRestart: Bool = false,
    canMarkUnread: Bool = false, typeRestarts: Bool = false,
    quiet: Bool = false, floatingMinimized: Bool? = nil, zoom: Zoom? = nil
  ) -> [ContextEntry] {
    let split = "split_\(splitSide.rawValue)"
    var entries: [ContextEntry] = [
      .item(.copy, enabled: hasSelection),
      .item(.paste, enabled: canPaste),
      .separator,
    ]
    if machines.count > 1 {
      // As the menu bar's Split items are titled, which the same-machine item takes from there.
      entries.append(
        .submenu(
          title: "Split \(splitSide.rawValue.capitalized)",
          machines.map { .item(.splitOnto(machine: $0, side: splitSide.rawValue)) }))
    } else {
      entries.append(.item(.action(split)))
    }
    entries +=
      [
        .separator,
        .item(.action("zoom")),
      ] + (zoom?.entries ?? []) + [
        .item(.action("move_pane_to_new_tab"))
      ] + floatingChoices(floatingMinimized) + [
        .item(.action("rename_pane")),
        .item(.action("compact_pane"), enabled: canCompact),
        .item(.action("clear_pane"), enabled: canClear),
        .item(.action("restart_agent"), enabled: canRestart),
      ]
    entries += typeChoices(typeRestarts)
    entries +=
      [
        .item(.action("mark_unread"), enabled: canMarkUnread),
        .item(.action("hide_pane")),
        .toggle(.action("quiet_pane"), on: quiet),
        .separator,
        .item(.copyPaneID),
        .separator,
        .item(.action("close_pane")),
      ]
    return entries
  }

  /// Only on a pane whose type runs code, which most panes' does not.
  private static func typeChoices(_ restarts: Bool) -> [ContextEntry] {
    restarts ? typeActions.map { .item(.action($0)) } : []
  }

  static let typeActions = ["restart_pane_type", "start_pane_type_over"]

  private static func floatingChoices(_ minimized: Bool?) -> [ContextEntry] {
    var entries: [ContextEntry] = [.item(.action("new_floating_pane"))]
    if let minimized {
      entries.append(.item(.action("tile_pane")))
      if minimized {
        entries.append(.item(.action("restore_floating_pane")))
      } else {
        entries += [
          .item(.action("minimize_floating_pane")),
          .item(.action("raise_floating_pane")),
          .item(.action("lower_floating_pane")),
        ]
      }
    } else {
      entries += [.item(.action("float_pane")), .item(.action("float_pane_in_window"))]
    }
    return entries
  }

  public static func tab(machines: [String], color: ContextEntry? = nil) -> [ContextEntry] {
    var entries: [ContextEntry] = [.item(.action("new_tab"))]
    if machines.count > 1 {
      entries.append(
        .submenu(title: "New Tab on Machine", machines.map { .item(.newTabOn(machine: $0)) }))
    }
    entries +=
      [
        .separator,
        .item(.action("rename_tab")),
      ] + [color].compactMap { $0 } + [
        .moveTabToWindow,
        .item(.action("hide_tab")),
        .separator,
        .item(.copyTabID),
        .separator,
        .item(.action("close_tab")),
      ]
    return entries
  }

  /// A placeholder's menu: the one thing a pane whose machine is not answering can have done to
  /// it, since closing it needs its machine.
  public static func placeholder() -> [ContextEntry] {
    [.item(.removeFromTab)]
  }

  /// Close is greyed out on a row for a pane nobody is looking at because the core refuses to
  /// close a pane no region shows - the one destructive verb it keeps to what is on screen.
  ///
  /// Compact Agent is greyed out on both menus where the pane's daemon says nothing would be
  /// typed: no agent, or one whose manifest gives no compact line. Restart Agent is greyed out
  /// where there is no session to resume.
  ///
  /// A pane with helpers gets Show Helpers and Hide Helpers beside Hide Pane; one with none gets
  /// neither, which is most panes.
  public static func agentRow(
    canCompact: Bool = false, canClear: Bool = false, canRestart: Bool = false,
    canMarkUnread: Bool = false, typeRestarts: Bool = false, quiet: Bool = false,
    helpers: Helpers? = nil, color: ContextEntry? = nil, floatingMinimized: Bool? = nil,
    zoom: Zoom? = nil
  ) -> [ContextEntry] {
    var entries: [ContextEntry] = [
      .item(.action("mark_unread"), enabled: canMarkUnread),
      .separator,
      .item(.action("rename_pane")),
    ]
    if let color { entries.append(color) }
    entries += [
      .item(.action("compact_pane"), enabled: canCompact),
      .item(.action("clear_pane"), enabled: canClear),
      .item(.action("restart_agent"), enabled: canRestart),
    ]
    entries += typeChoices(typeRestarts)
    entries += [
      .item(.action("move_pane_to_new_tab")),
      .item(.action("hide_pane")),
    ]
    entries += zoom?.entries ?? []
    entries += floatingChoices(floatingMinimized)
    entries += helpers?.entries ?? []
    entries += [
      .toggle(.action("quiet_pane"), on: quiet),
      .separator,
      .item(.copyPaneID),
      .separator,
      .item(.action("close_pane")),
    ]
    return entries
  }

  /// A hidden pane's row.
  public static func hiddenRow(
    quiet: Bool, helpers: Helpers? = nil, color: ContextEntry? = nil
  ) -> [ContextEntry] {
    [.item(.showPane)] + (helpers?.entries ?? []) + [
      .toggle(.action("quiet_pane"), on: quiet),
      .item(.action("rename_pane")),
    ] + [color].compactMap { $0 } + [
      .separator,
      .item(.copyPaneID),
      .separator,
      .item(.action("close_pane")),
    ]
  }

  static func color(_ current: String, palette: ChromePalette) -> ContextEntry {
    let hues = ChromePalette.personalHueNames.map { name in
      ContextEntry.toggle(.setColor(name), on: current == name, swatch: palette.personalHue(name))
    }
    let custom = current.hasPrefix("#") ? palette.personalHue(current) : nil
    return .submenu(
      title: "Color",
      [.toggle(.setColor(""), on: current.isEmpty), .separator] + hues + [
        .separator, .toggle(.pickCustomColor, on: custom != nil, swatch: custom),
      ])
  }

  /// A parent's helpers line: the two things to do with all of them at once.
  public static func helpersRow(_ helpers: Helpers) -> [ContextEntry] {
    helpers.entries
  }

  /// A message group's menu, from the envelope on its agent's row. Leaving is what closes a
  /// group for the human; deleting ends it for everyone.
  public static func groupRow() -> [ContextEntry] {
    [.item(.leaveGroup), .separator, .item(.deleteGroup)]
  }
}

/// A right-click menu, built from `ContextMenuModel`'s entries.
///
/// It holds the objects its items target, because an `NSMenuItem` holds its target weakly and
/// nothing else would keep them alive while the menu is open.
@MainActor
final class ContextMenu: NSMenu {
  private var targets: [ContextMenuTarget] = []
  /// What was right-clicked, as the run log names it.
  private var subject: [String: String] = [:]
  /// The window it was opened in, which is the one its items act for: a right-click does not
  /// bring a window to the front, so the window in front may be another.
  private var window = ""

  /// Titles come from `MenuActions`, so an item reads as its menu bar twin does. An action this
  /// shell has no title for is left out, as the menu bar leaves it out.
  ///
  /// No item shows a chord. Each one acts on what was right-clicked and its chord acts on the
  /// pane with the keyboard, which is often another pane, so ⌘W beside Close Pane on an agent's
  /// row would say it closes that agent when it closes the one you are typing in. Finder and
  /// Xcode leave chords off their context menus for the same reason.
  static func build(
    _ entries: [ContextEntry], subject: [String: String], tab: String = "", window: String = "",
    perform: @escaping @MainActor (ContextChoice) -> Void
  ) -> ContextMenu {
    let menu = ContextMenu()
    menu.subject = subject
    menu.window = window
    // The model says what is enabled. Left on, AppKit would enable every item whose target
    // answers its selector, which is all of them.
    menu.autoenablesItems = false
    menu.append(entries, tab: tab, perform: perform)
    return menu
  }

  func append(
    _ entries: [ContextEntry], tab: String = "",
    perform: @escaping @MainActor (ContextChoice) -> Void
  ) {
    for entry in entries {
      switch entry {
      case .item(let choice, let enabled):
        guard let item = item(for: choice, perform: perform) else { continue }
        item.isEnabled = enabled
        addItem(item)
      case .toggle(let choice, let on, let swatch):
        guard let item = item(for: choice, perform: perform) else { continue }
        item.state = on ? .on : .off
        item.image = swatch.map(Self.swatchImage)
        addItem(item)
      case .submenu(let title, let inner):
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.submenu = Self.build(inner, subject: subject, window: window, perform: perform)
        addItem(item)
      case .moveTabToWindow:
        addItem(MoveTabMenu.shared.item(tab: tab, window: window))
      case .separator:
        addItem(.separator())
      }
    }
  }

  private static func swatchImage(_ rgb: RGB) -> NSImage {
    NSImage(size: NSSize(width: 13, height: 13), flipped: false) { rect in
      let swatch = NSBezierPath(roundedRect: rect.insetBy(dx: 0.5, dy: 0.5), xRadius: 3, yRadius: 3)
      rgb.color.setFill()
      swatch.fill()
      NSColor.labelColor.withAlphaComponent(0.25).setStroke()
      swatch.stroke()
      return true
    }
  }

  /// Written before the dispatch, as `LoggedMenu` writes a menu bar pick, and told apart from
  /// one: the same action picked here was aimed at a pane or tab rather than at the keyboard's.
  override func performActionForItem(at index: Int) {
    if items.indices.contains(index),
      let fields = BoundAction.record(contextMenu: items[index], subject: subject)
    {
      BoundAction.report(fields)
    }
    Core.speaking(for: window) {
      Core.invoked(by: .menu) { super.performActionForItem(at: index) }
    }
  }

  private func item(
    for choice: ContextChoice, perform: @escaping @MainActor (ContextChoice) -> Void
  ) -> NSMenuItem? {
    guard let title = Self.title(for: choice) else { return nil }
    let target = ContextMenuTarget { perform(choice) }
    targets.append(target)
    let item = NSMenuItem(
      title: title, action: #selector(ContextMenuTarget.fire(_:)), keyEquivalent: "")
    item.target = target
    switch choice {
    case .action(let name): item.representedObject = name
    case .pluginAction(let action): item.representedObject = action.id
    case .splitOnto(_, let side): item.representedObject = "split_\(side)"
    case .newTabOn: item.representedObject = "new_tab"
    case .setColor:
      item.representedObject = subject["tab"] == nil ? "set_pane_color" : "set_tab_color"
    case .pickCustomColor: item.representedObject = "pick_custom_color"
    default: break
    }
    return item
  }

  static func title(for choice: ContextChoice) -> String? {
    switch choice {
    case .action(let name): MenuActions.byName[name]?.title
    case .pluginAction(let action): action.title
    case .copy: "Copy"
    case .paste: "Paste"
    case .copyPaneID: "Copy Pane ID"
    case .copyTabID: "Copy Tab ID"
    case .splitOnto(let machine, _), .newTabOn(let machine): machine
    case .leaveGroup: "Leave Group"
    case .deleteGroup: "Delete Group…"
    case .showPane: "Show Pane"
    case .showHelpers: "Show Helpers"
    case .hideHelpers: "Hide Helpers"
    case .removeFromTab: "Remove from Tab"
    case .setColor(let name): name.isEmpty ? "None" : name.capitalized
    case .pickCustomColor: "Custom Color…"
    }
  }
}

@MainActor
final class ContextMenuTarget: NSObject {
  private let run: @MainActor () -> Void

  init(_ run: @escaping @MainActor () -> Void) {
    self.run = run
  }

  @objc func fire(_ sender: Any?) { run() }
}

/// The three menus, and what each of their items sends.
///
/// Every item names its subject - the pane or tab that was right-clicked - rather than leaving
/// the core to read "the one with the keyboard", so nothing depends on where the keyboard is by
/// the time somebody picks.
/// What a refused pane request did not do, as the heading over the core's reason.
public enum PaneRefusal {
  public static let rename = "The pane was not renamed"
  public static let color = "Couldn’t change the pane color"
  public static let hide = "The pane was not hidden"
  public static let show = "The pane was not shown"
  public static let quiet = "The pane’s notifications did not change"
  public static let restart = "The agent was not restarted"
  public static let showHelpers = "The helpers were not shown"
  public static let hideHelpers = "The helpers were not hidden"
  public static let split = "The pane was not split"
  public static let close = "The pane was not closed"
  public static let reopen = "No pane was reopened"
  public static let move = "The pane was not moved"
  public static let moveToNewTab = "The pane was not moved to a new tab"
  public static let openInNewWindow = "The pane was not opened in a new window"
  public static let compact = "The agent was not compacted"
  public static let clear = "The agent's context was not cleared"
  public static let restartType = "The pane's type was not restarted"
  public static let markUnread = "The pane was not marked unread"
  public static let removeFromTab = "The pane was not removed from its tab"
}

/// What a refused tab request did not do, as the heading over the core's reason.
public enum TabRefusal {
  public static let rename = "The tab was not renamed"
  public static let color = "Couldn’t change the tab color"
  public static let create = "No tab was made"
  public static let close = "The tab was not closed"
  public static let move = "The tab was not moved"
  public static let hide = "The tab was not hidden"
}

@MainActor
public enum ContextMenus {
  /// Shows the person a request the core refused, with a heading saying what did not happen.
  /// A menu item that silently changed nothing would leave its reason only on stderr.
  public typealias Refused = @MainActor (_ heading: String, _ reason: String) -> Void

  public struct ColorMenu {
    let current: String
    let palette: ChromePalette
    let pickCustom: @MainActor (RGB, @escaping @MainActor (String) -> Void) -> Void

    var entry: ContextEntry { ContextMenuModel.color(current, palette: palette) }

    @MainActor
    func perform(_ choice: ContextChoice, set: @escaping @MainActor (String) -> Void) {
      switch choice {
      case .setColor(let color): set(color)
      case .pickCustomColor: pickCustom(palette.personalHue(current) ?? palette.list.accent, set)
      default: break
      }
    }
  }

  /// A pane's menu. Its terminal surface, when present, provides Copy and Paste.
  public static func pane(
    _ pane: PaneKey, surface: SurfaceView?, machines: [String], splitSide: DropSide = .right,
    canCompact: Bool = false,
    canClear: Bool = false, canRestart: Bool = false, canMarkUnread: Bool = false,
    typeRestarts: Bool = false, quiet: Bool = false, window: String = "",
    floatingMinimized: Bool? = nil, zoom: ContextMenuModel.Zoom? = nil,
    rename: @escaping @MainActor (PaneKey) -> Void,
    restart: @escaping @MainActor (PaneKey) -> Void = { _ in },
    close: (@MainActor (PaneKey) -> Void)? = nil,
    refused: @escaping Refused = { _, _ in }
  ) -> NSMenu {
    let pasteboard = surface?.pasteboard ?? .general
    let entries = ContextMenuModel.pane(
      machines: machines, splitSide: splitSide, hasSelection: surface?.hasSelection ?? false,
      canPaste: surface?.canPaste ?? false, canCompact: canCompact, canClear: canClear,
      canRestart: canRestart, canMarkUnread: canMarkUnread, typeRestarts: typeRestarts,
      quiet: quiet, floatingMinimized: floatingMinimized, zoom: zoom)
    return ContextMenu.build(entries, subject: subject(pane), window: window) { choice in
      switch choice {
      case .copy: surface?.copy(nil)
      case .paste: surface?.paste(nil)
      case .splitOnto(let machine, let side):
        Core.split(
          side: side, daemonID: pane.daemon, paneID: pane.pane, newPaneDaemonID: machine
        ) { why in
          if let why { refused(PaneRefusal.split, why) }
        }
      case .action("restart_agent"): restart(pane)
      default:
        perform(
          choice, on: pane, pasteboard: pasteboard, rename: rename, close: close,
          refused: refused)
      }
    }
  }

  /// A placeholder's menu, for a pane whose machine is not answering.
  public static func placeholder(
    _ placeholder: PaneTree.Placeholder, window: String = "",
    refused: @escaping Refused = { _, _ in }
  ) -> NSMenu {
    ContextMenu.build(
      ContextMenuModel.placeholder(), subject: subject(placeholder.key), window: window
    ) { choice in
      guard case .removeFromTab = choice else { return }
      Core.removeFromTab(daemonID: placeholder.daemon, paneID: placeholder.paneID) { why in
        if let why { refused(PaneRefusal.removeFromTab, why) }
      }
    }
  }

  /// `restart` is called rather than the agent restarted outright, because a restart ends it
  /// and the window asks first. So is `close`, because closing a pane that runs an agent ends it
  /// too; a menu with no `close` closes at once, which only a test wants.
  public static func agentRow(
    _ pane: PaneKey, canCompact: Bool = false, canClear: Bool = false,
    canRestart: Bool = false, canMarkUnread: Bool = false, typeRestarts: Bool = false,
    quiet: Bool = false,
    helpers: ContextMenuModel.Helpers? = nil, pasteboard: NSPasteboard = .general,
    window: String = "", color: ColorMenu? = nil, floatingMinimized: Bool? = nil,
    zoom: ContextMenuModel.Zoom? = nil,
    rename: @escaping @MainActor (PaneKey) -> Void,
    restart: @escaping @MainActor (PaneKey) -> Void = { _ in },
    close: (@MainActor (PaneKey) -> Void)? = nil,
    refused: @escaping Refused = { _, _ in }
  ) -> NSMenu {
    ContextMenu.build(
      ContextMenuModel.agentRow(
        canCompact: canCompact, canClear: canClear, canRestart: canRestart,
        canMarkUnread: canMarkUnread, typeRestarts: typeRestarts, quiet: quiet, helpers: helpers,
        color: color?.entry,
        floatingMinimized: floatingMinimized, zoom: zoom),
      subject: subject(pane), window: window
    ) { choice in
      if case .action("restart_agent") = choice {
        restart(pane)
      } else {
        perform(
          choice, on: pane, pasteboard: pasteboard, rename: rename, close: close,
          refused: refused, color: color, window: window)
      }
    }
  }

  /// A hidden pane's row.
  public static func hiddenRow(
    _ pane: PaneKey, quiet: Bool, helpers: ContextMenuModel.Helpers? = nil,
    pasteboard: NSPasteboard = .general, window: String = "", color: ColorMenu? = nil,
    rename: @escaping @MainActor (PaneKey) -> Void,
    close: (@MainActor (PaneKey) -> Void)? = nil, refused: @escaping Refused = { _, _ in }
  ) -> NSMenu {
    ContextMenu.build(
      ContextMenuModel.hiddenRow(quiet: quiet, helpers: helpers, color: color?.entry),
      subject: subject(pane),
      window: window
    ) {
      perform(
        $0, on: pane, pasteboard: pasteboard, rename: rename, close: close, refused: refused,
        color: color, window: window)
    }
  }

  /// A parent's helpers line, whose subject is the parent.
  public static func helpersRow(
    _ parent: PaneKey, helpers: ContextMenuModel.Helpers, window: String = "",
    close: (@MainActor (PaneKey) -> Void)? = nil, refused: @escaping Refused = { _, _ in }
  ) -> NSMenu {
    ContextMenu.build(
      ContextMenuModel.helpersRow(helpers), subject: subject(parent), window: window
    ) {
      perform(
        $0, on: parent, pasteboard: .general, rename: { _ in }, close: close, refused: refused)
    }
  }

  /// A tab caption's menu. `firstPane` is where New Tab grows from: that pane's machine and
  /// directory, as cmd+T from inside the tab would use.
  public static func tab(
    _ tab: String, firstPane: PaneKey?, machines: [String], pasteboard: NSPasteboard = .general,
    window: String = "", color: ColorMenu? = nil, rename: @escaping @MainActor (String) -> Void,
    close: (@MainActor (String) -> Void)? = nil, refused: @escaping Refused = { _, _ in }
  ) -> NSMenu {
    ContextMenu.build(
      ContextMenuModel.tab(machines: machines, color: color?.entry), subject: ["tab": tab],
      tab: tab,
      window: window
    ) {
      choice in
      switch choice {
      case .action("new_tab"):
        Core.createTab(
          daemonID: firstPane?.daemon ?? "", paneID: firstPane?.pane ?? ""
        ) { why in
          if let why { refused(TabRefusal.create, why) }
        }
      case .action("rename_tab"): rename(tab)
      case .setColor, .pickCustomColor:
        color?.perform(choice) { value in
          Core.setTabColor(value, tabID: tab, window: window) { why in
            if let why { refused(TabRefusal.color, why) }
          }
        }
      case .action("close_tab"):
        if let close {
          close(tab)
        } else {
          Core.closeTab(tabID: tab) { why in
            if let why { refused(TabRefusal.close, why) }
          }
        }
      case .action("hide_tab"):
        Core.hideTab(tabID: tab) { why in
          if let why { refused(TabRefusal.hide, why) }
        }
      case .newTabOn(let machine):
        Core.createTab(daemonID: machine) { why in
          if let why { refused(TabRefusal.create, why) }
        }
      case .copyTabID: copy(tab, "tab", to: pasteboard)
      default: unhandled(choice, menu: "tab")
      }
    }
  }

  /// A message group's menu. `delete` is called rather than the group deleted outright,
  /// because a delete takes every member's log with it and the window asks first.
  public static func groupRow(
    daemon: String, group: String, window: String = "",
    refused: @escaping @MainActor (String) -> Void,
    delete: @escaping @MainActor () -> Void
  ) -> NSMenu {
    ContextMenu.build(
      ContextMenuModel.groupRow(), subject: ["daemon": daemon, "group": group], window: window
    ) { choice in
      switch choice {
      case .leaveGroup:
        Core.leaveGroup(daemonID: daemon, group: group) { why in
          if let why { refused(why) }
        }
      case .deleteGroup: delete()
      default: unhandled(choice, menu: "group")
      }
    }
  }

  private static func subject(_ pane: PaneKey) -> [String: String] {
    ["daemon": pane.daemon, "pane": pane.pane]
  }

  static func addPluginActions(
    _ actions: [Core.ContextMenuAction], to menu: NSMenu,
    run: @escaping @MainActor (Core.ContextMenuAction) -> Void
  ) {
    (menu as? ContextMenu)?.append(ContextMenuModel.pluginSection(actions)) { choice in
      if case .pluginAction(let action) = choice { run(action) }
    }
  }

  private static func perform(
    _ choice: ContextChoice, on pane: PaneKey, pasteboard: NSPasteboard,
    rename: @MainActor (PaneKey) -> Void, close: (@MainActor (PaneKey) -> Void)?,
    refused: @escaping Refused, color: ColorMenu? = nil, window: String = ""
  ) {
    switch choice {
    case .action(let name) where name.hasPrefix("split_"):
      Core.split(
        side: String(name.dropFirst("split_".count)), daemonID: pane.daemon,
        paneID: pane.pane
      ) { why in
        if let why { refused(PaneRefusal.split, why) }
      }
    case .action("zoom"):
      Core.zoom(daemonID: pane.daemon, paneID: pane.pane) { taken in
        if !taken { Beep.play() }
      }
    case .action(let name) where MenuActions.zoomActions.contains(name):
      Core.runCoreAction(name, title: MenuActions.byName[name]?.title ?? name, pane: pane) { why in
        if why != nil { Beep.play() }
      }
    case .action("new_floating_pane"):
      Core.newFloating(pane: pane) { why in
        if let why { refused("Could not open floating pane", why) }
      }
    case .action("restore_floating_pane"):
      Core.focus(daemonID: pane.daemon, paneID: pane.pane)
    case .action("float_pane_in_window"):
      Core.floatInWindow(pane) { why in
        if let why { refused("Could not float pane in window", why) }
      }
    case .action(let name) where floatingAction(name) != nil:
      if let action = floatingAction(name) {
        Core.changeFloating(action, pane: pane) { why in
          if let why { refused("Could not change floating pane", why) }
        }
      }
    case .action("move_pane_to_new_tab"):
      Core.movePaneToNewTab(pane) { why in
        if let why { refused(PaneRefusal.moveToNewTab, why) }
      }
    case .action("rename_pane"): rename(pane)
    case .setColor, .pickCustomColor:
      color?.perform(choice) { value in
        Core.setPaneColor(value, pane: pane, window: window) { why in
          if let why { refused(PaneRefusal.color, why) }
        }
      }
    case .action("compact_pane"):
      Core.compactPane(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.compact, why) }
        })
    case .action("clear_pane"):
      Core.clearAgent(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.clear, why) }
        })
    case .action("hide_pane"):
      Core.hidePane(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.hide, why) }
        })
    case .action("quiet_pane"):
      Core.quietPane(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.quiet, why) }
        })
    case .action("mark_unread"):
      Core.markUnread(pane: pane) { why in
        if let why { refused(PaneRefusal.markUnread, why) }
      }
    case .action(let name) where ContextMenuModel.typeActions.contains(name):
      Core.runTypeAction(name, pane: pane) { why in
        if let why { refused(PaneRefusal.restartType, why) }
      }
    case .showPane:
      Core.showPane(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.show, why) }
        })
    case .showHelpers:
      Core.showHelpers(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.showHelpers, why) }
        })
    case .hideHelpers:
      Core.hideHelpers(
        daemonID: pane.daemon, paneID: pane.pane,
        then: { why in
          if let why { refused(PaneRefusal.hideHelpers, why) }
        })
    case .action("close_pane"):
      if let close {
        close(pane)
      } else {
        Core.closePane(daemonID: pane.daemon, paneID: pane.pane) { why in
          if let why { refused(PaneRefusal.close, why) }
        }
      }
    case .copyPaneID: copy(pane.pane, "pane", to: pasteboard)
    default: unhandled(choice, menu: "pane")
    }
  }

  private static func floatingAction(_ name: String) -> Core.FloatingAction? {
    switch name {
    case "float_pane": .float
    case "tile_pane": .tile
    case "minimize_floating_pane": .minimize
    case "raise_floating_pane": .front
    case "lower_floating_pane": .back
    default: nil
    }
  }

  /// Puts an id on the clipboard, which is the id `zeno` takes for it - `--pane`, `--to`,
  /// `--tab` - so a menu pick and `zeno window` hand over the same thing.
  private static func copy(_ id: String, _ kind: String, to pasteboard: NSPasteboard) {
    pasteboard.clearContents()
    pasteboard.setString(id, forType: .string)
    Core.debug("menu.id.copied", ["kind": kind, "id": id])
  }

  private static func unhandled(_ choice: ContextChoice, menu: String) {
    Core.warn(
      "menu.context.unhandled",
      [
        "choice": String(describing: choice),
        "menu": menu,
        "impact": "the item did nothing",
        "check": "this is a bug: ContextMenuModel offered an item ContextMenus has no request "
          + "for",
      ])
  }
}
