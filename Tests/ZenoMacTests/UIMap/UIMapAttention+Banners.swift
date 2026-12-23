import AppKit
import ZenoRenderer

@testable import ZenoMac

private let bannerFiles = ["Sources/ZenoMac/Banners.swift"]
private let answerSources = bannerFiles + ["Sources/ZenoMac/AnswerButtons.swift"]

/// The conversation between the person and otter, which a banner names after otter.
@MainActor private let withOtter = [
  SidebarModel.MessageGroup(
    daemon: MapScene.laptop, group: "human+otter", unread: 1, toYou: 1,
    partnerPane: MapScene.key("p1"))
]

@MainActor private func banner(
  from author: String = "otter", in group: String = "human+otter", at atMs: UInt64? = nil,
  _ body: [Zeno_MarkdownBlock], _ change: (inout Zeno_Banner) -> Void = { _ in }
) -> Zeno_Banner {
  var banner = Zeno_Banner()
  banner.daemonID = MapScene.laptop
  banner.group = group
  banner.seq = 14
  banner.author = author
  banner.atMs = atMs ?? mapTimeMs(14, 32, 7)
  banner.body = body
  banner.replyable = true
  change(&banner)
  return banner
}

@MainActor private let short = banner([
  .init(text: "The checkout totals are fixed and pushed to `fix-totals`. Want me to open the PR?")
])

@MainActor private let question = banner([
  .init(text: "The migration rewrites every order. When should I run it against **staging**?")
]) {
  $0.answers = ["Now", "Tonight, after the backup", "Not yet"]
}

@MainActor private func question(_ change: (inout Zeno_Banner) -> Void) -> Zeno_Banner {
  var asked = question
  change(&asked)
  return asked
}

extension Zeno_MarkdownBlock {
  fileprivate init(text: String) { self = MapMarkdown.text(text) }
}

@MainActor private func outcome(_ state: Zeno_PostOutcome.State, _ said: String = "", body: String)
  -> Zeno_PostOutcome
{
  .with {
    $0.state = state
    $0.said = said
    $0.body = body
  }
}

extension MapScreen {
  static let bannerScreens: [MapScreen] = [
    MapScreen(
      id: "attention.banner-short", group: "Messages to you", title: "A short message",
      when: "An agent posts you a message while Zeno is in front.",
      sources: bannerFiles, leadsTo: ["attention.banner-typing", "messaging.one-to-one"]
    ) { stage in
      try await stage.picture(ofBanner: short, groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-in-window", group: "Messages to you",
      title: "Where a message sits",
      when: "A message arrives while you work in another pane. It covers the top right corner.",
      sources: bannerFiles, leadsTo: ["attention.banner-short"]
    ) { stage in
      let shell = try await stage.window(
        .busy, over: MapOverlays(banners: [short]), groups: withOtter)
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "attention.banner-in-group", group: "Messages to you", title: "From a group",
      when: "An agent writes to you in a group with several members. The group's name follows.",
      sources: bannerFiles, leadsTo: ["messaging.group"]
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "heron", in: "release",
          [.init(text: "The release build is green. Waiting on lynx's review before I tag it.")]))
    },
    MapScreen(
      id: "attention.banner-long", group: "Messages to you", title: "A long message",
      when: "An agent posts a report with a list and code. Only its first eight lines show.",
      sources: bannerFiles, leadsTo: ["messaging.long"]
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "lynx", in: "release",
          [
            .init(text: "I read the cart API changes. **Two things** need you before this ships:"),
            MapMarkdown.bullets(
              "`Cart.total` rounds each line and then the sum, so tax can be a cent off",
              "the retry in `submitOrder` has no limit, see [the diff](https://example.com/diff)"),
            .init(text: "The first one reproduces with:"),
            MapMarkdown.code("cargo test cart::rounds_once -- --nocapture", language: "sh"),
          ]
        ) { $0.more = true })
    },
    MapScreen(
      id: "attention.banner-table", group: "Messages to you", title: "A message with a table",
      when: "An agent posts you a table. The banner is narrow, so its cells wrap.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner([
          .init(text: "Timings before and after the index:"),
          MapMarkdown.table([
            ["Query", "Before", "After"],
            ["`orders_by_customer`", "412 ms", "9 ms"],
            ["`open_carts`", "88 ms", "85 ms"],
          ]),
        ]), groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-yesterday", group: "Messages to you", title: "From an earlier day",
      when: "A message has waited since yesterday, so its time carries the date.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "kestrel", in: "deploys@devenv", at: mapTimeMs(18, 4, 51, daysAgo: 1),
          [.init(text: "The API deploy finished. Nothing else is queued.")]))
    },
    MapScreen(
      id: "attention.banner-from-canvas", group: "Messages to you",
      title: "From a page or a program",
      when: "You press a button on an agent's canvas page that posts a message for you.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "otter (canvas)", in: "release",
          [.init(text: "Checklist submitted: 7 of 8 items ticked.")]))
    },
    MapScreen(
      id: "attention.banner-unloaded", group: "Messages to you",
      title: "The message could not be fetched",
      when: "Messages wait for you, but the machine keeping them does not answer.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(from: "", in: "deploys@devenv", at: 0, []) {
          $0.unloaded =
            "devenv is not connected, so nothing was sent; it is reconnecting on its own"
          $0.count = 3
          $0.from = ["kestrel", "heron"]
          $0.replyable = false
        })
    },
  ]

  static let bannerReplyScreens: [MapScreen] = [
    MapScreen(
      id: "attention.banner-question", group: "Answering a message", title: "A question",
      when: "An agent asks you something and offers answers. Each answer is a button.",
      sources: answerSources, leadsTo: ["attention.banner-picked"]
    ) { stage in
      try await stage.picture(ofBanner: question, groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-recommended", group: "Answering a message",
      title: "A question with a recommended answer",
      when: "The agent says which of its answers it would pick.",
      sources: answerSources, leadsTo: ["attention.banner-picked"]
    ) { stage in
      try await stage.picture(
        ofBanner: question { $0.recommended = 1 }, groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-picked", group: "Answering a message", title: "An answer picked",
      when: "You click an answer. Nothing is sent until you press the send shortcut.",
      sources: answerSources, leadsTo: ["attention.banner-picked-note", "attention.banner-sending"]
    ) { stage in
      try await stage.picture(
        ofBanner: question {
          $0.recommended = 1
          $0.picked = 1
        }, groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-picked-note", group: "Answering a message",
      title: "An answer with a note",
      when: "You pick an answer and add a note to send with it.",
      sources: answerSources, leadsTo: ["attention.banner-sending"]
    ) { stage in
      try await stage.picture(
        ofBanner: question {
          $0.recommended = 1
          $0.picked = 1
          $0.held = true
        }, reply: "Check that the backup finished first, then go ahead.", groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-typing", group: "Answering a message", title: "Writing a reply",
      when: "You click in the reply field and write. The field grows with what you write.",
      sources: bannerFiles, leadsTo: ["attention.banner-sending"]
    ) { stage in
      try await stage.picture(
        ofBanner: banner(short.body) { $0.held = true },
        reply:
          "Yes please. Mention the rounding change in the description, and ask lynx to review.",
        groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-newer-waiting", group: "Answering a message",
      title: "A newer message waits",
      when: "Another message arrives in the same group while you are writing your reply.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "heron", in: "release",
          [.init(text: "Shall I tag 2.4.0 now, or wait for the docs?")]
        ) {
          $0.held = true
          $0.waitingAuthor = "lynx"
        }, reply: "Wait for")
    },
    MapScreen(
      id: "attention.banner-sending", group: "Answering a message", title: "Sending",
      when: "You send a reply and the machine keeping the group has not answered yet.",
      sources: bannerFiles,
      leadsTo: ["attention.banner-refused", "attention.banner-unknown"]
    ) { stage in
      let body = "Yes please, open it."
      return try await stage.picture(
        ofBanner: banner(short.body) {
          $0.replyable = false
          $0.sent = outcome(.pending, body: body)
        }, reply: body, groups: withOtter)
    },
    MapScreen(
      id: "attention.banner-refused", group: "Answering a message", title: "Not sent",
      when: "You send a reply to a group kept on a machine that is not connected.",
      sources: bannerFiles, leadsTo: ["attention.banner-sending"]
    ) { stage in
      let body = "Go ahead with the deploy."
      return try await stage.picture(
        ofBanner: banner(
          from: "kestrel", in: "deploys@devenv",
          [.init(text: "Staging looks healthy. Deploy to production?")]
        ) { $0.sent = outcome(.refused, MapSendFailure.refused, body: body) }, reply: body)
    },
    MapScreen(
      id: "attention.banner-unknown", group: "Answering a message", title: "Perhaps sent",
      when: "You send a reply and no answer ever comes, so Zeno cannot say whether it arrived.",
      sources: bannerFiles
    ) { stage in
      let body = "Yes please, open it."
      return try await stage.picture(
        ofBanner: banner(short.body) {
          $0.sent = outcome(.unknown, MapSendFailure.unknown, body: body)
        }, reply: body, groups: withOtter)
    },
  ]

  static let zenoBannerScreens: [MapScreen] = [
    MapScreen(
      id: "attention.zeno-helpers-running", group: "Messages from Zeno",
      title: "Helpers still running",
      when: "You close an agent's pane while helpers it made are still at work.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "Zeno",
          [
            .init(
              text: "otter closed; 2 of its helpers are still running, and each closes once it is "
                + "idle: robin, wren. `zeno pane show --helpers-of p1` brings them forward, and "
                + "they then stay open until you close them.")
          ]
        ) {
          $0.replyable = false
          $0.helpersOf = "p1"
        })
    },
    MapScreen(
      id: "attention.zeno-helper-blocked", group: "Messages from Zeno",
      title: "A helper is stuck at a dialog",
      when: "A helper has asked for permission and the agent that made it has not answered.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "Zeno",
          [
            .init(
              text: "robin (p8), a helper of otter (p1), has been at a dialog for 12 minutes, and "
                + "its parent has not answered it. Only somebody at its pane can answer it now, "
                + "so Zeno tells you, once. `zeno pane show --pane robin` brings it forward.")
          ]
        ) {
          $0.replyable = false
          $0.aboutPane = "p8"
          $0.aboutPaneLabel = "robin"
        }, groups: withOtter)
    },
    MapScreen(
      id: "attention.zeno-group-held-up", group: "Messages from Zeno",
      title: "A group is held up",
      when: "Agents wait on a member who has not read their message, and only you can free it.",
      sources: bannerFiles, leadsTo: ["messaging.held-up"]
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "Zeno", in: "human+lynx",
          [
            .init(
              text: "lynx (p3) has had #41, from heron (p2), waiting unread for 15 minutes: it is "
                + "at a dialog, waiting for somebody to answer it. Only somebody at its pane can "
                + "free it, so Zeno tells you, once; `zeno pane show --pane lynx` brings it "
                + "forward.")
          ]
        ) {
          $0.replyable = false
          $0.aboutPane = "p3"
          $0.aboutPaneLabel = "lynx"
        },
        groups: [
          SidebarModel.MessageGroup(
            daemon: MapScene.laptop, group: "human+lynx", unread: 1, toYou: 1,
            partnerPane: MapScene.key("p3"))
        ])
    },
    MapScreen(
      id: "attention.zeno-crashed", group: "Messages from Zeno", title: "An agent crashed",
      when: "An agent's program dies. Zeno offers to start it again in its session.",
      sources: answerSources
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "Zeno",
          [
            .init(
              text: "otter (p1) crashed 8s ago: its agent (claude) is gone, and SIGSEGV ended it "
                + "(exit status 139). macOS wrote a crash report: "
                + "/Users/me/Library/Logs/DiagnosticReports/claude-2026-03-04-143207.ips. Nobody "
                + "made its pane, so only you are told. Restart Agent in the pane's menu, or `zeno "
                + "pane restart --pane otter`, resumes its session; nothing restarts it unasked. "
                + "Zeno tells you once for each crash.")
          ]
        ) {
          $0.answers = ["Restart it"]
          $0.aboutPane = "p1"
          $0.aboutPaneLabel = "otter"
        }, groups: withOtter)
    },
    MapScreen(
      id: "attention.zeno-long-wait", group: "Messages from Zeno", title: "A very long wait",
      when: "An agent said it was waiting on something, long ago, and gave no deadline.",
      sources: bannerFiles
    ) { stage in
      try await stage.picture(
        ofBanner: banner(
          from: "Zeno", in: "human+kestrel",
          [
            .init(
              text: "kestrel (p1) has been waiting on the deploy for 65 minutes. Nobody made its "
                + "pane, so only you are told. It gave the wait no deadline, so nothing ends it "
                + "but its own next turn. `zeno pane read --pane kestrel --turn` shows its last "
                + "turn. Zeno tells you once for each wait.")
          ]
        ) {
          $0.replyable = false
          $0.aboutPane = "p1"
          $0.aboutPaneLabel = "kestrel"
        },
        groups: [
          SidebarModel.MessageGroup(
            daemon: MapScene.laptop, group: "human+kestrel", unread: 1, toYou: 1,
            partnerPane: MapScene.key("p1", on: MapScene.devenv))
        ])
    },
  ]

  static let bannerStackScreens: [MapScreen] = [
    MapScreen(
      id: "attention.banners-folded", group: "Several messages",
      title: "Several messages, folded",
      when: "Messages arrive from several groups. The newest is whole and the rest are one line.",
      sources: bannerFiles, leadsTo: ["attention.banners-expanded"]
    ) { stage in
      let shell = try await stage.window(
        .busy.sized(1000, 700), over: MapOverlays(banners: several), groups: withOtter)
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "attention.banners-many", group: "Several messages", title: "More than three waiting",
      when: "Messages wait in seven groups. Zeno names those from the newest and counts the rest.",
      sources: bannerFiles, leadsTo: ["attention.banners-expanded"]
    ) { stage in
      let shell = try await stage.window(
        .busy.sized(1000, 700), over: MapOverlays(banners: several, bannersHeldBack: 4),
        groups: withOtter)
      return try await stage.picture(of: BannerHost.moreID, in: shell, marginPt: 60)
    },
    MapScreen(
      id: "attention.banners-expanded", group: "Several messages",
      title: "Several messages, shown",
      when: "You press Show on the folded line. The newest three are drawn whole.",
      sources: bannerFiles, leadsTo: ["attention.banners-folded"]
    ) { stage in
      let shell = try await stage.window(
        .busy, over: MapOverlays(banners: several, bannersHeldBack: 4), groups: withOtter
      ) { $0.banners.expanded = true }
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "attention.banners-one-held", group: "Several messages",
      title: "A new message while you reply",
      when: "You are writing a reply in one group when a message arrives in another.",
      sources: bannerFiles
    ) { stage in
      let held = banner(
        from: "heron", in: "release",
        [.init(text: "Shall I tag 2.4.0 now, or wait for the docs?")]
      ) {
        $0.held = true
        $0.picked = 0
        $0.answers = ["Wait for the docs", "Tag it"]
      }
      let shell = try await stage.window(
        .busy.sized(1000, 700), over: MapOverlays(banners: [short, held, several[2]]),
        groups: withOtter)
      return try await stage.picture(of: shell.window)
    },
    MapScreen(
      id: "attention.banner-short-window", group: "Several messages",
      title: "Long messages in a short window",
      when: "Two long messages are open in a small window, so each message scrolls.",
      sources: bannerFiles
    ) { stage in
      let report = (1...12).map {
        Zeno_MarkdownBlock(text: "Step \($0): checked `cart/\($0).rs` and found nothing to change.")
      }
      let first = banner(from: "lynx", in: "release", Array(report.prefix(8))) { $0.more = true }
      let second = banner(from: "heron", in: "docs", Array(report.suffix(8))) {
        $0.more = true
        $0.held = true
      }
      let shell = try await stage.window(
        .busy.sized(900, 520),
        over: MapOverlays(banners: [first, second], reply: "Thanks", replyAt: 1))
      return try await stage.picture(of: shell.window)
    },
  ]

  private static let several: [Zeno_Banner] = [
    short,
    banner(
      from: "heron", in: "release", at: mapTimeMs(14, 30, 44),
      [.init(text: "The release build is green.")]),
    banner(
      from: "lynx", in: "reviews", at: mapTimeMs(14, 21, 3),
      [.init(text: "Review posted: two comments, neither blocks.")]),
  ]
}
