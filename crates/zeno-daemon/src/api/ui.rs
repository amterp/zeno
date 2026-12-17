use prost::Message;
use zeno_api as api;
use zeno_core::diagnostics::poison;
use zeno_core::overlay::{Rejection, RejectionCode, Scope};
use zeno_daemon_proto::{self as proto, overlay as wire};

use super::{Caller, hub::Reach, refused};
use crate::overlays::{Overlays, missing_spec};
use crate::session::Shared;

pub(super) fn handle(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    request: api::UiRequest,
) {
    let session = shared.lock();
    let answer = if let Some(reason) = session.unavailable() {
        refused(correlation, api::Refusal::Unavailable, reason)
    } else {
        let scope = if caller.reach == Reach::OwnOnly {
            Scope::Remote { daemon: session.overlay_daemon() }
        } else {
            session.overlay_scope()
        };
        let owner = Overlays::connection(&caller.outbox);
        let mut overlays = poison::lock(&shared.overlays, "daemon.overlays");
        let result = match request.request {
            Some(api::ui_request::Request::PutOverlay(put)) => put
                .spec
                .ok_or_else(missing_spec)
                .and_then(|spec| {
                    let spec: proto::OverlaySpec = wire_copy(&spec);
                    let mut draft = wire::draft(&spec);
                    session.resolve_overlay_pane(&mut draft, scope)?;
                    let owner = overlays.begin_connection(&caller.outbox, true)?;
                    overlays.publish(
                        &owner,
                        &caller.client,
                        &put.key,
                        &draft,
                        scope,
                        crate::clock::now_ms(),
                        false,
                    )
                })
                .map(|accepted| {
                    (
                        api::Outcome::Done,
                        Some(api::answer::Detail::OverlayAccepted(wire_copy(&accepted))),
                    )
                }),
            Some(api::ui_request::Request::RemoveOverlay(remove)) => {
                overlays.remove(&owner, &remove.key);
                Ok((api::Outcome::Done, None))
            }
            Some(api::ui_request::Request::Respond(asked))
                if matches!(scope, Scope::Workstation) =>
            {
                overlays.respond(&wire_copy(&asked)).map(completed)
            }
            Some(api::ui_request::Request::Respond(_)) => Err(Rejection::new(
                RejectionCode::WrongScope,
                "scripted responses require a workstation connection",
            )),
            Some(api::ui_request::Request::AckSubmission(ack)) => {
                overlays.ack(&owner, wire_copy(&ack)).map(completed)
            }
            None => Err(Rejection::new(RejectionCode::Unsupported, super::NO_SUCH_REQUEST)),
        };
        match result {
            Ok((outcome, detail)) => api::Answer {
                correlation,
                outcome: outcome.into(),
                detail,
                ..api::Answer::default()
            },
            Err(error) => refused(correlation, refusal(error.code), error.reason),
        }
    };
    shared.api.answer(caller.connection, answer);
    shared.plugins.feed().overlays_changed();
}

fn completed(changed: bool) -> (api::Outcome, Option<api::answer::Detail>) {
    (if changed { api::Outcome::Done } else { api::Outcome::AlreadySo }, None)
}

fn refusal(rejection: RejectionCode) -> api::Refusal {
    match rejection {
        RejectionCode::Invalid => api::Refusal::Invalid,
        RejectionCode::WrongScope => api::Refusal::WrongScope,
        RejectionCode::Busy => api::Refusal::Busy,
        RejectionCode::Limit => api::Refusal::Limit,
        RejectionCode::PeerTooOld => api::Refusal::PeerTooOld,
        RejectionCode::Unsupported => api::Refusal::Unsupported,
        RejectionCode::Stale => api::Refusal::Stale,
    }
}

fn wire_copy<T: Message + Default>(message: &impl Message) -> T {
    T::decode(message.encode_to_vec().as_slice()).expect("overlay messages share their wire shapes")
}
