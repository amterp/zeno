//! Lists of directories and of the lines of files, on this machine and on another one.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use serde_json::{Value as Json, json};
use zeno_daemon_proto::work_answer::Answer;
use zeno_daemon_proto::work_frame::Frame;
use zeno_harness::{PATIENCE, until_some};

use crate::api_linked::LogsOnFailure;
use crate::work::{Door, Fate, Machines};

impl Door {
    pub(crate) fn list(&mut self, machine: &str, path: &Path, more: &Json) -> u64 {
        self.send("open_list", machine, path, more)
    }

    fn tell(&mut self, call: &str, list: u64, mut more: Json) {
        (more["call"], more["id"]) = (call.into(), list.into());
        self.say(&more);
    }

    /// The first thing that `list` shows for which `is_it` holds.
    pub(crate) fn shows(&mut self, list: u64, is_it: impl Fn(&Json) -> bool) -> Json {
        loop {
            let shown = self.answer();
            if shown["id"] == list && is_it(&shown) {
                return shown;
            }
        }
    }

    /// Asks a list for items, and gives what it shows once it has them all.
    pub(crate) fn items(&mut self, list: u64, asked: Json) -> Json {
        let filter = asked.get("filter").cloned().unwrap_or_else(|| "".into());
        let count = asked["count"].clone();
        self.tell("list_ask", list, asked);
        self.shows(list, |shown| {
            shown["state"] == "ready" && shown["filter"] == filter && shown["count"] == count
        })
    }
}

fn lines() -> Json {
    json!({ "lines": true })
}

fn numbered(lines: std::ops::RangeInclusive<usize>) -> String {
    lines.fold(String::new(), |mut log, line| {
        writeln!(log, "line {line}").unwrap();
        log
    })
}

pub(crate) fn each<'a>(shown: &'a Json, field: &str) -> Vec<&'a Json> {
    shown["items"].as_array().unwrap().iter().map(|item| &item[field]).collect()
}

#[test]
fn either_machine_lists_its_directories_and_files_alike() {
    let mut machines = Machines::start();
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let directory = machines.file("listed");
    fs::create_dir_all(directory.join("later")).unwrap();
    for name in ["b.txt", "A.txt", "c.log"] {
        fs::write(directory.join(name), name).unwrap();
    }
    let log = machines.file("log");
    fs::write(&log, numbered(1..=500)).unwrap();
    for machine in [machines.near_machine.clone(), machines.far_machine.clone()] {
        let near = &mut machines.near;
        let list = near.list(&machine, &directory, &json!({}));
        let shown = near.items(list, json!({ "count": 3 }));
        assert_eq!(each(&shown, "name"), ["later", "A.txt", "b.txt"]);
        assert_eq!(each(&shown, "directory"), [true, false, false]);
        assert_eq!((&shown["total"], &shown["matching"]), (&json!(4), &json!(4)));
        let file = &shown["items"][1]["file"];
        assert_eq!(file["daemon"], *machine);
        assert_eq!(file["path"], directory.join("A.txt").to_str().unwrap());
        assert_eq!(file["size_bytes"], 5);
        assert!(shown["items"][1]["modified_at_ms"].as_u64().unwrap() > 0);

        let entry = directory.join("b.txt");
        let shown = near.items(list, json!({ "count": 4, "filter": ".TXT", "entry": entry }));
        assert_eq!(each(&shown, "name"), ["A.txt", "b.txt"]);
        assert_eq!(shown["at"], json!([1, true]));

        let list = near.list(&machine, &log, &lines());
        let shown = near.items(list, json!({ "count": 3, "end": true }));
        assert_eq!(each(&shown, "text"), ["line 498", "line 499", "line 500"]);
        assert_eq!((&shown["from"], &shown["total"]), (&json!(497), &json!(500)));
        let shown = near.items(list, json!({ "count": 5, "line": 200 }));
        assert_eq!(each(&shown, "number"), [198, 199, 200, 201, 202]);
        assert_eq!(shown["at"], json!([199, true]));
        let shown = near.items(list, json!({ "count": 6, "filter": "NE 49", "line": 495 }));
        assert_eq!(each(&shown, "number"), [492, 493, 494, 495, 496, 497]);
        assert_eq!((&shown["matching"], &shown["at"]), (&json!(11), &json!([6, true])));
    }
}

/// The far machine reads and filters, and only the page leaves it.
#[test]
fn the_end_of_a_large_log_takes_no_more_than_a_page() {
    let mut machines = Machines::start();
    let log = machines.file("log");
    let line = format!("{}\n", "x".repeat(999));
    fs::write(&log, format!("{}the last\n", line.repeat(20_000))).unwrap();
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&sent);
    machines.middle.judge(move |to_far, frame| {
        if !to_far && let Frame::Data(data) = frame {
            counted.fetch_add(data.len(), Ordering::Relaxed);
        }
        Fate::Passes
    });
    let far = machines.far_machine.clone();
    let list = machines.near.list(&far, &log, &lines());
    let shown = machines.near.items(list, json!({ "count": 2, "end": true }));
    assert_eq!((&shown["total"], &shown["items"][1]["text"]), (&json!(20_001), &json!("the last")));
    let shown = machines.near.items(list, json!({ "count": 3, "filter": "last" }));
    assert_eq!((&shown["matching"], each(&shown, "number")), (&json!(1), vec![&json!(20_001)]));
    let sent = sent.load(Ordering::Relaxed);
    assert!(sent < 100_000, "{sent} bytes came for a few lines");
}

/// The items stay while the machine is away, and what changed meanwhile comes when it is back.
#[test]
fn a_list_outlasts_a_lost_connection() {
    let mut machines = Machines::start();
    let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
    let log = machines.file("log");
    fs::write(&log, numbered(1..=100)).unwrap();
    let far = machines.far_machine.clone();
    let list = machines.near.list(&far, &log, &lines());
    let first = machines.near.items(list, json!({ "count": 2, "end": true }));
    let mut generation = first["generation"].clone();
    let mut items = first["items"].clone();
    for (replaced, total) in [(false, 101), (true, 50)] {
        machines.middle.judge(|_, _| Fate::Cut);
        machines.near.tell("list_reload", list, json!({}));
        let away = machines.near.shows(list, |shown| shown["state"] == "not_connected");
        assert_eq!((&away["why"], &away["items"]), (&json!("devenv"), &items));

        if replaced {
            fs::write(&log, numbered(1..=total)).unwrap();
        } else {
            let mut log = OpenOptions::new().append(true).open(&log).unwrap();
            log.write_all(b"one more\n").unwrap();
        }
        machines.middle.judge(|_, _| Fate::Passes);
        let back = machines.near.shows(list, |shown| shown["state"] == "ready");
        assert_eq!(back["total"], total);
        assert_eq!(back["generation"] != generation, replaced, "{back}");
        (generation, items) = (back["generation"].clone(), back["items"].clone());
    }
}

#[test]
fn a_list_goes_on_with_the_daemon_that_follows_its_machines() {
    let mut machines = Machines::start();
    let log = machines.file("log");
    let far = machines.far_machine.clone();
    fs::write(&log, numbered(1..=100)).unwrap();
    let list = machines.near.list(&far, &log, &lines());
    let first = machines.near.items(list, json!({ "count": 2, "line": 50 }));
    for (follow, total) in
        [(Machines::replace_far as fn(&mut Machines), 101), (Machines::restart_far, 102)]
    {
        follow(&mut machines);
        let _logs = LogsOnFailure(&[&machines.ssh.near, &machines.ssh.far]);
        fs::write(&log, numbered(1..=total)).unwrap();
        let near = &mut machines.near;
        near.tell("list_reload", list, json!({}));
        let shown = near.shows(list, |shown| shown["state"] == "ready" && shown["total"] == total);
        assert_eq!(shown["items"], first["items"]);
        assert_eq!(shown["generation"], first["generation"]);
    }
}

#[test]
fn a_list_is_read_again_when_it_is_told_to() {
    let mut machines = Machines::start();
    let (directory, log) = (machines.file("listed"), machines.file("log"));
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    let [entries, text] =
        [(&directory, json!({})), (&log, lines())].map(|(path, more)| near.list(&far, path, &more));
    for list in [entries, text] {
        near.tell("list_ask", list, json!({ "count": 9 }));
        let failed = near.shows(list, |shown| shown["state"] == "failed");
        assert!(failed["why"].as_str().unwrap().contains("No such file"), "{failed}");
    }
    fs::create_dir(&directory).unwrap();
    fs::write(&log, "one\n").unwrap();
    for list in [entries, text] {
        near.tell("list_reload", list, json!({}));
        near.shows(list, |shown| shown["state"] == "ready");
    }
    fs::write(directory.join("new"), "").unwrap();
    near.tell("list_reload", entries, json!({}));
    let shown = near.shows(entries, |shown| shown["total"] == 1);
    assert_eq!(each(&shown, "name"), ["new"]);
    fs::write(&log, "one\ntwo\n").unwrap();
    near.tell("list_reload", text, json!({}));
    let shown = near.shows(text, |shown| shown["total"] == 2 && shown["state"] == "ready");
    assert_eq!(each(&shown, "text"), ["one", "two"]);
}

/// The keys of a log's lines go on meaning the same when it was only out of the way for a while.
#[test]
fn a_log_that_comes_back_after_several_looks_has_the_lines_it_had() {
    let mut machines = Machines::start();
    let (log, aside) = (machines.file("log"), machines.file("aside"));
    fs::write(&log, "one\n").unwrap();
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    let list = near.list(&far, &log, &lines());
    let first = near.items(list, json!({ "count": 9 }));
    fs::rename(&log, &aside).unwrap();
    for count in [8, 7] {
        near.tell("list_reload", list, json!({}));
        near.tell("list_ask", list, json!({ "count": count }));
        near.shows(list, |shown| shown["state"] == "failed" && shown["count"] == count);
    }
    fs::rename(&aside, &log).unwrap();
    near.tell("list_reload", list, json!({}));
    let back = near.shows(list, |shown| shown["state"] == "ready");
    assert_eq!((&back["items"], &back["generation"]), (&first["items"], &first["generation"]));
}

#[test]
fn a_page_beside_the_screen_leaves_the_screen_alone() {
    let mut machines = Machines::start();
    let log = machines.file("log");
    fs::write(&log, numbered(1..=300)).unwrap();
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    let list = near.list(&far, &log, &lines());
    near.items(list, json!({ "count": 2, "filter": "line 2" }));
    let more = json!({ "list": list, "count": 3, "filter": "0", "end": true });
    let page = near.send("list_page", &far, &log, &more);
    let answer = near.answer();
    assert_eq!(answer["id"], page, "the list showed something else: {answer}");
    assert_eq!(each(&answer, "number"), [280, 290, 300]);
    let shown = near.items(list, json!({ "count": 3, "filter": "line 2" }));
    assert_eq!(each(&shown, "number"), [2, 20, 21]);
}

/// A file that takes a while to read, of which the first line is `the first`.
fn long_file(path: &Path) {
    fs::write(path, "the first\n").unwrap();
    OpenOptions::new().write(true).open(path).unwrap().set_len(256 << 20).unwrap();
}

/// Pages beside the screen are answered before it, those that nobody waits for any more too.
#[test]
fn a_page_let_go_of_while_a_file_is_read_leaves_the_screen_its_answer() {
    let mut machines = Machines::start();
    let log = machines.file("log");
    long_file(&log);
    let (asks, asked) = mpsc::channel();
    machines.middle.judge(move |to_far, frame| {
        if to_far && matches!(frame, Frame::ListAsk(ask) if ask.beside_screen) {
            asks.send(()).unwrap();
        }
        Fate::Passes
    });
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    let list = near.list(&far, &log, &lines());
    near.tell("list_ask", list, json!({ "count": 1 }));
    near.shows(list, |shown| shown["state"] == "loading" && shown["count"] == 1);
    let page = near.send("list_page", &far, &log, &json!({ "list": list, "count": 1 }));
    asked.recv_timeout(PATIENCE).expect("the page to be asked for");
    near.tell("drop", page, json!({}));
    let shown = near.shows(list, |shown| shown["state"] == "ready");
    assert_eq!((each(&shown, "text"), &shown["total"]), (vec![&json!("the first")], &json!(2)));
}

/// However many pages the code asks for, few of them wait at the other machine.
#[test]
fn pages_beside_the_screen_wait_on_this_machine() {
    let mut machines = Machines::start();
    let log = machines.file("log");
    long_file(&log);
    let most = Arc::new(AtomicUsize::new(0));
    let (seen, mut asked) = (Arc::clone(&most), 0_usize);
    machines.middle.judge(move |to_far, frame| {
        match frame {
            Frame::ListAsk(ask) if to_far && ask.beside_screen => asked += 1,
            Frame::Answer(answer) if matches!(answer.answer, Some(Answer::ListShown(_))) => {
                asked = asked.saturating_sub(1);
            }
            _ => {}
        }
        seen.fetch_max(asked, Ordering::Relaxed);
        Fate::Passes
    });
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    let list = near.list(&far, &log, &lines());
    let more = json!({ "list": list, "count": 1 });
    let mut pages: Vec<_> = (0..20).map(|_| near.send("list_page", &far, &log, &more)).collect();
    while !pages.is_empty() {
        let answer = near.answer();
        pages.retain(|page| answer["id"] != *page);
    }
    let most = most.load(Ordering::Relaxed);
    assert!((1..=4).contains(&most), "{most} were at the other machine at one time");
}

#[test]
fn a_list_told_to_read_again_where_it_cannot_still_answers_its_pages() {
    let mut machines = Machines::connect(&[("ZENO_DAEMON_PEERS_SPEAK", "1.31")], &[]);
    let directory = machines.file("listed");
    fs::create_dir(&directory).unwrap();
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    let list = near.list(&far, &directory, &json!({ "machine": "devenv" }));
    let too_old = "The Zeno on devenv is too old to share its files and programs.";
    near.shows(list, |shown| shown["state"] == "failed" && shown["why"] == too_old);
    near.tell("list_reload", list, json!({}));
    let page = near.send("list_page", &far, &directory, &json!({ "list": list, "count": 1 }));
    assert_eq!(near.shows(page, |_| true)["why"], too_old);
}

/// Lists that nobody has any more make room for others, however they were let go of.
#[test]
fn only_so_many_lists_are_kept_for_one_daemon() {
    let mut machines = Machines::start();
    let directory = machines.file("listed");
    fs::create_dir(&directory).unwrap();
    let far = machines.far_machine.clone();
    let near = &mut machines.near;
    for ends_run in [false, true] {
        let run = if ends_run { 3 } else { 2 };
        let others: Vec<_> = (0..64)
            .map(|_| {
                let list = near.list(&far, &directory, &json!({ "run": run }));
                near.items(list, json!({ "count": 1 }));
                list
            })
            .collect();
        let list = near.list(&far, &directory, &json!({}));
        near.tell("list_ask", list, json!({ "count": 1 }));
        let refused = near.shows(list, |shown| shown["state"] == "failed");
        assert_eq!(refused["why"], "That machine is doing too much for this one already.");

        if ends_run {
            near.say(&json!({ "call": "end_run", "run": run }));
        } else {
            for other in others {
                near.tell("drop", other, json!({}));
            }
        }
        until_some("the other machine to hear of it", || {
            let next = near.list(&far, &directory, &json!({}));
            near.tell("list_ask", next, json!({ "count": 1 }));
            let shown = near.shows(next, |shown| shown["state"] != "loading");
            near.tell("drop", next, json!({}));
            (shown["state"] == "ready").then_some(())
        });
        near.tell("list_reload", list, json!({}));
        near.shows(list, |shown| shown["state"] == "ready");
        near.tell("drop", list, json!({}));
    }
    let refused = near.list(&far, &directory, &json!({ "run": 3 }));
    assert_eq!(near.shows(refused, |_| true)["reason"], "cancelled");
}

/// Nobody tells these lists to read again.
#[test]
fn lists_of_this_machine_keep_up_while_they_are_on_screen() {
    let mut machines = Machines::start();
    let (directory, log) = (machines.file("listed"), machines.file("log"));
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("a"), "").unwrap();
    fs::write(&log, "one\n").unwrap();
    let here = machines.near_machine.clone();
    let near = &mut machines.near;
    let entries = near.list(&here, &directory, &json!({}));
    near.items(entries, json!({ "count": 9 }));
    let text = near.list(&here, &log, &json!({ "lines": true, "follow": true }));
    let first = near.items(text, json!({ "count": 9 }));

    fs::write(directory.join("b"), "").unwrap();
    near.shows(entries, |shown| each(shown, "name") == ["a", "b"]);
    fs::write(directory.join("a"), "four").unwrap();
    near.shows(entries, |shown| shown["items"][0]["file"]["size_bytes"] == 4);
    fs::remove_file(directory.join("a")).unwrap();
    near.shows(entries, |shown| each(shown, "name") == ["b"]);

    OpenOptions::new().append(true).open(&log).unwrap().write_all(b"two\n").unwrap();
    let grown = near.shows(text, |shown| shown["total"] == 2 && shown["state"] == "ready");
    assert_eq!(grown["generation"], first["generation"]);
    fs::remove_file(&log).unwrap();
    near.shows(text, |shown| shown["state"] == "failed");
    fs::write(&log, "other\n").unwrap();
    let other = near.shows(text, |shown| shown["state"] == "ready");
    assert_eq!(each(&other, "text"), ["other"]);
    assert_ne!(other["generation"], first["generation"]);
}

/// A list that waits to be told has the same time to notice something, and does not.
#[test]
fn a_list_that_nobody_sees_or_that_follows_nothing_is_left_alone() {
    let mut machines = Machines::start();
    let (directory, log) = (machines.file("listed"), machines.file("log"));
    fs::create_dir(&directory).unwrap();
    fs::write(&log, "one\n").unwrap();
    let (here, far) = (machines.near_machine.clone(), machines.far_machine.clone());
    let near = &mut machines.near;
    let follow = json!({ "lines": true, "follow": true });
    let hidden = near.list(&here, &directory, &json!({}));
    let still = [near.list(&here, &log, &lines()), near.list(&far, &log, &follow)];
    let seen = near.list(&here, &directory, &json!({}));
    for list in [hidden, still[0], still[1], seen] {
        near.items(list, json!({ "count": 9 }));
    }
    near.tell("list_on_screen", hidden, json!({ "is_on_screen": false }));
    fs::write(&log, "one\ntwo\n").unwrap();
    for name in ["a", "b", "c"] {
        fs::write(directory.join(name), "").unwrap();
        loop {
            let shown = near.answer();
            assert_eq!(shown["id"], seen, "another list showed something: {shown}");
            if each(&shown, "name").contains(&&json!(name)) {
                break;
            }
        }
    }
    near.tell("list_on_screen", seen, json!({ "is_on_screen": false }));
    near.tell("list_on_screen", hidden, json!({ "is_on_screen": true }));
    near.shows(hidden, |shown| each(shown, "name") == ["a", "b", "c"]);
}

/// Nothing else has the first two lists look again: no window shows one, and the other's machine is
/// not this one.
#[test]
fn a_page_beside_the_screen_is_of_what_is_there_now() {
    let mut machines = Machines::start();
    let (directory, log) = (machines.file("listed"), machines.file("log"));
    fs::create_dir(&directory).unwrap();
    fs::write(&log, "one\n").unwrap();
    let (here, far) = (machines.near_machine.clone(), machines.far_machine.clone());
    let near = &mut machines.near;
    let follow = json!({ "lines": true, "follow": true });
    let hidden = near.list(&here, &directory, &json!({}));
    near.tell("list_on_screen", hidden, json!({ "is_on_screen": false }));
    let lists = [hidden, near.list(&far, &log, &follow), near.list(&here, &log, &lines())];
    for list in lists {
        near.items(list, json!({ "count": 9 }));
    }
    fs::write(directory.join("new"), "").unwrap();
    fs::write(&log, "one\ntwo\n").unwrap();
    for (list, total) in lists.into_iter().zip([1, 2, 1]) {
        let page = near.send("list_page", &here, &log, &json!({ "list": list, "count": 9 }));
        assert_eq!(near.shows(page, |_| true)["total"], total);
    }
}
