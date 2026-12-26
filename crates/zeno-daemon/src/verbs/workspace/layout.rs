use std::collections::{BTreeMap, BTreeSet};

use zeno_core::composition::{DaemonId, PaneKey, SavedRegion, SavedTab, WindowName};
use zeno_core::equalize::Evenly;
use zeno_core::intent::Side;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::names::{Mint, Minter};
use zeno_core::spanning::{self, Part, Spot, Write};
use zeno_daemon_client::convert;
use zeno_daemon_proto::{self as proto, making, pane_request, placement, tab_request};
use zeno_lua::workspace::Change;
use zeno_verbs::{Detail, Ending, Reason};

use super::{
    Owner, PaneTarget, Request, Shared, WorkspaceState, new_tab_source, now_ms, pane_target,
    refused, selected_pane, uncertain, update,
};

pub(super) fn perform(
    shared: &Shared,
    state: &WorkspaceState,
    change: &Change,
    pane: Option<PaneTarget>,
) -> Result<Ending, Ending> {
    match change {
        Change::TabNew { .. } => new_tab(shared, state, change),
        Change::TabRename { tab, name } => {
            metadata(shared, state, tab, &Metadata::Name(name.clone()))
        }
        Change::TabColor { tab, color } => {
            metadata(shared, state, tab, &Metadata::Color(color.clone()))
        }
        Change::TabClose { tab } => close(shared, state, tab),
        Change::TabHide { tab } => hide(shared, state, tab),
        Change::TabZoom { tab, panes } => zoom(shared, state, tab, panes),
        Change::TabUnzoom { tab } => zoom(shared, state, tab, &[]),
        Change::PaneMove { .. } => super::float::move_pane_with_float(
            shared,
            state,
            change,
            pane.expect("move names a pane"),
        ),
        Change::PaneSetRect { pane: id, rect } => {
            super::float::set_rect(shared, state, id, &pane.expect("set_rect names a pane"), *rect)
        }
        Change::PaneResize { pane: id, direction, by_fraction, equalize } => {
            let how = resizing(direction.as_deref(), *by_fraction, equalize.as_deref())?;
            let source = pane.expect("resize names a pane");
            let (copies, layout) = resized(shared, state, id, &source, &how)?;
            write_trees(shared, &copies, &source.part.tab, &layout)
        }
        Change::PaneSetFontSize { pane: id, size } => {
            let owner = pane.expect("set_font_size names a pane").owner;
            let pane = PaneKey::new(&owner.id, &PaneId::new(id));
            update(shared, |_, state| state.size_pane(&pane, size))
        }
        _ => unreachable!("focus and reorder use the workspace state"),
    }
}

pub(super) fn window_id(state: &WorkspaceState, named: Option<&str>) -> Result<WindowName, Ending> {
    named
        .map(WindowName::new)
        .or_else(|| state.parts().focused_window.clone())
        .filter(|window| state.window(window).is_some())
        .ok_or_else(|| {
            named.map_or_else(
                || refused(Reason::NoWindow, "there is no focused window"),
                |window| refused(Reason::NoWindow, format!("no window is called {window}")),
            )
        })
}

fn new_tab(shared: &Shared, state: &WorkspaceState, change: &Change) -> Result<Ending, Ending> {
    let Change::TabNew { window, machine, run, directory, name, focus, pane } = change else {
        unreachable!("tab creation takes a create request");
    };
    let window = window_id(state, window.as_deref())?;
    let named = pane.as_ref().map(|pane| pane_target(shared, state, pane)).transpose()?;
    let machine = machine.as_ref().map(|name| Owner::named(shared, state, name)).transpose()?;
    if let (Some(machine), Some(named)) = (&machine, &named)
        && machine.id != named.owner.id
    {
        return Err(refused(Reason::Invalid, "the source pane is on a different daemon"));
    }
    let front = new_tab_source(state, &window, machine.as_ref().map(|machine| &machine.id));
    let owner = match (machine, named, &front) {
        (Some(machine), _, _) => machine,
        (_, Some(named), _) => named.owner,
        (_, _, Some((daemon, _))) => Owner::named(shared, state, daemon.as_str())?,
        _ => Owner::local(shared, state),
    };
    let source = pane.clone().or_else(|| front?.1.map(|pane| pane.to_string()));
    let (saved, pane, callsign) =
        create_tab(shared, owner, source, run.as_deref(), directory.as_deref(), name.as_deref())?;
    let tab = saved.id.clone();
    update(shared, |_, state| state.add_tab(&window, saved, *focus, now_ms())).map_err(
        |ending| {
            uncertain(format!(
                "created tab {tab} and pane {pane}, then could not place the tab: {}",
                explanation(&ending),
            ))
        },
    )?;
    Ok(Ending::done().with(Detail::MadeTab {
        tab: tab.to_string(),
        pane: pane.to_string(),
        callsign,
    }))
}

pub(super) fn create_tab(
    shared: &Shared,
    owner: Owner,
    source: Option<String>,
    run: Option<&str>,
    directory: Option<&str>,
    name: Option<&str>,
) -> Result<(SavedTab, PaneId, String), Ending> {
    let mut mint = Minter::new(Mint::Drawn);
    let (tab, pane) = (mint.tab(), mint.pane());
    let create = pane_request::Create {
        pane: pane.to_string(),
        placement: Some(proto::Placement {
            r#where: Some(making::new_tab(tab.to_string(), false)),
        }),
        command: run.map(str::to_owned),
        directory: directory.map(str::to_owned),
        name: name.map(str::to_owned),
        ..Default::default()
    };
    let made = owner.send(
        shared,
        proto::TabPartRequest {
            request: Some(Request::Create(Box::new(create))),
            expected: None,
            create_from_pane: source,
        },
        true,
    )?;
    let callsign = made.created.map_or_else(String::new, |created| created.callsign);
    let saved = SavedTab {
        id: tab.clone(),
        regions: vec![SavedRegion {
            daemon: owner.id,
            pane: Some(pane.clone()),
            keyboard: true,
            weight: None,
        }],
    };
    Ok((saved, pane, callsign))
}

pub(super) struct Copy {
    pub(super) owner: Owner,
    pub(super) tab: proto::Tab,
    pub(super) part: Part,
}

pub(super) fn tab_parts(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
) -> Result<Vec<Copy>, Ending> {
    held_parts(shared, state, tab, false)
}

fn held_parts(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
    allow_absent: bool,
) -> Result<Vec<Copy>, Ending> {
    let held = state
        .tab(&TabId::new(tab))
        .ok_or_else(|| refused(Reason::NoTab, format!("no window holds tab {tab}")))?;
    if held.regions.is_empty() {
        return Err(refused(Reason::NoTab, format!("tab {tab} has no owning daemons")));
    }
    held.regions
        .iter()
        .filter_map(|region| {
            let owner = Owner::named(shared, state, region.daemon.as_str());
            let copy = owner.and_then(|owner| read_part(shared, owner, tab, region.weight));
            present_part(copy, allow_absent).transpose()
        })
        .collect()
}

fn present_part(copy: Result<Copy, Ending>, allow_absent: bool) -> Result<Option<Copy>, Ending> {
    match copy {
        Err(ending) if allow_absent && ending.reason == Some(Reason::NoTab) => Ok(None),
        copy => copy.map(Some),
    }
}

pub(super) fn read_part(
    shared: &Shared,
    owner: Owner,
    tab: &str,
    weight: Option<f32>,
) -> Result<Copy, Ending> {
    let reply = owner.ask(shared, Request::Tab(tab.to_string()), None)?;
    let record = reply.tab.ok_or_else(|| {
        refused(Reason::Cannot, format!("{} did not return its part of tab {tab}", owner.id))
    })?;
    let converted = convert::tab(record.clone()).ok_or_else(|| {
        refused(Reason::Cannot, format!("{} returned an unreadable layout for {tab}", owner.id))
    })?;
    let holds = converted
        .root
        .iter()
        .flat_map(|root| root.panes().into_iter().cloned())
        .chain(
            converted
                .copy
                .floating
                .iter()
                .filter(|float| float.daemon.is_none())
                .map(|float| float.pane.clone()),
        )
        .collect();
    let part = Part {
        daemon: owner.id.clone(),
        copy: converted.copy,
        zoomed: converted.copy_zoomed,
        generation: converted.layout_generation,
        local_float_revision: converted.local_float_revision,
        holds,
        weight: weight.unwrap_or(1.0),
        writable: true,
        supports_floats: true,
    };
    Ok(Copy { owner, tab: record, part })
}

fn every_part(shared: &Shared, state: &WorkspaceState, tab: &str) -> Result<Vec<Copy>, Ending> {
    // A hide takes the tab out of its window while its processes and their trees stay live.
    let latest = if state.tab(&TabId::new(tab)).is_some() {
        tab_parts(shared, state, tab)?
    } else {
        let mut owners = Vec::new();
        if shared.lock().tab_record(tab).is_some() {
            owners.push(Owner::local(shared, state));
        }
        owners.extend(
            shared
                .peers
                .speaking(proto::version::WORKSPACE_VERBS)
                .into_iter()
                .filter(|link| link.tab_metadata(tab).is_some())
                .map(|link| Owner { id: DaemonId::new(&link.peer.name), link: Some(link) }),
        );
        if owners.is_empty() {
            return Err(refused(Reason::NoTab, format!("no linked daemon holds tab {tab}")));
        }
        owners
            .into_iter()
            .map(|owner| read_part(shared, owner, tab, None))
            .collect::<Result<_, _>>()?
    };
    other_parts(shared, state, tab, latest, false)
}

/// A retry may find a tab part that closed before its window could be forgotten.
pub(super) fn remaining_parts(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
) -> Result<Vec<Copy>, Ending> {
    let latest = held_parts(shared, state, tab, true)?;
    other_parts(shared, state, tab, latest, true)
}

fn other_parts(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
    mut latest: Vec<Copy>,
    allow_absent: bool,
) -> Result<Vec<Copy>, Ending> {
    let found: BTreeSet<_> = latest.iter().map(|copy| copy.owner.id.clone()).collect();
    let missing: BTreeSet<_> = latest
        .iter()
        .flat_map(|copy| spanning::machines_in(&copy.part.copy))
        .filter(|daemon| !found.contains(daemon))
        .collect();
    for daemon in missing {
        let owner = Owner::named(shared, state, daemon.as_str())?;
        latest.extend(present_part(read_part(shared, owner, tab, None), allow_absent)?);
    }
    Ok(latest)
}

pub(super) fn write_parts(
    shared: &Shared,
    copies: &[Copy],
    write: impl Fn(&Copy) -> Option<tab_request::Request>,
) -> Result<Ending, Ending> {
    let mut changed = Vec::new();
    for copy in copies {
        let Some(write) = write(copy) else { continue };
        let request = Request::TabWrite(proto::TabRequest { request: Some(write) });
        match copy.owner.ask(shared, request, Some(copy.tab.clone())) {
            Ok(reply) if reply.outcome() == proto::Outcome::Done => {
                changed.push(copy.owner.id.as_str());
            }
            Ok(_) => {}
            Err(ending) if changed.is_empty() => return Err(ending),
            Err(ending) => {
                return Err(uncertain(format!(
                    "tab {} changed on {}, then {} could not apply the request: {}",
                    copy.tab.tab,
                    changed.join(", "),
                    copy.owner.id,
                    explanation(&ending)
                )));
            }
        }
    }
    Ok(if changed.is_empty() { Ending::done().again() } else { Ending::done() })
}

pub(super) fn explanation(ending: &Ending) -> &str {
    match &ending.detail {
        Some(Detail::Explanation { message }) => message,
        _ => ending.reason.map_or("no result", Reason::as_str),
    }
}

enum Metadata {
    Name(Option<String>),
    Color(Option<String>),
}

fn metadata(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
    change: &Metadata,
) -> Result<Ending, Ending> {
    let copies = tab_parts(shared, state, tab)?;
    let newest = copies
        .iter()
        .map(|copy| match change {
            Metadata::Name(_) => copy.tab.label.as_ref().map_or(0, |label| label.generation),
            Metadata::Color(_) => copy.tab.color.as_ref().map_or(0, |color| color.generation),
        })
        .max()
        .unwrap_or(0);
    let generation = newest
        .checked_add(1)
        .ok_or_else(|| refused(Reason::Cannot, "tab metadata generation exhausted"))?;
    write_parts(shared, &copies, |_| {
        Some(match change {
            Metadata::Name(name) => tab_request::Request::Rename(tab_request::Rename {
                tab: tab.to_string(),
                label: Some(proto::Label { text: name.clone(), generation }),
            }),
            Metadata::Color(color) => tab_request::Request::SetColor(tab_request::SetColor {
                tab: tab.to_string(),
                color: Some(proto::TabColor { value: color.clone(), generation }),
            }),
        })
    })
}

fn close(shared: &Shared, state: &WorkspaceState, tab: &str) -> Result<Ending, Ending> {
    let copies = every_part(shared, state, tab)?;
    write_parts(shared, &copies, |_| {
        Some(tab_request::Request::Close(tab_request::Close { tab: tab.to_string() }))
    })?;
    update(shared, |_, state| state.drop_tabs(&[TabId::new(tab)])).map_err(|ending| {
        uncertain(format!(
            "tab {tab} closed, then could not remove it from the workspace: {}",
            explanation(&ending)
        ))
    })?;
    Ok(Ending::done())
}

/// Every machine's part of `tab`, once each of those machines is found able to hide its own.
pub(super) fn hideable(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
) -> Result<Vec<Copy>, Ending> {
    let copies = every_part(shared, state, tab)?;
    let too_old = copies.iter().find(|copy| {
        let link = copy.owner.link.as_ref();
        link.is_some_and(|link| link.speaks.minor < proto::version::TAB_PART_HIDES)
    });
    match too_old {
        Some(copy) => Err(refused(
            Reason::PeerTooOld,
            format!("{} is too old to hide its part of tab {tab}", copy.owner.id),
        )),
        None => Ok(copies),
    }
}

fn hide(shared: &Shared, state: &WorkspaceState, tab: &str) -> Result<Ending, Ending> {
    let copies = hideable(shared, state, tab)?;
    let parts = write_parts(shared, &copies, |_| {
        Some(tab_request::Request::SetHidden(tab_request::SetHidden {
            tab: tab.to_string(),
            hidden: true,
            label: None,
        }))
    })?;
    let dropped =
        update(shared, |_, state| state.drop_tabs(&[TabId::new(tab)])).map_err(|ending| {
            uncertain(format!(
                "tab {tab} is hidden, then could not be taken out of the workspace: {}",
                explanation(&ending)
            ))
        })?;
    Ok(if parts.already { dropped } else { parts })
}

pub(super) fn parts(copies: &[Copy]) -> (Vec<Part>, BTreeMap<DaemonId, bool>) {
    let parts = copies.iter().map(|copy| copy.part.clone()).collect();
    let settled = copies.iter().map(|copy| (copy.owner.id.clone(), true)).collect();
    (parts, settled)
}

pub(super) fn repair_departure(
    shared: &Shared,
    mut copies: Vec<Copy>,
    tab: &TabId,
    pane: &PaneId,
    owner: &DaemonId,
) -> Result<(), Ending> {
    let (mut parts, settled) = parts(&copies);
    for part in parts.iter_mut().filter(|part| &part.daemon == owner) {
        part.holds.remove(pane);
        // The owner's lift already pruned this pane from its copy.
        part.writable = false;
    }
    let Some(merged) = spanning::merge(&parts, &settled) else { return Ok(()) };
    copies.retain(|copy| &copy.owner.id != owner);
    write_parts(shared, &copies, |copy| {
        merged
            .writes
            .iter()
            .find(|write| write.daemon == copy.owner.id)
            .map(|write| tree(tab.as_str(), write))
    })?;
    Ok(())
}

/// Whether `tab` could be zoomed on `panes` now, changing nothing: what `workspace.batch` asks
/// of a zoom before any of its changes take effect.
pub(super) fn zoomable(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
    panes: &[String],
) -> Result<(), Ending> {
    let copies = tab_parts(shared, state, tab)?;
    let (parts, settled) = parts(&copies);
    let merged = spanning::merge(&parts, &settled)
        .ok_or_else(|| refused(Reason::NoTab, format!("tab {tab} has no layout")))?;
    tiled(tab, &parts, &merged, panes).map(drop)
}

/// The tiles of `tab`, once every pane in `panes` is found among them.
fn tiled<'a>(
    tab: &str,
    parts: &[Part],
    merged: &'a spanning::Merged,
    panes: &[String],
) -> Result<Vec<&'a PaneId>, Ending> {
    let tiles = merged
        .tree
        .iter()
        .flat_map(spanning::SpanNode::leaves)
        .map(|(pane, _)| pane)
        .collect::<Vec<_>>();
    for pane in panes.iter().map(PaneId::new) {
        if !tiles.contains(&&pane) || !spanning::held(parts, &pane) {
            return Err(refused(Reason::Invalid, format!("pane {pane} is not tiled in tab {tab}")));
        }
    }
    Ok(tiles)
}

fn zoom(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
    panes: &[String],
) -> Result<Ending, Ending> {
    let copies = tab_parts(shared, state, tab)?;
    let (parts, settled) = parts(&copies);
    let merged = spanning::merge(&parts, &settled)
        .ok_or_else(|| refused(Reason::NoTab, format!("tab {tab} has no layout")))?;
    let tiles = tiled(tab, &parts, &merged, panes)?;
    let panes: Vec<_> = panes.iter().map(PaneId::new).collect();
    let zoomed = zeno_core::zoom::normalize_zoom(panes, tiles);
    if copies.len() == 1 && !copies[0].part.copy.has_foreign() {
        let Some(anchor) = merged
            .zoomed
            .first()
            .or_else(|| merged.tree.as_ref()?.leaves().first().map(|(pane, _)| *pane))
        else {
            return Ok(Ending::done().again());
        };
        let reply = copies[0].owner.ask(
            shared,
            Request::Zoom(pane_request::Zoom {
                pane: anchor.to_string(),
                zoomed: false,
                panes: zoomed.iter().map(ToString::to_string).collect(),
            }),
            Some(copies[0].tab.clone()),
        )?;
        return Ok(if reply.outcome() == proto::Outcome::Done {
            Ending::done()
        } else {
            Ending::done().again()
        });
    }
    let merged =
        spanning::rearrange(&parts, &settled, &spanning::Change::SetZoom { panes: zoomed })
            .map_err(|why| refused(Reason::Cannot, why))?;
    write_trees(shared, &copies, tab, &merged)
}

/// Writes each part of `tab` the copy `layout` has for it.
fn write_trees(
    shared: &Shared,
    copies: &[Copy],
    tab: &str,
    layout: &spanning::Merged,
) -> Result<Ending, Ending> {
    write_parts(shared, copies, |copy| {
        layout
            .writes
            .iter()
            .find(|write| write.daemon == copy.owner.id)
            .map(|write| tree(tab, write))
    })
}

/// What a `pane.resize` asks for.
enum Resizing {
    Toward(Side, Option<f32>),
    Even(Evenly),
}

pub(super) fn validate_resize(
    direction: Option<&str>,
    by_fraction: Option<f64>,
    equalize: Option<&str>,
) -> Result<(), Ending> {
    resizing(direction, by_fraction, equalize).map(drop)
}

fn resizing(
    direction: Option<&str>,
    by_fraction: Option<f64>,
    equalize: Option<&str>,
) -> Result<Resizing, Ending> {
    let invalid = |why: String| refused(Reason::Invalid, why);
    match (direction, equalize) {
        (Some(_), Some(_)) => {
            Err(invalid("pane.resize takes a direction or equalize, not both".into()))
        }
        (None, None) => Err(invalid("pane.resize needs a direction or equalize".into())),
        (Some(direction), None) => {
            let side = Side::parse(direction)
                .ok_or_else(|| invalid(format!("no direction is called {direction}")))?;
            if by_fraction.is_some_and(|by| !(by > 0.0 && by < 1.0)) {
                return Err(invalid(
                    "a resize moves a divider by more than 0 and less than 1".into(),
                ));
            }
            #[expect(clippy::cast_possible_truncation, reason = "a share of a split")]
            Ok(Resizing::Toward(side, by_fraction.map(|by| by as f32)))
        }
        (None, Some(scope)) => {
            if by_fraction.is_some() {
                return Err(invalid(
                    "an amount says how far a direction moves a divider, and equalize takes none"
                        .into(),
                ));
            }
            Evenly::parse(scope).map(Resizing::Even).ok_or_else(|| {
                invalid(format!("equalize is `tab`, `row` or `column`, not `{scope}`"))
            })
        }
    }
}

/// The parts of the tab `id` is tiled in, and that tab's layout once resized as `how` says.
fn resized(
    shared: &Shared,
    state: &WorkspaceState,
    id: &str,
    source: &PaneTarget,
    how: &Resizing,
) -> Result<(Vec<Copy>, spanning::Merged), Ending> {
    let pane = PaneId::new(id);
    let tab = tiled_tab(state, &pane, source)?;
    let copies = tab_parts(shared, state, &tab)?;
    let (parts, settled) = parts(&copies);
    let merged = spanning::merge(&parts, &settled)
        .ok_or_else(|| refused(Reason::NoTab, format!("tab {tab} has no layout")))?;
    tiled(&tab, &parts, &merged, &[id.to_string()])?;
    let change = match *how {
        Resizing::Toward(side, fraction) => spanning::Change::Resize { pane, side, fraction },
        Resizing::Even(evenly) => spanning::Change::Even { pane, evenly },
    };
    let layout = spanning::rearrange(&parts, &settled, &change)
        .map_err(|why| refused(Reason::Cannot, why))?;
    Ok((copies, layout))
}

/// Whether `change`, a `pane.resize`, could be carried out now, changing nothing: what
/// `workspace.batch` asks before any of its changes take effect.
pub(super) fn resizable(
    shared: &Shared,
    state: &WorkspaceState,
    change: &Change,
    source: &PaneTarget,
) -> Result<(), Ending> {
    let Change::PaneResize { pane, direction, by_fraction, equalize } = change else {
        unreachable!("resizable takes PaneResize");
    };
    let how = resizing(direction.as_deref(), *by_fraction, equalize.as_deref())?;
    resized(shared, state, pane, source, &how).map(drop)
}

/// The tab `pane` is a tile of. A float has no dividers and nothing goes beside one.
pub(super) fn tiled_tab(
    state: &WorkspaceState,
    pane: &PaneId,
    target: &PaneTarget,
) -> Result<String, Ending> {
    if target.quick_terminal {
        return Err(refused(Reason::Cannot, "the quick terminal has its own panel"));
    }
    let over_a_window = state
        .float(Some(&target.owner.id), pane)
        .is_some_and(|(_, entry)| entry.rev >= target.window_float_rev);
    if over_a_window || super::float::is_tab_float(&target.part, pane.as_str()) {
        return Err(refused(Reason::Invalid, format!("pane {pane} is floating, not tiled")));
    }
    Ok(target.part.tab.clone())
}

/// Two tiles of one tab trading places.
pub(super) fn swap(
    shared: &Shared,
    state: &WorkspaceState,
    tab: &str,
    pane: &PaneId,
    with: &PaneId,
) -> Result<Ending, Ending> {
    let copies = tab_parts(shared, state, tab)?;
    let (parts, settled) = parts(&copies);
    let change = spanning::Change::Swap { pane: pane.clone(), with: with.clone() };
    let layout = spanning::rearrange(&parts, &settled, &change)
        .map_err(|why| refused(Reason::Cannot, why))?;
    write_trees(shared, &copies, tab, &layout)
}

/// Moves `pane` into a tab of its own, in the window that shows it, and leaves that window
/// showing what it showed.
pub(super) fn move_to_new_tab(
    shared: &Shared,
    state: &WorkspaceState,
    pane: &PaneId,
    source: PaneTarget,
    name: Option<&str>,
) -> Result<Ending, Ending> {
    let source_tab = TabId::new(&source.part.tab);
    let window = match state.holder(&source_tab) {
        Some(window) => window.clone(),
        None => window_id(state, None)?,
    };
    let callsign = match &source.owner.link {
        None => shared.lock().callsign_of(pane.as_str()),
        Some(_) => shared.api.linked.callsign(pane.as_str()),
    }
    .unwrap_or_default();
    let tab = Minter::new(Mint::Drawn).tab();
    let moving = pane_request::Move {
        pane: pane.to_string(),
        placement: Some(proto::Placement {
            r#where: Some(placement::Where::NewTab(placement::NewTab {
                tab: tab.to_string(),
                label: Some(proto::Label {
                    generation: u64::from(name.is_some()),
                    text: name.map(str::to_owned),
                }),
                hidden: false,
                floating: None,
            })),
        }),
    };
    let source_copies = if state.tab(&source_tab).is_some_and(|tab| tab.regions.len() > 1) {
        tab_parts(shared, state, source_tab.as_str())?
    } else {
        Vec::new()
    };
    let replacement = pane_after_move(&source.part, pane);
    let owner = source.owner.id.clone();
    source.owner.ask(shared, Request::Move(moving), Some(source.part))?;
    let after_move = |ending: Ending| {
        uncertain(format!(
            "pane {pane} moved into tab {tab} on {owner}, then the workspace could not be \
             updated: {}",
            explanation(&ending)
        ))
    };
    repair_departure(shared, source_copies, &source_tab, pane, &owner).map_err(after_move)?;
    let saved = SavedTab {
        id: tab.clone(),
        regions: vec![SavedRegion {
            daemon: owner.clone(),
            pane: Some(pane.clone()),
            keyboard: true,
            weight: None,
        }],
    };
    update(shared, |_, state| {
        // The pane leaves first: a tab it was alone in closes, and the window then shows the tab
        // beside that one, which must not be the tab being added.
        let left = state.remove_pane_from_tab(&source_tab, &owner, pane, replacement)?;
        let added = state.add_tab(&window, saved, false, now_ms())?;
        Ok(added || left)
    })
    .map_err(after_move)?;
    Ok(Ending::done().with(Detail::MadeTab {
        tab: tab.to_string(),
        pane: pane.to_string(),
        callsign,
    }))
}

pub(super) fn tree(tab: &str, write: &Write) -> tab_request::Request {
    tab_request::Request::SetTree(tab_request::SetTree {
        tab: tab.to_string(),
        root: write.layout.root.as_ref().map(convert::copy_record),
        zoomed: (write.zoomed.len() == 1).then(|| write.zoomed[0].to_string()),
        zoomed_panes: if write.zoomed.len() > 1 {
            write.zoomed.iter().map(ToString::to_string).collect()
        } else {
            Vec::new()
        },
        generation: write.generation,
        based_on: write.based_on,
        floating: Some(convert::floating_record(&write.layout)),
        based_on_local_float_revision: write.based_on_local_float_revision,
    })
}

pub(super) fn move_pane(
    shared: &Shared,
    state: &WorkspaceState,
    pane: &str,
    source: PaneTarget,
    destination: (Option<&str>, Option<&str>, Option<&str>),
    beside: Option<&PaneId>,
) -> Result<Ending, Ending> {
    let (tab, window, split) = destination;
    let target = move_destination(state, &source.part.tab, tab, window)?;
    let pane = PaneId::new(pane);
    let copies = tab_parts(shared, state, target.as_str())?;
    let (parts, settled) = parts(&copies);
    let at = match split.and_then(Side::parse) {
        Some(side) => {
            let selected = || state.tab(&target).and_then(selected_pane);
            let anchor = beside.or_else(selected).cloned().ok_or_else(|| {
                refused(Reason::NoPane, format!("tab {target} has no selected pane to split"))
            })?;
            if pane == anchor {
                return Err(refused(
                    Reason::Invalid,
                    format!("pane {pane} cannot split beside itself"),
                ));
            }
            if !spanning::held(&parts, &anchor) {
                return Err(refused(
                    Reason::NoPane,
                    format!("tab {target} no longer holds pane {anchor}"),
                ));
            }
            Spot::Beside { pane: anchor, side, ratio: None }
        }
        None if copies.len() == 1
            && copies[0].owner.id == source.owner.id
            && !copies[0].part.copy.has_foreign() =>
        {
            let last = convert::tab(copies[0].tab.clone()).and_then(|tab| {
                tab.root.and_then(|root| root.panes().last().map(|pane| (*pane).clone()))
            });
            match last {
                Some(last) if last == pane => return Ok(Ending::done().again()),
                Some(last) => Spot::Beside { pane: last, side: Side::Right, ratio: None },
                None => Spot::Column,
            }
        }
        None if target.as_str() == source.part.tab
            && !super::float::is_tab_float(&source.part, pane.as_str()) =>
        {
            return Ok(Ending::done().again());
        }
        None => Spot::Column,
    };
    let change = spanning::Change::Place {
        pane: pane.clone(),
        daemon: source.owner.id.clone(),
        at,
        join_zoom: false,
    };
    let layout = spanning::rearrange(&parts, &settled, &change)
        .map_err(|why| refused(Reason::Cannot, why))?;
    let Some(write) = layout.writes.iter().find(|write| write.daemon == source.owner.id) else {
        return Ok(Ending::done().again());
    };
    let into = move_tree(&target, &copies, write);
    let moving = pane_request::Move {
        pane: pane.to_string(),
        placement: Some(proto::Placement { r#where: Some(placement::Where::InTree(into)) }),
    };
    let source_tab = TabId::new(&source.part.tab);
    let source_copies = if source_tab != target
        && state.tab(&source_tab).is_some_and(|tab| tab.regions.len() > 1)
    {
        tab_parts(shared, state, source_tab.as_str())?
    } else {
        Vec::new()
    };
    let replacement = pane_after_move(&source.part, &pane);
    source.owner.ask(shared, Request::Move(moving), Some(source.part))?;
    let after_move = |ending: Ending| {
        uncertain(format!(
            "pane {pane} moved on {}, then tab {target} could not be updated: {}",
            source.owner.id,
            explanation(&ending)
        ))
    };
    write_parts(shared, &copies, |copy| {
        if copy.owner.id == source.owner.id {
            return None;
        }
        layout
            .writes
            .iter()
            .find(|write| write.daemon == copy.owner.id)
            .map(|write| tree(target.as_str(), write))
    })
    .map_err(after_move)?;
    repair_departure(shared, source_copies, &source_tab, &pane, &source.owner.id)
        .map_err(after_move)?;
    update(shared, |_, state| {
        state.record_move(&source_tab, &target, &source.owner.id, &pane, replacement)
    })
    .map_err(after_move)?;
    Ok(Ending::done())
}

pub(super) fn move_destination(
    state: &WorkspaceState,
    source_tab: &str,
    tab: Option<&str>,
    window: Option<&str>,
) -> Result<TabId, Ending> {
    let window = window.map(|name| window_id(state, Some(name))).transpose()?;
    let target =
        match (tab, &window) {
            (Some(tab), _) => TabId::new(tab),
            (None, Some(window)) => state
                .window(window)
                .and_then(|window| window.active_tab.clone())
                .ok_or_else(|| refused(Reason::NoTab, format!("window {window} shows no tab")))?,
            (None, None) => TabId::new(source_tab),
        };
    if let Some(window) = &window
        && state.holder(&target) != Some(window)
    {
        return Err(refused(Reason::NoTab, format!("window {window} does not hold tab {target}")));
    }
    Ok(target)
}

pub(super) fn move_tree(target: &TabId, copies: &[Copy], write: &Write) -> placement::InTree {
    let label = copies
        .iter()
        .filter_map(|copy| copy.tab.label.as_ref())
        .max_by_key(|label| label.generation)
        .cloned();
    let color = copies
        .iter()
        .filter_map(|copy| copy.tab.color.as_ref())
        .max_by_key(|color| color.generation)
        .cloned();
    placement::InTree {
        tab: target.to_string(),
        label,
        color,
        hidden: false,
        root: write.layout.root.as_ref().map(convert::copy_record),
        generation: write.generation,
        based_on: write.based_on,
        floating: Some(convert::floating_record(&write.layout)),
        based_on_local_float_revision: write.based_on_local_float_revision,
        zoomed_panes: write.zoomed.iter().map(ToString::to_string).collect(),
    }
}

pub(super) fn pane_after_move(part: &proto::Tab, pane: &PaneId) -> Option<PaneId> {
    convert::tab(part.clone()).and_then(|tab| {
        tab.root.iter().flat_map(|root| root.panes()).find(|&id| id != pane).cloned().or_else(
            || {
                tab.copy
                    .floating
                    .iter()
                    .find(|float| float.daemon.is_none() && &float.pane != pane)
                    .map(|float| float.pane.clone())
            },
        )
    })
}
