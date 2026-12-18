//! Composition, written down and read back.
//!
//! The one thing Zeno owns that nobody else can answer. A daemon knows its own panes and
//! will hand them back after a reboot; what it has never been told is which of its tabs this
//! window was showing, in what order, at what widths. So that is what gets written, and
//! nothing else - a few hundred bytes of arrangement, no pane trees and no scrollback.
//!
//! Intent rather than observation, which is the line the whole file sits on
//! (`architecture.md`, durability). A region records the tab somebody chose to look at and
//! the width they dragged it to; it does not record what was in that tab, because that is the
//! daemon's to say and it will have moved on. The same rule decides what a daemon entry
//! holds: the endpoint as it was asked for - which does include a socket path when somebody
//! named one, because naming one is the asking - and never the path this run resolved it to.
//!
//! What comes back is therefore a wish that gets checked. A tab the daemon no longer holds is
//! dropped rather than rendered empty, and a window whose regions all fail that check opens
//! the way a first launch does.

use std::collections::{BTreeMap, BTreeSet};

use crate::composition::presentation::{FontSizes, Frame, Presentation};
use crate::composition::record::{Composition, Daemon, DaemonId, Endpoint, PaneKey};
use crate::conversation::Answering;
use crate::diagnostics::log;
use crate::fields;
use crate::mirror::backend::{PaneId, TabId};

/// One machine's half of a tab, as much of it as outlives the process.
///
/// No `RegionId`: ids are handed out per run and never reused, so writing one down would name
/// a region that is about to be a different region. Order in the list is the arrangement, and
/// is the only identity a saved region needs.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedRegion {
    pub daemon: DaemonId,
    /// Its share of the tab's width, for a tab the window arranges by region weights. `None` for
    /// a tab its daemons keep as one tree (MIP-8, Fencil:
    /// spanning-tab-replicated-tree-with-foreign-leaves), whose widths are in that tree.
    pub weight: Option<f32>,
    /// The pane this region's keyboard was on. A wish like the rest: the pane may be gone,
    /// and a region restored without it simply starts wherever the tab's tree begins.
    pub pane: Option<PaneId>,
    /// Whether this was the region the keyboard was in while its tab was on screen.
    ///
    /// Per region rather than an index into the tab's list, because the list is filtered on the
    /// way back in - a machine that has gone takes its region with it - and an index into a
    /// filtered list points at whatever moved up. At most one region of a tab carries it.
    pub keyboard: bool,
}

/// One Zeno tab, as much of it as outlives the process.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedTab {
    pub id: TabId,
    /// One per machine holding panes in it, in the order they are laid out.
    pub regions: Vec<SavedRegion>,
}

/// A window's arrangement, as it survives a restart.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Saved {
    /// The daemons that were attached, as they were asked for.
    ///
    /// Written so that a window reopens onto the same machines without the config file having
    /// to be the only memory of them - a daemon attached by a CLI or by an agent is one
    /// nothing else wrote down.
    pub daemons: Vec<Daemon>,
    /// The tabs this window held, in the order they are walked.
    pub tabs: Vec<SavedTab>,
    /// Which of them was on screen.
    pub showing: Option<TabId>,
    /// The window's own chrome, which needs no checking against a daemon.
    ///
    /// The only part of this file no daemon has an opinion about: nobody else knows whether a
    /// list was open. The frame is checked all the same, but against the screens the machine
    /// has rather than against a session (`Frame::fitted`).
    pub presentation: Presentation,

    /// How big each pane's text was, for the panes somebody had sized.
    ///
    /// Beside the chrome rather than inside it, because it is not one answer about the window.
    /// Restored without checking, unlike a region: an entry for a pane that is gone costs a
    /// forgotten row and nothing on screen, where a region for a tab that is gone is a region
    /// rendering nothing. The pruning happens while the window runs, where a daemon that is
    /// actually answering can say which panes it still holds.
    pub font_sizes: FontSizes,

    /// The panes this window took out of a tab with Remove from Tab while their machine was
    /// unreachable, by tab, until that machine answers and they are moved into a tab of their own
    /// (MIP-8, section 7; Fencil: spanning-tab-departed-machine). Kept here because a machine with
    /// other panes left in the tab cannot be
    /// told a removed pane from one it made while apart from the copies alone.
    pub removed: Vec<(TabId, PaneId)>,

    /// Tab parts taken out of the config that have yet to return in their own tabs.
    pub departed_parts: Vec<(TabId, DaemonId)>,
}

/// A message box's draft for one group, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDraft {
    pub pane: PaneKey,
    pub daemon: DaemonId,
    pub group: String,
    pub text: String,
    pub to: Vec<String>,
    pub against_delivery: bool,
    /// The answer picked from a question, whole: the question's number and the answer's words.
    pub picked: Option<Answering>,
}

/// What survives a check against what the daemons actually hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Restorable {
    pub tabs: Vec<SavedTab>,
    pub showing: Option<TabId>,
}

impl Saved {
    /// Takes down what a composition is showing, and what the window is showing of itself.
    pub fn of(
        composition: &Composition,
        presentation: Presentation,
        font_sizes: &FontSizes,
    ) -> Saved {
        Saved {
            presentation,
            font_sizes: font_sizes.clone(),
            removed: Vec::new(),
            departed_parts: Vec::new(),
            daemons: composition.daemons().cloned().collect(),
            showing: composition.showing().cloned(),
            tabs: composition
                .tabs()
                .map(|tab| {
                    let keyboard = tab.focused_region().map(|region| region.id);
                    SavedTab {
                        id: tab.id.clone(),
                        regions: tab
                            .regions()
                            .map(|region| SavedRegion {
                                daemon: region.daemon.clone(),
                                weight: Some(region.weight),
                                pane: region.pane.clone(),
                                keyboard: keyboard == Some(region.id),
                            })
                            .collect(),
                    }
                })
                .collect(),
        }
    }

    /// This arrangement without the widths of the tabs `kept` says their daemons keep as one tree:
    /// the tree holds them, and a weight written beside it would be a second answer that went
    /// stale with the first drag.
    #[must_use]
    pub fn forgetting_weights(mut self, kept: impl Fn(&TabId) -> bool) -> Saved {
        for tab in self.tabs.iter_mut().filter(|tab| kept(&tab.id)) {
            for region in &mut tab.regions {
                region.weight = None;
            }
        }
        self
    }

    /// This arrangement, with what `left` had on the daemons in `awaiting` put back where `left`
    /// had it.
    ///
    /// `awaiting` is the daemons a window has not heard from yet. A window writes its arrangement
    /// as soon as it opens, and a devenv still on its way has nothing in it to write, so without
    /// this the first save after a slow launch erases that devenv's part of the arrangement.
    ///
    /// A tab goes back after the nearest tab that came before it and is here, which keeps it
    /// between the tabs it sat between and leaves a tab made since where it was made. A region
    /// goes back into a tab still here on the side it was on, and never with the keyboard when
    /// the tab's other half has it, since somebody may be typing there by now.
    #[must_use]
    pub fn keeping(mut self, left: &Saved, awaiting: &BTreeSet<DaemonId>) -> Saved {
        if awaiting.is_empty() {
            return self;
        }
        let late_only =
            |tab: &SavedTab| tab.regions.iter().all(|region| awaiting.contains(&region.daemon));
        // Tabs only late daemons hold sit wherever a reconcile opened them until each is moved,
        // so none of them is a neighbour to place another by until it has been.
        let mut unplaced: BTreeSet<TabId> = self
            .tabs
            .iter()
            .filter(|held| late_only(held))
            .filter(|held| left.tabs.iter().any(|tab| tab.id == held.id))
            .map(|held| held.id.clone())
            .collect();
        for (at, tab) in left.tabs.iter().enumerate() {
            let late: Vec<&SavedRegion> =
                tab.regions.iter().filter(|region| awaiting.contains(&region.daemon)).collect();
            if late.is_empty() {
                continue;
            }
            let position = self.tabs.iter().position(|held| held.id == tab.id);
            // A tab only late daemons hold, open because they have now answered, is moved to its
            // place as a whole: it opened at the end, where a reconcile puts a new tab.
            if let Some(index) = position
                && late_only(&self.tabs[index])
            {
                let mut moved = self.tabs.remove(index);
                moved.regions.sort_by_key(|region| side_of(tab, &region.daemon));
                unplaced.remove(&tab.id);
                let place = self.place_of(left, at, &unplaced);
                self.tabs.insert(place, moved);
            } else if let Some(index) = position {
                let here = &mut self.tabs[index];
                let keyboard = here.regions.iter().any(|region| region.keyboard);
                for region in late {
                    if here.regions.iter().all(|held| held.daemon != region.daemon) {
                        here.regions.push(SavedRegion {
                            keyboard: region.keyboard && !keyboard,
                            ..region.clone()
                        });
                    }
                }
                here.regions.sort_by_key(|region| side_of(tab, &region.daemon));
            } else {
                let place = self.place_of(left, at, &unplaced);
                self.tabs.insert(
                    place,
                    SavedTab { id: tab.id.clone(), regions: late.into_iter().cloned().collect() },
                );
            }
        }
        for daemon in &left.daemons {
            if awaiting.contains(&daemon.id) && self.daemons.iter().all(|held| held.id != daemon.id)
            {
                self.daemons.push(daemon.clone());
            }
        }
        if self.showing.is_none() {
            self.showing = left
                .showing
                .clone()
                .filter(|showing| self.tabs.iter().any(|tab| &tab.id == showing));
        }
        self
    }

    /// Where the tab `left` had at `at` goes among these: after the nearest tab before it in
    /// `left` that is here, or else before the nearest one after it, or else at the end. A tab in
    /// `unplaced` is here only where a reconcile opened it, so it is passed over.
    fn place_of(&self, left: &Saved, at: usize, unplaced: &BTreeSet<TabId>) -> usize {
        let here = |id: &TabId| {
            if unplaced.contains(id) {
                return None;
            }
            self.tabs.iter().position(|tab| &tab.id == id)
        };
        if let Some(before) = left.tabs[..at].iter().rev().find_map(|tab| here(&tab.id)) {
            return before + 1;
        }
        left.tabs[at + 1..].iter().find_map(|tab| here(&tab.id)).unwrap_or(self.tabs.len())
    }

    /// The tabs worth reopening, given what each daemon turns out to hold.
    ///
    /// A machine that no longer holds its half of a tab loses that region rather than leaving
    /// an empty one on screen: a region showing a tab nobody has is indistinguishable from a
    /// daemon that has not finished describing itself, and one of those is worth waiting for. A
    /// tab that loses every region goes with them, and a tab that loses one of two opens showing
    /// the machine still there, which is what a tab whose devenv is unreachable has to do.
    ///
    /// Order is kept, because order is the arrangement. The tab that was on screen falls back to
    /// the first survivor - a window that opens showing nothing while it holds tabs is a window
    /// that ignores the first thing typed into it.
    pub fn restorable(&self, holds: impl Fn(&DaemonId, &TabId) -> bool) -> Restorable {
        let tabs: Vec<SavedTab> = self
            .tabs
            .iter()
            .map(|tab| SavedTab {
                id: tab.id.clone(),
                regions: tab
                    .regions
                    .iter()
                    .filter(|region| holds(&region.daemon, &tab.id))
                    .cloned()
                    .collect(),
            })
            .filter(|tab| !tab.regions.is_empty())
            .collect();
        let showing = self
            .showing
            .clone()
            .filter(|showing| tabs.iter().any(|tab| &tab.id == showing))
            .or_else(|| tabs.first().map(|tab| tab.id.clone()));
        Restorable { tabs, showing }
    }
}

/// Where a daemon's region sits in a saved tab, for sorting a tab's regions into that order. A
/// daemon the tab did not have sorts after every one it did.
pub(crate) fn side_of(tab: &SavedTab, daemon: &DaemonId) -> usize {
    tab.regions.iter().position(|region| &region.daemon == daemon).unwrap_or(usize::MAX)
}

/// The version this format is on.
///
/// Written so that a later one can read this and say what it is looking at. A file whose
/// version is not this one is ignored rather than guessed at: the cost of ignoring it is a
/// window that opens the way a first launch does, and the cost of guessing is a window that
/// opens wrong.
///
/// **2 because `region.tab` changed meaning.** A version 1 file holds herdr's tab id,
/// which no longer resolves now that Zeno mints its own (`crate::names`). Left at 1 the file
/// still parses and every region silently fails its check, so the arrangement vanishes with
/// nothing said; refused by version, the log names what it found and why the window opened
/// fresh. One lost arrangement either way - this is the one that explains itself.
///
/// **3 because a region stopped naming a workspace.** A version 2 file carries one and nothing
/// reads it any more: a workspace was herdr's unit for a whole project, and a tab already
/// says which one it is in (MIP-2). A version 2 file would parse and restore correctly with the
/// key ignored, so this bump buys less than the last one - what it buys is that the file on
/// disk and the format this reads never differ silently, which is the property a version is for.
///
/// **5 because the tabs it names moved to another daemon.** Versions 3 and 4 were written by a
/// Zeno running its panes on herdr, and name tabs and panes herdr held. zeno-daemon holds
/// none of them - herdr's sessions are not carried across - so read as they stand every region
/// would fail its check, which is the silent loss version 2 existed to prevent. Such a file is
/// read for what no daemon has an opinion on instead (`from_herdr`), and the log says what was
/// left behind.
const VERSION: i64 = 5;

/// The versions a Zeno running on herdr wrote.
const ON_HERDR: [i64; 2] = [3, 4];

/// The arrangement as the text that gets written to disk.
///
/// TOML because the config file is TOML and one format is one thing to learn - and because
/// this is a file somebody will open when a window comes back wrong, which rules out anything
/// they would have to decode first.
pub fn to_toml(saved: &Saved) -> String {
    let mut root = toml::Table::new();
    root.insert("version".to_string(), toml::Value::Integer(VERSION));

    let daemons: Vec<toml::Value> = saved.daemons.iter().map(daemon_table).collect();
    if !daemons.is_empty() {
        root.insert("daemon".to_string(), toml::Value::Array(daemons));
    }

    // Flat, with each row naming its tab, rather than nested under `[[tab]]`. The tabs are the
    // order their rows first appear in, so nothing has to be stated twice - and a person opening
    // this file to find out why a window came back wrong reads a list of rows rather than a
    // nesting TOML spells awkwardly.
    let regions: Vec<toml::Value> = saved
        .tabs
        .iter()
        .flat_map(|tab| tab.regions.iter().map(move |region| region_table(&tab.id, region)))
        .collect();
    if !regions.is_empty() {
        root.insert("region".to_string(), toml::Value::Array(regions));
    }

    // Only the panes somebody has sized, unlike the `[window]` keys below. Those are a fixed
    // set worth stating at their default so a reader learns they exist; this is a list of
    // exceptions, and a row per pane saying "the configured size" would be a table that grows
    // with the window and says nothing.
    let panes: Vec<toml::Value> = saved.font_sizes.entries().map(pane_table).collect();
    if !panes.is_empty() {
        root.insert("pane".to_string(), toml::Value::Array(panes));
    }
    if let Some(showing) = &saved.showing {
        root.insert("showing".to_string(), toml::Value::String(showing.to_string()));
    }
    let removed: Vec<toml::Value> = saved
        .removed
        .iter()
        .map(|(tab, pane)| {
            let mut table = toml::Table::new();
            table.insert("tab".to_string(), toml::Value::String(tab.to_string()));
            table.insert("pane".to_string(), toml::Value::String(pane.to_string()));
            toml::Value::Table(table)
        })
        .collect();
    if !removed.is_empty() {
        root.insert("removed".to_string(), toml::Value::Array(removed));
    }
    let departed_parts: Vec<toml::Value> = saved
        .departed_parts
        .iter()
        .map(|(tab, daemon)| {
            let mut table = toml::Table::new();
            table.insert("tab".to_string(), toml::Value::String(tab.to_string()));
            table.insert("daemon".to_string(), toml::Value::String(daemon.to_string()));
            toml::Value::Table(table)
        })
        .collect();
    if !departed_parts.is_empty() {
        root.insert("departed_part".to_string(), toml::Value::Array(departed_parts));
    }

    // Written even when it matches the default, unlike the keys above that are absent when
    // they have nothing to say. This is a file somebody opens to find out what a window is
    // remembering about them, and a setting that only appears once you have changed it is one
    // they have to already know about to look for.
    let mut window = toml::Table::new();
    window.insert("sidebar".to_string(), toml::Value::Boolean(saved.presentation.sidebar));
    window.insert("full_screen".to_string(), toml::Value::Boolean(saved.presentation.full_screen));
    window
        .insert("sidebar_width".to_string(), toml::Value::Float(saved.presentation.sidebar_width));
    window.insert(
        "hidden_collapsed".to_string(),
        toml::Value::Boolean(saved.presentation.hidden_collapsed),
    );
    window.insert(
        "needs_you_folded".to_string(),
        toml::Value::Boolean(saved.presentation.needs_you_folded),
    );
    window.insert(
        "folded_tabs".to_string(),
        toml::Value::Array(
            saved
                .presentation
                .folded_tabs
                .iter()
                .map(|tab| toml::Value::String(tab.to_string()))
                .collect(),
        ),
    );
    // The four numbers go flat beside the two above rather than into a table of their own. They
    // are the same kind of value - what the window looked like, not what session it was
    // showing - and a level of nesting for four scalars makes this file slower to read for
    // nothing.
    //
    // Absent rather than zeroed when there is no frame, unlike the keys above. A window that has
    // never settled has no rectangle to state, and `x = 0` would be a claim about a corner of a
    // display rather than the absence of one.
    if let Some(frame) = saved.presentation.frame {
        window.insert("x".to_string(), toml::Value::Float(frame.x));
        window.insert("y".to_string(), toml::Value::Float(frame.y));
        window.insert("width".to_string(), toml::Value::Float(frame.width));
        window.insert("height".to_string(), toml::Value::Float(frame.height));
    }
    root.insert("window".to_string(), toml::Value::Table(window));

    toml::to_string_pretty(&toml::Value::Table(root))
        .unwrap_or_else(|error| panic!("a composition should always render as TOML: {error}"))
}

fn daemon_table(daemon: &Daemon) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("id".to_string(), toml::Value::String(daemon.id.to_string()));
    match &daemon.endpoint {
        Endpoint::Local { socket_path } => {
            if let Some(path) = socket_path {
                table.insert("socket".to_string(), toml::Value::String(path.clone()));
            }
        }
        Endpoint::Ssh { host, options, socket_path } => {
            table.insert("ssh".to_string(), toml::Value::String(host.clone()));
            if !options.is_empty() {
                table.insert(
                    "ssh_options".to_string(),
                    toml::Value::Array(
                        options.iter().map(|o| toml::Value::String(o.clone())).collect(),
                    ),
                );
            }
            if let Some(path) = socket_path {
                table.insert("socket".to_string(), toml::Value::String(path.clone()));
            }
        }
    }
    toml::Value::Table(table)
}

/// One pane somebody sized, named the way a region names its own.
///
/// Both halves of the key, although a pane's Zeno name is already unique across every
/// attached machine. It reads beside `[[region]]`, which spells its pane the same way, and a
/// row that says which machine it belongs to is one somebody can act on when they find it.
fn pane_table((pane, offset): (&PaneKey, i32)) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("daemon".to_string(), toml::Value::String(pane.daemon.to_string()));
    table.insert("pane".to_string(), toml::Value::String(pane.pane.to_string()));
    table.insert("font_size_offset".to_string(), toml::Value::Integer(i64::from(offset)));
    toml::Value::Table(table)
}

const DRAFT_VERSION: i64 = 5;

pub fn drafts_to_toml(drafts: &[SavedDraft]) -> String {
    let mut root = toml::Table::new();
    root.insert("version".to_string(), toml::Value::Integer(DRAFT_VERSION));
    if !drafts.is_empty() {
        root.insert(
            "draft".to_string(),
            toml::Value::Array(drafts.iter().map(draft_table).collect()),
        );
    }
    toml::to_string_pretty(&toml::Value::Table(root)).expect("a draft table is TOML")
}

fn draft_table(draft: &SavedDraft) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("pane".to_string(), toml::Value::String(draft.pane.pane.to_string()));
    table.insert("pane_daemon".to_string(), toml::Value::String(draft.pane.daemon.to_string()));
    table.insert("daemon".to_string(), toml::Value::String(draft.daemon.to_string()));
    table.insert("group".to_string(), toml::Value::String(draft.group.clone()));
    table.insert("text".to_string(), toml::Value::String(draft.text.clone()));
    table.insert(
        "to".to_string(),
        toml::Value::Array(draft.to.iter().cloned().map(toml::Value::String).collect()),
    );
    if draft.against_delivery {
        table.insert("against_delivery".to_string(), toml::Value::Boolean(true));
    }
    if let Some(picked) = &draft.picked {
        let mut answering = toml::Table::new();
        answering.insert(
            "question".to_string(),
            toml::Value::Integer(i64::try_from(picked.question).unwrap_or(i64::MAX)),
        );
        answering.insert("answer".to_string(), toml::Value::String(picked.answer.clone()));
        table.insert("answering".to_string(), toml::Value::Table(answering));
    }
    toml::Value::Table(table)
}

fn region_table(tab: &TabId, region: &SavedRegion) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("tab".to_string(), toml::Value::String(tab.to_string()));
    table.insert("daemon".to_string(), toml::Value::String(region.daemon.to_string()));
    if let Some(weight) = region.weight {
        table.insert("weight".to_string(), toml::Value::Float(f64::from(weight)));
    }
    if let Some(pane) = &region.pane {
        table.insert("pane".to_string(), toml::Value::String(pane.to_string()));
    }
    // Only on the one region of a tab that had it, so a reader can find the keyboard by looking
    // for the word rather than by counting rows.
    if region.keyboard {
        table.insert("keyboard".to_string(), toml::Value::Boolean(true));
    }
    toml::Value::Table(table)
}

/// Reads an arrangement back, or says why it will not.
///
/// Every refusal here ends the same way - the window opens as a first launch would - so the
/// message is for whoever is reading a log wondering where their layout went, not for a
/// caller with a second thing to try.
pub fn from_toml(text: &str) -> Result<Saved, String> {
    let root: toml::Table = toml::from_str(text)
        .map_err(|error| format!("the saved arrangement is not TOML: {error}"))?;

    match root.get("version").and_then(toml::Value::as_integer) {
        Some(VERSION) => {}
        Some(other) if ON_HERDR.contains(&other) => return Ok(from_herdr(&root, other)),
        Some(other) => {
            return Err(format!(
                "the saved arrangement is version {other} and this Zeno writes version \
                 {VERSION}. It will open as a first launch does rather than guess at a format \
                 it does not know."
            ));
        }
        None => return Err("the saved arrangement does not say what version it is".to_string()),
    }

    let daemons = root
        .get("daemon")
        .and_then(toml::Value::as_array)
        .map(|entries| entries.iter().filter_map(read_daemon).collect())
        .unwrap_or_default();
    let rows: Vec<(TabId, SavedRegion)> = root
        .get("region")
        .and_then(toml::Value::as_array)
        .map(|entries| entries.iter().filter_map(read_region).collect())
        .unwrap_or_default();
    let mut tabs = into_tabs(rows);
    let showing = root
        .get("showing")
        .and_then(toml::Value::as_str)
        .map(TabId::new)
        .filter(|showing| tabs.iter().any(|tab| &tab.id == showing))
        .or_else(|| tabs.first().map(|tab| tab.id.clone()));
    // A tab with no region on any machine is not a tab, and a hand-edited file can say one.
    tabs.retain(|tab| !tab.regions.is_empty());

    let window = root.get("window").and_then(toml::Value::as_table);
    let presentation = read_presentation(window);

    report_window_wide_text_size(window);
    let font_sizes = root
        .get("pane")
        .and_then(toml::Value::as_array)
        .map(|entries| entries.iter().filter_map(read_pane_font_size).collect())
        .unwrap_or_default();

    let removed = root
        .get("removed")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_table)
                .filter_map(|table| {
                    Some((
                        TabId::new(self::text(table, "tab")?),
                        PaneId::new(self::text(table, "pane")?),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    let departed_parts = root
        .get("departed_part")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
        .filter_map(|table| {
            Some((
                TabId::new(self::text(table, "tab")?),
                DaemonId::new(self::text(table, "daemon")?),
            ))
        })
        .collect();

    Ok(Saved { daemons, tabs, showing, presentation, font_sizes, removed, departed_parts })
}

/// What a file a Zeno on herdr wrote still says: the window's frame and its list, and the
/// machines it had attached whose daemon it started itself, which on zeno-daemon are the
/// same machines with Zeno's new daemon on them.
///
/// Not the tabs, their order or a tab grouped across machines, which named what herdr held,
/// nor a pane's text size, which named herdr's panes, nor a daemon reached by a socket the file
/// named, which was a herdr's. The record says which of those the file had, so a machine
/// that was attached can be named again.
fn from_herdr(root: &toml::Table, version: i64) -> Saved {
    let (daemons, left): (Vec<Daemon>, Vec<Daemon>) = root
        .get("daemon")
        .and_then(toml::Value::as_array)
        .map(|entries| entries.iter().filter_map(read_daemon).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .partition(|daemon| {
            matches!(
                daemon.endpoint,
                Endpoint::Local { socket_path: None } | Endpoint::Ssh { socket_path: None, .. }
            )
        });
    let tabs = root
        .get("region")
        .and_then(toml::Value::as_array)
        .map(|entries| entries.iter().filter_map(read_region).collect())
        .map(into_tabs)
        .unwrap_or_default();
    log::warn(
        "composition.restore.from_herdr",
        fields! {
            "version" => version,
            "tabs_left" => tabs.len(),
            "daemons_kept" => names(&daemons),
            "daemons_left" => names(&left),
            "impact" => "the window keeps its frame, its list and the machines Zeno started a \
                         daemon on, and opens its tabs as a first launch does: herdr's tabs and \
                         panes are not on zeno-daemon, so their order, their grouping across \
                         machines and each pane's text size are gone, and so is any daemon \
                         reached by a socket the file named",
            "check" => "herdr's own daemons keep running until their panes end, and `zeno \
                        daemons` names them; a machine in daemons_left is attached again by \
                        naming it in a [[daemon]] block of the config file",
        },
    );
    Saved {
        daemons,
        tabs: Vec::new(),
        showing: None,
        presentation: read_presentation(root.get("window").and_then(toml::Value::as_table)),
        font_sizes: FontSizes::default(),
        removed: Vec::new(),
        departed_parts: Vec::new(),
    }
}

/// How a record names daemons: by where they are, since an id means nothing to a reader.
fn names(daemons: &[Daemon]) -> String {
    daemons
        .iter()
        .map(|daemon| match &daemon.endpoint {
            Endpoint::Local { socket_path: None } => "this machine".to_string(),
            Endpoint::Local { socket_path: Some(path) } => path.clone(),
            Endpoint::Ssh { host, socket_path: None, .. } => host.clone(),
            Endpoint::Ssh { host, socket_path: Some(path), .. } => format!("{host}:{path}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The window's own chrome.
///
/// Absent means the default, which is what a file written before this key existed looks like.
/// Worth reading that way rather than refusing the file: the version is for a format that
/// moved, and a key that merely arrived has not moved anything.
fn read_presentation(window: Option<&toml::Table>) -> Presentation {
    let mut presentation = Presentation::default()
        .with_sidebar(
            window
                .and_then(|window| window.get("sidebar"))
                .and_then(toml::Value::as_bool)
                .unwrap_or(Presentation::default().sidebar),
        )
        .with_sidebar_width(
            // Held to the limits on the way in as well as on a drag, so a width somebody typed
            // by hand cannot hide the list or take the window.
            window
                .and_then(|window| window.get("sidebar_width"))
                .and_then(|value| {
                    // Integers too, through i32 for the reason `read_frame` gives.
                    value.as_float().or_else(|| {
                        value.as_integer().and_then(|n| i32::try_from(n).ok()).map(f64::from)
                    })
                })
                .unwrap_or(Presentation::SIDEBAR_WIDTH),
        )
        .with_frame(
            window.and_then(read_frame),
            window
                .and_then(|window| window.get("full_screen"))
                .and_then(toml::Value::as_bool)
                .unwrap_or(Presentation::default().full_screen),
        )
        .with_hidden_collapsed(
            window
                .and_then(|window| window.get("hidden_collapsed"))
                .and_then(toml::Value::as_bool)
                .unwrap_or(Presentation::default().hidden_collapsed),
        )
        .with_needs_you_folded(
            window
                .and_then(|window| window.get("needs_you_folded"))
                .and_then(toml::Value::as_bool)
                .unwrap_or_default(),
        );
    presentation.folded_tabs = window
        .and_then(|window| window.get("folded_tabs"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .map(TabId::new)
        .collect();
    presentation
}

/// Says so when a file remembers a text size for the whole window.
///
/// Left over from when `cmd+=` sized every pane at once. There is nowhere to put it now - the
/// file names the panes it remembers and this named none of them - so it is dropped, and the
/// one thing worth doing about it is saying so where somebody wondering why their text is
/// small again will find it.
///
/// Not a problem raised into the roster: nothing is broken and nothing needs a human edit.
/// One record, once, on the launch that reads the old file - the next save writes the new
/// shape and this never fires again.
fn report_window_wide_text_size(window: Option<&toml::Table>) {
    let offset = window
        .and_then(|window| window.get("font_size_offset"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_default();
    if offset == 0 {
        return;
    }
    log::info(
        "state.font_size.window_wide",
        fields! {
            "offset" => offset.to_string(),
            "impact" => "text is sized per pane now, so this window-wide size was dropped and \
                         every pane opens at the size the config file names",
            "check" => "size the panes you want bigger again and it is remembered per pane; \
                        `[font] size` in the config file is what moves all of them at once",
        },
    );
}

pub fn drafts_from_toml(text: &str) -> Result<Vec<SavedDraft>, String> {
    let root: toml::Table =
        toml::from_str(text).map_err(|error| format!("the draft file is not TOML: {error}"))?;
    if root.get("version").and_then(toml::Value::as_integer) != Some(DRAFT_VERSION) {
        return Err(format!("the draft file has no supported version (expected {DRAFT_VERSION})"));
    }
    Ok(root
        .get("draft")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(read_draft)
        .collect())
}

fn read_draft(value: &toml::Value) -> Option<SavedDraft> {
    let table = value.as_table()?;
    Some(SavedDraft {
        pane: PaneKey {
            daemon: DaemonId::new(text(table, "pane_daemon")?),
            pane: PaneId::new(text(table, "pane")?),
        },
        daemon: DaemonId::new(text(table, "daemon")?),
        group: text(table, "group")?,
        text: text(table, "text").unwrap_or_default(),
        to: table
            .get("to")
            .and_then(toml::Value::as_array)
            .map(|names| names.iter().filter_map(|n| n.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        against_delivery: table
            .get("against_delivery")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false),
        // A pick that will not read is dropped, and the words are kept: they are the human's.
        picked: table.get("answering").and_then(toml::Value::as_table).and_then(|answering| {
            Some(Answering {
                question: u64::try_from(answering.get("question")?.as_integer()?).ok()?,
                answer: text(answering, "answer")?,
            })
        }),
    })
}

/// An entry that will not read is skipped rather than failing the file, on the same terms as a
/// region: one unreadable row costs one pane's text size, and refusing the whole file over it
/// costs the arrangement.
fn read_pane_font_size(value: &toml::Value) -> Option<(PaneKey, i32)> {
    let table = value.as_table()?;
    let key =
        PaneKey::new(&DaemonId::new(text(table, "daemon")?), &PaneId::new(text(table, "pane")?));
    let offset = table.get("font_size_offset")?.as_integer().and_then(|o| i32::try_from(o).ok())?;
    Some((key, offset))
}

/// An entry that will not read is skipped rather than failing the file, on the same terms as
/// a snapshot: one unreadable region costs that region, and refusing the whole file over it
/// costs the arrangement.
fn read_daemon(value: &toml::Value) -> Option<Daemon> {
    let table = value.as_table()?;
    let id = DaemonId::new(text(table, "id")?);
    let socket_path = text(table, "socket");
    let endpoint = match text(table, "ssh") {
        Some(host) => Endpoint::Ssh {
            host,
            options: table
                .get("ssh_options")
                .and_then(toml::Value::as_array)
                .map(|values| {
                    values.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
                })
                .unwrap_or_default(),
            socket_path,
        },
        None => Endpoint::Local { socket_path },
    };
    Some(Daemon { id, endpoint })
}

fn read_region(value: &toml::Value) -> Option<(TabId, SavedRegion)> {
    let table = value.as_table()?;
    let tab = TabId::new(text(table, "tab")?);
    let region = SavedRegion {
        daemon: DaemonId::new(text(table, "daemon")?),
        keyboard: table.get("keyboard").and_then(toml::Value::as_bool).unwrap_or_default(),
        // A region with no readable weight takes whatever share it opens with rather than none:
        // zero would be a region the window renders at no width, which nobody can see or grab.
        // Through serde rather than a cast: the same narrowing, without a lint about it.
        weight: table
            .get("weight")
            .cloned()
            .and_then(|weight| weight.try_into::<f32>().ok())
            .filter(|weight: &f32| weight.is_finite() && *weight > 0.0),
        pane: text(table, "pane").map(PaneId::new),
    };
    Some((tab, region))
}

/// The rows gathered into tabs, in the order each tab's first row appears.
fn into_tabs(rows: Vec<(TabId, SavedRegion)>) -> Vec<SavedTab> {
    let mut tabs: Vec<SavedTab> = Vec::new();
    for (tab, region) in rows {
        match tabs.iter_mut().find(|held| held.id == tab) {
            Some(held) => held.regions.push(region),
            None => tabs.push(SavedTab { id: tab, regions: vec![region] }),
        }
    }
    tabs
}

fn text(table: &toml::Table, key: &str) -> Option<String> {
    table.get(key)?.as_str().map(str::to_string)
}

/// The rectangle a `[window]` table names, if it names a whole one.
///
/// All four or none, and a size has to be a size. A partial set is the same answer as no set at
/// all - a window has no meaning at three quarters of a rectangle, and a height of zero is a
/// window nobody can see or grab. Both are hand-edits rather than anything Zeno writes, so the
/// answer is to open where a first launch would rather than to refuse the file and lose the
/// arrangement with it.
fn read_frame(window: &toml::Table) -> Option<Frame> {
    let number = |key: &str| {
        window
            .get(key)
            .and_then(|value| match value {
                toml::Value::Float(number) => Some(*number),
                // Integers too, because a person typing a rectangle by hand writes `x = 120`.
                // Through i32 rather than straight to f64: a coordinate past two billion points
                // is not a screen anybody has, so losing precision on it would be dressing up a
                // typo as a rectangle.
                toml::Value::Integer(number) => i32::try_from(*number).ok().map(f64::from),
                _ => None,
            })
            .filter(|number: &f64| number.is_finite())
    };
    let frame = Frame {
        x: number("x")?,
        y: number("y")?,
        width: number("width")?,
        height: number("height")?,
    };
    (frame.width > 0.0 && frame.height > 0.0).then_some(frame)
}

/// The daemons a saved arrangement names, by id.
///
/// Handed back as a map because that is how a caller uses them: attaching the ones the config
/// file did not already name, without attaching any of them twice.
pub fn daemons_by_id(saved: &Saved) -> BTreeMap<DaemonId, Daemon> {
    saved.daemons.iter().map(|daemon| (daemon.id.clone(), daemon.clone())).collect()
}
