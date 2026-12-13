use std::fmt;

use serde::{Deserialize, Serialize};

/// The id of one use of an operation's name, which no other use has. The daemon that acts hears
/// this and never the name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UseId(pub String);

impl fmt::Display for UseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A word may have older spellings after `|`, which `parse` still reads; `as_str` gives the first.
macro_rules! words {
    (
        $(#[$meta:meta])* $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $word:literal $(| $older:literal)*,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)+
        }

        impl $name {
            pub const ALL: &[$name] = &[$($name::$variant,)+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $word,)+
                }
            }

            pub fn parse(word: &str) -> Option<$name> {
                match word {
                    $($word $(| $older)* => Some($name::$variant),)+
                    _ => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

words! {
    /// What a caller can ask for (section 4.1). `cancel` is not one: it reports nothing of its
    /// own.
    Verb {
        Compact => "compact",
        Clear => "clear",
        Type => "type",
        Close => "close",
        Post => "post",
        Ring => "ring",
        Rename => "rename",
        Color => "color",
        Quiet => "quiet",
        MarkUnread => "mark_unread",
        MarkSeen => "mark_seen",
        Hide => "hide",
        Show => "show",
    }
}

words! {
    /// How a try ended (section 4.5).
    Outcome {
        Done => "done",
        Refused => "refused",
        GaveUp => "gave_up",
        Cancelled => "cancelled",
        Superseded => "superseded",
        Unknown => "unknown",
    }
}

words! {
    /// The step of a compact or clear an ending is about: its first line, or its `then_prompt`.
    Step {
        Line => "line",
        Then => "then",
    }
}

words! {
    /// Why a try did not end `done` (section 4.5's table).
    Reason {
        Guard => "guard",
        Invalid => "invalid",
        NoPane => "no_pane",
        NoAgent => "no_agent",
        Cannot => "cannot",
        Pending => "pending",
        NoGroup => "no_group",
        NotMember => "not_member",
        Policy => "policy",
        Quiet => "quiet",
        NothingHeld => "nothing_held",
        Woken => "woken",
        Busy => "busy",
        OperationReused => "operation_reused",
        PeerTooOld => "peer_too_old",
        NeedsWindow => "needs_window",
        RateLimited => "rate_limited",
        QueueFull => "queue_full",
        NotReady => "not_ready",
        Unreachable => "unreachable",
        Restarted => "restarted",
        Late => "late",
        NoAnswer => "no_answer",
        Interrupted => "interrupted",
    }
}

words! {
    /// The field of `expect` or the word of `unless` that refused a verb (section 4.3).
    GuardWord {
        Session => "session",
        Harness => "harness",
        /// Kept as `maker` in a daemon's records of verbs, the word before the pane a helper
        /// belongs to was called its parent; a daemon or a program from then still says `maker`.
        #[serde(rename = "maker")]
        Parent => "parent" | "maker",
        State => "state",
        CompactingItself => "compacting_itself",
        ContextGeneration => "context_generation",
        Turn => "turn",
        Work => "work",
        Rest => "rest",
        Block => "block",
        Wait => "wait",
        UnreadInput => "unread_input",
        Orphan => "orphan",
        Holding => "holding",
        Pending => "pending",
        OutOfReach => "out_of_reach",
    }
}

/// The one ending of a try.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ending {
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// The guard that failed, with the reason `guard`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<GuardWord>,
    pub step: Step,
    /// The work was `done` before, under this use, and nothing was done now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already: bool,
}

impl Ending {
    fn of(outcome: Outcome, reason: Option<Reason>) -> Ending {
        Ending { outcome, reason, guard: None, step: Step::Line, already: false }
    }

    pub fn done() -> Ending {
        Ending::of(Outcome::Done, None)
    }

    pub fn refused(reason: Reason) -> Ending {
        Ending::of(Outcome::Refused, Some(reason))
    }

    /// Refused because a guard failed.
    pub fn guard(word: GuardWord) -> Ending {
        Ending { guard: Some(word), ..Ending::refused(Reason::Guard) }
    }

    pub fn gave_up(reason: Reason) -> Ending {
        Ending::of(Outcome::GaveUp, Some(reason))
    }

    pub fn cancelled() -> Ending {
        Ending::of(Outcome::Cancelled, None)
    }

    pub fn superseded() -> Ending {
        Ending::of(Outcome::Superseded, None)
    }

    pub fn unknown(reason: Reason) -> Ending {
        Ending::of(Outcome::Unknown, Some(reason))
    }

    #[must_use]
    pub fn at(mut self, step: Step) -> Ending {
        self.step = step;
        self
    }

    /// As a repeat is answered: a `done` is marked `already`, and every other ending is as it
    /// was.
    #[must_use]
    pub fn again(mut self) -> Ending {
        self.already = self.outcome == Outcome::Done;
        self
    }

    /// The try did nothing: its first line was never written, so a later try of the use may act.
    pub fn did_nothing(&self) -> bool {
        self.step == Step::Line
            && matches!(
                self.outcome,
                Outcome::Refused | Outcome::GaveUp | Outcome::Cancelled | Outcome::Superseded
            )
    }

    /// No ending came by the try's deadline, so its work may still end.
    pub fn is_unanswered(&self) -> bool {
        self.outcome == Outcome::Unknown && self.reason == Some(Reason::NoAnswer)
    }

    /// The use acted or may have, so the try is the use's last and every repeat is answered with
    /// this ending: `done`, `unknown` with `interrupted`, and every ending at step `then`.
    pub fn is_last(&self) -> bool {
        self.outcome == Outcome::Done
            || self.step == Step::Then
            || (self.outcome == Outcome::Unknown && self.reason == Some(Reason::Interrupted))
    }
}
