import AppKit

@testable import ZenoMac

extension MapScene {
  /// The scene with one pane's entry in the roster replaced.
  func changing(_ key: PaneKey, _ change: (Roster.Pane) -> Roster.Pane) -> MapScene {
    with { scene in
      let old = scene.roster
      scene.roster = Roster(
        tabs: old.tabs.map { tab in
          Roster.Tab(
            id: tab.id, daemons: tab.daemons, place: tab.place, press: tab.press,
            label: tab.label, onScreen: tab.onScreen, givenName: tab.givenName, color: tab.color,
            panes: tab.panes.map { $0.key == key ? change($0) : $0 })
        }, machines: old.machines, numbering: old.numbering, hidden: old.hidden)
    }
  }

  /// The scene with panes put in the hidden list.
  func hiding(_ panes: [(Roster.Pane, PaneAgent)]) -> MapScene {
    with { scene in
      let old = scene.roster
      let tab = Roster.Tab(
        id: "hidden", daemons: [Self.laptop], place: 0, label: "", onScreen: false,
        panes: panes.map(\.0))
      scene.roster = Roster(
        tabs: old.tabs, machines: old.machines, numbering: old.numbering, hidden: [tab])
      for (pane, agent) in panes { scene.agents[pane.key] = agent }
    }
  }

  /// The scene with two helpers hidden under the first agent.
  var withHelpers: MapScene {
    let helper = { (id: String, callsign: String) in
      Self.pane(
        Self.key(id), 0, callsign, tab: 1, harness: "claude", beside: "atlas · claude",
        onScreen: false
      ).copy(parent: "p1", under: "p1")
    }
    return hiding([
      (helper("h1", "plover"), Self.agent("working", minutesAgo: 3)),
      (helper("h2", "tern"), Self.agent("idle", minutesAgo: 6)),
    ])
  }
}

extension Roster.Pane {
  func copy(
    label: String? = nil, givenName: String? = nil, resumesAs: String? = nil, quiet: Bool? = nil,
    parent: String? = nil, under: String? = nil, helpersOpen: Bool? = nil,
    canvas: CanvasInfo? = nil, color: String? = nil, floatingMinimized: Bool? = nil
  ) -> Roster.Pane {
    Roster.Pane(
      key: key, place: place, tabPress: tabPress, press: press, label: label ?? self.label,
      subtitle: subtitle, givenName: givenName ?? self.givenName, onScreen: onScreen,
      compactable: compactable && canvas == nil, clearable: clearable && canvas == nil,
      agent: canvas == nil ? agent : "",
      resumesAs: canvas == nil ? resumesAs ?? self.resumesAs : "", quiet: quiet ?? self.quiet,
      callsign: callsign, besideCallsign: besideCallsign, directory: directory, home: home,
      parent: parent ?? self.parent, under: under ?? self.under, helperOrder: helperOrder,
      helpersOpen: helpersOpen ?? self.helpersOpen, canvas: canvas ?? self.canvas,
      conversationBody: conversationBody, color: color ?? self.color,
      floatingMinimized: floatingMinimized ?? self.floatingMinimized)
  }
}
