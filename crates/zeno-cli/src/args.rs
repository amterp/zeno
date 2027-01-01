//! argv in, one `Request` out.
//!
//! Pure, and the reason this file exists on its own: what a command line means is the part of the
//! CLI worth pinning, and `corpus/conformance/cli.json` pins it - argv and an environment in, the
//! request it becomes or the refusal it earns. Every other part of the CLI needs a window to say
//! anything at all.
//!
//! **clap owns the syntax and this file owns the meaning.** The workspace hand-writes its config
//! parser, and this deliberately does not follow that rule: a config file is read once by Zeno
//! itself and a command line is read by whoever is holding a keyboard, so the things clap does
//! that a hand-rolled parser would not - suggesting the flag you meant, generating a `--help` that
//! cannot drift from the code, emitting shell completions, handling `--` and `--flag=value` the
//! way every other command does - are the difference between a surface somebody can guess at and
//! one they have to read first. What clap cannot know stays here: which pane a command is about
//! when nothing named one, and why there might be no answer to that.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use clap::{ArgGroup, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use zeno_core::canvas::validate_title;
use zeno_core::input::check_sent_keys;
use zeno_core::names::could_be_minted;
use zeno_proto::{
    AdjustFontSize, AdoptHelpers, ArrangePane, CanvasDocument, CanvasKind, CapturePane, ClearAgent,
    CloseConversation, ClosePane, CloseTab, CompactPane, CompactionGuards, CreateTab,
    EqualizePanes, FocusAsking, FocusHistory, FocusPane, FocusPaneAt, FocusRelative,
    FocusRosterRelative, FocusTab, FocusTabRelative, HideHelpers, HidePane, HideTab, MarkSeen,
    MarkUnread, MoveTab, OpenCanvas, PaneCompaction, QuietPane, ReadCanvas, ReadClosedPanes,
    ReadDaemons, ReadPane, ReadWindow, ReattachPane, ReloadConfig, RemoveFromTab, RenamePane,
    RenameTab, ReopenPane, Request, ResizePane, RestartAgent, SendToPane, SetPaneColor,
    SetPanePluginSettings, SetTabColor, ShowConversation, ShowHelpers, ShowPane, SplitPane,
    ToggleSidebar, UpgradeZeno, WatchPanes, WriteCanvas, ZoomPane, request,
};

use crate::pane_type::{Misuse, Task, Verb};
use crate::telemetry::TelemetryTask;
use crate::{docs, environment};

/// What one command line asked for.
#[derive(Debug)]
pub struct Invocation {
    pub asking: Asking,

    /// Answer for a program rather than for a person.
    pub json: bool,

    /// The Zeno to talk to, when the caller named one: its command socket.
    pub socket: Option<String>,

    /// Ask this machine's daemon rather than any window.
    pub no_window: bool,
}

/// Either something to ask a window, or something this CLI can answer by itself.
#[derive(Debug)]
pub enum Asking {
    Ui(crate::ui::Command),
    PaneType(Task),
    /// Boxed because a `Request` is two orders of magnitude the size of the other variants, and
    /// every invocation would otherwise carry room for the largest message Zeno has.
    Send(Box<Request>),
    ReorderTab(Box<zeno_api::workspace_request::TabReorder>),
    WorkspaceVerb {
        name: &'static str,
        verb: Box<zeno_api::workspace_request::change::Request>,
        window: String,
    },
    RestartPaneType {
        pane: String,
        start_over: bool,
    },
    WorkspaceNewPane {
        request: Box<zeno_api::NewPane>,
        focus: bool,
        from_pane: Option<String>,
        explicit_pane: bool,
    },
    /// A send, or a new pane's first prompt, whose text is not on the command line, so this CLI
    /// reads it before dialing.
    ///
    /// The request goes out with its text empty until then. Reading is kept out of [`parse`],
    /// which is pure, so what a command line means stays pinnable without a filesystem.
    SendFrom {
        request: Box<Request>,
        from: TextSource,
    },
    CanvasFrom {
        request: Box<Request>,
        from: TextSource,
    },
    ReadCanvas {
        request: Box<Request>,
        output: Option<PathBuf>,
    },
    ScreenshotCanvas {
        request: Box<Request>,
        out: PathBuf,
    },
    ScreenshotWindow {
        request: Box<Request>,
        out: PathBuf,
    },
    /// What detection makes of a screen: a live pane's, captured by `request`, or the one saved
    /// at `screen`, which asks nobody.
    Detect {
        request: Option<Box<Request>>,
        manifest: Option<PathBuf>,
        screen: Option<PathBuf>,
    },
    /// A pane's screen saved to `output`, or printed for none.
    Capture {
        request: Box<Request>,
        output: Option<PathBuf>,
    },
    /// A request answered with a stream: printed as it arrives, until it ends or `timeout` runs
    /// out. `None` waits for as long as the window keeps the watch open.
    Watch {
        request: Box<Request>,
        timeout: Option<Duration>,
    },
    /// A layout drawn again each time it changes: `watch` says when it may have, and `read` is
    /// asked again to find out whether it did.
    WatchLayout {
        watch: Box<Request>,
        read: Box<Request>,
    },
    Print(String),
    /// A Lua plugin's files, read from this machine's disk and answered here.
    Plugin(PluginTask),
    Lua(LuaTask),
    Package(PackageTask),
    ListThemes,
    Action(ActionTask),
    Schedule(ScheduleTask),
    Telemetry(TelemetryTask),
    Reload {
        request: Box<Request>,
        all: bool,
    },
    PluginCommand(Vec<String>),
    Forward(crate::forward::Command),
    OpenForward(Box<Request>),
    Links(crate::links::Command),
    Copy {
        from: String,
        to: String,
    },
    /// Every window on this machine, asked the same thing and answered together.
    Survey {
        closed: bool,
    },
    /// Another window, with a tab on a chosen machine or a tab already open.
    MakeWindow(crate::opening::Onto),
    /// A closed window by name, or the one closed last, asked for the same way.
    ReopenWindow(Option<String>),
    /// A window closed by name, or the one this command is about.
    CloseWindow(Option<String>),
    ChangeWindow {
        name: &'static str,
        request: zeno_api::workspace_request::change::Request,
        window: String,
    },
    /// A message for this machine's daemon rather than a window.
    Message(Box<crate::messaging::Messaging>),
    /// Stream pane updates from this machine's daemon API (`api.subscribe`).
    Events,
    /// A harness's adapter, by the name given, installed on this machine through the
    /// harness's own command.
    Install {
        harness: String,
        dry_run: bool,
    },
    /// The adapter a harness names refreshed where the harness's copy of it differs, or with no
    /// harness every adapter this machine can refresh.
    RefreshAdapter {
        refreshing: crate::harness::Refreshing,
        login: bool,
    },
    /// What to tell somebody replacing Zeno about the copies harnesses keep of its adapters.
    CopyReminders,
    /// The detection manifests a daemon has in use and the ones it ignored, asked of the daemon.
    ListHarnesses,
    /// A manifest file read as a daemon would read it from its override directory, asking nobody.
    CheckManifest(PathBuf),
    /// The config file read as a window would read it, asking nobody: the one named, or this
    /// install's.
    CheckConfig(Option<PathBuf>),
}

/// Where the text of a `pane send` comes from when it is not on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextSource {
    /// An absolute path, already resolved against the directory the command was run in.
    File(String),
    Stdin,
}

impl TextSource {
    pub(crate) fn described(&self) -> String {
        match self {
            TextSource::File(path) => path.clone(),
            TextSource::Stdin => "stdin".to_string(),
        }
    }
}

/// Why a command line produced no request.
#[derive(Debug)]
pub enum Failure {
    /// clap could not read it, and has already written the explanation - `--help` and `--version`
    /// arrive here too, because they end the run the same way and it renders them itself.
    Usage(Box<clap::Error>),

    /// It read, and still cannot be carried out.
    Refused(String),
}

const ABOUT: &str = "Drive a Zeno window from a script or an agent.";

const NOTES: &str = "\
Drive a Zeno window from a script or an agent.

A REF is a pane's name, as `zeno window` prints it: p1w3r07bsd. It is Zeno's own name for the \
pane and is unique across every machine the window is showing, so it needs nothing else beside \
it. Leaving it out means the pane this command is running in ($ZENO_PANE), and failing that the \
pane the window's keyboard is on.

A tab has one too - t1w3r07bsd - and `tab` takes it wherever a pane command takes a REF. Nothing \
puts a tab's name in a pane's environment, because nothing has to tell a tab which tab it is, so \
there is no equivalent of $ZENO_PANE: read the name out of `zeno window`, where every pane \
says which tab holds it.

`pane new` prints the callsign of the pane it made, which is what makes the next line of a script \
possible, and `tab new` prints the pane it put in the tab, the same way; --json adds the id. Neither moves the keyboard: making a \
pane is not the same act as looking at one, and an agent opening three panes should not drag \
somebody's cursor through all three. Ask with --focus.

`pane move` is one verb for two outcomes, because the window works out which from where the panes \
are: onto a pane in the same tab the two trade places, onto a pane in another tab it joins that \
tab. Add --left, --right, --up or --down and it goes to that side of the pane instead, which is \
how a side by side pair becomes one above the other. The two may be on different machines: a pane \
is a process and stays on its own, and what changes is where it sits in the tab.

`pane new` and `tab new` also take --daemon, which is a machine's own name as `zeno window` \
prints it beside every pane: local, or whatever a [[daemon]] block in your config calls the \
machine. On its own it says where rather than what to grow from, and it is the way to reach a \
machine you have no pane on at all - a devenv the day you attach it, or one whose last pane you \
closed. A machine with nothing on screen gets a first pane rather than a refusal. Beside --pane, \
`pane new` puts the new pane on that machine beside the named pane, on the side asked for, \
whichever machine the named pane is on.
";

const EXAMPLES: &str = "\
Examples:
  zeno window --json
  zeno pane new --down --run claude --name '🤖 A'
  zeno msg post --to p1w3r07bsd --file brief.md
  zeno pane wait --pane p1w3r07bsd --until idle,blocked --timeout 600
  zeno pane wait --pane p1w3r07bsd --context 80
  zeno pane move --pane p1w3r0ab2n --onto p1w3r07bsd --down
  zeno tab new --run claude --name '🤖 reviewer'
  zeno pane new --daemon devenv --run claude
  zeno focus --next

Which window: --window names it. Otherwise a command in a pane is about the window holding that
pane's tab, and one outside every pane is about the window in front. Which Zeno: $ZENO_SOCKET,
which Zeno sets in every pane it makes, on an SSH machine as well as this one; otherwise the one
listening under ~/.zeno/state, and a refusal rather than a guess if two installs answer.

Exit codes: 0 it happened, 1 the window refused, 2 the command line was wrong, 3 there was
no window to ask, 4 a window took it and never answered, 5 a wait ran out first. Send it again
after 3 or 5, never after 4 - the request landed, and doing it twice is on you. The exception is a
wait, which exits 4 when its pane's daemon stops answering and changes nothing if run again.
";

#[derive(Debug, Parser)]
#[command(
    name = "zeno",
    version,
    about = ABOUT,
    long_about = NOTES,
    after_long_help = EXAMPLES,
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    what: What,

    /// Answer as JSON rather than for a person to read
    //
    // Ordered after everything a particular command takes. Both of these are on every command, so
    // in a `zeno pane new --help` they are the least interesting lines on the page - and clap
    // otherwise threads them into the middle of the flags that command is actually about.
    #[arg(long, global = true, display_order = 100)]
    json: bool,

    /// The Zeno to talk to, by its command socket, instead of looking for one
    #[arg(long, global = true, value_name = "PATH", display_order = 101)]
    socket: Option<String>,

    /// Ask this machine's daemon instead of a window, as happens when none answers
    //
    // For the verbs a daemon can answer on its own (`window`, `daemons`, `canvas`, `plugin set` on
    // a pane, and pane verbs such as `new`, `read`, `send`, `wait`, `compact`, `clear`, `unread`,
    // `compaction`, `restart`, `hide`, `show`, `quiet`, `rename`, `color`, `close`, `reopen`,
    // `closed`, and `helpers`; see `windowless.rs`). Forcing the window needs no flag of its own:
    // `--socket` names one, and a named window that is not there is refused rather than passed
    // over.
    #[arg(long, global = true, conflicts_with = "socket", display_order = 102)]
    no_window: bool,

    /// The window this is about, by name: window-2. For `tab move`, where the tab goes
    //
    // Every window of an app answers on one socket, so a command names its window here when
    // nothing else does: a pane's tab decides inside a pane, and outside every pane the window in
    // front would answer (mip/0006-one-process.md, Open Questions; Fencil:
    // window-routing-in-protobuf-and-one-socket). A window the app has not got,
    // or one that is closed, is refused rather than guessed at.
    //
    // For `tab move` the window a move is about is where the tab goes, so this fills the move's
    // destination - which is what `tab move --window` has always meant.
    #[arg(
        long,
        global = true,
        value_name = "WINDOW",
        conflicts_with = "no_window",
        display_order = 103
    )]
    window: Option<String>,
}

#[derive(Debug, Subcommand)]
enum What {
    /// Publish native overlays and activate their buttons
    Ui {
        #[command(subcommand)]
        command: crate::ui::Command,
    },

    /// Manage TCP and Unix socket forwards on configured SSH machines
    Forward {
        #[command(subcommand)]
        command: crate::forward::Command,
    },

    /// Copy one file over an existing SSH link with DAEMON:/path for the remote file
    Cp { from: String, to: String },
    /// What the window is showing: its daemons, its tabs, its panes, and what each agent is doing
    #[command(args_conflicts_with_subcommands = true)]
    Window {
        /// Keep answering: a line per pane as it stands, then a line per change, until stopped
        //
        // A flag on the one-window read rather than a verb of its own, because it is the same
        // question asked continuously - and it is the shape an integrator waiting on several
        // agents at once wants: one connection, and one line each time any of them starts,
        // stops or goes (kan a_2M9T8O6dL).
        #[arg(long)]
        watch: bool,

        /// Draw every tab's panes where they sit, with each pane's size in cells, rather than
        /// listing them; with --json, add each tab's arrangement and each pane's place and size;
        /// with --watch, draw it again each time the arrangement changes
        //
        // A flag on the read rather than a verb of its own, because the arrangement is part of
        // what a window is showing and composes with everything `zeno window` already does:
        // --json, --socket, and answering for every window at once. Off by default because the
        // sizes are a question to every daemon, where the ordinary read asks none.
        #[arg(long)]
        layout: bool,

        #[command(subcommand)]
        doing: Option<AboutWindows>,
    },

    /// Make a pane, name one, read it, type into one, wait on one, move it, resize it, reattach it,
    /// or close it
    Pane {
        #[command(subcommand)]
        doing: Doing,
    },

    /// Open, replace or read a canvas document, or send it an event
    Canvas {
        #[command(subcommand)]
        doing: WithCanvas,
    },

    /// Click, drag, scroll and type in the window of a Zeno started with --headless
    Input {
        #[command(subcommand)]
        doing: crate::input::Command,
    },

    /// Open an http:// or https:// URL in the attached Mac's system browser
    Open {
        /// The http:// or https:// URL to open
        url: String,
    },

    /// Make a tab, go to one, or name one
    Tab {
        #[command(subcommand)]
        doing: WithTab,
    },

    /// Post messages to other agents, read theirs, and be woken when one arrives for you
    #[command(name = zeno_daemon_proto::messaging::NAMESPACE, long_about = crate::messaging::PROTOCOL)]
    Msg {
        #[command(flatten)]
        identity: crate::messaging::Identity,
        #[command(subcommand)]
        verb: crate::messaging::Verb,
    },

    /// Every daemon Zeno started on this machine, and how its SSH machines' connections are
    //
    // Its own verb rather than a section of `zeno window`, because the two answer different
    // questions about different things. `window` is about one window and everything in it;
    // this is about the machine, and the daemons worth knowing about are exactly the ones no
    // window is showing.
    Daemons {
        #[command(subcommand)]
        command: Option<crate::links::Command>,
    },

    /// Stream the daemon API's pane snapshot and updates as one event per line
    Events,

    /// Upgrade the Zeno app using its bundled release installer
    //
    // The app decides whether its bundle can upgrade and which machine can run the installer.
    Upgrade,

    /// Put the window's keyboard on a pane, or step it somewhere
    //
    // A name, a direction, a place, the pane asking and a step through the history are five ways
    // of saying where, and clap holds them in one group so that two at once is refused before
    // this is read. None of them is the sixth way, which is the pane this is running in.
    Focus {
        /// The pane to go to, or the one this is running in
        #[arg(value_name = "REF", value_parser = reference, group = "somewhere")]
        pane: Option<String>,

        /// Go to the next pane the window is showing, wrapping at the end
        #[arg(long, group = "somewhere")]
        next: bool,
        /// Go to the previous one, wrapping at the start
        #[arg(long, group = "somewhere")]
        previous: bool,
        /// Go to the pane one row down the agent list, across tabs, wrapping at the end
        #[arg(long, group = "somewhere")]
        next_in_roster: bool,
        /// Go to the pane one row up the agent list, wrapping at the start
        #[arg(long, group = "somewhere")]
        previous_in_roster: bool,
        /// Go to the pane left of this one, if there is one
        #[arg(long, group = "somewhere")]
        left: bool,
        /// Go to the pane to the right
        #[arg(long, group = "somewhere")]
        right: bool,
        /// Go to the pane above
        #[arg(long, group = "somewhere")]
        up: bool,
        /// Go to the pane below
        #[arg(long, group = "somewhere")]
        down: bool,

        /// Go to the pane at this place in the window's pane order, as `zeno window` prints it
        #[arg(long, value_name = "N", group = "somewhere")]
        place: Option<u32>,

        /// Go to the pane most urgently asking for somebody, and print it; nothing if none is
        #[arg(long, group = "somewhere")]
        asking: bool,

        /// Go back to the pane the keyboard was on before, and print it; nothing if there is none
        #[arg(long, group = "somewhere")]
        back: bool,
        /// Go forward again after going back, and print the pane; nothing if there is none
        #[arg(long, group = "somewhere")]
        forward: bool,
    },

    /// Zoom one or more tiled panes in their tab
    Zoom {
        /// Toggle one pane, or zoom a set of panes in the same tab
        #[arg(value_name = "REF", value_parser = reference, conflicts_with_all = ["add", "remove", "off"])]
        panes: Vec<String>,
        /// Add panes to the active tab's zoom
        #[arg(long, value_name = "REF", value_parser = reference, num_args = 1.., group = "zoom_mode")]
        add: Vec<String>,
        /// Remove panes from the active tab's zoom
        #[arg(long, value_name = "REF", value_parser = reference, num_args = 1.., group = "zoom_mode")]
        remove: Vec<String>,
        /// Clear zoom in the active tab
        #[arg(long, group = "zoom_mode")]
        off: bool,
    },

    /// Apply config changes, including daemon settings and schedules
    Reload {
        /// With no window, also push plugins and schedules to reachable SSH daemons
        #[arg(long)]
        all: bool,
    },

    /// Check the config file as a window would read it
    Config {
        #[command(subcommand)]
        doing: WithConfig,
    },

    /// Show the agent list, or put it away
    Sidebar,

    /// Change the size of the text in the pane the keyboard is on
    Font {
        /// Which way
        #[arg(value_name = "CHANGE")]
        change: FontChange,
    },

    /// Install a harness's adapter, list the harnesses a daemon detects, or check a manifest
    Harness {
        #[command(subcommand)]
        verb: HarnessVerb,
    },

    /// Read Zeno's own documentation, which ships inside this binary
    Docs {
        /// A topic, or `all` for every one of them. Omit for the list.
        topic: Option<String>,

        /// With `api`: print the API's schema, zeno_api.proto, to generate a client from. With
        /// `pane-programs`: print the JSON Schema of the messages of a pane's program
        #[arg(long)]
        schema: bool,
    },

    /// Run Lua on a daemon once, or with --watch load it as a plugin for a while
    #[command(group = clap::ArgGroup::new("lua").required(true).args(["code", "file"]))]
    Lua {
        /// A file of Lua, or `-` to read it from standard input
        #[arg(value_name = "FILE")]
        file: Option<String>,
        /// The Lua itself
        #[arg(short = 'e', value_name = "CODE")]
        code: Option<String>,
        /// The pane the code reads as its own (`local ctx = ...; ctx.pane`); the one this is
        /// running in when omitted
        #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "watch")]
        pane: Option<String>,
        /// The daemon to run it on, as `zeno window` names it; the workstation's when omitted
        #[arg(long, value_name = "ID", value_parser = reference, conflicts_with = "here")]
        daemon: Option<String>,
        /// Run it on the daemon of the pane this is running in
        #[arg(long)]
        here: bool,
        /// How long the code may take, waits included, as `10s`; 30s when omitted, 5m at most
        #[arg(long, value_name = "TIME", value_parser = milliseconds, conflicts_with = "watch")]
        timeout: Option<u64>,
        /// Load the code as an ephemeral plugin: it may listen and set timers, and runs until
        /// its pane closes for good, its time passes or `zeno plugin stop` names it
        #[arg(long)]
        watch: bool,
        /// With --watch: the plugin's name; one is made up when omitted
        #[arg(long, value_name = "NAME", requires = "watch")]
        name: Option<String>,
        /// With --watch: do not tie it to the pane this is running in
        #[arg(long, requires = "watch")]
        detached: bool,
        /// With --watch: stop it after this long, as `4h`
        #[arg(long, value_name = "TIME", value_parser = milliseconds, requires = "watch",
              conflicts_with = "no_ttl")]
        ttl: Option<u64>,
        /// With --watch: stop it when this pane closes for good, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference_or_own, requires = "watch",
              num_args = 0..=1, default_missing_value = "")]
        until_pane_closed: Option<String>,
        /// With --watch: keep it until it is stopped or its daemon ends
        #[arg(long, requires = "watch")]
        no_ttl: bool,
    },

    /// List, inspect, turn off and on, and check Lua plugins
    Plugin {
        #[command(subcommand)]
        doing: WithPlugin,
    },

    /// Add, update, fetch, remove and list packages: repositories of harnesses, plugins and themes
    Pkg {
        #[command(subcommand)]
        doing: WithPackage,
    },

    /// List the themes config.toml can name, where each comes from and what it shadows
    Theme {
        #[command(subcommand)]
        doing: WithTheme,
    },

    /// List or run core and Lua plugin actions
    Action {
        #[command(subcommand)]
        doing: ActionTask,
    },

    /// Run a command later, once or on a cron schedule, and see what is scheduled
    Schedule {
        #[command(subcommand)]
        doing: ScheduleTask,
    },

    /// What Zeno has recorded of how it is used, all of it kept on your machines
    Telemetry {
        #[command(subcommand)]
        doing: TelemetryTask,
    },

    /// Print a completion script for a shell
    Completions {
        /// The shell to write for
        shell: Shell,
    },
    #[command(external_subcommand)]
    PluginCommand(Vec<String>),
}

#[derive(Clone, Debug, Subcommand)]
pub enum ActionTask {
    /// List core (`core.<binding>`) and plugin (`<plugin>.<id>`) actions
    List,
    /// Run an action with optional arguments
    Run {
        /// The qualified action ID, such as core.split_right or wake.snooze
        action: String,
        /// The pane the action runs about
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,
        /// The daemon to run a plugin action on
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
        /// An action argument, interpreted by the plugin's spec
        #[arg(value_name = "NAME=VALUE")]
        arguments: Vec<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum ScheduleTask {
    /// Schedule a command: `zeno schedule add --in 20m -- make check`
    #[command(group = clap::ArgGroup::new("when").required(true).args(["in_ms", "at", "cron"]))]
    Add {
        /// Run once, this long from now: 90s, 20m, 3h, 1d
        #[arg(long = "in", value_name = "DURATION", value_parser = milliseconds)]
        in_ms: Option<u64>,
        /// Run once at a time on the daemon's clock: 17:15, 2026-12-24T09:00, or one ending in Z
        /// or +01:00
        #[arg(long, value_name = "TIME")]
        at: Option<String>,
        /// Run at every time a five-field cron expression names, on the daemon's clock
        #[arg(long, value_name = "EXPR")]
        cron: Option<String>,
        /// How late a run may still start, when the daemon was not running at its time
        #[arg(long = "catch-up", value_name = "DURATION", value_parser = milliseconds, default_value = "0s")]
        catch_up_ms: u64,
        /// A name for the schedule, refused when one is already pending under it
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// Put this schedule in the place of the one `--id` names
        #[arg(long, requires = "id")]
        replace: bool,
        /// The daemon to keep and run the schedule
        #[arg(long, value_name = "ID", value_parser = reference, conflicts_with = "pane")]
        daemon: Option<String>,
        /// The directory the command runs in, instead of this one
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
        /// A pane the schedule belongs to: shown on it, named to the command, and cancelled
        /// when the pane closes for good
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,
        /// The command and its arguments, run as written with no shell
        #[arg(last = true, required = true, value_name = "CMD")]
        command: Vec<String>,
    },
    /// Every schedule, the next to run first
    List {
        /// Only the schedules that belong to this pane
        #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "daemon")]
        pane: Option<String>,
        /// Only this daemon's schedules
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
    },
    /// One schedule in full, with how its last run ended and what it wrote to stderr
    Show {
        /// The schedule
        id: String,
        /// The daemon that keeps it
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
    },
    /// Take a schedule away; a run of it that has started is left to finish
    Cancel {
        /// The schedule
        id: String,
        /// The daemon that keeps it
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
    },
    /// Run a schedule's command now, leaving its next time as it was
    Run {
        /// The schedule
        id: String,
        /// The daemon that keeps it
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
    },
}

/// A length of time with its unit, in milliseconds.
pub(crate) fn milliseconds(typed: &str) -> Result<u64, String> {
    let length = zeno_core::duration::parse(typed)?;
    u64::try_from(length.as_millis()).map_err(|_| format!("`{typed}` is too long a time"))
}

#[derive(Debug, Subcommand)]
enum WithPlugin {
    /// Every plugin on every daemon the window is attached to: version, source and health
    List,
    /// The loaded plugin's manifest, registrations and Lua source
    Show {
        /// The plugin
        name: String,
        /// Ask only this daemon, as zeno window names it
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
    },
    /// Health and diagnostics of every plugin, or of one
    Status {
        /// The plugin; omit for every one
        name: Option<String>,
        /// Show the largest value first on each daemon
        #[arg(long, value_enum)]
        sort: Option<PluginSort>,
    },
    /// Turn a plugin off until its daemon restarts
    #[command(group = clap::ArgGroup::new("which").required(true).args(["name", "all_user"]))]
    Disable {
        /// The plugin
        name: Option<String>,
        /// Every plugin that is not built in, init.lua's included
        #[arg(long)]
        all_user: bool,
    },
    /// Turn a plugin that `disable` turned off back on
    Enable {
        /// The plugin
        name: String,
    },
    /// Give a plugin a setting for one pane alone, which beats the config file's while the pane
    /// lasts
    #[command(group = clap::ArgGroup::new("change").required(true).args(["value", "unset"]))]
    Set {
        /// The pane, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,
        /// The plugin and its setting, as `compaction.compact_at`
        #[arg(value_name = "PLUGIN.KEY", value_parser = plugin_key)]
        key: (String, String),
        /// The value: JSON where it reads as JSON (`90`, `true`, `"a b"`), a word as itself
        /// (`none`, `10m`)
        value: Option<String>,
        /// Take the pane's own value away, so the config file decides again
        #[arg(long)]
        unset: bool,
    },
    /// Delete the stored state of a plugin you removed, or of a copy another one replaced
    Forget {
        /// The plugin
        name: String,
    },
    /// Push the plugins and their settings again, as `zeno reload` does
    Reload {
        /// With --from-disk: the one plugin whose load decides whether this fails
        #[arg(requires = "from_disk")]
        name: Option<String>,
        /// Read the plugins from this machine's disk and push them to its daemon, whether or
        /// not a window is open, and fail naming the file and line of each that did not load
        #[arg(long)]
        from_disk: bool,
        /// With no window or with --from-disk, also push to reachable SSH daemons
        #[arg(long)]
        all: bool,
    },
    /// Stop an ephemeral plugin, which `zeno lua --watch` loads
    #[command(group = clap::ArgGroup::new("which").required(true).args(["name", "all_ephemeral"]))]
    Stop {
        /// The plugin
        name: Option<String>,
        /// Every ephemeral plugin
        #[arg(long)]
        all_ephemeral: bool,
        /// Ask only this daemon, as zeno window names it
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
    },
    /// What plugins logged, read from the log of each daemon the window is attached to
    Logs {
        /// The plugin; omit for every one
        name: Option<String>,
        /// Go on printing each record as it is written, until interrupted
        #[arg(short, long)]
        follow: bool,
        /// Only records at this level or above
        #[arg(long, value_name = "LEVEL", value_parser = ["trace", "debug", "info", "warn", "error"])]
        level: Option<String>,
        /// Ask only this daemon, as `zeno window` names it
        #[arg(long, value_name = "ID", value_parser = reference)]
        daemon: Option<String>,
        /// How many of the newest records to print from each daemon first
        #[arg(short = 'n', long, value_name = "N", default_value_t = 100)]
        lines: u32,
    },
    /// Compile a plugin's files, run its init.lua, and list what it registers, with no daemon
    Check {
        /// The plugin's directory, a directory holding an init.lua, or an init.lua
        path: PathBuf,
    },
    /// Run the plugin's tests/*.lua against a fake clock, store and daemon, with no daemon
    Test {
        /// The plugin's directory, a directory holding an init.lua, or an init.lua
        path: PathBuf,
        /// Test files, or directories of them, to run instead of its tests/*.lua
        #[arg(value_name = "TEST")]
        tests: Vec<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum WithPackage {
    /// Fetch a repository's newest commit, check what it holds, install it and pin it in config.toml
    Add {
        /// A git URL, or the path of a git repository on this machine
        source: String,
        /// The directory of the repository the package is in, for a repository holding several;
        /// its root when omitted
        #[arg(long)]
        path: Option<String>,
        /// The name to keep it under; its zeno-package.toml's when omitted
        #[arg(long)]
        name: Option<String>,
        /// The branch to install and update along; the repository's default when omitted
        #[arg(long)]
        branch: Option<String>,
        /// Update it each time Zeno launches, unasked
        #[arg(long)]
        auto_update: bool,
    },
    /// Move a package's pin to the newest commit on its branch, or every package's, and say what changed
    Update {
        /// The package; omit for every one
        name: Option<String>,
        /// Only the packages with auto_update on, asking nobody anything: what launch runs
        #[arg(long, conflicts_with = "name")]
        auto: bool,
    },
    /// Install the commit config.toml pins a package to, or every package, moving no pin
    Fetch {
        /// The package; omit for every one
        name: Option<String>,
    },
    /// Take a package out of config.toml and delete its files
    Remove {
        /// The package
        name: String,
    },
    /// Every package config.toml names or this machine has installed, and what each holds
    List,
}

#[derive(Debug, Subcommand)]
enum WithConfig {
    /// Say whether every setting in config.toml would apply, and why not where one would not
    Check {
        /// A config file other than this install's ~/.zeno/config.toml
        #[arg(long, value_name = "PATH")]
        file: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum WithTheme {
    /// Every theme by name: built in, from a package, or from ~/.zeno/themes/
    List,
}

/// What `zeno pkg` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageTask {
    Add {
        source: String,
        path: Option<String>,
        name: Option<String>,
        branch: Option<String>,
        auto_update: bool,
    },
    Update {
        name: Option<String>,
        auto: bool,
    },
    Fetch(Option<String>),
    Remove(String),
    List,
}

fn package_task(doing: &WithPackage) -> PackageTask {
    match doing {
        WithPackage::Add { source, path, name, branch, auto_update } => PackageTask::Add {
            source: source.clone(),
            path: path.clone(),
            name: name.clone(),
            branch: branch.clone(),
            auto_update: *auto_update,
        },
        WithPackage::Update { name, auto } => {
            PackageTask::Update { name: name.clone(), auto: *auto }
        }
        WithPackage::Fetch { name } => PackageTask::Fetch(name.clone()),
        WithPackage::Remove { name } => PackageTask::Remove(name.clone()),
        WithPackage::List => PackageTask::List,
    }
}

/// Where `zeno lua` reads its code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LuaCode {
    Inline(String),
    File(PathBuf),
    Stdin,
}

/// What `zeno lua` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaTask {
    pub code: LuaCode,
    pub pane: Option<String>,
    pub daemon: Option<String>,
    pub here: bool,
    pub timeout_ms: Option<u64>,
    pub watch: Option<LuaWatch>,
}

/// How long a `zeno lua --watch` plugin is to last, as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaWatch {
    pub name: Option<String>,
    pub detached: bool,
    pub ttl_ms: Option<u64>,
    pub no_ttl: bool,
    /// `Some(None)` for the flag with no pane, which means the pane this runs in.
    pub until_pane_closed: Option<Option<String>>,
}

/// What `zeno plugin` was asked to do: of the daemons, or with the files at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginTask {
    List,
    Show {
        name: String,
        daemon: Option<String>,
    },
    Status {
        name: Option<String>,
        sort: Option<PluginSort>,
    },
    Disable {
        name: Option<String>,
        all_user: bool,
    },
    Enable(String),
    Forget(String),
    Stop {
        name: Option<String>,
        all_ephemeral: bool,
        daemon: Option<String>,
    },
    /// `zeno plugin reload --from-disk`.
    Reload {
        name: Option<String>,
        all: bool,
    },
    Check(PathBuf),
    Test {
        path: PathBuf,
        tests: Vec<PathBuf>,
    },
    Logs(PluginLogs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PluginSort {
    Cpu,
    Errors,
    Memory,
}

/// What `zeno plugin logs` reads, and whether it goes on following.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLogs {
    pub name: Option<String>,
    pub follow: bool,
    pub level: Option<String>,
    pub daemon: Option<String>,
    pub lines: u32,
}

fn plugin_task(doing: &WithPlugin) -> PluginTask {
    match doing {
        WithPlugin::List => PluginTask::List,
        WithPlugin::Show { name, daemon } => {
            PluginTask::Show { name: name.clone(), daemon: daemon.clone() }
        }
        WithPlugin::Status { name, sort } => PluginTask::Status { name: name.clone(), sort: *sort },
        WithPlugin::Disable { name, all_user } => {
            PluginTask::Disable { name: name.clone(), all_user: *all_user }
        }
        WithPlugin::Enable { name } => PluginTask::Enable(name.clone()),
        WithPlugin::Forget { name } => PluginTask::Forget(name.clone()),
        WithPlugin::Stop { name, all_ephemeral, daemon } => PluginTask::Stop {
            name: name.clone(),
            all_ephemeral: *all_ephemeral,
            daemon: daemon.clone(),
        },
        WithPlugin::Logs { name, follow, level, daemon, lines } => PluginTask::Logs(PluginLogs {
            name: name.clone(),
            follow: *follow,
            level: level.clone(),
            daemon: daemon.clone(),
            lines: *lines,
        }),
        WithPlugin::Check { path } => PluginTask::Check(path.clone()),
        WithPlugin::Test { path, tests } => {
            PluginTask::Test { path: path.clone(), tests: tests.clone() }
        }
        WithPlugin::Reload { name, all, .. } => {
            PluginTask::Reload { name: name.clone(), all: *all }
        }
        WithPlugin::Set { .. } => unreachable!("sent to the window, as a pane's verbs are"),
    }
}

/// `plugin.key`, split at its first dot.
fn plugin_key(text: &str) -> Result<(String, String), String> {
    match text.split_once('.') {
        Some((plugin, key)) if !plugin.is_empty() && !key.is_empty() => {
            Ok((plugin.to_string(), key.to_string()))
        }
        _ => Err(format!(
            "{text:?} names no setting: write the plugin and the key with a dot between them, as \
             `compaction.compact_at`"
        )),
    }
}

/// A value as JSON: as written when it reads as JSON, and as a string otherwise, so that
/// `90` is a number and `none` and `10m` are words.
fn as_json(value: &str) -> String {
    if serde_json::from_str::<serde_json::Value>(value).is_ok() {
        value.to_string()
    } else {
        serde_json::Value::from(value).to_string()
    }
}

fn installing(verb: &HarnessVerb, here: Option<&Path>) -> Result<Asking, Failure> {
    match verb {
        HarnessVerb::List => Ok(Asking::ListHarnesses),
        HarnessVerb::Check { file } => Ok(Asking::CheckManifest(local_path(file, here, "PATH")?)),
        HarnessVerb::Install { harness, dry_run } => {
            Ok(Asking::Install { harness: harness.clone(), dry_run: *dry_run })
        }
        HarnessVerb::Refresh { harness, all: _, auto, login } => {
            let refreshing = match harness {
                Some(harness) => crate::harness::Refreshing::One(harness.clone()),
                None if *auto => crate::harness::Refreshing::Launch,
                None => crate::harness::Refreshing::All,
            };
            Ok(Asking::RefreshAdapter { refreshing, login: *login })
        }
        HarnessVerb::CopyReminders => Ok(Asking::CopyReminders),
    }
}

#[derive(Debug, Subcommand)]
pub enum HarnessVerb {
    /// Refresh the copy a harness keeps of Zeno's adapter, when it differs from this Zeno's
    ///
    /// Asks the adapter whether the harness's copy differs, refreshes it if so, and checks it no
    /// longer does. Only adapters whose harness keeps a copy refresh: today Antigravity's and
    /// Codex's, and any harness directory with a refresh helper.
    Refresh {
        /// The harness, by its id; required unless --all or --auto
        #[arg(
            value_name = "HARNESS",
            required_unless_present_any = ["all", "auto"],
            conflicts_with_all = ["all", "auto"]
        )]
        harness: Option<String>,
        /// Refresh every adapter this machine can refresh
        #[arg(long, conflicts_with = "auto")]
        all: bool,
        /// Only the adapters you installed or refreshed from the harness directory in use, asking
        /// nobody anything: what launch runs
        #[arg(long)]
        auto: bool,
        /// Read the login-shell environment first, as an app launched from the Dock needs
        #[arg(long)]
        login: bool,
    },
    /// Install a harness's adapter, so its agents report their own state, context and session
    ///
    /// Runs the harness's own plugin commands against the adapter this Zeno carries or a
    /// harness directory in ~/.zeno/harnesses/ holds, and prints what no command of the
    /// harness's can do. Never edits a harness's config files.
    Install {
        /// The harness, by its id: any harness `zeno harness list` shows with an adapter
        #[arg(value_name = "HARNESS")]
        harness: String,
        /// Print the commands instead of running them
        #[arg(long)]
        dry_run: bool,
    },
    /// List the harnesses the daemon detects, where each one's manifest came from, and the
    /// manifests it ignored and why
    ///
    /// Asks the daemon this pane runs on, or this machine's.
    List,
    /// Check a harness directory as the daemon would read it from ~/.zeno/harnesses/, or a
    /// detection manifest as it would from ~/.zeno/agent-detection/
    ///
    /// Says why the daemon would ignore it, in the daemon's own words, or which harness it
    /// detects and what adapter it has. Needs no daemon.
    Check {
        #[arg(value_name = "PATH")]
        file: String,
    },
    #[command(hide = true)]
    CopyReminders,
}

/// What `zeno window` can do besides describe the one window this is about.
///
/// A subcommand rather than a flag, and optional, so that `zeno window` keeps meaning what it
/// has always meant: the window this command is talking to. Everything here is about windows in
/// the plural, which is a different question and the only one `--socket` cannot narrow.
#[derive(Debug, Subcommand)]
enum AboutWindows {
    /// List the open windows under this ZENO_HOME, and how many panes and tabs each holds
    //
    // "Under this ZENO_HOME" rather than "on this machine", which is what this said and did not
    // keep: the app is looked for in one state directory, so a Zeno launched with a home of its
    // own is invisible here and cannot be reached without spelling out its socket. That a
    // separate home is separate is deliberate; claiming otherwise in the help was not.
    List {
        /// List the closed windows instead, which `zeno window reopen NAME` brings back
        #[arg(long)]
        closed: bool,
    },

    /// Open another window, and print its name
    New {
        /// Ask this machine for the window's first tab, by its id as `zeno window` prints it,
        /// rather than the first one on this machine
        #[arg(long, value_name = "ID", value_parser = reference, conflicts_with = "tab")]
        daemon: Option<String>,

        /// Open the window onto this tab instead, taking it from whichever window holds it
        #[arg(long, value_name = "TAB", value_parser = reference)]
        tab: Option<String>,
    },

    /// Bring back a closed window, the last one closed unless NAME says which, and print its name
    //
    // The same act as `new` with the arrangement chosen differently: a window somebody asked for
    // takes one nothing has ever held, and this takes the closed window's own, so it comes back
    // onto the tabs it kept.
    Reopen {
        /// The closed window, as `zeno window` names it: window-2
        name: Option<String>,
    },

    /// Close a window, keeping its tabs for `zeno window reopen`, and print its name
    //
    // The window closes as its close button closes it. The last window open is refused rather
    // than closed, because closing it would quit Zeno (mip/0006-one-process.md, section 4;
    // Fencil: quitting-is-not-closing).
    Close {
        /// The window, as `zeno window list` names it: window-2. Omit for the window this
        /// command is about
        name: Option<String>,
    },

    /// Remove a closed window and close its idle shells
    Forget {
        #[arg(value_name = "WINDOW", value_parser = reference)]
        name: String,
    },

    /// Save a picture of a whole window as a PNG file: its chrome, terminals and canvases, and
    /// the panels and sheets over it. --window says which window
    Screenshot {
        /// The PNG file to write
        #[arg(long, value_name = "PATH")]
        out: String,
    },

    /// Bring a window forward, reopening it if closed, and print its name
    Focus {
        #[arg(value_name = "WINDOW", value_parser = reference)]
        name: String,
    },

    /// Move and resize a window in logical points from the primary display's top left
    SetFrame {
        #[arg(value_name = "WINDOW", value_parser = reference)]
        name: String,

        #[arg(long, allow_negative_numbers = true)]
        x: f64,

        #[arg(long, allow_negative_numbers = true)]
        y: f64,

        #[arg(long)]
        width: f64,

        #[arg(long)]
        height: f64,

        #[arg(long, value_parser = reference)]
        display: Option<String>,
    },
}

/// A state `zeno pane wait --until` can name.
///
/// The words `zeno window` prints, so a caller can send back what it read. A ValueEnum
/// rather than free text so that `idel` is refused by the command line instead of waiting for a
/// state nothing is ever in.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum Awaited {
    Working,
    Blocked,
    Stuck,
    Waiting,
    Idle,
    Done,
    Error,
    Crashed,
    Unknown,
    /// Not a state: the pane's program reading its input, which a stuck pane does again once it
    /// recovers.
    Reading,
}

impl Awaited {
    fn wire(self) -> &'static str {
        match self {
            Awaited::Working => "working",
            Awaited::Blocked => "blocked",
            Awaited::Stuck => "stuck",
            Awaited::Waiting => "waiting",
            Awaited::Idle => "idle",
            Awaited::Done => "done",
            Awaited::Error => "error",
            Awaited::Crashed => "crashed",
            Awaited::Unknown => "unknown",
            Awaited::Reading => "reading",
        }
    }
}

/// What `zeno font` can ask for.
///
/// The schema's own three words rather than English ones like `bigger`, on the same rule the
/// four sides of a split follow: a caller that reads one of these out of an answer should be
/// able to send it straight back.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum FontChange {
    Larger,
    Smaller,
    Reset,
}

impl FontChange {
    fn wire(self) -> &'static str {
        match self {
            FontChange::Larger => "larger",
            FontChange::Smaller => "smaller",
            FontChange::Reset => "reset",
        }
    }
}

/// clap's refusal of a word it did not expect, with a tip naming `--pane` when the word came after
/// a pane verb that takes its pane only that way: an agent types `zeno pane new otter` the way
/// `msg post --to otter` reads, and the bare usage line does not say where the pane goes.
fn with_pane_tip(mut error: clap::Error, argv: &[String]) -> clap::Error {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    if error.kind() != ErrorKind::UnknownArgument
        || argv.first().map(String::as_str) != Some("pane")
    {
        return error;
    }
    let command = Cli::command();
    let Some(verb) = argv
        .get(1)
        .and_then(|verb| command.find_subcommand("pane")?.find_subcommand(verb).cloned())
    else {
        return error;
    };
    let takes = |id: &str| verb.get_arguments().any(|argument| argument.get_id() == id);
    if takes("pane") && !takes("bare_pane") && !takes("bare_panes") {
        error.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec!["name the pane with '--pane <REF>'".into()]),
        );
    }
    error
}

/// clap's refusal of a word it did not expect. The words after `pane new --type NAME` are the
/// type's arguments, so clap itself also accepts one where no type is named.
fn unexpected_word_after_new(word: &str) -> Failure {
    misused("new", Misuse::Unexpected(word.to_string()))
}

/// clap's refusal of the words of a verb of `zeno pane`, for what clap cannot check itself.
fn misused(verb: &str, misuse: Misuse) -> Failure {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let (kind, argument) = match misuse {
        Misuse::Unexpected(word) => (ErrorKind::UnknownArgument, ContextValue::String(word)),
        Misuse::Missing(name) => {
            (ErrorKind::MissingRequiredArgument, ContextValue::Strings(vec![name.to_string()]))
        }
        Misuse::NoPane(why) => {
            let why = format!("invalid value '' for '<REF>': {why}\n");
            return Failure::Usage(Box::new(clap::Error::raw(ErrorKind::ValueValidation, why)));
        }
    };
    let mut error = clap::Error::new(kind);
    let mut command = Cli::command();
    command.build();
    if let Some(verb) =
        command.find_subcommand_mut("pane").and_then(|pane| pane.find_subcommand_mut(verb))
    {
        error = error.with_cmd(verb);
        error.insert(ContextKind::Usage, ContextValue::StyledStr(verb.render_usage()));
    }
    error.insert(ContextKind::InvalidArg, argument);
    let argv = ["pane", verb].map(str::to_string);
    Failure::Usage(Box::new(with_pane_tip(error, &argv)))
}

impl Doing {
    /// Moves a pane given bare (`zeno pane close otter`) to where `--pane` puts it, so every
    /// verb reads its pane from one place. clap refuses giving both.
    fn take_bare_pane(&mut self) {
        match self {
            Doing::Float { pane, bare_pane, .. }
            | Doing::Tile { pane, bare_pane }
            | Doing::SetRect { pane, bare_pane, .. }
            | Doing::Restart { pane, bare_pane, .. }
            | Doing::RestartType { pane, bare_pane, .. }
            | Doing::Clear { pane, bare_pane, .. }
            | Doing::Unread { pane, bare_pane }
            | Doing::Seen { pane, bare_pane }
            | Doing::Compaction { pane, bare_pane, .. }
            | Doing::Hide { pane, bare_pane, .. }
            | Doing::Show { pane, bare_pane, .. }
            | Doing::Adopt { pane, bare_pane, .. }
            | Doing::Quiet { pane, bare_pane, .. }
            | Doing::Read { pane, bare_pane, .. }
            | Doing::Detect { pane, bare_pane, .. }
            | Doing::Reattach { pane, bare_pane, .. }
            | Doing::Close { pane, bare_pane, .. }
            | Doing::Remove { pane, bare_pane, .. }
            | Doing::Reopen { pane, bare_pane, .. }
            | Doing::Move(MoveArgs { pane, bare_pane, .. })
            | Doing::Resize(ResizeArgs { pane, bare_pane, .. }) => {
                if let Some(bare) = bare_pane.take() {
                    *pane = Some(bare);
                }
            }
            Doing::Wait { pane, bare_panes, .. } => pane.append(bare_panes),
            _ => {}
        }
    }
}

/// Shared placement flags for every verb that creates a pane (`pane new`, `canvas open`,
/// `msg open`).
#[derive(Clone, Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
#[command(group = ArgGroup::new("new_placement").args(["left", "right", "up", "down", "tab", "floating", "hidden"]))]
pub struct NewPlacement {
    /// Put it to the left
    #[arg(long)]
    pub left: bool,
    /// Put it to the right (the default)
    #[arg(long)]
    pub right: bool,
    /// Put it above
    #[arg(long)]
    pub up: bool,
    /// Put it below
    #[arg(long)]
    pub down: bool,
    /// Open in a new tab
    #[arg(long)]
    pub tab: bool,
    /// Open floating over the tab's splits
    #[arg(long)]
    pub floating: bool,
    /// Make it hidden from the start, in a tab of its own that no window shows (`pane show`
    /// brings it back)
    #[arg(long)]
    pub hidden: bool,
    /// The pane to split, or the one this is running in
    #[arg(long, value_name = "REF", value_parser = reference)]
    pub pane: Option<String>,
    /// The daemon to put the new pane on
    #[arg(long, value_name = "ID", value_parser = reference)]
    pub daemon: Option<String>,
}

impl NewPlacement {
    fn side(&self) -> Option<&'static str> {
        chosen_side([self.left, self.right, self.up, self.down])
    }

    fn as_conversation_placement(&self) -> String {
        if self.tab {
            "tab".to_string()
        } else if self.floating {
            "floating".to_string()
        } else if self.hidden {
            "hidden".to_string()
        } else {
            self.side().unwrap_or_default().to_string()
        }
    }
}

// The verbs with the most options hold them in structs, because clap builds what every variant of
// `Doing` holds in one stack frame, which outgrew a test thread's stack in a debug build. A doc
// comment on one of these would be its verb's help.
#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct NewArgs {
    #[command(flatten)]
    placement: NewPlacement,

    /// Where it starts, or the directory the split came from (home if that is gone)
    #[arg(long, value_name = "DIR")]
    cwd: Option<String>,

    /// A shell line for its shell to run as it starts
    #[arg(long, value_name = "CMD")]
    run: Option<String>,

    /// What to call it
    #[arg(long, value_name = "NAME")]
    name: Option<String>,

    /// Move the window's keyboard to it
    #[arg(long, conflicts_with = "hidden")]
    focus: bool,

    /// Raise nothing for the person about it: no notification, and nothing for the chord
    /// to whatever is asking to go to. Its state still shows
    #[arg(long)]
    quiet: bool,

    /// Omit this pane from the sidebar
    #[arg(long)]
    no_sidebar: bool,

    /// Make it a helper of the pane this runs in: an agent you start for your own work,
    /// listed under you, hidden in a tab your helpers share unless --shown, and quiet unless
    /// --notify, since you are told when it needs somebody
    #[arg(long, group = "helping", conflicts_with_all = ["floating", "tab"])]
    helper: bool,

    /// Make it a helper of this pane rather than the one this runs in, splitting from it
    /// unless --pane says otherwise
    #[arg(
        long,
        value_name = "REF",
        value_parser = reference,
        group = "helping",
        conflicts_with_all = ["floating", "tab"]
    )]
    helper_of: Option<String>,

    /// Split a helper beside the pane it came from, as any pane, instead of hiding it
    #[arg(long, requires = "helping", conflicts_with = "hidden")]
    shown: bool,

    /// Let a helper notify the person as any pane does, instead of making it quiet
    #[arg(long, requires = "helping", conflicts_with = "quiet")]
    notify: bool,

    /// A first prompt for the agent --run starts, typed into its prompt with Return once it
    /// is idle at an empty prompt. The pane is printed at once, without waiting for it
    #[arg(long, value_name = "TEXT", requires = "run", conflicts_with = "prompt_file")]
    prompt: Option<String>,

    /// --prompt, read from this file (or `-` for stdin) on this machine, less its trailing
    /// newlines
    #[arg(long, value_name = "PATH", requires = "run")]
    prompt_file: Option<String>,

    /// Where a floating pane floats: `tab` (default) or `window`
    #[arg(long, value_name = "SCOPE", requires = "floating")]
    scope: Option<String>,

    /// Initial floating rectangle as fractions of the tab or window (X Y W H)
    #[arg(
        long,
        num_args = 4,
        allow_hyphen_values = true,
        value_names = ["X_FRACTION", "Y_FRACTION", "WIDTH_FRACTION", "HEIGHT_FRACTION"],
        requires = "floating"
    )]
    rect: Option<Vec<f32>>,

    /// Create the floating pane minimized
    #[arg(long, requires = "floating", conflicts_with = "focus")]
    minimized: bool,

    /// What type of pane to make, such as one a plugin provides, rather than a shell
    #[arg(long = "type", value_name = "TYPE")]
    pane_type: Option<String>,

    /// What the type is made with, by the names it declares
    #[arg(value_name = "NAME=VALUE")]
    type_args: Vec<String>,
}

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct MoveArgs {
    /// The pane to move, or the one this is running in
    #[arg(long, value_name = "REF", value_parser = reference)]
    pane: Option<String>,

    /// The pane, as --pane names it
    #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
    bare_pane: Option<String>,

    /// Where to put it: beside this pane with a side, or else in the same tab the two swap
    /// and in another it lands after this one
    #[arg(long, value_name = "REF", value_parser = reference)]
    onto: Option<String>,

    /// Put it in this tab, which may be one holding panes on another machine
    //
    // The one destination that names no pane, so nothing says where in the tab it goes: it
    // lands as a column at the right of the tab's tree, whatever machines that tree spans.
    #[arg(long, value_name = "REF", value_parser = reference)]
    tab: Option<String>,

    /// Give it a tab of its own instead, made by the move
    #[arg(long)]
    new_tab: bool,

    /// What to call that tab, with --new-tab
    #[arg(long, conflicts_with = "onto", value_name = "NAME")]
    name: Option<String>,

    /// Put it left of the --onto pane, sharing that pane's space, in whichever tab it is in
    #[arg(long, group = "beside", conflicts_with_all = ["tab", "new_tab", "floating"])]
    left: bool,
    /// Put it right of the --onto pane
    #[arg(long, group = "beside", conflicts_with_all = ["tab", "new_tab", "floating"])]
    right: bool,
    /// Put it above the --onto pane
    #[arg(long, group = "beside", conflicts_with_all = ["tab", "new_tab", "floating"])]
    up: bool,
    /// Put it below the --onto pane
    #[arg(long, group = "beside", conflicts_with_all = ["tab", "new_tab", "floating"])]
    down: bool,

    /// Float the pane over a tab or window
    #[arg(long, conflicts_with_all = ["onto", "new_tab", "tiled"])]
    floating: bool,

    /// Return a floating pane to tiles
    #[arg(long, conflicts_with_all = ["floating", "scope", "rect", "minimized", "restore"])]
    tiled: bool,

    /// Where to float the pane: `tab` or `window`
    #[arg(
        long,
        value_name = "SCOPE",
        requires = "floating",
        conflicts_with_all = ["onto", "new_tab", "tiled"]
    )]
    scope: Option<String>,

    /// Floating rectangle as fractions of the tab or window (X Y W H)
    #[arg(
        long,
        num_args = 4,
        allow_hyphen_values = true,
        value_names = ["X_FRACTION", "Y_FRACTION", "WIDTH_FRACTION", "HEIGHT_FRACTION"],
        conflicts_with_all = ["onto", "new_tab", "left", "right", "up", "down", "tiled"]
    )]
    rect: Option<Vec<f32>>,

    /// Minimize a floating pane
    #[arg(
        long,
        conflicts_with_all = ["onto", "new_tab", "left", "right", "up", "down", "tiled", "restore"]
    )]
    minimized: bool,

    /// Restore a minimized floating pane
    #[arg(
        long,
        conflicts_with_all = ["onto", "new_tab", "left", "right", "up", "down", "tiled", "minimized"]
    )]
    restore: bool,
}

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct ResizeArgs {
    /// Grow it leftwards
    #[arg(long, group = "towards")]
    left: bool,
    /// Grow it rightwards
    #[arg(long, group = "towards")]
    right: bool,
    /// Grow it upwards
    #[arg(long, group = "towards")]
    up: bool,
    /// Grow it downwards
    #[arg(long, group = "towards")]
    down: bool,

    /// Even out the panes around it instead, moving every divider that takes
    #[arg(long, group = "towards")]
    equalize: bool,

    /// With --equalize: only the panes beside it
    #[arg(long, group = "within")]
    row: bool,

    /// With --equalize: only the panes above and below it
    #[arg(long, group = "within")]
    column: bool,

    /// The pane to grow, or the one this is running in
    #[arg(long, value_name = "REF", value_parser = reference)]
    pane: Option<String>,

    /// The pane, as --pane names it
    #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
    bare_pane: Option<String>,

    /// How far, as a share of the region between 0 and 1. Omit for the window's own step
    //
    // Refused against `--equalize` rather than ignored beside it. An equalize's shares come
    // out of how many panes hang off each divider, so a caller that named a fraction as well
    // meant one of the two and would otherwise be told neither which.
    #[arg(long, value_name = "FRACTION", conflicts_with = "equalize")]
    by: Option<f32>,
}

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct SendArgs {
    /// The pane to type into, for every argument to be text
    #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "self_pane")]
    pane: Option<String>,

    /// Type into the pane this runs in (or, outside a pane, the one the keyboard is on), for
    /// every argument to be text
    #[arg(long = "self")]
    self_pane: bool,

    /// Press a key after the text, as a keystroke rather than pasted, so a dialog or menu
    /// reads it: down, up, esc, tab, shift+tab, a digit or letter, ctrl+c. Give it once per
    /// key
    //
    // Spelled as a keybinding in the config file is, by the same parser, so there is one
    // vocabulary for keys and its refusal already lists the names. No comma-separated form,
    // since a comma is itself a key.
    #[arg(long = "key", value_name = "KEY")]
    keys: Vec<String>,

    /// Press Return last. Whether that submits is the harness's to decide
    #[arg(long)]
    enter: bool,

    /// Exit non-zero unless the text shows on the pane more than it did before, or for keys
    /// alone, unless the pane changed
    #[arg(long)]
    confirm: bool,

    /// Type the text even when the agent's prompt already holds something, adding to it.
    /// Without it, text sent into a prompt holding anything is refused, since the next
    /// Return would submit both as one prompt
    #[arg(long)]
    append: bool,

    /// Send even if a line is too long for the pane's canonical input buffer
    #[arg(long)]
    force: bool,

    /// Send what this file holds instead, less its trailing newlines
    //
    // Beside the positional rather than instead of it, because the two costs are different
    // callers' (kan a_2M9T8iOgk). Text with quotes in it has to survive every shell between
    // the caller and this command, and a file crosses none of them - including the one
    // `laptop run` opens, where stdin already carries the command itself.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,

    /// Hold the text until the pane's agent is idle at an empty prompt, then type it there
    /// and press Return. Exits once the pane's daemon holds it, which gives it up after 30
    /// minutes
    #[arg(long, conflicts_with_all = ["keys", "append", "confirm"])]
    when_idle: bool,

    /// REF followed by the text (or `-` for stdin). With --pane or --self, only the text.
    /// With --file, only REF, or nothing with --pane or --self
    #[arg(value_name = "REF_AND_TEXT")]
    args: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum Doing {
    /// Split a pane, and print the name of the one that appears
    New(NewArgs),

    /// Float a pane over its tab or window, or change a floating pane's state, stacking, or bounds
    #[command(group = ArgGroup::new("float_action").args(["minimize", "restore", "raise", "lower", "bounds"]))]
    Float {
        /// The pane to float or change, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// Put a float away in its tab
        #[arg(long)]
        minimize: bool,

        /// Show a minimized float
        #[arg(long)]
        restore: bool,

        /// Bring a float to the front
        #[arg(long)]
        raise: bool,

        /// Send a float to the back
        #[arg(long)]
        lower: bool,

        /// Move or resize a float using fractions of the tab or window (X Y W H), measured from
        /// its top left
        #[arg(
            long,
            num_args = 4,
            allow_hyphen_values = true,
            value_names = ["X_FRACTION", "Y_FRACTION", "WIDTH_FRACTION", "HEIGHT_FRACTION"]
        )]
        bounds: Option<Vec<f32>>,

        /// Where to float the pane: `tab` or `window`
        #[arg(
            long,
            value_name = "SCOPE",
            conflicts_with_all = ["minimize", "restore", "raise", "lower"]
        )]
        scope: Option<String>,
    },
    /// Return a floating pane to the split tree
    Tile {
        /// The pane to tile, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
    },
    /// Move and resize a floating pane in fractional coordinates of its tab or window
    SetRect {
        /// The pane to move or resize, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// Left edge as a fraction of the tab or window (0..1)
        #[arg(long, allow_hyphen_values = true)]
        x: f32,

        /// Top edge as a fraction of the tab or window (0..1)
        #[arg(long, allow_hyphen_values = true)]
        y: f32,

        /// Width as a fraction of the tab or window (0..1)
        #[arg(long, allow_hyphen_values = true)]
        width: f32,

        /// Height as a fraction of the tab or window (0..1)
        #[arg(long, allow_hyphen_values = true)]
        height: f32,
    },
    /// Call a pane something. An empty name takes the name away again
    ///
    /// Without --pane, one positional argument is the new name for the pane this is running in
    /// (or the focused pane); two or more positionals name REF first and the new name after it.
    Rename {
        /// The pane to rename, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// With --pane or one argument: the new name. Otherwise: REF followed by the new name
        #[arg(required = true, value_name = "REF_OR_NAME")]
        args: Vec<String>,
    },

    /// Set or clear a pane's color
    ///
    /// Without --pane, one positional argument sets the color on the pane this is running in (or
    /// the focused pane); two positionals name REF first and the color second.
    Color {
        /// The pane to color, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,
        /// With --pane or one argument: the color (red, green, yellow, blue, magenta, cyan,
        /// #rrggbb, or none). With two arguments: REF
        #[arg(value_name = "REF_OR_COLOR")]
        first: String,
        /// The color when REF was given positionally
        #[arg(value_name = "COLOR", value_parser = color_arg, conflicts_with = "pane")]
        second: Option<String>,
    },

    /// Compact the context of a pane's agent, once it is idle at an empty prompt
    ///
    /// Without --pane, one positional argument is FOCUS for the pane this is running in (or the
    /// focused pane); two or more positionals name REF first and FOCUS after it. To compact
    /// another pane with no focus, pass --pane REF.
    //
    // Never typed while the agent works, so an agent compacting itself is compacted once its
    // turn ends. The daemon types it, under the rules it rings an agent by.
    Compact {
        /// The pane whose agent to compact, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// With --pane or one argument: what the summary should keep. With two or more arguments
        /// and no --pane: REF followed by the focus words
        #[arg(value_name = "REF_OR_FOCUS")]
        args: Vec<String>,

        /// A prompt to type once the compaction has run, so the agent carries on
        #[arg(long, value_name = "PROMPT")]
        then: Option<String>,

        #[command(flatten)]
        guards: Guards,
    },

    /// Clear the context of a pane's agent, beginning a new session, once it is idle at an empty
    /// prompt
    //
    // Typed as a compaction is, and in its place when one waits to be typed.
    Clear {
        /// The pane whose agent to clear, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// A prompt to type once the clear has run, so the agent starts on something
        #[arg(long, value_name = "PROMPT")]
        then: Option<String>,

        #[command(flatten)]
        guards: Guards,
    },

    /// Mark a pane's idle agent unread, so it reads done and asks for you until you next look at it
    Unread {
        /// The pane to mark, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
    },

    /// Mark a pane's finish seen, as looking at it does, so it reads idle again
    Seen {
        /// The pane to mark, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
    },

    /// Set how full a pane's agent's context gets before it is told to compact itself and before
    /// Zeno compacts it, or with no flag say what applies to the pane
    //
    // A short form of `zeno plugin set` for the `compaction` plugin's `compact_at`, `nudge_at`,
    // `compact_at_tokens` and `nudge_at_tokens`: a pane's own beat the config file's, and its
    // daemon keeps them while the pane lasts. Each flag changes one and leaves the others, except
    // that --no-compact and --no-nudge turn off a threshold in both units.
    Compaction {
        /// The pane to set them for, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// Tell the agent to compact itself once its context is this full, in percent
        #[arg(
            long,
            value_name = "PERCENT",
            value_parser = clap::value_parser!(u32).range(1..=100),
            conflicts_with_all = ["no_nudge", "clear"]
        )]
        nudge_at: Option<u32>,

        /// Tell the agent to compact itself once its context holds this many tokens
        #[arg(
            long,
            value_name = "TOKENS",
            value_parser = clap::value_parser!(u64).range(1..),
            conflicts_with_all = ["no_nudge", "clear"]
        )]
        nudge_at_tokens: Option<u64>,

        /// Never tell this pane's agent to compact itself, whatever the config file says
        #[arg(long, conflicts_with = "clear")]
        no_nudge: bool,

        /// Compact the agent once its context is this full, in percent
        #[arg(
            long,
            value_name = "PERCENT",
            value_parser = clap::value_parser!(u32).range(1..=100),
            conflicts_with_all = ["no_compact", "clear"]
        )]
        compact_at: Option<u32>,

        /// Compact the agent once its context holds this many tokens
        #[arg(
            long,
            value_name = "TOKENS",
            value_parser = clap::value_parser!(u64).range(1..),
            conflicts_with_all = ["no_compact", "clear"]
        )]
        compact_at_tokens: Option<u64>,

        /// Never compact this pane's agent unasked, whatever the config file says
        #[arg(long, conflicts_with = "clear")]
        no_compact: bool,

        /// Forget this pane's own thresholds, so the config file decides again
        #[arg(long)]
        clear: bool,
    },

    /// Restart a pane's agent in the session it reported, with the flags it ran with
    //
    // Asks nothing, unlike the window: an agent drives this. The daemon empties what waits for
    // the agent to read, ends it, and types the session's resume at its shell.
    Restart {
        /// The pane whose agent to restart, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// A variable to set for the resumed agent, as NAME=value; give it more than once for more
        #[arg(long, value_name = "NAME=VALUE", value_parser = variable)]
        env: Vec<(String, String)>,
    },

    /// Start what a pane's type runs again, leaving the pane's program running
    RestartType {
        /// The pane whose type to restart, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// Forget what the type saved, so that it starts as the pane first opened
        #[arg(long)]
        start_over: bool,
    },

    /// Take a pane, or a pane's helpers, out of every window, its agent still running
    Hide {
        /// The pane to hide, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(
            value_name = "REF",
            value_parser = reference,
            conflicts_with_all = ["pane", "helpers_of"]
        )]
        bare_pane: Option<String>,

        /// Hide this pane's helpers instead, whose tab goes back whole; a helper moved into a
        /// tab with anything else in it stays
        #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        helpers_of: Option<String>,
    },

    /// Bring a hidden pane back where it was hidden from, or a pane's helpers together
    #[command(group = ArgGroup::new("shown").required(true))]
    Show {
        /// The pane to bring back. `zeno window` lists the hidden ones
        //
        // Required, and $ZENO_PANE is not read: the pane this runs in is the one somebody is
        // looking at, so it is not the hidden one.
        #[arg(long, group = "shown", value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(group = "shown", value_name = "REF", value_parser = reference)]
        bare_pane: Option<String>,

        /// Bring this pane's hidden helpers back instead, together in the tab they share, just
        /// after the tab holding this pane and arranged as they were
        #[arg(long, group = "shown", value_name = "REF", value_parser = reference)]
        helpers_of: Option<String>,

        /// Move the window's keyboard to it, bringing its tab on screen
        #[arg(long)]
        focus: bool,
    },

    /// Hand a helper, or every helper of a pane, to another pane, which is told what they need
    /// from then on
    #[command(group = ArgGroup::new("adopted").required(true))]
    Adopt {
        /// The helper to hand over
        //
        // Required, and $ZENO_PANE is not read for it: that names the parent.
        #[arg(long, group = "adopted", value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The helper, as --pane names it
        #[arg(group = "adopted", value_name = "REF", value_parser = reference)]
        bare_pane: Option<String>,

        /// Hand over every helper of this pane instead, on every machine. A parent that has
        /// closed is named by its id
        #[arg(long, group = "adopted", value_name = "REF", value_parser = reference)]
        helpers_of: Option<String>,

        /// The pane they become helpers of, or the one this runs in
        #[arg(long, value_name = "REF", value_parser = reference)]
        parent: Option<String>,
    },

    /// Make a pane quiet, so that nothing about it is raised for the person, or with --off let
    /// it notify again
    Quiet {
        /// The pane to make quiet, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// Let it notify again
        #[arg(long)]
        off: bool,
    },

    /// Type text into a pane and press keys in it, whether or not anything is showing it
    ///
    /// The first argument is the pane, as `pane read` and `pane wait` take it, and the rest is the
    /// text. With --pane, or --self for the pane this runs in, every argument is text. A send that
    /// names no pane is refused rather than typed into the pane it runs in.
    //
    // In a fixed order - the text, each key, then Return - because clap does not say how flags
    // and the text were interleaved, and nothing measured needed a key ahead of text. A caller
    // who does sends twice.
    Send(SendArgs),

    /// Wait until a pane's agent is in a state you name, or its context is so full, and print
    /// which pane got there
    //
    // The other shape of waiting on an agent: `window --watch` hears every change, and this
    // exits once, which is what a script's next line and a background job's one notification
    // want. A condition rather than an event, so a pane already there answers at once.
    Wait {
        /// The pane to wait on. Give it more than once to wait for the first of several
        //
        // Required, unlike every other pane command, and $ZENO_PANE is not read: the pane
        // this is running in is running this, so waiting on it has no useful answer.
        #[arg(
            long,
            value_name = "REF",
            value_parser = reference,
            required_unless_present = "bare_panes"
        )]
        pane: Vec<String>,

        /// The panes, as --pane names them
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_panes: Vec<String>,

        /// The states to wait for, comma-separated. idle is also met by done, and not by waiting.
        /// reading waits for a stuck pane to read its input again. Plain panes follow displayed
        /// OSC 7501 state; recognized agent panes always follow detector state, even with
        /// trust_osc_7501
        #[arg(
            long,
            value_name = "STATE",
            required_unless_present = "context",
            value_delimiter = ','
        )]
        until: Vec<Awaited>,

        /// Also end the wait once the agent says its context is at least this many percent full
        //
        // A flag of its own rather than a word in --until: `--until context>80` is a shell
        // redirect, which would wait on `context` and write a file called 80.
        #[arg(
            long,
            value_name = "PERCENT",
            value_parser = clap::value_parser!(u8).range(1..=100)
        )]
        context: Option<u8>,

        /// Give up after this many seconds, exiting 5
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
        timeout: Option<u64>,
    },

    /// Print what a pane has on it, as far back as the window will go
    ///
    /// A pane that draws rows gives those on the screen, cut to its width. `zeno pane items` reads
    /// the whole of a list.
    //
    // The half of a pane an agent could not see. `zeno window` says what state every agent
    // is in and what it claims to be doing; neither of those is the output, and until now
    // there was no way to read it at all.
    Read {
        /// The pane to read, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,

        /// How many rows back to ask for. Omit for as far as the window will go
        #[arg(long, value_name = "N", conflicts_with = "turn")]
        rows: Option<u32>,

        /// Only what the pane's agent printed since it last went to work: its report, without
        /// the turn before it or the line that started it
        #[arg(long)]
        turn: bool,

        /// Find literal text and print matching row numbers, ignoring ASCII case
        #[arg(long, value_name = "TEXT", conflicts_with_all = ["turn", "rows"])]
        find: Option<String>,
    },

    #[command(flatten)]
    ByType(Verb),

    /// Say what agent detection makes of a pane's screen, rule by rule
    //
    // Why a pane reads the state it does, and the loop for writing a manifest: try one against a
    // live pane or a saved screen before saving it where the daemon reads it.
    Detect {
        /// The pane to read, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "screen")]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(
            value_name = "REF",
            value_parser = reference,
            conflicts_with_all = ["pane", "screen"]
        )]
        bare_pane: Option<String>,

        /// Read the screen with this manifest file instead of the one in use
        #[arg(long, value_name = "FILE", value_parser = reference)]
        manifest: Option<String>,

        /// Read a screen `zeno pane capture` saved instead of a live pane. Asks no window or
        /// daemon
        #[arg(long, value_name = "FILE", value_parser = reference)]
        screen: Option<String>,
    },

    /// Save a pane's screen to a file, for `zeno pane detect --screen` to read later
    ///
    /// Without --pane, one positional argument is FILE for the pane this is running in (or the
    /// focused pane); two positionals name REF first and FILE second.
    //
    // Only ever on a request that names it: a screen holds whatever was printed or typed in the
    // pane, so the file is written readable by its owner alone.
    Capture {
        /// The pane to capture, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// With --pane or one argument: where to write it, or - for stdout. With two arguments: REF
        #[arg(value_name = "REF_OR_FILE", value_parser = reference)]
        first: String,

        /// Where to write it, or - for stdout, when REF was given positionally
        #[arg(value_name = "FILE", value_parser = reference, conflicts_with = "pane")]
        second: Option<String>,
    },

    /// Give a pane a bridge, for one the window has stopped drawing while its agent runs on
    //
    // The verb that was missing when a pane went dark. `close` ends the agent by design, and
    // quitting and reopening the app reattaches every pane at once. This asks for the one thing
    // a dark pane actually needs, which is a bridge - and it is the same ask the window makes
    // on its own a few seconds after nothing dials one.
    Reattach {
        /// The pane to reattach, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
    },

    /// Close a pane, which ends what is running in it
    Close {
        /// Let the pane's agent finish its turn before closing it
        #[arg(long)]
        after_turn: bool,

        /// The pane to close, or the one this is running in - which ends this command's own shell
        #[arg(long, value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
    },

    /// Take a pane whose machine is unreachable out of its tab, leaving it running there
    ///
    /// For a machine gone for good, or one you do not want back in this tab: if the machine
    /// answers again, the pane comes back in a tab of its own. A pane whose machine answers is
    /// closed instead, with `zeno pane close`.
    //
    // Required, and $ZENO_PANE is not read: the pane this runs in is on a machine that
    // answers, so it is never one to remove.
    #[command(group = ArgGroup::new("removed").required(true))]
    Remove {
        /// The pane, by the id `zeno window --layout` draws in its unreachable place
        #[arg(long, group = "removed", value_name = "REF", value_parser = reference)]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(group = "removed", value_name = "REF", value_parser = reference)]
        bare_pane: Option<String>,
    },

    /// Bring back a pane closed in the last hour, under its name and callsign, where it was,
    /// running its agent's session again
    //
    // `--pane` names a closed pane, which no window holds, so the window resolves it against
    // what each machine remembers rather than against the panes open (`typed_panes` leaves it).
    Reopen {
        /// The pane to bring back, by its callsign or id as it closed, or else the one closed
        /// most recently in this window
        #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "list")]
        pane: Option<String>,

        /// The pane, as --pane names it
        #[arg(
            value_name = "REF",
            value_parser = reference,
            conflicts_with_all = ["pane", "list"]
        )]
        bare_pane: Option<String>,

        /// List the closed panes that can be brought back, newest first, instead
        #[arg(long)]
        list: bool,

        /// Move the window's keyboard to it, bringing its tab on screen
        #[arg(long, conflicts_with = "list")]
        focus: bool,
    },

    /// Put a pane where another one is, without ending what is running in either
    //
    // One verb for both outcomes, because the window has one request for them: which of the
    // two a move becomes is worked out from where the panes are, and a CLI that chose would
    // be a second place that rule lives. Named `move` rather than `arrange` because moving is
    // what somebody wants; the exchange is what they get when both panes are in one tab, and
    // the help and `zeno docs agents` say so.
    #[command(
        group = ArgGroup::new("move_dest").args(["onto", "tab", "new_tab"]),
        group = ArgGroup::new("somewhere")
            .required(true)
            .multiple(true)
            .args(["onto", "tab", "new_tab", "floating", "tiled", "rect", "minimized", "restore"])
    )]
    Move(MoveArgs),

    /// Move the divider beside a pane, or even the panes around it out
    //
    // `--equalize` joins the four directions in one required group rather than standing beside
    // them, because they are five answers to one question - what should happen to this pane's
    // share - and clap refusing two of them at once is the same rule the four already had.
    //
    // A scope is refused against the four directions rather than made to require `--equalize`,
    // which reads the same way and is not: a bool flag is present in clap's sense whether or not
    // it was typed, so a requirement on one is a requirement nothing can fail. The group above is
    // required, so refusing the four leaves exactly `--equalize` - the same shape `pane move`
    // already uses for `--name`.
    #[command(group = ArgGroup::new("towards").required(true))]
    #[command(group = ArgGroup::new("within").conflicts_with_all(["left", "right", "up", "down"]))]
    Resize(ResizeArgs),
}

#[derive(Debug, Subcommand)]
enum WithCanvas {
    /// Open a canvas and print its callsign
    Open {
        #[command(flatten)]
        document: CanvasInput,
        #[command(flatten)]
        placement: NewPlacement,
        /// Omit this canvas from the sidebar
        #[arg(long)]
        no_sidebar: bool,
        /// Move the keyboard to the new canvas
        #[arg(long, conflicts_with = "hidden")]
        focus: bool,
    },
    /// Replace a canvas's document
    Write {
        #[command(flatten)]
        document: CanvasInput,
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
    },
    /// Print or export a canvas's original document, or print metadata with --json
    Read {
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
        /// The canvas, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
        /// Write the original document to this local file
        #[arg(long, value_name = "FILE", value_parser = reference)]
        output: Option<String>,
    },
    /// Save a PNG of a canvas's page as its window shows it
    Screenshot {
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
        /// The canvas, as --pane names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
        /// Write the PNG to this local file, replacing it
        #[arg(long, value_name = "FILE", value_parser = reference)]
        out: String,
        /// Picture the whole page rather than the part in view
        #[arg(long)]
        full_page: bool,
    },
    /// Scroll a canvas's page, and print where it is now
    #[command(group = ArgGroup::new("where").required(true))]
    Scroll {
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
        /// Go to the top, the bottom, a distance from the top in CSS pixels, or the first element
        /// a CSS selector matches, such as '#results'
        #[arg(long, value_name = "PLACE", group = "where", value_parser = reference)]
        to: Option<String>,
        /// Move down by this many views, or up when negative: 1, -0.5
        #[arg(long, value_name = "PAGES", group = "where", allow_negative_numbers = true)]
        by: Option<f64>,
    },
    /// Send an event to an HTML canvas
    Emit {
        /// Event name
        event: String,
        /// JSON payload (defaults to null)
        #[arg(long, default_value = "null", allow_hyphen_values = true)]
        data: String,
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long)]
        pane: Option<String>,
    },
    /// Load a URL canvas's page again, or stop it while it is loading
    Reload {
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
    },
    /// Move a URL canvas one page back
    Back {
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
    },
    /// Move a URL canvas one page forward
    Forward {
        /// Choose the canvas by callsign or ID. Defaults to the one this pane opened
        #[arg(long, value_parser = reference)]
        pane: Option<String>,
    },
}

/// What the pane must still be when a compaction or a clear is taken and when it is typed.
#[derive(Debug, clap::Args)]
struct Guards {
    /// Only while the agent is still in this session
    #[arg(long, value_name = "ID", conflicts_with = "expect_no_session")]
    expect_session: Option<String>,

    /// Only while the agent is in no session
    #[arg(long)]
    expect_no_session: bool,

    /// Only while the pane's context generation is still this one
    #[arg(long, value_name = "N")]
    expect_context: Option<u64>,

    /// Refuse if a compaction, a clear or the prompt after one is already waiting
    #[arg(long)]
    unless_pending: bool,

    /// Queue it under this name, which --cancel takes back by
    #[arg(long, value_name = "NAME")]
    operation: Option<String>,

    /// Take back queued work under --operation, or unnamed work of this kind in the pane
    #[arg(long)]
    cancel: bool,
}

impl Guards {
    fn wire(&self) -> Option<CompactionGuards> {
        let guards = CompactionGuards {
            expect_session: self.expect_session.clone(),
            expect_no_session: self.expect_no_session,
            expect_context: self.expect_context,
            unless_pending: self.unless_pending,
            operation: self.operation.clone(),
            cancel: self.cancel,
        };
        (guards != CompactionGuards::default()).then_some(guards)
    }
}

#[derive(Debug, clap::Args)]
struct CanvasInput {
    /// Read this file, or stdin if omitted or set to -. An http:// or https:// URL is shown
    /// as a web page instead
    #[arg(value_name = "FILE")]
    file: Option<String>,
    /// Show the web page at this http:// or https:// URL
    #[arg(long, value_name = "URL", conflicts_with_all = ["file", "kind"])]
    url: Option<String>,
    /// The machine a web page's `localhost` means, by its name in `zeno window`. Defaults to the
    /// canvas's own
    #[arg(long, value_name = "MACHINE", conflicts_with = "kind")]
    machine: Option<String>,
    /// Document kind. Defaults to the file extension, then Markdown
    #[arg(long, value_enum)]
    kind: Option<CanvasFormat>,
    /// Title in the pane header, up to 256 UTF-8 bytes
    #[arg(long, default_value = "")]
    title: String,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CanvasFormat {
    Markdown,
    Html,
    Image,
}

impl CanvasInput {
    /// The URL this names, by `--url` or as a FILE that starts as a web address does. A FILE
    /// given with `--kind` is a file whatever it is called.
    fn web_page(&self) -> Option<&str> {
        let starts_as_url = |file: &&str| {
            ["http://", "https://"].iter().any(|scheme| {
                file.get(..scheme.len()).is_some_and(|head| head.eq_ignore_ascii_case(scheme))
            })
        };
        self.url
            .as_deref()
            .or_else(|| self.file.as_deref().filter(|_| self.kind.is_none()).filter(starts_as_url))
    }

    /// The document to send, and where its body is still to be read from: nowhere for a URL,
    /// which is its own body.
    fn read_from(
        &self,
        here: Option<&Path>,
    ) -> Result<(Option<TextSource>, CanvasDocument), Failure> {
        validate_title(&self.title).map_err(|reason| Failure::Refused(reason.to_string()))?;
        if let Some(url) = self.web_page() {
            zeno_core::canvas::validate_url(url.as_bytes()).map_err(Failure::Refused)?;
            let document = CanvasDocument {
                kind: CanvasKind::Url.into(),
                body: url.as_bytes().to_vec(),
                title: self.title.clone(),
                machine: self.machine.clone().unwrap_or_default(),
                ..CanvasDocument::default()
            };
            return Ok((None, document));
        }
        if self.machine.is_some() {
            return Err(Failure::Refused(
                "--machine says which machine a web page is on, so it needs a URL".to_string(),
            ));
        }
        let file = self.file.as_deref().filter(|file| *file != "-");
        let from = match file {
            Some(file) => TextSource::File(settled(&local_path(file, here, "FILE")?)),
            None => TextSource::Stdin,
        };
        let extension = file
            .and_then(|file| Path::new(file).extension())
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        let kind = self.kind.unwrap_or(match extension.as_deref() {
            Some("html" | "htm") => CanvasFormat::Html,
            Some("png" | "jpeg" | "jpg" | "gif" | "webp" | "svg") => CanvasFormat::Image,
            _ => CanvasFormat::Markdown,
        });
        let kind = match kind {
            CanvasFormat::Markdown => CanvasKind::Markdown,
            CanvasFormat::Html => CanvasKind::Html,
            CanvasFormat::Image => CanvasKind::Image,
        };
        Ok((
            Some(from),
            CanvasDocument {
                kind: kind.into(),
                title: self.title.clone(),
                ..CanvasDocument::default()
            },
        ))
    }
}

/// What `zeno tab` can do.
///
/// Far fewer verbs than a pane has, and the gaps are the point: nothing types into a tab or gives
/// one a bridge - those are things you do to the pane inside it. Moving one is between windows,
/// because a tab belongs to exactly one.
#[derive(Debug, Subcommand)]
enum WithTab {
    /// Make a tab, and print the name of the pane that appears in it
    //
    // Prints the pane rather than the tab, because the pane is what a script's next line
    // needs: naming a tab is something you do once, and sending into its pane is what comes
    // next. The tab's own name is one `zeno window` away, on the row of the pane below.
    New {
        /// The pane whose machine the tab is made on, or the one this is running in
        #[arg(long, value_name = "REF", value_parser = reference, group = "somewhere")]
        pane: Option<String>,

        /// The machine to make it on, instead of naming a pane in it
        #[arg(long, value_name = "ID", value_parser = reference, group = "somewhere")]
        daemon: Option<String>,

        /// Where its pane starts, or that pane's own directory (home if that is gone)
        #[arg(long, value_name = "DIR")]
        cwd: Option<String>,

        /// A shell line for its shell to run as it starts
        #[arg(long, value_name = "CMD")]
        run: Option<String>,

        /// What to call its pane
        #[arg(long, value_name = "NAME")]
        name: Option<String>,

        /// Bring it on screen with the window's keyboard in it; without this it is made behind
        /// the tab on screen
        #[arg(long)]
        focus: bool,
    },

    /// Bring a tab on screen and put the window's keyboard in it
    //
    // A name or a direction, and one of them is required: a pane command with no ref means the
    // pane it is running in, and there is no such answer for a tab. Nothing tells a pane which
    // tab it is in, and "the tab the keyboard is already in" is not somewhere to ask to go.
    #[command(group = ArgGroup::new("which").required(true))]
    Focus {
        /// The tab to go to
        #[arg(long, value_name = "REF", value_parser = reference, group = "which")]
        tab: Option<String>,

        /// The tab, as --tab names it
        #[arg(value_name = "REF", value_parser = reference, group = "which")]
        bare_tab: Option<String>,

        /// Go to the next tab instead, wrapping at the end
        #[arg(long, group = "which")]
        next: bool,
        /// Go to the previous one, wrapping at the start
        #[arg(long, group = "which")]
        previous: bool,
    },

    /// Close a tab, and every pane in it
    //
    // The one verb here that ends more than it names. Beside `pane close` in `zeno docs
    // limits` rather than beside the tab's other verbs, because what it costs is the same.
    Close {
        /// The tab to close, or the one the window's keyboard is in
        #[arg(long, value_name = "REF", value_parser = reference)]
        tab: Option<String>,

        /// The tab, as --tab names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "tab")]
        bare_tab: Option<String>,
    },

    /// Place a tab before or after another tab
    #[command(group = ArgGroup::new("placement").required(true))]
    #[command(group = ArgGroup::new("reordered").required(true))]
    Reorder {
        #[arg(long, value_name = "REF", value_parser = reference, group = "reordered")]
        tab: Option<String>,
        #[arg(value_name = "REF", value_parser = reference, group = "reordered")]
        bare_tab: Option<String>,
        #[arg(long, value_name = "REF", value_parser = reference, group = "placement")]
        before: Option<String>,
        #[arg(long, value_name = "REF", value_parser = reference, group = "placement")]
        after: Option<String>,
    },

    /// Hide a tab from every window, with every pane in it still running. Showing any of its
    /// panes brings the whole tab back
    Hide {
        /// The tab to hide, or the one the window's keyboard is in
        #[arg(long, value_name = "REF", value_parser = reference)]
        tab: Option<String>,

        /// The tab, as --tab names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "tab")]
        bare_tab: Option<String>,
    },

    /// Move a tab within its window or hand it to another window
    //
    // Where it goes is the global `--window`: a window's name, as `zeno window` prints it, open
    // or closed. The app's pid is still taken, from when each window was a process of its own,
    // and means the window in front. Without it the tab comes here - into the window this command
    // reaches - and comes on screen.
    Move {
        /// The tab to move, or the one the window is showing. `--window` says where it goes
        #[arg(long, value_name = "REF", value_parser = reference)]
        tab: Option<String>,

        /// The tab, as --tab names it
        #[arg(value_name = "REF", value_parser = reference, conflicts_with = "tab")]
        bare_tab: Option<String>,

        /// Place the tab before this tab in the same window
        #[arg(long, value_name = "REF", value_parser = reference, conflicts_with = "after")]
        before: Option<String>,

        /// Place the tab after this tab in the same window
        #[arg(long, value_name = "REF", value_parser = reference)]
        after: Option<String>,
    },

    /// Call a tab something. An empty name takes the name away again
    ///
    /// Without --tab, one positional argument is the new name for the tab the window's keyboard is
    /// in; two or more positionals name REF first and the new name after it.
    Rename {
        /// The tab to rename, or the one the window's keyboard is in
        #[arg(long, value_name = "REF", value_parser = reference)]
        tab: Option<String>,

        /// With --tab or one argument: the new name. Otherwise: REF followed by the new name
        #[arg(required = true, value_name = "REF_OR_NAME")]
        args: Vec<String>,
    },

    /// Set or clear a tab's color
    ///
    /// Without --tab, one positional argument sets the color on the tab the window's keyboard is
    /// in; two positionals name REF first and the color second.
    Color {
        /// The tab to color, or the one the window's keyboard is in
        #[arg(long, value_name = "REF", value_parser = reference)]
        tab: Option<String>,
        /// With --tab or one argument: the color (red, green, yellow, blue, magenta, cyan,
        /// #rrggbb, or none). With two arguments: REF
        #[arg(value_name = "REF_OR_COLOR")]
        first: String,
        /// The color when REF was given positionally
        #[arg(value_name = "COLOR", value_parser = color_arg, conflicts_with = "tab")]
        second: Option<String>,
    },
}

impl WithTab {
    fn take_bare_tab(&mut self) {
        match self {
            WithTab::Focus { tab, bare_tab, .. }
            | WithTab::Close { tab, bare_tab }
            | WithTab::Hide { tab, bare_tab }
            | WithTab::Move { tab, bare_tab, .. }
            | WithTab::Reorder { tab, bare_tab, .. } => {
                if let Some(bare) = bare_tab.take() {
                    *tab = Some(bare);
                }
            }
            WithTab::New { .. } | WithTab::Rename { .. } | WithTab::Color { .. } => {}
        }
    }
}

/// Every command and flag Zeno itself declares, as clap reads them.
pub fn grammar() -> clap::Command {
    Cli::command()
}

/// Reads a command line, or says why it cannot be one.
///
/// `here` is the directory the command was run in, which is what a relative path on it means.
/// Passed rather than read, like the environment beside it: the one place that touches the
/// process is `main`, and a corpus case can then say where a command line was typed.
#[expect(clippy::too_many_lines, reason = "one arm per top-level verb, read in one place")]
pub fn parse(
    argv: &[String],
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
) -> Result<Invocation, Failure> {
    // The program name clap expects at argv[0], supplied here rather than taken from the process:
    // a caller reached through a symlink or a wrapper would otherwise see that name in its own
    // help and completions, which is a different command from the one these documents.
    let words = std::iter::once("zeno".to_string()).chain(argv.iter().cloned());
    let mut cli = Cli::try_parse_from(words)
        .map_err(|error| Failure::Usage(Box::new(with_pane_tip(error, argv))))?;
    match &mut cli.what {
        What::Pane { doing } => doing.take_bare_pane(),
        What::Tab { doing } => doing.take_bare_tab(),
        _ => {}
    }

    let asking = match &cli.what {
        What::Window { watch: true, layout: true, .. } => Asking::WatchLayout {
            watch: Box::new(Request::new(request::Payload::WatchPanes(WatchPanes {
                layout: true,
                ..WatchPanes::default()
            }))),
            read: Box::new(Request::new(request::Payload::ReadWindow(ReadWindow { layout: true }))),
        },
        What::Window { watch: true, .. } => Asking::Watch {
            request: Box::new(Request::new(request::Payload::WatchPanes(WatchPanes::default()))),
            timeout: None,
        },
        What::Window { doing: None, layout, .. } => {
            send(request::Payload::ReadWindow(ReadWindow { layout: *layout }))
        }
        What::Daemons { command: None } => send(request::Payload::ReadDaemons(ReadDaemons {})),
        What::Daemons { command: Some(command) } => Asking::Links(command.clone()),
        What::Events => Asking::Events,
        What::Ui { command } => Asking::Ui(command.clone()),
        What::Input { doing } => Asking::Send(Box::new(crate::input::request(doing))),
        What::Forward { command } => forwarding(command, environment),
        What::Cp { from, to } => Asking::Copy { from: from.clone(), to: to.clone() },
        What::Upgrade => send(request::Payload::UpgradeZeno(UpgradeZeno {
            run_in_calling_pane: environment
                .get(environment::PANE_NAME)
                .is_some_and(|pane| !pane.is_empty()),
        })),
        // The window's verb among the daemon's: a conversation is shown in a window. No daemon
        // is named, which the core reads as this machine's: the human is homed here, and a group
        // kept elsewhere is followed here as `group@machine`.
        What::Msg { verb: crate::messaging::Verb::Open { group, placement }, .. } => {
            send(request::Payload::ShowConversation(ShowConversation {
                daemon_id: String::new(),
                group: group.clone(),
                placement: placement.as_conversation_placement(),
                pane_id: placement.pane.clone().unwrap_or_default(),
                new_pane_daemon_id: placement.daemon.clone().unwrap_or_default(),
            }))
        }
        What::Msg { verb: crate::messaging::Verb::Close { group, pane }, .. } => {
            send(request::Payload::CloseConversation(CloseConversation {
                daemon_id: String::new(),
                pane_id: pane.clone().unwrap_or_default(),
                group: group.clone().unwrap_or_default(),
            }))
        }
        What::Msg { identity, verb } => {
            Asking::Message(Box::new(crate::messaging::parse(verb, identity, environment, here)?))
        }
        // Asked of every window rather than of one, which is why it is not a `Send`: `--socket`
        // and $ZENO_SOCKET both narrow to one window, and the question here is which there are.
        What::Window { doing: Some(AboutWindows::List { closed }), .. } => {
            Asking::Survey { closed: *closed }
        }
        What::Window { doing: Some(AboutWindows::New { daemon, tab }), .. } => {
            Asking::MakeWindow(crate::opening::Onto { daemon: daemon.clone(), tab: tab.clone() })
        }
        What::Window { doing: Some(AboutWindows::Reopen { name }), .. } => {
            Asking::ReopenWindow(name.clone())
        }
        What::Window { doing: Some(AboutWindows::Close { name }), .. } => {
            Asking::CloseWindow(closing(name.as_deref(), cli.window.as_deref())?)
        }
        What::Window { doing: Some(AboutWindows::Forget { name }), .. } => Asking::ChangeWindow {
            name: "window.forget",
            request: zeno_api::workspace_request::change::Request::WindowForget(
                zeno_api::workspace_request::WindowTarget { window: name.clone() },
            ),
            window: name.clone(),
        },
        What::Window { doing: Some(AboutWindows::Screenshot { out }), .. } => {
            Asking::ScreenshotWindow {
                request: Box::new(Request::new(request::Payload::ScreenshotWindow(
                    zeno_proto::ScreenshotWindow {},
                ))),
                out: local_path(out, here, "--out")?,
            }
        }
        What::Window { doing: Some(AboutWindows::Focus { name }), .. } => Asking::ChangeWindow {
            name: "window.focus",
            request: zeno_api::workspace_request::change::Request::WindowFocus(
                zeno_api::workspace_request::WindowTarget { window: name.clone() },
            ),
            window: name.clone(),
        },
        What::Window {
            doing: Some(AboutWindows::SetFrame { name, x, y, width, height, display }),
            ..
        } => Asking::ChangeWindow {
            name: "window.set_frame",
            request: zeno_api::workspace_request::change::Request::WindowSetFrame(
                zeno_api::workspace_request::WindowSetFrame {
                    window: name.clone(),
                    x_points: *x,
                    y_points: *y,
                    width_points: *width,
                    height_points: *height,
                    display: display.clone(),
                },
            ),
            window: name.clone(),
        },
        What::Pane { doing } => pane(doing, environment, here)?,
        What::Canvas { doing } => canvas(doing, environment, here)?,
        What::Open { url } => {
            let valid = zeno_core::open_url::validate(url).map_err(Failure::Refused)?;
            send(request::Payload::OpenUrl(zeno_proto::OpenUrl { url: valid.url }))
        }
        What::Tab { doing } => tab(doing, environment, here, cli.window.as_deref())?,
        What::Focus { asking: true, .. } => send(request::Payload::FocusAsking(FocusAsking {})),
        What::Focus { back: true, .. } => {
            send(request::Payload::FocusHistory(FocusHistory { forward: false }))
        }
        What::Focus { forward: true, .. } => {
            send(request::Payload::FocusHistory(FocusHistory { forward: true }))
        }
        What::Focus { next_in_roster: true, .. } => {
            send(request::Payload::FocusRosterRelative(FocusRosterRelative {
                direction: "next".to_string(),
                ..FocusRosterRelative::default()
            }))
        }
        What::Focus { previous_in_roster: true, .. } => {
            send(request::Payload::FocusRosterRelative(FocusRosterRelative {
                direction: "previous".to_string(),
                ..FocusRosterRelative::default()
            }))
        }
        What::Focus { pane, next, previous, left, right, up, down, place, .. } => {
            // A direction and a place are answers on their own, so they are read before the
            // pane is - and clap has already refused any two of the three together.
            let stepped = chosen(&[
                (*next, "next"),
                (*previous, "previous"),
                (*left, "left"),
                (*right, "right"),
                (*up, "up"),
                (*down, "down"),
            ]);
            focus(pane.as_deref(), stepped, *place, environment)?
        }
        What::Zoom { panes, add, remove, off } => {
            use zeno_proto::ZoomMode;
            let (mode, pane_ids) = if *off {
                (ZoomMode::Clear, Vec::new())
            } else if !add.is_empty() {
                (ZoomMode::Add, add.clone())
            } else if !remove.is_empty() {
                (ZoomMode::Remove, remove.clone())
            } else if panes.len() > 1 {
                (ZoomMode::Set, panes.clone())
            } else {
                (ZoomMode::Toggle, Vec::new())
            };
            send(request::Payload::ZoomPane(ZoomPane {
                pane_id: if mode == ZoomMode::Toggle {
                    pane_ref(panes.first(), environment)
                } else {
                    String::new()
                },
                pane_ids,
                mode: mode.into(),
                ..ZoomPane::default()
            }))
        }
        What::Reload { all } => Asking::Reload {
            request: Box::new(Request::new(
                request::Payload::ReloadConfig(ReloadConfig::default()),
            )),
            all: *all,
        },
        What::Sidebar => send(request::Payload::ToggleSidebar(ToggleSidebar {})),
        What::Font { change } => send(request::Payload::AdjustFontSize(AdjustFontSize {
            change: change.wire().to_string(),
        })),
        What::Harness { verb } => installing(verb, here)?,
        What::Config { doing: WithConfig::Check { file } } => Asking::CheckConfig(
            file.as_deref().map(|file| local_path(file, here, "--file")).transpose()?,
        ),
        What::Docs { topic, schema } => Asking::Print(documentation(topic.as_deref(), *schema)?),
        What::Plugin { doing: WithPlugin::Set { pane, key: (plugin, key), value, unset } } => {
            let (set_json, unset) = match value {
                Some(value) => (HashMap::from([(key.clone(), as_json(value))]), Vec::new()),
                None if *unset => (HashMap::new(), vec![key.clone()]),
                None => unreachable!("clap requires a value or --unset"),
            };
            send(request::Payload::SetPanePluginSettings(SetPanePluginSettings {
                pane_id: pane_ref(pane.as_ref(), environment),
                plugin: plugin.clone(),
                set_json,
                unset,
                ..SetPanePluginSettings::default()
            }))
        }
        What::Lua {
            file,
            code,
            pane,
            daemon,
            here: on_own_daemon,
            timeout,
            watch,
            name,
            detached,
            ttl,
            until_pane_closed,
            no_ttl,
        } => Asking::Lua(LuaTask {
            code: match (code, file.as_deref()) {
                (Some(code), _) => LuaCode::Inline(code.clone()),
                (None, Some("-")) => LuaCode::Stdin,
                (None, Some(file)) => LuaCode::File(local_path(file, here, "zeno lua")?),
                (None, None) => unreachable!("clap requires -e or a file"),
            },
            pane: pane.clone(),
            daemon: daemon.clone(),
            here: *on_own_daemon,
            timeout_ms: *timeout,
            watch: watch.then(|| LuaWatch {
                name: name.clone(),
                detached: *detached,
                ttl_ms: *ttl,
                no_ttl: *no_ttl,
                until_pane_closed: until_pane_closed
                    .as_ref()
                    .map(|pane| (!pane.is_empty()).then(|| pane.clone())),
            }),
        }),
        What::Plugin { doing: WithPlugin::Reload { from_disk: false, all, .. } } => {
            Asking::Reload {
                request: Box::new(Request::new(request::Payload::ReloadConfig(ReloadConfig {
                    wait_for_plugins: true,
                    ..ReloadConfig::default()
                }))),
                all: *all,
            }
        }
        What::Plugin { doing } => Asking::Plugin(plugin_task(doing)),
        What::Pkg { doing } => Asking::Package(package_task(doing)),
        What::Theme { doing: WithTheme::List } => Asking::ListThemes,
        What::Action { doing } => Asking::Action(doing.clone()),
        What::Schedule { doing } => Asking::Schedule(doing.clone()),
        What::Telemetry { doing } => Asking::Telemetry(doing.clone()),
        What::PluginCommand(words) => Asking::PluginCommand(words.clone()),
        What::Completions { shell } => Asking::Print(completions(*shell, &[])),
    };

    let asking = match (&cli.window, &cli.what) {
        (None, _)
        | (
            Some(_),
            What::Tab { doing: WithTab::Move { .. } | WithTab::Reorder { .. } }
            | What::Window { doing: Some(AboutWindows::Close { .. }), .. },
        ) => asking,
        (Some(window), _) => for_window(asking, window)?,
    };
    Ok(Invocation { asking, json: cli.json, socket: cli.socket, no_window: cli.no_window })
}

fn forwarding(verb: &crate::forward::Command, environment: &BTreeMap<String, String>) -> Asking {
    match verb {
        crate::forward::Command::Open { pane, bare_pane, port } => Asking::OpenForward(Box::new(
            Request::new(request::Payload::OpenPanePort(zeno_proto::OpenPanePort {
                pane_id: pane_ref(pane.as_ref().or(bare_pane.as_ref()), environment),
                port: port.map(u32::from),
            })),
        )),
        _ => Asking::Forward(verb.clone()),
    }
}

fn canvas(
    doing: &WithCanvas,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
) -> Result<Asking, Failure> {
    use zeno_proto::CanvasStep;
    use zeno_proto::open_canvas::{Beside, NewTab, Placement};
    let (from, payload) = match doing {
        WithCanvas::Open { document, placement, focus, no_sidebar } => {
            let (from, document) = document.read_from(here)?;
            let proto_placement = if placement.tab {
                if placement.pane.is_some() && placement.daemon.is_some() {
                    return Err(Failure::Refused(
                        "canvas open --tab takes either --pane or --daemon".into(),
                    ));
                }
                let (pane_id, daemon_id) = pane_and_machine(
                    placement.pane.as_ref(),
                    placement.daemon.as_ref(),
                    environment,
                );
                Placement::NewTab(NewTab { pane_id, daemon_id })
            } else {
                let (pane_id, daemon_id, new_pane_daemon_id) =
                    split_target(placement.pane.as_ref(), placement.daemon.as_ref(), environment);
                let side = placement.side().unwrap_or("right");
                Placement::Beside(Beside {
                    pane_id,
                    daemon_id,
                    new_pane_daemon_id,
                    side: side.to_string(),
                    ratio: 0.5,
                })
            };
            (
                from,
                request::Payload::OpenCanvas(OpenCanvas {
                    placement: Some(proto_placement),
                    document: Some(document),
                    take_focus: *focus,
                    show_in_sidebar: no_sidebar.then_some(false),
                    hidden: placement.hidden,
                    floating: placement.floating.then_some(zeno_proto::CenteredFloat {}),
                    ..OpenCanvas::default()
                }),
            )
        }
        WithCanvas::Write { document, pane } => {
            let (from, document) = document.read_from(here)?;
            (
                from,
                request::Payload::WriteCanvas(WriteCanvas {
                    pane_id: pane.clone().unwrap_or_default(),
                    document: Some(document),
                    ..WriteCanvas::default()
                }),
            )
        }
        WithCanvas::Emit { event, data, pane } => {
            zeno_core::canvas::validate_event(event, data)
                .map_err(|why| Failure::Refused(why.into()))?;
            return Ok(send(request::Payload::EmitCanvas(zeno_proto::EmitCanvas {
                pane_id: pane.clone().unwrap_or_default(),
                name: event.clone(),
                data_json: data.clone(),
                ..zeno_proto::EmitCanvas::default()
            })));
        }
        WithCanvas::Read { pane, bare_pane, output } => {
            let output =
                output.as_ref().map(|path| local_path(path, here, "--output")).transpose()?;
            let payload = request::Payload::ReadCanvas(ReadCanvas {
                pane_id: pane.as_ref().or(bare_pane.as_ref()).cloned().unwrap_or_default(),
                ..ReadCanvas::default()
            });
            return Ok(Asking::ReadCanvas { request: Box::new(Request::new(payload)), output });
        }
        WithCanvas::Scroll { pane, to, by } => {
            return scroll_canvas(pane.as_deref(), to.as_deref(), *by);
        }
        WithCanvas::Screenshot { pane, bare_pane, out, full_page } => {
            let out = local_path(out, here, "--out")?;
            let payload = request::Payload::ScreenshotCanvas(zeno_proto::ScreenshotCanvas {
                pane_id: pane.as_ref().or(bare_pane.as_ref()).cloned().unwrap_or_default(),
                full_page: *full_page,
                ..zeno_proto::ScreenshotCanvas::default()
            });
            return Ok(Asking::ScreenshotCanvas { request: Box::new(Request::new(payload)), out });
        }
        WithCanvas::Reload { pane } => return Ok(step_canvas(pane.as_deref(), CanvasStep::Reload)),
        WithCanvas::Back { pane } => return Ok(step_canvas(pane.as_deref(), CanvasStep::Back)),
        WithCanvas::Forward { pane } => {
            return Ok(step_canvas(pane.as_deref(), CanvasStep::Forward));
        }
    };
    let request = Box::new(Request::new(payload));
    Ok(match from {
        Some(from) => Asking::CanvasFrom { request, from },
        None => Asking::Send(request),
    })
}

fn step_canvas(pane: Option<&str>, step: zeno_proto::CanvasStep) -> Asking {
    send(request::Payload::CanvasNavigate(zeno_proto::CanvasNavigate {
        pane_id: pane.unwrap_or_default().to_string(),
        step: step.into(),
        ..zeno_proto::CanvasNavigate::default()
    }))
}

fn scroll_canvas(
    pane: Option<&str>,
    to: Option<&str>,
    by_pages: Option<f64>,
) -> Result<Asking, Failure> {
    let to = to.unwrap_or_default();
    zeno_core::canvas::CanvasScroll::parse(to, by_pages).map_err(Failure::Refused)?;
    Ok(send(request::Payload::ScrollCanvas(zeno_proto::ScrollCanvas {
        pane_id: pane.unwrap_or_default().to_string(),
        to: to.to_string(),
        by_pages,
        ..zeno_proto::ScrollCanvas::default()
    })))
}

/// Where `zeno focus` puts the keyboard: a step, a place, or a pane, in that order.
fn focus(
    pane: Option<&str>,
    stepped: Option<&'static str>,
    place: Option<u32>,
    environment: &BTreeMap<String, String>,
) -> Result<Asking, Failure> {
    Ok(if let Some(step) = stepped {
        send(request::Payload::FocusRelative(FocusRelative { direction: step.to_string() }))
    } else if let Some(place) = place {
        send(request::Payload::FocusPaneAt(FocusPaneAt { place }))
    } else {
        // The only command where an empty pane is not an answer: everywhere else the
        // core reads it as "the pane the keyboard is on", and asking to focus the
        // focused pane is not something to ask for. So it is refused here, where the
        // reason is known.
        let named =
            pane.map(str::to_string).or_else(|| running_in(environment)).ok_or_else(|| {
                Failure::Refused(format!(
                    "`zeno focus` needs a pane, a direction or a place, and ${} is not \
                     set - so this is not running inside a pane Zeno made. Name one: \
                     `zeno focus p1w3r07bsd`, or say `--next`. `zeno window` lists \
                     them.",
                    environment::PANE_NAME
                ))
            })?;
        send(request::Payload::FocusPane(FocusPane { pane_id: named, ..FocusPane::default() }))
    })
}

/// The window `window close` closes: the one it names, which `--window` may name instead. Two
/// different names are refused rather than one picked, since either could be the one meant.
fn closing(name: Option<&str>, window: Option<&str>) -> Result<Option<String>, Failure> {
    match (name, window) {
        (Some(name), Some(window)) if name != window => Err(Failure::Refused(format!(
            "`zeno window close {name}` and --window {window} name two windows, so nothing \
             was closed. Name one."
        ))),
        (name, window) => Ok(name.or(window).map(str::to_string)),
    }
}

fn workspace_verb_for_window(
    name: &'static str,
    verb: &mut zeno_api::workspace_request::change::Request,
    window: &str,
) -> Option<&'static str> {
    if let zeno_api::workspace_request::change::Request::PaneMove(moved) = verb
        && moved.floating == Some(true)
    {
        moved.window.get_or_insert_with(|| window.to_string());
        return Some(name);
    }
    None
}

impl Asking {
    /// Whether it asks a daemon about a pane of a type, or for one, so that with `--socket` it asks
    /// that Zeno's.
    pub(crate) fn asks_a_pane_type(&self) -> bool {
        matches!(
            self,
            Asking::PaneType(_) | Asking::RestartPaneType { .. } | Asking::WorkspaceNewPane { .. }
        )
    }

    /// Whether it asks a daemon without first finding its window, so that an environment naming two
    /// Zenos has to be looked for.
    pub(crate) fn may_pass_its_window_by(&self) -> bool {
        if matches!(self, Asking::Plugin(PluginTask::Check(_) | PluginTask::Test { .. })) {
            return false;
        }
        self.asks_a_pane_type()
            || (self.chosen_without_a_window().is_none()
                && matches!(
                    self,
                    Asking::Action(_)
                        | Asking::ChangeWindow { .. }
                        | Asking::CloseWindow(_)
                        | Asking::Lua(_)
                        | Asking::MakeWindow(_)
                        | Asking::Plugin(_)
                        | Asking::ReopenWindow(_)
                        | Asking::Schedule(_)
                        | Asking::WorkspaceVerb { .. }
                ))
    }

    /// The command and the variable that says which Zeno it acts on, for one that acts on a daemon
    /// or a home without asking a window. `--socket` would otherwise be ignored, and the command
    /// carried out on the Zeno this runs in.
    pub(crate) fn chosen_without_a_window(&self) -> Option<(&'static str, &'static str)> {
        let command = match self {
            Asking::Package(_) => return Some(("`zeno pkg`", "ZENO_HOME")),
            Asking::ListThemes => return Some(("`zeno theme list`", "ZENO_HOME")),
            Asking::CheckConfig(_) => return Some(("`zeno config check`", "ZENO_HOME")),
            Asking::CheckManifest(_) => return Some(("`zeno harness check`", "ZENO_HOME")),
            Asking::Install { .. } => return Some(("`zeno harness install`", "ZENO_HOME")),
            Asking::RefreshAdapter { .. } => return Some(("`zeno harness refresh`", "ZENO_HOME")),
            Asking::Ui(_) => "`zeno ui`",
            // It sends the plugins of a home to a daemon, so either alone would mix two Zenos.
            Asking::Plugin(PluginTask::Reload { .. }) => {
                return Some((
                    "`zeno plugin reload --from-disk`",
                    "ZENO_HOME and ZENO_DAEMON_SOCKET together",
                ));
            }
            Asking::Telemetry(TelemetryTask::Sync) => return None,
            Asking::PluginCommand(_) => "a plugin's command",
            Asking::Message(_) => "`zeno msg`",
            Asking::Events => "`zeno events`",
            Asking::Forward(_) => "`zeno forward`",
            Asking::Links(_) => "`zeno daemons reconnect`",
            Asking::Copy { .. } => "`zeno cp`",
            Asking::ReorderTab(_) => "`zeno tab reorder`",
            Asking::Lua(task) if task.here => "`zeno lua --here`",
            Asking::ListHarnesses => "`zeno harness list`",
            Asking::Telemetry(_) => "`zeno telemetry`",
            _ => return None,
        };
        Some((command, "ZENO_DAEMON_SOCKET"))
    }
}

/// The request, for one window by name.
///
/// Refused for a command that is not about one window - listing them, opening one, a message for
/// the daemon - rather than ignored: a flag that silently does nothing is one nobody finds out
/// did nothing.
fn for_window(asking: Asking, window: &str) -> Result<Asking, Failure> {
    // What each refusal says instead is what the command does without the flag. Reopening the
    // window is offered only where that is the command: open or closed, reopening it would not
    // make any of the others take --window.
    let instead = match asking {
        Asking::Send(request) => return Ok(Asking::Send(Box::new(request.for_window(window)))),
        Asking::WorkspaceVerb { name, mut verb, .. } => {
            if let Some(placed) = workspace_verb_for_window(name, verb.as_mut(), window) {
                return Ok(Asking::WorkspaceVerb {
                    name: placed,
                    verb,
                    window: window.to_string(),
                });
            }
            "this command acts on the pane where it already floats".to_string()
        }
        Asking::WorkspaceNewPane { mut request, focus, from_pane, explicit_pane } => {
            request.window = Some(window.to_string());
            return Ok(Asking::WorkspaceNewPane { request, focus, from_pane, explicit_pane });
        }
        Asking::ReorderTab(mut change) => {
            change.window = Some(window.to_string());
            return Ok(Asking::ReorderTab(change));
        }
        Asking::Reload { request, all } => {
            return Ok(Asking::Reload { request: Box::new(request.for_window(window)), all });
        }
        Asking::SendFrom { request, from } => {
            return Ok(Asking::SendFrom { request: Box::new(request.for_window(window)), from });
        }
        Asking::CanvasFrom { request, from } => {
            return Ok(Asking::CanvasFrom { request: Box::new(request.for_window(window)), from });
        }
        Asking::ReadCanvas { request, output } => {
            return Ok(Asking::ReadCanvas {
                request: Box::new(request.for_window(window)),
                output,
            });
        }
        Asking::ScreenshotCanvas { request, out } => {
            return Ok(Asking::ScreenshotCanvas {
                request: Box::new(request.for_window(window)),
                out,
            });
        }
        Asking::ScreenshotWindow { request, out } => {
            return Ok(Asking::ScreenshotWindow {
                request: Box::new(request.for_window(window)),
                out,
            });
        }
        Asking::OpenForward(request) => {
            return Ok(Asking::OpenForward(Box::new(request.for_window(window))));
        }
        Asking::Watch { request, timeout } => {
            return Ok(Asking::Watch { request: Box::new(request.for_window(window)), timeout });
        }
        Asking::Capture { request, output } => {
            return Ok(Asking::Capture { request: Box::new(request.for_window(window)), output });
        }
        Asking::Detect { request: Some(request), manifest, screen } => {
            return Ok(Asking::Detect {
                request: Some(Box::new(request.for_window(window))),
                manifest,
                screen,
            });
        }
        Asking::Detect { request: None, .. } => {
            "`zeno pane detect --screen` reads a saved screen and asks no window".to_string()
        }
        Asking::WatchLayout { watch, read } => {
            return Ok(Asking::WatchLayout {
                watch: Box::new(watch.for_window(window)),
                read: Box::new(read.for_window(window)),
            });
        }
        other => for_window_refusal(&other, window),
    };
    Err(Failure::Refused(format!(
        "--window {window} names the window a command is about, so nothing was done: {instead}."
    )))
}

fn for_window_refusal(asking: &Asking, window: &str) -> String {
    match asking {
        Asking::ReopenWindow(_) => format!(
            "`zeno window reopen` takes the window as its argument: `zeno window reopen \
             {window}`"
        ),
        Asking::Message(_) => {
            "`zeno msg` reaches an agent by its pane on every machine, whichever window shows it"
                .to_string()
        }
        Asking::Events => {
            "`zeno events` reads this machine's daemon API directly rather than a window"
                .to_string()
        }
        Asking::Survey { .. } => "`zeno window list` lists every window".to_string(),
        Asking::MakeWindow(_) => {
            "`zeno window new` opens a window rather than acting in one".to_string()
        }
        Asking::ListHarnesses => {
            "`zeno harness list` asks the daemon this pane runs on, whichever window shows it"
                .to_string()
        }
        _ => "this command is not about a window".to_string(),
    }
}

#[expect(clippy::too_many_lines, reason = "one arm per pane verb, each a request")]
fn pane(
    doing: &Doing,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
) -> Result<Asking, Failure> {
    Ok(match doing {
        Doing::New(NewArgs {
            placement,
            cwd,
            run,
            name,
            focus,
            quiet,
            no_sidebar,
            helper,
            helper_of,
            shown,
            notify,
            prompt,
            prompt_file,
            scope,
            rect,
            minimized,
            pane_type,
            type_args,
        }) => {
            if pane_type.as_deref().is_some_and(str::is_empty) {
                return Err(usage_missing(EMPTY_TYPE));
            }
            let args_json = match type_args.as_slice() {
                [] => String::new(),
                [word, ..] if pane_type.is_none() => return Err(unexpected_word_after_new(word)),
                given => serde_json::Value::Object(
                    crate::plugins::values_by_name(given).map_err(Failure::Refused)?,
                )
                .to_string(),
            };
            if prompt.as_deref().is_some_and(|prompt| prompt.trim().is_empty()) {
                return Err(usage_missing(EMPTY_PROMPT));
            }
            if scope.is_some() || rect.is_some() || *minimized {
                if prompt.is_some() || prompt_file.is_some() {
                    return Err(Failure::Refused(
                        "--prompt is not supported with --scope, --rect, or --minimized".into(),
                    ));
                }
                let bounds = rect.as_ref().map(|r| zeno_api::workspace_snapshot::Bounds {
                    x_fraction: r[0],
                    y_fraction: r[1],
                    width_fraction: r[2],
                    height_fraction: r[3],
                });
                let explicit_pane = placement.pane.is_some();
                let from_pane = placement.pane.clone().or_else(|| running_in(environment));
                return Ok(Asking::WorkspaceNewPane {
                    request: Box::new(zeno_api::NewPane {
                        operation: String::new(),
                        machine: placement.daemon.clone().unwrap_or_default(),
                        run: run.clone().unwrap_or_default(),
                        directory: directory(cwd.as_ref(), placement.daemon.as_ref(), here)?,
                        name: name.clone().unwrap_or_default(),
                        helper_of: String::new(),
                        hidden: false,
                        quiet: (*quiet).then_some(true),
                        show_in_sidebar: no_sidebar.then_some(false),
                        env: BTreeMap::new(),
                        tab: None,
                        window: None,
                        split: None,
                        floating: Some(true),
                        scope: scope.clone(),
                        rect: bounds,
                        minimized: (*minimized).then_some(true),
                        r#type: pane_type.clone(),
                        args_json,
                        ..Default::default()
                    }),
                    focus: *focus,
                    from_pane,
                    explicit_pane,
                });
            }
            let side = placement.side().unwrap_or("right");
            let parent = parent(*helper, helper_of.as_ref(), environment)?;
            // A helper is hidden unless it is shown, and then refuses what `--hidden` refuses.
            if parent.is_some() && !*shown && (*focus || placement.side().is_some()) {
                return Err(Failure::Refused(HIDDEN_HELPER_PLACED.to_string()));
            }
            let hidden = placement.hidden || (parent.is_some() && !*shown);
            let quiet = *quiet || (parent.is_some() && !*notify);
            // A helper starts from its parent, beside it when shown and in its directory when not.
            let pane = placement.pane.as_ref().or(helper_of.as_ref());
            let (pane_id, daemon_id, new_pane_daemon_id) =
                split_target(pane, placement.daemon.as_ref(), environment);
            let from = match prompt_file.as_deref() {
                Some("-") => Some(TextSource::Stdin),
                Some(named) => {
                    Some(TextSource::File(settled(&local_path(named, here, "--prompt-file")?)))
                }
                None => None,
            };
            let request = Box::new(Request::new(request::Payload::SplitPane(SplitPane {
                pane_id,
                daemon_id,
                new_pane_daemon_id,
                side: side.to_string(),
                cwd: directory(cwd.as_ref(), placement.daemon.as_ref(), here)?,
                relative_cwd: cwd
                    .as_ref()
                    .filter(|cwd| !Path::new(cwd).is_absolute())
                    .cloned()
                    .unwrap_or_default(),
                run: run.clone().unwrap_or_default(),
                name: name.clone().unwrap_or_default(),
                take_focus: *focus,
                show_in_sidebar: no_sidebar.then_some(false),
                quiet,
                hidden,
                floating: placement.floating.then_some(zeno_proto::CenteredFloat {}),
                new_tab: placement.tab,
                parent: parent.unwrap_or_default(),
                prompt: prompt.clone().unwrap_or_default(),
                r#type: pane_type.clone().unwrap_or_default(),
                args_json,
                ..SplitPane::default()
            })));
            match from {
                Some(from) => Asking::SendFrom { request, from },
                None => Asking::Send(request),
            }
        }
        Doing::Float { pane, minimize, restore, raise, lower, bounds, scope, .. } => {
            use zeno_proto::set_floating_pane::Change;
            if let Some(scope) = scope {
                let rect = bounds.as_ref().map(|b| zeno_api::workspace_snapshot::Bounds {
                    x_fraction: b[0],
                    y_fraction: b[1],
                    width_fraction: b[2],
                    height_fraction: b[3],
                });
                return Ok(Asking::WorkspaceVerb {
                    name: "pane.move",
                    verb: Box::new(zeno_api::workspace_request::change::Request::PaneMove(
                        zeno_api::workspace_request::PaneMove {
                            pane: pane_ref(pane.as_ref(), environment),
                            tab: None,
                            window: None,
                            split: None,
                            floating: Some(true),
                            scope: Some(scope.clone()),
                            rect,
                            minimized: None,
                            ..Default::default()
                        },
                    )),
                    window: String::new(),
                });
            }
            let change = if *minimize {
                Change::Minimized(true)
            } else if *restore {
                Change::Minimized(false)
            } else if *raise {
                Change::StackPosition(zeno_proto::StackPosition::Front.into())
            } else if *lower {
                Change::StackPosition(zeno_proto::StackPosition::Back.into())
            } else if let Some(bounds) = bounds {
                Change::Bounds(zeno_proto::FloatingBounds {
                    x_fraction: bounds[0],
                    y_fraction: bounds[1],
                    width_fraction: bounds[2],
                    height_fraction: bounds[3],
                })
            } else {
                Change::Float(zeno_proto::CenteredFloat {})
            };
            send(request::Payload::SetFloatingPane(zeno_proto::SetFloatingPane {
                pane_id: pane_ref(pane.as_ref(), environment),
                change: Some(change),
                ..Default::default()
            }))
        }
        Doing::Tile { pane, .. } => {
            use zeno_proto::set_floating_pane::{Change, Tile};
            send(request::Payload::SetFloatingPane(zeno_proto::SetFloatingPane {
                pane_id: pane_ref(pane.as_ref(), environment),
                change: Some(Change::Tile(Tile {})),
                ..Default::default()
            }))
        }
        Doing::SetRect { pane, x, y, width, height, .. } => Asking::WorkspaceVerb {
            name: "pane.set_rect",
            verb: Box::new(zeno_api::workspace_request::change::Request::PaneSetRect(
                zeno_api::workspace_request::PaneSetRect {
                    pane: pane_ref(pane.as_ref(), environment),
                    rect: Some(zeno_api::workspace_snapshot::Bounds {
                        x_fraction: *x,
                        y_fraction: *y,
                        width_fraction: *width,
                        height_fraction: *height,
                    }),
                },
            )),
            window: String::new(),
        },
        Doing::Hide { helpers_of: Some(parent), .. } => {
            send(request::Payload::HideHelpers(HideHelpers {
                pane_id: parent.clone(),
                ..HideHelpers::default()
            }))
        }
        Doing::Hide { pane, helpers_of: None, .. } => send(request::Payload::HidePane(HidePane {
            pane_id: pane_ref(pane.as_ref(), environment),
            ..HidePane::default()
        })),
        Doing::Show { helpers_of: Some(parent), focus, .. } => {
            send(request::Payload::ShowHelpers(ShowHelpers {
                pane_id: parent.clone(),
                take_focus: *focus,
                ..ShowHelpers::default()
            }))
        }
        Doing::Show { pane, focus, helpers_of: None, .. } => {
            send(request::Payload::ShowPane(ShowPane {
                pane_id: pane.clone().unwrap_or_default(),
                take_focus: *focus,
                ..ShowPane::default()
            }))
        }
        Doing::Adopt { pane, helpers_of, parent, .. } => {
            let parent = parent.clone().or_else(|| running_in(environment)).ok_or_else(|| {
                Failure::Refused(
                    "this is not running in a pane, so there is no pane to hand the helpers to, \
                     and nothing was handed over. --parent names it."
                        .to_string(),
                )
            })?;
            send(request::Payload::AdoptHelpers(AdoptHelpers {
                pane_id: pane.clone().unwrap_or_default(),
                helpers_of: helpers_of.clone().unwrap_or_default(),
                parent,
            }))
        }
        Doing::Compaction {
            pane,
            nudge_at,
            nudge_at_tokens,
            no_nudge,
            compact_at,
            compact_at_tokens,
            no_compact,
            clear,
            ..
        } => {
            let pane_id = pane_ref(pane.as_ref(), environment);
            let threshold = |given: Option<u64>, off: bool| match (given, off) {
                (Some(given), _) => Some(given.to_string()),
                (None, true) => Some("\"none\"".to_string()),
                (None, false) => None,
            };
            let keys = [
                ("compact_at", threshold(compact_at.map(u64::from), *no_compact)),
                ("nudge_at", threshold(nudge_at.map(u64::from), *no_nudge)),
                ("compact_at_tokens", threshold(*compact_at_tokens, *no_compact)),
                ("nudge_at_tokens", threshold(*nudge_at_tokens, *no_nudge)),
            ];
            let unset: Vec<String> = if *clear {
                keys.iter().map(|(key, _)| (*key).to_string()).collect()
            } else {
                Vec::new()
            };
            let set_json: HashMap<String, String> =
                keys.into_iter().filter_map(|(key, json)| Some((key.to_string(), json?))).collect();
            if set_json.is_empty() && unset.is_empty() {
                send(request::Payload::PaneCompaction(PaneCompaction {
                    pane_id,
                    ..PaneCompaction::default()
                }))
            } else {
                send(request::Payload::SetPanePluginSettings(SetPanePluginSettings {
                    pane_id,
                    plugin: "compaction".to_string(),
                    set_json,
                    unset,
                    ..SetPanePluginSettings::default()
                }))
            }
        }
        Doing::Quiet { pane, off, .. } => send(request::Payload::QuietPane(QuietPane {
            pane_id: pane_ref(pane.as_ref(), environment),
            quiet: Some(!*off),
            ..QuietPane::default()
        })),
        Doing::Rename { pane, args } => {
            let (target, words) = if let Some(pane) = pane {
                (Some(pane.clone()), args.as_slice())
            } else if args.len() >= 2 {
                (Some(usage_reference(&args[0])?), &args[1..])
            } else {
                let meant = if running_in(environment).is_some() {
                    "the pane this runs in"
                } else {
                    "the pane the keyboard is on"
                };
                target_in_name(
                    Renamed { verb: "pane", flag: "--pane", noun: "a pane's id" },
                    meant,
                    args,
                )?;
                (None, args.as_slice())
            };
            send(request::Payload::RenamePane(RenamePane {
                pane_id: pane_ref(target.as_ref(), environment),
                name: words.join(" "),
                ..RenamePane::default()
            }))
        }
        Doing::Color { pane, first, second } => {
            let (target, color) = match second {
                Some(color) => (Some(usage_reference(first)?), color.clone()),
                None => (pane.clone(), usage_color(first)?),
            };
            send(request::Payload::SetPaneColor(SetPaneColor {
                pane_id: pane_ref(target.as_ref(), environment),
                color,
                ..SetPaneColor::default()
            }))
        }
        Doing::Compact { pane, args, then, guards } => {
            compact(pane.as_ref(), args, then.as_deref(), guards.wire(), environment)?
        }
        Doing::Clear { pane, then, guards, .. } => send(request::Payload::ClearAgent(ClearAgent {
            pane_id: pane_ref(pane.as_ref(), environment),
            then: then.clone().unwrap_or_default(),
            guards: guards.wire(),
            ..ClearAgent::default()
        })),
        Doing::Unread { pane, .. } => send(request::Payload::MarkUnread(MarkUnread {
            pane_id: pane_ref(pane.as_ref(), environment),
            ..MarkUnread::default()
        })),
        Doing::Seen { pane, .. } => send(request::Payload::MarkSeen(MarkSeen {
            pane_id: pane_ref(pane.as_ref(), environment),
            ..MarkSeen::default()
        })),
        Doing::RestartType { pane, start_over, .. } => Asking::RestartPaneType {
            pane: pane_ref(pane.as_ref(), environment),
            start_over: *start_over,
        },
        Doing::Restart { pane, env, .. } => send(request::Payload::RestartAgent(RestartAgent {
            pane_id: pane_ref(pane.as_ref(), environment),
            env: env.iter().cloned().collect(),
            ..RestartAgent::default()
        })),
        Doing::Send(SendArgs {
            pane,
            self_pane,
            keys,
            enter,
            confirm,
            append,
            force,
            file,
            when_idle,
            args,
        }) => {
            check_sent_keys(keys).map_err(Failure::Refused)?;
            // None is the pane this runs in, which only --self asks for.
            let (target, text): (Option<String>, &[String]) =
                match (pane, *self_pane, args.as_slice()) {
                    (Some(pane), _, text) => (Some(pane.clone()), text),
                    (None, true, text) => (None, text),
                    (None, false, [named, text @ ..]) => (Some(usage_reference(named)?), text),
                    (None, false, []) => return Err(usage_missing(SEND_NAMES_NO_PANE)),
                };
            if file.is_some() && !text.is_empty() {
                return Err(usage_conflict(
                    "the argument '--file <PATH>' cannot be used with positional text",
                ));
            }
            if file.is_none() && text.is_empty() && keys.is_empty() && !*enter {
                return Err(usage_missing(SEND_HAS_NOTHING));
            }
            if *when_idle && file.is_none() && text.join(" ").trim().is_empty() {
                return Err(usage_missing(EMPTY_PROMPT));
            }
            // Only a hyphen standing alone reads stdin. One inside a sentence is text, so
            // `zeno pane send --pane p1 a - b` still means what it says.
            let from = match file {
                Some(named) => Some(TextSource::File(file_to_read(named, here)?)),
                None if text == ["-"] => Some(TextSource::Stdin),
                None => None,
            };
            let request = Box::new(Request::new(request::Payload::SendToPane(SendToPane {
                pane_id: pane_ref(target.as_ref(), environment),
                text: if from.is_some() { String::new() } else { text.join(" ") },
                enter: *enter,
                confirm: *confirm,
                keys: keys.clone(),
                append: *append,
                when_idle: *when_idle,
                force: *force,
                ..SendToPane::default()
            })));
            match from {
                Some(from) => Asking::SendFrom { request, from },
                None => Asking::Send(request),
            }
        }
        Doing::Wait { pane, until, context, timeout, .. } => wait(pane, until, *context, *timeout),
        Doing::Read { pane, find: Some(text), .. } => {
            send(request::Payload::FindPane(zeno_proto::FindPane {
                pane_id: pane_ref(pane.as_ref(), environment),
                text: text.clone(),
                ..zeno_proto::FindPane::default()
            }))
        }
        Doing::Read { pane, rows, turn, .. } => send(request::Payload::ReadPane(ReadPane {
            pane_id: pane_ref(pane.as_ref(), environment),
            // Zero is what the window reads as "as far as you will go", and it is also what
            // proto3 sends for an absent number - so omitting `--rows` and asking for
            // everything are the same request.
            rows: rows.unwrap_or_default(),
            turn: *turn,
            ..ReadPane::default()
        })),
        Doing::ByType(verb) => {
            Asking::PaneType(verb.clone().task().map_err(|misuse| misused(verb.name(), misuse))?)
        }
        Doing::Detect { pane, manifest, screen, .. } => {
            let manifest =
                manifest.as_ref().map(|path| local_path(path, here, "--manifest")).transpose()?;
            let screen =
                screen.as_ref().map(|path| local_path(path, here, "--screen")).transpose()?;
            let request = screen.is_none().then(|| {
                Box::new(Request::new(request::Payload::CapturePane(CapturePane {
                    pane_id: pane_ref(pane.as_ref(), environment),
                    ..CapturePane::default()
                })))
            });
            Asking::Detect { request, manifest, screen }
        }
        Doing::Capture { pane, first, second } => {
            let (target, file) = match second {
                Some(file) => (Some(first.clone()), file.as_str()),
                None => (pane.clone(), first.as_str()),
            };
            let output = (file != "-").then(|| local_path(file, here, "FILE")).transpose()?;
            let payload = request::Payload::CapturePane(CapturePane {
                pane_id: pane_ref(target.as_ref(), environment),
                ..CapturePane::default()
            });
            Asking::Capture { request: Box::new(Request::new(payload)), output }
        }
        Doing::Reattach { pane, .. } => send(request::Payload::ReattachPane(ReattachPane {
            pane_id: pane_ref(pane.as_ref(), environment),
            ..ReattachPane::default()
        })),
        Doing::Reopen { list: true, .. } => {
            send(request::Payload::ReadClosedPanes(ReadClosedPanes::default()))
        }
        Doing::Reopen { pane, focus, list: false, .. } => {
            send(request::Payload::ReopenPane(ReopenPane {
                pane: pane.clone().unwrap_or_default(),
                take_focus: *focus,
            }))
        }
        Doing::Close { pane, after_turn, .. } => {
            let close =
                ClosePane { pane_id: pane_ref(pane.as_ref(), environment), ..Default::default() };
            send(if *after_turn {
                request::Payload::CloseAfterTurn(close)
            } else {
                request::Payload::ClosePane(close)
            })
        }
        Doing::Remove { pane, .. } => send(request::Payload::RemoveFromTab(RemoveFromTab {
            pane_id: pane.clone().unwrap_or_default(),
            ..RemoveFromTab::default()
        })),
        Doing::Move(MoveArgs {
            pane,
            onto,
            tab,
            new_tab,
            name,
            left,
            right,
            up,
            down,
            floating,
            tiled,
            scope,
            rect,
            minimized,
            restore,
            ..
        }) => {
            if *floating || *tiled || scope.is_some() || rect.is_some() || *minimized || *restore {
                let floating_opt = if *floating {
                    Some(true)
                } else if *tiled {
                    Some(false)
                } else {
                    None
                };
                let minimized_opt = if *minimized {
                    Some(true)
                } else if *restore {
                    Some(false)
                } else {
                    None
                };
                let bounds = rect.as_ref().map(|r| zeno_api::workspace_snapshot::Bounds {
                    x_fraction: r[0],
                    y_fraction: r[1],
                    width_fraction: r[2],
                    height_fraction: r[3],
                });
                let split = chosen_side([*left, *right, *up, *down]).map(str::to_string);
                return Ok(Asking::WorkspaceVerb {
                    name: "pane.move",
                    verb: Box::new(zeno_api::workspace_request::change::Request::PaneMove(
                        zeno_api::workspace_request::PaneMove {
                            pane: pane_ref(pane.as_ref(), environment),
                            tab: tab.clone(),
                            window: None,
                            split,
                            floating: floating_opt,
                            scope: scope.clone(),
                            rect: bounds,
                            minimized: minimized_opt,
                            ..Default::default()
                        },
                    )),
                    window: String::new(),
                });
            }
            send(request::Payload::ArrangePane(ArrangePane {
                pane_id: pane_ref(pane.as_ref(), environment),
                onto_pane_id: onto.clone().unwrap_or_default(),
                tab_id: tab.clone().unwrap_or_default(),
                new_tab: *new_tab,
                tab_name: name.clone().unwrap_or_default(),
                // No side is the older move rather than a default one: the two panes trade
                // places in one tab, and in another the pane lands after the one named.
                side: chosen_side([*left, *right, *up, *down]).unwrap_or_default().to_string(),
                ..ArrangePane::default()
            }))
        }
        Doing::Resize(ResizeArgs {
            left,
            right,
            up,
            down,
            equalize,
            row,
            column,
            pane,
            by,
            ..
        }) => {
            let pane_id = pane_ref(pane.as_ref(), environment);
            if *equalize {
                return Ok(send(request::Payload::EqualizePanes(EqualizePanes {
                    pane_id,
                    // Empty is the whole tab, which is what the schema reads it as, so a caller
                    // that narrowed nothing sends nothing. clap holds the two narrower scopes in
                    // one group, so at most one is true.
                    scope: chosen(&[(*row, "row"), (*column, "column")])
                        .unwrap_or_default()
                        .to_string(),
                    ..EqualizePanes::default()
                })));
            }
            // The `towards` group is required and `--equalize` is in it and handled above, so
            // exactly one of the four is true here - which is why this refuses rather than
            // falling back on a side. A default would be a real answer to a question nobody
            // asked, and the day somebody edits that group it would resize a pane rightwards
            // and report success. Unlike `pane new`, where right *is* what a split with no side
            // means.
            let direction =
                chosen(&[(*left, "left"), (*right, "right"), (*up, "up"), (*down, "down")])
                    .ok_or_else(|| {
                        Failure::Refused(
                            "`zeno pane resize` reached the request with no direction and no \
                     `--equalize`, and nothing was asked of the window. clap refuses that \
                     command line before this is reached, so this is a bug in zeno's own \
                     argument definition rather than in what you typed - the `towards` group in \
                     args.rs no longer holds all four sides."
                                .to_string(),
                        )
                    })?;
            send(request::Payload::ResizePane(ResizePane {
                pane_id,
                direction: direction.to_string(),
                // Zero is what the schema reads as "the window's own step", and it is also
                // what proto3 sends for an absent float - so omitting `--by` and asking for
                // nothing are the same request, which is the answer both callers want.
                amount: by.unwrap_or_default(),
                // The four measurements stay at zero. They belong to a live surface, and a
                // caller with no surface gets the daemon's own step rather than a distance
                // guessed from a font nobody here knows.
                ..ResizePane::default()
            }))
        }
    })
}

/// A `pane compact`, about the pane named or the one this runs in.
fn compact(
    pane: Option<&String>,
    args: &[String],
    then: Option<&str>,
    guards: Option<CompactionGuards>,
    environment: &BTreeMap<String, String>,
) -> Result<Asking, Failure> {
    let (target, focus_text) = if let Some(pane) = pane {
        (Some(pane.clone()), args.join(" "))
    } else if args.len() >= 2 {
        (Some(usage_reference(&args[0])?), args[1..].join(" "))
    } else {
        (None, args.first().cloned().unwrap_or_default())
    };
    Ok(send(request::Payload::CompactPane(CompactPane {
        pane_id: pane_ref(target.as_ref(), environment),
        focus: focus_text,
        then: then.unwrap_or_default().to_string(),
        guards,
        ..CompactPane::default()
    })))
}

/// A `pane wait`: a watch that ends when a named pane gets somewhere, or when the caller's
/// patience does.
fn wait(panes: &[String], until: &[Awaited], context: Option<u8>, timeout: Option<u64>) -> Asking {
    Asking::Watch {
        request: Box::new(Request::new(request::Payload::WatchPanes(WatchPanes {
            pane_ids: panes.to_vec(),
            until: until.iter().map(|state| state.wire().to_string()).collect(),
            layout: false,
            context_at_least: context.map(f32::from),
        }))),
        timeout: timeout.map(Duration::from_secs),
    }
}

/// No environment, unlike [`pane`] beside it.
///
/// A tab name is not in any pane's environment - nothing has to tell a tab which tab it is - so
/// there is nothing here to fall back to. `focus` demands one; `rename` leaves the field empty,
/// which the schema already reads as the tab the keyboard's pane is in.
fn tab(
    doing: &WithTab,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
    window: Option<&str>,
) -> Result<Asking, Failure> {
    Ok(match doing {
        WithTab::New { pane, daemon, cwd, run, name, focus } => {
            let (pane_id, daemon_id) =
                pane_and_machine(pane.as_ref(), daemon.as_ref(), environment);
            send(request::Payload::CreateTab(CreateTab {
                pane_id,
                daemon_id,
                cwd: directory(cwd.as_ref(), daemon.as_ref(), here)?,
                run: run.clone().unwrap_or_default(),
                name: name.clone().unwrap_or_default(),
                take_focus: *focus,
                ..CreateTab::default()
            }))
        }
        WithTab::Focus { tab, next, previous, .. } => {
            // A direction is an answer on its own; clap has already refused a name beside one,
            // and required one of the two when no name was given.
            if let Some(direction) = chosen(&[(*next, "next"), (*previous, "previous")]) {
                send(request::Payload::FocusTabRelative(FocusTabRelative {
                    direction: direction.to_string(),
                }))
            } else {
                send(request::Payload::FocusTab(FocusTab {
                    tab_id: tab.clone().unwrap_or_default(),
                    ..FocusTab::default()
                }))
            }
        }
        WithTab::Close { tab, .. } => send(request::Payload::CloseTab(CloseTab {
            tab_id: tab.clone().unwrap_or_default(),
            ..CloseTab::default()
        })),
        WithTab::Hide { tab, .. } => {
            send(request::Payload::HideTab(HideTab { tab_id: tab.clone().unwrap_or_default() }))
        }
        WithTab::Move { before: None, after: None, tab, .. } => {
            send(request::Payload::MoveTab(MoveTab {
                tab_id: tab.clone().unwrap_or_default(),
                window: window.unwrap_or_default().to_string(),
                ..MoveTab::default()
            }))
        }
        WithTab::Move { tab, before, after, .. } | WithTab::Reorder { tab, before, after, .. } => {
            if matches!(doing, WithTab::Move { .. }) && window.is_some() {
                return Err(usage_conflict("--before and --after move a tab within its window"));
            }
            let tab =
                tab.clone().ok_or_else(|| usage_missing("name the tab to move with --tab"))?;
            Asking::ReorderTab(Box::new(zeno_api::workspace_request::TabReorder {
                tab,
                window: window.map(str::to_string),
                before: before.clone(),
                after: after.clone(),
                index: None,
            }))
        }
        WithTab::Rename { tab, args } => {
            let (target, words) = if let Some(tab) = tab {
                (tab.clone(), args.as_slice())
            } else if args.len() >= 2 {
                (usage_reference(&args[0])?, &args[1..])
            } else {
                let renamed = Renamed { verb: "tab", flag: "--tab", noun: "a tab's name" };
                target_in_name(renamed, "the tab the window's keyboard is in", args)?;
                (String::new(), args.as_slice())
            };
            send(request::Payload::RenameTab(RenameTab {
                tab_id: target,
                name: words.join(" "),
                ..RenameTab::default()
            }))
        }
        WithTab::Color { tab, first, second } => {
            let (target, color) = match second {
                Some(color) => (usage_reference(first)?, color.clone()),
                None => (tab.clone().unwrap_or_default(), usage_color(first)?),
            };
            send(request::Payload::SetTabColor(SetTabColor {
                tab_id: target,
                color,
                ..SetTabColor::default()
            }))
        }
    })
}

/// What a rename is of, as its refusal spells it.
#[derive(Clone, Copy)]
struct Renamed {
    verb: &'static str,
    flag: &'static str,
    noun: &'static str,
}

/// Refuses a rename with no target whose new name starts with one.
///
/// NAME takes every word, so `zeno tab rename t29vgmaqym CHAT NOTES` meant for that tab renames
/// whichever tab the keyboard is in - another session's, often - and says nothing (kan
/// a_2dntpGvyP). Refused rather than taken as the target: a word that only looks minted would
/// then rename something nobody meant.
fn target_in_name(renamed: Renamed, meant: &str, name: &[String]) -> Result<(), Failure> {
    let Renamed { verb, flag, noun } = renamed;
    let name = name.join(" ");
    let (first, rest) = name.trim().split_once(char::is_whitespace).unwrap_or((name.trim(), ""));
    if !could_be_minted(first, verb.chars().next().unwrap_or_default(), SystemTime::now()) {
        return Ok(());
    }
    let rest = match rest.trim() {
        "" => "NAME",
        rest => rest,
    };
    Err(Failure::Refused(format!(
        "nothing was renamed: `{first}` is {noun}, and NAME is only what to call it, so this \
         would have renamed {meant} to `{name}`. To rename {first}: `zeno {verb} rename \
         {flag} {first} {rest}`"
    )))
}

/// The first of these words whose flag was given.
///
/// One helper for every direction in the surface - the four sides of a split and a resize, the
/// six steps a focus takes, the two a tab takes - because they are the schema's own words and
/// have to keep meaning the same thing wherever they are spelled. clap holds each set in one
/// group, so at most one is ever true and the order here only decides what a bug would look like.
fn chosen(among: &[(bool, &'static str)]) -> Option<&'static str> {
    among.iter().find(|(said, _)| *said).map(|(_, word)| *word)
}

/// Which of the four side flags was given - left, right, up and down, in that order - spelled
/// as the core reads a side.
fn chosen_side([left, right, up, down]: [bool; 4]) -> Option<&'static str> {
    chosen(&[(left, "left"), (right, "right"), (up, "up"), (down, "down")])
}

/// Where a pane a command makes should start, as a path the far side can act on.
///
/// The one field whose meaning depends on where the command was typed, and the one this CLI has
/// to resolve rather than carry: a relative path is relative to the caller, and the caller is
/// the only thing in this picture that knows where that is. The window is another process in
/// another directory, and the daemon is a third - so `../zeno-1` sent as typed is resolved
/// against a directory nobody chose, which is a pane in a home directory and an exit code of 0
/// (kan a_2LMRCLaap). The same reason [`pane_ref`] reads `$ZENO_PANE` here rather than leaving
/// the window to guess which pane somebody meant.
///
/// Three paths are refused rather than resolved, because for each of them every available answer
/// would be somebody's guess:
///
/// - A tilde, which the shell expands and this does not. One that arrives here arrives quoted,
///   and joining it produces a directory nobody has.
/// - A relative path beside `--daemon`, which names a machine whose filesystem this command
///   cannot see and often is not even the same operating system as.
/// - A relative path with no working directory to resolve it against, which is a shell whose own
///   directory has been deleted underneath it.
///
/// Empty stays empty. That is what the schema reads as the directory of the pane being split,
/// which is what a split with no `--cwd` means and what the chord does.
fn directory(
    named: Option<&String>,
    daemon: Option<&String>,
    here: Option<&Path>,
) -> Result<String, Failure> {
    let Some(named) = named.filter(|path| !path.is_empty()) else { return Ok(String::new()) };

    if named.starts_with('~') {
        return Err(Failure::Refused(format!(
            "`--cwd {named}` still has its tilde, so the shell did not expand it - quoting is \
             what usually does that. Zeno does not expand one either, because `~` is the \
             shell's own spelling of your home directory and a command that guessed at it would \
             be guessing for whoever is on the far side. Write the path out, or leave it \
             unquoted so the shell expands it first."
        )));
    }

    let named = Path::new(named);
    if !named.is_absolute() {
        if let Some(daemon) = daemon {
            return Err(Failure::Refused(format!(
                "`zeno pane new --daemon {daemon}` puts the pane on another machine, and \
                 `--cwd {}` is relative to this one - so there is nothing here to resolve it \
                 against. Say where it should start in that machine's own terms: an absolute \
                 path. `zeno window` lists the panes {daemon} already holds, and each one's \
                 directory is a place a path can be written from.",
                named.display()
            )));
        }
        let Some(here) = here else {
            return Err(Failure::Refused(format!(
                "`--cwd {}` is relative and this command cannot tell what directory it is \
                 running in, so there is nothing to resolve it against. The usual cause is a \
                 shell whose working directory has been deleted or unmounted underneath it. \
                 Give an absolute path, or `cd` somewhere that exists and try again.",
                named.display()
            )));
        };
        return Ok(settled(&here.join(named)));
    }

    Ok(settled(named))
}

/// The file a `pane send --file` reads, as an absolute path.
///
/// Resolved here rather than left to the read, for the reason [`directory`] resolves `--cwd`: a
/// test says where the command was typed, and a corpus case can then pin what a relative path
/// means. Unlike `--cwd` this file is read on this machine, so the only paths refused are the
/// two nothing here can resolve.
pub(crate) fn file_to_read(named: &str, here: Option<&Path>) -> Result<String, Failure> {
    local_path(named, here, "--file").map(|path| settled(&path))
}

fn local_path(named: &str, here: Option<&Path>, argument: &str) -> Result<PathBuf, Failure> {
    if named.starts_with('~') {
        return Err(Failure::Refused(format!(
            "`{argument} {named}` still has its tilde, so the shell did not expand it - quoting is \
             what usually does that, and zeno does not expand one itself. Nothing was sent. \
             Write the path out, or leave it unquoted so the shell expands it first."
        )));
    }
    let named = Path::new(named);
    if named.is_absolute() {
        return Ok(named.to_path_buf());
    }
    let Some(here) = here else {
        return Err(Failure::Refused(format!(
            "`{argument} {}` is relative and this command cannot tell what directory it is running \
             in, so there is nothing to resolve it against, and nothing was sent. The usual \
             cause is a shell whose working directory has been deleted underneath it. Give an \
             absolute path, or `cd` somewhere that exists and try again.",
            named.display()
        )));
    };
    Ok(here.join(named))
}

/// What a file or stdin handed over, as the text a `pane send` types.
///
/// Trailing newlines are dropped, the way `"$(cat PATH)"` drops them, so `--file brief.md` sends
/// exactly what a caller passing the file's contents as an argument sent before this existed. A
/// file ends in a newline by convention rather than because anybody meant one to reach the pane,
/// and `--enter` is how a caller asks for Return.
///
/// Pure, and public so the corpus driver applies the same rule the command does. The error is
/// the refusal, worded for whoever ran the command.
pub fn text_of(bytes: Vec<u8>, from: &TextSource) -> Result<String, String> {
    let text = String::from_utf8(bytes).map_err(|error| {
        format!(
            "{} is not UTF-8 text ({error}), so there is nothing a pane could be typed, and \
             nothing was sent. A pane send carries text; check that this is the file you meant.",
            from.described()
        )
    })?;
    Ok(text.trim_end_matches('\n').to_string())
}

/// An absolute path with its `.` and `..` worked out, without asking the filesystem.
///
/// Lexical on purpose, three times over: [`parse`] is pure and a corpus case has to mean the
/// same thing on a machine that has never had these directories; the path may be bound for
/// another machine, where nothing here could check it anyway; and a shell's own `cd ..` is
/// lexical too, so this agrees with what somebody typing it saw last.
fn settled(path: &Path) -> String {
    let mut settled = PathBuf::new();
    for part in path.components() {
        match part {
            // Popping the root leaves the root, which is what `/..` means.
            Component::ParentDir => {
                settled.pop();
            }
            Component::CurDir => {}
            named => settled.push(named),
        }
    }
    settled.to_string_lossy().into_owned()
}

/// Which pane a command is about: the one named, then the one it is running in, then the window's
/// own answer.
///
/// The last of those is the empty string, which every pane request in the schema reads as "the
/// pane this window's keyboard is on". So a `zeno pane new` typed in a terminal outside Zeno
/// still splits whatever somebody is looking at.
fn pane_ref(named: Option<&String>, environment: &BTreeMap<String, String>) -> String {
    named.cloned().or_else(|| running_in(environment)).unwrap_or_default()
}

fn color_arg(value: &str) -> Result<String, &'static str> {
    zeno_core::color::parse_color(value).map(Option::unwrap_or_default)
}

fn usage_reference(value: &str) -> Result<String, Failure> {
    reference(value).map_err(|why| {
        Failure::Usage(Box::new(Cli::command().error(clap::error::ErrorKind::ValueValidation, why)))
    })
}

fn usage_color(value: &str) -> Result<String, Failure> {
    color_arg(value).map_err(|why| {
        Failure::Usage(Box::new(Cli::command().error(clap::error::ErrorKind::ValueValidation, why)))
    })
}

/// Why a prompt held for an agent is refused before anything is asked: one with nothing in it.
const EMPTY_PROMPT: &str = "the prompt is empty, so there is nothing to type once the agent is \
                            idle, and nothing was asked for";

const EMPTY_TYPE: &str = "--type is empty: name the type of pane to make, or leave it out for a \
                          shell";

fn usage_conflict(why: &str) -> Failure {
    Failure::Usage(Box::new(Cli::command().error(clap::error::ErrorKind::ArgumentConflict, why)))
}

fn usage_missing(why: &str) -> Failure {
    Failure::Usage(Box::new(
        Cli::command().error(clap::error::ErrorKind::MissingRequiredArgument, why),
    ))
}

/// Why `pane send` with no pane is refused rather than typed into the pane it runs in: written the
/// way `pane read otter` is, `pane send otter --key down` used to type `otter` into the sender's
/// own prompt.
const SEND_NAMES_NO_PANE: &str = "nothing was sent: name the pane first, as `zeno pane send \
     <REF> [TEXT]`, or give --pane <REF>, or --self for the pane this runs in";

const SEND_HAS_NOTHING: &str = "nothing was sent: give the text, --file, --key or --enter";

/// A pane's reference, or nothing for the pane the command runs in.
fn reference_or_own(typed: &str) -> Result<String, String> {
    if typed.is_empty() { Ok(String::new()) } else { reference(typed) }
}

/// A pane, tab, machine or addressee as typed, refusing an empty one.
///
/// Empty is what the schema reads as no answer given, so `--pane ""` would otherwise act on the
/// pane the window's keyboard is on - which may be the one somebody is typing in. Nobody types an
/// empty name on purpose: it is a shell variable that was never set, and the command it was meant
/// for is better refused than carried out somewhere else (kan a_2hIftnZi2).
pub(crate) fn reference(typed: &str) -> Result<String, String> {
    if typed.is_empty() {
        return Err("an empty name is no pane, tab, machine or participant, and nothing was \
                    sent. It is refused rather than read as the flag left out, which acts on a \
                    default nobody named - the pane this runs in, the one the keyboard is on, \
                    that pane's machine, or a whole group. An empty value is usually a shell \
                    variable that was never set. `zeno window` lists every pane, tab and \
                    machine by name."
            .to_string());
    }
    Ok(typed.to_string())
}

/// `NAME=value`, for a variable a restarted agent is to start with. What makes a name is the
/// daemon's to check, which says why it refuses one.
fn variable(typed: &str) -> Result<(String, String), String> {
    match typed.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.to_string(), value.to_string())),
        _ => Err(format!("`{typed}` is not NAME=value, which is how a variable is given")),
    }
}

/// Which pane and which machine a command that may name either is about.
///
/// The two are alternatives and clap has already refused both at once, so the work here is what
/// clap cannot see: a named machine takes the pane out of the request *including the one this
/// command is running in*. Saying "on that machine" from inside a pane and then quietly sending
/// `$ZENO_PANE` would send the request straight back to the machine you were leaving, because
/// the window reads a named pane as the whole address and never looks at the machine beside it.
///
/// Which is also why a machine is worth naming at all: a pane's name is a complete address and
/// needs no machine, so the only thing `--daemon` can be for is a machine you have no pane on.
fn pane_and_machine(
    pane: Option<&String>,
    daemon: Option<&String>,
    environment: &BTreeMap<String, String>,
) -> (String, String) {
    match daemon {
        Some(daemon) => (String::new(), daemon.clone()),
        None => (pane_ref(pane, environment), String::new()),
    }
}

/// The pane a split grows from, the machine holding it, and the machine the new pane goes on.
///
/// Both named is a pane put beside one on another machine, which the schema carries in a field
/// of its own: `daemon_id` beside a pane is the machine holding that pane, and is refused when
/// it disagrees.
fn split_target(
    pane: Option<&String>,
    daemon: Option<&String>,
    environment: &BTreeMap<String, String>,
) -> (String, String, String) {
    if let (Some(_), Some(onto)) = (pane, daemon) {
        return (pane_ref(pane, environment), String::new(), onto.clone());
    }
    let (pane_id, daemon_id) = pane_and_machine(pane, daemon, environment);
    (pane_id, daemon_id, String::new())
}

/// Why a helper made hidden takes no side and no `--focus`.
const HIDDEN_HELPER_PLACED: &str = "a helper is made hidden, in a tab its parent's helpers share, \
     so no side and no --focus can say where it goes or put the keyboard on it, and nothing was \
     made. Add --shown to split it beside the pane it came from instead.";

/// The pane a new pane is a helper of: the one named, or with `--helper` the one this runs in,
/// which outside every pane there is none of.
fn parent(
    helper: bool,
    helper_of: Option<&String>,
    environment: &BTreeMap<String, String>,
) -> Result<Option<String>, Failure> {
    if let Some(parent) = helper_of {
        return Ok(Some(parent.clone()));
    }
    if !helper {
        return Ok(None);
    }
    running_in(environment).map(Some).ok_or_else(|| {
        Failure::Refused(
            "--helper makes a helper of the pane this runs in, and this is not running in a \
             pane, so nothing was made. --helper-of names the pane it is to be a helper of."
                .to_string(),
        )
    })
}

fn running_in(environment: &BTreeMap<String, String>) -> Option<String> {
    environment.get(environment::PANE_NAME).filter(|name| !name.is_empty()).cloned()
}

fn send(payload: request::Payload) -> Asking {
    Asking::Send(Box::new(Request::new(payload)))
}

/// One document, all of them, or the list of what there is.
///
/// A topic nobody has is refused here rather than left to clap, because the topics are data in
/// `docs.rs` and a clap value list would be a second copy of them to keep in agreement.
fn documentation(topic: Option<&str>, schema: bool) -> Result<String, Failure> {
    if schema {
        return match topic {
            Some("api") => Ok(docs::API_SCHEMA.trim_end().to_string()),
            Some("pane-programs") => Ok(docs::PANE_PROGRAM_SCHEMA.trim_end().to_string()),
            _ => Err(Failure::Refused(
                "two topics have a schema: `zeno docs api --schema` and `zeno docs pane-programs \
                 --schema`"
                    .to_string(),
            )),
        };
    }
    match topic {
        None => Ok(docs::listing()),
        Some("all") => Ok(docs::everything()),
        Some(named) => docs::topic(named)
            .map(docs::Topic::rendered)
            .ok_or_else(|| Failure::Refused(docs::no_such_topic(named))),
    }
}

/// A completion script, generated from the same command definition `--help` is rendered from.
///
/// Worth having rather than a nicety: the whole vocabulary here is pane names nobody can type from
/// memory, and a shell that completes `zeno focus p1w<tab>` is the difference between reading
/// `zeno window` first and not having to.
pub(crate) fn completions(shell: Shell, specs: &[zeno_lua::command::CommandSpec]) -> String {
    let mut written = Vec::new();
    let mut command = Cli::command();
    for spec in specs {
        if let Some(child) = completion_command(spec) {
            command = command.subcommand(child);
        }
    }
    clap_complete::generate(shell, &mut command, "zeno", &mut written);
    String::from_utf8_lossy(&written).into_owned()
}

fn completion_command(spec: &zeno_lua::command::CommandSpec) -> Option<clap::Command> {
    use zeno_lua::command::{ParamType, valid_name};

    if !valid_name(&spec.name) {
        return None;
    }
    let mut command = clap::Command::new(spec.name.clone());
    // The shell generators interpolate some strings as code. Keep plugin prose and values
    // in the daemon's help, and feed completions only validated CLI names.
    for flag in &spec.flags {
        if !valid_name(&flag.name)
            || ["json", "socket", "window", "no-window", "help"].contains(&flag.name.as_str())
        {
            continue;
        }
        let mut argument = clap::Arg::new(flag.name.clone()).long(flag.name.clone());
        argument = match (flag.kind, flag.repeatable) {
            (ParamType::Bool, false) => argument.action(clap::ArgAction::SetTrue),
            (ParamType::Bool, true) => argument.action(clap::ArgAction::Count),
            (_, true) => argument.action(clap::ArgAction::Append),
            (_, false) => argument,
        };
        command = command.arg(argument);
    }
    for (index, arg) in spec.args.iter().enumerate() {
        let mut argument = clap::Arg::new(format!("_plugin-positional-{index}"));
        if valid_name(&arg.name) {
            argument = argument.value_name(arg.name.clone());
        }
        // clap panics on one that takes many words anywhere but last.
        if arg.variadic && index + 1 == spec.args.len() {
            argument = argument.num_args(0..);
        }
        command = command.arg(argument);
    }
    for child in &spec.subcommands {
        if child.name != "help"
            && let Some(child) = completion_command(child)
        {
            command = command.subcommand(child);
        }
    }
    Some(command)
}

pub(crate) fn completion_shell(argv: &[String]) -> Option<Shell> {
    let words = std::iter::once("zeno".to_string()).chain(argv.iter().cloned());
    match Cli::try_parse_from(words).ok()?.what {
        What::Completions { shell } => Some(shell),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn a_drag_may_end_left_of_and_above_the_window() {
    let cli = Cli::try_parse_from(["zeno", "input", "drag", "400", "40", "-200", "-100"]).unwrap();
    let What::Input { doing: crate::input::Command::Drag { to_x, to_y, .. } } = cli.what else {
        panic!("expected a drag");
    };
    assert_eq!((to_x, to_y), (-200.0, -100.0));
}

#[cfg(test)]
#[test]
fn plugin_status_parses_its_sort_keys() {
    for (key, expected) in
        [("cpu", PluginSort::Cpu), ("errors", PluginSort::Errors), ("memory", PluginSort::Memory)]
    {
        let cli =
            Cli::try_parse_from(["zeno", "plugin", "status", "fixture", "--sort", key]).unwrap();
        let What::Plugin { doing } = cli.what else { panic!("expected a plugin task") };
        assert_eq!(
            plugin_task(&doing),
            PluginTask::Status { name: Some("fixture".into()), sort: Some(expected) }
        );
    }
    let error = Cli::try_parse_from(["zeno", "plugin", "status", "--sort", "wat"]).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
}

#[cfg(test)]
#[test]
fn the_commands_in_the_pane_type_guide_are_ones_zeno_takes() {
    let guide = include_str!("../../../docs/cli/pane-type-guide.md");
    let commands: Vec<&str> =
        guide.lines().filter_map(|line| line.strip_prefix("    zeno ")).collect();
    assert!(!commands.is_empty());
    for command in commands {
        // Only what is between double quotes keeps its spaces.
        let words = command.split('"').enumerate().flat_map(|(at, part)| {
            if at % 2 == 1 { vec![part] } else { part.split_whitespace().collect() }
        });
        if let Err(error) = Cli::try_parse_from(std::iter::once("zeno").chain(words)) {
            panic!("zeno {command}: {error}");
        }
    }
}

#[cfg(test)]
#[test]
fn every_core_command_is_reserved_on_the_daemon() {
    let command = Cli::command();
    let actual: std::collections::BTreeSet<_> = command
        .get_subcommands()
        .flat_map(|sub| std::iter::once(sub.get_name()).chain(sub.get_all_aliases()))
        .chain(std::iter::once("help"))
        .collect();
    let reserved = zeno_lua::command::CORE_CLI_COMMANDS.iter().copied().collect();
    assert_eq!(actual, reserved);
}

/// `-h` asks for help on every command, before anything the command needs is checked, as
/// `--help` does: a plugin command's `-h` was once refused for want of a required flag. Plugin
/// commands are read
/// by `zeno_lua::command`, whose own test holds them to the same.
#[cfg(test)]
#[test]
fn a_short_h_is_help_on_every_command() {
    fn walk(command: &clap::Command, path: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        for sub in command.get_subcommands().filter(|sub| sub.get_name() != "help") {
            path.push(sub.get_name().to_string());
            paths.push(path.clone());
            walk(sub, path, paths);
            path.pop();
        }
    }
    let mut paths = Vec::new();
    walk(&Cli::command(), &mut Vec::new(), &mut paths);
    assert!(paths.len() > 50, "only {} commands were found", paths.len());
    for path in paths {
        let argv: Vec<String> = path.iter().cloned().chain(["-h".to_string()]).collect();
        match parse(&argv, &BTreeMap::new(), None) {
            Err(Failure::Usage(error)) if error.kind() == clap::error::ErrorKind::DisplayHelp => {}
            Err(Failure::Usage(error)) => {
                panic!("`zeno {}` answered {:?}, not help", argv.join(" "), error.kind())
            }
            Err(Failure::Refused(why)) => panic!("`zeno {}` refused: {why}", argv.join(" ")),
            Ok(_) => panic!("`zeno {}` ran instead of printing help", argv.join(" ")),
        }
    }
}
