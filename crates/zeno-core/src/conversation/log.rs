//! One copy of a group's log, shared by every window showing the group.
//!
//! Fetched newest first, a page at a time, and followed from its last entry, so the copy is the
//! entries from some point to the end with nothing missing between. Each message's Markdown is
//! parsed once, as it arrives.

use std::collections::BTreeMap;

use crate::conversation::Delivery;
use crate::markdown::{self, Block};
use crate::posting::{self, AuthorKind, Logged};

/// One entry in a group's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "nearly every entry of a log is a message, so boxing it would save nothing"
)]
pub enum What {
    Message(Message),
    Created(String),
    Joined(String),
    Left(String),
    Changed { by: String, change: Change },
}

/// How somebody changed the group itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Policy,
    Paused,
    Resumed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub author: String,
    pub to: Vec<String>,
    pub body: String,
    /// The delivery chosen against the group's policy when the post was kept.
    pub delivery_override: Option<Delivery>,
    /// The body's Markdown, parsed once.
    pub blocks: Vec<Block>,
    /// The answers it offers, which make it a question (MIP-9, section 6; Fencil:
    /// question-offered-answers-and-fill-reply).
    pub answers: Vec<String>,
    /// The offered answer its author recommends, as written in `answers`.
    pub recommended: Option<String>,
    /// The question it answers, when it is a reply that picked one of a question's answers.
    pub answering: Option<Answering>,
    /// The program that posted it for its author, which is shown beside the author.
    pub via: Option<String>,
    /// The participant whose pane, with an agent in it, posted it as the human: shown beside
    /// the author by its name, "you via otter", since the person did not write it.
    pub via_pane: Option<Box<str>>,
    /// The pane a banner raised from this post leads to (`docs/contracts.md`, section 4).
    pub about_pane: Option<String>,
    pub helpers_of: Option<String>,
    /// What kind of author wrote it, shown beside the author when its name does not say.
    pub author_kind: Option<AuthorKind>,
}

impl Message {
    /// A message offering no answers and answering none, which its author posted themselves.
    pub fn new(author: String, to: Vec<String>, body: String) -> Message {
        let blocks = markdown::parse(&body);
        Message {
            author,
            to,
            body,
            delivery_override: None,
            blocks,
            answers: Vec::new(),
            recommended: None,
            answering: None,
            via: None,
            via_pane: None,
            about_pane: None,
            helpers_of: None,
            author_kind: None,
        }
    }

    /// What its author is called, by the name `shown` gives a participant: with its kind when
    /// the name does not say it, and what the post came through.
    pub fn author_shown(&self, shown: impl Fn(&str) -> String) -> String {
        let author = posting::with_kind(shown(&self.author), self.author_kind);
        posting::with_via(author, self.via_shown(shown).as_deref())
    }

    /// What it came through, by the name `shown` gives a participant: the program, or the pane
    /// that posted it as the human.
    pub fn via_shown(&self, shown: impl Fn(&str) -> String) -> Option<String> {
        self.via.clone().or_else(|| self.via_pane.as_deref().map(shown))
    }

    /// Which of its answers its author recommends, by its place from 0.
    pub fn recommended_at(&self) -> Option<usize> {
        let recommended = self.recommended.as_deref()?;
        self.answers.iter().position(|answer| answer == recommended)
    }
}

/// Which question a reply answers, and the answer it picked, in the question's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answering {
    pub question: u64,
    pub answer: String,
}

/// The entries of a group held so far.
#[derive(Debug, Clone, Default)]
pub struct Log {
    entries: BTreeMap<u64, Entry>,
    earlier: bool,
    /// The number of the last entry the daemon sent, drawn here or not.
    seen: u64,
    /// The machine the group is kept on, when this copy is behind it because that machine
    /// cannot be reached.
    pub behind: Option<String>,
}

impl Log {
    /// Takes a page of entries older than those held, or the first page. `earlier` is whether
    /// the daemon left out entries before it.
    pub fn page(&mut self, entries: Vec<Entry>, earlier: bool) {
        let older = match (self.earliest(), entries.iter().map(|entry| entry.seq).min()) {
            (None, _) => true,
            (Some(held), Some(first)) => first < held,
            (Some(_), None) => false,
        };
        if older {
            self.earlier = earlier;
        }
        for entry in entries {
            self.entries.entry(entry.seq).or_insert(entry);
        }
    }

    /// Takes entries that followed the last one held, and says which were new.
    pub fn followed(&mut self, entries: Vec<Entry>) -> Vec<u64> {
        let mut new = Vec::new();
        for entry in entries {
            let seq = entry.seq;
            if let std::collections::btree_map::Entry::Vacant(vacant) = self.entries.entry(seq) {
                vacant.insert(entry);
                new.push(seq);
            }
        }
        new
    }

    /// Notes that the daemon sent entry `seq`, whether or not it is one this log holds: a kind
    /// of entry a newer daemon adds is left out, and following from before it again would be
    /// answered with it again, at once and forever.
    pub fn seen(&mut self, seq: u64) {
        self.seen = self.seen.max(seq);
    }

    /// Message `seq`, when this log holds it.
    pub fn message(&self, seq: u64) -> Option<&Message> {
        match &self.entries.get(&seq)?.what {
            What::Message(message) => Some(message),
            _ => None,
        }
    }

    /// The number of the last entry the daemon sent, or 0 for none: where a follow goes on from.
    pub fn head(&self) -> u64 {
        self.entries.last_key_value().map_or(0, |(seq, _)| *seq).max(self.seen)
    }

    pub fn earliest(&self) -> Option<u64> {
        self.entries.first_key_value().map(|(seq, _)| *seq)
    }

    /// Whether the daemon holds entries before the earliest one here.
    pub fn earlier(&self) -> bool {
        self.earlier
    }

    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.entries.values()
    }

    /// The messages held, as [`posting::settles`] reads them.
    pub fn logged(&self) -> impl Iterator<Item = Logged<'_>> {
        self.entries.values().filter_map(|entry| match &entry.what {
            What::Message(message) => Some(Logged {
                seq: entry.seq,
                by_human: posting::is_human(&message.author),
                to: &message.to,
                body: &message.body,
            }),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(seq: u64) -> Entry {
        Entry { seq, at_ms: seq, what: What::Joined(format!("m{seq}")) }
    }

    #[test]
    fn an_older_page_says_whether_there_is_one_before_it_and_a_newer_one_does_not() {
        let mut log = Log::default();
        log.page(vec![joined(5), joined(6)], true);
        assert!(log.earlier());
        log.page(vec![joined(3), joined(4)], false);
        assert!(!log.earlier());
        log.page(vec![joined(6)], true);
        assert!(!log.earlier(), "a page that is not older says nothing about what came before");
        assert_eq!((log.earliest(), log.head()), (Some(3), 6));
    }

    #[test]
    fn an_entry_left_out_still_moves_the_head() {
        let mut log = Log::default();
        log.page(vec![joined(1)], false);
        log.seen(4);
        assert_eq!(log.followed(Vec::new()), Vec::<u64>::new());
        assert_eq!(log.head(), 4);
    }

    #[test]
    fn a_followed_entry_already_held_is_not_new() {
        let mut log = Log::default();
        log.page(vec![joined(1)], false);
        assert_eq!(log.followed(vec![joined(1), joined(2), joined(3)]), vec![2, 3]);
        assert_eq!(log.head(), 3);
    }
}
