//! Copies between machines, asked of the daemon that holds their SSH links. The far machines
//! are this one, reached through the stand-in `ssh`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use zeno_daemon_proto as proto;
use zeno_daemon_proto::run_copy::Target;
use zeno_harness::requests::{
    events_until, in_new_tab, machine_link, make, session, subscribe_request,
};
use zeno_harness::{Control, until};

use crate::machine_links::{Ssh, set};
use crate::pane_types::{FAULT, TYPES, row};

struct Machines {
    ssh: Ssh,
    control: Control,
}

impl Machines {
    /// `devenv` and `other` are linked, and both keep their files where this machine does.
    fn start() -> Machines {
        Machines::start_with(&[])
    }

    /// [`Machines::start`], with more in the near daemon's environment.
    fn start_with(environment: &[(&str, &str)]) -> Machines {
        let home = std::env::temp_dir();
        let mut environment = environment.to_vec();
        environment.push(("ZENO_TEST_FAR_HOME", home.to_str().unwrap()));
        let ssh = Ssh::start_with(&environment);
        let mut control = ssh.near.connect();
        set(&mut control, vec![ssh.machine("devenv"), ssh.machine("other")], false);
        machine_link(&mut control, "devenv");
        machine_link(&mut control, "other");
        Machines { ssh, control }
    }

    /// A directory of this test's own.
    fn directory(&self, name: &str) -> PathBuf {
        let directory = self.ssh.near.root().join(name);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn copy(
        &mut self,
        sources: &[proto::CopyPlace],
        target: Target,
    ) -> (proto::Answer, proto::Copied) {
        copied(self.control.ask(run("copy", sources, target)).answer)
    }

    /// The marker the stand-in looks for, beside its log.
    fn marker(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("{}.{name}", self.ssh.log.display()))
    }

    fn logins_for_copies(&self) -> usize {
        fs::read_to_string(&self.ssh.log).unwrap().lines().filter(|line| *line == "traffic").count()
    }
}

pub(crate) fn copied(mut answer: proto::Answer) -> (proto::Answer, proto::Copied) {
    let Some(proto::answer::Detail::Copied(copied)) = answer.detail.take() else {
        panic!("not an answer to a copy: {answer:?}")
    };
    (answer, copied)
}

pub(crate) fn run(
    id: &str,
    sources: &[proto::CopyPlace],
    target: Target,
) -> proto::request::Service {
    session(proto::session_request::Request::RunCopy(proto::RunCopy {
        id: id.to_string(),
        sources: sources.to_vec(),
        target: Some(target),
    }))
}

pub(crate) fn at(machine: &str, path: &Path) -> proto::CopyPlace {
    proto::CopyPlace {
        machine: machine.to_string(),
        path: path.to_str().unwrap().to_string(),
        expected_daemon_socket: None,
    }
}

pub(crate) fn cancel(id: &str) -> proto::request::Service {
    session(proto::session_request::Request::CancelCopy(proto::CancelCopy { id: id.into() }))
}

fn drops(machine: &str) -> Target {
    Target::Drops(proto::CopyPlace { machine: machine.to_string(), ..proto::CopyPlace::default() })
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn files_go_there_and_back_and_between_two_ssh_machines_over_one_more_login_each() {
    let mut machines = Machines::start();
    let from = machines.directory("from");
    let to = machines.directory("to");
    fs::write(from.join("a.txt"), "first").unwrap();
    fs::create_dir(from.join("folder")).unwrap();
    fs::write(from.join("folder/b"), "second").unwrap();

    for (one, other) in [("", "devenv"), ("devenv", ""), ("devenv", "other"), ("", "")] {
        let sources = [at(one, &from.join("a.txt")), at(one, &from.join("folder"))];
        let (answer, copied) = machines.copy(&sources, Target::Into(at(other, &to)));
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{one:?} to {other:?}: {answer:?}");
        assert_eq!(copied.paths.len(), 2);
        assert_eq!(fs::read_to_string(&copied.paths[0]).unwrap(), "first");
        let inside = Path::new(&copied.paths[1]).join("b");
        assert_eq!(fs::read_to_string(inside).unwrap(), "second");
    }
    assert_eq!(
        names(&to),
        ["a 2.txt", "a 3.txt", "a 4.txt", "a.txt", "folder", "folder 2", "folder 3", "folder 4"]
    );
    assert_eq!(machines.logins_for_copies(), 2);

    let replaced = Target::Replacing(at("devenv", &to.join("a.txt")));
    fs::write(from.join("a.txt"), "third").unwrap();
    let (answer, copied) = machines.copy(&[at("", &from.join("a.txt"))], replaced);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    assert_eq!(copied.paths, [to.join("a.txt").to_str().unwrap()]);
    assert_eq!(fs::read_to_string(to.join("a.txt")).unwrap(), "third");
}

#[test]
fn a_machine_that_greets_every_login_copies_as_any_other() {
    let mut machines = Machines::start();
    // More than a pipe holds, both of the greeting and of the file, and no newline at the end.
    fs::write(machines.marker("greeting"), "welcome\n".repeat(32 << 10) + "last login: ").unwrap();
    let from = machines.directory("from").join("a");
    let to = machines.directory("to");
    let contents = "contents".repeat(128 << 10);
    fs::write(&from, &contents).unwrap();
    for (one, other) in [("", "devenv"), ("devenv", "")] {
        let (answer, copied) = machines.copy(&[at(one, &from)], Target::Into(at(other, &to)));
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
        let arrived = fs::read_to_string(&copied.paths[0]).unwrap();
        assert_eq!(arrived.len(), contents.len());
        assert!(arrived.starts_with("contents"));
    }
}

#[test]
fn a_machine_that_takes_one_login_copies_over_the_panes_connection() {
    let mut machines = Machines::start();
    fs::write(machines.marker("one-login"), "").unwrap();
    let from = machines.directory("from").join("a");
    let to = machines.directory("to");
    fs::write(&from, "contents").unwrap();
    for _ in 0..2 {
        let (answer, _) = machines.copy(&[at("", &from)], Target::Into(at("devenv", &to)));
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    }
    assert_eq!(names(&to), ["a", "a 2"]);
    assert_eq!(machines.logins_for_copies(), 1, "the refusal is remembered");
}

#[test]
fn a_drop_goes_to_a_private_folder_of_that_machines_daemon_or_leaves_nothing_there() {
    let mut machines = Machines::start();
    let from = machines.directory("from");
    let root = machines.ssh.far.socket_path().with_extension("drops");
    fs::write(from.join("shot.png"), "pixels").unwrap();
    fs::write(from.join("notes"), "words").unwrap();
    let both = [at("", &from.join("shot.png")), at("", &from.join("notes"))];

    let (answer, copied) = machines.copy(&both, drops("devenv"));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    let shot = Path::new(&copied.paths[0]);
    assert_eq!(shot.file_name().unwrap(), "shot.png");
    assert_eq!(shot.parent().unwrap().parent().unwrap(), root);
    assert_ne!(shot.parent(), Path::new(&copied.paths[1]).parent(), "each has its own folder");
    assert_eq!(fs::read_to_string(shot).unwrap(), "pixels");
    assert_eq!(names(&root).len(), 2);

    let large = fs::File::create(from.join("large")).unwrap();
    large.set_len(1 << 30).unwrap();
    let refused = [at("", &from.join("large")), at("", &from.join("notes"))];
    let (answer, _) = machines.copy(&refused, drops("devenv"));
    assert_eq!(answer.outcome(), proto::Outcome::Refused);
    assert!(answer.reason.contains("1024 MiB"), "{answer:?}");

    fs::write(from.join("locked"), "secret").unwrap();
    let missing = [both[0].clone(), at("", &from.join("missing"))];
    let (answer, copied) = machines.copy(&missing, drops("devenv"));
    assert_eq!(answer.outcome(), proto::Outcome::Refused);
    assert!(answer.reason.contains("missing does not exist"), "{answer:?}");
    assert!(copied.paths.is_empty() && !copied.unconfirmed);
    assert_eq!(names(&root).len(), 2, "a refused drop leaves no folder");
}

#[test]
fn what_no_link_reaches_is_refused_by_name() {
    let mut machines = Machines::start();
    let from = machines.directory("from").join("a");
    fs::write(&from, "").unwrap();
    let to = machines.directory("to");
    let (answer, _) = machines.copy(&[at("laptop", &from)], Target::Into(at("", &to)));
    assert_eq!(answer.outcome(), proto::Outcome::Refused);
    assert!(answer.reason.contains("laptop"), "{answer:?}");

    let elsewhere =
        proto::CopyPlace { expected_daemon_socket: Some("/tmp/old".into()), ..at("devenv", &to) };
    let old_source = proto::CopyPlace { path: from.to_str().unwrap().into(), ..elsewhere.clone() };
    for (source, target) in [(at("", &from), elsewhere), (old_source, at("devenv", &to))] {
        let (answer, _) = machines.copy(&[source], Target::Into(target));
        assert_eq!(answer.outcome(), proto::Outcome::Refused);
        assert!(answer.reason.contains("devenv's SSH link changed"), "{answer:?}");
    }
    assert!(names(&to).is_empty());
}

/// The copies in the newest event about them, if there has been one.
pub(crate) fn newest(events: &[proto::Event]) -> Option<&[proto::RunningCopy]> {
    events.iter().rev().find_map(|event| match &event.event {
        Some(proto::event::Event::CopiesChanged(changed)) => Some(changed.copies.as_slice()),
        _ => None,
    })
}

/// A copy to `devenv` whose link hangs once it has begun, and the connection that asked for it.
fn hung(machines: &Machines, id: &str) -> (Control, PathBuf) {
    fs::write(machines.marker("stall"), "").unwrap();
    let from = machines.directory("from").join("large.bin");
    fs::write(&from, vec![7; 4 << 20]).unwrap();
    let to = machines.directory("to");
    let mut asking = machines.ssh.near.connect();
    asking.send(run(id, &[at("", &from)], Target::Into(at("devenv", &to))));
    (asking, to)
}

pub(crate) fn answered(control: &mut Control) -> proto::Answer {
    loop {
        match control.next_message(Duration::from_secs(20)) {
            Some(proto::control_message::Message::Answer(answer)) => return answer,
            Some(_) => {}
            None => panic!("the copy was not answered"),
        }
    }
}

#[test]
fn a_hung_copy_is_told_of_as_stalled_and_can_be_canceled() {
    let machines = Machines::start();
    let mut window = machines.ssh.near.connect();
    window.ask(subscribe_request());
    let (mut asking, to) = hung(&machines, "hung-1");

    let events = events_until(&mut window, "the copy to stall", |events| {
        newest(events).is_some_and(|copies| copies.iter().any(|copy| copy.stalled))
    });
    let [copy] = newest(&events).unwrap() else { panic!("{events:?}") };
    assert_eq!((copy.id.as_str(), copy.name.as_str()), ("hung-1", "large.bin"));
    assert_eq!((copy.from_machine.as_str(), copy.to_machine.as_str()), ("", "devenv"));
    assert_eq!(copy.total_bytes, 4 << 20);
    assert!(copy.moved_bytes < copy.total_bytes, "{copy:?}");

    assert_eq!(window.ask(cancel("another")).outcome(), proto::Outcome::NotThere);
    assert_eq!(window.ask(cancel("hung-1")).outcome(), proto::Outcome::Done);
    let (answer, ended) = copied(answered(&mut asking));
    assert_eq!(answer.outcome(), proto::Outcome::Refused);
    assert!(ended.canceled && !ended.unconfirmed, "{ended:?}");
    events_until(&mut window, "the copy to be gone", |events| {
        newest(events).is_some_and(<[_]>::is_empty)
    });
    assert!(names(&to).is_empty(), "{:?}", names(&to));
}

#[test]
fn a_copy_ends_with_the_connection_that_asked_for_it() {
    let machines = Machines::start();
    let mut window = machines.ssh.near.connect();
    window.ask(subscribe_request());
    let (asking, to) = hung(&machines, "left");
    events_until(&mut window, "the copy to be shown", |events| {
        newest(events).is_some_and(|copies| !copies.is_empty())
    });
    drop(asking);
    events_until(&mut window, "the copy to be gone", |events| {
        newest(events).is_some_and(<[_]>::is_empty)
    });
    assert!(names(&to).is_empty(), "{:?}", names(&to));
}

#[test]
fn a_daemon_replaced_during_a_copy_says_so_and_the_next_one_copies() {
    let mut machines = Machines::start();
    let (mut asking, to) = hung(&machines, "handed");
    let began = || machines.logins_for_copies() == 1;
    until("the copy to begin", began, || fs::read_to_string(&machines.ssh.log).unwrap());

    let replaced = machines.ssh.near.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let (answer, ended) = copied(answered(&mut asking));
    assert!(!ended.canceled);
    assert!(answer.reason.contains("handing its panes to a new one"), "{answer:?}");
    assert!(names(&to).is_empty(), "{:?}", names(&to));

    fs::remove_file(machines.marker("stall")).unwrap();
    machines.control = machines.ssh.near.connect();
    machine_link(&mut machines.control, "devenv");
    let from = machines.directory("from").join("large.bin");
    let (answer, _) = machines.copy(&[at("", &from)], Target::Into(at("devenv", &to)));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    assert_eq!(names(&to), ["large.bin"]);
}

/// What a daemon from before pane types is refused for is known before anything stops for it.
#[test]
fn a_copy_goes_on_when_an_older_daemon_is_refused() {
    goes_on_through_a_refused_handoff("accept-1.31", "protocol 1.32");
}

#[test]
fn a_copy_goes_on_when_the_new_daemon_refuses() {
    goes_on_through_a_refused_handoff("refuse", "it refused");
}

fn goes_on_through_a_refused_handoff(fault: &str, why: &str) {
    let mut machines = Machines::start_with(&[TYPES, (FAULT, fault)]);
    make(&mut machines.control, row("rows", in_new_tab("t1"), "hello"));
    let (mut asking, to) = hung(&machines, "kept");
    let began = || machines.logins_for_copies() == 1;
    until("the copy to begin", began, || fs::read_to_string(&machines.ssh.log).unwrap());

    let refused = machines.ssh.near.replace(None);
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "{refused:?}");
    assert!(refused.reason.contains(why), "{}", refused.reason);

    fs::remove_file(machines.marker("stall")).unwrap();
    let (answer, _) = copied(answered(&mut asking));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    assert_eq!(names(&to), ["large.bin"]);

    // The refusal leaves the daemon as it was, to be replaced by one that takes its panes.
    let again = machines.ssh.near.replace(None);
    assert_eq!(again.outcome(), proto::Outcome::Refused, "{again:?}");
    assert!(again.reason.contains(why), "{}", again.reason);
}
