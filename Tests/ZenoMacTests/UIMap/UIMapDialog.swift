import AppKit
import Testing
import ZenoRenderer

@testable import ZenoMac

extension MapScreen {
  static let dialogScreens: [MapScreen] =
    closeScreens + quitScreens + agentScreens + nameScreens + colorScreens + pasteScreens
    + upgradeScreens + refusalScreens + webPageScreens

  private static var scene: MapScene { .busy.sized(960, 640) }

  /// A sheet over a window, put up by Zeno's own code.
  private static func dialog(
    _ name: String, _ group: String, _ title: String, when: String, from sources: [String],
    leadsTo: [String] = [], in scene: @escaping @MainActor () -> MapScene = { scene },
    answering answer: @escaping @Sendable (Zeno_Request) -> Zeno_Response.OneOf_Payload? = {
      _ in nil
    }, ask: @escaping @MainActor (ZenoWindow) throws -> Void
  ) -> MapScreen {
    MapScreen(
      id: "dialogs.\(name)", group: group, title: title, when: when,
      sources: sources.map { "Sources/ZenoMac/\($0).swift" }, leadsTo: leadsTo
    ) { stage in
      stage.answerRequests(answer)
      let shell = stage.window(scene())
      stage.front(shell.window)
      try ask(shell)
      for _ in 0..<40 where shell.window.attachedSheet == nil {
        try await stage.turn(milliseconds: 25)
      }
      let sheet = try #require(shell.window.attachedSheet, "no dialog came up")
      defer { shell.window.endSheet(sheet, returnCode: .cancel) }
      return try await stage.pictureWithOverlays(of: shell.window)
    }
  }

  // MARK: Closing

  private static var closeScreens: [MapScreen] {
    let files = ["CloseQuestion", "ConfirmSheet"]
    return [
      dialog(
        "close-agent", "Closing", "Close a pane with an agent",
        when: "You close a pane whose agent can be resumed later. A shell closes with no question.",
        from: files, leadsTo: ["window.busy"]
      ) { $0.close(pane: MapScene.key("p1")) },
      dialog(
        "close-agent-no-session", "Closing", "Close an agent that cannot be resumed",
        when: "You close a pane whose agent never said which session it is in.", from: files,
        in: { scene.changing(MapScene.key("p1")) { $0.copy(resumesAs: "") } },
        ask: { $0.close(pane: MapScene.key("p1")) }),
      dialog(
        "close-pane-with-helpers", "Closing", "Close an agent that has helpers",
        when: "You close an agent that started helpers of its own. The question says nothing "
          + "about them.",
        from: files, in: { scene.withHelpers },
        ask: { $0.close(pane: MapScene.key("p1")) }),
      dialog(
        "close-named-long", "Closing", "Close a pane with a long name",
        when: "You close a pane whose name is wider than the question.", from: files,
        in: {
          scene.changing(MapScene.key("p1")) {
            $0.copy(label: "Rewrite the checkout so that carts keep their discounts after a refund")
          }
        },
        ask: { $0.close(pane: MapScene.key("p1")) }),
      dialog(
        "close-tab-one-agent", "Closing", "Close a tab with one agent",
        when: "You close a tab holding a single agent.", from: files
      ) { $0.close(tab: "t3") },
      dialog(
        "close-tab", "Closing", "Close a tab with several agents",
        when: "You close a tab holding three agents and a shell.", from: files,
        leadsTo: ["window.busy"]
      ) { $0.close(tab: "t1") },
    ]
  }

  // MARK: Quitting

  private static var quitScreens: [MapScreen] {
    func quit(
      _ name: String, _ title: String, when: String,
      _ machines: [(daemon: String, host: String, panes: Int, directories: [String], own: Bool)]
    ) -> MapScreen {
      let answer = MapCore.machines(machines)
      return dialog(
        name, "Quitting", title, when: when, from: ["QuitSummary", "ConfirmSheet"],
        answering: {
          if case .readWindow = $0.payload { return answer }
          return nil
        },
        ask: { $0.quitAndCloseSessions(nil) })
    }
    return [
      quit(
        "quit", "Quit and end every session",
        when: "You choose Quit and Close Sessions, with panes on this Mac and on another machine.",
        [
          ("laptop", "", 6, ["~/src/atlas", "~/dotfiles", "~/notes"], true),
          ("devenv", "devenv", 1, ["~/api"], true),
        ]),
      quit(
        "quit-one", "Quit with one pane", when: "You do the same with a single pane open.",
        [("laptop", "", 1, ["~/src/atlas"], true)]),
      quit(
        "quit-found-running", "Quit sessions Zeno did not start",
        when: "One machine's panes were already running when this window opened.",
        [
          ("laptop", "", 2, ["~/src/atlas"], true),
          ("devenv", "devenv", 9, ["~/api", "~/api/worker", "~/infra"], false),
        ]),
      quit(
        "quit-empty", "Quit with no panes", when: "The machine is attached but holds no panes.",
        [("laptop", "", 0, [], true)]),
      quit(
        "quit-no-machines", "Quit with no machine",
        when: "The window is attached to no machine, so there is nothing to end.", []),
    ]
  }

  // MARK: Agents and conversations

  private static var agentScreens: [MapScreen] {
    [
      dialog(
        "restart-agent", "Agents and conversations", "Restart a working agent",
        when: "You choose Restart Agent while it works. It shows the command it will run. An "
          + "idle agent restarts with no question.",
        from: ["RestartQuestion", "ConfirmSheet", "ZenoWindow"], leadsTo: ["window.busy"],
        in: {
          scene.changing(MapScene.key("p1")) {
            $0.copy(
              resumesAs: "claude --model opus --permission-mode acceptEdits --resume "
                + "4f1c2b9e-77aa-4c1d-9b0e-2f6d8a1c5e30")
          }
        },
        ask: { $0.confirmRestart(MapScene.key("p1")) }),
      dialog(
        "restart-no-session", "Agents and conversations", "An agent that cannot be restarted",
        when: "You ask to restart an agent Zeno knows no session for.",
        from: ["ZenoWindow", "ConfirmSheet"],
        in: { scene.changing(MapScene.key("p1")) { $0.copy(resumesAs: "") } },
        ask: { shell in
          // `confirmRestart` says this too, after a beep no headless window silences.
          ConfirmSheet.tell(
            on: shell.window, heading: PaneRefusal.restart,
            body: "Zeno knows no session to resume for that pane's agent: it has reported none, or "
              + "its harness has no way to resume one (`zeno docs harnesses`).")
        }),
      dialog(
        "delete-group", "Agents and conversations", "Delete a conversation",
        when: "You choose Delete Group on a conversation.", from: ["ZenoWindow", "ConfirmSheet"]
      ) { $0.confirmDelete(daemon: MapScene.laptop, group: "checkout-review") },
    ]
  }

  // MARK: Names

  private static var nameScreens: [MapScreen] {
    [
      dialog(
        "rename-pane", "Names and colors", "Name a pane",
        when: "You choose Rename Pane on one that has no name yet.", from: ["RenameSheet"],
        leadsTo: ["window.busy"]
      ) { $0.rename(pane: MapScene.key("p1")) },
      dialog(
        "rename-named-pane", "Names and colors", "Change a pane's name",
        when: "You rename a pane that has a name. Emptying the field takes the name away.",
        from: ["RenameSheet"]
      ) { $0.rename(pane: MapScene.key("p2")) },
      dialog(
        "rename-tab", "Names and colors", "Name a tab",
        when: "You choose Rename Tab.", from: ["RenameSheet"], leadsTo: ["window.busy"]
      ) { $0.rename(tab: "t1") },
    ]
  }

  // MARK: Colors

  private static func color(
    _ name: String, _ title: String, when: String,
    then act: @escaping @MainActor (NSColorPanel) -> Void = { _ in }
  ) -> MapScreen {
    MapScreen(
      id: "dialogs.\(name)", group: "Names and colors", title: title, when: when,
      sources: ["Sources/ZenoMac/CustomColorPanel.swift"]
    ) { stage in
      let shell = stage.window(scene)
      stage.front(shell.window)
      let panel = NSColorPanel.shared
      panel.appearance = stage.theme.appearance
      let custom = CustomColorPanel { $0.makeKeyAndOrderFront(nil) }
      custom.open(
        for: shell.window, title: "Pane Color", color: RGB(red: 0.64, green: 0.18, blue: 0.5)
      ) { _ in }
      defer { custom.sourceClosed(shell.window) }
      act(panel)
      if let sheet = panel.attachedSheet { return try await stage.picture(of: panel, under: sheet) }
      return try await stage.screenshot(of: panel)
    }
  }

  private static var colorScreens: [MapScreen] {
    [
      color(
        "custom-color", "Choose a custom color",
        when: "You choose Custom Color in a Color menu. The picker is the Mac's own, with Zeno's "
          + "Cancel and Apply in it."),
      color(
        "custom-color-refused", "A color Zeno cannot use",
        when: "You apply a color that has no RGB form, such as a pattern."
      ) { panel in
        // As `CustomColorPanel` says it. Giving the shared picker a pattern ends a test process.
        ConfirmSheet.tell(
          on: panel, heading: "Choose an RGB color",
          body: "Zeno couldn’t convert this color to sRGB.")
      },
    ]
  }

  // MARK: Pasting, links and files

  private static var pasteScreens: [MapScreen] {
    let devenv = MapScene.key("p1", on: MapScene.devenv)
    return [
      dialog(
        "paste", "Pasting, links and files", "Paste several lines",
        when: "You paste text with a line break into a program that would run each line.",
        from: ["HeldPastes", "ConfirmSheet"]
      ) {
        $0.hold(
          HeldPaste(
            pane: MapScene.key("p4"), text: "cd ~/src/atlas\nmake clean\nmake release\n"))
      },
      dialog(
        "paste-long", "Pasting, links and files", "Paste a long script",
        when: "The text is longer than the box that previews it, which scrolls.",
        from: ["HeldPastes", "ConfirmSheet"]
      ) {
        let lines = (1...40).map { "curl -fsS https://atlas.example/health/\($0) --max-time 5" }
        $0.hold(HeldPaste(pane: MapScene.key("p4"), text: lines.joined(separator: "\n")))
      },
      dialog(
        "open-link", "Pasting, links and files", "Open a link the screen does not show",
        when: "You ⌘-click text that a program linked to an address it does not show, of a kind "
          + "that is not a web page.",
        from: ["LinkPolicy", "ConfirmSheet"]
      ) {
        LinkPolicy.open(
          .confirm(URL(string: "facetime:me@atlas.example")!), on: $0.window,
          daemon: MapScene.laptop,
          saying: "A program in this pane linked some text to this address, which the screen does "
            + "not show.")
      },
      dialog(
        "link-failed", "Pasting, links and files", "A link on another machine did not open",
        when: "You ⌘-click a localhost link in a pane on another machine, and its port cannot "
          + "be reached.",
        from: ["ClipboardImage", "ZenoWindow"]
      ) {
        PaneActionFailure("ssh could not forward port 3000 from devenv: connection refused").show(
          title: "The link could not be opened", in: $0.window, loggedAs: "pane_link.refused")
      },
      dialog(
        "image-paste-failed", "Pasting, links and files", "An image was not pasted",
        when: "You paste an image that Zeno cannot read.", from: ["ClipboardImage"]
      ) {
        $0.apply(
          pane: devenv, imagePasting: false, error: "the clipboard image could not be read")
      },
      dialog(
        "file-drop-failed", "Pasting, links and files", "Dropped files were not copied",
        when: "You drop files on a pane on another machine, and the copy fails.",
        from: ["ClipboardImage", "ZenoWindow"]
      ) {
        $0.apply(
          pane: devenv, fileCopying: false,
          error: "devenv has no room left for fixtures.tar.gz in /home/me/.zeno/drops")
      },
      dialog(
        "clear-website-data", "Pasting, links and files", "Clear website data",
        when: "You choose Clear Website Data on a canvas showing a web page.",
        from: ["ZenoWindow", "ConfirmSheet"]
      ) { $0.clearWebsiteData(nil) },
    ]
  }

  // MARK: Upgrading

  private static var upgradeScreens: [MapScreen] {
    func refused(_ name: String, _ title: String, when: String, _ plan: Upgrading.Plan)
      -> MapScreen
    {
      let reason = if case .refused(let why) = plan { why } else { "" }
      return dialog(
        name, "Upgrading", title, when: when, from: ["Upgrading", "ZenoWindow"],
        answering: {
          guard case .upgradeZeno = $0.payload else { return nil }
          return .failure(.with { $0.reason = reason })
        },
        ask: { $0.upgradeZeno(nil) })
    }
    func plan(_ path: String?, _ isExecutable: @escaping (String) -> Bool = { _ in true })
      -> Upgrading.Plan
    {
      Upgrading.plan(
        bundle: path.map(URL.init(fileURLWithPath:)), isExecutable: isExecutable,
        resolve: { $0.path })
    }
    return [
      refused(
        "upgrade-elsewhere", "Not in Applications",
        when: "You choose Upgrade Zeno in a copy kept outside the Applications folder.",
        plan("/Users/me/Downloads/Zeno.app")),
      refused(
        "upgrade-checkout", "Built from source",
        when: "You choose it in a Zeno built from source.",
        plan("/Users/me/src/zeno/.build/debug")),
      refused(
        "upgrade-no-installer", "No installer inside",
        when: "You choose it in an app that was packaged without its installer.",
        plan("/Applications/Zeno.app") { _ in false }),
      refused(
        "upgrade-unknown-place", "Unknown location",
        when: "You choose it and Zeno cannot tell where it runs from.", plan(nil)),
    ]
  }

  // MARK: Refusals

  private static var refusalScreens: [MapScreen] {
    func refused(
      _ name: String, _ title: String, when: String, _ heading: String, _ reason: String
    ) -> MapScreen {
      dialog(
        name, "Something was refused", title, when: when, from: ["ContextMenus", "ConfirmSheet"]
      ) { ConfirmSheet.tell(on: $0.window, heading: heading, body: reason) }
    }
    return [
      refused(
        "name-taken", "A name another pane has",
        when: "You give a pane a name that another open pane already has.", PaneRefusal.rename,
        "a pane named Release build is already open: heron"),
      refused(
        "machine-unreachable", "The machine cannot be reached",
        when: "You close a pane on a machine whose connection was lost.", PaneRefusal.close,
        "devenv is unreachable: the connection to it was lost, so the pane was not closed"),
      dialog(
        "window-status", "Something was refused", "The window's warning",
        when: "You click the warning in the title bar, which says what is wrong with the window.",
        from: ["WindowLook", "ConfirmSheet"]
      ) {
        ConfirmSheet.tell(
          on: $0.window, heading: "Window status",
          body: "devenv is unreachable: ssh exited with status 255")
      },
    ]
  }

  // MARK: Web pages

  private static var webPageScreens: [MapScreen] {
    let files = ["WKCanvasBrowser"]
    let group = "A web page's dialogs"
    return [
      dialog(
        "page-alert", group, "A page says something",
        when: "The page in a canvas shows an alert.", from: files
      ) {
        SheetCanvasDialogs().alert(
          "Your changes are saved.", offersStop: false, in: $0.window, done: { _ in })
      },
      dialog(
        "page-alert-again", group, "A page keeps asking",
        when: "The page shows another alert soon after the last, so Zeno offers to stop them.",
        from: files
      ) {
        SheetCanvasDialogs().alert(
          "Your changes are saved.", offersStop: true, in: $0.window, done: { _ in })
      },
      dialog(
        "page-confirm", group, "A page asks yes or no",
        when: "The page asks you to confirm something.", from: files
      ) {
        SheetCanvasDialogs().confirm(
          "Remove 3 items from the cart?", offersStop: false, in: $0.window, done: { _, _ in })
      },
      dialog(
        "page-prompt", group, "A page asks for text",
        when: "The page asks for a line of text.", from: files
      ) {
        SheetCanvasDialogs().prompt(
          "Name this saved search", defaultText: "Open orders", offersStop: false,
          in: $0.window, done: { _, _ in })
      },
    ]
  }
}
