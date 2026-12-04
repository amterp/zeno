//! Geometry shared by the daemon and the window.

use serde::{Deserialize, Serialize};

use crate::intent::Side;
use crate::mirror::backend::PaneId;

#[derive(Debug, Clone, PartialEq)]
pub struct TileLocation {
    pub neighbours: Vec<PaneId>,
    pub side: Side,
    pub ratio: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FloatingPane<Machine> {
    pub pane: PaneId,
    pub daemon: Machine,
    pub bounds: Bounds,
    pub minimized: bool,
    pub tiled: Option<TileLocation>,
}

impl<Machine> FloatingPane<Machine> {
    pub fn with_daemon<Other>(&self, daemon: Other) -> FloatingPane<Other> {
        FloatingPane {
            pane: self.pane.clone(),
            daemon,
            bounds: self.bounds,
            minimized: self.minimized,
            tiled: self.tiled.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Float(Bounds),
    Tile,
    Bounds(Bounds),
    Minimized(bool),
    StackPosition(StackPosition),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackPosition {
    Front,
    Back,
}

impl StackPosition {
    pub fn index(self, pane_count: usize) -> usize {
        match self {
            Self::Front => pane_count - 1,
            Self::Back => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub bounds: Bounds,
    pub minimized: bool,
    pub stack_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub x_fraction: f32,
    pub y_fraction: f32,
    pub width_fraction: f32,
    pub height_fraction: f32,
}

impl Bounds {
    pub const CENTERED: Self =
        Self { x_fraction: 0.15, y_fraction: 0.15, width_fraction: 0.7, height_fraction: 0.7 };

    pub fn is_inside_tab(self) -> bool {
        let Self { x_fraction, y_fraction, width_fraction, height_fraction } = self;
        x_fraction >= 0.0
            && y_fraction >= 0.0
            && width_fraction > 0.0
            && height_fraction > 0.0
            && x_fraction + width_fraction <= 1.0
            && y_fraction + height_fraction <= 1.0
    }
}
