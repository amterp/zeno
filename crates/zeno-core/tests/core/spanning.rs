//! One tree over a tab spanning machines, from the copy each machine keeps. Cases and their
//! reasoning live in corpus/conformance/spanning.json.

use std::collections::{BTreeMap, BTreeSet};

use crate::support::backend::{read_copy, text};
use conformance::{Conformance, fields};
use serde_json::{Value, json};
use zeno_core::composition::DaemonId;
use zeno_core::equalize::Evenly;
use zeno_core::intent::{Branch, Side};
use zeno_core::mirror::backend::{PaneId, SplitAxis};
use zeno_core::spanning::{self, Change, Divider, Merged, Part, SpanNode, Spot, Write};

#[test]
fn spanning_conformance() {
    let corpus = Conformance::load("spanning.json");

    let ran = corpus.run(|given| {
        let parts: Vec<Part> =
            given.get("parts").and_then(Value::as_array).into_iter().flatten().map(part).collect();
        let settled: BTreeMap<DaemonId, bool> = given
            .get("settled")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(daemon, settled)| (DaemonId::new(daemon), settled.as_bool().unwrap_or_default()))
            .collect();
        if let Some(arriving) = given.get("arriving") {
            return Ok(fields([(
                "departed",
                Some(json!(spanning::departed(&part(arriving), &parts))),
            )]));
        }
        if let Some(path) = given.get("divider").and_then(Value::as_str) {
            let divider = spanning::side_by_side_divider(&parts, &read_turns(path));
            return Ok(fields([(
                "divider",
                Some(json!(divider.map(|divider| match divider {
                    Divider::Column { left } => format!("column {left}"),
                    Divider::Within { daemon, path } => format!("within {daemon} {}", turns(&path)),
                }))),
            )]));
        }
        let merged: Result<Option<Merged>, String> = match given
            .get("change")
            .and_then(Value::as_str)
        {
            Some(change) => spanning::rearrange(&parts, &settled, &read_change(change)).map(Some),
            None => Ok(spanning::merge(&parts, &settled)),
        };
        let merged = match merged {
            Ok(merged) => merged,
            Err(refused) => return Ok(fields([("refused", Some(json!(refused)))])),
        };
        let drawn = given.get("drawn").and_then(Value::as_bool).unwrap_or_default().then(|| {
            merged
                .as_ref()
                .and_then(|merged| {
                    let tree = merged.tree.as_ref()?;
                    let drawable = spanning::drawable(tree, &parts, &settled);
                    spanning::drawn(tree, &|pane| drawable.contains(pane))
                })
                .map_or(Value::Null, |drawn| json!(drawn_line(&drawn, &parts)))
        });
        Ok(fields([
            ("drawn", drawn),
            (
                "tree",
                Some(
                    merged
                        .as_ref()
                        .and_then(|merged| merged.tree.as_ref())
                        .map_or(Value::Null, |tree| json!(tree.to_string())),
                ),
            ),
            (
                "zoomed",
                Some(
                    merged
                        .as_ref()
                        .and_then(|merged| merged.zoomed.first())
                        .map_or(Value::Null, |zoomed| json!(zoomed.as_str())),
                ),
            ),
            (
                "writes",
                Some(json!(
                    merged
                        .iter()
                        .flat_map(|merged| &merged.writes)
                        .map(described)
                        .collect::<Vec<String>>()
                )),
            ),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn a_float_only_part_rejoins_the_tab_and_catches_up() {
    use zeno_core::floating::{Bounds, FloatingPane};
    let first = DaemonId::new("laptop");
    let second = DaemonId::new("devenv");
    let tiled = PaneId::new("a");
    let floating = PaneId::new("b");
    let on_laptop = FloatingPane {
        pane: floating.clone(),
        daemon: Some(second.to_string()),
        bounds: Bounds::CENTERED,
        minimized: true,
        tiled: None,
    };
    let laptop = Part {
        daemon: first.clone(),
        copy: zeno_core::mirror::backend::CopyLayout {
            root: Some(zeno_core::mirror::backend::CopyNode::Own(tiled.clone())),
            floating: vec![on_laptop.clone()],
            ..Default::default()
        },
        zoomed: Vec::new(),
        generation: 3,
        local_float_revision: 0,
        holds: BTreeSet::from([PaneId::new("a")]),
        weight: 1.0,
        writable: true,
        supports_floats: true,
    };
    let mut old = on_laptop.with_daemon(None);
    old.minimized = false;
    let devenv = Part {
        daemon: second.clone(),
        copy: zeno_core::mirror::backend::CopyLayout {
            root: Some(zeno_core::mirror::backend::CopyNode::Foreign {
                pane: PaneId::new("a"),
                daemon: first.to_string(),
            }),
            floating: vec![old],
            ..Default::default()
        },
        zoomed: Vec::new(),
        generation: 2,
        local_float_revision: 0,
        holds: BTreeSet::from([floating]),
        weight: 1.0,
        writable: true,
        supports_floats: true,
    };
    assert!(!spanning::departed(&devenv, std::slice::from_ref(&laptop)));
    let down = BTreeMap::from([(first.clone(), true), (second.clone(), false)]);
    let while_down = spanning::merge(std::slice::from_ref(&laptop), &down).unwrap();
    assert_eq!(while_down.floating, [on_laptop.with_daemon(second.clone())]);
    let up = BTreeMap::from([(first, true), (second.clone(), true)]);
    let parts = [laptop, devenv];
    let rejoined = spanning::merge(&parts, &up).unwrap();
    assert_eq!(rejoined.tree, while_down.tree);
    assert_eq!(rejoined.floating, while_down.floating);
    assert_eq!(rejoined.writes.len(), 1);
    let catch_up = &rejoined.writes[0];
    assert_eq!(catch_up.daemon, second);
    assert_eq!(catch_up.generation, 3);
    assert_eq!(catch_up.layout.floating, [on_laptop.with_daemon(None)]);

    let resized = spanning::rearrange(
        &parts,
        &up,
        &Change::Resize { pane: on_laptop.pane, side: Side::Right, fraction: Some(0.125) },
    )
    .unwrap();
    assert_eq!(resized.tree, rejoined.tree);
    assert_eq!(resized.writes.len(), parts.len());
    for write in resized.writes {
        let old = &rejoined.floating[0];
        let float = &write.layout.floating[0];
        assert_eq!(float.pane, old.pane);
        assert_eq!(float.minimized, old.minimized);
        assert_eq!(
            float.bounds,
            Bounds { width_fraction: old.bounds.width_fraction + 0.125, ..old.bounds }
        );
        assert_eq!(write.generation, 4);
    }
}

#[test]
fn a_tiny_first_share_keeps_a_valid_return_ratio_when_floated() {
    let laptop = part(&json!({"daemon": "laptop", "generation": 1,
        "copy": "[a|~b@devenv 0.00000001]", "holds": ["a"]}));
    let devenv = part(&json!({"daemon": "devenv", "generation": 1,
        "copy": "[~a@laptop|b 0.00000001]", "holds": ["b"]}));
    let pane = PaneId::new("a");
    let change = Change::Floating {
        pane: pane.clone(),
        change: zeno_core::floating::Change::Float(zeno_core::floating::Bounds::CENTERED),
    };
    let parts = [laptop, devenv];
    let floated = spanning::rearrange(&parts, &BTreeMap::new(), &change).unwrap();
    let ratio = floated.floating[0].tiled.as_ref().unwrap().ratio;
    assert!(ratio > 0.0 && ratio < 1.0);
    let parts = parts
        .into_iter()
        .zip(floated.writes)
        .map(|(part, write)| Part { copy: write.layout, generation: write.generation, ..part })
        .collect::<Vec<_>>();
    let change = Change::Floating { pane, change: zeno_core::floating::Change::Tile };
    let tiled = spanning::rearrange(&parts, &BTreeMap::new(), &change).unwrap();
    assert!(
        matches!(tiled.tree, Some(SpanNode::Split { ratio, .. }) if ratio > 0.0 && ratio < 1.0)
    );
}

/// A pane floats above its tab's tree, so nothing can go beside it and it has no place to trade.
/// One machine refuses both in the same words.
#[test]
fn a_floating_pane_is_refused_as_floating_rather_than_missing() {
    let pane = PaneId::new("a");
    let parts = [
        part(&json!({"daemon": "laptop", "generation": 1,
            "copy": "[a|~x@devenv 0.5]", "holds": ["a"]})),
        part(&json!({"daemon": "devenv", "generation": 1,
            "copy": "[~a@laptop|x 0.5]", "holds": ["x"]})),
    ];
    let settled = BTreeMap::new();
    let float = Change::Floating {
        pane,
        change: zeno_core::floating::Change::Float(zeno_core::floating::Bounds::CENTERED),
    };
    let floated = spanning::rearrange(&parts, &settled, &float).unwrap();
    let parts = parts
        .into_iter()
        .zip(floated.writes)
        .map(|(part, write)| Part { copy: write.layout, generation: write.generation, ..part })
        .collect::<Vec<_>>();
    let refused =
        |change: &str| spanning::rearrange(&parts, &settled, &read_change(change)).unwrap_err();

    assert_eq!(
        refused("place n@devenv beside a right"),
        "a is floating; split beside a tiled pane"
    );
    assert_eq!(refused("swap x a"), "a is floating; only tiled panes can swap split positions");
}

#[test]
fn a_tiled_copy_on_an_older_daemon_needs_no_floating_edit_record() {
    let pane = PaneId::new("a");
    let mut laptop = part(&json!({"daemon": "laptop", "generation": 2,
        "copy": "[a|~b@devenv 0.5]", "holds": ["a"]}));
    laptop.copy.float_edits.insert(pane, 2);
    let mut devenv = part(&json!({"daemon": "devenv", "generation": 2,
        "copy": "[~a@laptop|b 0.5]", "holds": ["b"]}));
    devenv.supports_floats = false;
    let parts = [laptop, devenv];
    let settled = BTreeMap::new();
    assert!(spanning::merge(&parts, &settled).unwrap().writes.is_empty());
    let edited =
        spanning::rearrange(&parts, &settled, &Change::Ratio { path: Vec::new(), ratio: 0.25 })
            .unwrap();
    assert_eq!(edited.writes[0].layout.float_edits.len(), 1);
    assert!(edited.writes[1].layout.float_edits.is_empty());
}

/// A tree as a window draws it, spelled as [`SpanNode`] is, with a pane no part runs - drawn
/// unreachable in its place - marked `?`.
fn drawn_line(tree: &SpanNode, parts: &[Part]) -> String {
    match tree {
        SpanNode::Pane { pane, daemon } if spanning::held(parts, pane) => {
            format!("{pane}@{daemon}")
        }
        SpanNode::Pane { pane, daemon } => format!("?{pane}@{daemon}"),
        SpanNode::Split { axis, ratio, first, second } => {
            let axis = match axis {
                SplitAxis::Columns => "columns",
                SplitAxis::Rows => "rows",
            };
            format!("{axis}({}, {}@{ratio})", drawn_line(first, parts), drawn_line(second, parts))
        }
    }
}

fn part(given: &Value) -> Part {
    Part {
        daemon: DaemonId::new(text(given, "daemon")),
        copy: zeno_core::mirror::backend::CopyLayout::tiled(read_copy(&text(given, "copy"))),
        zoomed: given.get("zoomed").and_then(Value::as_str).map(PaneId::new).into_iter().collect(),
        local_float_revision: 0,
        generation: given.get("generation").and_then(Value::as_u64).unwrap_or_default(),
        holds: given
            .get("holds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(PaneId::new)
            .collect::<BTreeSet<PaneId>>(),
        #[expect(clippy::cast_possible_truncation, reason = "a weight is a small share")]
        weight: given.get("weight").and_then(Value::as_f64).unwrap_or(1.0) as f32,
        writable: given.get("writable").and_then(Value::as_bool).unwrap_or(true),
        supports_floats: true,
    }
}

/// `devenv 2<-1 <copy>`: where it goes, the generation it leaves, the one it was worked out
/// from, and the copy, with the zoom after it when there is one.
fn described(write: &Write) -> String {
    let zoomed = write.zoomed.first().map(|zoomed| format!(" zoomed {zoomed}")).unwrap_or_default();
    format!(
        "{} {}<-{} {}{zoomed}",
        write.daemon,
        write.generation,
        write.based_on,
        write.layout.root.as_ref().expect("a tiled fixture")
    )
}

/// A change as the cases spell one: `ratio <turns> <ratio>`, with the turns `first,second` from the
/// root and `-` for the root itself; `resize <pane> <side> [fraction]`; `swap <pane> <with>`;
/// `zoom <pane>`; `remove <pane>`; `even <pane> <tab|row|column>`; `place <pane>@<daemon> beside <pane> <side>
/// [ratio]` and `place <pane>@<daemon> column`.
fn read_change(text: &str) -> Change {
    let words: Vec<&str> = text.split_whitespace().collect();
    let number = |word: &str| word.parse::<f32>().expect("a number");
    match words.as_slice() {
        ["ratio", turns, ratio] => Change::Ratio { path: read_turns(turns), ratio: number(ratio) },
        ["resize", pane, side, rest @ ..] => Change::Resize {
            pane: PaneId::new(*pane),
            side: Side::parse(side).expect("a side"),
            fraction: rest.first().map(|fraction| number(fraction)),
        },
        ["swap", pane, with] => Change::Swap { pane: PaneId::new(*pane), with: PaneId::new(*with) },
        ["zoom", pane] => Change::Zoom { pane: PaneId::new(*pane) },
        ["remove", pane] => Change::Remove { pane: PaneId::new(*pane) },
        ["even", pane, evenly] => Change::Even {
            pane: PaneId::new(*pane),
            evenly: Evenly::parse(evenly).expect("a scope"),
        },
        ["place", placed, at @ ..] => {
            let (pane, daemon) = placed.split_once('@').expect("a pane placed names its machine");
            let at = match at {
                ["beside", near, side, rest @ ..] => Spot::Beside {
                    pane: PaneId::new(*near),
                    side: Side::parse(side).expect("a side"),
                    ratio: rest.first().map(|ratio| number(ratio)),
                },
                ["column"] => Spot::Column,
                _ => panic!("{text} places a pane nowhere"),
            };
            Change::Place {
                pane: PaneId::new(pane),
                daemon: DaemonId::new(daemon),
                at,
                join_zoom: false,
            }
        }
        _ => panic!("{text} is not a change"),
    }
}

/// Turns as the cases spell them: `first,second` from the root, and `-` for the root itself.
fn read_turns(text: &str) -> Vec<Branch> {
    text.split(',')
        .filter(|turn| *turn != "-")
        .map(|turn| match turn {
            "first" => Branch::First,
            "second" => Branch::Second,
            other => panic!("{other} is not a turn"),
        })
        .collect()
}

fn turns(path: &[Branch]) -> String {
    if path.is_empty() {
        return "-".to_string();
    }
    path.iter()
        .map(|turn| match turn {
            Branch::First => "first",
            Branch::Second => "second",
        })
        .collect::<Vec<_>>()
        .join(",")
}
