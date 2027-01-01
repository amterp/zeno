//! Pane types written in Lua, in a plugin a client pushes (`docs/pane-types.md`, section 4).

use proto::Outcome;
use proto::input_event::{self, Input as Event};
use proto::pane_request::Create;
use proto::session_request::PushedPlugin;
use serde_json::Value;
use zeno_core::input::Key;
use zeno_harness::Input;
use zeno_harness::requests::machine_link;

use crate::api_linked::{LogsOnFailure, identity, until_machine};
use crate::carried_intents::signal;
use crate::machine_links::{Ssh, set};
use crate::pane_calls::{call, called, known};
use crate::pane_types::{Listening, keys_of, until_says};
use crate::persistence::record;
use crate::plugin_isolation::HeldFile;
use crate::plugins::{logged_by, plugin_log};
use crate::pushed_plugins::{
    answer_to, before_it_reads_the_code, file, init_lua, pushed, set_plugins,
};
use crate::reopen::{close, reopened};
use crate::support::*;
use crate::workspace::{a_window_with_two_tiles, eval, put, workstation};

/// The user plugin with `types`, each by its file's name in `panes/`.
pub(crate) fn with_types(types: &[(&str, &str)]) -> Vec<PushedPlugin> {
    let mut plugin = init_lua("");
    let files = types.iter().map(|(name, text)| file(&format!("panes/{name}.lua"), text));
    plugin.files.extend(files);
    vec![plugin]
}

fn of_type(pane: &str, r#type: &str) -> Create {
    Create { r#type: Some(r#type.to_string()), ..create(pane, in_new_tab(&format!("t-{pane}"))) }
}

/// Makes a pane once its type is there: a daemon reads the types of what it was just sent after it
/// has answered.
pub(crate) fn make_of_type(control: &mut Control, pane: &str, r#type: &str) {
    let what = format!("a pane of the type {type}");
    let made =
        || control.ask(create_request(of_type(pane, r#type))).answer.outcome() == Outcome::Done;
    until(&what, made, ());
}

fn refused_until(control: &mut Control, r#type: &str, saying: &str) {
    let what = format!("{type} to be refused, saying {saying}");
    let refused = || {
        let answer = control.ask(create_request(of_type("none", r#type))).answer;
        answer.outcome() != Outcome::Done && answer.reason.contains(saying)
    };
    until(&what, refused, ());
}

#[test]
fn a_type_in_a_plugin_makes_a_shell_of_that_type() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(
        &mut control,
        with_types(&[("plain", "return { content = 'shell' }"), ("broken", "return {")]),
        &Value::Null,
    );
    make_of_type(&mut control, "p1", "user.plain");
    let snapshot = snapshot(&mut control);
    let pane = record(&snapshot, "p1");
    let named = pane.r#type.clone().unwrap();
    assert_eq!((named.name.as_str(), named.source.as_str()), ("user.plain", "user"));
    assert!(matches!(pane.kind, Some(proto::pane::Kind::Terminal(_))), "{pane:?}");
    daemon.type_into("p1", "echo it-is-a-$((40 + 2))-shell");
    until_text(&mut control, "p1", "it-is-a-42-shell");

    refused_until(&mut control, "user.broken", "panes/broken.lua:1:");
    refused_until(&mut control, "user.gone", "no pane type");
    pushed(&mut control, vec![init_lua("nope(")], &Value::Null);
    refused_until(&mut control, "user.plain", "no pane type");
}

/// A type that counts how often its key was pressed, and calls its pane by that.
fn counter(says: &str) -> String {
    format!(
        "return {{ content = 'shell', fields = {{ count = {{ type = 'int', default = 0 }} }},
           title = function(view) return '{says} ' .. view.fields.count end,
           keys = {{
             ['cmd+j'] = function(view) view.fields.count = view.fields.count + 1 end,
             ['cmd+k'] = function(view) view.fields.count = 0 error('Broken in the key.', 0) end,
             ['cmd+l'] = function(view) view:fail('Not logged in.') end,
           }} }}"
    )
}

pub(crate) fn until_called(pane: &mut Listening, title: &str) {
    let called = || record(&snapshot(&mut pane.control), "keys").type_title == title;
    until(&format!("the pane to be called {title}"), called, ());
}

#[test]
fn a_close_that_replaced_code_asked_for_by_the_id_of_its_pane_is_refused() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let leaves = "return { content = 'shell',
       fields = { starts = { type = 'int', default = 0 } },
       open = function(view) view.fields.starts = view.fields.starts + 1 end,
       title = function(view) return 'start ' .. view.fields.starts end,
       keys = {
         ['cmd+j'] = function(view)
           zeno.pane.restart_type(view.pane)
           zeno.pane(view.pane):close()
         end,
         ['cmd+k'] = function(view) zeno.pane.rename(view.pane, 'later') end,
       } }";
    pushed(&mut control, with_types(&[("leaves", leaves)]), &Value::Null);
    make_of_type(&mut control, "first", "user.leaves");
    let mut pane = Listening::of_type(&daemon, "user.leaves", &serde_json::json!({}));
    until_called(&mut pane, "start 1");
    pane.take("cmd+j");
    until_called(&mut pane, "start 2");
    // A plugin's requests are carried out in order, so the close has had its turn once this has.
    pane.take("cmd+k");
    let is_renamed =
        || record(&snapshot(&mut pane.control), "keys").name.as_deref() == Some("later");
    until("the pane to have its new name", is_renamed, ());
}

/// What the header of a shell says while its type has too much to do.
pub(crate) const BEHIND: &str = "The type of this pane is behind. Its keys and the files you drop \
                                 are ignored until it catches up.";

#[test]
fn a_shell_says_when_the_lua_of_its_type_cannot_follow_a_held_key() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let slow = "return { content = 'shell',
       keys = {
         ['cmd+j'] = function() for _ = 1, 200000 do end end,
         ['cmd+k'] = function(view) view.scratch.title = 'again' end,
       },
       title = function(view) return view.scratch.title or 'slow' end }";
    pushed(&mut control, with_types(&[("slow", slow)]), &Value::Null);
    make_of_type(&mut control, "first", "user.slow");
    let mut pane = Listening::of_type(&daemon, "user.slow", &serde_json::json!({}));
    until_called(&mut pane, "slow");
    for _ in 0..3_000 {
        pane.take("cmd+j");
    }
    pane.until_says(BEHIND, false);
    until_says(&mut pane.control, None);
    pane.take("cmd+k");
    until_called(&mut pane, "again");
}

#[test]
fn a_client_is_told_which_kind_of_refusal_a_new_pane_got() {
    use api::Refusal;

    let (daemon, mut control) = a_window_with_two_tiles();
    let text = "return { content = 'shell', args = { depth = { type = 'int', default = 1 } },
        keys = { ['cmd+j'] = function() end } }";
    let most_one = serde_json::json!({ "pane_limits": { "max_panes": 1 } });
    pushed(&mut control, with_types(&[("one", text), ("broken", "return {")]), &most_one);
    make_of_type(&mut control, "first", "user.one");

    let mut client = daemon.api();
    for (operation, r#type, args_json, refusal, saying) in [
        ("wrong", "user.one", r#"{ "depth": "deep" }"#, Refusal::Invalid, "`depth`"),
        ("unknown-arg", "user.one", r#"{ "height": 1 }"#, Refusal::Invalid, "`height`"),
        ("no-object", "user.one", "[1]", Refusal::Invalid, "not a JSON object"),
        ("canvas", "canvas", "", Refusal::Invalid, "zeno canvas open"),
        ("no-type", "user.none", "", Refusal::NotFound, "user.none"),
        ("broken", "user.broken", "", Refusal::Unspecified, "panes/broken.lua:1:"),
        ("full", "user.one", "", Refusal::Limit, "`max_typed_panes`"),
    ] {
        let asked = |operation: String| api::NewPane {
            operation,
            r#type: Some(r#type.into()),
            args_json: args_json.into(),
            ..Default::default()
        };
        let beside = Some("pane-of-one".to_string());
        let split = Some("right".to_string());
        for asked in [
            asked(operation.to_string()),
            api::NewPane { beside, split, ..asked(format!("{operation}-split")) },
        ] {
            let operation = asked.operation.clone();
            let answer = client.ask(new_pane(asked));
            assert_eq!(answer.outcome(), api::Outcome::Refused, "{operation}: {:?}", answer.answer);
            assert_eq!(answer.refusal(), refusal, "{operation}: {:?}", answer.answer);
            assert!(answer.answer.reason.contains(saying), "{operation}: {:?}", answer.answer);
        }
    }
}

#[test]
fn lua_is_told_why_a_new_pane_of_a_type_was_refused() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    let text = "return { content = 'shell', keys = { ['cmd+j'] = function() end } }";
    let most_one = serde_json::json!({ "pane_limits": { "max_panes": 1 } });
    pushed(&mut control, with_types(&[("one", text), ("broken", "return {")]), &most_one);
    make_of_type(&mut control, "first", "user.one");
    for (asked, reason) in [
        ("type = 'user.one', args = { height = 1 }", "invalid"),
        ("type = 'user.none'", "no_type"),
        ("type = 'user.broken'", "cannot"),
        ("type = 'user.one'", "limit"),
    ] {
        for placed in ["", "split = 'right', beside = 'pane-of-one',"] {
            let ended = eval(
                &mut control,
                &format!(
                    "local r = zeno.pane.new({{ {asked}, {placed} await = true,
                                                operation = [[{asked} {placed}]] }})
                     return {{ outcome = r.outcome, reason = r.reason }}"
                ),
            );
            let refused = serde_json::json!({ "outcome": "refused", "reason": reason });
            assert_eq!(ended, refused, "{asked} {placed}");
        }
    }
}

#[test]
fn a_shell_runs_the_lua_of_its_type_and_outlives_its_mistakes() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("counter", &counter("pressed"))]), &Value::Null);
    make_of_type(&mut control, "first", "user.counter");
    let mut pane = Listening::of_type(&daemon, "user.counter", &serde_json::json!({}));
    until_called(&mut pane, "pressed 0");
    pane.take("cmd+j");
    pane.take("cmd+j");
    until_called(&mut pane, "pressed 2");

    pane.take("cmd+k");
    pane.until_says("Broken in the key.", false);
    pane.take("cmd+l");
    pane.until_says("Not logged in.", false);
    pane.take("cmd+j");
    until_says(&mut pane.control, None);
    until_called(&mut pane, "pressed 3");

    pushed(&mut control, with_types(&[("counter", "return {")]), &Value::Null);
    let broken = || {
        let notice = record(&snapshot(&mut pane.control), "keys").type_notice.clone();
        notice.is_some_and(|said| said.fault && said.text.contains("panes/counter.lua:1:"))
    };
    until("the pane to say where its file is wrong", broken, ());
    assert_eq!(keys_of(&mut pane.control), ["cmd+j", "cmd+k", "cmd+l"]);
    pane.take("cmd+j");

    pushed(&mut control, with_types(&[("counter", &counter("counted"))]), &Value::Null);
    until_called(&mut pane, "counted 3");
    until_says(&mut pane.control, None);
    pane.take("cmd+j");
    until_called(&mut pane, "counted 4");

    pane.press('b', proto::KeyAction::Press);
    pane.until_heard(b"b");

    let untitled = "return { content = 'shell' }";
    pushed(&mut control, with_types(&[("counter", untitled)]), &Value::Null);
    until_called(&mut pane, "");
}

#[test]
fn the_program_in_a_shell_and_its_type_each_have_a_title() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("counter", &counter("pressed"))]), &Value::Null);
    make_of_type(&mut control, "p1", "user.counter");
    let titles = |control: &mut Control| {
        let snapshot = snapshot(control);
        let record = record(&snapshot, "p1");
        (record.title.clone(), record.type_title.clone())
    };
    daemon.type_into("p1", "printf '\\033]2;%s\\007' the-program; cat");
    until(
        "both titles",
        || titles(&mut control) == ("the-program".to_string(), "pressed 0".to_string()),
        || format!("{:?}", titles(&mut daemon.connect())),
    );
}

/// Presses a key in a pane that holds rows.
pub(crate) fn press_in_rows(input: &mut Input, pane: &str, key: Key, text: &str) {
    let key = input_event::Key {
        action: proto::KeyAction::Press.into(),
        key: zeno_vt::key_code(key),
        text: text.to_string(),
        unshifted_codepoint: text.chars().next().map_or(0, u32::from),
        ..input_event::Key::default()
    };
    input.send(pane, Event::Key(key));
}

#[test]
fn a_pane_of_rows_shows_what_its_type_draws() {
    let text = "local ui = require('zeno.ui')
        return { content = 'rows',
          args = { dir = 'file' },
          fields = {
            dir = { type = 'file' },
            selected = { type = 'file', optional = true },
            opened = { type = 'list', of = 'string', default = {} },
          },
          open = function(view, args)
            view.fields.dir = view.fields.dir or args.dir
            view.scratch.files = zeno.fs.open_list(view.fields.dir)
            view.scratch.opened = zeno.list({ key = 'name' })
          end,
          title = function(view) return #view.fields.opened .. ' opened' end,
          draw = function(view) return {
            ui.line({ { 'VERSION' } }),
            ui.list({ id = 'files', source = view.scratch.files, selected = 'selected', height = 4,
              row = function(file) return { { file.name, bold = file.directory } } end }),
            ui.list({ id = 'opened', source = view.scratch.opened, empty = 'none opened',
              row = function(item) return { { 'opened ' .. item.name } } end }),
          } end,
          keys = {
            enter = function(view)
              local file = view.scratch.files:get(view.fields.selected)
              view.scratch.opened:append({ { name = file.name } })
              local opened = { file.name }
              for _, name in ipairs(view.fields.opened) do opened[#opened + 1] = name end
              view.fields.opened = opened
            end,
          } }";
    let daemon = daemon();
    let mut control = daemon.connect();
    let typed = |version: &str| with_types(&[("pick", &text.replace("VERSION", version))]);
    pushed(&mut control, typed("first"), &Value::Null);
    let directory = daemon.root().join("picked");
    std::fs::create_dir_all(directory.join("src")).unwrap();
    std::fs::write(directory.join("notes.md"), "").unwrap();
    let dir = serde_json::json!({ "daemon": identity(&daemon), "machine": "", "path": directory });
    let args_json = serde_json::json!({ "dir": dir }).to_string();
    let open = || {
        let asked = Create { args_json: args_json.clone(), ..of_type("rows", "user.pick") };
        control.ask(create_request(asked)).answer.outcome() == Outcome::Done
    };
    until("the pane to be made", open, ());
    until_text(&mut control, "rows", "first\nsrc\nnotes.md\n");

    // On one connection, so that they arrive in this order.
    let mut input = Input::connect(daemon.socket_path());
    press_in_rows(&mut input, "rows", Key::KeyJ, "j");
    press_in_rows(&mut input, "rows", Key::Enter, "");
    until_text(&mut control, "rows", "opened notes.md");
    press_in_rows(&mut input, "rows", Key::Enter, "");
    until_text(&mut control, "rows", "source:append: two items have the key");

    pushed(&mut control, typed("second"), &Value::Null);
    until_text(&mut control, "rows", "second\nsrc\nnotes.md\n");
    press_in_rows(&mut input, "rows", Key::Enter, "");
    until_text(&mut control, "rows", "opened notes.md");
    assert_eq!(record(&snapshot(&mut control), "rows").type_title, "2 opened");
}

/// Keeps in its title what its keys read of another pane, and what they were refused.
const READS: &str = "
    local function note(view, text) view.fields.log = view.fields.log .. text .. ';' end
    local function reads(view, name, call, ...)
      local ok, held = pcall(zeno.pane[call], view.scratch.pane, ...)
      local waits = not ok and held:find('zeno.pane.' .. call .. ' waits', 1, true)
      note(view, name .. ' ' .. (waits and 'waits' or ok and held and 'read' or tostring(held)))
    end
    return {
      content = 'shell',
      args = { pane = { type = 'string' } },
      fields = { log = { type = 'string', default = '' } },
      open = function(view, args) view.scratch.pane = args.pane end,
      title = function(view) return view.fields.log end,
      keys = {
        ['cmd+j'] = function(view)
          reads(view, 'type', 'describe')
          reads(view, 'fields', 'get')
          reads(view, 'given', 'items', 'given')
          reads(view, 'files', 'items', 'files')
        end,
        ['cmd+k'] = function(view)
          view:task('read', function()
            note(view, zeno.pane.get(view.scratch.pane) and 'read' or 'not read')
          end)
        end,
        ['cmd+l'] = function(view) note(view, 'key') end,
      } }";

const TWO_LISTS: &str = "
    local ui = require('zeno.ui')
    return {
      content = 'rows',
      open = function(view)
        view.scratch.given = zeno.list()
        view.scratch.given:set({ { text = 'one' } })
        view.scratch.files = zeno.fs.open_list(zeno.fs.file('~'))
      end,
      draw = function(view) return {
        ui.list({ id = 'given', source = view.scratch.given, height = 1,
          row = function(item) return { { item.text } } end }),
        ui.list({ id = 'files', source = view.scratch.files,
          row = function(file) return { { file.name } } end }),
      } end }";

fn reading(daemon: &Daemon, pane: &str) -> Listening {
    let args = serde_json::json!({ "pane": pane });
    let args_json = args.to_string();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("reads", READS), ("lists", TWO_LISTS)]), &Value::Null);
    let made = || {
        let first = Create { args_json: args_json.clone(), ..of_type("first", "user.reads") };
        control.ask(create_request(first)).answer.outcome() == Outcome::Done
    };
    until("a pane that reads", made, ());
    Listening::of_type(daemon, "user.reads", &args)
}

#[test]
fn a_key_reads_what_this_daemon_holds_and_may_not_wait_for_a_list_of_files() {
    let daemon = daemon();
    let mut pane = reading(&daemon, "lists");
    make_of_type(&mut pane.control, "lists", "user.lists");
    until_text(&mut pane.control, "lists", "one\n");
    pane.take("cmd+j");
    until_called(&mut pane, "type read;fields read;given read;files waits;");
}

#[test]
fn a_read_of_a_pane_on_another_machine_holds_up_no_key() {
    let (near, far) = (daemon(), daemon());
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    until_machine(&[&near, &far], &mut client, &identity(&far), api::SourceState::Current);
    make(&mut far.connect(), create("there", in_new_tab("t2")));
    known(&mut near.api(), "there");

    let mut pane = reading(&near, "there");
    pane.take("cmd+j");
    let refused = "type waits;fields waits;given waits;files waits;";
    until_called(&mut pane, refused);

    signal(&far, "-STOP");
    pane.take("cmd+k");
    pane.take("cmd+l");
    until_called(&mut pane, &format!("{refused}key;"));
    signal(&far, "-CONT");
    until_called(&mut pane, &format!("{refused}key;read;"));
}

#[test]
fn a_program_s_lines_all_reach_the_list_it_prints_into() {
    let text = "local ui = require('zeno.ui')
        return { content = 'rows',
          fields = {
            said = { type = 'string', default = '' },
            follow = { type = 'bool', default = true },
          },
          open = function(view)
            view.scratch.lines = zeno.list({ text = 'text' })
            assert(zeno.spawn({ 'seq', '1', '200000' }, { into = view.scratch.lines,
              on_exit = function(exit)
                view.fields.said = 'ended ' .. tostring(exit.exit_code)
              end }))
          end,
          title = function(view) return view.fields.said end,
          draw = function(view) return {
            ui.line({ { view.fields.said } }),
            ui.list({ id = 'lines', source = view.scratch.lines, follow = 'follow',
              row = function(line) return { { 'line ' .. line.text } } end }),
          } end,
          keys = {
            x = function(view)
              local found = view.scratch.lines:items(200000, 2)
              view.fields.said = 'the last of ' .. #found .. ' is ' .. found[#found].text
            end,
          } }";
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("run", text)]), &Value::Null);
    let open = || {
        let asked = of_type("rows", "user.run");
        control.ask(create_request(asked)).answer.outcome() == Outcome::Done
    };
    until("the pane to be made", open, ());
    until_text(&mut control, "rows", "ended 0");
    until_text(&mut control, "rows", "line 199999\nline 200000");
    let mut input = Input::connect(daemon.socket_path());
    press_in_rows(&mut input, "rows", Key::KeyX, "x");
    until_text(&mut control, "rows", "the last of 1 is 200000");
}

/// It is the new code's to do, and not the copy's that makes way.
#[test]
fn a_types_key_pressed_while_its_plugin_loads_again_is_told_once() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("counter", &counter("pressed"))]), &Value::Null);
    make_of_type(&mut control, "first", "user.counter");
    let mut pane = Listening::of_type(&daemon, "user.counter", &serde_json::json!({}));
    until_called(&mut pane, "pressed 0");

    let disk = HeldFile::new(&daemon, "slow");
    let mut slow = init_lua("zeno.fs.read('~/slow')");
    slow.files.push(file("panes/counter.lua", &counter("counted")));
    let asked = control.send(set_plugins(vec![slow], &Value::Null));
    disk.until_read();
    pane.take("cmd+j");
    disk.release();
    assert_eq!(answer_to(&mut control, asked).outcome(), Outcome::Done);
    until_called(&mut pane, "counted 1");
    pane.take("cmd+j");
    until_called(&mut pane, "counted 2");
}

/// The daemon that took over has not read the plugins yet when the key comes.
#[test]
fn a_types_key_pressed_after_a_handoff_waits_for_the_plugins() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("counter", &counter("pressed"))]), &Value::Null);
    make_of_type(&mut control, "first", "user.counter");
    let mut pane = Listening::of_type(&daemon, "user.counter", &serde_json::json!({}));
    until_called(&mut pane, "pressed 0");

    let hold = before_it_reads_the_code(&mut daemon, |daemon| {
        let replaced = daemon.replace(None);
        assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");
    });
    pane.reconnect(&daemon);
    pane.take("cmd+j");
    pane.press('a', proto::KeyAction::Press);
    pane.until_heard(b"a");
    assert_eq!(record(&snapshot(&mut pane.control), "keys").type_title, "pressed 0");
    std::fs::remove_file(&hold).unwrap();
    until_called(&mut pane, "pressed 1");
    pane.take("cmd+j");
    until_called(&mut pane, "pressed 2");
}

#[test]
fn a_reopened_shell_keeps_its_title_when_its_type_is_gone() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("counter", &counter("pressed"))]), &Value::Null);
    make_of_type(&mut control, "p1", "user.counter");
    let title = |control: &mut Control| record(&snapshot(control), "p1").type_title.clone();
    until("the pane to have its title", || title(&mut control) == "pressed 0", ());

    close(&mut control, "p1");
    pushed(&mut control, vec![init_lua("")], &Value::Null);
    refused_until(&mut control, "user.counter", "no pane type");
    reopened(&mut control, "p1", "t2");
    assert_eq!(title(&mut control), "pressed 0");
}

/// It has the source of a type that Zeno's own code is, and is not one.
#[test]
fn a_type_of_a_plugin_that_zeno_ships_runs_its_code() {
    let manifest = "name = \"shipped\"\nversion = \"1.0.0\"\napi = \"0.14\"\n";
    let counter = counter("pressed");
    let files: &[(&str, &str)] =
        &[("plugin.toml", manifest), ("init.lua", ""), ("panes/counter.lua", &counter)];
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    let daemon = Daemon::start_with_plugins(binary, &[("shipped", files)]);
    make_of_type(&mut daemon.connect(), "first", "shipped.counter");
    let mut pane = Listening::of_type(&daemon, "shipped.counter", &serde_json::json!({}));
    let named = record(&snapshot(&mut pane.control), "keys").r#type.clone().unwrap();
    assert_eq!((named.name.as_str(), named.source.as_str()), ("shipped.counter", "builtin"));
    until_called(&mut pane, "pressed 0");
}

#[test]
fn a_type_opens_a_pane_beside_its_own_and_knows_its_id_at_once() {
    let text = "return { content = 'shell',
        fields = { viewer = { type = 'pane', optional = true } },
        title = function(view)
          local viewer = view.fields.viewer and zeno.pane(view.fields.viewer)
          return (view.fields.viewer or 'none') .. (viewer and ' known' or ' unknown')
        end,
        keys = { ['cmd+j'] = function(view)
          view.fields.viewer = view:open_pane{ type = 'user.opener', split = 'down', ratio = 0.25 }
        end } }";
    let daemon = workstation();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("opener", text)]), &Value::Null);
    make_of_type(&mut control, "first", "user.opener");
    let mut pane = Listening::of_type(&daemon, "user.opener", &serde_json::json!({}));
    put(&mut control, "window-1", &["t1"]);
    until_called(&mut pane, "none unknown");

    pane.take("cmd+j");
    let opened = || {
        let title = record(&snapshot(&mut pane.control), "keys").type_title.clone();
        title.strip_suffix(" known").map(str::to_string)
    };
    let id = until_some("the pane to name the one it opened", opened);
    let there = || snapshot(&mut control).panes.iter().any(|pane| pane.pane == id);
    until("the pane it opened to be there", there, ());
    let snapshot = snapshot(&mut control);
    let made = record(&snapshot, &id).r#type.clone().map(|named| named.name);
    assert_eq!(made.as_deref(), Some("user.opener"));
    assert_eq!(tab_shape(&mut control, "t1"), format!("[keys/{id} 0.25]"));
}

/// Each waits for the other's method to end, so the second call back is refused.
#[test]
fn two_panes_whose_methods_call_each_other_are_stopped() {
    let text = "return { content = 'shell',
        fields = { said = { type = 'string', default = 'nothing' } },
        title = function(view) return view.fields.said end,
        methods = {
          begin = { args = { other = 'string' }, run = function(view, args)
            local called = zeno.pane.call(args.other, 'back', { to = view.pane },
              { await = true })
            view.fields.said = called.outcome .. ' ' .. called.result.said
          end },
          back = { args = { to = 'string' }, run = function(view, args)
            local called = zeno.pane.call(args.to, 'begin', { other = view.pane },
              { await = true })
            return { said = called.outcome .. ' ' .. called.reason .. ' from ' .. view.caller }
          end },
        } }";
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("caller", text)]), &Value::Null);
    make_of_type(&mut control, "p1", "user.caller");
    make_of_type(&mut control, "p2", "user.caller");
    let args = serde_json::json!({ "other": "p2" });
    let asked = call("p1", "begin", &args, "begin", 0);
    daemon.api().ask(on_pane(asked));
    let mut stopped = || record(&snapshot(&mut control), "p1").type_title.clone();
    until("the call back to be refused", || stopped() == "done refused call_loop from p1", ());
}

/// A type works in a directory of whichever machine it is on: it writes and reads a file there,
/// and runs programs there with that machine's environment.
#[test]
fn a_load_works_on_the_files_of_another_machine_as_on_its_own() {
    let text = "return { content = 'shell',
        args = { dir = { type = 'file', optional = true } },
        fields = { dir = { type = 'file' }, said = { type = 'string', default = 'nothing' } },
        open = function(view, args) if args.dir then view.fields.dir = args.dir end end,
        title = function(view) return view.fields.said end,
        keys = { ['cmd+j'] = function(view) view:load('work', function()
          local dir = view.fields.dir
          local note = { daemon = dir.daemon, path = dir.path .. '/note' }
          local wrote = zeno.fs.write(note, 'a note')
          if not wrote.ok then view:fail(wrote.error or wrote.reason) end
          local read = zeno.fs.read(note)
          local ran = zeno.exec({ 'sh', '-c', 'cat note; printf %s \" $WHERE\"' }, { cwd = dir })
          local failed = zeno.exec({ 'sh', '-c', 'echo no such thing >&2; exit 3' }, { cwd = dir })
          view.fields.said = ('%s, %s, %s'):format(read.content, ran.stdout, failed.error)
          zeno.spawn({ 'sh', '-c', 'echo \"$WHERE streams\"' }, { cwd = dir,
            on_lines = function(batch)
              view.fields.said = view.fields.said .. ', ' .. batch.lines[1]
            end,
            on_exit = function(ended)
              view.fields.said = view.fields.said .. ', ' .. tostring(ended.exit_code)
            end })
        end) end } }";
    let ssh = Ssh::start_between(&[("WHERE", "near")], &[("WHERE", "far")]);
    let _logs = LogsOnFailure(&[&ssh.near, &ssh.far]);
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");
    pushed(&mut control, with_types(&[("work", text)]), &Value::Null);

    for (daemon, name) in [(&ssh.near, "near"), (&ssh.far, "far")] {
        let directory = ssh.far.root().join(name);
        std::fs::create_dir(&directory).unwrap();
        let args = serde_json::json!({
            "dir": { "daemon": identity(daemon), "machine": name, "path": directory },
        });
        let open = || {
            let asked = Create { args_json: args.to_string(), ..of_type(name, "user.work") };
            control.ask(create_request(asked)).answer.outcome() == Outcome::Done
        };
        until("the pane to be made", open, ());
        Input::connect(ssh.near.socket_path())
            .send(name, Event::TypeKey(input_event::TypeKey { chord: "cmd+j".to_string() }));
        let expected = format!("a note, a note {name}, no such thing, {name} streams, 0");
        let worked = || record(&snapshot(&mut control), name).type_title == expected;
        until(&format!("the work on the {name} machine"), worked, ());
    }
}

#[test]
fn the_run_of_a_type_is_the_first_command_of_its_shell() {
    let made = "return { content = 'shell', args = { sum = 'string' }, run = function(args)
        if args.sum == '' then error('Give a sum.', 0) end
        return 'echo came-to-$((' .. args.sum .. '))'
    end }";
    let line = "return { content = 'shell', run = 'echo said-$((20 + 1))' }";
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("made", made), ("line", line)]), &Value::Null);
    make_of_type(&mut control, "p1", "user.line");
    until_text(&mut control, "p1", "said-21");
    daemon.type_into("p1", "echo then-$((40 + 2))");
    until_text(&mut control, "p1", "then-42");

    let mut of_sum = |pane: &str, sum: &str, command: Option<&str>| {
        let args = serde_json::json!({ "sum": sum });
        control.ask(create_request(Create {
            args_json: args.to_string(),
            command: command.map(str::to_string),
            ..of_type(pane, "user.made")
        }))
    };
    assert_eq!(of_sum("p2", "5 * 5", None).answer.outcome(), Outcome::Done);
    assert_eq!(of_sum("p3", "5 * 5", Some("echo mine-$((3 * 3))")).answer.outcome(), Outcome::Done);
    let refused = of_sum("p4", "", None).answer;
    assert_eq!(refused.outcome(), Outcome::Refused);
    assert!(refused.reason.contains("Give a sum; nothing was made"), "{}", refused.reason);
    until_text(&mut control, "p2", "came-to-25");
    until_text(&mut control, "p3", "mine-9");
    let snapshot = snapshot(&mut control);
    assert_eq!(record(&snapshot, "p2").command.as_deref(), Some("echo came-to-$((5 * 5))"));
    assert!(!snapshot.panes.iter().any(|pane| pane.pane == "p4"));
}

#[test]
fn a_length_of_time_is_checked_when_a_pane_is_made_and_when_it_is_called() {
    let text = "return { content = 'shell', args = { wait = 'duration' },
        methods = { hold = { args = { wait = 'duration' }, run = function(view, args)
          return args.wait
        end } } }";
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("waits", text)]), &Value::Null);
    let mut made = |wait: &Value| {
        let args_json = serde_json::json!({ "wait": wait }).to_string();
        let create = Create { args_json, ..of_type("p1", "user.waits") };
        control.ask(create_request(create)).answer
    };
    let wrong = [serde_json::json!(0.5), serde_json::json!(-1)];
    let says = "`wait` takes a length of time in milliseconds";
    until("the type to be there", || !made(&wrong[0]).reason.contains("no pane type"), ());
    for wait in &wrong {
        let refused = made(wait);
        assert_eq!(refused.outcome(), Outcome::Refused, "{wait}");
        assert!(refused.reason.contains(says), "{}", refused.reason);
    }
    assert_eq!(made(&serde_json::json!("1s")).outcome(), Outcome::Done);

    let mut client = daemon.api();
    let mut held = |operation: &str, wait: &Value| {
        called(&mut client, call("p1", "hold", &serde_json::json!({ "wait": wait }), operation, 0))
    };
    for (at, wait) in wrong.iter().enumerate() {
        let (outcome, reason, why) = held(&format!("wrong-{at}"), wait);
        assert_eq!((outcome, reason), (api::Outcome::Refused, "invalid".into()), "{why}");
        assert!(why.contains(says), "{why}");
    }
    let (outcome, result, _) = held("right", &serde_json::json!("1s"));
    assert_eq!((outcome, result), (api::Outcome::Done, 1000.into()));
}

#[test]
fn a_machine_makes_only_so_many_panes_whose_type_runs_code() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let types = [("counter", counter("pressed")), ("plain", "return { content = 'shell' }".into())];
    let types = || with_types(&[(types[0].0, &types[0].1), (types[1].0, &types[1].1)]);
    let most = |most: u32| serde_json::json!({ "pane_limits": { "max_panes": most } });
    pushed(&mut control, types(), &most(1));
    make_of_type(&mut control, "p1", "user.counter");
    let refused = control.ask(create_request(of_type("p2", "user.counter"))).answer;
    assert_eq!(refused.outcome(), Outcome::Refused);
    assert!(refused.reason.contains("`max_typed_panes`"), "{}", refused.reason);
    make_of_type(&mut control, "p3", "user.plain");
    pushed(&mut control, types(), &most(2));
    make_of_type(&mut control, "p2", "user.counter");
}

#[test]
fn a_load_that_reaches_no_machine_says_so() {
    let text = "return { content = 'shell', keys = { ['cmd+j'] = function(view)
        view:load('git', function()
          local ran = zeno.exec({ 'git', 'status' },
            { cwd = { daemon = 'gone', machine = 'devenv', path = '/' } })
          if ran.reason ~= 'unreachable' then error('it was ' .. tostring(ran.reason)) end
          view:fail('git: ' .. ran.error)
        end)
    end } }";
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("far", text)]), &Value::Null);
    make_of_type(&mut control, "first", "user.far");
    let mut pane = Listening::of_type(&daemon, "user.far", &serde_json::json!({}));
    pane.take("cmd+j");
    let says = || {
        let notice = record(&snapshot(&mut pane.control), "keys").type_notice.clone();
        notice.is_some_and(|said| said.text.starts_with("git: ") && said.text.contains("devenv"))
    };
    until("the pane to say which machine is away", says, ());
}

#[test]
fn a_type_in_a_built_in_plugin_runs_its_code() {
    let manifest = "name = \"shipped\"\nversion = \"1.0.0\"\napi = \"0.14\"\n";
    let files = [("plugin.toml", manifest), ("panes/counter.lua", &counter("pressed"))];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("shipped", &files)]);
    let mut control = daemon.connect();
    make_of_type(&mut control, "first", "shipped.counter");
    let snapshot = snapshot(&mut control);
    let named = record(&snapshot, "first").r#type.clone().unwrap();
    assert_eq!((named.name.as_str(), named.source.as_str()), ("shipped.counter", "builtin"));
    let mut pane = Listening::of_type(&daemon, "shipped.counter", &serde_json::json!({}));
    pane.take("cmd+j");
    until_called(&mut pane, "pressed 1");
}

/// How long a step of a slow key took. The log has each field as text.
pub(crate) fn step_ms(record: &Value, step: &str) -> u64 {
    record[step].as_str().and_then(|ms| ms.parse().ok()).unwrap_or_else(|| panic!("{record}"))
}

/// The run log's first record of a slow key for which `is_it` holds.
pub(crate) fn slow_key(daemon: &Daemon, what: &str, is_it: impl Fn(&Value) -> bool) -> Value {
    until_some(what, || {
        let logged = logged_by(daemon, None).into_iter();
        let slow: Vec<Value> =
            logged.filter(|record| record["event"] == "daemon.type.slow_key").collect();
        for record in &slow {
            assert!(step_ms(record, "total_ms") >= 50, "a quick key: {record}");
        }
        slow.into_iter().find(&is_it)
    })
}

#[test]
fn the_log_has_the_slow_step_of_a_key_and_not_the_key() {
    const BURNS: &str = "local function burn()
        local done = os.clock() + 0.08
        while os.clock() < done do end
      end\n";
    let rows = "local ui = require('zeno.ui')
      return { content = 'rows',
        fields = { pressed = { type = 'int', default = 0 } },
        draw = function(view)
          if view.fields.pressed == 3 then burn() end
          return { ui.line({ { 'pressed ' .. view.fields.pressed } }) }
        end,
        keys = {
          q = function(view) view.fields.pressed = 1 end,
          h = function(view) burn() view.fields.pressed = 2 end,
          d = function(view) view.fields.pressed = 3 end,
          b = function(view) burn() end,
        } }";
    let shell = "return { content = 'shell',
        fields = { said = { type = 'string', default = 'nothing' } },
        title = function(view) return view.fields.said end,
        keys = { ['cmd+j'] = function(view) burn() view.fields.said = 'swordfish' end } }";
    let daemon = daemon();
    let mut control = daemon.connect();
    let (rows, shell) = (format!("{BURNS}{rows}"), format!("{BURNS}{shell}"));
    pushed(&mut control, with_types(&[("rows", &rows), ("shell", &shell)]), &Value::Null);
    make_of_type(&mut control, "rows", "user.rows");
    until_text(&mut control, "rows", "pressed 0");
    let mut input = Input::connect(daemon.socket_path());
    for (key, text, shown) in [
        (Key::KeyQ, "q", "pressed 1"),
        (Key::KeyH, "h", "pressed 2"),
        (Key::KeyD, "d", "pressed 3"),
    ] {
        press_in_rows(&mut input, "rows", key, text);
        until_text(&mut control, "rows", shown);
    }
    let took = |record: &Value, step: &str| step_ms(record, step) >= 80;
    let of_rows = |step: &'static str| {
        move |record: &Value| record["type"] == "user.rows" && took(record, step)
    };
    slow_key(&daemon, "the slow handler", of_rows("handler_ms"));
    slow_key(&daemon, "the slow draw", of_rows("draw_ms"));

    // `z` does nothing, so nobody waits for it, and `q` waits for the whole of `b`.
    for (key, text) in [(Key::KeyB, "b"), (Key::KeyZ, "z"), (Key::KeyQ, "q")] {
        press_in_rows(&mut input, "rows", key, text);
    }
    slow_key(&daemon, "the key that waited", |record| step_ms(record, "waiting_ms") >= 50);
    let waited = logged_by(&daemon, None).into_iter().filter(|record| {
        record["event"] == "daemon.type.slow_key" && step_ms(record, "waiting_ms") >= 50
    });
    assert_eq!(waited.count(), 1, "the key that does nothing was logged");

    let mut pane = Listening::of_type(&daemon, "user.shell", &serde_json::json!({}));
    pane.take("cmd+j");
    until_called(&mut pane, "swordfish");
    let record = slow_key(&daemon, "the shell's slow key", |record| {
        record["type"] == "user.shell" && took(record, "handler_ms")
    });
    let said = record.to_string();
    assert!(!said.contains("cmd+j") && !said.contains("swordfish"), "{said}");
}

/// Nothing tells a list of another machine's directory that it changed, so it is read again when a
/// person comes back to its pane.
#[test]
fn a_list_from_another_machine_loads_again_when_its_pane_gets_the_keyboard() {
    let text = "local ui = require('zeno.ui')
      return { content = 'rows',
        args = { dir = 'file' },
        fields = { dir = { type = 'file' } },
        open = function(view, args)
          view.fields.dir = view.fields.dir or args.dir
          view.scratch.files = zeno.fs.open_list(view.fields.dir)
        end,
        draw = function(view) return {
          ui.list({ id = 'files', source = view.scratch.files,
            row = function(file) return { { file.name } } end }),
        } end }";
    let ssh = Ssh::start_between(&[], &[]);
    let _logs = LogsOnFailure(&[&ssh.near, &ssh.far]);
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");
    pushed(&mut control, with_types(&[("list", text)]), &Value::Null);
    let directory = ssh.far.root().join("listed");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("before"), "").unwrap();
    let args = serde_json::json!({
        "dir": { "daemon": identity(&ssh.far), "machine": "devenv", "path": directory },
    });
    let open = || {
        let asked = Create { args_json: args.to_string(), ..of_type("list", "user.list") };
        control.ask(create_request(asked)).answer.outcome() == Outcome::Done
    };
    until("the pane to be made", open, ());
    until_text(&mut control, "list", "before");

    std::fs::write(directory.join("later"), "").unwrap();
    let mut input = Input::connect(ssh.near.socket_path());
    for focused in [false, true] {
        input.send("list", Event::Focus(input_event::Focus { focused }));
    }
    until_text(&mut control, "list", "later");
}

#[test]
fn the_log_of_a_plugin_has_why_its_type_stopped() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let text =
        "return { content = 'rows', draw = function() error(('why '):rep(200) .. 'not') end }";
    pushed(&mut control, with_types(&[("wrong", text)]), &Value::Null);
    make_of_type(&mut control, "wrong", "user.wrong");
    let logged = || {
        let records = plugin_log(&mut control, "user", "warn", 100);
        let mut stopped = records.iter().filter(|line| line.contains("daemon.type.failed"));
        stopped.any(|line| line.contains(&format!("{}not", "why ".repeat(200))))
    };
    until("the plugin's log to have the whole error", logged, ());
}
