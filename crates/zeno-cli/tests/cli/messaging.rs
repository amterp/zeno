//! `zeno msg` as a person or an agent types it: the real binary against a real daemon built from
//! this commit, reached through `$ZENO_DAEMON_SOCKET` as a pane would reach it.
//!
//! The child's environment is cleared for the reason `driving_a_window.rs` gives, and more: this
//! suite may run inside a Claude Code session, whose wake socket in the environment would make
//! every caller that session.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use std::time::Duration;

use serde_json::Value;
use zeno_daemon_proto::{self as proto, messaging, pane_request, session_request};
use zeno_harness::requests::{
    beside, close_request, create, expect, in_new_tab, make, pane, session, snapshot, until_text,
};
use zeno_harness::{
    Daemon, FAKE_WAKE_SOCKET, Input, Layout, PATIENCE, fake_agent_manifest, until_some,
    variant_manifest, write_local_script,
};

fn zeno(daemon: &Daemon, arguments: &[&str]) -> Output {
    zeno_with(daemon.socket_path(), arguments, None)
}

fn zeno_command(socket: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
    command.env_clear().env("HOME", std::env::temp_dir()).env("ZENO_DAEMON_SOCKET", socket);
    command
}

fn zeno_with(socket: &Path, arguments: &[&str], stdin: Option<&str>) -> Output {
    let mut child = zeno_command(socket)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the zeno binary runs");
    if let Some(text) = stdin {
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    }
    drop(child.stdin.take());
    child.wait_with_output().expect("the zeno binary finishes")
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim_end().to_string()
}

fn complained(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim_end().to_string()
}

#[track_caller]
fn ok(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", complained(output));
    said(output)
}

/// A post that was kept and woke nobody live: here, because `--as` names have no session for
/// the daemon to wake.
#[track_caller]
fn unheard(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(6), "{}", complained(output));
    said(output)
}

#[test]
fn posting_as_another_name_does_not_rebind_the_callers_pane() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    for participant in ["lead", "temporary"] {
        ok(&zeno(&daemon, &["msg", "join", "--name", participant, "--group", "review"]));
    }
    let cli = daemon.root().join("zeno");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_zeno"), &cli).unwrap();
    let path = cli.display();
    daemon.type_into("p1", &format!("hook-run {path} msg join --group review"));
    let reported = daemon.root().join("home/fake-agent-reported");
    let hook = |index| {
        until_some("the agent's messaging command to finish", || {
            std::fs::read_to_string(&reported).ok()?.lines().nth(index).map(str::to_string)
        })
    };
    assert_eq!(hook(0), "hook-run 0");

    daemon.type_into(
        "p1",
        &format!("hook-run /usr/bin/env -u ZENO_PANE -u ZENO_PANE_TOKEN -u CLAUDE_CODE_MESSAGING_SOCKET {path} msg post --as temporary --group review --to lead alias-post"),
    );
    assert_eq!(hook(1), "hook-run 6");
    assert!(ok(&zeno(&daemon, &["msg", "read", "--as", "lead"])).contains("alias-post"));
    daemon.type_into("p1", &format!("hook-run {path} msg read --group review"));
    assert_eq!(hook(2), "hook-run 0");
    daemon.type_into("p1", &format!("hook-run {path} msg post --group review --to lead pane-post"));
    let posted = hook(3);
    let stderr = daemon.root().join("home/fake-agent-hook-said");
    assert_eq!(posted, "hook-run 6", "{}", std::fs::read_to_string(stderr).unwrap_or_default());
    let read = ok(&zeno(&daemon, &["msg", "read", "--as", "lead", "--json"]));
    let read: Value = serde_json::from_str(&read).unwrap();
    let post = &read["groups"][0]["entries"][0];
    assert_eq!(post["body"], "pane-post");
    assert_eq!(post["author"], "p1");
}

#[test]
fn two_agents_post_read_and_are_held_to_the_guard() {
    let daemon = Daemon::start_built();
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "review"])),
        "created review and joined it as a"
    );
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "review"])),
        "joined review as b"
    );

    let posted =
        unheard(&zeno(&daemon, &["msg", "--as", "a", "post", "the", "parser", "is", "in"]));
    assert_eq!(posted, "posted #4 to review\nnot woken: b (sees it when it reads)");

    let refused = zeno(&daemon, &["msg", "--as", "b", "post", "done"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        complained(&refused).contains("zeno msg read --group review"),
        "the refusal names the read that clears it: {}",
        complained(&refused)
    );

    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "b", "read"])),
        "--- review #4 | a ---\nthe parser is in\n--- end review #4 | a ---"
    );
    assert_eq!(ok(&zeno(&daemon, &["msg", "--as", "b", "read"])), "nothing unread");
    assert_eq!(ok(&zeno(&daemon, &["msg", "--as", "b", "read", "--if-unread"])), "");
    unheard(&zeno(&daemon, &["msg", "--as", "b", "post", "--to", "a", "done"]));

    let log = ok(&zeno(&daemon, &["msg", "--json", "log", "--group", "review"]));
    let log: Value = serde_json::from_str(&log).unwrap();
    let bodies: Vec<&str> = log["groups"][0]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["body"].as_str())
        .collect();
    assert_eq!(bodies, ["the parser is in", "done"]);
}

/// A question offers answers with `--option` and recommends one with `--recommend`, `read`
/// numbers them and marks that one, and `--answer` posts the reply that picks one, to whoever
/// asked; a second pick is refused, and a page of the log ends on the reply.
#[test]
fn a_question_is_offered_read_and_answered_from_the_command_line() {
    let daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "review"]));
    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "review"]));
    let asked = ["msg", "--as", "a", "post", "--to", "b", "--option", "Run it now"];
    let asked = [&asked[..], &["--option", "Skip it", "--recommend"]].concat();
    let past_the_end = zeno(&daemon, &[&asked[..], &["3", "run the contract tier?"]].concat());
    assert_eq!(past_the_end.status.code(), Some(1));
    assert!(complained(&past_the_end).contains("names no --option"), "{past_the_end:?}");
    let asked = [&asked[..], &["2", "run the contract tier?"]].concat();
    assert_eq!(unheard(&zeno(&daemon, &asked)).lines().next(), Some("posted #4 to review"));

    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "b", "read"])),
        "--- review #4 | a -> b ---\nrun the contract tier?\n\n\
         Answers (reply with `zeno msg post --group review --answer 4:N`):\n\
         1. Run it now\n2. Skip it (recommended)\n--- end review #4 | a ---"
    );
    let reply =
        ["msg", "--as", "b", "post", "--group", "review", "--answer", "4:2", "after", "lunch"];
    assert_eq!(unheard(&zeno(&daemon, &reply)).lines().next(), Some("posted #5 to review"));
    let again =
        zeno(&daemon, &["msg", "--as", "b", "post", "--group", "review", "--answer", "4:1"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(complained(&again).contains("answered already"), "{}", complained(&again));

    let page = ok(&zeno(&daemon, &["msg", "--json", "log", "--group", "review", "--last", "1"]));
    let page: Value = serde_json::from_str(&page).unwrap();
    let group = &page["groups"][0];
    assert_eq!(group["earlier"], true);
    let reply = &group["entries"][0];
    assert_eq!(reply["to"], serde_json::json!(["a"]));
    assert_eq!(reply["body"], "Answer: Skip it\n\nafter lunch");
    assert_eq!(reply["answering"], serde_json::json!({"question": 4, "answer": "Skip it"}));
}

/// `--answer` with a question's number alone answers it in the message's own words, which
/// settles it as a pick does; with no message it answers nothing and posts nothing.
#[test]
fn a_question_is_answered_in_words_from_the_command_line() {
    let daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "review"]));
    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "review"]));
    let asked = ["msg", "--as", "a", "post", "--to", "b", "--option", "Run it now"];
    let asked = [&asked[..], &["--option", "Skip it", "run the contract tier?"]].concat();
    assert_eq!(unheard(&zeno(&daemon, &asked)).lines().next(), Some("posted #4 to review"));
    ok(&zeno(&daemon, &["msg", "--as", "b", "read"]));

    let wordless =
        zeno(&daemon, &["msg", "--as", "b", "post", "--group", "review", "--answer", "4"]);
    assert_eq!(wordless.status.code(), Some(1));
    assert!(complained(&wordless).contains("needs a message"), "{}", complained(&wordless));

    let reply =
        ["msg", "--as", "b", "post", "--group", "review", "--answer", "4", "after", "lunch"];
    assert_eq!(unheard(&zeno(&daemon, &reply)).lines().next(), Some("posted #5 to review"));
    let again =
        zeno(&daemon, &["msg", "--as", "b", "post", "--group", "review", "--answer", "4:1"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(complained(&again).contains("answered it in words"), "{}", complained(&again));

    let page = ok(&zeno(&daemon, &["msg", "--json", "log", "--group", "review", "--last", "1"]));
    let page: Value = serde_json::from_str(&page).unwrap();
    let reply = &page["groups"][0]["entries"][0];
    assert_eq!(reply["to"], serde_json::json!(["a"]));
    assert_eq!(reply["body"], "Answer: after lunch");
    assert_eq!(reply["answering"], serde_json::json!({"question": 4, "answer": ""}));
}

/// `--if-unread` is for a hook after every tool call, whose output the model is handed: a join
/// or a leave is nothing to interrupt it with.
#[test]
fn read_if_unread_says_nothing_when_only_joins_and_leaves_are_new() {
    let daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "c", "join", "--group", "g"]));
    assert_eq!(ok(&zeno(&daemon, &["msg", "--as", "b", "read", "--if-unread"])), "");

    unheard(&zeno(&daemon, &["msg", "--as", "c", "post", "hello"]));
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "a", "read", "--if-unread"])),
        "--- g #3 | b joined ---\n--- g #4 | c joined ---\n--- g #5 | c ---\nhello\n--- end g #5 | c ---"
    );
}

#[test]
fn a_body_comes_whole_from_a_file_or_stdin() {
    let daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "g"]));
    // Longer than Claude Code folds a paste at, with the lines a brief has.
    let brief = "a line of the brief\n".repeat(400);
    let file = daemon.root().join("brief.md");
    std::fs::write(&file, &brief).unwrap();

    unheard(&zeno(&daemon, &["msg", "--as", "a", "post", "--file", &file.display().to_string()]));
    unheard(&zeno_with(
        daemon.socket_path(),
        &["msg", "--as", "a", "post", "-"],
        Some("from stdin"),
    ));

    let read = ok(&zeno(&daemon, &["msg", "--json", "--as", "b", "read"]));
    let read: Value = serde_json::from_str(&read).unwrap();
    let bodies: Vec<&str> = read["groups"][0]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["body"].as_str())
        .collect();
    assert_eq!(bodies, [brief.as_str(), "from stdin"]);
}

#[test]
fn a_wait_prints_the_wake_and_a_timeout_exits_5() {
    let daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "g"]));

    let timed_out = zeno(&daemon, &["msg", "--as", "b", "wait", "--timeout", "1"]);
    assert_eq!(timed_out.status.code(), Some(5), "{}", complained(&timed_out));

    unheard(&zeno(&daemon, &["msg", "--as", "a", "post", "go"]));
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "b", "wait"])),
        "[zeno] g: 1 new (#4), from a. Read it now, before you go on: zeno msg read --group g"
    );
}

/// A handover ends every wait in progress; the CLI asks the new daemon again, and the wait is
/// answered by a post made to it, however long the wait had run.
#[test]
fn a_wait_in_progress_when_the_daemon_hands_over_is_answered_by_the_new_one() {
    let mut daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "g"]));
    let mut logging = daemon.connect();
    let follow = session_request::Request::FollowLog(session_request::FollowLog { after: None });
    expect(&mut logging, session(follow), proto::Outcome::Done);

    let socket = daemon.socket_path().to_path_buf();
    let waiting = std::thread::spawn(move || {
        zeno_with(&socket, &["msg", "--as", "b", "wait", "--timeout", "60"], None)
    });
    logging.logged_until("msg.waiting", PATIENCE);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    // Heard or not depends on whether the wait was asked again before the post: either way
    // the message is unread, and the wait returns with it.
    let posted = zeno(&daemon, &["msg", "--as", "a", "post", "after", "the", "handover"]);
    assert!(matches!(posted.status.code(), Some(0 | 6)), "{}", complained(&posted));

    let waited = waiting.join().unwrap();
    assert_eq!(
        ok(&waited),
        "[zeno] g: 1 new (#4), from a. Read it now, before you go on: zeno msg read --group g"
    );
}

/// A socket somebody named is a daemon somebody chose, so nothing is started there.
#[test]
fn no_daemon_at_a_named_socket_exits_3_and_starts_none() {
    let nowhere = std::env::temp_dir().join(format!("zeno-no-daemon-{}.sock", std::process::id()));
    let ran = zeno_with(&nowhere, &["msg", "who"], None);
    assert_eq!(ran.status.code(), Some(3), "{}", complained(&ran));
    assert!(complained(&ran).contains("no zeno-daemon answered"), "{}", complained(&ran));
    assert!(complained(&ran).contains("none was started"), "{}", complained(&ran));
    assert!(!nowhere.exists());
}

/// A `zeno` laid out as an install lays it out, with a scratch Zeno home and no daemon
/// running: the CLI and the daemon side by side, as a build and a devenv install hold them, and
/// the daemon's data beside it, under the target directory, where a debug daemon finds
/// libghostty-vt by a path relative to itself. Whatever daemon a test started is stopped when it
/// ends.
///
/// Copied, not hard-linked, though macOS holds a binary it has never seen for about half a
/// second while it scans it. A hard link gives every test's folder a name for one file, and dyld
/// and `current_exe` can report the file by another test's name: once that test has removed its
/// folder, a daemon resolving libghostty-vt through it aborts before it answers, and a CLI looks
/// for its daemon in the wrong install.
struct Installed {
    folder: std::path::PathBuf,
    home: std::path::PathBuf,
}

impl Installed {
    fn new(with_a_daemon: bool) -> Installed {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("start-{}-{n}", std::process::id()));
        // Short, since the daemon's socket goes under it.
        let home = std::path::PathBuf::from(format!("/tmp/zeno-test/s{}-{n}", std::process::id()));
        for directory in [&folder, &home] {
            let _ = std::fs::remove_dir_all(directory);
            std::fs::create_dir_all(directory).unwrap();
        }
        place(Path::new(env!("CARGO_BIN_EXE_zeno")), &folder.join("zeno"));
        if with_a_daemon {
            place(&zeno_harness::built_daemon(), &folder.join("zeno-daemon"));
            std::os::unix::fs::symlink(
                zeno_harness::daemon_data(),
                folder.join("zeno-daemon-data"),
            )
            .unwrap();
        }
        Installed { folder, home }
    }

    fn socket(&self) -> std::path::PathBuf {
        proto::install::socket_path(&self.home)
    }

    fn zeno(&self, arguments: &[&str]) -> Output {
        self.run(&self.folder.join("zeno"), arguments)
    }

    fn run(&self, program: &Path, arguments: &[&str]) -> Output {
        Command::new(program)
            .args(arguments)
            .env_clear()
            .env("HOME", &self.home)
            .env("ZENO_HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON_ENDS_WITH", std::process::id().to_string())
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("could not run {}: {error}", program.display()))
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        let _ = zeno_daemon_client::launch::stop(&self.socket(), Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&self.folder);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn place(from: &Path, to: &Path) {
    std::fs::copy(from, to).unwrap();
}

/// MIP-4 section 1 (Fencil: zeno-msg-in-daemon-crate): with no daemon running, a msg verb starts
/// this install's, on the socket a
/// window would look for it on and written down where a window writes its own, then asks it.
#[test]
fn a_msg_verb_with_no_daemon_running_starts_one() {
    let installed = Installed::new(true);
    let first = installed.zeno(&["msg", "who"]);
    assert_eq!(first.status.code(), Some(0), "{}", complained(&first));
    assert!(
        complained(&first).contains("no zeno-daemon was running")
            && complained(&first).contains("so this is starting one"),
        "{}",
        complained(&first)
    );
    let records = installed.home.join("state").join("daemons");
    let written: Vec<String> = std::fs::read_dir(&records)
        .unwrap_or_else(|error| panic!("no record under {}: {error}", records.display()))
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    let socket = installed.socket().display().to_string();
    assert!(written.iter().any(|record| record.contains(&socket)), "{written:?}");

    let again = installed.zeno(&["msg", "who"]);
    assert_eq!(again.status.code(), Some(0), "{}", complained(&again));
    assert_eq!(complained(&again), "", "a running daemon is asked, not started again");
}

/// An agent whose msg verb starts the daemon is above it as it answers, and is an agent all the
/// same: neither that request nor a later one is the person's.
#[test]
fn an_agent_that_starts_the_daemon_is_not_the_person() {
    let installed = Installed::new(true);
    let manifests = installed.home.join("agent-detection");
    std::fs::create_dir_all(&manifests).unwrap();
    std::fs::write(manifests.join("claude.toml"), fake_agent_manifest("claude")).unwrap();
    let agent = installed.home.join("claude");
    std::os::unix::fs::symlink(zeno_harness::FAKE_AGENT, &agent).unwrap();

    let twice = installed.home.join("twice");
    std::fs::write(&twice, "for ask in 1 2; do \"$@\"; echo \"exit $?\" >&2; done\n").unwrap();
    let (twice, cli) = (twice.display().to_string(), installed.folder.join("zeno"));
    let join = ["msg", "join", "--group", "crew"];
    let run = ["nested-report", "run", "/bin/sh", &twice, &cli.display().to_string()];
    installed.run(&agent, &[&run, &join[..]].concat());
    let said = std::fs::read_to_string(installed.home.join("fake-agent-nested-said")).unwrap();
    let count = |words: &str| said.matches(words).count();
    assert_eq!(count("no zeno-daemon was running"), 1, "{said}");
    assert_eq!((count("comes from under an agent"), count("exit 1\n")), (2, 2), "{said}");
    assert_eq!(ok(&installed.zeno(&join)), "created crew and joined it as @human");
}

/// A `zeno` with no daemon beside it, as one copied onto a machine on its own would be,
/// starts nothing and says where it looked.
#[test]
fn a_zeno_with_no_daemon_beside_it_says_where_it_looked() {
    let installed = Installed::new(false);
    let ran = installed.zeno(&["msg", "who"]);
    assert_eq!(ran.status.code(), Some(3), "{}", complained(&ran));
    let beside = installed.folder.canonicalize().unwrap().join("zeno-daemon");
    assert!(complained(&ran).contains("none was started"), "{}", complained(&ran));
    assert!(complained(&ran).contains(&beside.display().to_string()), "{}", complained(&ran));
    assert!(!installed.socket().exists());
}

#[test]
fn a_post_needs_a_message() {
    let daemon = Daemon::start_built();
    let ran = zeno(&daemon, &["msg", "post"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(complained(&ran).contains("needs a message"), "{}", complained(&ran));
}

/// The verbs are spelled in one place, and the reference has to spell them the same way.
#[test]
fn the_reference_spells_every_verb_as_the_command_does() {
    let reference = include_str!("../../../../docs/cli/msg.md");
    let help = zeno_with(Path::new("/nonexistent"), &["msg", "--help"], None);
    let help = said(&help);
    for verb in messaging::VERBS {
        let row = reference.lines().any(|line| {
            line.strip_prefix(&format!("| `{verb}"))
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('`'))
        });
        assert!(row, "docs/cli/msg.md's table of verbs has no row for `{verb}`");
        let listed = help.lines().any(|line| line.split_whitespace().next() == Some(verb));
        assert!(listed, "`zeno msg --help` does not list {verb} as a command: {help}");
    }
    assert!(
        reference.contains(&messaging::command(messaging::READ, "")),
        "docs/cli/msg.md never spells the command as `zeno msg read`"
    );
}

/// The daemon's quiet period: how long nothing may have been typed into a pane before it is
/// rung.
const QUIET: Duration = Duration::from_secs(3);

/// A daemon with the fake agent in panes `p1` to `p3`, idle, working and holding a half-typed
/// draft, and `p4` at its shell, where an agent may yet start. Every pane has been quiet for the
/// doorbell's quiet period.
fn agents_in_panes() -> Daemon {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    for pane in ["p2", "p3", "p4"] {
        make(&mut control, create(pane, beside("p1", proto::Side::Right)));
    }
    for pane in ["p1", "p2", "p3"] {
        daemon.run_agent(pane);
    }
    daemon.set_agent_state("p2", proto::AgentState::Working);
    Input::connect(daemon.socket_path()).send(
        "p3",
        proto::input_event::Input::Send(proto::input_event::Send {
            text: "half a thought".to_string(),
            enter: false,
            ..Default::default()
        }),
    );
    until_text(&mut control, "p3", "half a thought");
    daemon.advance(QUIET);
    daemon
}

/// A post to agents in panes says, for each, whether it was rung, and what a ring still to
/// come waits for; each counts as heard, and so does one already woken.
#[test]
fn a_post_to_agents_in_panes_says_when_each_is_rung() {
    let daemon = agents_in_panes();
    // Each pane's agent is shown by the word its pane was drawn, beside the pane's id.
    let words = words(&daemon);
    let (p1, p2, p3, p4) = (&words["p1"], &words["p2"], &words["p3"], &words["p4"]);
    let mut pair = ["lead", p1, p2, p3, p4];
    pair.sort_unstable();
    let pair = pair.join("+");
    let to_all = ["msg", "--as", "lead", "post", "--when-idle", "--to", "p1,p2,p3,p4"];
    assert_eq!(
        ok(&zeno(&daemon, &[&to_all[..], &["a", "brief"]].concat())),
        format!(
            "posted #7 to {pair}\n\
             woke: {p1} (p1, idle)\n\
             rung once idle: {p2} (p2, working)\n\
             rung once its prompt is empty: {p3} (p3, idle, its prompt holds something typed \
             and not sent)\n\
             rung once an agent is found: {p4} (p4)"
        )
    );
    let shown: Vec<String> =
        ["p1", "p2", "p3", "p4"].iter().map(|pane| format!("{} ({pane})", words[*pane])).collect();
    let width = shown.iter().map(String::len).max().unwrap_or_default();
    let mut who = vec![format!("{:<width$}  {:<15}  {pair}", "lead", "gone")];
    for (name, state) in
        shown.iter().zip(["alive (idle)", "alive (working)", "alive (idle)", "gone"])
    {
        who.push(format!("{name:<width$}  {state:<15}  {pair}"));
    }
    let said = ok(&zeno(&daemon, &["msg", "--as", "lead", "who"]));
    let members: Vec<&str> = said.lines().filter(|line| !line.starts_with(' ')).collect();
    assert_eq!(members, who, "{said}");
    // Under each member, why #7 waits on it. The idle agent's ring may or may not have been
    // taken by now, so only the others' are fixed.
    for (name, why) in [
        (
            &shown[1],
            "it is at work, and the post waits for it to be idle; one with --now reaches it at work",
        ),
        (&shown[2], "a wake for it is held because its prompt holds something typed and not sent"),
        (&shown[3], "no agent is in its pane any more"),
    ] {
        let row = format!("{name}  ");
        let under = said
            .split('\n')
            .skip_while(|line| !line.starts_with(&row))
            .nth(1)
            .unwrap_or_else(|| panic!("nothing under {name}: {said}"));
        assert_eq!(under, format!("  has not read #7 in {pair}, from lead: {why}"), "{said}");
    }

    let json =
        ["msg", "--json", "--as", "other", "post", "--when-idle", "--to", "p2,p3,p4", "another"];
    let posted: Value = serde_json::from_str(&ok(&zeno(&daemon, &json))).unwrap();
    assert_eq!(posted["deferred"], serde_json::json!(["p2", "p3", "p4"]), "{posted}");
    assert_eq!(
        posted["until"],
        serde_json::json!({ "p2": "idle", "p3": "prompt", "p4": "agent" }),
        "{posted}"
    );
    assert_eq!(posted["doing"], serde_json::json!({ "p2": "working", "p3": "idle" }), "{posted}");
    for none in ["woke", "already_woken", "gone", "no_agent", "no_doorbell", "waiting"] {
        assert_eq!(posted[none], serde_json::json!([]), "{none}: {posted}");
    }

    // Woken already, an idle agent is rung again, since nothing on its way will make it read;
    // one at work, or with no agent in its pane yet, is left to the wake it has.
    assert_eq!(
        ok(&zeno(&daemon, &[&to_all[..], &["more"]].concat())),
        format!(
            "posted #8 to {pair}\n\
             woke: {p1} (p1, idle), {p2} (p2, working, already woken), {p4} (p4, already woken)\n\
             rung once its prompt is empty: {p3} (p3, idle, its prompt holds something typed \
             and not sent)"
        )
    );
}

/// What each pane is called: the word its daemon drew, since nothing here names one.
fn words(daemon: &Daemon) -> std::collections::BTreeMap<String, String> {
    snapshot(&mut daemon.connect())
        .panes
        .into_iter()
        .filter_map(|pane| Some((pane.pane.clone(), pane.callsign?)))
        .collect()
}

/// Somebody who is not in a group is named by what the person typed, never by a pane's id, and
/// nobody is told to run a join that would put in whoever runs it instead.
#[test]
fn somebody_not_in_a_group_is_named_as_typed() {
    let daemon = agents_in_panes();
    let callsign = &words(&daemon)["p1"];
    ok(&zeno(&daemon, &["msg", "group", "new", "count"]));
    ok(&zeno(&daemon, &["msg", "group", "add", "count", callsign]));
    ok(&zeno(&daemon, &["msg", "group", "remove", "count", callsign]));
    let refused = |arguments: &[&str]| {
        let ran = zeno(&daemon, arguments);
        assert_eq!(ran.status.code(), Some(1), "{}", said(&ran));
        complained(&ran)
    };

    let absent = format!("zeno: {callsign} is not in count");
    assert_eq!(refused(&["msg", "group", "remove", "count", callsign]), absent);
    assert_eq!(refused(&["msg", "--as", "p1", "post", "--group", "count", "x"]), absent);
    assert_eq!(refused(&["msg", "--as", "p1", "read", "--group", "count"]), absent);

    let to = refused(&["msg", "post", "--group", "count", "--to", callsign, "x"]);
    assert!(to.starts_with(&format!("{absent}; post without --group to reach {callsign}")), "{to}");
    assert!(!to.contains("p1"), "{to}");

    ok(&zeno(&daemon, &["msg", "--as", "scribe", "join", "--group", "count"]));
    ok(&zeno(&daemon, &["msg", "--as", "scribe", "leave", "--group", "count"]));
    for again in [&["post", "--group", "count", "x"][..], &["leave", "--group", "count"][..]] {
        let said = refused(&[&["msg", "--as", "scribe"][..], again].concat());
        assert_eq!(said, "zeno: scribe is not in count");
    }
}

/// An agent posting as itself to a group it is not in can join it, and is told how.
#[test]
fn an_agent_not_in_a_group_is_told_how_to_join_it() {
    let daemon = agents_in_panes();
    let callsign = &words(&daemon)["p1"];
    ok(&zeno(&daemon, &["msg", "group", "new", "count"]));
    let ran = zeno_command(daemon.socket_path())
        .env("ZENO_PANE", "p1")
        .args(["msg", "post", "--group", "count", "x"])
        .output()
        .unwrap();
    assert_eq!(ran.status.code(), Some(1), "{}", said(&ran));
    assert_eq!(
        complained(&ran),
        format!("zeno: {callsign} is not in count; join it with `zeno msg join --group count`")
    );
}

/// The human is heard: whoever reads the post there is the person at the keyboard.
#[test]
fn a_post_to_the_human_is_heard() {
    let daemon = Daemon::start_built();
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "a", "post", "--to", "@human", "look"])),
        "posted #4 to @human+a\nnot woken: @human (notified when a window opens)"
    );
}

/// The transcript: `log --follow` prints what is there, then each entry as it lands, and goes
/// on across a handover to a new daemon, since a terminal or script following a group outlives
/// any one daemon.
#[test]
fn a_followed_log_prints_each_entry_as_it_lands_across_a_handover() {
    use std::io::{BufRead, BufReader};
    let mut daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "g"]));
    // Alone in the group, a wakes nobody with it, which exits 6.
    unheard(&zeno(&daemon, &["msg", "--as", "a", "post", "before"]));

    let mut following = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["msg", "log", "--group", "g", "--follow"])
        .env_clear()
        .env("HOME", std::env::temp_dir())
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the zeno binary runs");
    let (lines, heard) = std::sync::mpsc::channel();
    let stdout = following.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                return;
            }
        }
    });
    let until_line = |wanted: &str| loop {
        match heard.recv_timeout(PATIENCE) {
            Ok(line) if line == wanted => return,
            Ok(_) => {}
            Err(error) => panic!("the followed log never printed {wanted:?}: {error}"),
        }
    };
    until_line("before");

    ok(&zeno(&daemon, &["msg", "--as", "b", "join", "--group", "g"]));
    until_line("--- g #4 | b joined ---");
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let posted = zeno(&daemon, &["msg", "--as", "b", "post", "after", "the", "handover"]);
    assert!(matches!(posted.status.code(), Some(0 | 6)), "{}", complained(&posted));
    until_line("after the handover");

    following.kill().expect("the follow is ours to end");
    let _ = following.wait();
}

/// Closing a pane invalidates its address. The pair's group still keeps its conversation.
#[test]
fn a_closed_pane_id_is_refused_and_a_post_to_its_group_is_unheard() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    let word = words(&daemon)["p1"].clone();
    let pair = if word.as_str() < "lead" { format!("{word}+lead") } else { format!("lead+{word}") };
    ok(&zeno(&daemon, &["msg", "--as", "lead", "post", "--to", &word, "a", "brief"]));
    expect(&mut control, close_request("p1"), proto::Outcome::Done);

    let refused = zeno(&daemon, &["msg", "--as", "lead", "post", "--to", "p1", "too late"]);
    assert_eq!(refused.status.code(), Some(1), "{}", complained(&refused));
    assert!(complained(&refused).contains("called p1"), "{}", complained(&refused));

    assert_eq!(
        unheard(&zeno(&daemon, &["msg", "--as", "lead", "post", "--group", &pair, "more"])),
        format!("posted #5 to {pair}\nnot woken: {word} (p1, no agent in its pane)")
    );
}

/// A pane whose agent has quit is still there to post to by its callsign: the post is kept for
/// an agent started there later, and says nobody was woken, as a post to the pair's group does.
#[test]
fn a_post_to_a_pane_whose_agent_quit_is_kept_and_unheard() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let word = words(&daemon)["p1"].clone();
    let pair = if word.as_str() < "lead" { format!("{word}+lead") } else { format!("lead+{word}") };
    ok(&zeno(&daemon, &["msg", "--as", "lead", "post", "--to", &word, "a", "brief"]));
    daemon.type_into("p1", "quit");
    until_some("p1's agent to be gone", || {
        snapshot(&mut control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "p1")
            .is_some_and(|pane| pane.harness.is_none())
            .then_some(())
    });
    // How long a pane's next agent may still be coming.
    daemon.advance(Duration::from_secs(30));
    let unheard_line = format!("not woken: {word} (p1, no agent in its pane)");
    assert_eq!(
        unheard(&zeno(&daemon, &["msg", "--as", "lead", "post", "--to", &word, "more"])),
        format!("posted #5 to {pair}\n{unheard_line}")
    );
    assert_eq!(
        unheard(&zeno(&daemon, &["msg", "--as", "lead", "post", "--group", &pair, "again"])),
        format!("posted #6 to {pair}\n{unheard_line}")
    );
}

#[test]
fn a_closed_panes_environment_cannot_post_or_read_as_the_human() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");

    let group = "review";
    ok(&zeno(&daemon, &["msg", "join", "--group", group]));
    ok(&zeno(&daemon, &["msg", "--as", "lead", "join", "--group", group]));
    ok(&zeno(
        &daemon,
        &["msg", "--as", "lead", "post", "--group", group, "--to", "@human", "for the human"],
    ));
    let log = || ok(&zeno(&daemon, &["msg", "log", "--group", group]));
    let before = log();
    expect(&mut control, close_request("p1"), proto::Outcome::Done);

    let from_closed_pane = |arguments: &[&str]| {
        zeno_command(daemon.socket_path())
            .args(arguments)
            .env("ZENO_PANE", "p1")
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    };
    let post = from_closed_pane(&["msg", "post", "--group", group, "--to", "lead", "late"]);
    let read = from_closed_pane(&["msg", "read", "--if-unread", "--group", group]);
    assert_eq!(log(), before, "the closed pane added a post to the group's log");
    assert!(
        ok(&zeno(&daemon, &["msg", "read", "--group", group])).contains("for the human"),
        "the closed pane consumed the human's unread message"
    );
    for output in [post, read] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let said = complained(&output);
        assert!(said.contains("ZENO_PANE") && said.contains("p1") && said.contains("closed"));
    }

    let named = from_closed_pane(&["msg", "--as", "lead", "post", "--group", group, "named"]);
    assert_eq!(
        named.status.code(),
        Some(0),
        "a sender that names itself is not the pane: {named:?}"
    );
    assert!(log().contains("named"));
    let joined = from_closed_pane(&["msg", "join", "--name", "worker", "--group", group]);
    assert_eq!(joined.status.code(), Some(0), "a join that names itself: {joined:?}");
}

/// A `zeno msg` run under an agent's server is refused, saying which server and what to do: the
/// server runs every session's commands with the environment of the one that started it, as
/// Codex's shared app-server does, so the pane it names is no more its pane than any other. A
/// post taken would be p1's, and a read would hand p1's messages to whichever session asked.
#[test]
fn a_msg_request_through_an_agents_server_is_refused_and_says_what_to_do() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");
    let home = daemon.root().join("home");
    let served = |line: &str, count: usize| {
        let cli = env!("CARGO_BIN_EXE_zeno");
        daemon.type_into("p1", &format!("served-run {cli} {line}"));
        let reported = until_some(&format!("{count} commands through the server"), || {
            let reported = std::fs::read_to_string(home.join("fake-agent-reported")).ok()?;
            let lines: Vec<String> = reported.lines().map(str::to_string).collect();
            (lines.len() >= count).then_some(lines)
        });
        let said = std::fs::read_to_string(home.join("fake-agent-served-said")).unwrap_or_default();
        (reported[count - 1].clone(), said)
    };

    for (count, line) in [(1, "msg post --to p2 hello"), (2, "msg read")] {
        let (status, said) = served(line, count);
        assert_eq!(status, "served 1", "`{line}` through the server was taken: {said}");
        assert!(said.contains("this request came through `claude serve`"), "{said}");
        assert!(said.contains("run the fake agent without its server"), "{said}");
    }

    // One that names no session is nobody's, and not the person's.
    let cli = env!("CARGO_BIN_EXE_zeno");
    daemon.type_into("p1", &format!("served-run /usr/bin/env -u ZENO_PANE {cli} msg read"));
    let unnamed = until_some("a third command through the server", || {
        let reported = std::fs::read_to_string(home.join("fake-agent-reported")).ok()?;
        reported.lines().nth(2).map(str::to_string)
    });
    let said = std::fs::read_to_string(home.join("fake-agent-served-said")).unwrap_or_default();
    assert_eq!(unnamed, "served 1", "{said}");
    assert!(said.contains("would be done as the person"), "{said}");

    // p1's own post, not through the server, is the pair group's first: nothing was posted for it.
    let word = words(&daemon)["p2"].clone();
    let as_p1 = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["msg", "post", "--to", &word, "hello"])
        .env_clear()
        .env("HOME", std::env::temp_dir())
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .env("ZENO_PANE", "p1")
        .stdin(Stdio::null())
        .output()
        .expect("the zeno binary runs");
    let posted = ok(&as_p1);
    assert!(posted.starts_with("posted #4 to "), "{posted}");
}

/// An agent nested in a pane, as a `claude -p` that the pane's agent started is, inherits the
/// pane's environment. It posts as the pane, since it speaks for the agent that started it, but
/// its messaging hooks' reads and waits are refused: taken, they would hand the pane's messages to
/// the nested session and mark them read, and the pane's own agent would never see them.
#[test]
fn a_nested_agent_posts_as_its_pane_but_does_not_read_or_wait_for_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");
    let home = daemon.root().join("home");
    let nested = |line: &str, count: usize| {
        let cli = env!("CARGO_BIN_EXE_zeno");
        daemon.type_into("p1", &format!("nested-run {cli} {line}"));
        let reported = until_some(&format!("{count} commands from the nested agent"), || {
            let reported = std::fs::read_to_string(home.join("fake-agent-reported")).ok()?;
            let lines: Vec<String> = reported.lines().map(str::to_string).collect();
            (lines.len() >= count).then_some(lines)
        });
        let said = std::fs::read_to_string(home.join("fake-agent-nested-said")).unwrap_or_default();
        (reported[count - 1].clone(), said)
    };
    let in_pane = |pane: &str, arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", std::env::temp_dir())
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .env("ZENO_PANE", pane)
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    };
    let p2 = words(&daemon)["p2"].clone();
    let p1 = words(&daemon)["p1"].clone();

    let (status, said) = nested(&format!("msg post --to {p2} from-the-nested-agent"), 1);
    assert_eq!(status, "nested 0", "the nested agent's post was refused: {said}");
    assert!(ok(&in_pane("p2", &["msg", "read"])).contains("from-the-nested-agent"));
    ok(&in_pane("p2", &["msg", "post", "--to", &p1, "for-the-pane"]));

    for (count, line) in [(2, "msg read --if-unread"), (3, "msg wait --timeout 1")] {
        let (status, said) = nested(line, count);
        assert_eq!(status, "nested 1", "`{line}` from the nested agent was taken: {said}");
        assert!(said.contains("outside the process group the pane's own agent runs in"), "{said}");
        assert!(said.contains("env -u ZENO_PANE"), "{said}");
    }
    let read = ok(&in_pane("p1", &["msg", "read"]));
    assert!(read.contains("for-the-pane"), "the pane's agent lost its message: {read}");
}

/// A nested `claude -p` has a wake socket of its own, which a request taken as the pane would give the
/// pane's participant in place of its own: a wake sent there ends with the nested session. So its
/// posts carry the pane alone, and one naming another participant, as `join --name` does, is a
/// session of its own and leaves the pane where it was. Joined so, its hooks' reads are that
/// participant's, and leave the pane's messages to the pane's agent.
#[test]
fn a_nested_agent_gives_its_pane_none_of_its_addresses() {
    use proto::msg_answer::Answer;
    use proto::msg_request::{Caller, Request, Who};
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");
    let home = daemon.root().join("home");
    let wake_socket = daemon.root().join("nested.wake_socket.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&wake_socket).unwrap();
    let nested = |line: &str, count: usize| {
        let cli = env!("CARGO_BIN_EXE_zeno");
        let with_wake_socket =
            format!("/usr/bin/env CLAUDE_CODE_MESSAGING_SOCKET={}", wake_socket.display());
        daemon.type_into("p1", &format!("nested-run {with_wake_socket} {cli} {line}"));
        let reported = until_some(&format!("{count} commands from the nested agent"), || {
            let reported = std::fs::read_to_string(home.join("fake-agent-reported")).ok()?;
            let lines: Vec<String> = reported.lines().map(str::to_string).collect();
            (lines.len() >= count).then_some(lines)
        });
        let said = std::fs::read_to_string(home.join("fake-agent-nested-said")).unwrap_or_default();
        assert_eq!(reported[count - 1], "nested 0", "`{line}` was refused: {said}");
    };
    let addresses = |control: &mut zeno_harness::Control| {
        let who = proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(Caller { as_name: Some("reader".into()), ..Caller::default() }),
            request: Some(Request::Who(Who { group: None })),
        });
        let asked = expect(control, who, proto::Outcome::Done);
        let Some(proto::answer::Detail::Msg(answer)) = &asked.answer.detail else { panic!() };
        let Some(Answer::Members(members)) = &answer.answer else { panic!() };
        members
            .members
            .iter()
            .map(|member| (member.name.clone(), (member.pane.clone(), member.wake_socket.clone())))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let in_pane = |pane: &str, arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", std::env::temp_dir())
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .env("ZENO_PANE", pane)
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    };
    let p2 = words(&daemon)["p2"].clone();
    let p1 = words(&daemon)["p1"].clone();
    let socket = Some(wake_socket.display().to_string());

    nested(&format!("msg post --to {p2} from-the-nested-agent"), 1);
    assert_eq!(addresses(&mut control)["p1"], (Some("p1".to_string()), None), "after a post");

    nested("msg join --name helper --group g", 2);
    let after = addresses(&mut control);
    assert_eq!(after["p1"], (Some("p1".to_string()), None), "the pane moved to the nested name");
    assert_eq!(after["helper"], (None, socket), "the nested session is not its own");

    ok(&in_pane("p2", &["msg", "read"]));
    ok(&in_pane("p2", &["msg", "post", "--to", &p1, "for-the-pane"]));
    ok(&in_pane("p2", &["msg", "post", "--to", "helper", "for-the-helper"]));
    nested("msg read --if-unread", 3);
    let read = std::fs::read_to_string(home.join("fake-agent-nested-out")).unwrap_or_default();
    assert!(read.contains("for-the-helper"), "the nested session read nothing of its own: {read}");
    assert!(!read.contains("for-the-pane"), "the nested session read the pane's: {read}");
    let read = ok(&in_pane("p1", &["msg", "read"]));
    assert!(read.contains("for-the-pane"), "the pane's agent lost its message: {read}");
}

/// A debug daemon's hold on its manifest loads, which keeps one from finishing while the file is
/// there, as a mount that hangs would.
struct LoadHold(std::path::PathBuf);

impl LoadHold {
    /// A hold named for `test`, not in place yet.
    fn new(test: &str) -> LoadHold {
        LoadHold(std::env::temp_dir().join(format!("zeno-hold-{test}-{}", std::process::id())))
    }

    fn start_detecting(&self) -> Daemon {
        Daemon::start_detecting_with(&[("ZENO_DAEMON_DETECT_HOLD", self.0.to_str().unwrap())])
    }

    fn put(&self) {
        std::fs::write(&self.0, "").unwrap();
    }

    /// Lets go once `daemon` has been asked something it could not attribute.
    fn let_go_once_asked(&self, daemon: &Daemon) {
        until_some("a msg request the daemon could not attribute", || {
            let log = std::fs::read_to_string(daemon.root().join("daemon.log")).ok()?;
            log.contains("\"event\":\"msg.request.unattributed\"").then_some(())
        });
        std::fs::remove_file(&self.0).unwrap();
    }
}

fn until_fake_reported(daemon: &Daemon) -> String {
    let reported = daemon.root().join("home/fake-agent-reported");
    until_some("the fake agent's command to be answered", || {
        let said = std::fs::read_to_string(&reported).ok()?;
        said.ends_with('\n').then(|| said.trim_end().to_string())
    })
}

/// A msg request that comes before the daemon's first manifest load waits for it, so one through
/// a server is refused as it is at any other time.
#[test]
fn a_msg_request_before_the_manifests_load_waits_to_be_attributed() {
    let hold = LoadHold::new("served");
    hold.put();
    let daemon = hold.start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    let (agent, cli) = (daemon.agent_path(), env!("CARGO_BIN_EXE_zeno"));
    daemon.type_into("p1", &format!("{} serve run {cli} msg read &", agent.display()));
    hold.let_go_once_asked(&daemon);
    assert_eq!(until_fake_reported(&daemon), "served 1", "a request through a server was taken");
    let said = std::fs::read_to_string(daemon.root().join("home/fake-agent-served-said")).unwrap();
    assert!(said.contains("`claude serve`"), "the refusal does not name the server: {said}");
}

/// An agent outside every pane posts with nothing to say who it is. Before the daemon's manifests
/// load it looks like the person's own shell, and its post must not be taken as theirs.
#[test]
fn an_agents_post_before_the_manifests_load_is_not_the_persons() {
    let hold = LoadHold::new("outside");
    let mut daemon = hold.start_detecting();
    ok(&zeno(&daemon, &["msg", "--as", "lead", "join", "--group", "crew"]));
    hold.put();
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);

    let home = daemon.root().join("home");
    let mut agent = Command::new(daemon.agent_path())
        .args(["nested-report", "run", env!("CARGO_BIN_EXE_zeno")])
        .args(["msg", "post", "--to", "lead", "approved"])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .stdin(Stdio::null())
        .spawn()
        .expect("the fake agent runs");
    hold.let_go_once_asked(&daemon);
    agent.wait().expect("the fake agent ends");
    let said = std::fs::read_to_string(home.join("fake-agent-nested-said")).unwrap();
    assert_eq!(until_fake_reported(&daemon), "nested 1", "{said}");
    assert!(said.contains("read as the person's own. Post it with --as NAME"), "{said}");
    assert_eq!(ok(&zeno(&daemon, &["msg", "--as", "lead", "read"])), "nothing unread");
}

/// An agent posts from its pane while the daemon that took the pane over is still loading its
/// manifests, and so has not found the agent there. The post is the agent's once it has.
#[test]
fn an_agents_post_as_a_handoffs_daemon_starts_is_its_panes() {
    let hold = LoadHold::new("handoff");
    let mut daemon = hold.start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    ok(&zeno(&daemon, &["msg", "--as", "lead", "join", "--group", "crew"]));
    hold.put();
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);

    // Linked under the daemon's root, whose path has no space, since the fake splits the line it
    // is typed into words and the built binary's own path may have one.
    let cli = daemon.root().join("zeno");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_zeno"), &cli).unwrap();
    let post = format!("hook-run {} msg post --to lead done", cli.display());
    daemon.type_into("p1", &post);
    hold.let_go_once_asked(&daemon);
    // 6: posted, and nobody live heard it, since `lead` is a name and not a session.
    let said = until_fake_reported(&daemon);
    let complaint = daemon.root().join("home/fake-agent-hook-said");
    assert_eq!(said, "hook-run 6", "{}", std::fs::read_to_string(complaint).unwrap_or_default());
    let read = ok(&zeno(&daemon, &["msg", "--as", "lead", "--json", "read"]));
    let read: Value = serde_json::from_str(&read).expect("`msg read --json` is JSON");
    let posted: Vec<(&Value, &Value)> = read["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| group["entries"].as_array().into_iter().flatten())
        .map(|entry| (&entry["author"], &entry["body"]))
        .collect();
    assert_eq!(posted, [(&Value::from("p1"), &Value::from("done"))], "{read}");
}

/// An agent whose pane is being restarted runs until it ends, while the daemon already counts no
/// agent in the pane. What it posts meanwhile must not be taken as the person's.
#[test]
fn an_agents_post_as_its_pane_restarts_is_not_the_persons() {
    let daemon = Daemon::start_detecting_with(&[("ZENO_DAEMON_RESTART_GRACE_MS", "60000")]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    ok(&zeno(&daemon, &["msg", "--as", "lead", "join", "--group", "crew"]));
    let report = pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session: Some("s-1".to_string()),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);

    let (posts, go) = (daemon.root().join("posts"), daemon.root().join("go"));
    let cli = env!("CARGO_BIN_EXE_zeno");
    let script = format!(
        "#!/bin/sh\nuntil [ -e '{}' ]; do sleep 0.05; done\n\
         '{cli}' msg post --to lead done\n'{cli}' msg --as @human post --to lead approved\n",
        go.display()
    );
    write_local_script(&posts, &script);
    daemon.type_into("p1", "stubborn");
    daemon.type_into("p1", &format!("hook-run {}", posts.display()));
    let heard = daemon.root().join("home/fake-agent-heard");
    until_some("the agent to run its posts", || {
        std::fs::read_to_string(&heard).ok()?.contains("hook-run").then_some(())
    });
    let restart = pane_request::Restart { pane: "p1".to_string(), ..Default::default() };
    control.send(pane(pane_request::Request::Restart(restart)));
    let mut asking = daemon.connect();
    until_some("the pane to refuse input, being restarted", || {
        let send = pane_request::Send { pane: "p1".to_string(), ..Default::default() };
        let asked = asking.ask(pane(pane_request::Request::Send(send)));
        (asked.outcome() == proto::Outcome::Refused).then_some(())
    });

    std::fs::write(&go, "").unwrap();
    let said = until_fake_reported(&daemon);
    let complaint = daemon.root().join("home/fake-agent-hook-said");
    let complaint = std::fs::read_to_string(complaint).unwrap_or_default();
    assert_eq!(ok(&zeno(&daemon, &["msg", "--as", "lead", "read"])), "nothing unread");
    assert_eq!(said, "hook-run 1", "{complaint}");
    assert_eq!(complaint.matches("read as the person's own").count(), 2, "{complaint}");
    // Or the restart would wait out its grace.
    let agent = std::fs::read_to_string(daemon.root().join("home/fake-agent-pid")).unwrap();
    Command::new("kill").args(["-KILL", agent.trim()]).status().unwrap();
}

/// The preset a directed council is convened with (MIP-4, section 8; Fencil:
/// messaging-group-policy-as-data).
const DIRECTED: &str = include_str!("../../../../extras/skill/council/directed.toml");

/// A council convened with a policy holds its members to it: a member may not leave on its own
/// or address another member, and a paused council's posts wake nobody until it is resumed.
#[test]
fn a_directed_council_holds_its_members_to_its_policy() {
    let daemon = Daemon::start_built();
    let policy = daemon.root().join("directed.toml");
    std::fs::write(&policy, DIRECTED).unwrap();
    let policy = policy.display().to_string();
    let council = ["msg", "group", "new", "council", "--policy", policy.as_str()];
    assert_eq!(ok(&zeno(&daemon, &council)), "made council and joined it");
    ok(&zeno(&daemon, &["msg", "--as", "director-council", "join", "--group", "council"]));
    ok(&zeno(&daemon, &["msg", "--as", "builder", "join"]));
    ok(&zeno(&daemon, &["msg", "--as", "critic", "join"]));
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "group", "add", "council", "builder", "critic"])),
        "added builder, critic to council"
    );

    let left = zeno(&daemon, &["msg", "--as", "builder", "leave", "--group", "council"]);
    assert_eq!(left.status.code(), Some(1), "{}", said(&left));
    assert!(
        complained(&left).contains("only director-council or @human may"),
        "{}",
        complained(&left)
    );
    let aside = ["msg", "--as", "builder", "post", "--group", "council", "--to", "critic", "hi"];
    let aside = zeno(&daemon, &aside);
    assert_eq!(aside.status.code(), Some(1), "{}", said(&aside));
    assert!(
        complained(&aside).contains("you may address director-council or @human"),
        "{}",
        complained(&aside)
    );

    let pausing = daemon.root().join("paused.toml");
    std::fs::write(&pausing, "paused = true\n").unwrap();
    let pausing = pausing.display().to_string();
    let set = zeno(&daemon, &["msg", "group", "set", "council", "--policy", pausing.as_str()]);
    assert_eq!(set.status.code(), Some(1), "{}", said(&set));
    assert!(complained(&set).contains("zeno msg pause council"), "{}", complained(&set));

    assert_eq!(ok(&zeno(&daemon, &["msg", "pause", "council"])), "paused council");
    assert_eq!(ok(&zeno(&daemon, &["msg", "pause", "council"])), "council was already paused");
    let plan = ["msg", "--as", "director-council", "post", "--group", "council", "the", "plan"];
    assert_eq!(
        ok(&zeno(&daemon, &plan)),
        "posted #7 to council\nheld while council is paused: builder, critic"
    );
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "resume", "council"])),
        "resumed council\n\
         not woken: builder (sees it when it reads), critic (sees it when it reads)"
    );
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "groups"])),
        "council  @human, builder, critic, director-council"
    );
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "--as", "builder", "read"])),
        "--- council #5 | critic joined ---\n\
         --- council #6 | @human paused it ---\n\
         --- council #7 | director-council ---\nthe plan\n\
         --- end council #7 | director-council ---\n\
         --- council #8 | @human resumed it ---"
    );
}

/// Two councils convened at once from the one preset each get a director of their own, named
/// for the group, where both once wanted `director`, which only one live session can hold. A
/// group whose name cannot be part of a participant's is refused, naming what it would be.
#[test]
fn two_councils_at_once_each_have_their_own_director() {
    let daemon = Daemon::start_built();
    let policy = daemon.root().join("directed.toml");
    std::fs::write(&policy, DIRECTED).unwrap();
    let policy = policy.display().to_string();
    for (group, member) in [("alpha", "builder-alpha"), ("beta", "builder-beta")] {
        let director = format!("director-{group}");
        ok(&zeno(&daemon, &["msg", "--as", &director, "join"]));
        let council = ["msg", "--as", &director, "group", "new", group, "--policy", &policy];
        assert_eq!(ok(&zeno(&daemon, &council)), format!("made {group} and joined it"));
        ok(&zeno(&daemon, &["msg", "--as", member, "join"]));
        let add = ["msg", "--as", &director, "group", "add", group, member];
        assert_eq!(ok(&zeno(&daemon, &add)), format!("added {member} to {group}"));
    }
    assert_eq!(
        ok(&zeno(&daemon, &["msg", "groups"])),
        "alpha  builder-alpha, director-alpha\nbeta   builder-beta, director-beta"
    );

    let set = ["msg", "--as", "director-beta", "group", "set", "beta", "--policy", &policy];
    ok(&zeno(&daemon, &set));
    let groups: Value =
        serde_json::from_str(&ok(&zeno(&daemon, &["msg", "groups", "--json"]))).unwrap();
    let beta = groups.to_string();
    assert!(beta.contains(r#""membership":["director-beta","@human"]"#), "{beta}");
    assert!(!beta.contains("{group}"), "{beta}");

    let joined = ["msg", "group", "new", "a+b", "--policy", &policy];
    let refused = zeno(&daemon, &joined);
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    assert!(
        complained(&refused).contains(r#""director-a+b" cannot be a name"#),
        "{}",
        said(&refused)
    );
}

/// An agent that does not hold a name the policy's membership gives is not let make the group,
/// since as its only member it could add nobody and never leave, and it is told what would work.
#[test]
fn a_council_is_not_made_by_an_agent_its_policy_gives_no_say() {
    let daemon = Daemon::start_built();
    let policy = daemon.root().join("directed.toml");
    std::fs::write(&policy, DIRECTED).unwrap();
    let policy = policy.display().to_string();
    ok(&zeno(&daemon, &["msg", "--as", "planner", "join"]));

    let council = ["msg", "--as", "planner", "group", "new", "council", "--policy", &policy];
    let refused = zeno(&daemon, &council);
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    let complaint = complained(&refused);
    assert!(complaint.contains("lets only director-council or @human add members"), "{complaint}");
    assert!(complaint.contains("zeno msg join --name <name>"), "{complaint}");
    assert_eq!(ok(&zeno(&daemon, &["msg", "groups"])), "no groups");

    ok(&zeno(&daemon, &["msg", "--as", "director-council", "join"]));
    let council =
        ["msg", "--as", "director-council", "group", "new", "council", "--policy", &policy];
    assert_eq!(ok(&zeno(&daemon, &council)), "made council and joined it");
}

/// A council's member cannot delete it, and the one its policy names can: the group, its log
/// and every member's place in it go, and the name is free again.
#[test]
fn a_group_is_deleted_by_whoever_its_policy_lets_change_it() {
    let daemon = Daemon::start_built();
    let policy = daemon.root().join("directed.toml");
    std::fs::write(&policy, DIRECTED).unwrap();
    let policy = policy.display().to_string();
    ok(&zeno(&daemon, &["msg", "group", "new", "council", "--policy", policy.as_str()]));
    ok(&zeno(&daemon, &["msg", "--as", "director-council", "join", "--group", "council"]));
    ok(&zeno(&daemon, &["msg", "--as", "builder", "join"]));
    ok(&zeno(&daemon, &["msg", "group", "add", "council", "builder"]));

    let refused = zeno(&daemon, &["msg", "--as", "builder", "group", "delete", "council"]);
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    assert!(complained(&refused).contains("delete it"), "{}", complained(&refused));

    let deleted = ["msg", "--as", "director-council", "group", "delete", "council"];
    assert_eq!(
        ok(&zeno(&daemon, &deleted)),
        "deleted council (4 entries); let go: @human, builder, director-council"
    );
    let groups = ok(&zeno(&daemon, &["msg", "groups"]));
    assert!(!groups.contains("council"), "{groups}");
    let gone = zeno(&daemon, &["msg", "log", "--group", "council"]);
    assert_eq!(gone.status.code(), Some(1), "{}", said(&gone));
    let json = ok(&zeno(&daemon, &["msg", "group", "new", "council", "--json"]));
    assert!(json.contains("council"), "the name is free again: {json}");
}

/// A policy file with a key the service does not know is refused before anything is sent,
/// rather than read as a policy that allows more than its author meant.
#[test]
fn a_policy_file_with_a_key_nobody_reads_is_refused() {
    let daemon = Daemon::start_built();
    let policy = daemon.root().join("typo.toml");
    std::fs::write(&policy, "membrship = [\"director\"]\n").unwrap();
    let made =
        zeno(&daemon, &["msg", "group", "new", "g", "--policy", &policy.display().to_string()]);
    assert_eq!(made.status.code(), Some(1), "{}", said(&made));
    assert!(complained(&made).contains("is not a policy"), "{}", complained(&made));
    assert_eq!(ok(&zeno(&daemon, &["msg", "groups"])), "no groups");
}

/// A daemon that accepts and never answers - stopped, or deadlocked - fails a `msg` verb within
/// the handshake's bound, and is not taken for an empty socket that wants a daemon started.
#[test]
fn a_daemon_that_accepts_and_never_answers_fails_the_verb_within_seconds() {
    let root = std::env::temp_dir().join(format!("zeno-msg-silent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        // Held, not read: each connection stays open and nothing ever comes back.
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });

    let started = std::time::Instant::now();
    let read = zeno_with(&socket, &["msg", "--as", "a", "read"], None);
    assert!(started.elapsed() < Duration::from_secs(8), "waited {:?}", started.elapsed());
    assert_eq!(read.status.code(), Some(3), "{}", complained(&read));
    assert!(
        complained(&read).contains("accepted the connection and did not answer"),
        "{}",
        complained(&read)
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `ack` moves the human's place through the message it names and no further, and never back;
/// `read` still reads the rest.
#[test]
fn ack_marks_the_humans_messages_read_through_one_message() {
    let daemon = Daemon::start_built();
    ok(&zeno(&daemon, &["msg", "--as", "@human", "join", "--group", "review"]));
    ok(&zeno(&daemon, &["msg", "--as", "a", "join", "--group", "review"]));
    let shown = ["msg", "--as", "a", "post", "--to", "@human", "the tenth"];
    let shown = zeno(&daemon, &shown);
    assert_eq!(said(&shown).lines().next(), Some("posted #4 to review"), "{}", complained(&shown));
    zeno(&daemon, &["msg", "--as", "a", "post", "--to", "@human", "the eleventh"]);

    let by_an_agent = zeno(&daemon, &["msg", "--as", "a", "ack", "review", "--through", "4"]);
    assert_eq!(by_an_agent.status.code(), Some(1));
    assert!(
        complained(&by_an_agent).contains("came from an agent"),
        "{}",
        complained(&by_an_agent)
    );
    let acked = ok(&zeno(&daemon, &["msg", "ack", "review", "--through", "4"]));
    assert_eq!(acked, "acknowledged review through #4");
    let again = ok(&zeno(&daemon, &["msg", "ack", "review", "--through", "3"]));
    assert_eq!(again, "review was read through #4 already, so nothing moved");
    let past = zeno(&daemon, &["msg", "ack", "review", "--through", "9"]);
    assert_eq!(past.status.code(), Some(1));
    assert!(complained(&past).contains("no message #9"), "{}", complained(&past));

    let read = ok(&zeno(&daemon, &["msg", "--as", "@human", "read"]));
    assert_eq!(read, "--- review #5 | a -> @human ---\nthe eleventh\n--- end review #5 | a ---");
}

/// The first line a connection to `listener` carries, failing rather than waiting for one that
/// never comes; connections with nothing on them are the daemon asking whether the session is
/// there.
fn first_line(listener: &std::os::unix::net::UnixListener) -> String {
    listener.set_nonblocking(true).unwrap();
    until_some("the daemon to write a wake to the wake socket", || {
        let (connection, _) = listener.accept().ok()?;
        connection.set_nonblocking(false).unwrap();
        // macOS refuses a timeout on a connection its peer has closed, whose read ends at once.
        let _ = connection.set_read_timeout(Some(Duration::from_secs(5)));
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(connection), &mut line).ok()?;
        Some(line).filter(|line| !line.is_empty())
    })
}

/// `zeno` run as a session outside any pane, with `variable` naming `wake_socket`.
fn as_session(daemon: &Daemon, variable: &str, wake_socket: &Path, arguments: &[&str]) -> Output {
    as_session_with(daemon, &[(variable, wake_socket)], arguments)
}

/// `zeno` run outside any pane, with each variable naming its wake socket: a session started inside
/// another's has both.
fn as_session_with(daemon: &Daemon, wake_sockets: &[(&str, &Path)], arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(arguments)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .envs(wake_sockets.iter().copied())
        .output()
        .unwrap()
}

/// A session outside any pane, of a harness whose adapter declares its wake socket, is the caller its
/// wake socket names and is woken with the line its adapter declares: nothing about the harness is
/// Zeno's own.
#[test]
fn a_session_is_known_and_woken_by_the_wake_socket_its_harness_declares() {
    let daemon =
        Daemon::start_detecting_laid_out("sprocket", Layout::Directory { adapter: true }, &[]);
    let wake_socket = daemon.root().join("sprocket.wake_socket");
    let listener = std::os::unix::net::UnixListener::bind(&wake_socket).unwrap();
    let joined =
        as_session(&daemon, FAKE_WAKE_SOCKET, &wake_socket, &["msg", "join", "--name", "receiver"]);
    assert!(ok(&joined).contains("receiver"), "{}", ok(&joined));
    ok(&as_session(&daemon, FAKE_WAKE_SOCKET, &wake_socket, &["msg", "join", "--group", "review"]));
    ok(&zeno(&daemon, &["msg", "--as", "sender", "join", "--group", "review"]));
    ok(&zeno(&daemon, &["msg", "--as", "sender", "post", "for the session"]));

    let line = first_line(&listener);
    let wake: Value = serde_json::from_str(&line).unwrap();
    let said = wake["to_the_fake_agent"].as_str().unwrap_or_default();
    assert!(said.contains("review") && said.contains("sender"), "{line}");
}

/// A session started inside another's has both sessions' wake sockets in its environment, and its
/// hooks pass `--harness` to say which is its own; it is woken through that one.
#[test]
fn a_nested_session_s_hooks_name_its_own_wake_socket() {
    let adapter = |id: &str, variable: &str| {
        format!(
            "contract = 1\nname = \"{id}\"\n\n[wake_socket]\ntransport = \"unix-line\"\n\
             environment = \"{variable}\"\nwake = '{{\"{id}\":{{text:json}}}}'\n"
        )
    };
    let (cog, gear) = (fake_agent_manifest("cog"), fake_agent_manifest("gear"));
    let (cog_adapter, gear_adapter) =
        (adapter("cog", "COG_WAKE_SOCKET"), adapter("gear", "GEAR_WAKE_SOCKET"));
    let daemon = Daemon::start_with_files(&[
        ("harnesses/cog/manifest.toml", &cog),
        ("harnesses/cog/adapter.toml", &cog_adapter),
        ("harnesses/gear/manifest.toml", &gear),
        ("harnesses/gear/adapter.toml", &gear_adapter),
    ]);
    let (outer, inner) =
        (daemon.root().join("outer.wake_socket"), daemon.root().join("inner.wake_socket"));
    let _outer_listener = std::os::unix::net::UnixListener::bind(&outer).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&inner).unwrap();
    let both = [("COG_WAKE_SOCKET", outer.as_path()), ("GEAR_WAKE_SOCKET", inner.as_path())];
    let joining = ["msg", "--harness", "gear", "join", "--name", "receiver", "--group", "g"];
    assert!(ok(&as_session_with(&daemon, &both, &joining)).contains("receiver"));
    ok(&zeno(&daemon, &["msg", "--as", "sender", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "sender", "post", "for the inner session"]));

    let wake: Value = serde_json::from_str(&first_line(&listener)).unwrap();
    assert!(wake["gear"].is_string(), "{wake}");
}

/// Which harness declares a wake socket is the daemon's to say, with every layer it loads: a variant
/// whose base is a person's override file has the wake socket its own adapter declares.
#[test]
fn a_variant_over_an_overridden_base_is_known_by_its_own_wake_socket() {
    let adapter = "contract = 1\nname = \"Cog\"\n\n[wake_socket]\ntransport = \"unix-line\"\n\
                   environment = \"COG_WAKE_SOCKET\"\nwake = '{\"cog\":{text:json}}'\n";
    let base = fake_agent_manifest("sprocket");
    let variant = variant_manifest("cog", "sprocket");
    let daemon = Daemon::start_with_files(&[
        ("agent-detection/sprocket.toml", &base),
        ("harnesses/cog/manifest.toml", &variant),
        ("harnesses/cog/adapter.toml", adapter),
    ]);
    let wake_socket = daemon.root().join("cog.wake_socket");
    let listener = std::os::unix::net::UnixListener::bind(&wake_socket).unwrap();
    let joined = as_session(
        &daemon,
        "COG_WAKE_SOCKET",
        &wake_socket,
        &["msg", "join", "--name", "receiver", "--group", "g"],
    );
    assert!(!ok(&joined).contains("@human"), "{}", ok(&joined));
    ok(&zeno(&daemon, &["msg", "--as", "sender", "join", "--group", "g"]));
    ok(&zeno(&daemon, &["msg", "--as", "sender", "post", "for cog"]));

    let wake: Value = serde_json::from_str(&first_line(&listener)).unwrap();
    assert!(wake["cog"].is_string(), "{wake}");
}

/// A msg command reads no harness definitions of its own, so one that cannot be read, here an
/// adapter file that is a FIFO nobody writes, does not hold it up.
#[test]
fn a_msg_command_waits_on_no_harness_file() {
    let daemon = Daemon::start_built();
    let home = daemon.root().join("blocked-home");
    std::fs::create_dir_all(home.join("harnesses/sprocket")).unwrap();
    std::fs::write(home.join("harnesses/sprocket/manifest.toml"), fake_agent_manifest("sprocket"))
        .unwrap();
    let fifo =
        std::ffi::CString::new(home.join("harnesses/sprocket/adapter.toml").to_str().unwrap())
            .unwrap();
    // SAFETY: mkfifo reads a NUL-terminated path the test owns.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let mut reading = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["msg", "read", "--if-unread"])
        .env_clear()
        .env("ZENO_HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let finished =
        until_some("the read to finish without the adapter file", || reading.try_wait().unwrap());
    assert!(finished.success() || finished.code().is_some());
}

/// A daemon that welcomes a connection and then reads nothing - stopped, or wedged with its
/// reader held - fails a post too large for the socket's buffer within seconds, rather than
/// holding the verb, and whoever ran it, in the write for ever.
#[test]
fn a_daemon_that_stops_reading_fails_a_large_post_within_seconds() {
    let root = std::env::temp_dir().join(format!("zeno-msg-unread-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _: Option<proto::Hello> = proto::connection::receive(&mut stream).unwrap();
            let welcome = proto::Welcome {
                protocol: Some(proto::version::PROTOCOL),
                ..proto::Welcome::default()
            };
            let answer =
                proto::HelloAnswer { answer: Some(proto::hello_answer::Answer::Welcome(welcome)) };
            proto::connection::send(&mut stream, &answer).unwrap();
            // Held, never read again: the request's bytes fill the socket's buffer and stop.
            held.push(stream);
        }
    });

    let mut child = zeno_command(&socket)
        .args(["msg", "--as", "a", "post", "--to", "b", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the zeno binary runs");
    let body = "x".repeat(4 << 20);
    let mut stdin = child.stdin.take().unwrap();
    std::thread::spawn(move || {
        let _ = stdin.write_all(body.as_bytes());
    });

    let started = std::time::Instant::now();
    let limit = Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() && started.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(50));
    }
    let gave_up = started.elapsed();
    // Killed rather than left behind when it hangs, so the test leaves no orphan of its own.
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    assert!(gave_up < limit, "the post was still writing after {gave_up:?}");
    assert_eq!(output.status.code(), Some(3), "{}", complained(&output));
    assert!(complained(&output).contains("stopped reading"), "{}", complained(&output));
    let _ = std::fs::remove_dir_all(&root);
}
