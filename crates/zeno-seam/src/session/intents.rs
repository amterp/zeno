//! Submitting backend intents, arranging and equalizing splits, hiding and showing panes, tabs,
//! and helpers, moving/closing/renaming/coloring tabs, and closed-pane lookup.

use std::sync::Mutex;

use zeno_core::composition::{DaemonId, PaneKey, RegionId, ZenoTab};
use zeno_core::diagnostics::{log, poison};
use zeno_core::equalize::{self, Evenly};
use zeno_core::fields;
use zeno_core::intent::{
    BackendChannel, BackendIntent, Branch, MoveDestination, Outcome, PanePlacement, Refusal, Side,
};
use zeno_core::making;
use zeno_core::mirror::backend::{ClosedPane, PaneId, TabId};
use zeno_core::spanning;

use super::{
    Arriving, SESSION, WindowId, arrive, focus, focus_tab, mint_tab, not_showing, now_ms, parent,
    publish, rearrange, rearranged_as_tree, reconcile_every_daemon, settle_what_the_window_shows,
    tab_color_parts, tab_of_pane, unconfirmed_panes,
};

/// Whether this window's keyboard follows a pane the request makes.
///
/// Only ever consulted for a request that makes one, and it is the one thing about a mutation
/// that is Zeno's own answer rather than the daemon's. Two callers want opposite things:
/// pressing a key means "I made this and I am looking at it", and a script means "make it and
/// leave my cursor alone" - an agent opening three panes must not drag somebody's keyboard
/// through all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keyboard {
    Follows,
    /// Follows unless a request has moved the keyboard by hand since this count, read at the
    /// press: an answer arriving after somebody clicked elsewhere leaves them there.
    FollowsUnlessMoved(u64),
    StaysPut,
}

impl Keyboard {
    /// `Follows` when `take_focus` asks for it, guarded by `since` when the request carries one.
    pub(crate) fn asked(take_focus: bool, since: Option<u64>) -> Self {
        match (take_focus, since) {
            (false, _) => Self::StaysPut,
            (true, None) => Self::Follows,
            (true, Some(since)) => Self::FollowsUnlessMoved(since),
        }
    }

    /// Whether the request means the keyboard to go with what it makes, before the answer says
    /// whether it still may.
    pub(crate) fn wants_to_follow(self) -> bool {
        !matches!(self, Self::StaysPut)
    }

    /// Whether the keyboard follows now, in the same hold of the session as the move.
    pub(crate) fn follows_now(self, session: &super::Session) -> bool {
        match self {
            Self::Follows => true,
            Self::FollowsUnlessMoved(since) => session.keyboard_unmoved_since(Some(since)),
            Self::StaysPut => false,
        }
    }
}

/// A submission's refusal and its unanswered detail, as two log fields of which at most one is
/// set - so a search for refusals in a run log does not turn up changes that may have happened.
fn refused_or_unanswered<T>(outcome: &Result<T, Refusal>) -> (String, String) {
    match outcome {
        Ok(_) => (String::new(), String::new()),
        Err(Refusal::Unanswered { detail, .. }) => (String::new(), detail.clone()),
        Err(refusal) => (refusal.to_string(), String::new()),
    }
}

/// Asks the daemon showing this window for a change.
///
/// Nothing is applied here that the daemon did not say: what happened arrives on the daemon's
/// own events, which reach the mirror before the answer does, so by the time this returns the
/// mirror already shows it (`architecture.md`, view = f(daemon state)).
///
/// The one exception is where the keyboard ends up, which is Zeno's own state and not the
/// daemon's. A split you asked for takes it, because that is what pressing the key meant.
///
/// The channel is taken out from under the lock before the request goes, because a request
/// is a round trip and holding the session across one would stall every event arriving from
/// every other daemon behind a wedged one.
pub(crate) fn submit(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
    keyboard: Keyboard,
) -> Result<Outcome, Refusal> {
    submit_from(window, daemon, intent, keyboard, None)
}

/// The pane a split onto another machine came from, and the side it asked for.
pub(crate) struct Beside {
    pub(crate) pane: PaneKey,
    pub(crate) side: Side,
}

/// [`submit`], for a pane made on another machine than the pane it was split from.
///
/// The intent alone cannot say which pane that was: it names a pane on the machine it goes to,
/// or none at all when that machine is joining the tab. The new pane takes its text size from
/// the pane that was split, and a machine joining the tab goes on the side asked for.
#[allow(clippy::too_many_lines)]
pub(crate) fn submit_from(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
    keyboard: Keyboard,
    split: Option<&Beside>,
) -> Result<Outcome, Refusal> {
    if let BackendIntent::ResizePane { pane, direction, fraction } = intent
        && let Some(outcome) =
            super::window_floats::resize(&PaneKey::new(daemon, pane), *direction, *fraction)
    {
        return Ok(outcome);
    }
    if keyboard.wants_to_follow()
        && let BackendIntent::CreatePane {
            placement: PanePlacement::Beside { pane, side, ratio, .. },
            new,
        } = intent
        && let Some(tab) = super::zoom::split_tab(window, daemon, pane)
    {
        let from = Beside { pane: PaneKey::new(daemon, pane), side: *side };
        let at = spanning::Spot::Beside { pane: pane.clone(), side: *side, ratio: *ratio };
        let arriving = Arriving::Made { new: new.clone(), keyboard, split: split.or(Some(&from)) };
        return arrive(window, daemon, &tab, at, &arriving);
    }
    let split_of = split_of(daemon, intent, split);
    if let Some(from) = &split_of {
        unconfirmed_panes::refuse_split_again(from)?;
    }
    let (region, source, channel) = {
        let mut session = poison::lock(&SESSION, "session");
        // Which pane this request came from, for a pane it may be about to make. A split names
        // the pane it splits; ⌘T names nothing, so the answer is the pane in front of whoever
        // asked. Read here rather than after the round trip, because by then the keyboard may
        // have moved.
        let source = match intent {
            _ if split.is_some() => split.map(|split| split.pane.clone()),
            BackendIntent::CreatePane { placement: PanePlacement::Beside { pane, .. }, .. } => {
                Some(PaneKey::new(daemon, pane))
            }
            BackendIntent::CreatePane {
                placement: PanePlacement::Floating { anchor: Some(pane), .. },
                ..
            } => Some(PaneKey::new(daemon, pane)),
            BackendIntent::CreatePane {
                placement:
                    PanePlacement::NewTab { .. }
                    | PanePlacement::JoinTab { .. }
                    | PanePlacement::Floating { anchor: None, .. },
                ..
            } => session.keyboard_key(window),
            _ => None,
        };
        // Which region this is about, for the keyboard afterwards. None is an answer rather
        // than a failure for an intent that names nothing on screen.
        let region = match intent {
            // A rename is about a thing rather than about what is on screen, and requiring a
            // region would refuse the case the feature exists for: the sidebar lists every
            // pane every daemon holds, and the ones worth naming are the ones no region is
            // showing. Arranging the list is the same: the rows worth dragging are very often
            // the ones no region is showing. A new tab has no region until it exists.
            BackendIntent::CreatePane {
                placement:
                    PanePlacement::NewTab { .. }
                    | PanePlacement::JoinTab { .. }
                    | PanePlacement::Floating { .. }
                    | PanePlacement::InTree { .. },
                ..
            }
            | BackendIntent::WriteCanvas { .. }
            | BackendIntent::RenamePane { .. }
            | BackendIntent::SetPaneColor { .. }
            | BackendIntent::CompactPane { .. }
            | BackendIntent::ClearPane { .. }
            | BackendIntent::MarkUnread { .. }
            | BackendIntent::MarkSeen { .. }
            | BackendIntent::SetPanePluginSettings { .. }
            | BackendIntent::RestartAgent { .. }
            | BackendIntent::RenameTab { .. }
            | BackendIntent::SetTabColor { .. }
            | BackendIntent::SetTabTree { .. }
            | BackendIntent::SetFloating { .. }
            | BackendIntent::FloatOverWindow { .. }
            | BackendIntent::LeaveWindowFloat { .. }
            | BackendIntent::SetTabHidden { .. }
            | BackendIntent::ParentClosed { .. }
            | BackendIntent::AdoptHelper { .. }
            | BackendIntent::SwapPanes { .. }
            | BackendIntent::QuietPane { .. }
            | BackendIntent::ReopenPane { .. }
            | BackendIntent::MovePane { .. } => None,
            // A hidden pane is in no window, so no region could ever be asked for, and it is
            // reached only by its name - from the hidden list or a script that made it - never
            // by being whatever the keyboard happened to be on.
            BackendIntent::ClosePane { pane, .. } if session.hidden(daemon, pane) => None,
            // Nor is a pane floating over a window in any region: no tab of the window holds it.
            BackendIntent::ClosePane { pane, .. }
                if session.window_floating(&PaneKey::new(daemon, pane)).is_some() =>
            {
                None
            }
            // Where a new pane goes is a fact about the tab's tree, on the same terms as
            // moving one, so this asks the window rather than requiring it: the keyboard
            // follows the new pane when a region is showing the tab it landed in, and stays
            // where it is when none is. Requiring a region refused the case the feature is
            // most needed for - an agent told to make panes, whose own pane is in a tab
            // somebody moved off screen - and the way through was taking the keyboard off
            // whatever a person was doing in the tab that is on screen.
            BackendIntent::CreatePane { placement: PanePlacement::Beside { pane, .. }, .. } => {
                session.region_holding(window, daemon, pane)
            }
            BackendIntent::ClosePane { pane, .. } => {
                let tab = session
                    .pane_tab(daemon, pane)
                    .ok_or_else(|| Refusal::NotThere(not_showing(daemon)))?;
                session.region_for_tab(window, daemon, &tab, true)?
            }
            BackendIntent::ResizePane { pane, .. }
            | BackendIntent::ZoomPane { pane }
            | BackendIntent::SetZoom { pane, .. } => Some(
                session
                    .region_holding(window, daemon, pane)
                    .ok_or_else(|| Refusal::Declined(not_showing(daemon)))?,
            ),
            BackendIntent::CloseTab { tab } | BackendIntent::SetSplitRatio { tab, .. } => session
                .region_for_tab(
                window,
                daemon,
                tab,
                matches!(intent, BackendIntent::CloseTab { .. }),
            )?,
        };
        let channel = session.channel_of(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "the daemon {daemon} is in this window's composition and is not being \
                     followed, which is a bug in the core rather than a state to recover from"
            ))
        })?;
        // Taken before asking. The daemon describes a new tab to every window before this one
        // hears the answer, and a tab nobody held in that moment would go to whichever window
        // came to the front last (kan a_2Mhi0EZlv). One the request then fails to make is a
        // row for a name nothing will ever use, which the next window to open prunes.
        if let Some(tab) = made_tab(intent) {
            let me = session.windows[window].name.clone();
            session.holding.making(&me, tab);
        }
        (region, source, channel)
    };

    if let Some(outcome) = rearranged_as_tree(window, daemon, intent) {
        publish("intent");
        return outcome;
    }
    if let BackendIntent::ResizePane { pane, direction, fraction } = intent
        && let Some(outcome) = resize_zoomed_tile(window, daemon, pane, *direction, *fraction)
    {
        return outcome;
    }
    let outcome = submit_on(channel.as_ref(), intent);
    if let (BackendIntent::CreatePane { .. }, Err(Refusal::Unanswered { made: Some(made), .. })) =
        (intent, &outcome)
    {
        unconfirmed_panes::unanswered(&PaneKey::new(daemon, made), split_of);
    }
    let Ok(Outcome { created, created_tab, .. }) = &outcome else {
        return outcome;
    };

    let mut session = poison::lock(&SESSION, "session");
    let follows = keyboard.follows_now(&session);
    // A tab this request made is this window's, and comes on screen only when the keyboard goes
    // with it - the tab on screen is where the keyboard is, so showing it is moving the keyboard.
    // cmd+T asks for that; a script does not, and an agent making three tabs must not drag
    // somebody through all three (kan a_2WEHtnf1Y). A move never asks: it makes a place to put a
    // pane, and bringing that on screen would answer "pull that pane out of the split" by moving
    // them somewhere they did not ask to go. A window showing nothing shows the tab whatever was
    // asked, because a window with a tab and nothing on screen is a blank one. The tab is listed
    // and named either way, and `zeno tab focus` goes to it.
    if created_tab.is_some()
        && let Some(tab) = made_tab(intent)
    {
        let composition = &mut session.windows[window].composition;
        composition.hold(tab.clone());
        let shown = follows && !matches!(intent, BackendIntent::MovePane { .. });
        if shown || composition.showing().is_none() {
            composition.surface(daemon, tab);
        }
    }
    if created.is_some() && follows {
        // A pane made to take the keyboard takes it from a pane floating over the window too.
        session.windows[window].float_keyboard = None;
    }
    if let Some(created) = created {
        let made = PaneKey::new(daemon, created);
        // A pane opens at the size of the pane it came from, which is what Ghostty does
        // (`window-inherit-font-size`, on by default) and what somebody who has finally made a
        // pane readable means by splitting it. Whatever the keyboard does: an agent's `zeno
        // pane new` leaves the cursor alone and still makes a pane beside one that was sized.
        //
        // A pane another client made inherits nothing. There is no request to have come from,
        // and taking whatever this window happened to be focused on would be an answer nobody
        // asked for.
        if let Some(source) = &source {
            session.font_sizes.inherit(&made, source);
        }
        // A pane joining a tab has no region until a reconcile sees the daemon's part of the
        // tab. The mirror already holds it, since a daemon's events arrive before its answer,
        // but the reconcile behind them runs on the daemon's notice thread and may not have
        // yet - and without the region the keyboard could not follow the new pane.
        if matches!(
            intent,
            BackendIntent::CreatePane {
                placement: PanePlacement::JoinTab { .. } | PanePlacement::InTree { .. },
                ..
            }
        ) {
            session.reconcile(daemon);
        }
        let composition = &mut session.windows[window].composition;
        let region = region.or_else(|| match intent {
            BackendIntent::CreatePane { placement: PanePlacement::JoinTab { tab, .. }, .. } => {
                let joined = composition.region_of(daemon, tab)?;
                // Beside the region holding the split pane rather than at the tab's end, where
                // opening a region puts it. A tab lays its machines side by side, so up and down
                // read as before and after: left or up puts the machine first.
                if let Some(split) = split
                    && let Some(beside) = composition.region_of(&split.pane.daemon, tab)
                {
                    let before = matches!(split.side, Side::Left | Side::Up);
                    composition.place_region(joined, beside, before);
                }
                Some(joined)
            }
            BackendIntent::CreatePane { placement: PanePlacement::InTree { at, .. }, .. } => {
                composition.region_of(daemon, &at.tab)
            }
            BackendIntent::CreatePane {
                placement: PanePlacement::Floating { tab, .. }, ..
            } => composition.region_of(daemon, tab),
            _ => None,
        });
        if let (Some(region), true) = (region, follows) {
            composition.focus_pane(region, created.clone());
            if let Some((_, tab)) = session.locate(created) {
                session.windows[window].presentation.folded_tabs.remove(&tab);
            }
        }
    }
    drop(session);
    // Always, so a caller that asks for the view next sees what it asked for. The mirror is
    // already current, but the daemon's notices are announced on a thread of their own, and
    // the publish behind them may not have run yet. One that finds nothing new sends nothing.
    publish("intent");
    // The pane, so a caller can name it in its next breath: the name was minted inside this
    // call. The refusal's kind survives rather than being flattened to its sentence. A daemon
    // saying it does not hold what was named is the one a caller may have to reword: asked
    // about a pane no machine holds, its answer is correct on its own terms and misleading
    // where it lands (`handler::placed`).
    outcome
}

/// The pane a request splits, when it is a split: the pane it names beside, or the pane on
/// another machine that a pane made here came from.
fn split_of(daemon: &DaemonId, intent: &BackendIntent, split: Option<&Beside>) -> Option<PaneKey> {
    if let Some(split) = split {
        return Some(split.pane.clone());
    }
    match intent {
        BackendIntent::CreatePane { placement: PanePlacement::Beside { pane, .. }, .. } => {
            Some(PaneKey::new(daemon, pane))
        }
        _ => None,
    }
}

/// The tab a request makes under a name the window chose, when it makes one.
///
/// A move into a Zeno tab on another machine makes a part of that tab here, under a name the
/// window already holds, so it is not one - and neither is a pane joining such a tab.
///
/// Nor is a hidden tab, which no window takes.
fn made_tab(intent: &BackendIntent) -> Option<&TabId> {
    match intent {
        BackendIntent::CreatePane {
            placement: PanePlacement::NewTab { tab, hidden: false },
            ..
        }
        | BackendIntent::ReopenPane { tab, at: None, .. }
        | BackendIntent::MovePane {
            to: MoveDestination::NewTab { tab, hidden: false, .. }, ..
        } => Some(tab),
        _ => None,
    }
}

fn resize_zoomed_tile(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    direction: Side,
    fraction: Option<f32>,
) -> Option<Result<Outcome, Refusal>> {
    use zeno_core::resize;

    let (tab, divider) = {
        let session = poison::lock(&SESSION, "session");
        let view = session.view(window);
        let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
        let tab = &mirror.pane(pane)?.tab;
        if view.tab.as_ref() != Some(tab)
            || view.zoomed_panes.is_empty()
            || mirror.tab(tab)?.float(pane).is_some()
        {
            return None;
        }
        let root = mirror.tree(tab)?;
        let draws = |pane: &PaneId| view.zoomed_panes.contains(pane);
        let found = root.drawn(&draws).and_then(|drawn| {
            let turns = drawn.turns_to(pane)?;
            let depth = resize::divider(&turns, direction)?;
            let path: Vec<_> = turns[..depth].iter().map(|turn| turn.branch).collect();
            Some((root.whole_path(&path, &draws)?, drawn.split_ratio(&path)?))
        });
        let Some((path, ratio)) = found else {
            return Some(Err(Refusal::Declined(format!(
                "no visible divider on that axis holds {pane}"
            ))));
        };
        (tab.clone(), resize::stepped(ratio, direction, fraction).map(|ratio| (path, ratio)))
    };
    Some(match divider {
        Some((path, ratio)) => submit(
            window,
            daemon,
            &BackendIntent::SetSplitRatio { tab, path, ratio },
            Keyboard::StaysPut,
        ),
        None => Ok(Outcome::default()),
    })
}

/// Puts a divider where a drag or a caller left it, named by the turns down the tab's tree as
/// this window draws it, and found from there on whichever machines it divides.
///
/// A tab written as one tree takes the ratio on every part (`rearrange`). A tab spanning machines
/// that no window has written is drawn as its parts side by side: the line between two parts is
/// this window's own region weights, and a line inside a part is that machine's own divider
/// (MIP-8, section 9). Any other tab is one machine's, and `daemon` is it.
pub(crate) fn set_split_ratio(
    window: WindowId,
    daemon: &DaemonId,
    tab: &TabId,
    path: Vec<Branch>,
    ratio: f32,
) -> Result<Outcome, Refusal> {
    if let Some(done) =
        rearrange(window, tab, &spanning::Change::Ratio { path: path.clone(), ratio })
    {
        return done;
    }
    let side_by_side = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        session.windows[window]
            .composition
            .tab(tab)
            .filter(|held| spanning::spans(held, mirror))
            .map(|held| {
                let (parts, _) = spanning::parts_of(held, mirror, |_| false, |_| false, |_| false);
                spanning::side_by_side_divider(&parts, &path)
            })
    };
    let one_machine = |daemon: &DaemonId, path: Vec<Branch>| {
        submit(
            window,
            daemon,
            &BackendIntent::SetSplitRatio { tab: tab.clone(), path, ratio },
            Keyboard::Follows,
        )
    };
    match side_by_side {
        None => {
            let path = {
                let session = poison::lock(&SESSION, "session");
                let view = session.view(window);
                if view.tab.as_ref() == Some(tab) && !view.zoomed_panes.is_empty() {
                    session
                        .backends
                        .get(daemon)
                        .and_then(|backend| {
                            let mirror = poison::lock(&backend.mirror, "mirror");
                            mirror
                                .tree(tab)?
                                .whole_path(&path, &|pane| view.zoomed_panes.contains(pane))
                        })
                        .ok_or_else(|| {
                            Refusal::Declined(format!(
                                "tab {tab} has no visible divider at {path:?}"
                            ))
                        })?
                } else {
                    path
                }
            };
            one_machine(daemon, path)
        }
        Some(Some(spanning::Divider::Within { daemon, path })) => one_machine(&daemon, path),
        Some(Some(spanning::Divider::Column { left })) => {
            {
                let mut session = poison::lock(&SESSION, "session");
                let composition = &mut session.windows[window].composition;
                if let Some(region) = composition.region_of(&left, tab) {
                    composition.set_column(region, ratio);
                }
            }
            publish("split_ratio");
            Ok(Outcome::default())
        }
        Some(None) => Err(Refusal::Declined(format!(
            "the tab {tab} has no divider at {path:?} as this window draws it, so nothing moved. \
             A drag that raced a pane closing looks like this; `tabs[].layout` in `zeno window \
             --json` says where the dividers are now"
        ))),
    }
}

/// Evens out the panes around one, in as many requests as it takes.
///
/// Several requests for what is one act to whoever asked, which is the shape this seam usually
/// avoids - and it is unavoidable here, because a backend moves one divider per request and
/// evening a tab out is a statement about all of them at once. Contained by doing the arithmetic
/// in one pure place ([`zeno_core::equalize`]) and sending the answer, rather than by growing a
/// backend verb no backend has.
///
/// The region weights go first and are Zeno's own, so the tab's parts are already divided by
/// what they hold before the first daemon is asked anything. They are only touched at all when
/// the tab has more than one part: a tab on one machine has a weight that decides nothing, and
/// rewriting it would print a number nobody asked about.
pub(crate) fn equalize(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    evenly: Evenly,
) -> Result<(), Refusal> {
    // A tab written as one tree is evened out across every machine in it, in one write to each
    // part, rather than one machine's part at a time: its parts refuse a divider asked of them.
    let held_in = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).and_then(|backend| {
            poison::lock(&backend.mirror, "mirror").pane(pane).map(|held| held.tab.clone())
        })
    };
    if let Some(tab) = held_in
        && let Some(evened) =
            rearrange(window, &tab, &spanning::Change::Even { pane: pane.clone(), evenly })
    {
        return evened.map(drop);
    }
    let (tab, dividers) = local_dividers(window, daemon, pane, evenly)?;

    if evenly == Evenly::Tab {
        let weights = {
            let session = poison::lock(&SESSION, "session");
            let parts: Vec<(RegionId, &DaemonId)> = session.windows[window]
                .composition
                .tab(&tab)
                .into_iter()
                .flat_map(ZenoTab::regions)
                .map(|region| (region.id, &region.daemon))
                .collect();
            if parts.len() < 2 {
                Vec::new()
            } else {
                parts
                    .into_iter()
                    .filter_map(|(id, daemon)| {
                        let backend = session.backends.get(daemon)?;
                        let held = poison::lock(&backend.mirror, "mirror");
                        let panes = held.panes_in_tab(&tab).count();
                        // A part the daemon holds no panes in keeps whatever width it had:
                        // a weight of zero is a part nobody can see or grab their way out of,
                        // and the composition refuses one anyway.
                        (panes > 0).then_some((id, panes))
                    })
                    .collect()
            }
        };
        if !weights.is_empty() {
            let mut session = poison::lock(&SESSION, "session");
            for (region, panes) in weights {
                session.windows[window].composition.set_weight(region, weight_of(panes));
            }
            drop(session);
            publish("equalize");
        }
    }

    // Stops at the first refusal rather than pressing on. What is left behind is a tab part way
    // to even, which is ugly and honest; carrying on would send the rest against a tree the
    // daemon has just said it disagrees about, and land dividers somewhere nobody asked for.
    let asked = dividers.len();
    for (sent, divider) in dividers.into_iter().enumerate() {
        submit(
            window,
            daemon,
            &BackendIntent::SetSplitRatio {
                tab: tab.clone(),
                path: divider.path,
                ratio: divider.ratio,
            },
            Keyboard::StaysPut,
        )
        .map_err(|refusal| stopped_evening(daemon, &tab, sent + 1, asked, &refusal))?;
    }
    Ok(())
}

fn local_dividers(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    evenly: Evenly,
) -> Result<(TabId, Vec<equalize::Divider>), Refusal> {
    let session = poison::lock(&SESSION, "session");
    let view = session.view(window);
    let backend = session.backends.get(daemon).ok_or_else(|| {
        Refusal::Declined(format!(
            "this window is not following the daemon {daemon}, so it holds no arrangement to \
             even out and nothing moved. This is a bug in the core rather than a state to \
             recover from - a pane was resolved to a machine the session does not have."
        ))
    })?;
    let held = poison::lock(&backend.mirror, "mirror");
    let tab = held
        .pane(pane)
        .ok_or_else(|| {
            Refusal::Declined(format!(
                "the daemon {daemon} no longer holds the pane {pane}, so there is no tab to \
                 even out and nothing moved. A pane that closed while the request was in \
                 flight looks like this; `zeno window` says what is still there."
            ))
        })?
        .tab
        .clone();
    let layout = held.tree(&tab).ok_or_else(|| {
        Refusal::Declined(format!(
            "the daemon {daemon} no longer holds the tab {tab}, so there is no tree to even \
             out and nothing moved. A tab that closed while the request was in flight looks \
             like this; `zeno window` says what is still there."
        ))
    })?;
    let draws = |pane: &PaneId| view.zoomed_panes.contains(pane);
    let zoomed = (view.tab.as_ref() == Some(&tab) && !view.zoomed_panes.is_empty())
        .then(|| layout.drawn(&draws))
        .flatten();
    let mut dividers = equalize::dividers(zoomed.as_ref().unwrap_or(layout), pane, evenly)
        .ok_or_else(|| {
            Refusal::Declined(format!(
                "the pane {pane} sits in no {} that could be evened out, so nothing moved. A pane \
             with nothing beside it is in no row and a pane with nothing above or below it is \
             in no column; `tabs[].layout` in `zeno window --json` says which.",
                evenly.as_str()
            ))
        })?;
    if zoomed.is_some() {
        for divider in &mut dividers {
            divider.path = layout
                .whole_path(&divider.path, &draws)
                .expect("the visible divider comes from the whole tree");
        }
    }
    Ok((tab, dividers))
}

/// Why evening out a tab stopped at one divider, which is the `nth` of `asked`.
fn stopped_evening(
    daemon: &DaemonId,
    tab: &TabId,
    nth: usize,
    asked: usize,
    refusal: &Refusal,
) -> Refusal {
    match refusal {
        Refusal::Unanswered { detail, .. } => Refusal::Unanswered {
            detail: format!(
                "the daemon {daemon} did not answer about divider {nth} of {asked} while evening \
                 out the tab {tab} ({detail}), so that divider may or may not have moved and the \
                 rest were not sent. `zeno window --json` says where every pane ended up; \
                 asking again from what it now holds is safe, because a divider is sent as a \
                 position."
            ),
            made: None,
        },
        refusal => Refusal::Declined(format!(
            "the daemon {daemon} refused divider {nth} of {asked} while evening out the tab \
             {tab} ({refusal}), so the tab is part way there and the rest were not sent. \
             `zeno window --json` says where every pane ended up; asking again from what it \
             now holds is safe."
        )),
    }
}

/// A part's share of the window, from how many panes it holds.
///
/// The cast is exact for anything a machine could hold: f32 counts whole numbers exactly to
/// sixteen million, and a window with that many panes has other problems.
#[allow(clippy::cast_precision_loss)]
fn weight_of(panes: usize) -> f32 {
    panes as f32
}

/// Puts one pane where another one is, which is what dropping a row on a row means.
///
/// Which request that becomes is worked out here rather than by the shell, because it is a
/// question about where the two panes are and the mirror is what knows: two panes in one tab
/// exchange places, and a pane dropped on a row in another tab joins that tab behind it. The
/// person dragging made one decision, so there is one intent name for it and one rule.
///
/// A side settles it the other way: a pane dropped on another pane's edge goes to that side of
/// it whichever tab either is in, so it is always a move, and a move within one tab is how a
/// split changes direction.
///
/// The two panes may be on different machines. Each stays on its own, since a pane is a PTY its
/// daemon owns; what changes is where it sits in its tab's tree, which is worked out on the whole
/// tree when the place is beside another machine's pane (MIP-8, section 6; Fencil:
/// spanning-tab-merge-and-window-writes).
pub(crate) fn arrange_pane(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    onto: &PaneId,
    side: Option<Side>,
) -> Result<(), Refusal> {
    let (from, near, to, cannot_place, swap_focus) = {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "this window is not following a daemon called {daemon}, so nothing was \
                 rearranged. Either it detached while this was in flight, or the request \
                 named a daemon this window does not have."
            ))
        })?;
        let from = poison::lock(&backend.mirror, "mirror").pane(pane).map(|held| held.tab.clone());
        let gone = |pane: &PaneId| {
            Refusal::Declined(format!(
                "no machine this window follows holds a pane called {pane}, so nothing was \
                 rearranged. Most likely it closed while this was in flight; `zeno window` \
                 says which daemon holds each pane."
            ))
        };
        let from = from.ok_or_else(|| gone(pane))?;
        let (near, to) = session.locate(onto).ok_or_else(|| gone(onto))?;
        let cannot_place = session.tree_cannot_place(window, &to, daemon);
        let swap_focus = (from == to && side.is_none())
            .then(|| {
                super::zoom::SwapFocus::before(
                    &session.view(window),
                    &PaneKey::new(daemon, pane),
                    &PaneKey::new(&near, onto),
                )
            })
            .flatten();
        (from, near, to, cannot_place, swap_focus)
    };
    let refused_by = |why: String| {
        Refusal::Declined(format!(
            "{why}, so {pane} was not put beside {onto}, which is on another machine. Every other \
             move still works on each machine's own panes."
        ))
    };
    if near == *daemon {
        let intent = match side {
            None if from == to => {
                BackendIntent::SwapPanes { pane: pane.clone(), with: onto.clone() }
            }
            _ => BackendIntent::MovePane {
                pane: pane.clone(),
                to: MoveDestination::Beside {
                    tab: to,
                    pane: onto.clone(),
                    side: side.unwrap_or(Side::Right),
                },
            },
        };
        submit(window, daemon, &intent, Keyboard::Follows)?;
    } else {
        let spot = spanning::Spot::Beside {
            pane: onto.clone(),
            side: side.unwrap_or(Side::Right),
            ratio: None,
        };
        if from != to {
            if let Some(why) = cannot_place {
                return Err(refused_by(why));
            }
            return arrive(window, daemon, &to, spot, &Arriving::Moved { pane: pane.clone() })
                .map(drop);
        }
        // Inside one tab nothing has to be made or moved between tabs, so no machine has to act:
        // the parts that answer are written, whichever machine runs the pane that moved.
        let change = match side {
            None => spanning::Change::Swap { pane: pane.clone(), with: onto.clone() },
            Some(_) => spanning::Change::Place {
                pane: pane.clone(),
                daemon: daemon.clone(),
                at: spot,
                join_zoom: false,
            },
        };
        rearrange(window, &to, &change).unwrap_or_else(|| {
            Err(refused_by(cannot_place.unwrap_or_else(|| {
                format!("the tab {to} is not kept as one tree by its machines")
            })))
        })?;
    }
    if let Some(swap_focus) = swap_focus {
        swap_focus.apply(window);
    }
    Ok(())
}

/// Closes a tab and everything in it.
///
/// The only verb here that ends more than it names, which is why it stays beside closing a pane
/// rather than beside renaming one: a tab this window is not showing is a tab whose panes nobody
/// can see, and there is no undo for what was running in them.
pub(crate) fn close_tab(window: WindowId, daemon: &DaemonId, tab: &TabId) -> Result<(), Refusal> {
    submit(window, daemon, &BackendIntent::CloseTab { tab: tab.clone() }, Keyboard::StaysPut)
        .map(drop)
}

/// Calls a tab what somebody wants to call it, on every machine it spans.
///
/// One generation for all of them, higher than any part has had, so every part adopts the name
/// and a part that misses it is renamed when its machine answers again (`catch_up_tab_names`).
/// The first refusal is the answer; the parts that did take the name keep it, and the catch-up
/// carries it to the rest.
pub(crate) fn rename_tab(window: WindowId, tab: &TabId, name: Option<&str>) -> Result<(), Refusal> {
    let (parts, generation) = {
        let session = poison::lock(&SESSION, "session");
        let mut parts = Vec::new();
        let (mut newest, _) = session.pending_tab_generations(tab);
        for (daemon, backend) in &session.backends {
            if let Some(part) = poison::lock(&backend.mirror, "mirror").tab(tab) {
                parts.push(daemon.clone());
                newest = newest.max(part.generation);
            }
        }
        let generation = newest
            .checked_add(1)
            .ok_or_else(|| Refusal::Declined("tab name generation exhausted".to_string()))?;
        (parts, generation)
    };
    if parts.is_empty() {
        return Err(Refusal::NotThere(format!(
            "no machine this window follows holds a tab called {tab}, so nothing was renamed. \
             `zeno window` lists the tabs there are."
        )));
    }
    let mut refused = None;
    for daemon in parts {
        let name = name.map(str::to_string);
        let intent = BackendIntent::RenameTab { tab: tab.clone(), name, generation };
        if let Err(refusal) = submit(window, &daemon, &intent, Keyboard::StaysPut) {
            refused.get_or_insert(refusal);
        }
    }
    refused.map_or(Ok(()), Err)
}

pub(crate) fn set_tab_color(
    window: WindowId,
    tab: &TabId,
    value: Option<String>,
) -> Result<(), Refusal> {
    let (parts, generation) = {
        let mut session = poison::lock(&SESSION, "session");
        let parts = tab_color_parts(&session, tab);
        let newest =
            parts.iter().map(|(_, color)| color.generation).max().ok_or_else(|| {
                Refusal::NotThere(format!("no attached daemon holds the tab {tab}"))
            })?;
        let (_, pending) = session.pending_tab_generations(tab);
        let generation = newest
            .max(pending)
            .max(session.tab_color_generation)
            .checked_add(1)
            .ok_or_else(|| Refusal::Declined("tab color generation exhausted".to_string()))?;
        session.tab_color_generation = generation;
        (parts, generation)
    };
    let intent = BackendIntent::SetTabColor {
        tab: tab.clone(),
        color: zeno_core::color::TabColor { generation, value },
    };
    let mut refused = None;
    for (daemon, _) in parts {
        if let Err(refusal) = submit(window, &daemon, &intent, Keyboard::StaysPut) {
            refused.get_or_insert(refusal);
        }
    }
    refused.map_or(Ok(()), Err)
}

/// Takes a pane out of whatever tab it is in and gives it one of its own.
///
/// Beside [`arrange_pane`] rather than inside it, because the two take different arguments and
/// mean different things to whoever asked: one names where the pane is going and one says it is
/// going nowhere in particular. What they share is the intent, and the adapter is where the two
/// destinations become one request.
///
/// No region and no keyboard move. The tab it makes is listed and not shown, and the keyboard
/// stays where it is, because pulling a pane out of a split is arranging the window rather than
/// going somewhere (`submit`).
pub(crate) fn move_pane_to_new_tab(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    name: Option<String>,
) -> Result<(), Refusal> {
    let intent = BackendIntent::MovePane {
        pane: pane.clone(),
        to: MoveDestination::NewTab { tab: mint_tab(), name, hidden: false },
    };
    submit(window, daemon, &intent, Keyboard::StaysPut).map(drop)
}

/// Takes a pane out of every window, its agent still running: a move into a tab of its own
/// that no window shows. A pane already hidden is left as it is.
///
/// Its tab rather than a flag on the pane, so that every pane is still in exactly one tab and
/// the daemon's restore and handover need nothing new; the tab it leaves closes if the pane was
/// its last, as any move out of a tab does. A window that leaves showing nothing opens a fresh
/// tab.
pub(crate) fn hide_pane(window: WindowId, daemon: &DaemonId, pane: &PaneId) -> Result<(), Refusal> {
    if is_hidden(daemon, pane) {
        return Ok(());
    }
    let showing: Vec<WindowId> = {
        let mut session = poison::lock(&SESSION, "session");
        let showing: Vec<WindowId> = session
            .windows
            .opened()
            .into_iter()
            .filter(|shown| session.region_holding(*shown, daemon, pane).is_some())
            .collect();
        for shown in &showing {
            session.windows[*shown].hiding = true;
        }
        showing
    };
    let intent = BackendIntent::MovePane {
        pane: pane.clone(),
        to: MoveDestination::NewTab { tab: mint_tab(), name: None, hidden: true },
    };
    let hidden = submit(window, daemon, &intent, Keyboard::StaysPut).map(drop);
    // The daemon's events have reached the mirror by now, and may already have settled each
    // window on another thread; settling again finds the window full or the flag spent.
    for shown in showing {
        if hidden.is_ok() {
            settle_what_the_window_shows(shown);
        }
        poison::lock(&SESSION, "session").windows[shown].hiding = false;
    }
    hidden
}

/// Brings a hidden pane back into this window in the hidden tab that holds it, and puts the
/// keyboard on it when asked. A pane that is not hidden is only focused, when asked.
///
/// The whole tab as it was arranged, and never the pane alone: a helper sits in the tab its
/// parent's helpers share, and going to one is not asking to rearrange them. A pane somebody hid
/// by hand is alone in its hidden tab, and its daemon puts it back in the tab it left instead,
/// where that tab is still its to arrange: the hidden tab closes, and the pane shows wherever
/// that tab is shown.
pub(crate) fn show_pane(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    take_focus: bool,
) -> Result<(), Refusal> {
    if take_focus {
        return focus(window, daemon, pane);
    }
    if is_hidden(daemon, pane) {
        bring_back_tab_of(window, daemon, pane)?;
    }
    Ok(())
}

/// Brings the hidden tab holding a pane into this window, as its parent's helpers' tab when the
/// pane is a helper ([`bring_back`]).
pub(super) fn bring_back_tab_of(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
) -> Result<(), Refusal> {
    let found = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).and_then(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(pane).map(|held| (held.tab.clone(), held.parent.clone()))
        })
    };
    let Some((tab, parent)) = found else { return Ok(()) };
    let after = parent.as_ref().and_then(tab_of_pane);
    bring_back(window, &tab, parent.as_ref(), after.as_ref())?;
    settle_what_the_window_shows(window);
    Ok(())
}

/// Brings a hidden tab into this window whole, every machine's part of it, taking it from any
/// other window that held it.
///
/// `helpers_of` says it is that parent's helpers' tab. One only Zeno has named is renamed after
/// the parent as it is called now, so a tab made for `otter` comes forward as `🤖 integrator's
/// helpers` once otter has been named; one a person renamed keeps their name. `after` is the tab
/// it opens just after, when this window holds that tab; otherwise it goes on the end.
fn bring_back(
    window: WindowId,
    tab: &TabId,
    helpers_of: Option<&PaneId>,
    after: Option<&TabId>,
) -> Result<(), Refusal> {
    let parent_name = helpers_of.and_then(parent).map(|parent| parent.name);
    let parts: Vec<(DaemonId, Option<String>)> = {
        let mut session = poison::lock(&SESSION, "session");
        let parts = session
            .backends
            .iter()
            .filter_map(|(daemon, backend)| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let part = mirror.tab(tab).filter(|part| part.hidden)?;
                let name = parent_name.as_deref().and_then(|parent_name| {
                    making::restored_helpers_tab_label(
                        parent_name,
                        part.label.as_deref(),
                        part.generation,
                    )
                });
                Some((daemon.clone(), name))
            })
            .collect();
        let me = session.windows[window].name.clone();
        session.holding.give(tab, &me);
        for held in session.windows.values_mut() {
            if held.name != me {
                held.composition.let_go(tab);
            } else if let Some(after) = after {
                held.composition.hold_after(tab.clone(), after.clone());
            } else {
                held.composition.hold(tab.clone());
            }
        }
        parts
    };
    for (daemon, name) in parts {
        let intent = BackendIntent::SetTabHidden { tab: tab.clone(), hidden: false, name };
        submit(window, &daemon, &intent, Keyboard::StaysPut)?;
    }
    Ok(())
}

/// A tab on one machine that holds a helper of some parent (MIP-7, Fencil:
/// helpers-shared-hidden-tab).
struct HelpersTab {
    daemon: DaemonId,
    tab: TabId,
    hidden: bool,
    /// Whether every pane in it is that parent's helper.
    only_helpers: bool,
    /// Its first pane, for the keyboard to land on.
    first: Option<PaneId>,
}

/// Every tab holding a helper of `parent`, on every machine this window follows.
fn helpers_tabs(parent: &PaneId) -> Vec<HelpersTab> {
    let session = poison::lock(&SESSION, "session");
    let mut found = Vec::new();
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        for tab in mirror.tabs() {
            let panes: Vec<_> = mirror.panes().filter(|pane| pane.tab == tab.id).collect();
            let helper =
                |pane: &&zeno_core::mirror::backend::Pane| pane.parent.as_ref() == Some(parent);
            if !panes.iter().any(helper) {
                continue;
            }
            found.push(HelpersTab {
                daemon: daemon.clone(),
                tab: tab.id.clone(),
                hidden: tab.hidden,
                only_helpers: panes.iter().all(helper),
                first: tab.local_members().first().map(|pane| (*pane).clone()),
            });
        }
    }
    found
}

/// Brings every hidden tab holding a helper of `parent` into this window, just after the tab
/// holding the parent, with its panes arranged as they were (MIP-7, section 5; Fencil:
/// helpers-shared-hidden-tab), and puts the
/// keyboard on the first helper when asked.
///
/// Whole tabs rather than one pane each, so that a helper hidden by hand comes forward in its own
/// tab and the shared one keeps its shape. Each is renamed for the parent as [`bring_back`] says,
/// and several come forward in the order they were found, each after the one before.
pub(crate) fn show_helpers(
    window: WindowId,
    parent: &PaneId,
    keyboard: Keyboard,
) -> Result<(), Refusal> {
    let tabs = helpers_tabs(parent);
    if tabs.is_empty() {
        return Err(Refusal::NotThere(format!(
            "no machine this window follows holds a helper of {parent}, so nothing was shown. \
             `zeno window` lists each helper under the pane that made it."
        )));
    }
    let mut after = tab_of_pane(parent);
    let mut brought: Vec<&TabId> = Vec::new();
    for part in tabs.iter().filter(|part| part.hidden) {
        if brought.contains(&&part.tab) {
            continue;
        }
        bring_back(window, &part.tab, Some(parent), after.as_ref())?;
        after = Some(part.tab.clone());
        brought.push(&part.tab);
    }
    settle_what_the_window_shows(window);
    let first = tabs.iter().find(|part| part.hidden).or(tabs.first());
    let Some((daemon, pane)) = first.and_then(|part| Some((&part.daemon, part.first.as_ref()?)))
    else {
        return Ok(());
    };
    match keyboard {
        Keyboard::Follows => focus(window, daemon, pane),
        Keyboard::FollowsUnlessMoved(since) => {
            super::focus_unless_moved(window, daemon, pane, Some(since))
        }
        Keyboard::StaysPut => Ok(()),
    }
}

/// Sends every tab that holds nothing but helpers of `parent` back out of every window, their
/// agents still running, and leaves a helper somebody moved into a tab of their own where it is.
///
/// Every pane in the tab rather than any, because a tab holding something else is somebody's
/// own arrangement, and hiding it would take that from them too. A parent with nothing on screen
/// to hide is answered Ok.
pub(crate) fn hide_helpers(window: WindowId, parent: &PaneId) -> Result<(), Refusal> {
    let parts: Vec<(DaemonId, TabId)> = helpers_tabs(parent)
        .into_iter()
        .filter(|part| !part.hidden && part.only_helpers)
        .map(|part| (part.daemon, part.tab))
        .collect();
    hide_tab_parts(window, &parts)
}

/// Who an adoption hands to another pane.
pub(crate) enum Adoptees {
    /// One helper.
    Pane(PaneId),
    /// Every helper of this pane, on every machine this window follows, but the new parent: a
    /// helper taking over its parent's work takes the others.
    HelpersOf(PaneId),
}

/// What an adoption handed over, each pane as the agent list calls it.
pub(crate) struct Adoption {
    pub(crate) adopted: Vec<String>,
    pub(crate) parent: String,
    /// The helpers named that were the parent's already.
    pub(crate) already: Vec<String>,
}

/// Why an adoption handed over nothing, or less than it was asked to.
pub(crate) enum NotAdopted {
    /// The window's own answer, before any machine was asked, so nothing was handed over.
    Refused(String),
    /// A machine refused, or never answered, once `adopted` had been handed over to `parent`.
    Stopped { refusal: Refusal, adopted: Vec<String>, parent: String },
}

/// A helper an adoption names, as the mirror holding it has it.
struct Adoptee {
    daemon: DaemonId,
    pane: PaneId,
    name: String,
    parent: Option<PaneId>,
}

/// Held from an adoption's checks until its last change, so that two adoptions at once cannot
/// each pass the cycle check before the other's change is made: `A` to `B` on one machine and `B`
/// to `A` on another would both pass, and each daemon sees only its own half of the cycle.
static ADOPTING: Mutex<()> = Mutex::new(());

/// Makes each helper `whom` names a helper of `heir`, on the machine holding it
/// (`zeno_daemon.proto`, PaneRequest.Adopt), which also moves it among `heir`'s helpers when
/// it was in its old parent's helpers tab.
///
/// Every check the window can make is made for every helper before any machine is asked, so
/// that a refusal hands over nothing. The cycle check is the window's to make as well as each
/// daemon's: a daemon sees only its own panes, and a parent on another machine may be a helper
/// of a helper there.
pub(crate) fn adopt_helpers(
    window: WindowId,
    whom: &Adoptees,
    heir: &PaneId,
) -> Result<Adoption, NotAdopted> {
    let _adopting = poison::lock(&ADOPTING, "adopting");
    let home = super::daemon_holding(heir);
    let Some(heir) = parent(heir) else {
        return Err(NotAdopted::Refused(format!(
            "no machine this window follows holds {heir} open, so nothing was handed over. Name \
             an open pane; `zeno window` lists them."
        )));
    };
    let adoptees = adoptees(whom, &heir)?;
    if let Some(refused) = adoption_refusal(&adoptees, &heir) {
        return Err(NotAdopted::Refused(refused));
    }
    let (already, handing): (Vec<Adoptee>, Vec<Adoptee>) =
        adoptees.into_iter().partition(|adoptee| adoptee.parent.as_ref() == Some(&heir.pane));
    let mut adopted = Vec::new();
    let mut stopped = None;
    for adoptee in handing {
        let intent = BackendIntent::AdoptHelper {
            helper: adoptee.pane,
            parent: heir.clone(),
            tab: mint_tab(),
        };
        if let Err(refusal) = submit(window, &adoptee.daemon, &intent, Keyboard::StaysPut) {
            stopped = Some(refusal);
            break;
        }
        adopted.push(adoptee.name);
    }
    // The parent may have closed on its own machine since the checks. A close the window heard
    // before a helper's daemon took the new parent told that daemon nothing, since the helper was
    // not yet the parent's; one heard after is told as any other.
    if let Some(home) = &home
        && !adopted.is_empty()
    {
        super::notices::tell_closed_parent(home, &heir.pane, Some(&heir.name), None);
    }
    if let Some(refusal) = stopped {
        return Err(NotAdopted::Stopped { refusal, adopted, parent: heir.name });
    }
    Ok(Adoption {
        adopted,
        parent: heir.name,
        already: already.into_iter().map(|adoptee| adoptee.name).collect(),
    })
}

/// The helpers `whom` names on every machine this window follows, or why there are none to
/// hand to `heir`.
fn adoptees(whom: &Adoptees, heir: &zeno_core::intent::Parent) -> Result<Vec<Adoptee>, NotAdopted> {
    let found: Vec<Adoptee> = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        mirrors
            .iter()
            .flat_map(|(daemon, mirror)| {
                mirror
                    .panes()
                    .filter(|pane| match whom {
                        Adoptees::Pane(helper) => &pane.id == helper,
                        Adoptees::HelpersOf(old) => {
                            pane.parent.as_ref() == Some(old) && pane.id != heir.pane
                        }
                    })
                    .map(|pane| Adoptee {
                        daemon: (*daemon).clone(),
                        pane: pane.id.clone(),
                        name: zeno_core::roster::pane_name(pane)
                            .unwrap_or(pane.id.as_str())
                            .to_string(),
                        parent: pane.parent.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    if found.is_empty() {
        return Err(NotAdopted::Refused(match whom {
            Adoptees::Pane(helper) => format!(
                "no machine this window follows holds {helper}, so nothing was handed over. \
                 `zeno window` lists every pane."
            ),
            Adoptees::HelpersOf(old) => format!(
                "no machine this window follows holds a helper of {old} other than {}, so \
                 nothing was handed over. `zeno window` lists each helper under its parent.",
                heir.name
            ),
        }));
    }
    if let Some(stray) = found.iter().find(|adoptee| adoptee.parent.is_none()) {
        return Err(NotAdopted::Refused(format!(
            "{} is no helper, so it has no parent to change and nothing was handed over. `zeno \
             pane new --helper` makes a helper.",
            stray.name
        )));
    }
    Ok(found)
}

/// Why `heir` cannot take these helpers, found before any machine is asked: it is one of them,
/// or a helper of one at any depth, on any machine; or a machine holding one is too old to
/// change a helper's parent.
fn adoption_refusal(adoptees: &[Adoptee], heir: &zeno_core::intent::Parent) -> Option<String> {
    let session = poison::lock(&SESSION, "session");
    let mirrors = session.mirrors();
    let parent_of =
        |pane: &PaneId| mirrors.values().find_map(|mirror| mirror.pane(pane)?.parent.clone());
    let mut at = Some(heir.pane.clone());
    // A walk no longer than there are panes, so a cycle already in the records cannot stall it.
    let mut steps = mirrors.values().map(|mirror| mirror.panes().count()).sum::<usize>();
    while let Some(pane) = at {
        if let Some(adoptee) = adoptees.iter().find(|adoptee| adoptee.pane == pane) {
            let called = &adoptee.name;
            return Some(if pane == heir.pane {
                format!(
                    "{called} cannot be its own helper, so nothing was handed over. Name another \
                     pane with --parent."
                )
            } else {
                format!(
                    "{} is a helper of {called}, so {called} cannot be its helper, and nothing \
                     was handed over.",
                    heir.name
                )
            });
        }
        if steps == 0 {
            break;
        }
        steps -= 1;
        at = parent_of(&pane);
    }
    adoptees.iter().find_map(|adoptee| {
        let speaks = session
            .backends
            .get(&adoptee.daemon)
            .and_then(|backend| backend.follower.connection().last_protocol())?;
        zeno_daemon_proto::version::too_old(
            adoptee.daemon.as_str(),
            Some(&speaks),
            zeno_daemon_proto::version::ADOPTION,
            "change a helper's parent",
            "handed over",
        )
    })
}

/// Takes a tab out of every window with every pane in it, their agents still running: each
/// machine holding part of it marks that part hidden, so the tab keeps its splits and its name,
/// and showing any of its panes brings it back whole. A tab already hidden is left as it is.
pub(crate) fn hide_tab(window: WindowId, tab: &TabId) -> Result<(), Refusal> {
    let parts: Vec<(DaemonId, TabId)> = {
        let session = poison::lock(&SESSION, "session");
        session
            .backends
            .iter()
            .filter(|(_, backend)| {
                poison::lock(&backend.mirror, "mirror").tab(tab).is_some_and(|held| !held.hidden)
            })
            .map(|(daemon, _)| (daemon.clone(), tab.clone()))
            .collect()
    };
    hide_tab_parts(window, &parts)
}

/// Marks each part hidden on the machine holding it, and settles every window that was showing
/// one, which opens a fresh tab in a window left with nothing.
fn hide_tab_parts(window: WindowId, parts: &[(DaemonId, TabId)]) -> Result<(), Refusal> {
    let showing: Vec<WindowId> = {
        let mut session = poison::lock(&SESSION, "session");
        let showing: Vec<WindowId> = session
            .windows
            .opened()
            .into_iter()
            .filter(|shown| {
                parts.iter().any(|(_, tab)| session.windows[*shown].composition.holds(tab))
            })
            .collect();
        for shown in &showing {
            session.windows[*shown].hiding = true;
        }
        showing
    };
    let mut hidden = Ok(());
    for (daemon, tab) in parts {
        let intent = BackendIntent::SetTabHidden { tab: tab.clone(), hidden: true, name: None };
        if let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut) {
            hidden = Err(refusal);
            break;
        }
    }
    for shown in showing {
        settle_what_the_window_shows(shown);
        poison::lock(&SESSION, "session").windows[shown].hiding = false;
    }
    hidden
}

/// Whether the pane is in a tab no window shows.
pub(crate) fn is_hidden(daemon: &DaemonId, pane: &PaneId) -> bool {
    poison::lock(&SESSION, "session").hidden(daemon, pane)
}

/// Whether any followed daemon holds a part of this tab that is hidden.
pub(crate) fn tab_is_hidden(tab: &TabId) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.values().any(|backend| {
        poison::lock(&backend.mirror, "mirror").tab(tab).is_some_and(|held| held.hidden)
    })
}

/// Every closed pane a machine this window is attached to remembers for a reopen, newest first,
/// with the machine that remembers it.
pub(crate) fn closed_panes(window: WindowId) -> Vec<(DaemonId, ClosedPane)> {
    let now_ms = now_ms();
    let session = poison::lock(&SESSION, "session");
    let mut closed: Vec<(DaemonId, ClosedPane)> = Vec::new();
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        closed.extend(mirror.closed(now_ms).map(|pane| (daemon.id.clone(), pane.clone())));
    }
    closed.sort_by_key(|(_, pane)| std::cmp::Reverse(pane.closed_at_ms));
    closed
}

/// The callsign of a pane open on any attached machine, or one its daemon can still reopen,
/// looked for on `daemon` first: a helper's parent can be on another machine.
pub(crate) fn callsign(daemon: &DaemonId, pane: &PaneId) -> Option<String> {
    let now_ms = now_ms();
    let session = poison::lock(&SESSION, "session");
    let own = session.backends.get_key_value(daemon);
    let others = session.backends.iter().filter(|(id, _)| *id != daemon);
    own.into_iter().chain(others).find_map(|(_, backend)| {
        poison::lock(&backend.mirror, "mirror").callsign(pane, now_ms).map(str::to_string)
    })
}

/// The home directory on `daemon`'s machine, once it has said.
pub(crate) fn home(daemon: &DaemonId) -> Option<String> {
    let session = poison::lock(&SESSION, "session");
    let backend = session.backends.get(daemon)?;
    poison::lock(&backend.mirror, "mirror").home().map(str::to_string)
}

/// The closed pane a reopen naming none brings back in `window`: the newest closed while this
/// window showed it, or else the newest any machine it shows remembers. A helper its daemon
/// closed with its parent is passed over while anything else is remembered: it closed after its
/// parent, and comes back with it.
pub(crate) fn newest_closed(window: WindowId) -> Option<(DaemonId, ClosedPane)> {
    let mut closed = closed_panes(window);
    let session = poison::lock(&SESSION, "session");
    let closed_here = &session.windows[window].closed_here;
    let asked_closed = |pane: &ClosedPane| !pane.closed_with_parent;
    let here = closed
        .iter()
        .position(|(_, pane)| asked_closed(pane) && closed_here.contains(&pane.id))
        .or_else(|| closed.iter().position(|(_, pane)| asked_closed(pane)));
    drop(session);
    (!closed.is_empty()).then(|| closed.remove(here.unwrap_or(0)))
}

/// Puts a pane into a Zeno tab, grouping its machine into that tab if it is not in it yet.
///
/// Stage four of MIP-2, from the outside: the request that makes a tab hold a laptop pane beside
/// a devenv pane. The pane stays on its machine - it is a process - and what moves is which tab
/// it belongs to, which is Zeno's to decide because a tab is a grouping Zeno made.
///
/// Refused for a tab this window does not hold, which is the only check worth making here: the
/// adapter works out whether this machine already has a half of it, and both answers are ordinary.
///
/// No keyboard move, on the same terms as every other arrangement: putting an agent somewhere is
/// not going there, and taking the keyboard would interrupt whatever is being typed.
pub(crate) fn move_pane_to_tab(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    tab: &TabId,
) -> Result<(), Refusal> {
    {
        let session = poison::lock(&SESSION, "session");
        if session.windows[window].composition.tab(tab).is_none() {
            return Err(Refusal::NotThere(format!(
                "this window holds no tab called {tab}, so {pane} was not moved. Either it \
                 closed while this was in flight, or the name came from another window - \
                 `zeno window` lists the tabs this one holds."
            )));
        }
    }
    // A tab spanning machines, or one this pane's machine is new to, takes it as a column at the
    // right of its whole tree, where a second machine's region used to go. A tab on this pane's
    // machine alone is that machine's tree, and its daemon puts the pane beside its last one.
    let through_tree = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        let held = session.windows[window].composition.tab(tab);
        let already_in =
            mirror(daemon).and_then(|held| held.pane(pane)).is_some_and(|held| held.tab == *tab);
        let without_tiles = mirror(daemon)
            .and_then(|held| held.tab(tab))
            .is_some_and(|layout| layout.copy.root.is_none());
        if already_in && without_tiles {
            return Ok(());
        }
        let use_tree = held.is_some_and(|held| {
            without_tiles
                || spanning::spans(held, mirror)
                || !held.daemons().any(|machine| machine == daemon)
        });
        drop(mirrors);
        !already_in && use_tree && session.tree_cannot_place(window, tab, daemon).is_none()
    };
    if through_tree {
        let moved = Arriving::Moved { pane: pane.clone() };
        return arrive(window, daemon, tab, spanning::Spot::Column, &moved).map(drop);
    }
    let intent = BackendIntent::MovePane {
        pane: pane.clone(),
        to: MoveDestination::Tab { tab: tab.clone() },
    };
    submit(window, daemon, &intent, Keyboard::StaysPut).map(drop)
}

fn anchor_held_by(
    session: &super::Session,
    to: &zeno_core::composition::WindowName,
    anchor: &TabId,
) -> bool {
    if let Some(target) =
        session.windows.values().find(|held| held.name == *to && !held.is_closed())
    {
        target.composition.tab(anchor).is_some()
    } else {
        session.holding.holders().holder(anchor) == Some(to)
    }
}

/// Hands a tab to a window: this one when `to` is empty, or another by pid or by name.
///
/// A write to the record every window shares, so any window can make it and none has to be
/// asked. The window that had the tab hears the record move and lets it go; the one that has it
/// now hears the same and lists it. This one acts at once on its own half, because it may be
/// either of them.
///
/// Brought here by naming no window and neither anchor, the tab comes on screen, because whoever
/// asked is looking at this window. Moved to a window by name - this one included - or reordered
/// within its own window with an anchor, it leaves whichever tab is on screen alone.
pub(crate) fn move_tab(
    window: WindowId,
    tab: Option<TabId>,
    to: &str,
    before: Option<&TabId>,
    after: Option<&TabId>,
) -> Result<(), Refusal> {
    if before.is_some() && after.is_some() {
        return Err(Refusal::Declined("give at most one of before or after".to_string()));
    }
    let bring_here = to.is_empty();
    let (tab, within) = {
        let mut session = poison::lock(&SESSION, "session");
        let tab = match tab {
            Some(tab) => tab,
            None => session.windows[window].composition.showing().cloned().ok_or_else(|| {
                Refusal::Declined(
                    "this window is showing no tab, so there was none to move. Name one with \
                     --tab."
                        .to_string(),
                )
            })?,
        };
        let described = session
            .backends
            .values()
            .any(|backend| poison::lock(&backend.mirror, "mirror").tab(&tab).is_some());
        if bring_here && !described {
            return Err(Refusal::NotThere(format!(
                "no daemon this window is following holds a tab called {tab}, so nothing was \
                 moved. `zeno window` lists the tabs there are."
            )));
        }
        // A move naming its window is a write to the record every window shares, so a tab on a
        // machine this window does not follow can still be sent: the record says it exists.
        let known = described || session.holding.holders().holder(&tab).is_some();
        if !known {
            return Err(Refusal::NotThere(format!(
                "no window knows a tab called {tab}, so nothing was moved. `zeno window` lists \
                 the tabs there are."
            )));
        }
        let hidden = described
            && session.backends.values().all(|backend| {
                poison::lock(&backend.mirror, "mirror").tab(&tab).is_none_or(|part| part.hidden)
            });
        if hidden && (before.is_some() || after.is_some()) {
            return Err(Refusal::Declined(format!(
                "tab {tab} is hidden, so it has no place in a window's tab order."
            )));
        }
        let to = session.holding.destination(
            &session.windows[window].name,
            &session.windows[session.front].name,
            to,
        )?;
        let from = session.holding.holders().holder(&tab).map(ToString::to_string);
        let within = session.windows.values().any(|held| {
            held.name == to && !held.is_closed() && held.composition.tab(&tab).is_some()
        }) || from.as_deref() == Some(to.as_str());
        if within && (before == Some(&tab) || after == Some(&tab)) {
            return Ok(());
        }
        if let Some(anchor) = before.or(after)
            && !anchor_held_by(&session, &to, anchor)
        {
            return Err(Refusal::NotThere(format!(
                "window {to} does not hold tab {anchor}, so nothing was moved."
            )));
        }
        session.holding.give(&tab, &to);
        log::info(
            "tab.moved",
            fields! {
                "tab" => tab.to_string(),
                "from" => from.unwrap_or_default(),
                "to" => to.to_string(),
                "before" => before.map_or_else(String::new, ToString::to_string),
                "after" => after.map_or_else(String::new, ToString::to_string),
            },
        );
        let placed = before.is_some() || after.is_some();
        // Every window here acts on its own half at once, since either end may be one of them.
        for held in session.windows.values_mut() {
            if held.name == to && !held.is_closed() {
                if held.composition.tab(&tab).is_some() {
                    if placed {
                        held.composition.reorder_tab(&tab, before, after);
                    }
                } else if let Some(before) = before {
                    held.composition.hold_before(tab.clone(), before.clone());
                } else if let Some(after) = after {
                    held.composition.hold_after(tab.clone(), after.clone());
                } else {
                    held.composition.hold(tab.clone());
                }
            } else {
                held.composition.let_go(&tab);
            }
        }
        (tab, within)
    };
    reconcile_every_daemon();
    if bring_here && (!within || (before.is_none() && after.is_none())) {
        return focus_tab(window, &tab).map_err(Refusal::Declined);
    }
    publish("move_tab");
    Ok(())
}

pub(super) fn submit_on(
    channel: &dyn BackendChannel,
    intent: &BackendIntent,
) -> Result<Outcome, Refusal> {
    let outcome = channel.submit(intent);
    let (refused, unanswered) = refused_or_unanswered(&outcome);
    log::info(
        "intent.submitted",
        fields! {
            "intent" => intent.redacted(),
            "backend" => channel.description(),
            "created" => outcome.as_ref().ok().and_then(|outcome| outcome.created.clone())
                .map(|pane| pane.to_string()).unwrap_or_default(),
            "refused" => refused,
            "unanswered" => unanswered,
        },
    );
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_evening_preserves_unanswered_and_declines_refusals() {
        let daemon = DaemonId::new("local");
        let tab = TabId::new("t1");
        let unanswered = stopped_evening(
            &daemon,
            &tab,
            1,
            2,
            &Refusal::Unanswered { detail: "timed out".to_string(), made: None },
        );
        assert!(
            matches!(unanswered, Refusal::Unanswered { ref detail, made: None } if detail.contains("did not answer about divider 1 of 2")),
            "expected Refusal::Unanswered, got {unanswered:?}"
        );
        let declined =
            stopped_evening(&daemon, &tab, 1, 2, &Refusal::Declined("bad path".to_string()));
        assert!(
            matches!(declined, Refusal::Declined(ref detail) if detail.contains("refused divider 1 of 2")),
            "expected Refusal::Declined, got {declined:?}"
        );
    }
}
