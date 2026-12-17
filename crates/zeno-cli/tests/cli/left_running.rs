//! Who `zeno msg` is from when no agent is above the process that runs it: a job an agent left
//! running, whose parents have gone, and everything a person runs in a pane's shell.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use zeno_daemon_proto as proto;
use zeno_harness::requests::{create, in_new_tab, make, until_text};
use zeno_harness::{Daemon, until_some};

/// Where Claude Code says a session's wake socket is, to everything the session starts.
const WAKE_SOCKET: &str = "CLAUDE_CODE_MESSAGING_SOCKET";

const PROCESS_MARKERS: [&str; 3] =
    ["CODEX_THREAD_ID", "OPENCODE_PID", "ANTIGRAVITY_CONVERSATION_ID"];

/// A wake socket whose session has ended.
const GONE: &str = "/tmp/zeno-test/no-session.sock";

/// A daemon with `p1` at its shell, and the scripts its processes run.
struct Panes {
    daemon: Daemon,
    asks: PathBuf,
    leaves: PathBuf,
}

impl Panes {
    fn start() -> Panes {
        let daemon = Daemon::start_detecting();
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        until_text(&mut control, "p1", "$");

        let root = daemon.root().display();
        let cli = env!("CARGO_BIN_EXE_zeno");
        // `asks GROUP [nameless]` joins GROUP, naming no pane if `nameless`, once `asks-GROUP` is
        // there, and leaves what came of it in `asked-GROUP`.
        let asks = daemon.root().join("asks");
        let script = format!(
            "[ \"$2\" = nameless ] && unset ZENO_PANE\n\
             until [ -e '{root}/asks-'$1 ]; do sleep 0.02; done\n\
             '{cli}' msg join --group \"$1\" >'{root}/said-'$1 2>&1\n\
             echo \"exit $?\" >>'{root}/said-'$1\n\
             mv '{root}/said-'$1 '{root}/asked-'$1\n"
        );
        std::fs::write(&asks, script).unwrap();
        // `leaves subshell|nohup GROUP [nameless]` leaves an `asks` running whose parent has gone.
        let leaves = daemon.root().join("leaves");
        let script = format!(
            "how=$1 parent=$$\n\
             shift\n\
             orphaned() {{ while kill -0 $parent 2>/dev/null; do sleep 0.02; done; }}\n\
             case $how in\n\
             subshell) (orphaned; sh '{asks}' \"$@\") & ;;\n\
             nohup) (trap '' HUP; orphaned; exec nohup sh '{asks}' \"$@\" >/dev/null 2>&1) & ;;\n\
             esac\n",
            asks = asks.display()
        );
        std::fs::write(&leaves, script).unwrap();
        Panes { daemon, asks, leaves }
    }

    /// Has the `asks` for `group` ask, and says who it was taken for.
    fn asked(&self, group: &str) -> String {
        std::fs::write(self.daemon.root().join(format!("asks-{group}")), "").unwrap();
        let outcome = self.daemon.root().join(format!("asked-{group}"));
        let outcome = until_some(&format!("a process to ask to join {group}"), || {
            std::fs::read_to_string(&outcome).ok()
        });
        let who = self.zeno(&[], &["msg", "--json", "who", "--group", group]);
        let who: Value = serde_json::from_slice(&who.stdout).unwrap_or_default();
        let members = who["members"].as_array().cloned().unwrap_or_default();
        match &members[..] {
            [member] => member["name"].as_str().unwrap_or_default().to_string(),
            _ => panic!("{group} holds not one member but {who}; the join said: {outcome}"),
        }
    }

    /// `zeno` run outside every pane.
    fn zeno(&self, environment: &[(&str, &str)], arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", self.daemon.root().join("home"))
            .env("ZENO_DAEMON_SOCKET", self.daemon.socket_path())
            .envs(environment.iter().copied())
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    }

    fn hand_over(&mut self) {
        let replaced = self.daemon.replace(None);
        assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    }
}

/// A process an agent started is still in its pane's session once its parents have gone, which is
/// all there is to say whose it is.
#[test]
fn a_job_an_agent_leaves_running_is_the_agents() {
    let panes = Panes::start();
    panes.daemon.run_agent("p1");
    for how in ["subshell", "nohup"] {
        let leaves = panes.leaves.display();
        panes.daemon.type_into("p1", &format!("hook-run sh {leaves} {how} {how} nameless"));
        assert_eq!(panes.asked(how), "p1", "left by {how}");
    }
}

/// Claude Code starts each command in a session of its own, so nothing about what it leaves
/// running says which pane that came from once the agent has gone. Its environment still holds
/// the wake socket of a session that has ended.
#[test]
fn a_job_left_by_a_session_that_has_ended_is_not_the_persons() {
    let panes = Panes::start();
    let lead = ["msg", "--as", "lead", "join", "--group", "crew"];
    assert_eq!(panes.zeno(&[], &lead).status.code(), Some(0));

    let post: &[&str] = &["msg", "post", "--to", "lead", "approved"];
    let join: &[&str] = &["msg", "join", "--group", "crew"];
    let read: &[&str] = &["msg", "read"];
    let outside: &[(&str, &str)] = &[(WAKE_SOCKET, GONE)];
    // Its agent has left the pane, which is at its shell again.
    let in_a_pane: &[(&str, &str)] = &[(WAKE_SOCKET, GONE), ("ZENO_PANE", "p1")];
    for environment in [outside, in_a_pane] {
        for verb in [post, join, read] {
            let ran = panes.zeno(environment, verb);
            let complaint = String::from_utf8_lossy(&ran.stderr).to_string();
            assert_eq!(ran.status.code(), Some(1), "{environment:?} {verb:?}: {complaint}");
            assert!(complaint.contains(&format!("{WAKE_SOCKET} is set")), "{complaint}");
            assert!(complaint.contains("--as @human if you are the person"), "{complaint}");
        }
    }
    let who = panes.zeno(outside, &["msg", "--json", "who", "--group", "crew"]);
    let who: Value = serde_json::from_slice(&who.stdout).expect("anyone may ask who is in a group");
    assert_eq!(who["members"].as_array().map(Vec::len), Some(1), "{who}");

    // 6: posted, and nobody live heard it, since `lead` is a name and not a session.
    let as_the_person = ["msg", "--as", "@human", "post", "--to", "lead", "go ahead"];
    let ran = panes.zeno(outside, &as_the_person);
    assert_eq!(ran.status.code(), Some(6), "{}", String::from_utf8_lossy(&ran.stderr));
    let read = panes.zeno(&[], &["msg", "--as", "lead", "--json", "read"]);
    let read: Value = serde_json::from_slice(&read.stdout).expect("`msg read --json` is JSON");
    let entries: Vec<&Value> = read["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| group["entries"].as_array().into_iter().flatten())
        .filter(|entry| entry["body"].is_string())
        .collect();
    assert_eq!(entries.len(), 1, "{read}");
    assert_eq!(
        (&entries[0]["author"], &entries[0]["body"]),
        (&"@human".into(), &"go ahead".into())
    );
}

#[test]
fn a_job_marked_by_a_harness_cannot_implicitly_act_as_the_person() {
    let panes = Panes::start();
    for marker in PROCESS_MARKERS {
        for pane in [None, Some("p1")] {
            let mut environment = vec![(marker, "detached-job")];
            environment.extend(pane.map(|pane| ("ZENO_PANE", pane)));
            let ran = panes.zeno(&environment, &["msg", "join", "--group", "crew"]);
            let complaint = String::from_utf8_lossy(&ran.stderr);
            assert_eq!(ran.status.code(), Some(1), "{marker} {pane:?}: {complaint}");
            assert!(complaint.contains(&format!("{marker} is set")), "{complaint}");
            assert!(!complaint.contains("detached-job"), "{complaint}");
        }
        let ran = panes.zeno(
            &[(marker, "detached-job")],
            &["msg", "--as", "@human", "join", "--group", "crew"],
        );
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    }
}

/// With no agent in the pane, whatever is run from its shell is the person's: in the background,
/// left running once its parents have gone, and naming no pane.
#[test]
fn a_job_a_person_leaves_running_in_a_pane_is_theirs() {
    let panes = Panes::start();
    let (asks, leaves) = (panes.asks.display(), panes.leaves.display());
    let jobs = [
        ("background", format!("sh {asks}"), "&"),
        ("nohup", format!("nohup sh {asks}"), ">/dev/null 2>&1 &"),
        ("left-by-subshell", format!("sh {leaves} subshell"), ""),
        ("left-by-nohup", format!("sh {leaves} nohup"), ""),
    ];
    for (how, command, background) in jobs {
        for naming in ["named", "nameless"] {
            let group = format!("{how}-{naming}");
            panes.daemon.type_into("p1", &format!("{command} {group} {naming} {background}"));
            assert_eq!(panes.asked(&group), "@human", "{group}");
        }
    }
}

/// What is below a pane's own shell is the person's whatever its environment holds, such as the
/// wake socket of a session that has ended, and whoever the shell's parent is: a handoff leaves every
/// pane's shell without one.
#[test]
fn a_persons_shell_is_theirs_whatever_its_environment_holds() {
    let mut panes = Panes::start();
    let asks = panes.asks.display().to_string();
    for when in ["before", "after"] {
        if when == "after" {
            panes.hand_over();
        }
        for (how, command) in [("job", "&"), ("command", "")] {
            for naming in ["named", "nameless"] {
                let group = format!("{when}-{how}-{naming}");
                let asking = format!(
                    "{WAKE_SOCKET}={GONE} CODEX_THREAD_ID=from-shell sh {asks} {group} {naming} {command}"
                );
                panes.daemon.type_into("p1", &asking);
                assert_eq!(panes.asked(&group), "@human", "{group}");
            }
        }
    }
}

/// An agent started in a pane does not make the pane's own shell its own: a job the person started
/// there first is still theirs, though it is in the session of a pane that now has an agent.
#[test]
fn a_persons_job_is_theirs_once_an_agent_runs_in_its_pane() {
    let mut panes = Panes::start();
    let asks = panes.asks.display().to_string();
    for group in ["before", "after"] {
        panes.daemon.type_into("p1", &format!("sh {asks} {group} nameless >/dev/null 2>&1 &"));
    }
    panes.daemon.run_agent("p1");
    assert_eq!(panes.asked("before"), "@human");
    panes.hand_over();
    panes.daemon.until_agent("p1", proto::AgentState::Idle);
    assert_eq!(panes.asked("after"), "@human");
}
