//! Geometry shared by the daemon and the window.

use serde::{Deserialize, Serialize};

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
