//! Pane types whose code is a program (`docs/cli/pane-programs.md`): what starts it, what it hears
//! and what ends it. The messages themselves are tested in `zeno-pane-program`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use proto::Outcome;
use proto::input_event::{self, Input as Event};
use proto::pane_request::{self, Create};
use proto::session_request::PushedPlugin;
use proto::workspace_request;
use serde_json::{Value, json};
use zeno_core::input::Key;
use zeno_harness::{Input, write_script};

use crate::core_actions::app;
use crate::lua_types::{BEHIND, make_of_type, slow_key, step_ms, until_called};
use crate::pane_calls::{call, called};
use crate::pane_questions::{shown, withdrawn};
use crate::pane_types::{Listening, TYPES, keys_of, restart_type, taken_over_with, until_says};
use crate::persistence::record;
use crate::plugins::{confirm_prompt, logged_by};
use crate::pushed_plugins::{file, init_lua, pushed};
use crate::reopen::close;
use crate::support::*;
use crate::workspace;

/// Counts in a field how often Return was pressed, and writes what it hears to `$1/heard`. `x` has
/// it exit, `s` has it stop reading and `a` has it write the lines in `$1/say`. The pid of a child
/// that it starts is in `$1/child`.
pub(crate) const COUNTER: &str = r#"
dir=$1
printf '%s %s\n' "$ZENO_PANE" "$ZENO_DAEMON_SOCKET" > "$dir/zeno"
sleep 600 < /dev/null > /dev/null 2>&1 &
echo $! > "$dir/child"
show() {
    row='{"type": "line", "row": {"spans": [{"text": "pressed '$count'"}]}}'
    printf '{"type": "update", "handled": %s, "fields": {"count": %s}, "pieces": [%s]%s}\n' \
        "$seq" "$count" "$row" "$1"
}
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$dir/heard"
    seq=$(printf '%s' "$line" | sed 's/.*"seq":\([0-9]*\).*/\1/')
    case $line in
    *'"type":"open"'*)
        count=$(printf '%s' "$line" | sed 's/.*"count":\([0-9]*\).*/\1/')
        show ;;
    *'"name":"press"'*) count=$((count + 1)); show ;;
    *'"name":"crash"'*) echo 'no more fruit' >&2; exit 3 ;;
    *'"name":"stall"'*) sleep 600 ;;
    *'"name":"say"'*) cat "$dir/say" ;;
    *'"method":"hold"'*) ;;
    *'"type":"call"'*) show ', "answers": [{"call": '$seq', "result": '$count'}]' ;;
    esac
done
"#;

pub(crate) const DECLARES: &str = "contract = '0.1'\ncontent = 'rows'\n\
    fields.count = { type = 'int', default = 0 }\n\
    methods.count = { args = { note = { type = 'string', optional = true } } }\n\
    methods.hold = {}\n\
    keys = { enter = 'press', x = 'crash', s = 'stall', a = 'say' }\n";

const NAME: &str = "counter";

/// The user plugin with the type `user.counter`, whose program is beside it in `directory`.
fn plugin_in(directory: &Path) -> PushedPlugin {
    let command = json!(["./counter", directory]);
    let mut plugin = init_lua("");
    plugin.files.push(file("panes/counter.toml", &format!("command = {command}\n{DECLARES}")));
    plugin.directory = directory.display().to_string();
    plugin
}

fn make_counter(control: &mut Control) {
    let request = create_request(Create {
        r#type: Some("user.counter".into()),
        ..create(NAME, in_new_tab("t1"))
    });
    let made = || control.ask(request.clone()).answer.outcome() == Outcome::Done;
    until("a pane of the type", made, ());
}

fn plugin_directory(daemon: &Daemon) -> PathBuf {
    let directory = daemon.root().join("plugin");
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn until_gone(pid: i32) {
    // SAFETY: signal 0 only asks whether the process is there.
    until("what the program started to end", || unsafe { libc::kill(pid, 0) != 0 }, ());
}

/// A pane of the type, which has drawn.
struct Counter {
    control: Control,
    input: Input,
    directory: PathBuf,
}

impl Counter {
    fn made(daemon: &Daemon) -> Counter {
        Counter::made_with(daemon, &Value::Null)
    }

    /// The same, after a push with these plugin settings.
    fn made_with(daemon: &Daemon, settings: &Value) -> Counter {
        Counter::made_of(daemon, COUNTER, settings)
    }

    fn made_of(daemon: &Daemon, script: &str, settings: &Value) -> Counter {
        let directory = plugin_directory(daemon);
        write_script(&directory.join("counter"), script);
        let mut control = daemon.connect();
        pushed(&mut control, vec![plugin_in(&directory)], settings);
        make_counter(&mut control);
        until_text(&mut control, NAME, "pressed 0");
        let named = format!("{NAME} {}\n", daemon.socket_path().display());
        assert_eq!(written(&directory.join("zeno")), named, "its own `zeno` finds the pane");
        Counter { control, input: Input::connect(daemon.socket_path()), directory }
    }

    fn press(&mut self, key: Key, text: &str) {
        let key = input_event::Key {
            action: proto::KeyAction::Press.into(),
            key: zeno_vt::key_code(key),
            text: text.to_string(),
            unshifted_codepoint: text.chars().next().map_or(0, u32::from),
            ..input_event::Key::default()
        };
        self.input.send(NAME, Event::Key(key));
    }

    fn until(&mut self, shown: &str) {
        until_text(&mut self.control, NAME, shown);
    }

    /// Waits for the program to run again, which has the error leave the pane.
    fn until_back(&mut self) {
        let is_back = |control: &mut Control| !screen_text(control, NAME).contains("ended with");
        until("the next run to draw", || is_back(&mut self.control), ());
    }

    fn heard(&self) -> Vec<Value> {
        let heard = written(&self.directory.join("heard"));
        heard.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// Has the program write these messages, all at once.
    fn say(&mut self, messages: &[Value]) {
        let lines: Vec<String> = messages.iter().map(|message| format!("{message}\n")).collect();
        std::fs::write(self.directory.join("say"), lines.concat()).unwrap();
        self.press(Key::KeyA, "a");
    }

    /// Waits for a message to the program.
    fn until_told(&self, what: &str, is_it: impl Fn(&Value) -> bool) -> Value {
        until_some(what, || self.heard().into_iter().find(|told| is_it(told)))
    }

    /// The answer to a request.
    fn answer(&self, id: u64) -> Value {
        let what = format!("the answer to {id}");
        self.until_told(&what, |told| told["type"] == "answer" && told["id"] == id)
    }

    /// What a request that was done gave.
    fn result(&self, id: u64) -> Value {
        let mut answer = self.answer(id);
        assert_eq!(answer["ok"], true, "{answer}");
        answer["result"].take()
    }

    /// Output of the command that a request started.
    fn lines(&self, id: u64, stream: &str) -> Vec<Value> {
        let of_it = |told: &Value| told["type"] == "lines" && told["id"] == id;
        let heard = self.heard().into_iter().filter(of_it);
        let lines = heard.filter(|told| told["stream"] == stream);
        lines.flat_map(|told| told["lines"].as_array().unwrap().clone()).collect()
    }

    fn file(&self, name: &str) -> Value {
        let open = &self.heard()[0];
        json!({ "daemon": open["machine"]["daemon"], "path": self.directory.join(name) })
    }

    fn until_told_to_close(&self, reason: &str) {
        let is_told = |told: &Value| told["type"] == "close" && told["reason"] == reason;
        until(
            &format!("the program to hear {reason}"),
            || self.heard().iter().any(is_told),
            || format!("{:?}", self.heard()),
        );
    }

    fn child(&self) -> i32 {
        written(&self.directory.join("child")).trim().parse().unwrap()
    }
}

#[test]
fn a_program_powers_a_pane_and_its_fields_outlast_it() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    let open = counter.heard().remove(0);
    assert_eq!((&open["type"], &open["pane_type"]), (&json!("open"), &json!("user.counter")));
    assert_eq!(open["fields"], json!({ "count": 0 }));
    counter.press(Key::Enter, "");
    counter.press(Key::Enter, "");
    counter.until("pressed 2");
    let asked = call(NAME, "count", &json!({}), "o1", 20_000);
    let (outcome, result, _) = called(&mut daemon.api(), asked);
    assert_eq!((outcome, result), (zeno_api::Outcome::Done, json!(2)));

    let first = counter.child();
    counter.press(Key::KeyX, "x");
    counter.until("./counter ended with exit status 3: no more fruit. It starts again in 1 s");
    until_gone(first);
    counter.until_back();
    counter.press(Key::Enter, "");
    counter.until("pressed 3");
    let logged = logged_by(&daemon, None);
    let is_it = |line: &Value| line["plugin"] == "user" && line["text"] == "no more fruit";
    assert!(logged.iter().any(is_it), "{logged:?}");

    let second = counter.child();
    close(&mut counter.control, NAME);
    counter.until_told_to_close("closed");
    until_gone(second);
}

#[test]
fn the_log_has_how_long_a_program_took_over_a_key() {
    let daemon = daemon();
    let slow =
        COUNTER.replace("count=$((count + 1)); show", "sleep 0.1; count=$((count + 1)); show");
    assert_ne!(slow, COUNTER);
    let mut counter = Counter::made_of(&daemon, &slow, &Value::Null);
    counter.press(Key::Enter, "");
    counter.until("pressed 1");
    let record =
        slow_key(&daemon, "the program's slow key", |record| step_ms(record, "handler_ms") >= 100);
    assert_eq!((&record["pane"], &record["type"]), (&json!(NAME), &json!("user.counter")));
}

#[test]
fn a_program_that_is_missing_says_what_to_do_and_starts_once_it_is_there() {
    let daemon = daemon();
    let directory = plugin_directory(&daemon);
    let mut control = daemon.connect();
    let elsewhere = PushedPlugin { directory: String::new(), ..plugin_in(&directory) };
    pushed(&mut control, vec![elsewhere], &Value::Null);
    make_counter(&mut control);
    until_text(&mut control, NAME, "./counter is in the plugin's directory");

    pushed(&mut control, vec![plugin_in(&directory)], &Value::Null);
    until_text(&mut control, NAME, "could not start");
    write_script(&directory.join("counter"), COUNTER);
    restart_type(&mut control, NAME, false, Outcome::Done);
    until_text(&mut control, NAME, "pressed 0");
}

#[test]
fn a_program_that_stops_reading_is_reported() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    counter.press(Key::KeyS, "s");
    // Together more than a pipe holds. A connection waits for the end of each of its calls.
    let note = json!({ "note": "fruit".repeat(6_000) });
    let _clients = ["o1", "o2", "o3", "o4", "o5"].map(|operation| {
        let mut client = daemon.api();
        client.send(on_pane(call(NAME, "count", &note, operation, 0)));
        client
    });
    counter.until("./counter does not answer. It has read nothing for 5 s");
}

#[test]
fn the_daemon_that_takes_over_starts_the_program_again() {
    let mut daemon = daemon();
    let mut counter = Counter::made(&daemon);
    counter.press(Key::Enter, "");
    counter.until("pressed 1");
    let first = counter.child();
    let answer = taken_over_with(&mut daemon, "TAKEN_OVER=1");
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);
    counter.until_told_to_close("restart");
    until_gone(first);

    counter.control = daemon.connect();
    counter.input = Input::connect(daemon.socket_path());
    let opens = || counter.heard().into_iter().filter(|told| told["type"] == "open");
    until("the next run", || opens().count() == 2, ());
    assert_eq!(opens().next_back().unwrap()["fields"], json!({ "count": 1 }));
    counter.press(Key::Enter, "");
    counter.until("pressed 2");
}

#[test]
fn a_program_has_zeno_run_commands_and_read_and_write_files() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    let note = counter.file("notes/fig");
    let sh = |script: &str| json!(["/bin/sh", "-c", script]);
    counter.say(&[
        json!({ "type": "exec", "id": 1, "argv": sh("cat; pwd; echo no >&2; exit 3"), "stdin": "fig ",
                "cwd": counter.file("") }),
        json!({ "type": "write", "id": 2, "file": note, "content": "fig", "create_parents": true }),
        json!({ "type": "spawn", "id": 3, "argv": sh("echo one; echo two >&2; echo three; exit 4"),
                "streams": "both" }),
        json!({ "type": "spawn", "id": 4, "argv": ["/bin/sleep", "600"] }),
        json!({ "type": "exec", "id": 5, "argv": ["/no/such/program"] }),
    ]);
    let ran = counter.answer(1);
    assert_eq!((&ran["ok"], ran.get("reason")), (&json!(false), None), "{ran}");
    let (code, stderr) = (&ran["result"]["exit_code"], &ran["result"]["stderr"]);
    assert_eq!((code, stderr), (&json!(3), &json!("no\n")));
    let stdout = ran["result"]["stdout"].as_str().unwrap();
    assert!(stdout.starts_with("fig /") && stdout.trim_end().ends_with("plugin"), "{stdout}");
    assert_eq!(counter.result(2), json!({ "bytes": 3 }));
    assert_eq!(counter.answer(3)["result"], json!({ "exit_code": 4 }));
    assert_eq!(counter.lines(3, "stdout"), [json!("one"), json!("three")]);
    assert_eq!(counter.lines(3, "stderr"), [json!("two")]);
    assert_eq!(counter.answer(5)["ok"], false);

    counter.say(&[
        json!({ "type": "cancel", "id": 4 }),
        json!({ "type": "read", "id": 6, "file": note }),
        json!({ "type": "stat", "id": 7, "file": note }),
        json!({ "type": "stat", "id": 8, "file": counter.file("notes/pear") }),
        json!({ "type": "read", "id": 9, "file": counter.file("notes/pear") }),
    ]);
    assert_eq!(counter.answer(4)["reason"], "cancelled");
    assert_eq!(counter.result(6), json!({ "bytes": 3, "content": "fig" }));
    let stat = counter.result(7);
    assert_eq!((&stat["kind"], &stat["size_bytes"]), (&json!("file"), &json!(3)));
    assert_eq!(counter.result(8), json!({ "exists": false }));
    assert_eq!(counter.answer(9)["reason"], "not_found");

    let copies = |id: u64, files: &[&str]| {
        let files: Vec<Value> = files.iter().map(|name| counter.file(name)).collect();
        json!({ "type": "copy", "id": id, "files": files, "directory": counter.file("notes") })
    };
    let copies = [copies(10, &["counter", "notes/fig"]), copies(11, &["counter", "no-such-fruit"])];
    counter.say(&copies);
    let done = counter.result(10);
    let arrived = [&done["files"][0]["path"], &done["files"][1]["path"]];
    let there = |name: &str| counter.file(&format!("notes/{name}"))["path"].take();
    assert_eq!(arrived, [&there("counter"), &there("fig 2")], "{done}");
    let fig = std::fs::read_to_string(counter.directory.join("notes/fig 2"));
    assert_eq!(fig.unwrap(), "fig");
    let failed = counter.answer(11);
    assert_eq!(failed["ok"], false, "{failed}");
    assert!(failed["result"]["files"].is_array() && failed["error"].is_string(), "{failed}");
}

/// The program here reads nothing while it starts a command that prints far more than a pipe holds.
#[test]
fn a_command_waits_for_a_program_that_does_not_read_its_output() {
    const LINES: u64 = 200_000;
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    let done = counter.directory.join("done");
    let script = format!("seq {LINES}; echo > '{}'; sleep 600", done.display());
    counter.say(&[json!({ "type": "spawn", "id": 1, "argv": ["/bin/sh", "-c", script] })]);
    counter.until_told("the first lines", |told| told["type"] == "lines");
    until("the command to end", || done.exists(), ());
    let lines = || counter.lines(1, "stdout");
    until("every line", || lines().len() as u64 == LINES, ());
    let expected = (1..=LINES).map(|line| json!(line.to_string()));
    assert!(lines().into_iter().eq(expected), "the lines are in their order");
}

#[test]
fn a_program_reads_a_list_that_zeno_keeps() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    // Zeno looks at a file again only while a window shows the pane.
    let _app = app(&daemon, true);
    let log = counter.directory.join("log");
    std::fs::write(&log, "fig\npear\n").unwrap();
    let reads = |id: u64| json!({ "type": "read_list", "id": id, "list": 1, "from": { "index": 0 }, "count": 9 });
    let finds = |id: u64| {
        let mut finds = reads(id);
        (finds["filter"], finds["screen"]) = (json!("PE"), json!(false));
        finds
    };
    counter.say(&[
        json!({ "type": "open_lines", "id": 1, "file": counter.file("log"), "follow": true }),
        reads(2),
        finds(5),
    ]);
    counter.result(1);
    let page = counter.result(2);
    assert_eq!(
        (&page["total"], &page["matching"], &page["from"]),
        (&json!(2), &json!(2), &json!(0))
    );
    assert!(page["items"][1].to_string().contains("pear"), "{page}");

    let found = counter.result(5);
    assert_eq!((&found["total"], &found["matching"]), (&json!(2), &json!(1)));

    let is_change = |told: &Value| told["type"] == "list_changed";
    assert!(!counter.heard().iter().any(is_change), "nothing has changed yet");
    std::fs::write(&log, "fig\npear\nplum\n").unwrap();
    assert_eq!(counter.until_told("the list to change", is_change)["id"], 1);
    counter.say(&[reads(3)]);
    assert_eq!(counter.result(3)["total"], 3);
    counter.say(&[json!({ "type": "cancel", "id": 1 }), reads(4)]);
    assert_eq!(counter.answer(4)["reason"], "invalid");
}

#[test]
fn a_program_asks_the_person_about_what_they_did() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    let mut app = app(&daemon, true);
    counter.press(Key::Enter, "");
    counter.until("pressed 1");
    let key = counter.until_told("the key", |told| told["type"] == "key")["seq"].clone();
    counter.say(&[
        json!({ "type": "confirm", "id": 1, "title": "Eat?", "during": key }),
        json!({ "type": "confirm", "id": 2, "title": "Eat?", "during": 1 }),
    ]);
    let refused = counter.answer(2);
    assert_eq!(refused["reason"], "invalid", "{refused}");
    let question = shown(&mut app);
    assert_eq!((question.title.as_str(), question.plugin.as_str()), ("Eat?", "user"));
    expect(&mut app, confirm_prompt(question.id, ""), Outcome::Done);
    assert_eq!(counter.result(1), json!({ "confirmed": true }));

    counter.say(&[json!({ "type": "input", "id": 3, "during": key, "title": "Which?" })]);
    let question = shown(&mut app);
    counter.say(&[json!({ "type": "cancel", "id": 3 })]);
    withdrawn(&mut app, question.id);
    counter.say(&[json!({ "type": "input", "id": 4, "during": key, "title": "Which?" })]);
    let question = shown(&mut app);
    close(&mut counter.control, NAME);
    withdrawn(&mut app, question.id);
}

#[test]
fn a_program_opens_a_pane_beside_its_own_calls_it_and_closes() {
    let daemon = daemon_with(&[TYPES]);
    let mut counter = Counter::made(&daemon);
    workspace::configure(&mut counter.control);
    let put = workspace_request::PutWindow { window: Some(workspace::window("window-1", &["t1"])) };
    let put = workspace::asking(workspace_request::Ask::PutWindow(put));
    expect(&mut counter.control, put, Outcome::Done);

    counter.say(&[
        json!({ "type": "open_pane", "id": 1, "pane_type": "test.counter", "split": "down" }),
        json!({ "type": "open_pane", "id": 2, "pane_type": "no.such" }),
    ]);
    let opened = counter.result(1)["pane"].as_str().unwrap().to_string();
    let shown = snapshot(&mut counter.control);
    let opens = record(&shown, &opened).r#type.as_ref().map(|opens| opens.name.as_str());
    assert_eq!(opens, Some("test.counter"));
    assert_eq!(counter.answer(2)["ok"], false);

    let calls = |id: u64, method: &str| json!({ "type": "call", "id": id, "pane": opened, "method": method, "args": { "by": 3 } });
    let mut follows = calls(5, "add");
    follows["latest"] = json!(true);
    counter.say(&[calls(3, "add"), calls(4, "fly")]);
    assert_eq!(counter.result(3), json!({ "result": 3 }));
    assert_eq!(counter.answer(4)["reason"], "no_method");
    counter.say(&[follows]);
    assert_eq!(counter.result(5), json!({}));

    counter.say(&[json!({ "type": "close" })]);
    counter.until_told_to_close("closed");
    let is_gone =
        |control: &mut Control| !snapshot(control).panes.iter().any(|pane| pane.pane == NAME);
    until("the pane to close", || is_gone(&mut counter.control), ());
}

/// The reasons that the program was given each time it was told to close.
fn told_to_close(counter: &Counter) -> Vec<String> {
    let heard = counter.heard().into_iter().filter(|told| told["type"] == "close");
    heard.map(|told| told["reason"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_program_that_is_being_replaced_cannot_close_its_pane() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    // Lines that are each refused with another error than the one before, which takes long. They are
    // read all at once, so that the type starts again among them.
    let wrong = [json!(1), json!({})];
    let mut says: Vec<_> = wrong.iter().cycle().take(6000).cloned().collect();
    says.push(json!({ "type": "close" }));
    let restarts_meanwhile = |counter: &mut Counter| {
        counter.say(&says);
        let begun = ["takes an object", "could not be read"];
        let has_begun = |shown: &str| begun.iter().any(|begun| shown.contains(begun));
        let control = &mut counter.control;
        until("the first line to be read", || has_begun(&screen_text(control, NAME)), ());
        let restart = pane_request::RestartType { pane: NAME.to_string(), start_over: false };
        let restart = pane(pane_request::Request::RestartType(restart));
        let is_restarted = control.ask(restart).answer.outcome() == Outcome::Done;
        if !is_restarted {
            // The program got to the end of its lines first, and closed the pane as it may.
            make_counter(control);
            until_text(control, NAME, "pressed 0");
        }
        is_restarted
    };
    assert!((0..20).any(|_| restarts_meanwhile(&mut counter)), "a restart comes in between");
    counter.until_told_to_close("restart");
    let last_is_open = || counter.heard().last().is_some_and(|told| told["type"] == "open");
    until("the program to run again", last_is_open, ());
    let shown = snapshot(&mut counter.control);
    assert!(shown.panes.iter().any(|pane| pane.pane == NAME), "the pane stays");
}

#[test]
fn only_a_pane_that_goes_tells_its_program_that_it_closed() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    let whole = plugin_in(&counter.directory);
    let mut broken = plugin_in(&counter.directory);
    let manifest = broken.files.last_mut().unwrap();
    *manifest = file("panes/counter.toml", "contract = [");
    for (pushes, closes) in [(vec![broken], 1), (Vec::new(), 2)] {
        pushed(&mut counter.control, pushes, &Value::Null);
        until("the program to end", || told_to_close(&counter).len() == closes, ());
        pushed(&mut counter.control, vec![whole.clone()], &Value::Null);
        let opened = || counter.heard().iter().filter(|told| told["type"] == "open").count();
        until("the program to run again", || opened() == closes + 1, ());
    }
    close(&mut counter.control, NAME);
    until("the program to end", || told_to_close(&counter).len() == 3, ());
    assert_eq!(told_to_close(&counter), ["restart", "restart", "closed"]);
}

#[test]
fn a_call_that_a_program_leaves_is_canceled_in_the_other_pane() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    workspace::configure(&mut counter.control);
    workspace::put(&mut counter.control, "window-1", &["t1"]);
    counter.say(&[
        json!({ "type": "open_pane", "id": 1, "pane_type": "user.counter", "split": "down" }),
    ]);
    let other = counter.result(1)["pane"].clone();
    let holds = |id: u64| json!({ "type": "call", "id": id, "pane": other, "method": "hold" });
    // Both panes write what they hear to one file.
    let told = |counter: &Counter, kind: &str| {
        let heard = counter.heard();
        let told = heard.iter().filter(|told| told["type"] == kind);
        told.map(|told| told["seq"].clone()).collect::<Vec<_>>()
    };
    counter.say(&[holds(2)]);
    until("the call to arrive", || told(&counter, "call").len() == 1, ());
    counter.say(&[json!({ "type": "cancel", "id": 2 })]);
    assert_eq!(counter.answer(2)["reason"], "cancelled");
    until("the cancel to arrive", || told(&counter, "cancel").len() == 1, ());

    counter.say(&[holds(3)]);
    until("the next call to arrive", || told(&counter, "call").len() == 2, ());
    close(&mut counter.control, NAME);
    until("its cancel to arrive", || told(&counter, "cancel").len() == 2, ());
}

#[test]
fn the_reads_of_a_list_end_with_it() {
    let daemon = daemon();
    let mut counter = Counter::made(&daemon);
    std::fs::write(counter.directory.join("log"), "fig\n").unwrap();
    let opens = json!({ "type": "open_lines", "id": 1, "file": counter.file("log") });
    counter.say(&[opens]);
    counter.result(1);
    let reads = |id: u64| json!({ "type": "read_list", "id": id, "list": 1, "from": { "index": 0 }, "count": 9, "screen": false });
    let mut says: Vec<Value> = (2..40).map(reads).collect();
    says.push(json!({ "type": "cancel", "id": 1 }));
    counter.say(&says);
    for id in 2..40 {
        let answer = counter.answer(id);
        assert!(answer["ok"] == true || answer["reason"] == "cancelled", "{answer}");
    }
}

#[test]
fn the_items_of_a_program_s_lists_take_what_the_settings_allow() {
    let daemon = daemon();
    let mut counter = Counter::made_with(&daemon, &json!({ "pane_limits": { "lists_mib": 1 } }));
    let row = json!({ "spans": [{ "text": "x".repeat(3 * 1024 * 1024 / 2) }] });
    counter.say(&[json!({
        "type": "update", "handled": 1,
        "pieces": [{ "type": "list", "id": "fruit", "source": "s" }],
        "items": [{ "source": "s", "set": [{ "key": "fig", "row": row }] }],
    })]);
    counter.until("lists would hold 2 MiB");
}

/// Adds to a field of a shell, which is its pane's title, and draws rows when it is told to.
const ADDER: &str = r#"
field() { printf '%s' "$line" | sed "s/.*\"$1\":\([0-9]*\).*/\1/"; }
update() {
    printf '{"type": "update", "handled": %s, "fields": {"sum": %s}, "title": "sum %s"%s}\n' \
        "$seq" "$sum" "$sum" "$1"
}
while IFS= read -r line; do
    seq=$(field seq)
    case $line in
    *'"type":"open"'*)
        sum=$(field sum); update ;;
    *'"name":"more"'*) sum=$((sum + 1)); update ;;
    *'"name":"draw"'*) update ', "pieces": []' ;;
    *'"name":"crash"'*) exit 3 ;;
    *'"type":"call"'*) sum=$((sum + $(field by))); update ', "answers": [{"call": '$seq', "result": null}]' ;;
    esac
done
"#;

#[test]
fn a_program_adds_keys_fields_and_methods_to_a_shell() {
    let daemon = daemon();
    let directory = plugin_directory(&daemon);
    write_script(&directory.join("adder"), ADDER);
    let mut plugin = init_lua("");
    let declares = "contract = '0.1'\ncontent = 'shell'\ncommand = ['./adder']\n\
        run = 'echo first line'\n\
        fields.sum = { type = 'int', default = 0 }\nmethods.add = { args = { by = 'int' } }\n\
        keys = { 'cmd+j' = 'more', 'cmd+k' = 'draw', 'cmd+l' = 'crash' }\n";
    plugin.files.push(file("panes/adder.toml", declares));
    plugin.directory = directory.display().to_string();
    let mut control = daemon.connect();
    pushed(&mut control, vec![plugin], &Value::Null);
    let first = create_request(Create {
        r#type: Some("user.adder".into()),
        ..create("first", in_new_tab("t0"))
    });
    until(
        "a pane of the type",
        || control.ask(first.clone()).answer.outcome() == Outcome::Done,
        (),
    );

    let mut pane = Listening::of_type(&daemon, "user.adder", &json!({}));
    let until_titled = |pane: &mut Listening, title: &str| {
        let last = RefCell::new(String::new());
        let is_titled = || {
            let snapshot = snapshot(&mut pane.control);
            let record = record(&snapshot, "keys");
            last.replace(format!("{:?} {:?}", record.type_title, record.type_notice));
            record.type_title == title
        };
        let what = format!("the pane to have the title {title}");
        until(&what, is_titled, || last.borrow().clone());
    };
    until_titled(&mut pane, "sum 0");
    until_text(&mut pane.control, "first", "first line");
    assert_eq!(keys_of(&mut pane.control), ["cmd+j", "cmd+k", "cmd+l"]);
    pane.take("cmd+j");
    until_titled(&mut pane, "sum 1");
    let asked = call("keys", "add", &json!({ "by": 10 }), "o1", 20_000);
    assert_eq!(called(&mut daemon.api(), asked).0, zeno_api::Outcome::Done);
    until_titled(&mut pane, "sum 11");

    pane.take("cmd+k");
    let wrong = || {
        let notice = record(&snapshot(&mut pane.control), "keys").type_notice.clone();
        notice.is_some_and(|said| !said.fault && said.text.contains("the pane is a shell"))
    };
    until("the header to say what is wrong", wrong, ());
    pane.press('a', proto::KeyAction::Press);
    pane.until_heard(b"a");
    pane.take("cmd+l");
    pane.until_says("./adder ended with exit status 3. It starts again in 1 s", true);
    until_says(&mut pane.control, None);
    pane.take("cmd+j");
    until_titled(&mut pane, "sum 12");
}

/// Reads nothing after `open` until `$1/go` is there. Its title is `again` once `cmd+k` has come.
const STALLED: &str = r#"
say() {
    seq=$(printf '%s' "$line" | sed 's/.*"seq":\([0-9]*\).*/\1/')
    printf '{"type": "update", "handled": %s, "title": "%s"}\n' "$seq" "$1"
}
IFS= read -r line
say stalled
until [ -e "$1/go" ]; do sleep 0.05; done
while IFS= read -r line; do
    case $line in *'"chord":"cmd+k"'*) say again ;; esac
done
"#;

#[test]
fn a_shell_says_when_its_program_cannot_follow_a_held_key() {
    let daemon = daemon();
    let directory = plugin_directory(&daemon);
    write_script(&directory.join("stalled"), STALLED);
    let mut plugin = init_lua("");
    let command = json!(["./stalled", directory]);
    let declares = format!(
        "contract = '0.1'\ncontent = 'shell'\ncommand = {command}\n\
         keys = {{ 'cmd+j' = 'more', 'cmd+k' = 'again' }}\n"
    );
    plugin.files.push(file("panes/stalled.toml", &declares));
    plugin.directory = directory.display().to_string();
    let mut control = daemon.connect();
    pushed(&mut control, vec![plugin], &Value::Null);
    make_of_type(&mut control, "first", "user.stalled");
    let mut pane = Listening::of_type(&daemon, "user.stalled", &json!({}));
    until_called(&mut pane, "stalled");
    // Those that the program's pipe has room for count as read.
    for _ in 0..5_000 {
        pane.take("cmd+j");
    }
    pane.until_says(BEHIND, false);
    std::fs::write(directory.join("go"), "").unwrap();
    until_says(&mut pane.control, None);
    pane.take("cmd+k");
    until_called(&mut pane, "again");
}

#[test]
fn a_program_that_is_not_on_the_path_says_on_which_machine() {
    let daemon = daemon();
    let mut plugin = init_lua("");
    let least = "contract = '0.1'\ncontent = 'rows'\ncommand = ['no-such-fruit']\n";
    plugin.files.push(file("panes/counter.toml", least));
    let mut control = daemon.connect();
    pushed(&mut control, vec![plugin], &Value::Null);
    make_counter(&mut control);
    let machine = daemon.api().welcome().machine.clone().unwrap().name;
    until_text(&mut control, NAME, &format!("On {machine}: could not start `no-such-fruit`"));
}
