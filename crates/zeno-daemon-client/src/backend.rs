//! The core's backend, spoken to a daemon: its intents as requests, its reads as pages, and
//! its input as events on the input connection.
//!
//! Everything a request did arrives as events before its answer, applied by the follower on
//! the connection's reader, so by the time a submit returns the mirror already shows it
//! (MIP-3, section 9; Fencil: daemon-protocol-and-versioning). What a submit returns is only what
//! no event can say: which of the
//! things that appeared this request made, and what a restart did.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zeno_core::Key;
use zeno_core::canvas::{CanvasDocumentKind, CanvasRead, ScriptErrors};
use zeno_core::file_ref::FileRef;
use zeno_core::input::{InputEvent, InputSink, NotSent};
use zeno_core::intent::{
    ActionCaller, ActiveHelper, BackendChannel, BackendIntent, CanvasPosted, CompactionGuards,
    Directory, ExpectedSession, Grid, InTree, ListFound, LuaRan, LuaScript, LuaWatch, LuaWatched,
    MoveDestination, NewPane, NewPaneBody, Outcome, PanePlacement, PluginActionOutcome,
    PluginActionStep, PluginAnswer, PluginLinkClick, PluginPrompt, Refusal, Reopened, Restarted,
    Side,
};
use zeno_core::mirror::Mirror;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::names::Minter;
use zeno_core::overlay::{self, Card, Limits, Tone};
use zeno_core::pane_text::{PaneMatches, PaneText, Scope};
use zeno_core::plugin_action::{ActionRun, ActionTab};
use zeno_core::plugin_prompt::{Confirm, Pick, PickOption, PluginAsks, PluginReply};
use zeno_daemon_proto::{
    self as proto, answer, pane_request, placement, plugin_prompt, request::Service,
    session_request, tab_request,
};

use crate::control::Unanswered;
use crate::convert;
use crate::follow::Connection;

/// How long a restart has: the daemon answers once the agent has ended and its resume is typed,
/// which takes up to 22 seconds for an agent that has to be killed and a shell slow to start.
const RESTART_PATIENCE: Duration = Duration::from_secs(30);

/// One daemon, as the core's backend.
#[derive(Debug)]
pub struct DaemonBackend {
    connection: Arc<Connection>,
    mirror: Arc<Mutex<Mirror>>,
    minter: Arc<Mutex<Minter>>,
    /// Added to every pane this makes: `ZENO_SOCKET`, which names the window, and nothing a
    /// daemon could know for itself.
    environment: BTreeMap<String, String>,
    description: String,
    /// The callsigns the window's other machines hold, as it last said, which every pane this
    /// makes is drawn none of while it can be.
    elsewhere: Mutex<Vec<String>>,
}

/// The daemon ends a preview at its own limit, and then has to say so.
const LINK_PREVIEW_PATIENCE: Duration =
    proto::LINK_PREVIEW_TIMEOUT.saturating_add(Duration::from_secs(2));

const LIST_FIND_PATIENCE: Duration =
    proto::LIST_FIND_TIMEOUT.saturating_add(Duration::from_secs(2));

fn link_message(matched: PluginLinkClick) -> proto::PluginLinkClick {
    use proto::plugin_link_click::{Match, r#match::Capture};

    proto::PluginLinkClick {
        pane: matched.pane.to_string(),
        daemon: matched.daemon.to_string(),
        matched: Some(Match {
            text: matched.text,
            captures: matched.captures.into_iter().map(|value| Capture { value }).collect(),
        }),
    }
}

impl DaemonBackend {
    pub fn new(
        connection: Arc<Connection>,
        mirror: Arc<Mutex<Mirror>>,
        minter: Arc<Mutex<Minter>>,
        environment: BTreeMap<String, String>,
        description: String,
    ) -> DaemonBackend {
        DaemonBackend {
            connection,
            mirror,
            minter,
            environment,
            description,
            elsewhere: Mutex::new(Vec::new()),
        }
    }

    fn ask(&self, service: Service) -> Result<proto::Answer, Refusal> {
        self.ask_within(service, self.connection.patience())
    }

    fn restart_patience(&self) -> Duration {
        self.connection.patience().max(RESTART_PATIENCE)
    }

    /// Runs a plugin's action, or runs it on from what it asked.
    fn step_plugin_action(
        &self,
        request: session_request::Request,
    ) -> Result<PluginActionStep, Refusal> {
        let answer = self
            .ask_within(
                Service::Session(proto::SessionRequest { request: Some(request) }),
                proto::PLUGIN_RUN_PATIENCE,
            )
            .map_err(|refusal| {
                match refusal.detail().strip_prefix(proto::PLUGIN_ACTION_UNKNOWN) {
                    Some(detail) => Refusal::Unanswered { detail: detail.to_string(), made: None },
                    None => refusal,
                }
            })?;
        let unreadable = |detail: &str| Refusal::Unanswered { detail: detail.into(), made: None };
        match answer.detail {
            Some(answer::Detail::PluginActionOutcome(outcome)) => {
                Ok(PluginActionStep::Done(PluginActionOutcome {
                    stdout: outcome.stdout,
                    stderr: outcome.stderr,
                    exit: outcome.exit,
                    json: outcome.json,
                }))
            }
            Some(answer::Detail::PluginPrompt(prompt)) => {
                let unshowable = "the action asked a question this version of Zeno cannot show";
                let prompt = prompt_from_wire(prompt).ok_or_else(|| unreadable(unshowable))?;
                Ok(PluginActionStep::Asks(prompt))
            }
            _ => Err(unreadable("the daemon did not send an action result")),
        }
    }

    fn ask_within(&self, service: Service, patience: Duration) -> Result<proto::Answer, Refusal> {
        let Some(control) = self.connection.control() else {
            return Err(Refusal::Declined(format!(
                "{} is not connected, so nothing was sent; it is reconnecting on its own",
                self.description
            )));
        };
        let answer = control.ask(service).wait(patience).map_err(|why| match why {
            Unanswered::TimedOut => Refusal::Unanswered {
                detail: format!(
                    "{} did not answer within {}s; the change may still happen, and arrives on \
                     its events if it does",
                    self.description,
                    patience.as_secs()
                ),
                made: None,
            },
            Unanswered::Ended => Refusal::Unanswered {
                detail: format!(
                    "the connection to {} ended before it answered, so the change may or may not \
                     have happened",
                    self.description
                ),
                made: None,
            },
        })?;
        match answer.outcome() {
            proto::Outcome::Done | proto::Outcome::AlreadySo => Ok(answer),
            proto::Outcome::NotThere => Err(Refusal::NotThere(answer.reason)),
            proto::Outcome::Refused
                if matches!(&answer.detail, Some(answer::Detail::CanvasWritten(written))
                    if written.durability_unknown) =>
            {
                Err(Refusal::Unanswered { detail: answer.reason, made: None })
            }
            proto::Outcome::Refused
                if matches!(&answer.detail, Some(answer::Detail::Restarted(restarted))
                    if restarted.prompt_has_draft) =>
            {
                Ok(answer)
            }
            proto::Outcome::Refused => Err(match answer.detail {
                Some(answer::Detail::CloseBlocked(blocked)) => Refusal::CloseBlocked {
                    detail: answer.reason,
                    helpers: blocked
                        .helpers
                        .into_iter()
                        .map(|helper| ActiveHelper {
                            pane: PaneId::new(helper.pane),
                            name: helper.name,
                        })
                        .collect(),
                },
                _ => Refusal::Declined(answer.reason),
            }),
            proto::Outcome::Queued => {
                Err(Refusal::Unanswered { detail: answer.reason, made: None })
            }
            proto::Outcome::Unspecified => Err(Refusal::Declined(answer.reason)),
        }
    }

    fn window_float(
        &self,
        ask: proto::window_float_request::Ask,
    ) -> Result<proto::Answer, Refusal> {
        self.speaks_since(proto::version::WINDOW_FLOATS, "float a pane over a window")?;
        let request =
            session_request::Request::WindowFloat(proto::WindowFloatRequest { ask: Some(ask) });
        self.ask(Service::Session(proto::SessionRequest { request: Some(request) }))
    }

    fn pane_request(&self, request: pane_request::Request) -> Result<proto::Answer, Refusal> {
        self.ask(Service::Pane(proto::PaneRequest { request: Some(request) }))
    }

    /// One page of a pane's history, up to the daemon's 4 MiB: from `first_row` to the last row,
    /// its `last` rows when that is not zero, or its last turn when `turn` is set.
    fn read_page(
        &self,
        pane: &PaneId,
        first_row: u64,
        last: u32,
        turn: bool,
    ) -> Result<proto::PaneText, Refusal> {
        let answer = self.pane_request(pane_request::Request::Read(pane_request::Read {
            pane: pane.to_string(),
            first_row,
            rows: 0,
            last,
            turn,
            prompt: false,
        }))?;
        let Some(answer::Detail::Text(read)) = answer.detail else {
            return Err(Refusal::Declined(format!(
                "{} answered a read with no text; this is likely a bug in the daemon",
                self.description
            )));
        };
        Ok(read)
    }

    fn tab_request(&self, request: tab_request::Request) -> Result<proto::Answer, Refusal> {
        self.ask(Service::Tab(proto::TabRequest { request: Some(request) }))
    }

    /// Refuses `what` unless the daemon keeps hidden tabs and quiet panes. An older one drops
    /// both fields without a word, so a pane meant to be hidden would show and one meant to be
    /// quiet would ask.
    fn hides_and_quiets(&self, what: &str) -> Result<(), Refusal> {
        self.speaks_since(zeno_daemon_proto::version::HIDDEN_AND_QUIET, what)
    }

    /// Refuses `what` unless the daemon speaks protocol minor `since` or later, the first that
    /// does it: an older one drops the field that asks for it without a word.
    fn speaks_since(&self, since: u32, what: &str) -> Result<(), Refusal> {
        // Not connected, nothing can be asked, and the request says so itself.
        let Some(control) = self.connection.control() else { return Ok(()) };
        let speaks = control.welcome().protocol.as_ref();
        match zeno_daemon_proto::version::too_old(&self.description, speaks, since, what, "changed")
        {
            Some(refused) => Err(Refusal::Declined(refused)),
            None => Ok(()),
        }
    }

    /// The daemon's form of a compaction's guards, refused by a daemon too old to check them.
    fn compaction_guards(
        &self,
        guards: CompactionGuards,
    ) -> Result<Option<pane_request::Guards>, Refusal> {
        if !guards.any() {
            return Ok(None);
        }
        self.speaks_since(proto::version::PLUGINS, "guard a compaction")?;
        Ok(Some(pane_request::Guards {
            expect_session: match &guards.session {
                Some(ExpectedSession::Is(session)) => Some(session.clone()),
                _ => None,
            },
            expect_no_session: guards.session == Some(ExpectedSession::NoSession),
            expect_context: guards.context,
            unless_pending: guards.unless_pending,
            operation: guards.operation,
            cancel: guards.cancel,
        }))
    }

    fn mint_pane(&self) -> PaneId {
        self.minter.lock().unwrap_or_else(PoisonError::into_inner).pane()
    }

    fn creation_target(
        &self,
        at: PanePlacement,
        body: &NewPaneBody,
    ) -> Result<(PaneId, placement::Where, Option<TabId>), Refusal> {
        Ok(match at {
            PanePlacement::Beside { pane, side, ratio, join_zoom } => {
                let mut placement = beside_at(&pane, side, ratio);
                if join_zoom && let placement::Where::Beside(beside) = &mut placement {
                    self.speaks_since(proto::version::MULTI_PANE_ZOOM, "split into the zoom")?;
                    beside.join_zoom = true;
                }
                (self.mint_pane(), placement, None)
            }
            PanePlacement::NewTab { tab, hidden } => {
                let placement = match body {
                    NewPaneBody::Terminal { parent: Some(parent), .. } if hidden => {
                        placement::Where::Helpers(placement::Helpers {
                            tab: tab.to_string(),
                            label: Some(proto::Label {
                                text: Some(zeno_core::making::helpers_tab(&parent.name)),
                                generation: zeno_core::making::HELPERS_TAB_GENERATION,
                            }),
                        })
                    }
                    _ => new_tab(&tab, hidden),
                };
                (self.mint_pane(), placement, Some(tab))
            }
            PanePlacement::JoinTab { tab, hidden } => {
                (self.mint_pane(), new_tab(&tab, hidden), None)
            }
            PanePlacement::Floating { tab, anchor, bounds } => {
                self.speaks_since(proto::version::FLOATING_PANES, "make a floating pane")?;
                let placed = proto::floating::floating_placement(
                    tab.as_str(),
                    anchor.as_ref().map(PaneId::as_str),
                    bounds,
                );
                (self.mint_pane(), placed, anchor.is_none().then_some(tab))
            }
            PanePlacement::InTree { pane, at } => {
                self.speaks_since(
                    proto::version::SPANNING,
                    "make a pane beside another machine's",
                )?;
                if !at.zoomed_panes.is_empty() {
                    self.speaks_since(proto::version::MULTI_PANE_ZOOM, "split into the zoom")?;
                }
                let floating = self.floating_record(&at.layout)?;
                (pane, in_tree(&at, floating), None)
            }
        })
    }

    fn create(&self, at: PanePlacement, new: NewPane) -> Result<Outcome, Refusal> {
        let NewPane { name, quiet, body, show_in_sidebar } = new;
        if show_in_sidebar == Some(false) {
            self.speaks_since(proto::version::PANE_SIDEBAR, "exclude a pane from the sidebar")?;
        }
        let (pane, placement, created_tab) = self.creation_target(at, &body)?;
        if matches!(&placement, placement::Where::NewTab(new_tab) if new_tab.hidden) {
            self.hides_and_quiets("make a hidden pane")?;
        }
        if quiet {
            self.hides_and_quiets("make a quiet pane")?;
        }
        let placement = Some(proto::Placement { r#where: Some(placement) });
        let callsigns_elsewhere =
            self.elsewhere.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let request = match body {
            NewPaneBody::Terminal { cwd, run, parent, prompt, typed } => {
                if typed.is_some() {
                    self.speaks_since(proto::version::PANE_TYPES, "make a pane of a type")?;
                }
                let (pane_type, args_json) =
                    typed.map(|typed| (typed.name, typed.args_json)).unzip();
                if parent.is_some() {
                    self.speaks_since(proto::version::HELPERS, "make a helper")?;
                }
                if prompt.is_some() {
                    self.speaks_since(
                        proto::version::FIRST_PROMPTS,
                        "hold a first prompt for a new pane's agent",
                    )?;
                }
                let (cwd, directory_inherited) = match cwd {
                    Some(Directory::Named(cwd)) => (Some(cwd), false),
                    Some(Directory::Inherited(cwd)) => (Some(cwd), true),
                    None => (None, false),
                };
                pane_request::Request::Create(pane_request::Create {
                    pane: pane.to_string(),
                    placement,
                    grid: None,
                    directory: cwd,
                    directory_inherited,
                    env: self.environment.clone().into_iter().collect(),
                    command: run,
                    prompt,
                    r#type: pane_type,
                    args_json: args_json.unwrap_or_default(),
                    name,
                    quiet,
                    show_in_sidebar,
                    parent: parent.map(|parent| parent.pane.to_string()),
                    callsigns_elsewhere,
                })
            }
            NewPaneBody::Canvas { document, opened_by } => {
                self.speaks_since(proto::version::CANVASES, "open a canvas")?;
                if document.kind == CanvasDocumentKind::Url {
                    self.speaks_since(proto::version::URL_CANVASES, "open a URL canvas")?;
                }
                if !document.daemon.is_empty() {
                    self.speaks_since(
                        proto::version::CANVAS_MACHINES,
                        "open a page of another machine",
                    )?;
                }
                pane_request::Request::CreateCanvas(pane_request::CreateCanvas {
                    pane: pane.to_string(),
                    placement,
                    name,
                    document: Some(proto::canvas::encode(document)),
                    quiet,
                    show_in_sidebar,
                    opened_by: opened_by.map(|pane| pane.to_string()),
                    callsigns_elsewhere,
                })
            }
            NewPaneBody::Conversation(target) => {
                self.speaks_since(proto::version::CONVERSATION_PANES, "open a conversation pane")?;
                pane_request::Request::CreateConversation(pane_request::CreateConversation {
                    pane: pane.to_string(),
                    placement,
                    conversation: Some(convert::conversation_target(target)),
                    callsigns_elsewhere,
                })
            }
        };
        let answer = self.pane_request(request).map_err(|refusal| match refusal {
            Refusal::Unanswered { detail, .. } => {
                Refusal::Unanswered { detail, made: Some(pane.clone()) }
            }
            refusal => refusal,
        })?;
        let callsign = match answer.detail {
            Some(answer::Detail::Created(created)) => Some(created.callsign),
            _ => None,
        };
        Ok(Outcome { created: Some(pane), callsign, created_tab, ..Outcome::default() })
    }

    /// Where a pane moved into an existing tab lands: beside the tab's last pane, when this
    /// daemon holds part of the tab, and otherwise in a new part of it here.
    fn placement_in(&self, tab: &TabId) -> placement::Where {
        let mirror = self.mirror.lock().unwrap_or_else(PoisonError::into_inner);
        match mirror.tree(tab).and_then(|root| root.panes().last().copied().cloned()) {
            Some(last) => beside(&last, Side::Right),
            // A part of a grouped tab starts unnamed, and the window names it after the rest
            // when the daemon announces it.
            None => new_tab(tab, false),
        }
    }

    /// Where a moved pane goes, and the tab the move makes, if it makes one.
    fn destination(
        &self,
        to: MoveDestination,
    ) -> Result<(placement::Where, Option<TabId>), Refusal> {
        Ok(match to {
            MoveDestination::Beside { pane, side, .. } => (beside(&pane, side), None),
            MoveDestination::NewTab { tab, name, hidden } => {
                let label = proto::Label { generation: u64::from(name.is_some()), text: name };
                let placement = placement::Where::NewTab(placement::NewTab {
                    floating: None,
                    tab: tab.to_string(),
                    label: Some(label),
                    hidden,
                });
                (placement, Some(tab))
            }
            MoveDestination::Tab { tab } => (self.placement_in(&tab), None),
            MoveDestination::InTree(at) => (in_tree(&at, self.floating_record(&at.layout)?), None),
        })
    }

    fn floating_record(
        &self,
        layout: &zeno_core::mirror::backend::CopyLayout,
    ) -> Result<Option<proto::FloatingPanes>, Refusal> {
        match self.speaks_since(proto::version::FLOATING_PANES, "hold floating panes") {
            Ok(()) => Ok(Some(convert::floating_record(layout))),
            Err(why) if !layout.floating.is_empty() || layout.root.is_none() => Err(why),
            Err(_) => Ok(None),
        }
    }

    fn is_quiet(&self, pane: &PaneId) -> bool {
        let mirror = self.mirror.lock().unwrap_or_else(PoisonError::into_inner);
        mirror.pane(pane).is_some_and(|held| held.quiet)
    }

    fn is_hidden_tab(&self, tab: &TabId) -> bool {
        let mirror = self.mirror.lock().unwrap_or_else(PoisonError::into_inner);
        mirror.tab(tab).is_some_and(|held| held.hidden)
    }

    fn is_zoomed(&self, pane: &PaneId) -> bool {
        let mirror = self.mirror.lock().unwrap_or_else(PoisonError::into_inner);
        mirror
            .pane(pane)
            .and_then(|held| mirror.tab(&held.tab))
            .is_some_and(|tab| tab.zoomed.contains(pane))
    }
}

/// A tab here, or this machine's part of a Zeno tab, unnamed.
fn new_tab(tab: &TabId, hidden: bool) -> placement::Where {
    proto::making::new_tab(tab.to_string(), hidden)
}

/// At a pane's leaf of a tab's whole tree. A part this makes starts unnamed, for the reason
/// [`new_tab`]'s does.
fn in_tree(at: &InTree, floating: Option<proto::FloatingPanes>) -> placement::Where {
    placement::Where::InTree(placement::InTree {
        zoomed_panes: at.zoomed_panes.iter().map(ToString::to_string).collect(),
        floating,
        tab: at.tab.to_string(),
        root: at.layout.root.as_ref().map(convert::copy_record),
        generation: at.generation,
        based_on: at.based_on,
        based_on_local_float_revision: at.based_on_local_float_revision,
        label: Some(proto::Label::default()),
        hidden: at.hidden,
        color: at.color.as_ref().map(|color| proto::TabColor {
            generation: color.generation,
            value: color.value.clone(),
        }),
    })
}

fn unchanged_if_already_so(answer: &proto::Answer) -> Outcome {
    let unchanged = answer.outcome() == proto::Outcome::AlreadySo;
    Outcome {
        unchanged,
        already_typed: unchanged && answer.reason == proto::CANCEL_ALREADY_TYPED,
        ..Outcome::default()
    }
}

fn beside(pane: &PaneId, side: Side) -> placement::Where {
    beside_at(pane, side, None)
}

fn beside_at(pane: &PaneId, side: Side, ratio: Option<f32>) -> placement::Where {
    proto::making::beside(pane.to_string(), convert::side(side), ratio)
}

impl BackendChannel for DaemonBackend {
    fn ensure_quick_terminal(&self) -> Result<PaneId, Refusal> {
        self.speaks_since(proto::version::QUICK_TERMINAL, "hold a quick terminal")?;
        let request =
            session_request::Request::EnsureQuickTerminal(session_request::EnsureQuickTerminal {
                env: self.environment.clone().into_iter().collect(),
            });
        let answer =
            self.ask(Service::Session(proto::SessionRequest { request: Some(request) }))?;
        match answer.detail {
            Some(answer::Detail::QuickTerminal(pane)) => Ok(PaneId::new(pane.pane)),
            _ => Err(Refusal::Unanswered {
                detail: "the daemon did not say which pane is the quick terminal".to_string(),
                made: None,
            }),
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm per intent, each a request")]
    fn submit(&self, intent: &BackendIntent) -> Result<Outcome, Refusal> {
        let done = Ok(Outcome::default());
        match intent.clone() {
            BackendIntent::CreatePane { placement, new } => self.create(placement, new),
            BackendIntent::WriteCanvas { pane, document } => {
                self.speaks_since(proto::version::CANVASES, "write a canvas")?;
                if document.kind == CanvasDocumentKind::Url {
                    self.speaks_since(proto::version::URL_CANVASES, "write a URL canvas")?;
                }
                if !document.daemon.is_empty() {
                    self.speaks_since(
                        proto::version::CANVAS_MACHINES,
                        "write a page of another machine",
                    )?;
                }
                let answer = self.pane_request(pane_request::Request::WriteCanvas(
                    pane_request::WriteCanvas {
                        pane: pane.to_string(),
                        document: Some(proto::canvas::encode(document)),
                    },
                ))?;
                let Some(answer::Detail::CanvasWritten(written)) = answer.detail else {
                    return Err(Refusal::Unanswered {
                        detail: "the daemon acknowledged the canvas write without a revision"
                            .into(),
                        made: None,
                    });
                };
                Ok(Outcome { canvas_revision: Some(written.revision), ..Outcome::default() })
            }
            BackendIntent::ClosePane { pane, by, after_turn, accepted_helpers } => {
                if after_turn {
                    self.speaks_since(
                        proto::version::CLOSE_AFTER_TURN,
                        "close a pane after its turn",
                    )?;
                }
                self.pane_request(pane_request::Request::Close(pane_request::Close {
                    pane: pane.to_string(),
                    by: by.map(|by| by.to_string()).unwrap_or_default(),
                    after_turn,
                    accepted_helpers,
                }))?;
                done
            }
            BackendIntent::ResizePane { pane, direction, fraction } => {
                self.pane_request(pane_request::Request::Resize(pane_request::Resize {
                    pane: pane.to_string(),
                    direction: convert::side(direction).into(),
                    fraction,
                }))?;
                done
            }
            BackendIntent::ZoomPane { pane } => {
                let zoomed = !self.is_zoomed(&pane);
                self.pane_request(pane_request::Request::Zoom(pane_request::Zoom {
                    pane: pane.to_string(),
                    zoomed,
                    panes: Vec::new(),
                }))?;
                done
            }
            BackendIntent::SetZoom { pane, panes } => {
                if panes.len() > 1 {
                    self.speaks_since(proto::version::MULTI_PANE_ZOOM, "zoom on multiple tiles")?;
                }
                let zoomed = !panes.is_empty();
                let (pane, panes) = match panes.as_slice() {
                    [only] => (only.to_string(), Vec::new()),
                    many => (pane.to_string(), many.iter().map(ToString::to_string).collect()),
                };
                self.pane_request(pane_request::Request::Zoom(pane_request::Zoom {
                    pane,
                    panes,
                    zoomed,
                }))?;
                done
            }
            BackendIntent::SwapPanes { pane, with } => {
                self.pane_request(pane_request::Request::Swap(pane_request::Swap {
                    pane: pane.to_string(),
                    with: with.to_string(),
                }))?;
                done
            }
            BackendIntent::MovePane { pane, to } => {
                if matches!(to, MoveDestination::NewTab { hidden: true, .. }) {
                    self.hides_and_quiets("hide a pane")?;
                }
                if let MoveDestination::InTree(at) = &to {
                    self.speaks_since(
                        zeno_daemon_proto::version::SPANNING,
                        "move a pane beside another machine's",
                    )?;
                    if !at.zoomed_panes.is_empty() {
                        self.speaks_since(
                            proto::version::MULTI_PANE_ZOOM,
                            "place a tile in a zoomed tab",
                        )?;
                    }
                }
                let (placement, created_tab) = self.destination(to)?;
                self.pane_request(pane_request::Request::Move(pane_request::Move {
                    pane: pane.to_string(),
                    placement: Some(proto::Placement { r#where: Some(placement) }),
                }))?;
                Ok(Outcome { created_tab, ..Outcome::default() })
            }
            BackendIntent::CloseTab { tab } => {
                self.tab_request(tab_request::Request::Close(tab_request::Close {
                    tab: tab.to_string(),
                }))?;
                done
            }
            BackendIntent::SetSplitRatio { tab, path, ratio } => {
                self.tab_request(tab_request::Request::SetSplitRatio(
                    tab_request::SetSplitRatio {
                        tab: tab.to_string(),
                        path: path.into_iter().map(|turn| convert::branch(turn).into()).collect(),
                        ratio,
                    },
                ))?;
                done
            }
            BackendIntent::RenamePane { pane, name } => {
                self.pane_request(pane_request::Request::Rename(pane_request::Rename {
                    pane: pane.to_string(),
                    name,
                }))?;
                done
            }
            BackendIntent::SetPaneColor { pane, color } => {
                self.speaks_since(proto::version::PERSON_COLORS, "set pane color")?;
                self.pane_request(pane_request::Request::SetColor(pane_request::SetColor {
                    pane: pane.to_string(),
                    color,
                }))?;
                done
            }
            BackendIntent::CompactPane { pane, focus, then, guards } => {
                if then.is_some() {
                    let since = zeno_daemon_proto::version::COMPACT_THEN;
                    self.speaks_since(since, "follow a compaction with a prompt")?;
                }
                let guards = self.compaction_guards(guards)?;
                let compact = pane_request::Compact { pane: pane.to_string(), focus, then, guards };
                let answer = self.pane_request(pane_request::Request::Compact(compact))?;
                Ok(unchanged_if_already_so(&answer))
            }
            BackendIntent::ClearPane { pane, then, guards } => {
                self.speaks_since(zeno_daemon_proto::version::CLEARS, "clear an agent")?;
                let guards = self.compaction_guards(guards)?;
                let clear = pane_request::Clear { pane: pane.to_string(), then, guards };
                let answer = self.pane_request(pane_request::Request::Clear(clear))?;
                Ok(unchanged_if_already_so(&answer))
            }
            BackendIntent::MarkUnread { pane } => {
                self.speaks_since(zeno_daemon_proto::version::MARKS_UNREAD, "mark a pane unread")?;
                let unseen = pane_request::Unseen { pane: pane.to_string() };
                self.pane_request(pane_request::Request::Unseen(unseen))?;
                done
            }
            BackendIntent::MarkSeen { pane } => {
                let seen = pane_request::Seen { panes: vec![pane.to_string()] };
                self.pane_request(pane_request::Request::Seen(seen))?;
                done
            }
            BackendIntent::SetPanePluginSettings { pane, plugin, set_json, unset } => {
                self.speaks_since(
                    zeno_daemon_proto::version::PLUGINS,
                    "set a plugin's settings for one pane",
                )?;
                let answer = self.pane_request(pane_request::Request::SetPluginSettings(
                    pane_request::SetPluginSettings {
                        pane: pane.to_string(),
                        plugin,
                        set_json: set_json.into_iter().collect(),
                        unset,
                    },
                ))?;
                Ok(unchanged_if_already_so(&answer))
            }
            BackendIntent::RestartAgent { pane, env, refuse_with_draft } => {
                self.speaks_since(zeno_daemon_proto::version::RESTARTS, "restart an agent")?;
                let restart = pane_request::Restart {
                    pane: pane.to_string(),
                    env: env.into_iter().collect(),
                    refuse_with_draft,
                };
                let service = Service::Pane(proto::PaneRequest {
                    request: Some(pane_request::Request::Restart(restart)),
                });
                let answer = self.ask_within(service, self.restart_patience())?;
                let restarted = match answer.detail {
                    Some(answer::Detail::Restarted(restarted)) => Some(Restarted {
                        program: restarted.program,
                        killed: restarted.killed,
                        typed: restarted.typed,
                        prompt_has_draft: restarted.prompt_has_draft,
                    }),
                    _ => None,
                };
                Ok(Outcome { restarted, ..Outcome::default() })
            }
            BackendIntent::RestartType { pane, start_over } => {
                self.speaks_since(zeno_daemon_proto::version::PANE_TYPES, "restart a pane's type")?;
                self.pane_request(pane_request::Request::RestartType(pane_request::RestartType {
                    pane: pane.to_string(),
                    start_over,
                }))?;
                done
            }
            BackendIntent::ReopenPane { pane, tab, at } => {
                self.speaks_since(
                    zeno_daemon_proto::version::REOPENS_PANES,
                    "reopen a closed pane",
                )?;
                let spanning = at.is_some();
                let service = if let Some(at) = at {
                    self.speaks_since(
                        proto::version::REOPEN_IN_TREE,
                        "reopen into a spanning tab",
                    )?;
                    let layout = Some(convert::floating_record(&at.layout));
                    let placement::Where::InTree(at) = in_tree(&at, layout) else { unreachable!() };
                    Service::Session(proto::SessionRequest {
                        request: Some(session_request::Request::ReopenAt(proto::ReopenAt {
                            pane,
                            at: Some(at),
                        })),
                    })
                } else {
                    let reopen = pane_request::Reopen { pane, tab: tab.to_string() };
                    Service::Pane(proto::PaneRequest {
                        request: Some(pane_request::Request::Reopen(reopen)),
                    })
                };
                // Seconds, at most: the pane starts once what ran in it has ended.
                let answer = self.ask_within(service, self.restart_patience())?;
                let Some(answer::Detail::Reopened(reopened)) = answer.detail else {
                    return done;
                };
                let tab = TabId::new(reopened.tab);
                // A tab it made that no window shows, as a helper's, is no window's to take.
                let shown = !spanning && reopened.made_tab && !self.is_hidden_tab(&tab);
                Ok(Outcome {
                    created: Some(PaneId::new(reopened.pane)),
                    callsign: Some(reopened.callsign),
                    created_tab: shown.then(|| tab.clone()),
                    reopened: Some(Reopened {
                        tab,
                        resumed: reopened.resumed,
                        callsign_taken: reopened.callsign_taken,
                        name_taken: reopened.name_taken,
                    }),
                    ..Outcome::default()
                })
            }
            BackendIntent::QuietPane { pane, quiet } => {
                self.hides_and_quiets("make a pane quiet")?;
                let quiet = quiet.unwrap_or_else(|| !self.is_quiet(&pane));
                self.pane_request(pane_request::Request::Quiet(pane_request::Quiet {
                    pane: pane.to_string(),
                    quiet,
                }))?;
                done
            }
            BackendIntent::RenameTab { tab, name, generation } => {
                self.tab_request(tab_request::Request::Rename(tab_request::Rename {
                    tab: tab.to_string(),
                    label: Some(proto::Label { text: name, generation }),
                }))?;
                done
            }
            BackendIntent::SetTabColor { tab, color } => {
                self.speaks_since(proto::version::PERSON_COLORS, "set tab color")?;
                self.tab_request(tab_request::Request::SetColor(tab_request::SetColor {
                    tab: tab.to_string(),
                    color: Some(proto::TabColor {
                        value: color.value,
                        generation: color.generation,
                    }),
                }))?;
                done
            }
            BackendIntent::SetTabTree {
                tab,
                layout,
                zoomed,
                generation,
                based_on,
                based_on_local_float_revision,
            } => {
                self.speaks_since(
                    zeno_daemon_proto::version::SPANNING,
                    "hold a tab spanning machines",
                )?;
                if zoomed.len() > 1 {
                    self.speaks_since(proto::version::MULTI_PANE_ZOOM, "zoom on multiple tiles")?;
                }
                let floating = self.floating_record(&layout)?;
                let mut zoomed_panes: Vec<_> = zoomed.iter().map(ToString::to_string).collect();
                let zoomed = if zoomed_panes.len() == 1 { zoomed_panes.pop() } else { None };
                self.tab_request(tab_request::Request::SetTree(tab_request::SetTree {
                    floating,
                    tab: tab.to_string(),
                    root: layout.root.as_ref().map(convert::copy_record),
                    zoomed,
                    zoomed_panes,
                    generation,
                    based_on,
                    based_on_local_float_revision,
                }))?;
                done
            }
            BackendIntent::SetFloating { pane, tab, change } => {
                self.speaks_since(proto::version::FLOATING_PANES, "change floating placement")?;
                self.pane_request(proto::floating::floating_request(
                    pane.to_string(),
                    Some(tab.to_string()),
                    change,
                ))?;
                done
            }
            BackendIntent::FloatOverWindow { pane, workstation, window, rev } => {
                use proto::window_float_request::{Ask, Float};
                self.window_float(Ask::Float(Float {
                    pane: pane.to_string(),
                    workstation_daemon: workstation,
                    window_id: window,
                    rev,
                }))?;
                done
            }
            BackendIntent::LeaveWindowFloat { pane, rev, show } => {
                use proto::window_float_request::{Ask, Release, Then};
                let then = if show { Then::ShowBack } else { Then::Hide };
                self.window_float(Ask::Release(Release {
                    pane: pane.to_string(),
                    rev,
                    then: then.into(),
                }))?;
                done
            }
            BackendIntent::SetTabHidden { tab, hidden, name } => {
                self.speaks_since(
                    zeno_daemon_proto::version::HELPERS,
                    if hidden { "hide a tab whole" } else { "show a hidden tab whole" },
                )?;
                self.tab_request(tab_request::Request::SetHidden(tab_request::SetHidden {
                    tab: tab.to_string(),
                    hidden,
                    label: name.map(|name| proto::Label {
                        text: Some(name),
                        generation: zeno_core::making::HELPERS_TAB_GENERATION,
                    }),
                }))?;
                done
            }
            BackendIntent::ParentClosed { parent, called, closing } => {
                self.speaks_since(
                    zeno_daemon_proto::version::HELPERS,
                    "free a closed parent's helpers",
                )?;
                self.pane_request(pane_request::Request::ParentClosed(
                    pane_request::MakerClosed {
                        parent: parent.to_string(),
                        called,
                        number: closing.map(|closing| closing.number),
                        at_ms: closing.map(|closing| closing.at_ms),
                    },
                ))?;
                done
            }
            BackendIntent::AdoptHelper { helper, parent, tab } => {
                self.speaks_since(proto::version::ADOPTION, "change a helper's parent")?;
                let answer =
                    self.pane_request(pane_request::Request::Adopt(pane_request::Adopt {
                        pane: helper.to_string(),
                        parent: parent.pane.to_string(),
                        tab: tab.to_string(),
                        label: Some(proto::Label {
                            text: Some(zeno_core::making::helpers_tab(&parent.name)),
                            generation: zeno_core::making::HELPERS_TAB_GENERATION,
                        }),
                    }))?;
                Ok(unchanged_if_already_so(&answer))
            }
        }
    }

    fn callsigns_elsewhere(&self, held: Vec<String>) {
        self.elsewhere.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&held);
        // The daemon keeps them too, for a pane made there with no list of its own, as `zeno
        // pane new` makes one straight on the daemon. Not waited on: this is the window's event
        // path, and an older daemon that refuses the request loses nothing it had.
        let keeps = zeno_daemon_proto::version::KEEPS_CALLSIGNS_ELSEWHERE;
        if let Some(control) = self.connection.control()
            && control.welcome().protocol.unwrap_or_default().minor >= keeps
        {
            drop(control.set_callsigns_elsewhere(held));
        }
    }

    fn run_plugin_action(
        &self,
        run: ActionRun<'_>,
        pane: Option<&PaneId>,
        caller_pane: Option<&PaneId>,
        tab: Option<&ActionTab>,
    ) -> Result<PluginActionStep, Refusal> {
        if tab.is_some() {
            self.speaks_since(proto::version::PLUGIN_ACTION_TABS, "run a plugin tab action")?;
        }
        let caller = match run.caller {
            ActionCaller::OmniBar => proto::PluginCaller::Omni,
            ActionCaller::Key => proto::PluginCaller::Key,
            ActionCaller::Program => proto::PluginCaller::Cli,
            ActionCaller::Canvas => {
                // An older daemon reads a caller it does not know as a program at a shell.
                self.speaks_since(proto::version::CANVAS_BRIDGE, "run an action for a canvas")?;
                proto::PluginCaller::Canvas
            }
        };
        self.step_plugin_action(session_request::Request::RunPluginAction(proto::RunPluginAction {
            action: run.action.to_string(),
            args_json: run.args_json.to_string(),
            selection: run.selection.map(str::to_string),
            pane: pane.map(ToString::to_string),
            caller: caller.into(),
            caller_pane: caller_pane.map(ToString::to_string),
            tab: tab.map(Into::into),
            ..Default::default()
        }))
    }

    fn run_workstation_action(
        &self,
        run: ActionRun<'_>,
        window: &zeno_core::plugin_action::ActionWindow,
    ) -> Result<PluginActionStep, Refusal> {
        self.speaks_since(proto::version::WORKSTATION_ACTIONS, "run a workstation action")?;
        let caller = match run.caller {
            ActionCaller::Key => proto::PluginCaller::Key,
            ActionCaller::OmniBar => proto::PluginCaller::Omni,
            _ => return Err(Refusal::Declined("a workstation action needs a window".into())),
        };
        self.step_plugin_action(session_request::Request::RunPluginAction(proto::RunPluginAction {
            action: run.action.to_string(),
            args_json: run.args_json.to_string(),
            selection: run.selection.map(str::to_string),
            caller: caller.into(),
            window: Some(window.into()),
            ..Default::default()
        }))
    }

    fn run_plugin_link(
        &self,
        action: &str,
        click: PluginLinkClick,
    ) -> Result<PluginActionStep, Refusal> {
        self.speaks_since(proto::version::PLUGIN_LINK_RULES, "run an action for a link")?;
        self.step_plugin_action(session_request::Request::RunPluginAction(proto::RunPluginAction {
            action: action.to_string(),
            caller: proto::PluginCaller::Link.into(),
            link: Some(link_message(click)),
            ..proto::RunPluginAction::default()
        }))
    }

    fn load_link_preview(
        &self,
        generation: &str,
        plugin: &str,
        rule: &str,
        matched: PluginLinkClick,
    ) -> Result<Option<Card>, Refusal> {
        self.speaks_since(proto::version::LINK_PREVIEW_LOADS, "load a link preview")?;
        let request = session_request::Request::LoadLinkPreview(proto::LoadLinkPreview {
            plugin: plugin.to_string(),
            rule: rule.to_string(),
            link: Some(link_message(matched)),
            generation: generation.to_string(),
        });
        let answer = self.ask_within(
            Service::Session(proto::SessionRequest { request: Some(request) }),
            LINK_PREVIEW_PATIENCE,
        )?;
        let Some(answer::Detail::LinkPreviewLoaded(loaded)) = answer.detail else {
            return Err(Refusal::Unanswered {
                detail: "the daemon did not send a link preview".into(),
                made: None,
            });
        };
        loaded
            .card
            .map(|card| {
                let draft = proto::overlay::card_draft(&card);
                overlay::validate_loaded_card(&draft, Limits::MOST_CARD_BYTES as usize)
                    .map_err(|_| Refusal::Declined("the daemon sent a card no window shows".into()))
            })
            .transpose()
    }

    fn answer_plugin_prompt(
        &self,
        id: u64,
        answer: PluginAnswer,
    ) -> Result<PluginActionStep, Refusal> {
        let window_closed = answer == PluginAnswer::WindowClosed;
        let mut answered =
            proto::AnswerPluginPrompt { id, window_closed, ..proto::AnswerPluginPrompt::default() };
        match answer {
            PluginAnswer::Given(PluginReply::Text(text)) => answered.answer = Some(text),
            PluginAnswer::Given(PluginReply::Picked(ids)) => {
                answered.picked = Some(proto::PluginPicked { ids });
            }
            PluginAnswer::Given(PluginReply::Confirmed { typed }) => {
                answered.answer = Some(typed);
                answered.confirmed = true;
            }
            PluginAnswer::Dismissed | PluginAnswer::WindowClosed => {}
        }
        self.step_plugin_action(session_request::Request::AnswerPluginPrompt(answered))
    }

    fn run_lua(&self, script: &LuaScript) -> Result<LuaRan, Refusal> {
        self.speaks_since(proto::version::LUA_SCRIPTS, "run Lua it is given")?;
        let timeout_ms = match script.timeout_ms {
            0 => proto::LUA_TIMEOUT_DEFAULT_MS,
            asked => asked.min(proto::LUA_TIMEOUT_MOST_MS),
        };
        // The daemon ends the script at its timeout and then has to say so.
        let margin = proto::PLUGIN_RUN_PATIENCE
            .saturating_sub(Duration::from_millis(proto::LUA_TIMEOUT_MOST_MS));
        let request = session_request::Request::RunLua(session_request::RunLua {
            source: script.source.clone(),
            chunk_name: script.chunk_name.clone(),
            pane: script.pane.clone(),
            timeout_ms,
            json: script.json,
        });
        let answer = self.ask_within(
            Service::Session(proto::SessionRequest { request: Some(request) }),
            Duration::from_millis(timeout_ms).saturating_add(margin),
        )?;
        match answer.detail {
            Some(answer::Detail::LuaRan(outcome)) => Ok(LuaRan {
                stdout: outcome.stdout,
                stderr: outcome.stderr,
                exit: outcome.exit,
                json: outcome.json,
            }),
            _ => Err(Refusal::Unanswered {
                detail: "the daemon did not send what the script ran to".into(),
                made: None,
            }),
        }
    }

    fn watch_lua(&self, watch: &LuaWatch) -> Result<LuaWatched, Refusal> {
        self.speaks_since(proto::version::LUA_SCRIPTS, "run Lua it is given")?;
        let request = session_request::Request::WatchLua(session_request::WatchLua {
            name: watch.name.clone(),
            source: watch.source.clone(),
            owner_pane: watch.owner_pane.clone(),
            ttl_ms: watch.ttl_ms,
        });
        let answer =
            self.ask(Service::Session(proto::SessionRequest { request: Some(request) }))?;
        match answer.detail {
            Some(answer::Detail::PluginStatus(report)) => Ok(LuaWatched {
                name: report.name,
                owner_pane: report.owner_pane,
                expires_at_ms: report.expires_at_ms,
            }),
            _ => Err(Refusal::Unanswered {
                detail: "the daemon did not send the plugin it loaded".into(),
                made: None,
            }),
        }
    }

    fn read_canvas(&self, pane: &PaneId) -> Result<CanvasRead, Refusal> {
        self.speaks_since(proto::version::CANVASES, "read a canvas")?;
        let answer =
            self.pane_request(pane_request::Request::ReadCanvas(pane_request::ReadCanvas {
                pane: pane.to_string(),
            }))?;
        let Some(answer::Detail::CanvasRead(read)) = answer.detail else {
            return Err(Refusal::Declined("the daemon did not return a canvas document".into()));
        };
        let document = read.document.ok_or_else(|| {
            Refusal::Declined("the daemon returned an empty canvas answer".into())
        })?;
        Ok(CanvasRead {
            revision: read.revision,
            document: proto::canvas::decode(document).map_err(Refusal::Declined)?,
            script_errors: read.script_errors.map(proto::canvas::decode_script_errors),
        })
    }

    fn emit_canvas(&self, pane: &PaneId, name: String, data_json: String) -> Result<(), Refusal> {
        self.speaks_since(proto::version::CANVAS_EVENTS, "send an event to a canvas")?;
        self.pane_request(pane_request::Request::EmitCanvas(proto::EmitCanvas {
            pane: pane.to_string(),
            name,
            data_json,
        }))?;
        Ok(())
    }

    fn report_canvas_script_errors(
        &self,
        pane: &PaneId,
        revision: u64,
        errors: Option<ScriptErrors>,
    ) -> Result<(), Refusal> {
        self.speaks_since(
            proto::version::CANVAS_SCRIPT_ERRORS,
            "keep a canvas page's script errors",
        )?;
        self.ask(Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::ReportCanvasScriptErrors(
                proto::ReportCanvasScriptErrors {
                    pane: pane.to_string(),
                    revision,
                    script_errors: errors.map(proto::canvas::encode_script_errors),
                },
            )),
        }))?;
        Ok(())
    }

    fn post_from_canvas(
        &self,
        pane: &PaneId,
        body: &str,
        group: Option<&str>,
        delivery: Option<&str>,
    ) -> Result<CanvasPosted, Refusal> {
        self.speaks_since(proto::version::CANVAS_BRIDGE, "post for a canvas")?;
        let answer = self.ask(Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::PostFromCanvas(proto::PostFromCanvas {
                pane: pane.to_string(),
                body: body.to_string(),
                group: group.map(str::to_string),
                delivery: delivery.map(str::to_string),
            })),
        }))?;
        let Some(answer::Detail::CanvasPosted(posted)) = answer.detail else {
            return Err(Refusal::Unanswered {
                detail: "the daemon took the canvas's post without saying where it kept it".into(),
                made: None,
            });
        };
        Ok(CanvasPosted { group: posted.group, seq: posted.seq })
    }

    fn read(&self, pane: &PaneId, scope: Scope) -> Result<PaneText, Refusal> {
        match scope {
            Scope::Newest(rows) => {
                let newest = zeno_daemon_proto::pane_text::newest(rows, |first_row, last| {
                    self.read_page(pane, first_row, last, false)
                })?;
                Ok(PaneText { text: newest.text, truncated: newest.truncated, turn: false })
            }
            Scope::Turn => {
                let turn = zeno_daemon_proto::pane_text::turn(|| self.read_page(pane, 0, 0, true))?;
                let Some(turn) = turn else {
                    return Err(Refusal::Declined(format!(
                        "{} predates reading what a pane's agent printed in its last turn, \
                         and read something else; read the newest rows with --rows instead, \
                         or let a newer Zeno take the daemon over",
                        self.description
                    )));
                };
                Ok(PaneText { text: turn.text, truncated: turn.truncated, turn: true })
            }
        }
    }

    fn find(&self, pane: &PaneId, text: &str) -> Result<PaneMatches, Refusal> {
        self.speaks_since(proto::version::PANE_SEARCH, "search a pane's history")?;
        let answer = self.pane_request(pane_request::Request::Find(pane_request::Find {
            pane: pane.to_string(),
            text: text.to_string(),
        }))?;
        let Some(answer::Detail::PaneMatches(matches)) = answer.detail else {
            return Err(Refusal::Declined(format!(
                "{} did not return pane search results",
                self.description
            )));
        };
        Ok(PaneMatches { rows: matches.rows, alternate: matches.alternate })
    }

    fn capture(&self, pane: &PaneId, base: Option<&str>) -> Result<Vec<u8>, Refusal> {
        self.speaks_since(proto::version::CAPTURES, "capture a pane's screen")?;
        let answer = self.pane_request(pane_request::Request::Capture(pane_request::Capture {
            pane: pane.to_string(),
            base: base.map(str::to_string),
        }))?;
        let Some(answer::Detail::Capture(capture)) = answer.detail else {
            return Err(Refusal::Declined(format!(
                "{} answered a capture with none; this is likely a bug in the daemon",
                self.description
            )));
        };
        Ok(prost::Message::encode_to_vec(&capture))
    }

    fn listen_ports(&self, pane: &PaneId) -> Result<Vec<std::net::SocketAddr>, Refusal> {
        use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
        self.speaks_since(proto::version::SSH_FORWARDS, "find listening ports")?;
        let answered =
            self.pane_request(pane_request::Request::ListenPorts(pane_request::ListenPorts {
                pane: pane.to_string(),
            }))?;
        let Some(answer::Detail::PanePorts(ports)) = answered.detail else {
            return Err(Refusal::Declined("the daemon did not return the pane's ports".into()));
        };
        ports
            .ports
            .into_iter()
            .map(|endpoint| {
                let port = u16::try_from(endpoint.port)
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(|| Refusal::Declined(format!("invalid port {}", endpoint.port)))?;
                let ip = if endpoint.ipv6 {
                    Ipv6Addr::LOCALHOST.into()
                } else {
                    Ipv4Addr::LOCALHOST.into()
                };
                Ok(SocketAddr::new(ip, port))
            })
            .collect()
    }

    fn find_in_list(
        &self,
        pane: &PaneId,
        text: &str,
        forward: Option<bool>,
        from: Option<u64>,
    ) -> Result<ListFound, Refusal> {
        self.speaks_since(proto::version::PANE_TYPES, "search a pane's list")?;
        let (pane, text) = (pane.to_string(), text.to_string());
        let find = pane_request::FindInList { pane, text, forward, from };
        let request = Some(pane_request::Request::FindInList(find));
        let answer =
            self.ask_within(Service::Pane(proto::PaneRequest { request }), LIST_FIND_PATIENCE)?;
        let Some(answer::Detail::ListFound(proto::ListFound { list, matching, at })) =
            answer.detail
        else {
            return Err(Refusal::Declined("the daemon did not say what it found".into()));
        };
        Ok(ListFound { list, matching, at })
    }

    fn file_at(&self, pane: &PaneId, row: u16) -> Result<Option<FileRef>, Refusal> {
        self.speaks_since(proto::version::PANE_TYPES, "say which file a row stands for")?;
        let asked = pane_request::FileAt { pane: pane.to_string(), row: row.into() };
        let request = Some(pane_request::Request::FileAt(asked));
        let answer = self.ask(Service::Pane(proto::PaneRequest { request }))?;
        let Some(answer::Detail::RowFile(proto::RowFile { file })) = answer.detail else {
            return Err(Refusal::Declined("the daemon did not say which file it is".into()));
        };
        Ok(file.map(Into::into))
    }

    fn drop_files(
        &self,
        pane: &PaneId,
        files: Vec<FileRef>,
        cell: Option<(u16, u16)>,
    ) -> Result<(), Refusal> {
        self.speaks_since(proto::version::PANE_TYPES, "hand dropped files to a pane's type")?;
        let asked = pane_request::DropFiles {
            pane: pane.to_string(),
            files: files.into_iter().map(Into::into).collect(),
            row: cell.map(|(row, _)| row.into()),
            col: cell.map(|(_, col)| col.into()),
        };
        let request = Some(pane_request::Request::DropFiles(asked));
        self.ask(Service::Pane(proto::PaneRequest { request })).map(drop)
    }

    fn grids(&self) -> Result<BTreeMap<PaneId, Grid>, Refusal> {
        let answer = self.ask(Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::ReadGrids(session_request::ReadGrids {})),
        }))?;
        let Some(answer::Detail::Grids(grids)) = answer.detail else {
            return Err(Refusal::Declined(format!(
                "{} answered a read of its panes' sizes with none; this is likely a bug in the \
                 daemon",
                self.description
            )));
        };
        Ok(grids
            .panes
            .into_iter()
            .map(|(pane, grid)| (PaneId::new(pane), Grid { cols: grid.cols, rows: grid.rows }))
            .collect())
    }

    /// A daemon that predates reading a prompt reads the one row and says nothing of it.
    fn prompt(&self, pane: &PaneId) -> Result<Option<String>, Refusal> {
        let answer = self.pane_request(pane_request::Request::Read(pane_request::Read {
            pane: pane.to_string(),
            last: 1,
            prompt: true,
            ..pane_request::Read::default()
        }))?;
        let Some(answer::Detail::Text(read)) = answer.detail else {
            return Err(Refusal::Declined(format!(
                "{} answered a read with no text; this is likely a bug in the daemon",
                self.description
            )));
        };
        Ok(read.prompt)
    }

    fn send(
        &self,
        pane: &PaneId,
        text: String,
        keys: Vec<String>,
        enter: bool,
        check_canonical: bool,
    ) -> Result<(), Refusal> {
        self.pane_request(pane_request::Request::Send(pane_request::Send {
            pane: pane.to_string(),
            text,
            keys,
            enter,
            when_idle: false,
            check_canonical,
        }))
        .map(|_| ())
    }

    fn send_when_idle(&self, pane: &PaneId, text: String) -> Result<(), Refusal> {
        self.speaks_since(
            proto::version::SENDS_WHEN_IDLE,
            "hold a send until the pane's agent is idle",
        )?;
        self.pane_request(pane_request::Request::Send(pane_request::Send {
            pane: pane.to_string(),
            text,
            keys: Vec::new(),
            enter: true,
            when_idle: true,
            ..Default::default()
        }))
        .map(|_| ())
    }

    fn runs_plugins(&self) -> Option<bool> {
        let control = self.connection.control()?;
        let minor = control.welcome().protocol.as_ref()?.minor;
        Some(minor >= zeno_daemon_proto::version::PLUGINS)
    }

    fn description(&self) -> &str {
        &self.description
    }
}

/// One daemon's panes' input, on its input connection.
#[derive(Debug)]
pub struct DaemonInput {
    connection: Arc<Connection>,
    /// libghostty's code for a key, from the library that has it.
    key_code: fn(Key) -> u32,
    description: String,
}

impl DaemonInput {
    pub fn new(
        connection: Arc<Connection>,
        key_code: fn(Key) -> u32,
        description: String,
    ) -> DaemonInput {
        DaemonInput { connection, key_code, description }
    }
}

impl InputSink for DaemonInput {
    fn send(&self, pane: &PaneId, event: InputEvent) -> Result<(), NotSent> {
        self.connection.send_input(convert::input(pane, event, self.key_code))
    }

    fn description(&self) -> &str {
        &self.description
    }
}

/// A daemon names the options alone when the pick says nothing more of them.
/// None for a kind of question this version does not know.
pub(crate) fn prompt_from_wire(prompt: proto::PluginPrompt) -> Option<PluginPrompt> {
    let asks = match prompt.asks? {
        plugin_prompt::Asks::Pick(pick) => PluginAsks::Pick(pick_from_wire(pick)),
        plugin_prompt::Asks::Input(input) => PluginAsks::Input { placeholder: input.placeholder },
        plugin_prompt::Asks::Confirm(confirm) => PluginAsks::Confirm(Confirm {
            // A tone this version does not know still asks its question.
            tone: proto::overlay::tone_of(confirm.tone()).unwrap_or(Tone::Warning),
            markdown: confirm.markdown,
            label: confirm.label,
            type_to_confirm: confirm.type_to_confirm,
        }),
    };
    Some(PluginPrompt { id: prompt.id, plugin: prompt.plugin, title: prompt.title, asks })
}

fn pick_from_wire(pick: proto::PluginPick) -> Pick {
    if pick.choices.is_empty() {
        return Pick { multiple: pick.multiple, ..Pick::one_of(pick.options) };
    }
    let options = pick
        .choices
        .into_iter()
        .map(|choice| PickOption {
            id: choice.id,
            label: choice.label,
            detail: choice.detail,
            section: choice.section,
            selected: choice.selected,
        })
        .collect();
    Pick { options, multiple: pick.multiple }
}
