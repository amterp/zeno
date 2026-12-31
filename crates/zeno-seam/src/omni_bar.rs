//! Answers the omni bar: every pane this Zeno holds, in every window and hidden, ranked with
//! the actions the shell handed over (`zeno_core::omni_bar`).

use std::collections::{BTreeMap, BTreeSet};

use zeno_core::composition::DaemonId;
use zeno_core::input::Action;
use zeno_core::omni_bar::{self, ActionCandidate, Hit, PaneCandidate};
use zeno_core::plugin_prompt::{Pick, PickOption};
use zeno_core::{AgentState, PaneKey, RosterPane};

use crate::proto::{self, Response, omni_bar_item, response};
use crate::session::{self, WindowId};

/// Every pane to search, each with where it is: this window's tabs in the order it walks them,
/// the panes floating over it, then every other window's, then the hidden ones. The order ties
/// keep, so the window in front wins a tie.
fn listed(now: &session::WindowNow) -> Vec<(&RosterPane, String)> {
    let mut listed: Vec<(&RosterPane, String)> = Vec::new();
    for tab in &now.roster.tabs {
        for pane in &tab.panes {
            listed.push((pane, tab.label.clone()));
        }
    }
    for pane in &now.roster.window_floating {
        listed.push((pane, "floating over the window".to_owned()));
    }
    for other in &now.others {
        for tab in &other.roster.tabs {
            for pane in &tab.panes {
                listed.push((pane, format!("{} · {}", other.name, tab.label)));
            }
        }
    }
    // This window's hidden list is every window's: a hidden tab belongs to its daemon rather than
    // to any window, and every window is attached to every daemon Zeno follows.
    for tab in &now.roster.hidden {
        for pane in &tab.panes {
            listed.push((pane, "hidden".to_owned()));
        }
    }
    listed
}

pub(crate) fn search(window: WindowId, search: &proto::SearchOmniBar) -> Response {
    let now = session::window(window, false);
    let states: BTreeMap<&PaneKey, AgentState> =
        now.agents.iter().map(|agent| (&agent.pane, agent.state)).collect();

    let mut seen = BTreeSet::new();
    let mut panes: Vec<(&RosterPane, String)> = Vec::new();
    for (pane, place) in listed(&now) {
        if seen.insert(&pane.key) {
            panes.push((pane, place));
        }
    }

    let candidates: Vec<PaneCandidate> = panes
        .iter()
        .map(|(pane, place)| PaneCandidate {
            callsign: pane.callsign.clone().unwrap_or_default(),
            given_name: pane.given_name.clone().unwrap_or_default(),
            label: pane.label.clone(),
            agent: pane.agent.clone().unwrap_or_default(),
            directory: pane.directory.clone(),
            state: state_word(pane, states.get(&pane.key).copied()),
            subtitle: pane.subtitle.clone().unwrap_or_default(),
            place: place.clone(),
        })
        .collect();
    // Only what the bar offers, so a shell that sent every action still gets none of the ones
    // that mean nothing from here, and none the core does not know.
    let mut actions: Vec<ActionCandidate> = search
        .actions
        .iter()
        .filter_map(|action| {
            if let Some((split, daemon)) = action.name.split_once('@') {
                let offered = now.daemons.len() > 1
                    && matches!(
                        Action::parse_catalog(split),
                        Some(Action::SplitRight | Action::SplitDown)
                    )
                    && now.daemons.iter().any(|machine| machine.daemon.as_str() == daemon);
                return offered.then(|| ActionCandidate {
                    name: action.name.clone(),
                    title: action.title.clone(),
                });
            }
            let parsed =
                Action::parse_catalog(&action.name).or_else(|| Action::parse(&action.name))?;
            parsed
                .in_omni_bar()
                .then(|| ActionCandidate { name: parsed.catalog_id(), title: action.title.clone() })
        })
        .collect();

    let homes: BTreeMap<&DaemonId, &str> = now
        .roster
        .machines
        .iter()
        .filter_map(|machine| Some((&machine.id, machine.home.as_deref()?)))
        .collect();
    let built_in = actions.len();
    let plugin_actions = session::plugin_actions(window, search.has_selection);
    actions.extend(
        plugin_actions
            .iter()
            .map(|action| ActionCandidate { name: action.id.clone(), title: action.title.clone() }),
    );

    let items = omni_bar::rank(&search.query, &candidates, &actions)
        .into_iter()
        .map(|hit| proto::OmniBarItem {
            item: Some(match hit {
                Hit::Pane(index) => {
                    let (pane, place) = &panes[index];
                    let candidate = &candidates[index];
                    omni_bar_item::Item::Pane(proto::OmniBarPane {
                        daemon_id: pane.key.daemon.to_string(),
                        pane_id: pane.key.pane.to_string(),
                        callsign: candidate.callsign.clone(),
                        title: pane.beside_callsign.clone(),
                        place: place.clone(),
                        state: candidate.state.clone(),
                        subtitle: candidate.subtitle.clone(),
                        agent: candidate.agent.clone(),
                        directory: candidate.directory.clone(),
                        home: homes.get(&pane.key.daemon).copied().unwrap_or_default().to_owned(),
                    })
                }
                Hit::Action(index) if index < built_in => {
                    omni_bar_item::Item::Action(actions[index].name.clone())
                }
                Hit::Action(index) => {
                    omni_bar_item::Item::PluginAction(plugin_actions[index - built_in].clone())
                }
            }),
        })
        .collect();
    Response { payload: Some(response::Payload::OmniBarResults(proto::OmniBarResults { items })) }
}

/// The options of a plugin's `ui.pick` that match what the person typed.
pub(crate) fn search_plugin_prompt(search: proto::SearchPluginPrompt) -> Response {
    let listed = omni_bar::list_options(&search.query, &pick_of(search.pick.unwrap_or_default()));
    let position = |index: usize| u32::try_from(index).ok();
    Response {
        payload: Some(response::Payload::PluginPromptMatches(proto::PluginPromptMatches {
            options: listed.options.into_iter().filter_map(position).collect(),
            highlighted: listed.highlighted.and_then(position),
        })),
    }
}

pub(crate) fn pick_message(pick: Pick) -> proto::PluginPick {
    let options = pick
        .options
        .into_iter()
        .map(|option| proto::PluginPickOption {
            id: option.id,
            label: option.label,
            detail: option.detail,
            section: option.section,
            selected: option.selected,
        })
        .collect();
    proto::PluginPick { options, multiple: pick.multiple }
}

fn pick_of(pick: proto::PluginPick) -> Pick {
    let options = pick
        .options
        .into_iter()
        .map(|option| PickOption {
            id: option.id,
            label: option.label,
            detail: option.detail,
            section: option.section,
            selected: option.selected,
        })
        .collect();
    Pick { options, multiple: pick.multiple }
}

/// The word a pane header paints. A pane no daemon has described yet reads `unknown`, as it
/// does in `zeno window`. A canvas has no agent and so no state, and says none.
fn state_word(pane: &RosterPane, state: Option<AgentState>) -> String {
    use zeno_core::mirror::backend::PaneKind;
    match pane.kind {
        PaneKind::Rows | PaneKind::Canvas(_) | PaneKind::Conversation(_) => return String::new(),
        PaneKind::Unknown => return "unknown".to_string(),
        PaneKind::Terminal => {}
    }
    state.unwrap_or(AgentState::Unknown).as_str().to_owned()
}
