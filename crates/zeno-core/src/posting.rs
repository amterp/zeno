//! What a post the human sent from a window came to (MIP-9, section 4; Fencil:
//! human-window-send-four-outcomes).
//!
//! A post has four outcomes, and each simpler scheme loses something: counting every failure as
//! unsent sends a reply twice, and counting every finished request as delivered hides a reply
//! the daemon refused. A post carries no key the daemon could use to refuse a second copy, so an
//! unknown one is never sent again; [`settles`] reads the group's log to find out whether it was
//! kept.

/// Where a post the human sent stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    /// Sent, with no answer yet.
    Pending { text: String },
    /// The daemon kept it as `seq`. `said` is whom it reached, in words; `heard` is whether any
    /// live participant did, which is the CLI's exit 6 when it is false.
    Posted { seq: u64, said: String, heard: bool },
    /// The daemon said no, in its own words.
    Refused { text: String, why: String },
    /// The daemon took the request and never answered, so it may have been kept.
    Unknown { text: String, why: String },
}

impl Sent {
    /// The words of a post that is still the human's to send again or edit: a pending, refused
    /// or unknown one.
    pub fn text(&self) -> Option<&str> {
        match self {
            Sent::Pending { text } | Sent::Refused { text, .. } | Sent::Unknown { text, .. } => {
                Some(text)
            }
            Sent::Posted { .. } => None,
        }
    }
}

/// What a post did for one participant it was for, as the daemon answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Woken,
    NextToolCall,
    AlreadyWoken,
    Waiting,
    Gone,
    Deferred,
    NoAgent,
    NoDoorbell,
    Paused,
    Unreachable,
}

/// One participant a post was for, and what it did for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    pub name: String,
    pub reach: Reach,
}

/// What a post the daemon never answered came to once the group's log showed it was kept.
pub const KEPT_UNANSWERED: &str =
    "kept, though the daemon never answered; whom it woke is not known";

/// The human's name in every group.
pub const HUMAN: &str = "@human";

/// Zeno's own name, for what it says in a group. Never an addressee.
pub const ZENO: &str = "@zeno";

/// What a window calls a participant: "you" for the human, "Zeno" for `@zeno`, an agent in a
/// pane by its pane's callsign when `called` gives one (MIP-9, section 1), and anybody else by
/// their name. The banner and the conversation both name participants this way.
pub fn shown(name: &str, called: &std::collections::BTreeMap<String, String>) -> String {
    if is_human(name) {
        "you".to_string()
    } else if is_zeno(name) {
        "Zeno".to_string()
    } else {
        called.get(name).cloned().unwrap_or_else(|| name.to_string())
    }
}

/// What a window calls the author of a post a program made for them: `shown`, with the program
/// beside it, "you via lookout". The program's name is attribution, as MIP-10 decided (question
/// D; Fencil: public-api-client-via-attribution): an agent told something it did not expect can see
/// where it came from.
pub fn with_via(shown: String, via: Option<&str>) -> String {
    match via {
        Some(via) => format!("{shown} via {via}"),
        None => shown,
    }
}

/// A kind of author that its name does not tell from an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorKind {
    /// A canvas's page, posting as the canvas's pane.
    Canvas,
}

/// What a window calls an author whose name does not say what it is: `shown`, with its kind
/// beside it, "sage (canvas)".
pub fn with_kind(shown: String, kind: Option<AuthorKind>) -> String {
    match kind {
        Some(AuthorKind::Canvas) => format!("{shown} (canvas)"),
        None => shown,
    }
}

/// Whether `name` is the human, on this machine or, as `@human@laptop`, on another.
pub fn is_human(name: &str) -> bool {
    is_named(name, HUMAN)
}

/// Whether `name` is Zeno, on this machine or another.
pub fn is_zeno(name: &str) -> bool {
    is_named(name, ZENO)
}

fn is_named(name: &str, base: &str) -> bool {
    name == base || crate::conversation::split_machine(name).is_some_and(|(own, _)| own == base)
}

/// Whether a live participant heard the post: one was woken or will be rung, was already woken,
/// is held for a paused group or an unreachable machine, or is the human, who reads it in a
/// window. Nobody else, and `zeno msg post` exits 6.
pub fn heard(reached: &[Reached]) -> bool {
    reached.iter().any(|reached| match reached.reach {
        Reach::Woken
        | Reach::NextToolCall
        | Reach::Deferred
        | Reach::AlreadyWoken
        | Reach::Paused
        | Reach::Unreachable => true,
        Reach::Waiting => is_human(&reached.name),
        Reach::Gone | Reach::NoAgent | Reach::NoDoorbell => false,
    })
}

/// Whom a post reached, in the words a window shows under it: "woke otter", or that nobody live
/// heard it. Each participant is named as [`shown`] names them, by `called`.
pub fn said(reached: &[Reached], called: &std::collections::BTreeMap<String, String>) -> String {
    if !heard(reached) {
        return "nobody live heard it".to_string();
    }
    let names_of = |wanted: &[Reach]| -> String {
        reached
            .iter()
            .filter(|reached| wanted.contains(&reached.reach))
            .map(|reached| shown(&reached.name, called))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut parts = Vec::new();
    for (reaches, words) in [
        (&[Reach::Woken, Reach::AlreadyWoken][..], "woke "),
        (&[Reach::NextToolCall][..], "at next tool call for "),
        (&[Reach::Deferred][..], "will ring "),
        (&[Reach::Paused][..], "held while paused for "),
        (&[Reach::Unreachable][..], "machine unreachable for "),
    ] {
        let names = names_of(reaches);
        if !names.is_empty() {
            parts.push(format!("{words}{names}"));
        }
    }
    if parts.is_empty() { "kept for the human".to_string() } else { parts.join("; ") }
}

/// What an answer to a question of Zeno's own came to, in the words a window shows under it.
/// Zeno is never a recipient, so `reached` alone would say that nobody heard an answer it has.
/// `answer` is empty when the human answered in their own words.
pub fn said_to_zeno(
    answer: &str,
    reached: &[Reached],
    called: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut said = "Zeno has your answer".to_string();
    if !answer.is_empty() {
        said = format!("{said}: {answer}");
    }
    if heard(reached) { format!("{said}; {}", self::said(reached, called)) } else { said }
}

/// The body of a reply that picks one of a question's offered answers: the answer first, so
/// whoever asked reads it with no new parsing, then the note written with it, if any (MIP-9,
/// section 6; Fencil: question-offered-answers-and-fill-reply). Composed in one place, so no way of
/// replying words it differently.
pub fn answer_body(answer: &str, note: &str) -> String {
    let note = note.trim();
    if note.is_empty() {
        format!("Answer: {answer}")
    } else {
        format!("Answer: {answer}\n\n{note}")
    }
}

/// The body of a reply that answers a question in its own words, picking none of its answers:
/// the words under the same `Answer:` a picked answer starts with, so whoever asked reads either
/// kind of answer the same way. Nothing when there are no words, since that answers nothing.
pub fn words_body(words: &str) -> Option<String> {
    let words = words.trim();
    (!words.is_empty()).then(|| format!("Answer: {words}"))
}

/// One message in a group's log, as far as [`settles`] needs it.
#[derive(Debug, Clone, Copy)]
pub struct Logged<'a> {
    pub seq: u64,
    pub by_human: bool,
    pub to: &'a [String],
    pub body: &'a str,
}

/// The number of the entry that shows an unknown post was kept: a message by the human after
/// `after`, to the same recipients in any order, with the same body.
pub fn settles<'a>(
    log: impl IntoIterator<Item = Logged<'a>>,
    after: u64,
    to: &[String],
    body: &str,
) -> Option<u64> {
    let mut wanted: Vec<&str> = to.iter().map(String::as_str).collect();
    wanted.sort_unstable();
    log.into_iter()
        .filter(|entry| entry.seq > after && entry.by_human && entry.body == body)
        .find(|entry| {
            let mut to: Vec<&str> = entry.to.iter().map(String::as_str).collect();
            to.sort_unstable();
            to == wanted
        })
        .map(|entry| entry.seq)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn reached(name: &str, reach: Reach) -> Reached {
        Reached { name: name.to_string(), reach }
    }

    #[test]
    fn a_post_waiting_on_agents_alone_is_heard_by_nobody_but_one_for_the_human_is_heard() {
        let unheard = [reached("a", Reach::Waiting), reached("b", Reach::Gone)];
        assert!(!heard(&unheard));
        assert_eq!(said(&unheard, &BTreeMap::new()), "nobody live heard it");
        assert!(heard(&[reached("@human", Reach::Waiting)]));
        assert!(!heard(&[reached("c", Reach::NoAgent), reached("d", Reach::NoDoorbell)]));
        assert!(heard(&[reached("@human@laptop", Reach::Waiting)]));
        assert!(!heard(&[reached("@humane", Reach::Waiting)]));
    }

    #[test]
    fn whom_a_post_reached_is_said_by_how_and_by_callsign() {
        let called = BTreeMap::from([("p2w3r07bsd".to_string(), "heron".to_string())]);
        let reached = [
            reached("otter", Reach::Woken),
            reached("p2w3r07bsd", Reach::AlreadyWoken),
            reached("lynx", Reach::Deferred),
            reached("gone", Reach::Gone),
        ];
        assert_eq!(said(&reached, &called), "woke otter, heron; will ring lynx");
    }

    #[test]
    fn an_answer_to_zenos_own_question_is_said_to_be_with_zeno_and_with_whoever_else_heard_it() {
        let called = BTreeMap::new();
        assert_eq!(said_to_zeno("Restart it", &[], &called), "Zeno has your answer: Restart it");
        assert_eq!(said_to_zeno("", &[], &called), "Zeno has your answer");
        assert_eq!(
            said_to_zeno("Restart it", &[reached("otter", Reach::Woken)], &called),
            "Zeno has your answer: Restart it; woke otter"
        );
        assert_eq!(
            said_to_zeno("", &[reached("otter", Reach::Gone)], &called),
            "Zeno has your answer"
        );
    }

    #[test]
    fn a_reply_picking_an_answer_starts_with_it_above_its_note() {
        assert_eq!(answer_body("Skip it", ""), "Answer: Skip it");
        assert_eq!(answer_body("Skip it", "  \n"), "Answer: Skip it");
        assert_eq!(answer_body("Skip it", " after lunch\n"), "Answer: Skip it\n\nafter lunch");
    }

    #[test]
    fn a_reply_in_its_own_words_starts_as_a_picked_one_does_and_needs_words() {
        assert_eq!(words_body(" after lunch\n").as_deref(), Some("Answer: after lunch"));
        assert_eq!(
            words_body("no.\n\nNot until Monday").as_deref(),
            Some("Answer: no.\n\nNot until Monday")
        );
        assert_eq!(words_body("  \n"), None);
    }

    #[test]
    fn an_unknown_post_is_settled_by_the_humans_entry_with_its_recipients_and_body() {
        let (otter, both) = (vec!["otter".to_string()], vec!["b".to_string(), "a".to_string()]);
        let log = [
            Logged { seq: 3, by_human: true, to: &otter, body: "yes" },
            Logged { seq: 5, by_human: false, to: &otter, body: "yes" },
            Logged { seq: 6, by_human: true, to: &both, body: "yes" },
            Logged { seq: 7, by_human: true, to: &otter, body: "yes" },
        ];
        assert_eq!(settles(log, 4, &otter, "yes"), Some(7), "not before `after`, not an agent's");
        assert_eq!(settles(log, 4, &["a".to_string(), "b".to_string()], "yes"), Some(6));
        assert_eq!(settles(log, 7, &otter, "yes"), None);
        assert_eq!(settles(log, 0, &otter, "no"), None);
    }
}
