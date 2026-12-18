//! Giving helpers a new parent on every machine this daemon is linked to, as `zeno pane adopt`
//! does through a window. Each helper's own daemon keeps who its parent is and sees only its own
//! panes, so whether the new parent can be one is checked here first, across all of them.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::making;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto::{self as proto, pane_request};
use zeno_lua::host::{Adoptees, Guards};
use zeno_verbs::{Detail, Ending, Outcome, Reason, UseId};

use super::layout::explanation;
use super::{Carried, Owner, Request, Shared, Verbs, check_guards, refused, uncertain};
use crate::clock;

/// One adoption at a time: two that each passed the checks could otherwise make two panes each
/// other's helper.
static ADOPTING: Mutex<()> = Mutex::new(());

/// How long a machine's answer waits for its pane's new parent to reach this daemon's copy of that
/// machine's panes, which the next adoption is checked against.
const MIRROR_WAIT: Duration = Duration::from_secs(2);
const MIRROR_POLL: Duration = Duration::from_millis(10);

/// An open pane, as far as who is whose helper goes.
struct Row {
    pane: String,
    /// What a person calls it: its name, its callsign, or failing both its id.
    called: String,
    parent: Option<String>,
    /// The linked machine it is on. None is this daemon.
    machine: Option<String>,
}

impl Row {
    fn of(pane: zeno_api::Pane, machine: Option<String>) -> Row {
        let called = [pane.name, pane.callsign]
            .into_iter()
            .flatten()
            .map(|name| name.trim().to_string())
            .find(|name| !name.is_empty())
            .unwrap_or_else(|| pane.pane.clone());
        Row { pane: pane.pane, called, parent: pane.parent, machine }
    }
}

/// Adopts on a thread of its own, since it waits on each machine that holds a helper.
pub(in crate::verbs) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    whom: &Adoptees,
    parent: &str,
    guards: &Guards,
    left_ms: u64,
) -> Carried {
    let deadline = clock::machine_now() + Duration::from_millis(left_ms);
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        let (whom, parent, guards) = (whom.clone(), parent.to_string(), guards.clone());
        move || {
            let ending = adopt(&verbs, &shared, &use_id, &whom, &parent, &guards, deadline)
                .unwrap_or_else(|ending| ending);
            if ending.outcome != Outcome::Done {
                log::info(
                    "verb.refused",
                    fields! {
                        "verb" => "adopt",
                        "parent" => parent,
                        "reason" => ending.reason.map(Reason::as_str).unwrap_or_default(),
                        "why" => explanation(&ending),
                    },
                );
            }
            verbs.ended(use_id, ending);
        }
    };
    match std::thread::Builder::new().name("verb adopt".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            Carried::Ended(refused(Reason::Cannot, format!("no thread to adopt on: {error}")))
        }
    }
}

fn adopt(
    verbs: &Verbs,
    shared: &Shared,
    use_id: &UseId,
    whom: &Adoptees,
    parent: &str,
    guards: &Guards,
    deadline: Instant,
) -> Result<Ending, Ending> {
    let _adopting = poison::lock(&ADOPTING, "adopting");
    let in_time = || {
        if clock::machine_now() < deadline { Ok(()) } else { Err(Ending::gave_up(Reason::Late)) }
    };
    in_time()?;
    verbs.begin(use_id)?;

    let rows = rows(shared);
    let heir = rows.iter().find(|row| row.pane == parent).ok_or_else(|| {
        refused(
            Reason::NoPane,
            format!("no open pane {parent} to be the parent, so nothing was handed over"),
        )
    })?;
    let helpers = adoptees(&rows, whom, heir)?;
    let quick = shared.lock().is_quick_terminal(&heir.pane);
    if quick {
        return Err(refused(Reason::Cannot, "the quick terminal cannot have helpers"));
    }
    check_not_its_own_helper(&rows, &helpers, heir)?;
    let moving: Vec<(&Row, Owner)> = helpers
        .into_iter()
        .filter(|helper| helper.parent.as_ref() != Some(&heir.pane))
        .map(|helper| Ok((helper, owner(shared, helper)?)))
        .collect::<Result<_, Ending>>()?;
    if !guards.expect.is_empty() || !guards.unless.is_empty() {
        let Adoptees::Pane(helper) = whom else {
            return Err(refused(
                Reason::Invalid,
                "a guard is about one helper, so it needs `pane` and not `helpers_of`",
            ));
        };
        check_guards(shared, helper, guards)?;
        in_time()?;
    }

    let mut moved: Vec<&Row> = Vec::new();
    let mut stopped = None;
    for (helper, owner) in moving {
        match hand_over(shared, helper, &owner, heir) {
            Ok(true) => moved.push(helper),
            Ok(false) => {}
            Err(ending) => {
                stopped = Some((helper, ending));
                break;
            }
        }
    }
    let parent_closed = !moved.is_empty() && orphan_if_closed(shared, heir);
    let names = |helpers: &[&Row]| {
        helpers.iter().map(|helper| helper.called.as_str()).collect::<Vec<_>>().join(", ")
    };
    if let Some((helper, ending)) = stopped {
        if moved.is_empty() {
            return Err(ending);
        }
        return Err(uncertain(format!(
            "handed over {}, then stopped at {}: {}",
            names(&moved),
            helper.called,
            explanation(&ending)
        )));
    }
    if parent_closed {
        return Err(uncertain(format!("{} closed as it was given {}", heir.called, names(&moved))));
    }
    let ending = if moved.is_empty() { Ending::done().again() } else { Ending::done() };
    let helpers = moved.into_iter().map(|helper| helper.pane.clone()).collect();
    Ok(ending.with(Detail::Adopted { helpers }))
}

fn rows(shared: &Shared) -> Vec<Row> {
    let here = shared.lock().api_panes();
    let linked = shared.api.linked.pane_records();
    here.into_iter()
        .map(|pane| Row::of(pane, None))
        .chain(linked.into_iter().map(|(pane, machine)| Row::of(pane, Some(machine))))
        .collect()
}

fn adoptees<'a>(rows: &'a [Row], whom: &Adoptees, heir: &Row) -> Result<Vec<&'a Row>, Ending> {
    match whom {
        Adoptees::Pane(helper) => {
            let helper = rows.iter().find(|row| row.pane == *helper).ok_or_else(|| {
                refused(Reason::NoPane, format!("no open pane {helper} to hand over"))
            })?;
            if helper.parent.is_none() {
                return Err(refused(
                    Reason::Cannot,
                    format!("{} is no helper, so it has no parent to change", helper.called),
                ));
            }
            Ok(vec![helper])
        }
        Adoptees::HelpersOf(old) => {
            let helpers: Vec<&Row> = rows
                .iter()
                .filter(|row| row.parent.as_ref() == Some(old) && row.pane != heir.pane)
                .collect();
            if helpers.is_empty() {
                return Err(refused(
                    Reason::Cannot,
                    format!("no open pane is a helper of {old} other than {}", heir.called),
                ));
            }
            Ok(helpers)
        }
    }
}

/// Refuses a new parent that is one of the helpers, or a helper of one at any depth.
fn check_not_its_own_helper(rows: &[Row], helpers: &[&Row], heir: &Row) -> Result<(), Ending> {
    let mut at = Some(heir);
    // No more steps than there are panes, so a cycle already in the records ends.
    for _ in 0..rows.len() {
        let Some(row) = at else { break };
        if let Some(helper) = helpers.iter().find(|helper| helper.pane == row.pane) {
            let called = &helper.called;
            let why = if helper.pane == heir.pane {
                format!("{called} cannot be its own helper")
            } else {
                format!("{} is a helper of {called}, so {called} cannot be its helper", heir.called)
            };
            return Err(refused(Reason::Cannot, why));
        }
        at = row.parent.as_ref().and_then(|parent| rows.iter().find(|row| row.pane == *parent));
    }
    Ok(())
}

/// The daemon holding `helper`, when it can be asked to change the helper's parent.
fn owner(shared: &Shared, helper: &Row) -> Result<Owner, Ending> {
    let Some(machine) = &helper.machine else {
        return Ok(Owner { id: DaemonId::new(shared.api.source().daemon), link: None });
    };
    let owner = Owner::remote(shared, DaemonId::new(machine))?;
    if owner.link.as_ref().is_some_and(|link| link.speaks.minor < proto::version::TAB_PART_ADOPTS) {
        return Err(refused(
            Reason::PeerTooOld,
            format!("{machine} is too old to change a helper's parent for another machine"),
        ));
    }
    Ok(owner)
}

/// Has the daemon holding `helper` make it `heir`'s helper. False when it was already.
fn hand_over(shared: &Shared, helper: &Row, owner: &Owner, heir: &Row) -> Result<bool, Ending> {
    let label = proto::Label {
        text: Some(making::helpers_tab(&heir.called)),
        generation: making::HELPERS_TAB_GENERATION,
    };
    let ask = Request::Adopt(pane_request::Adopt {
        pane: helper.pane.clone(),
        parent: heir.pane.clone(),
        tab: Minter::new(Mint::Drawn).tab().to_string(),
        label: Some(label),
    });
    let answer = owner.ask(shared, ask, None).map_err(|ending| {
        // The part a machine could not find is the helper, not a tab.
        if ending.reason == Some(Reason::NoTab) {
            refused(Reason::NoPane, explanation(&ending))
        } else {
            ending
        }
    })?;
    let moved = answer.outcome() == proto::Outcome::Done;
    if moved && helper.machine.is_some() {
        until_mirrored(shared, &helper.pane, &heir.pane);
    }
    Ok(moved)
}

fn until_mirrored(shared: &Shared, helper: &str, parent: &str) {
    let give_up = clock::machine_now() + MIRROR_WAIT;
    while clock::machine_now() < give_up {
        match shared.api.linked.pane(helper) {
            Some((pane, _)) if pane.parent.as_deref() != Some(parent) => {}
            _ => return,
        }
        std::thread::sleep(MIRROR_POLL);
    }
}

/// Whether `heir` closed on another machine since it was checked. What told this daemon of that
/// close found no helper of `heir` here, so its new helpers here are told again.
fn orphan_if_closed(shared: &Shared, heir: &Row) -> bool {
    let Some(machine) = &heir.machine else { return !shared.lock().runs(&heir.pane) };
    let linked = &shared.api.linked;
    if linked.holding(&heir.pane).is_some() || linked.named(machine).is_none() {
        return false;
    }
    let closed = pane_request::MakerClosed {
        parent: heir.pane.clone(),
        called: Some(heir.called.clone()),
        number: None,
        at_ms: None,
    };
    shared.lock().parent_closed(&closed, None, clock::now_ms());
    true
}
