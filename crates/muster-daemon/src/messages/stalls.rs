//! Live explanations of unread messages for `muster msg who`.

use std::collections::BTreeMap;
use std::fmt::Write;

use muster_msg::{Activity, Holding, PaneClosed, Presence, Ringable};

use super::Messages;
use super::doorbell::Held;
use super::holding::Waking;
use super::presence::Panes;
use super::prompt::Unseen;

pub(super) struct Member {
    pub(super) holding: Holding,
    activity: Option<Activity>,
    covered_by: Option<String>,
    doorbell: Ringable,
    waking: bool,
    rung: bool,
    unsent: bool,
    held: Option<Held>,
    size: Option<(u16, u16)>,
    zoomed_on: Option<String>,
    zoomed_more: u32,
    stopped: Option<(String, u32)>,
}

/// Every member a message waits on, leaving out one that waits only on whoever closed its pane.
pub(super) fn holding_members(messages: &Messages, panes: &Panes) -> Vec<Holding> {
    let mut held = messages.service.holding();
    held.retain(|holding| !closed_by_who_waits(messages, panes, holding));
    held
}

/// Every member a message waits on, as this daemon sees it now.
pub(crate) fn members(messages: &Messages, panes: &Panes) -> Vec<Member> {
    holding_members(messages, panes)
        .into_iter()
        .map(|holding| {
            let seen = panes.get(&holding.pane);
            let Waking { pending, rung, unsent, held } = Waking::of(messages, &holding);
            let (zoomed_on, zoomed_more) = panes.zoomed_on(&holding.pane);
            Member {
                activity: seen.and_then(|seen| seen.activity),
                covered_by: seen.and_then(|seen| seen.covered_by.clone()),
                doorbell: panes.doorbell(&holding.pane),
                stopped: seen.and_then(|seen| seen.stopped.clone()),
                waking: pending,
                rung,
                unsent,
                held,
                size: seen.map(|seen| {
                    let grid = seen.io.grid();
                    (grid.cols, grid.rows)
                }),
                zoomed_on: zoomed_on.map(str::to_string),
                zoomed_more,
                holding,
            }
        })
        .collect()
}

/// Whether `holding` waits only on messages from the agent that closed its pane by request, or
/// for a helper closed with no agent saying so, from its parent: whoever closed it did so on
/// purpose, as an agent does a reviewer it has thanked, and nothing is stalled. Anybody else's
/// message to it still holds them up, since they did not close it.
fn closed_by_who_waits(messages: &Messages, panes: &Panes, holding: &Holding) -> bool {
    if panes.exists(&holding.pane) {
        return false;
    }
    let Some(closed) = closed_record(messages, holding) else { return false };
    !holding.authors.is_empty() && holding.authors.iter().all(|author| closed.by.contains(author))
}

fn closed_record<'a>(messages: &'a Messages, holding: &Holding) -> Option<&'a PaneClosed> {
    messages.service.participant(&holding.name)?.pane_closed()
}

/// What each pane and each participant named after one is called, by id, to say `members` by.
pub(crate) fn called(
    messages: &mut Messages,
    panes: &Panes,
    members: &[Member],
) -> BTreeMap<String, String> {
    let mut called = messages.service.called(panes);
    for member in members {
        for pane in std::iter::once(&member.holding.pane).chain(&member.zoomed_on) {
            if let Some(name) = panes.name_of(pane) {
                called.insert(pane.clone(), name);
            }
        }
    }
    called
}

pub(super) fn activity_word(activity: Activity) -> &'static str {
    match activity {
        Activity::Working => "working",
        Activity::Blocked => "blocked",
        Activity::Idle => "idle",
        Activity::Waiting => "waiting",
        Activity::Stuck => "stuck",
    }
}

fn shown(called: &BTreeMap<String, String>, id: &str) -> String {
    match called.get(id) {
        Some(name) if name != id => format!("{name} ({id})"),
        _ => id.to_string(),
    }
}

/// Why an agent at a dialog has not moved, naming what covers its prompt when that is known.
pub(super) fn at_a_dialog(covered_by: Option<&str>) -> String {
    covered_by.map_or_else(
        || "it is at a dialog, waiting for somebody to answer it".to_string(),
        |covered_by| format!("{covered_by} covers its prompt, waiting for somebody to answer it"),
    )
}

/// Why an agent whose program stopped reading its input has not moved, as both this watch and a
/// helper's notice to its parent say it.
fn stopped_reading(program: &str, bytes: u32) -> String {
    format!(
        "its program, {program}, has stopped reading its input and left {bytes} bytes unread, so \
         nothing reaches it until somebody interrupts it"
    )
}

/// Why a member has not read what waits on it, as far as this daemon can see.
fn why(member: &Member, called: &BTreeMap<String, String>) -> String {
    if let Some((program, bytes)) = &member.stopped {
        // Named by the command, since whoever is told is usually an agent that can run it. By
        // its name, which `--pane` takes as it takes the id.
        let pane = called.get(&member.holding.pane).unwrap_or(&member.holding.pane);
        return format!(
            "{}; `muster pane restart --pane {pane}` ends it and resumes its session",
            stopped_reading(program, *bytes)
        );
    }
    match member.activity {
        None => "no agent is in its pane any more".to_string(),
        Some(Activity::Blocked) => at_a_dialog(member.covered_by.as_deref()),
        _ if member.doorbell != Ringable::Rings => {
            "its agent's prompt cannot be read, so it is never rung; it sees the message when it \
             next reads"
                .to_string()
        }
        _ if member.waking => held(member, called),
        _ if member.holding.woken => {
            "it was rung, and has neither read it nor gone to work".to_string()
        }
        _ => "it was rung again, and still has not read it".to_string(),
    }
}

/// Why a member has not read what waits on it, as `muster msg who` says it at any moment: the
/// stall notice's words, and what that notice never meets, since it tells nobody about a member
/// at work and assumes a member at rest has been woken again.
pub(crate) fn unread_why(member: &Member, called: &BTreeMap<String, String>) -> String {
    let rings = member.stopped.is_none() && member.doorbell == Ringable::Rings;
    match member.activity {
        Some(Activity::Working) if rings && member.unsent => {
            format!("it is at work, and {}", unsent(member, called))
        }
        Some(Activity::Working) if rings && member.waking => {
            "it is at work, and the post waits for it to be idle; one with --now reaches it at work"
                .to_string()
        }
        Some(Activity::Working) if rings => "it was rung, and is at work".to_string(),
        Some(Activity::Idle | Activity::Waiting)
            if rings && !member.waking && !member.holding.woken =>
        {
            "no wake for it is on its way; the next post rings it".to_string()
        }
        _ => why(member, called),
    }
}

/// That the wake for a member at work sits unsent in its prompt, as a clause, with the command
/// that sends it: Muster cannot see what swallowed its Returns, and whoever is told can press one.
fn unsent(member: &Member, called: &BTreeMap<String, String>) -> String {
    let pane = called.get(&member.holding.pane).unwrap_or(&member.holding.pane);
    format!(
        "Muster's notice of the post is typed into its prompt but has not been sent: the Returns \
         pressed for it were not taken. `muster pane send --pane {pane} --key Enter --confirm` \
         sends it"
    )
}

/// The most rows a pane can have and be too short for its agent's prompt. A prompt missing from a
/// taller one is missing for another reason.
const TOO_SHORT_ROWS: u16 = 20;

/// What holds a wake for a member, by what the doorbell last found in its pane.
fn held(member: &Member, called: &BTreeMap<String, String>) -> String {
    let mut said = match (&member.held, member.size) {
        (Some(Held::Unseen(Unseen::NoPrompt, _)), Some((cols, rows))) if rows <= TOO_SHORT_ROWS => {
            format!(
                "a wake for it is held because its prompt is not on its screen, which is \
                 {cols}x{rows} and may be too short to show it"
            )
        }
        (Some(held), _) => format!("a wake for it is held because {}", held.why()),
        (None, _) if member.rung => {
            "a wake for it is typed into its prompt and not yet taken".to_string()
        }
        (None, _) => "a wake for it is waiting to be rung".to_string(),
    };
    if let Some(zoomed) = &member.zoomed_on {
        let _ = write!(said, "; its tab is zoomed on {}", shown(called, zoomed));
        if member.zoomed_more > 0 {
            let _ = write!(said, " and {} more", member.zoomed_more);
        }
        said.push_str(", which hides it");
    }
    said
}

#[cfg(test)]
mod tests {
    use super::super::prompt::Judged;
    use super::*;

    #[test]
    fn a_missing_prompt_is_blamed_on_the_panes_size_only_when_it_is_short() {
        let said = |rows| {
            let member = Member {
                holding: Holding {
                    name: "otter".to_string(),
                    pane: "p1".to_string(),
                    group: "g1".to_string(),
                    first: 1,
                    first_at_ms: 0,
                    authors: Vec::new(),
                    woken: false,
                },
                activity: Some(Activity::Idle),
                covered_by: None,
                doorbell: Ringable::Rings,
                waking: true,
                rung: false,
                unsent: false,
                held: Some(Held::Unseen(Unseen::NoPrompt, Judged::default())),
                size: Some((311, rows)),
                zoomed_on: None,
                zoomed_more: 0,
                stopped: None,
            };
            held(&member, &BTreeMap::new())
        };
        let missing = "a wake for it is held because its prompt is not on its screen";
        assert_eq!(said(64), missing);
        assert_eq!(said(8), format!("{missing}, which is 311x8 and may be too short to show it"));
    }
}
