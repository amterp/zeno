//! Work on the files of a real Linux machine, over a link that a test slows and cuts.

use std::time::Instant;

use serde_json::{Value as Json, json};

use crate::devenv_copies::{Fixture, echo_ms};
use crate::work::{DOOR, Door, and, sh, story, written};
use crate::work_lists::each;

/// The devenv by its name, which serves where nobody knows its daemon's identity yet.
fn there(more: Json) -> Json {
    and(more, "machine", "devenv")
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn files_programs_and_lists_of_a_linux_machine_are_reached_over_ssh() {
    let fixture = Fixture::start_with("work", &["devenv"], &[DOOR]);
    let mut door = Door::of(&fixture.near);
    let directory = fixture.files_there();
    let path = directory.join("one 'file'.txt");
    let content = "a line of a file\n".repeat(100_000);
    written(&door.ask("write", "", &path, &there(json!({ "content": content }))));
    let count = fixture.there(&format!("cd {} && cat one* | wc -l", directory.display()));
    assert_eq!(count.trim(), "100000");

    let list = door.list("", &directory, &there(json!({})));
    let shown = door.items(list, json!({ "count": 5 }));
    assert_eq!(each(&shown, "name"), ["one 'file'.txt"]);
    let file = &shown["items"][0]["file"];
    assert_eq!((&file["machine"], &file["size_bytes"]), (&json!("devenv"), &content.len().into()));
    let daemon = file["daemon"].as_str().unwrap();
    let read = door.ask("read", daemon, &path, &json!({}));
    assert!(read["done"].as_str().is_some_and(|read| read == content), "{}", read["reason"]);

    let ran = door.ask("exec", daemon, &directory, &sh("uname -s; pwd; exit 3"));
    let said = format!("Linux\n{}\n", directory.display());
    assert_eq!((&ran["done"]["code"], &ran["done"]["stdout"]), (&json!(3), &json!(said)), "{ran}");
    let id = door.send("spawn", daemon, &directory, &sh("ls | cat; kill -9 $$"));
    let (lines, exit) = story(&mut door, id);
    assert_eq!(lines, ["Stdout: one 'file'.txt"]);
    assert_eq!(exit["signal"], 9, "{exit}");
    fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn the_end_of_a_large_log_comes_over_a_slow_link_without_the_log() {
    let fixture = Fixture::start_with("log", &["devenv"], &[DOOR]);
    let mut door = Door::of(&fixture.near);
    let log = fixture.files_there().join("log");
    fixture.there(&format!("seq 1 8000000 > {}", log.display()));
    fixture.link("devenv").limit(2_000_000);
    let list = door.list("", &log, &there(json!({ "lines": true })));
    let before = fixture.link("devenv").carried_bytes()[1];
    let mut waits = Vec::new();
    for (asked, last) in [
        (json!({ "count": 50, "end": true }), "8000000"),
        (json!({ "count": 50, "filter": "777777", "end": true }), "7777779"),
        (json!({ "count": 50, "filter": "777777" }), "7777779"),
        (json!({ "count": 50 }), "50"),
    ] {
        let began = Instant::now();
        let shown = door.items(list, asked);
        waits.push(began.elapsed().as_millis());
        assert_eq!(*each(&shown, "text").last().unwrap(), last, "{shown}");
    }
    let came = fixture.link("devenv").carried_bytes()[1] - before;
    eprintln!("the end, a filter, its start and the start of 63 MB: {waits:?} ms, {came} bytes");
    assert!(came < 1 << 20, "{came} bytes came for four pages");
    fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_program_and_a_list_go_on_after_ssh_was_lost() {
    let fixture = Fixture::start_with("lost", &["devenv"], &[DOOR]);
    let mut door = Door::of(&fixture.near);
    let directory = fixture.files_there();
    let list = door.list("", &directory, &there(json!({})));
    assert_eq!(door.items(list, json!({ "count": 5 }))["total"], 0);
    let script = "i=0; while [ $i -lt 100 ]; do echo $i; i=$((i+1)); sleep 0.1; done; touch done";
    let program = door.send("spawn", "", &directory, &there(sh(script)));
    door.shows(program, |told| told["lines"][0] == "Stdout: 0");

    fixture.link("devenv").refuse(true);
    fixture.link("devenv").cut();
    let away = door.shows(list, |shown| shown["state"] == "not_connected");
    assert_eq!(away["why"], "devenv");
    fixture.link("devenv").refuse(false);

    let mut line = json!(null);
    let (mut is_back, mut exit) = (false, None);
    while !is_back || exit.is_none() {
        let told = door.answer();
        if told["id"] == list {
            is_back |= told["state"] == "ready";
        } else if told["id"] == program {
            line = told["lines"].as_array().and_then(|lines| lines.last().cloned()).unwrap_or(line);
            assert_eq!(told["dropped"], 0);
            exit = told.get("exit").cloned().or(exit);
        }
    }
    assert_eq!((line, &exit.unwrap()["code"]), (json!("Stdout: 99"), &json!(0)));
    let again = json!({ "call": "list_reload", "id": list });
    door.say(&again);
    let shown = door.shows(list, |shown| shown["total"] == 1);
    assert_eq!(each(&shown, "name"), ["done"]);
    fixture.end();
}

/// How long an echo takes on a 2 MB/s link, alone and then while files are read there.
fn echo_alone_and_beside_reads_ms(test: &str, takes_a_second_login: bool) -> (f64, f64) {
    let mut fixture = Fixture::start_with(test, &["devenv"], &[DOOR]);
    let (mut input, mut stream) = fixture.echoing();
    let mut door = Door::of(&fixture.near);
    let large = fixture.files_there().join("large");
    fixture.there(&format!("head -c 4000000 /dev/urandom > {}", large.display()));
    let logins = fixture.link("devenv").connections();
    fixture.link("devenv").limit(2_000_000);
    fixture.link("devenv").refuse(!takes_a_second_login);
    let alone_ms = echo_ms(&mut input, &mut stream, 10);
    let before = fixture.link("devenv").carried_bytes()[1];
    let reads: Vec<_> = (0..4).map(|_| door.send("read", "", &large, &there(json!({})))).collect();
    zeno_harness::until(
        "a read to be under way",
        || fixture.link("devenv").carried_bytes()[1] > before + 500_000,
        String::new,
    );
    let beside_ms = echo_ms(&mut input, &mut stream, 10);
    for id in reads {
        door.say(&json!({ "call": "drop", "id": id }));
    }
    assert_eq!(fixture.link("devenv").connections() - logins, usize::from(takes_a_second_login));
    fixture.link("devenv").limit(0);
    fixture.end();
    (alone_ms, beside_ms)
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn typing_in_a_pane_does_not_wait_behind_a_file_read_on_a_limited_link() {
    let (alone_ms, beside_ms) = echo_alone_and_beside_reads_ms("typing", true);
    eprintln!("echo at 2 MB/s: {alone_ms:.0} ms alone, {beside_ms:.0} ms beside reads");
    assert!(beside_ms < alone_ms + 150.0, "{alone_ms:.0} ms alone, {beside_ms:.0} beside reads");
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn reads_and_typing_share_the_connection_of_a_machine_that_takes_one_login() {
    let (alone_ms, beside_ms) = echo_alone_and_beside_reads_ms("one-login", false);
    eprintln!("echo at 2 MB/s, one login: {alone_ms:.0} ms alone, {beside_ms:.0} beside reads");
}
