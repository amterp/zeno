import AppKit

/// What each of Zeno's actions is called on screen, and what carries it out here.
///
/// The shell's half of the vocabulary the core owns. The core says which chord asks for
/// `split_right`; this says that `split_right` is called "Split Right" and is done by
/// `ZenoWindow.splitRight`. Both halves are needed to build a menu and neither belongs to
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
    case app = "Zeno"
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
        title: "Tab or Pane \(number)", selector: #selector(ZenoWindow.pressNumberedChord(_:)),
        group: .tab, tag: number)
    }
    return table
  }()

  private static let fixed: [String: Described] = [
    "toggle_quick_terminal": Described(
      title: "Toggle Quick Terminal", selector: #selector(ZenoWindow.toggleQuickTerminal(_:)),
      group: .view),
    "new_window": Described(
      title: "New Window", selector: #selector(ZenoWindow.newWindow(_:)), group: .window),
    // No chord: ⌘⇧T is what a browser puts on reopening what ⌘W closed, which in Zeno is a
    // pane, so it reopens a pane (`reopen_pane`). Binding it to a window would be one keystroke
    // meaning two things across two apps.
    "reopen_window": Described(
      title: "Reopen Closed Window", selector: #selector(ZenoWindow.reopenWindow(_:)),
      group: .window),
    "close_window": Described(
      title: "Close Window", selector: #selector(ZenoWindow.closeWindow(_:)), group: .window),
    "new_tab": Described(
      title: "New Tab", selector: #selector(ZenoWindow.newTab(_:)), group: .tab),
    "next_tab": Described(
      title: "Next Tab", selector: #selector(ZenoWindow.focusNextTab(_:)), group: .tab),
    "previous_tab": Described(
      title: "Previous Tab", selector: #selector(ZenoWindow.focusPreviousTab(_:)), group: .tab),
    // The trailing ellipsis is the platform's promise that picking this asks something before
    // it does anything, which is what separates these two from every other item here.
    "rename_tab": Described(
      title: "Rename Tab…", selector: #selector(ZenoWindow.renameTab(_:)), group: .tab),
    // No ellipsis, though it asks when the tab holds an agent: the ellipsis promises a question
    // every time, and a tab of shells closes at once, as Close Pane does.
    "close_tab": Described(
      title: "Close Tab", selector: #selector(ZenoWindow.closeTab(_:)), group: .tab),
    "hide_tab": Described(
      title: "Hide Tab", selector: #selector(ZenoWindow.hideTab(_:)), group: .tab),
    "split_right": Described(
      title: "Split Right", selector: #selector(ZenoWindow.splitRight(_:)), group: .pane),
    "split_down": Described(
      title: "Split Down", selector: #selector(ZenoWindow.splitDown(_:)), group: .pane),
    "split_left": Described(
      title: "Split Left", selector: #selector(ZenoWindow.splitLeft(_:)), group: .pane),
    "split_up": Described(
      title: "Split Up", selector: #selector(ZenoWindow.splitUp(_:)), group: .pane),
    "new_floating_pane": Described(
      title: "New Floating Pane", selector: #selector(ZenoWindow.newFloatingPane(_:)),
      group: .pane),
    "toggle_floating_pane": Described(
      title: "Toggle Floating Pane", selector: #selector(ZenoWindow.toggleFloatingPane(_:)),
      group: .pane),
    "float_pane": Described(
      title: "Float Pane", selector: #selector(ZenoWindow.floatPane(_:)), group: .pane),
    "float_pane_in_window": Described(
      title: "Float Pane in Window", selector: #selector(ZenoWindow.floatPaneInWindow(_:)),
      group: .pane),
    "tile_pane": Described(
      title: "Return to Splits", selector: #selector(ZenoWindow.tilePane(_:)), group: .pane),
    "minimize_floating_pane": Described(
      title: "Minimize Floating Pane", selector: #selector(ZenoWindow.minimizeFloatingPane(_:)),
      group: .pane),
    "restore_floating_pane": Described(
      title: "Restore Floating Pane", selector: #selector(ZenoWindow.restoreFloatingPane(_:)),
      group: .pane),
    "raise_floating_pane": Described(
      title: "Bring to Front", selector: #selector(ZenoWindow.raiseFloatingPane(_:)), group: .pane
    ),
    "lower_floating_pane": Described(
      title: "Send to Back", selector: #selector(ZenoWindow.lowerFloatingPane(_:)), group: .pane),
    "rename_pane": Described(
      title: "Rename Pane…", selector: #selector(ZenoWindow.renamePane(_:)), group: .pane),
    // No ellipsis: it asks nothing first. What to keep is the CLI's to say.
    "compact_pane": Described(
      title: "Compact Agent", selector: #selector(ZenoWindow.compactAgent(_:)), group: .pane),
    // No ellipsis: it asks nothing first, as Compact does. The harness keeps the old
    // conversation, which its own resume brings back.
    "clear_pane": Described(
      title: "Clear Context", selector: #selector(ZenoWindow.clearAgent(_:)), group: .pane),
    // An ellipsis: it asks first whenever ending the agent would cost something
    // (`RestartQuestion`).
    "restart_agent": Described(
      title: "Restart Agent…", selector: #selector(ZenoWindow.restartAgent(_:)), group: .pane),
    // No ellipsis on either: the pane's program keeps running.
    "restart_pane_type": Described(
      title: "Restart Pane Type", selector: #selector(ZenoWindow.restartPaneType(_:)),
      group: .pane),
    "start_pane_type_over": Described(
      title: "Start Pane Type Over", selector: #selector(ZenoWindow.startPaneTypeOver(_:)),
      group: .pane),
    "mark_unread": Described(
      title: "Mark as Unread", selector: #selector(ZenoWindow.markUnread(_:)), group: .pane),
    // No ellipsis: it asks nothing before doing it. The name a tab could be given belongs to
    // the CLI's `--name`, because a chord means "get this out of the split" and a sheet in the
    // way of that is a sheet nobody wanted.
    "move_pane_to_new_tab": Described(
      title: "Move Pane to New Tab", selector: #selector(ZenoWindow.movePaneToNewTab(_:)),
      group: .pane),
    "hide_pane": Described(
      title: "Hide Pane", selector: #selector(ZenoWindow.hidePane(_:)), group: .pane),
    // A checkmark rather than two titles, as a toggle is drawn everywhere else on the platform.
    "quiet_pane": Described(
      title: "Quiet Pane", selector: #selector(ZenoWindow.quietPane(_:)), group: .pane),
    "close_pane": Described(
      title: "Close Pane", selector: #selector(ZenoWindow.closePane(_:)), group: .pane),
    "reopen_pane": Described(
      title: "Reopen Closed Pane", selector: #selector(ZenoWindow.reopenPane(_:)), group: .pane),
    "next_pane": Described(
      title: "Next Pane", selector: #selector(ZenoWindow.focusNextPane(_:)), group: .pane),
    "previous_pane": Described(
      title: "Previous Pane", selector: #selector(ZenoWindow.focusPreviousPane(_:)), group: .pane),
    "next_in_roster": Described(
      title: "Next in Agent List", selector: #selector(ZenoWindow.focusNextInRoster(_:)),
      group: .pane),
    "previous_in_roster": Described(
      title: "Previous in Agent List",
      selector: #selector(ZenoWindow.focusPreviousInRoster(_:)), group: .pane),
    "focus_left": Described(
      title: "Select Pane Left", selector: #selector(ZenoWindow.focusPaneLeft(_:)), group: .pane),
    "focus_right": Described(
      title: "Select Pane Right", selector: #selector(ZenoWindow.focusPaneRight(_:)), group: .pane
    ),
    "focus_up": Described(
      title: "Select Pane Above", selector: #selector(ZenoWindow.focusPaneUp(_:)), group: .pane),
    "focus_down": Described(
      title: "Select Pane Below", selector: #selector(ZenoWindow.focusPaneDown(_:)), group: .pane),
    "focus_asking": Described(
      title: "Select Pane Asking", selector: #selector(ZenoWindow.focusPaneAsking(_:)),
      group: .pane),
    // Xcode's words for walking back through where you have been.
    "focus_back": Described(
      title: "Go Back", selector: #selector(ZenoWindow.focusBack(_:)), group: .pane),
    "focus_forward": Described(
      title: "Go Forward", selector: #selector(ZenoWindow.focusForward(_:)), group: .pane),
    "resize_left": Described(
      title: "Resize Pane Left", selector: #selector(ZenoWindow.resizePaneLeft(_:)), group: .pane),
    "resize_right": Described(
      title: "Resize Pane Right", selector: #selector(ZenoWindow.resizePaneRight(_:)),
      group: .pane),
    "resize_up": Described(
      title: "Resize Pane Up", selector: #selector(ZenoWindow.resizePaneUp(_:)), group: .pane),
    "resize_down": Described(
      title: "Resize Pane Down", selector: #selector(ZenoWindow.resizePaneDown(_:)), group: .pane),
    "zoom": Described(
      title: "Zoom Pane", selector: #selector(ZenoWindow.zoomPane(_:)), group: .pane),
    "add_pane_to_zoom": Described(
      title: "Add to Zoom", selector: #selector(ZenoWindow.addPaneToZoom(_:)), group: .pane),
    "remove_pane_from_zoom": Described(
      title: "Remove from Zoom", selector: #selector(ZenoWindow.removePaneFromZoom(_:)),
      group: .pane),
    "unzoom_tab": Described(
      title: "Unzoom Tab", selector: #selector(ZenoWindow.unzoomTab(_:)), group: .pane),
    "equalize_panes": Described(
      title: "Equalize Panes", selector: #selector(ZenoWindow.equalizePanes(_:)), group: .pane),
    // The ellipsis for the same reason as the two renames: picking it asks something before
    // anything happens. The two steps carry none - they act on what is already being asked.
    "find": Described(
      title: "Find…", selector: #selector(ZenoWindow.find(_:)), group: .pane),
    "find_next": Described(
      title: "Find Next", selector: #selector(ZenoWindow.findNext(_:)), group: .pane),
    "find_previous": Described(
      title: "Find Previous", selector: #selector(ZenoWindow.findPrevious(_:)), group: .pane),
    "copy_mode": Described(
      title: "Copy Mode", selector: #selector(ZenoWindow.copyMode(_:)), group: .pane),
    "focus_overlay": Described(
      title: "Focus Overlay", selector: #selector(ZenoWindow.focusOverlay(_:)), group: .view),
    "send_message": Described(
      title: "Send Message", selector: #selector(ZenoWindow.sendMessage(_:)), group: .pane),
    "close_conversation": Described(
      title: "Close Conversation", selector: #selector(ZenoWindow.closeConversation(_:)),
      group: .view),
    "scroll_to_top": Described(
      title: "Scroll to Top", selector: #selector(ZenoWindow.scrollToTop(_:)), group: .view),
    "scroll_to_bottom": Described(
      title: "Scroll to Bottom", selector: #selector(ZenoWindow.scrollToBottom(_:)),
      group: .view),
    "scroll_page_up": Described(
      title: "Scroll Page Up", selector: #selector(ZenoWindow.scrollPageUp(_:)), group: .view),
    "scroll_page_down": Described(
      title: "Scroll Page Down", selector: #selector(ZenoWindow.scrollPageDown(_:)),
      group: .view),
    "jump_to_previous_prompt": Described(
      title: "Jump to Previous Prompt", selector: #selector(ZenoWindow.jumpToPreviousPrompt(_:)),
      group: .view),
    "jump_to_next_prompt": Described(
      title: "Jump to Next Prompt", selector: #selector(ZenoWindow.jumpToNextPrompt(_:)),
      group: .view),
    "select_all": Described(
      title: "Select All", selector: #selector(ZenoWindow.selectAllInPane(_:)), group: .pane),
    "clear_screen": Described(
      title: "Clear Screen", selector: #selector(ZenoWindow.clearScreen(_:)), group: .pane),
    "reset_terminal": Described(
      title: "Reset Terminal", selector: #selector(ZenoWindow.resetTerminal(_:)), group: .pane),
    "increase_font_size": Described(
      title: "Bigger Text", selector: #selector(ZenoWindow.increaseFontSize(_:)), group: .view),
    "decrease_font_size": Described(
      title: "Smaller Text", selector: #selector(ZenoWindow.decreaseFontSize(_:)), group: .view),
    "reset_font_size": Described(
      title: "Actual Size", selector: #selector(ZenoWindow.resetFontSize(_:)), group: .view),
    "canvas_focus_url": Described(
      title: "Focus Canvas URL", selector: #selector(ZenoWindow.canvasFocusURL(_:)),
      group: .pane),
    "canvas_reload": Described(
      title: "Reload Canvas Page", selector: #selector(ZenoWindow.canvasReload(_:)),
      group: .pane),
    "canvas_back": Described(
      title: "Canvas Back", selector: #selector(ZenoWindow.canvasBack(_:)), group: .pane),
    "canvas_forward": Described(
      title: "Canvas Forward", selector: #selector(ZenoWindow.canvasForward(_:)), group: .pane),
    "toggle_sidebar": Described(
      title: "Show Agents", selector: #selector(ZenoWindow.toggleSidebar(_:)),
      group: .view),
    "reload_config": Described(
      title: "Reload Configuration", selector: #selector(ZenoWindow.reloadConfig(_:)),
      group: .view),
    // The ellipsis because it asks for something before it does anything, as Rename does.
    "omni_bar": Described(
      title: "Omni Bar…", selector: #selector(ZenoWindow.showOmniBar(_:)), group: .window),
    "omni_bar_actions": Described(
      title: "Omni Bar Actions…", selector: #selector(ZenoWindow.showOmniBarActions(_:)),
      group: .window),
    "reconnect_ssh": Described(
      title: "Reconnect SSH", selector: #selector(ZenoWindow.reconnectSSH(_:)), group: .window),
    "set_up_zeno": Described(
      title: "Set Up Zeno…", selector: #selector(ZenoWindow.setUpZeno(_:)), group: .help),
    "show_shortcuts": Described(
      title: "Zeno Shortcuts", selector: #selector(ZenoWindow.showShortcuts(_:)),
      group: .help),
    // No ellipsis, because it asks nothing first: the release installer changes nothing when
    // Zeno is up to date, and the quit it makes costs nothing, since the daemon keeps every pane.
    "upgrade_zeno": Described(
      title: "Upgrade Zeno", selector: #selector(ZenoWindow.upgradeZeno(_:)), group: .app),
    // The ellipsis is the platform's promise that this asks before it does anything, which
    // matters more here than on the two rename items: it is the only thing in this menu that
    // ends somebody's work.
    "quit_and_close_sessions": Described(
      title: "Quit Zeno and Close Sessions…",
      selector: #selector(ZenoWindow.quitAndCloseSessions(_:)), group: .app),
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
  case "NumpadEnter": return "\u{3}"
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
