//! A pane's type at work in one pane: its arguments, its saved fields and the code that runs for
//! it (`docs/pane-types.md`, sections 3.1 and 4).
//!
//! The daemon owns everything here except the code. The code is handed what happened
//! ([`Told`]) and answers, when it likes and from its own thread, with what the pane should now
//! hold ([`Update`]). It can therefore be slow, stuck, replaced or missing, and the pane keeps its
//! content and its fields.
//!
//! Each start of the code has a number. An update from an earlier start is dropped, so code that
//! never came back can be left behind and a new start is not disturbed by it.
//!
//! A view's lock is taken after the session's and before its pane's, and the persister's after all
//! of them. Nothing waits for the code while holding any.

use std::fmt::Debug;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::Value as Json;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;

use crate::effects::{Reported, Reports};
use crate::pane_screen::PaneScreen;
use crate::pane_types::TypeIdentity;
use crate::persist::{self, Persister};
use crate::pty::Grid;
use crate::rows::{Drawing, Row};
use crate::stream::{Bridge, Refusal};

pub(crate) type JsonMap = serde_json::Map<String, Json>;

/// What a type runs in each of its panes.
pub(crate) trait Code: Debug + Send + Sync {
    /// Starts the code for one pane. It is first told [`Told::Open`]. An error is shown in the
    /// pane.
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String>;
}

/// The code running for one pane.
pub(crate) trait Behavior: Debug + Send + Sync {
    /// Queues what happened for the code to act on. Never waits, for the code or for anything
    /// else: it is called with the session's lock held. Calls arrive in the order things happened.
    fn tell(&self, told: Told);
}

/// What the code of a type is told.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Told {
    /// First, at every start: the arguments the pane was made with and the fields as last saved,
    /// which are empty in a new pane.
    Open { args: JsonMap, fields: JsonMap, focus: Option<String>, size: Option<Size> },
    /// The pane's grid has a new size, and its last rows are already laid out in it.
    Resized(Size),
    /// Nothing the code sends from here on is used. The pane is closing, or this daemon is handing
    /// it over.
    Closing,
}

/// A pane's grid, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
}

impl From<Grid> for Size {
    fn from(grid: Grid) -> Size {
        Size { cols: grid.cols, rows: grid.rows }
    }
}

/// What the code changes in its pane, all of it at once. What is left out stays as it was.
#[derive(Debug, Clone, Default)]
pub(crate) struct Update {
    /// Every field, replacing the ones there were.
    pub(crate) fields: Option<JsonMap>,
    /// The piece that has the keys.
    pub(crate) focus: Option<String>,
    /// Every row, from the top. Ignored in a pane that holds no rows.
    pub(crate) rows: Option<Vec<Row>>,
    pub(crate) title: Option<String>,
}

/// How the code reaches its pane. It keeps neither the pane nor its view alive.
#[derive(Debug, Clone)]
pub(crate) struct ViewHandle {
    view: Weak<View>,
    run: u64,
}

impl ViewHandle {
    /// Applies `update` whole. False when the pane has closed or the code was started again or
    /// stopped since this handle was given to it, and nothing was applied.
    pub(crate) fn update(&self, update: Update) -> bool {
        self.view.upgrade().is_some_and(|view| view.update(self.run, update))
    }

    /// Says in the pane that the code went wrong, until the code next gives rows. The rows and
    /// the fields stay as they were. False when [`ViewHandle::update`] would be.
    pub(crate) fn failed(&self, why: String) -> bool {
        self.view.upgrade().is_some_and(|view| view.failed(self.run, why))
    }
}

#[derive(Debug)]
pub(crate) struct View {
    pane: String,
    serial: u64,
    identity: TypeIdentity,
    args: JsonMap,
    /// The screen the rows are drawn on, for a pane that holds rows.
    screen: Option<Arc<PaneScreen>>,
    persister: Arc<Persister>,
    reports: Reports,
    held: Mutex<Held>,
}

#[derive(Debug, Default)]
struct Held {
    fields: JsonMap,
    focus: Option<String>,
    drawing: Drawing,
    /// Which start of the code may update the view.
    run: u64,
    code: Option<Arc<dyn Behavior>>,
}

/// What a view of a pane is made from.
pub(crate) struct ViewOf {
    pub(crate) pane: String,
    pub(crate) serial: u64,
    pub(crate) saved: persist::PaneType,
    pub(crate) screen: Option<Arc<PaneScreen>>,
    pub(crate) persister: Arc<Persister>,
    pub(crate) reports: Reports,
}

impl View {
    /// A view with no code running yet.
    pub(crate) fn new(of: ViewOf) -> Arc<View> {
        let persist::PaneType { identity, args, fields, focus } = of.saved;
        Arc::new(View {
            pane: of.pane,
            serial: of.serial,
            identity,
            args,
            screen: of.screen,
            persister: of.persister,
            reports: of.reports,
            held: Mutex::new(Held { fields, focus, ..Held::default() }),
        })
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "daemon.pane.view")
    }

    pub(crate) fn identity(&self) -> &TypeIdentity {
        &self.identity
    }

    /// What a restart, a reopen or another daemon makes this view again from.
    pub(crate) fn saved(&self) -> persist::PaneType {
        let held = self.held();
        persist::PaneType {
            identity: self.identity.clone(),
            args: self.args.clone(),
            fields: held.fields.clone(),
            focus: held.focus.clone(),
        }
    }

    /// Starts the type's code with the fields as they stand, leaving behind any that runs. When
    /// there is none to run, or it does not start, the pane says why.
    pub(crate) fn start(self: &Arc<Self>, code: Result<Option<Arc<dyn Code>>, String>) {
        self.stop();
        let run = {
            let mut held = self.held();
            // Before the code can say anything, which may be before its start returns.
            held.drawing.set_notice(None);
            held.run
        };
        let handle = ViewHandle { view: Arc::downgrade(self), run };
        let started = match code {
            Ok(None) => return,
            Ok(Some(code)) => code.start(&self.pane, handle),
            Err(why) => Err(why),
        };
        let mut held = self.held();
        if held.run != run {
            // Stopped or started again while this start was still under way.
            if let Ok(code) = started {
                code.tell(Told::Closing);
            }
            return;
        }
        match started {
            Ok(code) => {
                code.tell(Told::Open {
                    args: self.args.clone(),
                    fields: held.fields.clone(),
                    focus: held.focus.clone(),
                    size: self.screen.as_ref().map(|screen| screen.grid().into()),
                });
                held.code = Some(code);
                log::info(
                    "daemon.type.started",
                    fields! { "pane" => &self.pane, "type" => &self.identity.name, "run" => run },
                );
            }
            Err(why) => {
                log::warn(
                    "daemon.type.not_started",
                    fields! {
                        "pane" => &self.pane,
                        "type" => &self.identity.name,
                        "source" => &self.identity.source,
                        "why" => &why,
                        "impact" => "the pane keeps its content and its saved fields, and its \
                                     type's code does not run",
                        "check" => "whether the plugin that provides the type is installed, turned \
                                    on and loads",
                    },
                );
                self.say(&mut held, why);
            }
        }
    }

    fn say(&self, held: &mut Held, notice: String) {
        held.drawing.set_notice(Some(notice));
        if let Some(screen) = &self.screen {
            held.drawing.draw(screen);
        }
    }

    /// The view's state, when the code of start `run` may still change it.
    fn held_by(&self, run: u64) -> Option<MutexGuard<'_, Held>> {
        let held = self.held();
        if held.run != run {
            log::debug(
                "daemon.type.left_behind",
                fields! { "pane" => &self.pane, "run" => run, "now" => held.run },
            );
            return None;
        }
        Some(held)
    }

    fn failed(&self, run: u64, why: String) -> bool {
        let Some(mut held) = self.held_by(run) else { return false };
        log::warn(
            "daemon.type.failed",
            fields! {
                "pane" => &self.pane,
                "type" => &self.identity.name,
                "source" => &self.identity.source,
                "run" => run,
                "why" => &why,
                "impact" => "the pane keeps the rows and the fields it had, and says why",
                "check" => "the code of the plugin that provides the type",
            },
        );
        self.say(&mut held, why);
        true
    }

    /// Leaves the running code behind: nothing it sends from here on is applied, whether or not
    /// it ever hears so.
    pub(crate) fn stop(&self) {
        let mut held = self.held();
        held.run += 1;
        if let Some(code) = held.code.take() {
            code.tell(Told::Closing);
        }
    }

    fn update(&self, run: u64, update: Update) -> bool {
        let Update { fields, focus, rows, title } = update;
        let Some(mut held) = self.held_by(run) else { return false };
        let mut changed = false;
        if let Some(fields) = fields.filter(|fields| *fields != held.fields) {
            held.fields = fields;
            changed = true;
        }
        if focus.is_some() && focus != held.focus {
            held.focus = focus;
            changed = true;
        }
        if let (Some(rows), Some(screen)) = (rows, &self.screen) {
            held.drawing.set_rows(rows);
            held.drawing.set_notice(None);
            held.drawing.draw(screen);
        }
        // Under the lock, so that the titles of two updates arrive in the order they were applied.
        if let Some(title) = title {
            self.reports.send(self.serial, Reported::Title(title));
        }
        if changed {
            self.persister.changed();
        }
        true
    }

    /// Attaches a bridge to the pane's rows, at `grid` when it says one.
    pub(crate) fn attach(
        &self,
        screen: &PaneScreen,
        bridge: Bridge,
        grid: Option<Grid>,
        takeover: bool,
    ) -> Result<(), Refusal> {
        let mut held = self.held();
        let mut resized = None;
        let attached = screen.attach_bridge(bridge, grid, takeover, |locked, grid| {
            if screen.resize_locked(locked, grid, || Ok(())) {
                held.drawing.redraw_locked(locked, grid);
                resized = Some(grid);
            }
        });
        if let Some(grid) = resized {
            held.tell_resized(grid);
        }
        attached
    }

    pub(crate) fn resize(&self, screen: &PaneScreen, grid: Grid) {
        let mut held = self.held();
        if grid == screen.grid() {
            return;
        }
        {
            let mut locked = screen.screen();
            if !screen.resize_locked(&mut locked, grid, || Ok(())) {
                return;
            }
            held.drawing.redraw_locked(&mut locked, grid);
        }
        held.tell_resized(grid);
    }
}

impl Held {
    fn tell_resized(&self, grid: Grid) {
        if let Some(code) = &self.code {
            code.tell(Told::Resized(grid.into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Screen;

    const GRID: Grid = Grid { cols: 20, rows: 2, width_px: 0, height_px: 0 };

    /// Says it failed before its start has returned.
    #[derive(Debug)]
    struct FailsAtOnce;

    #[derive(Debug)]
    struct Deaf;

    impl Code for FailsAtOnce {
        fn start(&self, _pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
            assert!(view.failed("Broken at once.".into()));
            Ok(Arc::new(Deaf))
        }
    }

    impl Behavior for Deaf {
        fn tell(&self, _told: Told) {}
    }

    #[test]
    fn what_code_says_before_its_start_returns_stays() {
        let screen = Screen::for_tests(GRID);
        let screen = Arc::new(PaneScreen::new(1, screen, GRID, None));
        let identity = TypeIdentity { name: "test.early".into(), source: "local".into() };
        let view = View::new(ViewOf {
            pane: "p1".into(),
            serial: 1,
            saved: persist::PaneType {
                identity,
                args: JsonMap::new(),
                fields: JsonMap::new(),
                focus: None,
            },
            screen: Some(Arc::clone(&screen)),
            persister: Persister::new("/nonexistent/state.json".into(), true),
            reports: Reports::channel().0,
        });
        view.start(Ok(Some(Arc::new(FailsAtOnce))));

        // A new size draws the pane again from what the view holds.
        view.resize(&screen, Grid { cols: 30, ..GRID });
        let shown = screen.screen();
        assert_eq!(shown.rows(shown.oldest_row(), 2).lines, ["", "Broken at once."]);
    }
}
