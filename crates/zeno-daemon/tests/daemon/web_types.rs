//! Pane types in Lua whose panes hold a page (`docs/pane-types.md`, section 7).

use proto::pane_request::{self as p, Create};
use proto::session_request::{DisablePlugin, EnablePlugin, Request as S};
use proto::{Outcome, answer::Detail};
use serde_json::{Value, json};

use crate::lua_types::{make_of_type, with_types};
use crate::pane_calls::{call, called};
use crate::pane_types::FAULT;
use crate::persistence::{record, stop, until_restored, until_saved};
use crate::pushed_plugins::pushed;
use crate::reopen::{close, reopened};
use crate::support::*;

/// A type that writes what it is told to, and counts the times its code started.
const PAGE: &str = "return { content = 'web',
    fields = { opened = { type = 'int', default = 0 } },
    open = function(view) view.fields.opened = view.fields.opened + 1 end,
    title = function(view) return 'opened ' .. view.fields.opened end,
    methods = {
      show = { args = { kind = 'string', text = 'string' }, run = function(view, args)
        local document = { kind = args.kind, await = true }
        document[args.kind == 'url' and 'url' or 'body'] = args.text
        local written = zeno.canvas.write(view.pane, document)
        return { outcome = written.outcome, revision = written.revision }
      end },
      look = { run = function(view)
        local canvas = zeno.pane(view.pane).canvas
        return { revision = canvas and canvas.revision, view_has_a_size = view.size ~= nil }
      end },
    } }";

struct Page {
    client: Api,
    calls: u32,
}

impl Page {
    fn of(daemon: &Daemon) -> Page {
        Page { client: daemon.api(), calls: 0 }
    }

    fn call(&mut self, pane: &str, method: &str, args: &Value) -> Value {
        self.calls += 1;
        let operation = format!("{pane}-{}", self.calls);
        let (outcome, result, why) =
            called(&mut self.client, call(pane, method, args, &operation, 10_000));
        assert_eq!(outcome, zeno_api::Outcome::Done, "{result} {why}");
        result
    }

    fn show(&mut self, pane: &str, kind: &str, text: &str) -> Value {
        self.call(pane, "show", &json!({ "kind": kind, "text": text }))
    }
}

fn reading(pane: &str) -> proto::request::Service {
    crate::support::pane(p::Request::ReadCanvas(p::ReadCanvas { pane: pane.into() }))
}

/// The revision and the text of a page, or nothing where nothing is written yet.
fn page(control: &mut Control, pane: &str) -> Option<(u64, String)> {
    let held = record(&snapshot(control), pane).canvas().cloned().expect("it holds a page");
    if held.revision == 0 {
        assert_eq!(held, proto::Canvas::default());
        let refused = expect(control, reading(pane), Outcome::Refused);
        assert_eq!(refused.answer.reason, format!("nothing is written to canvas {pane} yet"));
        return None;
    }
    let read = expect(control, reading(pane), Outcome::Done);
    let Some(Detail::CanvasRead(read)) = read.answer.detail else { panic!("{:?}", read.answer) };
    assert_eq!(read.revision, held.revision);
    Some((read.revision, String::from_utf8(read.document.unwrap().body).unwrap()))
}

fn until_opened(control: &mut Control, pane: &str, times: u32) {
    until_called(control, pane, &format!("opened {times}"));
}

fn until_called(control: &mut Control, pane: &str, title: &str) {
    let called = || record(&snapshot(control), pane).type_title == title;
    until(&format!("{pane} to be called {title}"), called, ());
}

#[test]
fn a_page_is_empty_until_its_type_writes_to_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("page", PAGE)]), &Value::Null);
    make_of_type(&mut control, "p1", "user.page");
    until_opened(&mut control, "p1", 1);
    assert_eq!(page(&mut control, "p1"), None);

    let mut pages = Page::of(&daemon);
    assert_eq!(pages.call("p1", "look", &json!({})), json!({ "view_has_a_size": false }));
    let refused = pages.show("p1", "url", "file:///etc/hosts");
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert_eq!(page(&mut control, "p1"), None);

    let written = pages.show("p1", "markdown", "first");
    assert_eq!(written, json!({ "outcome": "done", "revision": 1 }));
    assert_eq!(page(&mut control, "p1"), Some((1, "first".into())));
    let seen = || pages.call("p1", "look", &json!({}))["revision"] == 1;
    until("the type to see what it wrote", seen, ());
    let refused = pages.show("p1", "url", "file:///etc/hosts");
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert_eq!(pages.show("p1", "markdown", "second")["revision"], 2);
    assert_eq!(page(&mut control, "p1"), Some((2, "second".into())));
}

#[test]
fn a_page_keeps_what_it_shows_when_its_type_starts_again() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("page", PAGE)]), &Value::Null);
    make_of_type(&mut control, "empty", "user.page");
    make_of_type(&mut control, "full", "user.page");
    Page::of(&daemon).show("full", "markdown", "kept");
    let check = |control: &mut Control, opened: u32| {
        for pane in ["empty", "full"] {
            until_opened(control, pane, opened);
        }
        assert_eq!(page(control, "empty"), None);
        assert_eq!(page(control, "full"), Some((1, "kept".into())));
    };
    check(&mut control, 1);

    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");
    let mut control = daemon.connect();
    check(&mut control, 2);

    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    check(&mut control, 3);

    for pane in ["empty", "full"] {
        close(&mut control, pane);
        until_saved(&daemon, "closed_panes");
        assert_eq!(reopened(&mut control, pane, &format!("again-{pane}")).pane, pane);
    }
    check(&mut control, 4);
}

fn until_at_fault(control: &mut Control, pane: &str, says: &str) {
    let at_fault = || {
        let notice = record(&snapshot(control), pane).type_notice.clone();
        notice.is_some_and(|said| said.fault && said.text.contains(says))
    };
    until(&format!("{pane} to say {says:?}"), at_fault, ());
}

#[test]
fn a_page_stays_up_whatever_happens_to_the_code_of_its_type() {
    let mut daemon = daemon_with(&[(FAULT, "exit-before-ready")]);
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("page", PAGE)]), &Value::Null);
    make_of_type(&mut control, "empty", "user.page");
    make_of_type(&mut control, "full", "user.page");
    assert_eq!(Page::of(&daemon).show("full", "markdown", "kept")["revision"], 1);
    let stays = |control: &mut Control| {
        assert_eq!(page(control, "empty"), None);
        assert_eq!(page(control, "full"), Some((1, "kept".into())));
    };

    pushed(&mut control, with_types(&[("page", "return {")]), &Value::Null);
    for pane in ["empty", "full"] {
        until_at_fault(&mut control, pane, "panes/page.lua:1:");
    }
    stays(&mut control);

    let renamed = PAGE.replace("'opened '", "'again '");
    pushed(&mut control, with_types(&[("page", &renamed)]), &Value::Null);
    until_called(&mut control, "empty", "again 2");
    until_called(&mut control, "full", "again 2");
    stays(&mut control);

    let disable = DisablePlugin { name: "user".into(), all_user: false };
    expect(&mut control, session(S::DisablePlugin(disable)), Outcome::Done);
    for pane in ["empty", "full"] {
        until_at_fault(&mut control, pane, "The plugin `user` does not run.");
    }
    stays(&mut control);
    let enable = EnablePlugin { name: "user".into() };
    expect(&mut control, session(S::EnablePlugin(enable)), Outcome::Done);
    until_called(&mut control, "empty", "again 3");
    until_called(&mut control, "full", "again 3");
    stays(&mut control);

    let refused = daemon.replace(None);
    assert_eq!(refused.outcome(), Outcome::Refused, "{refused:?}");
    until_called(&mut control, "empty", "again 4");
    until_called(&mut control, "full", "again 4");
    stays(&mut control);
    let mut pages = Page::of(&daemon);
    assert_eq!(pages.show("empty", "markdown", "first")["revision"], 1);
    assert_eq!(pages.show("full", "markdown", "next")["revision"], 2);
}

#[test]
fn a_page_takes_nothing_that_only_a_program_has() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, with_types(&[("page", PAGE)]), &Value::Null);
    make_of_type(&mut control, "p1", "user.page");
    let plain = || Create { r#type: Some("user.page".into()), ..create("p2", in_new_tab("t2")) };
    for (what, create) in [
        ("directory", Create { directory: Some("/tmp".into()), ..plain() }),
        ("command", Create { command: Some("top".into()), ..plain() }),
        ("first prompt", Create { prompt: Some("Hello".into()), ..plain() }),
        ("parent", Create { parent: Some("p1".into()), ..plain() }),
    ] {
        let refused = expect(&mut control, create_request(create), Outcome::Refused);
        let why = format!("a user.page pane runs no program, so it takes no {what}");
        assert!(refused.answer.reason.contains(&why), "{}", refused.answer.reason);
    }
    assert_eq!(snapshot(&mut control).panes.len(), 1);
}
