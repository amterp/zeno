//! Work on the files of another machine, asked for as a pane's code asks. The far machine is this
//! one, reached through the stand-in `ssh`, with a relay before its daemon that can end or hold up
//! the connection such work uses.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use prost::Message;
use serde_json::{Value as Json, json};
use zeno_daemon_proto::connection::LARGEST_MESSAGE;
use zeno_daemon_proto::work_frame::Frame;
use zeno_daemon_proto::{self as proto, ConnectionKind, WorkFrame};
use zeno_frame::{read_frame_or_end, write_frame};
use zeno_harness::requests::{events_until, events_until_from, machine_link, subscribe_request};
use zeno_harness::{Control, Daemon, HeldCopies, PATIENCE, Pump, Relay, until, until_some};

use crate::api_linked::{LogsOnFailure, identity};
use crate::copies::{cancel, newest};
use crate::machine_links::{Ssh, set};
use crate::support::daemon_with;

pub(crate) const DOOR: (&str, &str) = ("ZENO_DAEMON_TEST_WORK", "1");

fn patience(milliseconds: &str) -> (&str, &str) {
    ("ZENO_DAEMON_TEST_WORK_PATIENCE_MS", milliseconds)
}

/// What becomes of a frame on its way to the far daemon, or back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Fate {
    Passes,
    /// It is lost, and both daemons lose the connection.
    Cut,
    /// It is lost, and the connection stays.
    Vanishes,
}

type Rule = Box<dyn FnMut(bool, &Frame) -> Fate + Send>;

/// Passes everything on, but for frames of WORK connections that a rule says otherwise of.
#[derive(Default)]
pub(crate) struct Middle {
    rule: Mutex<Option<Rule>>,
    /// How many WORK connections were made.
    connections: Mutex<usize>,
}

impl Middle {
    /// Has `rule` judge each frame from now on. It is told whether the frame goes to the far
    /// daemon.
    pub(crate) fn judge(&self, rule: impl FnMut(bool, &Frame) -> Fate + Send + 'static) {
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
pub(crate) struct Door {
    calls: UnixStream,
    answers: BufReader<UnixStream>,
    last: u64,
}

impl Door {
    pub(crate) fn of(daemon: &Daemon) -> Door {
        let path = daemon.socket_path().with_extension("work");
        let calls = until_some("the test's socket for work", || UnixStream::connect(&path).ok());
        calls.set_read_timeout(Some(PATIENCE)).unwrap();
        let answers = BufReader::new(calls.try_clone().unwrap());
        Door { calls, answers, last: 0 }
    }

    pub(crate) fn send(&mut self, call: &str, machine: &str, path: &Path, more: &Json) -> u64 {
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

    pub(crate) fn say(&mut self, call: &Json) {
        writeln!(self.calls, "{call}").unwrap();
    }

    pub(crate) fn answer(&mut self) -> Json {
        let mut line = String::new();
        self.answers.read_line(&mut line).expect("an answer from the test's socket for work");
        serde_json::from_str(&line).expect("an answer as JSON")
    }

    pub(crate) fn ask(&mut self, call: &str, machine: &str, path: &Path, more: &Json) -> Json {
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
pub(crate) struct Machines {
    pub(crate) ssh: Ssh,
    pub(crate) middle: Arc<Middle>,
    _relay: Relay,
    _control: Control,
    pub(crate) near: Door,
    pub(crate) near_machine: String,
    pub(crate) far_machine: String,
}

impl Machines {
    pub(crate) fn start() -> Machines {
        Machines::start_with(&[], &[])
    }

    pub(crate) fn start_with(
        near_environment: &[(&str, &str)],
        far_environment: &[(&str, &str)],
    ) -> Machines {
        let machines = Machines::connect(near_environment, far_environment);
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
    pub(crate) fn connect(
        near_environment: &[(&str, &str)],
        far_environment: &[(&str, &str)],
    ) -> Machines {
        let mut near_environment = near_environment.to_vec();
        near_environment.push(DOOR);
        let mut far_environment = far_environment.to_vec();
        far_environment.push(DOOR);
        let ssh = Ssh::start_between(&near_environment, &far_environment);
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

    /// Cuts the connection, and every one made after it until the middle is told otherwise.
    fn cut_off(&mut self) {
        self.middle.judge(|_, _| Fate::Cut);
        // Something has to cross for a connection to be cut at.
        let nowhere = self.file("nowhere");
        let crossing = self.near.send("write", &self.far_machine, &nowhere, &json!({}));
        while self.near.answer()["id"] != crossing {}
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.ssh.far.root().join(name)
    }

    /// Has a new daemon take over from the far one.
    pub(crate) fn replace_far(&mut self) {
        let answer = self.ssh.far.replace(None);
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    }

    /// Ends the far daemon and starts another in its place.
    pub(crate) fn restart_far(&mut self) {
        let far = &mut self.ssh.far;
        // SAFETY: it signals the daemon that this test started and still holds.
        unsafe { libc::kill(far.pid().cast_signed(), libc::SIGTERM) };
        far.wait_for_exit();
        far.restart();
    }

    fn logins_for_work(&self) -> usize {
        fs::read_to_string(&self.ssh.log).unwrap().lines().filter(|line| *line == "traffic").count()
    }
}

pub(crate) fn written(answer: &Json) {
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

/// Nothing can stop a write on a disk that does not answer, so it goes on after its asker has had
/// enough.
#[test]
fn a_write_that_timed_out_there_never_replaces_a_newer_one() {
    let mut machines = Machines::start_with(&[patience("3000")], &[]);
    let machine = machines.far_machine.clone();
    newer_write_stays(&mut machines, &machine, |near, older| {
        let answer = near.answer();
        assert_eq!((answer["id"].as_u64(), reason(&answer)), (Some(older), "timeout"));
    });
}

#[test]
fn a_write_that_was_dropped_here_never_replaces_a_newer_one() {
    let mut machines = Machines::start();
    let machine = machines.near_machine.clone();
    newer_write_stays(&mut machines, &machine, |near, older| {
        near.say(&json!({ "call": "drop", "id": older }));
    });
}

/// Holds up a write until nobody waits for it any more, and has another begin before it goes on.
fn newer_write_stays(
    machines: &mut Machines,
    machine: &str,
    until_unwanted: impl FnOnce(&mut Door, u64),
) {
    let path = machines.file("file");
    let (hold, reached) = (path.with_added_extension("hold"), path.with_added_extension("held"));
    let near = &mut machines.near;
    fs::write(&hold, "").unwrap();
    let older = near.send("write", machine, &path, &json!({ "content": "older" }));
    until_some("the older write to be held", || reached.exists().then_some(()));
    until_unwanted(near, older);

    let newer = near.send("write", machine, &path, &json!({ "content": "newer" }));
    // A newer write that does not wait for the older one has the time to finish first.
    let until = Instant::now() + Duration::from_millis(300);
    while !path.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::remove_file(&reached).unwrap();
    let answer = near.answer();
    assert_eq!(answer["id"], newer);
    written(&answer);
    until_some("both writes to end", || {
        let mut files = fs::read_dir(path.parent().unwrap()).unwrap().flatten();
        let is_part = |name: &str| name.starts_with(".zeno-write-");
        (!files.any(|file| file.file_name().to_str().is_some_and(is_part))).then_some(())
    });
    assert_eq!(fs::read_to_string(&path).unwrap(), "newer");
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
    let mut machines = Machines::start_with(&[patience("1000")], &[]);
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
    let mut machines = Machines::connect(&[("ZENO_DAEMON_PEERS_SPEAK", "1.31")], &[]);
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

/// Each has a thread that nothing can end before the disk answers, whichever pane asked.
#[test]
fn canceled_reads_that_still_wait_for_the_disk_are_limited() {
    let daemon = daemon_with(&[DOOR]);
    let _logs = LogsOnFailure(&[&daemon]);
    let (stuck, healthy) = (daemon.root().join("stuck"), daemon.root().join("healthy"));
    fs::write(&stuck, "late").unwrap();
    fs::write(&healthy, "content").unwrap();
    let hold = stuck.with_added_extension("hold");
    fs::write(&hold, "").unwrap();
    let this = identity(&daemon);
    let mut door = Door::of(&daemon);
    for run in 1..=16 {
        let of_run = json!({ "run": run });
        assert_eq!(door.ask("read", &this, &healthy, &of_run)["done"], "content");
        let read = door.send("read", &this, &stuck, &of_run);
        door.say(&json!({ "call": "drop", "id": read }));
        door.say(&json!({ "call": "end_run", "run": run }));
    }
    let refused = door.ask("read", &this, &healthy, &json!({ "run": 17 }));
    assert_eq!(reason(&refused), "file_limit");
    let other = json!({ "plugin": "other", "run": 18 });
    assert_eq!(door.ask("read", &this, &healthy, &other)["done"], "content");

    fs::remove_file(&hold).unwrap();
    until_some("the limit to be over", || {
        let answer = door.ask("read", &this, &healthy, &json!({ "run": 17 }));
        (answer["done"] == "content").then_some(())
    });
}

pub(crate) fn sh(script: &str) -> Json {
    json!({ "argv": ["/bin/sh", "-c", script] })
}

pub(crate) fn and(mut more: Json, name: &str, value: impl Into<Json>) -> Json {
    more[name] = value.into();
    more
}

/// Whether the process whose id a program wrote to `path` is there.
fn runs(path: &Path) -> bool {
    let pid = until_some("a program to write its process id", || {
        fs::read_to_string(path).ok()?.trim().parse::<i32>().ok()
    });
    // SAFETY: signal 0 only asks whether the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn gone(path: &Path) {
    until("the program to end", || !runs(path), || format!("{} still runs", path.display()));
}

/// Everything a spawned program tells until it exits.
pub(crate) fn story(door: &mut Door, id: u64) -> (Vec<String>, Json) {
    let mut lines = Vec::new();
    loop {
        let told = door.answer();
        assert_eq!(told["id"], id);
        assert!(told.get("reason").is_none(), "it was refused: {told}");
        assert_eq!(told["dropped"], 0, "{told}");
        let new = told["lines"].as_array().into_iter().flatten();
        lines.extend(new.map(|line| line.as_str().unwrap().to_string()));
        if let Some(exit) = told.get("exit") {
            return (lines, exit.clone());
        }
    }
}

/// Every file of the near machine, as a copy between machines finds them, is where the far one's
/// are.
fn copies_between() -> Machines {
    let home = std::env::temp_dir();
    Machines::start_with(&[("ZENO_TEST_FAR_HOME", home.to_str().unwrap())], &[])
}

fn one_file(machine: &str, path: &Path) -> Json {
    json!({ "files": [{ "daemon": machine, "path": path }] })
}

#[test]
fn files_are_copied_between_any_machines_whichever_daemon_is_asked() {
    let mut machines = copies_between();
    let mut far = Door::of(&machines.ssh.far);
    let (near_machine, far_machine) = (machines.near_machine.clone(), machines.far_machine.clone());
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let from = machines.ssh.far.root().join("from.txt");
    fs::write(&from, long()).unwrap();
    for (asker, door) in [("near", &mut machines.near), ("far", &mut far)] {
        for (source, target) in [
            (&near_machine, &near_machine),
            (&near_machine, &far_machine),
            (&far_machine, &near_machine),
            (&far_machine, &far_machine),
        ] {
            let to = machines.ssh.far.root().join(format!("{asker}-{source}-{target}"));
            fs::create_dir(&to).unwrap();
            for name in ["from.txt", "from 2.txt"] {
                let answer = door.ask("copy", target, &to, &one_file(source, &from));
                let there = json!([{ "daemon": target, "path": to.join(name) }]);
                assert_eq!(answer["files"], there, "asked of {asker}: {answer}");
                assert!(answer.get("reason").is_none(), "{answer}");
                assert_eq!(fs::read_to_string(to.join(name)).unwrap(), long());
            }
        }
    }
}

#[test]
fn a_copy_that_fails_says_why_and_what_arrived_before() {
    let mut machines = copies_between();
    let (near, far) = (machines.near_machine.clone(), machines.far_machine.clone());
    // As long as a name can be, so there is no room for a number when it is taken.
    let longest = "n".repeat(255);
    let (one, full) = (machines.file("one"), machines.file(&longest));
    fs::write(&one, "1").unwrap();
    fs::write(&full, "2").unwrap();
    for target in [&near, &far] {
        let to = machines.file(&format!("to-{target}"));
        fs::create_dir(&to).unwrap();
        fs::write(to.join(&longest), "taken").unwrap();
        let place = |path: &Path| json!({ "daemon": far, "path": path });
        let arrived = json!([{ "daemon": target, "path": to.join("one") }]);
        for (second, said, files) in [
            (machines.ssh.far.root().join("missing"), "does not exist", json!([])),
            (full.clone(), "too long", arrived),
        ] {
            let more = json!({ "files": [place(&one), place(&second), place(&one)] });
            let answer = machines.near.ask("copy", target, &to, &more);
            assert_eq!(reason(&answer), "io_error");
            assert!(answer["error"].as_str().unwrap().contains(said), "{said}: {answer}");
            assert_eq!(answer["files"], files, "{said}");
        }
        assert_eq!(fs::read_dir(&to).unwrap().count(), 2, "nothing is left of what failed");
        assert_eq!(fs::read_to_string(to.join(&longest)).unwrap(), "taken");
    }
    let answer = machines.near.ask("copy", &near, &one, &one_file("a daemon since replaced", &one));
    assert_eq!(reason(&answer), "unreachable");
}

/// The bytes of a copy within one machine never leave it, and yet a window sees the copy and can
/// end it. So does whatever else ends the code that waits.
#[test]
fn a_copy_within_another_machine_is_that_daemon_s_own_and_ends_from_either_side() {
    let held = HeldCopies::begin("held-copies");
    let mut machines = Machines::start_with(&[], &[("PATH", &held.path())]);
    let far = machines.far_machine.clone();
    let from = machines.file("from");
    fs::write(&from, long()).unwrap();
    let mut window = machines.ssh.far.connect();
    window.ask(subscribe_request());
    let mut near_window = machines.ssh.near.connect();
    near_window.ask(subscribe_request());
    for (run, end) in ["cancel", "drop", "end_run"].into_iter().enumerate() {
        let to = machines.file(end);
        fs::create_dir(&to).unwrap();
        let more = and(one_file(&far, &from), "run", run);
        let id = machines.near.send("copy", &far, &to, &more);
        let events = events_until(&mut window, "the copy to be shown", |events| {
            newest(events).is_some_and(|copies| !copies.is_empty())
        });
        let [copy] = newest(&events).unwrap() else { panic!("{events:?}") };
        assert_eq!(copy.name, "from");
        assert_eq!((copy.from_machine.as_str(), copy.to_machine.as_str()), ("", ""));
        let mut heard = Vec::new();
        if end == "cancel" {
            let canceled = window.ask(cancel(&copy.id));
            assert_eq!(canceled.outcome(), proto::Outcome::Done);
            heard = canceled.events;
            let answer = machines.near.answer();
            assert_eq!((answer["id"].as_u64(), reason(&answer)), (Some(id), "cancelled"));
        } else {
            machines.near.say(&json!({ "call": end, "id": id, "run": run }));
        }
        events_until_from(&mut window, heard, "the copy to be gone", |events| {
            newest(events).is_some_and(<[_]>::is_empty)
        });
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0, "{end} left something there");
    }
    let told = near_window.ask(cancel("no copy")).events;
    assert_eq!(newest(&told), None, "the near daemon ran no copy");
    drop(held);
    let to = machines.file("cancel");
    let answer = machines.near.ask("copy", &far, &to, &one_file(&far, &from));
    assert_eq!(answer["files"], json!([{ "daemon": far, "path": to.join("from") }]), "{answer}");
}

#[test]
fn a_copy_whose_answer_is_lost_is_unknown_and_never_repeated() {
    let mut machines = Machines::start();
    let far = machines.far_machine.clone();
    let (from, to) = (machines.file("from"), machines.file("to"));
    fs::write(&from, "once").unwrap();
    fs::create_dir(&to).unwrap();
    machines.middle.cut_once(|to_far, frame| !to_far && matches!(frame, Frame::Answer(_)));
    let answer = machines.ask("copy", &to, &one_file(&far, &from));
    assert_eq!(reason(&answer), "unknown");
    assert_eq!(answer["files"], json!([]));
    assert_eq!(fs::read_dir(&to).unwrap().count(), 1);
}

#[test]
fn a_program_there_runs_as_one_here_does() {
    let mut machines = Machines::start();
    let directory = machines.file("directory");
    fs::create_dir_all(&directory).unwrap();
    let directory = directory.canonicalize().unwrap();
    let mut outcomes = Vec::new();
    for machine in [machines.near_machine.clone(), machines.far_machine.clone()] {
        let mut outcome = Vec::new();
        for more in [
            sh("pwd; echo $GIVEN; echo oops >&2; exit 3"),
            and(json!({ "argv": ["/bin/cat"] }), "stdin", &long()[..1 << 20]),
            and(sh("echo one; echo two; printf three"), "pattern", "^three$"),
            and(sh("echo one"), "pattern", "^three$"),
            and(sh("echo one"), "pattern", "("),
            and(sh("echo 12345; echo 1234 >&2"), "max_output_bytes", 5),
            and(sh("echo begun; exec sleep 60"), "timeout_ms", 300),
            sh("kill -TERM $$"),
            json!({ "argv": ["/nonexistent/program"] }),
        ] {
            let answer = machines.near.ask("exec", &machine, &directory, &more);
            outcome.push((
                answer["done"].clone(),
                answer["reason"].clone(),
                answer["error"].clone(),
            ));
        }
        let missing = directory.join("missing");
        let answer = machines.near.ask("exec", &machine, &missing, &sh("true"));
        outcome.push((Json::Null, answer["reason"].clone(), answer["error"].clone()));
        outcomes.push(outcome);
    }
    assert_eq!(outcomes[1], outcomes[0], "there, and then here");
    let here = &outcomes[0];
    let first = &here[0].0;
    assert_eq!(first["stdout"], format!("{}\nby the test\n", directory.display()));
    assert_eq!((&first["stderr"], &first["code"]), (&json!("oops\n"), &json!(3)));
    assert!(here[1].0["stdout"] == long()[..1 << 20], "stdin did not come back");
    assert_eq!([&here[2].0["matched"], &here[3].0["matched"]], [true, false]);
    assert_eq!(here[4].1, "invalid_match");
    assert_eq!(here[5].0["truncated"], json!([true, false]));
    assert_eq!((&here[6].0["timed_out"], &here[6].0["stdout"]), (&json!(true), &json!("begun\n")));
    assert_eq!(here[7].0["signal"], libc::SIGTERM);
    assert_eq!([&here[8].1, &here[9].1], ["not_found", "not_found"]);
}

#[test]
fn a_program_cut_off_never_ran_or_may_have_and_is_not_run_again() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let log = machines.file("log");
    let once = sh(&format!("echo ran >> {}", log.display()));
    machines.middle.cut_once(|to_far, frame| to_far && matches!(frame, Frame::Data(_)));
    let with_stdin = and(once.clone(), "stdin", &long()[..1 << 20]);
    assert_eq!(reason(&machines.ask("exec", &directory, &with_stdin)), "unreachable");
    assert!(!log.exists());

    let is_result = |frame: &Frame| {
        matches!(frame, Frame::Answer(answer)
            if matches!(answer.answer, Some(proto::work_answer::Answer::ProgramResult(_))))
    };
    machines.middle.cut_once(move |to_far, frame| !to_far && is_result(frame));
    assert_eq!(reason(&machines.ask("exec", &directory, &once)), "unknown");
    assert_eq!(fs::read_to_string(&log).unwrap(), "ran\n");
}

/// A daemon runs eight programs at a time for another. The time limit of one that waits its turn
/// has not begun.
#[test]
fn a_program_that_waits_its_turn_there_keeps_all_its_time() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let far = machines.far_machine.clone();
    let release = machines.file("release");
    let waits = format!("until [ -e {} ]; do sleep 0.05; done", release.display());
    for _ in 0..8 {
        machines.near.send("exec", &far, &directory, &sh(&waits));
    }
    let ninth = and(sh("sleep 0.2; echo ran"), "timeout_ms", 1000);
    let ninth = machines.near.send("exec", &far, &directory, &ninth);
    std::thread::sleep(Duration::from_millis(1500));
    fs::write(&release, "").unwrap();
    let answers: Vec<_> = (0..9).map(|_| machines.near.answer()).collect();
    let answer = answers.iter().find(|answer| answer["id"] == ninth).unwrap();
    assert_eq!(answer["done"]["stdout"], "ran\n", "{answer}");
}

#[test]
fn a_program_that_nobody_waits_for_any_more_is_ended_there() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let far = machines.far_machine.clone();
    for call in ["exec", "spawn"] {
        for end in ["drop", "end_run"] {
            let pid = machines.file(&format!("{call}-{end}"));
            let run = if end == "drop" { 1 } else { directory.as_os_str().len() + call.len() };
            let more = and(sh(&format!("echo $$ > {}; exec sleep 60", pid.display())), "run", run);
            let id = machines.near.send(call, &far, &directory, &more);
            assert!(runs(&pid));
            machines.near.say(&json!({ "call": end, "id": id, "run": run }));
            gone(&pid);
        }
    }
}

#[test]
fn a_program_that_goes_on_tells_what_it_does_and_ends_when_told() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    for machine in [machines.near_machine.clone(), machines.far_machine.clone()] {
        let near = &mut machines.near;
        let id = near.send(
            "spawn",
            &machine,
            &directory,
            &sh("echo $GIVEN; sleep 0.3; echo oops >&2; exit 3"),
        );
        let (lines, exit) = story(near, id);
        assert_eq!(lines, ["Stdout: by the test", "Stderr: oops"]);
        assert_eq!((&exit["code"], &exit["reason"]), (&json!(3), &Json::Null));

        let id = near.send("spawn", &machine, &directory, &sh("echo up; exec sleep 60"));
        assert_eq!(near.answer()["started"], Json::Null);
        near.say(&json!({ "call": "stop", "id": id }));
        let (_, exit) = story(near, id);
        assert_eq!((&exit["signal"], &exit["reason"]), (&json!(libc::SIGTERM), &json!("killed")));

        let id = near.send("spawn", &machine, &directory, &json!({ "argv": ["/no/program"] }));
        let told = near.answer();
        assert_eq!(told["started"]["reason"], "not_found", "{told}");
        let exit =
            if told.get("exit").is_some() { told["exit"].clone() } else { story(near, id).1 };
        assert_eq!(exit["reason"], "error");
        assert!(exit["error"].as_str().unwrap().contains("could not start `/no/program`"));
    }
}

/// Its code hears nothing of a lost connection, and gets every line once and in order.
#[test]
fn a_program_goes_on_through_lost_connections() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let far = machines.far_machine.clone();
    let (mut frames, mut cuts) = (0, 0);
    machines.middle.judge(move |to_far, frame| {
        if !to_far && !matches!(frame, Frame::Hello(_)) {
            frames += 1;
            if frames % 5 == 0 && cuts < 4 {
                cuts += 1;
                return Fate::Cut;
            }
        }
        Fate::Passes
    });
    let script = "i=0; while [ $i -lt 600 ]; do echo $i; i=$((i+1)); \
                  [ $((i % 20)) -eq 0 ] && sleep 0.1; done; exit 7";
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let id = machines.near.send("spawn", &far, &directory, &sh(script));
    let (lines, exit) = story(&mut machines.near, id);
    let all: Vec<_> = (0..600).map(|number| format!("Stdout: {number}")).collect();
    assert_eq!(lines, all);
    assert_eq!((&exit["code"], &exit["reason"]), (&json!(7), &Json::Null), "{exit}");
    assert!(machines.middle.connections() >= 3, "it was cut off too few times");
}

/// What was let go of while the machine was away is not named on the next connection.
#[test]
fn a_program_let_go_of_while_the_machine_was_away_ends_when_it_is_back() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let far = machines.far_machine.clone();
    let (kept, dropped) = (machines.file("kept"), machines.file("dropped"));
    let script = |pid: &Path| sh(&format!("echo $$ > {}; exec sleep 60", pid.display()));
    machines.near.send("spawn", &far, &directory, &script(&kept));
    let unwanted = machines.near.send("spawn", &far, &directory, &script(&dropped));
    assert!(runs(&kept) && runs(&dropped));
    machines.cut_off();
    machines.near.say(&json!({ "call": "drop", "id": unwanted }));
    assert!(runs(&dropped), "nobody told the machine yet");

    machines.middle.judge(|_, _| Fate::Passes);
    gone(&dropped);
    assert!(runs(&kept));
}

#[test]
fn a_program_whose_machine_is_away_too_long_ends_at_both_ends() {
    let patience = [patience("3000")];
    let mut machines = Machines::start_with(&patience, &patience);
    let directory = machines.ssh.far.root().to_path_buf();
    let far = machines.far_machine.clone();
    let pid = machines.file("pid");
    let more = sh(&format!("echo $$ > {}; exec sleep 60", pid.display()));
    let id = machines.near.send("spawn", &far, &directory, &more);
    assert!(runs(&pid));
    machines.cut_off();
    let (_, exit) = story(&mut machines.near, id);
    assert_eq!(exit["reason"], "unreachable", "{exit}");
    gone(&pid);
}

/// A program whose output nobody takes stops writing, and goes on where it was.
#[test]
fn a_program_waits_while_its_output_is_not_taken() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let far = machines.far_machine.clone();
    let wrote = machines.file("wrote");
    let line = "x".repeat(1023);
    let script = format!(
        "i=0; while [ $i -lt 1000 ]; do echo {line}; i=$((i+1)); echo $i > {}; done",
        wrote.display()
    );
    machines.middle.judge(|to_far, frame| match frame {
        Frame::Data(_) if !to_far => Fate::Vanishes,
        _ => Fate::Passes,
    });
    let id = machines.near.send("spawn", &far, &directory, &sh(&script));
    let written = || fs::read_to_string(&wrote).ok()?.trim().parse::<usize>().ok();
    let mut before = None;
    until(
        "the program to wait",
        || {
            std::thread::sleep(Duration::from_millis(500));
            let now = written();
            std::mem::replace(&mut before, now) == now && now.is_some()
        },
        String::new,
    );
    let kept = before.unwrap();
    assert!((250..450).contains(&kept), "it wrote {kept} KiB with nobody reading");

    machines.cut_off();
    machines.middle.judge(|_, _| Fate::Passes);
    let (mut lines, mut exit) = (0, Json::Null);
    while exit.is_null() {
        let told = machines.near.answer();
        if told["id"] == id {
            lines += told["lines"].as_array().map_or(0, Vec::len);
            lines += usize::try_from(told["dropped"].as_u64().unwrap()).unwrap();
            exit = told.get("exit").cloned().unwrap_or_default();
        }
    }
    assert_eq!((lines, &exit["code"]), (1000, &json!(0)));
}

/// Code that is slow to take the lines loses some, unless it asked to lose none. Then the program
/// waits for it.
#[test]
fn a_program_that_is_to_lose_no_line_waits_for_the_code_that_takes_them() {
    const LINES: usize = 8_000;
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let script = sh(&format!("i=0; while [ $i -lt {LINES} ]; do echo $i; i=$((i+1)); done"));
    let slow = and(and(script, "max_batch_bytes", 2048), "takes_after_ms", 5);
    let keeps_all = and(slow.clone(), "keeps_all", true);
    for machine in [machines.near_machine.clone(), machines.far_machine.clone()] {
        let near = &mut machines.near;
        let id = near.send("spawn", &machine, &directory, &keeps_all);
        let (lines, exit) = story(near, id);
        assert_eq!(exit["code"], 0, "{exit}");
        let expected = (0..LINES).map(|line| format!("Stdout: {line}"));
        assert!(lines.iter().cloned().eq(expected), "{} lines came", lines.len());

        let id = near.send("spawn", &machine, &directory, &slow);
        let mut dropped = 0;
        loop {
            let told = near.answer();
            assert_eq!(told["id"], id);
            dropped += told["dropped"].as_u64().unwrap();
            if told.get("exit").is_some() {
                break;
            }
        }
        assert!(dropped > 0, "the lines came too slowly to lose one");
    }
}

/// The code takes nothing while the connection is lost twice, and longer than a program is kept lies
/// between the two. The program is still found in time.
#[test]
fn a_loss_is_noticed_while_the_code_takes_no_lines() {
    const LINES: usize = 3000;
    let patience = [patience("2500")];
    let mut machines = Machines::start_with(&patience, &patience);
    let directory = machines.ssh.far.root().to_path_buf();
    let wrote = machines.file("wrote");
    let script = sh(&format!(
        "i=0; while [ $i -lt {LINES} ]; do echo $i; i=$((i+1)); done; echo $$ > {}; sleep 6; exit 7",
        wrote.display()
    ));
    let slow = and(and(script, "max_batch_bytes", 2048), "takes_after_ms", 8000);
    let far = machines.far_machine.clone();
    let id = machines.near.send("spawn", &far, &directory, &and(slow, "keeps_all", true));
    assert!(runs(&wrote));
    for is_last in [false, true] {
        machines.cut_off();
        let before = machines.middle.connections();
        machines.middle.judge(|_, _| Fate::Passes);
        while !is_last && machines.middle.connections() == before {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(if is_last { 0 } else { 2700 }));
    }
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let (lines, exit) = story(&mut machines.near, id);
    assert_eq!((&exit["code"], &exit["reason"]), (&json!(7), &Json::Null), "{exit}");
    assert!(lines.iter().cloned().eq((0..LINES).map(|line| format!("Stdout: {line}"))));
}

#[test]
fn code_that_waits_for_a_start_hears_when_nobody_can_say_whether_there_was_one() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let pid = machines.file("pid");
    let mut connections = 0;
    machines.middle.judge(move |to_far, frame| {
        connections += i32::from(to_far && matches!(frame, Frame::Hello(_)));
        let is_start = !to_far && connections == 1 && matches!(frame, Frame::Answer(_));
        if is_start { Fate::Vanishes } else { Fate::Passes }
    });
    let far = machines.far_machine.clone();
    let more = sh(&format!("echo $$ > {}; exec sleep 60", pid.display()));
    machines.near.send("spawn", &far, &directory, &more);
    assert!(runs(&pid));
    machines.replace_far();
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let told = machines.near.answer();
    assert_eq!(reason(&told["started"]), "unknown", "{told}");
    let exit = told.get("exit").cloned().unwrap_or_else(|| machines.near.answer()["exit"].clone());
    assert_eq!(exit["reason"], "handoff", "{told}");
}

/// Sending it would hold up what else crosses, and no system starts a program with so much.
#[test]
fn a_program_with_more_arguments_than_a_system_takes_is_refused_here() {
    let mut machines = Machines::start();
    let directory = machines.ssh.far.root().to_path_buf();
    let argv = json!({ "argv": ["true", "x".repeat(3 << 20)] });
    let far = machines.far_machine.clone();
    let answer = machines.near.ask("exec", &far, &directory, &argv);
    assert_eq!(reason(&answer), "too_large");
    let answer = machines.near.ask("spawn", &far, &directory, &argv);
    assert_eq!(reason(&answer["started"]), "too_large");
}

/// Also one that does not end when it is asked to.
#[test]
fn no_program_run_for_a_call_outlives_the_daemon_that_runs_it() {
    for is_replaced in [true, false] {
        let mut machines = Machines::start();
        let directory = machines.ssh.far.root().to_path_buf();
        let pids = ["here", "there"].map(|name| machines.file(name));
        let owners = [machines.near_machine.clone(), machines.far_machine.clone()];
        for (machine, pid) in owners.iter().zip(&pids) {
            let script =
                format!("trap '' TERM; echo $$ > {}; while :; do sleep 0.1; done", pid.display());
            machines.near.send("exec", machine, &directory, &sh(&script));
            assert!(runs(pid));
        }
        let ssh = &mut machines.ssh;
        for (daemon, pid) in [&mut ssh.far, &mut ssh.near].into_iter().zip(pids.iter().rev()) {
            if is_replaced {
                let answer = daemon.replace(None);
                assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
                gone(pid);
                continue;
            }
            // SAFETY: it signals the daemon that this test started and still holds.
            unsafe { libc::kill(daemon.pid().cast_signed(), libc::SIGTERM) };
            daemon.wait_for_exit();
            assert!(!runs(pid), "{} outlived its daemon", pid.display());
        }
    }
}

const REFUSED: (&str, &str) = ("ZENO_DAEMON_HANDOFF_FAULT", "refuse");

/// Work that has begun at the far daemon and has not ended.
struct UnderWay {
    read: u64,
    write: u64,
    exec: u64,
    spawn: u64,
    pids: [PathBuf; 2],
    log: PathBuf,
}

impl UnderWay {
    /// Leaves an exec, a program that runs `script` after it wrote its process id, and a read and a
    /// write whose answers are lost, for as long as this connection lasts.
    fn begin(machines: &mut Machines, script: &str) -> UnderWay {
        let far = machines.far_machine.clone();
        let directory = machines.ssh.far.root().to_path_buf();
        let pids = ["exec-pid", "spawn-pid"].map(|name| machines.file(name));
        let near = &mut machines.near;
        let [exec, spawn] = [("exec", &pids[0], "exec sleep 60"), ("spawn", &pids[1], script)].map(
            |(call, pid, script)| {
                let script = sh(&format!("echo $$ > {}; {script}", pid.display()));
                near.send(call, &far, &directory, &script)
            },
        );
        assert!(pids.iter().all(|pid| runs(pid)));

        let (lost, losses) = mpsc::channel();
        let mut connected_again = false;
        machines.middle.judge(move |to_far, frame| {
            connected_again |= matches!(frame, Frame::Hello(_));
            if to_far || connected_again {
                return Fate::Passes;
            }
            match frame {
                Frame::Answer(answer)
                    if matches!(answer.answer, Some(proto::work_answer::Answer::Done(_))) =>
                {
                    lost.send(()).unwrap();
                    Fate::Vanishes
                }
                // It follows an answer, and would say that there is none.
                Frame::Close(_) => Fate::Vanishes,
                _ => Fate::Passes,
            }
        });
        let (file, log) = (machines.file("file"), machines.file("log"));
        fs::write(&file, "content").unwrap();
        let near = &mut machines.near;
        let read = near.send("read", &far, &file, &json!({}));
        let once = json!({ "content": "once\n", "append": true });
        let write = near.send("write", &far, &log, &once);
        for _ in 0..2 {
            losses.recv_timeout(PATIENCE).expect("an answer to lose");
        }
        UnderWay { read, write, exec, spawn, pids, log }
    }

    /// Takes the answers of all of it, checks those that say nothing of the program, and gives the
    /// program's lines and its exit.
    fn ends(&self, near: &mut Door) -> (Vec<String>, Json) {
        let (mut lines, mut exit) = (Vec::new(), None);
        let mut left = 3;
        while left > 0 || exit.is_none() {
            let told = near.answer();
            if told["id"] == self.spawn {
                let new = told["lines"].as_array().into_iter().flatten();
                lines.extend(new.map(|line| line.as_str().unwrap().to_string()));
                exit = told.get("exit").cloned();
                continue;
            }
            left -= 1;
            if told["id"] == self.read {
                assert_eq!(told["done"], "content", "a read is asked for again");
            } else {
                assert!(told["id"] == self.write || told["id"] == self.exec);
                assert_eq!(reason(&told), "unknown");
            }
        }
        assert_eq!(fs::read_to_string(&self.log).unwrap(), "once\n");
        gone(&self.pids[0]);
        (lines, exit.unwrap())
    }
}

#[test]
fn a_program_hears_that_its_machines_daemon_was_replaced_or_restarted() {
    for expected in ["handoff", "restarted"] {
        let mut machines = Machines::start();
        let under_way = UnderWay::begin(&mut machines, "echo up; exec sleep 60");
        if expected == "handoff" {
            machines.replace_far();
        } else {
            machines.restart_far();
        }
        let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
        let (lines, exit) = under_way.ends(&mut machines.near);
        assert_eq!(lines, ["Stdout: up"]);
        assert_eq!(exit["reason"], expected, "{exit}");
        gone(&under_way.pids[1]);

        let far = machines.far_machine.clone();
        let directory = machines.ssh.far.root().to_path_buf();
        let again = machines.near.send("spawn", &far, &directory, &sh("echo again"));
        assert_eq!(story(&mut machines.near, again).0, ["Stdout: again"]);
    }
}

/// The code of the daemon that hands over hears nothing of it, and what the new daemon's code
/// starts finds nothing of the old program left.
#[test]
fn a_daemon_that_hands_over_tells_its_code_of_no_loss_and_leaves_no_program_behind() {
    let mut machines = Machines::start();
    let held = machines.file("held");
    let holds = format!(
        "mkdir {held} || exit 9; trap 'sleep 0.5; rmdir {held}; exit' TERM; echo up; \
         while :; do sleep 0.05; done",
        held = held.display()
    );
    let under_way = UnderWay::begin(&mut machines, &holds);
    let answer = machines.ssh.near.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let mut told = String::new();
    machines.near.answers.read_to_string(&mut told).unwrap();
    for told in told.lines().map(|line| serde_json::from_str::<Json>(line).unwrap()) {
        assert_eq!(told["id"], under_way.spawn, "{told}");
        assert!(told.get("exit").is_none(), "{told}");
    }
    gone(&under_way.pids[0]);
    assert!(runs(&under_way.pids[1]), "the new daemon has not said yet what it wants");

    let mut near = Door::of(&machines.ssh.near);
    let directory = machines.ssh.far.root().to_path_buf();
    let takes = sh(&format!("mkdir {} || exit 9; echo took it", held.display()));
    let id = until_some("the new daemon to be linked", || {
        let id = near.send("spawn", &machines.far_machine, &directory, &takes);
        let told = near.answer();
        (told["started"] == Json::Null).then_some(id)
    });
    let (_, exit) = story(&mut near, id);
    assert_eq!(exit["code"], 0, "the old program was still there");
}

/// A handoff that fails is a lost connection to the other daemon, and to the one that tried it
/// nothing at all, but for what cannot be asked twice.
#[test]
fn a_program_goes_on_through_a_handoff_that_fails_on_either_side() {
    for near_fails in [true, false] {
        let mut machines = if near_fails {
            Machines::start_with(&[REFUSED], &[])
        } else {
            Machines::start_with(&[], &[REFUSED])
        };
        let script = "i=0; while [ $i -lt 60 ]; do echo $i; i=$((i+1)); sleep 0.1; done; exit 7";
        let under_way = UnderWay::begin(&mut machines, script);
        let ssh = &mut machines.ssh;
        let daemon = if near_fails { &mut ssh.near } else { &mut ssh.far };
        let answer = daemon.replace(None);
        assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
        let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
        let (lines, exit) = under_way.ends(&mut machines.near);
        assert_eq!(lines, (0..60).map(|i| format!("Stdout: {i}")).collect::<Vec<_>>());
        assert_eq!((&exit["code"], &exit["reason"]), (&json!(7), &Json::Null), "{exit}");
    }
}
