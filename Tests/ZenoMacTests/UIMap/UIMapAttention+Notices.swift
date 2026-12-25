import AppKit
import SwiftUI
import ZenoRenderer

@testable import ZenoMac

private let noticeFiles = ["Sources/ZenoMac/OpenUrlNotice.swift"]

extension MapStage {
  /// A window saying it opened links in the browser, one after another.
  fileprivate func window(opening links: [(origin: String, source: String)]) -> ZenoWindow {
    // The notice takes its colors from the appearance current while it is made.
    var made: ZenoWindow?
    theme.appearance.performAsCurrentDrawingAppearance {
      made = window(.busy.sized(1000, 640))
    }
    let shell = made!
    // Held as for a window behind another, since a notice on screen takes itself down.
    for link in links {
      shell.openUrlNotice.show(origin: link.origin, source: link.source, windowVisible: false)
    }
    settle(shell.window)
    return shell
  }
}

extension MapScreen {
  static let noticeScreens: [MapScreen] = [
    MapScreen(
      id: "attention.link-opened-in-window", group: "Links opened for you",
      title: "Where the notice sits",
      when: "A program in a pane opens a web page in your browser.",
      sources: noticeFiles, leadsTo: ["attention.link-opened"]
    ) { stage in
      try await stage.picture(
        of: stage.window(opening: [("https://example.com", "otter")]).window)
    },
    MapScreen(
      id: "attention.link-opened", group: "Links opened for you", title: "A link opened",
      when: "A program opens a web page. The notice says which site and which pane, for 6 seconds.",
      sources: noticeFiles, leadsTo: ["attention.link-opened-again"]
    ) { stage in
      let shell = stage.window(opening: [("https://example.com", "otter")])
      return try await stage.picture(of: shell.openUrlNotice, marginPt: 40)
    },
    MapScreen(
      id: "attention.link-opened-again", group: "Links opened for you",
      title: "Several links opened",
      when: "A program opens three pages in a row. The last is named and the others are counted.",
      sources: noticeFiles
    ) { stage in
      let shell = stage.window(opening: [
        ("https://example.com", "otter"), ("https://docs.example.com", "otter"),
        ("http://localhost:5173", "heron@devenv"),
      ])
      return try await stage.picture(of: shell.openUrlNotice, marginPt: 40)
    },
    MapScreen(
      id: "attention.link-opened-long", group: "Links opened for you",
      title: "A long address and pane name",
      when: "A pane with a long name opens a page on a site with a long address.",
      sources: noticeFiles
    ) { stage in
      let shell = stage.window(opening: [
        (
          "https://preview-4821-fix-checkout-totals.europe-west.deployments.example.com:8443",
          "review the cart API before the release"
        )
      ])
      return try await stage.picture(of: shell.openUrlNotice, marginPt: 40)
    },
    MapScreen(
      id: "attention.native-notifications", group: "macOS notifications",
      title: "Every notification macOS shows",
      when: "Zeno is behind another app, or the pane is out of sight, when an agent needs you. "
        + "macOS draws these in its own banner. Only the words here are Zeno's.",
      sources: ["Sources/ZenoMac/Notifications.swift"],
      leadsTo: ["attention.banner-short"]
    ) { stage in
      try await stage.picture(of: NativeNotifications(), widthPt: 760)
    },
  ]
}

/// The words of each notification, laid out plainly: macOS draws the banner itself.
private struct NativeNotifications: View {
  private struct Said: Identifiable {
    let id: String
    let title: String
    var subtitle = ""
    let body: String
  }

  private static let all: [Said] = [
    pane("An agent is blocked", "blocked", about: "otter · atlas · claude", "Fix checkout totals"),
    pane("An agent is stuck", "stuck", about: "heron · Release build"),
    pane("An agent finished", "done", about: "lynx · atlas · claude", "Review the cart API"),
    pane("A command finished", "done", about: "moth · atlas · zsh", "npm run build"),
    pane("A command failed", "done", about: "moth · atlas · zsh", "npm run build", failed: true),
    pane(
      "A program notified you", "notified", about: "moth · atlas · zsh",
      note: ("Backup", "Copied 18,204 files in 4 minutes")),
    pane("A program notified you, with no words", "notified", about: "moth · atlas · zsh"),
    message("One message for you", in: "release", 1, from: ["heron"]),
    message("Several messages for you", in: "release", 4, from: ["heron", "lynx"]),
    message(
      "Zeno has something to say", in: "human+otter", 1, from: ["@zeno"],
      said: "otter closed; its helper robin is still running, and closes once it is idle."),
  ]

  private static func pane(
    _ kind: String, _ state: String, about label: String, _ subtitle: String = "",
    note: (title: String, body: String) = ("", ""), failed: Bool = false
  ) -> Said {
    Said(
      id: kind, title: PaneNotification.title(label: label, paneID: "p1"),
      subtitle: PaneNotification.subtitle(
        state: state, subtitle: subtitle, noteTitle: note.title),
      body: PaneNotification.body(state: state, noteBody: note.body, failed: failed))
  }

  private static func message(
    _ kind: String, in group: String, _ count: UInt64, from: [String], said: String = ""
  ) -> Said {
    Said(
      id: kind, title: MessageNotification.title(group: group),
      body: MessageNotification.body(count: count, from: from, said: said))
  }

  var body: some View {
    Grid(alignment: .topLeading, horizontalSpacing: 24, verticalSpacing: 14) {
      ForEach(Self.all) { said in
        GridRow {
          Text(said.id).foregroundStyle(.secondary).frame(width: 260, alignment: .leading)
            .padding(.top, 10)
          VStack(alignment: .leading, spacing: 2) {
            Text(said.title).bold()
            if !said.subtitle.isEmpty { Text(said.subtitle).fontWeight(.medium) }
            Text(said.body).fixedSize(horizontal: false, vertical: true)
          }
          .padding(10)
          .frame(maxWidth: .infinity, alignment: .leading)
          .background(RoundedRectangle(cornerRadius: 12).fill(.quaternary))
        }
      }
    }
    .foregroundStyle(.primary)
  }
}
