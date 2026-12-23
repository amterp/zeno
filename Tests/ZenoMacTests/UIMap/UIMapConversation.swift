import AppKit
import ZenoRenderer

@testable import ZenoMac

/// A group's conversation, as the core would send it.
@MainActor
struct MapConversation {
  var daemon = MapScene.laptop
  var group = "release"
  var header = Zeno_ConversationHeader()
  var rows: [Zeno_ConversationRow] = []
  var members: [Zeno_ConversationMember] = []
  var draft = Zeno_MessageBoxDraft()
  var sent: Zeno_PostOutcome?
  var hasEarlier = false
  var isLoading = false
  var failed = ""

  /// Where each agent of `MapScene.busy` is.
  static let panes: [String: PaneKey] = [
    "otter": MapScene.key("p1"), "heron": MapScene.key("p2"), "lynx": MapScene.key("p3"),
    "badger": MapScene.key("p6"), "finch": MapScene.key("p7"),
    "kestrel": MapScene.key("p1", on: MapScene.devenv),
  ]

  init(
    _ group: String = "release", rows: [Zeno_ConversationRow] = [],
    members: [Zeno_ConversationMember] = ["otter", "heron", "lynx"].map { member($0) } + [you],
    _ change: (inout MapConversation) -> Void = { _ in }
  ) {
    self.group = group
    self.rows = rows
    self.members = members
    header.group = group
    header.title = group
    header.members = UInt32(members.count)
    header.membersKnown = true
    header.againstLabel = "When idle"
    header.againstHelp = "Reach each agent once it is idle"
    change(&self)
  }

  // MARK: Rows

  static func day(_ daysAgo: Int = 0) -> Zeno_ConversationRow {
    .with { $0.divider = mapDay(daysAgo: daysAgo) }
  }

  static func changes(_ text: String, at atMs: UInt64) -> Zeno_ConversationRow {
    .with {
      $0.changes.text = text
      $0.changes.atMs = atMs
    }
  }

  static func fold(_ count: UInt32, from: UInt64, to: UInt64) -> Zeno_ConversationRow {
    .with {
      $0.fold.first = from
      $0.fold.count = count
      $0.fold.fromMs = from
      $0.fold.toMs = to
    }
  }

  static let unread = Zeno_ConversationRow.with { $0.unread = true }

  /// A message by an agent, by `you` or by `Zeno`, to those named; `you` among them is the person.
  static func message(
    _ author: String, to: [String] = [], at atMs: UInt64, _ body: Zeno_MarkdownBlock...,
    change: (inout Zeno_ConversationMessage) -> Void = { _ in }
  ) -> Zeno_ConversationRow {
    var message = Zeno_ConversationMessage()
    message.seq = atMs
    message.atMs = atMs
    message.author = author
    message.authorName = author
    if let pane = panes[author] {
      message.authorDaemonID = pane.daemon
      message.authorPaneID = pane.pane
    }
    message.to = to
    message.toYou = to.contains("you")
    message.byYou = author == "you"
    message.fromZeno = author == "Zeno"
    message.replyable = !message.byYou && !message.fromZeno
    message.body = body
    change(&message)
    return .with { $0.message = message }
  }

  // MARK: Members

  static let you = Zeno_ConversationMember.with {
    $0.name = "@human"
    $0.shown = "you"
    $0.liveness = .human
    $0.you = true
  }

  static func member(
    _ name: String, _ liveness: Zeno_ConversationMember.Liveness = .alive,
    unreadFrom: String = "", because why: String = ""
  ) -> Zeno_ConversationMember {
    .with {
      $0.name = name
      $0.shown = name
      $0.liveness = liveness
      if liveness == .alive, let pane = panes[name] {
        $0.daemonID = pane.daemon
        $0.paneID = pane.pane
      }
      if !why.isEmpty {
        $0.unreadFirst = 12
        $0.unreadFrom = unreadFrom
        $0.unreadWhy = why
      }
    }
  }

  // MARK: The message box

  static func recipient(_ name: String) -> Zeno_Recipient {
    .with {
      $0.name = name
      $0.shown = name
    }
  }

  mutating func write(_ text: String, to: [String] = []) {
    draft.text = text
    draft.cursor = UInt32(text.unicodeScalars.count)
    draft.to = to.map(Self.recipient)
    draft.sendable = !text.isEmpty || !draft.pickedAnswer.isEmpty
  }

  mutating func finish(_ state: Zeno_PostOutcome.State, _ said: String = "", heard: Bool = true) {
    sent = .with {
      $0.state = state
      $0.said = said
      $0.heard = heard
      $0.body = draft.text
    }
  }

  // MARK: Showing it

  func apply(to host: ConversationHost, scene: MapScene) {
    host.take(bindings: [
      mapSendChord,
      Core.Binding(
        action: "close_conversation", key: "Escape", modifiers: [], inTextField: true),
    ])
    host.thread.apply(changed)
    host.members.apply(membersChanged, agents: scene.agents, roster: scene.roster)
    host.box.apply(boxChanged)
  }

  private var changed: Zeno_ConversationChanged {
    .with {
      $0.daemonID = daemon
      $0.group = group
      $0.header = header
      $0.rows = rows
      $0.earlier = hasEarlier
      $0.loading = isLoading
      $0.failed = failed
    }
  }

  private var membersChanged: Zeno_ConversationMembersChanged {
    .with {
      $0.daemonID = daemon
      $0.group = group
      $0.members = members
    }
  }

  private var boxChanged: Zeno_MessageBoxChanged {
    .with {
      $0.daemonID = daemon
      $0.group = group
      $0.draft = draft
      if let sent { $0.sent = sent }
    }
  }
}

extension MapStage {
  /// A picture of a conversation's pane on its own, without the pane's header.
  func picture(of conversation: MapConversation, sizePt: CGSize = CGSize(width: 900, height: 640))
    async throws -> NSBitmapImageRep
  {
    PaneLookBoard.shared.refresh()
    let pane = ConversationPaneView(
      group: ConversationGroup(daemon: conversation.daemon, group: conversation.group),
      requests: .core(window: { "" }))
    pane.frame = NSRect(origin: .zero, size: sizePt)
    let window = bareWindow(sizePt: sizePt)
    window.backgroundColor = theme.palette.background
    window.contentView = pane
    settle(window)
    conversation.apply(to: pane.host, scene: .busy)
    try await turn(milliseconds: 500)
    return try await picture(of: window)
  }

  /// A picture of the members column, with the edge of the thread beside it.
  func picture(ofMembersIn conversation: MapConversation) async throws -> NSBitmapImageRep {
    try await crop(picture(of: conversation), to: CGRect(x: 540, y: 0, width: 360, height: 440))
  }

  /// A picture of the message box, with the end of the thread above it.
  func picture(ofBoxIn conversation: MapConversation) async throws -> NSBitmapImageRep {
    let sizePt = CGSize(width: 520, height: 460)
    let whole = try await picture(of: conversation, sizePt: sizePt)
    let heightPt: CGFloat = 330
    return try crop(
      whole, to: CGRect(x: 0, y: sizePt.height - heightPt, width: sizePt.width, height: heightPt))
  }

  /// A window with a conversation in a pane beside two of its members.
  func picture(ofWindowWith conversation: MapConversation) async throws -> NSBitmapImageRep {
    PaneLookBoard.shared.refresh()
    let pane = MapScene.key("p9")
    let group = ConversationGroup(daemon: conversation.daemon, group: conversation.group)
    var scene = MapScene.busy
    let first = scene.roster.tabs[0]
    let shown = Roster.Pane(
      key: pane, place: 5, tabPress: 1, press: 5, label: conversation.group, onScreen: true,
      callsign: "raven", besideCallsign: conversation.group, conversationBody: group)
    scene.roster = Roster(
      tabs: [
        Roster.Tab(
          id: first.id, daemons: first.daemons, place: 1, press: 1, label: first.label,
          onScreen: true, panes: first.panes + [shown])
      ] + scene.roster.tabs.dropFirst(), machines: scene.roster.machines, numbering: .tabs)
    let tree = PaneTree.split(
      axis: .columns, ratio: 0.64,
      first: .pane(
        PaneTree.Leaf(
          daemon: pane.daemon, paneID: pane.pane, linkSocketPath: nil, conversation: group)),
      second: .split(
        axis: .rows, ratio: 0.5, first: MapScene.leaf(MapScene.key("p1")),
        second: MapScene.leaf(MapScene.key("p2"))))
    scene.contents = MapScene.contents(tree, keyboard: pane)
    let shell = window(scene)
    guard
      let content = shell.window.contentView?.descendants(ConversationPaneView.self).first
    else { throw MapMissing(what: "the conversation") }
    conversation.apply(to: content.host, scene: scene)
    try await turn(milliseconds: 500)
    return try await picture(of: shell.window)
  }
}
