import AppKit

/// The omni bar: ⌘P over a window, to go to any pane in any window or do anything in the menu
/// (Fencil `omni-bar-actions`).
///
/// The ranking is the core's (`muster_core::omni_bar`). What is here is what only the shell has:
/// what each action is called on screen and whether the menu would enable it now, and carrying
/// out a pick - a pane through the same request a click on its row sends, an action through the
/// same selector its menu item sends, so the bar cannot come to mean something the menu does not.
@MainActor
final class OmniBar {
  private let picker = PickerPanel()
  private weak var owner: MusterWindow?
  private var items: [Core.OmniBarItem] = []
  /// The actions offered while the bar is open, by name, read once as it opens.
  private var offered: [String: Offered] = [:]
  private var offeredInOrder: [(name: String, title: String)] = []

  struct Offered: Equatable {
    let title: String
    let selector: Selector
    let tag: Int
    /// As the menu spells its shortcut, empty for an action with none.
    let chord: String
  }

  init(owner: MusterWindow) {
    self.owner = owner
    picker.onQuery = { [weak self] query in self?.search(query) ?? [] }
    picker.onPick = { [weak self] index in self?.pick(index) }
  }

  var isShown: Bool { picker.isShown }

  func refresh() {
    let selected = picker.selection.index.flatMap { items.indices.contains($0) ? items[$0] : nil }
    picker.refresh {
      selected.flatMap { item in items.firstIndex { item.identifies($0) } }
    }
  }

  /// Opens it over the window, or closes it if it is open: its chord again is a way out, as ⌘F is
  /// for the find bar. `query` is what the field starts with, `>` to list actions alone.
  func toggle(query: String = "") {
    if picker.isShown {
      picker.dismiss()
      return
    }
    guard let owner else { return }
    let offer = Self.offered(bindings: Core.bindings()) { selector, tag in
      let item = NSMenuItem(title: "", action: selector, keyEquivalent: "")
      item.tag = tag
      return owner.validateMenuItem(item)
    }
    offeredInOrder = offer.map { (name: $0.name, title: $0.offered.title) }
    offered = Dictionary(uniqueKeysWithValues: offer.map { ($0.name, $0.offered) })
    picker.show(over: owner.window, placeholder: "Go to a pane, or > for an action", text: query)
  }

  func close() {
    picker.dismiss()
  }

  /// Every action the menu would enable now, in the core's order, with what this shell calls it.
  /// An action this shell has no title for is left out, as the menu leaves it out.
  static func offered(
    bindings: [Core.Binding], isAvailable: (Selector, Int) -> Bool
  ) -> [(name: String, offered: Offered)] {
    bindings.compactMap { binding in
      guard let described = MenuActions.byName[binding.action],
        isAvailable(described.selector, described.tag)
      else { return nil }
      return (
        "core.\(binding.action)",
        Offered(
          title: described.title.replacingOccurrences(of: "…", with: ""),
          selector: described.selector, tag: described.tag,
          chord: Shortcuts.spell(binding))
      )
    }
  }

  private func search(_ query: String) -> [PickerRow] {
    guard let owner else { return [] }
    items = owner.speaking { Core.searchOmniBar(query: query, actions: offeredInOrder) }
    return items.map { Self.row(for: $0, offered: offered) }
  }

  /// How a hit reads: a pane by its callsign and what it is called, with where it runs and what
  /// it is doing under that; an action by its menu title, with its chord.
  static func row(for item: Core.OmniBarItem, offered: [String: Offered]) -> PickerRow {
    switch item {
    case .pane(let pane):
      let doing =
        pane.subtitle.isEmpty
        ? (pane.directory as NSString).abbreviatingWithTildeInPath : pane.subtitle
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
    guard let owner, items.indices.contains(index) else { return }
    switch items[index] {
    case .pane(let pane):
      owner.speaking { Core.focus(daemonID: pane.daemonID, paneID: pane.paneID) }
    case .pluginAction(let action):
      Core.debug(BoundAction.event, BoundAction.record(omniBar: action.id))
      owner.runPluginAction(action.id, daemonID: action.daemonID)
    case .action(let name):
      guard let action = offered[name] else { return }
      let item = NSMenuItem(title: action.title, action: action.selector, keyEquivalent: "")
      item.tag = action.tag
      // Written before the dispatch, as every other way of picking an action writes one, so the
      // run log says what asked for whatever happens next.
      Core.debug(BoundAction.event, BoundAction.record(omniBar: name))
      NSApp.sendAction(action.selector, to: owner, from: item)
    }
  }
}
