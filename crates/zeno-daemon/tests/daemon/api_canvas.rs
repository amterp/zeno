use crate::persistence::{stop, until_restored};
use crate::support::*;
use api::{Outcome, Refusal, answer::Detail, event::Event, pane_request::Request};
use proto::pane_request as internal;

fn document(title: &str, body: &str) -> api::CanvasDocument {
    api::CanvasDocument {
        title: title.into(),
        body: body.as_bytes().to_vec(),
        kind: api::CanvasKind::Markdown.into(),
        ..Default::default()
    }
}

fn new_tab() -> api::new_canvas::Placement {
    api::new_canvas::Placement::NewTab(api::new_canvas::NewTab {})
}

fn beside(pane: &str, side: i32, ratio: Option<f32>) -> api::new_canvas::Placement {
    api::new_canvas::Placement::Beside(api::new_canvas::Beside { pane: pane.into(), side, ratio })
}

fn opening(id: &str) -> api::NewCanvas {
    api::NewCanvas {
        operation: id.into(),
        placement: Some(new_tab()),
        document: Some(document("Plan", "original")),
        ..Default::default()
    }
}

fn new_canvas(asked: api::NewCanvas) -> api::request::Request {
    on_pane(Request::NewCanvas(asked))
}

fn write_canvas(pane: &str, doc: Option<api::CanvasDocument>) -> api::request::Request {
    on_pane(Request::WriteCanvas(api::WriteCanvas { pane: pane.into(), document: doc }))
}

fn read_canvas(pane: &str) -> api::request::Request {
    on_pane(Request::ReadCanvas(api::ReadCanvas { pane: pane.into() }))
}

fn made(answer: &api::Answer, outcome: Outcome) -> &api::MadePane {
    assert_eq!(answer.outcome(), outcome, "{answer:?}");
    let Some(Detail::Made(made)) = &answer.detail else {
        panic!("expected the pane id and callsign: {answer:?}");
    };
    made
}

fn read(client: &mut Api, pane: &str) -> api::CanvasRead {
    let read = client.ask(read_canvas(pane));
    assert_eq!(read.outcome(), Outcome::Done, "{:?}", read.answer);
    let Some(Detail::CanvasRead(read)) = read.answer.detail else {
        panic!("expected the document: {:?}", read.answer);
    };
    read
}

fn refusal(asked: ApiAsked, code: Refusal) {
    let answer = asked.answer;
    assert_eq!(answer.outcome(), Outcome::Refused, "{answer:?}");
    assert_eq!(answer.refusal(), code, "{answer:?}");
}

fn changed(event: &api::Event, pane: &str, revision: u64) -> bool {
    matches!(event.event.as_ref(), Some(Event::PaneChanged(change))
        if change.pane.as_ref().is_some_and(|record| record.pane == pane
            && record.canvas().is_some_and(|canvas| canvas.revision == revision)))
}

#[test]
fn the_api_opens_a_canvas_and_both_protocols_see_its_edits() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut author = daemon.api();
    let mut reader = daemon.api();
    author.subscribe(&[api::Topic::Panes]);
    reader.subscribe(&[api::Topic::Panes]);

    let opened = author.ask(new_canvas(api::NewCanvas {
        name: Some("Notes".into()),
        opened_by: Some("p1".into()),
        placement: Some(beside("p1", api::new_canvas::Side::Right.into(), Some(0.35))),
        ..opening("split")
    }));
    let made = made(&opened.answer, Outcome::Done);
    let pane_id = made.pane.as_str();
    assert_eq!(tab_shape(&mut control, "t1"), format!("[p1|{pane_id} 0.35]"));
    let (event, appeared) = opened
        .events
        .iter()
        .find_map(|event| match &event.event {
            Some(Event::PaneAppeared(appeared)) => Some((event, appeared.pane.as_ref().unwrap())),
            _ => None,
        })
        .unwrap();
    assert_eq!(event.correlation, opened.answer.correlation);
    assert_eq!(appeared.pane, pane_id);
    assert_eq!(appeared.name.as_deref(), Some("Notes"));
    assert_eq!(appeared.callsign.as_deref(), Some(made.callsign.as_str()));
    assert_eq!(
        appeared.canvas().cloned(),
        Some(api::Canvas {
            revision: 1,
            title: "Plan".into(),
            kind: api::CanvasKind::Markdown.into(),
            bytes: 8,
            opened_by: Some("p1".into()),
            daemon: String::new()
        })
    );

    let updated = document("Revised", "new text");
    let written = author.ask(write_canvas(pane_id, Some(updated.clone())));
    assert_eq!(written.outcome(), Outcome::Done);
    assert_eq!(
        written.answer.detail,
        Some(Detail::CanvasWritten(api::CanvasWritten { revision: 2 }))
    );
    let event = written.events.iter().find(|event| changed(event, pane_id, 2)).unwrap();
    assert_eq!(event.correlation, written.answer.correlation);
    let other =
        reader.event_matching("the new canvas revision", |event| changed(event, pane_id, 2));
    assert!(other.correlation.is_empty());
    let from_control = expect(
        &mut control,
        pane(internal::Request::ReadCanvas(internal::ReadCanvas { pane: pane_id.into() })),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::CanvasRead(from_control)) = from_control.answer.detail else {
        panic!("expected a control canvas read");
    };
    assert_eq!(from_control.revision, 2);
    assert_eq!(from_control.document.unwrap().body, updated.body);

    let html = proto::CanvasDocument {
        kind: proto::CanvasKind::Html.into(),
        title: "HTML".into(),
        body: b"<b>third</b>".to_vec(),
        ..Default::default()
    };
    expect(
        &mut control,
        pane(internal::Request::WriteCanvas(internal::WriteCanvas {
            pane: pane_id.into(),
            document: Some(html.clone()),
        })),
        proto::Outcome::Done,
    );
    let back = read(&mut author, pane_id);
    let back_doc = back.document.unwrap();
    assert_eq!(back.revision, 3);
    assert_eq!(back_doc.kind(), api::CanvasKind::Html);
    assert_eq!(back_doc.body, html.body);
    assert_eq!(back_doc.title, html.title);
}

#[test]
fn a_new_canvas_uses_the_same_operation_id_across_reconnect_and_restart() {
    let mut daemon = daemon();
    let mut client = daemon.api();
    let request = opening("make-canvas");
    let first = made(&client.ask(new_canvas(request.clone())).answer, Outcome::Done).clone();
    let mut control = daemon.connect();
    let before = snapshot(&mut control);
    assert_eq!(before.tabs.len(), 1);
    assert_eq!(shape(before.tabs[0].root.as_ref().unwrap()), first.pane);
    assert!(!before.tabs[0].hidden);
    drop(client);

    let mut client = daemon.api();
    assert_eq!(made(&client.ask(new_canvas(request.clone())).answer, Outcome::AlreadySo), &first);
    refusal(
        client.ask(new_canvas(api::NewCanvas { name: Some("other".into()), ..request.clone() })),
        Refusal::OperationReused,
    );
    refusal(
        client.ask(new_pane(api::NewPane {
            operation: request.operation.clone(),
            ..Default::default()
        })),
        Refusal::OperationReused,
    );

    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    let mut client = daemon.api();
    assert_eq!(made(&client.ask(new_canvas(request)).answer, Outcome::AlreadySo), &first);
    assert_eq!(until_restored(&mut control, 1).panes[0].pane, first.pane);
}

#[test]
fn an_in_flight_canvas_operation_is_never_started_twice() {
    let daemon = daemon_with(&[("ZENO_DAEMON_CANVAS_FAULT", "pause-before-create-rename")]);
    let mut first = daemon.api();
    let request = new_canvas(opening("one operation"));
    let pending = first.send(request.clone());
    until_file(&daemon.socket_path().with_extension("canvas-pause"), "the create to pause");
    let mut other = daemon.api();
    let repeated = other.ask(request.clone());
    assert_eq!(repeated.outcome(), Outcome::Unknown, "{:?}", repeated.answer);
    assert!(repeated.answer.reason.contains("still being carried out"));
    assert!(snapshot(&mut daemon.connect()).panes.is_empty());

    std::fs::write(daemon.socket_path().with_extension("canvas-resume"), []).unwrap();
    let Some(api::daemon_message::Message::Answer(first)) =
        first.next_message(zeno_harness::PATIENCE)
    else {
        panic!("expected the paused create to answer");
    };
    assert_eq!(first.correlation, pending);
    let repeated = other.ask(request);
    assert_eq!(made(&repeated.answer, Outcome::AlreadySo), made(&first, Outcome::Done));
    assert_eq!(snapshot(&mut daemon.connect()).panes.len(), 1);
}

#[test]
fn the_api_refuses_bad_canvas_placement_and_documents() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut client = daemon.api();
    let base = opening("may-retry");
    for request in [
        api::NewCanvas { operation: String::new(), ..base.clone() },
        api::NewCanvas { placement: None, ..base.clone() },
        api::NewCanvas { opened_by: Some("bad id".into()), ..base.clone() },
        api::NewCanvas { document: None, ..base.clone() },
        api::NewCanvas { placement: Some(beside("p1", 99, None)), ..base.clone() },
        api::NewCanvas {
            placement: Some(beside("p1", api::new_canvas::Side::Left.into(), Some(1.0))),
            ..base.clone()
        },
    ] {
        refusal(client.ask(new_canvas(request)), Refusal::Invalid);
    }
    refusal(
        client.ask(new_canvas(api::NewCanvas {
            placement: Some(beside("gone", api::new_canvas::Side::Left.into(), None)),
            ..base.clone()
        })),
        Refusal::NotFound,
    );
    let opened = client.ask(new_canvas(base));
    let pane_id = &made(&opened.answer, Outcome::Done).pane;
    for unknown in [read_canvas("gone"), write_canvas("gone", Some(document("", "a")))] {
        refusal(client.ask(unknown), Refusal::NotFound);
    }
    for terminal in [read_canvas("p1"), write_canvas("p1", Some(document("", "a")))] {
        refusal(client.ask(terminal), Refusal::Invalid);
    }

    for invalid in [
        None,
        Some(api::CanvasDocument { kind: 99, ..document("", "a") }),
        Some(api::CanvasDocument { body: vec![0xff], ..document("", "a") }),
        Some(document("not\none line", "a")),
        Some(document(&"é".repeat(129), "a")),
        Some(api::CanvasDocument {
            kind: api::CanvasKind::Image.into(),
            image_type: "image/png".into(),
            ..document("", "GIF89a")
        }),
        Some(api::CanvasDocument {
            kind: api::CanvasKind::Url.into(),
            ..document("", "ftp://a.example/")
        }),
        Some(api::CanvasDocument {
            kind: api::CanvasKind::Url.into(),
            image_type: "image/png".into(),
            ..document("", "https://a.example/")
        }),
    ] {
        refusal(client.ask(write_canvas(pane_id, invalid)), Refusal::Invalid);
    }
    assert_eq!(read(&mut client, pane_id).revision, 1);
}

#[test]
fn the_api_opens_writes_and_reads_a_url_canvas() {
    let daemon = daemon();
    let mut client = daemon.api();
    let url = |address: &str| api::CanvasDocument {
        kind: api::CanvasKind::Url.into(),
        ..document("Docs", address)
    };
    let first = url("https://example.com/docs");
    let opened = client
        .ask(new_canvas(api::NewCanvas { document: Some(first.clone()), ..opening("web-1") }));
    let pane_id = made(&opened.answer, Outcome::Done).pane.clone();
    assert_eq!(
        read(&mut client, &pane_id),
        api::CanvasRead {
            revision: 1,
            document: Some(first),
            url: Some("https://example.com/docs".into()),
            script_errors: None,
        },
    );

    let next = url("http://127.0.0.1:8080/");
    let written = client.ask(write_canvas(&pane_id, Some(next.clone())));
    assert_eq!(written.outcome(), Outcome::Done, "{:?}", written.answer);
    assert_eq!(
        read(&mut client, &pane_id),
        api::CanvasRead {
            revision: 2,
            document: Some(next),
            url: Some("http://127.0.0.1:8080/".into()),
            script_errors: None,
        },
    );

    let bad = api::NewCanvas { document: Some(url("javascript:alert(1)")), ..opening("web-2") };
    refusal(client.ask(new_canvas(bad)), Refusal::Invalid);
}

#[test]
fn the_api_reads_only_the_current_html_revisions_script_errors() {
    let daemon = daemon();
    let mut client = daemon.api();
    let mut control = daemon.connect();
    let html = api::CanvasDocument {
        kind: api::CanvasKind::Html.into(),
        ..document("Page", "<script>throw new Error('broken')</script>")
    };
    let opened = client
        .ask(new_canvas(api::NewCanvas { document: Some(html.clone()), ..opening("script") }));
    let pane_id = &made(&opened.answer, Outcome::Done).pane;
    let before = read(&mut client, pane_id);
    assert_eq!(before.script_errors, None);
    assert_eq!(before.url, None);

    let mut report = |report| {
        let request = proto::ReportCanvasScriptErrors {
            pane: pane_id.clone(),
            revision: 1,
            script_errors: Some(report),
        };
        expect(
            &mut control,
            session(proto::session_request::Request::ReportCanvasScriptErrors(request)),
            proto::Outcome::Done,
        );
    };
    report(proto::CanvasScriptErrors::default());
    assert_eq!(read(&mut client, pane_id).script_errors, Some(api::CanvasScriptErrors::default()));

    let message = "Error: broken";
    let source = "https://example.com/app.js";
    let (line, column) = (7, 9);
    report(proto::CanvasScriptErrors {
        errors: vec![proto::CanvasScriptError {
            kind: proto::canvas_script_error::Kind::Exception.into(),
            message: message.into(),
            line,
            column,
            source: source.into(),
        }],
        truncated: true,
    });
    assert_eq!(
        read(&mut client, pane_id).script_errors,
        Some(api::CanvasScriptErrors {
            errors: vec![api::CanvasScriptError {
                kind: api::canvas_script_error::Kind::Exception.into(),
                message: message.into(),
                line,
                column,
                source: source.into(),
            }],
            truncated: true,
        }),
    );
    assert_eq!(client.ask(write_canvas(pane_id, Some(html))).outcome(), Outcome::Done);
    let next = read(&mut client, pane_id);
    assert_eq!(next.revision, 2);
    assert_eq!(next.script_errors, None);
}

#[test]
fn the_api_refuses_new_canvas_urls_when_open_urls_is_denied() {
    let daemon = daemon();
    let mut client = daemon.api();
    let mut control = daemon.connect();
    let set = |allowed| {
        session(proto::session_request::Request::SetOpenUrls(proto::SetOpenUrls { allowed }))
    };
    let url = api::CanvasDocument {
        kind: api::CanvasKind::Url.into(),
        daemon: "another".into(),
        ..document("Docs", "https://example.com/docs")
    };
    let open_url = |id| new_canvas(api::NewCanvas { document: Some(url.clone()), ..opening(id) });
    let opened = client.ask(open_url("opened"));
    let web = made(&opened.answer, Outcome::Done).pane.clone();

    expect(&mut control, set(false), proto::Outcome::Done);
    for asked in [client.ask(open_url("denied")), client.ask(write_canvas(&web, Some(url.clone())))]
    {
        assert_eq!(asked.answer.reason, "open_urls is set to deny in config.toml");
        refusal(asked, Refusal::Policy);
    }
    let replay = client.ask(open_url("opened"));
    assert_eq!(made(&replay.answer, Outcome::AlreadySo).pane, web);
    let held = read(&mut client, &web);
    assert_eq!((held.revision, held.document), (1, Some(url.clone())));
    let note = client.ask(new_canvas(opening("note")));
    assert_eq!(note.outcome(), Outcome::Done, "{:?}", note.answer);
    let written = client.ask(write_canvas(&web, Some(document("Next", "new"))));
    assert_eq!(written.outcome(), Outcome::Done, "{:?}", written.answer);

    expect(&mut control, set(true), proto::Outcome::Done);
    let retried = client.ask(open_url("denied"));
    assert_eq!(retried.outcome(), Outcome::Done, "{:?}", retried.answer);
    let written = client.ask(write_canvas(&web, Some(url)));
    assert_eq!(written.outcome(), Outcome::Done, "{:?}", written.answer);
}

#[test]
fn the_api_round_trips_a_body_at_the_canvas_limit() {
    let daemon = daemon();
    let mut client = daemon.api();
    let mut large = api::CanvasDocument {
        body: vec![b'a'; zeno_core::canvas::MAX_BODY],
        ..document("Max", "")
    };
    let created = client
        .ask(new_canvas(api::NewCanvas { document: Some(large.clone()), ..opening("large") }));
    let pane_id = &made(&created.answer, Outcome::Done).pane;
    let read_back = read(&mut client, pane_id);
    assert_eq!(
        read_back,
        api::CanvasRead { revision: 1, document: Some(large.clone()), ..Default::default() },
    );

    large.body.push(b'a');
    refusal(client.ask(write_canvas(pane_id, Some(large))), Refusal::Invalid);
    assert_eq!(read(&mut client, pane_id), read_back);
}

#[test]
fn the_api_distinguishes_a_refused_write_from_an_unconfirmed_rename() {
    for (fault, outcome, revision) in
        [("fail-before-rename", Outcome::Refused, 1), ("fail-after-rename", Outcome::Unknown, 2)]
    {
        let daemon = daemon_with(&[("ZENO_DAEMON_CANVAS_FAULT", fault)]);
        let mut client = daemon.api();
        let created = client.ask(new_canvas(opening("make")));
        let pane_id = &made(&created.answer, Outcome::Done).pane;
        client.subscribe(&[api::Topic::Panes]);
        let asked = client.ask(write_canvas(pane_id, Some(document("Next", "new"))));
        assert_eq!(asked.outcome(), outcome, "{:?}", asked.answer);
        if outcome == Outcome::Unknown {
            assert!(asked.answer.reason.contains("durability"));
            let event = asked.events.iter().find(|event| changed(event, pane_id, 2)).unwrap();
            assert_eq!(event.correlation, asked.answer.correlation);
        } else {
            assert!(asked.events.is_empty(), "{:?}", asked.events);
        }
        let back = read(&mut client, pane_id);
        assert_eq!(back.revision, revision);
        let expected =
            if revision == 1 { document("Plan", "original") } else { document("Next", "new") };
        assert_eq!(back.document, Some(expected));
    }
}

#[test]
fn canvas_requests_are_unavailable_while_the_daemon_hands_over() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-after-accept")]);
    let mut client = daemon.api();
    let created = client.ask(new_canvas(opening("make")));
    let original = made(&created.answer, Outcome::Done);
    let pane_id = &original.pane;
    let replacing = daemon.start_replacing(None);
    daemon.paused();

    for request in [
        read_canvas(pane_id),
        write_canvas(pane_id, Some(document("", "new"))),
        new_canvas(opening("second")),
    ] {
        refusal(client.ask(request), Refusal::Unavailable);
    }

    daemon.resume();
    let replaced = daemon.finish_replacing(replacing);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let mut successor = daemon.api();
    assert_eq!(read(&mut successor, pane_id).revision, 1);
    let repeated = successor.ask(new_canvas(opening("make")));
    assert_eq!(made(&repeated.answer, Outcome::AlreadySo), original);
}

#[test]
fn the_api_refuses_when_the_canvas_file_cannot_be_read() {
    let daemon = daemon();
    let mut client = daemon.api();
    let created = client.ask(new_canvas(opening("make")));
    let pane_id = &made(&created.answer, Outcome::Done).pane;
    let file = daemon.root().join("daemon.sock.canvases").join(pane_id);
    std::fs::rename(file, daemon.root().join("unavailable-doc")).unwrap();

    let refused = client.ask(read_canvas(pane_id));
    assert!(refused.answer.reason.contains("could not read canvas"), "{:?}", refused.answer);
    refusal(refused, Refusal::Unspecified);
}

fn screenshot_canvas(pane: &str) -> api::request::Request {
    picture_canvas(pane, false)
}

fn picture_canvas(pane: &str, full_page: bool) -> api::request::Request {
    on_pane(Request::ScreenshotCanvas(api::ScreenshotCanvas { pane: pane.into(), full_page }))
}

fn scroll_canvas(pane: &str, to: &str, by_pages: Option<f64>) -> api::request::Request {
    on_pane(Request::ScrollCanvas(api::ScrollCanvas { pane: pane.into(), to: to.into(), by_pages }))
}

/// Subscribes `control` as an app that runs `core.` actions, which is the app a canvas's
/// picture is asked of.
fn runs_core_actions(control: &mut Control) {
    let asked = control.ask(session(proto::session_request::Request::Subscribe(
        proto::session_request::Subscribe { runs_core_actions: true, ..Default::default() },
    )));
    assert_eq!(asked.answer.outcome(), proto::Outcome::Done, "{:?}", asked.answer);
}

#[test]
fn a_canvas_screenshot_is_asked_of_the_attached_app_and_only_it_answers() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut client = daemon.api();
    let opened = client.ask(new_canvas(opening("shot")));
    let canvas = made(&opened.answer, Outcome::Done).pane.clone();

    // With no app attached there is no window to take it.
    refusal(client.ask(screenshot_canvas(&canvas)), Refusal::NeedsWindow);
    refusal(client.ask(screenshot_canvas("p1")), Refusal::Invalid);
    refusal(client.ask(screenshot_canvas("p9nothere")), Refusal::NotFound);

    let mut app = daemon.connect();
    runs_core_actions(&mut app);
    let mut bystander = daemon.connect();
    let asking = std::thread::spawn({
        let mut client = daemon.api();
        let canvas = canvas.clone();
        move || client.ask(picture_canvas(&canvas, true))
    });
    let asked = app.next_canvas_screenshot(zeno_harness::PATIENCE).expect("the app is asked");
    assert_eq!((asked.pane.as_str(), asked.full_page), (canvas.as_str(), true));
    let taken = |png: &[u8]| {
        session(proto::session_request::Request::CanvasScreenshotTaken(
            proto::CanvasScreenshotTaken {
                asked: asked.asked,
                png: png.to_vec(),
                width_px: 640,
                height_px: 480,
                refusal: String::new(),
            },
        ))
    };
    // Another connection cannot answer an ask it was not sent, and the asker keeps waiting.
    let forged = bystander.ask(taken(b"\x89PNG\r\n\x1a\nforged"));
    assert_eq!(forged.answer.outcome(), proto::Outcome::Refused, "{:?}", forged.answer);
    assert!(forged.answer.reason.contains("was not asked of this connection"));
    let answered = app.ask(taken(PNG));
    assert_eq!(answered.answer.outcome(), proto::Outcome::Done, "{:?}", answered.answer);

    let shot = asking.join().unwrap();
    assert_eq!(shot.outcome(), Outcome::Done, "{:?}", shot.answer);
    assert_eq!(
        shot.answer.detail,
        Some(Detail::CanvasScreenshot(api::CanvasScreenshot {
            png: PNG.to_vec(),
            width_px: 640,
            height_px: 480,
        }))
    );

    // The window's refusal reaches the program in the window's words.
    let asking = std::thread::spawn({
        let mut client = daemon.api();
        move || client.ask(screenshot_canvas(&canvas))
    });
    let asked = app.next_canvas_screenshot(zeno_harness::PATIENCE).expect("the app is asked");
    app.ask(session(proto::session_request::Request::CanvasScreenshotTaken(
        proto::CanvasScreenshotTaken {
            asked: asked.asked,
            refusal: "the canvas is still loading its page".into(),
            ..Default::default()
        },
    )));
    let refused = asking.join().unwrap();
    assert_eq!(refused.outcome(), Outcome::Refused, "{:?}", refused.answer);
    assert_eq!(refused.answer.reason, "the canvas is still loading its page");
}

#[test]
fn a_canvas_scroll_is_asked_of_the_attached_app_and_answered_with_where_the_page_is() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut client = daemon.api();
    let opened = client.ask(new_canvas(opening("scroll")));
    let canvas = made(&opened.answer, Outcome::Done).pane.clone();

    refusal(client.ask(scroll_canvas(&canvas, "top", None)), Refusal::NeedsWindow);
    refusal(client.ask(scroll_canvas("p1", "top", None)), Refusal::Invalid);
    refusal(client.ask(scroll_canvas("p9nothere", "top", None)), Refusal::NotFound);
    refusal(client.ask(scroll_canvas(&canvas, "", None)), Refusal::Invalid);
    refusal(client.ask(scroll_canvas(&canvas, "top", Some(1.0))), Refusal::Invalid);

    let mut app = daemon.connect();
    runs_core_actions(&mut app);
    let ask = |to: &'static str, by_pages| {
        let mut client = daemon.api();
        let canvas = canvas.clone();
        std::thread::spawn(move || client.ask(scroll_canvas(&canvas, to, by_pages)))
    };
    let asking = ask("", Some(-0.5));
    let asked = app.next_canvas_scroll(zeno_harness::PATIENCE).expect("the app is asked");
    assert_eq!(
        (asked.pane.as_str(), asked.to.as_str(), asked.by_pages),
        (canvas.as_str(), "", Some(-0.5))
    );
    let answered =
        app.ask(session(proto::session_request::Request::CanvasScrolled(proto::CanvasScrolled {
            asked: asked.asked,
            y_css_px: 1200.0,
            height_css_px: 5020.0,
            visible_css_px: 700.0,
            refusal: String::new(),
        })));
    assert_eq!(answered.answer.outcome(), proto::Outcome::Done, "{:?}", answered.answer);
    let scrolled = asking.join().unwrap();
    assert_eq!(scrolled.outcome(), Outcome::Done, "{:?}", scrolled.answer);
    assert_eq!(
        scrolled.answer.detail,
        Some(Detail::CanvasScrolled(api::CanvasScrolled {
            y_css_px: 1200.0,
            height_css_px: 5020.0,
            visible_css_px: 700.0,
        }))
    );

    let asking = ask("#nowhere", None);
    let asked = app.next_canvas_scroll(zeno_harness::PATIENCE).expect("the app is asked");
    app.ask(session(proto::session_request::Request::CanvasScrolled(proto::CanvasScrolled {
        asked: asked.asked,
        refusal: "nothing on the page matches '#nowhere'".into(),
        ..Default::default()
    })));
    let refused = asking.join().unwrap();
    assert_eq!(refused.outcome(), Outcome::Refused, "{:?}", refused.answer);
    assert_eq!(refused.answer.reason, "nothing on the page matches '#nowhere'");

    // A window that leaves without saying may have scrolled.
    let asking = ask("bottom", None);
    app.next_canvas_scroll(zeno_harness::PATIENCE).expect("the app is asked");
    drop(app);
    assert_eq!(asking.join().unwrap().outcome(), Outcome::Unknown);
}

/// It would ignore `full_page` and send the part in view, and never answer a scroll.
#[test]
fn an_app_older_than_scrolling_is_asked_only_for_the_part_in_view() {
    let daemon = daemon();
    let opened = daemon.api().ask(new_canvas(opening("old")));
    let canvas = made(&opened.answer, Outcome::Done).pane.clone();
    let mut app = Control::connect_at_minor(daemon.socket_path(), 29);
    runs_core_actions(&mut app);

    for asked in [picture_canvas(&canvas, true), scroll_canvas(&canvas, "top", None)] {
        let refused = daemon.api().ask(asked);
        assert!(refused.answer.reason.contains("too old"), "{:?}", refused.answer);
        refusal(refused, Refusal::NeedsWindow);
    }
    let asking = std::thread::spawn({
        let mut client = daemon.api();
        move || client.ask(screenshot_canvas(&canvas))
    });
    let asked = app.next_canvas_screenshot(zeno_harness::PATIENCE).expect("the app is asked");
    assert!(!asked.full_page);
    drop(app);
    asking.join().unwrap();
}

#[test]
fn a_carried_screenshot_leaves_the_link_free_for_other_requests_while_its_window_answers() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    let far = daemon();
    make(&mut far.connect(), create("p1", in_new_tab("t1")));
    let opened = far.api().ask(new_canvas(opening("shot")));
    let canvas = made(&opened.answer, Outcome::Done).pane.clone();
    let mut app = far.connect();
    runs_core_actions(&mut app);

    let near = daemon();
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    client.event_matching("the far canvas", |event| {
        matches!(&event.event, Some(Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == canvas))
    });

    let asking = std::thread::spawn({
        let mut client = near.api();
        let canvas = canvas.clone();
        move || client.ask(screenshot_canvas(&canvas))
    });
    let asked = app.next_canvas_screenshot(zeno_harness::PATIENCE).expect("the app is asked");
    // The window has not answered, and a read carried over the same link is answered anyway.
    assert_eq!(read(&mut near.api(), &canvas).revision, 1);

    app.ask(session(proto::session_request::Request::CanvasScreenshotTaken(
        proto::CanvasScreenshotTaken {
            asked: asked.asked,
            png: PNG.to_vec(),
            width_px: 640,
            height_px: 480,
            refusal: String::new(),
        },
    )));
    let shot = asking.join().unwrap();
    assert_eq!(shot.outcome(), Outcome::Done, "{:?}", shot.answer);
    let Some(Detail::CanvasScreenshot(shot)) = shot.answer.detail else {
        panic!("expected the picture: {:?}", shot.answer);
    };
    assert_eq!(shot.png, PNG);
}
