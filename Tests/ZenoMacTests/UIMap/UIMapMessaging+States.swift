import AppKit
import ZenoRenderer

@testable import ZenoMac

private let threadFiles = ["Sources/ZenoMac/Conversation.swift"]
private let answerSources = threadFiles + ["Sources/ZenoMac/AnswerButtons.swift"]
private let boxSources = threadFiles + ["Sources/ZenoMac/MessageBox.swift"]
private typealias Talk = MapConversation

private let text = MapMarkdown.text

@MainActor private func question(
  _ author: String = "lynx", to: [String] = ["you"],
  _ change: @escaping (inout Zeno_ConversationMessage) -> Void
) -> Zeno_ConversationRow {
  Talk.message(
    author, to: to, at: mapTimeMs(14, 21),
    text("`submitOrder` retries forever when the payment service is down. What should it do?")
  ) {
    $0.answers = ["Stop after five tries", "Stop after a minute", "Leave it, and open an issue"]
    $0.recommended = 0
    change(&$0)
  }
}

private let questionSize = CGSize(width: 900, height: 520)

extension MapScreen {
  static let questionScreens: [MapScreen] = [
    MapScreen(
      id: "messaging.question", group: "Questions", title: "A question for you",
      when: "An agent asks you something and offers answers.",
      sources: answerSources, leadsTo: ["messaging.question-picked"]
    ) { stage in
      try await stage.picture(
        of: Talk(rows: [Talk.day(), question { $0.answerable = true }]) {
          $0.write("", to: ["lynx"])
        }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.question-picked", group: "Questions", title: "An answer picked",
      when: "You click an answer. It goes into the message box, where you can add a note.",
      sources: answerSources, leadsTo: ["messaging.question-answered"]
    ) { stage in
      try await stage.picture(
        of: Talk(rows: [Talk.day(), question { $0.answerable = true }]) {
          $0.draft.pickedQuestion = mapTimeMs(14, 21)
          $0.draft.pickedAnswer = "Stop after a minute"
          $0.write("Log it when it gives up.", to: ["lynx"])
        }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.question-answered", group: "Questions", title: "Answered",
      when: "Somebody has answered the question, with one of its answers or in their own words.",
      sources: answerSources
    ) { stage in
      try await stage.picture(
        of: Talk(rows: [
          Talk.day(),
          question {
            $0.answeredBy = "you"
            $0.answeredWith = "Stop after a minute"
          },
          Talk.message(
            "you", to: ["lynx"], at: mapTimeMs(14, 25),
            text("Answer: Stop after a minute"), text("Log it when it gives up.")
          ) { $0.said = "woke lynx" },
          Talk.message(
            "heron", to: ["you"], at: mapTimeMs(14, 30), text("Which version number is this?")
          ) {
            $0.answers = ["2.4.0", "3.0.0"]
            $0.answeredBy = "you"
            $0.answeredInWords = true
          },
          Talk.message(
            "you", to: ["heron"], at: mapTimeMs(14, 31),
            text("Answer: Call it 2.4.0-rc1 until the docs are in.")
          ) { $0.said = "woke heron" },
        ]), sizePt: CGSize(width: 900, height: 700))
    },
    MapScreen(
      id: "messaging.question-for-another", group: "Questions",
      title: "A question for somebody else",
      when: "One agent asks another. You see what was offered and cannot pick.",
      sources: answerSources
    ) { stage in
      try await stage.picture(
        of: Talk(rows: [Talk.day(), question("heron", to: ["otter"]) { _ in }]),
        sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.question-narrow", group: "Questions", title: "In a narrow pane",
      when: "An agent asks you something in a conversation about as wide as the agent list.",
      sources: answerSources, leadsTo: ["messaging.question"]
    ) { stage in
      try await stage.picture(
        of: Talk(rows: [Talk.day(), question { $0.answerable = true }]) {
          $0.write("", to: ["lynx"])
        }, sizePt: CGSize(width: 300, height: 560))
    },
  ]

  static let memberScreens: [MapScreen] = [
    MapScreen(
      id: "messaging.members", group: "Members", title: "What each member is doing",
      when:
        "You look at the members column. Each agent shows its state and the keys that reach it.",
      sources: threadFiles, leadsTo: ["messaging.held-up"]
    ) { stage in
      try await stage.picture(
        ofMembersIn: Talk(
          members: ["badger", "finch", "heron", "kestrel", "lynx", "otter"].map { Talk.member($0) }
            + [Talk.you]))
    },
    MapScreen(
      id: "messaging.held-up", group: "Members", title: "A group held up",
      when: "Members have not read what was posted. The column says why for each.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: Talk(
          rows: [
            Talk.day(),
            Talk.message(
              "otter", to: ["heron", "lynx", "badger"], at: mapTimeMs(13, 45),
              text("Please confirm that your part is done, so that I can finish the notes.")),
          ],
          members: [
            Talk.member(
              "badger", unreadFrom: "otter",
              because: "a wake for it is held because its prompt holds something typed and not sent"
            ),
            Talk.member(
              "heron", unreadFrom: "otter",
              because:
                "it is at work, and the post waits for it to be idle; one with --now reaches "
                + "it at work"),
            Talk.member(
              "lynx", unreadFrom: "otter",
              because: "it is at a dialog, waiting for somebody to answer it"),
            Talk.member("otter"), Talk.you,
          ]), sizePt: CGSize(width: 900, height: 760))
    },
    MapScreen(
      id: "messaging.members-gone", group: "Members", title: "Members who cannot answer",
      when:
        "One member's pane has closed, one is on a machine out of reach, and one is not in a pane.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        ofMembersIn: Talk(
          members: [
            Talk.member("dashboard"),
            Talk.member(
              "kestrel", .unreachable, unreadFrom: "otter",
              because: "its machine cannot be reached, and this was the last message it held unread"
            ),
            Talk.member("otter"),
            Talk.member(
              "robin", .gone, unreadFrom: "otter", because: "no agent is in its pane any more"),
            Talk.you,
          ]))
    },
  ]

  static let groupStateScreens: [MapScreen] = [
    MapScreen(
      id: "messaging.paused", group: "A group that is not working", title: "Paused",
      when: "You press Pause so that posts wake nobody for now.",
      sources: threadFiles, leadsTo: ["messaging.group"]
    ) { stage in
      try await stage.picture(of: calm { $0.header.paused = true }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.other-machine", group: "A group that is not working",
      title: "Kept on another machine",
      when: "An agent on another machine made the group, so that machine keeps its messages.",
      sources: threadFiles, leadsTo: ["messaging.unreachable"]
    ) { stage in
      try await stage.picture(of: calm { $0.header.keeper = "devenv" }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.unreachable", group: "A group that is not working",
      title: "Its machine cannot be reached",
      when: "The machine that keeps the group is off or out of reach.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: calm {
          $0.header.keeper = "devenv"
          $0.header.behind = "devenv"
        }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.not-fetched", group: "A group that is not working",
      title: "Messages could not be fetched",
      when: "You open a group and the program that keeps its messages does not answer.",
      sources: threadFiles, leadsTo: ["messaging.group"]
    ) { stage in
      try await stage.picture(
        of: Talk(members: []) {
          $0.header.membersKnown = false
          $0.failed =
            "The group's messages could not be fetched: \(MapSendFailure.unanswered). "
            + "Zeno keeps asking."
        }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.deleted", group: "A group that is not working", title: "Deleted or left",
      when: "Somebody deletes the group, or you leave it, while its conversation is open.",
      sources: threadFiles
    ) { stage in
      try await stage.picture(
        of: calm {
          $0.failed = "release was deleted or you left it, so nothing more arrives here."
        }, sizePt: questionSize)
    },
    MapScreen(
      id: "messaging.unavailable", group: "A group that is not working", title: "Unavailable",
      when: "Zeno reopens a conversation's pane and no machine it knows has the group.",
      sources: threadFiles
    ) { stage in
      let pane = ConversationPaneView(
        group: ConversationGroup(daemon: "", group: "release"), requests: .core(window: { "" }))
      return try await stage.picture(ofLoose: pane, sizePt: CGSize(width: 620, height: 320))
    },
  ]

  static let messageBoxScreens: [MapScreen] = [
    MapScreen(
      id: "messaging.box-empty", group: "The message box", title: "Empty, to nobody in particular",
      when: "You open a group where nobody has written to you.",
      sources: boxSources, leadsTo: ["messaging.box-draft"]
    ) { stage in
      try await stage.picture(ofBoxIn: calm())
    },
    MapScreen(
      id: "messaging.box-draft", group: "The message box", title: "A draft",
      when: "You write a message to two of the members.",
      sources: boxSources, leadsTo: ["messaging.box-sending"]
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("Hold the release until the docs are in.", to: ["heron", "otter"])
        })
    },
    MapScreen(
      id: "messaging.box-names", group: "The message box", title: "Completing a name",
      when: "You type @ and the start of a name. Tab takes the highlighted one.",
      sources: boxSources, leadsTo: ["messaging.box-draft"]
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("@")
          $0.draft.completions = ["heron", "lynx", "otter"].map(Talk.recipient)
        })
    },
    MapScreen(
      id: "messaging.box-when-idle", group: "The message box", title: "Held until they are idle",
      when: "You tick When idle, so your message does not interrupt an agent at work.",
      sources: boxSources
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("No rush: rename the branch when you are done.", to: ["heron"])
          $0.draft.againstDelivery = true
        })
    },
    MapScreen(
      id: "messaging.box-answer-hint", group: "The message box", title: "A question waits",
      when: "Your keyboard is in the box while a question waits. Tab moves to its answers.",
      sources: boxSources, leadsTo: ["messaging.question"]
    ) { stage in
      try await stage.picture(
        ofBoxIn: Talk(rows: [question { $0.answerable = true }]) { $0.write("", to: ["lynx"]) })
    },
    MapScreen(
      id: "messaging.box-sending", group: "The message box", title: "Sending",
      when: "You send a message and the group's machine has not answered yet.",
      sources: boxSources,
      leadsTo: ["messaging.box-sent", "messaging.box-refused", "messaging.box-unknown"]
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("Hold the release until the docs are in.", to: ["heron"])
          $0.draft.sendable = false
          $0.finish(.pending)
        })
    },
    MapScreen(
      id: "messaging.box-sent", group: "The message box", title: "Sent",
      when: "Your message arrived. The line says who was woken for it.",
      sources: boxSources
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("", to: ["heron"])
          $0.finish(.posted, "woke heron; will ring lynx")
        })
    },
    MapScreen(
      id: "messaging.box-nobody-heard", group: "The message box", title: "Sent, but nobody heard",
      when: "You write to a member whose agent is no longer running.",
      sources: boxSources
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("", to: ["robin"])
          $0.finish(.posted, "nobody live heard it", heard: false)
        })
    },
    MapScreen(
      id: "messaging.box-refused", group: "The message box", title: "Not sent",
      when: "You send to a group on a machine that is not connected. Your words stay in the box.",
      sources: boxSources, leadsTo: ["messaging.box-sending"]
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("Hold the release until the docs are in.", to: ["heron"])
          $0.finish(.refused, MapSendFailure.refused)
        })
    },
    MapScreen(
      id: "messaging.box-unknown", group: "The message box", title: "Perhaps sent",
      when: "You send a message and no answer comes, so Zeno cannot say whether it arrived.",
      sources: boxSources
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write("Hold the release until the docs are in.", to: ["heron"])
          $0.finish(.unknown, MapSendFailure.unknown)
        })
    },
    MapScreen(
      id: "messaging.box-long", group: "The message box", title: "A long draft",
      when: "You write more lines than the box shows. It scrolls and does not grow.",
      sources: boxSources
    ) { stage in
      try await stage.picture(
        ofBoxIn: calm {
          $0.write(
            "Before you tag it:\n\n1. merge fix-totals\n2. run the slow tests\n3. update the notes\n"
              + "4. ask lynx to look at the retry limit\n5. then tag 2.4.0", to: ["heron"])
        })
    },
  ]
}

/// A group in which nothing waits for anybody.
@MainActor private func calm(_ change: (inout MapConversation) -> Void = { _ in })
  -> MapConversation
{
  Talk(
    rows: [
      Talk.day(),
      Talk.message(
        "heron", to: ["otter"], at: mapTimeMs(9, 14), text("The release build is green.")),
      Talk.message(
        "otter", to: ["heron"], at: mapTimeMs(9, 16), text("Thanks. I will finish the notes.")),
    ], change)
}
