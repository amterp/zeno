import AppKit

/// What each of Muster's actions is called on screen, and what carries it out here.
///
/// The shell's half of the vocabulary the core owns. The core says which chord asks for
/// `split_right`; this says that `split_right` is called "Split Right" and is done by
/// `MusterWindow.splitRight`. Both halves are needed to build a menu and neither belongs to
/// the other: a title is UI text, and a selector is this platform's way of dispatching.
///
/// An action the core names and this does not know is skipped rather than guessed at, so a
/// core one version ahead produces a menu missing an item rather than a crash.
@MainActor
public enum MenuActions {
  static let zoomActions = ["add_pane_to_zoom", "remove_pane_from_zoom", "unzoom_tab"]

  /// Which menu an action belongs under.
  ///
  /// The core's list is flat and stays that way - what an action does is not a question about
  /// where a menu bar puts it, and a menu bar is one platform's answer. So the grouping is
  /// here, and a shell without a menu bar ignores it.
  public enum Group: String, CaseIterable {
    /// The app menu, beside Quit, rather than a menu of its own.
    ///
    /// One group is drawn somewhere other than into a menu named after it, and this is why:
    /// quitting lives in the app menu on this platform, and an item about quitting that sat
    /// under "Window" would be somewhere nobody looks. It is still an action, published and
    /// rebindable like every other, rather than a second hard-wired item beside the first.
    case app = "muster"
    case window = "Window"
    case tab = "Tab"
    case pane = "Pane"
    case view = "View"
    case plugins = "Plugins"
    case help = "Help"
  }

  public struct Described {
    public let title: String
    public let selector: Selector
    public let group: Group

    /// Which of several near-identical items this is, for the actions that come numbered.
    ///
    /// Carried on the menu item so that going to the fourth tab is one method reading a number
    /// rather than nine methods differing by a digit. Zero for everything else, which is
    /// AppKit's own default and means nothing here.
    public let tag: Int

    public init(title: String, selector: Selector, group: Group, tag: Int = 0) {
      self.title = title
      self.selector = selector
      self.group = group
      self.tag = tag
    }
  }

  /// Keyed by the core's own name for the action.
  public static let byName: [String: Described] = {
    var table = fixed
    // The numbered chords, built rather than written out: they differ only by the digit, and
    // nine hand-written entries are nine chances for one of them to drift. In the Tab menu and
    // titled for both answers, because a first press names a tab and the next names a pane in
    // it - except in a window of one tab, where the first press names a pane.
    for number in 1...9 {
      table["numbered_chord_\(number)"] = Described(
        title: "Tab or Pane \(number)", selector: #selector(MusterWindow.pressNumberedChord(_:)),
        group: .tab, tag: number)
    }
    return table
  }()

  private static let fixed: [String: Described] = [
    "toggle_quick_terminal": Described(
      title: "Toggle Quick Terminal", selector: #selector(MusterWindow.toggleQuickTerminal(_:)),
      group: .view),
    "new_window": Described(
      title: "New Window", selector: #selector(MusterWindow.newWindow(_:)), group: .window),
    // No chord: ⌘⇧T is what a browser puts on reopening what ⌘W closed, which in Muster is a
    // pane, so it reopens a pane (`reopen_pane`). Binding it to a window would be one keystroke
    // meaning two things across two apps.
    "reopen_window": Described(
      title: "Reopen Closed Window", selector: #selector(MusterWindow.reopenWindow(_:)),
      group: .window),
    "close_window": Described(
      title: "Close Window", selector: #selector(MusterWindow.closeWindow(_:)), group: .window),
    "new_tab": Described(
      title: "New Tab", selector: #selector(MusterWindow.newTab(_:)), group: .tab),
    "next_tab": Described(
      title: "Next Tab", selector: #selector(MusterWindow.focusNextTab(_:)), group: .tab),
    "previous_tab": Described(
      title: "Previous Tab", selector: #selector(MusterWindow.focusPreviousTab(_:)), group: .tab),
    // The trailing ellipsis is the platform's promise that picking this asks something before
    // it does anything, which is what separates these two from every other item here.
    "rename_tab": Described(
      title: "Rename Tab…", selector: #selector(MusterWindow.renameTab(_:)), group: .tab),
    // No ellipsis, though it asks when the tab holds an agent: the ellipsis promises a question
    // every time, and a tab of shells closes at once, as Close Pane does.
    "close_tab": Described(
      title: "Close Tab", selector: #selector(MusterWindow.closeTab(_:)), group: .tab),
    "hide_tab": Described(
      title: "Hide Tab", selector: #selector(MusterWindow.hideTab(_:)), group: .tab),
    "split_right": Described(
      title: "Split Right", selector: #selector(MusterWindow.splitRight(_:)), group: .pane),
    "split_down": Described(
      title: "Split Down", selector: #selector(MusterWindow.splitDown(_:)), group: .pane),
    "split_left": Described(
      title: "Split Left", selector: #selector(MusterWindow.splitLeft(_:)), group: .pane),
    "split_up": Described(
      title: "Split Up", selector: #selector(MusterWindow.splitUp(_:)), group: .pane),
    "new_floating_pane": Described(
      title: "New Floating Pane", selector: #selector(MusterWindow.newFloatingPane(_:)),
      group: .pane),
    "toggle_floating_pane": Described(
      title: "Toggle Floating Pane", selector: #selector(MusterWindow.toggleFloatingPane(_:)),
      group: .pane),
    "float_pane": Described(
      title: "Float Pane", selector: #selector(MusterWindow.floatPane(_:)), group: .pane),
    "float_pane_in_window": Described(
      title: "Float Pane in Window", selector: #selector(MusterWindow.floatPaneInWindow(_:)),
      group: .pane),
    "tile_pane": Described(
      title: "Return to Splits", selector: #selector(MusterWindow.tilePane(_:)), group: .pane),
    "minimize_floating_pane": Described(
      title: "Minimize Floating Pane", selector: #selector(MusterWindow.minimizeFloatingPane(_:)),
      group: .pane),
    "restore_floating_pane": Described(
      title: "Restore Floating Pane", selector: #selector(MusterWindow.restoreFloatingPane(_:)),
      group: .pane),
    "raise_floating_pane": Described(
      title: "Bring to Front", selector: #selector(MusterWindow.raiseFloatingPane(_:)), group: .pane
    ),
    "lower_floating_pane": Described(
      title: "Send to Back", selector: #selector(MusterWindow.lowerFloatingPane(_:)), group: .pane),
    "rename_pane": Described(
      title: "Rename Pane…", selector: #selector(MusterWindow.renamePane(_:)), group: .pane),
    // No ellipsis: it asks nothing first. What to keep is the CLI's to say.
    "compact_pane": Described(
      title: "Compact Agent", selector: #selector(MusterWindow.compactAgent(_:)), group: .pane),
    // No ellipsis: it asks nothing first, as Compact does. The harness keeps the old
    // conversation, which its own resume brings back.
    "clear_pane": Described(
      title: "Clear Context", selector: #selector(MusterWindow.clearAgent(_:)), group: .pane),
    // An ellipsis: it asks first whenever ending the agent would cost something
    // (`RestartQuestion`).
    "restart_agent": Described(
      title: "Restart Agent…", selector: #selector(MusterWindow.restartAgent(_:)), group: .pane),
    "mark_unread": Described(
      title: "Mark as Unread", selector: #selector(MusterWindow.markUnread(_:)), group: .pane),
    // No ellipsis: it asks nothing before doing it. The name a tab could be given belongs to
    // the CLI's `--name`, because a chord means "get this out of the split" and a sheet in the
    // way of that is a sheet nobody wanted.
    "move_pane_to_new_tab": Described(
      title: "Move Pane to New Tab", selector: #selector(MusterWindow.movePaneToNewTab(_:)),
      group: .pane),
    "hide_pane": Described(
      title: "Hide Pane", selector: #selector(MusterWindow.hidePane(_:)), group: .pane),
    // A checkmark rather than two titles, as a toggle is drawn everywhere else on the platform.
    "quiet_pane": Described(
      title: "Quiet Pane", selector: #selector(MusterWindow.quietPane(_:)), group: .pane),
    "close_pane": Described(
      title: "Close Pane", selector: #selector(MusterWindow.closePane(_:)), group: .pane),
    "reopen_pane": Described(
      title: "Reopen Closed Pane", selector: #selector(MusterWindow.reopenPane(_:)), group: .pane),
    "next_pane": Described(
      title: "Next Pane", selector: #selector(MusterWindow.focusNextPane(_:)), group: .pane),
    "previous_pane": Described(
      title: "Previous Pane", selector: #selector(MusterWindow.focusPreviousPane(_:)), group: .pane),
    "next_in_roster": Described(
      title: "Next in Agent List", selector: #selector(MusterWindow.focusNextInRoster(_:)),
      group: .pane),
    "previous_in_roster": Described(
      title: "Previous in Agent List",
      selector: #selector(MusterWindow.focusPreviousInRoster(_:)), group: .pane),
    "focus_left": Described(
      title: "Select Pane Left", selector: #selector(MusterWindow.focusPaneLeft(_:)), group: .pane),
    "focus_right": Described(
      title: "Select Pane Right", selector: #selector(MusterWindow.focusPaneRight(_:)), group: .pane
    ),
    "focus_up": Described(
      title: "Select Pane Above", selector: #selector(MusterWindow.focusPaneUp(_:)), group: .pane),
    "focus_down": Described(
      title: "Select Pane Below", selector: #selector(MusterWindow.focusPaneDown(_:)), group: .pane),
    "focus_asking": Described(
      title: "Select Pane Asking", selector: #selector(MusterWindow.focusPaneAsking(_:)),
      group: .pane),
    // Xcode's words for walking back through where you have been.
    "focus_back": Described(
      title: "Go Back", selector: #selector(MusterWindow.focusBack(_:)), group: .pane),
    "focus_forward": Described(
      title: "Go Forward", selector: #selector(MusterWindow.focusForward(_:)), group: .pane),
    "resize_left": Described(
      title: "Resize Pane Left", selector: #selector(MusterWindow.resizePaneLeft(_:)), group: .pane),
    "resize_right": Described(
      title: "Resize Pane Right", selector: #selector(MusterWindow.resizePaneRight(_:)),
      group: .pane),
    "resize_up": Described(
      title: "Resize Pane Up", selector: #selector(MusterWindow.resizePaneUp(_:)), group: .pane),
    "resize_down": Described(
      title: "Resize Pane Down", selector: #selector(MusterWindow.resizePaneDown(_:)), group: .pane),
    "zoom": Described(
      title: "Zoom Pane", selector: #selector(MusterWindow.zoomPane(_:)), group: .pane),
    "add_pane_to_zoom": Described(
      title: "Add to Zoom", selector: #selector(MusterWindow.addPaneToZoom(_:)), group: .pane),
    "remove_pane_from_zoom": Described(
      title: "Remove from Zoom", selector: #selector(MusterWindow.removePaneFromZoom(_:)),
      group: .pane),
    "unzoom_tab": Described(
      title: "Unzoom Tab", selector: #selector(MusterWindow.unzoomTab(_:)), group: .pane),
    "equalize_panes": Described(
      title: "Equalize Panes", selector: #selector(MusterWindow.equalizePanes(_:)), group: .pane),
    // The ellipsis for the same reason as the two renames: picking it asks something before
    // anything happens. The two steps carry none - they act on what is already being asked.
    "find": Described(
      title: "Find…", selector: #selector(MusterWindow.find(_:)), group: .pane),
    "find_next": Described(
      title: "Find Next", selector: #selector(MusterWindow.findNext(_:)), group: .pane),
    "find_previous": Described(
      title: "Find Previous", selector: #selector(MusterWindow.findPrevious(_:)), group: .pane),
    "copy_mode": Described(
      title: "Copy Mode", selector: #selector(MusterWindow.copyMode(_:)), group: .pane),
    "send_message": Described(
      title: "Send Message", selector: #selector(MusterWindow.sendMessage(_:)), group: .pane),
    "close_conversation": Described(
      title: "Close Conversation", selector: #selector(MusterWindow.closeConversation(_:)),
      group: .view),
    "scroll_to_top": Described(
      title: "Scroll to Top", selector: #selector(MusterWindow.scrollToTop(_:)), group: .view),
    "scroll_to_bottom": Described(
      title: "Scroll to Bottom", selector: #selector(MusterWindow.scrollToBottom(_:)),
      group: .view),
    "scroll_page_up": Described(
      title: "Scroll Page Up", selector: #selector(MusterWindow.scrollPageUp(_:)), group: .view),
    "scroll_page_down": Described(
      title: "Scroll Page Down", selector: #selector(MusterWindow.scrollPageDown(_:)),
      group: .view),
    "jump_to_previous_prompt": Described(
      title: "Jump to Previous Prompt", selector: #selector(MusterWindow.jumpToPreviousPrompt(_:)),
      group: .view),
    "jump_to_next_prompt": Described(
      title: "Jump to Next Prompt", selector: #selector(MusterWindow.jumpToNextPrompt(_:)),
      group: .view),
    "select_all": Described(
      title: "Select All", selector: #selector(MusterWindow.selectAllInPane(_:)), group: .pane),
    "clear_screen": Described(
      title: "Clear Screen", selector: #selector(MusterWindow.clearScreen(_:)), group: .pane),
    "reset_terminal": Described(
      title: "Reset Terminal", selector: #selector(MusterWindow.resetTerminal(_:)), group: .pane),
    "increase_font_size": Described(
      title: "Bigger Text", selector: #selector(MusterWindow.increaseFontSize(_:)), group: .view),
    "decrease_font_size": Described(
      title: "Smaller Text", selector: #selector(MusterWindow.decreaseFontSize(_:)), group: .view),
    "reset_font_size": Described(
      title: "Actual Size", selector: #selector(MusterWindow.resetFontSize(_:)), group: .view),
    "canvas_focus_url": Described(
      title: "Focus Canvas URL", selector: #selector(MusterWindow.canvasFocusURL(_:)),
      group: .pane),
    "canvas_reload": Described(
      title: "Reload Canvas Page", selector: #selector(MusterWindow.canvasReload(_:)),
      group: .pane),
    "canvas_back": Described(
      title: "Canvas Back", selector: #selector(MusterWindow.canvasBack(_:)), group: .pane),
    "canvas_forward": Described(
      title: "Canvas Forward", selector: #selector(MusterWindow.canvasForward(_:)), group: .pane),
    "toggle_sidebar": Described(
      title: "Show Agents", selector: #selector(MusterWindow.toggleSidebar(_:)),
      group: .view),
    "reload_config": Described(
      title: "Reload Configuration", selector: #selector(MusterWindow.reloadConfig(_:)),
      group: .view),
    // The ellipsis because it asks for something before it does anything, as Rename does.
    "omni_bar": Described(
      title: "Omni Bar…", selector: #selector(MusterWindow.showOmniBar(_:)), group: .window),
    "omni_bar_actions": Described(
      title: "Omni Bar Actions…", selector: #selector(MusterWindow.showOmniBarActions(_:)),
      group: .window),
    "reconnect_ssh": Described(
      title: "Reconnect SSH", selector: #selector(MusterWindow.reconnectSSH(_:)), group: .window),
    "show_shortcuts": Described(
      title: "muster Shortcuts", selector: #selector(MusterWindow.showShortcuts(_:)),
      group: .help),
    // No ellipsis, because it asks nothing first: the release installer changes nothing when
    // Muster is up to date, and the quit it makes costs nothing, since the daemon keeps every pane.
    "upgrade_muster": Described(
      title: "Upgrade muster", selector: #selector(MusterWindow.upgradeMuster(_:)), group: .app),
    // The ellipsis is the platform's promise that this asks before it does anything, which
    // matters more here than on the two rename items: it is the only thing in this menu that
    // ends somebody's work.
    "quit_and_close_sessions": Described(
      title: "Quit muster and Close Sessions…",
      selector: #selector(MusterWindow.quitAndCloseSessions(_:)), group: .app),
  ]
}

/// One key, in the character AppKit wants as a menu item's key equivalent.
///
/// AppKit takes a character rather than a key code, so the W3C name the core speaks has to be
/// turned back into one. Lowercase throughout, with shift carried in the modifier mask: a
/// capital in this field is AppKit's own way of spelling shift, and setting both is how an
/// item ends up needing shift pressed twice.
///
/// `nil` for a key with no character - a shell cannot put those on a menu, and an item with an
/// empty key equivalent is one that silently has no shortcut at all.
public func menuKeyEquivalent(forKeyNamed name: String) -> String? {
  if name.hasPrefix("Key"), name.count == 4 {
    return String(name.dropFirst(3)).lowercased()
  }
  if name.hasPrefix("Digit"), name.count == 6 {
    return String(name.dropFirst(5))
  }
  if name.hasPrefix("F"), let number = Int(name.dropFirst()), (1...15).contains(number) {
    // The function keys, at the codepoints AppKit reserves for them.
    return String(UnicodeScalar(0xF704 + number - 1)!)
  }
  switch name {
  case "ArrowUp": return "\u{F700}"
  case "ArrowDown": return "\u{F701}"
  case "ArrowLeft": return "\u{F702}"
  case "ArrowRight": return "\u{F703}"
  case "Enter": return "\r"
  case "Tab": return "\t"
  case "Space": return " "
  case "Escape": return "\u{1B}"
  case "Backspace": return "\u{8}"
  case "Delete": return "\u{7F}"
  case "Home": return "\u{F729}"
  case "End": return "\u{F72B}"
  case "PageUp": return "\u{F72C}"
  case "PageDown": return "\u{F72D}"
  case "BracketLeft": return "["
  case "BracketRight": return "]"
  case "Comma": return ","
  case "Period": return "."
  case "Slash": return "/"
  case "Semicolon": return ";"
  case "Quote": return "'"
  case "Minus": return "-"
  case "Equal": return "="
  case "Backslash": return "\\"
  case "Backquote": return "`"
  default: return nil
  }
}

/// The modifier names the core speaks, as AppKit's mask.
///
/// Anything unrecognized is ignored rather than refused: the core's list is the four a chord
/// can carry, and a fifth arriving means a core ahead of this shell rather than a menu worth
/// refusing to build.
public func menuModifiers(_ names: [String]) -> NSEvent.ModifierFlags {
  var flags: NSEvent.ModifierFlags = []
  for name in names {
    switch name {
    case "shift": flags.insert(.shift)
    case "control": flags.insert(.control)
    case "alt": flags.insert(.option)
    case "super": flags.insert(.command)
    default: break
    }
  }
  return flags
}
