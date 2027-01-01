use std::path::PathBuf;

use crate::persistence::record;
use crate::support::*;
use proto::answer::Detail;
use proto::event::Event;
use proto::{Outcome, pane_request as p, session_request};

const FAULT: &str = "ZENO_DAEMON_CANVAS_FAULT";

/// Whether the canvases of this run have a copy of the built-in type
/// (`pane_types::passes_on_a_copy`), whose panes an older daemon cannot hold.
fn on_a_copy() -> bool {
    std::env::var_os(zeno_harness::TEST_TYPES).is_some()
}

/// The format of a state file with canvases whose built-in type needs `built_in`.
fn state_format(built_in: u32) -> u32 {
    if on_a_copy() { 11 } else { built_in }
}

fn markdown(title: &str, text: &str) -> proto::CanvasDocument {
    proto::CanvasDocument {
        kind: proto::CanvasKind::Markdown.into(),
        title: title.into(),
        body: text.as_bytes().to_vec(),
        ..Default::default()
    }
}

fn opening(name: &str, placement: proto::Placement, document: proto::CanvasDocument) -> p::Request {
    p::Request::CreateCanvas(p::CreateCanvas {
        pane: name.into(),
        placement: Some(placement),
        name: Some("Notes".into()),
        document: Some(document),
        quiet: true,
        opened_by: Some("p1".into()),
        ..Default::default()
    })
}

fn open(control: &mut Control, name: &str, text: &str) {
    expect(
        control,
        pane(opening(name, in_new_tab("notes"), markdown("Plan", text))),
        Outcome::Done,
    );
}

fn writing(name: &str, document: proto::CanvasDocument) -> proto::request::Service {
    pane(p::Request::WriteCanvas(p::WriteCanvas { pane: name.into(), document: Some(document) }))
}

fn reading(name: &str) -> proto::request::Service {
    pane(p::Request::ReadCanvas(p::ReadCanvas { pane: name.into() }))
}

fn read(control: &mut Control, name: &str) -> proto::CanvasRead {
    let asked = expect(control, reading(name), Outcome::Done);
    let Some(Detail::CanvasRead(read)) = asked.answer.detail else {
        panic!("expected a canvas read: {:?}", asked.answer);
    };
    read
}

fn revision(answer: &proto::Answer) -> u64 {
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);
    let Some(Detail::CanvasWritten(written)) = &answer.detail else {
        panic!("expected a written revision: {answer:?}");
    };
    written.revision
}

fn file(daemon: &Daemon, name: &str) -> PathBuf {
    let mut directory = daemon.socket_path().as_os_str().to_os_string();
    directory.push(".canvases");
    PathBuf::from(directory).join(name)
}

#[test]
fn canvas_events_reach_opted_in_apps_without_changing_the_document_or_stream() {
    use proto::control_message::Message;
    use zeno_core::canvas::{MAX_EVENT_DATA_BYTES, MAX_EVENT_NAME_BYTES};

    let daemon = daemon();
    let mut writer = daemon.connect();
    let mut html = markdown("Live", "<p>Live</p>");
    html.kind = proto::CanvasKind::Html.into();
    expect(&mut writer, pane(opening("live", in_new_tab("live-tab"), html.clone())), Outcome::Done);
    open(&mut writer, "paper", "notes");
    let document_bytes = std::fs::read(file(&daemon, "live")).unwrap();
    let mut observer = daemon.connect();
    expect(&mut observer, subscribe_request(), Outcome::Done);
    let emit = |pane_id: &str, name: &str, data_json: &str| {
        pane(p::Request::EmitCanvas(proto::EmitCanvas {
            pane: pane_id.into(),
            name: name.into(),
            data_json: data_json.into(),
        }))
    };
    expect(&mut writer, emit("live", "line", "null"), Outcome::Refused);
    let mut app = daemon.connect();
    let subscribed = expect(
        &mut app,
        session(session_request::Request::Subscribe(session_request::Subscribe {
            receives_canvas_events: true,
            ..Default::default()
        })),
        Outcome::Done,
    );

    for (pane, name, data_json, outcome) in [
        ("live", "", "null", Outcome::Refused),
        ("live", &"x".repeat(MAX_EVENT_NAME_BYTES + 1), "null", Outcome::Refused),
        ("live", "line", "undefined", Outcome::Refused),
        ("live", "line", &format!(r#""{}""#, "x".repeat(MAX_EVENT_DATA_BYTES)), Outcome::Refused),
        ("paper", "line", "null", Outcome::Refused),
        ("missing", "line", "null", Outcome::NotThere),
    ] {
        expect(&mut writer, emit(pane, name, data_json), outcome);
    }

    let sent = expect(&mut writer, emit("live", "line", r#"{"line":"one"}"#), Outcome::Done);
    assert_eq!(sent.answer.seq, subscribed.answer.seq);
    let Some(Message::CanvasEvent(delivered)) = app.next_message(zeno_harness::PATIENCE) else {
        panic!("the subscriber did not get a canvas event");
    };
    let event = delivered.event.unwrap();
    assert_eq!((event.pane.as_str(), event.name.as_str()), ("live", "line"));
    assert_eq!(event.data_json, r#"{"line":"one"}"#);
    assert_eq!(delivered.revision, 1);
    assert!(expect(&mut observer, reading("live"), Outcome::Done).events.is_empty());
    assert_eq!(std::fs::read(file(&daemon, "live")).unwrap(), document_bytes);

    assert_eq!(revision(&expect(&mut writer, writing("live", html), Outcome::Done).answer), 2);
    assert!(matches!(app.next_event().event, Some(Event::PaneChanged(_))));
    expect(&mut writer, emit("live", "line", "false"), Outcome::Done);
    assert!(matches!(
        app.next_message(zeno_harness::PATIENCE),
        Some(Message::CanvasEvent(proto::CanvasEvent { revision: 2, .. }))
    ));

    expect(&mut writer, close_request("live"), Outcome::Done);
    expect(&mut writer, emit("live", "line", "null"), Outcome::NotThere);
}

#[test]
fn a_canvas_is_announced_before_its_split_and_writes_publish_the_revision() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    expect(&mut control, subscribe_request(), Outcome::Done);
    let first = markdown("Plan", "First");
    let opened = expect(
        &mut control,
        pane(opening("paper", beside("p1", proto::Side::Right), first.clone())),
        Outcome::Done,
    );
    let Some(Detail::Created(created)) = opened.answer.detail else {
        panic!("expected a callsign");
    };
    // A plugin may finish loading meanwhile, which is an event too.
    let events: Vec<_> = opened
        .events
        .iter()
        .filter_map(|event| event.event.as_ref())
        .filter(|event| !matches!(event, Event::PluginActionsChanged(_)))
        .collect();
    let [Event::PaneOpened(open), Event::TabChanged(_)] = events.as_slice() else {
        panic!("pane must open before its tab names it: {events:?}");
    };
    let pane_record = open.pane.as_ref().unwrap();
    let canvas = pane_record.canvas().unwrap();
    assert_eq!(pane_record.callsign.as_deref(), Some(created.callsign.as_str()));
    assert!(pane_record.quiet);
    assert!(pane_record.parent.is_none());
    assert!(pane_record.directory.is_empty());
    assert_eq!(canvas.opened_by.as_deref(), Some("p1"));
    assert_eq!((canvas.revision, canvas.title.as_str(), canvas.bytes), (1, "Plan", 5));
    assert_eq!(
        read(&mut control, "paper"),
        proto::CanvasRead { revision: 1, document: Some(first), script_errors: None }
    );
    let next = markdown("Revised", "Next");
    let written = expect(&mut control, writing("paper", next.clone()), Outcome::Done);
    assert_eq!(revision(&written.answer), 2);
    assert!(written.events.iter().any(|event| {
        matches!(event.event.as_ref(), Some(Event::PaneChanged(changed))
            if changed.pane.as_ref().and_then(proto::Pane::canvas).is_some_and(|canvas|
                canvas.revision == 2 && canvas.bytes == 4 && canvas.title == "Revised"))
    }));
    assert_eq!(
        read(&mut control, "paper"),
        proto::CanvasRead { revision: 2, document: Some(next), script_errors: None }
    );
}

#[test]
fn a_duplicate_create_and_refused_write_keep_the_original_document() {
    let daemon = daemon();
    let mut control = daemon.connect();
    open(&mut control, "paper", "old");
    let duplicate = pane(opening("paper", in_new_tab("notes"), markdown("duplicate", "new")));
    expect(&mut control, duplicate, Outcome::AlreadySo);
    make(&mut control, create("p1", in_new_tab("t1")));
    for request in [reading("gone"), writing("gone", markdown("", "no"))] {
        expect(&mut control, request, Outcome::NotThere);
    }
    for request in [reading("p1"), writing("p1", markdown("", "no"))] {
        let asked = expect(&mut control, request, Outcome::Refused);
        assert!(asked.answer.reason.contains("canvas"));
    }
    let refused = expect(&mut control, read_request("paper", 0, 1), Outcome::Refused);
    assert!(refused.answer.reason.contains("zeno canvas read"));
    let mut invalid = markdown("", "invalid");
    invalid.body.push(0xff);
    expect(&mut control, writing("paper", invalid), Outcome::Refused);
    for title in ["é".repeat(129), "first\nsecond".into()] {
        let refusal =
            expect(&mut control, writing("paper", markdown(&title, "new")), Outcome::Refused);
        assert!(refusal.answer.reason.contains("title"));
    }
    let mut image = markdown("", "GIF89a\u{1}\0\u{1}\0\0\0\0;");
    image.set_kind(proto::CanvasKind::Image);
    image.image_type = "image/gif".into();
    expect(&mut control, writing("paper", image), Outcome::Refused);
    let original = read(&mut control, "paper");
    assert_eq!(original.revision, 1);
    assert_eq!(original.document.unwrap().body, b"old");
}

#[test]
fn a_canvas_does_not_keep_its_openers_lifetime_or_accept_terminal_verbs() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    open(&mut control, "paper", "notes");
    expect(&mut control, close_request("p1"), Outcome::Done);
    for request in [
        p::Request::Clear(p::Clear { pane: "paper".into(), ..Default::default() }),
        p::Request::Compact(p::Compact { pane: "paper".into(), ..Default::default() }),
        p::Request::Restart(p::Restart { pane: "paper".into(), ..Default::default() }),
        p::Request::Report(p::Report { pane: "paper".into(), ..Default::default() }),
        p::Request::StoreImage(p::StoreImage { pane: "paper".into(), png: Vec::new() }),
        p::Request::Send(p::Send { pane: "paper".into(), text: "no".into(), ..Default::default() }),
    ] {
        let refusal = expect(&mut control, pane(request), Outcome::Refused);
        assert!(refusal.answer.reason.contains("canvas"), "{:?}", refusal.answer);
    }
    assert_eq!(read(&mut control, "paper").document.unwrap().body, b"notes");
}

#[test]
fn a_write_that_fails_before_rename_keeps_the_previous_document_and_revision() {
    let daemon = daemon_with(&[(FAULT, "fail-before-rename")]);
    let mut control = daemon.connect();
    open(&mut control, "paper", "old");
    expect(&mut control, subscribe_request(), Outcome::Done);
    let failed = expect(&mut control, writing("paper", markdown("", "new")), Outcome::Refused);
    assert!(failed.answer.reason.contains("before rename"));
    let about_a_pane = |event: &proto::Event| {
        !matches!(event.event.as_ref(), Some(Event::PluginActionsChanged(_)))
    };
    assert!(!failed.events.iter().any(about_a_pane), "{:?}", failed.events);
    assert_eq!(read(&mut control, "paper").document.unwrap().body, b"old");
    assert_eq!(record(&snapshot(&mut control), "paper").canvas().unwrap().revision, 1);
}

#[test]
fn a_write_with_unknown_durability_publishes_the_revision_it_reads_back() {
    let daemon = daemon_with(&[(FAULT, "fail-after-rename")]);
    let mut control = daemon.connect();
    open(&mut control, "paper", "old");
    expect(&mut control, subscribe_request(), Outcome::Done);
    let failed =
        expect(&mut control, writing("paper", markdown("second", "new")), Outcome::Refused);
    assert!(failed.answer.reason.contains("durability of this write is unknown"));
    assert_eq!(
        failed.answer.detail,
        Some(Detail::CanvasWritten(proto::CanvasWritten { revision: 2, durability_unknown: true }))
    );
    assert!(failed.events.iter().any(|event| {
        matches!(event.event.as_ref(), Some(Event::PaneChanged(changed))
            if changed.pane.as_ref().and_then(proto::Pane::canvas).is_some_and(|canvas|
                canvas.revision == 2 && canvas.title == "second"))
    }));
    assert_eq!(
        read(&mut control, "paper"),
        proto::CanvasRead {
            revision: 2,
            document: Some(markdown("second", "new")),
            script_errors: None
        }
    );
}

#[test]
fn a_daemon_interrupted_before_canvas_rename_keeps_the_previous_file() {
    let mut daemon = daemon_with(&[(FAULT, "exit-before-rename")]);
    let mut control = daemon.connect();
    open(&mut control, "paper", "old");
    let path = file(&daemon, "paper");
    let before = std::fs::read(&path).unwrap();
    control.send(writing("paper", markdown("", "new")));
    assert_eq!(daemon.wait_for_exit().code(), Some(97));
    assert_eq!(std::fs::read(path).unwrap(), before);
}

fn wait_for_write(daemon: &Daemon) {
    let path = daemon.socket_path().with_extension("canvas-pause");
    until_file(&path, "the canvas write to pause at rename");
}

fn resume_write(daemon: &Daemon) {
    let path = daemon.socket_path().with_extension("canvas-resume");
    std::fs::write(path, []).unwrap();
}

fn wait_in_log(control: &mut Control, event: &str) {
    let lines = control.logged_until(event, zeno_harness::PATIENCE);
    assert!(lines.iter().any(|line| line.line.contains(event)), "{event} never arrived");
}

fn answer(control: &mut Control, id: u64) -> proto::Answer {
    let Some(proto::control_message::Message::Answer(answer)) =
        control.next_message(zeno_harness::PATIENCE)
    else {
        panic!("expected answer {id}");
    };
    assert_eq!(answer.id, id);
    answer
}

#[test]
fn overlapping_writers_get_successive_revisions_and_the_last_document_wins() {
    let daemon = daemon_with(&[(FAULT, "pause-before-rename")]);
    let mut first = daemon.connect();
    open(&mut first, "paper", "first");
    let mut logging = following(&daemon);
    let id = first.send(writing("paper", markdown("second", "2")));
    wait_for_write(&daemon);
    let mut second = daemon.connect();
    let other = second.send(writing("paper", markdown("third", "3")));
    wait_in_log(&mut logging, "daemon.canvas.document_wait");
    let mut observer = daemon.connect();
    assert_eq!(record(&snapshot(&mut observer), "paper").canvas().unwrap().revision, 1);
    resume_write(&daemon);
    assert_eq!(revision(&answer(&mut first, id)), 2);
    assert_eq!(revision(&answer(&mut second, other)), 3);
    assert_eq!(read(&mut observer, "paper").document.unwrap().body, b"3");
}

#[test]
fn closing_a_canvas_waits_for_its_admitted_write() {
    let daemon = daemon_with(&[(FAULT, "pause-before-rename")]);
    let mut writer = daemon.connect();
    open(&mut writer, "paper", "first");
    let mut observer = daemon.connect();
    expect(&mut observer, subscribe_request(), Outcome::Done);
    let mut logging = following(&daemon);
    let id = writer.send(writing("paper", markdown("second", "2")));
    wait_for_write(&daemon);
    let mut close = daemon.connect();
    let closing = close.send(close_request("paper"));
    wait_in_log(&mut logging, "daemon.canvas.exclusive_wait");
    assert!(snapshot(&mut daemon.connect()).panes.iter().any(|pane| pane.pane == "paper"));
    resume_write(&daemon);
    assert_eq!(revision(&answer(&mut writer, id)), 2);
    assert_eq!(answer(&mut close, closing).outcome(), Outcome::Done);
    let mut updated = observer.next_event();
    // The built-in plugins publish their actions once they have loaded, whenever that is.
    while matches!(updated.event, Some(Event::PluginActionsChanged(_))) {
        updated = observer.next_event();
    }
    assert!(matches!(updated.event, Some(Event::PaneChanged(_))), "{updated:?}");
    assert!(snapshot(&mut daemon.connect()).panes.is_empty());
}

#[test]
fn stopping_waits_for_the_first_canvas_create_and_its_answer() {
    let mut daemon = daemon_with(&[(FAULT, "pause-before-create-rename")]);
    let mut creator = daemon.connect();
    let mut logging = following(&daemon);
    let opened = creator.send(pane(opening("paper", in_new_tab("notes"), markdown("", "first"))));
    wait_for_write(&daemon);
    let mut stop = daemon.connect();
    let stopped = stop.send(session(session_request::Request::Stop(session_request::Stop {})));
    wait_in_log(&mut logging, "daemon.canvas.exclusive_wait");
    resume_write(&daemon);
    assert_eq!(answer(&mut creator, opened).outcome(), Outcome::Done);
    assert_eq!(answer(&mut stop, stopped).outcome(), Outcome::Done);
    assert!(daemon.wait_for_exit().success());
}

fn saved_state(daemon: &Daemon) -> serde_json::Value {
    serde_json::from_str(&written(&crate::persistence::state_file(daemon))).unwrap()
}

#[test]
fn terminal_and_canvas_sidebar_exclusion_survives_restart_and_reopen() {
    use crate::persistence::{stop, until_restored};
    use crate::reopen::{close, reopened};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("ordinary", in_new_tab("t1")));
    let mut terminal = create("scratch", beside("ordinary", proto::Side::Down));
    terminal.show_in_sidebar = Some(false);
    make(&mut control, terminal);
    let p::Request::CreateCanvas(mut canvas) =
        opening("paper", beside("ordinary", proto::Side::Right), markdown("Plan", "notes"))
    else {
        unreachable!()
    };
    canvas.show_in_sidebar = Some(false);
    expect(&mut control, pane(p::Request::CreateCanvas(canvas)), Outcome::Done);
    close(&mut control, "paper");
    stop(&mut daemon, &mut control);

    daemon.restart();
    let mut control = daemon.connect();
    let after = until_restored(&mut control, 2);
    assert_eq!(record(&after, "ordinary").show_in_sidebar, None);
    assert_eq!(record(&after, "scratch").show_in_sidebar, Some(false));
    assert_eq!(reopened(&mut control, "paper", "fresh").pane, "paper");
    assert_eq!(record(&snapshot(&mut control), "paper").show_in_sidebar, Some(false));
}

#[test]
fn a_mixed_tab_restores_the_latest_canvas_and_reopens_it_in_place() {
    use crate::persistence::{stop, until_restored, until_saved};
    use crate::reopen::{close, reopened};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    expect(
        &mut control,
        pane(opening("paper", beside("p1", proto::Side::Right), markdown("Plan", "first"))),
        Outcome::Done,
    );
    let latest = markdown("Latest", "the revised bytes");
    expect(&mut control, writing("paper", latest.clone()), Outcome::Done);
    let before = snapshot(&mut control);
    let before_record = record(&before, "paper");

    stop(&mut daemon, &mut control);
    assert!(file(&daemon, "paper").is_file());
    let state = saved_state(&daemon);
    assert_eq!(state["version"], state_format(3));
    let saved = &state["panes"][1];
    assert_eq!(saved["canvas"]["opened_by"], "p1");
    assert!(saved.get("grid").is_none());
    assert!(saved.get("cwd").is_none());

    daemon.restart();
    let mut control = daemon.connect();
    let after = until_restored(&mut control, 2);
    let after_record = record(&after, "paper");
    assert_eq!(after.tabs, before.tabs);
    assert_eq!(after_record.canvas(), before_record.canvas());
    assert_eq!(
        (&after_record.name, &after_record.callsign),
        (&before_record.name, &before_record.callsign)
    );
    assert!(after_record.quiet);
    assert_eq!(
        read(&mut control, "paper"),
        proto::CanvasRead { revision: 2, document: Some(latest.clone()), script_errors: None }
    );

    close(&mut control, "paper");
    until_saved(&daemon, "closed_panes");
    let state = saved_state(&daemon);
    assert_eq!(state["version"], state_format(3), "a remembered canvas also sets the format floor");
    assert_eq!(state["closed_panes"][0]["pane"]["canvas"]["opened_by"], "p1");
    assert!(file(&daemon, "paper").is_file());
    let back = reopened(&mut control, before_record.callsign.as_deref().unwrap(), "reopened");
    assert_eq!(
        (&*back.pane, &*back.tab, back.made_tab, back.resumed),
        ("paper", "t1", false, false)
    );
    assert_eq!(snapshot(&mut control).tabs, before.tabs);
    assert_eq!(
        read(&mut control, "paper"),
        proto::CanvasRead { revision: 2, document: Some(latest), script_errors: None }
    );
}

/// A URL canvas is a document like the others: its URL is checked when it is made and when it
/// is written, a refused write keeps the one it had, and it comes back from a restart and a
/// reopen with the URL it was last given.
#[test]
fn a_url_canvas_keeps_its_url_through_a_restart_and_a_reopen() {
    use crate::persistence::{stop, until_restored, until_saved};
    use crate::reopen::{close, reopened};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let beside_p1 = || beside("p1", proto::Side::Right);
    for bad in ["ftp://example.com/", "https://user:word@example.com/", "example.com"] {
        let refused =
            expect(&mut control, pane(opening("web", beside_p1(), url(bad))), Outcome::Refused);
        assert!(
            refused.answer.reason.starts_with("a URL canvas takes an http:// or https:// URL: "),
            "{}",
            refused.answer.reason
        );
        assert!(!refused.answer.reason.contains("word"));
    }
    let first = url("https://example.com/first");
    expect(&mut control, pane(opening("web", beside_p1(), first.clone())), Outcome::Done);
    assert_eq!(
        record(&snapshot(&mut control), "web").canvas().map(proto::Canvas::kind),
        Some(proto::CanvasKind::Url)
    );
    expect(&mut control, writing("web", url("file:///etc/hosts")), Outcome::Refused);
    assert_eq!(
        read(&mut control, "web"),
        proto::CanvasRead { revision: 1, document: Some(first), script_errors: None }
    );
    let on = |document| proto::CanvasDocument { daemon: "another".into(), ..document };
    expect(&mut control, writing("web", on(markdown("", "text"))), Outcome::Refused);
    let latest = on(url("http://localhost:3000/app?tab=2#top"));
    expect(&mut control, writing("web", latest.clone()), Outcome::Done);
    let callsign = record(&snapshot(&mut control), "web").callsign.clone().unwrap();

    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    let after = until_restored(&mut control, 2);
    let canvas = record(&after, "web").canvas().cloned().unwrap();
    assert_eq!((canvas.kind(), &*canvas.daemon), (proto::CanvasKind::Url, "another"));
    let kept = proto::CanvasRead { revision: 2, document: Some(latest), script_errors: None };
    assert_eq!(read(&mut control, "web"), kept);

    close(&mut control, "web");
    until_saved(&daemon, "closed_panes");
    assert_eq!(reopened(&mut control, &callsign, "reopened").pane, "web");
    assert_eq!(read(&mut control, "web"), kept);
}

#[test]
fn a_conversation_moves_and_survives_handoff_restart_and_reopen() {
    use crate::persistence::{stop, until_restored};
    use crate::reopen::{close, reopened};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    expect(
        &mut control,
        pane(opening("paper", beside("p1", proto::Side::Right), markdown("Notes", "draft"))),
        Outcome::Done,
    );
    let home = crate::support::daemon();
    let source = home.api().welcome().machine.as_ref().unwrap().source.clone().unwrap();
    let target = proto::ConversationTarget { daemon: source.daemon, group: "review".into() };
    expect(
        &mut control,
        pane(p::Request::CreateConversation(p::CreateConversation {
            pane: "discussion".into(),
            placement: Some(beside("paper", proto::Side::Down)),
            conversation: Some(target.clone()),
            ..Default::default()
        })),
        Outcome::Done,
    );
    let refused = expect(
        &mut control,
        pane(p::Request::Read(p::Read { pane: "discussion".into(), ..Default::default() })),
        Outcome::Refused,
    );
    assert!(refused.answer.reason.contains("conversation and has no terminal"));
    expect(
        &mut control,
        pane(p::Request::Resize(p::Resize {
            pane: "discussion".into(),
            direction: proto::Side::Up.into(),
            fraction: Some(0.1),
        })),
        Outcome::Done,
    );
    let before = snapshot(&mut control);
    expect(
        &mut control,
        pane(p::Request::Move(p::Move {
            pane: "discussion".into(),
            placement: Some(in_new_hidden_tab("hidden")),
        })),
        Outcome::Done,
    );
    let hidden = snapshot(&mut control);
    assert!(hidden.tabs.iter().any(|tab| tab.tab == "hidden" && tab.hidden));
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");
    let mut control = daemon.connect();
    assert_eq!(snapshot(&mut control).tabs, hidden.tabs);

    stop(&mut daemon, &mut control);
    assert_eq!(saved_state(&daemon)["version"], state_format(4));
    daemon.restart();
    let mut control = daemon.connect();
    let restored = until_restored(&mut control, 3);
    assert_eq!(restored.tabs, hidden.tabs);
    assert_eq!(record(&restored, "discussion").conversation(), Some(&target));
    let published = crate::api_panes::current_pane(&daemon, "discussion");
    assert_ne!(published.source.as_ref().unwrap().daemon, target.daemon);
    let conversation = published.conversation().unwrap();
    assert_eq!((&conversation.daemon, &conversation.group), (&target.daemon, &target.group));
    let callsign = record(&restored, "discussion").callsign.as_deref().unwrap();
    assert_eq!(record(&before, "discussion").callsign.as_deref(), Some(callsign));
    expect(
        &mut control,
        tab(proto::tab_request::Request::SetHidden(proto::tab_request::SetHidden {
            tab: "hidden".into(),
            hidden: false,
            label: None,
        })),
        Outcome::Done,
    );
    assert_eq!(snapshot(&mut control).tabs, before.tabs);
    close(&mut control, "discussion");
    let reopened = reopened(&mut control, callsign, "reopened");
    assert_eq!((&*reopened.pane, &*reopened.tab, reopened.made_tab), ("discussion", "t1", false));
    let after = snapshot(&mut control);
    assert_eq!(
        record(&after, "discussion").conversation(),
        record(&before, "discussion").conversation()
    );
    assert_eq!(after.tabs, before.tabs);
    assert_eq!(read(&mut control, "paper").revision, 1);
}

#[test]
fn the_api_reopens_a_canvas_remembered_from_a_previous_run() {
    use crate::persistence::{stop, until_restored};
    use crate::reopen::close;

    let mut daemon = daemon();
    let mut control = daemon.connect();
    open(&mut control, "paper", "retained");
    close(&mut control, "paper");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    assert_eq!(until_restored(&mut control, 0).closed[0].pane, "paper");
    let mut api = daemon.api();
    let reopen = on_pane(api::pane_request::Request::Reopen(api::ReopenPane {
        pane: "paper".into(),
        operation: "reopen-paper".into(),
        ..Default::default()
    }));
    let opened = api.ask(reopen.clone());
    assert_eq!(opened.outcome(), api::Outcome::Done, "{:?}", opened.answer);
    let Some(api::answer::Detail::Made(made)) = opened.answer.detail.as_ref() else {
        panic!("pane.reopen returned {:?}", opened.answer);
    };
    assert_eq!(made.pane, "paper");
    assert_eq!(api.ask(reopen).answer.detail, opened.answer.detail);
    assert_eq!(read(&mut control, "paper").document.unwrap().body, b"retained");
}

#[test]
fn closing_without_reopen_keeps_a_canvas_until_the_state_save_succeeds() {
    use crate::persistence::{state_file, until_saved};
    use crate::reopen::close;

    let daemon = daemon();
    let mut control = daemon.connect();
    open(&mut control, "paper", "retained");
    until_saved(&daemon, "paper");
    let temporary = state_file(&daemon).with_extension("json.tmp");
    assert!(!temporary.exists());
    std::fs::create_dir(&temporary).unwrap();
    let mut log = following(&daemon);
    let set = proto::SetReopenClosed { minutes: 0 };
    expect(&mut control, session(session_request::Request::SetReopenClosed(set)), Outcome::Done);
    close(&mut control, "paper");
    wait_in_log(&mut log, "daemon.state.not_written");
    assert!(snapshot(&mut control).closed.is_empty());
    assert!(file(&daemon, "paper").is_file());
    assert_eq!(saved_state(&daemon)["version"], state_format(3));

    std::fs::remove_dir(temporary).unwrap();
    let set = proto::SetScrollback { bytes: Some(1_000_000) };
    expect(&mut control, session(session_request::Request::SetScrollback(set)), Outcome::Done);
    until("unreferenced document to be collected", || !file(&daemon, "paper").exists(), ());
    assert_eq!(saved_state(&daemon)["version"], 1);
}

#[test]
fn the_oldest_remembered_canvas_is_collected_when_evicted() {
    use crate::persistence::until_saved;
    use crate::reopen::close;

    let daemon = daemon();
    let mut control = daemon.connect();
    open(&mut control, "paper", "first");
    close(&mut control, "paper");
    until_saved(&daemon, "closed_panes");
    assert!(file(&daemon, "paper").exists());
    for index in 0..proto::CLOSED_PANES_KEPT {
        let name = format!("canvas-{index}");
        open(&mut control, &name, "new");
        close(&mut control, &name);
    }
    until("evicted document to be collected", || !file(&daemon, "paper").exists(), ());
    assert!(file(&daemon, "canvas-0").exists());
    assert_eq!(snapshot(&mut control).closed.len(), proto::CLOSED_PANES_KEPT);
}

#[test]
fn a_canvas_file_is_collected_when_its_reopen_deadline_passes() {
    use crate::persistence::stop;
    use crate::reopen::close;
    use std::time::Duration;

    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    open(&mut control, "paper", "first");
    close(&mut control, "paper");
    stop(&mut daemon, &mut control);
    daemon.restart();
    daemon.advance(Duration::from_mins(59));
    assert_eq!(snapshot(&mut daemon.connect()).closed[0].pane, "paper");
    assert!(file(&daemon, "paper").is_file());
    daemon.advance(Duration::from_mins(1));
    assert!(!file(&daemon, "paper").exists(), "collected without a request");
    assert!(snapshot(&mut daemon.connect()).closed.is_empty());
    assert_eq!(saved_state(&daemon)["version"], 1);
}

#[test]
fn a_startup_sweep_needs_a_readable_state_or_confirmed_absence() {
    use crate::persistence::{state_file, stop, until_restored};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    open(&mut control, "paper", "retained");
    stop(&mut daemon, &mut control);
    let state = state_file(&daemon);
    let known = written(&state);
    let document = file(&daemon, "paper");
    let orphan = file(&daemon, "orphan");
    std::fs::copy(&document, &orphan).unwrap();
    std::fs::write(file(&daemon, "other"), "leave me alone").unwrap();

    std::fs::write(&state, "unreadable state data").unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    assert!(snapshot(&mut control).panes.is_empty());
    assert!(document.is_file() && orphan.is_file());
    stop(&mut daemon, &mut control);

    let aside = std::fs::read_dir(daemon.root())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name().unwrap().to_string_lossy().starts_with("daemon.state.json.corrupt-")
        })
        .unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    assert!(snapshot(&mut control).panes.is_empty());
    assert!(document.is_file() && orphan.is_file());
    let log = written(&daemon.root().join("daemon.log"));
    assert!(log.contains("daemon.canvas.collection_off"));
    assert!(log.contains(aside.file_name().unwrap().to_str().unwrap()));
    stop(&mut daemon, &mut control);

    std::fs::remove_file(aside).unwrap();
    std::fs::write(&state, known).unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    assert!(!orphan.exists());
    assert_eq!(read(&mut control, "paper").document.unwrap().body, b"retained");
    stop(&mut daemon, &mut control);

    std::fs::remove_file(state).unwrap();
    daemon.restart();
    assert!(snapshot(&mut daemon.connect()).panes.is_empty());
    assert!(!document.exists());
    assert_eq!(std::fs::read(file(&daemon, "other")).unwrap(), b"leave me alone");
}

#[test]
fn a_recovery_copy_preserves_the_documents_it_names_after_restart() {
    use crate::persistence::{state_file, stop, until_restored};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    open(&mut control, "paper", "recover this");
    stop(&mut daemon, &mut control);
    let state = state_file(&daemon);
    let document = file(&daemon, "paper");
    let temporary = file(&daemon, ".away");
    std::fs::rename(&document, &temporary).unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    until("restore to finish without its missing canvas", || !snapshot(&mut control).restoring, ());
    assert!(snapshot(&mut control).panes.is_empty());
    std::fs::rename(temporary, &document).unwrap();
    open(&mut control, "other", "unrelated");
    until(
        "the replacement state to be written",
        || {
            let saved = saved_state(&daemon);
            saved["panes"][0]["pane"] == "other"
        },
        (),
    );
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    assert!(document.is_file());
    until_restored(&mut control, 1);
    assert_eq!(read(&mut control, "other").document.unwrap().body, b"unrelated");
    stop(&mut daemon, &mut control);
    assert!(written(&state).contains("other"));
}

fn shell_pid(daemon: &Daemon, marker: &str) -> u32 {
    let mut input = zeno_harness::Input::connect(daemon.socket_path());
    let file = daemon.root().join(marker);
    let send = proto::input_event::Send {
        text: format!("echo $$ > '{}'", file.display()),
        enter: true,
        ..Default::default()
    };
    input.send("p1", proto::input_event::Input::Send(send));
    written(&file).trim().parse().unwrap()
}

#[test]
fn a_mixed_handoff_waits_for_the_canvas_write_and_keeps_the_terminal_process() {
    let mut daemon = daemon_with(&[(FAULT, "pause-before-rename")]);
    let mut writer = daemon.connect();
    open(&mut writer, "paper", "first");
    make(&mut writer, create("p1", beside("paper", proto::Side::Right)));
    let old_shell = shell_pid(&daemon, "shell-before");
    let old_daemon = daemon.pid();
    let before = snapshot(&mut writer);
    let mut logging = following(&daemon);
    let latest = markdown("Second", "the accepted write");
    let write = writer.send(writing("paper", latest.clone()));
    wait_for_write(&daemon);

    let replacement = daemon.start_replacing(None);
    wait_in_log(&mut logging, "daemon.handoff.canvas_wait");
    let mut observer = daemon.connect();
    let refused = expect(
        &mut observer,
        writing("paper", markdown("", "asked after replacement began")),
        Outcome::Refused,
    );
    assert!(refused.answer.reason.contains("handing its panes"), "{:?}", refused.answer);
    resume_write(&daemon);
    assert_eq!(revision(&answer(&mut writer, write)), 2);
    let replaced = daemon.finish_replacing(replacement);
    assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");

    let mut control = daemon.connect();
    let after = snapshot(&mut control);
    assert_ne!(daemon.pid(), old_daemon);
    assert_eq!(after.tabs, before.tabs);
    assert_eq!(
        after.panes.iter().map(|pane| pane.pane.as_str()).collect::<Vec<_>>(),
        ["paper", "p1"],
    );
    assert_eq!(
        read(&mut control, "paper"),
        proto::CanvasRead { revision: 2, document: Some(latest), script_errors: None }
    );
    assert_eq!(shell_pid(&daemon, "shell-after"), old_shell);
    assert!(file(&daemon, "paper").is_file());
}

#[test]
fn handoff_to_an_older_protocol_refuses_live_and_remembered_canvases() {
    use crate::reopen::{close, reopened};

    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "accept-1.16")]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    expect(
        &mut control,
        pane(opening("paper", beside("p1", proto::Side::Right), markdown("", "retained"))),
        Outcome::Done,
    );
    let pid = daemon.pid();
    for state in ["live", "remembered"] {
        if state == "remembered" {
            close(&mut control, "paper");
        }
        let refused = daemon.replace(None);
        assert_eq!(refused.outcome(), Outcome::Refused, "{state}: {refused:?}");
        let needed = if on_a_copy() { "1.32" } else { "1.17" };
        let needed = format!("handoff protocol {needed}");
        assert!(refused.reason.contains(&needed), "{refused:?}");
        assert!(refused.reason.contains("1.16"), "{refused:?}");
        assert_eq!(daemon.pid(), pid);
        assert!(file(&daemon, "paper").is_file());
    }
    reopened(&mut control, "paper", "reopened");
    assert_eq!(read(&mut control, "paper").document.unwrap().body, b"retained");
}

#[test]
fn a_successor_that_fails_before_serving_never_takes_a_canvas_write() {
    use std::io::{ErrorKind, Read as _};
    use std::time::Duration;

    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-serving")]);
    let mut predecessor = daemon.connect();
    open(&mut predecessor, "paper", "kept");
    let old_pid = daemon.pid();
    let replacement = daemon.start_replacing(None);
    let successor = daemon.paused();
    assert_ne!(successor.cast_unsigned(), old_pid);

    let mut client = pending_control(&daemon);
    client.set_read_timeout(Some(Duration::from_millis(250))).unwrap();
    let error = client.read(&mut [0]).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut), "{error}");

    // SAFETY: this pid is the successor this test's daemon started and paused.
    assert_eq!(unsafe { libc::kill(successor, libc::SIGKILL) }, 0);
    let refused = daemon.finish_replacing(replacement);
    assert_eq!(refused.outcome(), Outcome::Refused, "{refused:?}");

    client.set_read_timeout(Some(zeno_harness::PATIENCE)).unwrap();
    let welcomed: proto::HelloAnswer = proto::connection::receive(&mut client).unwrap().unwrap();
    let Some(proto::hello_answer::Answer::Welcome(welcome)) = welcomed.answer else {
        panic!("expected a welcome on the held connection: {welcomed:?}");
    };
    assert_eq!(welcome.pid, old_pid);
    assert_eq!(read(&mut predecessor, "paper").revision, 1);
    let written = expect(&mut predecessor, writing("paper", markdown("", "next")), Outcome::Done);
    assert_eq!(revision(&written.answer), 2);
    assert_eq!(read(&mut predecessor, "paper").document.unwrap().body, b"next");
}

fn pending_control(daemon: &Daemon) -> std::os::unix::net::UnixStream {
    let mut client = std::os::unix::net::UnixStream::connect(daemon.socket_path()).unwrap();
    client.set_read_timeout(Some(zeno_harness::PATIENCE)).unwrap();
    proto::connection::send(
        &mut client,
        &proto::Hello {
            protocol: Some(proto::version::PROTOCOL),
            kind: proto::ConnectionKind::Control.into(),
            client: "canvas handoff test".into(),
        },
    )
    .unwrap();
    client
}

#[test]
fn a_stop_queued_at_handoff_keeps_a_canvas_the_predecessor_never_saved() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-serving")]);
    let state_path = crate::persistence::state_file(&daemon);
    let temporary = state_path.with_extension("json.tmp");
    std::fs::create_dir(&temporary).unwrap();
    let mut predecessor = daemon.connect();
    open(&mut predecessor, "paper", "keep this");
    let replace = session_request::Replace { program: None, data: Some(daemon_data().into()) };
    let replacing = predecessor.send(session(session_request::Request::Replace(replace)));
    let successor = daemon.paused();
    assert!(!state_path.exists());
    std::fs::remove_dir(temporary).unwrap();

    let mut client = pending_control(&daemon);
    let stop = proto::Request {
        id: 1,
        service: Some(session(session_request::Request::Stop(session_request::Stop {}))),
    };
    proto::connection::send(&mut client, &stop).unwrap();
    daemon.resume();

    let welcomed: proto::HelloAnswer = proto::connection::receive(&mut client).unwrap().unwrap();
    let Some(proto::hello_answer::Answer::Welcome(welcome)) = welcomed.answer else {
        panic!("expected a welcome: {welcomed:?}");
    };
    assert_eq!(welcome.pid, successor.cast_unsigned());
    let stopped: proto::ControlMessage = proto::connection::receive(&mut client).unwrap().unwrap();
    assert!(
        matches!(stopped.message, Some(proto::control_message::Message::Answer(answer)) if answer.outcome() == Outcome::Done)
    );
    assert_eq!(answer(&mut predecessor, replacing).outcome(), Outcome::Done);
    daemon.wait_for_exit();
    daemon.served_by(successor);
    daemon.wait_for_exit();
    let state = saved_state(&daemon);
    assert_eq!(state["version"], state_format(3));
    assert_eq!(state["panes"][0]["pane"], "paper");
    assert!(file(&daemon, "paper").is_file());
    daemon.restart();
    let mut control = daemon.connect();
    crate::persistence::until_restored(&mut control, 1);
    assert_eq!(read(&mut control, "paper").document.unwrap().body, b"keep this");
}

fn msg(
    caller: &proto::msg_request::Caller,
    asked: proto::msg_request::Request,
) -> proto::request::Service {
    proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(caller.clone()),
        request: Some(asked),
    })
}

fn refusal(asked: &Asked) -> &str {
    match &asked.answer.detail {
        Some(Detail::Msg(answer)) => &answer.refusal,
        other => panic!("a msg request answered with {other:?}: {}", asked.answer.reason),
    }
}

/// Nobody is in a canvas to read a message, so one posted to it, or a group it is added to,
/// would wait on it for good. Each is refused in words that say what a canvas takes instead,
/// from the person and from an agent, by the canvas's id and by its callsign.
#[test]
fn a_post_addressed_to_a_canvas_is_refused() {
    use proto::msg_request::{Caller, GroupMembers, Join, Post, Request as Asked};
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    open(&mut control, "paper", "notes");
    let callsign = record(&snapshot(&mut control), "paper").callsign.clone().unwrap();
    let agent = Caller { pane: Some("p1".into()), ..Caller::default() };
    let joining = Asked::Join(Join { name: None, group: Some("crew".into()) });
    expect(&mut control, msg(&agent, joining), Outcome::Done);
    let words = format!("pane {callsign} is a canvas; update it with zeno canvas write");

    for to in ["paper", callsign.as_str()] {
        for caller in [&Caller::default(), &agent] {
            let post = Post { to: vec![to.into()], body: "hello".into(), ..Default::default() };
            let refused = expect(&mut control, msg(caller, Asked::Post(post)), Outcome::Refused);
            assert_eq!(refusal(&refused), "addressed_canvas");
            assert_eq!(refused.answer.reason, words);
        }
        let adding =
            GroupMembers { group: "crew".into(), add: vec![to.into()], remove: Vec::new() };
        let adding = msg(&agent, Asked::GroupMembers(adding));
        let refused = expect(&mut control, adding, Outcome::Refused);
        assert_eq!(refused.answer.reason, words);
    }
}

#[test]
fn a_post_addressed_to_a_linked_canvas_says_it_is_a_canvas() {
    use proto::msg_request::{Caller, Post, Request};

    let near = daemon();
    let far = daemon();
    let mut control = far.connect();
    open(&mut control, "paper", "notes");
    let canvas = callsign(&mut control, "paper");
    let _hold = crate::linked::link(&near, &far, &mut following(&near), 1);
    let asked = Request::Post(Post {
        body: "hello".into(),
        to: vec![format!("{canvas}@far")],
        ..Default::default()
    });
    let refused = expect(&mut near.connect(), msg(&Caller::default(), asked), Outcome::Refused);
    assert_eq!(refusal(&refused), "addressed_canvas", "{refused:?}");
    assert!(refused.answer.reason.contains("is a canvas"), "{refused:?}");
}

#[test]
fn a_canvas_that_posted_is_not_listed_as_a_participant() {
    use proto::msg_answer::Answer;
    use proto::msg_request::{Caller, Request, Who};

    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    expect(&mut control, from_canvas(posting("form", "hello")), Outcome::Done);
    let asked = msg(&Caller::default(), Request::Who(Who { group: None }));
    let listed = expect(&mut control, asked, Outcome::Done);
    let Some(Detail::Msg(proto::MsgAnswer { answer: Some(Answer::Members(members)), .. })) =
        listed.answer.detail
    else {
        panic!("expected members: {listed:?}");
    };
    assert!(members.members.iter().any(|member| member.name == "p1"));
    assert!(members.members.iter().all(|member| member.name != "form"), "{members:?}");
}

#[test]
fn a_post_between_callsigns_reaches_the_two_panes() {
    use proto::msg_answer::Answer;
    use proto::msg_request::{Caller, Post, Request};

    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");
    daemon.run_agent("p2");
    let in_pane = |pane: &str| Caller { pane: Some(pane.into()), ..Caller::default() };
    let between = vec![callsign(&mut control, "p1"), callsign(&mut control, "p2")];
    let groups: Vec<String> = ["first", "second"]
        .into_iter()
        .map(|body| {
            let post = Request::Post(Post {
                between: between.clone(),
                body: body.into(),
                ..Default::default()
            });
            let asked = expect(&mut control, msg(&in_pane("p1"), post), Outcome::Done);
            let Some(Detail::Msg(proto::MsgAnswer {
                answer: Some(Answer::Posted(posted)), ..
            })) = asked.answer.detail
            else {
                panic!("expected a post: {asked:?}");
            };
            posted.group
        })
        .collect();
    assert_eq!(groups[0], groups[1]);
    let posts = unread(&mut control, &in_pane("p2"));
    assert_eq!(posts.iter().map(|post| post.3.as_str()).collect::<Vec<_>>(), ["first", "second"]);
}

#[test]
fn a_post_between_callsigns_reaches_the_qualified_pane_on_the_link() {
    use proto::msg_request::{Caller, Post, Request};

    let near = Daemon::start_detecting();
    let far = Daemon::start_detecting();
    let mut sending = near.connect();
    let mut receiving = far.connect();
    make(&mut sending, create("p1", in_new_tab("t1")));
    make(&mut receiving, create("p2", in_new_tab("t2")));
    near.run_agent("p1");
    far.run_agent("p2");
    let _hold = crate::linked::link(&near, &far, &mut following(&near), 1);
    let between =
        vec![callsign(&mut sending, "p1"), format!("{}@far", callsign(&mut receiving, "p2"))];
    let in_pane = |pane: &str| Caller { pane: Some(pane.into()), ..Caller::default() };
    let said =
        Request::Post(Post { between, body: "across the link".into(), ..Default::default() });
    expect(&mut sending, msg(&in_pane("p1"), said), Outcome::Done);
    let posts = unread(&mut receiving, &in_pane("p2"));
    assert_eq!(posts.iter().map(|post| post.3.as_str()).collect::<Vec<_>>(), ["across the link"]);
}

pub(crate) fn html(text: &str) -> proto::CanvasDocument {
    proto::CanvasDocument { kind: proto::CanvasKind::Html.into(), ..markdown("Form", text) }
}

pub(crate) fn url(address: &str) -> proto::CanvasDocument {
    proto::CanvasDocument { kind: proto::CanvasKind::Url.into(), ..markdown("Docs", address) }
}

/// Opens the canvas `name` beside nothing, as the pane `opener` asked for it.
pub(crate) fn open_for(
    control: &mut Control,
    name: &str,
    opener: Option<&str>,
    doc: proto::CanvasDocument,
) {
    let p::Request::CreateCanvas(mut create) = opening(name, in_new_tab(name), doc) else {
        unreachable!()
    };
    create.opened_by = opener.map(str::to_string);
    create.name = None;
    expect(control, pane(p::Request::CreateCanvas(create)), Outcome::Done);
}

fn posting(pane: &str, body: &str) -> proto::PostFromCanvas {
    proto::PostFromCanvas { pane: pane.into(), body: body.into(), group: None, delivery: None }
}

struct ChangeCanvasOpener(std::sync::atomic::AtomicBool);

impl zeno_harness::Pump for ChangeCanvasOpener {
    fn carry(&self, mut client: std::os::unix::net::UnixStream, daemon: &std::path::Path) {
        use proto::connection::{receive, send};
        use proto::peer_call::Call;
        use proto::peer_frame::Frame;
        use std::net::Shutdown;
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::Ordering;

        let mut upstream = UnixStream::connect(daemon).unwrap();
        let mut reading = upstream.try_clone().unwrap();
        let mut sending = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reading, &mut sending);
            let _ = sending.shutdown(Shutdown::Both);
        });
        let hello = receive::<proto::Hello>(&mut client).unwrap().unwrap();
        send(&mut upstream, &hello).unwrap();
        while let Ok(Some(mut frame)) = receive::<proto::PeerFrame>(&mut client) {
            if self.0.load(Ordering::Acquire)
                && let Some(Frame::Call(call)) = &mut frame.frame
                && let Some(Call::CanvasPost(post)) = &mut call.call
            {
                post.opener = "p2".into();
            }
            if send(&mut upstream, &frame).is_err() {
                break;
            }
        }
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

#[test]
fn a_link_cannot_change_the_pane_that_opened_a_canvas() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let author = daemon();
    let opener = Daemon::start_detecting();
    let mut reading = opener.connect();
    make(&mut reading, create("p1", in_new_tab("t1")));
    make(&mut reading, create("p2", in_new_tab("t2")));
    opener.run_agent("p1");
    opener.run_agent("p2");
    let mut posting_control = author.connect();
    open_for(&mut posting_control, "paper", Some("p1"), html("<button>Send</button>"));

    let change = Arc::new(ChangeCanvasOpener(AtomicBool::new(false)));
    let relay = zeno_harness::Relay::start(opener.root(), opener.socket_path(), change.clone());
    let _hold = crate::linked::link_at(&author, relay.socket_path(), &mut following(&author), 1);
    let knows_pane = |daemon: &Daemon, pane: &str| {
        daemon
            .api()
            .ask(subscribe_to(&[api::Topic::Panes]))
            .snapshot()
            .panes
            .iter()
            .any(|known| known.pane == pane)
    };
    until(
        "both daemons to read each other's pane records",
        || knows_pane(&author, "p1") && knows_pane(&opener, "paper"),
        || "one daemon has not read the other daemon's pane".into(),
    );
    expect(&mut posting_control, from_canvas(posting("paper", "valid")), Outcome::Done);
    change.0.store(true, Ordering::Release);
    let refused =
        expect(&mut posting_control, from_canvas(posting("paper", "forged")), Outcome::Refused);
    assert!(
        refused.answer.reason.contains("HTML canvas paper")
            && refused.answer.reason.contains("opened by p2"),
        "{refused:?}"
    );
    let in_pane =
        |name: &str| proto::msg_request::Caller { pane: Some(name.into()), ..Default::default() };
    let received = unread(&mut reading, &in_pane("p1"));
    assert_eq!(received.len(), 1, "{received:?}");
    assert_eq!(received[0].3, "valid");
    let messages = opener.api().ask(subscribe_to(&[api::Topic::Messages]));
    assert_eq!(messages.snapshot().groups.len(), 1, "the forged post made a group");
}

fn from_canvas(post: proto::PostFromCanvas) -> proto::request::Service {
    session(session_request::Request::PostFromCanvas(post))
}

fn callsign(control: &mut Control, pane: &str) -> String {
    record(&snapshot(control), pane).callsign.clone().unwrap()
}

/// `p1` with an agent in it, which opened the HTML canvas `form`.
fn an_agent_with_a_form(daemon: &Daemon) -> Control {
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    open_for(&mut control, "form", Some("p1"), html("<button>Send</button>"));
    control
}

/// The posts `caller` has not read, as (author, kind, addressees, body).
fn unread(
    control: &mut Control,
    caller: &proto::msg_request::Caller,
) -> Vec<(String, proto::msg_answer::AuthorKind, Vec<String>, String)> {
    use proto::msg_answer::{Answer, entry::What};
    use proto::msg_request::{Read, Request as Asked};
    let read = msg(caller, Asked::Read(Read { group: None, ..Default::default() }));
    let asked = expect(control, read, Outcome::Done);
    let Some(Detail::Msg(proto::MsgAnswer { answer: Some(Answer::Entries(entries)), .. })) =
        asked.answer.detail
    else {
        panic!("expected entries: {:?}", asked.answer);
    };
    let entries = entries.groups.into_iter().flat_map(|group| group.entries);
    entries
        .filter_map(|entry| match entry.what {
            Some(What::Post(post)) => {
                Some((post.author.clone(), post.author_kind(), post.to.clone(), post.body))
            }
            _ => None,
        })
        .collect()
}

/// A page's post is kept as its canvas's, marked a canvas's, in the group its opener alone is
/// in, and its opener reads it there. The answer says where it went.
#[test]
fn a_canvas_posts_to_the_pane_that_opened_it() {
    use proto::msg_answer::AuthorKind;
    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    let opener = callsign(&mut control, "p1");

    let asked = expect(&mut control, from_canvas(posting("form", "picked: blue")), Outcome::Done);

    let Some(Detail::CanvasPosted(posted)) = asked.answer.detail else {
        panic!("expected where it was posted: {:?}", asked.answer);
    };
    assert_eq!((posted.group.as_str(), posted.seq > 0), (opener.as_str(), true));
    let agent = proto::msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    assert_eq!(
        unread(&mut control, &agent),
        [("form".to_string(), AuthorKind::Canvas, vec!["p1".to_string()], "picked: blue".into())]
    );
    assert!(record(&snapshot(&mut control), "form").canvas().is_some(), "and it is still a canvas");
}

/// A group the opener is in may be named, and the post lands there for its other members too.
/// One the opener is not in is refused as one that does not exist is.
#[test]
fn a_canvas_posts_in_its_openers_groups_and_no_others() {
    use proto::msg_request::{Caller, Join, Request as Asked};
    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p2");
    let opener = callsign(&mut control, "p1");
    let in_pane = |pane: &str| Caller { pane: Some(pane.into()), ..Caller::default() };
    let join = |group: &str| Asked::Join(Join { name: None, group: Some(group.into()) });
    expect(&mut control, msg(&in_pane("p1"), join("crew")), Outcome::Done);
    expect(&mut control, msg(&in_pane("p2"), join("crew")), Outcome::Done);
    expect(&mut control, msg(&in_pane("p2"), join("others")), Outcome::Done);

    let to_crew = proto::PostFromCanvas { group: Some("crew".into()), ..posting("form", "done") };
    let asked = expect(&mut control, from_canvas(to_crew), Outcome::Done);
    let Some(Detail::CanvasPosted(posted)) = asked.answer.detail else { panic!("{asked:?}") };
    assert_eq!(posted.group, "crew");
    let read = unread(&mut control, &in_pane("p2"));
    assert_eq!(read.len(), 1, "{read:?}");
    assert_eq!((read[0].0.as_str(), read[0].2.len(), read[0].3.as_str()), ("form", 0, "done"));

    for group in ["others", "nowhere"] {
        let elsewhere = proto::PostFromCanvas { group: Some(group.into()), ..posting("form", "x") };
        let refused = expect(&mut control, from_canvas(elsewhere), Outcome::Refused);
        assert_eq!(refused.answer.reason, format!("{group} is not a group {opener} is in"));
    }
    assert!(unread(&mut control, &in_pane("p2")).is_empty(), "nothing reached the other group");
}

/// The daemon's socket takes any open pane as a canvas's opener, another canvas included. That
/// canvas's page is told its opener reads nothing, and the opener joins no group.
#[test]
fn a_canvas_opened_by_a_canvas_is_told_its_opener_reads_nothing() {
    use proto::msg_request::{Caller, Groups, Request as Asked};
    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    open_for(&mut control, "inner", Some("form"), html("<button>Send</button>"));
    let form = callsign(&mut control, "form");

    let refused = expect(&mut control, from_canvas(posting("inner", "picked")), Outcome::Refused);

    assert_eq!(
        refused.answer.reason,
        format!("opening pane {form} is a canvas, which reads no messages")
    );
    let person = Caller::default();
    let groups = expect(&mut control, msg(&person, Asked::Groups(Groups {})), Outcome::Done);
    let Some(Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Groups(kept)),
        ..
    })) = groups.answer.detail
    else {
        panic!("expected the groups: {:?}", groups.answer);
    };
    assert!(kept.groups.is_empty(), "a group was made for a canvas: {kept:?}");
}

/// Only an HTML canvas posts: a Markdown canvas, a terminal pane and a pane that is not there
/// are each turned away, a URL canvas among them since its page is the web's, and so is a post with no body, an oversized one, and a delivery that
/// is not one.
#[test]
fn only_an_html_canvas_posts_and_only_a_message() {
    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    open_for(&mut control, "notes", Some("p1"), markdown("Notes", "plain"));
    open_for(&mut control, "web", Some("p1"), url("https://example.com/"));

    for pane in ["notes", "web", "p1"] {
        let refused = expect(&mut control, from_canvas(posting(pane, "hi")), Outcome::Refused);
        assert_eq!(refused.answer.reason, format!("pane {pane} is not an HTML canvas"));
    }
    expect(&mut control, from_canvas(posting("gone", "hi")), Outcome::NotThere);

    let empty = expect(&mut control, from_canvas(posting("form", " ")), Outcome::Refused);
    assert_eq!(empty.answer.reason, "the message is empty");
    let over = "x".repeat(1024 * 1024 + 1);
    let large = expect(&mut control, from_canvas(posting("form", &over)), Outcome::Refused);
    assert_eq!(
        large.answer.reason,
        "the message is 1048577 bytes, over the 1048576 a message may be"
    );
    let odd = proto::PostFromCanvas { delivery: Some("soon".into()), ..posting("form", "hi") };
    let refused = expect(&mut control, from_canvas(odd), Outcome::Refused);
    assert_eq!(refused.answer.reason, "delivery is \"now\" or \"when_idle\"");

    let agent = proto::msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    assert!(unread(&mut control, &agent).is_empty(), "none of them posted anything");
    let waiting =
        proto::PostFromCanvas { delivery: Some("when_idle".into()), ..posting("form", "later") };
    expect(&mut control, from_canvas(waiting), Outcome::Done);
}

/// A canvas nobody's pane opened has nobody to post to, and one whose opener has closed has
/// nobody there to read: each is refused in words a page can show. A closed pane has no
/// callsign left to be called by, so it is named by its id.
#[test]
fn a_canvas_with_no_open_opener_posts_nothing() {
    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    open_for(&mut control, "orphan", None, html("<p>nobody</p>"));

    let refused = expect(&mut control, from_canvas(posting("orphan", "hi")), Outcome::Refused);
    assert_eq!(refused.answer.reason, "canvas has no opening pane");

    expect(&mut control, close_request("p1"), Outcome::Done);
    let refused = expect(&mut control, from_canvas(posting("form", "hi")), Outcome::Refused);
    assert_eq!(refused.answer.reason, "opening pane p1 is closed");
}

/// A program reading the group over the API is told the post is a canvas's too.
#[test]
fn the_api_says_a_post_is_a_canvass() {
    let daemon = Daemon::start_detecting();
    let mut control = an_agent_with_a_form(&daemon);
    let mut program = Api::connect(daemon.socket_path());
    program.subscribe(&[api::Topic::Messages]);

    expect(&mut control, from_canvas(posting("form", "sent")), Outcome::Done);

    let post_of = |event: &api::Event| match &event.event {
        Some(api::event::Event::Logged(logged)) => match logged.entry.as_ref()?.what.as_ref()? {
            api::entry::What::Post(post) => Some(post.clone()),
            _ => None,
        },
        _ => None,
    };
    let logged = program.event_matching("the canvas's post", |event| post_of(event).is_some());
    let post = post_of(&logged).unwrap();
    assert_eq!((post.author.as_str(), post.author_kind()), ("form", api::AuthorKind::Canvas));
}

fn script_error(message: &str, line: u32) -> proto::CanvasScriptError {
    proto::CanvasScriptError {
        kind: proto::canvas_script_error::Kind::Exception.into(),
        message: message.into(),
        line,
        column: 3,
        source: String::new(),
    }
}

fn reporting(
    pane: &str,
    revision: u64,
    errors: Vec<proto::CanvasScriptError>,
) -> proto::request::Service {
    session(session_request::Request::ReportCanvasScriptErrors(proto::ReportCanvasScriptErrors {
        pane: pane.into(),
        revision,
        script_errors: Some(proto::CanvasScriptErrors { errors, truncated: false }),
    }))
}

/// A report is what `read` says of the page until the document changes: the next revision's
/// page has not been drawn, so nothing is known of it, and a report that arrives late for the
/// old one says nothing about the new.
#[test]
fn a_pages_script_errors_are_read_back_until_its_document_is_replaced() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    open_for(&mut control, "form", Some("p1"), html("<script>let = ;</script>"));
    assert_eq!(read(&mut control, "form").script_errors, None, "no window has drawn it");

    expect(&mut control, reporting("form", 1, Vec::new()), Outcome::Done);
    let clean = proto::CanvasScriptErrors::default();
    assert_eq!(read(&mut control, "form").script_errors, Some(clean), "it loaded with none");

    let parse = proto::CanvasScriptError {
        kind: proto::canvas_script_error::Kind::Parse.into(),
        message: "SyntaxError: Unexpected token '='".into(),
        line: 1,
        column: 13,
        source: String::new(),
    };
    let both = vec![parse, script_error("ReferenceError: x", 4)];
    expect(&mut control, reporting("form", 1, both.clone()), Outcome::Done);
    let reported = proto::CanvasScriptErrors { errors: both, truncated: false };
    assert_eq!(read(&mut control, "form").script_errors, Some(reported.clone()));

    expect(&mut control, reporting("form", 2, vec![script_error("early", 1)]), Outcome::Done);
    assert_eq!(
        read(&mut control, "form").script_errors,
        Some(reported.clone()),
        "revision 2 is not it"
    );

    // The same revision drawn again with its scripts off, as after a change of policy.
    let scripts_off =
        proto::ReportCanvasScriptErrors { pane: "form".into(), revision: 1, script_errors: None };
    let scripts_off = session(session_request::Request::ReportCanvasScriptErrors(scripts_off));
    expect(&mut control, scripts_off, Outcome::Done);
    assert_eq!(read(&mut control, "form").script_errors, None, "nothing ran, so nothing is known");
    expect(&mut control, reporting("form", 1, reported.errors.clone()), Outcome::Done);
    assert_eq!(read(&mut control, "form").script_errors, Some(reported));

    expect(&mut control, writing("form", html("<script>let a = 1;</script>")), Outcome::Done);
    assert_eq!(read(&mut control, "form").script_errors, None, "the new page is not drawn yet");
    expect(&mut control, reporting("form", 1, vec![script_error("late", 1)]), Outcome::Done);
    assert_eq!(read(&mut control, "form").script_errors, None, "the old page is gone");
}

/// The errors are a page's own words, so the daemon holds them to a size whatever sent them.
#[test]
fn a_pages_script_errors_are_cut_to_what_the_daemon_keeps() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    open_for(&mut control, "form", Some("p1"), html("<p>hi</p>"));

    let long = proto::CanvasScriptError {
        message: "é".repeat(600),
        source: format!("https://example.com/{}", "a".repeat(3000)),
        ..script_error("", 1)
    };
    let unknown = proto::CanvasScriptError { kind: 0, ..script_error("no kind", 1) };
    let mut many = vec![long, unknown, script_error("again", 2), script_error("again", 2)];
    many.extend((0..30).map(|at| script_error("one of many", 10 + at)));
    expect(&mut control, reporting("form", 1, many), Outcome::Done);

    let kept = read(&mut control, "form").script_errors.expect("the report was kept");
    assert_eq!(kept.errors.len(), 20);
    assert!(kept.truncated);
    assert_eq!(kept.errors[0].message, "é".repeat(512), "1024 bytes, at a character's edge");
    assert_eq!(kept.errors[0].source.len(), 2048);
    assert_eq!(kept.errors[1], script_error("again", 2), "the one with no kind is left out");
    assert_eq!(kept.errors[2], script_error("one of many", 10), "a repeat is kept once");
}

#[test]
fn only_an_html_canvas_takes_a_report_of_script_errors() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    open(&mut control, "notes", "# Plan");

    let markdown = expect(&mut control, reporting("notes", 1, Vec::new()), Outcome::Refused);
    assert_eq!(markdown.answer.reason, "pane notes is not an HTML canvas");
    expect(&mut control, reporting("p1", 1, Vec::new()), Outcome::Refused);
    expect(&mut control, reporting("gone", 1, Vec::new()), Outcome::NotThere);
    assert_eq!(read(&mut control, "notes").script_errors, None);
}
