use crate::{FloatingBounds, StackPosition, pane_request, placement};

pub fn bounds_record(bounds: zeno_core::floating::Bounds) -> FloatingBounds {
    let zeno_core::floating::Bounds { x_fraction, y_fraction, width_fraction, height_fraction } =
        bounds;
    FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction }
}

pub fn read_bounds(bounds: FloatingBounds) -> zeno_core::floating::Bounds {
    let FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction } = bounds;
    zeno_core::floating::Bounds { x_fraction, y_fraction, width_fraction, height_fraction }
}

pub fn floating_placement(
    tab: &str,
    anchor: Option<&str>,
    bounds: zeno_core::floating::Bounds,
) -> placement::Where {
    let floating = Some(bounds_record(bounds));
    if let Some(pane) = anchor {
        placement::Where::Beside(placement::Beside {
            pane: pane.to_string(),
            floating,
            ..Default::default()
        })
    } else {
        placement::Where::NewTab(placement::NewTab {
            tab: tab.to_string(),
            floating,
            ..Default::default()
        })
    }
}

pub fn floating_request(
    pane: String,
    tab: Option<String>,
    change: zeno_core::floating::Change,
) -> pane_request::Request {
    use pane_request::set_floating::{Change, Tile};
    use zeno_core::floating::Change as Asked;
    let change = match change {
        Asked::Float(bounds) => Change::Float(bounds_record(bounds)),
        Asked::Tile => Change::Tile(Tile {}),
        Asked::Bounds(bounds) => Change::Bounds(bounds_record(bounds)),
        Asked::Minimized(minimized) => Change::Minimized(minimized),
        Asked::StackPosition(zeno_core::floating::StackPosition::Front) => {
            Change::StackPosition(StackPosition::Front.into())
        }
        Asked::StackPosition(zeno_core::floating::StackPosition::Back) => {
            Change::StackPosition(StackPosition::Back.into())
        }
    };
    pane_request::Request::SetFloating(pane_request::SetFloating {
        pane,
        tab,
        change: Some(change),
    })
}
