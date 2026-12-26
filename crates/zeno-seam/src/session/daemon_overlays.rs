//! The overlay half of following a daemon: its overlay stream into [`super::overlays`], and what
//! the window tells it back, over the follower's own connection.
//!
//! A daemon gives an interactive card to one app, the foreground one among those following it,
//! so every daemon hears whenever this app comes to the front or leaves it. The connection
//! remembers that across a reconnect.
//!
//! A daemon names a pane in its overlays by the identity of the daemon holding it, which this
//! app never chose, so each daemon is asked its identity before its overlays are followed, and
//! again at every connection after one ended: a daemon that went away took its identity with it
//! (`overlays::detached`), and the one answering now may be its successor.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::Duration;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_client::control::Pending;
use zeno_daemon_client::follow::{Connection, OverlayNotify};
use zeno_daemon_proto as daemon_proto;

use super::overlays::{self, DaemonOverlays, Unsettled};

static FOLLOWED: LazyLock<Mutex<Followed>> = LazyLock::new(|| Mutex::new(Followed::default()));

#[derive(Default)]
struct Followed {
    daemons: HashMap<DaemonId, Following>,
    in_front: bool,
    next_token: u64,
    /// Set by a test that hands the window each stream message itself, in place of the daemons.
    stood_in_for: bool,
}

/// One daemon being followed. The token tells this follower's stream from one a follower of the
/// same daemon, since let go of, may still be handing over.
struct Following {
    token: u64,
    /// None until the follower has started.
    connection: Option<Arc<Connection>>,
    /// Whether the daemon was asked its identity and its overlays followed.
    overlays_followed: bool,
    /// Which of the follower's connections this is, counted from its first. One ends each time
    /// the daemon goes away.
    connection_count: u64,
    /// The connection the daemon was last asked its identity on.
    asked_on: Option<u64>,
}

struct Link;

impl DaemonOverlays for Link {
    fn follow(&self, daemon: &DaemonId, foreground: bool) {
        if let Some(connection) = connection(daemon) {
            drop(connection.follow_overlays(foreground));
        }
    }

    fn report(
        &self,
        daemon: &DaemonId,
        report: daemon_proto::ReportOverlay,
        origin: Option<overlays::ReportOrigin>,
    ) {
        let submitted = if let Some(daemon_proto::report_overlay::Report::Submitted(submitted)) =
            &report.report
        {
            Some((report.generation, submitted.submission.clone()))
        } else {
            None
        };
        let button =
            if let Some(daemon_proto::report_overlay::Report::Button(button)) = &report.report {
                origin.map(|origin| (origin, button.button.clone()))
            } else {
                None
            };
        if let Some(control) = connection(daemon).and_then(|connection| connection.control()) {
            let pending = control.report_overlay(report);
            if let Some((generation, submission)) = submitted {
                settle_submission(daemon.clone(), generation, submission, pending);
            } else if let Some((origin, button)) = button {
                settle_button(origin, button, pending);
            }
            return;
        }
        log::info(
            "overlay.report.unconnected",
            fields! { "daemon" => daemon.to_string(), "generation" => report.generation },
        );
        if let Some((generation, submission)) = submitted {
            overlays::submission_unsettled(
                daemon,
                generation,
                &submission,
                Unsettled::Uncertain("Zeno is not connected to the machine that asked"),
            );
        } else if let Some((origin, button)) = button {
            overlays::button_refused(
                &origin.window,
                &origin.card,
                &button,
                "Zeno is not connected to the machine that asked".to_string(),
            );
        }
    }
}

/// How long the daemon has to answer a submission before the person is told it may not have
/// arrived.
const SUBMISSION_PATIENCE: Duration = Duration::from_secs(10);

/// Waits off the main thread for the daemon's answer to a submission. The stream carries every
/// receipt for a submission the daemon took, so only a refusal, or no answer at all, is for this
/// thread to tell the window.
fn settle_submission(daemon: DaemonId, generation: u64, submission: String, pending: Pending) {
    let named = format!("zeno-overlay-submit-{generation}");
    let spawned = thread::Builder::new().name(named).spawn(move || {
        let unsettled = match pending.wait(SUBMISSION_PATIENCE) {
            Ok(answer) if answer.outcome() == daemon_proto::Outcome::Refused => {
                Unsettled::Refused(answer.reason)
            }
            Ok(_) => return,
            Err(_) => Unsettled::Uncertain("the machine that asked did not answer"),
        };
        overlays::submission_unsettled(&daemon, generation, &submission, unsettled);
    });
    if let Err(error) = spawned {
        log::warn("overlay.submit.unwatched", fields! { "error" => error.to_string() });
    }
}

/// Waits off the main thread for the daemon's answer to a button press so a refusal (such as
/// pressing a button that changed as the card was replaced) reaches the originating window instead
/// of being silently dropped.
fn settle_button(origin: overlays::ReportOrigin, button: String, pending: Pending) {
    let named = format!("zeno-overlay-button-{}", origin.card.generation);
    let spawned = thread::Builder::new().name(named).spawn(move || {
        let reason = match pending.wait(SUBMISSION_PATIENCE) {
            Ok(answer) if answer.outcome() == daemon_proto::Outcome::Refused => {
                // The daemon's reason names streams and generations, which are for the log.
                log::info("overlay.button.daemon_refused", fields! { "reason" => answer.reason });
                overlays::CARD_CHANGED.to_string()
            }
            Ok(_) => return,
            Err(_) => "the machine that asked did not answer".to_string(),
        };
        overlays::button_refused(&origin.window, &origin.card, &button, reason);
    });
    if let Err(error) = spawned {
        log::warn("overlay.button.unwatched", fields! { "error" => error.to_string() });
    }
}

fn connection(daemon: &DaemonId) -> Option<Arc<Connection>> {
    poison::lock(&FOLLOWED, "followed-overlays").daemons.get(daemon)?.connection.clone()
}

/// What a follower of `daemon` hands its overlay stream to, before the follower starts so that
/// not even its first snapshot is missed.
pub(super) fn starting(daemon: &DaemonId) -> OverlayNotify {
    let token = {
        let mut followed = poison::lock(&FOLLOWED, "followed-overlays");
        followed.next_token += 1;
        let token = followed.next_token;
        followed.daemons.insert(
            daemon.clone(),
            Following {
                token,
                connection: None,
                overlays_followed: false,
                connection_count: 0,
                asked_on: None,
            },
        );
        token
    };
    let daemon = daemon.clone();
    Arc::new(move |instance, stream| {
        let heard = || {
            let followed = poison::lock(&FOLLOWED, "followed-overlays");
            !followed.stood_in_for && current(&followed, &daemon, token)
        };
        overlays::received(&daemon, instance, stream, &heard);
    })
}

fn current(followed: &Followed, daemon: &DaemonId, token: u64) -> bool {
    followed.daemons.get(daemon).is_some_and(|following| following.token == token)
}

/// The follower of `daemon` started: reports and follows go over `connection`, and it follows
/// as the foreground app if this app is in front.
pub(super) fn started(daemon: &DaemonId, connection: &Arc<Connection>) {
    {
        let mut followed = poison::lock(&FOLLOWED, "followed-overlays");
        let Some(following) = followed.daemons.get_mut(daemon) else { return };
        following.connection = Some(Arc::clone(connection));
    }
    overlays::connect_unless_connected(Arc::new(Link));
    ask_identity_unless_asked(daemon);
}

/// The follower of `daemon` has the daemon's state from its current connection: the daemon is
/// asked its identity if it has not been on this connection.
pub(super) fn connected(daemon: &DaemonId) {
    ask_identity_unless_asked(daemon);
}

/// The follower of `daemon` lost its connection. The next one asks the daemon its identity again.
pub(super) fn disconnected(daemon: &DaemonId) {
    let mut followed = poison::lock(&FOLLOWED, "followed-overlays");
    if let Some(following) = followed.daemons.get_mut(daemon) {
        following.connection_count += 1;
    }
}

fn ask_identity_unless_asked(daemon: &DaemonId) {
    let (connection, asked) = {
        let mut followed = poison::lock(&FOLLOWED, "followed-overlays");
        let Some(following) = followed.daemons.get_mut(daemon) else { return };
        // Not started yet: starting asks.
        let Some(connection) = following.connection.clone() else { return };
        if following.asked_on == Some(following.connection_count) {
            return;
        }
        following.asked_on = Some(following.connection_count);
        (connection, Asked { token: following.token, on: following.connection_count })
    };
    let daemon = daemon.clone();
    let asking = thread::Builder::new()
        .name("overlay-identity".to_string())
        .spawn(move || follow_once_identified(&daemon, asked, &connection));
    if let Err(error) = asking {
        log::warn("overlay.identity.unasked", fields! { "error" => error.to_string() });
    }
}

/// Which follower of a daemon asked it its identity, and on which of that follower's connections.
#[derive(Clone, Copy)]
struct Asked {
    token: u64,
    on: u64,
}

/// Asks the daemon its identity once it answers, then follows its overlays again. The client
/// follows them on its own at every connection, so a card that arrived first and could not be
/// checked against the identity arrives again, in the snapshot that follow starts. A daemon that
/// does not say is still followed: a card naming one of its panes may then be refused, which the
/// run log says.
fn follow_once_identified(daemon: &DaemonId, asked: Asked, connection: &Connection) {
    let identity = identity_of(daemon, asked.token, connection);
    let in_front = {
        let mut followed = poison::lock(&FOLLOWED, "followed-overlays");
        let in_front = followed.in_front;
        // An answer from a connection that has since ended binds nothing: the daemon's cards
        // went with it, and the connection after it asks again.
        let Some(following) = followed
            .daemons
            .get_mut(daemon)
            .filter(|it| it.token == asked.token && it.connection_count == asked.on)
        else {
            return;
        };
        following.overlays_followed = true;
        in_front
    };
    match identity {
        Ok(identity) => overlays::bound(daemon, identity),
        Err(why) => log::warn(
            "overlay.identity.unknown",
            fields! {
                "daemon" => daemon.to_string(),
                "why" => why,
                "impact" => "a card this daemon aims at one of its panes is not drawn",
            },
        ),
    }
    drop(connection.follow_overlays(in_front));
}

/// The identity the daemon drew for itself, which the answer to a request for its usage
/// records carries. Asking for no file's records costs it a directory listing.
fn identity_of(daemon: &DaemonId, token: u64, connection: &Connection) -> Result<String, String> {
    use daemon_proto::session_request::Request;
    use zeno_daemon_client::follow::SnapshotFailure;
    loop {
        match connection.wait_for_snapshot(super::patience::patience(super::FIRST_SNAPSHOT)) {
            Ok(()) => break,
            Err(SnapshotFailure::Unsupported(why)) => return Err(why),
            Err(SnapshotFailure::TimedOut) => {
                if !current(&poison::lock(&FOLLOWED, "followed-overlays"), daemon, token) {
                    return Err("no longer followed".to_string());
                }
            }
        }
    }
    let control = connection.control().ok_or("not connected")?;
    let asked = daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(Request::PullTelemetry(daemon_proto::PullTelemetry {
            cursors: Vec::new(),
            max_bytes: 0,
        })),
    });
    let answer = control.ask(asked).wait(connection.patience()).map_err(|_| "unanswered")?;
    match answer.detail {
        Some(daemon_proto::answer::Detail::TelemetryPull(pull)) if !pull.daemon.is_empty() => {
            Ok(pull.daemon)
        }
        _ => Err(answer.reason),
    }
}

/// `daemon` is no longer followed: nothing more of its stream lands and nothing more is sent.
/// Its cards go with [`overlays::detached`], which the caller runs once the session is unlocked.
pub(super) fn stopped(daemon: &DaemonId) {
    poison::lock(&FOLLOWED, "followed-overlays").daemons.remove(daemon);
}

/// Whether this app is in front, as the daemons were last told.
pub(super) fn in_front() -> bool {
    poison::lock(&FOLLOWED, "followed-overlays").in_front
}

/// This app came to the front or left it: every daemon followed hears, so it gives the
/// interactive cards to whichever app is in front.
pub(super) fn app_in_front(in_front: bool) {
    let connections: Vec<Arc<Connection>> = {
        let mut followed = poison::lock(&FOLLOWED, "followed-overlays");
        if followed.in_front == in_front {
            return;
        }
        followed.in_front = in_front;
        followed
            .daemons
            .values()
            .filter(|following| following.overlays_followed)
            .filter_map(|following| following.connection.clone())
            .collect()
    };
    log::info("overlay.foreground", fields! { "in_front" => in_front });
    for connection in connections {
        drop(connection.follow_overlays(in_front));
    }
}

/// Stops hearing the daemons' own overlay streams, for a test that hands the window each message
/// itself.
pub(crate) fn stand_in_for_daemons() {
    poison::lock(&FOLLOWED, "followed-overlays").stood_in_for = true;
}

/// Puts everything back as a fresh process has it.
pub(super) fn forget() {
    *poison::lock(&FOLLOWED, "followed-overlays") = Followed::default();
}
