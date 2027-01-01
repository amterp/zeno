//! Pane types whose code is a program (`docs/cli/pane-programs.md`): what starts it, what it hears
//! and what ends it. The messages themselves are tested in `zeno-pane-program`.

use std::path::{Path, PathBuf};

use proto::Outcome;
use proto::input_event::{self, Input as Event};
use proto::pane_request::Create;
use proto::session_request::PushedPlugin;
use serde_json::{Value, json};
use zeno_core::input::Key;
use zeno_harness::{Input, write_script};

use crate::pane_calls::{call, called};
use crate::pane_types::{restart_type, taken_over_with};
use crate::plugins::logged_by;
use crate::pushed_plugins::{file, init_lua, pushed};
use crate::reopen::close;
use crate::support::*;

/// Counts in a field how often Return was pressed, and writes what it hears to `$1/heard`. `x` has
/// it exit and `s` has it stop reading. The pid of a child that it starts is in `$1/child`.
const COUNTER: &str = r#"
dir=$1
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
    *'"type":"call"'*) show ', "answers": [{"call": '$seq', "result": '$count'}]' ;;
    esac
done
"#;

const DECLARES: &str = "contract = '0.1'\ncontent = 'rows'\n\
    fields.count = { type = 'int', default = 0 }\n\
    methods.count = { args = { note = { type = 'string', optional = true } } }\n\
    keys = { enter = 'press', x = 'crash', s = 'stall' }\n";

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
        let directory = plugin_directory(daemon);
        write_script(&directory.join("counter"), COUNTER);
        let mut control = daemon.connect();
        pushed(&mut control, vec![plugin_in(&directory)], &Value::Null);
        make_counter(&mut control);
        until_text(&mut control, NAME, "pressed 0");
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
    let mut client = daemon.api();
    // Together more than a pipe holds.
    let note = json!({ "note": "fruit".repeat(6_000) });
    for operation in ["o1", "o2", "o3", "o4", "o5"] {
        client.send(on_pane(call(NAME, "count", &note, operation, 0)));
    }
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
