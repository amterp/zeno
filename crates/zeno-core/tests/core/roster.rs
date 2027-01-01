//! What exists, as opposed to what is on screen. Cases and their reasoning live in
//! corpus/conformance/roster.json.

use std::collections::{BTreeMap, BTreeSet};

use crate::support::backend::{read_pane, read_snapshot, text};
use conformance::{CaseError, Conformance, fields};
use serde_json::{Value, json};
use zeno_core::composition::{Composition, Daemon, DaemonId, Endpoint, PaneKey};
use zeno_core::config::Rgb;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::mirror::{BackendEvent, Mirror};
use zeno_core::roster::{
    Chord, Landing, Numbering, Roster, RosterPane, RosterTab, TabStep, machine_color,
};

#[test]
fn roster_conformance() {
    let corpus = Conformance::load("roster.json");

    let ran = corpus.run(|given| {
        let roster = built(given)?;
        // Only for a case about directories, so the others do not restate one on every line.
        let directories = given.get("directories").and_then(Value::as_bool).unwrap_or(false);
        let pressed = read_presses(given, &roster)?;
        Ok(fields([
            (
                "stepped",
                read_step(given)?.map(|(from, direction)| {
                    json!(roster.step(from.as_ref(), direction).map(|tab| tab.id.to_string()))
                }),
            ),
            (
                "at",
                given
                    .get("at")
                    .and_then(Value::as_u64)
                    .and_then(|place| usize::try_from(place).ok())
                    .map(|place| json!(roster.at(place).map(|pane| pane.key.to_string()))),
            ),
            ("pressed", pressed.as_ref().map(|(landed, _)| json!(landed))),
            // What the sidebar draws beside every row, at whatever the presses above left the
            // window counting. Only for a case that presses, so that the cases about naming and
            // ordering are not also restating every chord.
            (
                "chords",
                pressed.as_ref().map(|(_, numbering)| json!(describe_chords(&roster, numbering))),
            ),
            ("tabs", Some(json!(roster.tabs().map(describe_tab).collect::<Vec<String>>()))),
            // Only when some pane can be compacted, so the cases about anything else need not
            // say that none can.
            (
                "compactable",
                Some(compactable(&roster))
                    .filter(|panes| !panes.is_empty())
                    .map(|panes| json!(panes)),
            ),
            (
                "clearable",
                Some(clearable(&roster))
                    .filter(|panes| !panes.is_empty())
                    .map(|panes| json!(panes)),
            ),
            // Only for a case about which panes run an agent, for the same reason.
            (
                "harnesses",
                given
                    .get("harnesses")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    .then(|| json!(harnesses(&roster))),
            ),
            // Only when some pane's agent can be restarted, for the same reason.
            (
                "restartable",
                Some(restartable(&roster))
                    .filter(|panes| !panes.is_empty())
                    .map(|panes| json!(panes)),
            ),
            // The machines, which the tabs no longer group by. Only the ones with something to
            // say: a machine that is connected and holding panes says it through its panes.
            (
                "machines",
                Some(json!(
                    roster
                        .machines
                        .iter()
                        .map(|machine| format!(
                            "{} {} {} panes",
                            machine.id,
                            machine.health.as_str(),
                            machine.panes
                        ))
                        .collect::<Vec<String>>()
                )),
            ),
            (
                "panes",
                Some(json!(
                    roster
                        .tabs()
                        .flat_map(|tab| {
                            tab.panes.iter().map(move |pane| describe_pane(tab, pane, directories))
                        })
                        .collect::<Vec<String>>()
                )),
            ),
            // The tabs no window shows and their panes, only when there are any, so the cases about
            // anything else need not say there are none.
            (
                "hidden",
                Some(
                    roster
                        .hidden
                        .iter()
                        .flat_map(|tab| {
                            std::iter::once(describe_tab(tab)).chain(
                                tab.panes
                                    .iter()
                                    .map(move |pane| describe_pane(tab, pane, directories)),
                            )
                        })
                        .collect::<Vec<String>>(),
                )
                .filter(|hidden| !hidden.is_empty())
                .map(|hidden| json!(hidden)),
            ),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

/// The panes running an agent, with the harness each runs, as the window asks before closing one.
fn harnesses(roster: &Roster) -> Vec<String> {
    roster
        .tabs()
        .flat_map(|tab| tab.panes.iter())
        .filter_map(|pane| Some(format!("{} {}", pane.key, pane.agent.as_ref()?)))
        .collect()
}

/// The panes a menu would offer to restart, with what each would be restarted with.
fn restartable(roster: &Roster) -> Vec<String> {
    roster
        .tabs()
        .flat_map(|tab| tab.panes.iter())
        .filter_map(|pane| Some(format!("{} {}", pane.key, pane.resumes_as.as_ref()?)))
        .collect()
}

/// The panes a menu would offer to clear.
fn clearable(roster: &Roster) -> Vec<String> {
    roster
        .tabs()
        .flat_map(|tab| tab.panes.iter())
        .filter(|pane| pane.clearable)
        .map(|pane| pane.key.to_string())
        .collect()
}

/// The panes a menu would offer to compact.
fn compactable(roster: &Roster) -> Vec<String> {
    roster
        .tabs()
        .flat_map(|tab| tab.panes.iter())
        .filter(|pane| pane.compactable)
        .map(|pane| pane.key.to_string())
        .collect()
}

/// The window a case describes, built the way a launch onto those daemons would build it.
fn built(given: &Value) -> Result<Roster, CaseError> {
    // Each daemon's world, or none for one attached whose subscription has not bootstrapped -
    // which is a state a window really passes through.
    let mut worlds: BTreeMap<DaemonId, Mirror> = BTreeMap::new();
    let mut attached: Vec<DaemonId> = Vec::new();
    let mut composition = Composition::new();

    for described in given.get("daemons").and_then(Value::as_array).into_iter().flatten() {
        let id = DaemonId::new(text(described, "id"));
        attached.push(id.clone());
        composition.attach_daemon(Daemon {
            id: id.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });
        let Some(name) = described.get("world").and_then(Value::as_str) else { continue };
        let snapshot =
            given.get("worlds").and_then(|worlds| worlds.get(name)).ok_or_else(|| {
                CaseError::new(format!("the case names a world `{name}` it does not describe"))
            })?;
        let mut mirror = Mirror::new();
        mirror.bootstrap(read_snapshot(snapshot));
        // What the daemon said after it bootstrapped, for a case about a pane that moved.
        for event in snapshot.get("then").and_then(Value::as_array).into_iter().flatten() {
            mirror.apply(BackendEvent::PaneChanged(read_pane(event)));
        }
        worlds.insert(id, mirror);
    }

    // The window's tabs come from what its daemons hold, in the order the case attaches them -
    // which is what a launch with nothing saved produces. Every one is this window's: which
    // window holds a tab is tab-holding.json's subject, and a roster lists what it is given.
    for id in &attached {
        if let Some(mirror) = worlds.get(id) {
            for tab in mirror.tabs() {
                composition.hold(tab.id.clone());
            }
            composition.reconcile(id, mirror);
        }
    }
    // `regions` then says which machines share a tab, which is the one thing a reconcile cannot
    // produce on its own: grouping is Zeno's, and no daemon knows the other exists.
    for region in given.get("regions").and_then(Value::as_array).into_iter().flatten() {
        composition
            .open_region(&DaemonId::new(text(region, "daemon")), TabId::new(text(region, "tab")));
    }
    // Which tab is on screen, when a case cares. Without one the window shows the first it
    // holds, which is what a launch onto a machine already holding tabs does.
    if let Some(tab) = given.get("showingTab").and_then(Value::as_str) {
        composition.show(&TabId::new(tab));
    }

    let showing = read_showing(given)?;
    Ok(Roster::of(&composition, |daemon| worlds.get(daemon), &showing))
}

#[test]
fn an_unknown_pane_is_listed_without_a_terminal() {
    use zeno_core::mirror::backend::PaneKind;

    let pane = json!({"id": "p1", "kind": null});
    let roster = built(&json!({
        "daemons": [{"id": "local", "world": "laptop"}],
        "worlds": {"laptop": {
            "panes": [pane],
            "tabs": [{"id": "t1", "root": "p1"}],
        }},
    }))
    .unwrap();
    let row = &roster.tabs().next().unwrap().panes[0];
    assert_eq!(row.key.pane.as_str(), "p1");
    assert_eq!(row.kind, PaneKind::Unknown);

    let pane = read_pane(&pane);
    assert_eq!(pane.require_terminal(), Err("pane p1 has an unknown kind".to_string()));
}

#[test]
fn a_canvas_roster_label_uses_its_name_or_title() {
    for (name, title, beside, label) in [
        (None, "Build log", "Build log", "otter · Build log"),
        (Some("Release"), "Build log", "Release", "Release"),
        (Some(""), "Build log", "Build log", "otter · Build log"),
        (None, "", "", "otter"),
    ] {
        let roster = built(&json!({
            "daemons": [{"id": "local", "world": "laptop"}],
            "worlds": {"laptop": {
                "panes": [{
                    "id": "p1", "name": name, "callsign": "otter", "cwd": "/src/zeno",
                    "canvas": {"revision": 1, "kind": "markdown", "title": title},
                }],
                "tabs": [{"id": "t1", "root": "p1"}],
            }},
        }))
        .unwrap();
        let row = &roster.tabs().next().unwrap().panes[0];
        assert_eq!(row.callsign.as_deref(), Some("otter"));
        assert_eq!(row.beside_callsign, beside, "{name:?}, {title:?}");
        assert_eq!(row.label, label, "{name:?}, {title:?}");
    }
}

#[test]
fn a_pane_is_labelled_by_the_title_its_type_gives_it() {
    let rows = json!({ "content": "rows" });
    let shell = json!({ "title": "amterp@mac:~/src/zeno" });
    let agent = json!({ "title": "Fix the build", "agent": "claude" });
    let canvas = json!({ "canvas": { "revision": 1, "kind": "markdown", "title": "Report" } });
    for (holds, name, title, label) in [
        (&rows, None, Some("Files"), "otter · Files"),
        (&rows, Some("Notes"), Some("Files"), "Notes"),
        (&rows, None, None, "otter"),
        (&shell, None, Some("3 failed"), "otter · 3 failed"),
        (&shell, Some("Tests"), Some("3 failed"), "Tests"),
        (&shell, None, Some(" "), "otter · zeno"),
        (&shell, None, None, "otter · zeno"),
        (&agent, None, Some("3 failed"), "otter · zeno · claude"),
        (&canvas, None, Some("Draft"), "otter · Draft"),
        (&canvas, None, None, "otter · Report"),
    ] {
        let mut pane = json!({ "id": "p1", "callsign": "otter", "cwd": "/src/zeno" });
        for (field, value) in holds.as_object().unwrap() {
            pane[field] = value.clone();
        }
        for (field, value) in [("name", name), ("typeTitle", title)] {
            if let Some(value) = value {
                pane[field] = json!(value);
            }
        }
        let roster = built(&json!({
            "daemons": [{"id": "local", "world": "laptop"}],
            "worlds": {"laptop": {"panes": [pane], "tabs": [{"id": "t1", "root": "p1"}]}},
        }))
        .unwrap();
        let row = &roster.tabs().next().unwrap().panes[0];
        assert_eq!(row.label, label);
        assert_eq!(row.type_title.as_deref(), title.filter(|title| !title.trim().is_empty()));
        let task = (holds == &agent).then_some("Fix the build");
        assert_eq!(row.subtitle.as_deref(), task, "{label}");
    }
}

#[test]
fn a_chord_is_the_same_whatever_has_already_been_pressed() {
    // The whole of kan a_2LSUoy7dd, quantified over every tab a press could have named rather
    // than pinned in one window. The corpus cases show the values; this shows that no value
    // among them depends on the gesture, which is the property they would each go on passing
    // without if the armed tab crept back into what a row draws.
    let corpus = Conformance::load("roster.json");
    let mut compared = 0;
    for case in &corpus.cases {
        let Ok(roster) = built(&case.given) else { continue };
        let rest = Numbering::of(None, &roster);
        for armed in roster.tabs() {
            let half = Numbering::of(Some(&armed.id), &roster);
            for tab in roster.tabs() {
                assert_eq!(
                    rest.chord_on_tab(tab),
                    half.chord_on_tab(tab),
                    "in `{}`, naming {} moved the chord on tab {}",
                    case.name,
                    armed.id,
                    tab.id
                );
                for pane in &tab.panes {
                    assert_eq!(
                        rest.chord_on_pane(tab, pane),
                        half.chord_on_pane(tab, pane),
                        "in `{}`, naming {} moved the chord on pane {}",
                        case.name,
                        armed.id,
                        pane.key
                    );
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 0, "no corpus case builds a window, so nothing was compared");
}

#[test]
fn a_machine_keeps_its_color_from_one_release_to_the_next() {
    // Pinned as values rather than compared with each other, because what has to hold is that
    // a machine somebody has learned to recognize by its color keeps it after an update - a
    // test that only checked two calls agreed would pass across a change of hash.
    let none = BTreeMap::new();
    let color = |name: &str| machine_color(&DaemonId::new(name), &none).to_string();
    assert_eq!(color("local"), "#e5484d");
    assert_eq!(color("devenv"), "#8d9440");

    // Six names landing on six colors, so no entry in the palette is out of reach.
    let spread: BTreeSet<String> =
        ["box", "dev3", "dev2", "ci", "local", "devenv"].into_iter().map(color).collect();
    assert_eq!(spread.len(), 6, "some color is never drawn: {spread:?}");
}

#[test]
fn a_color_the_config_file_chose_beats_the_one_drawn_from_the_name() {
    let devenv = DaemonId::new("devenv");
    let chosen = Rgb::parse("#123456").expect("a color");
    let colors = BTreeMap::from([(devenv.clone(), chosen)]);
    assert_eq!(machine_color(&devenv, &colors), chosen);
    assert_eq!(
        machine_color(&DaemonId::new("local"), &colors).to_string(),
        "#e5484d",
        "choosing one machine's color moved another's"
    );
}

/// One tab, as a line.
///
/// A line rather than an object because order and numbering are most of what these cases are
/// about, and a list of readable lines shows a wrong order at a glance where a list of objects
/// hides it.
fn describe_tab(tab: &RosterTab) -> String {
    let daemons: Vec<String> = tab.daemons.iter().map(ToString::to_string).collect();
    format!(
        "{} on={} place={} label={:?}{} {}",
        tab.id,
        daemons.join("+"),
        tab.place,
        tab.label,
        described("given-name", tab.given_name.as_deref()),
        if tab.on_screen { "on-screen" } else { "off-screen" }
    )
}

/// An optional part of a line, printed only when it says something.
///
/// Most rows have neither a name somebody typed nor a second line, so printing both always
/// would put `given-name="" subtitle=""` on every line of every case here and bury what each
/// one is actually about.
fn described(key: &str, value: Option<&str>) -> String {
    value.map(|value| format!(" {key}={value:?}")).unwrap_or_default()
}

/// One pane, as a line, with the tab it sits under.
///
/// The tab is printed even though the nesting already says it, so that a case can be read
/// without counting rows back up to the heading it belongs to.
fn describe_pane(tab: &RosterTab, pane: &RosterPane, directories: bool) -> String {
    format!(
        "{} place={} tab={} label={:?}{}{}{}{}{}{} {}{}{}{}",
        pane.key,
        pane.place,
        tab.id,
        pane.label,
        described("subtitle", pane.subtitle.as_deref()),
        described("given-name", pane.given_name.as_deref()),
        described("name", pane.name.as_deref()),
        described("callsign", pane.callsign.as_deref()),
        // Only beside a word, since without one it is the label again.
        described("beside-callsign", pane.callsign.as_ref().map(|_| pane.beside_callsign.as_str())),
        described("directory", directories.then_some(pane.directory.as_str())),
        if pane.on_screen { "on-screen" } else { "off-screen" },
        if pane.quiet { " quiet" } else { "" },
        pane.parent.as_ref().map(|parent| format!(" parent={parent}")).unwrap_or_default(),
        pane.under.as_ref().map(|under| format!(" under={under}")).unwrap_or_default()
    )
}

/// The numbered chords a case presses, and what each one reached.
///
/// A sequence rather than one press, because a press means one thing or
/// another depending on what the press before it did - so a case pressing once could only ever
/// pin half the scheme. The line for each press says what it landed on *and* what the chords
/// name afterwards, which is the pair a person driving this has to be able to predict.
///
/// Run through the same [`Numbering::of`] and [`Landing::named`] the window runs on. A driver
/// that tracked the armed tab its own way would be a second implementation of the one thing
/// these cases exist to pin.
fn read_presses(
    given: &Value,
    roster: &Roster,
) -> Result<Option<(Vec<String>, Numbering)>, CaseError> {
    let Some(asked) = given.get("numbered") else { return Ok(None) };

    let mut named = None;
    let mut landed = Vec::new();
    for press in asked.get("press").and_then(Value::as_array).into_iter().flatten() {
        let place = press
            .as_u64()
            .and_then(|place| usize::try_from(place).ok())
            .ok_or_else(|| CaseError::new("`press` holds something that is not a place"))?;
        let numbering = Numbering::of(named.as_ref(), roster);
        let landing = roster.numbered(&numbering, place);
        landed.push(describe_press(place, &numbering, landing.as_ref()));
        named = landing.and_then(|landing| landing.named());
    }
    // Where the presses left the window, which is the at-rest numbering for a case that made
    // none. Handed back rather than dropped so the chords below are read off the same walk.
    Ok(Some((landed, Numbering::of(named.as_ref(), roster))))
}

/// What reaches every row, as a line each, tabs with their panes indented under them.
///
/// The nesting is repeated from the `tabs` and `panes` lines above because these are read as a
/// column: a pane's chord starts with its tab's press, and a list that made a reader count rows
/// back up to see that would hide exactly the mistake worth catching.
///
/// A row nothing reaches says so in words rather than being left out, so that a case can see
/// *which* row it was - a pane past the ninth in its tab and a pane in a tab past the ninth are
/// both empty, and they are different bugs.
fn describe_chords(roster: &Roster, numbering: &Numbering) -> Vec<String> {
    let mut lines = Vec::new();
    for tab in roster.tabs() {
        lines.push(format!("{} {}", tab.id, spelled(numbering.chord_on_tab(tab))));
        for pane in &tab.panes {
            lines.push(format!("  {} {}", pane.key, spelled(numbering.chord_on_pane(tab, pane))));
        }
    }
    lines
}

/// One chord, as the keys somebody presses to make it.
fn spelled(chord: Chord) -> String {
    let presses: Vec<String> =
        [chord.tab, chord.pane].into_iter().flatten().map(|at| format!("⌘{at}")).collect();
    if presses.is_empty() { "nothing".to_string() } else { presses.join(" ") }
}

/// One press, as a line: what was being counted, what it reached, and what it left armed.
fn describe_press(place: usize, numbering: &Numbering, landing: Option<&Landing<'_>>) -> String {
    let counting = match numbering {
        Numbering::Panes => "panes".to_string(),
        Numbering::Tabs => "tabs".to_string(),
        Numbering::PanesIn(tab) => format!("panes in {tab}"),
    };
    match landing {
        Some(Landing::Pane(pane)) => format!("⌘{place} of {counting} → pane {}", pane.key),
        Some(Landing::Tab(tab, pane)) => {
            format!("⌘{place} of {counting} → tab {} landing on {}", tab.id, pane.key)
        }
        None => format!("⌘{place} of {counting} → nothing"),
    }
}

/// The step a case asks for, or none for a case that is only about the list.
///
/// `from` is named outright rather than taken from whichever region has focus, so that a case
/// can start from a tab nothing is showing - which is the interesting half, since the whole
/// point of stepping tabs is reaching the ones no region has.
fn read_step(given: &Value) -> Result<Option<(Option<TabId>, TabStep)>, CaseError> {
    let Some(step) = given.get("step") else { return Ok(None) };
    let named = text(step, "direction");
    let direction = TabStep::parse(&named).ok_or_else(|| {
        CaseError::new(format!("`{named}` is not a tab step - write `next` or `previous`"))
    })?;
    let from = step.get("from").and_then(Value::as_str).map(TabId::new);
    Ok(Some((from, direction)))
}

fn read_showing(given: &Value) -> Result<BTreeSet<PaneKey>, CaseError> {
    given
        .get("showing")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| {
            let text = entry
                .as_str()
                .ok_or_else(|| CaseError::new("`showing` holds something that is not a pane"))?;
            let (daemon, pane) = text.split_once('/').ok_or_else(|| {
                CaseError::new(format!("`{text}` names no daemon - write a pane `local/w1:p1`"))
            })?;
            Ok(PaneKey { daemon: DaemonId::new(daemon), pane: PaneId::new(pane) })
        })
        .collect()
}

/// A row of the agent list for the walk's tests: `id` on `local`, listed under `under` when that
/// is a helper's parent.
fn list_pane(id: &str, under: Option<&str>, helper_order: usize) -> RosterPane {
    let roster = built(&json!({
        "daemons": [{"id": "local", "world": "laptop"}],
        "worlds": {"laptop": {
            "panes": [{"id": id}],
            "tabs": [{"id": "t1", "root": id}],
        }},
    }))
    .unwrap();
    let mut pane = roster.tabs().next().unwrap().panes[0].clone();
    pane.under = under.map(PaneId::new);
    pane.helper_order = helper_order;
    pane
}

fn list_tab(id: &str, place: usize, panes: Vec<RosterPane>) -> RosterTab {
    RosterTab {
        color: None,
        id: TabId::new(id),
        folded: false,
        zoomed_pane_ids: Vec::new(),
        tab_tile_count: panes.len(),
        daemons: vec![DaemonId::new("local")],
        place,
        label: String::new(),
        on_screen: false,
        given_name: None,
        panes,
    }
}

/// Every pane the walk visits from `start`, stepping `direction` until it comes back.
fn walked(roster: &Roster, start: &str, direction: TabStep) -> Vec<String> {
    let mut at = PaneKey::new(&DaemonId::new("local"), &PaneId::new(start));
    let mut seen = Vec::new();
    for _ in 0..20 {
        let next = roster.step_in_list(Some(&at), direction).expect("a row to step to");
        seen.push(next.key.pane.to_string());
        if next.key.pane.as_str() == start {
            return seen;
        }
        at = next.key.clone();
    }
    panic!("the walk from {start} never came back to it: {seen:?}");
}

/// Two tabs of two, the first pane of the second having made two helpers, one of which made a
/// third; the helpers in a tab of their own the list does not caption, and one pane hidden.
fn list_roster() -> Roster {
    Roster {
        quick_terminal: None,
        window_floating: Vec::new(),
        tabs: vec![
            list_tab("t1", 1, vec![list_pane("a", None, 0), list_pane("b", None, 0)]),
            list_tab("t2", 2, vec![list_pane("c", None, 0), list_pane("d", None, 0)]),
            list_tab(
                "th",
                0,
                vec![
                    list_pane("h2", Some("c"), 2),
                    list_pane("h1", Some("c"), 1),
                    list_pane("g1", Some("c"), 3),
                ],
            ),
        ],
        machines: Vec::new(),
        hidden: vec![list_tab("tx", 0, vec![list_pane("x", None, 0)])],
    }
}

#[test]
fn the_list_walk_goes_down_every_tab_and_wraps() {
    let roster = list_roster();
    assert_eq!(walked(&roster, "a", TabStep::Next), ["b", "c", "d", "a"]);
    assert_eq!(walked(&roster, "a", TabStep::Previous), ["d", "c", "b", "a"]);
}

#[test]
fn the_list_walk_skips_panes_excluded_from_the_sidebar() {
    let mut roster = list_roster();
    roster.tabs[0].panes[1].show_in_sidebar = Some(false);
    roster.tabs[1].panes[0].helpers_open = true;
    roster.tabs[2].panes[1].show_in_sidebar = Some(false);
    let mut floating = list_pane("floating", None, 0);
    floating.show_in_sidebar = Some(false);
    roster.window_floating.push(floating);
    assert_eq!(walked(&roster, "a", TabStep::Next), ["c", "h2", "g1", "d", "a"]);
    assert_eq!(walked(&roster, "a", TabStep::Previous), ["d", "g1", "h2", "c", "a"]);
}

#[test]
fn the_list_walk_lands_on_helpers_only_where_the_list_shows_them() {
    let mut roster = list_roster();
    roster.tabs[1].panes[0].helpers_open = true;
    assert_eq!(
        walked(&roster, "b", TabStep::Next),
        ["c", "h1", "h2", "g1", "d", "a", "b"],
        "an open parent's helpers follow it in the order they were made, a helper's own among them"
    );

    roster.tabs[1].panes[0].helpers_open = false;
    let from = |id: &str, direction| {
        roster
            .step_in_list(Some(&PaneKey::new(&DaemonId::new("local"), &PaneId::new(id))), direction)
            .map(|pane| pane.key.pane.to_string())
    };
    assert_eq!(from("h2", TabStep::Next).as_deref(), Some("d"), "past the parent's row");
    assert_eq!(from("h2", TabStep::Previous).as_deref(), Some("c"), "back to the parent's row");
}

#[test]
fn the_list_walk_steps_over_a_folded_tab_and_the_hidden_panes() {
    let mut roster = list_roster();
    roster.tabs[0].folded = true;
    assert_eq!(walked(&roster, "c", TabStep::Next), ["d", "c"]);
    let from = |id: &str, direction| {
        roster
            .step_in_list(Some(&PaneKey::new(&DaemonId::new("local"), &PaneId::new(id))), direction)
            .map(|pane| pane.key.pane.to_string())
    };
    assert_eq!(from("a", TabStep::Next).as_deref(), Some("c"), "on from the folded pane's place");
    assert_eq!(from("x", TabStep::Next).as_deref(), Some("c"), "hidden panes are last, and wrap");
    assert_eq!(from("x", TabStep::Previous).as_deref(), Some("d"));
}

#[test]
fn the_list_walk_from_nowhere_starts_at_the_end_it_came_from() {
    let roster = list_roster();
    let first = roster.step_in_list(None, TabStep::Next).map(|pane| pane.key.pane.to_string());
    let last = roster.step_in_list(None, TabStep::Previous).map(|pane| pane.key.pane.to_string());
    assert_eq!((first.as_deref(), last.as_deref()), (Some("a"), Some("d")));
    let gone = PaneKey::new(&DaemonId::new("local"), &PaneId::new("closed"));
    assert_eq!(
        roster.step_in_list(Some(&gone), TabStep::Next).map(|pane| pane.key.pane.as_str()),
        Some("a")
    );
    assert!(Roster::default().step_in_list(None, TabStep::Next).is_none());
}
