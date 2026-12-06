//! A pane's agent, driven the way a real one is: by what it paints.
//!
//! The daemon decides which agent a pane runs and what state it is in from the pane's
//! foreground process and its screen (MIP-3, section 8), and nothing can set either through the
//! protocol. So a test that needs a pane to be `working` or `blocked` runs the probe's fake
//! agent in it, under the name `claude` or one a test chooses, with an override manifest that
//! maps the markers the fake paints onto states - and tells the fake which state to paint.

use std::cell::RefCell;
use std::path::Path;

use muster_daemon_proto::{self as proto, input_event};

use crate::daemon::Daemon;
use crate::input::Input;
use crate::requests::{screen_text, snapshot, until_text};
use crate::until::until;

/// A shell script that paints `PROBE-STATE:<STATE>` and reads `working`, `blocked`, `idle`
/// or `quit`, one per line.
const FAKE_AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fake-agent/screen-agent");

/// Detection rules that read the fake agent's markers, with `@AGENT@` where its id goes. An
/// override replaces the built-in rules for its agent, which is safe because this daemon's home
/// is the test's own.
const MANIFEST: &str = include_str!("../fake-agent/manifest.toml");

/// The id the fake agent runs under unless a test chooses another: detection keys on the
/// foreground process's name, which is the name the fake is linked under.
pub(crate) const DEFAULT_AGENT: &str = "claude";

/// The fake agent's detection manifest under the id `agent`, for a test that lays out a daemon's
/// home itself.
pub fn fake_agent_manifest(agent: &str) -> String {
    MANIFEST.replace("@AGENT@", agent)
}

/// How the fake agent's harness is laid out in a daemon's home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Its manifest alone, as an override in `~/.muster/agent-detection/`.
    Override,
    /// A harness directory in `~/.muster/harnesses/`, with an `adapter.toml` whose install runs
    /// the directory's `install.sh` (which writes `$HOME/fake-agent-installed`) when `adapter`.
    Directory { adapter: bool },
    /// A harness directory whose manifest extends the fake agent's under the id `of`, which is
    /// laid out beside it as [`Layout::Directory`] with an adapter: a variant harness, as a fork
    /// of one is. Its own manifest reads `probe-state:blocked` as working, by the base's rule's
    /// id, and has no adapter of its own.
    Variant { of: &'static str },
}

/// The variant's manifest, with `@AGENT@` where its id goes and `@BASE@` its base's.
const VARIANT: &str = "id = \"@AGENT@\"\nextends = \"@BASE@\"\nversion = \"2026.12.4.1\"\n\
                       min_engine_version = 23\n\n[[rules]]\nid = \"probe_blocked\"\n\
                       state = \"working\"\npriority = 990\nregion = \"whole_recent\"\n\
                       contains = [\"probe-state:blocked\"]\n";

/// The manifest of a harness extending the fake agent's under the id `base`, with the id `agent`
/// ([`Layout::Variant`]).
pub fn variant_manifest(agent: &str, base: &str) -> String {
    VARIANT.replace("@AGENT@", agent).replace("@BASE@", base)
}

/// The fake agent's `adapter.toml`: installing runs the directory's own script.
const ADAPTER: &str = "contract = 1\nname = \"Fake Agent\"\nreports = true\n\n[install]\n\
                       run = [[\"{dir}/install.sh\"]]\n\
                       then = [\"The fake agent reports through its own hook command.\"]\n\n\
                       [inbox]\ntransport = \"unix-line\"\n\
                       environment = \"FAKE_AGENT_INBOX\"\n\
                       wake = '{\"to_the_fake_agent\":{text:json}}'\n";

/// The variable the fake agent's adapter declares its inbox in.
pub const FAKE_INBOX: &str = "FAKE_AGENT_INBOX";

/// What installing the fake agent's adapter runs.
const INSTALL: &str = "#!/bin/sh\necho installed > \"$HOME/fake-agent-installed\"\n";

/// Puts the manifest for `agent`, laid out as `layout` says, and the fake agent under that name,
/// into a daemon's home before it starts.
pub(crate) fn install(home: &Path, agent: &str, layout: Layout) {
    let muster = home.join(".muster");
    match layout {
        Layout::Override => {
            let detection = muster.join("agent-detection");
            std::fs::create_dir_all(&detection)
                .expect("the harness can make its detection directory");
            std::fs::write(detection.join(format!("{agent}.toml")), fake_agent_manifest(agent))
                .expect("the manifest is written");
        }
        Layout::Variant { of } => {
            install(home, of, Layout::Directory { adapter: true });
            let directory = muster.join("harnesses").join(agent);
            std::fs::create_dir_all(&directory)
                .expect("the harness can make the variant's directory");
            std::fs::write(directory.join("manifest.toml"), variant_manifest(agent, of))
                .expect("the variant's manifest is written");
        }
        Layout::Directory { adapter } => {
            let directory = muster.join("harnesses").join(agent);
            std::fs::create_dir_all(&directory)
                .expect("the harness can make its harness directory");
            std::fs::write(directory.join("manifest.toml"), fake_agent_manifest(agent))
                .expect("the manifest is written");
            if adapter {
                std::fs::write(directory.join("adapter.toml"), ADAPTER)
                    .expect("the adapter is written");
                let script = directory.join("install.sh");
                std::fs::write(&script, INSTALL).expect("the install script is written");
                std::fs::set_permissions(
                    &script,
                    std::os::unix::fs::PermissionsExt::from_mode(0o755),
                )
                .expect("the install script can be made runnable");
            }
        }
    }
    std::fs::create_dir_all(muster.join("bin")).expect("the harness can make its bin directory");
    std::os::unix::fs::symlink(FAKE_AGENT, muster.join("bin").join(agent))
        .expect("the fake agent is linked into the daemon's home");
}

impl Daemon {
    /// Starts the fake agent in `pane`, once its shell is at a prompt, and waits until it has
    /// painted and the daemon says it is idle.
    ///
    /// Waiting for the paint is not tidiness. The daemon names the agent as soon as its process
    /// is in the foreground, before the script has painted or started reading, and a command
    /// typed in that moment was not read for sixteen seconds.
    ///
    /// The daemon must be one [`Daemon::start_detecting`] started.
    pub fn run_agent(&self, pane: &str) {
        self.run_agent_with(pane, "", proto::AgentState::Idle);
    }

    /// [`Daemon::run_agent`], with the agent still starting as Claude Code starts: the first
    /// line typed into it fills its prompt and is not sent until a later Return.
    pub fn run_starting_agent(&self, pane: &str) {
        self.run_agent_with(pane, " starting", proto::AgentState::Idle);
    }

    /// [`Daemon::run_starting_agent`], with nothing typed into the agent shown until it has read
    /// a line: the screen of an agent slow to paint what somebody typed, held for as long as a
    /// test needs.
    pub fn run_starting_agent_unechoed(&self, pane: &str) {
        self.run_agent_with(pane, " starting unechoed", proto::AgentState::Idle);
    }

    /// [`Daemon::run_starting_agent`], with a line of its screen redrawn five times a second from
    /// its first frame, as an animated statusline is: a screen that is never still.
    pub fn run_starting_agent_animated(&self, pane: &str) {
        self.run_agent_with(pane, " starting animated", proto::AgentState::Idle);
    }

    /// [`Daemon::run_agent`], with the agent blocked at a question from its first frame, and
    /// waiting until detection has read it so.
    pub fn run_agent_at_a_dialog(&self, pane: &str) {
        self.run_agent_with(pane, " dialog", proto::AgentState::Blocked);
    }

    /// [`Daemon::run_agent`], with the agent's prompt showing a faint suggestion nobody typed.
    pub fn run_agent_with_a_suggestion(&self, pane: &str) {
        self.run_agent_with(pane, " placeholder", proto::AgentState::Idle);
    }

    /// [`Daemon::run_agent`], started with `arguments` as an agent is started with its flags.
    pub fn run_agent_with_arguments(&self, pane: &str, arguments: &str) {
        self.run_agent_with(pane, &format!(" {arguments}"), proto::AgentState::Idle);
    }

    fn run_agent_with(&self, pane: &str, arguments: &str, state: proto::AgentState) {
        let agent = self.agent_path();
        assert!(agent.exists(), "run_agent needs a daemon from Daemon::start_detecting");
        let mut control = self.connect();
        until_text(&mut control, pane, "$");
        type_line(self, pane, &format!("{}{arguments}", agent.display()));
        let painted =
            format!("PROBE-STATE:{}", state.as_str_name().trim_start_matches("AGENT_STATE_"));
        until_text(&mut control, pane, &painted);
        self.until_agent(pane, state);
    }

    /// Types `line` into `pane` with its Return: one of the fake agent's commands while it runs,
    /// or a command for the pane's shell.
    pub fn type_into(&self, pane: &str, line: &str) {
        type_line(self, pane, line);
    }

    /// Where the fake agent is installed, under the id it runs as, for a pane's shell to run it
    /// by path.
    pub fn agent_path(&self) -> std::path::PathBuf {
        self.root().join("home/.muster/bin").join(self.fake_agent())
    }

    /// Tells the fake agent in `pane` to be `working`, `blocked` or `idle`, and waits until
    /// the daemon says it is.
    pub fn set_agent_state(&self, pane: &str, state: proto::AgentState) {
        let command = match state {
            proto::AgentState::Working => "working",
            proto::AgentState::Blocked => "blocked",
            proto::AgentState::Idle => "idle",
            proto::AgentState::Unknown => panic!("the fake agent paints working, blocked or idle"),
        };
        type_line(self, pane, command);
        self.until_agent(pane, state);
    }

    /// Blocks the fake agent at once, with nothing typed into it: a dialog opened in the middle
    /// of a turn, over whatever sits unsent in its prompt. The daemon has one fake agent's
    /// process id written down, the last started.
    pub fn block_agent_unasked(&self) {
        self.signal_agent("-USR1");
    }

    /// Puts the fake agent back to work, with nothing typed into it: the dialog
    /// [`Daemon::block_agent_unasked`] opened, answered, and what sat unsent in its prompt still
    /// there.
    pub fn unblock_agent_unasked(&self) {
        self.signal_agent("-USR2");
    }

    /// Ends the fake agent's turn, with nothing typed into it: idle again, taking Returns again if
    /// it was discarding them, and whatever sat unsent in its prompt still there.
    pub fn end_turn_unasked(&self) {
        self.signal_agent("-ALRM");
    }

    fn signal_agent(&self, signal: &str) {
        let pid = std::fs::read_to_string(self.root().join("home/fake-agent-pid"))
            .expect("the fake agent wrote down its process id");
        let status = std::process::Command::new("kill")
            .args([signal, pid.trim()])
            .status()
            .expect("kill runs");
        assert!(status.success(), "the fake agent could not be signalled");
    }

    /// Waits until the daemon says the fake agent in `pane` is in `state`, or fails saying what
    /// it said instead and what the pane showed.
    pub fn until_agent(&self, pane: &str, state: proto::AgentState) {
        let control = RefCell::new(self.connect());
        let last = RefCell::new(None);
        until(
            &format!("{pane}'s agent to be {state:?}"),
            || {
                let record = snapshot(&mut control.borrow_mut())
                    .panes
                    .into_iter()
                    .find(|p| p.pane == pane)
                    .map(|record| (record.harness.clone(), record.agent_state()));
                let reached = record.as_ref().is_some_and(|(agent, now)| {
                    agent.as_deref() == Some(self.fake_agent()) && *now == state
                });
                *last.borrow_mut() = record;
                reached
            },
            || {
                let was = match last.borrow().as_ref() {
                    Some((agent, now)) => format!("it was {agent:?} {now:?}"),
                    None => format!("the daemon had no pane {pane}"),
                };
                format!("{was}, {}", screen_text(&mut control.borrow_mut(), pane))
            },
        );
    }
}

fn type_line(daemon: &Daemon, pane: &str, text: &str) {
    Input::connect(daemon.socket_path()).send(
        pane,
        input_event::Input::Send(input_event::Send {
            text: text.to_string(),
            enter: true,
            ..Default::default()
        }),
    );
}
