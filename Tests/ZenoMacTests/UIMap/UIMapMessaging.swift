import AppKit
import ZenoRenderer

@testable import ZenoMac

private let threadFiles = ["Sources/ZenoMac/Conversation.swift"]
private typealias Talk = MapConversation

private let text = MapMarkdown.text

extension MapScreen {
  static let messagingScreens: [MapScreen] =
    conversationScreens + questionScreens + memberScreens + groupStateScreens + messageBoxScreens
    + conversationMenuScreens

  private static let conversationScreens: [MapScreen] = [
    MapScreen(
      id: "messaging.group", group: "Conversations", title: "A group beside its agents",
      when: "You open a group's conversation. Messages to you have a bar and a tint.",
      sources: threadFiles + ["Sources/ZenoMac/Avatar.swift"],
      leadsTo: ["messaging.question", "messaging.box-draft", "window.busy"]
    ) { stage in
      try await stage.picture(ofWindowWith: releaseTalk)
    },
    MapScreen(
      id: "messaging.messages", group: "Conversations", title: "Kinds of messages",
      when: "You read back through a group: messages to you, yours, and those between agents.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(of: releaseTalk, sizePt: CGSize(width: 900, height: 900))
    },
    MapScreen(
      id: "messaging.one-to-one", group: "Conversations", title: "With one agent",
      when: "You open the conversation from an agent's row. It is named after the agent.",
      sources: threadFiles + ["Sources/ZenoMac/OneToOne.swift"]
    ) { stage in
      try await stage.picture(
        of: Talk(
          "human+otter",
          rows: [
            Talk.day(),
            Talk.message(
              "you", to: ["otter"], at: mapTimeMs(13, 58),
              text("Fix the checkout totals. The tax is a cent off on some carts.")
            ) { $0.said = "woke otter" },
            Talk.message(
              "otter", to: ["you"], at: mapTimeMs(14, 32),
              text("Fixed and pushed to `fix-totals`. Want me to open the PR?")),
          ], members: [Talk.member("otter"), Talk.you]
        ) {
          $0.header.title = "otter"
          $0.write("", to: ["otter"])
        })
    },
    MapScreen(
      id: "messaging.empty", group: "Conversations", title: "A new group",
      when: "You open a group that somebody just made. Nobody has written anything.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(),
            Talk.changes(
              "otter made the group; heron, lynx and you joined", at: mapTimeMs(14, 2)),
          ]))
    },
    MapScreen(
      id: "messaging.loading", group: "Conversations", title: "Loading",
      when: "You open a group kept on a slow machine and its messages have not arrived.",
      sources: threadFiles, leadsTo: ["messaging.group", "messaging.not-fetched"]
    ) { stage in
      try await stage.picture(
        of: Talk(members: []) {
          $0.isLoading = true
          $0.header.membersKnown = false
        })
    },
    MapScreen(
      id: "messaging.long", group: "Conversations", title: "A long message",
      when: "An agent posts a report. A message over 40 lines ends in Show all.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(),
            Talk.message(
              "lynx", to: ["you", "otter"], at: mapTimeMs(14, 21),
              text(
                "I read the cart API changes. **Two things** need a decision before this ships:"),
              MapMarkdown.steps(
                "`Cart.total` rounds each line and then the sum, so tax can be a cent off",
                "the retry in `submitOrder` has no limit, see [the diff](https://example.com/d)"),
              text("The first one reproduces with:"),
              MapMarkdown.code(
                "$ cargo test cart::rounds_once\n"
                  + "assertion `left == right` failed\n  left: 1099\n right: 1100"),
              MapMarkdown.table([
                ["File", "Change", "Risk"],
                ["`cart/total.rs`", "round once, at the end", "low, covered by tests"],
                ["`orders/submit.rs`", "stop after five tries", "_unknown_, nothing tests it"],
              ]),
              text("I would take both, with the second behind a setting.")
            ) { $0.more = true },
          ]), sizePt: CGSize(width: 900, height: 760))
    },
    MapScreen(
      id: "messaging.folded", group: "Conversations", title: "Messages between agents, folded",
      when: "Agents wrote to each other and not to you. Each run of messages is one line.",
      sources: threadFiles, leadsTo: ["messaging.messages"]
    ) { stage in
      try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(1),
            Talk.fold(23, from: mapTimeMs(9, 12, daysAgo: 1), to: mapTimeMs(17, 40, daysAgo: 1)),
            Talk.day(),
            Talk.fold(6, from: mapTimeMs(9, 3), to: mapTimeMs(11, 27)),
            Talk.message(
              "heron", to: ["you"], at: mapTimeMs(11, 30), text("The release build is green.")),
            Talk.fold(2, from: mapTimeMs(11, 41), to: mapTimeMs(11, 42)),
          ]) { $0.hasEarlier = true })
    },
    MapScreen(
      id: "messaging.unread", group: "Conversations", title: "Where unread messages begin",
      when: "You open a group with messages you have not read. It opens where they begin.",
      sources: threadFiles
    ) { stage in
      let older = (1...9).map { step in
        Talk.message(
          "heron", to: ["you"], at: mapTimeMs(9, step * 4),
          text("Step \(step) of the build passed."))
      }
      return try await stage.picture(
        of: Talk(
          rows: [Talk.day()] + older + [
            Talk.unread,
            Talk.message(
              "heron", to: ["you"], at: mapTimeMs(11, 30), text("The release build is green.")),
            Talk.message(
              "lynx", to: ["you"], at: mapTimeMs(11, 34),
              text("Review posted: two comments, neither blocks.")),
          ]))
    },
    MapScreen(
      id: "messaging.new-below", group: "Conversations", title: "More new messages below",
      when: "You open a group with more unread messages than fit. A button takes you to the first "
        + "one you have not seen.",
      sources: threadFiles, leadsTo: ["messaging.unread"]
    ) { stage in
      let unread = (1...16).map { step in
        Talk.message(
          step % 3 == 0 ? "lynx" : "heron", to: ["you"], at: mapTimeMs(11, 20 + step),
          text("Step \(step) of the build passed."))
      }
      return try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(),
            Talk.message(
              "heron", to: ["you"], at: mapTimeMs(9, 4), text("Starting the release build.")),
            Talk.unread,
          ] + unread))
    },
    MapScreen(
      id: "messaging.special-authors", group: "Conversations",
      title: "Posts from Zeno, a page and a program",
      when:
        "Not every message is typed by an agent. Zeno, a canvas page and other programs post too.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(),
            Talk.message(
              "Zeno", to: ["otter"], at: mapTimeMs(13, 50),
              text(
                "lynx (p3) has not read #12, from otter (p1), 5 minutes after it was posted: it is "
                  + "at a dialog, waiting for somebody to answer it. Zeno says this once; `zeno "
                  + "window` shows its pane.")),
            Talk.message(
              "otter (canvas)", to: ["otter"], at: mapTimeMs(14, 2),
              text("Checklist submitted: 7 of 8 items ticked.")),
            Talk.message(
              "you via dashboard", to: ["heron"], at: mapTimeMs(14, 6),
              text("Approved from my phone.")),
            Talk.message(
              "heron", to: ["you"], at: mapTimeMs(14, 9), text("Tagging 2.4.0 now.")
            ) { $0.against = "Urgent" },
          ]) {
            $0.header.againstLabel = "Urgent"
            $0.header.againstHelp =
              "Reach agents at work, mid-turn; the group's policy may refuse it"
          })
    },
    MapScreen(
      id: "messaging.changes", group: "Conversations", title: "Members and settings changing",
      when: "People and agents come and go, and somebody pauses the group for a while.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(2),
            Talk.changes(
              "otter made the group; heron, lynx, badger and you joined",
              at: mapTimeMs(10, 0, daysAgo: 2)),
            Talk.message(
              "otter", to: ["heron", "lynx"], at: mapTimeMs(10, 1, daysAgo: 2),
              text("heron builds, lynx reviews. I will write the notes.")),
            Talk.changes("you set the policy", at: mapTimeMs(16, 20, daysAgo: 2)),
            Talk.day(1),
            Talk.changes("badger left; you paused it", at: mapTimeMs(18, 0, daysAgo: 1)),
            Talk.day(),
            Talk.changes("you resumed it", at: mapTimeMs(9, 0)),
            Talk.message(
              "heron", to: ["you"], at: mapTimeMs(9, 2), text("Picking up where I stopped.")),
          ]))
    },
    MapScreen(
      id: "messaging.narrow", group: "Conversations", title: "In a narrow pane",
      when: "You make the conversation's pane narrow. The members column goes away.",
      sources: threadFiles, leadsTo: ["messaging.very-narrow"]
    ) { stage in
      try await stage.picture(of: releaseTalk, sizePt: CGSize(width: 420, height: 720))
    },
    MapScreen(
      id: "messaging.very-narrow", group: "Conversations", title: "In a very narrow pane",
      when: "You squeeze the pane to about the width of the agent list.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(of: releaseTalk, sizePt: CGSize(width: 240, height: 720))
    },
  ]

  private static let conversationMenuScreens: [MapScreen] = [
    MapScreen(
      id: "messaging.menu", group: "The Conversations menu", title: "Your conversations",
      when: "You open Conversations in the Window menu. It lists every group you are in.",
      sources: ["Sources/ZenoMac/ConversationsMenu.swift"], leadsTo: ["messaging.menu-group"]
    ) { stage in
      try stage.picture(of: conversationsMenu())
    },
    MapScreen(
      id: "messaging.menu-group", group: "The Conversations menu", title: "One conversation",
      when: "You point at one of the groups in the Conversations menu.",
      sources: ["Sources/ZenoMac/ConversationsMenu.swift"], leadsTo: ["messaging.group"]
    ) { stage in
      guard let group = conversationsMenu().items.first?.submenu else {
        throw MapMissing(what: "a group's menu")
      }
      return try stage.picture(of: group)
    },
    MapScreen(
      id: "messaging.menu-empty", group: "The Conversations menu", title: "No conversations",
      when: "You open the Conversations menu and are in no group.",
      sources: ["Sources/ZenoMac/ConversationsMenu.swift"]
    ) { stage in
      let menu = NSMenu()
      menu.autoenablesItems = false
      WindowConversationsMenu.shared.menuNeedsUpdate(menu)
      return try stage.picture(of: menu)
    },
  ]

  private static func conversationsMenu() -> NSMenu {
    let laptop = MapScene.laptop
    let groups = [
      SidebarModel.MessageGroup(
        daemon: laptop, group: "human+otter", unread: 1, toYou: 1,
        partnerPane: MapScene.key("p1")),
      SidebarModel.MessageGroup(daemon: laptop, group: "release", unread: 4, toYou: 2),
      SidebarModel.MessageGroup(daemon: laptop, group: "reviews", unread: 0, toYou: 0),
      SidebarModel.MessageGroup(daemon: MapScene.devenv, group: "reviews", unread: 0, toYou: 0),
      SidebarModel.MessageGroup(
        daemon: laptop, group: "a much longer group name about the checkout rewrite", unread: 12,
        toYou: 0),
    ]
    let menu = NSMenu()
    ConversationsMenu.fill(
      menu, with: ConversationsMenu.entries(groups: groups, roster: MapScene.busy.roster)
    ) { _, _ in }
    return menu
  }
}

@MainActor private let releaseTalk = Talk(
  rows: [
    Talk.day(1),
    Talk.changes(
      "otter made the group; heron, lynx and you joined", at: mapTimeMs(16, 4, daysAgo: 1)),
    Talk.message(
      "otter", to: ["heron", "lynx"], at: mapTimeMs(16, 5, daysAgo: 1),
      text("heron builds the release, lynx reviews the cart API. I will write the notes.")),
    Talk.fold(6, from: mapTimeMs(16, 9, daysAgo: 1), to: mapTimeMs(17, 48, daysAgo: 1)),
    Talk.day(),
    Talk.message(
      "heron", to: ["you"], at: mapTimeMs(9, 14),
      text("The release build is **green**. Should I wait for lynx's review before I tag it?")),
    Talk.message(
      "you", to: ["heron"], at: mapTimeMs(9, 20), text("Yes, wait for the review.")
    ) { $0.said = "woke heron" },
    Talk.message(
      "lynx", to: ["you", "otter"], at: mapTimeMs(14, 21),
      text("Review posted. `submitOrder` retries forever. What should it do?")
    ) {
      $0.answers = ["Stop after five tries", "Leave it, and open an issue"]
      $0.recommended = 0
      $0.answerable = true
    },
  ]
) { $0.write("", to: ["lynx"]) }
