use serde::{Deserialize, Serialize};

use crate::{Delivery, Policy};

/// One line of a group's log. Messages and notices share one sequence, so a log reads in the
/// order things happened; only messages count as unread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    /// Milliseconds since the Unix epoch, from the host's clock.
    pub at_ms: u64,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "nearly every entry of a log is a message, so boxing it would save nothing"
)]
pub enum What {
    Message {
        author: String,
        /// Whom the message is for. Empty means the group's ring set for its author.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        to: Vec<String>,
        body: String,
        #[serde(flatten)]
        delivery: PostedDelivery,
        /// Its author asked for no reply, as "stand by" or "nothing further" does: it does not
        /// ask whom it is for for work, so a turn it starts is not their going to work.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_reply: bool,
        /// Answers its author offers, which make it a question (MIP-9, section 6; Fencil:
        /// question-offered-answers-and-fill-reply).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answers: Vec<String>,
        /// The offered answer its author recommends, as written in `answers`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommended: Option<String>,
        /// The question it answers, and the answer it picks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answering: Option<Answering>,
        /// The program that posted it for its author, by the name the program gave itself
        /// (MIP-10, section 5; Fencil: public-api-client-via-attribution): attribution, not
        /// identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
        /// The operation id that program named the post by, kept in the post's own entry so
        /// that the log alone says a retry was posted already. Only in the group's home's log.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation: Option<Box<OperationId>>,
        /// The plugin that had Zeno post it, for a message by [`crate::ZENO`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via_plugin: Option<String>,
        /// The participant whose pane a post by the human came through, when an agent's pane
        /// sent it: a post the person did not make themselves, shown as `@human via otter`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via_pane: Option<Box<str>>,
        /// The plugin that raised it as a banner, which hears how the person answers it. Only in
        /// the group's home's log.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raised: Option<Box<Raised>>,
        /// The pane it is about, when `raised`, which says so for a banner, is absent: a
        /// program's post, or a replica's entry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about_pane: Option<Box<str>>,
        /// The closed parent whose helpers the notice brings forward.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        helpers_of: Option<Box<str>>,
        /// What kind of author wrote it, when its name alone does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author_kind: Option<AuthorKind>,
    },
    Created {
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial_policy: Option<Box<Policy>>,
    },
    Joined {
        who: String,
    },
    Left {
        who: String,
    },
    /// A change to the group itself: its policy set, or the group paused or resumed.
    Changed {
        by: String,
        change: Change,
        /// The policy a `SetPolicy` set, so a replica taking several in one batch rings each
        /// message under the one it was posted under. Absent from entries written before it was
        /// recorded, and from a peer too old to send it: those read as before, under the policy
        /// the batch ends with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        policy: Option<Box<Policy>>,
    },
}

/// A kind of author that a name does not tell from an agent's. The human and Zeno are told by
/// their reserved names, and need none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    /// A canvas's page, posting through `window.zeno`. Its author is the canvas's pane, which
    /// is a member of no group and reads nothing.
    Canvas,
}

/// Delivery chosen by the group's home when it kept the post.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostedDelivery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    #[serde(rename = "override", skip_serializing_if = "Option::is_none")]
    pub override_delivery: Option<bool>,
    // Old logs recorded the immediate flag without the policy in effect for the post.
    #[serde(alias = "urgent", skip_serializing_if = "std::ops::Not::not")]
    legacy_now: bool,
}

impl PostedDelivery {
    pub fn assigned(delivery: Delivery, policy: Delivery) -> Self {
        Self {
            delivery: Some(delivery),
            override_delivery: Some(delivery != policy),
            legacy_now: false,
        }
    }

    pub fn from_replica(
        delivery: Option<Delivery>,
        override_delivery: Option<bool>,
        legacy_now: bool,
    ) -> Self {
        Self { delivery, override_delivery, legacy_now: delivery.is_none() && legacy_now }
    }

    pub fn is_immediate(self) -> bool {
        self.delivery.map_or(self.legacy_now, |mode| mode == Delivery::Now)
    }
}

/// A reply's pick: the number of the question in its group, and the answer it offered that the
/// reply takes, as the question wrote it. An empty answer picks none: the reply answers in its
/// own words, its body.
///
/// `answer` is written even when empty, since a daemon from before answers in words reads an
/// entry without it as no entry at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answering {
    pub question: u64,
    pub answer: String,
}

impl Answering {
    pub fn in_words(&self) -> bool {
        self.answer.is_empty()
    }
}

/// What a group's home keeps of the plugin that raised a banner, in the banner's own entry, so
/// that the person's answer finds the plugin whatever the plugin has forgotten since
/// (`docs/contracts.md`, section 5.9).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raised {
    pub plugin: String,
    /// Where the plugin came from, which tells it apart from another of its name. Empty when the
    /// banner was raised without saying.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// The machine whose daemon runs the plugin, as the home names it. None is the home's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub operation: String,
    /// The pane the banner is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// What the plugin raised the banner with, as JSON text, handed back with the answer. Empty
    /// is none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data_json: String,
}

/// A program's operation id for a post, and a fingerprint of what it asked, which tells a repeat
/// of the post from another post reusing the id. Scoped by the program's name, `via`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationId {
    pub id: String,
    pub asked: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    SetPolicy,
    Paused,
    Resumed,
}

impl Entry {
    /// The author, when this is a message.
    pub fn author(&self) -> Option<&str> {
        match &self.what {
            What::Message { author, .. } => Some(author),
            _ => None,
        }
    }

    /// Who a notice is about, when this is one.
    pub(crate) fn subject(&self) -> Option<&str> {
        match &self.what {
            What::Message { .. } => None,
            What::Created { by, .. } | What::Changed { by, .. } => Some(by),
            What::Joined { who } | What::Left { who } => Some(who),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log written before entries recorded the policy a change set still reads, and one
    /// recording it reads back as it was written.
    #[test]
    fn a_change_reads_with_or_without_the_policy_it_set() {
        let before = r#"{"seq":3,"at_ms":7,"kind":"changed","by":"a","change":"set_policy"}"#;
        let read: Entry = serde_json::from_str(before).expect("an entry from before reads");
        assert_eq!(
            read.what,
            What::Changed { by: "a".to_string(), change: Change::SetPolicy, policy: None }
        );

        let recorded = Entry {
            seq: 4,
            at_ms: 8,
            what: What::Changed {
                by: "a".to_string(),
                change: Change::SetPolicy,
                policy: Some(Box::new(Policy::default())),
            },
        };
        let line = serde_json::to_string(&recorded).expect("an entry writes");
        assert_eq!(serde_json::from_str::<Entry>(&line).expect("and reads back"), recorded);
    }

    /// A message written before questions existed reads as one offering no answers, and a
    /// question and its answer read back as they were written.
    #[test]
    fn a_message_reads_with_or_without_answers() {
        let before = r#"{"seq":3,"at_ms":7,"kind":"message","author":"a","body":"hi"}"#;
        let read: Entry = serde_json::from_str(before).expect("a message from before reads");
        let What::Message { answers, recommended, answering, .. } = read.what else {
            panic!("{read:?}")
        };
        assert_eq!((answers, recommended, answering), (Vec::new(), None, None));

        let reply = Entry {
            seq: 5,
            at_ms: 9,
            what: What::Message {
                author: "@human".to_string(),
                to: vec!["a".to_string()],
                body: "Answer: Skip it".to_string(),
                delivery: PostedDelivery::default(),
                no_reply: false,
                answers: vec!["Again?".to_string(), "No".to_string()],
                recommended: Some("No".to_string()),
                answering: Some(Answering { question: 3, answer: "Skip it".to_string() }),
                via: None,
                operation: None,
                via_plugin: None,
                via_pane: None,
                raised: None,
                about_pane: None,
                helpers_of: None,
                author_kind: None,
            },
        };
        let line = serde_json::to_string(&reply).expect("an entry writes");
        assert_eq!(serde_json::from_str::<Entry>(&line).expect("and reads back"), reply);
    }

    #[test]
    fn a_message_reads_with_or_without_the_closed_parent() {
        let old = r#"{"seq":3,"at_ms":7,"kind":"message","author":"@zeno","body":"parent closed"}"#;
        let read: Entry = serde_json::from_str(old).expect("an older entry reads");
        assert!(matches!(read.what, What::Message { helpers_of: None, .. }));
        assert_eq!(serde_json::to_string(&read).unwrap(), old);

        let with_parent = old.replace("}", r#","helpers_of":"p1"}"#);
        let read: Entry = serde_json::from_str(&with_parent).expect("a closed-parent notice reads");
        assert!(matches!(&read.what, What::Message { helpers_of: Some(id), .. } if &**id == "p1"));
        assert_eq!(serde_json::to_string(&read).unwrap(), with_parent);
    }

    #[test]
    fn a_banner_reads_with_or_without_where_its_plugin_came_from() {
        let before = r#"{"plugin":"budget","operation":"over"}"#;
        let read: Raised = serde_json::from_str(before).expect("a banner from before reads");
        assert_eq!(read.source, "");
        assert_eq!(serde_json::to_string(&read).expect("and writes"), before);

        let raised = Raised { source: "builtin".to_string(), ..read };
        let line = serde_json::to_string(&raised).expect("a banner writes");
        assert_eq!(serde_json::from_str::<Raised>(&line).expect("and reads back"), raised);
    }

    /// An answer in words keeps an empty `answer` in the line, which a daemon from before
    /// answers in words requires, so one put back in place reads the log and holds the question
    /// answered.
    #[test]
    fn an_answer_in_words_writes_its_empty_answer() {
        let reply = Entry {
            seq: 5,
            at_ms: 9,
            what: What::Message {
                author: "@human".to_string(),
                to: vec!["a".to_string()],
                body: "Answer: neither, try the cache".to_string(),
                delivery: PostedDelivery::default(),
                no_reply: false,
                answers: Vec::new(),
                recommended: None,
                answering: Some(Answering { question: 3, answer: String::new() }),
                via: None,
                operation: None,
                via_plugin: None,
                via_pane: None,
                raised: None,
                about_pane: None,
                helpers_of: None,
                author_kind: None,
            },
        };
        let line = serde_json::to_string(&reply).expect("an entry writes");
        assert!(line.contains(r#""answering":{"question":3,"answer":""}"#), "{line}");
    }

    #[test]
    fn an_old_post_keeps_its_wake_behavior_without_published_delivery() {
        let line = r#"{"seq":3,"at_ms":7,"kind":"message","author":"a","body":"hi","urgent":true}"#;
        let read: Entry = serde_json::from_str(line).unwrap();
        let What::Message { delivery, .. } = &read.what else { panic!("{read:?}") };
        assert!(delivery.is_immediate());
        assert_eq!((delivery.delivery, delivery.override_delivery), (None, None));

        let saved = serde_json::to_string(&read).unwrap();
        assert_eq!(serde_json::from_str::<Entry>(&saved).unwrap(), read);
        assert!(!saved.contains("\"urgent\""));
    }

    /// A post a program made keeps its name and operation id, and a line written before posts
    /// recorded them reads as one no program made.
    #[test]
    fn a_message_reads_with_or_without_the_program_that_posted_it() {
        let before = r#"{"seq":3,"at_ms":7,"kind":"message","author":"a","body":"hi"}"#;
        let read: Entry = serde_json::from_str(before).expect("a message from before reads");
        let What::Message { via, operation, .. } = read.what else { panic!("{read:?}") };
        assert_eq!((via, operation), (None, None));

        let line = r#"{"seq":4,"at_ms":8,"kind":"message","author":"@human","body":"ok","via":"lookout","operation":{"id":"x","asked":9}}"#;
        let read: Entry = serde_json::from_str(line).expect("a program's post reads");
        let What::Message { via, operation, .. } = &read.what else { panic!("{read:?}") };
        assert_eq!(via.as_deref(), Some("lookout"));
        assert_eq!(operation.as_deref(), Some(&OperationId { id: "x".to_string(), asked: 9 }));
        assert_eq!(serde_json::to_string(&read).expect("an entry writes"), line);
    }

    /// A line written before posts recorded a kind of author reads as an agent's, and a
    /// canvas's post reads back as it was written.
    #[test]
    fn a_message_reads_with_or_without_its_kind_of_author() {
        let before = r#"{"seq":3,"at_ms":7,"kind":"message","author":"a","body":"hi"}"#;
        let read: Entry = serde_json::from_str(before).expect("a message from before reads");
        let What::Message { author_kind, .. } = read.what else { panic!("{read:?}") };
        assert_eq!(author_kind, None);
        assert_eq!(serde_json::to_string(&read).expect("an entry writes"), before);

        let line = r#"{"seq":4,"at_ms":8,"kind":"message","author":"p7","to":["p1"],"body":"ok","author_kind":"canvas"}"#;
        let read: Entry = serde_json::from_str(line).expect("a canvas's post reads");
        let What::Message { author_kind, .. } = &read.what else { panic!("{read:?}") };
        assert_eq!(*author_kind, Some(AuthorKind::Canvas));
        assert_eq!(serde_json::to_string(&read).expect("an entry writes"), line);
    }
}

/// Of `posts` handed to `reader`, oldest first as `(author, to, no_reply)`, the authors whose last
/// post addressed to `reader` asked no reply: a stand-by settles what that author asked of
/// `reader` before it, and a brief after it asks again. A post with no `to` is for everyone.
pub fn stood_down_by<'a>(
    reader: &str,
    posts: impl IntoIterator<Item = (&'a str, &'a [String], bool)>,
) -> Vec<String> {
    let mut last: Vec<(&str, bool)> = Vec::new();
    for (author, to, no_reply) in posts {
        if author == reader || author == crate::ZENO {
            continue;
        }
        if !to.is_empty() && !to.iter().any(|name| name == reader) {
            continue;
        }
        last.retain(|(earlier, _)| *earlier != author);
        last.push((author, no_reply));
    }
    last.into_iter()
        .filter(|(_, no_reply)| *no_reply)
        .map(|(author, _)| author.to_string())
        .collect()
}

#[cfg(test)]
mod stood_down_by {
    use super::stood_down_by;

    fn to(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn only_a_last_stand_by_addressed_to_the_reader_counts() {
        let (me, sibling, all) = (to(&["me"]), to(&["sibling"]), to(&[]));
        let posts = [("lead", &sibling[..], true), ("other", &all[..], true)];
        assert_eq!(stood_down_by("me", posts), ["other"]);
        let posts = [("lead", &me[..], true), ("lead", &me[..], false)];
        assert!(stood_down_by("me", posts).is_empty(), "a brief after the stand-by asks again");
        let posts = [("lead", &me[..], false), ("lead", &me[..], true)];
        assert_eq!(stood_down_by("me", posts), ["lead"]);
    }
}
