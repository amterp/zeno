//! Warning about an SSH machine that stays slow to answer, and opening its connection again.
//!
//! What counts as slow is `zeno_core::link_latency`'s, and the follower takes the times. What is
//! here is the problem the two make: raised once ssh and the daemon have been timed apart, so that
//! the sentence says which of them is slow and offers to reconnect only where that could help.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::link_latency::{LinkLatency, SLOW_IN_A_ROW, SshLatency, Turned};
use zeno_core::problems::{Remedy, Severity};
use zeno_daemon_client::follow::Measuring;
use zeno_daemon_client::latency;
use zeno_ssh::{LinkTimes, RoundTrips};

use super::problems::raise_problem_with_remedy;
use super::{SESSION, WindowId, clear_problem, machine_links};

/// `[ssh_latency]` as the config file last said it, or none for what it ships as.
static LIMITS: Mutex<Option<SshLatency>> = Mutex::new(None);

/// Held while a machine's latency is read and its problem raised or cleared to match, so that a
/// warning worded on one thread cannot land after another has cleared it. Taken before the
/// session's lock, never while holding it.
static TELLING: Mutex<()> = Mutex::new(());

/// How long ssh and the daemon each have to answer while the warning is being worded.
const WITHIN: Duration = Duration::from_secs(3);

fn limits() -> SshLatency {
    poison::lock(&LIMITS, "ssh-latency").unwrap_or_default()
}

fn problem_key(daemon: &DaemonId) -> String {
    format!("ssh-slow:{daemon}")
}

/// How a follower times its daemon now.
pub(super) fn measuring() -> Option<Measuring> {
    let limits = limits();
    Some(Measuring { every: limits.measure_every?, within: limits.unanswered_after() })
}

pub(crate) fn set(new: SshLatency) {
    let _telling = poison::lock(&TELLING, "telling-ssh-latency");
    // Stored under the session's lock, which `follow` holds while it reads these, as
    // `set_daemon_settings` does.
    let judged_afresh: Vec<DaemonId> = {
        let mut session = poison::lock(&SESSION, "session");
        if poison::lock(&LIMITS, "ssh-latency").replace(new).unwrap_or_default() == new {
            return;
        }
        let measuring = measuring();
        for backend in session.backends.values_mut() {
            backend.follower.measure(measuring);
            backend.latency = LinkLatency::default();
        }
        session.backends.keys().cloned().collect()
    };
    for daemon in judged_afresh {
        clear_problem(&problem_key(&daemon), "the config file changed what counts as slow");
    }
}

/// Back to what ships, for a [`super::reset`].
pub(super) fn forget() {
    *poison::lock(&LIMITS, "ssh-latency") = None;
}

/// Takes one round trip to `daemon`, none for one it never answered.
pub(super) fn measured(daemon: &DaemonId, took: Option<Duration>) {
    let limits = limits();
    // Turned off since this one was sent.
    if limits.measure_every.is_none() || crate::watchdog::link_delayed(daemon) {
        return;
    }
    let _telling = poison::lock(&TELLING, "telling-ssh-latency");
    let turned = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get_mut(daemon) else { return };
        backend.latency.measured(took, &limits)
    };
    match turned {
        Some(Turned::Slow) => {
            log::warn(
                "ssh.latency.slow",
                fields! {
                    "daemon" => daemon.to_string(),
                    "last_ms" => took.map_or("unanswered".to_string(), |took| {
                        took.as_millis().to_string()
                    }),
                    "impact" => "what is typed in this machine's panes shows late",
                    "check" => "`zeno daemons`, which times ssh and the daemon apart; the \
                                problem in the agent list says which of them was slow",
                },
            );
            word_and_raise(daemon.clone(), limits);
        }
        Some(Turned::Quick) => {
            log::info("ssh.latency.quick", fields! { "daemon" => daemon.to_string() });
            clear_problem(&problem_key(daemon), "it answers quickly again");
        }
        None => {}
    }
}

pub(crate) fn delivery_delayed(daemon: &DaemonId) {
    let _telling = poison::lock(&TELLING, "telling-ssh-latency");
    if let Some(backend) = poison::lock(&SESSION, "session").backends.get_mut(daemon) {
        backend.latency = LinkLatency::default();
    }
    clear_problem(&problem_key(daemon), "daemon log delivery was delayed");
}

/// The connection to `daemon` ended, or nothing follows it any more: what it took before says
/// nothing about the next one.
pub(super) fn disconnected(daemon: &DaemonId) {
    let _telling = poison::lock(&TELLING, "telling-ssh-latency");
    if let Some(backend) = poison::lock(&SESSION, "session").backends.get_mut(daemon) {
        backend.latency = LinkLatency::default();
    }
    clear_problem(&problem_key(daemon), "the connection it was about ended");
}

/// Times ssh and the daemon apart, then raises the problem if the machine is still slow.
fn word_and_raise(daemon: DaemonId, limits: SshLatency) {
    let spawned =
        std::thread::Builder::new().name("zeno-ssh-latency".to_string()).spawn(move || {
            let times = times(&daemon);
            let _telling = poison::lock(&TELLING, "telling-ssh-latency");
            if crate::watchdog::link_delayed(&daemon) {
                return;
            }
            let worded = worded(&daemon, &times, &limits);
            {
                let mut session = poison::lock(&SESSION, "session");
                let Some(backend) = session.backends.get_mut(&daemon) else { return };
                if !backend.latency.is_slow() {
                    return;
                }
                if worded.is_none() {
                    log::info("ssh.latency.passed", fields! { "daemon" => daemon.to_string() });
                    backend.latency = LinkLatency::default();
                }
            }
            let Some((detail, reconnecting_helps)) = worded else { return };
            let remedy = reconnecting_helps.then(|| Remedy::ReconnectSsh(daemon.clone()));
            raise_problem_with_remedy(
                &problem_key(&daemon),
                Severity::Warning,
                &detail,
                remedy.as_ref(),
            );
        });
    if let Err(error) = spawned {
        log::warn(
            "ssh.latency.unworded",
            fields! {
                "error" => error.to_string(),
                "impact" => "the agent list does not say that this machine is slow",
                "check" => "whether this process has run out of threads",
            },
        );
    }
}

fn times(daemon: &DaemonId) -> LinkTimes {
    let socket = poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map(|backend| backend.socket_path.clone())
        .unwrap_or_default();
    let time_daemon = || latency::round_trips(Path::new(&socket), RoundTrips::TAKEN, WITHIN);
    match machine_links::link_of(daemon) {
        Ok(link) => LinkTimes::measure(&link.control_socket, WITHIN, time_daemon),
        Err(why) => LinkTimes {
            ssh: Err(why),
            daemon: time_daemon()
                .and_then(|took| RoundTrips::of(took).ok_or_else(|| "it was not asked".into())),
        },
    }
}

/// The problem's sentence, and whether reconnecting could help: not where ssh is quick and the
/// daemon behind it is what is slow. None where the two together are quick by now, which leaves
/// neither to blame.
fn worded(daemon: &DaemonId, times: &LinkTimes, limits: &SshLatency) -> Option<(String, bool)> {
    if times.daemon.as_ref().is_ok_and(|both| both.median <= limits.warn_above) {
        return None;
    }
    let slow = format!(
        "{daemon} has been slow to answer, over {} ms {SLOW_IN_A_ROW} times in a row, so what you \
         type in its panes shows late.",
        limits.warn_above.as_millis()
    );
    let in_ms = |trips: &RoundTrips| trips.median.as_millis();
    let (found, reconnecting_helps) = match (&times.ssh, &times.daemon) {
        (Ok(ssh), Ok(_)) => {
            let adds = times.daemon_adds().unwrap_or_default();
            (
                format!("SSH takes {} ms and its daemon adds {} ms.", in_ms(ssh), adds.as_millis()),
                ssh.median >= adds,
            )
        }
        (Ok(ssh), Err(why)) => (
            format!("SSH takes {} ms, and its daemon could not be timed: {why}.", in_ms(ssh)),
            ssh.median > limits.warn_above,
        ),
        (Err(why), _) => (format!("SSH could not be timed: {why}."), true),
    };
    let advice = if reconnecting_helps {
        "A new connection helps when this machine has changed networks."
    } else {
        "The delay is on that machine rather than in the connection, so look at what is keeping it \
         busy."
    };
    Some((format!("{slow} {found} {advice}"), reconnecting_helps))
}

/// Opens a new SSH connection to `daemon`'s machine. Empty, or a machine that is not reached over
/// SSH, means the one the keyboard's pane is on, or else the only one there is.
pub(crate) fn reconnect(window: WindowId, daemon: &DaemonId) -> Result<(), String> {
    let keyboard = poison::lock(&SESSION, "session").keyboard_key(window);
    let named = Some(daemon.to_string()).filter(|named| !named.is_empty());
    let named = named.or_else(|| keyboard.map(|key| key.daemon.to_string()));
    let chosen = chosen(named.as_deref(), &machine_links::machines())?;
    machine_links::reconnect(&DaemonId::new(&chosen))
}

fn chosen(named: Option<&str>, remote: &[String]) -> Result<String, String> {
    if let Some(named) = named.filter(|named| remote.iter().any(|held| held == named)) {
        return Ok(named.to_string());
    }
    match remote {
        [] => Err("Zeno is attached to no SSH machine, so there is nothing to reconnect.".into()),
        [only] => Ok(only.clone()),
        several => Err(format!(
            "Zeno is attached to several SSH machines: {}. Go to a pane on the one you mean, or \
             run `zeno daemons reconnect MACHINE`.",
            several.join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn took(ms: u64) -> Result<RoundTrips, String> {
        RoundTrips::of(vec![Duration::from_millis(ms)]).ok_or_else(|| "none".to_string())
    }

    fn said(ssh: Result<RoundTrips, String>, daemon: Result<RoundTrips, String>) -> (String, bool) {
        let times = LinkTimes { ssh, daemon };
        worded(&DaemonId::new("devenv"), &times, &SshLatency::default()).unwrap()
    }

    #[test]
    fn a_machine_that_is_quick_again_by_now_blames_nobody() {
        let times = LinkTimes { ssh: took(20), daemon: took(45) };
        assert_eq!(worded(&DaemonId::new("devenv"), &times, &SshLatency::default()), None);
    }

    #[test]
    fn a_slow_connection_is_blamed_on_ssh_and_offers_to_reconnect() {
        let (detail, helps) = said(took(820), took(850));
        assert_eq!(
            detail,
            "devenv has been slow to answer, over 500 ms 3 times in a row, so what you type in its \
             panes shows late. SSH takes 820 ms and its daemon adds 30 ms. A new connection helps \
             when this machine has changed networks."
        );
        assert!(helps);
    }

    #[test]
    fn a_slow_daemon_behind_a_quick_connection_offers_no_reconnect() {
        let (detail, helps) = said(took(20), took(900));
        assert!(
            detail.contains("SSH takes 20 ms and its daemon adds 880 ms. The delay is on that")
        );
        assert!(!helps);
        let (_, helps) = said(took(20), Err("it did not answer".into()));
        assert!(!helps, "ssh is quick, so the silence is the daemon's");
    }

    #[test]
    fn a_connection_that_cannot_be_timed_offers_to_reconnect() {
        let (detail, helps) = said(Err("nothing came back".into()), Err("silent".into()));
        assert!(detail.contains("SSH could not be timed: nothing came back."), "{detail}");
        assert!(helps);
    }

    #[test]
    fn the_machine_reconnected_is_the_panes_or_else_the_only_one() {
        let one = ["devenv".to_string()];
        let two = ["devenv".to_string(), "gpu".to_string()];
        assert_eq!(chosen(Some("gpu"), &two), Ok("gpu".into()));
        assert_eq!(chosen(Some("local"), &one), Ok("devenv".into()));
        assert_eq!(chosen(None, &one), Ok("devenv".into()));
        let several = chosen(Some("local"), &two).unwrap_err();
        assert!(several.contains("devenv, gpu"), "{several}");
        assert!(several.contains("zeno daemons reconnect"), "{several}");
        assert!(chosen(Some("local"), &[]).unwrap_err().contains("no SSH machine"));
    }
}
