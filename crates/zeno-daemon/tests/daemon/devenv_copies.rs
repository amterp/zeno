//! Copies to and from a real Linux machine, over a link that a test slows, hangs and cuts.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zeno_daemon_proto as proto;
use zeno_daemon_proto::run_copy::Target;
use zeno_harness::requests::{
    create, events_until, expect, in_new_tab, machine_link, make, session, subscribe_request,
};
use zeno_harness::{Control, Daemon, Input, Stream, built_daemon, until_some};

use crate::copies::{answered, at, cancel, copied, newest, run};
use crate::machine_links::{devenv_assets, devenv_machine};
use crate::slow_link::SlowLink;

/// Held while a daemon is installed there. Ten at once take longer than any of them may wait.
static INSTALLING: Mutex<()> = Mutex::new(());

pub(crate) struct Fixture {
    pub(crate) near: Daemon,
    control: Control,
    /// The way to each machine, by its name.
    links: BTreeMap<String, SlowLink>,
    /// Where this test's files go on the far machine, and its daemons' homes.
    far: String,
}

impl Fixture {
    /// Links each machine in `names`. All are the devenv, each with a daemon of its own.
    fn start(test: &str, names: &[&str]) -> Fixture {
        Fixture::start_with(test, names, &[])
    }

    /// The same, with more in the environment of the daemon here.
    pub(crate) fn start_with(test: &str, names: &[&str], environment: &[(&str, &str)]) -> Fixture {
        Fixture::of(Daemon::start_with(built_daemon(), environment), test, names)
    }

    /// The same, from a daemon here that a test has started.
    pub(crate) fn of(near: Daemon, test: &str, names: &[&str]) -> Fixture {
        let mut control = near.connect();
        let far = format!("/tmp/zeno-copy-{test}-{}", std::process::id());
        let links: BTreeMap<String, SlowLink> =
            names.iter().map(|name| ((*name).to_string(), SlowLink::to(devenv_port()))).collect();
        let machines = names
            .iter()
            .map(|name| devenv_machine(name, &format!("{far}/{name}"), Some(links[*name].port)))
            .collect();
        let installing = INSTALLING.lock().unwrap_or_else(PoisonError::into_inner);
        expect(
            &mut control,
            session(proto::session_request::Request::SetMachineLinks(proto::SetMachineLinks {
                machines,
                assets: Some(devenv_assets()),
                retry_refused: false,
            })),
            proto::Outcome::Done,
        );
        for name in names {
            machine_link(&mut control, name);
        }
        drop(installing);
        let fixture = Fixture { near, control, links, far };
        fixture.there(&format!("mkdir -p {}/files", fixture.far));
        fixture
    }

    pub(crate) fn link(&self, name: &str) -> &SlowLink {
        &self.links[name]
    }

    /// A pane on the devenv that gives back what is typed in it.
    pub(crate) fn echoing(&mut self) -> (Input, Stream) {
        let far_socket = machine_link(&mut self.control, "devenv").local_socket;
        let mut far = Control::connect(Path::new(&far_socket));
        make(
            &mut far,
            proto::pane_request::Create {
                command: Some("stty raw -echo; printf ready; exec cat".into()),
                ..create("echo", in_new_tab("t1"))
            },
        );
        let input = Input::connect(Path::new(&far_socket));
        let mut stream = Stream::connect(Path::new(&far_socket));
        stream.attach("echo", None, false);
        (input, stream)
    }

    fn directory(&self, name: &str) -> PathBuf {
        let directory = self.near.root().join(name);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    pub(crate) fn files_there(&self) -> PathBuf {
        PathBuf::from(format!("{}/files", self.far))
    }

    /// Runs a script on the far machine, over none of the connections under test.
    pub(crate) fn there(&self, script: &str) -> String {
        let machine = devenv_machine("direct", &self.far, None);
        let output = Command::new("ssh")
            .args(["-o", "BatchMode=yes"])
            .args(&machine.options)
            .args([machine.host, format!("sh -c {}", zeno_ssh::quoted(script))])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }

    fn names_there(&self) -> Vec<String> {
        let listed = self.there(&format!("cd {}/files && ls -A", self.far));
        listed.lines().map(str::to_string).collect()
    }

    fn copy(&mut self, sources: &[proto::CopyPlace], to: proto::CopyPlace) -> Vec<String> {
        let (answer, copied) =
            copied(self.control.ask(run("copy", sources, Target::Into(to))).answer);
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
        copied.paths
    }

    /// A copy of a large file there, asked for on a connection of its own and slow enough to
    /// meddle with, once some of it has moved.
    fn copy_under_way(&self, window: &mut Control) -> Control {
        self.link("devenv").limit(4 << 20);
        let large = large_file(&self.directory("from"), 24 << 20);
        let mut asking = self.near.connect();
        asking.send(run(
            "large",
            &[at("", &large)],
            Target::Into(at("devenv", &self.files_there())),
        ));
        events_until(window, "the copy to be under way", |events| {
            newest(events).is_some_and(|copies| copies.iter().any(|copy| copy.moved_bytes > 0))
        });
        asking
    }

    pub(crate) fn end(mut self) {
        for name in ["devenv", "other"] {
            let links = machine_links_named(&mut self.control, name);
            for local_socket in links {
                self.control.ask(session(proto::session_request::Request::StopLinkedDaemon(
                    proto::StopLinkedDaemon { name: name.into(), local_socket },
                )));
            }
        }
        self.there(&format!("rm -rf {}", zeno_ssh::quoted(&self.far)));
    }
}

fn machine_links_named(control: &mut Control, name: &str) -> Vec<String> {
    let asked = control.ask(session(proto::session_request::Request::GetMachineLink(
        proto::GetMachineLink { name: name.into(), expected: None },
    )));
    match asked.answer.detail {
        Some(proto::answer::Detail::MachineLink(link)) => vec![link.local_socket],
        _ => Vec::new(),
    }
}

fn devenv_port() -> u16 {
    let options = std::env::var("ZENO_DEVENV_SSH_OPTIONS").expect("run through ./dev --ssh");
    let mut words = options.split_whitespace().skip_while(|word| *word != "-p");
    words.nth(1).unwrap().parse().unwrap()
}

/// Bytes with no pattern a compressing link could shorten.
pub(crate) fn noise(bytes: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut noise = Vec::with_capacity(bytes + 8);
    while noise.len() < bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        noise.extend_from_slice(&state.to_le_bytes());
    }
    noise.truncate(bytes);
    noise
}

fn large_file(directory: &Path, bytes: usize) -> PathBuf {
    let large = directory.join("large.bin");
    fs::write(&large, noise(bytes)).unwrap();
    large
}

fn checksum(file: &Path) -> String {
    let output = Command::new("cksum").stdin(fs::File::open(file).unwrap()).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn copies_arrive_whole_there_and_back_and_between_two_ssh_machines() {
    let mut fixture = Fixture::start("whole", &["devenv", "other"]);
    let from = fixture.directory("from");
    let large = large_file(&from, 24 << 20);
    let sum = checksum(&large);
    let there = fixture.files_there();
    let checksum_there = |fixture: &Fixture, path: &str| {
        fixture.there(&format!("cksum < {}", zeno_ssh::quoted(path)))
    };

    let sent = fixture.copy(&[at("", &large)], at("devenv", &there));
    assert_eq!(checksum_there(&fixture, &sent[0]).trim(), sum);
    // Both names are one machine, so only the links tell which of them a copy went over.
    let carried =
        |fixture: &Fixture| ["devenv", "other"].map(|name| fixture.link(name).carried_bytes());
    let before = carried(&fixture);
    let across = fixture.copy(&[at("devenv", Path::new(&sent[0]))], at("other", &there));
    let after = carried(&fixture);
    let moved = |machine: usize, way: usize| after[machine][way] - before[machine][way];
    let (whole, little) = (24 << 20, 2 << 20);
    assert!(moved(0, 1) >= whole && moved(0, 0) < little, "read from devenv: {before:?} {after:?}");
    assert!(moved(1, 0) >= whole && moved(1, 1) < little, "written to other: {before:?} {after:?}");
    assert_eq!(across, [there.join("large 2.bin").to_str().unwrap()], "the name was taken");
    assert_eq!(checksum_there(&fixture, &across[0]).trim(), sum);
    let back = fixture.copy(&[at("other", Path::new(&across[0]))], at("", &from));
    assert_eq!(checksum(Path::new(&back[0])), sum);
    fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn names_links_and_attributes_cross_to_linux_and_back() {
    let mut fixture = Fixture::start("names", &["devenv"]);
    let folder = fixture.directory("from").join("a [folder]'s");
    fs::create_dir_all(folder.join("empty")).unwrap();
    let decomposed = "cafe\u{301}.txt";
    let composed = "th\u{e9}.txt";
    for name in [decomposed, composed, "plain", " spaced\\ name"] {
        fs::write(folder.join(name), name).unwrap();
    }
    std::os::unix::fs::symlink("plain", folder.join("link")).unwrap();
    if cfg!(target_os = "macos") {
        let marked = Command::new("xattr")
            .args(["-w", "dev.zeno.test", "kept on the Mac"])
            .args([folder.join("plain"), folder.clone()])
            .status()
            .unwrap();
        assert!(marked.success());
    }

    fs::set_permissions(&folder, fs::Permissions::from_mode(0o550)).unwrap();

    let there = fixture.files_there();
    let sent = fixture.copy(&[at("", &folder)], at("devenv", &there));
    let mode = fixture.there(&format!("stat -c %a {}", zeno_ssh::quoted(&sent[0])));
    assert_eq!(mode.trim(), "550");
    let listed = fixture.there(&format!("cd {} && ls -A", zeno_ssh::quoted(&sent[0])));
    let mut names: Vec<&str> = listed.lines().collect();
    names.sort_unstable();
    assert_eq!(names, [" spaced\\ name", decomposed, "empty", "link", "plain", composed]);
    assert_eq!(fixture.names_there(), ["a [folder]'s"]);
    let link = fixture.there(&format!("readlink {}/link", zeno_ssh::quoted(&sent[0])));
    assert_eq!(link.trim(), "plain");

    let back = fixture.directory("back");
    let returned = fixture.copy(&[at("devenv", Path::new(&sent[0]))], at("", &back));
    for name in [decomposed, composed, " spaced\\ name", "link"] {
        let file = Path::new(&returned[0]).join(name);
        let expected = if name == "link" { "plain" } else { name };
        assert_eq!(fs::read_to_string(file).unwrap(), expected);
    }
    let mut kept: Vec<_> =
        fs::read_dir(&returned[0]).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    kept.sort();
    let mode = fs::metadata(&returned[0]).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o550);
    for closed in [Path::new(&returned[0]), &folder] {
        // So that the test's directories can be removed.
        fs::set_permissions(closed, fs::Permissions::from_mode(0o750)).unwrap();
    }
    fixture.there(&format!("chmod u+w {}", zeno_ssh::quoted(&sent[0])));
    assert_eq!(kept, names, "names come back as they were spelled");
    fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_copy_over_a_link_that_hangs_says_so_and_goes_on_with_it() {
    let fixture = Fixture::start("hang", &["devenv"]);
    let mut window = fixture.near.connect();
    window.ask(subscribe_request());
    let mut asking = fixture.copy_under_way(&mut window);

    let hung_at = Instant::now();
    fixture.link("devenv").hang(true);
    events_until(&mut window, "the copy to be called stalled", |events| {
        newest(events).is_some_and(|copies| copies.iter().any(|copy| copy.stalled))
    });
    eprintln!("called stalled {:.1} s after the link hung", hung_at.elapsed().as_secs_f64());
    fixture.link("devenv").hang(false);
    fixture.link("devenv").limit(0);
    let (answer, copied) = copied(answered(&mut asking));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    let sum = fixture.there(&format!("cksum < {}", zeno_ssh::quoted(&copied.paths[0])));
    assert_eq!(sum.trim(), checksum(&fixture.near.root().join("from/large.bin")));
    fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_copy_that_is_cut_or_canceled_fails_and_leaves_nothing_there() {
    let mut fixture = Fixture::start("cut", &["devenv"]);
    let mut window = fixture.near.connect();
    window.ask(subscribe_request());

    let mut asking = fixture.copy_under_way(&mut window);
    assert_eq!(window.ask(cancel("large")).outcome(), proto::Outcome::Done);
    let (answer, ended) = copied(answered(&mut asking));
    assert!(ended.canceled, "{answer:?}");
    until_some("the far end to clear away the canceled copy", || {
        fixture.names_there().is_empty().then_some(())
    });
    events_until(&mut window, "the canceled copy to be gone", |events| {
        newest(events).is_some_and(<[_]>::is_empty)
    });

    let mut asking = fixture.copy_under_way(&mut window);
    fixture.link("devenv").cut();
    let (answer, ended) = copied(answered(&mut asking));
    assert_eq!(answer.outcome(), proto::Outcome::Refused);
    assert!(!ended.canceled && !ended.unconfirmed, "{ended:?}");
    assert!(answer.reason.contains("devenv"), "{answer:?}");
    until_some("the far end to clear away what it had", || {
        fixture.names_there().is_empty().then_some(())
    });

    fixture.link("devenv").limit(0);
    let large = fixture.near.root().join("from/large.bin");
    let to = Target::Into(at("devenv", &fixture.files_there()));
    // Refused until the machine has been reached again.
    until_some("a copy after the connection is back", || {
        let (answer, _) =
            copied(fixture.control.ask(run("again", &[at("", &large)], to.clone())).answer);
        (answer.outcome() == proto::Outcome::Done).then_some(())
    });
    assert_eq!(fixture.names_there(), ["large.bin"]);
    fixture.end();
}

/// The middle one of `count` times from typing a key in a far pane to seeing it echoed.
pub(crate) fn echo_ms(input: &mut Input, stream: &mut Stream, count: usize) -> f64 {
    let mut times: Vec<Duration> = (0..count)
        .map(|_| {
            let typed_at = Instant::now();
            let key = proto::input_event::Send { text: "k".into(), ..Default::default() };
            input.send("echo", proto::input_event::Input::Send(key));
            loop {
                match stream.next_within(Duration::from_secs(30)) {
                    Some(Some(proto::stream_message::Message::Output(output)))
                        if output.contains(&b'k') =>
                    {
                        break;
                    }
                    Some(Some(_)) => {}
                    other => panic!("the key was not echoed: {other:?}"),
                }
            }
            let took = typed_at.elapsed();
            std::thread::sleep(Duration::from_millis(20));
            took
        })
        .collect();
    times.sort();
    times[count / 2].as_secs_f64() * 1000.0
}

/// How long an echo takes on a 2 MB/s link, alone and then beside a copy.
fn echo_alone_and_beside_a_copy_ms(test: &str, takes_a_second_login: bool) -> (f64, f64) {
    let mut fixture = Fixture::start(test, &["devenv"]);
    let (mut input, mut stream) = fixture.echoing();
    let large = large_file(&fixture.directory("from"), 64 << 20);
    let logins = fixture.link("devenv").connections();

    fixture.link("devenv").limit(2_000_000);
    fixture.link("devenv").refuse(!takes_a_second_login);
    let alone_ms = echo_ms(&mut input, &mut stream, 10);
    let mut window = fixture.near.connect();
    window.ask(subscribe_request());
    let mut asking = fixture.near.connect();
    let to = Target::Into(at("devenv", &fixture.files_there()));
    asking.send(run("beside", &[at("", &large)], to));
    events_until(&mut window, "the copy to be under way", |events| {
        newest(events).is_some_and(|copies| copies.iter().any(|copy| copy.moved_bytes > 0))
    });
    let beside_ms = echo_ms(&mut input, &mut stream, 10);
    window.ask(cancel("beside"));
    assert!(copied(answered(&mut asking)).1.canceled, "the copy was over before the typing");
    assert_eq!(fixture.link("devenv").connections() - logins, usize::from(takes_a_second_login));
    fixture.link("devenv").limit(0);
    fixture.end();
    (alone_ms, beside_ms)
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn typing_in_a_pane_does_not_wait_behind_a_copy_on_a_limited_link() {
    let (alone_ms, beside_ms) = echo_alone_and_beside_a_copy_ms("echo", true);
    eprintln!("echo at 2 MB/s: {alone_ms:.0} ms alone, {beside_ms:.0} ms beside a copy");
    assert!(beside_ms < alone_ms + 150.0, "{alone_ms:.0} ms alone, {beside_ms:.0} beside a copy");
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_copy_and_typing_share_the_connection_of_a_machine_that_takes_one_login() {
    let (alone_ms, beside_ms) = echo_alone_and_beside_a_copy_ms("shared", false);
    eprintln!("echo at 2 MB/s, one login: {alone_ms:.0} ms alone, {beside_ms:.0} beside a copy");
}
