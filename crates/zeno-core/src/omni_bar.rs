//! What the omni bar finds for what somebody typed: panes first, then actions.
//!
//! The owner's rules (Fencil `omni-bar-actions`): every pane in every window is searchable by
//! its callsign, its name, its agent, its directory and what it is doing; actions come after
//! panes; a pane whose callsign holds what was typed ranks above every other match, so typing a
//! callsign always lands on that pane first; and a leading `>` shows actions alone.
//!
//! Pure, so the ranking is the corpus's to pin (`corpus/conformance/omni_bar.json`). The caller
//! decides what the candidates are and in which order they come, and gets back positions into
//! its own lists. A plugin's `ui.pick` is narrowed by the same matching.

use std::cmp::Reverse;

use crate::plugin_prompt::Pick;

/// The most panes a search answers with. A person reads the first few rows, and a search with
/// hundreds of panes behind it should not send them all on every keystroke. Actions are never
/// cut: there are only as many as the menu holds, and `>` alone is how somebody browses them.
pub const MOST_PANES: usize = 50;

/// What the omni bar knows about a pane, in the words it is searched by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneCandidate {
    pub callsign: String,
    pub given_name: String,
    /// What the agent list calls it when nobody named it: its directory and harness.
    pub label: String,
    pub agent: String,
    pub directory: String,
    /// The state word a pane header paints: `working`, `blocked`, `idle`.
    pub state: String,
    /// What its agent says it is working on.
    pub subtitle: String,
    /// Where it is: `Tab 2`, `window-2 · Tab 1`, `hidden`.
    pub place: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionCandidate {
    /// The config file's name for it: `split_right`.
    pub name: String,
    /// What its menu item says: `Split Right`.
    pub title: String,
}

/// One row of an answer, as a position in the list the caller passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Pane(usize),
    Action(usize),
}

/// Ranks the candidates for `query`, best first, with at most [`MOST_PANES`] panes.
///
/// An empty query lists every pane and then every action, in the order given. Ties keep that
/// order too, so the caller's order - this window's tabs before another window's - is the
/// tiebreak.
pub fn rank(query: &str, panes: &[PaneCandidate], actions: &[ActionCandidate]) -> Vec<Hit> {
    let query = query.trim();
    let (query, actions_only) = match query.strip_prefix('>') {
        Some(rest) => (rest.trim(), true),
        None => (query, false),
    };
    let needle = query.to_lowercase();
    let tokens: Vec<&str> = needle.split_whitespace().collect();

    // (tier, score, hit), sorted by tier and then score, stably.
    let mut ranked: Vec<(u8, u32, Hit)> = Vec::new();
    if !actions_only {
        for (index, pane) in panes.iter().enumerate() {
            if let Some((tier, score)) = pane_rank(&needle, &tokens, pane) {
                ranked.push((tier, score, Hit::Pane(index)));
            }
        }
    }
    for (index, action) in actions.iter().enumerate() {
        if let Some(score) = action_score(&tokens, action) {
            ranked.push((ACTION_TIER, score, Hit::Action(index)));
        }
    }
    ranked.sort_by_key(|&(tier, score, _)| (tier, Reverse(score)));
    let mut panes_left = MOST_PANES;
    ranked
        .into_iter()
        .map(|(_, _, hit)| hit)
        .filter(|hit| match hit {
            Hit::Pane(_) if panes_left == 0 => false,
            Hit::Pane(_) => {
                panes_left -= 1;
                true
            }
            Hit::Action(_) => true,
        })
        .collect()
}

/// The options of a pick that are listed for what somebody typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListedOptions {
    /// Positions in the pick's own options, in the order they are listed.
    pub options: Vec<usize>,
    /// Which of `options` to highlight, so that Return picks it.
    pub highlighted: Option<usize>,
}

/// The options of a plugin's `ui.pick` whose label or detail match `query`.
///
/// Options with no section come first, where no other section's heading stands over them. Then
/// each section, in the order the plugin first names it, with its best matches first. Ties keep
/// the plugin's order, and an empty query lists every option.
///
/// The best match in any section is the one highlighted, and an option typed whole is the best
/// whatever longer option also holds those words. With nothing typed it is the option the plugin
/// selected, where only one may be picked, or else the first.
pub fn list_options(query: &str, pick: &Pick) -> ListedOptions {
    let needle = query.trim().to_lowercase();
    let tokens: Vec<&str> = needle.split_whitespace().collect();
    let mut sections = vec![""];
    // (section, match, position)
    let mut ranked: Vec<(usize, (bool, u32), usize)> = Vec::new();
    for (index, option) in pick.options.iter().enumerate() {
        let section =
            sections.iter().position(|named| *named == option.section).unwrap_or_else(|| {
                sections.push(&option.section);
                sections.len() - 1
            });
        let score = if tokens.is_empty() {
            Some(0)
        } else {
            total(&tokens, &[(&option.label, 100), (&option.detail, 50)])
        };
        if let Some(score) = score {
            ranked.push((section, (option.label.to_lowercase() == needle, score), index));
        }
    }
    ranked.sort_by_key(|&(section, matched, _)| (section, Reverse(matched)));
    let highlighted = if tokens.is_empty() {
        let selected = |&(_, _, index): &(usize, (bool, u32), usize)| pick.options[index].selected;
        let chosen = if pick.multiple { None } else { ranked.iter().position(selected) };
        chosen.or((!ranked.is_empty()).then_some(0))
    } else {
        // The first of equals, which `max_by_key` would give the last of.
        (0..ranked.len()).min_by_key(|&row| Reverse(ranked[row].1))
    };
    ListedOptions { options: ranked.into_iter().map(|(_, _, index)| index).collect(), highlighted }
}

/// A pane whose callsign is the query, then one whose callsign starts with it, then one whose
/// callsign holds it anywhere; then every other pane that matches; then actions.
const CALLSIGN_EXACT_TIER: u8 = 0;
const CALLSIGN_PREFIX_TIER: u8 = 1;
const CALLSIGN_INFIX_TIER: u8 = 2;
const PANE_TIER: u8 = 3;
const ACTION_TIER: u8 = 4;

fn pane_rank(needle: &str, tokens: &[&str], pane: &PaneCandidate) -> Option<(u8, u32)> {
    if tokens.is_empty() {
        return Some((PANE_TIER, 0));
    }
    // A callsign is one word, so only a query of one word can be one.
    let callsign = pane.callsign.to_lowercase();
    if tokens.len() == 1 && !callsign.is_empty() {
        if callsign == needle {
            return Some((CALLSIGN_EXACT_TIER, 0));
        }
        if callsign.starts_with(needle) {
            return Some((CALLSIGN_PREFIX_TIER, 0));
        }
        if callsign.contains(needle) {
            return Some((CALLSIGN_INFIX_TIER, 0));
        }
    }
    let last_directory = pane.directory.rsplit('/').find(|part| !part.is_empty()).unwrap_or("");
    // Weights in percent. What somebody calls a pane counts most, then what it runs and where,
    // then what it is doing, then where it sits.
    let fields: [(&str, u32); 9] = [
        (&pane.callsign, 100),
        (&pane.given_name, 100),
        (&pane.label, 80),
        (&pane.agent, 70),
        (last_directory, 70),
        (&pane.state, 60),
        (&pane.subtitle, 50),
        (&pane.directory, 40),
        (&pane.place, 40),
    ];
    total(tokens, &fields).map(|score| (PANE_TIER, score))
}

fn action_score(tokens: &[&str], action: &ActionCandidate) -> Option<u32> {
    if tokens.is_empty() {
        return Some(0);
    }
    let spaced = action.name.replace('_', " ");
    total(tokens, &[(&action.title, 100), (&spaced, 90), (&action.name, 90)])
}

/// The sum over tokens of each token's best weighted match, or `None` when any token matches
/// no field: every word typed has to be somewhere.
fn total(tokens: &[&str], fields: &[(&str, u32)]) -> Option<u32> {
    tokens.iter().try_fold(0, |sum, token| {
        let best = fields
            .iter()
            .filter_map(|&(field, weight)| field_score(token, field).map(|score| score * weight))
            .max()?;
        Some(sum + best / 100)
    })
}

/// How well `needle`, already lowercase, matches one field: the whole field, its start, the
/// start of a word in it, anywhere in it, or its letters in order with gaps.
fn field_score(needle: &str, field: &str) -> Option<u32> {
    if needle.is_empty() || field.is_empty() {
        return None;
    }
    let hay = field.to_lowercase();
    if hay == needle {
        return Some(1000);
    }
    if hay.starts_with(needle) {
        return Some(800);
    }
    let mut found = false;
    for (at, _) in hay.match_indices(needle) {
        found = true;
        if hay[..at].chars().next_back().is_some_and(is_boundary) {
            return Some(600);
        }
    }
    if found {
        return Some(400);
    }
    subsequence_score(needle, &hay)
}

/// The needle's characters in order with gaps between, scored by how many sit at the start of
/// a word and how many follow the one before directly. Always under a contiguous match's 400.
fn subsequence_score(needle: &str, hay: &str) -> Option<u32> {
    let hay: Vec<char> = hay.chars().collect();
    let mut from = 0;
    let mut previous: Option<usize> = None;
    let mut score: u32 = 100;
    for wanted in needle.chars() {
        let at = from + hay[from..].iter().position(|&c| c == wanted)?;
        if at == 0 || is_boundary(hay[at - 1]) {
            score += 15;
        }
        if previous.is_some_and(|before| before + 1 == at) {
            score += 10;
        }
        previous = Some(at);
        from = at + 1;
    }
    Some(score.min(399))
}

fn is_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '/' | '-' | '_' | '.' | '·' | ':')
}
