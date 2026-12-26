use std::collections::BTreeMap;

use zeno_core::composition::{Frame, WindowName};
use zeno_core::mirror::backend::TabId;
use zeno_daemon_proto::{self as proto, CoreActionEnding, RunCoreAction, TabPartRequest};
use zeno_lua::host::WindowScreenshot;
use zeno_lua::workspace::Change;
use zeno_verbs::{Detail, Ending, Reason};

use super::{
    Owner, Refused, Shared, WorkspaceState, layout, now_ms, refused, state_refusal, uncertain,
    update,
};
use crate::core_actions::{CORE_ACTION_WAIT, CoreActions, Heard};

pub(super) fn perform(
    shared: &Shared,
    state: &WorkspaceState,
    change: &Change,
    guard: impl Fn(&WorkspaceState) -> Result<(), Refused>,
) -> Result<Ending, Ending> {
    guard(state).map_err(|why| state_refusal(&why))?;
    match change {
        Change::WindowNew { tab, machine } => {
            new(shared, state, tab.as_deref(), machine.as_deref(), guard)
        }
        Change::WindowClose { window } => {
            let window = WindowName::new(window);
            if !state.can_close(&window).map_err(|why| state_refusal(&why))? {
                return Ok(Ending::done().again());
            }
            if close_in_shell(shared, &window)? {
                update(shared, |_, state| state.set_open(&window, false)).map_err(|ending| {
                    uncertain(format!(
                        "the app closed {window}, then the daemon could not record it: {}",
                        layout::explanation(&ending),
                    ))
                })?;
                return Ok(Ending::done());
            }
            update(shared, |_, state| {
                guard(state)?;
                state.close_window(&window)
            })
        }
        Change::WindowForget { window } => forget(shared, state, &WindowName::new(window), guard),
        Change::WindowFocus { window } => update(shared, |_, state| {
            guard(state)?;
            state.raise_window(&WindowName::new(window), now_ms())
        }),
        Change::WindowSetFrame { window, frame, display } => {
            let frame = Frame {
                x: frame.x_points,
                y: frame.y_points,
                width: frame.width_points,
                height: frame.height_points,
            };
            update(shared, |_, state| {
                guard(state)?;
                state.move_window_frame(
                    &WindowName::new(window),
                    frame,
                    display.clone(),
                    cfg!(target_os = "macos"),
                )
            })
        }
        Change::WindowSetSidebar { window, shown, width_points } => update(shared, |_, state| {
            guard(state)?;
            state.set_sidebar(&WindowName::new(window), *shown, *width_points)
        }),
        _ => unreachable!("only window changes reach this worker"),
    }
}

fn forget(
    shared: &Shared,
    state: &WorkspaceState,
    window: &WindowName,
    guard: impl Fn(&WorkspaceState) -> Result<(), Refused>,
) -> Result<Ending, Ending> {
    let record = state
        .window(window)
        .ok_or_else(|| state_refusal(&Refused::NoSuchWindow(window.clone())))?;
    let tabs = record.tabs.iter().map(|tab| tab.id.clone()).collect::<Vec<_>>();
    let check_window = |state: &WorkspaceState| {
        guard(state)?;
        if let Some(record) = state.window(window) {
            if record.open {
                return Err(Refused::InvalidPlacement(format!(
                    "{window} is open. Close it first."
                )));
            }
            if !record.floating.is_empty() {
                return Err(Refused::InvalidPlacement(format!("{window} holds floating panes")));
            }
            if record.tabs.iter().any(|tab| !tabs.contains(&tab.id)) {
                return Err(Refused::InvalidPlacement(format!(
                    "{window}'s panes changed during the request"
                )));
            }
        }
        if state.parts().windows.iter().any(|record| {
            &record.window_id != window && record.tabs.iter().any(|tab| tabs.contains(&tab.id))
        }) {
            return Err(Refused::InvalidPlacement(format!(
                "a tab moved out of {window} during the request"
            )));
        }
        Ok(())
    };
    check_window(state).map_err(|why| state_refusal(&why))?;

    let mut owners = BTreeMap::new();
    for tab in &tabs {
        for copy in layout::remaining_parts(shared, state, tab.as_str())? {
            if copy
                .owner
                .link
                .as_ref()
                .is_some_and(|link| link.speaks.minor < proto::version::WINDOW_FORGET)
            {
                return Err(refused(
                    Reason::PeerTooOld,
                    format!("{} cannot check its panes for window.forget", copy.owner.id),
                ));
            }
            let (_, expected) =
                owners.entry(copy.owner.id.clone()).or_insert_with(|| (copy.owner, Vec::new()));
            expected.push(copy.tab);
        }
    }

    let ask = |owner: &Owner, expected: &[proto::Tab], close| {
        let request = proto::tab_part_request::IdleTabs { expected: expected.to_vec(), close };
        let request = proto::tab_part_request::Request::IdleTabs(request);
        let request = TabPartRequest { request: Some(request), ..Default::default() };
        owner.send(shared, request, close).map(drop)
    };
    for (owner, expected) in owners.values() {
        ask(owner, expected, false)?;
    }
    let mut finished = Vec::new();
    for (owner, expected) in owners.values() {
        let current = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why));
        let result = current
            .and_then(|state| check_window(&state).map_err(|why| state_refusal(&why)))
            .and_then(|()| ask(owner, expected, true));
        match result {
            Ok(()) => finished.push(owner.id.as_str()),
            Err(ending) if finished.is_empty() => return Err(ending),
            Err(ending) => {
                return Err(uncertain(format!(
                    "closed idle shells on {}, then stopped forgetting {window}: {}",
                    finished.join(", "),
                    layout::explanation(&ending)
                )));
            }
        }
    }
    update(shared, |_, state| {
        check_window(state)?;
        if state.window(window).is_none() {
            return Ok(false);
        }
        state.remove_window(window)
    })
    .map_err(|ending| {
        if finished.is_empty() {
            return ending;
        }
        uncertain(format!(
            "closed the idle shells but could not remove {window}: {}",
            layout::explanation(&ending)
        ))
    })
}

fn new(
    shared: &Shared,
    state: &WorkspaceState,
    tab: Option<&str>,
    machine: Option<&str>,
    guard: impl Fn(&WorkspaceState) -> Result<(), Refused>,
) -> Result<Ending, Ending> {
    let tab = tab.map(TabId::new);
    let created = if tab.is_none() {
        let owner = match machine {
            Some(name) => Owner::named(shared, state, name)?,
            None => Owner::local(shared, state),
        };
        let (tab, _, _) = layout::create_tab(shared, owner, None, None, None, None)?;
        Some(tab)
    } else {
        None
    };
    let created_id = created.as_ref().map(|tab| tab.id.clone());
    let mut opened = None;
    update(shared, |_, state| {
        guard(state)?;
        opened = Some(state.open_new_window(tab.as_ref(), created, now_ms())?);
        Ok(true)
    })
    .map_err(|ending| match created_id {
        Some(tab) => uncertain(format!(
            "created tab {tab}, then could not place it in a window: {}",
            layout::explanation(&ending),
        )),
        None => ending,
    })?;
    let window = opened.expect("creating a window records its name").to_string();
    Ok(Ending::done().with(Detail::MadeWindow { window }))
}

fn close_in_shell(shared: &Shared, window: &WindowName) -> Result<bool, Ending> {
    let (runner, actions) = {
        let session = shared.lock();
        let Some(runner) = session.workstation_runner() else { return Ok(false) };
        (runner, session.core_actions.clone())
    };
    let ask = RunCoreAction { close_window: Some(window.to_string()), ..Default::default() };
    let Some(handed) = CoreActions::hand(&actions, &runner, ask) else {
        return Err(refused(
            Reason::Unreachable,
            "the workstation app could not take the close request",
        ));
    };
    match handed.wait() {
        Heard::Ran(ran) => match ran.ending() {
            CoreActionEnding::Ran => Ok(true),
            CoreActionEnding::NoWindow => Ok(false),
            CoreActionEnding::Refused => Err(refused(Reason::Cannot, ran.reason)),
            _ => Err(uncertain(ran.reason)),
        },
        Heard::TimedOut
        | Heard::RunnerLeft
        | Heard::Screenshot(_)
        | Heard::WindowScreenshot(_)
        | Heard::Scrolled(_)
        | Heard::Window(_) => {
            Err(uncertain(format!("the workstation app did not confirm whether {window} closed")))
        }
    }
}

/// A picture of the open window `window`, chrome and terminals included, taken by the app that
/// draws it.
pub(crate) fn screenshot(
    shared: &Shared,
    window: &str,
) -> Result<WindowScreenshot, (Reason, String)> {
    let handed = shared.lock().hand_window_screenshot(window)?;
    match handed.wait() {
        Heard::WindowScreenshot(taken) if taken.refusal.is_empty() => {
            zeno_core::canvas::check_screenshot(&taken.png).map_err(|why| (Reason::Cannot, why))?;
            Ok(WindowScreenshot {
                png: taken.png,
                width_px: taken.width_px,
                height_px: taken.height_px,
                width_points: taken.width_points,
                height_points: taken.height_points,
            })
        }
        Heard::WindowScreenshot(taken) => Err((Reason::Cannot, taken.refusal)),
        Heard::Ran(_)
        | Heard::Window(_)
        | Heard::Screenshot(_)
        | Heard::Scrolled(_)
        | Heard::RunnerLeft => Err((
            Reason::NoAnswer,
            format!("the app closed its connection before sending a picture of {window}"),
        )),
        Heard::TimedOut => Err((
            Reason::NoAnswer,
            format!(
                "the app did not send a picture of {window} within {} ms; it may be stuck",
                CORE_ACTION_WAIT.as_millis()
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_positioning_refuses_before_mutation() {
        let mut state = WorkspaceState::default();
        let window = WindowName::new("window-1");
        let tab = zeno_core::composition::SavedTab { id: TabId::new("t1"), regions: Vec::new() };
        let created = state.open_new_window(None, Some(tab), 0).unwrap();
        assert_eq!(created, window);
        let before = state.clone();
        let frame = Frame { x: 10.0, y: 20.0, width: 300.0, height: 400.0 };
        assert_eq!(
            state.move_window_frame(&window, frame, None, false),
            Err(Refused::UnsupportedPositioning),
        );
        assert_eq!(state, before);
    }
}
