//! What a daemon record says, and the rules that keep the directory readable.
//!
//! The file's meaning lives here and the directory lives in `zeno-daemon-client`, the same split
//! `names.rs` and the seam's `holding.rs` draw. What is worth pinning at this level is the three
//! things a reader depends on: a record round-trips, a version this build does not know is
//! skipped rather than guessed at, and the bound drops the right records.

use zeno_core::daemons::{KEPT, Started, beyond_the_bound, from_toml, holding, to_toml};

#[test]
fn a_record_says_the_same_thing_after_a_round_trip() {
    let written = Started {
        socket: "/Users/you/.zeno/daemon/release.sock".to_string(),
        started: 1_756_000_000,
    };

    assert_eq!(from_toml(&to_toml(&written)).as_ref(), Some(&written));
}

#[test]
fn a_record_this_build_does_not_understand_is_left_out_rather_than_guessed_at() {
    // The same terms as the saved arrangement and the name registry: a file from a Zeno that
    // writes more than this one knows how to read is skipped. What that costs is one row in a
    // census; what guessing would cost is a row saying something wrong about a process
    // somebody is deciding whether to end.
    let ahead = "version = 99\nsocket = \"/tmp/a/daemon.sock\"\nstarted = 1\n";
    let nonsense = "this is not toml at all {{{";
    let nameless = "version = 1\nsocket = \"\"\nstarted = 1\n";

    assert_eq!(from_toml(ahead), None);
    assert_eq!(from_toml(nonsense), None);
    assert_eq!(from_toml(nameless), None, "a record with no socket names nothing to check");
}

#[test]
fn a_record_with_no_time_in_it_still_names_its_socket() {
    // A time is what a reader recognises a daemon by, and nothing acts on it - so a record
    // missing one is still the useful half. Dropping it would lose the socket, which is the
    // only thing anything can do anything with.
    let record = "version = 1\nsocket = \"/tmp/a/daemon.sock\"\n";

    let read = from_toml(record).expect("a record naming a socket is readable");
    assert_eq!(read.socket, "/tmp/a/daemon.sock");
    assert_eq!(read.started, 0);
}

#[test]
fn a_daemon_restarted_on_one_socket_replaces_its_own_record() {
    // The socket is the identity. Without this a machine whose daemon has been restarted a
    // hundred times has a hundred rows for one daemon, and the census it exists to make
    // readable is the thing it made unreadable.
    let records = vec![
        ("daemon-1.toml", started("/tmp/a/daemon.sock", 10)),
        ("daemon-2.toml", started("/tmp/b/daemon.sock", 20)),
    ];

    assert_eq!(holding(&records, "/tmp/b/daemon.sock"), Some(&"daemon-2.toml"));
    assert_eq!(holding(&records, "/tmp/c/daemon.sock"), None);
}

#[test]
fn the_bound_drops_the_oldest_and_only_when_one_more_would_not_fit() {
    let under: Vec<(u32, Started)> =
        (0..kept() - 1).map(|n| (n, started(&format!("/tmp/{n}/daemon.sock"), n.into()))).collect();
    assert!(beyond_the_bound(&under).is_empty(), "a directory with room takes another record");

    let full: Vec<(u32, Started)> =
        (0..kept()).map(|n| (n, started(&format!("/tmp/{n}/daemon.sock"), n.into()))).collect();
    assert_eq!(
        beyond_the_bound(&full),
        vec![0],
        "a full directory drops its oldest record, and exactly one of them"
    );

    // By what the record says, not by the file. A daemon restarted on an old socket rewrites
    // its record, which touches the file - so a rule that read the filesystem would call the
    // oldest daemon on the machine the newest thing in the directory.
    let mut jumbled = full;
    jumbled.reverse();
    assert_eq!(beyond_the_bound(&jumbled), vec![0]);
}

fn started(socket: &str, at: u64) -> Started {
    Started { socket: socket.to_string(), started: at }
}

/// The bound as the width the ids in these cases are counted at.
fn kept() -> u32 {
    u32::try_from(KEPT).expect("the bound is a small number")
}

mod census {
    use std::collections::BTreeMap;

    use zeno_core::daemons::{Census, Dial, Holding, Started, State, census};

    #[derive(Default)]
    struct Fake {
        present: Vec<&'static str>,
        listening: Vec<&'static str>,
        building: BTreeMap<&'static str, &'static str>,
        holds: BTreeMap<&'static str, Result<(u32, Vec<String>), String>>,
    }

    impl Dial for Fake {
        fn exists(&self, socket: &str) -> bool {
            self.present.contains(&socket)
        }
        fn listening(&self, socket: &str) -> bool {
            self.listening.contains(&socket)
        }
        fn welcome(&self, socket: &str) -> Option<String> {
            self.building.get(socket).map(ToString::to_string)
        }
        fn holding(&self, socket: &str) -> Result<(u32, Vec<String>), String> {
            self.holds.get(socket).cloned().unwrap_or_else(|| Err("not asked".to_string()))
        }
    }

    fn record(socket: &str, started: u64) -> Started {
        Started { socket: socket.to_string(), started }
    }

    fn only(fake: &Fake, socket: &str) -> Census {
        census([record(socket, 1)], fake).remove(0)
    }

    #[test]
    fn an_answering_daemon_says_what_it_holds() {
        let mut fake = Fake { present: vec!["/d/a.sock"], ..Fake::default() };
        fake.building.insert("/d/a.sock", "0.24.0");
        fake.holds.insert("/d/a.sock", Ok((2, vec!["/src/a".to_string()])));

        let found = only(&fake, "/d/a.sock");

        assert_eq!(found.state, State::Answering);
        assert_eq!(found.version, "0.24.0");
        assert_eq!(
            found.holding,
            Holding::Known { panes: 2, directories: vec!["/src/a".to_string()] }
        );
    }

    /// A canvas has no directory, and panes often share one.
    #[test]
    fn a_daemon_names_each_directory_once_and_none_for_a_canvas() {
        let mut fake = Fake { present: vec!["/d/a.sock"], ..Fake::default() };
        fake.building.insert("/d/a.sock", "0.24.0");
        let panes = ["/src/a", "/src/b", "", "/src/b", "/src/a"].map(str::to_string);
        fake.holds.insert("/d/a.sock", Ok((5, panes.to_vec())));

        assert_eq!(
            only(&fake, "/d/a.sock").holding,
            Holding::Known {
                panes: 5,
                directories: vec!["/src/a".to_string(), "/src/b".to_string()]
            }
        );
    }

    /// The bug this exists for: an answering daemon whose second look failed read as holding
    /// nothing, which is the one answer that says it is safe to end.
    #[test]
    fn an_answering_daemon_that_cannot_be_asked_what_it_holds_is_unknown_and_not_empty() {
        let mut fake = Fake { present: vec!["/d/a.sock"], ..Fake::default() };
        fake.building.insert("/d/a.sock", "0.24.0");
        fake.holds.insert("/d/a.sock", Err("no snapshot within 5 s".to_string()));

        let found = only(&fake, "/d/a.sock");

        assert_eq!(found.state, State::Answering);
        assert_eq!(found.holding, Holding::Unknown("no snapshot within 5 s".to_string()));
    }

    #[test]
    fn a_daemon_that_does_not_answer_was_not_asked_what_it_holds() {
        let fake = Fake { present: vec!["/d/silent.sock"], ..Fake::default() };

        let silent = only(&fake, "/d/silent.sock");
        let gone = only(&fake, "/d/gone.sock");

        assert_eq!((silent.state, silent.holding), (State::Silent, Holding::NotAsked));
        assert_eq!((gone.state, gone.holding), (State::Gone, Holding::NotAsked));
    }

    #[test]
    fn a_herdr_daemon_is_known_by_its_listener_alone() {
        let sock = "/home/a/.config/herdr/sessions/zeno/herdr.sock";
        let mut fake = Fake { present: vec![sock], ..Fake::default() };

        assert_eq!(only(&fake, sock).state, State::Silent);
        fake.listening.push(sock);
        let found = only(&fake, sock);

        assert_eq!((found.state, found.holding), (State::Herdr, Holding::NotAsked));
    }

    #[test]
    fn the_newest_daemon_comes_first() {
        let fake = Fake::default();

        let found = census([record("/d/old.sock", 1), record("/d/new.sock", 9)], &fake);

        let sockets: Vec<&str> = found.iter().map(|found| found.socket.as_str()).collect();
        assert_eq!(sockets, ["/d/new.sock", "/d/old.sock"]);
    }
}
