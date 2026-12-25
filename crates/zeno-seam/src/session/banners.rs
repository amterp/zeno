//! The banners for messages to the human, as the app keeps them (mip/0009-group-conversation.md,
//! section 5; Fencil: zeno-own-message-ui): the core's model, fed by the daemons' notices, filled
//! by fetching each message from
//! its group's log as the human, and told what the human did - a reply posted as the human, a
//! dismissal, a reply being written.
//!
//! Banners are about the whole app, like the attention they come from: one stack, which the shell
//! draws in the window in front.

use std::collections::BTreeMap;
use std::sync::Mutex;

use zeno_core::attention::GroupKey;
use zeno_core::banners::Message;
use zeno_core::composition::DaemonId;
use zeno_core::conversation::{Answering, Entry, What};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::markdown;
use zeno_core::posting::Sent;
use zeno_daemon_client::convert::messaging;
use zeno_daemon_proto::msg_request::{self, Request as Asked};

use super::posting::Answers;
use super::{PaneId, SESSION, announce_asking, answer_as_human, posting};
use crate::proto::{DismissBanner, Event, Response, event};
use crate::{convert, ffi};

/// Fetches the message numbered `seq` from `group`'s log for its banner, off the caller's thread:
/// the caller is a daemon's notice thread, which must not wait on that daemon's answer.
pub(super) fn fetch(group: &GroupKey, seq: u64) {
    let spawned = std::thread::Builder::new().name("zeno-banner-fetch".into()).spawn({
        let group = group.clone();
        move || {
            let (fetched, called) = fetch_message(&group, seq);
            if let Err(why) = &fetched {
                log::warn(
                    "banner.fetch_failed",
                    fields! {
                        "daemon" => group.daemon.to_string(),
                        "group" => group.group.clone(),
                        "seq" => seq,
                        "error" => why.clone(),
                        "impact" => "the banner says how many messages wait and from whom, but \
                                     not what the newest says, and takes no reply",
                        "check" => "whether the daemon answers `zeno msg log` for that group; \
                                    opening the conversation shows the message",
                    },
                );
            }
            let changed = {
                let mut session = poison::lock(&SESSION, "session");
                if let Ok((_, preview)) = &fetched
                    && session
                        .attention
                        .human_notice(&group)
                        .is_some_and(|notice| notice.last == seq)
                {
                    session.asking_previews.insert(group.clone(), (seq, preview.clone()));
                }
                session.banners.fetched(&group, seq, fetched.map(|(message, _)| message), called)
            };
            if changed {
                announce();
            }
            announce_asking();
        }
    });
    if let Err(error) = spawned {
        let why = format!("no thread could be started to fetch it ({error})");
        let changed = poison::lock(&SESSION, "session").banners.fetched(
            group,
            seq,
            Err(why),
            BTreeMap::new(),
        );
        if changed {
            announce();
        }
    }
}

/// The message, and the callsign of each pane participant the daemon's answer named, by which the
/// banner names its author as the conversation does.
fn fetch_message(
    group: &GroupKey,
    seq: u64,
) -> (Result<(Message, String), String>, BTreeMap<String, String>) {
    // Bounded above too, so the answer is the one entry rather than everything after it. A
    // daemon before 1.8 drops `before` and answers with the rest of the log, which `find` below
    // still reads the entry out of.
    let log = msg_request::Log {
        group: group.group.clone(),
        since: seq.saturating_sub(1),
        before: Some(seq + 1),
        ..Default::default()
    };
    let answer = match answer_as_human(&group.daemon, Asked::Log(log)) {
        Ok(answer) => answer,
        Err(refusal) => return (Err(refusal.detail().to_string()), BTreeMap::new()),
    };
    let entry = messaging::log_page(&answer, &group.group)
        .entries
        .into_iter()
        .find(|entry| entry.seq == seq);
    let message = match entry {
        Some(Entry { at_ms, what: What::Message(message), .. }) => {
            let preview = markdown::plain(&message.blocks).chars().take(280).collect();
            Ok((Message::of(seq, at_ms, &message), preview))
        }
        Some(_) => Err(format!("entry #{seq} in the group's log is not a message")),
        None => Err(format!("the group's log holds no message #{seq}")),
    };
    (message, answer.called.into_iter().collect())
}

/// Replies to the message the banner for `group` shows, as the human, to its author: `note`, and
/// the answer picked in the banner, if any. A reply that was kept reads the group through that
/// message, since the human has seen it, and no further: what arrived after it stays unread. It
/// reads nothing when an older message still waits, since the banner showed only the newest and
/// that one may never have been seen, or was dismissed to stay unread.
pub(crate) fn reply(daemon: &str, group: &str, seq: u64, note: &str) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let reply = poison::lock(&SESSION, "session").banners.reply(&key, seq, note);
    let reply = match reply {
        Ok(reply) => reply,
        Err(why) => return Response::failure(why),
    };
    announce();
    let answering = reply.answering.map(|(question, answer)| Answering { question, answer });
    let answers = answering.as_ref().map(|answering| Answers { answering, to_zeno: reply.to_zeno });
    let sent =
        posting::post_as_human(&key, &reply.to, note, &reply.body, answers.as_ref(), None, seq);
    let outcome = posting::outcome(&sent);
    let posted = matches!(sent, Sent::Posted { .. });
    let response = posting::response(&sent);
    // The banner settles before the group is read: that is a second round trip to the daemon, and
    // a kept reply's banner must not wait on it.
    poison::lock(&SESSION, "session").banners.replied(&key, seq, sent);
    announce();
    let read = if !posted {
        "not attempted"
    } else if older_message_waits(&key, seq) {
        "skipped, an older message still waits"
    } else if read_through(&key, seq).is_ok() {
        "yes"
    } else {
        "failed"
    };
    log::info(
        "banner.replied",
        fields! {
            "daemon" => daemon,
            "group" => group,
            "seq" => seq,
            "outcome" => outcome,
            "read_through" => read,
        },
    );
    response
}

/// Whether a message before `seq` still waits for the human in `group`, which the banner for `seq`
/// did not show.
fn older_message_waits(group: &GroupKey, seq: u64) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.attention.human_notice(group).is_some_and(|notice| notice.first < seq)
}

/// Moves the human's place in `group` through the message they acted on.
fn read_through(group: &GroupKey, seq: u64) -> Result<(), String> {
    let ack =
        Asked::Ack(msg_request::Ack { group: group.group.clone(), through: seq, hook: false });
    let acked =
        answer_as_human(&group.daemon, ack).map(|_| ()).map_err(|why| why.detail().to_string());
    if let Err(why) = &acked {
        log::warn(
            "banner.read_through_failed",
            fields! {
                "daemon" => group.daemon.to_string(),
                "group" => group.group.clone(),
                "seq" => seq,
                "error" => why.clone(),
                "impact" => "the banner is down, but the group still \
                             counts the message as unread, so it stays in the Needs you strip",
                "check" => "whether the daemon is older than the app (`msg.ack` needs 1.9) or \
                            was unreachable; scrolling to the conversation's end reads the group",
            },
        );
    }
    acked
}

/// Settles the clicked notice even if macOS delivered it before Zeno drew a card for it.
pub(crate) fn helpers_shown(notice: &DismissBanner) {
    let key = GroupKey { daemon: DaemonId::new(&notice.daemon_id), group: notice.group.clone() };
    let (dismissed, first) = {
        let mut session = poison::lock(&SESSION, "session");
        let dismissed = session.banners.dismiss(&key, notice.seq).is_ok();
        let first = session.attention.human_notice(&key).map(|waiting| waiting.first);
        (dismissed, first)
    };
    if dismissed {
        announce();
    }
    if first == Some(notice.seq) {
        let _ = read_through(&key, notice.seq);
    }
}

/// Takes down the banner showing `seq`, without reading its group.
pub(crate) fn dismiss(daemon: &str, group: &str, seq: u64) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let dismissed = poison::lock(&SESSION, "session").banners.dismiss(&key, seq);
    match dismissed {
        Ok(()) => {
            announce();
            Response::ok()
        }
        Err(why) => Response::failure(why),
    }
}

/// Says whether the human is writing a reply in the banner showing `seq`.
pub(crate) fn hold(daemon: &str, group: &str, seq: u64, held: bool) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let changed = poison::lock(&SESSION, "session").banners.hold(&key, seq, held);
    match changed {
        Ok(changed) => {
            if changed {
                announce();
            }
            Response::ok()
        }
        Err(why) => Response::failure(why),
    }
}

/// Picks the answer numbered `answer` (from 0) of the question the banner showing `seq` asks, or
/// with none takes the pick back. Sends nothing: the pick goes with the reply.
pub(crate) fn pick(daemon: &str, group: &str, seq: u64, answer: Option<u32>) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let answer = answer.map(|answer| answer as usize);
    let changed = poison::lock(&SESSION, "session").banners.pick(&key, seq, answer);
    match changed {
        Ok(changed) => {
            if changed {
                announce();
            }
            Response::ok()
        }
        Err(why) => Response::failure(why),
    }
}

/// Tells the shell the banners, if they changed since it was last told.
///
/// Settled and sent under one lock of its own, as the human's groups are: the handler's thread,
/// fetch threads and daemon threads all call this, and one that settled first and sent second
/// would leave the shell drawing an older stack.
pub(crate) fn announce() {
    static TELLING: Mutex<()> = Mutex::new(());
    let _telling = poison::lock(&TELLING, "banners");
    let (changed, raised) = {
        let mut session = poison::lock(&SESSION, "session");
        let changed = convert::banners(&session.banners.stack(), |pane| {
            let pane_id = PaneId::new(pane);
            let (daemon, _) = session.locate(&pane_id)?;
            let label = session
                .backends
                .get(&daemon)
                .and_then(|backend| {
                    poison::lock(&backend.mirror, "mirror")
                        .pane(&pane_id)
                        .and_then(|held| held.callsign.clone())
                })
                .unwrap_or_default();
            Some(label)
        });
        if changed == session.banners_sent {
            return;
        }
        let raised: Vec<(String, String, u64)> = changed
            .shown
            .iter()
            .filter(|banner| {
                !session.banners_sent.shown.iter().any(|was| {
                    (&was.daemon_id, &was.group, was.seq)
                        == (&banner.daemon_id, &banner.group, banner.seq)
                })
            })
            .map(|banner| (banner.daemon_id.clone(), banner.group.clone(), banner.seq))
            .collect();
        session.banners_sent.clone_from(&changed);
        (changed, raised)
    };
    for (daemon, group, seq) in raised {
        log::info("banner.shown", fields! { "daemon" => daemon, "group" => group, "seq" => seq });
    }
    ffi::emit(&Event::new(event::Payload::BannersChanged(changed)));
}
