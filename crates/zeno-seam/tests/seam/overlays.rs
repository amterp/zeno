//! What only the window's shell may tell the core about overlays.
//!
//! Every pane can reach the command socket, so a program that could send these could credit
//! itself with a person's gesture, answer a card as the person, or say what is on screen.

use prost::Message;
use zeno::proto::{
    BeginShellAction, ConfirmOverlayEffect, HumanInput, HumanInvocation, LayoutOverlays,
    LinkMatchOverlay, OverlayResponse, Request, Response, RunAction, request, response,
};

fn from_the_socket(request: &Request) -> String {
    let replied = zeno::dispatch_from_socket(&request.encode_to_vec());
    match Response::decode(replied.as_slice()).unwrap().payload {
        Some(response::Payload::Failure(failure)) => failure.reason,
        other => panic!("the socket was answered {other:?}"),
    }
}

#[test]
fn the_socket_cannot_send_what_only_the_window_reports() {
    for payload in [
        request::Payload::LayoutOverlays(LayoutOverlays::default()),
        request::Payload::OverlayResponse(OverlayResponse::default()),
        request::Payload::ConfirmOverlayEffect(ConfirmOverlayEffect::default()),
        request::Payload::BeginShellAction(BeginShellAction { action: "core.omni_bar".into() }),
        request::Payload::LinkMatchOverlay(LinkMatchOverlay::default()),
    ] {
        let refused = from_the_socket(&Request::new(payload.clone()));
        assert!(refused.contains("come from the window"), "{payload:?}: {refused}");
    }
}

#[test]
fn the_socket_cannot_mark_a_request_as_a_persons_gesture() {
    let mut asked = Request::new(request::Payload::RunAction(RunAction {
        action: "core.split_right".into(),
        ..RunAction::default()
    }));
    asked.invocation =
        Some(HumanInvocation { id: "i1".into(), input: HumanInput::Keyboard.into() });
    let refused = from_the_socket(&asked);
    assert!(refused.contains("a person's own gesture"), "{refused}");
}
