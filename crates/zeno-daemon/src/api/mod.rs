//! The API for other programs (MIP-10, Fencil: public-api-own-schema-and-version): a connection's
//! handshake, and the requests it serves.
//! `proto/zeno_api.proto`'s header is the API's documentation; `hub.rs` keeps every
//! connection's subscription, and `topics.rs` what each topic holds.

mod acting;
mod carrying;
pub(crate) mod followed;
mod forwards;
mod groups;
mod hub;
pub(crate) mod identity;
mod intents;
pub(crate) mod linked;
mod messages;
pub(crate) mod over_link;
mod pane;
pub(crate) mod panes;
mod plugins;
mod posting;
pub(crate) mod reading;
mod topics;
pub(crate) mod type_events;
mod ui;
mod workspace;

pub(crate) use hub::{Api, Cause, draw_epoch};
pub(crate) use intents::intent_ended;
pub(crate) use messages::{Published, Whereabouts, entry_of as message_entry, plugin_holding};
pub(crate) use plugins::{carry_plugin_action, carry_plugin_command};
pub(crate) use posting::is_invalid_post;
pub(crate) use topics::attention_event;

use std::collections::BTreeSet;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use prost::Message;
use zeno_api as api;
use zeno_api::connection;
use zeno_api::version::{API, serves};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_lua::host::Intent;

use crate::control::{Budget, Farewell, Outbox};
use crate::session::Shared;

/// Every request this daemon serves, by the name a client tests for in Welcome's features.
const REQUESTS: &[&str] = &[
    "api.cancel",
    "api.open_url",
    "api.operation",
    "api.read_pane",
    "api.subscribe",
    "forward.add",
    "forward.list",
    "forward.open",
    "forward.remove",
    "msg.ack",
    "msg.group_add",
    "msg.group_delete",
    "msg.group_new",
    "msg.group_remove",
    "msg.group_set",
    "msg.history",
    "msg.pause",
    "msg.post",
    "msg.resume",
    "msg.ring",
    "pane.adopt",
    "pane.call",
    "pane.clear",
    "pane.close",
    "pane.color",
    "pane.compact",
    "pane.describe",
    "pane.get",
    "pane.items",
    "pane.navigate_canvas",
    "pane.new",
    "pane.new_canvas",
    "pane.next_event",
    "pane.read_canvas",
    "pane.rename",
    "pane.reopen",
    "pane.reopenable",
    "pane.restart",
    "pane.restart_type",
    "pane.screenshot_canvas",
    "pane.scroll_canvas",
    "pane.send",
    "pane.set_hidden",
    "pane.set_quiet",
    "pane.set_seen",
    "pane.type",
    "pane.write_canvas",
    "plugin.list_actions",
    "plugin.run_action",
    "plugin.run_command",
    "ui.ack_submission",
    "ui.put_overlay",
    "ui.remove_overlay",
    "ui.respond",
    "workspace.change",
    "workspace.get",
    "workspace.screenshot_window",
];

/// Every topic a subscription may name.
const TOPICS: [api::Topic; 7] = [
    api::Topic::Panes,
    api::Topic::Machines,
    api::Topic::Messages,
    api::Topic::Attention,
    api::Topic::Places,
    api::Topic::Plugins,
    api::Topic::Workspace,
];

/// What a connection another machine's daemon opened over the link may ask for: its panes, and
/// never what the human is doing or saying here, which the link for messages carries under its
/// own checks.
const PEER_TOPICS: [api::Topic; 3] =
    [api::Topic::Panes, api::Topic::Machines, api::Topic::Messages];

/// Request capabilities already supported at the API floor.
const BASE_OPTIONS: [&str; 7] = [
    // 0.3: `msg.post` answering a question with no answer picked, in its own words.
    "msg.post.answer_in_words",
    // 0.3: `msg.post` naming the offered answer its author recommends.
    "msg.post.recommended",
    // 0.5: `msg.post` asking for no reply.
    "msg.post.no_reply",
    // 0.8: `pane.reopen` naming the linked machine the pane ran on.
    "pane.reopen.machine",
    // 0.8: `msg.post` asking to reach its addressees once they are idle.
    "msg.post.delivery",
    // 0.8: compactions, clears and queued lines can carry guards.
    "pane.guards",
    // 0.8: `plugin.run_action` naming the pane its caller sits in.
    "plugin.run_action.caller_pane",
];

/// Read-side capabilities already supported at the API floor.
const BASE_FIELDS: [&str; 11] = [
    "pane.session_transcript",
    "msg.post.recipient_outcomes",
    "machines.linked",
    "groups.linked",
    "machines.ssh_links",
    "pane.facts.context_tokens",
    "pane.rest",
    "pane.last_input_at_ms",
    "pane.context_generation",
    "msg.post.via_plugin",
    "pane.program_status",
];

/// The longest correlation id a request may carry, which the schema promises. Its answer and its
/// events repeat it, so with no bound a request that fits in a frame could be answered in one
/// past [`connection::LARGEST_MESSAGE`].
const LONGEST_CORRELATION: usize = 1024;

/// What a client may have waiting before it is dropped. Twice the largest message, so that one
/// snapshot alone never trips it; the schema's header promises these numbers.
const BUDGET: Budget = Budget { messages: 4096, bytes: 2 * connection::LARGEST_MESSAGE as usize };

/// How long a client that fell behind has to read again before it is hung up on without being
/// told why. The schema's header promises it.
const FAREWELL_PATIENCE: Duration = Duration::from_secs(5);

/// Plugin calls, canvas screenshots, scrolls and steps that can wait independently on a daemon's
/// shared link channel.
const MAX_CARRIED_WAITING_CALLS: usize = 64;

/// The byte budget a debug build uses instead of [`BUDGET`]'s, when set: the one way a test
/// gets a client past its budget without queueing 32 MiB. A shipped daemon never reads it.
pub(crate) const BUDGET_SAID: &str = "ZENO_DAEMON_API_BUDGET";

/// What this daemon serves, as Welcome and each machine in a snapshot say it.
pub(crate) fn features() -> api::Features {
    let manifest = api::features::manifest();
    api::Features {
        requests: REQUESTS.iter().map(ToString::to_string).collect(),
        topics: TOPICS.iter().map(|topic| (*topic).into()).collect(),
        options: feature_names(&BASE_OPTIONS, &manifest.options, manifest),
        fields: feature_names(&BASE_FIELDS, &manifest.fields, manifest),
        overlay_features: zeno_core::overlay::RUNTIME.to_wire(),
    }
}

fn feature_names(
    base: &[&str],
    added: &[api::features::Feature],
    manifest: &api::features::Manifest,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    base.iter()
        .copied()
        .chain(added.iter().map(|row| row.entry.as_str()))
        .filter(|name| manifest.serves(name) && seen.insert(*name))
        .map(str::to_string)
        .collect()
}

/// Test-only: the API version this daemon says it speaks, as `0.3`, in its Welcome and in the
/// Hello it opens a channel to a linked daemon with. Every daemon a test starts is one build, so
/// this is how a test puts a breaking API minor between two. Debug builds only.
const API_SAID: &str = "ZENO_DAEMON_API_SAID";

/// The API version this daemon says it speaks: its own, or in a debug build what [`API_SAID`]
/// names.
pub(crate) fn said_api() -> api::Version {
    let said = cfg!(debug_assertions).then(|| std::env::var(API_SAID).ok()).flatten();
    let said = said.as_deref().and_then(|said| said.split_once('.')).and_then(|(major, minor)| {
        Some(api::Version { major: major.parse().ok()?, minor: minor.parse().ok()? })
    });
    said.unwrap_or(API)
}

/// Serves an API connection whose Hello, `hello`, has been read and not yet answered.
pub(crate) fn serve(stream: UnixStream, hello: &[u8], shared: &Arc<Shared>) {
    serve_as(stream, hello, shared, hub::Reach::Linked, None);
}

/// [`serve`] for a connection that hears `reach`.
fn serve_as(
    mut stream: UnixStream,
    hello: &[u8],
    shared: &Arc<Shared>,
    reach: hub::Reach,
    carried: Option<Arc<over_link::CarriedCalls>>,
) {
    let hello = match api::Hello::decode(hello) {
        Ok(hello) => hello,
        Err(error) => {
            log::warn(
                "daemon.api.no_hello",
                fields! {
                    "error" => error,
                    "impact" => "the connection was closed; whatever dialed was not answered",
                    "check" => "whether the client builds its Hello from zeno_api.proto",
                },
            );
            return;
        }
    };
    let client = hello.client.unwrap_or_default();
    let name = client.name.clone();
    let client = format!("{} {}", client.name, client.version).trim().to_string();
    // A channel inside a link is under the daemon protocol's version rule, which the link's own
    // handshake held it to (`docs/contracts.md`, section 6.5): a breaking API minor on one
    // daemon costs the link nothing.
    let judged = if matches!(reach, hub::Reach::OwnOnly) {
        Ok(())
    } else {
        hello
            .api
            .ok_or_else(|| "the hello names no API version".to_string())
            .and_then(|theirs| serves(&theirs))
    };
    let answer = match judged {
        Ok(()) => api::hello_answer::Answer::Welcome(api::Welcome {
            api: Some(said_api()),
            // Whatever the reach: another machine's daemon shows its own programs what this one
            // serves programs here, which is not what it is served itself (`PEER_TOPICS`).
            machine: Some(shared.api.machine()),
        }),
        Err(reason) => {
            log::warn(
                "daemon.api.refused",
                fields! {
                    "client" => client,
                    "reason" => reason,
                    "impact" => "that program cannot use this daemon's API",
                    "check" => "which API version the program was built against",
                },
            );
            api::hello_answer::Answer::Refused(api::Refused { reason, api: Some(API) })
        }
    };
    let welcomed = matches!(answer, api::hello_answer::Answer::Welcome(_));
    let answer = api::HelloAnswer { answer: Some(answer) };
    if connection::send(&mut stream, &answer).is_err() || !welcomed {
        return;
    }
    let _ = stream.set_read_timeout(None);
    let outbox = match Outbox::open_with(&stream, budget(), Some(farewell())) {
        Ok(outbox) => outbox,
        Err(error) => {
            log::error(
                "daemon.api.not_served",
                fields! {
                    "client" => client,
                    "error" => error,
                    "impact" => "this program's connection is closed unanswered",
                    "check" => "whether the daemon is out of threads or descriptors",
                },
            );
            return;
        }
    };
    let id = outbox.id;
    shared.api.open(outbox.clone(), reach);
    log::info("daemon.api.opened", fields! { "connection" => id, "client" => client });
    let caller = Caller { connection: id, client: name, outbox: outbox.clone(), reach, carried };
    serve_requests(&mut stream, shared, &caller);
    shared.api.close(id);
    zeno_core::diagnostics::poison::lock(&shared.overlays, "daemon.overlays").disconnect(&outbox);
    // A program that sent its requests and closed its end still reads their answers.
    outbox.flush(FAREWELL_PATIENCE);
    let _ = stream.shutdown(Shutdown::Both);
    log::info("daemon.api.closed", fields! { "connection" => id });
}

fn serve_requests(stream: &mut UnixStream, shared: &Arc<Shared>, caller: &Caller) {
    let mut waiting_calls = Vec::new();
    loop {
        match connection::receive::<api::Request>(stream) {
            Ok(Some(request))
                if caller.reach == hub::Reach::OwnOnly
                    && request.correlation.len() <= LONGEST_CORRELATION
                    && waits_on_another_party(&request) =>
            {
                run_carried_apart(shared, caller, request, &mut waiting_calls);
            }
            Ok(Some(request)) => handle(shared, caller, request),
            Ok(None) => break,
            Err(error) => {
                log::warn(
                    "daemon.api.unreadable",
                    fields! {
                        "connection" => caller.connection,
                        "error" => error,
                        "impact" => "the connection is closed; its program has to reconnect",
                        "check" => "whether the program frames its requests as zeno_api.proto \
                                    says",
                    },
                );
                break;
            }
        }
    }
}

/// The connection a request came in on.
#[derive(Clone)]
struct Caller {
    connection: u64,
    /// The client's name from its Hello, which scopes its operation ids.
    client: String,
    outbox: Outbox,
    reach: hub::Reach,
    /// On a channel another machine's daemon opened: who called what it carries here.
    carried: Option<Arc<over_link::CarriedCalls>>,
}

fn runs_plugin(request: &api::Request) -> bool {
    use api::plugin_request::Request as Plugin;
    matches!(
        request.request,
        Some(api::request::Request::Plugin(api::PluginRequest {
            request: Some(Plugin::RunAction(_) | Plugin::RunCommand(_)),
        }))
    )
}

/// A request whose answer waits on a plugin or on a window, which can take seconds and so runs on
/// a thread of its own when carried, leaving the link channel free for other requests.
fn waits_on_another_party(request: &api::Request) -> bool {
    runs_plugin(request)
        || matches!(
            request.request,
            Some(api::request::Request::Pane(api::PaneRequest {
                request: Some(
                    api::pane_request::Request::ScreenshotCanvas(_)
                        | api::pane_request::Request::ScrollCanvas(_)
                        | api::pane_request::Request::NavigateCanvas(_)
                        | api::pane_request::Request::NextEvent(_)
                        | api::pane_request::Request::Items(_)
                        | api::pane_request::Request::Call(_)
                ),
            }))
        )
}

fn run_carried_apart(
    shared: &Arc<Shared>,
    caller: &Caller,
    request: api::Request,
    calls: &mut Vec<JoinHandle<()>>,
) {
    // A link channel carries requests from many local connections. Public clients retain
    // their in-order replies on each connection.
    calls.retain(|call| !call.is_finished());
    let correlation = request.correlation.clone();
    let failed = if calls.len() == MAX_CARRIED_WAITING_CALLS {
        "too many plugin calls and canvas requests are waiting on this link".to_string()
    } else {
        let started = std::thread::Builder::new().name("carried-waiting".to_string()).spawn({
            let (shared, caller) = (Arc::clone(shared), caller.clone());
            move || handle(&shared, &caller, request)
        });
        match started {
            Ok(call) => {
                calls.push(call);
                return;
            }
            Err(error) => format!("could not run the request: {error}"),
        }
    };
    shared.api.answer(caller.connection, refused(correlation, api::Refusal::Unavailable, failed));
}

const NO_SUCH_REQUEST: &str =
    "this daemon serves no such request; its Welcome lists the ones it does";

/// Why another machine's daemon may not ask for `request` on its link to this one.
fn kept_from_other_machines(request: &api::Request) -> Option<&'static str> {
    use api::msg_request::Request as Msg;
    use api::request::Request as Namespace;
    match &request.request {
        // Waking a member again acts as Zeno and names no author.
        Some(Namespace::Msg(api::MsgRequest { request: Some(Msg::History(_) | Msg::Ring(_)) })) => {
            None
        }
        // The link for messages checks every name another machine sends, so that it cannot act
        // as this machine's participants; a channel of the API must not be a way around that.
        Some(Namespace::Msg(_)) => Some(
            "a connection from another machine's daemon reads messages and never writes them; \
             a change to a group crosses the link as messages do",
        ),
        // An SSH machine could otherwise open a port on this one.
        Some(Namespace::Forward(_)) => {
            Some("SSH forwards are not another machine's to read or change")
        }
        _ => None,
    }
}

fn handle(shared: &Arc<Shared>, caller: &Caller, request: api::Request) {
    use api::request::Request as Namespace;
    if caller.reach == hub::Reach::OwnOnly
        && let Some(why) = kept_from_other_machines(&request)
    {
        let answer = refused(request.correlation, api::Refusal::Unsupported, why);
        return shared.api.answer(caller.connection, answer);
    }
    if request.correlation.len() <= LONGEST_CORRELATION
        && (pane::sent_where_its_type_opens(shared, caller, &request)
            || carrying::carried(shared, caller, &request))
    {
        return;
    }
    let correlation = request.correlation;
    if correlation.len() > LONGEST_CORRELATION {
        let reason = format!(
            "a correlation id is at most {LONGEST_CORRELATION} bytes and this one is {}, so this \
             answer carries none; nothing was done",
            correlation.len()
        );
        let answer = refused(String::new(), api::Refusal::Invalid, reason);
        return shared.api.answer(caller.connection, answer);
    }
    match request.request {
        Some(Namespace::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Subscribe(asked)),
        })) => {
            subscribe(shared, caller, correlation, &asked);
        }
        Some(Namespace::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunAction(asked)),
        })) => plugins::run_action(shared, caller, correlation, asked),
        Some(Namespace::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunCommand(asked)),
        })) => plugins::run_command(shared, caller, correlation, asked),
        Some(Namespace::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::ListActions(_)),
        })) => plugins::list_actions(shared, caller, correlation),
        Some(Namespace::Ui(asked)) => ui::handle(shared, caller, correlation, asked),
        Some(Namespace::Forward(asked)) => forwards::handle(shared, caller, correlation, asked),
        Some(Namespace::Workspace(asked)) => workspace::handle(shared, caller, correlation, asked),
        Some(Namespace::Pane(api::PaneRequest { request: Some(asked) })) => {
            pane_request(shared, caller, correlation, asked);
        }
        Some(Namespace::Msg(api::MsgRequest {
            request: Some(api::msg_request::Request::History(asked)),
        })) => {
            let own_only = caller.reach == hub::Reach::OwnOnly;
            // A statement of its own, so the messages lock is let go before a page is carried
            // across: the other daemon's answer may need its own lock, and this one's.
            let paged = shared.messages().history(&asked, usize::MAX, own_only);
            let answer = match paged {
                Ok(page) => api::Answer {
                    correlation,
                    outcome: api::Outcome::Done.into(),
                    detail: Some(api::answer::Detail::Page(page)),
                    ..api::Answer::default()
                },
                // Not held here, so a linked machine's, unless it went meanwhile.
                Err(_) if !own_only && carrying::history(shared, caller, &correlation, &asked) => {
                    return;
                }
                Err(reason) => refused(correlation, api::Refusal::NotFound, reason),
            };
            shared.api.answer(caller.connection, answer);
        }
        Some(Namespace::Msg(api::MsgRequest {
            request: Some(api::msg_request::Request::Post(asked)),
        })) => posting::post(shared, caller, correlation, &asked),
        Some(Namespace::Msg(api::MsgRequest {
            request: Some(api::msg_request::Request::Ack(asked)),
        })) => posting::ack(shared, caller, correlation, &asked),
        Some(Namespace::Msg(api::MsgRequest {
            request: Some(api::msg_request::Request::Ring(asked)),
        })) => intents::ring(shared, caller, correlation, &asked),
        Some(Namespace::Msg(api::MsgRequest { request: Some(asked) })) => {
            groups::change(shared, caller, correlation, asked);
        }
        Some(Namespace::Api(api::ApiRequest {
            request: Some(api::api_request::Request::ReadPane(asked)),
        })) => read_pane(shared, caller.connection, correlation, &asked),
        Some(Namespace::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Operation(asked)),
        })) => intents::read_operation(shared, caller, correlation, &asked),
        Some(Namespace::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Cancel(asked)),
        })) => intents::cancel(shared, caller, correlation, &asked),
        Some(Namespace::Api(api::ApiRequest {
            request: Some(api::api_request::Request::OpenUrl(asked)),
        })) => open_url(shared, caller, correlation, &asked),
        _ => shared.api.answer(
            caller.connection,
            refused(correlation, api::Refusal::Unsupported, NO_SUCH_REQUEST),
        ),
    }
}

fn pane_request(
    shared: &Arc<Shared>,
    caller: &Caller,
    correlation: String,
    asked: api::pane_request::Request,
) {
    use api::pane_request::Request as Pane;
    match asked {
        Pane::New(asked) => pane::new(shared, caller, correlation, &asked),
        Pane::Send(asked) => acting::send(shared, caller, correlation, &asked),
        Pane::Close(asked) => acting::close(shared, caller, correlation, &asked),
        Pane::Compact(asked) => intents::compact(shared, caller, correlation, &asked),
        Pane::Clear(asked) => intents::clear(shared, caller, correlation, &asked),
        Pane::Type(asked) => intents::type_text(shared, caller, correlation, &asked),
        Pane::Rename(asked) => {
            let guards = asked.guards.as_ref();
            intents::set_on_pane(shared, caller, correlation, guards, |guards| Intent::Rename {
                pane: asked.pane.clone(),
                name: asked.name.clone(),
                guards,
            });
        }
        Pane::Color(asked) => {
            let guards = asked.guards.as_ref();
            intents::set_on_pane(shared, caller, correlation, guards, |guards| Intent::Color {
                pane: asked.pane.clone(),
                color: asked.color.clone(),
                guards,
            });
        }
        Pane::RestartType(asked) => {
            let guards = asked.guards.as_ref();
            intents::set_on_pane(shared, caller, correlation, guards, |guards| {
                Intent::RestartType {
                    pane: asked.pane.clone(),
                    start_over: asked.start_over,
                    guards,
                }
            });
        }
        Pane::SetQuiet(asked) => {
            let guards = asked.guards.as_ref();
            intents::set_on_pane(shared, caller, correlation, guards, |guards| Intent::Quiet {
                pane: asked.pane.clone(),
                quiet: asked.quiet,
                guards,
            });
        }
        Pane::SetSeen(asked) => {
            let guards = asked.guards.as_ref();
            intents::set_on_pane(shared, caller, correlation, guards, |guards| Intent::Seen {
                pane: asked.pane.clone(),
                seen: asked.seen,
                guards,
            });
        }
        Pane::SetHidden(asked) => {
            let guards = asked.guards.as_ref();
            intents::set_on_pane(shared, caller, correlation, guards, |guards| Intent::Hidden {
                pane: asked.pane.clone(),
                hidden: asked.hidden,
                guards,
            });
        }
        Pane::Restart(asked) => acting::restart(shared, caller, correlation, &asked),
        Pane::Reopen(asked) => pane::reopen(shared, caller, correlation, &asked),
        Pane::Adopt(asked) => intents::adopt(shared, caller, correlation, asked),
        Pane::Call(asked) => intents::call(shared, caller, correlation, asked),
        Pane::Reopenable(api::ListReopenable {}) => pane::reopenable(shared, caller, correlation),
        Pane::NewCanvas(asked) => pane::canvas::new(shared, caller, correlation, asked),
        Pane::WriteCanvas(asked) => pane::canvas::write(shared, caller, correlation, asked),
        Pane::ReadCanvas(asked) => pane::canvas::read(shared, caller, correlation, asked),
        Pane::ScreenshotCanvas(asked) => {
            pane::canvas::screenshot(shared, caller, correlation, &asked);
        }
        Pane::ScrollCanvas(asked) => {
            pane::canvas::scroll(shared, caller, correlation, &asked);
        }
        Pane::NavigateCanvas(asked) => {
            pane::canvas::navigate(shared, caller, correlation, asked);
        }
        asked @ (Pane::Describe(_) | Pane::Get(_) | Pane::Items(_)) => {
            let read = crate::verbs::pane_type::read(shared, &asked);
            shared.api.answer(caller.connection, type_read(correlation, read));
        }
        Pane::NextEvent(asked) => {
            let read = crate::verbs::pane_type::next_event(shared, asked);
            shared.api.answer(caller.connection, type_read(correlation, read));
        }
    }
}

/// An answer saying a request was refused, for `reason`.
fn refused(correlation: String, refusal: api::Refusal, reason: impl Into<String>) -> api::Answer {
    api::Answer {
        correlation,
        outcome: api::Outcome::Refused.into(),
        refusal: refusal.into(),
        reason: reason.into(),
        ..api::Answer::default()
    }
}

fn subscribe(shared: &Shared, caller: &Caller, correlation: String, asked: &api::Subscribe) {
    let (connection, reach) = (caller.connection, caller.reach);
    let topics = match topics_of(asked, reach) {
        Ok(topics) => topics,
        Err(reason) => {
            let answer = refused(correlation, api::Refusal::Unsupported, reason);
            return shared.api.answer(connection, answer);
        }
    };
    if topics.contains(&api::Topic::Plugins)
        && let Err(reason) = shared.plugins.wait_for_publications()
    {
        let answer = refused(correlation, api::Refusal::Unavailable, reason);
        return shared.api.answer(connection, answer);
    }
    let mut snapshot = api::Snapshot {
        topics: topics.iter().map(|topic| (*topic).into()).collect(),
        ..api::Snapshot::default()
    };
    let joining = {
        let mut session = shared.lock();
        if topics.contains(&api::Topic::Panes) {
            session.forget_expired_closed();
        }
        let state = if session.restoring() {
            api::SourceState::Restoring
        } else {
            api::SourceState::Current
        };
        snapshot.sources = vec![api::SourceStatus {
            source: Some(shared.api.source()),
            state: state.into(),
            unreachable_since_ms: None,
        }];
        let joining = shared.api.begin(connection);
        if let Some(joining) = &joining {
            topics::join_under_session(&session, shared, joining, reach, &topics, &mut snapshot);
        }
        joining
    };
    let Some(joining) = joining else { return };
    topics::join_under_messages(shared, &joining, reach, &topics, &mut snapshot);
    if topics.contains(&api::Topic::Plugins) {
        shared.api.join_plugins(&joining, &mut snapshot);
    }
    shared.api.linked.join(&shared.api, &joining, reach, &topics, &mut snapshot);
    shared.api.go_live(&joining, correlation, snapshot);
}

fn open_url(shared: &Shared, caller: &Caller, correlation: String, asked: &api::OpenUrl) {
    let answer = if caller.reach == hub::Reach::OwnOnly {
        // It would reach this machine's browser, where each daemon opens pages only for programs
        // connected to it.
        let reason = "a connection from another machine's daemon opens no URL here";
        refused(correlation, api::Refusal::Unsupported, reason)
    } else {
        let opened = crate::verbs::open_url::open(shared, &asked.url, &caller.client);
        done_by_a_window(correlation, opened)
    };
    shared.api.answer(caller.connection, answer);
}

/// The answer to a request a window carried out, which may have happened when it never said.
fn done_by_a_window(
    correlation: String,
    done: Result<(), (zeno_verbs::Reason, String)>,
) -> api::Answer {
    use zeno_verbs::Reason;

    let (reason, why) = match done {
        Ok(()) => {
            return api::Answer {
                correlation,
                outcome: api::Outcome::Done.into(),
                ..api::Answer::default()
            };
        }
        Err(refused) => refused,
    };
    let refusal = match reason {
        Reason::NoAnswer => {
            return api::Answer {
                correlation,
                outcome: api::Outcome::Unknown.into(),
                reason: why,
                ..api::Answer::default()
            };
        }
        reason => refusal_of(reason),
    };
    refused(correlation, refusal, why)
}

fn refusal_of(reason: zeno_verbs::Reason) -> api::Refusal {
    use zeno_verbs::Reason;
    match reason {
        Reason::NoPane => api::Refusal::NotFound,
        Reason::Invalid => api::Refusal::Invalid,
        Reason::Policy => api::Refusal::Policy,
        Reason::NeedsWindow => api::Refusal::NeedsWindow,
        Reason::RateLimited => api::Refusal::Limit,
        Reason::Unreachable => api::Refusal::Unavailable,
        _ => api::Refusal::Unspecified,
    }
}

/// The answer to a request that reads the type of a pane.
fn type_read(correlation: String, read: crate::verbs::pane_type::Read) -> api::Answer {
    use zeno_verbs::Reason;
    match read {
        Ok(detail) => api::Answer {
            correlation,
            outcome: api::Outcome::Done.into(),
            detail: Some(detail),
            ..api::Answer::default()
        },
        Err((Reason::Unsupported | Reason::PeerTooOld, why)) => {
            refused(correlation, api::Refusal::Unsupported, why)
        }
        Err((reason, why)) => refused(correlation, refusal_of(reason), why),
    }
}

/// Reads the page outside the session's lock, as the control connection's `pane.read` does: a
/// page of 4 MiB takes a while to format, and nothing else should wait on it.
fn read_pane(shared: &Shared, connection: u64, correlation: String, asked: &api::ReadPane) {
    if let Some(api::read_pane::Rows::Find(text)) = &asked.rows {
        let finding = shared
            .lock()
            .finding(proto::pane_request::Find { pane: asked.pane.clone(), text: text.clone() });
        let reply = finding.map_or_else(|refused| refused, |finding| finding.find());
        let answer = if let Some(proto::answer::Detail::PaneMatches(matches)) =
            reply.detail.map(|detail| *detail)
        {
            api::Answer {
                correlation,
                outcome: api::Outcome::Done.into(),
                detail: Some(api::answer::Detail::PaneMatches(api::PaneMatches {
                    rows: matches.rows,
                    alternate: matches.alternate,
                })),
                ..api::Answer::default()
            }
        } else {
            let kind = if reply.outcome == proto::Outcome::NotThere {
                api::Refusal::NotFound
            } else {
                api::Refusal::Invalid
            };
            refused(correlation, kind, reply.reason)
        };
        return shared.api.answer(connection, answer);
    }
    let reading = shared.lock().reading(&reading::asked(asked));
    let answer = match reading {
        Err(rejected) => {
            let kind = if rejected.outcome == proto::Outcome::NotThere {
                api::Refusal::NotFound
            } else {
                api::Refusal::Invalid
            };
            refused(correlation, kind, rejected.reason)
        }
        Ok(reading) => match reading.page() {
            Some(text) => api::Answer {
                correlation,
                outcome: api::Outcome::Done.into(),
                detail: Some(api::answer::Detail::PaneText(reading::page(text))),
                ..api::Answer::default()
            },
            None => refused(
                correlation,
                api::Refusal::Unspecified,
                format!(
                    "no turn has started in pane {} since this daemon began watching it, so there \
                     is no last turn to read; read its newest rows instead",
                    asked.pane
                ),
            ),
        },
    };
    shared.api.answer(connection, answer);
}

/// The topics a subscribe from a connection that hears `reach` names, once each, or why it is
/// refused.
fn topics_of(asked: &api::Subscribe, reach: hub::Reach) -> Result<BTreeSet<api::Topic>, String> {
    let served: &[api::Topic] = match reach {
        hub::Reach::Linked => &TOPICS,
        hub::Reach::OwnOnly => &PEER_TOPICS,
    };
    asked
        .topics
        .iter()
        .map(|&value| {
            api::Topic::try_from(value).ok().filter(|topic| served.contains(topic)).ok_or_else(
                || {
                    format!(
                        "this daemon serves no topic {value}; its Welcome lists the topics it \
                         does, and nothing was subscribed"
                    )
                },
            )
        })
        .collect()
}

fn budget() -> Budget {
    let said =
        cfg!(debug_assertions).then(|| std::env::var(BUDGET_SAID).ok()?.parse().ok()).flatten();
    Budget { bytes: said.unwrap_or(BUDGET.bytes), ..BUDGET }
}

/// What a connection that fell behind is told, and the daemon's log with it.
fn farewell() -> Farewell {
    let budget = budget();
    Farewell {
        words: Box::new(move |at| {
            log::warn(
                "daemon.api.fell_behind",
                fields! {
                    "epoch" => at.epoch,
                    "reached" => at.number,
                    "budget" => budget,
                    "impact" => "the program is told so and hung up on; it subscribes again and \
                                 starts from a new snapshot",
                    "check" => "whether the program stopped reading its connection",
                },
            );
            let detail = format!(
                "this program stopped reading, and more than {budget} waited for it; subscribe \
                 again"
            );
            hub::frame(hub::ended(api::ended::Reason::FellBehind, at, detail)).to_vec()
        }),
        patience: FAREWELL_PATIENCE,
    }
}

/// The API of the daemon serving `socket`, in its run `instance`.
pub(crate) fn of_daemon(socket: &Path, instance: u64) -> Arc<Api> {
    Api::new(api::Machine {
        source: Some(api::Source { daemon: identity::of(socket), instance }),
        name: crate::effects::host_name(),
        version: crate::server::said_version(),
        features: Some(features()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking(topic: api::Topic) -> api::Subscribe {
        api::Subscribe { topics: vec![topic.into()] }
    }

    #[test]
    fn another_machines_daemon_cannot_subscribe_to_the_workspace() {
        let asked = asking(api::Topic::Workspace);

        assert!(topics_of(&asked, hub::Reach::OwnOnly).is_err());
        assert_eq!(
            topics_of(&asked, hub::Reach::Linked),
            Ok(BTreeSet::from([api::Topic::Workspace]))
        );
    }

    #[test]
    fn another_machines_daemon_may_not_read_or_change_the_forwards() {
        use api::forward_request::Request as Asked;
        let asked = [
            Asked::Add(api::AddForward::default()),
            Asked::List(api::ListForwards::default()),
            Asked::Remove(api::RemoveForward::default()),
            Asked::Open(api::OpenForward::default()),
        ];
        for asked in asked {
            let forward = api::ForwardRequest { request: Some(asked) };
            let request = api::Request {
                request: Some(api::request::Request::Forward(forward)),
                ..api::Request::default()
            };
            assert!(kept_from_other_machines(&request).is_some(), "{request:?}");
        }
    }
}
