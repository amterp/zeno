use std::collections::BTreeMap;
use std::sync::Arc;

use mlua::{Lua, Table, Value};
use serde::{Deserialize, Serialize};
use zeno_verbs::Verb;

use crate::convert::json_to_lua;
use crate::plugin::{Shared, located};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workspace {
    pub windows: Vec<Window>,
    pub focused_window: Option<String>,
    pub focused_pane: Option<String>,
    pub displays: Vec<Display>,
    /// How far each sized pane's text is from the configured size, in points. None where no
    /// workspace is kept.
    pub font_size_offsets: Option<BTreeMap<String, i32>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Window {
    pub id: String,
    pub title: Option<String>,
    pub open: bool,
    pub active_tab: Option<String>,
    pub frame: Option<Frame>,
    pub display: Option<String>,
    pub full_screen: bool,
    pub sidebar: bool,
    pub sidebar_width_points: Option<f64>,
    pub floating: Vec<WindowFloat>,
    #[serde(skip)]
    pub tabs: Vec<Tab>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatScope {
    Tab,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    #[serde(rename = "x")]
    pub x_fraction: f64,
    #[serde(rename = "y")]
    pub y_fraction: f64,
    #[serde(rename = "w")]
    pub width_fraction: f64,
    #[serde(rename = "h")]
    pub height_fraction: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WindowFloat {
    pub pane: String,
    pub daemon: String,
    pub rect: Rect,
    pub minimized: bool,
    pub order: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneFloat {
    pub scope: FloatScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimized: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tab {
    pub id: String,
    pub window: String,
    pub name: Option<String>,
    pub color: Option<String>,
    pub zoomed: Vec<String>,
    /// The tab's tiled panes as a tree of splits. Absent while it has no tiled pane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<Layout>,
}

/// One node of a tab's tree of tiled panes, in the shape `zeno window --json` gives a tab's
/// `layout`: a pane on the machine running it, or a split of two nodes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Layout {
    Pane {
        pane: String,
        daemon: String,
    },
    Split {
        axis: Axis,
        /// The first child's share of the split.
        ratio: f64,
        first: Box<Layout>,
        second: Box<Layout>,
    },
}

/// How a split lays its two children out: `columns` side by side, `rows` one above the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    Columns,
    Rows,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum Change {
    WindowNew {
        tab: Option<String>,
        machine: Option<String>,
    },
    WindowClose {
        window: String,
    },
    WindowForget {
        window: String,
    },
    WindowFocus {
        window: String,
    },
    WindowSetFrame {
        window: String,
        frame: Frame,
        display: Option<String>,
    },
    WindowSetSidebar {
        window: String,
        shown: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width_points: Option<f64>,
    },
    TabNew {
        window: Option<String>,
        machine: Option<String>,
        run: Option<String>,
        directory: Option<String>,
        name: Option<String>,
        focus: bool,
        pane: Option<String>,
    },
    TabFocus {
        tab: String,
    },
    TabReorder {
        tab: String,
        window: Option<String>,
        before: Option<String>,
        after: Option<String>,
        index: Option<u32>,
    },
    TabRename {
        tab: String,
        name: Option<String>,
    },
    TabColor {
        tab: String,
        color: Option<String>,
    },
    TabClose {
        tab: String,
    },
    TabHide {
        tab: String,
    },
    TabZoom {
        tab: String,
        panes: Vec<String>,
    },
    TabUnzoom {
        tab: String,
    },
    PaneFocus {
        pane: String,
    },
    PaneMove {
        pane: String,
        tab: Option<String>,
        window: Option<String>,
        split: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        floating: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect: Option<Rect>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimized: Option<bool>,
        /// The pane to go beside, on the `split` side of it. With no `split` the two trade
        /// places in one tab, and across tabs the moved pane lands to the right of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        onto: Option<String>,
        /// Into a tab of its own, made in the window that shows the pane.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        new_tab: bool,
        /// What to call the tab `new_tab` makes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Moves the divider nearest `pane` toward `direction`, or evens out the splits around it.
    PaneResize {
        pane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<String>,
        /// The share of the split's length the divider moves. Absent is the usual step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_fraction: Option<f64>,
        /// `tab`, `row` or `column`: which splits around the pane are evened out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equalize: Option<String>,
    },
    PaneSetRect {
        pane: String,
        rect: Rect,
    },
    PaneSetFontSize {
        pane: String,
        size: FontSize,
    },
    /// Shows the person a group's conversation, in the pane that has it or a new one.
    MsgOpen {
        group: String,
        hidden: bool,
        #[serde(flatten)]
        placement: crate::host::NewPlacement,
    },
    /// Closes a conversation's pane, named by its group or by itself. The person stays in the
    /// group.
    MsgClose {
        group: Option<String>,
        pane: Option<String>,
    },
    /// Several changes the workstation applies as one: checked whole before any takes effect,
    /// with the workspace's own state (frames, sidebars, focus, tab order) written once.
    Batch {
        changes: Vec<Change>,
    },
}

/// What a pane's text size becomes: points from the configured size, or one of
/// [`FontSizeChange::READABLE`](zeno_core::composition::FontSizeChange::READABLE).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FontSize {
    OffsetPoints(i32),
    Step(String),
}

impl Change {
    pub fn verb(&self) -> Verb {
        match self {
            Self::WindowNew { .. } => Verb::WindowNew,
            Self::WindowClose { .. } => Verb::WindowClose,
            Self::WindowForget { .. } => Verb::WindowForget,
            Self::WindowFocus { .. } => Verb::WindowFocus,
            Self::WindowSetFrame { .. } => Verb::WindowSetFrame,
            Self::WindowSetSidebar { .. } => Verb::WindowSetSidebar,
            Self::TabNew { .. } => Verb::TabNew,
            Self::TabFocus { .. } => Verb::TabFocus,
            Self::TabReorder { .. } => Verb::TabReorder,
            Self::TabRename { .. } => Verb::TabRename,
            Self::TabColor { .. } => Verb::TabColor,
            Self::TabClose { .. } => Verb::TabClose,
            Self::TabHide { .. } => Verb::TabHide,
            Self::TabZoom { .. } => Verb::TabZoom,
            Self::TabUnzoom { .. } => Verb::TabUnzoom,
            Self::PaneFocus { .. } => Verb::PaneFocus,
            Self::PaneMove { .. } => Verb::PaneMove,
            Self::PaneSetRect { .. } => Verb::PaneSetRect,
            Self::PaneResize { .. } => Verb::PaneResize,
            Self::PaneSetFontSize { .. } => Verb::PaneSetFontSize,
            Self::MsgOpen { .. } => Verb::MsgOpen,
            Self::MsgClose { .. } => Verb::MsgClose,
            Self::Batch { .. } => Verb::WorkspaceBatch,
        }
    }

    pub fn pane(&self) -> Option<&str> {
        match self {
            Self::PaneFocus { pane }
            | Self::PaneMove { pane, .. }
            | Self::PaneResize { pane, .. }
            | Self::PaneSetRect { pane, .. }
            | Self::PaneSetFontSize { pane, .. } => Some(pane),
            _ => None,
        }
    }

    /// The change with the group it names, if it names one, as `named` gives it.
    #[must_use]
    pub fn naming_group(mut self, named: impl FnOnce(&str) -> String) -> Change {
        if let Self::MsgOpen { group, .. } | Self::MsgClose { group: Some(group), .. } = &mut self {
            *group = named(group);
        }
        self
    }

    pub fn target(&self) -> String {
        match self {
            Self::WindowNew { tab, machine } => format!(
                "{}\n{}",
                tab.as_deref().unwrap_or_default(),
                machine.as_deref().unwrap_or_default()
            ),
            Self::WindowClose { window }
            | Self::WindowForget { window }
            | Self::WindowFocus { window }
            | Self::WindowSetFrame { window, .. }
            | Self::WindowSetSidebar { window, .. } => window.clone(),
            Self::TabNew { window, machine, .. } => format!(
                "{}\n{}",
                window.as_deref().unwrap_or_default(),
                machine.as_deref().unwrap_or_default()
            ),
            Self::TabFocus { tab }
            | Self::TabReorder { tab, .. }
            | Self::TabRename { tab, .. }
            | Self::TabColor { tab, .. }
            | Self::TabClose { tab }
            | Self::TabHide { tab }
            | Self::TabZoom { tab, .. }
            | Self::TabUnzoom { tab } => tab.clone(),
            Self::PaneFocus { pane }
            | Self::PaneMove { pane, .. }
            | Self::PaneResize { pane, .. }
            | Self::PaneSetRect { pane, .. }
            | Self::PaneSetFontSize { pane, .. } => pane.clone(),
            Self::MsgOpen { group, .. } => group.clone(),
            Self::MsgClose { group, pane } => {
                group.as_ref().or(pane.as_ref()).cloned().unwrap_or_default()
            }
            // Each change's verb with its target, so that one operation name used for two
            // different batches is two different works.
            Self::Batch { changes } => changes
                .iter()
                .map(|change| format!("{} {}", change.verb(), change.target()))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    #[serde(rename = "x")]
    pub x_points: f64,
    #[serde(rename = "y")]
    pub y_points: f64,
    #[serde(rename = "w")]
    pub width_points: f64,
    #[serde(rename = "h")]
    pub height_points: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Display {
    pub id: String,
    pub name: String,
    pub frame: Option<Frame>,
    pub visible_frame: Option<Frame>,
    pub scale: f64,
    pub primary: bool,
}

impl Workspace {
    fn window(&self, id: Option<&str>) -> Option<&Window> {
        match id {
            Some(id) => self.windows.iter().find(|window| window.id == id),
            None => self.focused_window(),
        }
    }

    fn focused_window(&self) -> Option<&Window> {
        let id = self.focused_window.as_deref()?;
        self.windows.iter().find(|window| window.id == id && window.open)
    }
}

impl Window {
    fn active_tab(&self) -> Option<&Tab> {
        let id = self.active_tab.as_deref()?;
        self.tabs.iter().find(|tab| tab.id == id)
    }
}

fn to_lua(lua: &Lua, record: impl Serialize) -> mlua::Result<Value> {
    let json = serde_json::to_value(record).map_err(mlua::Error::external)?;
    json_to_lua(lua, &json)
}

pub(crate) fn register(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let this = Arc::clone(shared);
    raw.set("windows", located(lua, move |lua, ()| to_lua(lua, &this.world().workspace.windows))?)?;

    let this = Arc::clone(shared);
    raw.set(
        "focused_window",
        located(lua, move |lua, ()| to_lua(lua, this.world().workspace.focused_window()))?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "tabs",
        located(lua, move |lua, window: Option<String>| {
            let world = this.world();
            let tabs = world.workspace.window(window.as_deref()).map_or(&[][..], |w| &w.tabs);
            to_lua(lua, tabs)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "active_tab",
        located(lua, move |lua, window: Option<String>| {
            let world = this.world();
            let tab = world.workspace.window(window.as_deref()).and_then(Window::active_tab);
            to_lua(lua, tab)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "focused_pane",
        located(lua, move |lua, ()| {
            let world = this.world();
            let pane = world.workspace.focused_pane.as_deref().and_then(|id| {
                world.panes.iter().find(|pane| {
                    pane.record.pane == id
                        && (!pane.record.hidden
                            || pane
                                .floating
                                .as_ref()
                                .is_some_and(|float| float.scope == FloatScope::Window))
                })
            });
            to_lua(lua, pane.map(Arc::as_ref))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "pane_font_size",
        located(lua, move |_, id: String| {
            let world = this.world();
            let live = world.panes.iter().any(|pane| pane.record.pane == id);
            let sizes = world.workspace.font_size_offsets.as_ref().filter(|_| live);
            Ok(sizes.map(|sizes| sizes.get(&id).copied().unwrap_or(0)))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "displays",
        located(lua, move |lua, ()| to_lua(lua, &this.world().workspace.displays))?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_batches_with_the_same_targets_and_different_verbs_are_different_work() {
        let hide = Change::Batch {
            changes: vec![Change::WindowSetSidebar {
                window: "window-1".into(),
                shown: false,
                width_points: None,
            }],
        };
        let focus =
            Change::Batch { changes: vec![Change::WindowFocus { window: "window-1".into() }] };
        assert_ne!(hide.target(), focus.target());
    }
}
