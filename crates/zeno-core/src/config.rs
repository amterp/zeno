//! Configuration, as a file.
//!
//! Parsing only, and deliberately. Reading a file is I/O, so it happens at the edge from a
//! path the shell chose - the same division `zeno-daemon-client`'s environment rules draw by
//! taking an environment map rather than reading one. What is left here is text in
//! and records out, which is what makes configuration answerable to the corpus like
//! everything else this core decides.
//!
//! TOML rather than the JSON already in the tree, because this is the one file a person
//! hand-edits and JSON has nowhere to put a comment.
//!
//! A file is applied whole or not at all. Keeping the daemons that parsed and dropping the
//! one that did not would leave a window whose contents depend on which line had the typo,
//! and the caller's fallback - this install's own daemon on this machine - is close enough to
//! what anyone wants that the partial answer buys nothing.
//!
//! Unknown keys are refused rather than ignored. Ignoring them is what herdr's socket API did,
//! and the cost was a `target_pane_id` misspelled as `pane_id` that silently meant something
//! else (`docs/observations/herdr-0.8.0.md` section 6). A typo in a file someone
//! typed deserves a sentence naming it, not a daemon that never appears.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use toml::Value;

use crate::input::{
    Action, Binding, Bindings, Chord, OptionAsAlt, PaneInputSettings, TEXT_EDITING,
    ghostty_equivalent, renamed_action,
};

use crate::attention::Notifications;
use crate::canvas::CanvasPolicyMode;
use crate::compaction::is_directory_path;
use crate::composition::{Daemon, DaemonId, Endpoint};
use crate::link_latency::SshLatency;
use crate::link_rules::ConfigLinkRule;
use crate::plugin_setting::toml_to_json;
use crate::telemetry::TelemetrySettings;

mod callsigns;
mod file;
mod global_keymap;
mod links;
mod quick_terminal;
mod resume;
mod schedules;
mod theme;
pub use file::{
    PackageConfig, Read, ReadError, Surroundings, read, read_packages, read_with_text,
    resolve_theme,
};
pub use quick_terminal::QuickTerminal;
pub use resume::{ResumeAction, ResumeFlag, ResumeRule, parse_resume_rules};
pub use schedules::ConfigSchedule;
pub use theme::{
    BUILT_IN_THEMES, ChromeColors, ChromeSurface, ThemeFile, ThemeOffer, ThemeSource,
    built_in_theme, find_theme, theme_offers,
};

/// Everything a config file says.
///
/// `Eq` is absent because of the feel's floats, on the same terms as `Composition`: a
/// multiplier is a float, and a float has no total equality.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    /// In the order the file lists them, which is the order their regions are laid out.
    pub daemons: Vec<Daemon>,
    pub schedules: Vec<ConfigSchedule>,
    pub links: Vec<ConfigLinkRule>,
    /// Which chord asks for which of Zeno's own actions, with the file's answers over the
    /// defaults. A file that names none leaves every default in place.
    pub bindings: Bindings,
    pub global_keymap: BTreeMap<String, Chord>,
    pub quick_terminal: QuickTerminal,
    /// What the file says about keystrokes on their way to a pane, which is a different
    /// question from which chord Zeno keeps for itself.
    pub input: PaneInputSettings,
    /// The numbers that decide how the window feels to drive.
    pub feel: Feel,
    /// What the window looks like, pane and chrome alike.
    pub appearance: Appearance,
    pub theme: Option<String>,
    pub animation: PaneAnimation,
    /// How much of a window plugin overlays may take, and how fast and how much they may
    /// publish (`[plugin_ui]`).
    pub plugin_ui: crate::overlay::Limits,
    /// Where the stack of messages for the person stands in the main window
    /// (`[message_banners]`).
    pub message_banners: MessageBanners,
    /// What a pane is, for the daemon that makes one.
    pub panes: Panes,
    /// Which words a pane can be drawn as its callsign (`[callsigns]`).
    pub callsigns: crate::callsigns::CallsignSettings,
    /// Which agent states are worth interrupting somebody for.
    pub notifications: Notifications,
    /// When the connection to an SSH machine is slow enough to say so.
    pub ssh_latency: SshLatency,
    /// Whether Zeno records which of its features are used, and how much of that it keeps.
    pub telemetry: TelemetrySettings,
    /// Whether `zeno open` (including from attached SSH machines) may open URLs in the
    /// desktop browser (`open_urls`). Allowed unless the file says `deny`.
    pub open_urls: OpenUrls,
    /// Which releases an upgrade installs (`release_track`).
    pub release_track: ReleaseTrack,
    /// What an HTML canvas may do (`canvas_policy`). Unrestricted unless the file says
    /// otherwise.
    pub canvas_policy: CanvasPolicyMode,
    /// What messages between agents call you where they show you (`human_name`), beside the
    /// address `@human`. None when the file names nobody, which the app reads as your login
    /// name.
    pub human_name: Option<String>,
    /// Whether this machine's harness directories, `~/.zeno/harnesses/`, are copied to each
    /// SSH machine whose daemon Zeno installs (`sync_harnesses`). Off unless the file says
    /// `true`, since it sends a person's files to another machine.
    pub sync_harnesses: bool,
    /// Whether the app refreshes the copies harnesses keep of their adapters when it launches
    /// (`refresh_adapters_at_launch`). Off unless the file says `true`, since a refresh runs
    /// programs a harness directory ships, unasked.
    pub refresh_adapters_at_launch: bool,
    /// The packages `[packages]` names, each pinned to a commit.
    pub packages: Vec<crate::packages::PackageSpec>,
    /// Whether `theme` names something other than a theme Zeno ships.
    pub theme_custom: bool,
    /// How many files `include` brought in, through every level of including. 0 from text alone,
    /// since only [`read`] follows an include.
    pub include_count: u32,
    /// Default chords the file took for something of its own, which the actions they shipped
    /// on gave up. Empty for almost every file; the caller logs each one.
    pub given_up: Vec<GivenUp>,
    /// The blocks that were refused on their own while the rest of the file applied, each in its
    /// defaults' place. Empty for a file that applies whole.
    pub refused_sections: Vec<RefusedSection>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PaneAnimationStyle {
    #[default]
    Push,
    Bloom,
    Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaneAnimation {
    pub style: PaneAnimationStyle,
    pub push_ms: u32,
    pub bloom_ms: u32,
}

impl Default for PaneAnimation {
    fn default() -> Self {
        Self { style: PaneAnimationStyle::Push, push_ms: 200, bloom_ms: 100 }
    }
}

impl Config {
    pub fn check_quick_terminal_hotkey(&self) -> Result<(), String> {
        quick_terminal::check_hotkey(self)
    }
}

/// A block of the file refused on its own, which is left at its defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedSection {
    /// The block's table name: `keymap` or `text`.
    pub section: &'static str,
    /// Why, written for whoever wrote the file.
    pub detail: String,
}

/// A default chord the file put something else on.
///
/// The file wins, because somebody chose it and nobody chose the default: a chord that sent
/// bytes before an update gave an action a default on it should go on sending them. Refusing
/// instead would throw away the whole file for a collision its author never made. The action
/// keeps its menu item without a shortcut, and a `[keymap]` line gives it one back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GivenUp {
    pub action: Action,
    pub chord: Chord,
    pub taken_by: TakenBy,
}

/// What a file put on a default's chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakenBy {
    /// Bytes to send, in `[text]`.
    Text,
    /// Another action, in `[keymap]`.
    Action(Action),
    PluginAction,
}

/// What Zeno looks like.
///
/// Terminal and chrome settings after the selected theme and the config file are combined.
/// The renderer and the shell supply defaults for values both files leave out.
#[derive(Debug, Clone, PartialEq)]
pub struct Appearance {
    pub font: Font,
    pub colors: Colors,
    pub chrome: ChromeColors,
    /// Whether the window is drawn dark, as the theme's `[meta] appearance` says. None when the
    /// theme does not say or the config file repaints its background, so the shell decides.
    pub dark: Option<bool>,
    pub cursor: Cursor,

    /// Blank space between a pane's text and its edges, in points.
    ///
    /// Zero is a real answer rather than an absent one - a window of fifteen agent panes fits
    /// more rows without it, and somebody who wants that has to be able to say so.
    pub pane_padding: Option<u16>,

    /// The color a `[[daemon]]` block chose for its machine's mark in the agent list, by id.
    ///
    /// Only the machines whose block names one: every other machine takes the color
    /// [`crate::roster::machine_color`] draws from its name. Here rather than on the daemon
    /// itself because it describes the window and not the session, so saving it reloads like
    /// any other color instead of asking for the relaunch a changed endpoint of an attached
    /// machine needs.
    pub machine_colors: BTreeMap<DaemonId, Rgb>,
}

impl Default for Appearance {
    /// What an empty config file says, which is the default theme.
    fn default() -> Appearance {
        read_appearance(&toml::Table::new(), |_| unreachable!("an empty file names no theme"))
            .expect("the default theme parses")
    }
}

/// `[font]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Font {
    /// A family name as the system knows it - `Fira Code`, `Menlo`.
    ///
    /// Absent means whatever monospace the renderer would have picked, which is a question
    /// about the machine rather than about Zeno: a family named here that nobody installed
    /// is worse than no answer at all.
    pub family: Option<String>,

    /// In points.
    pub size: Option<f32>,
}

/// `[colors]`.
///
/// Seven that decide what a pane looks like, the rest of what Zeno's own chrome looks like,
/// and the ANSI palette a program in a pane addresses by number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Colors {
    pub background: Option<Rgb>,
    pub foreground: Option<Rgb>,
    pub cursor: Option<Rgb>,

    /// What a character under the cursor is painted in.
    pub cursor_text: Option<Rgb>,

    pub selection_background: Option<Rgb>,
    pub selection_foreground: Option<Rgb>,

    /// What bold text is painted in.
    ///
    /// Absent leaves bold to whatever colour the text already had, which is what a terminal
    /// does by default and why an agent's output reads flat here: a harness writes `**bold**`
    /// and nothing else distinguishes it. The one appearance setting that changes how readable
    /// the thing Zeno exists to show actually is.
    pub bold: Option<Rgb>,

    /// The line between two regions.
    ///
    /// One of the colours here that no renderer paints: everything else is inside a pane, and
    /// this is Zeno's own chrome. It sits with the others anyway, because a person picking
    /// colours is picking all of them at once and its being drawn by a different piece of code
    /// is not something they should have to know.
    pub divider: Option<Rgb>,

    /// Which pane a keystroke would reach.
    ///
    /// Absent follows `controlAccentColor` - the accent a person chose in System Settings,
    /// which is the platform's own answer to "which thing has focus" and already tracks a
    /// decision they made. A default of Zeno's own here would ignore that, and be worse than
    /// the collision it was raised for.
    pub focus_ring: Option<Rgb>,

    /// What each agent state is painted in, where the window paints it: a pane's outer edge
    /// and the dot on its row.
    ///
    /// Absent is the legend Zeno ships, which `docs/architecture.md` states. The core learns
    /// what a person chose and never learns what a state means - it paints nothing, and it has
    /// no table mapping a state to a hue. `zeno window` keeps the terminal's fixed sixteen
    /// and honours none of this, which is why nothing here has to be mapped onto them.
    pub agents: AgentColors,

    /// The two ends of the context ring beside an agent's row: what it is painted in with
    /// nothing used, and with all of it. The ring moves between them as the context fills.
    ///
    /// Absent is the shell's own - the platform's secondary label grey and its red - and each
    /// is optional on its own, for the reason the agent states are.
    pub context_empty: Option<Rgb>,
    pub context_full: Option<Rgb>,

    /// The sixteen ANSI colours, black through bright white, or none of them.
    ///
    /// All sixteen or nothing. A palette is a set rather than a list of independent choices -
    /// four entries of somebody's theme over twelve of the renderer's is a scheme nobody
    /// designed, and it would be indistinguishable from a file somebody stopped editing
    /// halfway.
    pub palette: Option<[Rgb; 16]>,
}

/// The agent states, as `[colors] agent_*`.
///
/// Prefixed rather than given a block of their own, because `[colors]` is already the table
/// for this subject and its keys are already compound - `selection_background`, `cursor_text`.
/// A nested table would be this file's first, to group keys that read as grouped already.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentColors {
    pub working: Option<Rgb>,
    pub blocked: Option<Rgb>,
    pub stuck: Option<Rgb>,
    pub waiting: Option<Rgb>,
    pub done: Option<Rgb>,
    pub idle: Option<Rgb>,
    /// A pane whose harness could not be read. Not a sixth thing an agent can be doing, which
    /// is why what ships for it is fainter rather than another hue.
    pub unknown: Option<Rgb>,
}

/// `[cursor]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cursor {
    pub style: Option<CursorStyle>,

    /// Absent leaves it to the program in the pane, which can ask for either and often does.
    /// Naming it here overrules that, which is what somebody who finds a blinking cursor
    /// distracting is asking for.
    pub blink: Option<bool>,
}

/// The shapes a cursor comes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStyle {
    Block,
    Bar,
    Underline,
    /// An outline rather than a filled block.
    Hollow,
}

impl CursorStyle {
    pub const READABLE: [&'static str; 4] = ["block", "bar", "underline", "hollow"];

    pub fn read(name: &str) -> Option<CursorStyle> {
        match name {
            "block" => Some(CursorStyle::Block),
            "bar" => Some(CursorStyle::Bar),
            "underline" => Some(CursorStyle::Underline),
            "hollow" => Some(CursorStyle::Hollow),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CursorStyle::Block => "block",
            CursorStyle::Bar => "bar",
            CursorStyle::Underline => "underline",
            CursorStyle::Hollow => "hollow",
        }
    }
}

/// The small answers a terminal is expected to let somebody change about how it handles.
///
/// Grouped because they share a shape rather than a subject: each is one value, read once,
/// with a defensible default, and none is a decision Zeno wants to make on somebody's
/// behalf. What the first two have in common is that getting them wrong is an irritation
/// nobody can name - a resize that moves too far, a trackpad that scrolls too slowly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Feel {
    /// How far a resize chord moves a divider.
    ///
    /// `None` leaves it to the daemon, which is what a keybinding meant before this existed
    /// and remains the default: the daemon has a step of its own already.
    /// Naming a distance is for somebody who finds that answer too coarse or too fine.
    pub resize_step: Option<ResizeStep>,

    /// What one notch of the wheel is worth, in lines.
    ///
    /// A multiplier rather than a line count, because the thing being scaled is a delta whose
    /// size is the input device's business: a trackpad reports many small ones and a wheel
    /// mouse a few large ones, and only the person using them knows which needs adjusting.
    pub scroll_multiplier: f64,

    /// Whether the pointer hides as soon as somebody types into a pane, until the mouse next
    /// moves. Off by default because it is off in Ghostty, whose answer this is.
    pub hide_pointer_while_typing: bool,
}

impl Default for Feel {
    fn default() -> Feel {
        Feel { resize_step: None, scroll_multiplier: 1.0, hide_pointer_while_typing: false }
    }
}

/// How far a resize chord moves a divider, and in what.
///
/// Two units because neither one is right for everybody. A cell is about 8 by 17 points, so a
/// single number in cells moves a divider roughly twice as far up and down as it does side to
/// side, and four symmetric chords that travel visibly different distances is not what a hand
/// expects - points are what a nudge is felt in. Cells keep their own advantage: they survive
/// a font size change, where a distance in points does not, and `cmd+=` is a thing people
/// press.
///
/// `px` is screen points, the same unit as `pane_padding` and `[font] size`, rather than
/// backing pixels. Two length keys in one file that mean different things is a trap, and on
/// this platform a number somebody calls a pixel is a point almost everywhere they meet one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeStep {
    Cells(u16),
    Points(u16),
}

impl ResizeStep {
    /// Reads `20c` or `150px`, and says what it could not read.
    ///
    /// **The suffix is required**, and that is the whole of what makes two units safe: a bare
    /// `20` meaning cells beside a suffixed `"150px"` is a form you have to know rather than
    /// read, and there is no reading of a bare number that is obviously right. Spelled `c`
    /// rather than `cells` because kitty already spells this exact ambiguity that way, so
    /// somebody arriving from a terminal that solved it has one less thing to learn.
    pub fn parse(text: &str) -> Result<ResizeStep, String> {
        let trimmed = text.trim();
        let unreadable = || {
            format!(
                "`resize_step` in the config file is `{text}`, which is not a distance Zeno \
                 can read. Write a whole number and a unit: `\"20c\"` moves twenty cells, and \
                 `\"150px\"` moves a hundred and fifty points."
            )
        };

        let (digits, step): (&str, fn(u16) -> ResizeStep) =
            if let Some(digits) = trimmed.strip_suffix("px") {
                (digits, ResizeStep::Points)
            } else if let Some(digits) = trimmed.strip_suffix('c') {
                (digits, ResizeStep::Cells)
            } else {
                return Err(unreadable());
            };

        let distance: u16 = digits.trim().parse().map_err(|_| unreadable())?;
        if distance == 0 {
            return Err(format!(
                "`resize_step` in the config file is `{text}`, so a resize chord would move \
                 nothing. Name a distance of at least one, or leave the key out to keep the \
                 daemon's own step."
            ));
        }
        Ok(step(distance))
    }

    /// This step as a fraction of `extent_points`, the region the divider moves inside, on an
    /// axis whose cell measures `cell_points` points.
    ///
    /// A fraction because that is what a divider position is: the backend holds a ratio and a
    /// distance means nothing to it until it is a fraction of something. Both units therefore
    /// need both measurements - a step in cells knows how far it wants to go only once a cell
    /// has a size, and neither knows what share of the region that is until the region has
    /// one. The conversion lives here rather than in the shell so that every caller gets the
    /// same arithmetic: a chord today, and the CLI when it arrives.
    ///
    /// A step in points is rounded to a whole cell and floored at one first, because the
    /// backend is resizing a grid: a step too small to move a column is a chord that looks
    /// broken, and the person who asked for `"4px"` on a wide font meant the smallest nudge
    /// available rather than none.
    ///
    /// The result is deliberately not capped. A step larger than the region is a number
    /// somebody wrote, and how far a divider may travel is the backend's own rule to apply -
    /// clamping here would be Zeno inventing a second, invisible limit that disagrees.
    ///
    /// `None` when the caller could not measure. It is expected to fall back to the backend's
    /// own step and say so, because a distance guessed here would be wrong by whatever the
    /// font and the window happen to be.
    pub fn fraction(self, cell_points: Option<f32>, extent_points: Option<f32>) -> Option<f32> {
        let measured = |value: Option<f32>| value.filter(|v| v.is_finite() && *v > 0.0);
        let cell = measured(cell_points)?;
        let extent = measured(extent_points)?;
        let points = match self {
            ResizeStep::Cells(cells) => f32::from(cells) * cell,
            ResizeStep::Points(points) => (f32::from(points) / cell).round().max(1.0) * cell,
        };
        Some(points / extent)
    }
}

impl std::fmt::Display for ResizeStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResizeStep::Cells(cells) => write!(f, "{cells}c"),
            ResizeStep::Points(points) => write!(f, "{points}px"),
        }
    }
}

/// What a pane is: what it runs, and how much of it a person can scroll back through.
///
/// Zeno acts on neither. It translates both onward for the daemon, the way [`Appearance`]
/// is translated onward for the renderer - and it is here for the same reason that one is.
/// A person who wants deeper scrollback was previously told to learn that herdr exists and
/// find its config file, and a `default_shell` somebody set for their own terminal decided
/// what every Zeno pane ran. Both are questions about Zeno's window, so both are asked
/// in Zeno's file.
///
/// Absent means the daemon's own default, on the same terms as an absent colour meaning the
/// renderer's: Zeno has no opinion about which shell somebody uses, and a scrollback depth
/// written down here would be a transcription of somebody else's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panes {
    /// How much of a pane's history the daemon keeps, in bytes.
    ///
    /// Bytes rather than lines because that is what the buffer is measured in - a line has
    /// no fixed size, so a count of them would be a number that did not mean what it said.
    /// Zero is a real answer: a pane that keeps only what is on screen.
    pub scrollback_bytes: Option<u64>,

    /// `[shell]`.
    pub shell: Shell,

    /// Whether a program in a pane may set the clipboard (OSC 52). Allowed unless the file
    /// says `deny`, which is Ghostty's default too: a program that copies is doing what it was
    /// asked, and one that may not reads as broken.
    pub clipboard_write: ClipboardWrite,

    /// Whether naming a pane names its agent's session too, by typing the harness's rename at
    /// the agent's prompt (MIP-5, section 10; Fencil: pane-and-session-name-sync). On unless the
    /// file says `false`. A session renamed
    /// in its harness renames the pane either way, since that types nothing.
    pub name_sessions: bool,

    /// Whether a pane whose agent reported its session starts that session again when a daemon
    /// restart or a reboot brings the pane back, with the arguments the agent was running with.
    /// On unless the file says `false`, which brings such a pane back as a shell.
    pub resume_agents: bool,

    /// How long a pane somebody closed can be reopened, in minutes: its daemon remembers it that
    /// long. An hour unless the file says otherwise; 0 remembers none.
    pub reopen_closed_minutes: u32,

    /// Whether a pane's daemon saves its scrollback to disk, so that a daemon restart, a reboot
    /// or a reopen brings the pane back with it. On unless the file says `false`, which also
    /// deletes what was saved.
    pub persist_scrollback: bool,

    /// Every Lua plugin's settings, as JSON placed as the file places them: `[plugins.<name>]`
    /// under `plugins`, `plugins.<name>` in each `[harness.<h>]` under `harness`, and each
    /// `[[directory]]`'s `path` and `plugins` under `directory`. Its daemon resolves them for
    /// each pane (`docs/lua-plugins.md`, section 13). Empty when the file sets none.
    pub plugin_settings: String,
}

impl Default for Panes {
    fn default() -> Panes {
        Panes {
            scrollback_bytes: None,
            shell: Shell::default(),
            clipboard_write: ClipboardWrite::default(),
            name_sessions: true,
            resume_agents: true,
            reopen_closed_minutes: 60,
            persist_scrollback: true,
            plugin_settings: String::new(),
        }
    }
}

/// `clipboard_write`: Ghostty's two answers to the same question, by Ghostty's names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClipboardWrite {
    #[default]
    Allow,
    Deny,
}

impl ClipboardWrite {
    pub const READABLE: [&str; 2] = ["allow", "deny"];

    pub fn parse(name: &str) -> Option<ClipboardWrite> {
        match name {
            "allow" => Some(ClipboardWrite::Allow),
            "deny" => Some(ClipboardWrite::Deny),
            _ => None,
        }
    }

    pub fn allowed(self) -> bool {
        self == ClipboardWrite::Allow
    }
}

/// `open_urls`: whether `zeno open` may open URLs in the desktop browser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OpenUrls {
    #[default]
    Allow,
    Deny,
}

impl OpenUrls {
    pub const READABLE: [&str; 2] = ["allow", "deny"];

    pub fn parse(name: &str) -> Option<OpenUrls> {
        match name {
            "allow" => Some(OpenUrls::Allow),
            "deny" => Some(OpenUrls::Deny),
            _ => None,
        }
    }

    pub fn allowed(self) -> bool {
        self == OpenUrls::Allow
    }
}

/// `release_track`: which releases an upgrade installs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReleaseTrack {
    /// The newest release promoted to stable.
    #[default]
    Stable,
    /// The newest release of all.
    Nightly,
}

impl ReleaseTrack {
    pub const READABLE: [&str; 2] = ["stable", "nightly"];

    pub fn parse(name: &str) -> Option<ReleaseTrack> {
        match name {
            "stable" => Some(ReleaseTrack::Stable),
            "nightly" => Some(ReleaseTrack::Nightly),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ReleaseTrack::Stable => "stable",
            ReleaseTrack::Nightly => "nightly",
        }
    }
}

/// What a pane runs, and how it starts.
///
/// A block rather than two root keys because they are one subject with two answers, and
/// nobody sets the second without having thought about the first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shell {
    /// The program a new pane runs.
    ///
    /// Absent means the shell the machine already thinks is yours, which is what every
    /// terminal does and what a pane did before this key existed.
    pub command: Option<String>,

    pub mode: ShellMode,

    /// Ghostty's shell integration features, each `None` for the daemon's default: `ssh_env`
    /// and `ssh_terminfo` on, `sudo` off (`docs/configuration.md` says why).
    pub ssh_env: Option<bool>,
    pub ssh_terminfo: Option<bool>,
    pub sudo: Option<bool>,

    /// How long a command in a plain shell pane must run for its end to show as done or error
    /// and to ask for you. `None` is the daemon's own answer, 5 seconds.
    pub command_done_after_seconds: Option<u32>,

    /// Programs, by name, whose runs a plain shell pane does not show as its command: an ssh
    /// wrapper or an interactive client, which is somebody at a prompt rather than work running.
    pub ignore_commands: Vec<String>,
}

/// Whether a pane's shell starts as a login shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShellMode {
    /// Let the daemon decide, which is what it did before this key existed.
    #[default]
    Auto,
    /// Reads the login files - `.zprofile`, `.profile` - as a terminal's first shell does.
    Login,
    /// Skips them, which is faster and is what a subshell would have been.
    NonLogin,
}

impl ShellMode {
    pub const READABLE: [&'static str; 3] = ["auto", "login", "non_login"];

    pub fn read(name: &str) -> Option<ShellMode> {
        match name {
            "auto" => Some(ShellMode::Auto),
            "login" => Some(ShellMode::Login),
            "non_login" => Some(ShellMode::NonLogin),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ShellMode::Auto => "auto",
            ShellMode::Login => "login",
            ShellMode::NonLogin => "non_login",
        }
    }
}

/// A colour, as the config file spells one and as a shell can paint it.
///
/// Three bytes rather than a string, so that reading the file is where a bad colour is
/// refused - a shell handed `"#gg0000"` would have to either fail or invent something, and
/// both happen too far from the person who typed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Rgb {
    /// Reads `#rrggbb`, or `rrggbb`, and says what it could not read.
    ///
    /// One spelling and its bare variant, rather than the whole CSS colour vocabulary. Names
    /// and `rgb()` would be a second colour language to document and to keep, and hex is what
    /// every terminal config in this space already uses.
    pub fn parse(text: &str) -> Result<Rgb, String> {
        let digits = text.strip_prefix('#').unwrap_or(text);
        if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            let (preview, suffix) = text
                .char_indices()
                .nth(48)
                .map_or((text, ""), |(offset, _)| (&text[..offset], "…"));
            return Err(format!(
                "`{preview}{suffix}` is not a color Zeno can read. Write six hex digits, with or \
                 without a leading hash - `#4a4a4a`."
            ));
        }
        let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).unwrap_or_default();
        Ok(Rgb { red: byte(0), green: byte(2), blue: byte(4) })
    }
}

impl std::fmt::Display for Rgb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.red, self.green, self.blue)
    }
}

/// The keys a `[[daemon]]` block may carry.
const DAEMON_KEYS: [&str; 5] = ["id", "socket", "host", "ssh_options", "color"];

/// The keys the file itself may carry.
const ROOT_KEYS: [&str; 42] = [
    "theme",
    "chrome",
    "daemon",
    "schedule",
    "links",
    "keymap",
    "global_keymap",
    "quick_terminal",
    "text",
    "option_as_alt",
    "resize_step",
    "scroll_multiplier",
    "hide_pointer_while_typing",
    "pane_padding",
    "scrollback_bytes",
    "clipboard_write",
    "open_urls",
    "release_track",
    "canvas_policy",
    "name_sessions",
    "harness",
    "directory",
    "plugins",
    "lua",
    "resume_agents",
    "reopen_closed_minutes",
    "persist_scrollback",
    "human_name",
    "sync_harnesses",
    "refresh_adapters_at_launch",
    "font",
    "colors",
    "cursor",
    "shell",
    "notifications",
    "ssh_latency",
    "animation",
    "plugin_ui",
    "message_banners",
    "telemetry",
    "packages",
    "callsigns",
];

/// The root keys a file may still carry though nothing reads them for a setting. Each has a
/// refusal of its own naming what to write instead, so [`known_keys`] is not to offer them.
const RETIRED_ROOT_KEYS: [&str; 2] = ["numbered_chords", "canvas_scripts"];

/// The keys a `[harness.<name>]` block may carry.
const HARNESS_KEYS: [&str; 1] = ["plugins"];

/// The keys a `[[directory]]` block may carry.
const DIRECTORY_KEYS: [&str; 2] = ["path", "plugins"];

/// The keys `[font]` may carry.
const FONT_KEYS: [&str; 2] = ["family", "size"];

/// The keys `[colors]` may carry.
const COLOR_KEYS: [&str; 19] = [
    "background",
    "foreground",
    "cursor",
    "cursor_text",
    "selection_background",
    "selection_foreground",
    "bold",
    "divider",
    "focus_ring",
    "agent_working",
    "agent_blocked",
    "agent_stuck",
    "agent_waiting",
    "agent_done",
    "agent_idle",
    "agent_unknown",
    "context_empty",
    "context_full",
    "palette",
];

/// The keys `[cursor]` may carry.
const CURSOR_KEYS: [&str; 2] = ["style", "blink"];

/// The keys `[shell]` may carry.
const SHELL_KEYS: [&str; 7] = [
    "command",
    "mode",
    "ssh_env",
    "ssh_terminfo",
    "sudo",
    "command_done_after_seconds",
    "ignore_commands",
];

/// The keys `[notifications]` may carry.
const NOTIFICATION_KEYS: [&str; 6] = ["blocked", "stuck", "programs", "messages", "done", "muted"];

/// The keys `[ssh_latency]` may carry.
const SSH_LATENCY_KEYS: [&str; 3] = ["warn_above_ms", "clear_below_ms", "measure_every_seconds"];
const ANIMATION_KEYS: [&str; 3] = ["style", "push_ms", "bloom_ms"];
const PLUGIN_UI_KEYS: [&str; 8] = [
    "allow_spotlight",
    "stack_gap_pt",
    "max_stack_height_pct",
    "max_window_coverage_pct",
    "max_overlays_per_publisher",
    "max_card_bytes",
    "max_updates_per_second",
    "link_preview_delay_ms",
];

const MESSAGE_BANNER_KEYS: [&str; 2] = ["position", "inset_pt"];

/// The keys `[telemetry]` may carry.
const TELEMETRY_KEYS: [&str; 3] = ["enabled", "retain_days", "max_disk_mb"];

/// Reads a config file's text.
///
/// The refusal is prose rather than an error type, for the reason the seam's `Failure` is:
/// there is nothing here a caller can usefully branch on, and the only thing to do with a
/// bad config is tell whoever wrote it which line to look at.
pub fn parse(text: &str) -> Result<Config, String> {
    parse_with_theme(text, |name| {
        built_in_theme(name).ok_or_else(|| format!("No built-in theme named {name:?}."))
    })
}

pub fn parse_with_theme(
    text: &str,
    load_theme: impl FnOnce(&str) -> Result<ThemeFile, String>,
) -> Result<Config, String> {
    let config = config_from_table(
        &parse_table(text)?,
        ConfigScope::Complete,
        load_theme,
        crate::packages::read,
    )?;
    config.check_quick_terminal_hotkey()?;
    schedules::check_targets(&config)?;
    Ok(config)
}

fn parse_table(text: &str) -> Result<toml::Table, String> {
    // The parser's own message is appended rather than reworded, because it carries the line
    // and the column and nothing here could reconstruct either.
    toml::from_str(text).map_err(|error| {
        format!(
            "the config file is not valid TOML, so none of it was applied. The parser says: {error}"
        )
    })
}

#[derive(Clone, Copy)]
enum ConfigScope {
    Complete,
    Layer,
}

#[derive(Debug)]
struct Diagnostic {
    detail: String,
    keys: Vec<String>,
}

impl Diagnostic {
    fn setting(detail: String, key: &str) -> Self {
        Self { detail, keys: vec![key.to_owned()] }
    }

    fn in_table(mut self, key: &str) -> Self {
        self.keys.insert(0, key.to_owned());
        self
    }
}

impl From<String> for Diagnostic {
    fn from(detail: String) -> Self {
        Self { detail, keys: Vec::new() }
    }
}

impl From<Diagnostic> for String {
    fn from(diagnostic: Diagnostic) -> Self {
        diagnostic.detail
    }
}

fn config_from_table(
    root: &toml::Table,
    scope: ConfigScope,
    load_theme: impl FnOnce(&str) -> Result<ThemeFile, String>,
    read_packages: impl FnOnce(&toml::Table) -> Result<Vec<crate::packages::PackageSpec>, String>,
) -> Result<Config, Diagnostic> {
    if root.contains_key("resume") {
        return Err("OSC 7577 resume rules live in the owning daemon's `~/.zeno/resume.toml` \
             (`$ZENO_HOME/resume.toml` if set), not in `config.toml`. Move them to \
             `resume.toml` under `[[rules]]`."
            .to_string()
            .into());
    }
    moved_compaction_keys(root, "the config file", Placement::Root)?;
    known_keys(
        root.keys().filter(|key| !RETIRED_ROOT_KEYS.contains(&key.as_str())),
        &ROOT_KEYS,
        "the config file",
    )?;

    let mut daemons: Vec<Daemon> = Vec::new();
    let mut machine_colors = BTreeMap::new();
    for (index, block) in daemon_blocks(root)?.iter().enumerate() {
        let (daemon, chosen) = read_daemon(block, index)?;
        if let Some(clash) = daemons.iter().find(|held| held.id == daemon.id) {
            return Err(format!(
                "two daemons are called `{}`, and a name is how everything else refers to \
                 one - a region, a log line, a pane that belongs to it. None of the file was \
                 applied. Rename one: the first is {}, the second is {}.",
                daemon.id,
                describe(&clash.endpoint),
                describe(&daemon.endpoint),
            )
            .into());
        }
        if let Some(chosen) = chosen {
            machine_colors.insert(daemon.id.clone(), chosen);
        }
        daemons.push(daemon);
    }
    // `[text]` is read first so that `[keymap]` can be refused for colliding with it. The two
    // blocks are keyed opposite ways round - one by action, one by chord - so neither can see
    // a collision from inside itself, and a chord claimed by both goes to the menu and never
    // reaches the pane.
    //
    // Either block refused leaves its defaults and the rest of the file in place: these two are
    // what an upgrade renames out from under a file, and the cost of falling back to defaults is
    // a chord, where the cost of refusing the file was every `[[daemon]]` in it.
    let mut refused_sections = Vec::new();
    let text = read_text(root).unwrap_or_else(|detail| {
        refused_sections.push(RefusedSection { section: "text", detail });
        BTreeMap::new()
    });
    let complete_daemons = matches!(scope, ConfigScope::Complete).then_some(daemons.as_slice());
    let (bindings, given_up) =
        read_keymap(root, &text, complete_daemons).unwrap_or_else(|detail| {
            refused_sections.push(RefusedSection { section: "keymap", detail });
            let mut bindings = Bindings::default();
            let given_up =
                give_up_taken_defaults(&mut bindings, &BTreeSet::new(), &BTreeMap::new(), &text);
            (bindings, given_up)
        });
    let quick_terminal = quick_terminal::read(root)?;
    let theme =
        string(root, "theme", "the config file")?.filter(|name| name != theme::DEFAULT_THEME);
    Ok(Config {
        daemons,
        schedules: schedules::read(root)?,
        links: links::read(root)?,
        bindings,
        global_keymap: global_keymap::read(root)?,
        quick_terminal,
        given_up,
        refused_sections,
        input: PaneInputSettings { option_as_alt: read_option_as_alt(root)?, text },
        feel: read_feel(root)?,
        appearance: Appearance { machine_colors, ..read_appearance(root, load_theme)? },
        animation: read_animation(block(root, "animation", &ANIMATION_KEYS)?.as_ref())?,
        plugin_ui: read_plugin_ui(block(root, "plugin_ui", &PLUGIN_UI_KEYS)?.as_ref())?,
        message_banners: read_message_banners(
            block(root, "message_banners", &MESSAGE_BANNER_KEYS)?.as_ref(),
        )?,
        panes: read_panes(root)?,
        callsigns: callsigns::read(root)?,
        notifications: read_notifications(block(root, "notifications", &NOTIFICATION_KEYS)?)?,
        ssh_latency: read_ssh_latency(block(root, "ssh_latency", &SSH_LATENCY_KEYS)?.as_ref())?,
        telemetry: read_telemetry(block(root, "telemetry", &TELEMETRY_KEYS)?.as_ref())?,
        open_urls: read_open_urls(root)?,
        release_track: read_release_track(root)?,
        canvas_policy: read_canvas_policy(root)?,
        human_name: read_human_name(root)?,
        sync_harnesses: read_switch(
            root,
            "sync_harnesses",
            "copies ~/.zeno/harnesses/ to each SSH machine whose daemon Zeno installs",
        )?,
        refresh_adapters_at_launch: read_switch(
            root,
            "refresh_adapters_at_launch",
            "refreshes, when Zeno launches, each harness's copy of its adapter that differs",
        )?,
        packages: read_packages(root)?,
        theme_custom: theme.as_ref().is_some_and(|name| built_in_theme(name).is_none()),
        theme,
        include_count: 0,
    })
}

/// A root key that is true or false, off when the file leaves it out. `does` says what `true`
/// does, for the refusal of anything else.
fn read_switch(root: &toml::Table, key: &str, does: &str) -> Result<bool, String> {
    let Some(value) = root.get(key) else { return Ok(false) };
    value.as_bool().ok_or_else(|| {
        format!(
            "`{key}` in the config file is {}, and it has to be true or false. None of the file \
             was applied. `true` {does}.",
            described(value)
        )
    })
}

fn read_canvas_policy(root: &toml::Table) -> Result<CanvasPolicyMode, String> {
    read_retired_canvas_scripts(root)?;
    let Some(value) = root.get("canvas_policy") else { return Ok(CanvasPolicyMode::default()) };
    value.as_str().and_then(CanvasPolicyMode::from_name).ok_or_else(|| {
        format!(
            "`canvas_policy` in the config file is {}, and it has to be \"unrestricted\", \
             \"offline\" or \"no-scripts\". None of the file was applied. \"offline\" keeps an \
             HTML canvas off the network, and \"no-scripts\" also keeps its scripts from running.",
            value.as_str().map_or_else(|| described(value).to_string(), |name| format!("{name:?}")),
        )
    })
}

/// `canvas_scripts`, the boolean `canvas_policy` replaced.
///
/// Still a key the parser knows, so that a file carrying it is told which key to write
/// rather than that the key is unknown. It is refused whatever it says: `true` used to mean
/// scripts without the network, which is no longer the default.
fn read_retired_canvas_scripts(root: &toml::Table) -> Result<(), String> {
    if !root.contains_key("canvas_scripts") {
        return Ok(());
    }
    Err("`canvas_scripts` in the config file was replaced by `canvas_policy`, so none of the \
         file was applied. Write `canvas_policy = \"no-scripts\"` where the file said \
         `canvas_scripts = false`, and `canvas_policy = \"offline\"` to keep what `true` did: \
         scripts that cannot reach the network. Deleting the line gives the default, \
         \"unrestricted\", where an HTML canvas runs its scripts and may use the network."
        .to_string())
}

fn read_open_urls(root: &toml::Table) -> Result<OpenUrls, String> {
    let Some(value) = root.get("open_urls") else { return Ok(OpenUrls::Allow) };
    let refused = |what: String| {
        format!(
            "`open_urls` in the config file is {what}, and it has to be one of {}. None of the \
             file was applied.",
            quoted(&OpenUrls::READABLE),
        )
    };
    let name = value.as_str().ok_or_else(|| refused(described(value).to_string()))?;
    OpenUrls::parse(name).ok_or_else(|| refused(format!("{name:?}")))
}

fn read_release_track(root: &toml::Table) -> Result<ReleaseTrack, String> {
    let Some(value) = root.get("release_track") else { return Ok(ReleaseTrack::default()) };
    let refused = |what: String| {
        format!(
            "`release_track` in the config file is {what}, and it has to be one of {}. None of \
             the file was applied. \"nightly\" upgrades to every release, and \"stable\" only to \
             those promoted after some days of use.",
            quoted(&ReleaseTrack::READABLE),
        )
    };
    let name = value.as_str().ok_or_else(|| refused(described(value).to_string()))?;
    ReleaseTrack::parse(name).ok_or_else(|| refused(format!("{name:?}")))
}

/// The longest `human_name` taken, in bytes: a name, not a sentence, and every message's
/// framing carries it.
const LONGEST_HUMAN_NAME: usize = 64;

/// `human_name`: any text a line can hold, since it is a person's name rather than an address.
fn read_human_name(root: &toml::Table) -> Result<Option<String>, String> {
    let Some(value) = root.get("human_name") else { return Ok(None) };
    let refused = |what: String| {
        format!(
            "`human_name` in the config file is {what}. None of the file was applied. It is what \
             messages call you beside `@human`, which stays your address."
        )
    };
    let name = value
        .as_str()
        .ok_or_else(|| refused(format!("{}, and it has to be a string", described(value))))?
        .trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(refused(
            "empty or holds a line break, and it has to be a name on one line".to_string(),
        ));
    }
    if name.len() > LONGEST_HUMAN_NAME {
        return Err(refused(format!(
            "{} bytes long, and it can be at most {LONGEST_HUMAN_NAME}",
            name.len()
        )));
    }
    Ok(Some(name.to_string()))
}

/// `[notifications]`.
///
/// Every key defaults to on except the mute, so a file that says nothing gets the behaviour
/// the product promises: an agent that needs you says so. A file naming one key changes one
/// answer, the way `[keymap]` does.
fn read_notifications(block: Option<toml::Table>) -> Result<Notifications, String> {
    let Some(block) = block else { return Ok(Notifications::default()) };
    let mut notifications = Notifications::default();
    for (key, held) in [
        ("blocked", &mut notifications.blocked),
        ("stuck", &mut notifications.stuck),
        ("programs", &mut notifications.programs),
        ("messages", &mut notifications.messages),
        ("done", &mut notifications.done),
        ("muted", &mut notifications.muted),
    ] {
        if let Some(value) = block.get(key) {
            *held = value.as_bool().ok_or_else(|| {
                format!(
                    "`{key}` in the config file's [notifications] is {}, and it has to be true \
                     or false. None of the file was applied. `muted` silences them all without \
                     forgetting which of them you wanted.",
                    described(value)
                )
            })?;
        }
    }
    Ok(notifications)
}

/// `[ssh_latency]`.
fn read_ssh_latency(block: Option<&toml::Table>) -> Result<SshLatency, String> {
    let mut limits = SshLatency::default();
    let Some(block) = block else { return Ok(limits) };
    let whole = |key: &str, unit: &str| {
        let Some(value) = block.get(key) else { return Ok(None) };
        let number = value.as_integer().and_then(|number| u32::try_from(number).ok());
        number.map(|number| Some(u64::from(number))).ok_or_else(|| {
            format!(
                "`{key}` in the config file's [ssh_latency] is {}, and it has to be a whole number \
                 of {unit}, zero or more. None of the file was applied.",
                written(value)
            )
        })
    };
    if let Some(ms) = whole("warn_above_ms", "milliseconds")? {
        limits.warn_above = Duration::from_millis(ms);
        // A file that only lowers the first limit should not have to name the second.
        limits.clear_below = limits.clear_below.min(limits.warn_above);
    }
    if let Some(ms) = whole("clear_below_ms", "milliseconds")? {
        limits.clear_below = Duration::from_millis(ms);
    }
    if let Some(seconds) = whole("measure_every_seconds", "seconds")? {
        limits.measure_every = (seconds > 0).then(|| Duration::from_secs(seconds));
    }
    if limits.clear_below > limits.warn_above {
        return Err(format!(
            "[ssh_latency] in the config file clears its warning below {} ms and raises it above {} \
             ms, so a connection between the two would be slow and quick at once. None of the file \
             was applied. `clear_below_ms` has to be no more than `warn_above_ms`.",
            limits.clear_below.as_millis(),
            limits.warn_above.as_millis()
        ));
    }
    Ok(limits)
}

fn read_animation(block: Option<&toml::Table>) -> Result<PaneAnimation, String> {
    let defaults = PaneAnimation::default();
    let Some(block) = block else { return Ok(defaults) };
    let style = match string(block, "style", "the config file's [animation]")?.as_deref() {
        None | Some("push") => PaneAnimationStyle::Push,
        Some("bloom") => PaneAnimationStyle::Bloom,
        Some("instant") => PaneAnimationStyle::Instant,
        Some(style) => {
            return Err(format!(
                "The config file's [animation] style is {style:?}. Use \"push\", \"bloom\", or \
                 \"instant\". None of the file was applied."
            ));
        }
    };
    let duration_ms = |key, default| {
        let Some(value) = block.get(key) else { return Ok(default) };
        value.as_integer().and_then(|number| u32::try_from(number).ok()).ok_or_else(|| {
            format!(
                "{key:?} in the config file's [animation] is {}, and it has to be a whole \
                 number of milliseconds from 0 to {}. None of the file was applied.",
                written(value),
                u32::MAX
            )
        })
    };
    Ok(PaneAnimation {
        style,
        push_ms: duration_ms("push_ms", defaults.push_ms)?,
        bloom_ms: duration_ms("bloom_ms", defaults.bloom_ms)?,
    })
}

/// The widest gap `[plugin_ui]` takes between stacked cards.
const MAX_STACK_GAP_PT: f64 = 64.0;

/// `[plugin_ui]`: what plugin overlays may take of a window and how much they may publish.
fn read_plugin_ui(block: Option<&toml::Table>) -> Result<crate::overlay::Limits, String> {
    let mut limits = crate::overlay::Limits::default();
    let Some(block) = block else { return Ok(limits) };
    let refused = |key: &str, value: &Value, wanted: &str| {
        format!(
            "`{key}` in the config file's [plugin_ui] is {}, and it has to be {wanted}. None of \
             the file was applied.",
            written(value)
        )
    };
    let whole = |key: &str, low: u32, high: u32, unit: &str| -> Result<Option<u32>, String> {
        let Some(value) = block.get(key) else { return Ok(None) };
        value
            .as_integer()
            .and_then(|number| u32::try_from(number).ok())
            .filter(|number| (low..=high).contains(number))
            .map(Some)
            .ok_or_else(|| refused(key, value, &format!("a whole {unit} from {low} to {high}")))
    };
    if let Some(value) = block.get("allow_spotlight") {
        limits.allow_spotlight =
            value.as_bool().ok_or_else(|| refused("allow_spotlight", value, "true or false"))?;
    }
    if let Some(value) = block.get("stack_gap_pt") {
        #[allow(clippy::cast_precision_loss, reason = "the range check below bounds it")]
        let number = value.as_float().or_else(|| value.as_integer().map(|whole| whole as f64));
        limits.stack_gap_pt =
            number.filter(|gap| (0.0..=MAX_STACK_GAP_PT).contains(gap)).ok_or_else(|| {
                refused(
                    "stack_gap_pt",
                    value,
                    &format!("a number of points from 0 to {MAX_STACK_GAP_PT}"),
                )
            })?;
    }
    if let Some(pct) = whole("max_stack_height_pct", 1, 100, "percentage")? {
        limits.max_stack_height_pct = pct;
    }
    if let Some(pct) = whole("max_window_coverage_pct", 1, 100, "percentage")? {
        limits.max_window_coverage_pct = pct;
    }
    if let Some(count) = whole("max_overlays_per_publisher", 1, 64, "number of overlays")? {
        limits.max_overlays_per_publisher = count as usize;
    }
    if let Some(bytes) =
        whole("max_card_bytes", 256, crate::overlay::Limits::MOST_CARD_BYTES, "number of bytes")?
    {
        limits.max_card_bytes = bytes as usize;
    }
    if let Some(rate) = whole("max_updates_per_second", 1, 1000, "number of updates")? {
        limits.max_updates_per_second = rate;
    }
    if let Some(delay_ms) = whole("link_preview_delay_ms", 0, 5000, "number of milliseconds")? {
        limits.link_preview_delay_ms = delay_ms;
    }
    Ok(limits)
}

/// `[message_banners]`: where in the main window the messages for the person stand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MessageBanners {
    pub position: crate::overlay::Position,
    /// How far the stack stands in from the window's content edges.
    pub inset_pt: f64,
}

impl Default for MessageBanners {
    fn default() -> MessageBanners {
        MessageBanners { position: crate::overlay::Position::TopRight, inset_pt: 8.0 }
    }
}

/// The widest inset `[message_banners]` takes.
const MAX_MESSAGE_INSET_PT: f64 = 64.0;

fn read_message_banners(block: Option<&toml::Table>) -> Result<MessageBanners, String> {
    let mut banners = MessageBanners::default();
    let Some(block) = block else { return Ok(banners) };
    let refused = |key: &str, value: &Value, wanted: &str| {
        format!(
            "`{key}` in the config file's [message_banners] is {}, and it has to be {wanted}. \
             None of the file was applied.",
            written(value)
        )
    };
    if let Some(value) = block.get("position") {
        let names: Vec<&str> =
            crate::overlay::Position::ALL.iter().map(|position| position.name()).collect();
        banners.position = value
            .as_str()
            .and_then(crate::overlay::Position::from_name)
            .ok_or_else(|| refused("position", value, &format!("one of {}", names.join(", "))))?;
    }
    if let Some(value) = block.get("inset_pt") {
        #[allow(clippy::cast_precision_loss, reason = "the range check below bounds it")]
        let number = value.as_float().or_else(|| value.as_integer().map(|whole| whole as f64));
        banners.inset_pt = number
            .filter(|inset| (0.0..=MAX_MESSAGE_INSET_PT).contains(inset))
            .ok_or_else(|| {
                refused(
                    "inset_pt",
                    value,
                    &format!("a number of points from 0 to {MAX_MESSAGE_INSET_PT}"),
                )
            })?;
    }
    Ok(banners)
}

/// `[telemetry]`.
fn read_telemetry(block: Option<&toml::Table>) -> Result<TelemetrySettings, String> {
    let mut telemetry = TelemetrySettings::default();
    let Some(block) = block else { return Ok(telemetry) };
    let refused = |key: &str, value: &Value, wanted: &str| {
        format!(
            "`{key}` in the config file's [telemetry] is {}, and it has to be {wanted}. None of \
             the file was applied. `enabled = false` is what stops Zeno recording.",
            written(value)
        )
    };
    if let Some(value) = block.get("enabled") {
        telemetry.enabled =
            value.as_bool().ok_or_else(|| refused("enabled", value, "true or false"))?;
    }
    for (key, unit, held) in [
        ("retain_days", "days", &mut telemetry.retain_days),
        ("max_disk_mb", "megabytes", &mut telemetry.max_disk_mb),
    ] {
        let Some(value) = block.get(key) else { continue };
        *held = value
            .as_integer()
            .and_then(|number| u32::try_from(number).ok())
            .filter(|number| *number > 0)
            .ok_or_else(|| {
                refused(key, value, &format!("a whole number of {unit}, one or more"))
            })?;
    }
    Ok(telemetry)
}

/// `scrollback_bytes`, `clipboard_write`, `name_sessions`, the compaction thresholds,
/// `resume_agents`, `reopen_closed_minutes`, `persist_scrollback` and `[shell]`.
fn read_panes(root: &toml::Table) -> Result<Panes, Diagnostic> {
    let mut panes = Panes {
        shell: read_shell(block(root, "shell", &SHELL_KEYS)?.as_ref())?,
        ..Panes::default()
    };

    if let Some(value) = root.get("name_sessions") {
        panes.name_sessions = value.as_bool().ok_or_else(|| {
            format!(
                "`name_sessions` in the config file is {}, and it has to be true or false. None \
                 of the file was applied.",
                described(value)
            )
        })?;
    }

    if let Some(value) = root.get("resume_agents") {
        panes.resume_agents = value.as_bool().ok_or_else(|| {
            format!(
                "`resume_agents` in the config file is {}, and it has to be true or false. None \
                 of the file was applied.",
                described(value)
            )
        })?;
    }

    if let Some(value) = root.get("reopen_closed_minutes") {
        panes.reopen_closed_minutes = value
            .as_integer()
            .and_then(|minutes| u32::try_from(minutes).ok())
            .ok_or_else(|| {
                let detail = format!(
                    "`reopen_closed_minutes` in the config file is {}, and it has to be a whole \
                     number of minutes from 0 to {}. None of the file was applied. \
                     Use 0 to disable reopening closed panes.",
                    written(value),
                    u32::MAX
                );
                Diagnostic::setting(detail, "reopen_closed_minutes")
            })?;
    }

    if let Some(value) = root.get("persist_scrollback") {
        panes.persist_scrollback = value.as_bool().ok_or_else(|| {
            format!(
                "`persist_scrollback` in the config file is {}, and it has to be true or false. \
                 None of the file was applied.",
                described(value)
            )
        })?;
    }

    check_harness_and_directory_blocks(root)?;
    panes.plugin_settings = read_plugin_settings(root)?;

    if let Some(value) = root.get("clipboard_write") {
        let refused = |what: String| {
            format!(
                "`clipboard_write` in the config file is {what}, and it has to be one of {}. None \
                 of the file was applied.",
                quoted(&ClipboardWrite::READABLE),
            )
        };
        let name = value.as_str().ok_or_else(|| refused(described(value).to_string()))?;
        panes.clipboard_write =
            ClipboardWrite::parse(name).ok_or_else(|| refused(format!("{name:?}")))?;
    }

    if let Some(value) = root.get("scrollback_bytes") {
        panes.scrollback_bytes = Some(
            value.as_integer().and_then(|bytes| u64::try_from(bytes).ok()).ok_or_else(|| {
                format!(
                    "`scrollback_bytes` in the config file is {}, and it has to be a whole \
                     number of bytes, zero or more. None of the file was applied. Bytes rather \
                     than lines because that is what the daemon measures the buffer in; leave \
                     it out for its own answer.",
                    written(value)
                )
            })?,
        );
    }

    Ok(panes)
}

/// Where a block that once held compaction's thresholds is, which decides how they are
/// written now.
#[derive(Clone, Copy)]
enum Placement {
    Root,
    Scoped,
}

/// Refuses `compact_at` and `compact_nudge_at`, which moved into the `compaction` plugin's
/// settings, saying exactly what to write instead.
fn moved_compaction_keys(block: &toml::Table, where_: &str, at: Placement) -> Result<(), String> {
    for (old, new) in [("compact_at", "compact_at"), ("compact_nudge_at", "nudge_at")] {
        if !block.contains_key(old) {
            continue;
        }
        let instead = match at {
            Placement::Root => format!("`{new}` under `[plugins.compaction]`"),
            Placement::Scoped => format!("`plugins.compaction.{new}`"),
        };
        return Err(format!(
            "`{old}` in {where_} has moved: compaction is the `compaction` plugin now, so write \
             it as {instead}, with the same value. None of the file was applied."
        ));
    }
    Ok(())
}

/// Checks each `[harness.<name>]` and `[[directory]]` block: its shape, its keys, and a
/// directory's path, which [`read_plugin_settings`] relies on.
fn check_harness_and_directory_blocks(root: &toml::Table) -> Result<(), String> {
    if let Some(value) = root.get("harness") {
        let harnesses = value.as_table().ok_or_else(|| {
            format!(
                "`harness` in the config file is {}, and it has to be a block for each harness - \
                 `[harness.claude]` with its settings under it. None of the file was applied. \
                 Known keys there: {}.",
                described(value),
                HARNESS_KEYS.join(", ")
            )
        })?;
        for (name, value) in harnesses {
            let where_ = format!("the config file's [harness.{name}]");
            let block = value.as_table().ok_or_else(|| {
                format!(
                    "`harness` in the config file sets `{name}` directly, and a harness's \
                     settings go in a block under its name - `[harness.claude]`. None of the \
                     file was applied. Known keys there: {}.",
                    HARNESS_KEYS.join(", ")
                )
            })?;
            moved_compaction_keys(block, &where_, Placement::Scoped)?;
            known_keys(block.keys(), &HARNESS_KEYS, &where_)?;
        }
    }

    let mut paths: Vec<String> = Vec::new();
    for (index, block) in directory_blocks(root)?.iter().enumerate() {
        let where_ = format!("the {} `[[directory]]` block", ordinal(index));
        moved_compaction_keys(block, &where_, Placement::Scoped)?;
        known_keys(block.keys(), &DIRECTORY_KEYS, &where_)?;
        let path = string(block, "path", &where_)?.ok_or_else(|| {
            format!(
                "{where_} has no `path`, so there is no directory for its settings to apply in \
                 and none of the file was applied. Write the directory, such as `path = \
                 \"~/src/zeno\"`."
            )
        })?;
        if !is_directory_path(&path) {
            return Err(format!(
                "{where_} has the `path` {path:?}, and it has to start at `/` or at `~`, since a \
                 pane's directory is compared with it whole. None of the file was applied."
            ));
        }
        let path = directory_path(&path).to_string();
        if paths.contains(&path) {
            return Err(format!(
                "two `[[directory]]` blocks have the `path` {path:?}, so which one's settings \
                 apply there would depend on their order. None of the file was applied. Put \
                 that directory's settings in one block."
            ));
        }
        paths.push(path);
    }
    Ok(())
}

/// A `[[directory]]` path less any trailing slash, which names the same directory.
fn directory_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

pub const MAX_SPAWNS_KEY: &str = "max_spawns";
/// How many plugins each daemon runs at once, in the config file and in what is pushed.
pub const PLUGIN_THREADS_KEY: &str = "threads";
pub const PLUGIN_THREADS: std::ops::RangeInclusive<usize> = 1..=64;
/// What the lists of one pane may hold, in the config file and in what is pushed.
pub const PANE_LISTS_KEY: &str = "pane_lists_mib";
pub const PANE_LISTS_MIB: std::ops::RangeInclusive<usize> = 1..=1024;

/// Where the pushed plugin settings carry the limits of panes whose type runs code.
pub const PANE_LIMITS_KEY: &str = "pane_limits";

/// The limits of panes whose type runs code, as the pushed plugin settings carry them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaneLimits {
    /// What each pane's Lua may hold: `[lua] pane_memory_mib`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u64>,
    /// What each pane's fields may take: `[plugins] pane_fields_kib`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields_kib: Option<u64>,
    /// How many such panes a daemon makes: `[plugins] max_typed_panes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_panes: Option<u64>,
}

impl PaneLimits {
    pub const MEMORY_MIB: std::ops::RangeInclusive<u64> = 1..=1024;
    pub const FIELDS_KIB: std::ops::RangeInclusive<u64> = 1..=1024;
    pub const MAX_PANES: std::ops::RangeInclusive<u64> = 0..=1000;
}

const PANE_FIELDS_KEY: &str = "pane_fields_kib";
const MAX_TYPED_PANES_KEY: &str = "max_typed_panes";

/// The keys of `[plugins]` that are no plugin's.
const GLOBAL_PLUGIN_KEYS: [&str; 5] =
    [MAX_SPAWNS_KEY, PLUGIN_THREADS_KEY, PANE_LISTS_KEY, PANE_FIELDS_KEY, MAX_TYPED_PANES_KEY];

/// The number at `key` of `[plugins]`, when the file gives one.
fn plugins_number(
    root: &toml::Table,
    key: &str,
    range: &std::ops::RangeInclusive<u64>,
) -> Result<Option<u64>, String> {
    let plugins = root.get("plugins").and_then(Value::as_table);
    let Some(value) = plugins.and_then(|plugins| plugins.get(key)).filter(|v| !v.is_table()) else {
        return Ok(None);
    };
    let number = value.as_integer().and_then(|value| u64::try_from(value).ok());
    number.filter(|number| range.contains(number)).map(Some).ok_or_else(|| {
        format!(
            "`plugins.{key}` is {}, and has to be an integer from {} to {}. None of the file was \
             applied.",
            described(value),
            range.start(),
            range.end(),
        )
    })
}
/// Where the pushed plugin settings carry `[plugin_ui]`.
pub const PLUGIN_UI_KEY: &str = "plugin_ui";

/// The plugin settings, spawn cap and threads as [`Panes::plugin_settings`] holds them.
fn read_plugin_settings(root: &toml::Table) -> Result<String, String> {
    let mut placed = serde_json::Map::new();
    let mut pane_limits = PaneLimits {
        memory_mib: None,
        fields_kib: plugins_number(root, PANE_FIELDS_KEY, &PaneLimits::FIELDS_KIB)?,
        max_panes: plugins_number(root, MAX_TYPED_PANES_KEY, &PaneLimits::MAX_PANES)?,
    };
    if let Some(mut lua) = read_lua(root)? {
        // Beside the other limits of a pane, so that an older daemon can be sent `lua` without it.
        let pane_memory = lua.as_object_mut().and_then(|lua| lua.remove(PANE_MEMORY_KEY));
        pane_limits.memory_mib = pane_memory.as_ref().and_then(serde_json::Value::as_u64);
        placed.insert("lua".to_string(), lua);
    }
    if pane_limits != PaneLimits::default() {
        placed.insert(
            PANE_LIMITS_KEY.to_string(),
            serde_json::to_value(pane_limits).map_err(|error| error.to_string())?,
        );
    }
    // Each daemon enforces `[plugin_ui]` on what its plugins and clients publish, so it travels
    // with the plugin settings, which an app pushes again whenever they change.
    if let Some(block) = block(root, "plugin_ui", &PLUGIN_UI_KEYS)? {
        let limits = read_plugin_ui(Some(&block))?;
        placed.insert(
            PLUGIN_UI_KEY.to_string(),
            serde_json::to_value(limits).map_err(|error| error.to_string())?,
        );
    }
    if let Some(value) = root
        .get("plugins")
        .and_then(Value::as_table)
        .and_then(|plugins| plugins.get(MAX_SPAWNS_KEY))
        .filter(|value| !value.is_table())
    {
        let cap = value.as_integer().and_then(|value| u32::try_from(value).ok()).ok_or_else(|| {
            format!(
                "`plugins.max_spawns` is {}, and has to be an integer from 0 to {}. None of the file was applied.",
                described(value), u32::MAX,
            )
        })?;
        placed.insert(MAX_SPAWNS_KEY.to_string(), serde_json::Value::from(cap));
    }
    for (key, allowed) in [(PLUGIN_THREADS_KEY, PLUGIN_THREADS), (PANE_LISTS_KEY, PANE_LISTS_MIB)] {
        let plugins = root.get("plugins").and_then(Value::as_table);
        let Some(value) = plugins.and_then(|plugins| plugins.get(key)) else { continue };
        if value.is_table() {
            continue;
        }
        let number = value.as_integer().and_then(|value| usize::try_from(value).ok());
        let number = number.filter(|number| allowed.contains(number)).ok_or_else(|| {
            format!(
                "`plugins.{key}` is {}, and has to be an integer from {} to {}. None of the file \
                 was applied.",
                described(value),
                allowed.start(),
                allowed.end(),
            )
        })?;
        placed.insert(key.to_string(), serde_json::Value::from(number));
    }
    if let Some(tables) = plugin_tables(root, "the config file", true)? {
        placed.insert("plugins".to_string(), tables);
    }
    let mut harnesses = serde_json::Map::new();
    if let Some(Value::Table(blocks)) = root.get("harness") {
        for (name, block) in blocks {
            let Value::Table(block) = block else { continue };
            if let Some(tables) =
                plugin_tables(block, &format!("the config file's [harness.{name}]"), false)?
            {
                harnesses.insert(name.clone(), tables);
            }
        }
    }
    if !harnesses.is_empty() {
        placed.insert("harness".to_string(), serde_json::Value::Object(harnesses));
    }
    let mut directories = Vec::new();
    for (index, block) in directory_blocks(root)?.iter().enumerate() {
        let where_ = format!("the {} `[[directory]]` block", ordinal(index));
        let Some(tables) = plugin_tables(block, &where_, false)? else { continue };
        // `check_harness_and_directory_blocks` has checked the path.
        let path = string(block, "path", &where_)?.unwrap_or_default();
        directories.push(serde_json::json!({ "path": directory_path(&path), "plugins": tables }));
    }
    if !directories.is_empty() {
        placed.insert("directory".to_string(), serde_json::Value::Array(directories));
    }
    if placed.is_empty() {
        return Ok(String::new());
    }
    Ok(serde_json::Value::Object(placed).to_string())
}

/// The keys `[lua]` may carry: the budgets every Lua plugin runs under.
const LUA_KEYS: [&str; 3] = ["memory_mib", PANE_MEMORY_KEY, "handler_instructions"];
const PANE_MEMORY_KEY: &str = "pane_memory_mib";

/// `[lua]`, as the JSON its daemon reads (`docs/lua-plugins.md`, section 13): each budget given,
/// in its range. None when the file has no `[lua]`.
fn read_lua(root: &toml::Table) -> Result<Option<serde_json::Value>, String> {
    let Some(value) = root.get("lua") else { return Ok(None) };
    let where_ = "the config file's [lua]";
    let block = value.as_table().ok_or_else(|| {
        format!(
            "`lua` in the config file is {}, and it has to be a table - `[lua]` with its budgets \
             under it. None of the file was applied. Known keys there: {}.",
            described(value),
            LUA_KEYS.join(", ")
        )
    })?;
    known_keys(block.keys(), &LUA_KEYS, where_)?;
    let mut lua = serde_json::Map::new();
    for (key, low, high, what) in [
        ("memory_mib", 1, 1024, "the memory each plugin's Lua may hold, in MiB"),
        (PANE_MEMORY_KEY, 1, 1024, "the memory the Lua of each pane with a type may hold, in MiB"),
        (
            "handler_instructions",
            1_000_000,
            1_000_000_000,
            "how many Lua instructions one handler may run before it is stopped",
        ),
    ] {
        let Some(value) = block.get(key) else { continue };
        let number =
            value.as_integer().filter(|number| (low..=high).contains(number)).ok_or_else(|| {
                format!(
                    "`{key}` in {where_} is {}, and it has to be a whole number from {low} to \
                     {high}: {what}. None of the file was applied.",
                    written(value)
                )
            })?;
        lua.insert(key.to_string(), serde_json::Value::from(number));
    }
    Ok(Some(serde_json::Value::Object(lua)))
}

/// Refuses a plugin setting nobody will read: a plugin that is not in `installed`, or a key its
/// `plugin.toml` does not declare. A plugin whose `plugin.toml` does not read has its keys passed
/// on unchecked. Every plugin takes `enabled`, which has to be true or false.
/// Checked apart from [`parse`], since only the side that can see the installed plugins can.
pub fn check_plugin_settings(
    plugin_settings: &str,
    installed: &crate::plugin_code::Installed,
) -> Result<(), String> {
    if plugin_settings.is_empty() {
        return Ok(());
    }
    let placed: serde_json::Value =
        serde_json::from_str(plugin_settings).map_err(|error| error.to_string())?;
    for (name, where_, is_root, table) in plugin_tables_in(&placed) {
        let Some(declared) = installed.get(name) else {
            let names: Vec<&str> = installed.keys().map(String::as_str).collect();
            return Err(format!(
                "{where_} is for a plugin that is not installed, so nothing would read it. None \
                 of the file was applied. Installed plugins: {}.",
                names.join(", ")
            ));
        };
        for (key, value) in table {
            if key == "enabled" {
                if !value.is_boolean() {
                    return Err(format!(
                        "`enabled` in {where_} is {value}, and it has to be true or false. None \
                         of the file was applied."
                    ));
                }
                continue;
            }
            let declared = match declared {
                // A plugin whose manifest does not read is not loaded, and `zeno plugin list`
                // says why; refusing the file for it would hold back every other setting too.
                crate::plugin_code::Declared::AnyKey
                | crate::plugin_code::Declared::Unreadable(_) => {
                    continue;
                }
                crate::plugin_code::Declared::Settings(declared) => declared,
            };
            let Some(spec) = declared.get(key) else {
                let mut known: Vec<&str> = declared.keys().map(String::as_str).collect();
                known.push("enabled");
                return Err(format!(
                    "{where_} has a key called {key:?}, which the plugin does not declare. None \
                     of the file was applied, because a key nobody reads is usually a \
                     misspelling of one somebody meant. Known keys here: {}.",
                    known.join(", ")
                ));
            };
            if !is_root && spec.is_root_only() {
                return Err(format!(
                    "`{key}` in {where_} is root-only and cannot be set per harness or directory; \
                     set `[plugins.{name}] {key}` instead. None of the file was applied."
                ));
            }
            if !(spec.optional && value == "none") {
                spec.check(key, value)
                    .map_err(|why| format!("{why}, in {where_}. None of the file was applied."))?;
            }
        }
    }
    Ok(())
}

/// Each plugin's table in [`Panes::plugin_settings`], by the plugin's name, where the file sets
/// it, and whether that table is the root `[plugins.<name>]` table.
fn plugin_tables_in(
    placed: &serde_json::Value,
) -> Vec<(&str, String, bool, &serde_json::Map<String, serde_json::Value>)> {
    let mut sources = vec![("the config file".to_string(), true, &placed["plugins"])];
    for (harness, plugins) in placed["harness"].as_object().into_iter().flatten() {
        sources.push((format!("the config file's [harness.{harness}]"), false, plugins));
    }
    for (index, block) in placed["directory"].as_array().into_iter().flatten().enumerate() {
        sources.push((
            format!("the {} `[[directory]]` block", ordinal(index)),
            false,
            &block["plugins"],
        ));
    }
    let mut tables = Vec::new();
    for (where_, is_root, plugins) in sources {
        for (name, table) in plugins.as_object().into_iter().flatten() {
            if let Some(table) = table.as_object() {
                tables.push((
                    name.as_str(),
                    format!("`plugins.{name}` in {where_}"),
                    is_root,
                    table,
                ));
            }
        }
    }
    tables
}

/// The `plugins` table of `block`, as JSON, or none when it has none.
fn plugin_tables(
    block: &toml::Table,
    where_: &str,
    root: bool,
) -> Result<Option<serde_json::Value>, String> {
    let Some(value) = block.get("plugins") else { return Ok(None) };
    let not_tables = || {
        format!(
            "`plugins` in {where_} is {}, and it has to hold a table for each plugin - \
             `[plugins.compaction]`, or `plugins.compaction.enabled = false` inside a block. \
             None of the file was applied.",
            described(value)
        )
    };
    let Value::Table(tables) = value else { return Err(not_tables()) };
    let mut plugins = serde_json::Map::new();
    for (name, table) in tables {
        let is_global = GLOBAL_PLUGIN_KEYS.contains(&name.as_str());
        if root && is_global && !table.is_table() {
            continue;
        }
        if !is_plugin_name(name) {
            return Err(format!(
                "`plugins` in {where_} names `{name}`, which is not a plugin's name: a name \
                 starts with a lowercase letter and holds at most 32 lowercase letters, digits \
                 and underscores. None of the file was applied."
            ));
        }
        if !table.is_table() {
            return Err(not_tables());
        }
        plugins.insert(name.clone(), json(table));
    }
    Ok(Some(serde_json::Value::Object(plugins)))
}

fn is_plugin_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters.next().is_some_and(|first| first.is_ascii_lowercase())
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 32
}

/// A TOML value as JSON, with a date or a time as the text the file wrote.
fn json(value: &Value) -> serde_json::Value {
    match value {
        Value::String(text) => serde_json::Value::from(text.clone()),
        Value::Integer(number) => serde_json::Value::from(*number),
        Value::Float(number) => serde_json::Value::from(*number),
        Value::Boolean(flag) => serde_json::Value::from(*flag),
        Value::Datetime(when) => serde_json::Value::from(when.to_string()),
        Value::Array(items) => serde_json::Value::Array(items.iter().map(json).collect()),
        Value::Table(table) => serde_json::Value::Object(
            table.iter().map(|(key, value)| (key.clone(), json(value))).collect(),
        ),
    }
}

/// The `[[directory]]` blocks, or none when the file has none.
fn directory_blocks(root: &toml::Table) -> Result<Vec<toml::Table>, String> {
    let Some(value) = root.get("directory") else {
        return Ok(Vec::new());
    };
    let not_blocks = || {
        "the config file's `directory` is not a list of blocks, so none of the file was applied. \
         Each directory is its own `[[directory]]` block, with the double brackets, holding a \
         `path` and its settings."
            .to_string()
    };
    value
        .as_array()
        .ok_or_else(not_blocks)?
        .iter()
        .map(|entry| entry.as_table().cloned().ok_or_else(not_blocks))
        .collect()
}

fn read_shell(block: Option<&toml::Table>) -> Result<Shell, String> {
    let Some(block) = block else { return Ok(Shell::default()) };
    let mut shell = Shell::default();

    if let Some(command) = string(block, "command", "the config file's [shell]")? {
        // Refused here rather than left to the daemon, which refuses it too but a process and
        // a machine away from whoever typed it. herdr, the daemon Zeno ran first, read an
        // empty shell as "whatever SHELL says", the same as leaving the key out - and somebody
        // who wrote one meant something by it.
        if command.is_empty() {
            return Err("`command` in the config file's [shell] is empty, and a pane has to run \
                        something. None of the file was applied. Leave the key out for the shell \
                        this machine already thinks is yours."
                .to_string());
        }
        // A control character in a program name reaches the daemon as an environment or an
        // argv byte and is refused there, a process and a machine away from whoever typed it.
        if command.chars().any(char::is_control) {
            return Err(format!(
                "`command` in the config file's [shell] is {command:?}, which holds a control \
                 character. None of the file was applied. A program name is a path - if that is \
                 a pasted escape sequence, retype it."
            ));
        }
        shell.command = Some(command);
    }

    if let Some(value) = block.get("mode") {
        let name = value.as_str().ok_or_else(|| {
            format!(
                "`mode` in the config file's [shell] is {}, and it has to be one of {}. None of \
                 the file was applied.",
                described(value),
                quoted(&ShellMode::READABLE),
            )
        })?;
        shell.mode = ShellMode::read(name).ok_or_else(|| {
            format!(
                "`mode` in the config file's [shell] is {name:?}, which is not a way of starting \
                 a shell that Zeno knows, so none of the file was applied. It is one of {}.",
                quoted(&ShellMode::READABLE),
            )
        })?;
    }

    for (key, held) in [
        ("ssh_env", &mut shell.ssh_env),
        ("ssh_terminfo", &mut shell.ssh_terminfo),
        ("sudo", &mut shell.sudo),
    ] {
        if let Some(value) = block.get(key) {
            *held = Some(value.as_bool().ok_or_else(|| {
                format!(
                    "`{key}` in the config file's [shell] is {}, and it has to be true or false. \
                     None of the file was applied.",
                    described(value)
                )
            })?);
        }
    }

    if let Some(value) = block.get("command_done_after_seconds") {
        shell.command_done_after_seconds =
            Some(value.as_integer().and_then(|seconds| u32::try_from(seconds).ok()).ok_or_else(
                || {
                    format!(
                        "`command_done_after_seconds` in the config file's [shell] is {}, and it \
                         has to be a whole number of seconds, zero or more: how long a command \
                         runs before its end shows as done or error. None of the file was \
                         applied.",
                        written(value)
                    )
                },
            )?);
    }

    if let Some(names) = strings(block, "ignore_commands", "the config file's [shell]")? {
        for name in &names {
            if name.is_empty() || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(format!(
                    "`ignore_commands` in the config file's [shell] holds {name:?}, which is not \
                     a program's name. None of the file was applied. Each entry is one name, \
                     such as \"ssh\", matched against the first word of a pane's command."
                ));
            }
            if name.contains('/') {
                return Err(format!(
                    "`ignore_commands` in the config file's [shell] holds {name:?}, a path. None \
                     of the file was applied. A command is matched by its program's name \
                     without its directory, so write {:?}.",
                    name.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
                ));
            }
        }
        shell.ignore_commands = names;
    }

    Ok(shell)
}

/// The knobs at the root of the file, each absent from it more often than not.
fn read_feel(root: &toml::Table) -> Result<Feel, String> {
    let mut feel = Feel::default();

    if let Some(value) = root.get("resize_step") {
        let text = value.as_str().ok_or_else(|| unsuffixed(value))?;
        let step = ResizeStep::parse(text)
            .map_err(|why| format!("{why} None of the file was applied."))?;
        feel.resize_step = Some(step);
    }

    if let Some(value) = root.get("scroll_multiplier") {
        let multiplier = number(value, "scroll_multiplier", "the config file")?;
        if !(multiplier.is_finite() && multiplier > 0.0) {
            return Err(format!(
                "`scroll_multiplier` in the config file is {multiplier}, so the wheel would \
                 scroll nowhere or backwards. None of the file was applied. It scales what \
                 the input device reports, so 1 is the device's own answer, 2 is twice as \
                 far, and 0.5 is half."
            ));
        }
        feel.scroll_multiplier = multiplier;
    }

    if let Some(value) = root.get("hide_pointer_while_typing") {
        feel.hide_pointer_while_typing = value.as_bool().ok_or_else(|| {
            format!(
                "`hide_pointer_while_typing` in the config file is {}, and it has to be true or \
                 false. None of the file was applied.",
                described(value)
            )
        })?;
    }

    read_retired_numbered_chords(root)?;

    Ok(feel)
}

/// `numbered_chords`, which chose between two schemes for ⌘1 to ⌘9 while both were tried.
///
/// Still a key the file may carry, because a file from that trial names `tab_then_pane`, the
/// scheme that won, and refusing it would throw away somebody's whole config for asking for
/// what Zeno does anyway. `panes`, the scheme that lost, is refused like a removed action
/// name: that file expects ⌘3 to reach the third pane, and silently getting the third tab is
/// worse than being told.
fn read_retired_numbered_chords(root: &toml::Table) -> Result<(), String> {
    let Some(value) = root.get("numbered_chords") else { return Ok(()) };
    match value.as_str() {
        Some("tab_then_pane") => Ok(()),
        Some("panes") => Err("`numbered_chords` in the config file is \"panes\", a scheme Zeno \
             no longer has, so none of the file was applied. ⌘1 to ⌘9 now name a tab and the \
             press after one names a pane inside it, which is what `tab_then_pane` did. Delete \
             the line; nothing replaces it."
            .to_string()),
        other => Err(format!(
            "`numbered_chords` in the config file is {}, and the key no longer chooses anything, \
             so none of the file was applied. ⌘1 to ⌘9 always name a tab and the press after \
             one names a pane inside it. Delete the line.",
            other.map_or_else(|| described(value).to_string(), |name| format!("{name:?}")),
        )),
    }
}

/// `[font]`, `[colors]`, `[cursor]` and `pane_padding`.
fn read_appearance(
    root: &toml::Table,
    load_theme: impl FnOnce(&str) -> Result<ThemeFile, String>,
) -> Result<Appearance, Diagnostic> {
    let themed = theme::appearance(root, load_theme)?;
    let mut appearance = Appearance {
        font: read_font(block(root, "font", &FONT_KEYS)?.as_ref())?,
        colors: themed.colors,
        chrome: themed.chrome,
        dark: themed.dark,
        cursor: read_cursor(block(root, "cursor", &CURSOR_KEYS)?.as_ref())?,
        pane_padding: None,
        machine_colors: BTreeMap::new(),
    };

    if let Some(value) = root.get("pane_padding") {
        appearance.pane_padding = Some(
            value.as_integer().and_then(|points| u16::try_from(points).ok()).ok_or_else(|| {
                let detail = format!(
                    "`pane_padding` in the config file is {}, and it has to be a whole \
                     number of points from 0 to {}. None of the file was applied. Zero \
                     fits the most rows in a window. Leave it out for the renderer's default.",
                    written(value),
                    u16::MAX
                );
                Diagnostic::setting(detail, "pane_padding")
            })?,
        );
    }

    Ok(appearance)
}

/// One of the appearance blocks, checked for keys nobody reads.
///
/// Cloned rather than borrowed because the alternative is threading a lifetime through three
/// readers to save copying at most eight small values, once, at startup.
fn block(
    root: &toml::Table,
    name: &str,
    known: &[&str],
) -> Result<Option<toml::Table>, Diagnostic> {
    block_in(root, name, known, "the config file")
}

fn block_in(
    root: &toml::Table,
    name: &str,
    known: &[&str],
    source: &str,
) -> Result<Option<toml::Table>, Diagnostic> {
    let Some(value) = root.get(name) else { return Ok(None) };
    let table = value.as_table().ok_or_else(|| {
        let detail = format!(
            "`{name}` in {source} is {}, and it has to be a block - `[{name}]` with \
             its settings under it. None of the file was applied. Known keys there: {}.",
            described(value),
            known.join(", ")
        );
        Diagnostic::setting(detail, name)
    })?;
    known_keys(table.keys(), known, &format!("{source}'s [{name}]"))
        .map_err(|error| error.in_table(name))?;
    Ok(Some(table.clone()))
}

fn read_font(block: Option<&toml::Table>) -> Result<Font, Diagnostic> {
    let Some(block) = block else { return Ok(Font::default()) };

    let mut size = None;
    if let Some(value) = block.get("size") {
        let size_error = |detail| Diagnostic::setting(detail, "size").in_table("font");
        let points = number(value, "size", "the config file's [font]").map_err(size_error)?;
        // libghostty's own range. Refused here rather than clamped there, because a font size
        // of zero silently becoming 1 is a window nobody can read and no line explaining it.
        if !(points.is_finite() && (1.0..=255.0).contains(&points)) {
            return Err(size_error(format!(
                "`size` in the config file's [font] is {}, and it has to be a number of points \
                 between 1 and 255. None of the file was applied.",
                written(value)
            )));
        }
        // Narrowed only after the range check, so the cast is over a value between 1 and 255.
        // What it loses is precision past the seventh digit of a font size, which no renderer
        // takes and nobody typed.
        #[allow(clippy::cast_possible_truncation)]
        {
            size = Some(points as f32);
        }
    }

    Ok(Font {
        // An empty family is treated as absent rather than refused, because it is the one way
        // to write "whatever this machine has" in a file that otherwise names one.
        family: string(block, "family", "the config file's [font]")
            .map_err(|detail| Diagnostic::setting(detail, "family").in_table("font"))?
            .filter(|family| !family.trim().is_empty()),
        size,
    })
}

fn read_colors(block: &toml::Table, scope: &str) -> Result<Colors, Diagnostic> {
    let color = |key| color(block, key, scope);
    Ok(Colors {
        background: color("background")?,
        foreground: color("foreground")?,
        cursor: color("cursor")?,
        cursor_text: color("cursor_text")?,
        selection_background: color("selection_background")?,
        selection_foreground: color("selection_foreground")?,
        bold: color("bold")?,
        divider: color("divider")?,
        focus_ring: color("focus_ring")?,
        agents: AgentColors {
            working: color("agent_working")?,
            blocked: color("agent_blocked")?,
            stuck: color("agent_stuck")?,
            waiting: color("agent_waiting")?,
            done: color("agent_done")?,
            idle: color("agent_idle")?,
            unknown: color("agent_unknown")?,
        },
        context_empty: color("context_empty")?,
        context_full: color("context_full")?,
        palette: read_palette(block, scope)?,
    })
}

/// One `#rrggbb` under `[colors]`, refused where it was written.
fn color(block: &toml::Table, key: &str, scope: &str) -> Result<Option<Rgb>, Diagnostic> {
    let Some(value) = block.get(key) else { return Ok(None) };
    let invalid = |detail| Diagnostic::setting(detail, key);
    let text = value.as_str().ok_or_else(|| {
        invalid(format!(
            "`{key}` in {scope} is {}, and it has to be a string of six hex \
             digits - `{key} = \"#4a4a4a\"`. None of the file was applied.",
            described(value)
        ))
    })?;
    Rgb::parse(text).map(Some).map_err(|refusal| {
        invalid(format!("`{key}` in {scope}: {refusal} None of the file was applied."))
    })
}

/// The sixteen ANSI colours, all of them or none.
fn read_palette(block: &toml::Table, scope: &str) -> Result<Option<[Rgb; 16]>, String> {
    let Some(entries) = strings(block, "palette", scope)? else {
        return Ok(None);
    };
    if entries.len() != 16 {
        return Err(format!(
            "`palette` in {scope} has {} {}, and it has to have exactly 16 - \
             one for each ANSI colour, black through bright white. None of the file was \
             applied. A palette is a set rather than a list of separate choices, so a partial \
             one would leave the rest as the renderer's and produce a scheme nobody designed.",
            entries.len(),
            if entries.len() == 1 { "entry" } else { "entries" }
        ));
    }

    let mut palette = [Rgb { red: 0, green: 0, blue: 0 }; 16];
    for (at, entry) in entries.iter().enumerate() {
        palette[at] = Rgb::parse(entry).map_err(|refusal| {
            format!(
                "the {} entry of `palette` in {scope}: {refusal} None of the \
                 file was applied.",
                ordinal(at)
            )
        })?;
    }
    Ok(Some(palette))
}

fn read_cursor(block: Option<&toml::Table>) -> Result<Cursor, String> {
    let Some(block) = block else { return Ok(Cursor::default()) };
    let mut cursor = Cursor::default();

    if let Some(value) = block.get("style") {
        let name = value.as_str().ok_or_else(|| {
            format!(
                "`style` in the config file's [cursor] is {}, and it has to be one of {}. None \
                 of the file was applied.",
                described(value),
                quoted(&CursorStyle::READABLE),
            )
        })?;
        cursor.style = Some(CursorStyle::read(name).ok_or_else(|| {
            format!(
                "`style` in the config file's [cursor] is {name:?}, which is not a shape Zeno \
                 knows, so none of the file was applied. It is one of {}.",
                quoted(&CursorStyle::READABLE),
            )
        })?);
    }

    if let Some(value) = block.get("blink") {
        cursor.blink = Some(value.as_bool().ok_or_else(|| {
            format!(
                "`blink` in the config file's [cursor] is {}, and it has to be true or false. \
                 None of the file was applied. Leave it out to let the program in the pane \
                 decide, which is what it did before this key existed.",
                described(value)
            )
        })?);
    }

    Ok(cursor)
}

/// A number the file may have written as an integer or a float, since TOML tells them apart
/// and nobody writing `scroll_multiplier = 2` means anything different from `2.0`.
///
/// Whole numbers are converted through `i32`, which is exact where `i64 as f64` is not. What
/// that refuses is a knob past two billion, and every knob here is a handful of cells or a
/// small multiplier - so the refusal lands on a value nobody meant, with the same sentence as
/// any other unusable one.
fn number(value: &Value, key: &str, where_: &str) -> Result<f64, String> {
    value.as_float().or_else(|| i32::try_from(value.as_integer()?).ok().map(f64::from)).ok_or_else(
        || {
            format!(
                "`{key}` in {where_} is {}, and it has to be a number. None of the file was \
                 applied.",
                described(value)
            )
        },
    )
}

/// Whether the option key means alt, as the file says.
///
/// Zeno's default is `never`, which is macOS's own behavior: option composes `†` out of
/// `opt+t` and the pane receives that character. Right for somebody typing accents and wrong
/// for somebody whose agent binds alt chords, and only they know which they are.
fn read_option_as_alt(root: &toml::Table) -> Result<OptionAsAlt, String> {
    let Some(value) = root.get("option_as_alt") else {
        return Ok(OptionAsAlt::default());
    };
    let name = value.as_str().ok_or_else(|| {
        format!(
            "`option_as_alt` in the config file is {}, and it has to be one of {}. None of \
             the file was applied.",
            described(value),
            quoted(&OptionAsAlt::READABLE),
        )
    })?;
    OptionAsAlt::read(name).ok_or_else(|| {
        format!(
            "`option_as_alt` in the config file is {name:?}, which Zeno does not know, so \
             none of the file was applied. It is one of {}: `never` leaves option composing \
             characters the way macOS does, and the others make that side of the keyboard \
             send alt instead.",
            quoted(&OptionAsAlt::READABLE),
        )
    })
}

/// The `[text]` block: chords that stand for literal bytes.
///
/// Keyed by chord rather than by action, which is the other way round from `[keymap]`, and
/// deliberately. An action has one chord, so naming the action reads best there; text has no
/// name at all, so the chord is the only thing left to key on.
fn read_text(root: &toml::Table) -> Result<BTreeMap<Binding, Vec<u8>>, String> {
    let mut text = BTreeMap::new();
    let Some(value) = root.get("text") else {
        return Ok(text);
    };
    let block = value.as_table().ok_or_else(|| {
        format!(
            "`text` in the config file is {}, and it has to be a table of chords - `[text]` \
             with a line like `\"shift+enter\" = \"\\n\"` under it. None of [text] was applied.",
            described(value)
        )
    })?;

    for (chord, bytes) in block {
        let binding = Chord::parse(chord)
            .map(|Chord { key, modifiers }| Binding::new(key, modifiers))
            .map_err(|refusal| {
                format!(
                    "the config file's [text] has a chord `{chord}` which Zeno cannot \
                     read: {refusal} None of [text] was applied."
                )
            })?;
        let bytes = bytes.as_str().ok_or_else(|| {
            format!(
                "the config file's [text] gives `{chord}` {}, and it has to be the string to \
                 send - `\"\\n\"` for a newline. None of [text] was applied.",
                described(bytes)
            )
        })?;
        // An empty string is refused rather than taken as an unbinding. A chord bound to no
        // bytes and a chord left to the encoder look identical from the pane and mean
        // opposite things here, and nothing in the file yet needs the distinction.
        if bytes.is_empty() {
            return Err(format!(
                "the config file's [text] gives `{chord}` an empty string, so pressing it \
                 would send nothing at all. None of [text] was applied. Delete the line to \
                 leave the chord alone."
            ));
        }
        if text.insert(binding, bytes.as_bytes().to_vec()).is_some() {
            return Err(format!(
                "the config file's [text] binds `{chord}` twice under different spellings, \
                 and one of them silently wins. None of [text] was applied."
            ));
        }
    }
    Ok(text)
}

/// A list of names, quoted, for a refusal that has to say what was allowed.
fn quoted(names: &[&str]) -> String {
    names.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ")
}

type KeymapChords = BTreeMap<Binding, (TakenBy, String, String)>;

/// The `[keymap]` block, over the defaults.
///
/// Partial by design: a file that names one action rebinds one action. Requiring all fifteen
/// to change one is a file nobody edits twice, and it would silently drop an action the day
/// Zeno grew a sixteenth.
///
/// An empty chord unbinds outright, which is different from not mentioning it. Somebody who
/// wants ⌘W back for closing the window has to be able to say so, and the alternative is
/// binding it to a chord nobody presses and hoping.
fn read_keymap(
    root: &toml::Table,
    text: &BTreeMap<Binding, Vec<u8>>,
    complete_daemons: Option<&[Daemon]>,
) -> Result<(Bindings, Vec<GivenUp>), String> {
    let mut bindings = Bindings::default();
    // What each chord this block binds was written as, so a refusal can quote the spelling
    // somebody typed rather than a canonical one they would have to recognise.
    let mut claimed = KeymapChords::new();
    let mut named = BTreeSet::new();
    let Some(value) = root.get("keymap") else {
        let given_up = give_up_taken_defaults(&mut bindings, &named, &claimed, text);
        return Ok((bindings, given_up));
    };
    let block = value.as_table().ok_or_else(|| {
        format!(
            "`keymap` in the config file is {}, and it has to be a table of actions - \
             `[keymap]` with a line like `core.split_right = \"cmd+d\"` under it. None of \
             [keymap] was applied.",
            described(value)
        )
    })?;

    let mut spelled = BTreeSet::new();
    for (name, chord) in flatten_keymap_entries(block) {
        if name == "bindings" && chord.is_array() {
            continue;
        }
        // `"core.split_left"` and `core.split_left` are two keys to TOML and one action here, so
        // a file can name an action twice without the parser noticing, and the later would win.
        if !spelled.insert(name.clone()) {
            return Err(format!(
                "the config file's [keymap] names `{name}` twice, once as a quoted key \
                 (`\"{name}\" = ...`) and once nested (`{name} = ...`), and only one of them \
                 can win. None of [keymap] was applied. Delete one of the two lines."
            ));
        }
        let action = resolve_keymap_entry(&name, "keymap")?;
        let chord = chord.as_str().ok_or_else(|| {
            format!(
                "`{name}` in the config file's [keymap] is {}, and a binding is a string like \
                 `\"cmd+shift+d\"`. None of [keymap] was applied.",
                described(chord)
            )
        })?;
        if let Some(action) = action {
            named.insert(action);
            if chord.trim().is_empty() {
                bindings.unbind(action);
            } else {
                bindings.bind(action, chord).map_err(|refusal| {
                    format!(
                        "the config file binds `{name}` to `{chord}`, which Zeno cannot read: \
                         {refusal} None of [keymap] was applied."
                    )
                })?;
            }
        }
        if chord.trim().is_empty() {
            continue;
        }

        let parsed = check_keymap_chord(&name, chord, &claimed, text)?;
        if action.is_none() {
            bindings.bind_plugin(name.clone(), parsed);
        }
        let taken_by = action.map_or(TakenBy::PluginAction, TakenBy::Action);
        claimed.insert(
            Binding::new(parsed.key, parsed.modifiers),
            (taken_by, name, chord.to_string()),
        );
    }
    if let Some(blocks) = block.get("bindings").and_then(Value::as_array) {
        read_argument_bindings(blocks, complete_daemons, text, &mut claimed, &mut bindings)?;
    }
    let given_up = give_up_taken_defaults(&mut bindings, &named, &claimed, text);
    Ok((bindings, given_up))
}

fn read_argument_bindings(
    blocks: &[Value],
    complete_daemons: Option<&[Daemon]>,
    text: &BTreeMap<Binding, Vec<u8>>,
    claimed: &mut KeymapChords,
    bindings: &mut Bindings,
) -> Result<(), String> {
    for (index, item) in blocks.iter().enumerate() {
        let location = format!("[[keymap.bindings]] block {}", index + 1);
        let item = item.as_table().ok_or_else(|| format!("{location} must be a table."))?;
        known_keys(item.keys(), &["action", "chord", "args"], &location)?;
        let name = string(item, "action", &location)?
            .ok_or_else(|| format!("{location} needs an action ID."))?;
        let chord = string(item, "chord", &location)?
            .ok_or_else(|| format!("{location} needs a chord."))?;
        if chord.trim().is_empty() {
            return Err(format!("{location} has an empty chord. None of [keymap] was applied."));
        }
        let action = match Action::parse(&name) {
            Some(action) => Some(action),
            None => resolve_keymap_entry(&name, "keymap")?,
        };
        let args = match item.get("args") {
            Some(Value::Table(args)) => {
                args.iter().map(|(name, value)| (name.clone(), toml_to_json(value))).collect()
            }
            Some(_) => return Err(format!("{location} needs an args table.")),
            None => serde_json::Map::new(),
        };
        let label = format!("{location} for {name}");
        if let Some(action) = action
            && let Some(machine) =
                action.split_machine(&args).map_err(|why| format!("{label}: {why}"))?
            && let Some(daemons) = complete_daemons
            && !daemons.iter().any(|daemon| daemon.id.as_str() == machine)
        {
            return Err(format!(
                "{label} names machine `{machine}`, which has no [[daemon]] block."
            ));
        }
        let parsed = check_keymap_chord(&label, &chord, claimed, text)?;
        let taken_by = action.map_or(TakenBy::PluginAction, TakenBy::Action);
        claimed.insert(Binding::new(parsed.key, parsed.modifiers), (taken_by, label, chord));
        bindings.bind_with_arguments(crate::input::ArgumentBinding {
            action: action.map_or(name, Action::catalog_id),
            chord: parsed,
            args,
        });
    }
    Ok(())
}

fn check_keymap_chord(
    name: &str,
    chord: &str,
    claimed: &KeymapChords,
    text: &BTreeMap<Binding, Vec<u8>>,
) -> Result<Chord, String> {
    let parsed = Chord::parse(chord).map_err(|refusal| {
        format!(
            "the config file binds `{name}` to `{chord}`, which Zeno cannot read: {refusal} None of \
             [keymap] was applied."
        )
    })?;
    let binding = Binding::new(parsed.key, parsed.modifiers);
    if let Some((_, held, spelling)) = claimed.get(&binding) {
        return Err(format!(
            "the config file's [keymap] binds both `{held}` and `{name}` to `{chord}`, and \
             only one menu item can hold a shortcut - which of them the key reaches is not \
             something Zeno decides. None of [keymap] was applied. Give one of them a \
             different chord.{}",
            if spelling == chord {
                String::new()
            } else {
                format!(" (`{spelling}` and `{chord}` are the same chord.)")
            }
        ));
    }
    if text.contains_key(&binding) {
        return Err(format!(
            "the config file binds `{name}` to `{chord}` in [keymap] and gives the same \
             chord bytes to send in [text], and the menu takes it first - so the [text] \
             line would never fire. None of [keymap] was applied. Give one of them a \
             different chord."
        ));
    }
    if let Some((.., cost)) =
        TEXT_EDITING.iter().find(|(key, modifiers, ..)| Binding::new(*key, *modifiers) == binding)
    {
        return Err(format!(
            "the config file binds `{name}` to `{chord}`, which is how every pane does \
             {cost}. A menu shortcut is offered the key first, so taking this one stops \
             that working in every shell in the window and nothing on screen would connect \
             the two. None of [keymap] was applied. Give `{name}` a different chord, or \
             put `{chord}` in [text] to say what it should send instead."
        ));
    }
    Ok(parsed)
}

fn flatten_keymap_entries(block: &toml::Table) -> Vec<(String, &Value)> {
    let mut entries = Vec::new();
    for (key, val) in block {
        if let Some(sub) = val.as_table() {
            for (sub_key, sub_val) in sub {
                entries.push((format!("{key}.{sub_key}"), sub_val));
            }
        } else {
            entries.push((key.clone(), val));
        }
    }
    entries
}

fn resolve_keymap_entry(name: &str, section: &str) -> Result<Option<Action>, String> {
    if let Some(rest) = name.strip_prefix("action:") {
        return Err(format!(
            "`{name}` in the config file's [{section}] uses the removed `action:` prefix. None of \
             [{section}] was applied. Write it as `{rest}`."
        ));
    }
    if name.starts_with("core.") {
        return Ok(Some(read_keymap_action(name, section)?));
    }
    if let Some((plugin, action_name)) = name.split_once('.') {
        if !plugin_word(plugin, false) || !plugin_word(action_name, true) {
            return Err(format!(
                "`{name}` in [{section}] needs an action ID like `wake.snooze` or `core.split_right`."
            ));
        }
        return Ok(None);
    }
    Ok(Some(read_keymap_action(name, section)?))
}

fn read_keymap_action(name: &str, section: &str) -> Result<Action, String> {
    if let Some(action) = Action::parse_catalog(name) {
        return Ok(action);
    }
    let short = name.strip_prefix("core.").unwrap_or(name);
    // A Ghostty binding copied with its argument still looks up the bare action name.
    let bare = short.split_once(':').map_or(short, |(bare, _)| bare);
    Err(match ghostty_equivalent(bare) {
        _ if Action::parse(name).is_some() => format!(
            "`{name}` in the config file's [{section}] needs the `core.` prefix. None of [{section}] \
             was applied. Write it as `core.{name}`."
        ),
        _ if let Some(now) = renamed_action(short) => format!(
            "`{name}` in the config file's [{section}] is the old name of `core.{now}`, which is the \
                 same chord under a name that says what it does: the first press names a tab and \
                 the press after it a pane inside that tab. None of [{section}] was applied. Rename \
                 it `core.{now}`."
        ),
        _ if bare != short && Action::parse(bare).is_some() => format!(
            "`{name}` in the config file's [{section}] gives `core.{bare}` an argument, and \
                 the string form takes none. None of [{section}] was applied. Write it as \
                 `core.{bare}`."
        ),
        Some(ours) => format!(
            "`{name}` in the config file's [{section}] is Ghostty's name, and Zeno's is \
                 {ours}. None of [{section}] was applied."
        ),
        None => format!(
            "`{name}` in the config file's [{section}] is not something Zeno does, so \
                 none of [{section}] was applied. What it does: {}. Ghostty's binding actions \
                 outside that list are not offered: they are about Ghostty's own windows, tabs \
                 and clipboard.",
            Action::ALL.map(Action::catalog_id).join(", ")
        ),
    })
}

fn plugin_word(word: &str, allow_hyphen: bool) -> bool {
    let mut letters = word.bytes();
    word.len() <= 32
        && letters.next().is_some_and(|first| first.is_ascii_lowercase())
        && letters.all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || (allow_hyphen && byte == b'-')
        })
}

/// Unbinds each default the file did not name whose chord it gave to `[text]` or to another
/// action, and says which ([`GivenUp`]).
fn give_up_taken_defaults(
    bindings: &mut Bindings,
    named: &BTreeSet<Action>,
    claimed: &KeymapChords,
    text: &BTreeMap<Binding, Vec<u8>>,
) -> Vec<GivenUp> {
    let taken: Vec<GivenUp> = bindings
        .all()
        .filter(|(action, _)| !named.contains(action))
        .filter_map(|(action, chord)| {
            let chord = chord?;
            let binding = Binding::new(chord.key, chord.modifiers);
            let taken_by =
                if text.contains_key(&binding) { TakenBy::Text } else { claimed.get(&binding)?.0 };
            Some(GivenUp { action, chord, taken_by })
        })
        .collect();
    for given_up in &taken {
        bindings.unbind(given_up.action);
    }
    taken
}

/// The `[[daemon]]` blocks, or an empty list when the file names none.
///
/// A file with no daemons in it is allowed. It means "everything else in here, and find the
/// daemon yourself", which is what the file will look like the day it holds only a keymap.
fn daemon_blocks(root: &toml::Table) -> Result<Vec<toml::Table>, String> {
    let Some(value) = root.get("daemon") else {
        return Ok(Vec::new());
    };
    let array = value.as_array().ok_or_else(|| {
        "the config file's `daemon` is not a list of blocks, so no daemon in it was applied. \
         Each one is its own `[[daemon]]` block, with the double brackets - a single \
         `[daemon]` declares one table and is the usual way to arrive here."
            .to_string()
    })?;
    array
        .iter()
        .map(|entry| {
            entry.as_table().cloned().ok_or_else(|| {
                "one of the `[[daemon]]` entries is not a block, so no daemon in the file was \
                 applied. Every entry is a `[[daemon]]` header followed by its keys."
                    .to_string()
            })
        })
        .collect()
}

/// Checks the identity and socket of a daemon reached over SSH.
pub fn validate_ssh_daemon(id: &str, host: &str, socket: Option<&str>) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 64
        || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "{id:?} cannot name an SSH machine. Use up to 64 letters, digits, dots, underscores or hyphens."
        ));
    }
    if host.trim().is_empty() || host.starts_with('-') {
        return Err(format!("{id:?} needs an SSH destination."));
    }
    if socket.is_some_and(|path| !std::path::Path::new(path).is_absolute()) {
        return Err(format!("{id:?} needs an absolute path for its SSH socket."));
    }
    Ok(())
}

fn read_daemon(block: &toml::Table, index: usize) -> Result<(Daemon, Option<Rgb>), String> {
    let where_ = format!("the {} `[[daemon]]` block", ordinal(index));
    known_keys(block.keys(), &DAEMON_KEYS, &where_)?;

    let id = string(block, "id", &where_)?.ok_or_else(|| {
        format!(
            "{where_} has no `id`, so there is no name to refer to it by and none of the \
             file was applied. An id is Zeno's own name for a daemon rather than anything \
             the daemon knows about itself - `local` and `devenv` read well in a log line, \
             which is where they are met."
        )
    })?;
    if id.is_empty() {
        return Err(format!(
            "{where_} has an empty `id`, so nothing could refer to it and none of the file \
             was applied. Give it a name that reads well in a log line."
        ));
    }

    let socket = string(block, "socket", &where_)?;
    let host = string(block, "host", &where_)?;
    let ssh_options = strings(block, "ssh_options", &where_)?;

    let endpoint = if let Some(host) = host {
        validate_ssh_daemon(&id, &host, socket.as_deref())
            .map_err(|reason| format!("{where_}: {reason} The config did not take effect."))?;
        Endpoint::Ssh { host, options: ssh_options.unwrap_or_default(), socket_path: socket }
    } else {
        if ssh_options.is_some() {
            return Err(format!(
                "{where_} sets `ssh_options` and no `host`, so it describes a daemon on \
                     this machine reached over ssh, which is not a thing. None of the file was \
                     applied. Add the `host` this was meant for, or drop the options."
            ));
        }
        Endpoint::Local { socket_path: socket }
    };
    let chosen = match block.get("color") {
        None => None,
        Some(value) => {
            let text = value.as_str().ok_or_else(|| {
                format!(
                    "{where_} has a `color` that is {}, and it has to be a string of six hex \
                     digits - `color = \"#e5484d\"`. None of the file was applied.",
                    described(value)
                )
            })?;
            Some(Rgb::parse(text).map_err(|refusal| {
                format!("{where_} has a `color` Zeno cannot read: {refusal} None of the file was applied.")
            })?)
        }
    };
    Ok((Daemon { id: DaemonId::new(id), endpoint }, chosen))
}

/// Refuses a key nobody will read.
///
/// Named against the block it was found in, because a config file with two daemons in it
/// has two places a `hosts` could be sitting and only one of them is wrong.
fn known_keys<'a>(
    found: impl Iterator<Item = &'a String>,
    known: &[&str],
    where_: &str,
) -> Result<(), Diagnostic> {
    for key in found {
        if !known.contains(&key.as_str()) {
            // Before the list, which a narrow window cuts short.
            let meant = closest(key, known)
                .map_or_else(String::new, |meant| format!(" Did you mean `{meant}`?"));
            let detail = format!(
                "{where_} has a key called {key:?}, which Zeno does not read.{meant} None of the \
                 file was applied, because a key nobody reads is usually a misspelling of one \
                 somebody meant. Known keys here: {}.",
                known.join(", ")
            );
            return Err(Diagnostic::setting(detail, key));
        }
    }
    Ok(())
}

/// The known key `typed` most likely misspells, when one is close enough to be worth naming.
fn closest<'a>(typed: &str, known: &[&'a str]) -> Option<&'a str> {
    let typed = typed.to_lowercase();
    let (edits, key) = known
        .iter()
        .map(|key| (edits_between(&typed, key), *key))
        .min_by_key(|(edits, _)| *edits)?;
    (edits <= (typed.chars().count() / 3).max(1)).then_some(key)
}

/// How many letters to add, drop, change or swap with their neighbor to turn `a` into `b`.
fn edits_between(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut rows: Vec<Vec<usize>> = vec![(0..=b.len()).collect()];
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let changed = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut edits = changed.min(rows[i - 1][j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                edits = edits.min(rows[i - 2][j - 2] + 1);
            }
            row.push(edits);
        }
        rows.push(row);
    }
    rows[a.len()][b.len()]
}

fn string(block: &toml::Table, key: &str, where_: &str) -> Result<Option<String>, String> {
    match block.get(key) {
        None => Ok(None),
        Some(Value::String(found)) => Ok(Some(found.clone())),
        Some(found) => Err(format!(
            "{where_} sets `{key}` to {}, and it has to be a string. None of the file was \
             applied.",
            described(found)
        )),
    }
}

fn strings(block: &toml::Table, key: &str, where_: &str) -> Result<Option<Vec<String>>, String> {
    let Some(value) = block.get(key) else { return Ok(None) };
    let array = value.as_array().ok_or_else(|| {
        format!(
            "{where_} sets `{key}` to {}, and it has to be a list of strings. None of the \
             file was applied.",
            described(value)
        )
    })?;
    array
        .iter()
        .map(|entry| match entry {
            Value::String(found) => Ok(found.clone()),
            found => Err(format!(
                "{where_} has {} in its `{key}`, and every entry has to be a string. None of \
                 the file was applied.",
                described(found)
            )),
        })
        .collect::<Result<Vec<String>, String>>()
        .map(Some)
}

/// What a value is, for a message that has to say why it was refused.
/// A value as the file wrote it, when that is more use than its type.
///
/// A refusal about `pane_padding = 1.5` should say `1.5` - the type is not what is wrong with
/// it, and "is a number, and it has to be a whole number" reads like a bug in Zeno. Anything
/// that is not a number falls back to naming the type, which is all there is to say about a
/// string where a count belongs.
fn written(value: &Value) -> String {
    match value {
        Value::Integer(whole) => whole.to_string(),
        Value::Float(number) => number.to_string(),
        other => described(other).to_string(),
    }
}

/// `resize_step` written without a unit, which is the form that used to work.
///
/// Its own sentence rather than the generic refusal, because somebody meeting this is reading
/// a file that parsed yesterday: what they need is the new spelling of the number they
/// already chose, not an account of what is wrong with it. A value that is not a number gets
/// the plain form, since there is no number to hand back.
fn unsuffixed(value: &Value) -> String {
    // Only a whole number gets its own value handed back, because only a whole number is a
    // legal step: offering `"1.5c"` to somebody who wrote `1.5` would be advice that fails.
    let advice = match value {
        Value::Integer(whole) if *whole > 0 => format!(
            "Write `\"{whole}c\"` to keep moving that many cells, or `\"{whole}px\"` to move \
             that many points instead."
        ),
        _ => "Write a whole number and a unit - `\"20c\"` for cells, `\"150px\"` for points."
            .to_string(),
    };
    format!(
        "`resize_step` in the config file is {}, and it needs a unit now. None of the file was \
         applied. {advice} Two units, each spelled out, so there is nothing to guess.",
        written(value)
    )
}

fn described(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "a string",
        // One answer for both, because the difference between 2222 and 2222.0 is not what
        // anybody who typed a port without quotes needs to hear about.
        Value::Integer(_) | Value::Float(_) => "a number",
        Value::Boolean(_) => "a true or false",
        Value::Datetime(_) => "a date",
        Value::Array(_) => "a list",
        Value::Table(_) => "a block",
    }
}

/// How a daemon is reached, in a sentence.
fn describe(endpoint: &Endpoint) -> String {
    match endpoint {
        Endpoint::Local { socket_path: None } => "a daemon on this machine".to_string(),
        Endpoint::Local { socket_path: Some(path) } => {
            format!("a daemon on this machine at {path}")
        }
        Endpoint::Ssh { host, .. } => format!("a daemon on {host}"),
    }
}

fn ordinal(index: usize) -> String {
    match index {
        0 => "first".to_string(),
        1 => "second".to_string(),
        2 => "third".to_string(),
        _ => format!("{}th", index + 1),
    }
}
