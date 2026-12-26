//! Requests about another machine's panes, carried over the link to the daemon holding them
//! (MIP-10, sections 5 and 6; Fencil: public-api-local-socket-and-cluster-relay).
//!
//! The daemon there carries the request out and answers it, by the same code a request of its
//! own programs reaches. Its answer comes back as it was given, once every event the request
//! caused there has reached this daemon's view, so a client here still hears a request's events
//! before its answer. Only the two cases this daemon adds are its own: NOT_SENT while the link is
//! down, and UNKNOWN when the request was sent and its answer is lost.
//!
//! An operation id is kept by the daemon that carries the operation out, under the name of the
//! client that chose it. Every request from this daemon reaches the other under one name, its
//! own, so the id goes there prefixed with the client's name here, and two programs' ids never
//! meet.

use zeno_api as api;

use super::hub::{Cause, Reach};
use super::linked::{Lost, Reaching};
use super::{Caller, refused};
use crate::session::Shared;

/// Carries `request` to the linked machine it is about, and answers the caller. False, having
/// done nothing, when it is about no linked machine.
pub(super) fn carried(shared: &Shared, caller: &Caller, request: &api::Request) -> bool {
    if caller.reach != Reach::Linked {
        return false;
    }
    let Some((name, subject)) = about(request) else { return false };
    let reaching = match subject {
        About::Pane(pane) => shared.api.linked.holding(pane),
        About::Closed(pane) => shared.api.linked.owner(pane),
        About::Machine(machine) if machine != shared.api.source().daemon => {
            shared.api.linked.machine(machine)
        }
        About::Machine(_) => None,
    };
    let Some(reaching) = reaching else { return false };
    let answer = if let About::Pane(pane) = subject
        && matches!(
            name,
            "api.read_pane" | "pane.send" | "pane.compact" | "pane.clear" | "pane.restart"
        )
        && shared.api.linked.pane(pane).is_some_and(|(pane, _)| pane.kind.is_none())
    {
        refused(
            request.correlation.clone(),
            api::Refusal::Invalid,
            format!("pane {pane} has an unknown kind"),
        )
    } else {
        carry(caller.connection, &caller.client, request.clone(), name, &reaching)
    };
    shared.api.answer(caller.connection, answer);
    true
}

enum About<'a> {
    Pane(&'a str),
    /// A pane to reopen, by its id: callsigns repeat across machines.
    Closed(&'a str),
    Machine(&'a str),
}

/// The request's name, as Welcome lists it, and what it is about, for a request that can be
/// about another machine's pane.
fn about(request: &api::Request) -> Option<(&'static str, About<'_>)> {
    use api::pane_request::Request as Pane;
    match request.request.as_ref()? {
        api::request::Request::Api(api::ApiRequest {
            request: Some(api::api_request::Request::ReadPane(asked)),
        }) => Some(("api.read_pane", About::Pane(&asked.pane))),
        api::request::Request::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunAction(asked)),
        }) => Some(("plugin.run_action", About::Pane(asked.pane.as_deref()?))),
        api::request::Request::Pane(api::PaneRequest { request: Some(asked) }) => match asked {
            Pane::New(asked) if !asked.machine.is_empty() => {
                Some(("pane.new", About::Machine(&asked.machine)))
            }
            // A helper is made on its parent's machine.
            Pane::New(asked) if !asked.helper_of.is_empty() => {
                Some(("pane.new", About::Pane(&asked.helper_of)))
            }
            Pane::Reopen(asked) if !asked.machine.is_empty() => {
                Some(("pane.reopen", About::Machine(&asked.machine)))
            }
            Pane::Reopen(asked) => Some(("pane.reopen", About::Closed(&asked.pane))),
            Pane::Send(asked) => Some(("pane.send", About::Pane(&asked.pane))),
            Pane::Close(asked)
                if !asked.with_parent && !asked.after_turn && asked.guards.is_none() =>
            {
                Some(("pane.close", About::Pane(&asked.pane)))
            }
            Pane::Restart(asked) => Some(("pane.restart", About::Pane(&asked.pane))),
            Pane::WriteCanvas(asked) => Some(("pane.write_canvas", About::Pane(&asked.pane))),
            Pane::ReadCanvas(asked) => Some(("pane.read_canvas", About::Pane(&asked.pane))),
            Pane::ScreenshotCanvas(asked) => {
                Some(("pane.screenshot_canvas", About::Pane(&asked.pane)))
            }
            Pane::ScrollCanvas(asked) => Some(("pane.scroll_canvas", About::Pane(&asked.pane))),
            Pane::NavigateCanvas(asked) => Some(("pane.navigate_canvas", About::Pane(&asked.pane))),
            Pane::NewCanvas(api::NewCanvas {
                placement: Some(api::new_canvas::Placement::Beside(beside)),
                ..
            }) => Some(("pane.new_canvas", About::Pane(&beside.pane))),
            // Bound by the daemon asked, which sends the try to the machine that acts (the
            // header's "Operations on verbs").
            Pane::New(_)
            | Pane::NewCanvas(_)
            | Pane::Close(_)
            | Pane::Compact(_)
            | Pane::Clear(_)
            | Pane::Type(_)
            | Pane::Rename(_)
            | Pane::Color(_)
            | Pane::SetQuiet(_)
            | Pane::SetSeen(_)
            | Pane::SetHidden(_)
            | Pane::Adopt(_)
            | Pane::Reopenable(_) => None,
        },
        _ => None,
    }
}

/// Carries `asked`, `msg.history` of a group kept on a linked machine and followed here, to
/// that machine under its name there, and answers with the page under this daemon's name for it.
/// False for a group no linked machine keeps. Asked only once this daemon has found no group of
/// that name of its own, so a copy held here that goes meanwhile still finds the one it copied.
pub(super) fn history(
    shared: &Shared,
    caller: &Caller,
    correlation: &str,
    asked: &api::History,
) -> bool {
    let group = asked.group.as_str();
    let Some((reaching, kept)) = shared.api.linked.group(group) else { return false };
    let request = api::Request {
        correlation: correlation.to_string(),
        request: Some(api::request::Request::Msg(api::MsgRequest {
            request: Some(api::msg_request::Request::History(api::History {
                group: kept,
                ..asked.clone()
            })),
        })),
    };
    let mut answer = carry(caller.connection, &caller.client, request, "msg.history", &reaching);
    if let Some(api::answer::Detail::Page(page)) = answer.detail.as_mut() {
        *page = super::followed::page(&reaching.peer, group, std::mem::take(page));
    }
    shared.api.answer(caller.connection, answer);
    true
}

/// Carries `request`, the request `name` from `client` on `connection`, to `reaching`.
pub(super) fn carry(
    connection: u64,
    client: &str,
    request: api::Request,
    name: &str,
    reaching: &Reaching,
) -> api::Answer {
    carry_as(connection, client, request, name, reaching, None)
}

/// [`carry`], saying who called the action or command it carries.
pub(super) fn carry_as(
    connection: u64,
    client: &str,
    mut request: api::Request,
    name: &str,
    reaching: &Reaching,
    who_called: Option<zeno_daemon_proto::CarriedAction>,
) -> api::Answer {
    let correlation = request.correlation.clone();
    let machine = reaching.called();
    if !reaching.serves(name) {
        let reason = format!(
            "the daemon on {machine}, Zeno {}, serves no {name}; nothing was sent there",
            reaching.machine.version
        );
        return refused(correlation, api::Refusal::Unsupported, reason);
    }
    if asks_for_a_full_page(&request) && !reaching.takes(FULL_PAGE) {
        let reason = format!(
            "the daemon on {machine}, Zeno {}, cannot picture a whole page; nothing was sent there",
            reaching.machine.version
        );
        return refused(correlation, api::Refusal::Unsupported, reason);
    }
    if let Err(reason) = scope_operation(&mut request, client) {
        return refused(correlation, api::Refusal::Invalid, reason);
    }
    if let Some(api::request::Request::Pane(api::PaneRequest {
        request: Some(api::pane_request::Request::Reopen(asked)),
    })) = request.request.as_mut()
    {
        // The daemon it reaches is the machine; one that predates naming it would refuse it.
        asked.machine.clear();
    }
    let Some(carrier) = &reaching.carrier else {
        return lost(
            correlation,
            api::Outcome::NotSent,
            format!(
                "the link to {machine} is down, or its panes are still being caught up, so this \
                 never left this daemon and nothing happened there; ask again once its machine \
                 reads current"
            ),
        );
    };
    let cause = Cause { connection, correlation: correlation.clone() };
    match carrier.carry(request, cause, who_called) {
        Ok(answer) => api::Answer { correlation, ..answer },
        Err(Lost::NotSent(why)) => lost(
            correlation,
            api::Outcome::NotSent,
            format!("this was not sent to {machine}, so nothing happened there: {why}"),
        ),
        Err(Lost::Unknown(why)) => lost(
            correlation,
            api::Outcome::Unknown,
            format!("whether {machine} did this is unknown: {why}"),
        ),
    }
}

const FULL_PAGE: &str = "pane.screenshot_canvas.full_page";

/// Asked before carrying, since a daemon that does not know the option would ignore it and send a
/// picture of the part in view as though it were the page.
fn asks_for_a_full_page(request: &api::Request) -> bool {
    matches!(
        &request.request,
        Some(api::request::Request::Pane(api::PaneRequest {
            request: Some(api::pane_request::Request::ScreenshotCanvas(asked)),
        })) if asked.full_page
    )
}

fn lost(correlation: String, outcome: api::Outcome, reason: String) -> api::Answer {
    api::Answer { correlation, outcome: outcome.into(), reason, ..api::Answer::default() }
}

/// Prefixes the request's operation id, if it has one, with the client's name. Refuses one from a
/// client that gave no name, as the daemon carrying it out would, since every id reaches it under
/// this daemon's name.
fn scope_operation(request: &mut api::Request, client: &str) -> Result<(), String> {
    use api::pane_request::Request as Pane;
    let operation = match request.request.as_mut() {
        Some(api::request::Request::Pane(api::PaneRequest { request: Some(asked) })) => match asked
        {
            Pane::New(asked) => &mut asked.operation,
            Pane::NewCanvas(asked) => &mut asked.operation,
            Pane::Reopen(asked) => &mut asked.operation,
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    if operation.is_empty() {
        return Err(
            "it needs an operation id, which makes asking again safe; nothing was made".to_string()
        );
    }
    if let Err(why) = api::client_name::check(client) {
        return Err(format!("{why}; nothing was made"));
    }
    *operation = scoped(client, operation);
    Ok(())
}

/// `operation` as the daemon carrying it out keeps it: the client's name, by its length so that
/// no two pairs meet, and then the id.
fn scoped(client: &str, operation: &str) -> String {
    format!("{}:{client}:{operation}", client.len())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::api::linked::Carrier;

    /// A machine whose daemon answers what it is told to, keeping what it was sent.
    #[derive(Debug)]
    struct Answering {
        answer: Result<api::Answer, Lost>,
        sent: Mutex<Vec<api::Request>>,
    }

    impl Carrier for Answering {
        fn carry(
            &self,
            request: api::Request,
            _: Cause,
            _: Option<zeno_daemon_proto::CarriedAction>,
        ) -> Result<api::Answer, Lost> {
            self.sent.lock().unwrap().push(request);
            self.answer.clone()
        }
    }

    fn reaching(
        requests: &[&str],
        answer: Option<Result<api::Answer, Lost>>,
    ) -> (Reaching, Option<Arc<Answering>>) {
        let carrier = answer.map(|answer| Arc::new(Answering { answer, sent: Mutex::default() }));
        let reaching = Reaching {
            machine: api::Machine {
                source: Some(api::Source { daemon: "dfar".to_string(), instance: 1 }),
                name: "devenv".to_string(),
                version: "0.29.0".to_string(),
                features: Some(api::Features {
                    requests: requests.iter().map(ToString::to_string).collect(),
                    ..api::Features::default()
                }),
            },
            carrier: carrier.clone().map(|carrier| carrier as Arc<dyn Carrier>),
            peer: zeno_msg::Peer { name: "devenv".to_string(), calls_us: "laptop".to_string() },
        };
        (reaching, carrier)
    }

    fn new_there(operation: &str) -> api::Request {
        api::Request {
            correlation: "c1".to_string(),
            request: Some(api::request::Request::Pane(api::PaneRequest {
                request: Some(api::pane_request::Request::New(api::NewPane {
                    operation: operation.to_string(),
                    machine: "dfar".to_string(),
                    ..api::NewPane::default()
                })),
            })),
        }
    }

    #[test]
    fn a_request_the_far_daemon_does_not_serve_is_refused_here_and_never_sent() {
        let done = api::Answer { outcome: api::Outcome::Done.into(), ..api::Answer::default() };
        let (reaching, carrier) = reaching(&["pane.send"], Some(Ok(done)));
        let answer = carry(1, "lookout", new_there("op"), "pane.new", &reaching);
        assert_eq!(
            (answer.outcome(), answer.refusal(), answer.correlation.as_str()),
            (api::Outcome::Refused, api::Refusal::Unsupported, "c1")
        );
        assert!(answer.reason.contains("devenv (dfar)"), "{}", answer.reason);
        assert!(carrier.unwrap().sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_whole_page_is_not_asked_of_a_daemon_that_would_picture_the_part_in_view() {
        let done = api::Answer { outcome: api::Outcome::Done.into(), ..api::Answer::default() };
        let name = "pane.screenshot_canvas";
        let asked = |full_page| api::Request {
            correlation: "c1".to_string(),
            request: Some(api::request::Request::Pane(api::PaneRequest {
                request: Some(api::pane_request::Request::ScreenshotCanvas(
                    api::ScreenshotCanvas { pane: "p1".to_string(), full_page },
                )),
            })),
        };
        let (mut reaching, carrier) = reaching(&[name], Some(Ok(done)));
        let carrier = carrier.unwrap();
        let answer = carry(1, "lookout", asked(true), name, &reaching);
        assert_eq!(
            (answer.outcome(), answer.refusal()),
            (api::Outcome::Refused, api::Refusal::Unsupported)
        );
        assert!(carrier.sent.lock().unwrap().is_empty());
        assert_eq!(
            carry(1, "lookout", asked(false), name, &reaching).outcome(),
            api::Outcome::Done
        );
        reaching.machine.features.as_mut().unwrap().options.push(FULL_PAGE.to_string());
        assert_eq!(carry(1, "lookout", asked(true), name, &reaching).outcome(), api::Outcome::Done);
        assert_eq!(carrier.sent.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_machine_whose_link_is_down_is_not_sent_anything() {
        let (reaching, _) = reaching(&["pane.new"], None);
        let answer = carry(1, "lookout", new_there("op"), "pane.new", &reaching);
        assert_eq!(answer.outcome(), api::Outcome::NotSent, "{answer:?}");
    }

    #[test]
    fn a_lost_reply_is_unknown_and_the_far_answer_otherwise_comes_back_as_given() {
        let lost = Err(Lost::Unknown("cut".to_string()));
        let (reaching_lost, _) = reaching(&["pane.new"], Some(lost));
        let answer = carry(1, "lookout", new_there("op"), "pane.new", &reaching_lost);
        assert_eq!(answer.outcome(), api::Outcome::Unknown, "{answer:?}");

        let already = api::Answer {
            correlation: "r7".to_string(),
            outcome: api::Outcome::AlreadySo.into(),
            ..api::Answer::default()
        };
        let (reaching, carrier) = reaching(&["pane.new"], Some(Ok(already)));
        let answer = carry(1, "lookout", new_there("op"), "pane.new", &reaching);
        assert_eq!(
            (answer.outcome(), answer.correlation.as_str()),
            (api::Outcome::AlreadySo, "c1")
        );
        let sent = carrier.unwrap().sent.lock().unwrap().clone();
        let Some(api::request::Request::Pane(api::PaneRequest {
            request: Some(api::pane_request::Request::New(asked)),
        })) = &sent[0].request
        else {
            panic!("{sent:?}")
        };
        assert_eq!(asked.operation, "7:lookout:op", "kept apart from other clients' ids");
    }

    #[test]
    fn an_operation_from_a_client_with_no_name_is_refused_as_the_far_daemon_would() {
        let (reaching, carrier) = reaching(&["pane.new"], Some(Err(Lost::NotSent(String::new()))));
        let answer = carry(1, "", new_there("op"), "pane.new", &reaching);
        assert_eq!(answer.refusal(), api::Refusal::Invalid, "{answer:?}");
        let answer = carry(1, "lookout", new_there(""), "pane.new", &reaching);
        assert_eq!(answer.refusal(), api::Refusal::Invalid, "{answer:?}");
        assert!(carrier.unwrap().sent.lock().unwrap().is_empty());
    }

    #[test]
    fn two_clients_ids_never_meet_once_scoped() {
        assert_ne!(scoped("a:b", "c"), scoped("a", "b:c"));
        assert_eq!(scoped("lookout", "op-1"), "7:lookout:op-1");
    }

    #[test]
    fn a_pane_request_names_the_pane_it_is_about_and_a_new_pane_its_machine() {
        let send = api::Request {
            request: Some(api::request::Request::Pane(api::PaneRequest {
                request: Some(api::pane_request::Request::Send(api::SendToPane {
                    pane: "p1".to_string(),
                    ..api::SendToPane::default()
                })),
            })),
            ..api::Request::default()
        };
        assert!(matches!(about(&send), Some(("pane.send", About::Pane("p1")))));
        let here = api::Request {
            request: Some(api::request::Request::Pane(api::PaneRequest {
                request: Some(api::pane_request::Request::New(api::NewPane::default())),
            })),
            ..api::Request::default()
        };
        assert!(about(&here).is_none(), "a pane made with no machine named is made here");
    }

    #[test]
    fn a_close_with_options_is_bound_here_not_carried_raw() {
        let close =
            |with_parent: bool, after_turn: bool, guards: Option<api::Guards>| api::Request {
                request: Some(api::request::Request::Pane(api::PaneRequest {
                    request: Some(api::pane_request::Request::Close(api::ClosePane {
                        pane: "p1".to_string(),
                        with_parent,
                        after_turn,
                        guards,
                    })),
                })),
                ..api::Request::default()
            };
        assert!(matches!(
            about(&close(false, false, None)),
            Some(("pane.close", About::Pane("p1")))
        ));
        assert!(about(&close(true, false, None)).is_none());
        assert!(about(&close(false, true, None)).is_none());
        let guarded =
            api::Guards { operation: Some("cleanup".to_string()), ..api::Guards::default() };
        assert!(about(&close(false, false, Some(guarded))).is_none());
    }
}
