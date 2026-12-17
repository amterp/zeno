//! Crediting an observing overlay with a person's action, and with nothing else.
//!
//! An overlay that observes an effect (`observe = "pane.selected"`) hears `applied` once a person
//! produces that effect on its subject while it is visible. Two moments decide it. At dispatch,
//! [`Observer::begin`] tags a gesture the shell marked as a person's with every visible, unspent
//! observer in the same window that the gesture could satisfy; a gesture that finds none is
//! forgotten. At completion, [`Observer::complete`] credits the tagged observers whose effect the
//! confirmed outcome produced, if each is still the same live generation. A refused, superseded
//! or uncertain outcome credits nothing, and an observer is credited at most once.
//!
//! What the person typed, searched for or pointed at never reaches here: only which action ran,
//! in which window, on which pane, and what the daemon accepted.

use std::collections::{HashMap, VecDeque};

use super::card_id::CardId;
use super::spec::{Effect, PaneRef};

/// The most gestures waiting on an outcome at once. A gesture whose outcome never arrives is
/// dropped with the oldest, and credits nothing.
pub const MAX_PENDING_GESTURES: usize = 64;

/// What a person asked for, as far as an observer cares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gesture {
    SplitRight {
        pane: PaneRef,
    },
    /// An explicit selection. `pane` is None for a numbered chord, whose pane is known only
    /// once the chord resolves, so the outcome names it.
    Select {
        pane: Option<PaneRef>,
    },
    /// `core.zoom`, which zooms or unzooms depending on what is zoomed.
    ToggleZoom {
        pane: PaneRef,
    },
    /// Unzoom Tab.
    Unzoom,
    OmniBar,
    Float {
        pane: PaneRef,
    },
    NewTab,
}

impl Gesture {
    pub fn name(&self) -> &'static str {
        match self {
            Gesture::SplitRight { .. } => "split_right",
            Gesture::Select { .. } => "select",
            Gesture::ToggleZoom { .. } => "zoom",
            Gesture::Unzoom => "unzoom",
            Gesture::OmniBar => "omni_bar",
            Gesture::Float { .. } => "float",
            Gesture::NewTab => "new_tab",
        }
    }

    /// Whether this gesture could produce `effect` on `subject`, before its outcome is known.
    fn could_produce(&self, effect: Effect, subject: &PaneRef) -> bool {
        match (self, effect) {
            (Gesture::SplitRight { pane }, Effect::PaneSplitRight)
            | (Gesture::Float { pane }, Effect::PaneFloated) => pane == subject,
            (Gesture::Select { pane }, Effect::PaneSelected) => {
                pane.as_ref().is_none_or(|pane| pane == subject)
            }
            (Gesture::ToggleZoom { .. }, Effect::TabZoomed | Effect::TabUnzoomed)
            | (Gesture::Unzoom, Effect::TabUnzoomed)
            | (Gesture::OmniBar, Effect::OmniBarOpened)
            | (Gesture::NewTab, Effect::TabCreated) => true,
            _ => false,
        }
    }
}

/// A person's gesture at dispatch: the shell's invocation id, the window it came from, that
/// window's active tab before it ran, and what it asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub id: String,
    pub window: String,
    pub tab: Option<String>,
    pub gesture: Gesture,
}

/// What came of a gesture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The daemon refused it.
    Refused,
    /// A later request replaced it before it was sent, such as a focus the sync queue
    /// collapsed into a newer one.
    Superseded,
    /// Nobody knows whether it happened.
    Uncertain,
    /// A split the daemon accepted, which made a sibling beside the pane.
    Split,
    /// An explicit selection that left the keyboard on `pane`.
    Selected { pane: PaneRef },
    /// A zoom change the daemon accepted: what was zoomed in the pane's tab before and after.
    Zoom { before: Vec<PaneRef>, after: Vec<PaneRef> },
    /// The shell confirmed the omni bar presented in the gesture's window.
    OmniBarOpened,
    /// The pane became a tab float.
    Floated,
    /// A new tab the daemon accepted, in this window.
    TabCreated { window: String },
}

/// An observer earned its `applied`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credit {
    pub card: CardId,
    pub key: String,
    pub effect: Effect,
    pub invocation: String,
    pub subject: PaneRef,
}

#[derive(Clone, Debug)]
struct Watch {
    key: String,
    effect: Effect,
    subject: PaneRef,
    window: String,
    tab: Option<String>,
    visible: bool,
    spent: bool,
}

#[derive(Clone, Debug)]
struct Pending {
    invocation: Invocation,
    tagged: Vec<CardId>,
}

/// Every observing overlay this app shows, and the gestures waiting on an outcome.
#[derive(Clone, Debug, Default)]
pub struct Observer {
    watches: HashMap<CardId, Watch>,
    pending: VecDeque<Pending>,
}

impl Observer {
    /// An overlay that observes `effect` on `subject`, as it is now shown in `window`. A
    /// watch for the same card keeps whether it was spent.
    pub fn watch(
        &mut self,
        card: CardId,
        key: &str,
        effect: Effect,
        subject: PaneRef,
        window: &str,
        tab: Option<&str>,
    ) {
        let spent = self.watches.get(&card).is_some_and(|watch| watch.spent);
        let visible =
            self.watches.get(&card).is_some_and(|watch| watch.visible && watch.window == window);
        self.watches.insert(
            card,
            Watch {
                key: key.to_string(),
                effect,
                subject,
                window: window.to_string(),
                tab: tab.map(str::to_string),
                visible,
                spent,
            },
        );
    }

    /// Whether the card is visible to the person now. A suspended card credits no new gesture,
    /// though one it was tagged with before may still finish.
    pub fn set_visible(&mut self, card: &CardId, visible: bool) {
        if let Some(watch) = self.watches.get_mut(card) {
            watch.visible = visible;
        }
    }

    /// Whether the card still counts a person's action.
    pub fn is_observing(&self, card: &CardId) -> bool {
        self.watches.get(card).is_some_and(|watch| !watch.spent)
    }

    /// The card's generation ended, or the window stopped showing it: it credits nothing more.
    pub fn end(&mut self, card: &CardId) {
        self.watches.remove(card);
        self.untag(|tagged| tagged == card);
    }

    /// Every card of a daemon that went away or was followed again. Reattaching brings fresh
    /// cards and never the gestures made against the old ones.
    pub fn forget_daemon(&mut self, daemon: &str) {
        self.watches.retain(|card, _| card.daemon != daemon);
        self.untag(|tagged| tagged.daemon == daemon);
    }

    /// Takes cards off every pending gesture, so that a card id seen again cannot inherit a
    /// gesture made before it went.
    fn untag(&mut self, gone: impl Fn(&CardId) -> bool) {
        // A gesture left with no card stays pending, so that a retry under its invocation is not
        // tagged afresh with a card that appeared after the person made it.
        for pending in &mut self.pending {
            pending.tagged.retain(|tagged| !gone(tagged));
        }
    }

    /// Every card shown in a window that closed.
    pub fn forget_window(&mut self, window: &str) {
        self.watches.retain(|_, watch| watch.window != window);
        self.pending.retain(|pending| pending.invocation.window != window);
    }

    /// A person's gesture was dispatched. Returns the cards it was tagged with; with none, the
    /// gesture is not remembered and its outcome will credit nothing.
    pub fn begin(&mut self, invocation: Invocation) -> Vec<CardId> {
        let mut tagged: Vec<CardId> = self
            .watches
            .iter()
            .filter(|(_, watch)| {
                watch.visible
                    && !watch.spent
                    && watch.window == invocation.window
                    && invocation.gesture.could_produce(watch.effect, &watch.subject)
                    && (watch.effect != Effect::TabCreated
                        || watch.tab.is_none()
                        || watch.tab == invocation.tab)
            })
            .map(|(card, _)| card.clone())
            .collect();
        // A retry under the same invocation, such as a focus that had to wait for its pane, keeps
        // what the gesture was tagged with when the person made it.
        if let Some(pending) =
            self.pending.iter().find(|pending| pending.invocation.id == invocation.id)
        {
            return pending.tagged.clone();
        }
        if tagged.is_empty() {
            return tagged;
        }
        tagged.sort_by(|a, b| {
            (&a.daemon, a.instance, a.generation).cmp(&(&b.daemon, b.instance, b.generation))
        });
        if self.pending.len() == MAX_PENDING_GESTURES {
            self.pending.pop_front();
        }
        self.pending.push_back(Pending { invocation, tagged: tagged.clone() });
        tagged
    }

    /// Whether a gesture is waiting on its outcome.
    pub fn is_pending(&self, invocation: &str) -> bool {
        self.pending.iter().any(|pending| pending.invocation.id == invocation)
    }

    /// The window and gesture of a pending invocation.
    pub fn pending(&self, invocation: &str) -> Option<&Invocation> {
        self.pending
            .iter()
            .find(|pending| pending.invocation.id == invocation)
            .map(|pending| &pending.invocation)
    }

    /// What came of a gesture. Credits each tagged observer, still the same live generation and
    /// unspent, whose effect the outcome confirms on its subject, and spends it.
    pub fn complete(&mut self, invocation: &str, outcome: &Outcome) -> Vec<Credit> {
        let Some(at) = self.pending.iter().position(|pending| pending.invocation.id == invocation)
        else {
            return Vec::new();
        };
        let pending = self.pending.remove(at).expect("found above");
        let mut credits = Vec::new();
        for card in pending.tagged {
            let Some(watch) = self.watches.get_mut(&card) else { continue };
            if watch.spent || !confirms(&pending.invocation, outcome, watch) {
                continue;
            }
            watch.spent = true;
            credits.push(Credit {
                card,
                key: watch.key.clone(),
                effect: watch.effect,
                invocation: pending.invocation.id.clone(),
                subject: watch.subject.clone(),
            });
        }
        credits
    }
}

/// Whether `outcome`, of the gesture `invocation`, produced the watch's effect on its subject.
fn confirms(invocation: &Invocation, outcome: &Outcome, watch: &Watch) -> bool {
    let subject = &watch.subject;
    match (watch.effect, outcome) {
        (Effect::PaneSplitRight, Outcome::Split) | (Effect::PaneFloated, Outcome::Floated) => {
            invocation.gesture.could_produce(watch.effect, subject)
        }
        (Effect::PaneSelected, Outcome::Selected { pane }) => {
            pane == subject && invocation.gesture.could_produce(watch.effect, subject)
        }
        (Effect::TabZoomed, Outcome::Zoom { after, .. }) => {
            after.as_slice() == std::slice::from_ref(subject)
        }
        // Cleared, not moved: a zoom that went from this pane to another still zooms the tab.
        (Effect::TabUnzoomed, Outcome::Zoom { before, after }) => {
            before.contains(subject) && after.is_empty()
        }
        (Effect::OmniBarOpened, Outcome::OmniBarOpened) => true,
        (Effect::TabCreated, Outcome::TabCreated { window }) => *window == invocation.window,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
