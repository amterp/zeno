//! The workspace as the daemon keeps it on disk, in `<socket stem>.workspace.json`.
//!
//! The file follows the rules of the session's state file (`persist.rs`): a field added later
//! gets `#[serde(default)]`, no field is renamed, and any other change raises
//! [`SCHEMA_VERSION`]. A file from a newer daemon is left as it is, and a damaged one is moved
//! aside.
//!
//! Intent and never observation, as the app's own arrangement files are: the screens a shell
//! reported are not in it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeno_core::composition::{
    Daemon, DaemonId, Endpoint, Frame, PaneKey, Presentation, SavedRegion, SavedTab, WindowName,
};
use zeno_core::mirror::backend::{PaneId, TabId};

use super::state::{FloatingBounds, Parts, WindowFloatingEntry, WindowRecord, WorkspaceState};
use crate::persist;

pub(crate) const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    schema_version: u32,
    workspace_rev: u64,
    daemons: Vec<StoredDaemon>,
    focused_window: Option<String>,
    font_sizes: Vec<StoredFontSize>,
    removed: Vec<StoredRemoved>,
    departed_parts: Vec<StoredDeparted>,
    windows: Vec<StoredWindow>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredDaemon {
    id: String,
    endpoint: StoredEndpoint,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredEndpoint {
    Local { socket_path: Option<String> },
    Ssh { host: String, options: Vec<String>, socket_path: Option<String> },
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredFontSize {
    daemon: String,
    pane: String,
    offset_points: i32,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredRemoved {
    tab: String,
    pane: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredDeparted {
    tab: String,
    daemon: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredWindow {
    window_id: String,
    title: Option<String>,
    tabs: Vec<StoredTab>,
    active_tab: Option<String>,
    presentation: StoredPresentation,
    display_id: Option<String>,
    last_focused_at_ms: i64,
    floating: Vec<StoredFloat>,
    open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    focused_float: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredTab {
    id: String,
    regions: Vec<StoredRegion>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredRegion {
    daemon: String,
    weight: Option<f32>,
    pane: Option<String>,
    keyboard: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools, reason = "independent window settings")]
struct StoredPresentation {
    sidebar: bool,
    sidebar_width_points: f64,
    frame_points: Option<StoredFrame>,
    full_screen: bool,
    hidden_collapsed: bool,
    folded_tabs: Vec<String>,
    needs_you_folded: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredFrame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredFloat {
    pane_id: String,
    daemon: String,
    bounds: StoredBounds,
    minimized: bool,
    z_order: u32,
    rev: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[expect(clippy::struct_field_names, reason = "each name carries its unit")]
struct StoredBounds {
    x_fraction: f32,
    y_fraction: f32,
    width_fraction: f32,
    height_fraction: f32,
}

impl Stored {
    fn of(state: &WorkspaceState) -> Stored {
        let parts = state.parts();
        Stored {
            schema_version: SCHEMA_VERSION,
            workspace_rev: parts.workspace_rev,
            daemons: parts.daemons.iter().map(stored_daemon).collect(),
            focused_window: parts.focused_window.as_ref().map(ToString::to_string),
            font_sizes: parts
                .font_sizes
                .entries()
                .map(|(pane, offset_points)| StoredFontSize {
                    daemon: pane.daemon.to_string(),
                    pane: pane.pane.to_string(),
                    offset_points,
                })
                .collect(),
            removed: parts
                .removed
                .iter()
                .map(|(tab, pane)| StoredRemoved { tab: tab.to_string(), pane: pane.to_string() })
                .collect(),
            departed_parts: parts
                .departed_parts
                .iter()
                .map(|(tab, daemon)| StoredDeparted {
                    tab: tab.to_string(),
                    daemon: daemon.to_string(),
                })
                .collect(),
            windows: parts.windows.iter().map(stored_window).collect(),
        }
    }

    fn into_parts(self) -> Parts {
        Parts {
            workspace_rev: self.workspace_rev,
            daemons: self.daemons.into_iter().map(daemon).collect(),
            windows: self.windows.into_iter().map(window).collect(),
            focused_window: self.focused_window.map(WindowName::new),
            font_sizes: self
                .font_sizes
                .into_iter()
                .map(|size| {
                    let pane = PaneKey::new(&DaemonId::new(size.daemon), &PaneId::new(size.pane));
                    (pane, size.offset_points)
                })
                .collect(),
            removed: self
                .removed
                .into_iter()
                .map(|removed| (TabId::new(removed.tab), PaneId::new(removed.pane)))
                .collect(),
            departed_parts: self
                .departed_parts
                .into_iter()
                .map(|departed| (TabId::new(departed.tab), DaemonId::new(departed.daemon)))
                .collect(),
            displays: Vec::new(),
        }
    }
}

fn stored_daemon(daemon: &Daemon) -> StoredDaemon {
    let endpoint = match &daemon.endpoint {
        Endpoint::Local { socket_path } => {
            StoredEndpoint::Local { socket_path: socket_path.clone() }
        }
        Endpoint::Ssh { host, options, socket_path } => StoredEndpoint::Ssh {
            host: host.clone(),
            options: options.clone(),
            socket_path: socket_path.clone(),
        },
    };
    StoredDaemon { id: daemon.id.to_string(), endpoint }
}

fn daemon(stored: StoredDaemon) -> Daemon {
    let endpoint = match stored.endpoint {
        StoredEndpoint::Local { socket_path } => Endpoint::Local { socket_path },
        StoredEndpoint::Ssh { host, options, socket_path } => {
            Endpoint::Ssh { host, options, socket_path }
        }
    };
    Daemon { id: DaemonId::new(stored.id), endpoint }
}

fn stored_window(record: &WindowRecord) -> StoredWindow {
    let presentation = &record.presentation;
    StoredWindow {
        window_id: record.window_id.to_string(),
        title: record.title.clone(),
        tabs: record
            .tabs
            .iter()
            .map(|tab| StoredTab {
                id: tab.id.to_string(),
                regions: tab
                    .regions
                    .iter()
                    .map(|region| StoredRegion {
                        daemon: region.daemon.to_string(),
                        weight: region.weight,
                        pane: region.pane.as_ref().map(ToString::to_string),
                        keyboard: region.keyboard,
                    })
                    .collect(),
            })
            .collect(),
        active_tab: record.active_tab.as_ref().map(ToString::to_string),
        presentation: StoredPresentation {
            sidebar: presentation.sidebar,
            sidebar_width_points: presentation.sidebar_width,
            frame_points: presentation.frame.map(|frame| StoredFrame {
                x: frame.x,
                y: frame.y,
                width: frame.width,
                height: frame.height,
            }),
            full_screen: presentation.full_screen,
            hidden_collapsed: presentation.hidden_collapsed,
            folded_tabs: presentation.folded_tabs.iter().map(ToString::to_string).collect(),
            needs_you_folded: presentation.needs_you_folded,
        },
        display_id: record.display_id.clone(),
        last_focused_at_ms: record.last_focused_at_ms,
        open: record.open,
        focused_float: record.focused_float.as_ref().map(ToString::to_string),
        floating: record
            .floating
            .iter()
            .map(|entry| StoredFloat {
                pane_id: entry.pane_id.to_string(),
                daemon: entry.daemon.to_string(),
                bounds: StoredBounds {
                    x_fraction: entry.bounds.x_fraction,
                    y_fraction: entry.bounds.y_fraction,
                    width_fraction: entry.bounds.width_fraction,
                    height_fraction: entry.bounds.height_fraction,
                },
                minimized: entry.minimized,
                z_order: entry.z_order,
                rev: entry.rev,
            })
            .collect(),
    }
}

fn window(stored: StoredWindow) -> WindowRecord {
    let presentation = stored.presentation;
    WindowRecord {
        window_id: WindowName::new(stored.window_id),
        title: stored.title,
        tabs: stored
            .tabs
            .into_iter()
            .map(|tab| SavedTab {
                id: TabId::new(tab.id),
                regions: tab
                    .regions
                    .into_iter()
                    .map(|region| SavedRegion {
                        daemon: DaemonId::new(region.daemon),
                        weight: region.weight,
                        pane: region.pane.map(PaneId::new),
                        keyboard: region.keyboard,
                    })
                    .collect(),
            })
            .collect(),
        active_tab: stored.active_tab.map(TabId::new),
        presentation: Presentation {
            sidebar: presentation.sidebar,
            sidebar_width: presentation.sidebar_width_points,
            frame: presentation.frame_points.map(|frame| Frame {
                x: frame.x,
                y: frame.y,
                width: frame.width,
                height: frame.height,
            }),
            full_screen: presentation.full_screen,
            hidden_collapsed: presentation.hidden_collapsed,
            folded_tabs: presentation.folded_tabs.into_iter().map(TabId::new).collect(),
            needs_you_folded: presentation.needs_you_folded,
        },
        display_id: stored.display_id,
        last_focused_at_ms: stored.last_focused_at_ms,
        open: stored.open,
        focused_float: stored.focused_float.map(PaneId::new),
        floating: stored
            .floating
            .into_iter()
            .map(|entry| WindowFloatingEntry {
                pane_id: PaneId::new(entry.pane_id),
                daemon: DaemonId::new(entry.daemon),
                bounds: FloatingBounds {
                    x_fraction: entry.bounds.x_fraction,
                    y_fraction: entry.bounds.y_fraction,
                    width_fraction: entry.bounds.width_fraction,
                    height_fraction: entry.bounds.height_fraction,
                },
                minimized: entry.minimized,
                z_order: entry.z_order,
                rev: entry.rev,
            })
            .collect(),
    }
}

/// The file beside a daemon's socket: `~/.zeno/daemon/<install>.workspace.json`.
pub(crate) fn path_for(socket: &Path) -> PathBuf {
    socket.with_extension("workspace.json")
}

/// What a daemon found where its workspace is kept.
#[derive(Debug, PartialEq)]
pub(crate) enum Loaded {
    State(WorkspaceState),
    /// Written by a newer daemon, in a format this one cannot read.
    Newer(u32),
    /// Not a file this daemon could have written.
    Corrupt(String),
    /// There, and not readable.
    Unreadable(String),
}

pub(crate) fn load(path: &Path) -> Loaded {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Loaded::State(WorkspaceState::default())
                }
                _ => Loaded::Unreadable(error.to_string()),
            }
        }
        Err(error) => Loaded::Unreadable(error.to_string()),
    }
}

fn parse(bytes: &[u8]) -> Loaded {
    #[derive(Deserialize)]
    struct Versioned {
        schema_version: u32,
    }
    // The version first, on its own: a newer daemon's file may not parse as this one's at all,
    // and must still be told apart from a damaged one.
    let version = match serde_json::from_slice::<Versioned>(bytes) {
        Ok(versioned) => versioned.schema_version,
        Err(error) => return Loaded::Corrupt(error.to_string()),
    };
    if version > SCHEMA_VERSION {
        return Loaded::Newer(version);
    }
    let stored = match serde_json::from_slice::<Stored>(bytes) {
        Ok(stored) => stored,
        Err(error) => return Loaded::Corrupt(error.to_string()),
    };
    match WorkspaceState::from_parts(stored.into_parts()) {
        Ok(state) => Loaded::State(state),
        Err(refused) => Loaded::Corrupt(refused.to_string()),
    }
}

/// The bytes a state is kept as. Two states with the same bytes differ only in what is never
/// written down.
pub(crate) fn encode(state: &WorkspaceState) -> std::io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(&Stored::of(state)).map_err(std::io::Error::other)
}

pub(crate) fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    persist::replace(path, bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use zeno_core::composition::FontSizes;

    use super::super::state::DisplayInfo;
    use super::*;

    /// A state with every field set to something other than its default.
    pub(crate) fn full() -> WorkspaceState {
        let local = DaemonId::new("local");
        let devenv = DaemonId::new("devenv");
        let first = WindowRecord {
            window_id: WindowName::new("window-1"),
            title: Some("Zeno work".to_string()),
            tabs: vec![
                SavedTab {
                    id: TabId::new("t1w3r07bsd"),
                    regions: vec![
                        SavedRegion {
                            daemon: local.clone(),
                            weight: Some(0.5),
                            pane: Some(PaneId::new("p1w3r07bsd")),
                            keyboard: true,
                        },
                        SavedRegion {
                            daemon: devenv.clone(),
                            weight: Some(0.5),
                            pane: None,
                            keyboard: false,
                        },
                    ],
                },
                SavedTab {
                    id: TabId::new("t2ve6eydan"),
                    regions: vec![SavedRegion {
                        daemon: local.clone(),
                        weight: None,
                        pane: Some(PaneId::new("p2ve6eydan")),
                        keyboard: true,
                    }],
                },
            ],
            active_tab: Some(TabId::new("t2ve6eydan")),
            presentation: Presentation {
                sidebar: false,
                sidebar_width: 260.0,
                frame: Some(Frame { x: 40.0, y: 60.0, width: 1400.0, height: 900.0 }),
                full_screen: true,
                hidden_collapsed: true,
                folded_tabs: [TabId::new("t1w3r07bsd")].into_iter().collect(),
                needs_you_folded: true,
            },
            display_id: Some("display-1".to_string()),
            last_focused_at_ms: 1_765_650_000_000,
            floating: vec![WindowFloatingEntry {
                pane_id: PaneId::new("p3scratch00"),
                daemon: devenv.clone(),
                bounds: FloatingBounds {
                    x_fraction: 0.25,
                    y_fraction: 0.125,
                    width_fraction: 0.5,
                    height_fraction: 0.75,
                },
                minimized: true,
                z_order: 2,
                rev: 5,
            }],
            open: true,
            focused_float: None,
        };
        let second = WindowRecord {
            open: false,
            presentation: Presentation::default().with_hidden_collapsed(false),
            ..WindowRecord::new(WindowName::new("window-2"))
        };
        WorkspaceState::from_parts(Parts {
            workspace_rev: 7,
            daemons: vec![
                Daemon { id: local.clone(), endpoint: Endpoint::Local { socket_path: None } },
                Daemon {
                    id: devenv.clone(),
                    endpoint: Endpoint::Ssh {
                        host: "devenv".to_string(),
                        options: vec!["-p".to_string(), "2222".to_string()],
                        socket_path: Some("/run/zeno/daemon.sock".to_string()),
                    },
                },
            ],
            windows: vec![first, second],
            focused_window: Some(WindowName::new("window-1")),
            font_sizes: [(PaneKey::new(&local, &PaneId::new("p1w3r07bsd")), 3)]
                .into_iter()
                .collect::<FontSizes>(),
            removed: vec![(TabId::new("t1w3r07bsd"), PaneId::new("p9gone0000"))],
            departed_parts: vec![(TabId::new("t1w3r07bsd"), devenv)],
            displays: Vec::new(),
        })
        .expect("a sound state")
    }

    #[test]
    fn the_first_version_of_the_file_still_loads() {
        let loaded = parse(include_bytes!("../../tests/fixtures/workspace-v1.json"));

        assert_eq!(loaded, Loaded::State(full()));
    }

    #[test]
    fn a_state_reads_back_as_it_was_written() {
        let state = full();

        let bytes = encode(&state).expect("encodes");

        assert_eq!(parse(&bytes), Loaded::State(state));
    }

    #[test]
    fn the_screens_a_shell_reported_are_never_written() {
        let mut state = full();
        let frame = Frame { x: 0.0, y: 0.0, width: 1728.0, height: 1117.0 };
        state
            .set_displays(vec![DisplayInfo {
                display_id: "display-1".to_string(),
                name: "Built-in Retina Display".to_string(),
                frame,
                visible_frame: frame,
                scale: 2.0,
                primary: true,
            }])
            .expect("set displays");

        let bytes = encode(&state).expect("encodes");

        let text = String::from_utf8(bytes.clone()).expect("JSON is text");
        assert!(!text.contains("displays"), "{text}");
        assert!(!text.contains("Built-in Retina Display"), "{text}");
        let Loaded::State(read) = parse(&bytes) else { panic!("the file reads back") };
        assert!(read.parts().displays.is_empty());
        assert_eq!(read.workspace_rev(), state.workspace_rev());
    }

    #[test]
    fn a_file_from_a_newer_daemon_is_told_from_a_damaged_one() {
        assert_eq!(parse(br#"{"schema_version": 2, "shape": "unknown"}"#), Loaded::Newer(2));
        assert!(matches!(parse(b"{"), Loaded::Corrupt(_)));
        assert!(matches!(parse(br#"{"schema_version": 1}"#), Loaded::Corrupt(_)));
    }

    #[test]
    fn a_file_whose_state_breaks_a_rule_is_damaged() {
        let mut stored = Stored::of(&full());
        let tab = StoredTab { id: "t2ve6eydan".to_string(), regions: Vec::new() };
        stored.windows[1].tabs.push(tab);
        let bytes = serde_json::to_vec(&stored).expect("encodes");

        assert_eq!(parse(&bytes), Loaded::Corrupt("tab t2ve6eydan is in two windows".to_string()));
    }

    #[test]
    fn no_file_is_an_empty_workspace() {
        let nowhere = std::env::temp_dir()
            .join(format!("zeno-workspace-none-{}", std::process::id()))
            .join("daemon.workspace.json");

        assert_eq!(load(&nowhere), Loaded::State(WorkspaceState::default()));
    }
}
