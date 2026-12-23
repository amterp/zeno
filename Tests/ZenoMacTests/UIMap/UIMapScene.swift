import AppKit
import ZenoRenderer

@testable import ZenoMac

/// What one Zeno window holds: its tabs, panes, machines and agents, as the core would say them.
///
/// `MapScene.busy` is an ordinary working window. Start from it, or from an empty scene, and add
/// what the screen is about.
@MainActor
struct MapScene {
  static let laptop = "laptop"
  static let devenv = "devenv"

  var sizePt = CGSize(width: 1280, height: 800)
  var sidebar = true
  var roster = Roster(tabs: [])
  var agents: [PaneKey: PaneAgent] = [:]
  var contents: WindowContents?

  static func key(_ pane: String, on daemon: String = laptop) -> PaneKey {
    PaneKey(daemon: daemon, pane: pane)
  }

  static func leaf(_ key: PaneKey) -> PaneTree {
    .pane(PaneTree.Leaf(daemon: key.daemon, paneID: key.pane, linkSocketPath: nil))
  }

  /// An agent in a state it entered some minutes ago.
  static func agent(
    _ state: String, minutesAgo: Double = 4, context: Float? = nil, model: String = "",
    _ change: (inout PaneAgent) -> Void = { _ in }
  ) -> PaneAgent {
    var agent = PaneAgent(state: state)
    agent.sinceMS = msAgo(minutes: minutesAgo)
    agent.contextUsed = context
    agent.model = model
    change(&agent)
    return agent
  }

  static func msAgo(minutes: Double) -> Int64 {
    Int64((Date().timeIntervalSince1970 - minutes * 60) * 1000)
  }

  /// A pane in the `tab`th tab, reached there by pressing `press`.
  static func pane(
    _ key: PaneKey, _ press: Int, _ callsign: String, tab: Int = 1, name: String = "",
    harness: String = "", beside: String, directory: String = "/Users/me/src/atlas",
    color: String = "", onScreen: Bool = true
  ) -> Roster.Pane {
    Roster.Pane(
      key: key, place: (tab - 1) * 9 + press, tabPress: tab, press: press,
      label: name.isEmpty ? callsign : name,
      givenName: name, onScreen: onScreen, compactable: !harness.isEmpty,
      clearable: !harness.isEmpty, agent: harness,
      resumesAs: harness.isEmpty ? "" : "\(harness) --resume 4f1c", callsign: callsign,
      besideCallsign: beside, directory: directory,
      home: directory.hasPrefix("/home/me") ? "/home/me" : "/Users/me", color: color)
  }

  /// Four panes in the shown tab, a second tab, and a tab on another machine.
  static var busy: MapScene {
    let lead = key("p1")
    let builder = key("p2")
    let reviewer = key("p3")
    let shell = key("p4")
    let dotfiles = key("p6")
    let notes = key("p7")
    let api = key("p1", on: devenv)
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.5, first: leaf(lead),
      second: .split(
        axis: .rows, ratio: 0.5, first: leaf(builder),
        second: .split(axis: .columns, ratio: 0.5, first: leaf(reviewer), second: leaf(shell))))

    var scene = MapScene()
    scene.roster = Roster(
      tabs: [
        Roster.Tab(
          id: "t1", daemons: [laptop], place: 1, press: 1, label: "atlas", onScreen: true,
          panes: [
            pane(lead, 1, "otter", harness: "claude", beside: "atlas · fix checkout totals"),
            pane(
              builder, 2, "heron", name: "Release build", harness: "codex",
              beside: "Release build"),
            pane(reviewer, 3, "lynx", harness: "claude", beside: "atlas · review the cart API"),
            pane(shell, 4, "moth", beside: "zsh"),
          ]),
        Roster.Tab(
          id: "t2", daemons: [laptop], place: 2, press: 2, label: "side projects",
          onScreen: false,
          panes: [
            pane(
              dotfiles, 1, "badger", tab: 2, harness: "claude", beside: "dotfiles · claude",
              directory: "/Users/me/dotfiles", onScreen: false),
            pane(
              notes, 2, "finch", tab: 2, harness: "gemini", beside: "notes · gemini",
              directory: "/Users/me/notes", onScreen: false),
          ]),
        Roster.Tab(
          id: "t3", daemons: [devenv], place: 3, press: 3, label: "devenv", onScreen: false,
          panes: [
            pane(
              api, 1, "kestrel", tab: 3, harness: "claude", beside: "api · claude",
              directory: "/home/me/api", onScreen: false)
          ]),
      ],
      machines: [
        Roster.Machine(id: laptop, state: "connected", panes: 6),
        Roster.Machine(id: devenv, state: "connected", panes: 1, color: "green"),
      ],
      numbering: .tabs)
    scene.agents = [
      lead: agent("working", minutesAgo: 4, context: 42, model: "opus"),
      builder: agent("working", minutesAgo: 2, context: 18),
      reviewer: agent("blocked", minutesAgo: 7, context: 81),
      shell: agent("idle", minutesAgo: 30),
      dotfiles: agent("done", minutesAgo: 12),
      notes: agent("idle", minutesAgo: 95),
      api: agent("waiting", minutesAgo: 1) { $0.waiting = "the deploy" },
    ]
    scene.contents = contents(tree, keyboard: lead)
    return scene
  }

  static func contents(_ tree: PaneTree, keyboard: PaneKey) -> WindowContents {
    WindowContents(
      tab: "t1", tree: tree, keyboard: keyboard,
      machines: [laptop: .init(socket: nil), devenv: .init(socket: nil, remote: true)],
      tabTileCount: tree.leaves.count)
  }

  /// One shell pane in one tab, for a screen about something else.
  static var quiet: MapScene {
    let shell = key("p1")
    var scene = MapScene()
    scene.roster = Roster(
      tabs: [
        Roster.Tab(
          id: "t1", daemons: [laptop], place: 1, press: 1, label: "atlas", onScreen: true,
          panes: [pane(shell, 1, "otter", harness: "claude", beside: "atlas · claude")])
      ],
      machines: [Roster.Machine(id: laptop, state: "connected", panes: 1)], numbering: .panes)
    scene.agents = [shell: agent("idle", minutesAgo: 3, context: 31, model: "opus")]
    scene.contents = contents(leaf(shell), keyboard: shell)
    return scene
  }

  func sized(_ width: CGFloat, _ height: CGFloat) -> MapScene {
    var scene = self
    scene.sizePt = CGSize(width: width, height: height)
    return scene
  }

  func with(_ change: (inout MapScene) -> Void) -> MapScene {
    var scene = self
    change(&scene)
    return scene
  }
}
