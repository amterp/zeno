//! A pane's screen captured as its agent detection reads it (`PaneRequest.Capture`): drawn and
//! typed, with its title, its last OSC 9 payload and its foreground's processes.

use crate::support::*;
use proto::answer::Detail;
use proto::{Outcome, pane_request as p};

fn capturing(name: &str) -> proto::request::Service {
    pane(p::Request::Capture(p::Capture { pane: name.into(), base: None }))
}

#[test]
fn a_capture_holds_what_detection_reads() {
    let daemon = daemon();
    let mut control = following(&daemon);
    // The OSC 9 payload and the title are written before the row, so a row on screen means both
    // have been read; the faint word is what the typed view blanks.
    let script =
        r"printf '\033]0;tally\007\033]9;4;1;40\007ready \033[2mhint\033[0m\n'; exec sleep 30";
    make(
        &mut control,
        p::Create {
            command: Some(script.to_string()),
            grid: Some(proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
            ..create("p1", in_new_tab("t1"))
        },
    );
    until_text(&mut control, "p1", "ready hint");

    let asked = expect(&mut control, capturing("p1"), Outcome::Done);
    let Some(Detail::Capture(capture)) = asked.answer.detail else {
        panic!("a capture answered with {:?}", asked.answer);
    };
    assert_eq!((capture.columns, capture.rows), (80, 24));
    assert!(capture.screen.lines().any(|row| row == "ready hint"), "{:?}", capture.screen);
    assert!(capture.screen.ends_with('\n'), "ended as detection's screen is");
    assert!(capture.typed.lines().any(|row| row == "ready"), "faint is blank: {:?}", capture.typed);
    assert_eq!(capture.screen.lines().count(), capture.typed.lines().count());
    assert_eq!(capture.title, "tally");
    assert_eq!(capture.progress, "4;1;40");
    assert!(capture.foreground_group.is_some());
    assert!(
        capture.processes.iter().any(|process| process.name == "sleep" && process.argv_known),
        "{:?}",
        capture.processes
    );
    assert_eq!(capture.found_agent, None, "sleep is no agent");
    assert!(capture.manifest.is_empty(), "no agent, so no manifest judged it");
}

#[test]
fn a_canvas_and_a_pane_that_is_not_there_are_refused() {
    let daemon = daemon();
    let mut control = following(&daemon);
    expect(
        &mut control,
        pane(p::Request::CreateCanvas(p::CreateCanvas {
            pane: "notes".into(),
            placement: Some(in_new_tab("t1")),
            document: Some(proto::CanvasDocument {
                kind: proto::CanvasKind::Markdown.into(),
                title: "Notes".into(),
                body: b"# Notes".to_vec(),
                ..Default::default()
            }),
            ..Default::default()
        })),
        Outcome::Done,
    );
    let canvas = expect(&mut control, capturing("notes"), Outcome::Refused);
    assert!(canvas.answer.detail.is_none());
    expect(&mut control, capturing("nowhere"), Outcome::NotThere);
}
