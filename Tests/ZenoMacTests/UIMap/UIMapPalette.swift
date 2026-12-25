import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let paletteScreens: [MapScreen] = omniBarScreens + pluginQuestionScreens + shortcutScreens

  private static var scene: MapScene { .busy.sized(1000, 660) }

  // MARK: The omni bar

  private static func omniBar(
    _ name: String, _ title: String, when: String, leadsTo: [String] = [], query: String = "",
    sees panes: [Zeno_OmniBarPane] = MapPanes.all, below rows: Int = 0
  ) -> MapScreen {
    MapScreen(
      id: "palettes.\(name)", group: "Omni bar", title: title, when: when,
      sources: ["Sources/ZenoMac/OmniBar.swift", "Sources/ZenoMac/PickerPanel.swift"],
      leadsTo: leadsTo
    ) { stage in
      stage.answerFromCore { MapPanes.answer($0, among: panes) }
      let shell = stage.window(scene)
      stage.front(shell.window)
      shell.omniBar.toggle(query: query, hasPane: true)
      if rows > 0 {
        let table = shell.window.childWindows?.lazy
          .compactMap { $0.contentView?.descendants(NSTableView.self).first }.first
        table.map { $0.scrollRowToVisible(min(rows, $0.numberOfRows) - 1) }
      }
      return try await stage.pictureWithOverlays(of: shell.window)
    }
  }

  private static var omniBarScreens: [MapScreen] {
    [
      omniBar(
        "omni-bar", "Just opened",
        when: "You press ⌘P. Every pane in every window is listed, before anything is typed.",
        leadsTo: ["palettes.omni-bar-panes", "palettes.omni-bar-actions", "palettes.omni-bar-none"]
      ),
      omniBar(
        "omni-bar-panes", "Finding a pane",
        when: "You type part of a pane's name. Panes that match come first, then actions.",
        leadsTo: ["window.busy"], query: "re"),
      omniBar(
        "omni-bar-one-pane", "One pane found",
        when: "You type a callsign, and Return goes to that pane.",
        leadsTo: ["window.busy"], query: "kestrel"),
      omniBar(
        "omni-bar-actions", "All actions",
        when: "You type >, which lists actions alone, with the shortcut of each that has one.",
        leadsTo: ["palettes.omni-bar-split", "palettes.shortcuts"], query: ">"),
      omniBar(
        "omni-bar-more-actions", "Further down the actions",
        when: "You scroll the list of actions. A plugin's actions name the plugin under them.",
        query: ">", below: 1000),
      omniBar(
        "omni-bar-split", "Finding an action",
        when: "You type the name of an action. With two machines attached, each split is also "
          + "offered on each machine.",
        leadsTo: ["window.busy"], query: ">split"),
      omniBar(
        "omni-bar-none", "Nothing found",
        when: "What you typed matches no pane and no action.", leadsTo: ["palettes.omni-bar"],
        query: "zzqx"),
      omniBar(
        "omni-bar-long", "Long names",
        when: "A pane's name, task and folder are all too long for the row.", query: "",
        sees: MapPanes.long),
    ]
  }

  // MARK: What a plugin asks

  private static func question(
    _ name: String, _ title: String, when: String, plugin: String, asks heading: String,
    _ asks: Core.PluginPrompt.Asks, typing: String = "", leadsTo: [String] = [],
    then act: @escaping @MainActor (MapStage, ZenoWindow) async throws -> Void = { _, _ in }
  ) -> MapScreen {
    MapScreen(
      id: "palettes.\(name)", group: "A plugin's question", title: title, when: when,
      sources: [
        "Sources/ZenoMac/PluginPrompts.swift", "Sources/ZenoMac/PickerPanel.swift",
        "Sources/ZenoMac/ConfirmPanel.swift",
      ],
      leadsTo: leadsTo
    ) { stage in
      stage.answerFromCore { request in
        guard case .answerPluginPrompt = request.payload else { return nil }
        return .pluginAnswerUndelivered(
          .with {
            $0.reason =
              "The plugin that asked this has stopped or reloaded, so it did not get your answer. "
              + "Run its action again."
          })
      }
      let shell = stage.window(scene)
      stage.front(shell.window)
      let prompts = PluginPrompts(window: shell.window) { _ in }
      defer { prompts.windowClosed() }
      prompts.follow(
        .asks(
          Core.PluginPrompt(
            daemonID: MapScene.laptop, id: 1, plugin: plugin, title: heading, asks: asks)))
      if !typing.isEmpty { try stage.type(typing, over: shell.window) }
      try await act(stage, shell)
      return try await stage.pictureWithOverlays(of: shell.window)
    }
  }

  /// A list several can be ticked in, under headings, with something beside each.
  private static func pickSeveral(ticked: Set<String>) -> Core.PluginPrompt.Asks {
    let options = [
      ("cart-discounts", "merged 2 days ago", "Merged"),
      ("fix-flaky-login-test", "merged last week", "Merged"),
      ("release/2.3", "merged in October", "Merged"),
      ("checkout-totals", "3 commits ahead", "Not merged"),
      ("cart-api-review", "11 commits ahead", "Not merged"),
    ]
    return .pick(
      .with { pick in
        pick.multiple = true
        pick.options = options.map { label, detail, section in
          .with {
            ($0.id, $0.label, $0.detail, $0.section) = (label, label, detail, section)
            $0.selected = ticked.contains(label)
          }
        }
      })
  }

  private static func confirm(
    _ label: String, _ body: Zeno_MarkdownBlock..., tone: Zeno_OverlayCardTone = .neutral,
    returnConfirms: Bool = true, typing word: String = ""
  ) -> Core.PluginPrompt.Asks {
    .confirm(
      .with {
        ($0.label, $0.body, $0.tone) = (label, body, tone)
        ($0.returnConfirms, $0.typeToConfirm) = (returnConfirms, word)
      })
  }

  private static func pick(_ labels: [String]) -> Core.PluginPrompt.Asks {
    var pick = Zeno_PluginPick()
    pick.options = labels.map { label in
      var option = Zeno_PluginPickOption()
      option.id = label
      option.label = label
      return option
    }
    return .pick(pick)
  }

  private static var pluginQuestionScreens: [MapScreen] {
    let branches = [
      "main", "checkout-totals", "cart-api-review", "release/2.4", "release/2.3",
      "fix-flaky-login-test",
    ]
    return [
      question(
        "plugin-pick", "Choose from a list",
        when: "A plugin's action asks you to choose. The line above says which plugin asks.",
        plugin: "worktrees", asks: "Open an agent on which branch?", pick(branches),
        leadsTo: ["palettes.plugin-pick-typed", "palettes.plugin-text"]),
      question(
        "plugin-pick-typed", "Narrowing the list",
        when: "You type to narrow what the plugin offered.", plugin: "worktrees",
        asks: "Open an agent on which branch?", pick(branches), typing: "rel"),
      question(
        "plugin-pick-none", "Nothing in the list matches",
        when: "What you typed matches none of the plugin's choices.", plugin: "worktrees",
        asks: "Open an agent on which branch?", pick(branches), typing: "staging"),
      question(
        "plugin-pick-long", "A long question",
        when: "The plugin's question and its choices are longer than the panel is wide.",
        plugin: "release-notes",
        asks: "Which of these merged changes should lead the release notes for version 2.4 of "
          + "atlas, going out on Thursday?",
        pick([
          "Carts keep their discounts when an item is removed and added back in one session",
          "Refunds show the tax they returned beside the tax that was charged on the order",
          "Sign in again without losing a half-filled address form on the last checkout step",
        ])),
      question(
        "plugin-text", "Type an answer",
        when: "A plugin's action asks for a line of text. Return sends it and Escape leaves.",
        plugin: "worktrees", asks: "Name the new branch", .input(placeholder: "branch-name"),
        leadsTo: ["palettes.plugin-text-typed"]),
      question(
        "plugin-text-typed", "An answer typed",
        when: "You typed an answer and have not sent it.", plugin: "worktrees",
        asks: "Name the new branch", .input(placeholder: "branch-name"),
        typing: "cart-discounts"),
      question(
        "plugin-answer-kept", "An answer the plugin never got",
        when: "You send an answer after the plugin stopped or reloaded. What you typed is kept for "
          + "you to copy or discard.",
        plugin: "worktrees", asks: "Name the new branch", .input(placeholder: "branch-name"),
        typing: "cart-discounts"
      ) { stage, shell in
        try stage.submit(over: shell.window)
        try await stage.turn(milliseconds: 300)
      },
      question(
        "plugin-pick-several", "Choose several from a list",
        when: "A plugin's action lets you choose more than one. Some come ticked, and they are "
          + "grouped under headings.",
        plugin: "worktrees", asks: "Delete which branches?",
        pickSeveral(ticked: ["cart-discounts", "fix-flaky-login-test"]),
        leadsTo: ["palettes.plugin-pick-several-none", "palettes.plugin-confirm-type"]),
      question(
        "plugin-pick-several-none", "None chosen",
        when: "Nothing is ticked in a list that takes several.", plugin: "worktrees",
        asks: "Delete which branches?", pickSeveral(ticked: []),
        leadsTo: ["palettes.plugin-pick-several"]),
      question(
        "plugin-confirm", "Yes or no",
        when: "A plugin's action asks before it does something. Return says yes and Escape no.",
        plugin: "deploys", asks: "Deploy atlas 2.4 to staging?",
        confirm(
          "Deploy",
          MapMarkdown.text("Staging runs **2.3.9** now. The deploy takes about 4 minutes."))),
      question(
        "plugin-confirm-danger", "Yes or no, with a warning",
        when: "A plugin asks before something it cannot undo. Return alone does not say yes.",
        plugin: "worktrees", asks: "Discard the changes in 3 files?",
        confirm(
          "Discard",
          MapMarkdown.text("These have changes that no commit holds:"),
          MapMarkdown.bullets("`src/cart/total.ts`", "`src/cart/discounts.ts`", "`README.md`"),
          tone: .error, returnConfirms: false)),
      question(
        "plugin-confirm-type", "Type a word to confirm",
        when: "A plugin wants you to type a name before its button works.",
        plugin: "deploys", asks: "Delete the staging database?",
        confirm(
          "Delete database",
          MapMarkdown.text("This deletes **18,204** orders. There is no backup from today."),
          tone: .error, returnConfirms: false, typing: "atlas-staging"),
        leadsTo: ["palettes.plugin-confirm-typed"]),
      question(
        "plugin-confirm-typed", "The word typed",
        when: "You typed the name, so the button works.",
        plugin: "deploys", asks: "Delete the staging database?",
        confirm(
          "Delete database",
          MapMarkdown.text("This deletes **18,204** orders. There is no backup from today."),
          tone: .error, returnConfirms: false, typing: "atlas-staging"),
        typing: "atlas-staging"),
    ]
  }

  // MARK: Shortcuts

  private static func shortcuts(
    _ name: String, _ title: String, when: String,
    bindings: @escaping @MainActor ([Core.Binding]) -> [Core.Binding]
  ) -> MapScreen {
    MapScreen(
      id: "palettes.\(name)", group: "Shortcuts", title: title, when: when,
      sources: [
        "Sources/ZenoMac/ShortcutsPanel.swift", "Sources/ZenoMac/Shortcuts.swift",
        "Sources/ZenoMac/Keycap.swift",
      ]
    ) { stage in
      let panel = ShortcutsPanel()
      panel.show(bindings: bindings(MapCore.defaultBindings))
      let window = try #require(HeadlessScreen.shared.windows.last)
      stage.own(window)
      return try await stage.screenshot(of: window)
    }
  }

  private static var shortcutScreens: [MapScreen] {
    [
      shortcuts(
        "shortcuts", "Every shortcut",
        when: "You choose Keyboard Shortcuts in the Help menu. The panel is as tall as the list, "
          + "or as the screen, and has no search."
      ) { $0 },
      shortcuts(
        "shortcuts-unbound", "Some shortcuts taken away",
        when: "Your config file takes the shortcuts off some actions and changes others."
      ) { bindings in
        bindings.map {
          switch $0.action {
          case "split_right", "zoom": Core.Binding(action: $0.action, key: "", modifiers: [])
          case "split_down":
            Core.Binding(
              action: $0.action, key: "ArrowDown", modifiers: ["control", "alt", "super"])
          default: $0
          }
        }
      },
    ]
  }
}

extension MapStage {
  /// Types into the field of the panel open over a window.
  func type(_ text: String, over window: NSWindow) throws {
    let panel = try #require(window.childWindows?.last, "no panel is open")
    let field = try #require(
      panel.contentView?.descendants(NSTextField.self).first { $0.isEditable })
    field.stringValue = text
    field.currentEditor()?.selectedRange = NSRange(location: text.utf16.count, length: 0)
    field.delegate?.controlTextDidChange?(
      Notification(name: NSControl.textDidChangeNotification, object: field))
  }
}

extension MapStage {
  /// Presses Return in the field of the panel open over a window.
  func submit(over window: NSWindow) throws {
    let panel = try #require(window.childWindows?.last, "no panel is open")
    let field = try #require(
      panel.contentView?.descendants(NSTextField.self).first { $0.isEditable })
    _ = field.delegate?.control?(
      field, textView: NSTextView(), doCommandBy: #selector(NSResponder.insertNewline(_:)))
  }
}

/// What the omni bar finds: panes made up for the map, and Zeno's own actions as the core ranks
/// them.
enum MapPanes {
  static func pane(
    _ id: String, _ callsign: String, _ title: String, _ place: String, _ state: String,
    doing: String = "", in directory: String = "/Users/me/src/atlas", on daemon: String = "laptop"
  ) -> Zeno_OmniBarPane {
    .with {
      $0.daemonID = daemon
      $0.paneID = id
      $0.callsign = callsign
      $0.title = title
      $0.place = place
      $0.state = state
      $0.subtitle = doing
      $0.directory = directory
      $0.home = daemon == "laptop" ? "/Users/me" : "/home/me"
    }
  }

  static let all: [Zeno_OmniBarPane] = [
    pane("p1", "otter", "atlas · claude", "Tab 1", "working", doing: "Fix the checkout totals"),
    pane("p2", "heron", "Release build", "Tab 1", "working", doing: "Building release 2.4"),
    pane("p3", "lynx", "atlas · claude", "Tab 1", "blocked", doing: "Review the cart API"),
    pane("p4", "moth", "atlas · zsh", "Tab 1", "idle"),
    pane("p6", "badger", "dotfiles · claude", "Tab 2", "done", in: "/Users/me/dotfiles"),
    pane("p7", "finch", "notes · gemini", "Tab 2", "idle", in: "/Users/me/notes"),
    pane(
      "p1", "kestrel", "api · claude", "Tab 3", "waiting", doing: "Waiting for the deploy",
      in: "/home/me/api", on: "devenv"),
    pane("p8", "stoat", "atlas · codex", "window-2 · Tab 1", "crashed"),
    pane("p9", "wren", "Test results", "window-2 · Tab 1", ""),
    pane("p10", "vole", "atlas · claude", "hidden", "stuck", doing: "Watch the error log"),
    pane("p11", "ibis", "atlas · claude", "hidden", "unreachable", on: "devenv"),
  ]

  static let long: [Zeno_OmniBarPane] = [
    pane(
      "p1", "otter",
      "Rewrite the checkout so that carts keep their discounts when an item is put back", "Tab 1",
      "working",
      doing: "Reading every test that touches the cart, the discount rules and the refund path"),
    pane(
      "p2", "heron", "atlas-storefront-and-checkout-integration-environment · codex",
      "window-2 · Tab 11", "blocked"),
    pane(
      "p3", "lynx", "atlas · claude", "Tab 1", "idle",
      in: "/Users/me/src/atlas/services/checkout/packages/discounts/fixtures/regressions/2026"),
  ]

  @Sendable static func answer(
    _ request: Zeno_Request, among panes: [Zeno_OmniBarPane]
  ) -> Zeno_Response.OneOf_Payload? {
    switch request.payload {
    case .readWindow:
      return MapCore.machines([
        ("laptop", "", 6, ["/Users/me/src/atlas"], true), ("devenv", "devenv", 1, [], true),
      ])
    case .searchOmniBar(let search):
      var results = Zeno_OmniBarResults()
      if case .omniBarResults(let found)? = MapCore.answer(request) { results = found }
      let query = search.query.trimmingCharacters(in: .whitespaces).lowercased()
      if query.hasPrefix(">") {
        let words = query.dropFirst().trimmingCharacters(in: .whitespaces)
        // The core leaves these out here, since it knows of no machine.
        results.items += search.actions.filter {
          $0.name.contains("@") && (words.isEmpty || $0.title.lowercased().contains(words))
        }.map { action in .with { $0.action = action.name } }
        results.items += pluginActions.filter {
          words.isEmpty || $0.title.lowercased().contains(words)
        }.map { action in .with { $0.pluginAction = action } }
      } else {
        let matching = panes.filter { pane in
          query.isEmpty
            || [pane.callsign, pane.title, pane.subtitle].contains {
              $0.lowercased().contains(query)
            }
        }
        results.items = matching.map { pane in .with { $0.pane = pane } } + results.items
      }
      return .omniBarResults(results)
    default: return nil
    }
  }

  private static let pluginActions: [Zeno_OmniBarPluginAction] = [
    ("tour.start", "Start Zeno Tour", "tour"), ("worktrees.open", "Open a Worktree", "worktrees"),
  ].map { action in
    .with {
      ($0.id, $0.title, $0.sourceTitle, $0.daemonID) = (action.0, action.1, action.2, "laptop")
    }
  }
}
