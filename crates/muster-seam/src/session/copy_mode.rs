//! Per-pane keyboard copy-mode state held in the seam.
//!
//! Row contents read from a terminal surface pass through here on demand and are never written
//! to the run log. Stale entries are dropped whenever a pane closes, moves to another window,
//! loses its bridge, its machine disconnects, or its window closes.

use std::collections::BTreeMap;
use std::sync::Mutex;

use muster_core::composition::{DaemonId, PaneKey};
use muster_core::copy_mode::{CellInfo, CopyEffect, CopyMode, CopyStep, GridInfo};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::mirror::{Health, PaneId};

use super::window::WindowId;
use super::{LOCAL, Session};
use crate::convert;
use crate::proto::{self, copy_mode_result, copy_mode_step};

struct Entry {
    window: WindowId,
    mode: CopyMode,
}

static COPY_MODES: Mutex<BTreeMap<PaneKey, Entry>> = Mutex::new(BTreeMap::new());

fn with_active(
    key: &PaneKey,
    window: WindowId,
    grid: GridInfo,
    run: impl FnOnce(&mut CopyMode) -> CopyStep,
) -> CopyStep {
    let mut modes = poison::lock(&COPY_MODES, "copy modes");
    let outcome = match modes.get_mut(key) {
        Some(entry) if entry.window == window => run(&mut entry.mode),
        _ => {
            modes.remove(key);
            CopyStep::Done(inactive_effect(grid))
        }
    };
    if matches!(&outcome, CopyStep::Done(eff) if !eff.active) {
        modes.remove(key);
    }
    outcome
}

pub(crate) fn step(
    window: WindowId,
    req: &proto::CopyModeStep,
) -> Result<proto::CopyModeResult, String> {
    if req.pane_id.is_empty() {
        return Err("copy mode step requires a pane_id".to_string());
    }
    let daemon = DaemonId::new(if req.daemon_id.is_empty() { LOCAL } else { &req.daemon_id });
    let key = PaneKey::new(&daemon, &PaneId::new(&req.pane_id));
    let grid = req.grid.as_ref().map(grid_from_proto).unwrap_or_default();

    let (kind_name, cell_count, step_result) = match req.kind.as_ref() {
        Some(copy_mode_step::Kind::Enter(_)) => {
            let (mode, effect) = CopyMode::enter(grid);
            poison::lock(&COPY_MODES, "copy modes").insert(key, Entry { window, mode });
            ("enter", 0usize, CopyStep::Done(effect))
        }
        Some(copy_mode_step::Kind::Exit(_)) => {
            poison::lock(&COPY_MODES, "copy modes").remove(&key);
            ("exit", 0, CopyStep::Done(inactive_effect(grid)))
        }
        Some(copy_mode_step::Kind::SyncClampToViewport(clamp)) => {
            ("sync", 0, with_active(&key, window, grid, |m| CopyStep::Done(m.sync(grid, *clamp))))
        }
        Some(copy_mode_step::Kind::Key(key_proto)) => {
            let event = convert::key(key_proto)?;
            ("key", 0, with_active(&key, window, grid, |m| m.handle_key(&event, grid)))
        }
        Some(copy_mode_step::Kind::Row(row)) => {
            let cells = cells_from_proto(row);
            let outcome =
                with_active(&key, window, grid, |m| m.supply_row(row.screen_row, &cells, grid));
            ("row", cells.len(), outcome)
        }
        None => return Err("copy mode step was empty".to_string()),
    };

    // Never log screen contents, codepoints, or key text: only step kind and counts.
    let active = !matches!(&step_result, CopyStep::Done(eff) if !eff.active);
    log::debug(
        "copy_mode.step",
        fields! {
            "kind" => kind_name,
            "cols" => grid.cols.to_string(),
            "rows" => grid.total_rows.to_string(),
            "cells" => cell_count.to_string(),
            "active" => active.to_string(),
        },
    );
    Ok(result_to_proto(step_result))
}

pub(crate) fn clear_pane(key: &PaneKey) {
    poison::lock(&COPY_MODES, "copy modes").remove(key);
}

pub(crate) fn clear_window(window: WindowId) {
    poison::lock(&COPY_MODES, "copy modes").retain(|_, entry| entry.window != window);
}

pub(crate) fn reset() {
    poison::lock(&COPY_MODES, "copy modes").clear();
}

/// Drops copy-mode state for panes that closed, moved to another window, became non-terminal,
/// or belong to an unreachable daemon or closed window.
pub(crate) fn prune(session: &Session) {
    let mut modes = poison::lock(&COPY_MODES, "copy modes");
    if modes.is_empty() {
        return;
    }
    modes.retain(|key, entry| {
        if !session.windows.iter().any(|(id, w)| id == entry.window && w.is_open()) {
            return false;
        }
        let floats_over = session.window_floating(key);
        let Some(backend) = session.backends.get(&key.daemon) else {
            return false;
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            return false;
        }
        let Some(pane) = mirror.pane(&key.pane) else {
            return false;
        };
        if pane.kind.canvas().is_some() {
            return false;
        }
        // A pane floating over a window is kept in a tab that no window holds.
        floats_over.or_else(|| session.window_holding(&pane.tab)) == Some(entry.window)
    });
}

#[cfg(test)]
pub(crate) fn is_active(key: &PaneKey) -> bool {
    poison::lock(&COPY_MODES, "copy modes").contains_key(key)
}

fn grid_from_proto(grid: &proto::CopyGridInfo) -> GridInfo {
    GridInfo {
        cols: u16::try_from(grid.cols).unwrap_or(u16::MAX),
        rows: u16::try_from(grid.rows).unwrap_or(u16::MAX),
        total_rows: grid.total_rows,
        viewport_top_row: grid.viewport_top_row,
        rows_trimmed: grid.rows_trimmed,
        cursor_col: u16::try_from(grid.cursor_col).unwrap_or(u16::MAX),
        cursor_row: grid.cursor_row,
        is_alternate_screen: grid.is_alternate_screen,
    }
}

fn cells_from_proto(row: &proto::CopyModeRow) -> Vec<CellInfo> {
    row.codepoints
        .iter()
        .enumerate()
        .map(|(i, &cp)| CellInfo { codepoint: cp, flags: row.flags.get(i).copied().unwrap_or(0) })
        .collect()
}

fn inactive_effect(grid: GridInfo) -> CopyEffect {
    CopyEffect {
        active: false,
        cursor_screen_row: grid.cursor_row,
        cursor_col: grid.cursor_col,
        cursor_wide: false,
        viewport_top_row: grid.viewport_top_row,
        total_rows: grid.total_rows,
        mode_label: "COPY",
        selection: None,
        clear_selection: true,
        scroll_to_row: None,
        copy_selection: false,
        open_find: false,
    }
}

fn result_to_proto(step: CopyStep) -> proto::CopyModeResult {
    let outcome = match step {
        CopyStep::NeedRow(row) => copy_mode_result::Outcome::NeedRow(row),
        CopyStep::Done(eff) => copy_mode_result::Outcome::Effect(proto::CopyModeEffect {
            active: eff.active,
            cursor_screen_row: eff.cursor_screen_row,
            cursor_col: u32::from(eff.cursor_col),
            cursor_wide: eff.cursor_wide,
            viewport_top_row: eff.viewport_top_row,
            total_rows: eff.total_rows,
            mode_label: eff.mode_label.to_string(),
            selection: eff.selection.map(|sel| proto::CopyModeSelection {
                start_row: sel.start_row,
                start_col: u32::from(sel.start_col),
                end_row: sel.end_row,
                end_col: u32::from(sel.end_col),
                rectangle: sel.rectangle,
            }),
            clear_selection: eff.clear_selection,
            scroll_to_row: eff.scroll_to_row,
            copy_selection: eff.copy_selection,
            open_find: eff.open_find,
        }),
    };
    proto::CopyModeResult { outcome: Some(outcome) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::copy_mode::CELL_HAS_TEXT;
    use muster_core::diagnostics::log::{LogLevel, LogRecord, LogSink, install};
    use muster_core::diagnostics::sink;
    use std::sync::{Arc, Mutex as StdMutex};

    struct CapturingSink(Arc<StdMutex<Vec<String>>>);

    static TEST_LOCK: StdMutex<()> = StdMutex::new(());

    impl LogSink for CapturingSink {
        fn write(&self, record: &LogRecord) {
            self.0.lock().expect("lock log lines").push(sink::line(record));
        }
    }

    fn sample_grid() -> proto::CopyGridInfo {
        proto::CopyGridInfo {
            cols: 40,
            rows: 10,
            total_rows: 10,
            viewport_top_row: 0,
            rows_trimmed: 0,
            cursor_col: 0,
            cursor_row: 0,
            is_alternate_screen: false,
        }
    }

    #[test]
    fn screen_row_contents_never_reach_the_run_log() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let lines: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        install(Box::new(CapturingSink(Arc::clone(&lines))), "test", LogLevel::Debug);

        let window = WindowId::default();
        let pane_id = "p-log-secret-test".to_string();
        let key = PaneKey::new(&DaemonId::new(LOCAL), &PaneId::new(&pane_id));
        clear_pane(&key);

        let grid = sample_grid();
        step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: pane_id.clone(),
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::Enter(true)),
            },
        )
        .expect("enter copy mode");

        let res = step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: pane_id.clone(),
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::Key(proto::KeyEvent {
                    action: "press".to_string(),
                    key: "KeyW".to_string(),
                    text: "w".to_string(),
                    ..Default::default()
                })),
            },
        )
        .expect("word forward");
        assert!(matches!(res.outcome, Some(copy_mode_result::Outcome::NeedRow(0))));

        let secret = "SECRET_MARKER_9941 topsecret_token";
        let codepoints: Vec<u32> = secret.chars().map(|c| c as u32).collect();
        let flags = vec![CELL_HAS_TEXT; codepoints.len()];
        step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: pane_id.clone(),
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::Row(proto::CopyModeRow {
                    screen_row: 0,
                    codepoints,
                    flags,
                })),
            },
        )
        .expect("supply secret row");

        step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: pane_id.clone(),
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::Exit(true)),
            },
        )
        .expect("exit copy mode");

        let logged = lines.lock().expect("lock log lines");
        assert!(
            logged.iter().any(|l| l.contains("\"event\":\"copy_mode.step\"")),
            "expected copy_mode.step debug records"
        );
        for line in logged.iter() {
            assert!(!line.contains("SECRET_MARKER_9941"), "marker leaked to log: {line}");
            assert!(!line.contains("topsecret_token"), "token leaked to log: {line}");
        }
    }

    #[test]
    fn teardown_and_window_close_drop_core_state() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = WindowId::default();
        let pane_id = "p-teardown-test".to_string();
        let key = PaneKey::new(&DaemonId::new(LOCAL), &PaneId::new(&pane_id));
        clear_pane(&key);

        let grid = sample_grid();
        step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: pane_id.clone(),
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::Enter(true)),
            },
        )
        .expect("enter");
        assert!(is_active(&key));

        // Surface teardown / bridge exit drops the entry.
        clear_pane(&key);
        assert!(!is_active(&key));

        // A subsequent sync sees inactive cleanly rather than reviving stale state.
        let res = step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: pane_id.clone(),
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::SyncClampToViewport(false)),
            },
        )
        .expect("sync after teardown");
        match res.outcome {
            Some(copy_mode_result::Outcome::Effect(eff)) => assert!(!eff.active),
            other => panic!("expected inactive effect, got {other:?}"),
        }

        // Window close clears its copy-mode entries too.
        step(
            window,
            &proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id,
                grid: Some(grid),
                kind: Some(copy_mode_step::Kind::Enter(true)),
            },
        )
        .expect("re-enter");
        assert!(is_active(&key));
        clear_window(window);
        assert!(!is_active(&key));
    }

    #[test]
    fn only_enter_and_key_steps_count_as_user_activity() {
        let make = |kind| {
            proto::request::Payload::CopyModeStep(proto::CopyModeStep {
                daemon_id: LOCAL.to_string(),
                pane_id: "p1".to_string(),
                grid: Some(sample_grid()),
                kind: Some(kind),
            })
        };
        assert!(crate::presence::is_use(&make(copy_mode_step::Kind::Enter(true))));
        assert!(crate::presence::is_use(&make(copy_mode_step::Kind::Key(
            proto::KeyEvent::default()
        ))));
        assert!(!crate::presence::is_use(&make(copy_mode_step::Kind::SyncClampToViewport(false))));
        assert!(!crate::presence::is_use(&make(copy_mode_step::Kind::Row(
            proto::CopyModeRow::default()
        ))));
        assert!(!crate::presence::is_use(&make(copy_mode_step::Kind::Exit(true))));
    }
}
