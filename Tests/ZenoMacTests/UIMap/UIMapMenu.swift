import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let menuScreens: [MapScreen] = barScreens + paneMenuScreens + rowMenuScreens

  @Sendable nonisolated private static func core(_ request: Zeno_Request) -> Zeno_Response
    .OneOf_Payload?
  {
    switch request.payload {
    case .readWindow:
      guard
        case .window(var window) = MapCore.machines([
          ("laptop", "", 6, [], true), ("devenv", "devenv", 1, [], true),
        ])
      else { return nil }
      let tabs = [Zeno_RosterTab(), Zeno_RosterTab(), Zeno_RosterTab()]
      window.windows = [
        .with { ($0.name, $0.pid, $0.tabs) = ("window-2", 4101, Array(tabs.prefix(1))) },
        .with { ($0.name, $0.pid, $0.tabs) = ("window-3", 0, tabs) },
      ]
      return .window(window)
    case .readClosedPanes:
      return .closedPanes(
        .with {
          $0.panes = [
            closed("stoat", agent: "claude", in: "/Users/me/src/atlas"),
            closed("wren", label: "Error log", in: "/Users/me/src/atlas"),
            closed("plover", agent: "codex", in: "/Users/me/src/atlas", withParent: "stoat"),
          ]
        })
    case .readContextMenuActions(let asked):
      guard asked.menu != .tab else { return nil }
      return .contextMenuActions(
        .with {
          $0.items = [
            .with {
              $0.title = "Open a Worktree Here"
              $0.run = .with { $0.action = "worktrees.open" }
            }
          ]
        })
    default: return nil
    }
  }

  nonisolated private static func closed(
    _ callsign: String, label: String = "", agent: String = "", in directory: String,
    withParent parent: String = ""
  ) -> Zeno_ClosedPane {
    .with {
      $0.paneID = callsign
      $0.callsign = callsign
      $0.label = label
      $0.agent = agent
      $0.cwd = directory
      $0.home = "/Users/me"
      $0.closedWithParent = !parent.isEmpty
      $0.parentCallsign = parent
    }
  }

  private static func group(_ name: String, _ partner: String?, unread: Int = 0)
    -> SidebarModel.MessageGroup
  {
    SidebarModel.MessageGroup(
      daemon: MapScene.laptop, group: name, unread: unread, toYou: unread,
      partnerPane: partner.map { MapScene.key($0) },
      memberPanes: ["p1", "p2"].map { MapScene.key($0) })
  }

  /// A menu of a window with the keyboard, two machines and a few conversations.
  private static func menu(
    _ name: String, _ group: String, _ title: String, when: String, from sources: [String],
    leadsTo: [String] = [], opening submenus: [String] = [],
    in scene: @escaping @MainActor () -> MapScene = { .busy.withHelpers },
    answering answer: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = core,
    conversations: Bool = true, _ find: @escaping @MainActor (ZenoWindow) throws -> NSMenu
  ) -> MapScreen {
    MapScreen(
      id: "menus.\(name)", group: group, title: title, when: when,
      sources: sources.map { "Sources/ZenoMac/\($0).swift" }, leadsTo: leadsTo
    ) { stage in
      stage.answerFromCore(answer)
      let shell = stage.window(scene())
      Windows.forgetAll()
      Windows.register(shell)
      defer { Windows.forgetAll() }
      if conversations {
        shell.apply(groups: [
          Self.group("checkout-review", nil, unread: 2), Self.group("otter", "p1"),
        ])
      }
      stage.front(shell.window)
      NSPasteboard.general.clearContents()
      NSPasteboard.general.setString("make release", forType: .string)
      let menu = try find(shell)
      menu.delegate?.menuNeedsUpdate?(menu)
      return try stage.picture(of: menu, opening: submenus)
    }
  }

  // MARK: The menu bar

  private static func bar(
    _ name: String, _ title: String, when: String, menu wanted: String, leadsTo: [String] = [],
    opening submenus: [String] = [],
    in scene: @escaping @MainActor () -> MapScene = {
      .busy.withHelpers
    },
    answering answer: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = core,
    conversations: Bool = true
  ) -> MapScreen {
    menu(
      name, "Menu bar", title, when: when, from: ["AppMenu", "MenuActions"], leadsTo: leadsTo,
      opening: submenus, in: scene, answering: answer, conversations: conversations
    ) { shell in
      let bar = AppMenu.build(target: shell, bindings: MapCore.defaultBindings)
      let found = try #require(
        bar.items.compactMap(\.submenu).first { $0.title == wanted }, "no menu \(wanted)")
      // AppKit finds these through the pane holding the keyboard, which a drawing gives to nobody.
      let surface = shell.window.contentView?.descendants(SurfaceView.self).first
      for item in found.items where item.target == nil && surface?.responds(to: item.action) == true
      { item.target = surface }
      return found
    }
  }

  private static var barScreens: [MapScreen] {
    let empty: @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = { _ in nil }
    return [
      bar(
        "app", "zeno", when: "You open the menu named after the app.", menu: "",
        leadsTo: ["dialogs.upgrade-elsewhere", "dialogs.quit"]),
      bar(
        "edit", "Edit",
        when: "You open Edit with a pane in front and text on the clipboard. Undo works in a "
          + "text field only.", menu: "Edit"),
      bar("window", "Window", when: "You open Window.", menu: "Window"),
      bar(
        "window-reopen", "Window, then Reopen", when: "One window was closed with its tabs kept.",
        menu: "Window", opening: ["Reopen"]),
      bar(
        "window-conversations", "Window, then Conversations",
        when: "You are in two conversations, one with unread messages.", menu: "Window",
        leadsTo: ["dialogs.delete-group"], opening: ["Conversations", "checkout-review (2 unread)"]),
      bar(
        "window-hidden", "Window, then Hidden Panes",
        when: "An agent's two helpers are hidden.", menu: "Window", opening: ["Hidden Panes"]),
      bar(
        "window-reopen-empty", "Nothing to reopen", when: "No window has been closed.",
        menu: "Window", opening: ["Reopen"], answering: empty),
      bar(
        "window-conversations-empty", "No conversations", when: "You are in no conversation.",
        menu: "Window", opening: ["Conversations"], conversations: false),
      bar(
        "window-hidden-empty", "No hidden panes", when: "No pane is hidden.", menu: "Window",
        opening: ["Hidden Panes"], in: { .busy }),
      bar(
        "tab", "Tab", when: "You open Tab.", menu: "Tab",
        leadsTo: ["dialogs.rename-tab", "dialogs.close-tab"]),
      bar(
        "tab-move", "Tab, then Move Tab to Window",
        when: "One other window is open and one is closed.", menu: "Tab",
        opening: ["Move Tab to Window"]),
      bar(
        "tab-move-empty", "Nowhere to move a tab", when: "This is the only window.", menu: "Tab",
        opening: ["Move Tab to Window"], answering: empty),
      bar(
        "pane", "Pane", when: "You open Pane.", menu: "Pane",
        leadsTo: ["dialogs.rename-pane", "dialogs.restart-agent", "dialogs.close-agent"]),
      bar(
        "pane-closed", "Pane, then Recently Closed",
        when: "Three panes were closed within the hour, one along with the agent that made it.",
        menu: "Pane", opening: ["Recently Closed"]),
      bar(
        "pane-closed-empty", "No closed panes", when: "No pane was closed lately.", menu: "Pane",
        opening: ["Recently Closed"], answering: empty),
      bar(
        "view", "View", when: "You open View.", menu: "View", leadsTo: ["palettes.omni-bar"]),
      bar("help", "Help", when: "You open Help.", menu: "Help", leadsTo: ["palettes.shortcuts"]),
    ]
  }

  // MARK: Right-clicking a pane

  private static func paneMenu(
    _ name: String, _ title: String, when: String, pane: String = "p1", leadsTo: [String] = [],
    opening submenus: [String] = [],
    in scene: @escaping @MainActor () -> MapScene = {
      .busy.withHelpers
    }
  ) -> MapScreen {
    menu(
      name, "Right-click a pane", title, when: when, from: ["ContextMenus", "ZenoWindow"],
      leadsTo: leadsTo, opening: submenus, in: scene
    ) { try #require($0.menu(forPane: MapScene.key(pane))) }
  }

  static func canvas(_ kind: CanvasInfo.Kind, _ title: String) -> CanvasInfo {
    CanvasInfo(revision: 1, kind: kind, title: title)
  }

  private static var paneMenuScreens: [MapScreen] {
    [
      paneMenu(
        "agent-pane", "An agent's pane", when: "You right-click inside an agent's pane.",
        leadsTo: ["dialogs.rename-pane", "dialogs.restart-agent", "dialogs.close-agent"]),
      paneMenu(
        "agent-pane-conversations", "An agent's pane, then Conversations",
        when: "You open Conversations there. It lists the ones this agent is in.",
        leadsTo: ["dialogs.delete-group"], opening: ["Conversations", "otter"]),
      paneMenu(
        "split-onto-machine", "An agent's pane, then Split Right",
        when: "With two machines attached, you choose which one the new pane runs on.",
        leadsTo: ["window.busy"], opening: ["Split Right"]),
      paneMenu("shell-pane", "A shell's pane", when: "You right-click a shell.", pane: "p4"),
      paneMenu(
        "canvas-pane", "A canvas", when: "You right-click a document an agent opened.",
        pane: "p9", in: { .withCanvas(canvas(.markdown, "Plan")) }),
      paneMenu(
        "url-canvas-pane", "A web page", when: "You right-click a canvas showing a web page.",
        pane: "p9", leadsTo: ["dialogs.clear-website-data"],
        in: { .withCanvas(canvas(.url, "Atlas")) }),
      paneMenu(
        "floating-pane", "A floating pane", when: "You right-click a pane that floats.",
        in: { .busy.changing(MapScene.key("p1")) { $0.copy(floatingMinimized: false) } }),
      paneMenu(
        "quiet-pane", "A quiet pane",
        when: "You right-click a pane whose notifications you turned off.",
        in: { .busy.changing(MapScene.key("p1")) { $0.copy(quiet: true) } }),
      menu(
        "unreachable-pane", "Right-click a pane", "A pane on a machine that is not answering",
        when: "You right-click the notice standing in for a pane whose machine is gone.",
        from: ["ContextMenus"]
      ) { _ in
        ContextMenus.placeholder(
          PaneTree.Placeholder(
            daemon: MapScene.devenv, paneID: "p1"))
      },
    ]
  }

  // MARK: Right-clicking the sidebar

  private static func rowMenu(
    _ name: String, _ title: String, when: String, leadsTo: [String] = [],
    opening submenus: [String] = [],
    in scene: @escaping @MainActor () -> MapScene = { .busy.withHelpers },
    _ isWanted: @escaping @MainActor @Sendable (SidebarModel.Row) -> Bool
  ) -> MapScreen {
    menu(
      name, "Right-click the sidebar", title, when: when,
      from: ["ContextMenus", "Sidebar", "ZenoWindow"], leadsTo: leadsTo, opening: submenus,
      in: scene
    ) { shell in
      let sidebar = try #require(
        shell.window.contentView?.descendants(SidebarView.self).first)
      let row = try #require(sidebar.rows.first { isWanted($0) }, "the sidebar has no such row")
      return try #require(shell.menu(for: row), "the row has no menu")
    }
  }

  private static var rowMenuScreens: [MapScreen] {
    let lead: @MainActor @Sendable (SidebarModel.Row) -> Bool = { $0.pane == MapScene.key("p1") }
    let tab: @MainActor @Sendable (SidebarModel.Row) -> Bool = {
      if case .tab = $0.kind { return $0.tab == "t1" }
      return false
    }
    let hidden: @MainActor @Sendable () -> MapScene = {
      MapScene.busy.hiding([
        (
          MapScene.pane(
            MapScene.key("p8"), 0, "vole", harness: "claude", beside: "atlas · claude",
            onScreen: false), MapScene.agent("idle", minutesAgo: 20)
        )
      ])
    }
    return [
      rowMenu(
        "agent-row", "An agent's row",
        when: "You right-click an agent in the list that has two hidden helpers.",
        leadsTo: ["dialogs.rename-pane", "dialogs.restart-agent"], lead),
      rowMenu(
        "agent-row-color", "An agent's row, then its color",
        when: "You open the color menu on an agent.", leadsTo: ["dialogs.custom-color"],
        opening: ["Color"],
        in: { .busy.changing(MapScene.key("p1")) { $0.copy(color: "blue") } }, lead),
      rowMenu(
        "shell-row", "A shell's row", when: "You right-click a shell in the list.",
        { $0.pane == MapScene.key("p4") }),
      rowMenu(
        "minimized-row", "A minimized pane's row",
        when: "You right-click a floating pane that is minimized.",
        in: { .busy.changing(MapScene.key("p4")) { $0.copy(floatingMinimized: true) } },
        { $0.pane == MapScene.key("p4") }),
      rowMenu(
        "hidden-row", "A hidden pane's row", when: "You right-click a pane under Hidden.",
        in: hidden, { $0.pane == MapScene.key("p8") }),
      menu(
        "helpers", "Right-click the sidebar", "An agent's helpers",
        when: "You right-click the pills of an agent's helpers.",
        from: ["ContextMenus", "ZenoWindow"]
      ) { shell in
        let sidebar = try #require(
          shell.window.contentView?.descendants(SidebarView.self).first)
        let row = try #require(sidebar.rows.first { lead($0) })
        return try #require(shell.helpersMenu(for: row))
      },
      rowMenu(
        "tab-row", "A tab's row", when: "You right-click a tab, with two machines attached.",
        leadsTo: ["dialogs.rename-tab", "dialogs.close-tab"], tab),
      rowMenu(
        "tab-row-machine", "A tab's row, then New Tab on Machine",
        when: "You choose which machine the new tab starts on.", opening: ["New Tab on Machine"],
        tab),
      rowMenu(
        "tab-row-color", "A tab's row, then its color", when: "You open the color menu on a tab.",
        leadsTo: ["dialogs.custom-color"], opening: ["Color"], tab),
      menu(
        "conversation", "Right-click the sidebar", "A conversation",
        when: "You right-click the envelope of a conversation on an agent's row.",
        from: ["ContextMenus"], leadsTo: ["dialogs.delete-group"]
      ) { _ in
        ContextMenus.groupRow(
          daemon: MapScene.laptop, group: "checkout-review", refused: { _ in }, delete: {})
      },
    ]
  }
}
