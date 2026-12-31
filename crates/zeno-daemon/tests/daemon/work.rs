//! Work on the files of another machine, asked for as a pane's code asks. The far machine is this
//! one, reached through the stand-in `ssh`, with a relay before its daemon that can end or hold up
//! the connection such work uses.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prost::Message;
use serde_json::{Value as Json, json};
use zeno_daemon_proto::connection::LARGEST_MESSAGE;
use zeno_daemon_proto::work_frame::Frame;
use zeno_daemon_proto::{self as proto, ConnectionKind, WorkFrame};
use zeno_frame::{read_frame_or_end, write_frame};
use zeno_harness::requests::machine_link;
use zeno_harness::{Control, Daemon, PATIENCE, Pump, Relay, until, until_some};

use crate::api_linked::{LogsOnFailure, identity};
use crate::machine_links::{Ssh, set};

const DOOR: (&str, &str) = ("ZENO_DAEMON_TEST_WORK", "1");

/// What becomes of a frame on its way to the far daemon, or back.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Passes,
    /// It is lost, and both daemons lose the connection.
    Cut,
    /// It is lost, and the connection stays.
    Vanishes,
}

type Rule = Box<dyn FnMut(bool, &Frame) -> Fate + Send>;

/// Passes everything on, but for frames of WORK connections that a rule says otherwise of.
#[derive(Default)]
struct Middle {
    rule: Mutex<Option<Rule>>,
    /// How many WORK connections were made.
    connections: Mutex<usize>,
}

impl Middle {
    /// Has `rule` judge each frame from now on. It is told whether the frame goes to the far
    /// daemon.
    fn judge(&self, rule: impl FnMut(bool, &Frame) -> Fate + Send + 'static) {
        *self.rule.lock().unwrap() = Some(Box::new(rule));
    }

    /// Cuts the connection once, at the first frame that `at` picks.
    fn cut_once(&self, at: impl Fn(bool, &Frame) -> bool + Send + 'static) {
        let mut cut = false;
        self.judge(move |to_far, frame| {
            if !cut && at(to_far, frame) {
                cut = true;
                return Fate::Cut;
            }
            Fate::Passes
        });
    }

    fn connections(&self) -> usize {
        *self.connections.lock().unwrap()
    }

    fn fate(&self, to_far: bool, frame: &[u8]) -> Fate {
        let Some(frame) = WorkFrame::decode(frame).ok().and_then(|frame| frame.frame) else {
            return Fate::Passes;
        };
        self.rule.lock().unwrap().as_mut().map_or(Fate::Passes, |rule| rule(to_far, &frame))
    }

    fn pass(&self, mut from: UnixStream, mut to: UnixStream, to_far: bool) {
        while let Ok(Some(frame)) = read_frame_or_end(&mut from, LARGEST_MESSAGE) {
            match self.fate(to_far, &frame) {
                Fate::Passes if write_frame(&mut to, &frame).is_ok() => {}
                Fate::Vanishes => {}
                Fate::Passes | Fate::Cut => break,
            }
        }
        let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
    }
}

/// A [`Middle`] that a test keeps while the relay uses it.
struct Shared(Arc<Middle>);

impl Pump for Shared {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let Ok(mut upstream) = UnixStream::connect(daemon) else { return };
        let Ok(Some(hello)) = read_frame_or_end(&mut client, LARGEST_MESSAGE) else { return };
        let is_work = proto::Hello::decode(hello.as_slice())
            .is_ok_and(|hello| hello.kind() == ConnectionKind::Work);
        if write_frame(&mut upstream, &hello).is_err() {
            return;
        }
        // Before the far daemon can answer, so that a test never counts too few.
        *self.0.connections.lock().unwrap() += usize::from(is_work);
        let Ok(Some(welcome)) = read_frame_or_end(&mut upstream, LARGEST_MESSAGE) else { return };
        if write_frame(&mut client, &welcome).is_err() {
            return;
        }
        if !is_work {
            let (mut reading, mut sending) =
                (upstream.try_clone().unwrap(), client.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut reading, &mut sending);
                let _ = sending.shutdown(Shutdown::Both);
            });
            let _ = std::io::copy(&mut client, &mut upstream);
            let _ = upstream.shutdown(Shutdown::Both);
            return;
        }
        let middle = Arc::clone(&self.0);
        let (back, back_to) = (upstream.try_clone().unwrap(), client.try_clone().unwrap());
        std::thread::spawn(move || middle.pass(back, back_to, false));
        self.0.pass(client, upstream, true);
    }
}

/// A daemon's test door for work.
struct Door {
    calls: UnixStream,
    answers: BufReader<UnixStream>,
    last: u64,
}

impl Door {
    fn of(daemon: &Daemon) -> Door {
        let path = daemon.socket_path().with_extension("work");
        let calls = until_some("the test's socket for work", || UnixStream::connect(&path).ok());
        calls.set_read_timeout(Some(PATIENCE)).unwrap();
        let answers = BufReader::new(calls.try_clone().unwrap());
        Door { calls, answers, last: 0 }
    }

    fn send(&mut self, call: &str, machine: &str, path: &Path, more: &Json) -> u64 {
        self.last += 1;
        let mut asked = json!({
            "id": self.last, "call": call, "daemon": machine, "path": path, "run": 1,
        });
        for (name, value) in more.as_object().into_iter().flatten() {
            asked[name] = value.clone();
        }
        writeln!(self.calls, "{asked}").unwrap();
        self.last
    }

    fn say(&mut self, call: &Json) {
        writeln!(self.calls, "{call}").unwrap();
    }

    fn answer(&mut self) -> Json {
        let mut line = String::new();
        self.answers.read_line(&mut line).expect("an answer from the test's socket for work");
        serde_json::from_str(&line).expect("an answer as JSON")
    }

    fn ask(&mut self, call: &str, machine: &str, path: &Path, more: &Json) -> Json {
        let id = self.send(call, machine, path, more);
        let answer = self.answer();
        assert_eq!(answer["id"], id);
        answer
    }
}

fn reason(answer: &Json) -> &str {
    assert!(answer["error"].as_str().is_some_and(|words| !words.is_empty()), "no words: {answer}");
    answer["reason"].as_str().unwrap_or_else(|| panic!("it did not fail: {answer}"))
}

/// Two linked daemons.
struct Machines {
    ssh: Ssh,
    middle: Arc<Middle>,
    _relay: Relay,
    _control: Control,
    near: Door,
    near_machine: String,
    far_machine: String,
}

impl Machines {
    fn start() -> Machines {
        Machines::start_with(&[])
    }

    fn start_with(near_environment: &[(&str, &str)]) -> Machines {
        let machines = Machines::connect(near_environment);
        let ssh = &machines.ssh;
        for (daemon, other) in
            [(&ssh.near, &machines.far_machine), (&ssh.far, &machines.near_machine)]
        {
            until(
                "the daemons to know each other",
                || {
                    let seen = daemon.api().subscribe(&[zeno_api::Topic::Machines]);
                    seen.snapshot().machines.iter().any(|machine| {
                        machine.source.as_ref().is_some_and(|source| source.daemon == *other)
                    })
                },
                || format!("{} knows no other", daemon.socket_path().display()),
            );
        }
        machines
    }

    /// [`Machines::start_with`], without waiting until each daemon has read the other's panes.
    fn connect(near_environment: &[(&str, &str)]) -> Machines {
        let mut near_environment = near_environment.to_vec();
        near_environment.push(DOOR);
        let ssh = Ssh::start_between(&near_environment, &[DOOR]);
        let middle = Arc::new(Middle::default());
        let relay = Relay::start(
            ssh.far.root(),
            ssh.far.socket_path(),
            Arc::new(Shared(Arc::clone(&middle))),
        );
        let mut control = ssh.near.connect();
        let through_relay = proto::SshMachine {
            socket: Some(relay.socket_path().to_str().unwrap().to_string()),
            ..ssh.machine("devenv")
        };
        set(&mut control, vec![through_relay], false);
        machine_link(&mut control, "devenv");
        let (near_machine, far_machine) = (identity(&ssh.near), identity(&ssh.far));
        let near = Door::of(&ssh.near);
        Machines { ssh, middle, _relay: relay, _control: control, near, near_machine, far_machine }
    }

    /// Asks the near daemon about a file of the far machine.
    fn ask(&mut self, call: &str, path: &Path, more: &Json) -> Json {
        let _logs = LogsOnFailure(&[&self.ssh.near, &self.ssh.far]);
        self.near.ask(call, &self.far_machine, path, more)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.ssh.far.root().join(name)
    }

    fn logins_for_work(&self) -> usize {
        fs::read_to_string(&self.ssh.log).unwrap().lines().filter(|line| *line == "traffic").count()
    }
}

fn written(answer: &Json) {
    assert_eq!(answer["done"], Json::Null, "{answer}");
    assert!(answer.get("reason").is_none(), "{answer}");
}

fn long() -> String {
    "a line of a file longer than any window\n".repeat(40_000)
}

/// Whichever daemon asks, and whether the file is its own or the other's, one connection serves
/// them all.
#[test]
fn either_daemon_reads_and_writes_files_of_both_machines() {
    let mut machines = Machines::start();
    let mut far = Door::of(&machines.ssh.far);
    let (near_machine, far_machine) = (machines.near_machine.clone(), machines.far_machine.clone());
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let doors = [("near", &mut machines.near), ("far", &mut far)];
    for (asker, door) in doors {
        for (owner, machine) in [("near", &near_machine), ("far", &far_machine)] {
            let path = machines.ssh.far.root().join(format!("{asker}-{owner}.txt"));
            assert_eq!(door.ask("stat", machine, &path, &json!({}))["done"], Json::Null);
            assert_eq!(reason(&door.ask("read", machine, &path, &json!({}))), "not_found");

            let content = format!("{asker} wrote this\n{}", long());
            written(&door.ask("write", machine, &path, &json!({ "content": content })));
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            let read = door.ask("read", machine, &path, &json!({}));
            assert!(read["done"] == content.as_str(), "{asker} read something else of {owner}");
            let found = door.ask("stat", machine, &path, &json!({}));
            assert_eq!(found["done"]["kind"], "file");
            assert_eq!(found["done"]["size_bytes"], content.len());
            assert!(found["done"]["modified_at_ms"].as_i64().unwrap() > 0);
        }
    }
    assert_eq!(machines.middle.connections(), 1);
    assert_eq!(machines.logins_for_work(), 1, "the work is on the machine's second connection");
}

/// A write to another machine does what `zeno.fs.write` does on this one, whatever is at the path.
#[test]
fn a_write_there_does_exactly_what_a_write_here_does() {
    let mut machines = Machines::start();
    let root = machines.ssh.far.root().join("writes");
    let mut outcomes = Vec::new();
    for machine in [machines.near_machine.clone(), machines.far_machine.clone()] {
        let directory = root.join(&machine);
        fs::create_dir_all(directory.join("locked")).unwrap();
        fs::set_permissions(directory.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::write(directory.join("script"), "old").unwrap();
        fs::set_permissions(directory.join("script"), fs::Permissions::from_mode(0o751)).unwrap();
        fs::write(directory.join("target"), "old").unwrap();
        symlink(directory.join("target"), directory.join("link")).unwrap();
        fs::write(directory.join("log"), "one ").unwrap();
        fs::write(directory.join("in-place"), "a longer one").unwrap();

        let mut outcome = Vec::new();
        for (name, more) in [
            ("new", json!({})),
            ("script", json!({})),
            ("link", json!({})),
            ("link", json!({ "in_place": true })),
            ("locked/file", json!({})),
            (".", json!({})),
            ("missing/file", json!({})),
            ("made/for/it", json!({ "create_parents": true })),
            ("log", json!({ "append": true })),
            ("in-place", json!({ "in_place": true })),
        ] {
            let mut more = more;
            more["content"] = "new".into();
            let answer = machines.near.ask("write", &machine, &directory.join(name), &more);
            let path = directory.join(name);
            let found = fs::symlink_metadata(&path).ok();
            outcome.push((
                name,
                answer.get("reason").cloned(),
                answer.get("error").cloned(),
                found.as_ref().map(|found| (found.is_symlink(), found.permissions().mode())),
                fs::read_to_string(&path).ok(),
            ));
        }
        let mut left: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        fs::set_permissions(directory.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        outcomes.push((outcome, left));
    }
    assert_eq!(outcomes[1], outcomes[0], "there, and then here");
    let reasons: Vec<_> = outcomes[0].0.iter().filter_map(|(_, why, ..)| why.clone()).collect();
    let refused = ["not_regular", "not_regular", "permission_denied", "not_regular", "not_found"];
    assert_eq!(reasons, refused, "a link, the same in place, a locked directory, a directory");
}

#[test]
fn a_file_too_large_is_refused_there_too() {
    let mut machines = Machines::start();
    let path = machines.file("large");
    fs::write(&path, "12345").unwrap();
    assert_eq!(reason(&machines.ask("read", &path, &json!({ "max_bytes": 4 }))), "too_large");
    assert_eq!(machines.ask("read", &path, &json!({ "max_bytes": 5 }))["done"], "12345");

    let content = "x".repeat(4 * 1024 * 1024 + 1);
    assert_eq!(reason(&machines.ask("write", &path, &json!({ "content": content }))), "too_large");
    assert_eq!(fs::read_to_string(&path).unwrap(), "12345");
}

/// Both machines have a checkout at one path, and here even one file, so the machine in the file
/// is all that tells them apart. A name serves where the identity is of a daemon that is gone.
#[test]
fn a_file_is_found_by_its_daemon_and_then_by_its_machines_name() {
    let mut machines = Machines::start();
    let path = machines.file("file");
    fs::write(&path, "there").unwrap();
    let mut find = |daemon: &str, machine: &str| {
        machines.near.ask("read", daemon, &path, &json!({ "machine": machine }))
    };
    assert_eq!(find("a daemon since replaced", "devenv")["done"], "there");
    let lost = find("a daemon since replaced", "gone");
    assert_eq!(reason(&lost), "unreachable");
    assert_eq!(lost["error"], "gone is not connected.");
}

#[test]
fn a_write_cut_off_before_it_was_all_sent_changes_nothing() {
    let mut machines = Machines::start();
    let path = machines.file("file");
    fs::write(&path, "old").unwrap();
    // Longer than a stream's first credit, so its end cannot have been sent.
    machines.middle.cut_once(|to_far, frame| to_far && matches!(frame, Frame::Data(_)));
    let answer = machines.ask("write", &path, &json!({ "content": long() }));
    assert_eq!(reason(&answer), "unreachable");
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");

    written(&machines.ask("write", &path, &json!({ "content": "new" })));
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(machines.middle.connections(), 2, "the next call connected again");
}

#[test]
fn a_write_whose_answer_is_lost_is_unknown_and_never_repeated() {
    let mut machines = Machines::start();
    let path = machines.file("log");
    machines.middle.cut_once(|to_far, frame| !to_far && matches!(frame, Frame::Answer(_)));
    let more = json!({ "content": "once\n", "append": true });
    assert_eq!(reason(&machines.ask("write", &path, &more)), "unknown");
    assert_eq!(fs::read_to_string(&path).unwrap(), "once\n");
}

#[test]
fn a_read_whose_answer_is_lost_is_asked_for_again() {
    let mut machines = Machines::start();
    let path = machines.file("file");
    fs::write(&path, long()).unwrap();
    for at_answer in [false, true] {
        machines.middle.cut_once(move |to_far, frame| {
            !to_far
                && match frame {
                    Frame::Data(_) => !at_answer,
                    Frame::Answer(_) => at_answer,
                    _ => false,
                }
        });
        let answer = machines.ask("read", &path, &json!({}));
        assert!(answer["done"] == long().as_str(), "{}", answer["reason"]);
    }
    assert_eq!(machines.middle.connections(), 3);
}

/// A link that hangs says nothing, so only the clock ends a call on it.
#[test]
fn a_call_that_nobody_answers_times_out() {
    let mut machines = Machines::start_with(&[("ZENO_DAEMON_TEST_WORK_PATIENCE_MS", "1000")]);
    let path = machines.file("file");
    fs::write(&path, "content").unwrap();
    assert_eq!(machines.ask("read", &path, &json!({}))["done"], "content");
    machines.middle.judge(|to_far, frame| match frame {
        Frame::Answer(_) | Frame::Close(_) if !to_far => Fate::Vanishes,
        _ => Fate::Passes,
    });
    let asked = Instant::now();
    assert_eq!(reason(&machines.ask("read", &path, &json!({}))), "timeout");
    assert!(asked.elapsed() >= Duration::from_secs(1));

    machines.middle.judge(|_, _| Fate::Vanishes);
    let answer = machines.ask("write", &path, &json!({ "content": long() }));
    assert_eq!(reason(&answer), "unreachable", "its end was never sent");
    assert_eq!(fs::read_to_string(&path).unwrap(), "content");
}

#[test]
fn an_older_daemon_is_said_to_be_too_old() {
    let mut machines = Machines::connect(&[("ZENO_DAEMON_PEERS_SPEAK", "1.31")]);
    let path = machines.file("file");
    let more = json!({ "content": "new", "machine": "devenv" });
    let answer = until_some("the daemons to be linked", || {
        let answer = machines.ask("write", &path, &more);
        (reason(&answer) != "unreachable").then_some(answer)
    });
    assert_eq!(reason(&answer), "peer_too_old");
    assert!(!path.exists());
    assert_eq!(machines.middle.connections(), 0);
}

/// Where the machine refuses a second login, the work goes over the panes' connection.
#[test]
fn a_machine_that_takes_one_login_is_worked_on_over_it() {
    let mut machines = Machines::start();
    fs::write(format!("{}.one-login", machines.ssh.log.display()), "").unwrap();
    let path = machines.file("file");
    written(&machines.ask("write", &path, &json!({ "content": long() })));
    let read = machines.ask("read", &path, &json!({}));
    assert!(read["done"] == long().as_str(), "{}", read["reason"]);
}

/// A dropped call and an ended run are never answered, and the calls after them are.
#[test]
fn what_is_dropped_is_not_answered_and_an_ended_run_is_refused() {
    let mut machines = Machines::start();
    let path = machines.file("file");
    fs::write(&path, "content").unwrap();
    assert_eq!(machines.ask("read", &path, &json!({}))["done"], "content");
    machines.middle.judge(|to_far, frame| match frame {
        Frame::Answer(_) if !to_far => Fate::Vanishes,
        _ => Fate::Passes,
    });
    let far = machines.far_machine.clone();
    let dropped = machines.near.send("read", &far, &path, &json!({}));
    machines.near.send("read", &far, &path, &json!({ "run": 2 }));
    machines.near.say(&json!({ "call": "drop", "id": dropped }));
    machines.near.say(&json!({ "call": "end_run", "run": 2 }));
    machines.middle.judge(|_, _| Fate::Passes);

    let refused = machines.ask("read", &path, &json!({ "run": 2 }));
    assert_eq!(reason(&refused), "cancelled");
    assert_eq!(machines.ask("read", &path, &json!({}))["done"], "content");
}
