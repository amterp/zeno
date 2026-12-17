//! The person's answer to a banner, carried from the group's home to the machine whose plugin
//! raised it (`docs/contracts.md`, section 5.9).
//!
//! The home sends each answer once, as it is appended, if a link to the plugin's machine is up.
//! Nothing acknowledges it. A machine that missed one asks for every answer its plugins' banners
//! have, when a link comes up and whenever its plugins ask for theirs, and tells its plugins those
//! they have not marked.

use std::sync::Arc;

use prost::Message as _;
use proto::peer_frame::Frame;
use proto::peer_reply::Reply as Replied;
use proto::version::BANNER_ANSWERS;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_lua::host::{PluginId, PluginIdentity};

use super::peer::{self, Link};
use crate::session::Shared;

/// The most a page of answers holds, encoded. The first answer of a page goes whatever its size.
const PAGE_BYTES: usize = 1 << 20;

/// At a group's home: sends `answer` to the machine whose plugin raised its banner, on that
/// machine's carrier thread. Without a link the answer waits in the group for the machine to ask.
pub(crate) fn carry(shared: &Arc<Shared>, answer: zeno_msg::BannerAnswer) {
    let Some(machine) = answer.raised.machine.clone() else { return };
    let to = machine.clone();
    shared.plugins.carriers().queue(
        shared,
        &machine,
        Box::new(move |shared| {
            let Some(link) = speaking(shared, &to) else { return };
            let _ = link.send_frames(vec![Frame::BannerAnswered(to_wire(answer))]);
        }),
    );
}

/// At a plugin's machine: an answer its home just sent.
pub(super) fn received(shared: &Shared, link: &Link, answer: proto::BannerAnswer) {
    if let Some(answer) = from_wire(link, answer) {
        shared.plugins.banner_answers(link.peer.name.clone(), vec![answer], false);
    }
}

/// At a group's home: a page of the answers its groups hold to banners raised from the machine
/// at the other end, in order of group and entry.
pub(super) fn page_for(shared: &Shared, link: &Link, ask: &proto::BannerAnswersAsk) -> Replied {
    let mut answers = shared.messages().banner_answers_raised_from(&link.peer.name);
    answers.sort_by(|one, other| (&one.group, one.entry).cmp(&(&other.group, other.entry)));
    let after = (&ask.after_group, ask.after_entry);
    let mut page = proto::BannerAnswersPage::default();
    let mut bytes = 0;
    for answer in answers.into_iter().filter(|answer| (&answer.group, answer.entry) > after) {
        let answer = to_wire(answer);
        bytes += answer.encoded_len();
        if bytes > PAGE_BYTES && !page.answers.is_empty() {
            page.more = true;
            break;
        }
        page.answers.push(answer);
    }
    Replied::BannerAnswers(page)
}

/// At a plugin's machine: asks every linked machine for the answers to banners raised from here.
pub(crate) fn ask_every_home(shared: &Arc<Shared>) {
    for machine in shared.peers.machines() {
        ask(shared, &machine);
    }
}

/// Asks `machine`, on its carrier thread, for every answer its groups hold to a banner raised
/// from here, and tells the plugins those they have not marked. The list is not taken as the
/// whole of what `machine` holds, which would drop the marks for answers missing from it: an
/// answer given while the list was on its way arrives first as a frame of its own and is marked,
/// and the list, read before it, would drop that mark and have the answer told again.
pub(crate) fn ask(shared: &Arc<Shared>, machine: &str) {
    let home = machine.to_string();
    shared.plugins.carriers().queue(
        shared,
        machine,
        Box::new(move |shared| {
            if let Some(answers) = every_answer(shared, &home) {
                shared.plugins.banner_answers(home, answers, false);
            }
        }),
    );
}

/// Every answer `home` holds for this machine's plugins, or none when a page was lost.
fn every_answer(shared: &Shared, home: &str) -> Option<Vec<Told>> {
    let link = speaking(shared, home)?;
    let mut answers = Vec::new();
    let mut ask = proto::BannerAnswersAsk::default();
    loop {
        let page = peer::banner_answers(&link, ask)?;
        let Some(last) = page.answers.last().filter(|_| page.more) else {
            answers.extend(page.answers.into_iter().filter_map(|answer| from_wire(&link, answer)));
            return Some(answers);
        };
        ask = proto::BannerAnswersAsk { after_group: last.group.clone(), after_entry: last.entry };
        answers.extend(page.answers.into_iter().filter_map(|answer| from_wire(&link, answer)));
    }
}

/// A link to `machine` whose daemon knows these frames.
fn speaking(shared: &Shared, machine: &str) -> Option<Arc<Link>> {
    let link = shared.peers.to(machine)?;
    if link.speaks.minor < BANNER_ANSWERS {
        log::debug(
            "msg.banner.answers_not_carried",
            fields! { "machine" => machine, "speaks" => link.speaks.minor },
        );
        return None;
    }
    Some(link)
}

/// An answer as a plugin hears it, and that plugin.
type Told = (PluginIdentity, zeno_lua::host::BannerAnswer);

fn to_wire(answer: zeno_msg::BannerAnswer) -> proto::BannerAnswer {
    proto::BannerAnswer {
        plugin: answer.raised.plugin,
        source: answer.raised.source,
        operation: answer.raised.operation,
        pane: answer.raised.pane,
        data_json: answer.raised.data_json,
        group: answer.group,
        question: answer.question,
        entry: answer.entry,
        answer: answer.answer.unwrap_or_default(),
        reply: answer.reply.unwrap_or_default(),
        track_reply: false,
    }
}

/// The answer in this machine's names: its group gains the home's name.
fn from_wire(link: &Link, answer: proto::BannerAnswer) -> Option<Told> {
    let name = PluginId::new(&answer.plugin).ok()?;
    let plugin = PluginIdentity { name, source: answer.source };
    let in_words = answer.answer.is_empty();
    let told = zeno_lua::host::BannerAnswer {
        operation: answer.operation,
        pane: answer.pane,
        data: serde_json::from_str(&answer.data_json).unwrap_or_default(),
        group: link.peer.inward(&answer.group),
        question: answer.question,
        entry: answer.entry,
        answer: (!in_words).then_some(answer.answer),
        reply: in_words.then_some(answer.reply),
    };
    Some((plugin, told))
}
