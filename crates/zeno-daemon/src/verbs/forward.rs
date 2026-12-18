//! The verbs on SSH forwards (`forward.add`, `forward.remove`, `forward.open`) and the read of
//! them, done by the request `zeno forward` makes of the daemon that holds the SSH links. None is
//! carried to another machine, so a plugin or a program on an SSH machine cannot open a port on the
//! workstation.

use std::sync::Arc;

use proto::forward_endpoint::Address;
use proto::forward_request::{Action, List};
use zeno_api as api;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto::{self as proto, peer_reply};
use zeno_lua::forward::ForwardChange;
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::Verbs;
use super::carry::Carried;
use crate::session::{HANDING_OVER, Reply, Shared};

/// Makes the change on a thread of its own, since setting a forward up takes SSH round trips.
pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    change: &ForwardChange,
) -> Carried {
    if !shared.machine_links.configured() {
        return Carried::Ended(explained(
            Reason::Unsupported,
            "only the daemon on the machine Zeno's app runs on holds SSH forwards",
        ));
    }
    let verb = change.verb();
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        let change = change.clone();
        move || {
            let ending = changed(&shared, change);
            if let Some(reason) = ending.reason {
                let why = match &ending.detail {
                    Some(Detail::Explanation { message }) => message.as_str(),
                    _ => "",
                };
                log::info(
                    "verb.refused",
                    fields! { "verb" => verb.as_str(), "reason" => reason.as_str(), "why" => why },
                );
            }
            verbs.ended(use_id, ending);
        }
    };
    match std::thread::Builder::new().name("verb forward".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            log::warn(
                "verb.forward.no_thread",
                fields! {
                    "verb" => verb.as_str(),
                    "error" => error,
                    "impact" => "no forward was changed; calling again under the operation is safe",
                    "check" => "whether the daemon is out of threads",
                },
            );
            Carried::Ended(Ending::refused(Reason::Cannot))
        }
    }
}

/// The forwards of `machine`, or of every machine. `unsupported` where no SSH links are held.
pub(crate) fn list(shared: &Shared, machine: Option<&str>) -> Result<Vec<api::Forward>, Reason> {
    if !shared.machine_links.configured() {
        return Err(Reason::Unsupported);
    }
    let list = Action::List(List { machine: machine.map(str::to_string) });
    Ok(entries(asked(shared, list)).into_iter().map(described).collect())
}

/// Answers a linked daemon's `PeerCall.pane_ports` for a pane this daemon runs.
pub(crate) fn ports_for(
    shared: &Shared,
    asked: &proto::pane_request::ListenPorts,
) -> peer_reply::Reply {
    ports_here(shared, &asked.pane).map_or_else(
        |(reason, words)| {
            peer_reply::Reply::Refused(peer_reply::Refused {
                code: reason.as_str().to_string(),
                words,
                ..Default::default()
            })
        },
        |ports| peer_reply::Reply::PanePorts(proto::PanePorts { ports }),
    )
}

fn changed(shared: &Shared, change: ForwardChange) -> Ending {
    let done = match change {
        ForwardChange::Add { machine, reverse, listen, to } => {
            add(shared, &machine, reverse, &listen, &to)
        }
        ForwardChange::Remove { id } => {
            let reply = asked(shared, Action::Remove(id));
            refusal(shared, None, &reply).map_or_else(|| Ok(Ending::done()), Err)
        }
        ForwardChange::Open { pane, port } => open(shared, &pane, port),
    };
    done.unwrap_or_else(|refused| refused)
}

fn add(
    shared: &Shared,
    machine: &str,
    reverse: bool,
    listen: &str,
    to: &str,
) -> Result<Ending, Ending> {
    let spec = proto::ForwardSpec {
        machine: machine.to_string(),
        reverse,
        listen: Some(endpoint(listen)?),
        target: Some(endpoint(to)?),
        ..proto::ForwardSpec::default()
    };
    let (entry, ending) = made(shared, machine, asked(shared, Action::Add(spec)))?;
    let row = described(entry);
    Ok(ending.with(Detail::Forwarded { id: row.id, listen: row.listen, url: None }))
}

fn open(shared: &Shared, pane: &str, port: Option<u16>) -> Result<Ending, Ending> {
    if shared.lock().runs(pane) {
        let ports = ports_here(shared, pane).map_err(|(reason, why)| explained(reason, why))?;
        let url = url(&chosen(&ports, port)?);
        return Ok(Ending::done().with(Detail::Reached { url }));
    }
    let reaching =
        shared.api.linked.holding(pane).ok_or_else(|| Ending::refused(Reason::NoPane))?;
    let machine = reaching.peer.name;
    // Read before the ports are, so that a link replaced meanwhile refuses the forward.
    let Some(daemon_socket) = shared.machine_links.local_socket(&machine) else {
        return Err(Ending::gave_up(Reason::Unreachable)
            .with(Detail::Explanation { message: format!("the SSH link to {machine} is down") }));
    };
    let ports = ports_there(shared, &machine, pane)?;
    let spec = proto::ForwardSpec {
        machine: machine.clone(),
        reverse: false,
        listen: Some(proto::ForwardEndpoint { address: Some(Address::Port(0)) }),
        target: Some(proto::ForwardEndpoint { address: Some(chosen(&ports, port)?) }),
        expected_daemon_socket: Some(daemon_socket),
        opened_for_pane: Some(pane.to_string()),
    };
    // A window removes a pane's forwards as it closes, and one still being made then was not
    // among them. The pane's own daemon is asked, since what is known of its panes here may be
    // behind it, and a forward it cannot vouch for is not kept.
    let mut lost = None;
    let reply = shared.machine_links.add_forward(spec, || {
        ports_there(shared, &machine, pane).map(drop).map_err(|refused| {
            lost = Some(refused);
            "the pane closed, or its machine stopped answering, while its port was being forwarded"
                .to_string()
        })
    });
    if let Some(refused) = lost {
        return Err(refused);
    }
    let (entry, ending) = made(shared, &machine, reply)?;
    let url = Some(reached(&entry)?);
    let row = described(entry);
    Ok(ending.with(Detail::Forwarded { id: row.id, listen: row.listen, url }))
}

/// The URL `entry` is reached at, while its SSH link carries it.
fn reached(entry: &proto::ForwardEntry) -> Result<String, Ending> {
    if !entry.active {
        let message = format!("the forward is reconnecting: {}", entry.detail);
        return Err(Ending::gave_up(Reason::Unreachable).with(Detail::Explanation { message }));
    }
    let bound = entry.bound.as_ref().and_then(|bound| bound.address.as_ref());
    bound
        .map(url)
        .ok_or_else(|| explained(Reason::Cannot, "the forward has no port on this machine"))
}

/// The forward an add on `machine` was answered with, and an ending that says whether it was
/// there already.
fn made(
    shared: &Shared,
    machine: &str,
    reply: Reply,
) -> Result<(proto::ForwardEntry, Ending), Ending> {
    if let Some(refused) = refusal(shared, Some(machine), &reply) {
        return Err(refused);
    }
    let ending = Ending::done();
    let ending = if reply.outcome == proto::Outcome::AlreadySo { ending.again() } else { ending };
    let entry = entries(reply).pop().ok_or_else(|| Ending::refused(Reason::Cannot))?;
    Ok((entry, ending))
}

fn asked(shared: &Shared, action: Action) -> Reply {
    shared.machine_links.forward(proto::ForwardRequest { action: Some(action) })
}

fn refusal(shared: &Shared, machine: Option<&str>, reply: &Reply) -> Option<Ending> {
    let why = reply.reason.clone();
    let reason = match reply.outcome {
        proto::Outcome::Done | proto::Outcome::AlreadySo => return None,
        proto::Outcome::NotThere => Reason::Invalid,
        _ if why == HANDING_OVER => Reason::NotReady,
        _ if machine.is_some_and(|name| !shared.machine_links.is_connected(name)) => {
            let ending = Ending::gave_up(Reason::Unreachable);
            return Some(ending.with(Detail::Explanation { message: why }));
        }
        _ => Reason::Cannot,
    };
    Some(explained(reason, why))
}

fn explained(reason: Reason, why: impl Into<String>) -> Ending {
    let message = why.into();
    let ending = Ending::refused(reason);
    if message.is_empty() { ending } else { ending.with(Detail::Explanation { message }) }
}

fn entries(reply: Reply) -> Vec<proto::ForwardEntry> {
    match reply.detail.map(|detail| *detail) {
        Some(proto::answer::Detail::Forwards(forwards)) => forwards.entries,
        _ => Vec::new(),
    }
}

/// An end as a call gives it. Its range and what a path may hold are the forward's own to check.
fn endpoint(given: &str) -> Result<proto::ForwardEndpoint, Ending> {
    let address = if given.starts_with('/') {
        Address::Socket(given.to_string())
    } else if let Ok(port) = given.parse::<u16>() {
        Address::Port(u32::from(port))
    } else {
        let why = format!("expected a TCP port or an absolute socket path, and got `{given}`");
        return Err(explained(Reason::Invalid, why));
    };
    Ok(proto::ForwardEndpoint { address: Some(address) })
}

fn described(entry: proto::ForwardEntry) -> api::Forward {
    let spec = entry.spec.unwrap_or_default();
    let text = |end: Option<&proto::ForwardEndpoint>| {
        end.and_then(|end| end.address.as_ref()).map(written).unwrap_or_default()
    };
    api::Forward {
        id: entry.id,
        listen: text(entry.bound.as_ref().or(spec.listen.as_ref())),
        to: text(spec.target.as_ref()),
        machine: spec.machine,
        reverse: spec.reverse,
        active: entry.active,
        detail: entry.detail,
        pane: spec.opened_for_pane,
    }
}

fn written(address: &Address) -> String {
    match address {
        Address::Port(port) => format!("127.0.0.1:{port}"),
        Address::Ipv6Port(port) => format!("[::1]:{port}"),
        Address::Socket(path) => path.clone(),
    }
}

fn url(address: &Address) -> String {
    format!("http://{}/", written(address))
}

fn chosen(ports: &[proto::PanePort], wanted: Option<u16>) -> Result<Address, Ending> {
    let found = match (wanted, ports) {
        (Some(wanted), _) => {
            let found = ports.iter().find(|found| found.port == u32::from(wanted));
            found.ok_or_else(|| format!("the pane is not listening on port {wanted}"))
        }
        (None, [only]) => Ok(only),
        (None, []) => Err("the pane has no TCP listener on loopback".to_string()),
        (None, several) => {
            let ports = several.iter().map(|found| found.port.to_string()).collect::<Vec<_>>();
            let why = format!("the pane listens on ports {}; name one as `port`", ports.join(", "));
            return Err(explained(Reason::Invalid, why));
        }
    };
    let found = found.map_err(|why| explained(Reason::Cannot, why))?;
    Ok(if found.ipv6 { Address::Ipv6Port(found.port) } else { Address::Port(found.port) })
}

/// The ports of a pane on `machine`, or how a verb that needs them ends.
fn ports_there(shared: &Shared, machine: &str, pane: &str) -> Result<Vec<proto::PanePort>, Ending> {
    crate::messages::pane_ports(shared, machine, pane).map_err(|(reason, why)| {
        if reason == Reason::Unreachable { Ending::gave_up(reason) } else { explained(reason, why) }
    })
}

fn ports_here(shared: &Shared, pane: &str) -> Result<Vec<proto::PanePort>, (Reason, String)> {
    // A statement of its own, so the session's lock is let go before processes are listed.
    let io = shared.lock().pane_io(pane);
    let io = io.map_err(|refused| {
        let gone = refused.outcome == proto::Outcome::NotThere;
        (if gone { Reason::NoPane } else { Reason::Invalid }, refused.reason)
    })?;
    let read = crate::pane_ports::read(shared, pane, &io);
    match read.detail.map(|detail| *detail) {
        Some(proto::answer::Detail::PanePorts(found)) => Ok(found.ports),
        _ => Err((Reason::Cannot, read.reason)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(port: u32, ipv6: bool) -> proto::PanePort {
        proto::PanePort { port, ipv6 }
    }

    #[test]
    fn a_pane_with_one_port_needs_none_named_and_one_with_several_does() {
        assert_eq!(chosen(&[port(3000, false)], None), Ok(Address::Port(3000)));
        assert_eq!(chosen(&[port(3000, true)], None), Ok(Address::Ipv6Port(3000)));
        let several = [port(3000, false), port(4000, false)];
        assert_eq!(chosen(&several, Some(4000)), Ok(Address::Port(4000)));
        assert_eq!(chosen(&several, None).unwrap_err().reason, Some(Reason::Invalid));
        assert_eq!(chosen(&several, Some(5000)).unwrap_err().reason, Some(Reason::Cannot));
        assert_eq!(chosen(&[], None).unwrap_err().reason, Some(Reason::Cannot));
    }

    #[test]
    fn a_forward_waiting_for_its_link_gives_no_url() {
        let bound = proto::ForwardEndpoint { address: Some(Address::Port(8080)) };
        let up = proto::ForwardEntry { bound: Some(bound), active: true, ..Default::default() };
        assert_eq!(reached(&up), Ok("http://127.0.0.1:8080/".to_string()));
        let down = reached(&proto::ForwardEntry { active: false, ..up }).unwrap_err();
        assert_eq!(down.reason, Some(Reason::Unreachable));
    }

    #[test]
    fn an_ipv6_listener_is_reached_at_a_bracketed_address() {
        assert_eq!(url(&Address::Port(80)), "http://127.0.0.1:80/");
        assert_eq!(url(&Address::Ipv6Port(80)), "http://[::1]:80/");
    }
}
