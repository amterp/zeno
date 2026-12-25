import AppKit
import ZenoRenderer

@testable import ZenoMac

private let cardFiles = [
  "Sources/ZenoMac/Overlays/OverlayCard.swift", "Sources/ZenoMac/Overlays/OverlayHost.swift",
]
private let replySources = cardFiles + ["Sources/ZenoMac/Overlays/OverlayReply.swift"]

/// One card, with the content the core would send for it.
@MainActor private func card(
  _ title: String, tone: Zeno_OverlayCardTone = .neutral, body: [Zeno_MarkdownBlock] = [],
  id: String = "c1", from publisher: String = "build on laptop",
  _ change: (inout Zeno_OverlayCardView) -> Void = { _ in }
) -> Zeno_OverlayCardView {
  var card = Zeno_OverlayCardView()
  card.id = id
  card.daemonID = MapScene.laptop
  card.generation = 1
  card.sequence = 1
  card.layer = .guide
  card.answerable = true
  card.provenance = publisher
  card.content.title = title
  card.content.tone = tone
  card.content.body = body
  card.setInside(.topRight)
  change(&card)
  return card
}

extension Zeno_OverlayCardView {
  fileprivate mutating func setInside(
    _ position: Zeno_OverlayCardPosition, of target: String = "window"
  ) {
    self.target = target
    inside.position = position
    inside.insetPt = 16
  }

  fileprivate mutating func setBeside(
    _ target: Zeno_OverlayTarget, _ side: Zeno_OverlayCardSide = .auto
  ) {
    self.target = target.id
    beside.side = side
    beside.gapPt = 8
  }

  fileprivate mutating func setButtons(_ labels: String...) {
    content.actions = labels.map { label in
      .with {
        $0.id = label
        $0.label = label
      }
    }
  }

  fileprivate mutating func setChoices(_ labels: String..., recommended: Int? = nil) {
    content.choices = labels.enumerated().map { index, label in
      .with {
        $0.id = "\(index)"
        $0.label = label
        $0.recommended = index == recommended
      }
    }
  }
}

@MainActor private func target(
  _ role: Zeno_OverlayTargetRole, _ pane: String = "", tab: String = ""
) -> Zeno_OverlayTarget {
  .with {
    $0.id = "\(role)-\(pane)\(tab)"
    $0.role = role
    $0.daemonID = MapScene.laptop
    $0.paneID = pane
    $0.tabID = tab
  }
}

@MainActor private let ask = card(
  "Which cache should the cart use?", tone: .info,
  body: [MapMarkdown.text("Redis is **already running** on staging. SQLite needs no new service.")],
  from: "planner on laptop"
) {
  $0.setChoices("Redis", "SQLite", "Decide later", recommended: 0)
  $0.content.composer.placeholder = "Add a note"
}

@MainActor private let askInWords = card(
  "Name this release", body: [MapMarkdown.text("It goes at the top of the changelog.")],
  from: "release on laptop"
) {
  $0.content.composer.placeholder = "Release name"
  $0.content.composer.submit = "Save"
}

@MainActor
extension MapStage {
  /// A picture of one card in the corner of an ordinary window.
  fileprivate func picture(
    ofCard card: Zeno_OverlayCardView,
    then act: @escaping @MainActor (OverlayHost) -> Void = { _ in }
  ) async throws -> NSBitmapImageRep {
    let shell = try await window(
      .busy.sized(1100, 760), over: MapOverlays(cards: [card], then: act))
    return try await picture(of: card.id, in: shell)
  }

  /// A picture of a window with cards on it, whole.
  fileprivate func picture(
    ofWindowWith cards: [Zeno_OverlayCardView], targets: [Zeno_OverlayTarget] = [],
    banners: [Zeno_Banner] = [], croppedTo part: CGRect? = nil,
    then act: @escaping @MainActor (OverlayHost) -> Void = { _ in }
  ) async throws -> NSBitmapImageRep {
    let shell = try await window(
      .busy, over: MapOverlays(banners: banners, targets: targets, cards: cards, then: act))
    let whole = try await picture(of: shell.window)
    return try part.map { try crop(whole, to: $0) } ?? whole
  }
}

extension MapScreen {
  static let cardScreens: [MapScreen] = [
    MapScreen(
      id: "attention.card-tones", group: "Plugin cards", title: "Every tone",
      when:
        "Plugins and scripts put up cards in six tones. The last is only for Zeno's own errors.",
      sources: cardFiles
    ) { stage in
      let tones: [(Zeno_OverlayCardTone, String, String, Zeno_OverlayCardPosition)] = [
        (.neutral, "Neutral", "The nightly build starts at 02:00.", .topLeft),
        (.info, "Info", "lynx picked up the review.", .topCenter),
        (.success, "Success", "**14** tests passed.", .topRight),
        (.warning, "Warning", "The disk is 92% full.", .bottomLeft),
        (.error, "Error", "`deploy.sh` exited with status 1.", .bottomCenter),
        (.critical, "Critical", "A plugin stopped answering.", .bottomRight),
      ]
      return try await stage.picture(
        ofWindowWith: tones.enumerated().map { index, tone in
          card(tone.1, tone: tone.0, body: [MapMarkdown.text(tone.2)], id: "c\(index)") {
            $0.setInside(tone.3)
          }
        })
    },
    MapScreen(
      id: "attention.card-title-only", group: "Plugin cards", title: "Only a title",
      when: "A script reports something in a few words, such as a finished build.",
      sources: cardFiles
    ) { stage in
      try await stage.picture(ofCard: card("Tests passed", tone: .success))
    },
    MapScreen(
      id: "attention.card-body", group: "Plugin cards", title: "A card with a longer text",
      when: "A plugin shows a summary with a list, code and a link.",
      sources: cardFiles
    ) { stage in
      try await stage.picture(
        ofCard: card(
          "Nightly report", tone: .warning,
          body: [
            MapMarkdown.text("**2 of 214** tests failed on `main`:"),
            MapMarkdown.bullets("`cart::rounds_once`", "`orders::retries_stop`"),
            MapMarkdown.code("cargo test cart orders"),
            MapMarkdown.text("[Open the full log](https://example.com/log)"),
          ], from: "nightly on laptop"))
    },
    MapScreen(
      id: "attention.card-buttons", group: "Plugin cards", title: "A card with buttons",
      when: "A plugin offers something to do about what it says.",
      sources: cardFiles
    ) { stage in
      try await stage.picture(
        ofCard: card(
          "Review is ready", tone: .info,
          body: [MapMarkdown.text("lynx left two comments on the cart API.")],
          from: "reviews on laptop"
        ) { $0.setButtons("Later", "Go to lynx") })
    },
    MapScreen(
      id: "attention.card-many-buttons", group: "Plugin cards", title: "Buttons that do not fit",
      when: "A card's buttons are too wide for one row, so they stack.",
      sources: cardFiles
    ) { stage in
      try await stage.picture(
        ofCard: card(
          "The deploy failed", tone: .error,
          body: [MapMarkdown.text("Health checks did not pass within 5 minutes.")],
          from: "deploys on laptop"
        ) {
          $0.setButtons(
            "Roll back to 2.3.9", "Retry the deploy", "Open the health check log", "Ignore")
        })
    },
    MapScreen(
      id: "attention.card-status", group: "Plugin cards", title: "A step under way",
      when: "You take the tour. A card shows the shortcut to press and what it is waiting for.",
      sources: cardFiles
    ) { stage in
      try await stage.picture(
        ofCard: card(
          "2/10  Find panes in the sidebar",
          body: [
            MapMarkdown.text(
              "Click `otter` in the sidebar, or press the shortcut at the top right of this card, to "
                + "jump back to it. Every pane gets a short name (`otter`, `heron`) and a live "
                + "status dot.")
          ], from: ""
        ) {
          $0.setButtons("Back", "Pause", "Skip")
          $0.content.status = "Opening a second pane..."
          $0.content.shortcut = .with {
            $0.action = "numbered_chord_1"
            $0.key = "1"
            $0.modifiers = ["super"]
          }
        })
    },
    MapScreen(
      id: "attention.card-long-title", group: "Plugin cards", title: "A long title and publisher",
      when: "A script on another machine uses a whole sentence as its card's title.",
      sources: cardFiles
    ) { stage in
      try await stage.picture(
        ofCard: card(
          "The integration environment has been unreachable since the certificates were rotated",
          tone: .error, from: "integration-environment-health-check on devenv"))
    },
  ]

  static let cardReplyScreens: [MapScreen] = [
    MapScreen(
      id: "attention.card-choices", group: "Cards that ask", title: "Answers and a note",
      when: "A plugin asks you to choose, and takes a note with your answer.",
      sources: replySources, leadsTo: ["attention.card-choice-picked"]
    ) { stage in
      try await stage.picture(ofCard: ask)
    },
    MapScreen(
      id: "attention.card-choices-only", group: "Cards that ask", title: "Answers only",
      when: "A plugin asks you to choose and has no use for a note.",
      sources: replySources
    ) { stage in
      try await stage.picture(
        ofCard: card("Run the slow tests too?", from: "build on laptop") {
          $0.setChoices("Yes", "No")
        })
    },
    MapScreen(
      id: "attention.card-text-reply", group: "Cards that ask", title: "A reply in words",
      when: "A plugin asks for some text. The button is worded by the plugin.",
      sources: replySources
    ) { stage in
      try await stage.picture(ofCard: askInWords)
    },
    MapScreen(
      id: "attention.card-choice-picked", group: "Cards that ask", title: "Ready to send",
      when: "You pick an answer and write a note. Nothing is sent until you press Send.",
      sources: replySources, leadsTo: ["attention.card-sending"]
    ) { stage in
      try await stage.picture(ofCard: ask, then: write)
    },
    MapScreen(
      id: "attention.card-sending", group: "Cards that ask", title: "Sending",
      when: "You press Send and the plugin has not said it got your answer.",
      sources: replySources, leadsTo: ["attention.card-refused", "attention.card-uncertain"]
    ) { stage in
      try await stage.picture(ofCard: ask) { host in
        write(in: host)
        host.submit("c1")
      }
    },
    MapScreen(
      id: "attention.card-refused", group: "Cards that ask", title: "Not delivered",
      when: "The plugin turns your answer down and says why. You can change it and try again.",
      sources: replySources, leadsTo: ["attention.card-sending"]
    ) { stage in
      try await stage.picture(ofCard: ask) { host in
        write(in: host)
        host.submit("c1")
        host.answer("c1", .refused, "staging has no Redis any more")
      }
    },
    MapScreen(
      id: "attention.card-uncertain", group: "Cards that ask", title: "May not have arrived",
      when: "The plugin stops before it says whether it got your answer.",
      sources: replySources, leadsTo: ["attention.card-sending"]
    ) { stage in
      try await stage.picture(ofCard: ask) { host in
        write(in: host)
        host.submit("c1")
        host.answer("c1", .uncertain, "the machine that asked did not answer")
      }
    },
    MapScreen(
      id: "attention.card-orphaned", group: "Cards that ask", title: "The card is gone",
      when:
        "A card is withdrawn while you are writing in it. Your words stay so you can copy them.",
      sources: replySources
    ) { stage in
      try await stage.picture(ofCard: ask) { host in
        write(in: host)
        host.apply(
          .with {
            $0.revision = 2
            $0.ended = ["c1"]
          })
      }
    },
    MapScreen(
      id: "attention.card-other-window", group: "Cards that ask",
      title: "A question another window answers",
      when: "The same card shows in two windows. Only the one in front takes your answer.",
      sources: replySources
    ) { stage in
      var elsewhere = ask
      elsewhere.answerable = false
      return try await stage.picture(ofCard: elsewhere)
    },
  ]

  static let cardPlaceScreens: [MapScreen] = [
    MapScreen(
      id: "attention.card-on-pane", group: "Where cards go", title: "Pointing at a pane",
      when:
        "A plugin asks about one pane. The pane gets a glowing ring and the card an arrow to it.",
      sources: cardFiles
    ) { stage in
      let reviewer = target(.paneBody, "p3")
      return try await stage.picture(
        ofWindowWith: [
          card(
            "Is this diff ready?", tone: .warning,
            body: [MapMarkdown.text("lynx has shown the same diff for ten minutes.")],
            from: "reviews on laptop"
          ) {
            $0.setBeside(reviewer)
            $0.emphasis = .ring
            $0.setButtons("Needs work", "Looks right")
          }
        ], targets: [reviewer],
        croppedTo: CGRect(x: 660, y: 240, width: 620, height: 560))
    },
    MapScreen(
      id: "attention.card-spotlight", group: "Where cards go", title: "A spotlight on a pane",
      when: "The tour or a plugin wants you to look at one pane, so everything else dims.",
      sources: cardFiles
    ) { stage in
      let reviewer = target(.paneBody, "p3")
      return try await stage.picture(
        ofWindowWith: [
          card(
            "Look at this one first",
            body: [MapMarkdown.text("lynx is the only agent waiting for you.")],
            from: "digest on laptop"
          ) {
            $0.setBeside(reviewer)
            $0.emphasis = .spotlight
            $0.setButtons("Later", "Go to lynx")
          }
        ], targets: [reviewer])
    },
    MapScreen(
      id: "attention.card-on-header", group: "Where cards go", title: "Pointing at a pane's header",
      when: "A plugin's card is about a pane's header, such as a control in it.",
      sources: cardFiles
    ) { stage in
      let header = target(.paneHeader, "p2")
      return try await stage.picture(
        ofWindowWith: [
          card(
            "Zoom this pane", body: [MapMarkdown.text("Double-click the header to fill the tab.")],
            from: "tips on laptop"
          ) {
            $0.setBeside(header)
            $0.emphasis = .ring
          }
        ], targets: [header],
        croppedTo: CGRect(x: 380, y: 0, width: 900, height: 260))
    },
    MapScreen(
      id: "attention.card-on-row", group: "Where cards go", title: "Pointing at an agent's row",
      when: "A plugin's card is about an agent in the list, which may be in another tab.",
      sources: cardFiles
    ) { stage in
      let row = target(.sidebarRow, "p6")
      return try await stage.picture(
        ofWindowWith: [
          card(
            "badger finished", tone: .success,
            body: [MapMarkdown.text("The shell startup is **140 ms** faster.")],
            from: "digest on laptop"
          ) {
            $0.setBeside(row, .right)
            $0.emphasis = .ring
          }
        ], targets: [row],
        croppedTo: CGRect(x: 0, y: 160, width: 640, height: 320))
    },
    MapScreen(
      id: "attention.card-on-tab", group: "Where cards go", title: "Pointing at a tab",
      when: "A plugin's card is about a whole tab.",
      sources: cardFiles
    ) { stage in
      let tab = target(.tab, tab: "t2")
      return try await stage.picture(
        ofWindowWith: [
          card(
            "Nothing here needs you", body: [MapMarkdown.text("badger is done and finch is idle.")],
            from: "digest on laptop"
          ) {
            $0.setBeside(tab, .right)
            $0.emphasis = .ring
          }
        ], targets: [tab],
        croppedTo: CGRect(x: 0, y: 160, width: 640, height: 320))
    },
    MapScreen(
      id: "attention.ring-only", group: "Where cards go", title: "A ring with no card",
      when: "A plugin marks a pane without saying anything about it.",
      sources: cardFiles
    ) { stage in
      let builder = target(.paneBody, "p2")
      return try await stage.picture(
        ofWindowWith: [
          card("") {
            $0.clearContent()
            $0.setBeside(builder)
            $0.emphasis = .ring
          }
        ], targets: [builder],
        croppedTo: CGRect(x: 660, y: 0, width: 620, height: 520))
    },
    MapScreen(
      id: "attention.cards-in-pane", group: "Where cards go", title: "Inside a pane's corner",
      when: "A plugin keeps a small card in the corner of the pane it is about.",
      sources: cardFiles
    ) { stage in
      let lead = target(.pane, "p1")
      return try await stage.picture(
        ofWindowWith: [
          card(
            "Budget", body: [MapMarkdown.text("$3.10 of $5.00 used today")],
            from: "budget on laptop"
          ) {
            $0.setInside(.bottomRight, of: lead.id)
          }
        ], targets: [lead],
        croppedTo: CGRect(x: 180, y: 480, width: 640, height: 320))
    },
    MapScreen(
      id: "attention.cards-stacked", group: "Where cards go", title: "Several in one corner",
      when: "More cards share a corner than may cover the window, so the older ones fold.",
      sources: cardFiles, leadsTo: ["attention.cards-stack-open"]
    ) { stage in
      try await stage.picture(
        ofWindowWith: stackedCards, croppedTo: CGRect(x: 660, y: 0, width: 620, height: 480))
    },
    MapScreen(
      id: "attention.cards-stack-open", group: "Where cards go", title: "A folded corner, opened",
      when: "You press Show under a folded corner to see all of its cards.",
      sources: cardFiles, leadsTo: ["attention.cards-stacked"]
    ) { stage in
      try await stage.picture(
        ofWindowWith: stackedCards, croppedTo: CGRect(x: 660, y: 0, width: 620, height: 520)
      ) { host in
        if let stack = host.lastLayout?.folds.first?.stack { host.toggle(stack: stack) }
      }
    },
    MapScreen(
      id: "attention.cards-and-message", group: "Where cards go", title: "Cards below a message",
      when: "A message for you arrives in a corner where a plugin's card already stands.",
      sources: cardFiles + ["Sources/ZenoMac/Banners.swift"]
    ) { stage in
      let message = Zeno_Banner.with {
        $0.daemonID = MapScene.laptop
        $0.group = "release"
        $0.seq = 9
        $0.author = "heron"
        $0.atMs = mapTimeMs(14, 30, 44)
        $0.body = [MapMarkdown.text("The release build is green.")]
        $0.replyable = true
      }
      return try await stage.picture(
        ofWindowWith: Array(stackedCards.prefix(1)), banners: [message],
        croppedTo: CGRect(x: 660, y: 0, width: 620, height: 360))
    },
    MapScreen(
      id: "attention.card-at-message", group: "Where cards go", title: "Pointing at a message",
      when: "A plugin, or the tour, points at a message that is waiting for you.",
      sources: cardFiles + ["Sources/ZenoMac/Banners.swift"],
      leadsTo: ["setup.tour-answer"]
    ) { stage in
      let asked = Zeno_Banner.with {
        $0.daemonID = MapScene.laptop
        $0.group = "release"
        $0.seq = 9
        $0.author = "heron"
        $0.atMs = mapTimeMs(14, 30, 44)
        $0.body = [MapMarkdown.text("The release build is green. Shall I tag it?")]
        $0.answers = ["Tag it", "Wait for the docs"]
        $0.replyable = true
      }
      let message = Zeno_OverlayTarget.with {
        ($0.id, $0.role, $0.daemonID) = ("message", .message, asked.daemonID)
        ($0.group, $0.number) = (asked.group, asked.seq)
      }
      return try await stage.picture(
        ofWindowWith: [
          card(
            "The docs are not in yet", tone: .warning,
            body: [MapMarkdown.text("otter is still writing the release notes.")],
            from: "release on laptop"
          ) {
            $0.setBeside(message)
            $0.emphasis = .ring
          }
        ], targets: [message], banners: [asked],
        croppedTo: CGRect(x: 560, y: 0, width: 720, height: 420))
    },
    MapScreen(
      id: "attention.link-preview", group: "Link previews", title: "Pointing at a link",
      when: "You rest the pointer on a commit in a terminal and a plugin knows what it is.",
      sources: cardFiles + ["Sources/ZenoMac/Overlays/LinkMatchTracker.swift"],
      leadsTo: ["attention.link-pinned"]
    ) { stage in
      try await stage.linkCard(pinned: nil)
    },
    MapScreen(
      id: "attention.link-pinned", group: "Link previews", title: "A link's card, pinned",
      when: "You click the link. Its card stays and offers to open it.",
      sources: cardFiles + ["Sources/ZenoMac/Overlays/LinkMatchTracker.swift"]
    ) { stage in
      try await stage.linkCard(pinned: "Open")
    },
  ]

  private static let stackedCards: [Zeno_OverlayCardView] = [
    ("Deploy finished", "Version 2.4.0 is live on staging.", Zeno_OverlayCardTone.success),
    ("Disk almost full", "92% of `/Volumes/work` is used.", .warning),
    ("Review requested", "lynx asks for a look at the cart API.", .info),
    ("Nightly passed", "214 tests in 6 minutes.", .success),
    ("Certificate expires", "`staging.example.com` has 9 days left.", .warning),
  ].enumerated().map { index, said in
    card(said.0, tone: said.2, body: [MapMarkdown.text(said.1)], id: "c\(index)") {
      $0.sequence = UInt64(9 - index)
    }
  }

  @MainActor
  private static func write(in host: OverlayHost) {
    guard let draft = host.draftFor("c1") else { return }
    draft.toggle("0")
    draft.text = "Use the one on staging, and set a one hour expiry."
  }
}

extension MapStage {
  fileprivate func linkCard(pinned: String?) async throws -> NSBitmapImageRep {
    let commit = Zeno_OverlayTarget.with {
      $0.id = "link"
      $0.role = .terminalMatch
      $0.matchHandle = "h1"
    }
    let preview = card(
      "fix(mac): match header cursors to presses",
      body: [
        MapMarkdown.text("Two days ago, 3 files changed. Part of [#412](https://example.com).")
      ],
      from: "commits on laptop"
    ) {
      $0.setBeside(commit)
      $0.layer = pinned == nil ? .hover : .pinnedLink
    }
    let shell = try await window(
      .busy.sized(1100, 760),
      over: MapOverlays(
        targets: [commit], cards: [preview],
        link: MapLink(
          pane: MapScene.key("p1"), line: 15, columns: 0..<9, pinnedButton: pinned)))
    return try await picture(of: "c1", in: shell, marginPt: 60)
  }
}

extension OverlayHost {
  /// What the publisher said of the answer this card sent last.
  fileprivate func answer(
    _ card: String, _ state: Zeno_OverlaySubmissionState, _ reason: String
  ) {
    receive(
      .with {
        $0.card = card
        $0.generation = 1
        $0.submission = draftFor(card)?.submission ?? ""
        $0.state = state
        $0.reason = reason
      })
  }
}
