use std::collections::BTreeMap;

use muster_core::floating::Bounds;
use muster_daemon_proto as proto;
use proto::floating_pane::Member;
use serde::{Deserialize, Serialize};

use crate::session::{node_from_record, node_record, side, valid_name, valid_ratio};
use crate::tree::{Neighbours, Node};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Layout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) root: Option<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) floating: Vec<FloatingPane>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) float_edits: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FloatingPane {
    pane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    daemon: Option<String>,
    #[serde(flatten)]
    pub(crate) placement: FloatingPlacement,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FloatingPlacement {
    pub(crate) bounds: Bounds,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) minimized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tiled: Option<Neighbours>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct FloatingLocation {
    pub(crate) placement: FloatingPlacement,
    index: usize,
}

impl FloatingLocation {
    pub(crate) fn record(&self, pane: &str) -> (proto::FloatingPane, u32) {
        let float = FloatingPane {
            pane: pane.to_string(),
            daemon: None,
            placement: self.placement.clone(),
        };
        (float.record(), u32::try_from(self.index).unwrap_or(u32::MAX))
    }
}

pub(crate) fn tile_record(tiled: &Neighbours) -> proto::TileLocation {
    use crate::tree::Side;
    proto::TileLocation {
        leaves: tiled.leaves.clone(),
        side: match tiled.side {
            Side::Left => proto::Side::Left,
            Side::Right => proto::Side::Right,
            Side::Up => proto::Side::Up,
            Side::Down => proto::Side::Down,
        }
        .into(),
        ratio: tiled.ratio,
    }
}

impl Layout {
    pub(crate) fn from_record(
        root: Option<&proto::Node>,
        floating: Option<proto::FloatingPanes>,
    ) -> Result<Self, String> {
        if root.is_none() && floating.is_none() {
            return Err("the request carries no layout".to_string());
        }
        let floating = floating.unwrap_or_default();
        Ok(Self {
            root: root.map(node_from_record).transpose()?,
            floating: floating
                .panes
                .into_iter()
                .map(FloatingPane::from_record)
                .collect::<Result<_, _>>()?,
            float_edits: floating.local_edits.into_iter().collect(),
        })
    }

    pub(crate) fn root_record(&self) -> Option<proto::Node> {
        self.root.as_ref().map(node_record)
    }

    pub(crate) fn floating_record(&self) -> Option<proto::FloatingPanes> {
        (!self.floating.is_empty() || !self.float_edits.is_empty()).then(|| proto::FloatingPanes {
            panes: self.floating.iter().map(FloatingPane::record).collect(),
            local_edits: self.float_edits.clone().into_iter().collect(),
        })
    }

    pub(crate) fn local_members(&self) -> Vec<&str> {
        let mut panes = self.local_tiles();
        panes.extend(
            self.floating
                .iter()
                .filter(|pane| pane.daemon.is_none())
                .map(|pane| pane.pane.as_str()),
        );
        panes
    }

    pub(crate) fn local_tiles(&self) -> Vec<&str> {
        self.root.as_ref().map_or_else(Vec::new, Node::panes)
    }

    pub(crate) fn members(&self) -> Vec<&str> {
        let mut leaves = self.root.as_ref().map_or_else(Vec::new, Node::leaves);
        leaves.extend(self.floating.iter().map(|pane| pane.pane.as_str()));
        leaves
    }

    pub(crate) fn holds(&self, pane: &str) -> bool {
        self.has_local_tile(pane) || self.float_index(pane).is_some()
    }

    pub(crate) fn has_local_tile(&self, pane: &str) -> bool {
        self.root.as_ref().is_some_and(|root| root.contains(pane))
    }

    pub(crate) fn has_tile(&self, pane: &str) -> bool {
        self.root.as_ref().is_some_and(|root| root.has_leaf(pane))
    }

    pub(crate) fn has_foreign(&self) -> bool {
        self.root.as_ref().is_some_and(Node::has_foreign)
            || self.floating.iter().any(|pane| pane.daemon.is_some())
    }

    pub(crate) fn float_index(&self, pane: &str) -> Option<usize> {
        self.floating.iter().position(|entry| entry.daemon.is_none() && entry.pane == pane)
    }

    pub(crate) fn float_location(&self, pane: &str) -> Option<FloatingLocation> {
        let index = self.float_index(pane)?;
        Some(FloatingLocation { placement: self.floating[index].placement.clone(), index })
    }

    pub(crate) fn neighbours(&self, pane: &str) -> Option<Neighbours> {
        self.root.as_ref()?.neighbours(pane)
    }

    pub(crate) fn tile(&mut self, pane: &str, neighbours: Option<&Neighbours>) {
        match &mut self.root {
            Some(root) => {
                if !neighbours.is_some_and(|neighbours| root.put_back(pane, neighbours)) {
                    root.append_column(pane);
                }
            }
            None => self.root = Some(Node::Pane(pane.to_string())),
        }
    }

    pub(crate) fn float(&mut self, pane: &str, bounds: Bounds, tiled: Option<Neighbours>) {
        self.floating.push(FloatingPane {
            pane: pane.to_string(),
            daemon: None,
            placement: FloatingPlacement { bounds, minimized: false, tiled },
        });
    }

    pub(crate) fn restore_float(&mut self, pane: &str, location: &FloatingLocation) {
        let index = location.index.min(self.floating.len());
        self.floating.insert(
            index,
            FloatingPane {
                pane: pane.to_string(),
                daemon: None,
                placement: location.placement.clone(),
            },
        );
    }

    pub(crate) fn remove(&mut self, pane: &str) {
        self.float_edits.remove(pane);
        if let Some(index) = self.float_index(pane) {
            self.floating.remove(index);
        } else if let Some(root) = self.root.take() {
            self.root = root.without(pane).0;
        }
    }

    pub(crate) fn validate_floating(&self) -> Result<(), String> {
        let members = self.members();
        if self
            .float_edits
            .iter()
            .any(|(pane, revision)| *revision == 0 || !members.contains(&pane.as_str()))
        {
            return Err("a floating revision names no pane in this tab".to_string());
        }
        for entry in &self.floating {
            valid_name("pane", &entry.pane)?;
            if let Some(daemon) = &entry.daemon
                && (daemon.is_empty() || daemon.chars().any(char::is_control))
            {
                return Err("a foreign floating pane has no valid machine name".to_string());
            }
            entry.placement.validate(&entry.pane)?;
        }
        Ok(())
    }
}

impl FloatingPlacement {
    pub(crate) fn validate(&self, pane: &str) -> Result<(), String> {
        if !self.bounds.is_inside_tab() {
            return Err(format!("floating bounds for {pane} must fit inside the tab"));
        }
        if let Some(tiled) = &self.tiled {
            valid_ratio(tiled.ratio)?;
            let mut seen = std::collections::HashSet::new();
            for leaf in &tiled.leaves {
                valid_name("pane", leaf)?;
                if leaf == pane || !seen.insert(leaf) {
                    return Err(format!("invalid tiled neighbours for {pane}"));
                }
            }
        }
        Ok(())
    }
}

impl FloatingPane {
    fn from_record(record: proto::FloatingPane) -> Result<Self, String> {
        let (pane, daemon) = match record.member {
            Some(Member::Pane(pane)) => (pane, None),
            Some(Member::Foreign(foreign)) => (foreign.pane, Some(foreign.daemon)),
            None => return Err("a floating pane has no member".to_string()),
        };
        let tiled = record
            .tiled
            .map(|tiled| {
                let side = side(tiled.side).ok_or_else(|| "invalid tiled side".to_string())?;
                Ok::<_, String>(Neighbours { leaves: tiled.leaves, side, ratio: tiled.ratio })
            })
            .transpose()?;
        let bounds =
            bounds(record.bounds.ok_or_else(|| "a floating pane has no bounds".to_string())?)?;
        Ok(Self {
            pane,
            daemon,
            placement: FloatingPlacement { bounds, minimized: record.minimized, tiled },
        })
    }

    fn record(&self) -> proto::FloatingPane {
        let member = self.daemon.as_ref().map_or_else(
            || Member::Pane(self.pane.clone()),
            |daemon| {
                Member::Foreign(proto::Foreign { pane: self.pane.clone(), daemon: daemon.clone() })
            },
        );
        let tiled = self.placement.tiled.as_ref().map(tile_record);
        let Bounds { x_fraction, y_fraction, width_fraction, height_fraction } =
            self.placement.bounds;
        proto::FloatingPane {
            member: Some(member),
            bounds: Some(proto::FloatingBounds {
                x_fraction,
                y_fraction,
                width_fraction,
                height_fraction,
            }),
            minimized: self.placement.minimized,
            tiled,
        }
    }
}

pub(crate) fn bounds(bounds: proto::FloatingBounds) -> Result<Bounds, String> {
    let proto::FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction } = bounds;
    let bounds = Bounds { x_fraction, y_fraction, width_fraction, height_fraction };
    bounds
        .is_inside_tab()
        .then_some(bounds)
        .ok_or_else(|| "floating bounds must fit inside the tab".to_string())
}
