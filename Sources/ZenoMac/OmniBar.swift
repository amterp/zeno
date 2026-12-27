import AppKit

/// The omni bar: ⌘P over a window, to go to any pane in any window or do anything in the menu
/// (Fencil `omni-bar-actions`).
///
/// The ranking is the core's (`zeno_core::omni_bar`). What is here is what only the shell has:
/// what each action is called on screen and whether the menu would enable it now, and carrying
/// out a pick - a pane through the same request a click on its row sends, an action through the
/// same selector its menu item sends, so the bar cannot come to mean something the menu does not.
@MainActor
final class OmniBar {
  private let picker: PickerPanel
  private weak var owner: ZenoWindow?
  private var items: [Core.OmniBarItem] = []
  /// The item last highlighted and what was typed then, kept while the item is not listed.
  private var highlighted: (item: Core.OmniBarItem, query: String?)?
  /// The actions and chords offered to the open bar.
  private var offered: [String: Offered] = [:]
  private var offeredInOrder: [(name: String, title: String)] = []

  struct Offered: Equatable {
    let title: String
    let actionID: String
    let selector: Selector
    let tag: Int
    /// As the menu spells its shortcut, empty for an action with none.
    let chord: String
    var split: SplitDestination? = nil
  }

  struct SplitDestination: Equatable {
    let side: DropSide
    let daemon: String
  }

  init(owner: ZenoWindow, picker: PickerPanel = PickerPanel()) {
    self.owner = owner
    self.picker = picker
    picker.onQuery = { [weak self] query in self?.search(query) ?? [] }
    picker.onPick = { [weak self] index in self?.pick(index) }
    picker.onGeometryChanged = { [weak owner] in owner?.overlays.setNeedsLayout() }
  }

  var isShown: Bool { picker.isShown }

  /// Where the open bar is on screen, or nil while it is closed.
  var frameOnScreen: CGRect? { picker.frameOnScreen }

  func limitHeight(to points: CGFloat?) {
    picker.maximumHeightPoints = points
  }

  static func heightLimitPoints(
    leavingRoomFor card: CGSize, beside picker: CGRect, within safe: CGRect
  ) -> CGFloat? {
    let sideRoomPoints = max(picker.minX - safe.minX, safe.maxX - picker.maxX)
    let heightPoints = safe.maxY - picker.minY - card.height
    // Keep at least one result visible if the card needs the space below the picker.
    guard card.height > 0, sideRoomPoints < card.width,
      heightPoints >= PickerPanel.minimumResultsHeightPoints
    else { return nil }
    return heightPoints
  }

  /// Lists again what is typed, with the highlight on the item it was on. While that item is gone
  /// nothing is highlighted, so that a Return meant for it runs nothing else.
  func refresh() {
    if let index = picker.selection.index, items.indices.contains(index) {
      highlighted = (items[index], picker.listedQuery)
    } else if highlighted?.query != picker.listedQuery {
      highlighted = nil
    }
    picker.refresh {
      guard let highlighted else { return picker.startsOn() }
      return items.firstIndex { highlighted.item.identifies($0) }
    }
  }

  /// Opens it over the window, or closes it if it is open: its chord again is a way out, as ⌘F is
  /// for the find bar. `query` is what the field starts with, `>` to list actions alone.
  func toggle(query: String = "", hasPane: Bool) {
    if picker.isShown {
      picker.dismiss()
      return
    }
    guard let owner else { return }
    limitHeight(to: nil)
    highlighted = nil
    loadOffers(bindings: Core.bindings(), hasPane: hasPane, owner: owner)
    picker.show(over: owner.window, placeholder: "Go to a pane, or > for an action", text: query)
  }

  func apply(bindings: [Core.Binding], hasPane: Bool) {
    guard picker.isShown, let owner else { return }
    loadOffers(bindings: bindings, hasPane: hasPane, owner: owner)
    refresh()
  }

  private func loadOffers(bindings: [Core.Binding], hasPane: Bool, owner: ZenoWindow) {
    let machines = hasPane ? owner.speaking { Core.machines() }.map(\.daemon) : []
    let offer = Self.offered(bindings: bindings, machines: machines) { selector, tag in
      let item = NSMenuItem(title: "", action: selector, keyEquivalent: "")
      item.tag = tag
      return owner.validateMenuItem(item)
    }
    offeredInOrder = offer.map { (name: $0.name, title: $0.offered.title) }
    offered = Dictionary(uniqueKeysWithValues: offer.map { ($0.name, $0.offered) })
  }

  func recolor() {
    picker.recolor()
  }

  func close() {
    picker.dismiss()
  }

  /// Every action the menu would enable now, in the core's order, with what this shell calls it.
  /// An action this shell has no title for is left out, as the menu leaves it out.
  static func offered(
    bindings: [Core.Binding], machines: [String] = [], isAvailable: (Selector, Int) -> Bool
  ) -> [(name: String, offered: Offered)] {
    var actions: [(name: String, offered: Offered)] = bindings.compactMap { binding in
      guard binding.argsJSON == nil,
        let described = MenuActions.byName[binding.action],
        isAvailable(described.selector, described.tag)
      else { return nil }
      return (
        "core.\(binding.action)",
        Offered(
          title: described.title.replacingOccurrences(of: "…", with: ""),
          actionID: "core.\(binding.action)",
          selector: described.selector, tag: described.tag,
          chord: Shortcuts.spell(binding))
      )
    }
    if machines.count > 1 {
      let splits = actions.compactMap { action -> (String, Offered, DropSide)? in
        switch action.name {
        case "core.split_right": (action.name, action.offered, .right)
        case "core.split_down": (action.name, action.offered, .down)
        default: nil
        }
      }
      for machine in machines {
        for (name, action, side) in splits {
          actions.append(
            (
              "\(name)@\(machine)",
              Offered(
                title: "\(action.title) on \(machine)", actionID: action.actionID,
                selector: action.selector, tag: action.tag,
                chord: bindings.first { $0.action == action.actionID && $0.splitMachine == machine }
                  .map(Shortcuts.spell) ?? "",
                split: SplitDestination(side: side, daemon: machine))
            ))
        }
      }
    }
    return actions
  }

  private func search(_ query: String) -> [PickerRow] {
    guard let owner else { return [] }
    items = owner.speaking {
      Core.searchOmniBar(
        query: query, actions: offeredInOrder, hasSelection: !owner.keyboardSelection.isEmpty)
    }
    return items.map { Self.row(for: $0, offered: offered) }
  }

  /// How a hit reads: a pane by its callsign and what it is called, with where it runs and what
  /// it is doing under that; an action by its menu title, with its chord.
  static func row(for item: Core.OmniBarItem, offered: [String: Offered]) -> PickerRow {
    switch item {
    case .pane(let pane):
      let doing =
        pane.subtitle.isEmpty
        ? SidebarModel.abbreviated(pane.directory, home: pane.home) : pane.subtitle
      let detail = [doing, pane.place].filter { !$0.isEmpty }.joined(separator: " · ")
      return PickerRow(
        lead: pane.callsign, title: pane.title, detail: detail,
        accessory: pane.state.isEmpty ? .none : .state(pane.state))
    case .pluginAction(let action):
      return PickerRow(title: action.title, detail: action.sourceTitle)
    case .action(let name):
      let action = offered[name]
      let chord = action?.chord ?? ""
      return PickerRow(
        title: action?.title ?? name, accessory: chord.isEmpty ? .none : .chord(chord))
    }
  }

  private func pick(_ index: Int) {
    Core.invoked(by: OverlayHost.input(of: NSApp.currentEvent)) { carryOut(index) }
  }

  private func carryOut(_ index: Int) {
    guard let owner, items.indices.contains(index) else { return }
    switch items[index] {
    case .pane(let pane):
      owner.speaking { Core.focus(daemonID: pane.daemonID, paneID: pane.paneID) }
    case .pluginAction(let action):
      BoundAction.report(BoundAction.record(omniBar: action.id))
      owner.runPluginAction(action.id, daemonID: action.daemonID)
    case .action(let name):
      guard let action = offered[name] else { return }
      BoundAction.report(BoundAction.record(omniBar: action.actionID))
      if let split = action.split {
        owner.split(side: split.side.rawValue, onto: split.daemon)
        return
      }
      if action.selector == #selector(ZenoWindow.find(_:)) {
        owner.find(toggling: false)
        return
      }
      let item = NSMenuItem(title: action.title, action: action.selector, keyEquivalent: "")
      item.tag = action.tag
      NSApp.sendAction(action.selector, to: owner, from: item)
    }
  }
}
