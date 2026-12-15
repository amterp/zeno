//! A pane's agent, driven the way a real one is: by what it paints.
//!
//! The daemon decides which agent a pane runs and what state it is in from the pane's
//! foreground process and its screen (MIP-3, section 8; Fencil:
//! daemon-agent-detection-and-reports), and nothing can set either through the
//! protocol. So a test that needs a pane to be `working` or `blocked` runs the probe's fake
//! agent in it, under the name `claude` or one a test chooses, with an override manifest that
//! maps the markers the fake paints onto states - and tells the fake which state to paint.

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use muster_daemon_proto::{self as proto, pane_request};

use crate::daemon::Daemon;
use crate::requests::{expect, pane as pane_service, screen_text, snapshot, until_text};
use crate::until::until;

/// A shell script that paints `PROBE-STATE:<STATE>` and reads `working`, `blocked`, `idle`
/// or `quit`, one per line.
pub const FAKE_AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fake-agent/screen-agent");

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

/// How long detection leaves a new agent's screen unjudged.
const STARTUP_GRACE: Duration = Duration::from_secs(3);

/// How long a dialog has to have shown before its agent is said to be blocked.
const DIALOG_SETTLE: Duration = Duration::from_millis(300);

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
                       [wake_socket]\ntransport = \"unix-line\"\n\
                       environment = \"FAKE_AGENT_WAKE_SOCKET\"\n\
                       wake = '{\"to_the_fake_agent\":{text:json}}'\n";

/// The variable the fake agent's adapter declares its wake socket in.
pub const FAKE_WAKE_SOCKET: &str = "FAKE_AGENT_WAKE_SOCKET";

/// What installing the fake agent's adapter runs.
const INSTALL: &str = "echo installed > \"$HOME/fake-agent-installed\"\n";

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
                crate::write_local_script(&script, INSTALL);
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
    /// The daemon must be one [`Daemon::start_detecting`] started, or [`Daemon::start_held`]. A
    /// held clock is moved on three seconds, for which detection does not judge a new agent.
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

    /// [`Daemon::run_starting_agent_unechoed`], with the first line the agent reads left out of
    /// its screen too, until [`Daemon::paint_agent`]: a prompt that reads empty while a line sits
    /// in it unsent.
    pub fn run_starting_agent_unpainted(&self, pane: &str) {
        self.run_agent_with(pane, " starting unechoed unpainted", proto::AgentState::Idle);
    }

    /// Waits until the agent [`Daemon::run_starting_agent_unpainted`] started has read its first
    /// line, which it has not painted.
    pub fn until_agent_drafted(&self) {
        let drafted = self.root().join("home/fake-agent-drafted");
        until("the fake agent to read its first line", || drafted.exists(), ());
    }

    /// Has the agent [`Daemon::run_starting_agent_unpainted`] started paint the line it read.
    pub fn paint_agent(&self) {
        std::fs::write(self.root().join("home/fake-agent-paint"), "")
            .expect("the harness can write into the daemon's home");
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
        self.until_agent_started(pane, state);
    }

    /// Waits as [`Daemon::run_agent`] does for a fake agent the test did not type the command of,
    /// such as one a restart resumed, until the daemon says it is in `state`. What the pane showed
    /// before the agent started must not have said `state` too.
    pub fn until_agent_started(&self, pane: &str, state: proto::AgentState) {
        let painted = painted(state);
        let control = RefCell::new(self.connect());
        until(
            &format!("{pane} to paint {painted}"),
            || screen_text(&mut control.borrow_mut(), pane).contains(&painted),
            || {
                format!(
                    "{}\n{}",
                    screen_text(&mut control.borrow_mut(), pane),
                    descendant_process_states()
                )
            },
        );
        if self.is_held() {
            until(&format!("{pane}'s agent to be found"), || self.agent(pane).is_some(), ());
            self.advance(STARTUP_GRACE);
        }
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
        // A Return typed at a dialog has the daemon say its agent works before the agent has drawn
        // that, with the dialog still on the screen for a next one to be taken for.
        if self.is_held() {
            until_text(&mut self.connect(), pane, &painted(state));
        }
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

    /// Starts a turn in the fake agent, with nothing typed into it: a turn started by the line
    /// its prompt last sent, which only the agent knows it took.
    pub fn start_turn_unasked(&self) {
        self.signal_agent("-USR2");
    }

    /// Ends the fake agent's turn, with nothing typed into it: idle again, taking Returns again if
    /// it was discarding them, and whatever sat unsent in its prompt still there.
    pub fn end_turn_unasked(&self) {
        self.signal_agent("-ALRM");
    }

    /// Has the fake agent take Returns again, with nothing typed into it, if it was `heedless`.
    pub fn heed_returns_unasked(&self) {
        self.signal_agent("-VTALRM");
    }

    /// Has the fake agent read what is typed into it again, if it was `deaf`.
    pub fn hear_again_unasked(&self) {
        self.signal_agent("-PROF");
    }

    /// Signals the fake agent, and waits until it has done what the signal asks of it.
    fn signal_agent(&self, signal: &str) {
        let home = self.root().join("home");
        let pid = std::fs::read_to_string(home.join("fake-agent-pid"))
            .expect("the fake agent wrote down its process id");
        let handled = || {
            std::fs::read_to_string(home.join("fake-agent-signalled"))
                .map_or(0, |signals| signals.lines().count())
        };
        let before = handled();
        let status = std::process::Command::new("kill")
            .args([signal, pid.trim()])
            .status()
            .expect("kill runs");
        assert!(status.success(), "the fake agent could not be signalled");
        until(&format!("the fake agent to act on {signal}"), || handled() > before, ());
    }

    /// Waits until the daemon says the fake agent in `pane` is in `state`, or fails saying what
    /// it said instead and what the pane showed. To reach blocked, a held clock is moved on 300 ms,
    /// for which a dialog has to show first. A held daemon has also done all it does about the
    /// state, so one it passes through is not missed.
    pub fn until_agent(&self, pane: &str, state: proto::AgentState) {
        if self.is_held() && state == proto::AgentState::Blocked && self.agent(pane) != Some(state)
        {
            until_text(&mut self.connect(), pane, &painted(state));
            self.advance(DIALOG_SETTLE);
        }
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
                format!(
                    "{was}, {}\n{}\n{}",
                    screen_text(&mut control.borrow_mut(), pane),
                    self.last_heard(),
                    descendant_process_states()
                )
            },
        );
        if self.is_held() {
            self.settle();
        }
    }

    /// The last lines the daemon's fake agents read, for a failure to print: whether a command that
    /// was typed was read tells a lost line from one the screen does not show.
    fn last_heard(&self) -> String {
        let heard = std::fs::read_to_string(self.root().join("home/fake-agent-heard"));
        let heard = heard.unwrap_or_default();
        let lines: Vec<&str> = heard.lines().collect();
        format!("the fake agents last read {:?}", &lines[lines.len().saturating_sub(5)..])
    }

    /// The state the daemon says the fake agent in `pane` is in, once it has found it there.
    fn agent(&self, pane: &str) -> Option<proto::AgentState> {
        let panes = snapshot(&mut self.connect()).panes;
        let record = panes.into_iter().find(|record| record.pane == pane)?;
        (record.harness.as_deref() == Some(self.fake_agent())).then(|| record.agent_state())
    }
}

/// What the fake agent's screen shows while it is in `state`.
fn painted(state: proto::AgentState) -> String {
    format!("PROBE-STATE:{}", state.as_str_name().trim_start_matches("AGENT_STATE_"))
}

/// By a control connection, which answers once the line is queued for the pane. An input connection
/// answers nothing, so two lines typed on two of them can land in either order, and one the daemon
/// dropped is never heard of.
#[track_caller]
fn type_line(daemon: &Daemon, pane: &str, text: &str) {
    let send = pane_request::Send {
        pane: pane.to_string(),
        text: text.to_string(),
        enter: true,
        ..Default::default()
    };
    let send = pane_service(pane_request::Request::Send(send));
    expect(&mut daemon.connect(), send, proto::Outcome::Done);
}

struct ProcessRow {
    process_id: u32,
    parent_id: u32,
    group_id: String,
    foreground_group_id: String,
    stat: String,
    wchan: String,
    etime: String,
    command: String,
}

fn walk_descendants(
    process_id: u32,
    depth: usize,
    rows: &[ProcessRow],
    children: &std::collections::BTreeMap<u32, Vec<usize>>,
    out: &mut Vec<String>,
) {
    let Some(indices) = children.get(&process_id) else {
        return;
    };
    for &idx in indices {
        let row = &rows[idx];
        let indent = "  ".repeat(depth);
        out.push(format!(
            "{indent}pid={} ppid={} pgid={} tpgid={} stat={} wchan={} etime={} cmd={}",
            row.process_id,
            row.parent_id,
            row.group_id,
            row.foreground_group_id,
            row.stat,
            row.wchan,
            row.etime,
            row.command
        ));
        walk_descendants(row.process_id, depth + 1, rows, children, out);
    }
}

/// Snapshot of every process descended from the current test process, with its OS state,
/// process group, foreground terminal process group, wait channel, elapsed time, and command.
/// Printed on fake-agent detection timeouts so a future failure shows whether the agent was
/// running, stopped by a signal, or waiting on a child or kernel channel.
pub fn descendant_process_states() -> String {
    descendant_process_states_of(std::process::id())
}

fn descendant_process_states_of(root_pid: u32) -> String {
    let output = match std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,tpgid=,stat=,wchan=,etime=,command="])
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            return format!(
                "process states unavailable (ps exited {}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Err(error) => return format!("process states unavailable (ps failed: {error})"),
    };

    let mut rows = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        let (
            Some(process_id),
            Some(parent_id),
            Some(group_id),
            Some(foreground_group_id),
            Some(stat),
            Some(wchan),
            Some(etime),
        ) = (
            parts.next().and_then(|s| s.parse::<u32>().ok()),
            parts.next().and_then(|s| s.parse::<u32>().ok()),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            continue;
        };
        let command = parts.collect::<Vec<_>>().join(" ");
        rows.push(ProcessRow {
            process_id,
            parent_id,
            group_id: group_id.to_string(),
            foreground_group_id: foreground_group_id.to_string(),
            stat: stat.to_string(),
            wchan: wchan.to_string(),
            etime: etime.to_string(),
            command,
        });
    }

    let mut children: std::collections::BTreeMap<u32, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (idx, row) in rows.iter().enumerate() {
        children.entry(row.parent_id).or_default().push(idx);
    }

    let mut lines = Vec::new();
    walk_descendants(root_pid, 0, &rows, &children, &mut lines);
    if lines.is_empty() {
        format!("no descendant processes of pid {root_pid}")
    } else {
        format!("descendant processes of pid {root_pid}:\n{}", lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendant_process_states_lists_spawned_child_with_state() {
        let mut child =
            std::process::Command::new("/bin/sleep").arg("5").spawn().expect("sleep should spawn");
        let pid = child.id();
        let report = descendant_process_states();
        let _ = child.kill();
        let _ = child.wait();
        let expected_pid = format!("pid={pid} ");
        assert!(report.contains(&expected_pid), "expected {expected_pid} in:\n{report}");
        assert!(report.contains("stat="), "expected stat= in:\n{report}");
        assert!(report.contains("sleep"), "expected sleep in:\n{report}");
    }
}
