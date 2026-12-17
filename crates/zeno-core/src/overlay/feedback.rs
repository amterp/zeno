//! What a publisher hears about its overlays (`ui.feedback`), in one shape for Lua, the CLI's
//! JSON lines and the API.
//!
//! [`Notice::fields`] is that shape. A field is present only for the signals that carry it, and
//! its name never changes; the tests hold the JSON form fixed.

use serde_json::{Map, Value};

use super::spec::{Effect, PaneRef};

/// What a publisher hears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Overlay(Feedback),
    /// Observations may have been lost: re-read state and resume explicitly.
    Resync,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feedback {
    pub key: String,
    pub generation: u64,
    pub signal: Signal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Visible {
        window: String,
        tab: Option<String>,
    },
    Suspended {
        reason: SuspendReason,
    },
    /// The overlay's observation is spent; it stays up.
    Applied {
        effect: Effect,
        invocation: String,
        subject: PaneRef,
    },
    Button {
        button: String,
        origin: Origin,
    },
    Submitted {
        submission: String,
        choice: Option<String>,
        text: Option<String>,
    },
    /// The person closed it. Terminal.
    Dismissed,
    /// Terminal.
    Ended {
        reason: EndReason,
    },
}

impl Signal {
    pub fn name(&self) -> &'static str {
        match self {
            Signal::Visible { .. } => "visible",
            Signal::Suspended { .. } => "suspended",
            Signal::Applied { .. } => "applied",
            Signal::Button { .. } => "button",
            Signal::Submitted { .. } => "submitted",
            Signal::Dismissed => "dismissed",
            Signal::Ended { .. } => "ended",
        }
    }

    /// Whether the person at a window caused it: a button they pressed there, an answer they
    /// sent, or an effect they produced that the card observed.
    pub fn is_by_person(&self) -> bool {
        match self {
            Signal::Button { origin, .. } => *origin == Origin::Window,
            Signal::Submitted { .. } | Signal::Applied { .. } => true,
            Signal::Visible { .. }
            | Signal::Suspended { .. }
            | Signal::Dismissed
            | Signal::Ended { .. } => false,
        }
    }

    /// Whether the signal retires its generation, which happens before it is delivered.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Signal::Dismissed | Signal::Ended { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SuspendReason {
    Covered,
    Folded,
    Hidden,
}

impl SuspendReason {
    pub fn name(self) -> &'static str {
        match self {
            SuspendReason::Covered => "covered",
            SuspendReason::Folded => "folded",
            SuspendReason::Hidden => "hidden",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EndReason {
    TargetGone,
    WindowClosed,
    NeedsWindow,
    Expired,
    Replaced,
    Removed,
}

impl EndReason {
    pub fn name(self) -> &'static str {
        match self {
            EndReason::TargetGone => "target_gone",
            EndReason::WindowClosed => "window_closed",
            EndReason::NeedsWindow => "needs_window",
            EndReason::Expired => "expired",
            EndReason::Replaced => "replaced",
            EndReason::Removed => "removed",
        }
    }
}

/// Who pressed a button: a person at a window, or a program holding the response handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    Window,
    Script,
}

impl Origin {
    pub fn name(self) -> &'static str {
        match self {
            Origin::Window => "window",
            Origin::Script => "script",
        }
    }
}

/// A value in a notice's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldValue {
    Text(String),
    Number(u64),
    Pane(PaneRef),
}

impl Notice {
    /// The Lua event a plugin hears it as: `zeno.on("ui.feedback", fn)` for an overlay's
    /// feedback, and `zeno.on("resync", fn)` for a gap, which is about every overlay at once.
    pub fn event_name(&self) -> &'static str {
        match self {
            Notice::Overlay(_) => "ui.feedback",
            Notice::Resync => "resync",
        }
    }

    /// The notice's fields, in the order they are documented.
    pub fn fields(&self) -> Vec<(&'static str, FieldValue)> {
        let text = |value: &str| FieldValue::Text(value.to_string());
        let feedback = match self {
            Notice::Resync => return vec![("signal", text("resync"))],
            Notice::Overlay(feedback) => feedback,
        };
        let mut fields = vec![
            ("key", text(&feedback.key)),
            ("generation", FieldValue::Number(feedback.generation)),
            ("signal", text(feedback.signal.name())),
        ];
        match &feedback.signal {
            Signal::Visible { window, tab } => {
                fields.push(("window", text(window)));
                if let Some(tab) = tab {
                    fields.push(("tab", text(tab)));
                }
            }
            Signal::Suspended { reason } => fields.push(("reason", text(reason.name()))),
            Signal::Applied { effect, invocation, subject } => {
                fields.push(("effect", text(effect.name())));
                fields.push(("invocation", text(invocation)));
                fields.push(("subject", FieldValue::Pane(subject.clone())));
            }
            Signal::Button { button, origin } => {
                fields.push(("button", text(button)));
                fields.push(("origin", text(origin.name())));
            }
            Signal::Submitted { submission, choice, text: words } => {
                fields.push(("submission", text(submission)));
                if let Some(choice) = choice {
                    fields.push(("choice", text(choice)));
                }
                if let Some(words) = words {
                    fields.push(("text", text(words)));
                }
            }
            Signal::Dismissed => {}
            Signal::Ended { reason } => fields.push(("reason", text(reason.name()))),
        }
        fields
    }

    /// One JSON object, as `zeno ui overlay --json` prints a line.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        for (name, value) in self.fields() {
            let value = match value {
                FieldValue::Text(text) => Value::String(text),
                FieldValue::Number(number) => Value::from(number),
                FieldValue::Pane(pane) => serde_json::json!({
                    "daemon": pane.daemon,
                    "pane": pane.pane,
                }),
            };
            object.insert(name.to_string(), value);
        }
        Value::Object(object)
    }
}

/// What became of one submission, which the host shows beside the draft it keeps.
///
/// A submission is [`Delivery::Pending`] from the moment the daemon accepts it until its
/// publisher acknowledges it: a Lua plugin's host does so once the handler returns, and a CLI or
/// API publisher with an explicit acknowledgment. The window that sent it hears the final
/// receipt in its overlay stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub generation: u64,
    pub submission: String,
    pub delivery: Delivery,
}

/// A delivery acknowledgment means the publisher's handler received the submission, and says
/// nothing about whether the publisher finished its work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    Pending,
    Delivered,
    /// Not delivered, with why: the publisher refused it, the generation ended first, or the
    /// submission was stale.
    Refused {
        reason: String,
    },
    /// It may have reached the handler: the publisher went away before acknowledging it. The
    /// host offers an explicit retry with the same id.
    Uncertain {
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feedback(signal: Signal) -> Notice {
        Notice::Overlay(Feedback { key: "guide".into(), generation: 7, signal })
    }

    fn json(notice: &Notice) -> String {
        serde_json::to_string(&notice.to_json()).unwrap()
    }

    #[test]
    fn each_signal_keeps_its_frozen_json_shape() {
        let subject = PaneRef { daemon: "laptop".into(), pane: "p1".into() };
        let cases = [
            (
                feedback(Signal::Visible { window: "w1".into(), tab: Some("t1".into()) }),
                r#"{"generation":7,"key":"guide","signal":"visible","tab":"t1","window":"w1"}"#,
            ),
            (
                feedback(Signal::Suspended { reason: SuspendReason::Folded }),
                r#"{"generation":7,"key":"guide","reason":"folded","signal":"suspended"}"#,
            ),
            (
                feedback(Signal::Applied {
                    effect: Effect::TabZoomed,
                    invocation: "i9".into(),
                    subject,
                }),
                r#"{"effect":"tab.zoomed","generation":7,"invocation":"i9","key":"guide","signal":"applied","subject":{"daemon":"laptop","pane":"p1"}}"#,
            ),
            (
                feedback(Signal::Button { button: "skip".into(), origin: Origin::Script }),
                r#"{"button":"skip","generation":7,"key":"guide","origin":"script","signal":"button"}"#,
            ),
            (
                feedback(Signal::Submitted {
                    submission: "s1".into(),
                    choice: Some("keep".into()),
                    text: Some("for now".into()),
                }),
                r#"{"choice":"keep","generation":7,"key":"guide","signal":"submitted","submission":"s1","text":"for now"}"#,
            ),
            (feedback(Signal::Dismissed), r#"{"generation":7,"key":"guide","signal":"dismissed"}"#),
            (
                feedback(Signal::Ended { reason: EndReason::NeedsWindow }),
                r#"{"generation":7,"key":"guide","reason":"needs_window","signal":"ended"}"#,
            ),
            (Notice::Resync, r#"{"signal":"resync"}"#),
        ];
        for (notice, expected) in cases {
            assert_eq!(json(&notice), expected);
        }
    }

    #[test]
    fn a_submission_may_carry_a_choice_a_note_or_both() {
        let only_choice = feedback(Signal::Submitted {
            submission: "s2".into(),
            choice: Some("clear".into()),
            text: None,
        });
        let names: Vec<_> = only_choice.fields().into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["key", "generation", "signal", "submission", "choice"]);
    }

    #[test]
    fn feedback_and_resync_reach_lua_under_their_own_event_names() {
        assert_eq!(feedback(Signal::Dismissed).event_name(), "ui.feedback");
        assert_eq!(Notice::Resync.event_name(), "resync");
    }

    #[test]
    fn only_dismissal_and_ending_retire_a_generation() {
        assert!(Signal::Dismissed.is_terminal());
        assert!(Signal::Ended { reason: EndReason::Removed }.is_terminal());
        assert!(!Signal::Button { button: "b".into(), origin: Origin::Window }.is_terminal());
        assert!(!Signal::Suspended { reason: SuspendReason::Covered }.is_terminal());
    }
}
