//! Using a pane from another pane (`docs/pane-types.md`, section 8): reading what its type says of
//! it, and hearing what it tells of. `test.row` keeps in the field `opens` how many times its code
//! was started.

use api::answer::Detail;
use api::event::Event;
use api::pane_request::Request as Pane;
use api::pane_type_event::What;
use proto::workspace_request;

use crate::api_linked::until_machine;
use crate::pane_types::{Listening, TYPES, row};
use crate::persistence::{record, until_saved};
use crate::plugins::saved_when;
use crate::support::*;
use crate::workspace;

const MANIFEST: &str = "name = \"hears\"\nversion = \"1.0.0\"\napi = \"0.14\"\n";

const HEARS: &str = r#"
zeno.on("pane.type_event", function(ev) zeno.store:set("own", ev.field) end)
zeno.on("pane.type_event", { scope = "all" }, function(ev)
  if not ev.field then return end
  local _, unknown = zeno.pane.get(ev.pane, "closes")
  zeno.store:set(ev.pane, {
    field = ev.field, revision = ev.revision, unknown = unknown,
    held = zeno.pane.get(ev.pane, ev.field), type = zeno.pane.describe(ev.pane).type,
  })
end)
"#;

/// A pane that opens another beside the one it was told, and at once has it add to its count.
const OPENS: &str = r#"
local function opens(name)
  return function(view)
    local viewer = view:open_pane{
      type = name, split = "down", beside = view.scratch.beside, machine = view.scratch.machine,
    }
    view.fields.viewer = viewer
    for _, by in ipairs{ 1, 10, 100 } do
      zeno.pane.call_latest(viewer, "add", { by = by })
    end
  end
end
return {
  content = "shell",
  args = {
    beside = { type = "string", optional = true }, machine = { type = "string", optional = true },
  },
  fields = { viewer = { type = "pane", optional = true } },
  open = function(view, args)
    view.scratch.beside, view.scratch.machine = args.beside, args.machine
  end,
  title = function(view) return view.fields.viewer or "none" end,
  keys = { ["cmd+j"] = opens("test.counter"), ["cmd+k"] = opens("test.gone") },
}
"#;

/// A daemon with the test types and a plugin that listens to them.
fn listening(plugin: &str) -> Daemon {
    let files: &[(&str, &str)] =
        &[("plugin.toml", MANIFEST), ("init.lua", plugin), ("panes/opens.lua", OPENS)];
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    Daemon::start_with_plugins_and_environment(binary, &[("hears", files)], &[TYPES])
}

fn told(client: &mut Api, pane: &str) -> (Option<api::Source>, api::PaneTypeEvent) {
    let event = client.event_matching(
        &format!("what the type of {pane} tells of"),
        |event| matches!(&event.event, Some(Event::PaneTypeEvent(told)) if told.pane == pane),
    );
    let Some(Event::PaneTypeEvent(told)) = event.event else { unreachable!() };
    (event.source, told)
}

#[test]
fn a_changed_field_is_told_of_on_this_daemon_and_on_a_linked_one() {
    let (near, far) = (listening(HEARS), daemon_with(&[TYPES]));
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    // What a pane tells of before this is in the snapshot and is not told again.
    let far_machine = crate::api_linked::identity(&far);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    make(&mut near.connect(), row("here", in_new_tab("t1"), "hello"));
    let (source, here) = told(&mut client, "here");
    assert_eq!(here.what, Some(What::Field("opens".into())));
    assert_eq!(source.unwrap().daemon, crate::api_linked::identity(&near));

    make(&mut far.connect(), row("there", in_new_tab("t1"), "hello"));
    let (source, there) = told(&mut client, "there");
    assert_eq!(there.what, Some(What::Field("opens".into())));
    assert_eq!(source.unwrap().daemon, far_machine);

    let saved = saved_when(&near, "hears", "the plugin to hear of both", |saved| {
        ["here", "there"].iter().all(|pane| !saved["global"][pane].is_null())
    });
    for event in [here, there] {
        let heard = serde_json::json!({
            "field": "opens", "revision": event.revision, "unknown": "invalid", "type": "test.row",
            "held": { "fields": { "opens": 1 }, "revision": event.revision },
        });
        assert_eq!(saved["global"][&event.pane], heard);
    }
}

pub(crate) fn typed(name: &str, r#type: &str) -> proto::pane_request::Create {
    let create = create(name, in_new_tab(&format!("tab-{name}")));
    proto::pane_request::Create { r#type: Some(r#type.to_string()), ..create }
}

fn read(client: &mut Api, asked: Pane) -> Detail {
    let asked = client.ask(on_pane(asked));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    asked.answer.detail.unwrap()
}

fn refused(client: &mut Api, asked: Pane) -> (api::Refusal, String) {
    let asked = client.ask(on_pane(asked));
    assert_eq!(asked.outcome(), api::Outcome::Refused, "{:?}", asked.answer);
    (asked.refusal(), asked.answer.reason)
}

/// Calls `method` under `operation`, and waits `wait_ms` for its end.
pub(crate) fn call(
    pane: &str,
    method: &str,
    args: &serde_json::Value,
    operation: &str,
    wait_ms: u32,
) -> Pane {
    let guards = api::Guards { operation: Some(operation.into()), ..Default::default() };
    Pane::Call(api::CallPane {
        pane: pane.into(),
        method: method.into(),
        args: api::Value::try_from(args).ok(),
        wait_ms,
        guards: Some(guards),
        ..Default::default()
    })
}

/// How an operation ended, and how the daemon that acts says it stands.
fn standing(client: &mut Api, operation: &str) -> (Option<api::VerbEnding>, api::Standing) {
    let read = client.ask(crate::verbs::read_operation(operation));
    let Some(Detail::OperationStanding(standing)) = read.answer.detail else { panic!() };
    (standing.ending, standing.record.unwrap_or_default().standing())
}

/// Waits until the method that an operation calls has begun.
fn begun(client: &mut Api, operation: &str) {
    let started = |client: &mut Api| standing(client, operation).1 == api::Standing::Started;
    until("the method to begin", || started(client), ());
}

/// How a call was answered: the outcome, and what it returned or why it did not.
pub(crate) fn called(client: &mut Api, asked: Pane) -> (api::Outcome, serde_json::Value, String) {
    let asked = client.ask(on_pane(asked));
    let outcome = asked.outcome();
    match asked.answer.detail {
        Some(Detail::Returned(returned)) => {
            (outcome, returned.result.unwrap_or_default().into(), returned.revision)
        }
        Some(Detail::Standing(standing)) => {
            let word = standing.ending.map_or_else(String::new, |ending| ending.reason);
            (outcome, word.into(), asked.answer.reason)
        }
        other => panic!("{other:?}"),
    }
}

fn describe(pane: &str) -> Pane {
    Pane::Describe(api::DescribePane { pane: pane.to_string(), r#type: None })
}

fn get(pane: &str, field: Option<&str>) -> Pane {
    Pane::Get(api::GetPaneFields { pane: pane.to_string(), field: field.map(str::to_string) })
}

fn next(pane: &str, name: Option<&str>, after: Option<&str>, wait_ms: u32) -> Pane {
    let given = |word: Option<&str>| word.map(str::to_string);
    let pane = pane.to_string();
    Pane::NextEvent(api::NextPaneEvent { pane, name: given(name), after: given(after), wait_ms })
}

fn news(client: &mut Api, asked: Pane) -> api::PaneNews {
    let Detail::PaneNews(news) = read(client, asked) else { panic!("no news") };
    news
}

/// Waits until the daemon that `client` asks knows the pane, which a linked one's takes a moment.
pub(crate) fn known(client: &mut Api, pane: &str) {
    let found = |client: &mut Api| client.ask(on_pane(describe(pane))).outcome();
    until("the daemon to know the pane", || found(client) == api::Outcome::Done, ());
}

pub(crate) fn answer_to(client: &mut Api, correlation: &str) -> api::Answer {
    until_some("the answer", || match client.next_message(zeno_harness::PATIENCE)? {
        api::daemon_message::Message::Answer(answer) if answer.correlation == correlation => {
            Some(answer)
        }
        _ => None,
    })
}

/// Waits until a pane of `test.row` has its field, and returns the revision it has it at.
fn opened(client: &mut Api, pane: &str) -> String {
    until_some("the pane's type to start", || {
        let Detail::PaneFields(held) = read(client, get(pane, None)) else { panic!("no fields") };
        let fields = serde_json::Value::from(held.fields?);
        (fields == serde_json::json!({ "opens": 1 })).then_some(held.revision?)
    })
}

#[test]
fn a_type_is_described_and_a_terminal_declares_nothing() {
    let (near, far) = (daemon_with(&[TYPES]), daemon_with(&[TYPES]));
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    let mut client = near.api();
    for (daemon, prefix) in [(&near, "near"), (&far, "far")] {
        let mut control = daemon.connect();
        let [counter, terminal] = ["counter", "terminal"].map(|name| format!("{prefix}-{name}"));
        make(&mut control, typed(&counter, "test.counter"));
        make(&mut control, create(&terminal, in_new_tab("plain")));
        known(&mut client, &terminal);

        let Detail::PaneDescription(said) = read(&mut client, describe(&counter)) else { panic!() };
        assert_eq!(
            (said.r#type.as_str(), said.content()),
            ("test.counter", api::PaneContent::Shell)
        );
        let methods: Vec<&str> = said.methods.iter().map(|method| method.name.as_str()).collect();
        assert_eq!(methods, ["add", "fail", "hold", "release", "tell", "files"]);
        let by = &said.methods[0].args[0];
        assert_eq!((by.name.as_str(), by.r#type.as_str(), by.required), ("by", "int", false));
        assert_eq!(by.default, api::Value::try_from(&serde_json::json!(1)).ok());
        assert_eq!(
            (said.fields[0].name.as_str(), said.events[0].name.as_str()),
            ("count", "added")
        );

        let Detail::PaneDescription(plain) = read(&mut client, describe(&terminal)) else {
            panic!()
        };
        assert_eq!(plain.r#type, "terminal");
        assert!(plain.fields.is_empty() && plain.methods.is_empty() && plain.events.is_empty());
        let Detail::PaneFields(held) = read(&mut client, get(&terminal, None)) else { panic!() };
        assert_eq!(held.revision, None);
        let (why, said) = refused(&mut client, next(&terminal, None, None, 0));
        assert_eq!(why, api::Refusal::Invalid);
        assert!(said.contains("terminal"), "{said}");
    }
    assert_eq!(refused(&mut client, describe("nobody")).0, api::Refusal::NotFound);

    let of_type = |name: &str| {
        Pane::Describe(api::DescribePane { pane: String::new(), r#type: Some(name.into()) })
    };
    let Detail::PaneDescription(said) = read(&mut client, of_type("test.row")) else { panic!() };
    let args: Vec<_> = said.args.iter().map(|arg| (&*arg.name, &*arg.r#type)).collect();
    assert_eq!((said.pane.as_str(), &args[..]), ("", &[("text", "string"), ("root", "file")][..]));
    assert_eq!(refused(&mut client, of_type("no.such")).0, api::Refusal::Invalid);
}

#[test]
fn what_happened_after_a_revision_is_answered_at_once() {
    let (near, far) = (daemon_with(&[TYPES]), daemon_with(&[TYPES]));
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    let mut client = near.api();
    for (daemon, pane) in [(&near, "here"), (&far, "there")] {
        make(&mut daemon.connect(), row(pane, in_new_tab("t1"), "hello"));
        known(&mut client, pane);
        let now = opened(&mut client, pane);
        let before = format!("{}.0", now.split_once('.').unwrap().0);

        let long_ms = 60_000;
        for name in [None, Some("opens")] {
            let found = news(&mut client, next(pane, name, Some(&before), long_ms));
            assert_eq!(found.happened.unwrap().what, Some(What::Field("opens".into())));
            assert_eq!((found.revision.as_str(), found.missed), (now.as_str(), false));
        }
        for after in [None, Some(now.as_str())] {
            let quiet = news(&mut client, next(pane, None, after, 0));
            assert_eq!((quiet.happened, quiet.missed), (None, false));
            assert_eq!(quiet.revision, now);
        }
        let lost = news(&mut client, next(pane, None, Some("0.1"), long_ms));
        assert!(lost.missed && lost.happened.is_none(), "{lost:?}");
        assert_eq!(lost.revision, now);

        for asked in [get(pane, Some("closes")), next(pane, Some("closes"), None, long_ms)] {
            let (why, said) = refused(&mut client, asked);
            assert_eq!(why, api::Refusal::Invalid);
            assert!(said.contains("closes") && said.contains("opens"), "{said}");
        }
    }
}

/// More events than the pane keeps come at once, so the first of them are gone before anybody hears.
#[test]
fn a_wait_says_when_a_burst_of_events_was_more_than_the_pane_keeps() {
    let daemon = daemon_with(&[TYPES]);
    make(&mut daemon.connect(), typed("counter", "test.counter"));
    let (mut client, mut waiting) = (daemon.api(), daemon.api());
    let now = until_some("the count", || {
        let Detail::PaneFields(held) = read(&mut client, get("counter", Some("count"))) else {
            panic!("no fields")
        };
        let fields = serde_json::Value::from(held.fields?);
        (fields == serde_json::json!({ "count": 0 })).then_some(held.revision?)
    });
    let asked = waiting.send(on_pane(next("counter", Some("added"), Some(&now), 60_000)));
    let burst = call("counter", "tell", &serde_json::json!({ "times": 300 }), "burst", 0);
    assert_eq!(called(&mut client, burst).0, api::Outcome::Done);
    let answer = answer_to(&mut waiting, &asked);
    let Some(Detail::PaneNews(news)) = answer.detail else { panic!("{answer:?}") };
    assert!(news.missed && news.happened.is_none(), "{news:?}");
}

#[test]
fn a_wait_ends_when_its_pane_closes() {
    let daemon = daemon_with(&[TYPES]);
    let (mut client, mut control) = (daemon.api(), daemon.connect());
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    let now = opened(&mut client, "rows");
    let asked = client.send(on_pane(next("rows", None, Some(&now), 60_000)));
    expect(&mut control, close_request("rows"), proto::Outcome::Done);
    let answer = answer_to(&mut client, &asked);
    assert_eq!(answer.refusal(), api::Refusal::NotFound, "{answer:?}");
}

/// The far daemon starts again while the wait goes on, so what happened meanwhile is unknown.
#[test]
fn a_wait_goes_on_over_a_broken_link_and_says_what_may_be_missed() {
    let (near, mut far) = (daemon_with(&[TYPES]), daemon_with(&[TYPES]));
    let mut logging = following(&near);
    let mut link = crate::linked::link(&near, &far, &mut logging, 1);
    make(&mut far.connect(), row("there", in_new_tab("t1"), "hello"));
    let mut client = near.api();
    known(&mut client, "there");
    let now = opened(&mut client, "there");
    until_saved(&far, "\"there\"");
    let mut waiting = near.api();
    let asked = waiting.send(on_pane(next("there", None, Some(&now), 60_000)));
    drop(link);
    far.kill();
    far.restart();
    link = crate::linked::link(&near, &far, &mut logging, 2);

    let answer = answer_to(&mut waiting, &asked);
    let Some(Detail::PaneNews(news)) = answer.detail else { panic!("{answer:?}") };
    assert!(news.missed, "{news:?}");
    drop(link);
}

#[test]
fn a_method_runs_once_under_an_operation_and_tells_of_what_it_changed() {
    let (near, far) = (daemon_with(&[TYPES]), daemon_with(&[TYPES]));
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    let mut client = near.api();
    for (daemon, pane) in [(&near, "here"), (&far, "there")] {
        make(&mut daemon.connect(), typed(pane, "test.counter"));
        known(&mut client, pane);
        let counted = |client: &mut Api| match read(client, get(pane, None)) {
            Detail::PaneFields(held) => {
                (serde_json::Value::from(held.fields.unwrap()), held.revision)
            }
            other => panic!("{other:?}"),
        };
        let started = serde_json::json!({ "count": 0 });
        let now = until_some("the counter to start", || {
            let (fields, revision) = counted(&mut client);
            (fields == started).then_some(revision.unwrap())
        });

        let (first, by) = (format!("{pane}-first"), serde_json::json!({ "by": 2 }));
        let mut waiting = near.api();
        let asked = waiting.send(on_pane(next(pane, Some("added"), Some(&now), 60_000)));
        let (outcome, result, revision) = called(&mut client, call(pane, "add", &by, &first, 0));
        assert_eq!((outcome, result), (api::Outcome::Done, 2.into()));
        assert_eq!(
            counted(&mut client),
            (serde_json::json!({ "count": 2 }), Some(revision.clone()))
        );
        let Some(Detail::PaneNews(news)) = answer_to(&mut waiting, &asked).detail else { panic!() };
        let Some(What::Event(told)) = news.happened.unwrap().what else { panic!() };
        assert_eq!(serde_json::Value::from(told.value.unwrap()), serde_json::json!({ "count": 2 }));
        assert_eq!(news.revision, revision, "the call's answer is no older than what it told of");

        let again = called(&mut client, call(pane, "add", &by, &first, 0));
        assert_eq!(again, (api::Outcome::AlreadySo, 2.into(), revision), "it did not run again");
        let none = serde_json::json!({});
        let (outcome, result, _) =
            called(&mut client, call(pane, "add", &none, &format!("{pane}-by-default"), 0));
        assert_eq!((outcome, result), (api::Outcome::Done, 3.into()));
    }
}

#[test]
fn a_call_that_cannot_run_says_why_and_may_be_made_again() {
    let (near, far) = (daemon_with(&[TYPES]), daemon_with(&[TYPES]));
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    let mut client = near.api();
    make(&mut near.connect(), create("terminal", in_new_tab("plain")));
    for (daemon, pane) in [(&near, "here"), (&far, "there")] {
        make(&mut daemon.connect(), typed(pane, "test.counter"));
        known(&mut client, pane);
        let (none, message) = (serde_json::json!({}), serde_json::json!({ "message": "No." }));
        for (target, method, args, word, saying) in [
            (pane, "subtract", &none, "no_method", "add, fail, files, hold, release"),
            (pane, "add", &message, "invalid", "`add` takes [by=int]"),
            (pane, "fail", &none, "invalid", "`fail` takes message=string"),
            (pane, "fail", &message, "failed", "No."),
            ("terminal", "add", &none, "no_method", "it has none"),
        ] {
            for _ in 0..2 {
                let operation = format!("{pane}-{target}-{method}-{word}");
                let (outcome, reason, why) =
                    called(&mut client, call(target, method, args, &operation, 0));
                assert_eq!((outcome, reason), (api::Outcome::Refused, word.into()), "{why}");
                assert!(why.contains(saying), "{why}");
            }
        }
    }
}

#[test]
fn a_method_outlasts_whoever_stops_waiting_for_it() {
    let (near, far) = (daemon_with(&[TYPES]), daemon_with(&[TYPES]));
    let mut logging = following(&near);
    let link = crate::linked::link(&near, &far, &mut logging, 1);
    let mut client = near.api();
    let none = serde_json::json!({});
    for (daemon, pane) in [(&near, "here"), (&far, "there")] {
        make(&mut daemon.connect(), typed(pane, "test.counter"));
        known(&mut client, pane);
        let [held, canceled] = ["held", "canceled"].map(|name| format!("{pane}-{name}"));
        for operation in [&held, &canceled] {
            let (outcome, _, _) = called(&mut client, call(pane, "hold", &none, operation, 1));
            assert_eq!(outcome, api::Outcome::Unknown, "it has not ended");
            begun(&mut client, operation);
        }
        client.ask(crate::verbs::cancel(&canceled));
        let ending =
            until_some("the canceled method to end", || standing(&mut client, &canceled).0);
        assert_eq!((ending.outcome, ending.reason), ("refused".into(), "failed".into()));
        assert_eq!(standing(&mut client, &held), (None, api::Standing::Started));
    }

    drop(link);
    let _link = crate::linked::link(&near, &far, &mut logging, 2);
    for pane in ["here", "there"] {
        known(&mut client, pane);
        let release = call(pane, "release", &none, &format!("{pane}-release"), 0);
        assert_eq!(called(&mut client, release).0, api::Outcome::Done);
        let again = call(pane, "hold", &none, &format!("{pane}-held"), 0);
        let (outcome, result, _) = called(&mut client, again);
        assert_eq!((outcome, result), (api::Outcome::AlreadySo, 0.into()));
    }
}

#[test]
fn of_calls_that_only_follow_a_pane_the_last_one_runs() {
    let (near, far) = (listening(""), daemon_with(&[TYPES]));
    let mut near_log = following(&near);
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut near_log, 1);
    let far_machine = crate::api_linked::identity(&far);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    let (mut client, mut control) = (near.api(), near.connect());
    let mut latest = |pane: &str, method: &str| {
        let calls = format!("local sent, why = zeno.pane.call_latest('{pane}', '{method}')");
        workspace::eval(&mut control, &format!("{calls} return sent and 'sent' or why"))
    };
    for (daemon, pane, unknown) in [(&near, "here", "no_method"), (&far, "there", "sent")] {
        make(&mut daemon.connect(), typed(pane, "test.counter"));
        known(&mut client, pane);
        let mut log = following(daemon);
        // A newer call replaces one that has not left for another machine yet, and this ends only
        // after the calls before it have arrived there.
        let mut arrived = |step: &str| {
            let files = serde_json::json!({ "files": [] });
            let after = call(pane, "files", &files, &format!("{pane}-{step}"), 10_000);
            assert_eq!(called(&mut client, after).0, api::Outcome::Done);
        };
        for step in ["first", "second"] {
            assert_eq!(latest(pane, "subtract"), unknown);
            arrived(step);
        }
        assert_eq!(latest(pane, "hold"), "sent");
        arrived("hold");
        let add = format!("zeno.pane.call_latest('{pane}', 'add', {{ by = by }})");
        let adds = format!("for by = 1, 200 do {add} end return true");
        workspace::eval(&mut near.connect(), &adds);

        let count = |client: &mut Api| {
            let Detail::PaneFields(held) = read(client, get(pane, Some("count"))) else { panic!() };
            serde_json::Value::from(held.fields.unwrap())["count"].clone()
        };
        assert_eq!(count(&mut client), 0, "the first call still runs");
        let release = call(pane, "release", &serde_json::json!({}), &format!("{pane}-release"), 0);
        assert_eq!(called(&mut client, release).0, api::Outcome::Done);
        until("the last call to run", || count(&mut client) == 200, ());
        let lines = log.logged_until("verb.latest_call_dropped", zeno_harness::PATIENCE);
        let dropped = lines.iter().filter(|line| line.line.contains("verb.latest_call_dropped"));
        assert_eq!(dropped.count(), 1, "it is said once");
    }
}

/// Presses `chord` in a pane of `hears.opens`, and returns the id of the pane it opens.
fn opens(pane: &mut Listening, chord: &str) -> String {
    let title = |control: &mut Control| record(&snapshot(control), "keys").type_title.clone();
    let seen = std::cell::RefCell::new(String::new());
    let starts = || {
        let snapshot = snapshot(&mut pane.control);
        let record = record(&snapshot, "keys");
        *seen.borrow_mut() = format!("{:?} {:?}", record.type_title, record.type_notice);
        record.type_title == "none"
    };
    until("the type to start", starts, || seen.borrow().clone());
    pane.take(chord);
    until_some("the pane to name the one it opens", || {
        Some(title(&mut pane.control)).filter(|title| title != "none")
    })
}

#[test]
fn a_pane_gets_the_last_call_made_to_it_before_it_was_there() {
    let (near, far) = (listening(""), daemon_with(&[TYPES]));
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    workspace::configure(&mut near.connect());
    let _link = workspace::link_to_workstation(&near, &far, &mut following(&near));
    let far_machine = crate::api_linked::identity(&far);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    make(&mut far.connect(), create("there", in_new_tab("t2")));
    known(&mut near.api(), "there");
    let mut shown = workspace::window("window-1", &["t1", "t2"]);
    shown.tabs[1].regions[0].daemon = "far".into();
    let put = workspace_request::PutWindow { window: Some(shown) };
    let put = workspace::asking(workspace_request::Ask::PutWindow(put));
    expect(&mut near.connect(), put, proto::Outcome::Done);

    for (beside, holder) in [("keys", &near), ("there", &far)] {
        let machine = crate::api_linked::identity(holder);
        let args = serde_json::json!({ "beside": beside, "machine": machine });
        let mut pane = Listening::of_type(&near, "hears.opens", &args);
        let opened = opens(&mut pane, "cmd+j");
        let mut client = near.api();
        // A call that finds the pane already there runs too, so the count can be more.
        let seen = std::cell::RefCell::new(String::new());
        let counted = || {
            let read = client.ask(on_pane(get(&opened, Some("count"))));
            *seen.borrow_mut() = format!("{opened} beside {beside}: {:?}", read.answer);
            let Some(Detail::PaneFields(held)) = read.answer.detail else { return false };
            let fields = held.fields.map(serde_json::Value::from).unwrap_or_default();
            fields["count"].as_i64().is_some_and(|count| count >= 100)
        };
        until("the opened pane to have the last call", counted, || seen.borrow().clone());
        let mut holder = holder.connect();
        assert!(snapshot(&mut holder).panes.iter().any(|pane| pane.pane == opened));
        crate::reopen::close(&mut holder, &opened);
        crate::reopen::close(&mut pane.control, "keys");
    }
}

#[test]
fn a_call_to_a_pane_that_could_not_be_made_is_dropped() {
    let daemon = listening("");
    let mut log = following(&daemon);
    let mut pane = Listening::of_type(&daemon, "hears.opens", &serde_json::json!({}));
    let opened = opens(&mut pane, "cmd+k");
    let lines = log.logged_until("verb.latest_call_dropped", zeno_harness::PATIENCE);
    let dropped = &lines.last().expect("the line it stopped at").line;
    assert!(dropped.contains(&opened) && dropped.contains("no_pane"), "{dropped}");
}

#[test]
fn a_method_stopped_partway_ends_unknown_and_is_not_run_again() {
    let mut daemon = daemon_with(&[TYPES]);
    let (mut client, mut control) = (daemon.api(), daemon.connect());
    let none = serde_json::json!({});
    for pane in ["closed", "handed-over"] {
        make(&mut control, typed(pane, "test.counter"));
        let (outcome, _, _) = called(&mut client, call(pane, "hold", &none, pane, 1));
        assert_eq!(outcome, api::Outcome::Unknown);
        begun(&mut client, pane);
    }
    expect(&mut control, close_request("closed"), proto::Outcome::Done);
    let (outcome, reason, why) = called(&mut client, call("closed", "hold", &none, "closed", 0));
    assert_eq!((outcome, reason), (api::Outcome::Unknown, "interrupted".into()));
    assert!(why.contains("stopped before the method ended"), "{why}");

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut client = daemon.api();
    let again = called(&mut client, call("handed-over", "hold", &none, "handed-over", 0));
    assert_eq!((again.0, again.1), (api::Outcome::Unknown, "interrupted".into()));

    let restarted = |wait_ms| call("handed-over", "hold", &none, "restarted", wait_ms);
    assert_eq!(called(&mut client, restarted(1)).0, api::Outcome::Unknown);
    begun(&mut client, "restarted");
    daemon.kill();
    daemon.restart();
    let again = called(&mut daemon.api(), restarted(0));
    assert_eq!((again.0, again.1), (api::Outcome::Unknown, "interrupted".into()));
}
