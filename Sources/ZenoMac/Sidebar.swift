import AppKit

/// Every pane every attached daemon holds, as the core listed them.
///
/// The shell's mirror of `RosterChanged`, translated once here the way `WindowContents`
/// mirrors the view. Order and labels arrive decided: a shell that sorted or named for
/// itself would be a second place those answers live.
public struct Roster: Equatable {
  public struct Pane: Equatable {
    public let key: PaneKey

    /// Where this pane sits in the window's whole pane order, counting from one.
    public let place: Int

    /// The press that names this pane's tab, or 0 when none does - which is every pane in a
    /// window of one tab, where one press names a pane and no press names a tab.
    public let tabPress: Int

    /// The press that names this pane: inside its tab, or down the whole window when the window
    /// holds one tab. 0 when none does.
    ///
    /// With `tabPress`, the presses that reach this pane in the order a hand makes them, and
    /// what the row draws. Distinct from `place` above, which is where the row sits whether or
    /// not anything gets you there.
    ///
    /// Both 0 means nothing reaches this pane, and there is no half-reachable state: a pane
    /// past the ninth in its tab carries neither press rather than a tab press that would land
    /// on another tab.
    public let press: Int

    /// What to call this pane to somebody who did not open it.
    public let label: String

    /// What its agent is working on, when the core decided that was worth a line. Empty for
    /// most panes, which is what keeps a list of fifteen readable at a glance.
    public let subtitle: String

    /// The name somebody gave this pane, empty when nobody has. What a rename starts from.
    public let givenName: String

    /// Whether a region is showing it right now.
    public let onScreen: Bool

    /// Whether its daemon can compact its agent. What Compact Agent greys itself out on.
    public let compactable: Bool

    /// Whether its daemon can clear its agent. What Clear Context greys itself out on.
    public let clearable: Bool

    /// The harness its daemon detected in it (`claude`), empty for a pane running no agent. What
    /// closing the pane asks on: the same fact the row's label draws its harness from.
    public let agent: String

    /// What its daemon would run to resume its agent's session, for a person to read; empty
    /// when it cannot be restarted. What Restart Agent greys itself out on.
    public let resumesAs: String

    /// Whether nothing about it is raised for the person. What Quiet Pane is checked by.
    public let quiet: Bool

    /// Its callsign (`otter`), named since or not; empty on a daemon from before callsigns.
    /// Drawn in a style of its own at the front of the row.
    public let callsign: String

    /// What the row draws after `callsign`: the given name, the title of its type, or the directory
    /// and harness. The core takes the callsign out of `label` for it, so the callsign is drawn
    /// once.
    public let besideCallsign: String

    /// The directory the pane is in, whole, as its daemon reports it; empty when it has none.
    /// Apart from `label`, which names a renamed pane by its name and says nothing of where it is.
    public let directory: String

    /// The home directory on its machine, which its paths show as `~`; empty when its daemon has
    /// not said.
    public let home: String

    /// The id of the pane that made it as its helper, empty for a pane nobody made (MIP-7, Fencil:
    /// helper-relation-explicit-on-pane).
    public let parent: String

    /// The id of the row it is listed beneath rather than where its tab puts it, as the core
    /// decided: its parent's, for a helper listed under its parent. Empty for most panes.
    public let under: String
    public let helperOrder: UInt32

    /// Whether this window's list lists its helpers under its row, as the core keeps it.
    public let helpersOpen: Bool
    public let canvas: CanvasInfo?
    public let conversationBody: ConversationGroup?

    /// Whether it is drawn by its type, with no program in it.
    public let isRows: Bool

    /// Whether an agent can be running in it. A canvas, a conversation and a pane of rows run
    /// none, so they have no state to show.
    public var holdsAgent: Bool { canvas == nil && conversationBody == nil && !isRows }
    public let floatingMinimized: Bool?
    public let color: String
    public let zoomSelected: Bool
    public let showInSidebar: Bool

    /// Whether its type takes keys before its program does, which is asked before an input method
    /// sees one.
    public let hasTypeKeys: Bool
    public let typeNotice: TypeNotice?

    /// Whether its type can be started again. What shows the two menu items that do it.
    public let typeRestarts: Bool

    /// What its type calls it, empty when it gives it no title.
    public let typeTitle: String

    /// Whether files dropped on it are for its type.
    public let takesDrops: Bool

    public init(
      key: PaneKey, place: Int = 0, tabPress: Int = 0, press: Int = 0, label: String,
      subtitle: String = "", givenName: String = "", onScreen: Bool, compactable: Bool = false,
      clearable: Bool = false, agent: String = "", resumesAs: String = "", quiet: Bool = false,
      callsign: String = "",
      besideCallsign: String? = nil, directory: String = "", home: String = "",
      parent: String = "", under: String = "", helperOrder: UInt32 = 0, helpersOpen: Bool = false,
      canvas: CanvasInfo? = nil,
      conversationBody: ConversationGroup? = nil, isRows: Bool = false, color: String = "",
      floatingMinimized: Bool? = nil, zoomSelected: Bool = false, showInSidebar: Bool = true,
      hasTypeKeys: Bool = false, typeNotice: TypeNotice? = nil, typeRestarts: Bool = false,
      typeTitle: String = "", takesDrops: Bool = false
    ) {
      self.key = key
      self.place = place
      self.tabPress = tabPress
      self.press = press
      self.label = label
      self.subtitle = subtitle
      self.givenName = givenName
      self.onScreen = onScreen
      self.compactable = compactable
      self.clearable = clearable
      self.agent = agent
      self.resumesAs = resumesAs
      self.quiet = quiet
      self.callsign = callsign
      self.besideCallsign = besideCallsign ?? label
      self.directory = directory
      self.home = home
      self.parent = parent
      self.under = under
      self.helperOrder = helperOrder
      self.helpersOpen = helpersOpen
      self.canvas = canvas
      self.conversationBody = conversationBody
      self.isRows = isRows
      self.color = color
      self.floatingMinimized = floatingMinimized
      self.zoomSelected = zoomSelected
      self.showInSidebar = showInSidebar
      self.hasTypeKeys = hasTypeKeys
      self.typeNotice = typeNotice
      self.typeRestarts = typeRestarts
      self.typeTitle = typeTitle
      self.takesDrops = takesDrops
    }
  }

  public struct Tab: Equatable {
    public let folded: Bool
    public let id: String

    /// The machines holding panes in it, in the order their regions sit on screen. One for
    /// every tab until somebody groups two.
    public let daemons: [String]

    /// Where this tab sits in the window's whole tab order, counting from one. The number in
    /// the caption of a tab nobody named.
    public let place: Int

    /// The press that names this tab, or 0 when none does - which is the only tab in a window,
    /// where ⌘N names panes. See `Pane.press`.
    ///
    /// It stays drawn while a press is outstanding, even though ⌘N means something else for
    /// as long as one is. `armed` below is where that is said instead: taking the digit away
    /// is what used to make the numbers move under somebody reading them.
    public let press: Int

    /// Whether the next press names a pane inside this tab.
    ///
    /// At most one tab carries it, and only while a press is outstanding. What the window says in place of moving its numbers - the presses
    /// the next keystroke can make are this tab's panes', and the list draws those as live.
    public let armed: Bool

    /// What to call this tab to somebody who did not open it.
    public let label: String

    /// Whether a region is showing this tab right now. Not the same question as any of its
    /// panes being on screen, since zoom can cover some of them.
    public let onScreen: Bool

    /// The name somebody gave this tab, empty when nobody has. What a rename starts from -
    /// not recoverable from `label`, which may carry the tab's workspace in front of it.
    public let givenName: String

    public let color: String
    public let nestedHelpers: Bool
    public let panes: [Pane]
    public let zoomedPaneIDs: Set<String>
    public let tabTileCount: Int

    public init(
      id: String, daemons: [String] = [], place: Int, press: Int = 0, armed: Bool = false,
      label: String, onScreen: Bool, givenName: String = "", folded: Bool = false,
      color: String = "", nestedHelpers: Bool = false,
      panes: [Pane], zoomedPaneIDs: Set<String> = [], tabTileCount: Int = 0
    ) {
      self.id = id
      self.daemons = daemons
      self.place = place
      self.press = press
      self.armed = armed
      self.label = label
      self.onScreen = onScreen
      self.givenName = givenName
      self.folded = folded
      self.color = color
      self.nestedHelpers = nestedHelpers
      self.panes = panes
      self.zoomedPaneIDs = zoomedPaneIDs
      self.tabTileCount = tabTileCount
    }
  }

  /// One attached machine, for the two states no pane row can carry.
  ///
  /// A machine that is connected and holding panes says it through its panes; what needs
  /// somewhere else to go is a machine that is unreachable and a machine holding nothing at all.
  /// Without a heading per machine over the tabs, the second would vanish from the window
  /// entirely, which is the state kan a_2HpkpfIfq was about.
  public struct Machine: Equatable {
    public let id: String

    /// `connected`, `stale` or `disconnected`.
    public let state: String

    /// How many panes it holds, on screen or not. Zero is the state worth drawing.
    public let panes: Int

    /// What marks its rows, as `#rrggbb`. The core's answer, so every window agrees on it.
    public let color: String

    /// What its last restart cost, in a few words, while that still needs somebody; empty
    /// otherwise. The problem list carries the whole sentence.
    public let restarted: String

    public init(id: String, state: String, panes: Int, color: String = "", restarted: String = "") {
      self.id = id
      self.state = state
      self.panes = panes
      self.color = color
      self.restarted = restarted
    }

    /// Whether this machine has something to say that its panes do not.
    public var worthDrawing: Bool { panes == 0 || state != "connected" || !restarted.isEmpty }
  }

  /// What a press is counting, and so whether one is half-typed.
  ///
  /// Not a second answer to what reaches which row - that is the presses on the row, and this
  /// side reads them rather than working them out. What this adds is the question a row cannot
  /// answer: a first press leaves the window waiting for a second, and three things here need to know it. Panes draw a number over themselves
  /// only then, the window ends the gesture when the modifier comes up, and the list reserves
  /// the room a two-press chord takes.
  ///
  /// *Which* tab was named is `Tab.armed` rather than anything here. It used to be readable off
  /// the rows - it was the tab whose panes held the numbers - and once every pane row carries
  /// its own chord, the rows no longer say it.
  public enum Numbering: Equatable {
    /// Panes, down the whole window. A window holding one tab.
    case panes
    /// Tabs, across the window, with no press outstanding.
    case tabs
    /// The panes inside the tab a press named, half-typed.
    case panesInTab

    /// Whether a chord is half-typed, waiting for the press that names a pane.
    public var isHalfTyped: Bool { self == .panesInTab }
  }

  /// The window's tabs, in the order it walks them.
  public let tabs: [Tab]

  /// The machines behind them.
  public let machines: [Machine]

  public let numbering: Numbering

  /// The tabs no window shows, which hiding a pane makes. Nothing numbers or draws them.
  public let hidden: [Tab]
  public let quickTerminal: Pane?

  /// The panes floating over the window whichever tab it shows, which no tab holds.
  public let windowFloating: [Pane]

  public init(
    tabs: [Tab], machines: [Machine] = [], numbering: Numbering = .panes, hidden: [Tab] = [],
    quickTerminal: Pane? = nil, windowFloating: [Pane] = []
  ) {
    self.tabs = tabs
    self.machines = machines
    self.numbering = numbering
    self.hidden = hidden
    self.quickTerminal = quickTerminal
    self.windowFloating = windowFloating
  }

  /// Every pane in the window, in the order they are listed. Not the hidden ones, which the
  /// window draws nothing of: a surface held for one would be a terminal kept for nobody.
  public var panes: [Pane] { tabs.flatMap(\.panes) + windowFloating }

  /// Every hidden pane, in the order they are listed.
  public var hiddenPanes: [Pane] { hidden.flatMap(\.panes) }

  /// The entry for a pane, hidden or not: a hidden pane's row can be renamed and opens a menu
  /// like any other.
  public func pane(_ key: PaneKey) -> Pane? {
    panes.first { $0.key == key } ?? hiddenPanes.first { $0.key == key }
  }

  /// What a pane's menu can do with its helpers, or nil for a pane that has none here.
  ///
  /// Show while any of them is hidden, and Hide while one of the window's tabs holds nothing
  /// but its helpers: the tabs the core would show and hide (`show_helpers`, `hide_helpers`).
  public func helpers(of key: PaneKey) -> ContextMenuModel.Helpers? {
    let made = { (pane: Pane) in pane.parent == key.pane }
    let hidden = hiddenPanes.contains(where: made)
    let shown = tabs.filter { $0.panes.contains(where: made) }
    guard hidden || !shown.isEmpty else { return nil }
    return ContextMenuModel.Helpers(
      canShow: hidden, canHide: shown.contains { $0.panes.allSatisfy(made) })
  }

  /// Whether more than one machine is attached, which is when a pane row says which it is on.
  ///
  /// On one machine the answer is the same on every row and says nothing, and the window reads
  /// exactly as it did before a tab could span two.
  public var spansMachines: Bool { machines.count > 1 }
}

public struct AskingEntry: Equatable {
  public let daemon: String
  public let pane: String
  public let group: String
  public let alert: String
  public let sinceMs: Int64
  public let preview: String
  /// A pane's names as the core gives them, empty on a group or a pane no daemon holds any more.
  public let callsign: String
  public let label: String
  /// What a blocked pane says it is blocked on, empty on every other entry.
  public let subtitle: String

  init(_ entry: Zeno_AskingEntry) {
    daemon = entry.daemonID
    pane = entry.paneID
    group = entry.group
    alert = entry.alert
    sinceMs = entry.sinceMs
    preview = entry.preview
    callsign = entry.callsign
    label = entry.label
    subtitle = entry.subtitle
  }
}

/// What the window shows of itself, as the core decided it.
///
/// The shell's mirror of `PresentationChanged`, on the same terms as `Roster` and
/// `WindowContents`: a value that arrives whole and is applied, never one this side decides.
/// It is written down beside the arrangement, so it comes back on the next launch.
public struct Presentation: Equatable {
  /// Whether the roster is on screen.
  public let sidebar: Bool

  /// How wide the roster is when it is on screen, already held to the core's limits.
  public let sidebarWidth: CGFloat

  /// Whether the roster's Hidden caption is folded over the panes under it.
  public let hiddenCollapsed: Bool
  public let needsYouFolded: Bool

  public init(
    sidebar: Bool, sidebarWidth: CGFloat = SidebarModel.width, hiddenCollapsed: Bool = false,
    needsYouFolded: Bool = false
  ) {
    self.sidebar = sidebar
    self.sidebarWidth = sidebarWidth
    self.hiddenCollapsed = hiddenCollapsed
    self.needsYouFolded = needsYouFolded
  }
}

/// What the sidebar draws, worked out from the roster and the states beside it.
///
/// Pure, and separate from the view for the same reason `PaneAppearance` is: these are the
/// decisions - which rows group under which daemon, what a row says when no agent has been
/// heard from - and a decision inside `draw` is a decision no test can reach.
///
/// The join lives here because the two halves arrive separately and on purpose. A roster is
/// mostly stable and an agent state blinks, so they are two messages; the shell holds both
/// and puts them together, which it already does to paint a pane's border.
public enum SidebarModel {
  /// Which machine a row is on, as the row draws it: a swatch in the machine's color.
  public struct MachineMark: Equatable {
    public let daemon: String
    /// `#rrggbb`, as the core sent it.
    public let color: String
  }

  /// What one line in the list is.
  public enum Kind: Equatable {
    /// A tab, over the panes in it, carrying the press that reaches it or 0.
    case tab(press: Int)
    /// A pane, carrying the presses that reach it in order, either or both 0 for none.
    case pane(tabPress: Int, press: Int)
    /// A machine with something to say its panes cannot: unreachable, or holding nothing.
    case machine
    /// The caption over the panes no window shows: how many there are, how many of those are in
    /// each state a folded caption counts (`tally`, empty while open), and whether it is folded
    /// over them.
    case hidden(panes: Int, tally: String, collapsed: Bool)
  }

  /// How loudly a pane's state asks for the person (Fencil `agent-list-rows`).
  public enum Tier: Equatable {
    /// Blocked and stuck: waiting on you, so the row is tinted and carries a colored edge.
    case asks
    /// Done: finished a turn you have not looked at.
    case look
    /// Working, waiting and idle: nothing to do, so the row says only where the pane is.
    case calm
    /// Unknown and unreachable: Zeno cannot say what the agent is doing.
    case absent

    public init(state: String) {
      switch state {
      case "blocked", "stuck", "crashed": self = .asks
      case "done", "error": self = .look
      case "working", "waiting", "idle": self = .calm
      default: self = .absent
      }
    }
  }

  public struct TabBlock: Equatable {
    public enum Place: Equatable {
      case top, middle, bottom, only
    }

    public let place: Place
    public let onScreen: Bool
    public let color: String
  }

  /// One of a pane's hidden helpers, or a helper of one of those, as its parent's entry draws it: a
  /// pill whose height and fill say its state (MIP-7; Fencil `helper-pills`).
  public struct HelperPill: Equatable {
    public let key: PaneKey
    /// Its callsign, or its label without one.
    public let name: String
    public let state: String
    /// What its own row would say of its state, with the time worked out (`stateLine(for:now:)`).
    public let stateLine: String
    /// Whether the helper runs a detected (or unreadable) agent, so `unknown` is still worth saying.
    public let hasAgent: Bool
    /// Whether `stateLine` says how long the state has held, so a minute passing can change it.
    public let timed: Bool
    public let directory: String
    /// The home directory on its machine (`Roster.Pane.home`).
    public let home: String
    /// The name of the pane that made it, which for a helper of a helper is not the entry's pane.
    public let madeBy: String
  }

  /// One pane a folded tab caption stands in for.
  public struct FoldedPane: Equatable {
    public let key: PaneKey
    /// What to call it in the caption's hover text: its callsign, or its label without one.
    public let name: String
    public let state: String
  }

  /// A group the human is in, as the core listed it (MIP-4, Decision 1b).
  public struct MessageGroup: Equatable {
    public let daemon: String
    public let group: String
    public let unread: Int
    public let toYou: Int
    public let partnerPane: PaneKey?
    public let memberPanes: [PaneKey]

    public init(
      daemon: String, group: String, unread: Int, toYou: Int, partnerPane: PaneKey? = nil,
      memberPanes: [PaneKey] = []
    ) {
      self.daemon = daemon
      self.group = group
      self.unread = unread
      self.toYou = toYou
      self.partnerPane = partnerPane
      self.memberPanes = memberPanes
    }
  }

  /// A group the human is in with one agent, as its agent's row carries it: which group it is and
  /// what waits there. The group's daemon is not the pane's, since a group is kept on one machine
  /// and its partner may be on another.
  public struct Conversation: Equatable {
    public let daemon: String
    public let group: String
    public let unread: Int
    public let toYou: Int

    init(_ group: MessageGroup) {
      daemon = group.daemon
      self.group = group.group
      unread = group.unread
      toYou = group.toYou
    }
  }

  /// One line in the list.
  public struct Row: Equatable {
    public let kind: Kind

    /// The machine this row is about: the one holding the pane, or the machine itself.
    ///
    /// Empty on a tab row, and that is the decision the flattening rests on: a tab may hold
    /// panes on two machines, so any single answer there would be wrong for some of its panes.
    public let daemon: String

    /// The tab this row is or sits under. Empty on a machine row.
    public let tab: String

    /// The pane this row is, on a pane row and nowhere else.
    public let pane: PaneKey?
    public let label: String

    /// A second line under the label, or empty for no second line. Only pane rows ever have
    /// one, and most of those do not: what earns it is decided in the core.
    public let subtitle: String

    /// The name somebody gave this row's subject, empty when nobody has. What a rename starts
    /// from, so that renaming `zeno · claude` opens an empty field rather than that text.
    public let givenName: String

    /// The backend's spelling of what this pane's agent is doing, or `unknown` when the core
    /// has said nothing about it yet. Empty on the rows that are not panes.
    public let state: String

    /// Everything the core said about this pane's agent, on a pane row and nowhere else.
    public let agent: PaneAgent?

    /// Whether a region is showing this row's subject. Rows for panes nobody is showing are
    /// the reason the list exists, and they are drawn as reachable rather than as absent.
    public let onScreen: Bool

    /// Carries the keyboard highlight for the row's pane or a helper under its closed list.
    /// A folded tab caption carries it when its parent's row is folded away.
    public var hasKeyboard: Bool
    public var zoomSelected = false
    public var coveredByZoom = false
    public var quickTerminal = false

    /// The machine this row marks itself with, or nil for none.
    ///
    /// On every pane row and machine heading while more than one machine is attached, and on
    /// none of them otherwise - the answer is a property of the window rather than of the row,
    /// because a column that appeared on some rows and not others would be worse than either.
    /// The heading carries the same mark as its machine's panes, so the list is its own legend
    /// whenever a heading is drawn.
    ///
    /// Here rather than in the view so the rule is testable, and because it is the visible half
    /// of the flattening: with no heading per machine, this is the only thing that says a pane
    /// is on the devenv (MIP-2, Fencil: sidebar-machine-footer).
    public let machine: MachineMark?

    /// Whether this row's pane press is the second press of a chord already begun.
    ///
    /// Only on the pane rows of the tab a press has named.
    /// Drawn brighter than a press at rest, because at that moment it is not a reference - it
    /// is the thing the hand is about to do, and the window has to say which presses are live
    /// while the modifier is still down.
    ///
    /// It is also the whole of what ⌘4 changes in the list. The presses beside the rows do not
    /// move any more, so the accent arriving down one tab's group is what says which tab was
    /// named and what the next keystroke will do.
    public let isSecondPress: Bool

    /// Whether this pane says nothing to the person, which the row marks.
    public var quiet = false

    /// Whether this pane is one no window shows, listed under the hidden caption. Picking it
    /// brings it back, since going to a hidden pane does.
    public var hidden = false

    /// On a pane row, its callsign and what goes after it, as the core split them
    /// (`Roster.Pane`). An empty `callsign` draws `label` alone.
    public var callsign = ""
    public var besideCallsign = ""

    /// How many levels further in than a pane row this row sits: one for a helper listed under
    /// its parent, and one more under a helper of its own.
    public var depth = 0

    /// Whether this pane's agent is a member of the group whose conversation the window shows,
    /// so the list says which panes are in the group (mip/0009-group-conversation.md, section 1).
    public var member = false

    /// The directory the pane is in, whole, and its last component as line two draws it. Empty on
    /// the rows that are not panes, and on a pane whose daemon reported none.
    public var directory = ""
    public var directoryName = ""
    /// The home directory on the pane's machine (`Roster.Pane.home`).
    public var home = ""

    /// The directory's last part as the pane's row draws it: nothing once the pane is about to
    /// close, when where it is stops mattering.
    public var shownDirectory: String {
      agent.map(SidebarModel.saysItCloses) == true ? "" : directoryName
    }

    /// Whether the title its type gives it is what is beside its callsign.
    public var isTitledByType = false

    /// `shownDirectory` as a pane's header draws it beside the label: only for a pane
    /// somebody named, or whose type gave it a title. Any other pane's label is already its directory and harness, which the core
    /// builds it from, so repeating it would say the same thing twice.
    ///
    /// Not a comparison of the two strings: the label says `a` for the home directory where
    /// `directoryName` says `~`, and what decides it is whether the core built the label from the
    /// directory, which is whether the pane has a given name or a title. The root is the exception: the core
    /// leaves it out of the label as it does a missing directory, so the header keeps it.
    public var namedDirectory: String {
      givenName.isEmpty && !isTitledByType && directoryName != "/" ? "" : shownDirectory
    }

    /// What the pane's harness titles its session, as the core passed it on (`pane_subtitle`, in
    /// `crates/zeno-core/src/roster.rs`), or what its type calls a shell with no agent. Empty for
    /// most panes.
    public var title = ""

    /// What an entry's task line says: the name somebody gave the pane, or else its title
    /// (Fencil `agent-list-rows`). The other of the two is in the hover text. A pane with no
    /// callsign already draws its name on line one, so its task line is the title.
    public var taskLine: String {
      if quickTerminal { return callsign.isEmpty ? "" : label }
      let task = givenName.isEmpty || callsign.isEmpty ? title : givenName
      if let subtitle = agent?.pluginSubtitle?.text {
        return task.isEmpty ? subtitle : "\(task) · \(subtitle)"
      }
      return task
    }

    /// On a pane's entry, its helpers and theirs in one flat list.
    public var helpers: [HelperPill] = []
    public var helpersOpen = false

    /// Whether this pane is drawn as one line under its parent's open entry.
    public var isHelper = false

    /// How much of the person's attention this pane's state is asking for, and nil on the rows
    /// that are not panes.
    public var tier: Tier?

    /// What a pane row's second line says before its directory: the state's word and how long the
    /// state has held for the states that want somebody, what a waiting agent waits on, and
    /// nothing at all for a calm one. Decided here, with the time already worked out, so a minute
    /// passing changes the row's value and is redrawn exactly when it shows something different.
    public var stateLine = ""

    /// What the pane's type says, which its header shows.
    public var typeNotice: TypeNotice?

    /// Whether this pane runs a detected (or unreadable) agent. A terminal pane without one leaves
    /// an unknown state unsaid rather than showing `Unknown`.
    public var hasAgent = false

    /// The start of `stateLine` that a narrow list still shows whole: all of it when the words are
    /// Zeno's, and the state's word when it goes on to text of any length.
    public var stateWord: String {
      let goesOn =
        agent.map {
          !SidebarModel.saysItCloses($0)
            && ($0.displayProgramStatus != nil
              || ["waiting", "unreachable"].contains($0.displayState))
        } ?? true
      return goesOn ? String(stateLine.prefix { $0 != " " }) : stateLine
    }

    /// `stateLine` without how long the state has held.
    public var untimedStateLine: String {
      guard let agent, agent.displayProgramStatus == nil, SidebarModel.showsTime(of: agent),
        let age = stateLine.lastIndex(of: " ")
      else { return stateLine }
      return String(stateLine[..<age])
    }

    public var tabBlock: TabBlock?
    public var panel: TabBlock.Place? { tabBlock?.onScreen == true ? tabBlock?.place : nil }
    public var paneColor = ""
    public var folded = false

    /// On a folded caption, the panes it is folded over, in the order the roster lists them, so
    /// that a state changing inside it changes the caption and redraws exactly that row.
    public var foldedPanes: [FoldedPane] = []

    /// On a pane row, the conversation between the person and this pane's agent, when this window
    /// draws that row (`OneToOne`).
    public var conversation: Conversation?

    /// Whether the row is drawn with a tint and a colored edge: the states that ask for somebody.
    public var isTinted: Bool { tier == .asks }

    public var isHeader: Bool { kind == .machine || isHiddenCaption }

    /// Whether picking this row means something.
    ///
    /// Every row does but the Hidden caption, including a machine's: picking one asks for a
    /// pane on it, which is the only way into a machine holding nothing (kan a_2HpkpfIfq) and
    /// what makes it safe to stop giving every machine a column of its own (kan a_2I6h18OU6).
    public var isDestination: Bool { !isHiddenCaption }

    public var isMachine: Bool { kind == .machine }

    public var isTab: Bool {
      if case .tab = kind { return true }
      return false
    }

    public var isPane: Bool {
      if case .pane = kind { return true }
      return false
    }

    public var isHiddenCaption: Bool {
      if case .hidden = kind { return true }
      return false
    }
  }

  /// The rows to draw, in order: a caption per tab with its panes under it, then the machines
  /// that have something to say.
  ///
  /// **Flat, because the window is.** A window holds an ordered list of tabs and shows one, so
  /// the list reads the way ⌘1 to ⌘9 and next-tab walk it. Grouping by machine is what this
  /// stopped doing (MIP-2, Fencil: sidebar-machine-footer, zeno-units-window-tab-pane): a tab may
  /// hold panes on two, so a heading over it would be wrong for
  /// some of its panes, and the list would no longer describe the window beside it.
  ///
  /// **The machine goes on the pane row, and only with more than one attached.** On one machine
  /// the answer is the same on every row and says nothing, which is the common case and reads
  /// exactly as it did before.
  ///
  /// **Every tab gets a caption.** It labels the block around the tab's panes and can fold
  /// them even when the window holds a single tab.
  ///
  /// **What reaches a row is the core's answer, not this one's.** Every row arrives with the
  /// presses that reach it or with none, so a row drawing a chord the core did not give it is
  /// not a state this side can produce. What this side decides is emphasis: which of those
  /// presses the very next keystroke can make, from `Tab.armed`.
  ///
  /// **A machine gets a row only when it has something to say**: it is unreachable, or it is
  /// holding no panes at all. A machine that is connected and holding panes says so through its
  /// panes, and a row repeating it would be a heading in everything but name. The rows that do
  /// appear are what keeps an empty machine visible and reachable now that nothing is owed a
  /// column of its own (kan a_2HpkpfIfq, a_2I6h18OU6).
  ///
  /// `keyboard` is the pane the core's view says has the keyboard, or nil when no region
  /// does. Passed in rather than derived here: which pane that is arrives on the view, and
  /// the roster is a separate message - the same join the window already makes for states.
  ///
  /// **The human's groups are not listed.** The one with an agent is an envelope on that agent's
  /// row, a group holding something for the person has a card in the Needs you strip, and every
  /// group is in the Conversations menus (`ConversationsMenu`; Fencil `conversations-menus`).
  ///
  /// **A folded Hidden caption draws none of its panes**, and says what it is folded over
  /// instead: how many there are, how many are in each state worth counting, and the dot of the
  /// most urgent state among them, so a hidden agent that is blocked is still something the list
  /// shows.
  ///
  /// **A pane's nested helpers are pills on its own entry**, one each, helpers of helpers among
  /// them in one flat list, and `helpersOpen` holding the pane lists them under it a line apiece
  /// (MIP-7, section 3; Fencil `helper-pills`). Which helpers go under which pane is the
  /// core's answer (`Roster.Pane.under`), the one `zeno window` lists them by. A helper
  /// under its parent keeps that row when shown, with no numbered chord.
  public static func rows(
    roster: Roster, agents: [PaneKey: PaneAgent], keyboard: PaneKey? = nil,
    groups: [MessageGroup] = [], hiddenCollapsed: Bool = false, helpersOpen: Set<PaneKey> = [],
    members: Set<PaneKey> = [], now: Date = Date(),
    activeZoom: (tab: String, paneIDs: Set<String>)? = nil,
    pageTitles: [PaneKey: String] = [:]
  ) -> [Row] {
    let colors = Dictionary(
      roster.machines.map { ($0.id, $0.color) }, uniquingKeysWith: { first, _ in first })
    let mark = { (daemon: String) -> MachineMark? in
      roster.spansMachines ? MachineMark(daemon: daemon, color: colors[daemon] ?? "") : nil
    }
    var rows: [Row] = []
    struct Helper {
      let pane: Roster.Pane
      let tab: String
      let hidden: Bool
    }
    var under: [String: [Helper]] = [:]
    let tabs = roster.tabs.map { ($0, false) } + roster.hidden.map { ($0, true) }
    for (tab, hidden) in tabs {
      for pane in tab.panes where pane.showInSidebar && !pane.under.isEmpty {
        under[pane.under, default: []].append(
          Helper(pane: pane, tab: tab.id, hidden: hidden))
      }
    }
    func name(_ pane: Roster.Pane) -> String {
      pane.callsign.isEmpty ? pane.label : pane.callsign
    }
    func coveredByZoom(_ pane: Roster.Pane, in tab: String) -> Bool {
      guard let activeZoom, activeZoom.tab == tab, pane.floatingMinimized == nil else {
        return false
      }
      return !activeZoom.paneIDs.isEmpty && !activeZoom.paneIDs.contains(pane.key.pane)
    }
    func everyHelper(of parent: Roster.Pane) -> [(helper: Helper, madeBy: String)] {
      let ordered = (under[parent.key.pane] ?? []).sorted {
        $0.pane.helperOrder < $1.pane.helperOrder
      }
      return ordered.flatMap {
        [($0, name(parent))] + everyHelper(of: $0.pane)
      }
    }
    func foldedPane(_ pane: Roster.Pane) -> FoldedPane {
      FoldedPane(
        key: pane.key, name: name(pane),
        state: statedAgent(of: pane, agents[pane.key] ?? "unknown")?.displayState ?? "")
    }
    func appendHidden(_ pane: Roster.Pane, tab: String) {
      rows.append(
        paneRow(
          pane, in: tab, agent: agents[pane.key] ?? "unknown", now: now, presses: (0, 0),
          onScreen: false, machine: mark(pane.key.daemon),
          hidden: true, member: members.contains(pane.key), pageTitle: pageTitles[pane.key]))
      appendHelpers(of: pane)
    }
    // Puts a pane's helpers on the entry just appended for it, and lists them under it when its
    // list is open.
    func appendHelpers(of parent: Roster.Pane) {
      let helpers = everyHelper(of: parent)
      guard !helpers.isEmpty else { return }
      let open = helpersOpen.contains(parent.key)
      rows[rows.count - 1].helpers = helpers.map { helper, madeBy in
        let agent = agents[helper.pane.key] ?? "unknown"
        return HelperPill(
          key: helper.pane.key, name: name(helper.pane),
          state: statedAgent(of: helper.pane, agent)?.displayState ?? "",
          stateLine: secondLine(
            of: helper.pane, title: pageTitles[helper.pane.key], agent: agent, now: now),
          hasAgent: helper.pane.holdsAgent && (!helper.pane.agent.isEmpty || agent.unreadable),
          timed: statedAgent(of: helper.pane, agent).map(showsTime(of:)) ?? false,
          directory: helper.pane.directory, home: helper.pane.home,
          madeBy: madeBy)
      }
      rows[rows.count - 1].helpersOpen = open
      guard open else {
        if helpers.contains(where: { $0.helper.pane.key == keyboard }) {
          rows[rows.count - 1].hasKeyboard = true
        }
        return
      }
      for (helper, _) in helpers {
        var row = paneRow(
          helper.pane, in: helper.tab, agent: agents[helper.pane.key] ?? "unknown", now: now,
          presses: (0, 0), onScreen: helper.pane.onScreen, hasKeyboard: helper.pane.key == keyboard,
          machine: mark(helper.pane.key.daemon), hidden: helper.hidden, depth: 1,
          member: members.contains(helper.pane.key), pageTitle: pageTitles[helper.pane.key])
        row.isHelper = true
        row.coveredByZoom = !helper.hidden && coveredByZoom(helper.pane, in: helper.tab)
        rows.append(row)
      }
    }
    for tab in roster.tabs where !tab.nestedHelpers {
      if !tab.panes.isEmpty && !tab.panes.contains(where: \.showInSidebar) { continue }
      let first = rows.count
      let panes = tab.panes.filter { $0.showInSidebar && $0.under.isEmpty }
      let foldedHelpers =
        tab.folded
        ? panes.flatMap { everyHelper(of: $0).map { $0.helper.pane } }
        : []
      var caption = Row(
        kind: .tab(press: tab.press), daemon: "", tab: tab.id, pane: nil,
        label: tab.label, subtitle: "", givenName: tab.givenName, state: "", agent: nil,
        onScreen: tab.onScreen, hasKeyboard: foldedHelpers.contains { $0.key == keyboard },
        machine: nil, isSecondPress: false)
      caption.folded = tab.folded
      if tab.folded {
        caption.foldedPanes = (panes + foldedHelpers).map(foldedPane)
      }
      rows.append(caption)
      for pane in panes where !tab.folded {
        // A pane the core has said nothing about is unknown, not idle. An agent we have not
        // heard from is not an agent that finished (`corpus/conformance/agent-state.json`).
        rows.append(
          paneRow(
            pane, in: tab.id, agent: agents[pane.key] ?? "unknown", now: now,
            presses: (pane.tabPress, pane.press), onScreen: pane.onScreen,
            hasKeyboard: pane.key == keyboard,
            machine: mark(pane.key.daemon), isSecondPress: tab.armed,
            member: members.contains(pane.key), pageTitle: pageTitles[pane.key]))
        rows[rows.count - 1].coveredByZoom = coveredByZoom(pane, in: tab.id)
        appendHelpers(of: pane)
      }
      let last = rows.count - 1
      for index in first...last {
        rows[index].tabBlock = TabBlock(
          place: first == last
            ? .only : (index == first ? .top : (index == last ? .bottom : .middle)),
          onScreen: tab.onScreen, color: tab.color)
      }
    }
    // After every tab, because no tab holds one: it stays over whichever the window shows.
    for pane in roster.windowFloating where pane.showInSidebar {
      rows.append(
        paneRow(
          pane, in: "", agent: agents[pane.key] ?? "unknown", now: now, presses: (0, 0),
          onScreen: pane.onScreen, hasKeyboard: pane.key == keyboard,
          machine: mark(pane.key.daemon), member: members.contains(pane.key),
          pageTitle: pageTitles[pane.key]))
      appendHelpers(of: pane)
    }
    for machine in roster.machines where machine.worthDrawing {
      rows.append(
        Row(
          kind: .machine, daemon: machine.id, tab: "", pane: nil, label: machine.id,
          subtitle: machine.restarted, givenName: "", state: machine.state, agent: nil,
          onScreen: false,
          hasKeyboard: false, machine: mark(machine.id), isSecondPress: false))
    }
    let hiddenRows = roster.hiddenPanes.filter { $0.showInSidebar && $0.under.isEmpty }
    if !hiddenRows.isEmpty {
      let states =
        hiddenRows
        .flatMap { [$0] + everyHelper(of: $0).map { $0.helper.pane } }
        .map { foldedPane($0).state }
      let urgent = hiddenCollapsed ? mostUrgent(states) : nil
      rows.append(
        Row(
          kind: .hidden(
            panes: states.count, tally: hiddenCollapsed ? tally(states) : "",
            collapsed: hiddenCollapsed),
          daemon: "", tab: "", pane: nil, label: "Hidden", subtitle: "",
          givenName: "", state: urgent ?? "", agent: nil, onScreen: false,
          hasKeyboard: false, machine: nil, isSecondPress: false))
    }
    for tab in roster.hidden where !hiddenCollapsed {
      for pane in tab.panes where pane.showInSidebar && pane.under.isEmpty {
        appendHidden(pane, tab: tab.id)
      }
    }
    // A conversation sits on its agent's row only when this window draws that row: a folded tab or
    // a collapsed Hidden caption draws none, and a group claimed by a row nobody sees would be
    // reachable from nowhere.
    let claimed = OneToOne.claims(
      groups: groups, among: Set(rows.filter(\.isPane).compactMap(\.pane)))
    for index in rows.indices {
      guard rows[index].isPane, let key = rows[index].pane, let group = claimed[key] else {
        continue
      }
      rows[index].conversation = Conversation(group)
    }
    if let pane = roster.quickTerminal {
      var row = paneRow(
        pane, in: "", agent: agents[pane.key] ?? "unknown", now: now, presses: (0, 0),
        onScreen: pane.onScreen, machine: mark(pane.key.daemon))
      row.quickTerminal = true
      rows.append(row)
    }
    return rows
  }

  /// The row for one pane, as the list draws it and as the pane's header reads it.
  ///
  /// One place, so the two cannot disagree about what a pane's line says. A pane the core has
  /// said nothing about is unknown, not idle: an agent we have not heard from is not an agent
  /// that finished (`corpus/conformance/agent-state.json`), which is why the callers default
  /// `agent` that way. What a header does not know - the machine mark, the keyboard, the
  /// conversation - keeps its default.
  public static func paneRow(
    _ pane: Roster.Pane, in tab: String, agent: PaneAgent, now: Date,
    presses: (tab: Int, pane: Int), onScreen: Bool, hasKeyboard: Bool = false,
    machine: MachineMark? = nil, isSecondPress: Bool = false,
    hidden: Bool = false, depth: Int = 0, member: Bool = false, pageTitle: String? = nil
  ) -> Row {
    let group = pane.conversationBody
    let stated = statedAgent(of: pane, agent)
    let caption = group.map { $0.group == pane.besideCallsign ? "" : $0.group }
    var row = Row(
      kind: .pane(tabPress: presses.tab, press: presses.pane), daemon: pane.key.daemon, tab: tab,
      pane: pane.key, label: pane.label,
      subtitle: caption ?? subtitle(pane.subtitle, agent: agent),
      givenName: pane.givenName, state: stated?.displayState ?? "",
      agent: stated, onScreen: onScreen,
      hasKeyboard: hasKeyboard, machine: machine,
      isSecondPress: isSecondPress, quiet: pane.quiet, hidden: hidden, callsign: pane.callsign,
      besideCallsign: pane.besideCallsign, depth: depth, member: member,
      directory: pane.directory, directoryName: directoryName(pane.directory, home: pane.home),
      home: pane.home,
      tier: Tier(state: stated?.displayState ?? ""),
      stateLine: secondLine(of: pane, title: pageTitle, agent: agent, now: now),
      hasAgent: pane.holdsAgent && (!pane.agent.isEmpty || agent.unreadable))
    let isPlainShell = pane.holdsAgent && pane.agent.isEmpty
    row.title = isPlainShell && pane.subtitle.isEmpty ? pane.typeTitle : pane.subtitle
    row.isTitledByType = !pane.typeTitle.isEmpty && pane.besideCallsign == pane.typeTitle
    row.paneColor = pane.color
    row.zoomSelected = pane.zoomSelected
    row.typeNotice = pane.typeNotice
    return row
  }

  /// `agent` where the row has a state to draw: a pane with no program in it has one only while its
  /// type asks the person.
  private static func statedAgent(of pane: Roster.Pane, _ agent: PaneAgent) -> PaneAgent? {
    pane.holdsAgent || agent.stateUnderQuestion != nil ? agent : nil
  }

  /// What a pane's second line says before its directory: its agent's state, that it is a canvas
  /// and of what, or the title its type gives a pane of rows, unless somebody named the pane. A
  /// conversation's first line has already named it.
  private static func secondLine(
    of pane: Roster.Pane, title page: String?, agent: PaneAgent, now: Date
  ) -> String {
    if statedAgent(of: pane, agent) != nil {
      return stateLine(for: agent, hasAgent: !pane.agent.isEmpty || agent.unreadable, now: now)
    }
    if pane.isRows { return pane.givenName.isEmpty ? pane.besideCallsign : "" }
    guard let canvas = pane.canvas else { return "" }
    // A URL canvas nobody gave a title is called what its page calls itself, which only the
    // window showing the page knows.
    let title =
      if !pane.typeTitle.isEmpty {
        pane.typeTitle
      } else if !canvas.title.isEmpty {
        canvas.title
      } else if canvas.kind == .url {
        page ?? ""
      } else {
        ""
      }
    return title.isEmpty ? "Canvas" : "Canvas · \(title)"
  }

  /// Whether a row's second line shows a time, which is whether a minute passing can change it.
  ///
  /// A helper's pill says how long its state has held when hovered, so an entry whose helper is
  /// timed counts, though the entry's own lines show no time.
  public static func showsTime(in row: Row) -> Bool {
    guard row.isPane, let agent = row.agent else { return false }
    return showsTime(of: agent) || row.helpers.contains(where: \.timed)
  }

  /// Whether a line about this agent shows how long its state has held.
  public static func showsTime(of agent: PaneAgent) -> Bool {
    ["blocked", "stuck", "crashed", "done", "error"].contains(agent.displayState)
      && agent.displaySinceMS > 0
  }

  /// What a pane row's second line says before the directory, for `agent` as it is at `now`.
  ///
  /// The state's word and how long it has held for the three states that want somebody, what a
  /// waiting agent waits on, the state in words for the two Zeno cannot read, and nothing for
  /// an agent that is working or idle: there the row says only where the pane is.
  public static func stateLine(for agent: PaneAgent, hasAgent: Bool = true, now: Date) -> String {
    let held = heldFor(sinceMS: agent.displaySinceMS, now: now)
    let timed = { (word: String) in held.isEmpty ? word : "\(word) \(held)" }
    if saysItCloses(agent) { return "Closes after this turn" }
    if let program = agent.displayProgramStatus {
      let detail = program.message.isEmpty ? program.title : program.message
      let state = program.state.capitalized
      return detail.isEmpty ? state : "\(state) · \(detail)"
    }
    switch agent.displayState {
    case "blocked": return timed("Blocked")
    case "stuck": return timed("Stuck")
    case "crashed": return timed(agent.crash.isEmpty ? "Crashed" : "Crashed · \(agent.crash)")
    case "done": return timed("Done")
    case "waiting": return agent.waiting.isEmpty ? "Waiting" : "Waiting on \(agent.waiting)"
    case "working", "idle": return ""
    case "unreachable":
      // What follows is what the agent said before its machine went, and has to read as that. No
      // time: `since_ms` is when the daemon stopped answering, not how long the agent has held.
      return agent.lastState.isEmpty ? "Unreachable" : "Unreachable · was \(agent.lastState)"
    default: return hasAgent ? "Unknown" : ""
    }
  }

  /// Whether a pane's second line says that the pane is about to close: while its agent is asking for
  /// nobody, whose state says less than that. One that is asking keeps saying what it wants, since the
  /// close waits for it.
  static func saysItCloses(_ agent: PaneAgent) -> Bool {
    agent.closesAfterTurn && ["working", "idle", "waiting"].contains(agent.displayState)
  }

  /// How long ago a state began, as a row says it: `<1m`, `7m`, `2h`, `3d`, or empty when the
  /// daemon did not say. A start in the future - a remote machine's clock running ahead - reads as
  /// less than a minute rather than as a negative time.
  public static func heldFor(sinceMS: Int64, now: Date) -> String {
    guard sinceMS > 0 else { return "" }
    let seconds = max(0, Int(now.timeIntervalSince1970 - Double(sinceMS) / 1000))
    switch seconds {
    case ..<60: return "<1m"
    case ..<3600: return "\(seconds / 60)m"
    case ..<86400: return "\(seconds / 3600)h"
    default: return "\(seconds / 86400)d"
    }
  }

  /// The last component of a directory, which is what a row has room for: `zeno` for
  /// `/Users/a/src/zeno`, `~` for the home directory itself, `/` for the root, and nothing for no
  /// directory. `home` is the home directory on the path's own machine.
  public static func directoryName(_ path: String, home: String) -> String {
    guard !path.isEmpty else { return "" }
    let trimmed = trimmed(path)
    guard !trimmed.isEmpty else { return "/" }
    if !home.isEmpty, trimmed == self.trimmed(home) { return "~" }
    return trimmed.split(separator: "/").last.map(String.init) ?? "/"
  }

  /// A directory as hovering a row says it: the whole path, with `~` for the home directory on the
  /// path's own machine, or none when `home` is empty.
  public static func abbreviated(_ path: String, home: String) -> String {
    let home = trimmed(home)
    guard !home.isEmpty else { return path }
    if trimmed(path) == home { return "~" }
    return path.hasPrefix(home + "/") ? "~" + path.dropFirst(home.count) : path
  }

  private static func trimmed(_ path: String) -> String {
    var path = path
    while path.hasSuffix("/") { path.removeLast() }
    return path
  }

  /// The states a folded caption says anything about, most urgent first: the three that ask for
  /// somebody in the order the core ranks them (`Alert`, in `crates/zeno-core/src/attention.rs`),
  /// then working. An idle or waiting agent asks nothing of somebody looking at a folded list, so
  /// it draws no dot there.
  static let summarizedStates = ["blocked", "stuck", "crashed", "error", "done", "working"]

  /// The state a folded caption's dot takes from the panes under it, or nil for none.
  public static func mostUrgent(_ states: [String]) -> String? {
    summarizedStates.first { states.contains($0) }
  }

  /// How many of `states` are in each of `summarizedStates`, most urgent first: `1 done · 1
  /// working`, or empty for none.
  ///
  /// Every one of them rather than only the most urgent, because a count of the most urgent alone
  /// reads `2 done` over two finished agents and two working ones, and somebody takes that to
  /// mean the work is over.
  public static func tally(_ states: [String]) -> String {
    summarizedStates.compactMap { state in
      let held = states.filter { $0 == state }.count
      return held == 0 ? nil : "\(held) \(state)"
    }.joined(separator: " · ")
  }

  /// What hovering a helper's pill says: its name and state, where it is, and who made it.
  public static func details(of helper: HelperPill) -> String {
    // A working or idle helper's row would say nothing of its state, so the pill says the word.
    let state =
      !helper.stateLine.isEmpty
      ? helper.stateLine
      : (helper.state == "unknown" && !helper.hasAgent ? "" : helper.state)
    var lines = [state.isEmpty ? helper.name : "\(helper.name): \(state)"]
    if !helper.directory.isEmpty { lines.append(abbreviated(helper.directory, home: helper.home)) }
    lines.append("made by \(helper.madeBy)")
    return lines.joined(separator: "\n")
  }

  /// What VoiceOver reads for an entry's pills, and what hovering their count says: `3 helpers`,
  /// then the `tally` of their states.
  public static func helpersSummary(_ helpers: [HelperPill]) -> String {
    let count = helpers.count == 1 ? "1 helper" : "\(helpers.count) helpers"
    let states = tally(helpers.map(\.state))
    return states.isEmpty ? count : "\(count) · \(states)"
  }

  /// Which of a folded caption's panes get an icon, or of an entry's helpers a pill, when only
  /// `capacity` fit, and how many do not.
  ///
  /// All of them when they fit. Otherwise the most urgent ones, in the order the roster lists them,
  /// so that an agent that is blocked inside a folded tab never drops out for want of room; the
  /// count of the rest is drawn beside them.
  public static func foldedIcons(states: [String], capacity: Int) -> (shown: [Int], more: Int) {
    guard states.count > capacity else { return (Array(states.indices), 0) }
    let capacity = max(0, capacity)
    func rank(_ state: String) -> Int {
      switch Tier(state: state) {
      case .asks: 0
      case .look: 1
      case .calm: 2
      case .absent: 3
      }
    }
    let urgent = states.indices.sorted { (rank(states[$0]), $0) < (rank(states[$1]), $1) }
    return (Array(urgent.prefix(capacity)).sorted(), states.count - capacity)
  }

  /// What hovering a Hidden caption says, and what VoiceOver reads for it: `3 hidden panes ·
  /// 1 blocked · 1 working` while folded, nil while its rows say it themselves. A folded tab's caption says
  /// each pane it is folded over and that pane's state.
  public static func summary(of row: Row) -> String? {
    if row.folded {
      // One line per pane, so a folded tab can be read by hovering it.
      return row.foldedPanes.map { $0.state.isEmpty ? $0.name : "\($0.name): \($0.state)" }
        .joined(separator: "\n")
    }
    guard case .hidden(let panes, let tally, let collapsed) = row.kind, collapsed else {
      return nil
    }
    let count = panes == 1 ? "1 hidden pane" : "\(panes) hidden panes"
    return tally.isEmpty ? count : "\(count) · \(tally)"
  }

  /// A pane row's second line: what a waiting agent waits on, which says more than its title
  /// while it waits, and otherwise the core's - unless the pane's machine cannot be reached,
  /// when the line says so and what the pane was doing before, rather than a title that reads
  /// like a live agent's.
  public static func subtitle(_ subtitle: String, agent: PaneAgent) -> String {
    if agent.state == "unreachable" {
      return agent.lastState.isEmpty ? "unreachable" : "unreachable · was \(agent.lastState)"
    }
    return agent.state == "waiting" && !agent.waiting.isEmpty
      ? "waiting on \(agent.waiting)" : subtitle
  }

  /// A small mark at a pane row's trailing edge. Each is there only when it says something, so
  /// a row with nothing to add stays the row it always was.
  public enum Accessory: Equatable {
    /// Zeno cannot read the agent's screen, so its state is only its own word.
    case unreadable
    /// The state shown is what a program in the pane wrote (OSC 7501), not what Zeno read. Drawn
    /// apart from the state's own words, where the program cannot write.
    case programReported
    /// A bell nobody has heard.
    case bell
    /// Sub-agents running, as a count like Mail's unread one.
    case subagents(Int)
    /// How full the agent's context is, from 0 to 100, as a ring.
    case context(Float)
    /// Nothing about the pane is raised for the person.
    case quiet
    /// The pane's agent is in the group whose conversation the window shows.
    case member
    /// The conversation with this pane's agent, as an envelope that opens it, with what is unread
    /// and how much of that is to the person.
    case conversation(unread: Int, toYou: Int)
    /// How many panes a folded Hidden caption is over.
    case hiddenPanes(Int)
    /// Whether the Hidden caption is folded, as the chevron a click on it turns.
    case disclosure(collapsed: Bool)
  }

  /// The marks a row carries, left to right. The ones that ask somebody to look come first,
  /// nearest the name; the gauges, which are read rather than noticed, sit at the edge where a
  /// column of them lines up down the list.
  public static func accessories(of row: Row) -> [Accessory] {
    if case .hidden(let panes, _, let collapsed) = row.kind {
      return (collapsed ? [.hiddenPanes(panes)] : []) + [.disclosure(collapsed: collapsed)]
    }
    guard let agent = row.agent else { return [] }
    var marks: [Accessory] = []
    if let conversation = row.conversation {
      marks.append(.conversation(unread: conversation.unread, toYou: conversation.toYou))
    }
    if row.member { marks.append(.member) }
    if row.quiet { marks.append(.quiet) }
    // The rest are about the agent as it is now, which nobody can say for a pane whose machine
    // cannot be reached: a context ring on a rebooted devenv's agent reads as an agent alive.
    if agent.state == "unreachable" { return marks }
    if agent.unreadable { marks.append(.unreadable) }
    if agent.displayProgramStatus?.isCommand == false { marks.append(.programReported) }
    if agent.rang { marks.append(.bell) }
    if agent.subagents > 0 { marks.append(.subagents(agent.subagents)) }
    if let used = agent.contextUsed { marks.append(.context(min(max(used, 0), 100))) }
    return marks
  }

  /// How far a context ring has moved from its empty colour toward its full one, 0 to 1, for a
  /// context `used` percent full.
  ///
  /// Continuous rather than a step at a threshold, so a glance says how close an agent is to
  /// compacting and not only whether it has passed some line. Squared so that most of the move
  /// happens in the top half: a context half full is a quarter of the way along and still
  /// reads as calm, while 80% is past halfway and 90% is nearly the full colour, which is
  /// about where harnesses compact.
  public static func contextBlend(used: Float) -> CGFloat {
    let fraction = CGFloat(min(max(used, 0), 100) / 100)
    return fraction * fraction
  }

  /// The progress a pane's row and header draw, if any.
  ///
  /// Three things can say it, and the first that does wins: a plugin's status from
  /// `pane:decorate`, then the program status a program reports with OSC 7501, then OSC 9;4. A
  /// plugin is somebody's own choice of what to show, and OSC 7501 is the newer and richer of the
  /// two escapes, which a program writing both means to be read. A percentage or a failure is worth
  /// a bar; indeterminate OSC 9;4 progress is some agents' way of saying they are working, which
  /// the dot already says.
  public static func progress(of row: Row) -> PaneAgent.Progress? {
    guard let agent = row.agent else { return nil }
    if let status = agent.pluginStatus, status.hasProgressPercent {
      return .init(state: "running", percent: Int(min(status.progressPercent, 100)))
    }
    if let program = agent.progressReport, let percent = program.progressPercent {
      return .init(
        state: program.state == "error" ? "error" : "running", percent: Int(min(percent, 100)))
    }
    guard let progress = agent.progress else { return nil }
    switch progress.state {
    case "error": return progress
    case "running", "paused": return progress.percent == nil ? nil : progress
    default: return nil
    }
  }

  /// What the envelope on a row says on hover and to VoiceOver.
  public static func conversationLine(_ conversation: Conversation) -> String {
    switch (conversation.unread, conversation.toYou) {
    case (0, _): return "your conversation with it"
    case (let unread, 0): return "\(unread) unread in your conversation with it"
    case (let unread, let toYou):
      return "\(unread) unread in your conversation with it, \(toYou) to you"
    }
  }

  /// What hovering a pane row says, and what VoiceOver reads for it: the label, what its agent
  /// is doing, and everything it said about itself, one line each. The row itself is a glance;
  /// this is the look.
  public static func details(of row: Row) -> String {
    var lines = [row.label]
    // A renamed pane's label is its given name, so the callsign is said on its own.
    if !row.callsign.isEmpty, !row.givenName.isEmpty {
      lines.append("callsign \(row.callsign)")
    }
    if !row.directory.isEmpty { lines.append(abbreviated(row.directory, home: row.home)) }
    if let machine = row.machine { lines.append("on \(machine.daemon)") }
    if let notice = row.typeNotice { lines.append(notice.text) }
    guard let agent = row.agent else {
      if !row.stateLine.isEmpty { lines.append(row.stateLine) }
      return lines.joined(separator: "\n")
    }
    var state = agent.state
    if agent.state == "unreachable" {
      // What follows is what the agent said before, and has to read as that.
      state = "its machine cannot be reached"
      if !agent.lastState.isEmpty { state += "; it was \(agent.lastState) when last heard from" }
    } else if agent.reported, agent.stateUnderQuestion == nil {
      state += ", as the agent reports"
    }
    if row.hasAgent || agent.state != "unknown" {
      lines.append(state)
    }
    if agent.state != "unreachable", !agent.programStatus.isEmpty {
      lines.append("Program status")
      lines.append(contentsOf: agent.programStatus.map(\.detail))
    }
    if agent.state != "unreachable" {
      lines.append(contentsOf: agent.decorations.map(\.text))
    }
    if let unread = agent.unreadInput {
      let since = Date(timeIntervalSince1970: TimeInterval(unread.sinceMS) / 1000)
      let at = since.formatted(date: .omitted, time: .shortened)
      let waiting = unread.bytes == 1 ? "1 byte is" : "\(unread.bytes) bytes are"
      lines.append(
        "\(unread.program) (pid \(unread.pid)) has not read its input since \(at) - \(waiting) waiting"
      )
    }
    if agent.unreadable { lines.append("Zeno cannot read this agent's screen") }
    if agent.state != "unreachable", agent.displayProgramStatus?.isCommand == false {
      lines.append("Its state is what a program in the pane wrote, not what Zeno read")
    }
    if agent.adapter == "silent" {
      lines.append("its adapter is not reporting (zeno docs harnesses)")
    }
    if !agent.waiting.isEmpty { lines.append("waiting on \(agent.waiting)") }
    if agent.closesAfterTurn { lines.append("closes after this turn") }
    if agent.state == "crashed" {
      lines.append(agent.crash.isEmpty ? "its agent crashed" : "its agent crashed: \(agent.crash)")
      if !agent.crashReport.isEmpty {
        let label = agent.crashReport.hasSuffix(".ips") ? "crash report" : "core dump"
        lines.append("\(label): \(agent.crashReport)")
      }
    }
    // A title is a live agent's word, so a pane whose machine cannot be reached leaves it out.
    if !row.title.isEmpty && agent.state != "unreachable" { lines.append(row.title) }
    if !row.helpers.isEmpty { lines.append(helpersSummary(row.helpers)) }
    if let used = agent.contextUsed { lines.append("\(Int(used.rounded()))% of its context used") }
    switch agent.subagents {
    case 0: break
    case 1: lines.append("1 sub-agent running")
    default: lines.append("\(agent.subagents) sub-agents running")
    }
    if !agent.model.isEmpty {
      lines.append(agent.effort.isEmpty ? agent.model : "\(agent.model) · \(agent.effort)")
    }
    if let cost = agent.costUSD { lines.append(String(format: "$%.2f so far", cost)) }
    if agent.rang { lines.append("the bell rang") }
    if row.member { lines.append("in the conversation shown") }
    if let conversation = row.conversation {
      lines.append(conversationLine(conversation))
    }
    return lines.joined(separator: "\n")
  }

  /// Whether dragging one pane onto a row is a gesture Zeno can carry out.
  ///
  /// Here rather than in the view so that the rule is testable: a decision inside
  /// `validateDrop` is a decision no test can reach.
  ///
  /// **A drop on a pane row or a tab caption may cross machines.** The pane stays a process on
  /// its own machine; what changes is where it sits, beside the row's pane or in the caption's
  /// tab, and a tab is one tree over every machine it spans (MIP-8, section 6; Fencil:
  /// spanning-tab-merge-and-window-writes).
  ///
  /// A machine's row is not a place a pane can go: it names no tab, and dropping onto a machine
  /// that already holds the pane would mean nothing at all.
  ///
  /// Dropping a row on itself is legal and does nothing, which is what an accidental drag is.
  ///
  /// A hidden pane's row is not one either: landing beside it would hide the pane dropped, which
  /// nobody dragging a row means.
  public static func canArrange(_ pane: PaneKey, onto row: Row) -> Bool {
    if row.isTab {
      return true
    }
    return row.pane != nil && !row.hidden && !row.quickTerminal
  }

  /// A tab's caption takes the tab with it to reorder or move to another window.
  public static func draggedTab(of row: Row) -> String? {
    row.isTab ? row.tab : nil
  }

  /// Where a dragged tab is dropped in a window's tab list.
  public enum TabPlacement: Equatable {
    case before(String)
    case after(String)
    case end
  }

  /// The table insertion target and resulting placement for a dragged tab.
  public struct TabDrop: Equatable {
    public let dropRow: Int
    public let dropOperation: NSTableView.DropOperation
    public let placement: TabPlacement

    public init(
      dropRow: Int, dropOperation: NSTableView.DropOperation, placement: TabPlacement
    ) {
      self.dropRow = dropRow
      self.dropOperation = dropOperation
      self.placement = placement
    }
  }

  /// Maps a table drop proposal for `tab` to the tab-boundary insertion line and placement, or
  /// `nil` when dropping there would leave `tab` where it already sits.
  public static func tabDrop(
    tab: String, in rows: [Row], proposedRow: Int, operation: NSTableView.DropOperation
  ) -> TabDrop? {
    var blocks: [(tab: String, range: Range<Int>)] = []
    var index = 0
    while index < rows.count {
      guard rows[index].isTab else {
        index += 1
        continue
      }
      let tabID = rows[index].tab
      var end = index + 1
      while end < rows.count, !rows[end].isTab, rows[end].tabBlock != nil {
        end += 1
      }
      blocks.append((tab: tabID, range: index..<end))
      index = end
    }
    guard let first = blocks.first, let last = blocks.last else {
      return TabDrop(dropRow: -1, dropOperation: .on, placement: .end)
    }

    let draggedIndex = blocks.firstIndex { $0.tab == tab }
    let slot: Int
    if proposedRow < 0 || proposedRow >= last.range.upperBound {
      slot = blocks.count
    } else if proposedRow < first.range.lowerBound {
      slot = 0
    } else if let blockIndex = blocks.firstIndex(where: { $0.range.contains(proposedRow) }) {
      let range = blocks[blockIndex].range
      if proposedRow == range.lowerBound {
        if operation == .above {
          slot = blockIndex
        } else if range.count == 1, let draggedIndex, draggedIndex < blockIndex {
          slot = blockIndex + 1
        } else {
          slot = blockIndex
        }
      } else {
        let mid = range.lowerBound + range.count / 2
        if proposedRow < mid || (proposedRow == mid && operation == .above && range.count > 2) {
          slot = blockIndex
        } else {
          slot = blockIndex + 1
        }
      }
    } else {
      slot = blocks.firstIndex { $0.range.lowerBound >= proposedRow } ?? blocks.count
    }

    if let draggedIndex, slot == draggedIndex || slot == draggedIndex + 1 {
      return nil
    }
    if slot < blocks.count {
      let target = blocks[slot]
      return TabDrop(
        dropRow: target.range.lowerBound, dropOperation: .above, placement: .before(target.tab))
    }
    return TabDrop(
      dropRow: last.range.upperBound, dropOperation: .above, placement: .after(last.tab))
  }

  /// What a drop onto this window's list is asking for.
  public enum Drop: Equatable {
    /// A tab from this window or another, to reorder or move here.
    case tab(String)
    /// A pane from this window or another, to arrange onto the row it was dropped on.
    case pane(PaneKey)
  }

  public static func drop(tab: String?, pane: PaneKey?, fromThisApp: Bool) -> Drop? {
    guard fromThisApp else { return nil }
    if let pane { return .pane(pane) }
    return tab.map(Drop.tab)
  }

  /// The dot beside a row, and whether to draw one at all.
  ///
  /// The same colors the pane borders use, because they are the same states and a
  /// sidebar that disagreed with the window beside it would be worse than no sidebar. Unlike
  /// a border, the dot is drawn for every state including idle: a border exists to be
  /// noticed against a resting default, where a list with gaps in a column reads as missing
  /// data rather than as calm.
  @MainActor
  public static func dotColor(state: String) -> NSColor {
    PaneAppearance.borderColor(state: state)
  }

  /// The context ring's colour with nothing used: the grey its row's other quiet marks use.
  public static let contextEmptyColor = NSColor.secondaryLabelColor

  /// The context ring's colour with all of it used. Red because no agent state is red, so a
  /// nearly full ring cannot be read as an agent asking for something - which the orange it
  /// replaced could, being `blocked`'s.
  public static let contextFullColor = NSColor.systemRed

  /// What a context ring `used` percent full is painted in, between `[colors] context_empty`
  /// and `context_full`, or the defaults above for whichever end the file left out.
  ///
  /// Only meaningful under a drawing appearance, because both default ends are dynamic: each is
  /// resolved to sRGB for the appearance current at the call and then mixed, alpha included,
  /// since the grey is partly transparent and the red is not.
  @MainActor
  public static func contextColor(used: Float) -> NSColor {
    let chrome = PaneAppearance.configured
    let empty = chrome.contextEmpty.flatMap(NSColor.init(hex:)) ?? contextEmptyColor
    let full = chrome.contextFull.flatMap(NSColor.init(hex:)) ?? contextFullColor
    guard let from = empty.usingColorSpace(.sRGB), let to = full.usingColorSpace(.sRGB) else {
      return empty
    }
    let blend = contextBlend(used: used)
    let mix = { (a: CGFloat, b: CGFloat) in a + (b - a) * blend }
    return NSColor(
      srgbRed: mix(from.redComponent, to.redComponent),
      green: mix(from.greenComponent, to.greenComponent),
      blue: mix(from.blueComponent, to.blueComponent),
      alpha: mix(from.alphaComponent, to.alphaComponent))
  }

  /// How tall a row is.
  ///
  /// **A few heights, and deliberately not a function of how long the text is.** A list of fifteen
  /// agents is read by scanning it, so a height that varied with what an agent happened to be
  /// writing would move every row below it each time one of them wrote a longer sentence. What
  /// moves a row is a whole line arriving or going away.
  ///
  /// A pane's entry is its callsign's line and the line saying its state and directory, with a
  /// task line between them when it has a name or a title, and a line of pills under them when it
  /// has helpers (Fencil `agent-list-rows`). A helper listed under an open
  /// entry is one line, and so is a caption; a machine's heading saying what its restart cost is
  /// two.
  public static let oneLine: CGFloat = 20
  public static let twoLines: CGFloat = 40
  public static let helperLine: CGFloat = 22
  public static let entry: CGFloat = 42
  public static let taskLine: CGFloat = 16
  public static let pillsLine: CGFloat = 15
  public static func height(of row: Row) -> CGFloat {
    guard row.isPane else { return row.subtitle.isEmpty ? oneLine : twoLines }
    if row.isHelper { return helperLine }
    return entry + (hasTaskLine(row) ? taskLine : 0) + (row.helpers.isEmpty ? 0 : pillsLine)
  }

  /// Whether a pane's entry has a task line. Its marks do not earn it one: they come and go with
  /// what the agent is doing, a bell or a sub-agent, and a row must not move for that, so an entry
  /// with no name and no title draws them at the end of its state line.
  public static func hasTaskLine(_ row: Row) -> Bool {
    row.isPane && !row.isHelper && !row.taskLine.isEmpty
  }

  /// What the list has to be told when the rows come out different.
  ///
  /// Two answers rather than one, because a table treats them as two questions. `redraw` is
  /// the positions whose contents moved. `remeasure` is the subset whose *height* moved with
  /// them, and it is separate because redrawing a row rebuilds its view inside the frame it
  /// already had - the height it was last measured at stands until something asks for it
  /// again. A row that gains its second line and is only redrawn draws two lines in a
  /// one-line frame.
  ///
  /// Nil means the shape of the list moved - a pane opened, a tab closed, a drag reordered
  /// them - so the rows are not the same rows and comparing them by position would compare
  /// different things. The whole list wants redrawing then, which measures it too.
  ///
  /// Here rather than in the view for the reason `height(of:)` and `widths(in:shown:)` are:
  /// a decision inside a redraw is a decision no test can reach.
  public static func changes(from previous: [Row], to fresh: [Row]) -> (
    redraw: IndexSet, remeasure: IndexSet
  )? {
    guard previous.count == fresh.count else { return nil }
    let redraw = IndexSet(fresh.indices.filter { previous[$0] != fresh[$0] })
    let remeasure = redraw.filteredIndexSet { height(of: previous[$0]) != height(of: fresh[$0]) }
    return (redraw, remeasure)
  }

  /// How wide the list is until the core has said otherwise. The core holds the real answer,
  /// which is whatever the list was last dragged to.
  public static let width: CGFloat = 200

  /// The window width below which the list is put away altogether, whatever it was dragged to.
  public static let minimumWindow: CGFloat = 400

  /// How wide the list is, and how much is left for panes.
  ///
  /// Here rather than on the view because it is arithmetic, and arithmetic inside `layout`
  /// is arithmetic no test can call. A window too narrow to hold both gives the list up
  /// rather than squeezing the panes to nothing - the terminals are what the app is for, and
  /// a two-column sidebar beside a two-column pane helps nobody.
  ///
  /// Two ways to end up with no list, and they are not the same thing. `shown` is what the
  /// core was asked for and remembers; the width check is this window being too small right
  /// now. A window narrowed until the list disappears and then widened again gets it back,
  /// because nothing about that was a decision.
  ///
  /// `wanted` is the width the list was dragged to. It gets at most half the window, so a list
  /// dragged wide in a big window narrows as the window does instead of taking the panes' room,
  /// and the window gives the list up below `minimumWindow`, whatever it was dragged to.
  ///
  /// The list's width is a whole number of points because the panes start where it ends. A
  /// terminal surface at a fractional x is resampled by the compositor, and every glyph in it
  /// comes out blurred.
  public static func widths(in total: CGFloat, shown: Bool = true, wanted: CGFloat = width) -> (
    sidebar: CGFloat, regions: CGFloat
  ) {
    guard shown, total >= minimumWindow else { return (0, max(0, total)) }
    let sidebar = min(wanted, total / 2).rounded(.down)
    return (sidebar, total - sidebar)
  }
}

/// The list down the side of the window.
///
/// A table rather than a stack of views, because it is a list of a few dozen rows that wants
/// selection and scrolling, and AppKit already has all three.
@MainActor
public final class SidebarView: NSView {
  /// Called when somebody picks a pane, meaning they want the keyboard there.
  ///
  /// A request, like every other click in this app: the core decides what focusing a pane no
  /// region is showing means, and the window changes when the view that comes back says so.
  public var onPanePicked: ((PaneKey) -> Void)?

  /// Called when somebody picks a tab caption, meaning they want to be looking at that tab.
  ///
  /// The mouse's half of what next-tab does with the keyboard. Names the tab rather than
  /// numbering it: the numbers name panes, and a click already knows which caption it hit.
  public var onTabPicked: ((String) -> Void)?

  /// Called when somebody clicks a tab caption's fold control, with the tab and whether they are
  /// asking to fold it. The core keeps the answer and sends it back on the roster.
  public var onTabFolded: ((String, Bool) -> Void)?

  /// Called when somebody picks a machine's row, meaning they want a pane on it.
  ///
  /// The only way into a machine holding nothing, and what makes it safe for Zeno to stop
  /// giving every machine a column of its own: a machine you have finished with stays empty,
  /// and one row gets you back (kan a_2HpkpfIfq, a_2I6h18OU6).
  public var onMachinePicked: ((String) -> Void)?
  /// A group picked from an agent's envelope or the Needs you strip, by its daemon and name:
  /// shows its conversation.
  public var onGroupPicked: ((String, String) -> Void)?

  /// The human's groups, drawn on their agents' rows on the next
  /// `apply(roster:agents:keyboard:)`.
  public var groups: [SidebarModel.MessageGroup] = []

  /// The panes of the members of the group whose conversation the window shows, empty while it
  /// shows its panes. Marked on the next `apply(roster:agents:keyboard:)`, like `groups`.
  public var conversationMembers: Set<PaneKey> = []

  /// Whether the Hidden caption is folded, as the core's presentation last said. Drawn on the
  /// next `apply(roster:agents:keyboard:)`, like `groups`.
  public var hiddenCollapsed = false
  /// Whether the Needs you strip is folded to one line, as the core's presentation last said.
  public var needsYouFolded = false {
    didSet { if needsYouFolded != oldValue { redrawStrip() } }
  }

  /// Who is asking for the person, in the order the core ranks them. Drawn by the strip.
  public var asking: [AskingEntry] = [] {
    didSet { if asking != oldValue { redrawStrip() } }
  }

  /// Called when somebody clicks the strip's header, with whether they are asking to fold it.
  public var onNeedsYouToggled: ((Bool) -> Void)?

  /// Called when somebody clicks the Hidden caption, with whether they are asking to fold it.
  public var onHiddenToggled: ((Bool) -> Void)?

  /// The panes whose helpers lines are open, drawn on the next `apply(roster:agents:keyboard:)`.
  /// The window's own, unlike the Hidden caption's fold: nothing outside this window reads it,
  /// and a relaunch folding them all again is the default anyway.
  public var helpersOpen: Set<PaneKey> = []

  /// Called when somebody clicks the pills on a pane's entry, with the pane and whether they are
  /// asking to open the list of its helpers.
  public var onHelpersToggled: ((PaneKey, Bool) -> Void)?

  /// Builds the menu for a right-click on an entry's pills, which is about its helpers together.
  public var onHelpersMenu: ((SidebarModel.Row) -> NSMenu?)?

  /// Called when somebody double-clicks a row, meaning they want to rename what it names.
  ///
  /// The list is where you are already looking to decide which agent is which, so it is where
  /// renaming should start. It dispatches the same action the menu item does rather than
  /// editing in place: a roster or a state arriving rebuilds every row, so an editor living
  /// inside one would be destroyed by an agent going idle mid-word.
  public var onRowRenamed: ((SidebarModel.Row) -> Void)?

  /// Called when somebody drags one agent's row onto another, meaning they want it there.
  ///
  /// A request like every other gesture here: which of the two arrangements this is - an
  /// exchange within a tab, or a move into another one - is decided in the core from where the
  /// two panes are, and the list changes when the roster that comes back says so.
  public var onPaneArranged: ((PaneKey, PaneKey) -> Void)?

  /// Called when somebody drags an agent's row onto a tab caption, meaning they want it in that
  /// tab - which may be a tab holding panes on another machine.
  ///
  /// This request names the destination tab.
  public var onPaneGrouped: ((PaneKey, String) -> Void)?

  /// Called when somebody drops a tab caption on this list, to reorder within this window or
  /// move a tab here from another window at the dropped position.
  public var onTabDropped: ((String, SidebarModel.TabPlacement) -> Void)?

  /// Called when somebody clicks a problem's remedy, meaning they want it carried out.
  public var onProblemRemedied: ((Problem) -> Void)?

  /// Builds the menu for a right-clicked row, or answers nil for none. The window's to answer,
  /// because what the menu offers depends on the bindings and the machines.
  public var onRowMenu: ((SidebarModel.Row) -> NSMenu?)?

  /// A right-clicked envelope's menu. A group has no row of its own
  /// to take Leave Group and Delete Group from, so the envelope carries them.
  public var onConversationMenu: ((SidebarModel.Conversation) -> NSMenu?)?

  public private(set) var rows: [SidebarModel.Row] = []

  /// The frames the list has settled on for its rows.
  ///
  /// Not the same question as what `heightOfRow` would answer, which is the point: a table
  /// keeps the height it was last told, and the two part company exactly when this is worth
  /// asking. So a test that reads these is checking what somebody would see rather than what
  /// this side meant.
  var drawnRows: [CGRect] {
    table.layoutSubtreeIfNeeded()
    return rows.indices.map { table.rect(ofRow: $0) }
  }

  /// Zeno's own pasteboard type, so nothing outside this window can offer a drop this
  /// accepts and nothing here accepts a file somebody dragged in from the Finder.
  static let draggedPane = PaneDrop.type

  /// A tab row, which is dragged between windows rather than within one: dropped into another
  /// window's list, it moves the tab there.
  static let draggedTab = NSPasteboard.PasteboardType("dev.zeno.tab")

  private let table = SidebarTable()
  var selectionHighlightStyle: NSTableView.SelectionHighlightStyle {
    table.selectionHighlightStyle
  }
  private let strip = NeedsYouStripView()
  private let scroll = SidebarScrollView()
  private let problemsView = ProblemsView()
  let copies = CopiesView(frame: .zero)

  /// Everything wrong with the window, as the core last said it.
  private var outstanding: [Problem] = []

  /// Which problems somebody has waved away. Not persisted: a dismissal is about this sitting
  /// rather than about the condition, and a problem still true on the next launch is one
  /// nobody has seen yet in that window.
  private var dismissed: Set<String> = []

  /// What the area at the foot is showing, kept so a dismissal knows what it dismissed.
  public private(set) var problems: ProblemsModel.Display = .nothing

  public override init(frame: NSRect) {
    super.init(frame: frame)
    let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("pane"))
    column.resizingMask = .autoresizingMask
    table.addTableColumn(column)
    table.headerView = nil
    // Custom rather than `.small`, because a row is one line or two depending on whether its
    // agent said what it is working on, and a table with a size style of its own ignores what
    // `heightOfRow` answers.
    table.rowSizeStyle = .custom
    // A table left to choose its own style insets every row 16 points from each edge, which at
    // 200 points is a sixth of the list. A row keeps its own margins instead.
    table.style = .fullWidth
    // No gap between rows: the tab on screen's raised panel is drawn a row at a time and has to
    // read as one rectangle.
    table.intercellSpacing = .zero
    // A row draws its own inset card for the pane being typed into. AppKit's highlight would be a
    // second, full-width one behind it, left grey because the table never takes the keyboard.
    table.selectionHighlightStyle = .none
    table.backgroundColor = .clear
    table.dataSource = self
    table.delegate = self
    table.target = self
    table.action = #selector(rowClicked)
    table.doubleAction = #selector(rowDoubleClicked)
    table.modifiedRowClick = { [weak self] in self?.modifiedRowClick($0, $1) ?? false }
    table.registerForDraggedTypes([SidebarView.draggedPane, SidebarView.draggedTab])
    table.rowMenu = { [weak self] row in
      guard let self, self.rows.indices.contains(row), !self.rows[row].quickTerminal else {
        return nil
      }
      return self.onRowMenu?(self.rows[row])
    }
    // All Zeno windows share one process, so AppKit treats moves between them as local.
    table.setDraggingSourceOperationMask(.move, forLocal: true)

    scroll.documentView = table
    scroll.hasVerticalScroller = true
    scroll.autohidesScrollers = true
    scroll.drawsBackground = false
    scroll.frame = bounds
    addSubview(scroll)
    scroll.contentView.postsBoundsChangedNotifications = true
    NotificationCenter.default.addObserver(
      self, selector: #selector(listScrolled), name: NSView.boundsDidChangeNotification,
      object: scroll.contentView)
    strip.onPanePicked = { [weak self] in self?.onPanePicked?($0) }
    strip.onGroupPicked = { [weak self] in self?.onGroupPicked?($0, $1) }
    strip.onFoldToggled = { [weak self] in self?.onNeedsYouToggled?($0) }
    strip.onCardsMoved = { [weak self] in self?.onRowsMoved?() }
    addSubview(strip)

    problemsView.onDismiss = { [weak self] in
      guard let self, case .raised(let showing) = self.problems else { return }
      self.dismissed.formUnion(showing.map(\.key))
      self.redrawProblems()
    }
    problemsView.onRemedy = { [weak self] problem in
      self?.onProblemRemedied?(problem)
    }
    problemsView.onReveal = { [weak self] in
      self?.dismissed.removeAll()
      self?.redrawProblems()
    }
    addSubview(problemsView)
    addSubview(copies)
  }

  /// Tells the roster what is wrong with the window.
  ///
  /// The list and the problems arrive separately because they change on completely different
  /// schedules - a roster moves whenever a pane does, and a problem is rare - so joining them
  /// here is the same arrangement the states already use.
  public func apply(problems: [Problem]) {
    outstanding = problems
    dismissed = ProblemsModel.retained(dismissed: dismissed, outstanding: problems)
    redrawProblems()
  }

  func apply(copies running: [RunningCopy]) {
    copies.show(running)
    needsLayout = true
  }

  private func redrawProblems() {
    problems = ProblemsModel.display(problems: outstanding, dismissed: dismissed)
    problemsView.show(problems)
    needsLayout = true
  }

  var windowHeaderHeightPoints: CGFloat = 0 {
    didSet { if windowHeaderHeightPoints != oldValue { needsLayout = true } }
  }

  /// Splits the sidebar between the list, the running copies and whatever is wrong with the window.
  ///
  /// Hand-laid rather than autoresized because the problems area's height depends on how long
  /// its message is at this width, and an autoresizing mask cannot ask that question. The list
  /// gets everything left, which is all of it in the common case where nothing is wrong.
  public override func layout() {
    super.layout()
    let wanted = problemsView.height(forWidth: bounds.width)
    let problemsHeight = min(wanted, bounds.height)
    problemsView.frame = CGRect(x: 0, y: 0, width: bounds.width, height: problemsHeight)
    let copiesHeight = min(copies.heightPoints, bounds.height - problemsHeight)
    copies.frame = CGRect(x: 0, y: problemsHeight, width: bounds.width, height: copiesHeight)
    let height = problemsHeight + copiesHeight
    // The list from the top, and the strip under it, over the copies and the problems. Under
    // rather than over, so that a card arriving or leaving does not move a single row of the list
    // (Fencil `needs-you-strip`).
    let below = min(
      strip.height(forWidth: bounds.width, limit: (bounds.height * Self.stripShare).rounded(.down)),
      max(0, bounds.height - height - windowHeaderHeightPoints))
    let stripFrame = CGRect(x: 0, y: height, width: bounds.width, height: below)
    if strip.frame != stripFrame {
      strip.frame = stripFrame
      onRowsMoved?()
    }
    scroll.frame = CGRect(
      x: 0, y: height + below, width: bounds.width,
      height: max(0, bounds.height - height - below - windowHeaderHeightPoints))
    revealKeyboard()
  }

  /// Where the list of agents is, beside the strip and the problems.
  var listFrame: CGRect { scroll.frame }

  func isRowInSight(for pane: PaneKey) -> Bool {
    guard let row = rows.firstIndex(where: { $0.isPane && $0.pane == pane }) else { return false }
    return table.visibleRect.contains(table.rect(ofRow: row))
  }

  func scrollToEnd() {
    table.scrollRowToVisible(rows.count - 1)
  }

  /// How wide the scroll view lets the list's rows be.
  var rowSpace: CGFloat { scroll.contentSize.width }

  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  /// Redraws every row against the colours in force, after the config file was read again.
  ///
  /// Whole rather than diffed, unlike everything else here: the rows have not changed, only
  /// what they are painted in, so the diff that keeps a fifteen-row list from flickering on
  /// every agent transition would correctly decide there was nothing to do.
  public func reloadColors() {
    needsDisplay = true
    table.reloadData()
    strip.recolor()
  }

  public override func draw(_ dirtyRect: NSRect) {
    super.draw(dirtyRect)
    ChromePalette.current(for: effectiveAppearance).list.background.color.setFill()
    NSBezierPath(rect: dirtyRect).fill()
  }

  public override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    needsDisplay = true
  }

  /// Redraws the rows that would come out different, and only those.
  ///
  /// This is called on every agent transition, which is the most frequent thing that happens
  /// in a window full of agents - and one pane blinking used to reload the whole table, so
  /// AppKit threw away and rebuilt the view for every visible row to show a change on one of
  /// them. The core is careful about exactly this: an agent-state change is deliberately
  /// excluded from the republish path so that it costs that change and not a walk of every
  /// pane (`architecture.md`, fast is a feature), and the sidebar was undoing that
  /// downstream.
  ///
  /// A changed row is shown again in the view it already has, rather than reloaded. Reloading
  /// even one row builds its view from nothing, and that construction was most of what a focus
  /// change cost the main thread (kan a_2WEaf4xGg). A row with no view loaded - scrolled out of
  /// sight - needs nothing, because the table asks for it from `rows` when it comes back.
  ///
  /// A whole reload is still right when the shape of the list moves - a pane opened, a tab
  /// closed, rows reordered by a drag - because then the rows are not the same rows and
  /// comparing them position by position would be comparing different things. That case is
  /// rare; a state blinking is not.
  ///
  /// **Showing a row again does not re-measure it.** It draws inside the frame the row already
  /// had, and `noteHeightOfRows` is the only thing that makes a table ask again. Skipping it is
  /// how a pane whose agent titles itself came to draw two lines in a one-line frame until
  /// something unrelated reloaded the lot.
  ///
  /// Instantly rather than animated: a note animates by default, and a row growing under
  /// somebody reading the list is the movement the two heights exist to avoid.
  public func apply(roster: Roster, agents: [PaneKey: PaneAgent], keyboard: PaneKey? = nil) {
    if keyboard != inputs?.keyboard { unrevealed = keyboard }
    inputs = (roster, agents, keyboard)
    redraw()
  }

  /// The title a URL canvas's page gives itself, or nil once it gives none, for the row of a
  /// canvas nobody titled.
  func apply(pageTitle: String?, for pane: PaneKey) {
    guard pageTitles[pane] != pageTitle else { return }
    pageTitles[pane] = pageTitle
    redraw()
  }

  /// The pane the keyboard has moved to, until the list has scrolled to its row. A new pane has
  /// the keyboard before it has a row. Only a move scrolls the list, so that somebody who scrolled
  /// it elsewhere is left there while states change.
  private var unrevealed: PaneKey?

  private func revealKeyboard() {
    guard unrevealed != nil, unrevealed == inputs?.keyboard,
      let row = rows.firstIndex(where: \.hasKeyboard)
    else { return }
    unrevealed = nil
    table.scrollRowToVisible(row)
  }

  private var pageTitles: [PaneKey: String] = [:]

  /// What the list was last given, kept so that a minute passing can draw it again.
  private var inputs: (roster: Roster, agents: [PaneKey: PaneAgent], keyboard: PaneKey?)?
  var activeZoom: (tab: String, paneIDs: Set<String>)?

  /// The time rows measure how long a state has held against. Replaceable so that a test can let
  /// a minute pass without waiting for one.
  var clock: () -> Date = { Date() }

  /// How many rows have been drawn since this list was made, counting a whole reload as every
  /// row. What the cost of a change is measured in: a state change should be one, an unchanged
  /// roster none.
  private(set) var redrawCount = 0

  /// How many of the strip's cards have been drawn, counted the way `redrawCount` counts rows.
  var stripRedrawCount: Int { strip.redrawCount }

  /// The strip, so a test can read what it draws.
  var needsYou: NeedsYouStripView { strip }

  /// The event being handled, which says how many clicks the press under way makes.
  var currentEvent: () -> NSEvent? = { NSApp?.currentEvent }

  /// Takes the later presses of a double click that began on a Needs you card, wherever in the
  /// sidebar they land: with the card gone, that can be an agent's row, which a double click
  /// renames.
  override public func hitTest(_ point: NSPoint) -> NSView? {
    let hit = super.hitTest(point)
    guard let press = currentEvent(), press.type == .leftMouseDown else { return hit }
    if press.clickCount == 1 { strip.clicksBeganAfresh() }
    return strip.pickedByThisClick && hit != nil ? self : hit
  }

  /// Whether some row or card shows how long a state has held, which is whether a minute passing
  /// can change what the list draws.
  var showsTime: Bool {
    rows.contains(where: SidebarModel.showsTime(in:)) || NeedsYouModel.showsTime(strip.cards)
  }

  /// Called after the rows were drawn, for whoever keeps the minute counted.
  var onShowsTimeChanged: (() -> Void)?

  private func redraw() {
    guard let inputs else { return }
    let fresh = SidebarModel.rows(
      roster: inputs.roster, agents: inputs.agents, keyboard: inputs.keyboard, groups: groups,
      hiddenCollapsed: hiddenCollapsed, helpersOpen: helpersOpen, members: conversationMembers,
      now: clock(), activeZoom: activeZoom, pageTitles: pageTitles)
    let previous = rows
    rows = fresh
    defer { onShowsTimeChanged?() }
    redrawStrip(notifying: false)
    guard let changed = SidebarModel.changes(from: previous, to: fresh) else {
      redrawCount += fresh.count
      table.reloadData()
      onRowsMoved?()
      return
    }
    redrawCount += changed.redraw.count
    for index in changed.redraw {
      rowView(at: index)?.show(fresh[index])
    }
    guard !changed.remeasure.isEmpty else { return }
    NSAnimationContext.runAnimationGroup { context in
      context.duration = 0
      table.noteHeightOfRows(withIndexesChanged: changed.remeasure)
    }
    onRowsMoved?()
  }

  /// Draws the strip from the asking list and what the list was last given, and gives it the room.
  private func redrawStrip(notifying: Bool = true) {
    guard let inputs else { return }
    let cards = NeedsYouModel.cards(
      entries: asking, roster: inputs.roster, agents: inputs.agents, groups: groups, now: clock())
    strip.show(cards: cards, folded: needsYouFolded)
    needsLayout = true
    if notifying { onShowsTimeChanged?() }
  }

  /// The most of the sidebar the strip may take, so that a long list of askers leaves the agents
  /// listed under it somewhere to be seen.
  static let stripShare: CGFloat = 0.45

  /// Called when a scroll, or a row or card that came, went or changed height, moved what the
  /// sidebar draws without laying out the window.
  var onRowsMoved: (() -> Void)?

  @objc private func listScrolled() { onRowsMoved?() }

  /// Where the row listing `pane` is, as part of the table drawing it, or nil when no row does.
  func overlayRow(pane: PaneKey) -> (view: NSView, rect: CGRect)? {
    overlayRow { $0.pane == pane }
  }

  /// Where the caption of tab `tab` is, or nil when no row draws it.
  func overlayRow(tab: String) -> (view: NSView, rect: CGRect)? {
    overlayRow { row in
      if case .tab = row.kind { row.tab == tab } else { false }
    }
  }

  private func overlayRow(where matches: (SidebarModel.Row) -> Bool)
    -> (view: NSView, rect: CGRect)?
  {
    guard let index = rows.firstIndex(where: matches) else { return nil }
    // The cell a row view fills, which sits in from the table's row on both sides.
    let cell = table.frameOfCell(atColumn: 0, row: index)
    // A row measures from its bottom and the table from its top.
    var card = SidebarRowView.card(
      in: CGRect(origin: .zero, size: cell.size), at: rows[index].tabBlock?.place)
    card.origin = CGPoint(x: cell.minX + card.minX, y: cell.maxY - card.maxY)
    return (table, card)
  }

  /// The view drawing a row, or nil when the table has none loaded for it.
  func rowView(at row: Int) -> SidebarRowView? {
    table.view(atColumn: 0, row: row, makeIfNecessary: false) as? SidebarRowView
  }

  /// Draws the list again against the time now, which changes only the rows showing how long a
  /// state has held. Called by the window's minute ticker, and by tests that have moved `clock`.
  func tick() {
    redraw()
  }

  @objc private func rowClicked() {
    Core.invoked(by: .pointer) { pickClickedRow() }
  }

  private func pickClickedRow() {
    let clicked = table.clickedRow
    guard rows.indices.contains(clicked) else { return }
    if rows[clicked].quickTerminal {
      Core.setQuickTerminal(visible: true)
      return
    }
    switch rows[clicked].kind {
    case .pane:
      guard let pane = rows[clicked].pane else { return }
      Core.speaking(for: shellWindowName) { Core.selectZoom(.clear) }
      onPanePicked?(pane)
    case .tab:
      onTabPicked?(rows[clicked].tab)
    case .machine:
      onMachinePicked?(rows[clicked].daemon)
    case .hidden(_, _, let collapsed):
      onHiddenToggled?(!collapsed)
    }
  }

  private func modifiedRowClick(_ index: Int, _ modifiers: NSEvent.ModifierFlags) -> Bool {
    guard rows.indices.contains(index), let key = rows[index].pane else { return false }
    let row = rows[index]
    guard !row.hidden, let tab = inputs?.roster.tabs.first(where: { $0.id == row.tab }),
      let pane = tab.panes.first(where: { $0.key == key }), pane.floatingMinimized == nil
    else { return true }

    let active = activeZoom?.tab == tab.id
    let zoomed = active ? (activeZoom?.paneIDs ?? []) : tab.zoomedPaneIDs
    Core.speaking(for: shellWindowName) {
      if zoomed.isEmpty {
        Core.selectZoom(modifiers.contains(.command) ? .toggle : .range, pane: key)
      } else if active, modifiers.contains(.command) {
        Core.toggleZoomMember(key)
      }
    }
    return true
  }

  /// A double-click asks to rename. Only a pane or a tab is Zeno's to rename: a machine's
  /// name is the config file's, and a group's is everyone's in it.
  @objc private func rowDoubleClicked() {
    let clicked = table.clickedRow
    guard rows.indices.contains(clicked), !rows[clicked].quickTerminal,
      rows[clicked].isPane || rows[clicked].isTab
    else {
      return
    }
    onRowRenamed?(rows[clicked])
  }
}

/// A scroll view whose scroller floats over what it scrolls, so that a scroller appearing never
/// narrows the rows, whichever kind macOS is set to show.
final class SidebarScrollView: NSScrollView {
  override init(frame: NSRect) {
    super.init(frame: frame)
    scrollerStyle = .overlay
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) {
    fatalError("zeno builds its views in code")
  }

  // AppKit sets this again when the preferred style changes, even after an explicit assignment.
  override var scrollerStyle: NSScroller.Style {
    get { super.scrollerStyle }
    set { super.scrollerStyle = .overlay }
  }
}

/// The list's table, which asks for a row's menu when somebody right-clicks it.
///
/// Asked per click rather than set once as the table's `menu`, because each row is about a
/// different pane or tab and a roster arriving can change which row is under the pointer.
final class SidebarTable: NSTableView {
  var rowMenu: ((Int) -> NSMenu?)?
  var modifiedRowClick: ((Int, NSEvent.ModifierFlags) -> Bool)?

  /// A row click chooses a pane, and the keyboard belongs to that pane. A table that took it
  /// kept it whenever the core had nothing to publish, and type-select spent the keys meant for
  /// the pane moving the highlight. The list has no use for keys of its own.
  ///
  /// Declined in the question a click asks first. A table ignores `refusesFirstResponder`, and
  /// by the time `becomeFirstResponder` could refuse, the pane has already given the keyboard up
  /// and the window keeps it instead.
  override var acceptsFirstResponder: Bool { false }

  override func mouseDown(with event: NSEvent) {
    let modifiers = event.modifierFlags
    if !modifiers.contains(.control), !modifiers.intersection([.command, .shift]).isEmpty,
      modifiedRowClick?(row(at: convert(event.locationInWindow, from: nil)), modifiers) == true
    {
      return
    }
    super.mouseDown(with: event)
  }

  override func menu(for event: NSEvent) -> NSMenu? {
    rowMenu?(row(at: convert(event.locationInWindow, from: nil)))
  }

  /// The drag of a pane's row, for when it leaves the window. A tab's caption has none.
  private(set) var dragOut: PaneDragOut?

  override func draggingSession(_ session: NSDraggingSession, willBeginAt screenPoint: NSPoint) {
    super.draggingSession(session, willBeginAt: screenPoint)
    let carried = session.draggingPasteboard
    dragOut =
      if carried.string(forType: SidebarView.draggedTab) == nil,
        let pane = carried.string(forType: PaneDrop.type).flatMap(PaneDrop.pane(fromPayload:)),
        let source = window?.delegate as? PaneDragSource
      {
        PaneDragOut(pane, from: source)
      } else {
        nil
      }
  }

  override func draggingSession(_ session: NSDraggingSession, movedTo screenPoint: NSPoint) {
    // Not passed to super: NSTableView declares this and does not implement it.
    dragOut?.moved(session)
  }

  override func draggingSession(
    _ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation
  ) {
    super.draggingSession(session, endedAt: screenPoint, operation: operation)
    dragOut?.ended(session, operation: operation)
    dragOut = nil
  }
}

extension SidebarView: NSTableViewDataSource, NSTableViewDelegate {
  public func numberOfRows(in tableView: NSTableView) -> Int {
    rows.count
  }

  public func tableView(
    _ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int
  ) -> NSView? {
    guard rows.indices.contains(row) else { return nil }
    let view =
      tableView.makeView(withIdentifier: SidebarRowView.identifier, owner: self)
      as? SidebarRowView ?? SidebarRowView()
    view.show(rows[row])
    view.onFoldToggled = { [weak self] row in self?.onTabFolded?(row.tab, !row.folded) }
    view.onGroupPicked = { [weak self] daemon, group in self?.onGroupPicked?(daemon, group) }
    view.onHelpersToggled = { [weak self] row in
      guard let parent = row.pane else { return }
      self?.onHelpersToggled?(parent, !row.helpersOpen)
    }
    view.onHelpersMenu = { [weak self] row in self?.onHelpersMenu?(row) }
    view.onConversationMenu = { [weak self] conversation in
      self?.onConversationMenu?(conversation)
    }
    return view
  }

  /// Daemon headings are labels, not destinations. Selecting one would move the keyboard
  /// nowhere and leave a highlight suggesting it had. A tab caption is a destination, because
  /// showing a tab is a thing this app does.
  public func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool {
    rows.indices.contains(row) && rows[row].isDestination
  }

  /// Rows are one line or two, so the table cannot use a single row height any more.
  public func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
    guard rows.indices.contains(row) else { return SidebarModel.oneLine }
    return SidebarModel.height(of: rows[row])
  }

  /// What travels with a dragged row: the pane it names, not the row it was.
  ///
  /// A row index would be the obvious payload and would be wrong. Every roster message and
  /// every agent state rebuilds the whole list, and one of those arriving mid-drag would leave
  /// the index pointing at a different agent by the time the drop lands. A key survives that,
  /// because it names the pane rather than its position.

  public func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int)
    -> NSPasteboardWriting?
  {
    guard rows.indices.contains(row), !rows[row].quickTerminal else { return nil }
    let item = NSPasteboardItem()
    if let tab = SidebarModel.draggedTab(of: rows[row]) {
      item.setString(tab, forType: SidebarView.draggedTab)
    }
    if let pane = rows[row].pane {
      item.setString(PaneDrop.payload(pane), forType: SidebarView.draggedPane)
    }
    return item.types.isEmpty ? nil : item
  }

  public func tableView(
    _ tableView: NSTableView, validateDrop info: NSDraggingInfo, proposedRow row: Int,
    proposedDropOperation operation: NSTableView.DropOperation
  ) -> NSDragOperation {
    switch drop(info) {
    case .tab(let tab):
      guard
        let target = SidebarModel.tabDrop(
          tab: tab, in: rows, proposedRow: row, operation: operation)
      else {
        return []
      }
      tableView.setDropRow(target.dropRow, dropOperation: target.dropOperation)
      return .move
    case .pane(let pane):
      // Highlight the row itself because dropping a pane arranges it relative to that row.
      guard rows.indices.contains(row), SidebarModel.canArrange(pane, onto: rows[row]) else {
        return []
      }
      if operation == .above {
        tableView.setDropRow(row, dropOperation: .on)
      }
      return .move
    case nil:
      return []
    }
  }

  public func tableView(
    _ tableView: NSTableView, acceptDrop info: NSDraggingInfo, row: Int,
    dropOperation operation: NSTableView.DropOperation
  ) -> Bool {
    switch drop(info) {
    case .tab(let tab):
      guard
        let target = SidebarModel.tabDrop(
          tab: tab, in: rows, proposedRow: row, operation: operation)
      else {
        return false
      }
      onTabDropped?(tab, target.placement)
      return true
    case .pane(let pane):
      guard rows.indices.contains(row), SidebarModel.canArrange(pane, onto: rows[row]) else {
        return false
      }
      if rows[row].isTab {
        let tab = rows[row].tab
        let alreadyInTab =
          inputs?.roster.tabs.contains { held in
            held.id == tab && held.panes.contains { $0.key == pane }
          } ?? false
        if !alreadyInTab { onPaneGrouped?(pane, tab) }
        return true
      }
      guard let onto = rows[row].pane else { return false }
      onPaneArranged?(pane, onto)
      return true
    case nil:
      return false
    }
  }

  /// What a drag means here, from what it carries and where it came from.
  private func drop(_ info: NSDraggingInfo) -> SidebarModel.Drop? {
    SidebarModel.drop(
      tab: draggedTab(info), pane: dragged(info), fromThisApp: cameFromThisApp(info))
  }

  /// The tab a drag is carrying, or nil when it is carrying something else.
  private func draggedTab(_ info: NSDraggingInfo) -> String? {
    info.draggingPasteboard.string(forType: SidebarView.draggedTab).flatMap {
      $0.isEmpty ? nil : $0
    }
  }

  /// The pane a drag is carrying, or nil when it is carrying something else.
  private func dragged(_ info: NSDraggingInfo) -> PaneKey? {
    info.draggingPasteboard.string(forType: SidebarView.draggedPane)
      .flatMap(PaneDrop.pane(fromPayload:))
  }
}
