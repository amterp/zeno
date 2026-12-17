//! Geometry shared by the daemon and the window.

use serde::{Deserialize, Serialize};

use crate::intent::Side;
use crate::mirror::backend::PaneId;
use crate::resize;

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

    /// Moves the right or bottom edge by a share of the area the pane floats over.
    #[must_use]
    pub fn resized(mut self, side: Side, fraction: Option<f32>) -> Self {
        let (origin_fraction, size_fraction) = match side {
            Side::Left | Side::Right => (self.x_fraction, &mut self.width_fraction),
            Side::Up | Side::Down => (self.y_fraction, &mut self.height_fraction),
        };
        let min_fraction = size_fraction.min(resize::NEAREST_EDGE);
        let max_fraction = 1.0 - origin_fraction;
        *size_fraction = (*size_fraction + resize::signed_step(side, fraction))
            .clamp(min_fraction, max_fraction.max(*size_fraction));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Bounds =
        Bounds { x_fraction: 0.25, y_fraction: 0.125, width_fraction: 0.5, height_fraction: 0.625 };

    #[test]
    fn a_resize_moves_one_edge_by_a_share_of_the_window() {
        for (side, width_fraction, height_fraction) in [
            (Side::Left, 0.375, 0.625),
            (Side::Right, 0.625, 0.625),
            (Side::Up, 0.5, 0.5),
            (Side::Down, 0.5, 0.75),
        ] {
            assert_eq!(
                BOUNDS.resized(side, Some(0.125)),
                Bounds { width_fraction, height_fraction, ..BOUNDS }
            );
        }
        assert_eq!(
            BOUNDS.resized(Side::Right, None),
            Bounds { width_fraction: BOUNDS.width_fraction + resize::DEFAULT_STEP, ..BOUNDS }
        );
    }

    #[test]
    fn a_resize_stops_at_the_window_edge_and_minimum_size() {
        for (side, width_fraction, height_fraction) in [
            (Side::Left, resize::NEAREST_EDGE, 0.625),
            (Side::Right, 0.75, 0.625),
            (Side::Up, 0.5, resize::NEAREST_EDGE),
            (Side::Down, 0.5, 0.875),
        ] {
            let resized = BOUNDS.resized(side, Some(1.0)).resized(side, Some(1.0));
            assert_eq!(resized, Bounds { width_fraction, height_fraction, ..BOUNDS });
            assert!(resized.is_inside_tab());
            assert_eq!(resized.resized(side, None), resized);
        }
    }

    #[test]
    fn a_narrow_float_can_grow_from_below_the_keyboard_minimum() {
        let narrow = Bounds { x_fraction: 0.875, width_fraction: 0.0625, ..BOUNDS };
        assert_eq!(narrow.resized(Side::Left, None), narrow);
        assert_eq!(
            narrow.resized(Side::Right, Some(0.125)),
            Bounds { width_fraction: 0.125, ..narrow }
        );
    }
}
