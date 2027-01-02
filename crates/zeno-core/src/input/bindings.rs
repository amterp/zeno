//! What Zeno does rather than what a pane does, and which chord asks for it.
//!
//! Distinct from `keymap`, which decides what happens to a keystroke on its way to a pane.
//! These are the window's own actions - splitting, focusing, resizing - and on macOS they are
//! dispatched by the menu rather than by matching chords as they arrive. That is deliberate:
//! a key equivalent on a menu item is how the platform decides what a chord means, so it
//! keeps working when somebody has rebound it in System Settings, and the item shows the
//! shortcut it is actually on (`AppMenu.swift`).
//!
//! So what lives here is the table rather than the dispatch: the default chord for every
//! action, and whatever a config file says instead. The shell reads it and builds a menu; a
//! shell on a platform with no menu bar would read the same table and match chords itself.
//!
//! The spelling is the config file's, not the wire's. Somebody writing `cmd+shift+d` should
//! not have to know that Zeno calls it `super` and `KeyD` internally.

use std::collections::BTreeMap;
use std::fmt;

use super::{Key, Modifiers};

/// Something Zeno does to its own window.
///
/// Named for what a person is asking for. The list is the vocabulary a config file binds and
/// a shell dispatches, so adding one is one entry here and one place in each shell.
///
/// This is the `Action` the rest of Zeno means. `keymap::KeymapAction` is a different and
/// empty thing: a placeholder for operations the core would carry out on the keystroke path,
/// which nothing does today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    /// Opens another window, onto tabs of its own.
    ///
    /// An action the core does not carry out: the shell makes the platform's window
    /// and then asks the core to open one onto a fresh arrangement (mip/0006-one-process.md,
    /// Fencil: one-process-for-all-windows). It
    /// is an action rather than a plain menu item so that it can be rebound and unbound like
    /// everything else, on the same terms as `show_shortcuts`, which the shell also answers alone.
    NewWindow,
    /// Brings back the window that was closed most recently, onto the tabs it kept.
    ///
    /// Answered by the shell, on the same terms as `NewWindow`. The difference is the arrangement
    /// the window opens onto: a new window takes one nothing has ever held, and this takes the
    /// most recent one no open window is holding.
    ReopenWindow,
    /// Closes the window, which keeps its tabs: their agents keep running, and going to one of
    /// them brings the window back. Closing the last window quits instead, so the next launch has
    /// something to open (mip/0006-one-process.md, section 4; Fencil: quitting-is-not-closing).
    ///
    /// Answered by the shell, like `new_window`: closing a window is the platform's act, and the
    /// shell tells the core once the window is going.
    CloseWindow,

    /// Quits, and ends the sessions this window is attached to on the way out.
    ///
    /// The destructive half of a choice that until now had only one side and made it silently.
    /// Quitting leaves every daemon running, forever, which is the founding promise and stays
    /// the default; what was missing is that somebody finished for the day had no way to say so
    /// (kan a_28YghIUw2).
    ///
    /// Answered by the shell, like `new_window` and for the same reason: ending the app is an
    /// OS act. What the shell cannot do alone is end the daemons - only the core knows which
    /// sockets they are on - so it asks the core before it goes.
    ///
    /// Unbound by default, deliberately. Every other action here is recoverable by doing it
    /// again; this one ends processes holding somebody's work, and a chord it shipped on is a
    /// chord somebody presses by accident.
    QuitAndCloseSessions,
    /// Upgrades the app through whatever installed it, in a tab of its own on this machine's
    /// daemon, which keeps running while the upgrade quits and reopens the app.
    ///
    /// Answered by the core, but only with a line the shell worked out at launch: how an app
    /// upgrades itself is a packaging question, and on macOS it runs the bundled release installer.
    ///
    /// Unbound by default: it is reached for once a release, from the menu or `zeno upgrade`.
    UpgradeZeno,
    NewTab,
    NextTab,
    PreviousTab,
    SplitRight,
    NewFloatingPane,
    ToggleFloatingPane,
    FloatPane,
    FloatPaneInWindow,
    TilePane,
    MinimizeFloatingPane,
    RestoreFloatingPane,
    RaiseFloatingPane,
    LowerFloatingPane,
    SplitDown,
    SplitLeft,
    SplitUp,
    /// Asks the shell for a name for a pane, and renames it to whatever comes back.
    ///
    /// The one action here that needs something from the person before it can be dispatched,
    /// which is why the name is not part of it: what a chord means is "ask me", and the answer
    /// arrives as an ordinary rename request afterwards. A CLI naming a pane outright sends
    /// that request and never this.
    RenamePane,
    /// Compacts the context of the agent in the pane the keyboard is on, at its next idle,
    /// empty prompt - the CLI's `pane compact` with no focus.
    ///
    /// No focus, unlike the CLI, because a chord cannot carry one and a sheet asking for one
    /// would stand in front of every compaction when most want none.
    CompactPane,
    /// Clears the context of the agent in the pane the keyboard is on, at its next idle, empty
    /// prompt - the CLI's `pane clear` with no prompt to follow.
    ClearPane,
    /// Restarts the agent in the pane the keyboard is on, resuming its session - the CLI's
    /// `pane restart` with no environment. The window asks first unless the agent is idle with
    /// nothing unread, since it ends the agent.
    RestartAgent,
    /// Starts what the type of the pane the keyboard is on runs again - the CLI's
    /// `pane restart-type`.
    RestartPaneType,
    /// The same, once what the type saved is forgotten - `pane restart-type --start-over`.
    StartPaneTypeOver,
    MarkUnread,
    RenameTab,
    /// Closes the tab the keyboard is in, and every pane in it.
    ///
    /// The tab half of `ClosePane`, and it ends more than it names. Unbound for that reason
    /// among others: a chord that destroys several panes is one somebody reaches by accident.
    CloseTab,
    /// Takes the tab the keyboard is in out of every window with every pane in it, their agents
    /// still running, into the hidden list; showing any of its panes brings the tab back whole.
    HideTab,
    /// Takes the pane the keyboard is on out of its split and gives it a tab of its own.
    ///
    /// The only half of moving a pane that an action can carry. Moving one *beside* another
    /// names two panes, and nothing about a chord says which second pane - that is why dragging
    /// a row exists and why it is not in this list. This one names nowhere, so a chord and a
    /// menu item can mean it.
    MovePaneToNewTab,
    /// Takes the pane the keyboard is on out of the window, its agent still running, into the
    /// list of hidden panes it is brought back from.
    HidePane,
    /// Makes the pane the keyboard is on quiet, so that it raises nothing for the person, or
    /// lets it ask again. A toggle, like zoom.
    QuietPane,
    ClosePane,
    /// Brings back the pane closed most recently on any machine this window shows, while its
    /// daemon still remembers it: under its name and callsign, in its directory and its place,
    /// running its agent's session again, with the keyboard on it.
    ///
    /// Carried out by the core, as `zeno pane reopen` is.
    ReopenPane,
    NextPane,
    PreviousPane,
    /// Puts the keyboard on the pane one row down the agent list, or up it, across tabs: the
    /// rows the list draws, so a folded tab, the Hidden section and helpers shown only as pills
    /// are stepped over, and a helper listed under its parent is a row like any other
    /// ([`crate::roster::Roster::step_in_list`]). Unlike `next_pane`, it reaches panes no region
    /// shows; unlike `next_tab`, it lands on every pane of a tab in turn, not only the first.
    NextInRoster,
    PreviousInRoster,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    /// The Nth numbered chord, counting from one: ⌘N names the Nth tab, and the press after it
    /// with the modifier still held names the Nth pane inside that tab. In a window holding one
    /// tab the first press names a pane. Which of those a press means is the core's to decide
    /// (`press_numbered_chord`), so this only says which number was pressed.
    ///
    /// One variant carrying a number rather than nine spelled out, because they differ only
    /// by the digit and a list of nine near-identical arms is a list nobody keeps in step.
    /// Nine names in the config file over one intent here is the general rule: the file names
    /// menu items and the core names intents (`architecture.md`, one action path).
    ///
    /// Only 1 to 9 are ever built - [`Action::ALL`] is the whole vocabulary - so the numbers
    /// beyond that have no name, no chord and no menu item. A tenth tab is reached by
    /// `next_tab`, and a tenth pane by `next_pane`, a direction, or clicking its row.
    NumberedChord(u8),
    /// Puts the keyboard on the pane most urgently asking for somebody - blocked, then a
    /// program's notification, then done, and within each the one that asked first - and
    /// brings its tab on screen, as clicking its banner does. Ghostty has no equivalent: it
    /// has no idea of an agent waiting.
    FocusAsking,
    /// Puts the keyboard back on the pane it was on before, across tabs and machines, as a
    /// browser's back button goes to the page before. The mouse's back and forward buttons are
    /// these two, wherever the pointer is in the window (`zeno_core::focus_history`).
    FocusBack,
    FocusForward,
    /// Opens the omni bar over the window: a search across every pane in every window, hidden
    /// ones included, and every action here. Picking a pane goes to it as a click on its row
    /// does; picking an action does it as its menu item does (`zeno_core::omni_bar`).
    ///
    /// Like [`Action::Find`], what the chord means is "ask me", and the shell answers it alone.
    OmniBar,
    /// The omni bar opened with `>` already typed, so it lists actions alone.
    OmniBarActions,
    ResizeLeft,
    ResizeRight,
    ResizeUp,
    ResizeDown,
    /// Opens the find bar over the pane with the keyboard, or closes it if it is over that pane
    /// already.
    ///
    /// Like [`Action::RenamePane`], what the chord means is "ask me". The search itself is
    /// Ghostty's, in the pane's surface: find is a view action, so the needle never reaches the
    /// core, and a CLI has no way to search at all.
    Find,
    /// Goes to the next match, and to the previous one.
    ///
    /// Next climbs the pane, because the first match is the newest and the ones before it are
    /// further up. Actions rather than keys the find bar swallows, so that they are rebindable
    /// and reachable from the menu like everything else Zeno does - and because a person
    /// walking matches usually has the keyboard in the pane rather than in the bar.
    FindNext,
    FindPrevious,
    /// Enters keyboard copy mode on the focused terminal pane, or leaves it if already active.
    CopyMode,
    /// Moves the keyboard into an overlay card in the window, and on to the next one each time
    /// after, folded stacks' Show and Hide pills included. A card never takes the keyboard when
    /// it appears, so this is how somebody without a pointer reaches its buttons and fields.
    /// Escape gives the keyboard back. The shell answers it alone, as it does [`Action::Find`].
    FocusOverlay,
    /// Sends what is written in the text field holding the keyboard: a reply in a banner for a
    /// message, or a conversation's message box (mip/0009-group-conversation.md, section 3).
    ///
    /// Belongs to that field rather than to the window ([`Action::in_text_field`]), so its chord
    /// reaches a pane whenever no such field holds the keyboard.
    SendMessage,
    /// Returns a window showing a group's conversation to its panes, with the keyboard where it
    /// was (mip/0009-group-conversation.md, section 1).
    ///
    /// Belongs to the conversation rather than to the window, as [`Action::SendMessage`] belongs
    /// to its field, so that its chord, Escape, reaches a pane whenever no conversation is shown.
    CloseConversation,
    Zoom,
    AddPaneToZoom,
    RemovePaneFromZoom,
    UnzoomTab,
    /// Gives every pane in the tab the same area, Ghostty's `equalize_splits`. The divider-moving
    /// verb that earns a chord where a single divider does not: evening five panes by dragging is
    /// a dozen drags, and it is a thing somebody reaches for with their hands on the keys.
    EqualizePanes,
    // Ghostty's own binding actions, each on its macOS chord. The first seven are the surface's
    // alone: it holds the pane's scrollback and selection, so moving through them writes
    // nothing to the program and the shell performs them on the surface with the keyboard.
    ScrollToTop,
    ScrollToBottom,
    ScrollPageUp,
    ScrollPageDown,
    /// To the prompt above or below, which a shell with Ghostty's integration marks.
    JumpToPreviousPrompt,
    JumpToNextPrompt,
    SelectAll,
    /// Ghostty's clear_screen: the history goes, and a shell at its prompt redraws it. Carried
    /// out by the pane's daemon, which holds the terminal, and handed the key that asked for
    /// it: on the alternate screen Ghostty leaves that key to the program, and so does Zeno.
    ClearScreen,
    /// Ghostty's reset: the pane's terminal back to how it started, which tells the program
    /// nothing. Carried out by the daemon, and unbound, as in Ghostty.
    ResetTerminal,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize,
    /// Puts the keyboard in the URL field of the URL canvas that has it.
    ///
    /// This and the three after it belong to a URL canvas rather than to the window
    /// ([`Action::in_url_canvas`]), so a chord bound to one reaches every other pane.
    CanvasFocusUrl,
    /// Loads the page a URL canvas shows again, or stops it while it is loading.
    CanvasReload,
    /// Moves a URL canvas one page back or forward in what it has shown since it loaded.
    CanvasBack,
    CanvasForward,
    ToggleSidebar,
    ToggleQuickTerminal,
    ReloadConfig,
    /// Opens a new SSH connection to the machine the keyboard's pane is on, or to the only SSH
    /// machine there is.
    ReconnectSsh,
    ShowShortcuts,
    SetUpZeno,
}

impl Action {
    /// Every action, which is also the order a menu lists them in.
    ///
    /// Deliberately not alphabetical: a menu is read top to bottom, and the order here is what
    /// somebody scanning it expects - making something, then arranging it, then moving around
    /// it. A shell that sorted these would produce a menu nobody can find anything in.
    pub const ALL: [Action; 96] = [
        Action::NewWindow,
        Action::ReopenWindow,
        Action::CloseWindow,
        Action::NewTab,
        Action::NextTab,
        Action::PreviousTab,
        Action::RenameTab,
        Action::CloseTab,
        Action::HideTab,
        Action::SplitRight,
        Action::SplitDown,
        Action::SplitLeft,
        Action::SplitUp,
        Action::NewFloatingPane,
        Action::ToggleFloatingPane,
        Action::FloatPane,
        Action::FloatPaneInWindow,
        Action::TilePane,
        Action::MinimizeFloatingPane,
        Action::RestoreFloatingPane,
        Action::RaiseFloatingPane,
        Action::LowerFloatingPane,
        Action::RenamePane,
        Action::CompactPane,
        Action::ClearPane,
        Action::RestartAgent,
        Action::RestartPaneType,
        Action::StartPaneTypeOver,
        Action::MarkUnread,
        Action::MovePaneToNewTab,
        Action::HidePane,
        Action::QuietPane,
        Action::ClosePane,
        Action::ReopenPane,
        Action::NextPane,
        Action::PreviousPane,
        Action::NextInRoster,
        Action::PreviousInRoster,
        Action::FocusLeft,
        Action::FocusRight,
        Action::FocusUp,
        Action::FocusDown,
        Action::NumberedChord(1),
        Action::NumberedChord(2),
        Action::NumberedChord(3),
        Action::NumberedChord(4),
        Action::NumberedChord(5),
        Action::NumberedChord(6),
        Action::NumberedChord(7),
        Action::NumberedChord(8),
        Action::NumberedChord(9),
        Action::FocusAsking,
        Action::FocusBack,
        Action::FocusForward,
        Action::OmniBar,
        Action::OmniBarActions,
        Action::ResizeLeft,
        Action::ResizeRight,
        Action::ResizeUp,
        Action::ResizeDown,
        Action::Find,
        Action::FindNext,
        Action::FindPrevious,
        Action::CopyMode,
        Action::FocusOverlay,
        Action::SendMessage,
        Action::CloseConversation,
        Action::Zoom,
        Action::AddPaneToZoom,
        Action::RemovePaneFromZoom,
        Action::UnzoomTab,
        Action::EqualizePanes,
        Action::ScrollToTop,
        Action::ScrollToBottom,
        Action::ScrollPageUp,
        Action::ScrollPageDown,
        Action::JumpToPreviousPrompt,
        Action::JumpToNextPrompt,
        Action::SelectAll,
        Action::ClearScreen,
        Action::ResetTerminal,
        Action::IncreaseFontSize,
        Action::DecreaseFontSize,
        Action::ResetFontSize,
        Action::CanvasFocusUrl,
        Action::CanvasReload,
        Action::CanvasBack,
        Action::CanvasForward,
        Action::ToggleSidebar,
        Action::ToggleQuickTerminal,
        Action::ReloadConfig,
        Action::ReconnectSsh,
        Action::ShowShortcuts,
        Action::SetUpZeno,
        Action::QuitAndCloseSessions,
        Action::UpgradeZeno,
    ];

    /// Whether the action is one a view of Zeno's takes itself while it holds the keyboard,
    /// rather than the window's: sending from the message box or a banner's reply, or leaving the
    /// conversation. The shell makes it no menu key equivalent: a menu gets a chord before any
    /// view does, enabled or not, so one would take the chord from a pane even when no such view
    /// is there to use it.
    pub fn in_text_field(self) -> bool {
        matches!(self, Action::SendMessage | Action::CloseConversation)
    }

    /// Whether the action is a URL canvas's: one that does something only to a canvas showing a
    /// web page. Its chord is matched on a key such a canvas hands the core and is no menu key
    /// equivalent, for the reason [`Action::in_text_field`] gives: a menu would take the chord
    /// from every terminal, where ⌘L and ⌘R belong to the program.
    pub fn in_url_canvas(self) -> bool {
        matches!(
            self,
            Action::CanvasFocusUrl
                | Action::CanvasReload
                | Action::CanvasBack
                | Action::CanvasForward
        )
    }

    /// Whether its chord never reaches a pane: neither the pane's type nor its program.
    pub fn hides_chord_from_panes(self) -> bool {
        !self.in_text_field() && !self.in_url_canvas()
    }

    /// Whether the omni bar offers it. Not the numbered chords, whose meaning depends on a press
    /// before them; not the actions a text field of Zeno's takes, which the bar's own field
    /// would hold the keyboard from; and not the omni bar itself, either way of opening it.
    pub fn in_omni_bar(self) -> bool {
        !matches!(self, Action::NumberedChord(_) | Action::OmniBar | Action::OmniBarActions)
            && !self.in_text_field()
    }

    /// The name a config file, a log line and the seam all spell it with.
    pub fn as_str(self) -> &'static str {
        match self {
            Action::ReopenWindow => "reopen_window",
            Action::CloseWindow => "close_window",
            Action::NewTab => "new_tab",
            Action::NextTab => "next_tab",
            Action::PreviousTab => "previous_tab",
            Action::SplitRight => "split_right",
            Action::SplitDown => "split_down",
            Action::SplitLeft => "split_left",
            Action::SplitUp => "split_up",
            Action::NewFloatingPane => "new_floating_pane",
            Action::ToggleFloatingPane => "toggle_floating_pane",
            Action::FloatPane => "float_pane",
            Action::FloatPaneInWindow => "float_pane_in_window",
            Action::TilePane => "tile_pane",
            Action::MinimizeFloatingPane => "minimize_floating_pane",
            Action::RestoreFloatingPane => "restore_floating_pane",
            Action::RaiseFloatingPane => "raise_floating_pane",
            Action::LowerFloatingPane => "lower_floating_pane",
            Action::RenamePane => "rename_pane",
            Action::CompactPane => "compact_pane",
            Action::ClearPane => "clear_pane",
            Action::RestartAgent => "restart_agent",
            Action::RestartPaneType => "restart_pane_type",
            Action::StartPaneTypeOver => "start_pane_type_over",
            Action::MarkUnread => "mark_unread",
            Action::RenameTab => "rename_tab",
            Action::CloseTab => "close_tab",
            Action::HideTab => "hide_tab",
            Action::MovePaneToNewTab => "move_pane_to_new_tab",
            Action::HidePane => "hide_pane",
            Action::QuietPane => "quiet_pane",
            Action::ClosePane => "close_pane",
            Action::ReopenPane => "reopen_pane",
            Action::NextPane => "next_pane",
            Action::PreviousPane => "previous_pane",
            Action::NextInRoster => "next_in_roster",
            Action::PreviousInRoster => "previous_in_roster",
            Action::FocusLeft => "focus_left",
            Action::FocusRight => "focus_right",
            Action::FocusUp => "focus_up",
            Action::FocusDown => "focus_down",
            // A table rather than a format, because the answer is a `&'static str` and a name
            // built at a call site cannot be one. A place outside it comes back unnameable
            // rather than borrowing another place's name, so `parse` refuses it and nothing
            // silently binds ⌘4 to the wrong pane.
            Action::NumberedChord(number) => NUMBERED_CHORDS
                .get(usize::from(number).wrapping_sub(1))
                .copied()
                .unwrap_or("numbered_chord"),
            Action::FocusAsking => "focus_asking",
            Action::FocusBack => "focus_back",
            Action::FocusForward => "focus_forward",
            Action::OmniBar => "omni_bar",
            Action::OmniBarActions => "omni_bar_actions",
            Action::ResizeLeft => "resize_left",
            Action::ResizeRight => "resize_right",
            Action::ResizeUp => "resize_up",
            Action::ResizeDown => "resize_down",
            Action::Find => "find",
            Action::FindNext => "find_next",
            Action::FindPrevious => "find_previous",
            Action::CopyMode => "copy_mode",
            Action::FocusOverlay => "focus_overlay",
            Action::SendMessage => "send_message",
            Action::CloseConversation => "close_conversation",
            Action::Zoom => "zoom",
            Action::AddPaneToZoom => "add_pane_to_zoom",
            Action::RemovePaneFromZoom => "remove_pane_from_zoom",
            Action::UnzoomTab => "unzoom_tab",
            Action::EqualizePanes => "equalize_panes",
            Action::ScrollToTop => "scroll_to_top",
            Action::ScrollToBottom => "scroll_to_bottom",
            Action::ScrollPageUp => "scroll_page_up",
            Action::ScrollPageDown => "scroll_page_down",
            Action::JumpToPreviousPrompt => "jump_to_previous_prompt",
            Action::JumpToNextPrompt => "jump_to_next_prompt",
            Action::SelectAll => "select_all",
            Action::ClearScreen => "clear_screen",
            Action::ResetTerminal => "reset_terminal",
            Action::IncreaseFontSize => "increase_font_size",
            Action::DecreaseFontSize => "decrease_font_size",
            Action::ResetFontSize => "reset_font_size",
            Action::CanvasFocusUrl => "canvas_focus_url",
            Action::CanvasReload => "canvas_reload",
            Action::CanvasBack => "canvas_back",
            Action::CanvasForward => "canvas_forward",
            Action::ToggleSidebar => "toggle_sidebar",
            Action::ToggleQuickTerminal => "toggle_quick_terminal",
            Action::ReloadConfig => "reload_config",
            Action::ReconnectSsh => "reconnect_ssh",
            Action::NewWindow => "new_window",
            Action::ShowShortcuts => "show_shortcuts",
            Action::SetUpZeno => "set_up_zeno",
            Action::QuitAndCloseSessions => "quit_and_close_sessions",
            Action::UpgradeZeno => "upgrade_zeno",
        }
    }

    pub fn parse(name: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|action| action.as_str() == name)
    }

    /// The catalog identifier for this built-in action (`core.<binding>`).
    pub fn catalog_id(self) -> String {
        format!("core.{}", self.as_str())
    }

    /// Parses a catalog identifier (`core.<binding>`).
    pub fn parse_catalog(name: &str) -> Option<Action> {
        name.strip_prefix("core.").and_then(Action::parse)
    }

    pub fn split_machine(
        self,
        args: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Option<&str>, String> {
        let splits =
            matches!(self, Self::SplitRight | Self::SplitDown | Self::SplitLeft | Self::SplitUp);
        if let Some(name) = args.keys().find(|&name| !splits || name != "machine") {
            let allowed = if splits { "`machine`" } else { "no arguments" };
            return Err(format!(
                "`{}` does not take an argument called `{name}`. It accepts {allowed}.",
                self.catalog_id()
            ));
        }
        args.get("machine")
            .map(|value| {
                value
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| "`machine` must be a nonempty daemon ID.".to_string())
            })
            .transpose()
    }

    pub fn split_machine_from_json(self, args_json: &str) -> Result<Option<String>, String> {
        if args_json.is_empty() {
            return Ok(None);
        }
        let args = serde_json::from_str(args_json)
            .map_err(|why| format!("`{}` needs an argument object: {why}", self.catalog_id()))?;
        self.split_machine(&args).map(|machine| machine.map(str::to_string))
    }

    /// Human-readable title for the action catalog and omni bar.
    pub fn title(self) -> &'static str {
        match self {
            Action::NewWindow => "New Window",
            Action::ReopenWindow => "Reopen Closed Window",
            Action::CloseWindow => "Close Window",
            Action::NewTab => "New Tab",
            Action::NextTab => "Next Tab",
            Action::PreviousTab => "Previous Tab",
            Action::RenameTab => "Rename Tab",
            Action::CloseTab => "Close Tab",
            Action::HideTab => "Hide Tab",
            Action::SplitRight => "Split Right",
            Action::SplitDown => "Split Down",
            Action::SplitLeft => "Split Left",
            Action::SplitUp => "Split Up",
            Action::NewFloatingPane => "New Floating Pane",
            Action::ToggleFloatingPane => "Toggle Floating Pane",
            Action::FloatPane => "Float Pane",
            Action::FloatPaneInWindow => "Float Pane in Window",
            Action::TilePane => "Tile Pane",
            Action::MinimizeFloatingPane => "Minimize Floating Pane",
            Action::RestoreFloatingPane => "Restore Floating Pane",
            Action::RaiseFloatingPane => "Raise Floating Pane",
            Action::LowerFloatingPane => "Lower Floating Pane",
            Action::RenamePane => "Rename Pane",
            Action::CompactPane => "Compact Agent",
            Action::ClearPane => "Clear Agent",
            Action::RestartAgent => "Restart Agent",
            Action::RestartPaneType => "Restart Pane Type",
            Action::StartPaneTypeOver => "Start Pane Type Over",
            Action::MarkUnread => "Mark as Unread",
            Action::MovePaneToNewTab => "Move Pane to New Tab",
            Action::HidePane => "Hide Pane",
            Action::QuietPane => "Quiet Pane",
            Action::ClosePane => "Close Pane",
            Action::ReopenPane => "Reopen Closed Pane",
            Action::NextPane => "Next Pane",
            Action::PreviousPane => "Previous Pane",
            Action::NextInRoster => "Next in Agent List",
            Action::PreviousInRoster => "Previous in Agent List",
            Action::FocusLeft => "Focus Left",
            Action::FocusRight => "Focus Right",
            Action::FocusUp => "Focus Up",
            Action::FocusDown => "Focus Down",
            Action::NumberedChord(_) => "Focus Numbered Slot",
            Action::FocusAsking => "Focus Asking Agent",
            Action::FocusBack => "Go Back",
            Action::FocusForward => "Go Forward",
            Action::OmniBar => "Omni Bar",
            Action::OmniBarActions => "Omni Bar Actions",
            Action::ResizeLeft => "Resize Left",
            Action::ResizeRight => "Resize Right",
            Action::ResizeUp => "Resize Up",
            Action::ResizeDown => "Resize Down",
            Action::Find => "Find",
            Action::FindNext => "Find Next",
            Action::FindPrevious => "Find Previous",
            Action::CopyMode => "Copy Mode",
            Action::FocusOverlay => "Focus Overlay",
            Action::SendMessage => "Send Message",
            Action::CloseConversation => "Close Conversation",
            Action::Zoom => "Zoom Pane",
            Action::AddPaneToZoom => "Add to Zoom",
            Action::RemovePaneFromZoom => "Remove from Zoom",
            Action::UnzoomTab => "Unzoom Tab",
            Action::EqualizePanes => "Equalize Panes",
            Action::ScrollToTop => "Scroll to Top",
            Action::ScrollToBottom => "Scroll to Bottom",
            Action::ScrollPageUp => "Scroll Page Up",
            Action::ScrollPageDown => "Scroll Page Down",
            Action::JumpToPreviousPrompt => "Jump to Previous Prompt",
            Action::JumpToNextPrompt => "Jump to Next Prompt",
            Action::SelectAll => "Select All",
            Action::ClearScreen => "Clear Screen",
            Action::ResetTerminal => "Reset Terminal",
            Action::IncreaseFontSize => "Increase Font Size",
            Action::DecreaseFontSize => "Decrease Font Size",
            Action::ResetFontSize => "Reset Font Size",
            Action::CanvasFocusUrl => "Focus Canvas URL",
            Action::CanvasReload => "Reload Canvas Page",
            Action::CanvasBack => "Canvas Back",
            Action::CanvasForward => "Canvas Forward",
            Action::ToggleSidebar => "Toggle Sidebar",
            Action::ToggleQuickTerminal => "Toggle Quick Terminal",
            Action::ReloadConfig => "Reload Configuration",
            Action::ReconnectSsh => "Reconnect SSH",
            Action::ShowShortcuts => "Show Shortcuts",
            Action::SetUpZeno => "Set Up Zeno",
            Action::QuitAndCloseSessions => "Quit and Close Sessions",
            Action::UpgradeZeno => "Upgrade Zeno",
        }
    }

    /// Whether this action acts on a target pane.
    pub fn takes_pane(self) -> bool {
        matches!(
            self,
            Action::SplitRight
                | Action::SplitDown
                | Action::SplitLeft
                | Action::SplitUp
                | Action::FloatPane
                | Action::FloatPaneInWindow
                | Action::TilePane
                | Action::MinimizeFloatingPane
                | Action::RestoreFloatingPane
                | Action::RaiseFloatingPane
                | Action::LowerFloatingPane
                | Action::RenamePane
                | Action::CompactPane
                | Action::ClearPane
                | Action::RestartAgent
                | Action::RestartPaneType
                | Action::StartPaneTypeOver
                | Action::MarkUnread
                | Action::MovePaneToNewTab
                | Action::HidePane
                | Action::QuietPane
                | Action::ClosePane
                | Action::Zoom
                | Action::AddPaneToZoom
                | Action::RemovePaneFromZoom
                | Action::UnzoomTab
                | Action::ResizeLeft
                | Action::ResizeRight
                | Action::ResizeUp
                | Action::ResizeDown
                | Action::EqualizePanes
                | Action::CopyMode
                | Action::ReconnectSsh
                | Action::CanvasFocusUrl
                | Action::CanvasReload
                | Action::CanvasBack
                | Action::CanvasForward
        )
    }

    /// Whether only a person at a window can run it: it opens a field or a dialog for them, so a
    /// program asking through a daemon is refused it.
    pub fn needs_window(self) -> bool {
        !self.runs_in_core()
    }

    /// Whether this action can be dispatched by the core inside an open window (as opposed to
    /// macOS-menu-only actions that require a person at the window's menu).
    pub fn runs_in_core(self) -> bool {
        matches!(
            self,
            Action::NewTab
                | Action::NextTab
                | Action::PreviousTab
                | Action::CloseTab
                | Action::HideTab
                | Action::SplitRight
                | Action::SplitDown
                | Action::SplitLeft
                | Action::SplitUp
                | Action::NewFloatingPane
                | Action::FloatPane
                | Action::FloatPaneInWindow
                | Action::TilePane
                | Action::MinimizeFloatingPane
                | Action::RestoreFloatingPane
                | Action::RaiseFloatingPane
                | Action::LowerFloatingPane
                | Action::CompactPane
                | Action::ClearPane
                | Action::RestartAgent
                | Action::RestartPaneType
                | Action::StartPaneTypeOver
                | Action::MarkUnread
                | Action::MovePaneToNewTab
                | Action::HidePane
                | Action::QuietPane
                | Action::ClosePane
                | Action::ReopenPane
                | Action::NextPane
                | Action::PreviousPane
                | Action::NextInRoster
                | Action::PreviousInRoster
                | Action::FocusLeft
                | Action::FocusRight
                | Action::FocusUp
                | Action::FocusDown
                | Action::FocusAsking
                | Action::FocusBack
                | Action::FocusForward
                | Action::ResizeLeft
                | Action::ResizeRight
                | Action::ResizeUp
                | Action::ResizeDown
                | Action::CloseConversation
                | Action::Zoom
                | Action::AddPaneToZoom
                | Action::RemovePaneFromZoom
                | Action::UnzoomTab
                | Action::EqualizePanes
                | Action::CopyMode
                | Action::ToggleSidebar
                | Action::ToggleQuickTerminal
                | Action::ReloadConfig
                | Action::ReconnectSsh
                | Action::CanvasFocusUrl
                | Action::CanvasReload
                | Action::CanvasBack
                | Action::CanvasForward
        )
    }

    /// Built-in actions offered in the shared catalog (`core.<binding>`).
    pub fn catalog() -> Vec<CatalogAction> {
        Action::ALL
            .into_iter()
            .filter(|action| action.in_omni_bar())
            .map(|action| CatalogAction {
                id: action.catalog_id(),
                title: action.title().to_string(),
                daemon_id: String::new(),
                takes_pane: action.takes_pane(),
                needs_window: action.needs_window(),
            })
            .collect()
    }

    /// The chord Zeno ships it on, if it ships on one.
    ///
    /// Ghostty's, wherever Ghostty has one. Somebody arriving from the terminal Zeno embeds
    /// should not have to learn a second set of chords for the same actions - and the ones
    /// Ghostty has no answer for sit where the pattern says they should: resize is focus with
    /// one more finger, so moving to a pane and growing it are the same hand position.
    ///
    /// `None` is parity too, and the more careful half of it. Ghostty has `new_split:left` and
    /// `new_split:up` as actions and ships neither on a chord, so Zeno does the same: the
    /// action exists and `[keymap]` turns it on, and nobody's ⌘D quietly starts meaning
    /// something else. It is the same state a config file produces by unbinding.
    #[allow(clippy::too_many_lines)]
    pub fn default_chord(self) -> Option<Chord> {
        let command = Modifiers::SUPER;
        let shifted = Modifiers(Modifiers::SUPER.0 | Modifiers::SHIFT.0);
        let optioned = Modifiers(Modifiers::SUPER.0 | Modifiers::ALT.0);
        let resizing = Modifiers(Modifiers::SUPER.0 | Modifiers::CONTROL.0 | Modifiers::SHIFT.0);
        let listing = Modifiers(Modifiers::SUPER.0 | Modifiers::CONTROL.0);
        match self {
            // Ghostty's, and every other macOS app's. It was the one chord in that set
            // Zeno had nothing to put behind it.
            Action::NewWindow => Some(Chord::new(Key::KeyN, command)),
            // Ghostty's, one finger from closing a pane on ⌘W, as Close Window sits beside Close
            // in every other macOS app's File menu.
            Action::CloseWindow => Some(Chord::new(Key::KeyW, shifted)),
            Action::NewTab => Some(Chord::new(Key::KeyT, command)),
            // Ghostty's, and one finger away from next and previous pane - which is what they
            // are: the same walk, one level up. Zeno's list crosses daemons where Ghostty's
            // cannot, but the gesture is the one somebody already has.
            Action::NextTab => Some(Chord::new(Key::BracketRight, shifted)),
            Action::PreviousTab => Some(Chord::new(Key::BracketLeft, shifted)),
            Action::SplitRight => Some(Chord::new(Key::KeyD, command)),
            Action::SplitDown => Some(Chord::new(Key::KeyD, shifted)),
            Action::NewFloatingPane => Some(Chord::new(Key::Enter, optioned)),
            Action::ToggleFloatingPane => {
                Some(Chord::new(Key::Enter, Modifiers(optioned.0 | Modifiers::SHIFT.0)))
            }
            // Unbound, each for its own reason. The two splits are Ghostty parity - it ships
            // `new_split:left` and `new_split:up` with no chord, so Zeno invents none
            // either. Pulling a pane into a tab of its own, compacting an agent and restarting
            // one are Zeno's own, and a chord invented for any would be one nobody asked for,
            // a restart's least of all, since it ends the agent and asks first. Ending the
            // sessions is the odd one out and is unbound for safety rather than for parity:
            // every other action here is undone by doing it again, and that one ends processes
            // holding somebody's work. Upgrading is reached for once a release, and reconnecting
            // when a connection has gone bad, so a chord for either would be taken from something
            // used daily. `[keymap]` is one line away for anybody who disagrees with any of them.
            Action::SplitLeft
            | Action::SplitUp
            | Action::FloatPane
            | Action::FloatPaneInWindow
            | Action::TilePane
            | Action::MinimizeFloatingPane
            | Action::RestoreFloatingPane
            | Action::RaiseFloatingPane
            | Action::LowerFloatingPane
            | Action::MovePaneToNewTab
            | Action::CompactPane
            | Action::ClearPane
            | Action::RestartAgent
            | Action::RestartPaneType
            | Action::StartPaneTypeOver
            | Action::MarkUnread
            | Action::HidePane
            | Action::QuietPane
            | Action::CloseTab
            | Action::HideTab
            | Action::ReopenWindow
            | Action::QuitAndCloseSessions
            | Action::UpgradeZeno
            | Action::ReconnectSsh
            | Action::AddPaneToZoom
            | Action::RemovePaneFromZoom
            | Action::UnzoomTab
            | Action::ResetTerminal
            | Action::ToggleQuickTerminal
            | Action::SetUpZeno
            | Action::CanvasReload
            | Action::CanvasBack
            | Action::CanvasForward
            | Action::FocusOverlay => None,
            // Every browser's chord for its address field, and matched only on a key a URL
            // canvas hands over, so it is taken from no terminal. Reload, back and forward ship
            // unbound: ⌘[ and ⌘] already move between panes, and ⌘R is one line in `[keymap]`.
            Action::CanvasFocusUrl => Some(Chord::new(Key::KeyL, command)),
            // Zeno's own, since Ghostty has no equivalent. ⌘⇧N is free on this platform for
            // a terminal - a command chord never reaches a pane - and naming panes is what
            // somebody does in a window of fifteen agents, which is the size this was built
            // for.
            Action::RenamePane => Some(Chord::new(Key::KeyN, shifted)),
            // Zeno's own too, and asked for: it shipped unbound on the theory that a tab is
            // named once, and the person naming them wanted a chord. R for rename, beside N for
            // name, and free in both keymaps - Ghostty's ⌘⇧ chords on macOS leave R alone.
            Action::RenameTab => Some(Chord::new(Key::KeyR, shifted)),
            Action::ClosePane => Some(Chord::new(Key::KeyW, command)),
            // A browser's chord for putting back what ⌘W closed, and ⌘W closes a pane here.
            Action::ReopenPane => Some(Chord::new(Key::KeyT, shifted)),
            Action::NextPane => Some(Chord::new(Key::BracketRight, command)),
            Action::PreviousPane => Some(Chord::new(Key::BracketLeft, command)),
            // The arrows walk the agent list as they walk any list, with ⌘⌃ on them: ⌘⌥ moves
            // between the panes on screen and ⌘⌃⇧ resizes them. Not Ghostty's, which puts
            // resize_split on ⌘⌃ and the arrows; Zeno's resize took a third finger already.
            Action::NextInRoster => Some(Chord::new(Key::ArrowDown, listing)),
            Action::PreviousInRoster => Some(Chord::new(Key::ArrowUp, listing)),
            Action::FocusLeft => Some(Chord::new(Key::ArrowLeft, optioned)),
            Action::FocusRight => Some(Chord::new(Key::ArrowRight, optioned)),
            Action::FocusUp => Some(Chord::new(Key::ArrowUp, optioned)),
            Action::FocusDown => Some(Chord::new(Key::ArrowDown, optioned)),
            // ⌘1 to ⌘9, where every tabbed application on this platform puts them, naming a tab
            // as they do there. The press after one names a pane inside that tab, which is the
            // part no other application has: an agent is a pane, and two presses reach any of the
            // first nine panes in any of the first nine tabs.
            Action::NumberedChord(number) => Some(Chord::new(
                NUMBERED_DIGITS
                    .get(usize::from(number).wrapping_sub(1))
                    .copied()
                    .unwrap_or(Key::Digit1),
                command,
            )),
            // Zeno's own, since Ghostty has no equivalent, on a chord free in both keymaps:
            // Ghostty's ⌘⇧ chords leave A alone on macOS. A for asking, and the chord Slack puts
            // the same jump on, All Unreads, so a hand that has done this before already knows.
            Action::FocusAsking => Some(Chord::new(Key::KeyA, shifted)),
            // Zeno's own, since Ghostty keeps no history. The third walk on the bracket keys:
            // ⌘[ and ⌘] step through panes, ⌘⇧ through tabs, and ⌘⌥ through where you have
            // been. Not Xcode's ⌃⌘← and ⌃⌘→, which are Ghostty's resize.
            Action::FocusBack => Some(Chord::new(Key::BracketLeft, optioned)),
            Action::FocusForward => Some(Chord::new(Key::BracketRight, optioned)),
            // Quick open's chord in most Mac editors, and free in Ghostty's keymap, which keeps
            // ⌘K for clear_screen (Fencil `omni-bar-actions`). Shift asks for actions alone, as
            // a command palette's ⌘⇧P does.
            Action::OmniBar => Some(Chord::new(Key::KeyP, command)),
            Action::OmniBarActions => Some(Chord::new(Key::KeyP, shifted)),
            Action::ResizeLeft => Some(Chord::new(Key::ArrowLeft, resizing)),
            Action::ResizeRight => Some(Chord::new(Key::ArrowRight, resizing)),
            Action::ResizeUp => Some(Chord::new(Key::ArrowUp, resizing)),
            Action::ResizeDown => Some(Chord::new(Key::ArrowDown, resizing)),
            // Ghostty's, and the platform's: ⌘F opens a find and ⌘G walks it in every Mac app
            // that has one. Ghostty spells the walk `navigate_search:next|previous` on exactly
            // these chords, so somebody arriving from it needs nothing new.
            Action::Find => Some(Chord::new(Key::KeyF, command)),
            Action::FindNext => Some(Chord::new(Key::KeyG, command)),
            Action::FindPrevious => Some(Chord::new(Key::KeyG, shifted)),
            // Free in Ghostty's macOS defaults and Zeno's; sits one finger from cmd+c Copy.
            Action::CopyMode => Some(Chord::new(Key::KeyC, shifted)),
            // Send in Mail and Messages, and nothing else in Zeno is on it. A command chord
            // normally never reaches a pane, but this one does whenever no text field of
            // Zeno's holds the keyboard, since the shell gives it no menu key equivalent.
            Action::SendMessage => Some(Chord::new(Key::Enter, command)),
            // What leaves a sheet, a find bar or a banner's reply on this platform. Escape is
            // also what a terminal program reads most, which is why the conversation matches it
            // rather than the menu: with no conversation shown, it reaches the pane.
            Action::CloseConversation => Some(Chord::new(Key::Escape, Modifiers::NONE)),
            Action::Zoom => Some(Chord::new(Key::Enter, shifted)),
            // Ghostty's macOS chord, beside its resize chords on ⌘⌃.
            Action::EqualizePanes => {
                Some(Chord::new(Key::Equal, Modifiers(Modifiers::SUPER.0 | Modifiers::CONTROL.0)))
            }
            // Ghostty's macOS chords for its own binding actions, so somebody arriving from it
            // keeps them.
            Action::ScrollToTop => Some(Chord::new(Key::Home, command)),
            Action::ScrollToBottom => Some(Chord::new(Key::End, command)),
            Action::ScrollPageUp => Some(Chord::new(Key::PageUp, command)),
            Action::ScrollPageDown => Some(Chord::new(Key::PageDown, command)),
            Action::JumpToPreviousPrompt => Some(Chord::new(Key::ArrowUp, shifted)),
            Action::JumpToNextPrompt => Some(Chord::new(Key::ArrowDown, shifted)),
            Action::SelectAll => Some(Chord::new(Key::KeyA, command)),
            // Ghostty's, and every macOS terminal's (Fencil `clear-screen-chord`).
            Action::ClearScreen => Some(Chord::new(Key::KeyK, command)),
            // The unshifted key rather than the plus printed above it. Ghostty binds both
            // because it lets an action carry several chords; Zeno gives each one, and the
            // one to give is the one a hand actually makes.
            Action::IncreaseFontSize => Some(Chord::new(Key::Equal, command)),
            Action::DecreaseFontSize => Some(Chord::new(Key::Minus, command)),
            Action::ResetFontSize => Some(Chord::new(Key::Digit0, command)),
            // Ghostty has no sidebar, so this one comes from the wider platform instead:
            // ⌘B is what a Mac app with a list down the side puts it on, and no terminal
            // wants the chord for anything, since a command chord never reaches a pane.
            Action::ToggleSidebar => Some(Chord::new(Key::KeyB, command)),
            // Ghostty's own, and one of the few chords it has that Zeno's config file needs
            // for the same job.
            Action::ReloadConfig => Some(Chord::new(Key::Comma, shifted)),
            // Where a list of shortcuts lives in most things that have one. Nothing in a
            // terminal wants it, and it is the chord somebody presses when they are looking
            // for exactly this.
            Action::ShowShortcuts => Some(Chord::new(Key::Slash, command)),
        }
    }
}

/// Ghostty's name for something Zeno does under another, so a `[keymap]` line carried over
/// from a Ghostty config is told which rather than only that it is wrong.
///
/// Only the names with an answer. The rest of Ghostty's binding actions are not offered: they
/// are about Ghostty's own windows, tabs and clipboard, which in Zeno are the daemon's, the
/// core's or macOS's, and the refusal for an unknown name says so.
pub fn ghostty_equivalent(name: &str) -> Option<&'static str> {
    Some(match name {
        "new_split" => {
            "`core.split_right`, `core.split_down`, `core.split_left` and `core.split_up`"
        }
        "goto_split" => {
            "`core.focus_left`, `core.focus_right`, `core.focus_up`, `core.focus_down`, \
             `core.next_pane` and `core.previous_pane`"
        }
        "resize_split" => {
            "`core.resize_left`, `core.resize_right`, `core.resize_up` and `core.resize_down`"
        }
        "toggle_split_zoom" => "`core.zoom`",
        "equalize_splits" => "`core.equalize_panes`",
        "prompt_surface_title" => "`core.rename_pane`",
        "prompt_tab_title" => "`core.rename_tab`",
        "close_surface" => "`core.close_pane`",
        "goto_tab" => {
            "`core.numbered_chord_1` to `core.numbered_chord_9`, which name a tab and then a pane \
             inside it"
        }
        "start_search" | "search" => "`core.find`",
        "navigate_search" => "`core.find_next` and `core.find_previous`",
        "jump_to_prompt" => "`core.jump_to_previous_prompt` and `core.jump_to_next_prompt`",
        "reset" => "`core.reset_terminal`",
        "copy_to_clipboard" | "paste_from_clipboard" => {
            "the Edit menu's Copy and Paste, on cmd+c and cmd+v, which System Settings can move"
        }
        "text" | "csi" | "esc" => "a chord in `[text]`, which sends the bytes it names",
        _ => return None,
    })
}

/// What each numbered chord's action is called, in order.
///
/// These were `focus_pane_1` to `focus_pane_9` while ⌘3 meant the third pane down the window,
/// and `focus_tab_1` to `focus_tab_9` before that. Neither is aliased: a file naming one is
/// refused with the name it now has ([`renamed_action`]), because it was written for a chord
/// that meant something else at the time, and whoever wrote it should see the new name rather
/// than have it applied for them.
const NUMBERED_CHORDS: [&str; 9] = [
    "numbered_chord_1",
    "numbered_chord_2",
    "numbered_chord_3",
    "numbered_chord_4",
    "numbered_chord_5",
    "numbered_chord_6",
    "numbered_chord_7",
    "numbered_chord_8",
    "numbered_chord_9",
];

/// The digit key each numbered chord sits on, in order.
const NUMBERED_DIGITS: [Key; 9] = [
    Key::Digit1,
    Key::Digit2,
    Key::Digit3,
    Key::Digit4,
    Key::Digit5,
    Key::Digit6,
    Key::Digit7,
    Key::Digit8,
    Key::Digit9,
];

/// The name an action Zeno renamed has now, for a `[keymap]` line still using the old one.
///
/// `focus_pane_3` and `focus_tab_3` both become `numbered_chord_3`: the same ⌘3, under the name
/// that says what it does.
pub fn renamed_action(name: &str) -> Option<&'static str> {
    let number = name.strip_prefix("focus_pane_").or_else(|| name.strip_prefix("focus_tab_"))?;
    let index = number.parse::<usize>().ok()?.checked_sub(1)?;
    NUMBERED_CHORDS.get(index).copied()
}

/// A key under some modifiers, as a config file spells one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Chord {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl Chord {
    pub fn new(key: Key, modifiers: Modifiers) -> Chord {
        Chord { key, modifiers }
    }

    /// Reads `cmd+shift+d`, or says what it could not read.
    ///
    /// Split on `+`, modifiers in any order, the key last. Case is ignored, because somebody
    /// writing `Cmd+D` means the same thing and a config file that silently ignored it would
    /// be worse than one that said so.
    ///
    /// The refusal names the piece it could not read rather than the whole string. A config
    /// with one bad chord in twenty is a config where "invalid keybinding" is not an answer.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("the chord is empty.".to_string());
        }
        // Split on `+`, except a trailing one, which is how somebody spells the plus key.
        // The empty pieces that leaves behind are dropped rather than read, so `cmd++` is the
        // plus key under command rather than a chord with a hole in it.
        let mut parts: Vec<&str> =
            text.split('+').map(str::trim).filter(|part| !part.is_empty()).collect();
        if text.ends_with('+') {
            parts.push("+");
        }

        let mut modifiers = Modifiers::NONE;
        let mut key = None;
        for part in parts {
            if let Some(modifier) = modifier(&part.to_ascii_lowercase()) {
                modifiers = Modifiers(modifiers.0 | modifier.0);
                continue;
            }
            if key.is_some() {
                return Err(format!(
                    "`{part}` is a second key in one chord. A chord is any number of \
                     modifiers and exactly one key."
                ));
            }
            key = Some(named_key(part).ok_or_else(|| {
                format!(
                    "`{part}` is not a key Zeno knows. Letters and digits are themselves, \
                     and the rest are spelled out: left, right, up, down, enter, tab, space, \
                     escape, backspace, delete, home, end, pageup, pagedown, f1 to f12."
                )
            })?);
        }

        match key {
            Some(key) => Ok(Chord::new(key, modifiers)),
            None => Err(format!("`{text}` is modifiers with no key.")),
        }
    }
}

/// One modifier, under any of the names people write it with.
///
/// Both the platform's word and the standard's, because both are what somebody would type: a
/// Mac user writes `cmd` and `opt`, and a config carried over from elsewhere says `super` and
/// `alt`. Reading only one of each pair makes a config that looks right and does nothing.
fn modifier(name: &str) -> Option<Modifiers> {
    match name {
        "cmd" | "command" | "super" | "win" => Some(Modifiers::SUPER),
        "opt" | "option" | "alt" => Some(Modifiers::ALT),
        "ctrl" | "control" => Some(Modifiers::CONTROL),
        "shift" => Some(Modifiers::SHIFT),
        _ => None,
    }
}

/// One key, under the name a person writes rather than the one the wire uses.
///
/// `Key::parse` reads the W3C spelling - `KeyD`, `ArrowLeft` - which is right for a corpus
/// and wrong for a file somebody hand-edits. This is the friendly half, and it falls through
/// to the W3C name so both work.
fn named_key(name: &str) -> Option<Key> {
    let lowered = name.to_ascii_lowercase();
    let mut characters = lowered.chars();
    if let (Some(single), None) = (characters.next(), characters.next()) {
        if single.is_ascii_alphabetic() {
            return Key::parse(&format!("Key{}", single.to_ascii_uppercase()));
        }
        if single.is_ascii_digit() {
            return Key::parse(&format!("Digit{single}"));
        }
    }
    if let Some((_, key)) = KEY_NAMES.iter().find(|(name, _)| *name == lowered) {
        return Some(*key);
    }
    // The W3C spelling for anything else, so that a name from the corpus or from a log line is
    // always readable here, and then the same name however it was capitalised. A config file is
    // hand-edited, so `f5`, `backslash` and `arrowleft` are what somebody writes when the friendly
    // list does not cover the key they want.
    Key::parse(name)
        .or_else(|| Key::ALL.into_iter().find(|key| key.as_str().eq_ignore_ascii_case(name)))
}

/// The names people write keys with, besides letters, digits and function keys. A key with
/// several is said back by the first.
const KEY_NAMES: &[(&str, Key)] = &[
    ("left", Key::ArrowLeft),
    ("right", Key::ArrowRight),
    ("up", Key::ArrowUp),
    ("down", Key::ArrowDown),
    ("enter", Key::Enter),
    ("return", Key::Enter),
    ("tab", Key::Tab),
    ("space", Key::Space),
    ("escape", Key::Escape),
    ("esc", Key::Escape),
    ("backspace", Key::Backspace),
    ("delete", Key::Delete),
    ("del", Key::Delete),
    ("home", Key::Home),
    ("end", Key::End),
    ("pageup", Key::PageUp),
    ("pagedown", Key::PageDown),
    ("[", Key::BracketLeft),
    ("]", Key::BracketRight),
    (",", Key::Comma),
    (".", Key::Period),
    ("/", Key::Slash),
    (";", Key::Semicolon),
    ("'", Key::Quote),
    ("-", Key::Minus),
    // Both spellings of one physical key: on a US layout the plus is printed above the equals.
    // Somebody with a numpad in mind writes NumpadAdd, which is its W3C name.
    ("=", Key::Equal),
    ("+", Key::Equal),
    ("\\", Key::Backslash),
    ("`", Key::Backquote),
];

/// The chord as a config file spells it: `cmd+shift+d`.
impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (Modifiers::SUPER, "cmd"),
            (Modifiers::CONTROL, "ctrl"),
            (Modifiers::ALT, "opt"),
            (Modifiers::SHIFT, "shift"),
        ] {
            if self.modifiers.0 & modifier.0 != 0 {
                write!(f, "{name}+")?;
            }
        }
        if let Some((name, _)) = KEY_NAMES.iter().find(|(_, key)| *key == self.key) {
            return f.write_str(name);
        }
        let name = self.key.as_str();
        let letter_or_digit = name.strip_prefix("Key").or_else(|| name.strip_prefix("Digit"));
        let is_function_key =
            name.strip_prefix(['F', 'f']).is_some_and(|number| number.parse::<u8>().is_ok());
        match letter_or_digit {
            Some(character) => f.write_str(&character.to_ascii_lowercase()),
            None if is_function_key => f.write_str(&name.to_ascii_lowercase()),
            None => f.write_str(name),
        }
    }
}

/// One entry in Zeno's shared action catalog, used by the omni bar, keymap, CLI, and API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogAction {
    /// `core.<binding>` for built-in actions, `<plugin>.<id>` for Lua plugin actions.
    pub id: String,
    pub title: String,
    /// Owning daemon id for plugin actions; empty for built-in core actions.
    pub daemon_id: String,
    pub takes_pane: bool,
    pub needs_window: bool,
}

impl CatalogAction {
    /// A plugin's action as the catalog lists it. It needs a window when its handler asks the
    /// person, and goes by its id when it has no title.
    pub fn plugin(
        id: &str,
        title: &str,
        daemon_id: &str,
        takes_pane: bool,
        interactive: bool,
    ) -> CatalogAction {
        CatalogAction {
            id: id.to_string(),
            title: if title.is_empty() { id.to_string() } else { title.to_string() },
            daemon_id: daemon_id.to_string(),
            takes_pane,
            needs_window: interactive,
        }
    }
}

/// Every action and the chord it is on: the defaults, with a config file's answers over them.
///
/// A partial config replaces the chords it names and leaves the rest, because that is what
/// somebody rebinding one key means. A file that had to restate all fifteen to change one
/// would be a file nobody edits twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bindings {
    chords: BTreeMap<Action, Chord>,
    plugin_chords: BTreeMap<String, Chord>,
    with_arguments: Vec<ArgumentBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentBinding {
    pub action: String,
    pub chord: Chord,
    pub args: serde_json::Map<String, serde_json::Value>,
}

impl ArgumentBinding {
    pub fn args_json(&self) -> String {
        if self.args.is_empty() {
            String::new()
        } else {
            serde_json::Value::Object(self.args.clone()).to_string()
        }
    }
}

impl Default for Bindings {
    fn default() -> Bindings {
        Bindings {
            chords: Action::ALL
                .into_iter()
                .filter_map(|action| Some((action, action.default_chord()?)))
                .collect(),
            plugin_chords: BTreeMap::new(),
            with_arguments: Vec::new(),
        }
    }
}

impl Bindings {
    /// Every action and the chord it is on, in the order a menu lists them.
    ///
    /// Every action, including the ones on no chord, because a shell builds its menu from this
    /// and an action with no shortcut is still something a person can pick. Two ways one gets
    /// here and they want the same answer: somebody who unbound it wanted the chord back
    /// rather than the action gone, and two of the splits ship unbound because the terminal
    /// Zeno embeds ships them that way. Dropping them here would make both invisible, and on
    /// macOS invisible means unreachable - the menu is the dispatch.
    pub fn all(&self) -> impl Iterator<Item = (Action, Option<Chord>)> + '_ {
        Action::ALL.into_iter().map(|action| (action, self.chords.get(&action).copied()))
    }

    pub fn plugins(&self) -> impl Iterator<Item = (&str, Chord)> + '_ {
        self.plugin_chords.iter().map(|(name, chord)| (name.as_str(), *chord))
    }

    pub fn argument_bindings(&self) -> &[ArgumentBinding] {
        &self.with_arguments
    }

    pub(crate) fn bind_with_arguments(&mut self, binding: ArgumentBinding) {
        self.with_arguments.push(binding);
    }

    pub(crate) fn bind_plugin(&mut self, name: String, chord: Chord) {
        self.plugin_chords.insert(name, chord);
    }

    pub fn chord(&self, action: Action) -> Option<Chord> {
        self.chords.get(&action).copied()
    }

    /// Whether `chord` is a plugin's action's, or that of an action that `counts`.
    pub fn binds(&self, chord: Chord, counts: impl Fn(Action) -> bool) -> bool {
        self.all().any(|(action, bound)| bound == Some(chord) && counts(action))
            || self.plugins().any(|(_, bound)| bound == chord)
            || self.with_arguments.iter().any(|binding| {
                binding.chord == chord && Action::parse_catalog(&binding.action).is_none_or(&counts)
            })
    }

    /// Rebinds one action, or says why it could not.
    pub fn bind(&mut self, action: Action, chord: &str) -> Result<(), String> {
        self.chords.insert(action, Chord::parse(chord)?);
        Ok(())
    }

    /// Unbinds an action outright.
    ///
    /// Worth having distinctly from "not mentioned in the config": somebody who wants ⌘W back
    /// for closing the window rather than the pane has to be able to say so, and the only
    /// alternative is binding it to a chord nobody presses.
    pub fn unbind(&mut self, action: Action) {
        self.chords.remove(&action);
    }
}
