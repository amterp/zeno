//! The SSH machines in `muster daemons`, and `muster daemons reconnect`.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use std::time::Duration;

use clap::Subcommand;
use muster_daemon_proto as proto;
use muster_daemon_proto::MachineLinkStatus;
use muster_daemon_proto::session_request::Request;
use muster_ssh::{LinkTimes, RoundTrips};
use serde_json::{Value, json};

use crate::{Trouble, forward};

const ASKING: Duration = Duration::from_secs(5);

/// Each of a machine's two timings gets this long.
const TIMING: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Close an SSH machine's connection and open another
    Reconnect {
        /// Name of the SSH daemon in config.toml
        daemon: String,
    },
}

pub(crate) fn run(
    command: &Command,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<String, Trouble> {
    let Command::Reconnect { daemon } = command;
    let asked = proto::ReconnectMachineLink { name: daemon.clone() };
    ask(Request::ReconnectMachineLink(asked), environment)?;
    Ok(if json {
        json!({ "reconnecting": daemon }).to_string()
    } else {
        format!("reconnecting to {daemon}; `muster daemons` says how it is")
    })
}

/// `rendered`, the daemons on this machine, with the machines its SSH coordinator reaches after
/// them: as it was where there are none, or where no coordinator lists them.
pub(crate) fn after_daemons(
    rendered: String,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> String {
    let listed = Request::ListMachineLinks(proto::ListMachineLinks {});
    let Ok(proto::Answer { detail: Some(proto::answer::Detail::MachineLinks(listed)), .. }) =
        ask(listed, environment)
    else {
        return rendered;
    };
    if listed.links.is_empty() {
        return rendered;
    }
    let timed = timed(listed.links);
    if json {
        let Ok(mut value) = serde_json::from_str::<Value>(&rendered) else { return rendered };
        value["ssh_machines"] =
            timed.iter().map(|(link, times)| row(link, times.as_ref())).collect();
        return value.to_string();
    }
    let machines: Vec<String> =
        timed.iter().map(|(link, times)| lines(link, times.as_ref())).collect();
    format!(
        "{}\n\nSSH machines\n{}\n\nReopen a connection with: muster daemons reconnect <machine>",
        rendered.trim_end(),
        machines.join("\n")
    )
}

fn ask(request: Request, environment: &BTreeMap<String, String>) -> Result<proto::Answer, Trouble> {
    forward::ask(request, environment, ASKING, proto::version::LINK_HEALTH)
}

/// Each machine with the times of its connection, taken side by side; none for one that has no
/// connection to time.
fn timed(links: Vec<MachineLinkStatus>) -> Vec<(MachineLinkStatus, Option<LinkTimes>)> {
    std::thread::scope(|scope| {
        let timing: Vec<_> = links
            .into_iter()
            .map(|link| {
                scope.spawn(move || {
                    let times = (!link.control_socket.is_empty()).then(|| {
                        LinkTimes::measure(&link.control_socket, TIMING, || daemon_times(&link))
                    });
                    (link, times)
                })
            })
            .collect();
        timing.into_iter().filter_map(|timing| timing.join().ok()).collect()
    })
}

fn daemon_times(link: &MachineLinkStatus) -> Result<Vec<Duration>, String> {
    let socket = Path::new(&link.local_socket);
    muster_daemon_launch::latency::round_trips(socket, RoundTrips::TAKEN, TIMING)
}

fn lines(link: &MachineLinkStatus, times: Option<&LinkTimes>) -> String {
    let mut headline = format!("{} · {}", link.name, link.state.replace('_', " "));
    if let Some(on) = &link.interface {
        let _ = write!(headline, " · on {on}");
        if let Some(now) = link.preferred_interface.as_ref().filter(|now| *now != on) {
            let _ = write!(headline, ", where {now} would be used now");
        }
    }
    let mut lines = vec![headline];
    if !link.detail.is_empty() {
        lines.push(format!("  {}", link.detail));
    }
    if let Some(times) = times {
        let ssh = match &times.ssh {
            &Ok(RoundTrips { median, worst, count }) => {
                format!("SSH round trip {}, worst {} of {count}", spelled(median), spelled(worst))
            }
            Err(why) => format!("SSH round trip not known: {why}"),
        };
        let daemon = match (&times.daemon, times.daemon_adds()) {
            (Err(why), _) => why.clone(),
            (Ok(_), Some(adds)) => format!("its daemon adds {}", spelled(adds)),
            (Ok(all), None) => format!("its daemon answers in {}", spelled(all.median)),
        };
        lines.push(format!("  {ssh} · {daemon}"));
    }
    lines.join("\n")
}

/// Whole milliseconds, with one that rounds to none said to be under one.
fn spelled(took: Duration) -> String {
    match milliseconds(took) {
        0 => "under 1 ms".to_string(),
        whole => format!("{whole} ms"),
    }
}

fn milliseconds(took: Duration) -> u64 {
    u64::try_from((took + Duration::from_micros(500)).as_millis()).unwrap_or(u64::MAX)
}

fn row(link: &MachineLinkStatus, times: Option<&LinkTimes>) -> Value {
    let ssh = times.map(|times| &times.ssh);
    let daemon = times.map(|times| &times.daemon);
    let of = |trips: Option<&Result<RoundTrips, String>>, part: fn(&RoundTrips) -> Duration| {
        trips.and_then(|trips| trips.as_ref().ok()).map(|trips| milliseconds(part(trips)))
    };
    let problem = |trips: Option<&Result<RoundTrips, String>>| {
        trips.and_then(|trips| trips.as_ref().err()).cloned()
    };
    json!({
        "daemon": link.name,
        "host": link.host,
        "state": link.state,
        "detail": link.detail,
        "interface": link.interface,
        "preferred_interface": link.preferred_interface,
        "ssh_round_trip_ms": of(ssh, |trips| trips.median),
        "ssh_round_trip_worst_ms": of(ssh, |trips| trips.worst),
        "ssh_problem": problem(ssh),
        "daemon_round_trip_ms": of(daemon, |trips| trips.median),
        "daemon_adds_ms": times.and_then(LinkTimes::daemon_adds).map(milliseconds),
        "daemon_problem": problem(daemon),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> MachineLinkStatus {
        MachineLinkStatus {
            name: "devenv".into(),
            host: "dev@devenv".into(),
            state: "connected".into(),
            interface: Some("en0".into()),
            preferred_interface: Some("en0".into()),
            ..MachineLinkStatus::default()
        }
    }

    fn took(ms: &[u64]) -> Result<RoundTrips, String> {
        RoundTrips::of(ms.iter().copied().map(Duration::from_millis).collect())
            .ok_or_else(|| "none".to_string())
    }

    #[test]
    fn a_connected_machine_says_where_the_delay_is() {
        let times =
            LinkTimes { ssh: took(&[24, 310, 23, 25, 22]), daemon: took(&[26, 26, 27, 25, 26]) };
        assert_eq!(
            lines(&connected(), Some(&times)),
            "devenv · connected · on en0\n  SSH round trip 24 ms, worst 310 ms of 5 · its daemon \
             adds 2 ms"
        );
        let row = row(&connected(), Some(&times));
        assert_eq!(
            (&row["ssh_round_trip_ms"], &row["ssh_round_trip_worst_ms"], &row["daemon_adds_ms"]),
            (&json!(24), &json!(310), &json!(2)),
            "{row}"
        );
    }

    #[test]
    fn a_connection_on_another_interface_than_the_preferred_one_says_so() {
        let link = MachineLinkStatus { preferred_interface: Some("en8".into()), ..connected() };
        assert_eq!(lines(&link, None), "devenv · connected · on en0, where en8 would be used now");
    }

    #[test]
    fn a_daemon_that_does_not_answer_is_told_from_a_connection_that_does_not() {
        let silent = LinkTimes { ssh: took(&[20]), daemon: Err("the daemon is silent".into()) };
        assert!(lines(&connected(), Some(&silent)).ends_with("of 1 · the daemon is silent"));
        let stuck = LinkTimes { ssh: Err("nothing came back".into()), daemon: took(&[40]) };
        let said = lines(&connected(), Some(&stuck));
        assert!(
            said.ends_with("not known: nothing came back · its daemon answers in 40 ms"),
            "{said}"
        );
        let row = row(&connected(), Some(&stuck));
        assert_eq!(row["ssh_problem"], json!("nothing came back"), "{row}");
        assert!(row["ssh_round_trip_ms"].is_null() && row["daemon_adds_ms"].is_null(), "{row}");
    }

    #[test]
    fn a_machine_that_is_down_says_why_and_has_no_times() {
        let link = MachineLinkStatus {
            name: "devenv".into(),
            state: "authentication_failed".into(),
            detail: "Permission denied (publickey).".into(),
            ..MachineLinkStatus::default()
        };
        assert_eq!(
            lines(&link, None),
            "devenv · authentication failed\n  Permission denied (publickey)."
        );
        assert!(row(&link, None)["ssh_problem"].is_null());
    }
}
