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
        Send => "send",
        Call => "call",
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
        Restart => "restart",
        RestartType => "restart_type",
        New => "new",
        Reopen => "reopen",
        Adopt => "adopt",
        CanvasOpen => "canvas_open",
        CanvasWrite => "canvas_write",
        PaneFocus => "pane.focus",
        PaneMove => "pane.move",
        PaneSetRect => "pane.set_rect",
        PaneResize => "pane.resize",
        PaneSetFontSize => "pane.set_font_size",
        WindowNew => "window.new",
        WindowClose => "window.close",
        WindowForget => "window.forget",
        WindowFocus => "window.focus",
        WindowSetFrame => "window.set_frame",
        WindowSetSidebar => "window.set_sidebar",
        TabNew => "tab.new",
        TabFocus => "tab.focus",
        TabReorder => "tab.reorder",
        TabRename => "tab.rename",
        TabColor => "tab.color",
        TabClose => "tab.close",
        TabHide => "tab.hide",
        TabZoom => "tab.zoom",
        TabUnzoom => "tab.unzoom",
        WorkspaceBatch => "workspace.batch",
        GroupNew => "msg.group_new",
        GroupSet => "msg.group_set",
        GroupAdd => "msg.group_add",
        GroupRemove => "msg.group_remove",
        GroupDelete => "msg.group_delete",
        GroupPause => "msg.pause",
        GroupResume => "msg.resume",
        MsgOpen => "msg.open",
        MsgClose => "msg.close",
        ForwardAdd => "forward.add",
        ForwardRemove => "forward.remove",
        ForwardOpen => "forward.open",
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
        NoTab => "no_tab",
        NoWindow => "no_window",
        Unsupported => "unsupported",
        NoAgent => "no_agent",
        Cannot => "cannot",
        Pending => "pending",
        NoGroup => "no_group",
        Exists => "exists",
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
        /// The type of the pane has no method of that name.
        NoMethod => "no_method",
        /// No type of pane has that name.
        NoType => "no_type",
        /// The machine has as many of it as its settings allow.
        Limit => "limit",
        /// A method says that nothing happened.
        Failed => "failed",
        /// Methods of panes would call each other for ever.
        CallLoop => "call_loop",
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
    /// What a `done` verb made or found, for the verbs that have something to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Detail>,
}

/// One field of a [`Detail`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Text(String),
    Bool(bool),
    Int(i64),
    Names(Vec<String>),
    Json(serde_json::Value),
}

/// What a verb that ended `done` has to say beyond that it happened. It is kept with the ending,
/// so a repeat of the use is answered with the same one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Detail {
    /// A restart ended `program` and typed the line `typed` at the pane's shell to resume its
    /// session. `killed` says the program did not end when asked.
    Restarted {
        program: String,
        killed: bool,
        typed: String,
    },
    /// The pane a `new` made, a `reopen` brought back, or a `msg.open` shows, by its id and its
    /// callsign.
    Made {
        pane: String,
        callsign: String,
    },
    /// The helpers an `adopt` gave a new parent, by id. Empty when each was its helper already.
    Adopted {
        helpers: Vec<String>,
    },
    /// The canvas a `canvas_open` made, and the revision its document began at.
    MadeCanvas {
        pane: String,
        callsign: String,
        revision: u64,
    },
    /// The revision a `canvas_write` became.
    CanvasWritten {
        revision: u64,
    },
    MadeWindow {
        window: String,
    },
    MadeTab {
        tab: String,
        pane: String,
        callsign: String,
    },
    /// The SSH forward a `forward.add` or a `forward.open` made or found.
    Forwarded {
        id: String,
        /// Where it listens: `127.0.0.1:` and a port, or a socket's path.
        listen: String,
        /// For a `forward.open`, where this machine reaches the pane's port.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    /// Where this machine reaches a port a `forward.open` needed no forward for.
    Reached {
        url: String,
    },
    Explanation {
        message: String,
    },
    /// What a method that a `call` ran returned, and the pane's revision once it had.
    Returned {
        result: serde_json::Value,
        revision: String,
    },
}

impl Detail {
    /// The detail as the fields an intent and an `intent.ended` carry beside the ending's own.
    pub fn fields(&self) -> Vec<(&'static str, Field)> {
        match self {
            Detail::Restarted { program, killed, typed } => vec![
                ("program", Field::Text(program.clone())),
                ("killed", Field::Bool(*killed)),
                ("typed", Field::Text(typed.clone())),
            ],
            Detail::Made { pane, callsign } => vec![
                ("pane", Field::Text(pane.clone())),
                ("callsign", Field::Text(callsign.clone())),
            ],
            Detail::Adopted { helpers } => vec![("helpers", Field::Names(helpers.clone()))],
            Detail::MadeCanvas { pane, callsign, revision } => vec![
                ("pane", Field::Text(pane.clone())),
                ("callsign", Field::Text(callsign.clone())),
                ("revision", revision_field(*revision)),
            ],
            Detail::CanvasWritten { revision } => vec![("revision", revision_field(*revision))],
            Detail::MadeWindow { window } => vec![("window", Field::Text(window.clone()))],
            Detail::MadeTab { tab, pane, callsign } => vec![
                ("tab", Field::Text(tab.clone())),
                ("pane", Field::Text(pane.clone())),
                ("callsign", Field::Text(callsign.clone())),
            ],
            Detail::Forwarded { id, listen, url } => {
                let mut fields =
                    vec![("id", Field::Text(id.clone())), ("listen", Field::Text(listen.clone()))];
                fields.extend(url.iter().map(|url| ("url", Field::Text(url.clone()))));
                fields
            }
            Detail::Reached { url } => vec![("url", Field::Text(url.clone()))],
            Detail::Explanation { message } => vec![("message", Field::Text(message.clone()))],
            Detail::Returned { result, revision } => vec![
                ("result", Field::Json(result.clone())),
                ("revision", Field::Text(revision.clone())),
            ],
        }
    }

    /// Reads the detail of a `verb` back from the fields [`Detail::fields`] gave.
    pub fn of_fields(verb: Verb, field: impl Fn(&str) -> Option<Field>) -> Option<Detail> {
        let text = |name: &str| match field(name) {
            Some(Field::Text(text)) => Some(text),
            _ => None,
        };
        let flag = |name: &str| matches!(field(name), Some(Field::Bool(true)));
        let revision = || match field("revision") {
            Some(Field::Int(revision)) => u64::try_from(revision).ok(),
            _ => None,
        };
        if let Some(message) = text("message") {
            return Some(Detail::Explanation { message });
        }
        match verb {
            Verb::Restart => Some(Detail::Restarted {
                program: text("program")?,
                killed: flag("killed"),
                typed: text("typed")?,
            }),
            Verb::Call => Some(Detail::Returned {
                result: match field("result") {
                    Some(Field::Json(result)) => result,
                    _ => serde_json::Value::Null,
                },
                revision: text("revision")?,
            }),
            Verb::New | Verb::Reopen | Verb::MsgOpen => {
                Some(Detail::Made { pane: text("pane")?, callsign: text("callsign")? })
            }
            Verb::Adopt => match field("helpers") {
                Some(Field::Names(helpers)) => Some(Detail::Adopted { helpers }),
                _ => None,
            },
            Verb::CanvasOpen => Some(Detail::MadeCanvas {
                pane: text("pane")?,
                callsign: text("callsign")?,
                revision: revision()?,
            }),
            Verb::CanvasWrite => Some(Detail::CanvasWritten { revision: revision()? }),
            Verb::WindowNew => Some(Detail::MadeWindow { window: text("window")? }),
            // A `pane.move` says a tab only when it made one for the pane.
            Verb::TabNew | Verb::PaneMove => Some(Detail::MadeTab {
                tab: text("tab")?,
                pane: text("pane")?,
                callsign: text("callsign")?,
            }),
            Verb::ForwardAdd | Verb::ForwardOpen => match (text("id"), text("url")) {
                (Some(id), url) => Some(Detail::Forwarded { id, listen: text("listen")?, url }),
                (None, url) => Some(Detail::Reached { url: url? }),
            },
            _ => None,
        }
    }
}

fn revision_field(revision: u64) -> Field {
    Field::Int(i64::try_from(revision).unwrap_or(i64::MAX))
}

impl Ending {
    fn of(outcome: Outcome, reason: Option<Reason>) -> Ending {
        Ending { outcome, reason, guard: None, step: Step::Line, already: false, detail: None }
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
    pub fn with(mut self, detail: Detail) -> Ending {
        self.detail = Some(detail);
        self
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
