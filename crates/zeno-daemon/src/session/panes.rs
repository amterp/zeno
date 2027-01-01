use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLockWriteGuard};
use std::time::Duration;

use proto::answer::Detail;
use proto::event::Event as Payload;
use proto::request::Service;
use proto::{pane_request, session_request, tab_request};
use zeno_core::color::parse_color;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_core::pane_type::Content;
use zeno_core::telemetry::event::PaneEvent;
use zeno_daemon_client::environment::{BROWSER, WINDOW_SOCKET};
use zeno_daemon_proto::{self as proto, compaction as thresholds};
use zeno_lua::pane_run::TypeCode;
use zeno_lua::runtime::{FirstCommand, PluginType};
use zeno_verbs::Expect;

use crate::canvas::{self, Canvas, Document, Failure as CanvasFailure};
use crate::clock;
use crate::control::Outbox;
use crate::messages::LOOK_AGAIN;
use crate::pane::{CloseAfterTurn, Pane, PaneBody, Process, Turns, Watching};
use crate::pane_screen::PaneScreen;
use crate::pane_types::{STILL_LOADING, TypeIdentity, Types, is_same_code};
use crate::pane_view::{View, ViewOf};
use crate::persist;
use crate::plugins::PluginClock;
use crate::program_resume;
use crate::pty::{self, Grid, Launch};
use crate::ready_line;
use crate::screen::Screen;
use crate::spawn;

use crate::verbs::pane_type::Typed;

use super::{
    Deferred, HANDING_OVER, Handled, Launched, Locked, ProgramLaunch, Reopening, Replacing, Reply,
    Session, Shared, Started, StartedPane, Target, applying, close_facts, grid, live_record,
    sync_episodes, sync_last_input, valid_name,
};

/// How many closed panes' words a draw passes over, newest first. Under half the list, so a
/// machine with a few dozen panes open still has most words to draw from.
const RELEASED_CALLSIGNS: usize = 128;

/// How many closes are kept for the stall watch to take, newest first: it takes them every few
/// seconds, so only a watch that has stopped looking leaves this many.
const CLOSES_KEPT: usize = 256;

/// A pane closing, for the stall watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Close {
    pub(crate) pane: String,
    pub(crate) callsign: Option<String>,
    /// The pane whose agent asked for it to close: the one that said so, else a helper's parent.
    pub(crate) by: Option<String>,
    pub(crate) linked_author: Option<String>,
    /// Whether the agent in `by` said it asked, rather than being taken for a helper's parent
    /// when nobody was named, as for a person's close.
    pub(crate) asked: bool,
    pub(crate) at_ms: u64,
}

#[derive(Debug)]
pub(super) struct ClosingBy {
    pane: String,
    by: String,
    linked_author: Option<String>,
}

/// The variables a window gives every pane it makes, whatever the pane runs.
const SET_BY_A_WINDOW: [&str; 2] = [WINDOW_SOCKET, BROWSER];

/// A create that has been checked, with its names reserved, and whose process has yet to start.
#[derive(Debug)]
pub(crate) struct Starting {
    pub(super) pane: String,
    pub(super) label: Option<String>,
    pub(super) label_from_session: bool,
    /// The word drawn for it, and claimed in `naming` with the name it was given, if any.
    pub(super) callsign: String,
    pub(super) command: Option<String>,
    /// What says the command as the pane starts, in place of `command`.
    pub(super) command_from: Option<CommandFrom>,
    pub(super) quiet: bool,
    pub(super) quick_terminal: bool,
    pub(super) show_in_sidebar: Option<bool>,
    pub(super) parent: Option<String>,
    pub(super) target: Target,
    pub(super) grid: Grid,
    pub(super) cwd: PathBuf,
    /// Where the pane starts instead when `cwd` was found rather than named and cannot be
    /// entered: the daemon's home. `None` for a directory somebody named, which is refused.
    pub(super) home_instead: Option<PathBuf>,
    pub(super) argv: Vec<String>,
    pub(super) environment: Vec<(OsString, OsString)>,
    pub(super) shell_fallback: Option<ShellFallback>,
    /// What a reopen brings back beyond what a create does.
    pub(super) reopening: Option<Box<Reopening>>,
    /// A first prompt for the agent `command` starts, held once the pane is open.
    pub(super) prompt: Option<String>,
    /// Its type, when that is not one Zeno ships.
    pub(super) typed: Option<persist::PaneType>,
    /// A shell to start, or rows, for which only its type is started.
    pub(super) content: Content,
}

/// The code of a pane's type, which says its first command.
#[derive(Debug)]
pub(super) struct CommandFrom {
    code: Arc<TypeCode>,
    /// Why it said none.
    failed: Option<String>,
}

/// A pane that runs no program, to open as its record says.
pub(crate) struct Programless {
    pub(crate) record: proto::Pane,
    /// Its type, when that is not one Zeno ships.
    pub(crate) typed: Option<persist::PaneType>,
    /// The size of one drawn on the terminal grid.
    pub(crate) grid: Option<Grid>,
    pub(crate) hidden_from: Option<persist::ClosedTab>,
}

impl Programless {
    /// A pane that holds what `kind` says, with the type Zeno ships for that.
    pub(super) fn made(record: proto::Pane, kind: proto::pane::Kind) -> Programless {
        let mut record = proto::Pane { kind: Some(kind), ..record };
        record.fill_type();
        Programless { record, typed: None, grid: None, hidden_from: None }
    }
}

#[derive(Debug)]
pub(super) struct ShellFallback {
    launch: Launched,
    plain: Option<Launched>,
    warned: Arc<AtomicBool>,
}

impl Starting {
    /// Whether starting it can take seconds: a reopen first waits for what the pane ran to end.
    pub(crate) fn waits(&self) -> bool {
        self.reopening.is_some()
    }

    /// Opens the pane's PTY and starts its process. Waits for the process to change directory
    /// and exec, which is why the session is not locked while this runs.
    ///
    /// A directory nobody named that is gone - a neighbour's, or the one a new tab took from the
    /// pane it was made beside - is the case a restored pane already meets, and is met the same
    /// way: the pane starts at home, and `cwd` says so. Asked only once a start has failed, so a
    /// directory on a hung mount costs no more than the start that found it.
    ///
    /// Once started, `cwd` is the directory resolved, as the pane's shell will report it: `/tmp`
    /// on macOS is `/private/tmp`, and recording the path as given would change the pane's
    /// directory a moment after it starts, with nobody moving it. Resolving it touches the
    /// filesystem, so it happens here, outside the lock, and only after the process has already
    /// changed into it.
    ///
    /// None for a pane that runs no program.
    pub(crate) fn start(&mut self) -> std::io::Result<Option<pty::Started>> {
        if self.content != Content::Shell {
            return Ok(None);
        }
        self.have_first_command()?;
        let started = self.start_somewhere()?;
        if let Ok(resolved) = std::fs::canonicalize(&self.cwd) {
            self.cwd = resolved;
        }
        Ok(Some(started))
    }

    /// Has the type's own code say the command, which is why it is asked here, outside the lock.
    fn have_first_command(&mut self) -> std::io::Result<()> {
        let Some(from) = &mut self.command_from else { return Ok(()) };
        let no_args = serde_json::Map::new();
        let args = self.typed.as_ref().map_or(&no_args, |typed| &typed.args);
        let line = from.code.first_command(args).map_err(|why| {
            from.failed = Some(why);
            std::io::Error::other("the pane's type gave no command")
        })?;
        spawn::set_command(&mut self.environment, &line);
        if let Some(fallback) = &mut self.shell_fallback {
            spawn::set_command(&mut fallback.launch.1, &line);
        }
        self.command = Some(line);
        Ok(())
    }

    fn start_somewhere(&mut self) -> Started {
        if let Some(reopening) = self.reopening.as_deref_mut() {
            reopening.wait_for_closing(&self.pane);
            reopening.bring_back_scrollback(&self.pane, self.grid);
            if let Some(first) = reopening
                .program_resume
                .take()
                .and_then(|launch| launch.start(&self.pane, self.grid, None))
            {
                self.cwd = first.cwd;
                return first.started;
            }
            if !self.cwd.is_dir() {
                log::warn(
                    "daemon.pane.reopened_elsewhere",
                    fields! {
                        "pane" => self.pane,
                        "cwd" => self.cwd.display(),
                        "impact" => "the reopened pane starts as a shell in the home directory, \
                                     and its agent's session is not resumed, since it would find \
                                     no conversation anywhere else",
                        "check" => "whether the directory was removed or its mount is gone",
                    },
                );
                self.cwd.clone_from(&reopening.home);
                (self.argv, self.environment) = reopening.plain.clone();
                if let Some(fallback) = &mut self.shell_fallback
                    && let Some(plain) = fallback.plain.take()
                {
                    fallback.launch = plain;
                }
                self.command = None;
                reopening.resume = None;
            }
        }
        let started = self.start_in_cwd();
        let Err(error) = &started else { return started };
        let Some(home) = self.home_instead.take().filter(|home| *home != self.cwd) else {
            return started;
        };
        if self.cwd.is_dir() {
            return started;
        }
        log::warn(
            "daemon.pane.cwd_gone",
            fields! {
                "pane" => self.pane,
                "cwd" => self.cwd.display(),
                "error" => error,
                "impact" => "the pane starts in the home directory instead; nobody named the \
                             directory, the pane took it from the one it was made beside",
                "check" => "whether the directory was removed or its mount is gone",
            },
        );
        self.cwd = home;
        self.start_in_cwd()
    }

    fn start_in_cwd(&mut self) -> Started {
        let first = self.start_program();
        if first.as_ref().is_err_and(|error| error.kind() == ErrorKind::NotFound)
            && self.shell_fallback.is_some()
            && self.cwd.is_dir()
            && let Some(fallback) = self.shell_fallback.take()
        {
            let command = self.argv.first().cloned().unwrap_or_default();
            (self.argv, self.environment) = fallback.launch;
            let started = self.start_program();
            if started.is_ok() && !fallback.warned.swap(true, Ordering::Relaxed) {
                log::warn(
                    "daemon.pane.shell_gone",
                    fields! {
                        "command" => command,
                        "shell" => &self.argv[0],
                        "impact" => "the pane starts with this machine's default shell",
                        "check" => "whether [shell] command in config.toml exists on this SSH machine",
                    },
                );
            }
            return started.or(first);
        }
        first
    }

    fn start_program(&self) -> Started {
        let launch = Launch {
            argv: &self.argv,
            environment: &self.environment,
            cwd: &self.cwd,
            grid: self.grid,
        };
        pty::start(&launch)
    }
}

pub(crate) struct StartingCanvas {
    record: proto::Pane,
    target: Target,
    opened_by: Option<String>,
    pub(crate) document: Document,
}

impl StartingCanvas {
    pub(crate) fn name(&self) -> &str {
        &self.record.pane
    }
}

/// Refuses a create whose pane of `content` could not start with what it was given.
fn check_what_starts(create: &pane_request::Create, content: Content) -> Result<(), Reply> {
    if content != Content::Shell
        && let Some(what) = [
            ("directory", create.directory.is_some() && !create.directory_inherited),
            ("command", create.command.is_some()),
            ("first prompt", create.prompt.is_some()),
            ("parent", create.parent.is_some()),
            ("environment", create.env.keys().any(|name| !SET_BY_A_WINDOW.contains(&&**name))),
        ]
        .into_iter()
        .find_map(|(what, given)| given.then_some(what))
    {
        let name = create.r#type.as_deref().unwrap_or_default();
        return Err(Reply {
            refused_as: Some(zeno_verbs::Reason::Invalid),
            ..Reply::refused(format!(
                "a {name} pane runs no program, so it takes no {what}; nothing was made"
            ))
        });
    }
    if create.command.as_deref() == Some("") {
        return Err(Reply::refused("the command is empty; leave it out to start a shell"));
    }
    if let Some(prompt) = &create.prompt {
        if create.command.is_none() {
            return Err(Reply::refused(
                "a first prompt is for the agent the pane's command starts, and there is no \
                     command; nothing was made",
            ));
        }
        if let Some(why) = ready_line::prompt_refusal(prompt) {
            return Err(Reply::refused(format!("{why}; nothing was made")));
        }
    }
    Ok(())
}

/// The name somebody gave a pane, as its record reads it (`proto::Pane::name`): blank is none.
pub(super) fn given_name(label: Option<&str>) -> Option<&str> {
    label.map(str::trim).filter(|label| !label.is_empty())
}

/// How many names a pane's record remembers it was given before (`Pane.former_names`).
const FORMER_LABELS: usize = 8;

/// Where a pane's label came from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LabelFrom {
    Given,
    Session,
}

/// Gives a pane a new label, remembering the name it had before for whoever still uses it.
pub(super) fn relabel(record: &mut proto::Pane, label: Option<String>, from: LabelFrom) {
    let before = given_name(record.name.as_deref()).map(str::to_string);
    record.name = label;
    let now = given_name(record.name.as_deref()).map(str::to_string);
    record.name_from_session = from == LabelFrom::Session && now.is_some();
    record.former_names.retain(|former| Some(former) != now.as_ref());
    if let Some(before) = before.filter(|before| Some(before) != now.as_ref()) {
        record.former_names.retain(|former| *former != before);
        record.former_names.push(before);
    }
    let excess = record.former_names.len().saturating_sub(FORMER_LABELS);
    record.former_names.drain(..excess);
}

/// A pane cannot be named another pane's callsign, which `--pane` and `--to` would reach first.
fn callsign_held(callsign: &str, holder: &str) -> Reply {
    Reply::refused(format!(
        "{callsign:?} is the callsign of pane {holder} on this daemon, so a pane named it could \
         never be reached by that name; choose another"
    ))
}

impl Shared {
    pub(crate) fn lock_canvas_change<'a>(
        &'a self,
        mut lock: impl FnMut() -> Locked<'a>,
        affects_canvas: impl FnOnce(&Session) -> bool,
    ) -> (Option<RwLockWriteGuard<'a, ()>>, Locked<'a>) {
        let session = lock();
        if !affects_canvas(&session) {
            return (None, session);
        }
        drop(session);
        let exclusive = self.canvases.exclusive();
        (Some(exclusive), lock())
    }

    pub(crate) fn collect_canvas_files(&self, state: &persist::State, durable: bool) {
        self.canvases.saved_state(state.canvas_names(), durable);
        if !durable || !self.canvases.can_collect() {
            return;
        }
        let _exclusive = self.canvases.exclusive();
        let names = {
            let session = self.lock();
            if session.unavailable().is_some() || session.restoring() {
                return;
            }
            session.retained_canvas_names()
        };
        self.canvases.sweep(names.iter().map(String::as_str));
    }

    /// Deletes the scrollback saved for panes that can no longer come back, once the state that
    /// stopped naming them is on disk.
    pub(crate) fn collect_scrollback_files(&self, durable: bool) {
        if !durable {
            return;
        }
        let session = self.lock();
        // While panes are coming back, or after they were closed to stop, the session holds
        // fewer panes than have scrollback worth keeping.
        if session.unavailable().is_some() || session.restoring() {
            return;
        }
        // Asked for under the lock, so a pane made after this is saved after the sweep.
        self.scrollback.sweep(session.retained_scrollback_names());
    }
}

impl Session {
    // -----------------------------------------------------------------------------------------
    // Panes

    /// Checks a create and reserves its names. The pane is started outside the lock
    /// ([`Starting::start`]) and finished by [`Session::started`].
    /// Checks a pane to make and reserves its names, for a caller that starts it with the
    /// session unlocked and hands it to [`Session::started`]. Refused while this daemon stops
    /// or hands its panes over, as the request is.
    pub(crate) fn preparing(&mut self, create: pane_request::Create) -> Result<Starting, Reply> {
        match self.unavailable() {
            Some(why) => Err(Reply::refused(why)),
            None => self.prepare(create),
        }
    }

    pub(super) fn create(&mut self, create: pane_request::Create) -> Handled {
        match self.prepare(create) {
            Ok(starting) => Handled::Start(Box::new(starting)),
            Err(reply) => Handled::Reply(reply),
        }
    }

    pub(super) fn ensure_quick_terminal(
        &mut self,
        ensure: session_request::EnsureQuickTerminal,
    ) -> Handled {
        if let Some(why) = self.unavailable() {
            return Handled::Reply(Reply::refused(why));
        }
        if self.restoring {
            return Handled::Reply(Reply::refused("the daemon is still restoring its panes"));
        }
        if let Some(held) = self.panes.iter().find(|pane| pane.record.quick_terminal) {
            return Handled::Reply(quick_terminal_answer(held.record.pane.clone()));
        }
        if self.starting_quick_terminal {
            return Handled::Reply(Reply::refused("the quick terminal is already starting"));
        }
        let mut mint = Minter::new(Mint::Drawn);
        let create = pane_request::Create {
            pane: mint.pane().to_string(),
            placement: Some(proto::Placement {
                r#where: Some(proto::making::new_tab(mint.tab().to_string(), true)),
            }),
            quiet: true,
            env: ensure.env,
            ..pane_request::Create::default()
        };
        match self.prepare(create) {
            Ok(mut starting) => {
                self.starting_quick_terminal = true;
                starting.quick_terminal = true;
                Handled::Start(Box::new(starting))
            }
            Err(reply) => Handled::Reply(reply),
        }
    }

    /// A hidden pane may keep its initial grid for its entire life. Give it at least the
    /// fallback size, while keeping the extra rows or columns its parent or last resize offers.
    fn grid_with_no_neighbour(&self, parent: Option<&str>) -> Grid {
        let screens = || self.panes.iter().filter_map(|pane| pane.body.screen());
        let mut grid = parent
            .and_then(|parent| self.pane_index(parent))
            .and_then(|index| self.panes[index].body.screen())
            .or_else(|| screens().max_by_key(|screen| screen.resized()))
            .map_or(Grid::FALLBACK, |screen| screen.grid());
        if grid.cols < Grid::FALLBACK.cols {
            grid.cols = Grid::FALLBACK.cols;
            grid.width_px = 0;
        }
        if grid.rows < Grid::FALLBACK.rows {
            grid.rows = Grid::FALLBACK.rows;
            grid.height_px = 0;
        }
        grid
    }

    /// The type a create names, with its arguments read, what it holds, and what its shell runs
    /// first. No type for one that is Zeno's own code.
    fn made_type(
        &self,
        create: &pane_request::Create,
    ) -> Result<(Option<persist::PaneType>, Content, Option<FirstCommand>), Reply> {
        let refused = |refused_as, why: String| Reply {
            refused_as,
            ..Reply::refused(format!("{why}; nothing was made"))
        };
        let invalid = |why: String| refused(Some(zeno_verbs::Reason::Invalid), why);
        let name = create.r#type.as_deref().unwrap_or(Types::unnamed());
        let known = self.types.usable(name).map_err(|why| {
            let is_known = self.types.refusal(name).is_some();
            refused((!is_known).then_some(zeno_verbs::Reason::NoType), why)
        })?;
        let given = match create.args_json.as_str() {
            "" => serde_json::Map::new(),
            json => serde_json::from_str(json).map_err(|error| {
                invalid(format!("the type's arguments are not a JSON object: {error}"))
            })?,
        };
        let args = known.read_args(&given, &PluginClock::new()).map_err(invalid)?;
        if known.code.is_some()
            && self.panes_with_code() + self.starting_with_code.len() >= self.types.max_panes
        {
            let why = format!(
                "this machine has {} panes whose type runs code, and `max_typed_panes` in \
                 `[plugins]` allows no more",
                self.panes_with_code()
            );
            return Err(refused(Some(zeno_verbs::Reason::Limit), why));
        }
        let identity = known.identity.clone();
        let needs_what_it_shows =
            matches!(known.declaration.content, Content::Web | Content::Conversation);
        if needs_what_it_shows && identity.record().is_native() {
            return Err(invalid(format!(
                "a {name} is not made from its type: `zeno canvas open` opens one with what it \
                 shows"
            )));
        }
        let typed =
            (!identity.record().is_native()).then(|| persist::PaneType::new(identity, args));
        Ok((typed, known.declaration.content, known.first_command.clone()))
    }

    fn prepare(&mut self, mut create: pane_request::Create) -> Result<Starting, Reply> {
        self.check_new_pane(&create.pane)?;
        let (typed, content, first_command) = self.made_type(&create)?;
        check_what_starts(&create, content)?;
        let mut command_from = None;
        if create.command.is_none() {
            create.command = first_command.map(|first| match first {
                FirstCommand::Line(line) => line,
                FirstCommand::From(code) => {
                    command_from = Some(CommandFrom { code, failed: None });
                    String::new()
                }
            });
        }
        let given = self.check_label(&create.pane, create.name.as_deref())?;
        let parent = create.parent.filter(|parent| !parent.is_empty());
        if let Some(parent) = &parent {
            valid_name("parent", parent).map_err(Reply::refused)?;
            if *parent == create.pane {
                return Err(Reply::refused("a pane cannot be its own helper"));
            }
            if self.is_quick_terminal(parent) {
                return Err(Reply::refused("the quick terminal cannot have helpers"));
            }
        }
        let target = self.target(create.placement, &create.pane, parent.as_deref())?;
        let neighbour = match &target {
            Target::Beside { pane, .. } | Target::Over { pane, .. } => {
                self.pane_index(pane).map(|index| &self.panes[index])
            }
            Target::NewTab { .. }
            | Target::Helpers { .. }
            | Target::InTree { .. }
            | Target::Reopened { .. } => None,
        };
        let grid = match create.grid.map(grid) {
            Some(grid) => grid.map_err(Reply::refused)?,
            None => neighbour.and_then(|pane| pane.body.screen()).map_or_else(
                || self.grid_with_no_neighbour(parent.as_deref()),
                |screen| screen.grid(),
            ),
        };
        let (cwd, named) = match create.directory.filter(|cwd| !cwd.is_empty()) {
            Some(cwd) => (PathBuf::from(cwd), !create.directory_inherited),
            None => {
                (neighbour.and_then(Pane::live_cwd).unwrap_or_else(|| self.home.clone()), false)
            }
        };

        let near = (content == Content::Shell).then_some(cwd.as_path());
        let callsign = self.draw_callsign(given, near, &create.callsigns_elsewhere);
        let name = given.unwrap_or(&callsign);
        let which = spawn::Which { pane: &create.pane, name, callsign: &callsign };
        let shell = self.settings.shell.clone().unwrap_or_default();
        let command = create.command.as_deref();
        let (argv, environment) = self.launch_with(&shell, which, command, &create.env);
        let shell_fallback = self.shell_fallback(&shell, |default| {
            (self.launch_with(default, which, command, &create.env), None)
        });

        self.reserve_pane(&create.pane, &target, &callsign);
        self.reserve_code(&create.pane, typed.as_ref(), content);
        Ok(Starting {
            pane: create.pane,
            label: create.name,
            label_from_session: false,
            callsign,
            command: create.command,
            command_from,
            quiet: create.quiet,
            show_in_sidebar: create.show_in_sidebar,
            quick_terminal: false,
            parent,
            target,
            grid,
            cwd,
            home_instead: (!named).then(|| self.home.clone()),
            argv,
            environment,
            shell_fallback,
            reopening: None,
            prompt: create.prompt,
            typed,
            content,
        })
    }

    pub(crate) fn prepare_canvas(
        &mut self,
        create: pane_request::CreateCanvas,
    ) -> Result<StartingCanvas, CanvasFailure> {
        self.check_new_pane(&create.pane).map_err(CanvasFailure::request)?;
        if let Some(why) = self.unavailable() {
            return Err(CanvasFailure::unavailable(why));
        }
        let given = self
            .check_label(&create.pane, create.name.as_deref())
            .map_err(CanvasFailure::request)?;
        let target =
            self.target(create.placement, &create.pane, None).map_err(CanvasFailure::request)?;
        if let Some(opened_by) = &create.opened_by {
            valid_name("opening pane", opened_by).map_err(CanvasFailure::invalid)?;
        }
        let content = create
            .document
            .ok_or_else(|| CanvasFailure::invalid("the request carries no canvas document"))?;
        let callsign = self.draw_callsign(given, None, &create.callsigns_elsewhere);
        self.reserve_pane(&create.pane, &target, &callsign);
        let document = Document { revision: 1, content };
        let record = proto::Pane {
            pane: create.pane,
            name: create.name,
            callsign: Some(callsign),
            quiet: create.quiet,
            show_in_sidebar: create.show_in_sidebar,
            ..proto::Pane::default()
        };
        Ok(StartingCanvas { record, target, opened_by: create.opened_by, document })
    }

    pub(crate) fn canvas_started(
        &mut self,
        starting: StartingCanvas,
        stored: Result<(), CanvasFailure>,
    ) -> canvas::Answer {
        let StartingCanvas { record, target, opened_by, document } = starting;
        let name = record.pane.clone();
        self.release_pane(&name, &target);
        if let Err(refused) = stored {
            self.state_changed();
            return Err(refused);
        }
        if let Some(refused) = self.placement_refusal(&name, &target) {
            self.state_changed();
            return Err(CanvasFailure::request(refused));
        }
        let created = proto::Created { callsign: record.callsign.clone().unwrap_or_default() };
        let kind = proto::pane::Kind::Canvas(document.metadata(opened_by));
        let mut opening = Programless::made(record, kind);
        if let Some(copy) = crate::test_type::unnamed(Content::Web) {
            let known = self.types.usable(copy).map_err(CanvasFailure::invalid)?;
            opening.record.r#type = Some(known.identity.record());
            let args = serde_json::Map::new();
            opening.typed = Some(persist::PaneType::new(known.identity.clone(), args));
        }
        self.open_programless(opening).map_err(|why| CanvasFailure::unavailable(&why))?;
        self.place(&name, target);
        self.record_pane(&name, PaneEvent::Created);
        Ok(Reply { detail: Some(Box::new(Detail::Created(created))), ..Reply::done() })
    }

    pub(super) fn create_conversation(
        &mut self,
        create: pane_request::CreateConversation,
    ) -> Reply {
        let prepare = || -> Result<_, Reply> {
            self.check_new_pane(&create.pane)?;
            if let Some(why) = self.unavailable() {
                return Err(Reply::refused(why));
            }
            let conversation = create
                .conversation
                .ok_or_else(|| Reply::refused("the request carries no conversation target"))?;
            persist::validate_conversation(&conversation).map_err(Reply::refused)?;
            self.check_conversation_available(&conversation)?;
            let target = self.target(create.placement, &create.pane, None)?;
            Ok((conversation, target))
        };
        let (conversation, target) = match prepare() {
            Ok(prepared) => prepared,
            Err(refused) => return refused,
        };
        let callsign = self.draw_callsign(None, None, &create.callsigns_elsewhere);
        let pane = create.pane;
        let record = proto::Pane {
            pane: pane.clone(),
            title: conversation.group.clone(),
            callsign: Some(callsign.clone()),
            ..proto::Pane::default()
        };
        let kind = proto::pane::Kind::Conversation(conversation);
        if let Err(why) = self.open_programless(Programless::made(record, kind)) {
            return Reply::refused(why);
        }
        self.place(&pane, target);
        self.record_pane(&pane, PaneEvent::Created);
        Reply {
            detail: Some(Box::new(Detail::Created(proto::Created { callsign }))),
            ..Reply::done()
        }
    }

    /// Announces a pane that runs no program, and starts its type. It is in no tab yet.
    pub(super) fn open_programless(&mut self, opening: Programless) -> Result<(), String> {
        self.adopt_programless(opening)?;
        let index = self.panes.len() - 1;
        let record = &mut self.panes[index].record;
        self.types.describe(record);
        let record = record.clone();
        self.emit(Payload::PaneOpened(proto::PaneOpened { pane: Some(record) }));
        // What stops the type is said in the pane, which opens all the same.
        let _ = self.start_view(index, false);
        Ok(())
    }

    /// What runs a pane's type there, when `typed` says it is not one Zeno ships.
    pub(super) fn view_of(
        &self,
        pane: &str,
        serial: u64,
        typed: Option<persist::PaneType>,
        screen: Option<&Arc<PaneScreen>>,
    ) -> Option<Arc<View>> {
        Some(View::new(ViewOf {
            pane: pane.to_string(),
            serial,
            saved: typed?,
            screen: screen.cloned(),
            persister: Arc::clone(&self.persister),
            reports: self.reports.clone(),
            daemon: self.identity.clone(),
            is_on_screen: self.is_on_screen(pane),
        }))
    }

    /// The type of an open pane, for whoever reads it.
    pub(crate) fn typed(&self, pane: &str) -> Option<Typed> {
        let pane = &self.panes[self.pane_index(pane)?];
        let content = pane.record.content()?;
        let proto::PaneType { name, source } = pane.record.r#type.clone().unwrap_or_default();
        let view = pane.view.clone();
        let identity = TypeIdentity { name: name.clone(), source: source.clone() };
        let (declaration, problem) = match self.types.code_for(&identity, content) {
            Ok(_) => (self.types.find(&name).map(|known| known.declaration.clone()), None),
            // A conversation's type is known to no table of types, and has nothing to run.
            Err(why) => (None, view.is_some().then_some(why)),
        };
        Some(Typed { name, source, content, declaration, problem, view })
    }

    /// Why no pane can be made of the type `name` now. `None` when one can.
    pub(crate) fn why_no_pane_of(&self, name: &str) -> Option<String> {
        self.types.usable(name).err()
    }

    /// A type by its name, with no pane of it.
    pub(crate) fn type_named(&self, name: &str) -> Option<Typed> {
        let known = self.types.find(name)?;
        Some(Typed {
            name: known.identity.name.clone(),
            source: known.identity.source.clone(),
            content: known.declaration.content,
            declaration: Some(known.declaration.clone()),
            problem: known.broken.clone(),
            view: None,
        })
    }

    /// Starts what the type of a pane runs, if anything, with what it saved or, to start `over`,
    /// without.
    pub(super) fn start_view(&mut self, index: usize, over: bool) -> Result<(), String> {
        // The new daemon starts them all, and this one does if the handoff fails.
        if self.views_stopped {
            return Err(HANDING_OVER.to_string());
        }
        self.describe_type(index);
        let pane = &self.panes[index];
        let Some((view, content)) = pane.view.clone().zip(pane.record.content()) else {
            return Ok(());
        };
        let started = if self.types.awaits(view.identity()) {
            view.pause();
            Ok(())
        } else {
            view.start(self.types.code_for(view.identity(), content), over)
        };
        // Those of the code that ran before: what was started now cannot ask until the session is
        // let go.
        let pane = pane.record.pane.clone();
        self.withdraw_questions_of(&pane);
        started
    }

    /// Says in a pane's record what its type declares now.
    fn describe_type(&mut self, index: usize) {
        let pane = &mut self.panes[index];
        if pane.view.is_some() && self.types.describe(&mut pane.record) {
            let record = live_record(pane);
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    fn panes_with_code(&self) -> usize {
        let has_code = |pane: &&Pane| {
            let typed = pane.view.as_ref().zip(pane.record.content());
            typed.is_some_and(|(view, content)| {
                matches!(self.types.code_for(view.identity(), content), Ok(Some(_)))
            })
        };
        self.panes.iter().filter(has_code).count()
    }

    pub(crate) fn set_max_typed_panes(&mut self, most: usize) {
        self.types.max_panes = most;
    }

    /// Has the keys of these panes' types wait until [`Session::set_plugin_types`] starts their code
    /// again.
    pub(crate) fn pause_types_of(&self, panes: &[String]) {
        for pane in self.panes.iter().filter(|pane| panes.contains(&pane.record.pane)) {
            if let Some(view) = &pane.view {
                view.pause_running();
            }
        }
    }

    /// Takes the types the plugins define now, gives the open panes their keys, and starts the
    /// code of each one whose type came, changed or went.
    pub(crate) fn set_plugin_types(&mut self, found: Vec<PluginType>) {
        let types = self.types.with_plugins(found);
        let before = std::mem::replace(&mut self.types, types);
        // A handoff under way starts them all if it fails.
        if self.views_stopped {
            return;
        }
        for index in 0..self.panes.len() {
            let pane = &self.panes[index];
            let Some((view, content)) = pane.view.as_ref().zip(pane.record.content()) else {
                continue;
            };
            let code_of = |types: &Types| types.code_for(view.identity(), content);
            let waited = before.awaits(view.identity()) || view.is_paused();
            if !waited && is_same_code(&code_of(&before), &code_of(&self.types)) {
                self.describe_type(index);
            } else {
                // What stops a type is said in its pane.
                let _ = self.start_view(index, false);
            }
        }
    }

    pub(super) fn check_conversation_available(
        &self,
        target: &proto::ConversationTarget,
    ) -> Result<(), Reply> {
        if self.panes.iter().any(|pane| pane.record.conversation() == Some(target))
            || self
                .closed
                .iter()
                .any(|closed| closed.reopening && closed.pane.conversation.as_ref() == Some(target))
        {
            return Err(Reply::refused(format!(
                "a pane for {} is already open or being reopened on this daemon",
                target.group
            )));
        }
        Ok(())
    }

    /// Takes in a pane that runs no program, telling nobody. Its type is not running yet.
    pub(crate) fn adopt_programless(&mut self, opening: Programless) -> Result<(), String> {
        let Programless { mut record, typed, grid, hidden_from } = opening;
        record.tags.clear();
        let serial = self.next_serial + 1;
        let body = match record.content() {
            Some(Content::Conversation) => PaneBody::Conversation,
            Some(Content::Web) => PaneBody::Canvas(Arc::new(Canvas::default())),
            Some(Content::Rows) => {
                let grid = grid.unwrap_or(Grid::FALLBACK);
                let screen = Screen::new(grid, &self.settled).map_err(|error| {
                    format!("no terminal to draw pane {} on: {error}", record.pane)
                })?;
                let persister = Some(Arc::clone(&self.persister));
                PaneBody::Rows(Arc::new(PaneScreen::new(serial, screen, grid, persister)))
            }
            Some(Content::Shell) | None => {
                return Err(format!("pane {} holds nothing that runs no program", record.pane));
            }
        };
        let view = self.view_of(&record.pane, serial, typed, body.screen());
        if view.is_none() && matches!(body, PaneBody::Rows(_)) {
            return Err(format!("pane {} holds rows and has no type to draw them", record.pane));
        }
        self.next_serial = serial;
        let mut saved = crate::episodes::Saved::default();
        if let Some(number) = record.reopened_after {
            saved.closed(number);
        }
        let now_ms = clock::now_ms();
        record.state_since_ms.get_or_insert(now_ms);
        let episodes = crate::episodes::Episodes::handoff(&saved, &mut record, 0, None, now_ms);
        self.panes.push(Pane {
            record,
            episodes,
            serial,
            body,
            view,
            quiet_before_orphaned: None,
            kept_after_parent_closed: false,
            hidden_from,
        });
        Ok(())
    }

    fn check_new_pane(&self, pane: &str) -> Result<(), Reply> {
        valid_name("pane", pane).map_err(Reply::refused)?;
        if self.pane_index(pane).is_some() {
            return Err(Reply::already());
        }
        if self.reserved.contains(pane) {
            return Err(Reply::refused(format!(
                "a pane {pane} is being started by another request"
            )));
        }
        if self.stopping {
            return Err(Reply::refused("the daemon is stopping"));
        }
        Ok(())
    }

    fn check_label<'a>(
        &self,
        pane: &str,
        label: Option<&'a str>,
    ) -> Result<Option<&'a str>, Reply> {
        let given = given_name(label);
        if let Some(given) = given
            && let Some(taken) = self.name_taken(given, pane)
        {
            return Err(taken);
        }
        Ok(given)
    }

    pub(super) fn reserve_pane(&mut self, pane: &str, target: &Target, callsign: &str) {
        self.reserved.insert(pane.to_string());
        if let Some(name) = target.new_tab() {
            self.reserved.insert(name.to_string());
        }
        self.naming.insert(callsign.to_string(), pane.to_string());
    }

    /// Counts a pane that starts among those whose type runs code.
    fn reserve_code(&mut self, pane: &str, typed: Option<&persist::PaneType>, content: Content) {
        let code = typed.map(|typed| self.types.code_for(&typed.identity, content));
        if matches!(code, Some(Ok(Some(_)))) {
            self.starting_with_code.insert(pane.to_string());
        }
    }

    pub(super) fn release_pane(&mut self, pane: &str, target: &Target) {
        self.reserved.remove(pane);
        self.starting_with_code.remove(pane);
        if let Some(name) = target.new_tab() {
            self.reserved.remove(name);
        }
        self.naming.retain(|_, reserved| reserved != pane);
    }

    pub(super) fn starting_refusal(&self, pane: &str, target: &Target) -> Option<Reply> {
        match target {
            _ if self.stopping => Some(Reply::refused("the daemon stopped while the pane started")),
            _ if self.replacing.is_frozen() => Some(Reply::refused(
                "the daemon began handing its panes to a new one while the pane started; ask again",
            )),
            _ => self.placement_refusal(pane, target),
        }
    }

    fn placement_refusal(&self, pane: &str, target: &Target) -> Option<Reply> {
        match target {
            Target::Beside { pane, .. } | Target::Over { pane, .. } => {
                let Some(index) = self.tab_of(pane) else {
                    return Some(Reply::not_there(format!("{pane} closed while the pane was starting")));
                };
                if matches!(target, Target::Over { .. }) {
                    return self.local_float_refusal(index);
                }
                if !self.tabs[index].layout.has_local_tile(pane) {
                    return Some(Reply::refused(format!("{pane} is floating; split beside a tiled pane")));
                }
                None
            }
            Target::InTree {
                tab, layout, complete, generation, based_on, based_on_local_float_revision, ..
            } => self.check_layout(
                tab, layout, *complete, (*generation, *based_on, *based_on_local_float_revision), Some(pane),
            )
                .err()
                .map(|refused| {
                    Reply::refused(format!(
                        "the tab changed while the pane was starting, and the layout no longer fits: {}",
                        refused.reason
                    ))
                }),
            _ => None,
        }
    }

    pub(super) fn shell_fallback(
        &self,
        shell: &proto::Shell,
        launch: impl FnOnce(&proto::Shell) -> (Launched, Option<Launched>),
    ) -> Option<ShellFallback> {
        (shell.command.is_some() && spawn::ssh_daemon(&self.inherited)).then(|| {
            let default = proto::Shell { command: None, ..shell.clone() };
            let (launch, plain) = launch(&default);
            ShellFallback { launch, plain, warned: Arc::clone(&self.warned_missing_shell) }
        })
    }

    /// The program a pane starts under `shell`, and its environment.
    pub(super) fn launch_with(
        &self,
        shell: &proto::Shell,
        which: spawn::Which<'_>,
        command: Option<&str>,
        requested: &HashMap<String, String>,
    ) -> Launched {
        let login = shell.mode() != proto::ShellMode::NonLogin;
        let environment = spawn::environment(
            &self.inherited,
            requested,
            which,
            command,
            &self.data,
            &self.reachable,
            spawn::Settings { shell, cursor: self.settings.cursor.as_ref() },
        );
        if shell.sudo.unwrap_or(false) {
            spawn::put_entry_in_home(&environment, &self.data);
        }
        spawn::start(
            &pty::shell(shell.command.as_deref(), &self.inherited),
            login,
            command.is_some(),
            environment,
            &self.data.shell_integration(),
        )
    }

    pub(super) fn program_launch(
        &self,
        shell: &proto::Shell,
        which: spawn::Which<'_>,
        record: Option<&program_resume::Record>,
    ) -> Option<ProgramLaunch> {
        Some(ProgramLaunch {
            record: record?.clone(),
            policy: self.resume_policy.clone(),
            daemon: self.reachable.daemon.clone()?,
            shell: pty::shell(shell.command.as_deref(), &self.inherited),
            login: shell.mode() != proto::ShellMode::NonLogin,
            scripts: self.data.shell_integration(),
            environment: spawn::environment(
                &self.inherited,
                &HashMap::new(),
                which,
                None,
                &self.data,
                &self.reachable,
                spawn::Settings { shell, cursor: self.settings.cursor.as_ref() },
            ),
        })
    }

    /// Finishes a create once its process has started, or failed to. The names it reserved are
    /// released either way, and a pane whose place went away while it started is ended again.
    pub(crate) fn started(
        &mut self,
        mut starting: Starting,
        started: std::io::Result<Option<pty::Started>>,
    ) -> Reply {
        if starting.quick_terminal {
            self.starting_quick_terminal = false;
        }
        self.release_pane(&starting.pane, &starting.target);
        let reopening = starting.reopening.take();
        // A reopen that does not come to a pane leaves the pane to be reopened again.
        let unopened = |session: &mut Session, reply: Reply| {
            if let Some(reopening) = &reopening {
                session.reopen_failed(&reopening.closed);
            }
            reply
        };
        let program = &starting.argv[0];
        let started = match started {
            Ok(Some(started)) => started,
            Ok(None) => return self.programless_started(starting),
            Err(error) => {
                if let Some(why) = starting.command_from.and_then(|from| from.failed) {
                    let why = why.trim_end_matches('.');
                    return Reply::refused(format!(
                        "the pane's type did not say what to run: {why}; nothing was made"
                    ));
                }
                let reply = Self::could_not_start(&starting.pane, program, &starting.cwd, &error);
                return unopened(self, reply);
            }
        };
        if let Some(reply) = self.starting_refusal(&starting.pane, &starting.target) {
            drop(started.master);
            pty::abandon(started.child.id().cast_signed());
            return unopened(self, reply);
        }

        let created = proto::Created { callsign: starting.callsign.clone() };
        let record = proto::Pane {
            pane: starting.pane.clone(),
            name: starting.label,
            name_from_session: starting.label_from_session,
            callsign: Some(starting.callsign),
            directory: starting.cwd.display().to_string(),
            command: starting.command,
            quiet: starting.quiet,
            quick_terminal: starting.quick_terminal,
            show_in_sidebar: starting.show_in_sidebar,
            parent: starting.parent,
            r#type: starting.typed.as_ref().map(|typed| typed.identity.record()),
            // It starts with no agent in it, which this daemon sees, and which detection's first
            // look reports as the process's word. Said now, so the pane's announcement already
            // has it and that first look changes nothing a subscriber hears.
            state_since_ms: Some(clock::now_ms()),
            state_source: proto::StateSource::Process.into(),
            ..proto::Pane::default()
        };
        let Some(reopening) = reopening else {
            // Any scrollback saved under this name is a closed pane's that reused it.
            self.scrollback.remove(&starting.pane);
            if let Err(reply) = self.open(record, starting.grid, started, program, None, None) {
                return reply;
            }
            self.give_type(starting.typed);
            self.place(&starting.pane, starting.target);
            self.record_pane(&starting.pane, PaneEvent::Created);
            if let Some(prompt) = starting.prompt {
                self.hold_first_prompt(&starting.pane, prompt);
            }
            if starting.quick_terminal {
                return quick_terminal_answer(starting.pane);
            }
            return Reply { detail: Some(Box::new(Detail::Created(created))), ..Reply::done() };
        };

        let placement = StartedPane { grid: starting.grid, program, target: starting.target };
        self.finish_reopen(record, placement, *reopening, started)
    }

    fn programless_started(&mut self, starting: Starting) -> Reply {
        let Starting { pane, target, callsign, typed, content, .. } = starting;
        if let Some(refused) = self.starting_refusal(&pane, &target) {
            return refused;
        }
        let record = proto::Pane {
            pane: pane.clone(),
            name: starting.label,
            callsign: Some(callsign.clone()),
            quiet: starting.quiet,
            show_in_sidebar: starting.show_in_sidebar,
            kind: Some(match content {
                Content::Web => proto::pane::Kind::Canvas(canvas::nothing_written(None)),
                _ => proto::pane::Kind::Rows(proto::Rows {}),
            }),
            r#type: typed.as_ref().map(|typed| typed.identity.record()),
            ..proto::Pane::default()
        };
        self.scrollback.remove(&pane);
        let grid = (content == Content::Rows).then_some(starting.grid);
        let opening = Programless { record, typed, grid, hidden_from: None };
        if let Err(why) = self.open_programless(opening) {
            return Reply::refused(why);
        }
        self.place(&pane, target);
        self.record_pane(&pane, PaneEvent::Created);
        Reply {
            detail: Some(Box::new(Detail::Created(proto::Created { callsign }))),
            ..Reply::done()
        }
    }

    /// Holds a new pane's first prompt for the agent it starts. The pane is made whether or not
    /// it can be held, so one that cannot is said in the log rather than refused.
    fn hold_first_prompt(&mut self, pane: &str, prompt: String) {
        let Err(refused) = self.hold_prompt(pane, prompt, ready_line::Asker::FirstPrompt) else {
            return;
        };
        log::warn(
            "pane.prompt.dropped",
            fields! {
                "pane" => pane,
                "asker" => ready_line::Asker::FirstPrompt.as_str(),
                "reason" => refused.reply.reason,
                "impact" => "the pane was made, and its agent will not be given its first prompt",
                "check" => "the reason above; once the agent is ready, `zeno pane send \
                            --when-idle` gives it the prompt",
            },
        );
    }

    /// Watches a pane whose process has started, and announces it. It is in no tab yet.
    pub(super) fn open(
        &mut self,
        mut record: proto::Pane,
        grid: Grid,
        started: pty::Started,
        program: &str,
        episodes: Option<crate::episodes::Saved>,
        brought_back: Option<Screen>,
    ) -> Result<(), Reply> {
        let pty::Started { master, child, resume_token, pending_resume } = started;
        record.kind = Some(proto::pane::Kind::Terminal(proto::Terminal {}));
        record.fill_type();
        self.types.describe(&mut record);
        let own = self.usable_own(&record).0;
        let (effective, withheld) = applying(
            &self.pushed_plugin_settings,
            &record,
            &own,
            self.detecting.manifests().as_deref(),
        );
        record.compaction = Some(thresholds::applied(&effective, withheld));
        let name = record.pane.clone();
        let cwd = PathBuf::from(&record.directory);
        // A terminal brought back was built outside this lock, with the settings of that moment.
        let brought_back = brought_back.map(|mut screen| {
            let _ = screen.settle(&self.settled);
            Ok(screen)
        });
        let screen = match brought_back.unwrap_or_else(|| Screen::new(grid, &self.settled)) {
            Ok(screen) => screen,
            Err(error) => {
                pty::abandon(child.id().cast_signed());
                let error = std::io::Error::other(error.to_string());
                return Err(Self::could_not_start(&name, program, &cwd, &error));
            }
        };
        self.next_serial += 1;
        let serial = self.next_serial;
        let watching = Watching {
            ended: &self.ended,
            reports: &self.reports,
            host: &self.host,
            detecting: &self.detecting,
            persister: &self.persister,
            scrollback: &self.scrollback,
            scrollback_is_saved: true,
            held: false,
            detection: None,
            turns: Turns::default(),
            resume_policy: &self.resume_policy,
            program_resume: program_resume::Live::new(resume_token),
            pending_resume,
            osc_framing: zeno_detect::OscFraming::default(),
        };
        let mut pane = Pane::start(
            record,
            serial,
            master,
            screen,
            grid,
            Some(Process::Child(child)),
            watching,
        )
        .map_err(|error| Self::could_not_start(&name, program, &cwd, &error))?;
        if let Some(saved) = episodes {
            pane.kept_after_parent_closed = saved.orphan.as_ref().is_some_and(|orphan| orphan.kept);
            if let Some(wait) = saved.wait.as_ref().filter(|wait| !wait.ran_out)
                && let Some(terminal) = pane.body.terminal_mut()
            {
                let facts = pane.record.facts.get_or_insert_with(proto::AgentFacts::default);
                facts.waiting = Some(wait.reason.clone());
                facts.waiting_until_exits = saved.wait_end.pid;
                facts.waiting_deadline_ms = wait.deadline_ms;
                facts.waiting_until_messages_from.clone_from(&saved.wait_end.senders);
                terminal.turns.wait_carried = saved.wait_end.carried;
                terminal.turns.wait_process_started = saved.wait_end.process_started;
                terminal.turns.wait_on_screen = wait.source() == proto::pane_wait::Source::Screen;
                terminal.turns.wait_started_ms = Some(wait.since_ms);
            }
            pane.episodes = crate::episodes::Episodes::restore(saved, &mut pane.record);
        }
        sync_episodes(&mut pane, self.detecting.manifests().as_deref(), clock::now_ms());
        log::info("daemon.pane.started", fields! { "pane" => name, "serial" => serial });
        self.emit(Payload::PaneOpened(proto::PaneOpened { pane: Some(pane.record.clone()) }));
        self.panes.push(pane);
        Ok(())
    }

    /// Gives the terminal pane just opened the type its record names, and starts it.
    pub(super) fn give_type(&mut self, typed: Option<persist::PaneType>) {
        let index = self.panes.len() - 1;
        let pane = &self.panes[index];
        let view = self.view_of(&pane.record.pane, pane.serial, typed, None);
        self.panes[index].give_view(view);
        // What stops the type is said in the pane, which opens all the same.
        let _ = self.start_view(index, false);
    }

    pub(super) fn could_not_start(
        pane: &str,
        program: &str,
        cwd: &Path,
        error: &std::io::Error,
    ) -> Reply {
        log::warn(
            "daemon.pane.not_started",
            fields! {
                "pane" => pane,
                "program" => program,
                "cwd" => cwd.display(),
                "error" => error,
                "impact" => "no pane was made, and the create was refused",
                "check" => "that the directory exists and the shell is executable",
            },
        );
        Reply::refused(format!("could not start {program} in {}: {error}", cwd.display()))
    }

    pub(crate) fn close_requested(
        &mut self,
        close: &pane_request::Close,
        linked_author: Option<String>,
    ) -> Reply {
        if self.replacing.is_frozen() {
            return Reply::refused(HANDING_OVER);
        }
        if close.after_turn {
            return self.queue_close(&close.pane, &close.by, linked_author);
        }
        self.close_confirmed(&close.pane, &close.by, linked_author, &close.accepted_helpers)
    }

    fn queue_close(&mut self, pane: &str, by: &str, linked_author: Option<String>) -> Reply {
        let Some(index) = self.pane_index(pane) else {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        };
        let held = &mut self.panes[index];
        let Some(terminal) = held.body.terminal_mut().filter(|terminal| {
            held.record.harness.is_some() && !terminal.io.discards().is_restarting()
        }) else {
            return Reply::refused(format!("pane {pane} has no agent whose turn can finish"));
        };
        terminal.close_after_turn = Some(CloseAfterTurn {
            session: held.record.session.clone(),
            by: by.into(),
            linked_author,
        });
        self.pending_changed(index);
        Reply::done()
    }

    pub(crate) fn queue_close_expecting(
        &mut self,
        pane: &str,
        expect: &Expect,
    ) -> zeno_verbs::Ending {
        use zeno_verbs::{Detail, Ending, Reason};

        let Some(record) = self.pane_record(pane) else {
            return Ending::refused(Reason::NoPane);
        };
        if let Err(word) = expect.check(&close_facts(record)) {
            return Ending::guard(word);
        }
        let reply = self.queue_close(pane, "", None);
        if reply.outcome == proto::Outcome::Done {
            Ending::done()
        } else {
            Ending::refused(Reason::Cannot).with(Detail::Explanation { message: reply.reason })
        }
    }

    /// Closes each pane asked to close after its agent's turn whose agent is at rest with nothing
    /// typed or held for it that it has yet to act on. Says when to look again, where no change in
    /// a pane will.
    pub(crate) fn close_at_rest(&mut self) -> Option<Duration> {
        if self.stopping || self.replacing.is_frozen() {
            return None;
        }
        let (now, now_ms) = (clock::now(), clock::now_ms());
        let mut look_again: Option<Duration> = None;
        let mut again_in = |wait: Duration| {
            look_again = Some(look_again.map_or(wait, |sooner| sooner.min(wait)));
        };
        let mut dropped = Vec::new();
        let ready = self
            .panes
            .iter_mut()
            .enumerate()
            .filter_map(|(index, pane)| {
                let terminal = pane.body.terminal_mut()?;
                let close = terminal.close_after_turn.as_ref()?;
                let record = &pane.record;
                let changed = close
                    .session
                    .as_ref()
                    .zip(record.session.as_ref())
                    .is_some_and(|(asked, now)| asked != now);
                if changed || record.harness.is_none() || terminal.io.discards().is_restarting() {
                    terminal.close_after_turn = None;
                    dropped.push(index);
                    return None;
                }
                let rest = record.rest.as_ref()?;
                if terminal.ready.holds() || terminal.compaction.owes_prompt() {
                    again_in(LOOK_AGAIN);
                    return None;
                }
                if let Some(wait) = terminal.io.typed_turn_due_in(rest.since_ms, now, now_ms) {
                    again_in(wait);
                    return None;
                }
                Some((record.pane.clone(), close.clone()))
            })
            .collect::<Vec<_>>();
        for index in dropped {
            self.pending_changed(index);
        }
        for (pane, close) in ready {
            let reply = self.close_pane(&pane, &close.by, close.linked_author);
            if reply.outcome == proto::Outcome::Refused {
                again_in(LOOK_AGAIN);
            }
        }
        look_again
    }

    pub(super) fn close_pane(
        &mut self,
        pane: &str,
        by: &str,
        linked_author: Option<String>,
    ) -> Reply {
        self.close_confirmed(pane, by, linked_author, &[])
    }

    fn close_confirmed(
        &mut self,
        pane: &str,
        by: &str,
        linked_author: Option<String>,
        accepted_helpers: &[String],
    ) -> Reply {
        if self.pane_index(pane).is_none() {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        }
        let helpers = self.active_descendants(pane);
        let unconfirmed: Vec<_> = helpers
            .iter()
            .filter(|helper| !accepted_helpers.contains(&helper.pane))
            .map(|helper| helper.name.as_str())
            .collect();
        if !unconfirmed.is_empty() {
            let mut refusal = Reply::refused(format!(
                "active helpers must finish before closing {pane}: {}",
                unconfirmed.join(", ")
            ));
            refusal.detail = Some(Box::new(Detail::CloseBlocked(proto::CloseBlocked { helpers })));
            return refusal;
        }
        self.closing_by = (!by.is_empty()).then(|| ClosingBy {
            pane: pane.to_string(),
            by: by.to_string(),
            linked_author,
        });
        self.remember_closing(pane, false);
        self.remove(pane, proto::CloseReason::Requested, None);
        self.closing_by = None;
        Reply::done()
    }

    /// Closes `pane` as a person's close would, unless a field of its record that `expect` names
    /// has changed: checked here, under the lock the pane closes with. The episodes a guard
    /// names are the caller's to check first.
    pub(crate) fn close_expecting(
        &mut self,
        pane: &str,
        expect: &Expect,
    ) -> Result<(), zeno_verbs::Ending> {
        use zeno_verbs::{Detail, Ending, Reason};

        let Some(index) = self.pane_index(pane) else {
            return Err(Ending::refused(Reason::NoPane));
        };
        let facts = close_facts(&self.panes[index].record);
        expect.check(&facts).map_err(Ending::guard)?;
        let reply = self.close_pane(pane, "", None);
        if reply.outcome == proto::Outcome::Done {
            Ok(())
        } else {
            Err(Ending::refused(Reason::Busy).with(Detail::Explanation { message: reply.reason }))
        }
    }

    /// Closes a pane for the code of its type, if the code that asked `is_current` still. Code is
    /// started and stopped under the session's lock, so none that has been replaced closes what its
    /// successor runs in.
    pub(crate) fn close_for_type(&mut self, pane: &str, is_current: impl FnOnce() -> bool) {
        if !is_current() {
            log::info("daemon.type.close_dropped", fields! { "pane" => pane });
            return;
        }
        if let Err(ending) = self.close_expecting(pane, &Expect::default()) {
            log::warn(
                "daemon.type.close_refused",
                fields! {
                    "pane" => pane,
                    "why" => format!("{ending:?}"),
                    "impact" => "the pane stays open, and the code of its type runs on",
                    "check" => "whether helpers of the pane's agent are still at work",
                },
            );
        }
    }

    /// The panes closed since this was last asked, oldest first.
    pub(crate) fn take_closes(&mut self) -> Vec<Close> {
        self.closes.drain(..).collect()
    }

    /// Puts back `closes`, taken by [`Session::take_closes`] and not recorded, ahead of any since.
    pub(crate) fn requeue_closes(&mut self, closes: Vec<Close>) {
        for close in closes.into_iter().rev() {
            self.closes.push_front(close);
        }
        self.closes.truncate(CLOSES_KEPT);
    }

    /// A pane's process ended. Nothing to do if the pane was already closed.
    pub(super) fn ended(&mut self, serial: u64, status: Option<i32>) {
        // The pane is the new daemon's now, and so is saying it ended.
        if self.replacing == Replacing::HandedOff {
            return;
        }
        let Some(index) = self.panes.iter().position(|pane| pane.serial == serial) else { return };
        let name = self.panes[index].record.pane.clone();
        log::info(
            "daemon.pane.exited",
            fields! { "pane" => name, "status" => format!("{status:?}") },
        );
        self.remove(&name, proto::CloseReason::Exited, status);
    }

    pub(super) fn remove(
        &mut self,
        pane: &str,
        reason: proto::CloseReason,
        exit_status: Option<i32>,
    ) {
        let tab_event = self.lift(pane);
        self.emit(tab_event);
        self.forget(pane, reason, exit_status);
    }

    fn release_callsign(&mut self, closed: &proto::Pane) {
        if let Some(callsign) = closed.callsign.clone() {
            self.released.push_back(callsign);
            if self.released.len() > RELEASED_CALLSIGNS {
                self.released.pop_front();
            }
        }
    }

    /// Drops a pane that is in no tree any more, and hangs it up.
    pub(super) fn forget(
        &mut self,
        pane: &str,
        reason: proto::CloseReason,
        exit_status: Option<i32>,
    ) {
        let Some(index) = self.pane_index(pane) else { return };
        let mut removed = self.panes.remove(index);
        self.withdraw_questions_of(pane);
        self.plugin_placements.remove(pane);
        // A pane closed by a daemon that stops or hands over comes back, to the place it had.
        if !self.stopping && !self.replacing.is_frozen() {
            self.window_float_closed(&removed.record);
        }
        // A pane closed by a daemon that stops or hands over comes back, so what it has queued
        // is not ended `no_pane`: the record of each stays as it is, for the next daemon to end
        // as a restart does. If a pane exits while a handoff is still under way, hold its closed
        // endings until the handoff is decided so a failed handoff still ends its verbs.
        if !self.stopping
            && self.replacing != Replacing::HandedOff
            && let Some(terminal) = removed.body.terminal_mut()
        {
            terminal.compaction.pane_closed();
            terminal.ready.pane_closed();
            let events = terminal.compaction.take_events();
            let ready = terminal.ready.take_ended();
            if !self.replacing.is_frozen() {
                self.verb_events(pane, events);
                self.ready_lines_ended(pane, ready);
            } else if !events.is_empty() || !ready.is_empty() {
                self.deferred_verb_endings.push((pane.to_string(), events, ready));
            }
        }
        self.delegations.remove_pane(pane);
        // A daemon that stops or hands over closes its panes without ending anything: they come
        // back, with their waits, from what it wrote or hands on.
        if !self.stopping && !self.replacing.is_frozen() {
            self.end_waits_on_unavailable_sender(pane, crate::messages::Over::SenderClosed);
        }
        self.release_callsign(&removed.record);
        let ending = !self.stopping && !self.replacing.is_frozen();
        let at_ms = clock::now_ms();
        let closing = ending.then(|| removed.episodes.closing());
        if ending {
            self.tell_sender_closed(pane);
            let asked = self.closing_by.take_if(|closing| closing.pane == pane);
            let said = asked.is_some();
            let (by, linked_author) =
                asked.map_or((None, None), |asked| (Some(asked.by), asked.linked_author));
            // A helper closed with no agent saying it asked is taken as its parent's close.
            let by = by.or_else(|| {
                removed.record.parent.clone().filter(|_| reason == proto::CloseReason::Requested)
            });
            self.closed_by.clone_from(&by);
            self.closes.push_back(Close {
                pane: pane.to_string(),
                callsign: removed.record.callsign.clone(),
                by,
                linked_author,
                asked: said,
                at_ms,
            });
            if self.closes.len() > CLOSES_KEPT {
                self.closes.pop_front();
            }
        }
        let parent = &removed.record;
        if let Some(number) = closing {
            if let Some(closed) = self.closed.iter_mut().find(|closed| closed.pane.name == pane) {
                closed.pane.episodes.closed(number);
            }
            let called = parent.name_or_callsign();
            self.orphan(&parent.pane, called, Some(number), at_ms);
        }
        removed.mark_closed();
        self.tell_type_news(&removed);
        if let Some(terminal) = removed.body.terminal() {
            sync_last_input(&mut removed.record, &terminal.io);
            if let Some(cached) = self.api_panes.get_mut(pane) {
                cached.last_input_at_ms = removed.record.last_input_at_ms;
            }
        }
        let remembered = self
            .closed
            .iter()
            .find(|closed| closed.pane.name == pane)
            .map(persist::ClosedPane::record);
        let reopenable = remembered.is_some();
        if let Some(terminal) = removed.body.terminal_mut() {
            // A daemon stopping or handing over brings its panes back, as a reopen does.
            if !ending || reopenable {
                terminal.last_save = self.scrollback.closing(pane);
            }
        }
        self.record_closed(pane, exit_status);
        self.emit(Payload::PaneClosed(proto::PaneClosed {
            pane: pane.to_string(),
            reason: reason.into(),
            exit_status,
            remembered,
            closing,
            at_ms: ending.then_some(at_ms),
        }));
        // Nothing can bring it back, so what the plugins keep for it goes now rather than when a
        // reopen runs out. A daemon stopping or handing over brings its panes back.
        if ending && !reopenable {
            self.forget_pane(pane);
        }
        let reason = match reason {
            proto::CloseReason::Exited => proto::DetachReason::Exited,
            _ => proto::DetachReason::Closed,
        };
        self.deferred.push(Deferred::HangUp(Box::new(removed), reason));
    }

    fn tell_sender_closed(&self, pane: &str) {
        let links = self.peers.speaking(proto::version::PEER_SENDER_CLOSES);
        if links.is_empty() {
            return;
        }
        let joined = poison::lock(&self.joined, "daemon.messages.joined");
        let participants = joined
            .values()
            .filter(|known| known.pane.as_deref() == Some(pane))
            .map(|known| known.name.clone())
            .collect();
        let closed = proto::PeerSenderClosed { pane: pane.to_string(), participants };
        for link in links {
            link.tell_sender_closed(closed.clone());
        }
    }

    pub(crate) fn rename_pane(&mut self, rename: pane_request::Rename) -> Reply {
        let Some(index) = self.pane_index(&rename.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", rename.pane));
        };
        let record = &self.panes[index].record;
        if record.name == rename.name && !record.name_from_session {
            return Reply::already();
        }
        let given = given_name(rename.name.as_deref());
        if let Some(given) = given
            && let Some(taken) = self.name_taken(given, &rename.pane)
        {
            return taken;
        }
        let record = &mut self.panes[index].record;
        relabel(record, rename.name, LabelFrom::Given);
        let record = record.clone();
        let pane = &mut self.panes[index];
        if let Some(terminal) = pane.body.terminal_mut() {
            terminal.session_name.named(&record.pane, record.name.as_deref());
        }
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    pub(crate) fn quiet(&mut self, quiet: &pane_request::Quiet) -> Reply {
        let Some(index) = self.pane_index(&quiet.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", quiet.pane));
        };
        let record = &mut self.panes[index].record;
        if record.quiet == quiet.quiet {
            return Reply::already();
        }
        record.quiet = quiet.quiet;
        let record = record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    /// Starts what the pane's type runs again, with what it saved or, to `start_over`, without.
    pub(crate) fn restart_type(&mut self, pane: &str, start_over: bool) -> Reply {
        let Some(index) = self.pane_index(pane) else {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        };
        let held = &self.panes[index];
        if held.view.as_ref().is_some_and(|view| self.types.awaits(view.identity())) {
            return Reply::refused(STILL_LOADING);
        }
        let runs = held.view.as_ref().zip(held.record.content()).is_some_and(|(view, content)| {
            !matches!(self.types.code_for(view.identity(), content), Ok(None))
        });
        if !runs {
            return Reply::refused(format!(
                "nothing runs in {} for its type, so there is nothing to restart",
                held.record.name_or_callsign().unwrap_or(pane)
            ));
        }
        // A key on its way from there was pressed for the run this would end.
        if self.predecessor_sends_keys {
            return Reply::refused(super::PREDECESSOR_STAYS);
        }
        self.start_view(index, start_over).map_or_else(Reply::refused, |()| Reply::done())
    }

    pub(crate) fn set_pane_color(&mut self, set: &pane_request::SetColor) -> Reply {
        let Some(index) = self.pane_index(&set.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", set.pane));
        };
        let color = match parse_color(set.color.as_deref().unwrap_or("none")) {
            Ok(color) => color,
            Err(why) => return Reply::refused(why),
        };
        let record = &mut self.panes[index].record;
        if record.color == color {
            return Reply::already();
        }
        record.color = color;
        let record = record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    pub(crate) fn changes_canvas(&self, service: &Service) -> bool {
        match service {
            Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::Close(close)),
            }) => self.find_pane(&close.pane).is_ok_and(|pane| pane.body.canvas().is_some()),
            Service::Tab(proto::TabRequest {
                request: Some(tab_request::Request::Close(close)),
            }) => {
                self.tab_index(&close.tab).is_some_and(|index| {
                    self.tabs[index].layout.local_members().into_iter().any(|pane| {
                        self.find_pane(pane).is_ok_and(|pane| pane.body.canvas().is_some())
                    })
                })
            }
            Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::Stop(_)),
            }) => true,
            _ => false,
        }
    }

    pub(crate) fn emit_canvas(&self, asked: proto::EmitCanvas) -> Reply {
        use prost::Message;

        if let Err(why) = zeno_core::canvas::validate_event(&asked.name, &asked.data_json) {
            return Reply::refused(why);
        }
        if let Some(why) = self.unavailable() {
            return Reply::refused(why);
        }
        let pane = match self.find_pane(&asked.pane) {
            Ok(pane) => pane,
            Err(refused) => return refused,
        };
        let Some(canvas) =
            pane.record.canvas().filter(|canvas| canvas.kind() == proto::CanvasKind::Html)
        else {
            return Reply::refused(format!("pane {} does not hold an HTML canvas", asked.pane));
        };
        let message = proto::ControlMessage {
            message: Some(proto::control_message::Message::CanvasEvent(proto::CanvasEvent {
                event: Some(asked),
                revision: canvas.revision,
            })),
        };
        let frame: Arc<[u8]> = message.encode_to_vec().into();
        let mut queued = false;
        for subscriber in &self.subscribers {
            if self.canvas_subscribers.contains(&subscriber.id) {
                queued |= subscriber.try_push(Arc::clone(&frame));
            }
        }
        if queued {
            Reply::done()
        } else {
            Reply::refused("no attached app could accept the canvas event")
        }
    }

    /// Hands the app that runs `core.` actions an ask for a picture of the canvas `pane`, or
    /// says why there is nobody to ask, in words for the program that asked.
    pub(crate) fn hand_canvas_screenshot(
        &self,
        pane: &str,
        full_page: bool,
    ) -> Result<crate::core_actions::Handed, (zeno_verbs::Reason, String)> {
        let (minor, doing) = if full_page {
            (proto::version::CANVAS_SCROLLS, "picture a whole page")
        } else {
            (proto::version::CANVAS_SCREENSHOTS, "picture a canvas")
        };
        let (pane, runner) = self.canvas_runner(pane, minor, doing)?;
        let ask = proto::TakeCanvasScreenshot { asked: 0, pane, full_page };
        crate::core_actions::CoreActions::hand_screenshot(&self.core_actions, &runner, ask)
            .ok_or_else(window_not_sent)
    }

    /// Hands the app that runs `core.` actions an ask to scroll the canvas `asked` names, or says
    /// why there is nobody to ask.
    pub(crate) fn hand_canvas_scroll(
        &self,
        mut asked: proto::ScrollCanvas,
    ) -> Result<crate::core_actions::Handed, (zeno_verbs::Reason, String)> {
        let (pane, runner) =
            self.canvas_runner(&asked.pane, proto::version::CANVAS_SCROLLS, "scroll a canvas")?;
        asked.pane = pane;
        crate::core_actions::CoreActions::hand_scroll(&self.core_actions, &runner, asked)
            .ok_or_else(window_not_sent)
    }

    /// The canvas `pane`'s id, and the app to ask about its page: one that speaks at least
    /// protocol 1.`minor`, which `doing` needs.
    fn canvas_runner(
        &self,
        pane: &str,
        minor: u32,
        doing: &str,
    ) -> Result<(String, Outbox), (zeno_verbs::Reason, String)> {
        use zeno_verbs::Reason;

        if let Some(why) = self.unavailable() {
            return Err((Reason::Cannot, why.to_string()));
        }
        let Some(index) = self.pane_index(pane) else {
            return Err((Reason::NoPane, format!("no pane {pane} on this daemon")));
        };
        if self.panes[index].body.canvas().is_none() {
            return Err((
                Reason::Invalid,
                format!(
                    "pane {pane} is not a canvas; only a canvas has a page to picture or scroll"
                ),
            ));
        }
        if self.panes[index].record.canvas().is_some_and(|canvas| canvas.revision == 0) {
            return Err((Reason::Cannot, canvas::nothing_written_refusal(pane)));
        }
        let Some(runner) = self.core_action_runner_speaking(minor) else {
            let why = if self.core_action_runner_speaking(0).is_some() {
                format!(
                    "the Zeno window attached to this daemon is too old to {doing}, so nothing was \
                     done; update Zeno on the machine it runs on"
                )
            } else {
                format!(
                    "only the Zeno window that draws a canvas can {doing}, and none is attached to \
                     this daemon; nothing was done"
                )
            };
            return Err((Reason::NeedsWindow, why));
        };
        Ok((self.panes[index].record.pane.clone(), runner))
    }

    /// Hands the workstation's app an ask for a picture of its window `window`, or says why there
    /// is nobody to ask, in words for the program that asked.
    pub(crate) fn hand_window_screenshot(
        &self,
        window: &str,
    ) -> Result<crate::core_actions::Handed, (zeno_verbs::Reason, String)> {
        use zeno_verbs::Reason;

        if let Some(why) = self.unavailable() {
            return Err((Reason::Cannot, why.to_string()));
        }
        let Some(workspace) = self.workspace() else {
            return Err((Reason::NeedsWindow, super::workspace::KEEPS_NONE.to_string()));
        };
        match workspace.windows.iter().find(|kept| kept.window_id == window) {
            None => return Err((Reason::NoWindow, format!("there is no window {window}"))),
            Some(kept) if !kept.open => {
                return Err((
                    Reason::NoWindow,
                    format!("{window} is closed, so it has no picture to take"),
                ));
            }
            Some(_) => {}
        }
        let runner = self.core_action_runner_on(true, proto::version::WINDOW_SCREENSHOTS);
        let Some(runner) = runner else {
            return Err((
                Reason::NeedsWindow,
                "a window is pictured by the Zeno app that draws it, and no app attached to this \
                 daemon can; nothing was taken"
                    .to_string(),
            ));
        };
        let ask = proto::TakeWindowScreenshot { asked: 0, window: window.to_string() };
        crate::core_actions::CoreActions::hand_window_screenshot(&self.core_actions, &runner, ask)
            .ok_or_else(window_not_sent)
    }

    /// Whether `pane` is a URL canvas, or `None` when this daemon does not run it.
    pub(crate) fn is_url_canvas(&self, pane: &str) -> Option<bool> {
        let record = &self.panes[self.pane_index(pane)?].record;
        Some(record.canvas().is_some_and(|canvas| canvas.kind() == proto::CanvasKind::Url))
    }

    /// Hands the app an ask to move the page of the URL canvas `asked` names, or says why there
    /// is nobody to ask.
    pub(crate) fn hand_canvas_navigation(
        &self,
        mut asked: proto::NavigateCanvas,
    ) -> Result<crate::core_actions::Handed, (zeno_verbs::Reason, String)> {
        use zeno_verbs::Reason;

        if let Some(why) = self.unavailable() {
            return Err((Reason::Cannot, why.to_string()));
        }
        let Some(index) = self.pane_index(&asked.pane) else {
            return Err((Reason::NoPane, format!("no pane {} on this daemon", asked.pane)));
        };
        if self.is_url_canvas(&asked.pane) == Some(false) {
            return Err((Reason::Cannot, format!("pane {} is not a URL canvas", asked.pane)));
        }
        asked.pane.clone_from(&self.panes[index].record.pane);
        let runner = self.navigation_runner()?;
        crate::core_actions::CoreActions::hand_navigation(&self.core_actions, &runner, asked)
            .ok_or_else(window_not_sent)
    }

    /// Hands the app an ask to open a URL in the browser, or says why there is nobody to ask.
    pub(crate) fn hand_open_url(
        &self,
        asked: proto::OpenUrl,
    ) -> Result<crate::core_actions::Handed, (zeno_verbs::Reason, String)> {
        if let Some(why) = self.unavailable() {
            return Err((zeno_verbs::Reason::Cannot, why.to_string()));
        }
        let runner = self.navigation_runner()?;
        crate::core_actions::CoreActions::hand_url(&self.core_actions, &runner, asked)
            .ok_or_else(window_not_sent)
    }

    fn navigation_runner(&self) -> Result<Outbox, (zeno_verbs::Reason, String)> {
        self.core_action_runner_speaking(proto::version::PROGRAM_NAVIGATION).ok_or_else(|| {
            (
                zeno_verbs::Reason::NeedsWindow,
                "no Zeno window attached to this daemon can do this; nothing was done".to_string(),
            )
        })
    }

    pub(crate) fn canvas_target(&self, name: &str) -> Result<(u64, Arc<Canvas>), CanvasFailure> {
        if let Some(why) = self.unavailable() {
            return Err(CanvasFailure::unavailable(why));
        }
        let pane = self.find_pane(name).map_err(CanvasFailure::request)?;
        let canvas = pane
            .body
            .canvas()
            .ok_or_else(|| CanvasFailure::invalid(format!("pane {name} does not hold a canvas")))?;
        Ok((pane.serial, Arc::clone(canvas)))
    }

    pub(crate) fn canvas_record(&self, name: &str, serial: u64) -> Result<&proto::Canvas, Reply> {
        self.find_pane(name)
            .ok()
            .filter(|pane| pane.serial == serial)
            .and_then(|pane| pane.record.canvas())
            .ok_or_else(|| {
                Reply::not_there(format!("canvas {name} closed while the request waited"))
            })
    }

    pub(crate) fn canvas_changed(
        &mut self,
        name: &str,
        serial: u64,
        document: &Document,
    ) -> Result<(), Reply> {
        let before = self.canvas_record(name, serial)?;
        let metadata = document.metadata(before.opened_by.clone());
        if *before != metadata {
            let index = self.pane_index(name).expect("found this canvas");
            let pane = &mut self.panes[index];
            pane.record.kind = Some(proto::pane::Kind::Canvas(metadata));
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        Ok(())
    }

    /// Puts the id of the pane a report names in place of the callsign or given name it names
    /// it by, as the CLI reads a typed pane (`zeno_core::pane_address`), so a reporter can say
    /// `--pane otter`. A name no pane answers to is left as it is, and the report is then refused
    /// NOT_THERE; one several answer to, or one a renamed pane gave up, is refused saying so.
    pub(crate) fn resolve_report_pane(&self, service: &mut Service) -> Result<(), Reply> {
        let Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) = service
        else {
            return Ok(());
        };
        report.pane = self.resolve_pane_name(&report.pane)?;
        Ok(())
    }

    pub(crate) fn resolve_pane_name(&self, name: &str) -> Result<String, Reply> {
        use zeno_core::pane_address::{self, Address, Candidate};
        if self.pane_index(name).is_some() {
            return Ok(name.to_string());
        }
        // No machine: a report goes to the daemon holding the pane, so `otter@machine` asks
        // nothing a callsign alone does not.
        let candidates: Vec<Candidate<'_>> = self
            .panes
            .iter()
            .map(|pane| Candidate {
                pane: &pane.record.pane,
                name: pane.record.name_or_callsign(),
                callsign: pane.record.callsign.as_deref().filter(|word| !word.is_empty()),
                machine: "",
                former: &pane.record.former_names,
            })
            .collect();
        match pane_address::resolve(name, &candidates) {
            Address::Pane(id) => Ok(id),
            Address::AsTyped => Ok(name.to_string()),
            Address::Ambiguous(why) | Address::Renamed(why) => Err(Reply::refused(why)),
        }
    }

    pub(crate) fn resolve_plugin_pane(
        &self,
        name: &str,
        linked: &[(zeno_api::Pane, String)],
    ) -> Result<String, Reply> {
        use zeno_core::pane_address::{self, Address, Candidate};

        let local = self.panes.iter().map(|pane| Candidate {
            pane: &pane.record.pane,
            name: pane.record.name_or_callsign(),
            callsign: pane.record.callsign.as_deref(),
            machine: "local",
            former: &pane.record.former_names,
        });
        let remote = linked.iter().map(|(pane, machine)| Candidate {
            pane: &pane.pane,
            name: pane.name.as_deref(),
            callsign: pane.callsign.as_deref(),
            machine,
            former: &[],
        });
        let candidates: Vec<_> = local.chain(remote).collect();
        match pane_address::resolve(name, &candidates) {
            Address::Pane(id) => Ok(id),
            Address::AsTyped => Ok(name.to_owned()),
            Address::Ambiguous(why) | Address::Renamed(why) => Err(Reply::refused(why)),
        }
    }

    /// The pane other than `except` whose callsign is `callsign` here: one open, or one starting.
    pub(super) fn callsign_holder(&self, callsign: &str, except: &str) -> Option<&str> {
        self.panes
            .iter()
            .map(|pane| &pane.record)
            .find(|record| record.pane != except && record.callsign.as_deref() == Some(callsign))
            .map(|record| record.pane.as_str())
            .or_else(|| {
                self.naming.get(callsign).filter(|pane| *pane != except).map(String::as_str)
            })
    }

    /// Why a pane cannot be given `name`: another pane here has it as its callsign, which an
    /// address is matched to before any given name, so the name would never reach this pane.
    /// Given names may repeat.
    pub(super) fn name_taken(&self, name: &str, except: &str) -> Option<Reply> {
        self.callsign_holder(name, except).map(|holder| callsign_held(name, holder))
    }

    /// A callsign no pane here holds or is named, nor `besides`, the name the pane is being given,
    /// nor an agent here joined messaging by: a post to it would mean both. Nor a pane's id, which
    /// an address reaches before any callsign.
    ///
    /// Passed over while another is free: a word found in the pane's directory or its name, or
    /// in what any pane or tab here is called, runs in or shows, since `swan` would read as the
    /// project in a project called swan; the callsign of a pane closed recently, which a message
    /// or a person may still use for that pane; and one `elsewhere` says a pane on another of
    /// the window's machines holds, which would make the callsign mean two panes.
    pub(super) fn draw_callsign(
        &self,
        besides: Option<&str>,
        cwd: Option<&Path>,
        elsewhere: &[String],
    ) -> String {
        let joined = poison::lock(&self.joined, "daemon.messages.joined");
        let mut around: Vec<String> = Vec::new();
        around.extend(besides.map(str::to_string));
        around.extend(cwd.map(|cwd| cwd.display().to_string()));
        for pane in &self.panes {
            let record = &pane.record;
            around.extend([
                record.directory.clone(),
                record.title.clone(),
                record.type_title.clone(),
            ]);
            around.extend(record.name.clone());
        }
        around.extend(self.tabs.iter().filter_map(|tab| tab.label.text.clone()));
        let around = around.join("\n").to_lowercase();
        zeno_core::callsigns::draw(
            &self.callsign_pool(),
            |word| {
                besides == Some(word)
                    || self.pane_index(word).is_some()
                    || self.callsign_holder(word, "").is_some()
                    || self.panes.iter().any(|pane| pane.record.name.as_deref() == Some(word))
                    || joined.contains_key(word)
                    || self.closed.iter().any(|closed| {
                        closed.pane.callsign.as_deref() == Some(word)
                            || given_name(closed.pane.label.as_deref()) == Some(word)
                    })
            },
            |word| {
                around.contains(word)
                    || self.released.iter().any(|released| released == word)
                    || elsewhere.iter().any(|held| held == word)
                    || self.callsigns_elsewhere.iter().any(|held| held == word)
            },
        )
    }
}

fn window_not_sent() -> (zeno_verbs::Reason, String) {
    (
        zeno_verbs::Reason::Unreachable,
        "the Zeno window attached to this daemon could not be sent the ask, as its connection had \
         closed or fallen behind; nothing was done, and asking again is safe"
            .to_string(),
    )
}

fn quick_terminal_answer(pane: String) -> Reply {
    Reply {
        detail: Some(Box::new(Detail::QuickTerminal(proto::QuickTerminalPane { pane }))),
        ..Reply::done()
    }
}
