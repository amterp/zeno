use std::collections::HashSet;

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_proto as proto;
use proto::answer::Detail;
use proto::request::Service;
use proto::{Outcome, pane_request};

use crate::pty;

use super::{HANDING_OVER, Replacing, Reply, Session};

impl Session {
    /// A refusal for a report whose sender's nearest agent is not the pane's own: one running
    /// outside the process group the pane's agent was found in. And for any report that came
    /// through a harness's shared server, whatever pane it names, since the pane it names is the
    /// one whose session started the server ([`crate::attribution`]). None - take the report - for
    /// anything else, including a pane with no agent identified or no group known for it.
    pub(crate) fn foreign_report(
        &self,
        service: &Service,
        sender: &crate::attribution::Sender,
    ) -> Option<Reply> {
        let Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) = service
        else {
            return None;
        };
        let sender = match sender {
            crate::attribution::Sender::Server(server) => {
                crate::attribution::refused_through_server(&report.pane, server);
                return Some(Reply::refused(server.refusal(crate::attribution::Asked::Report)));
            }
            crate::attribution::Sender::Agent(nearest) => nearest,
        };
        let own = self.nested_in(&report.pane, sender)?;
        crate::attribution::refused(&report.pane, own, sender);
        Some(Reply::refused(format!(
            "pane {} runs {own}, and this report came from another {} (pid {}), outside the \
             process group the pane's own agent runs in; it inherited the pane's environment, \
             and its reports are not the pane's",
            report.pane, sender.agent, sender.pid
        )))
    }

    /// Takes a report as from the pane's own agent when it names that agent or a harness the
    /// agent's manifest extends, whose hooks a variant runs, renaming it for the pane's agent; and
    /// refuses one naming any other agent, all of it, before any field is taken. A report naming
    /// no agent, and any report into a pane with no agent detected, are left as they are, for each
    /// field's own rule ([`Session::report`]). None when the report is to be taken.
    pub(crate) fn attribute_report(&self, service: &mut Service) -> Option<Reply> {
        let Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) = service
        else {
            return None;
        };
        if report.harness.is_empty() {
            return None;
        }
        let pane = &self.panes[self.pane_index(&report.pane)?];
        let own = pane.record.harness.as_deref().filter(|own| !own.is_empty())?;
        if own == report.harness {
            return None;
        }
        let speaks = self.detecting.manifests().is_some_and(|manifests| {
            manifests.speaks_for(&muster_detect::Agent::new(own), &report.harness)
        });
        if speaks {
            report.harness = own.to_string();
            return None;
        }
        log::info(
            "daemon.report.other_agent",
            fields! { "pane" => report.pane, "runs" => own, "named" => report.harness },
        );
        Some(Reply::refused(format!(
            "pane {} runs {own}, and this report is from {}, which is neither that agent nor a \
             harness its manifest extends; none of it is taken. A harness's hooks still running \
             after it left send this, and are right to be ignored; a variant harness's hooks \
             report as it once its manifest says `extends = '{}'`",
            report.pane, report.harness, report.harness
        )))
    }

    /// The pane whose identified agent runs in `sender`'s process group: where a request that
    /// names no pane came from, when its sender is that agent or a process it started.
    pub(crate) fn pane_of_agent(&self, sender: &crate::attribution::Nearest) -> Option<String> {
        self.panes
            .iter()
            .filter(|pane| pane.record.harness.is_some())
            .find(|pane| {
                pane.body.terminal().and_then(|terminal| terminal.io.agent_group())
                    == Some(sender.group)
            })
            .map(|pane| pane.record.pane.clone())
    }

    /// The agent `pane` runs, when `sender` is another agent than it: one running outside the
    /// process group the pane's agent was found in, which the pane's environment passed on to.
    /// None for the pane's own agent, and for a pane that is not here, has no agent identified,
    /// or has no group known for it.
    pub(crate) fn nested_in(
        &self,
        pane: &str,
        sender: &crate::attribution::Nearest,
    ) -> Option<&str> {
        let pane = &self.panes[self.pane_index(pane)?];
        let own = pane.record.harness.as_deref()?;
        (pane.body.terminal()?.io.agent_group()? != sender.group).then_some(own)
    }

    /// Whether `report` comes from the agent it names, running in the process group of the
    /// pane's agent while that group is in the foreground: its harness's own hook, which alone may
    /// say where its transcript is or which prompt it took.
    pub(crate) fn is_from_its_harness(
        &self,
        report: &pane_request::Report,
        sender: Option<&crate::attribution::Sender>,
        delegated: Option<&crate::delegation::Authenticated>,
    ) -> bool {
        if let Some(auth) = delegated {
            let speaks = report.harness == auth.agent
                || self.detecting.manifests().is_some_and(|manifests| {
                    manifests.speaks_for(&muster_detect::Agent::new(&report.harness), &auth.agent)
                });
            return report.pane == auth.pane && speaks;
        }
        let Some(crate::attribution::Sender::Agent(sender)) = sender else { return false };
        let Some(index) = self.pane_index(&report.pane) else { return false };
        let pane = &self.panes[index];
        // The walk names the binary it found, which for a variant run by a wrapper is its base's.
        let sender_speaks = sender.agent == report.harness
            || self.detecting.manifests().is_some_and(|manifests| {
                manifests.speaks_for(&muster_detect::Agent::new(&report.harness), &sender.agent)
            });
        sender_speaks
            && pane.record.harness.as_deref() == Some(report.harness.as_str())
            && pane.body.terminal().is_some_and(|terminal| {
                terminal.io.agent_group() == Some(sender.group)
                    && terminal.io.foreground_group().and_then(|group| u32::try_from(group).ok())
                        == Some(sender.group)
            })
    }

    /// Returns the pane id of any live terminal pane whose root child process appears in
    /// `ancestors`, so process ancestry always takes precedence over `MUSTER_PANE_TOKEN`.
    pub(crate) fn pane_of_ancestors(&self, ancestors: &[u32]) -> Option<&str> {
        if ancestors.is_empty() {
            return None;
        }
        self.panes.iter().find_map(|pane| {
            let terminal = pane.body.terminal()?;
            let pid = terminal.process_pid()?;
            ancestors.contains(&pid).then_some(pane.record.pane.as_str())
        })
    }

    /// Every terminal's callsign and the pid of the process it was started with.
    pub(crate) fn pane_shells(&self) -> Vec<(String, u32)> {
        let shell = |pane: &crate::pane::Pane| {
            let pid = pane.body.terminal()?.process_pid()?;
            let record = &pane.record;
            Some((record.callsign.as_ref().unwrap_or(&record.pane).clone(), pid))
        };
        self.panes.iter().filter_map(shell).collect()
    }

    /// The pane whose process leads the session `pid` is in, which is the pane `pid` was started
    /// in, whatever has become of its parents since.
    pub(crate) fn pane_of_session(&self, pid: u32) -> Option<&str> {
        let leader = pty::process_session(i32::try_from(pid).ok()?)?;
        self.pane_of_ancestors(&[u32::try_from(leader).ok()?])
    }

    /// Authenticates a delegated attachment token against active panes and live client processes.
    pub(crate) fn authenticate_delegation(
        &mut self,
        token: &str,
    ) -> Result<crate::delegation::Authenticated, String> {
        let panes: HashSet<String> = self
            .panes
            .iter()
            .filter(|pane| pane.body.terminal().is_some())
            .map(|pane| pane.record.pane.clone())
            .collect();
        self.delegations.authenticate(token, |id| panes.contains(id), pty::process_started)
    }

    /// Re-checks whether a previously authenticated delegated attachment is still active.
    pub(crate) fn is_delegation_active(&mut self, auth: &crate::delegation::Authenticated) -> bool {
        let panes: HashSet<String> = self
            .panes
            .iter()
            .filter(|pane| pane.body.terminal().is_some())
            .map(|pane| pane.record.pane.clone())
            .collect();
        self.delegations.is_active(auth, |id| panes.contains(id), pty::process_started)
    }

    /// Positively attributes `sender` to `pane_name`'s live foreground agent, returning the
    /// canonical pane id, agent id, and bound terminal client `(pid, started)`.
    fn verify_foreground_agent(
        &self,
        pane_name: &str,
        sender: Option<&crate::attribution::Sender>,
    ) -> Result<(String, String, i32, u64), Reply> {
        let pane_id = self.resolve_pane_name(pane_name)?;
        let Some(sender) = sender else {
            return Err(Reply::refused(
                "cannot attribute this request to a pane's foreground agent; delegated \
                 attachments can only be managed by the pane's own agent process",
            ));
        };
        let nearest = match sender {
            crate::attribution::Sender::Server(server) => {
                return Err(Reply::refused(server.refusal(crate::attribution::Asked::Request)));
            }
            crate::attribution::Sender::Agent(nearest) => nearest,
        };
        let index = self.terminal_index(&pane_id)?;
        let pane = &self.panes[index];
        let Some(own_agent) = pane.record.harness.as_deref() else {
            return Err(Reply::refused(format!(
                "pane {pane_id} has no identified foreground agent to delegate for"
            )));
        };
        let terminal = pane.body.terminal().expect("terminal_index checked terminal");
        let fg_group = terminal.io.foreground_group().and_then(|group| u32::try_from(group).ok());
        // Require the exact foreground agent pid as well as its process group so a nested
        // same-harness agent sharing the foreground process group cannot mint or revoke.
        if own_agent != nearest.agent
            || terminal.io.agent_pid() != Some(nearest.pid)
            || terminal.io.agent_group() != Some(nearest.group)
            || fg_group != Some(nearest.group)
        {
            return Err(Reply::refused(format!(
                "pane {pane_id} runs {own_agent}, and this request came from {} (pid {}) rather \
                 than the pane's foreground agent process",
                nearest.agent, nearest.pid
            )));
        }
        let Ok(client_pid) = i32::try_from(nearest.pid) else {
            return Err(Reply::refused("foreground agent process id is out of range"));
        };
        let Some(client_process_start_stamp) = pty::process_started(client_pid) else {
            return Err(Reply::refused(format!(
                "foreground agent process {} is no longer running",
                nearest.pid
            )));
        };
        Ok((pane_id, own_agent.to_string(), client_pid, client_process_start_stamp))
    }

    /// Mints a delegated attachment token bound to the calling pane's foreground agent process,
    /// returning the reply alongside any grant IDs replaced or pruned so pending waits can be
    /// cancelled outside the session lock.
    pub(crate) fn mint_delegation(
        &mut self,
        request: &pane_request::Delegate,
        sender: Option<&crate::attribution::Sender>,
    ) -> (Reply, Vec<u64>) {
        if self.replacing != Replacing::No {
            return (Reply::refused(HANDING_OVER), Vec::new());
        }
        let (pane, agent, client_pid, client_process_start_stamp) =
            match self.verify_foreground_agent(&request.pane, sender) {
                Ok(verified) => verified,
                Err(refused) => return (refused, Vec::new()),
            };
        match self.delegations.mint(
            pane.clone(),
            agent,
            request.attachment.clone(),
            client_pid,
            client_process_start_stamp,
            pty::process_started,
        ) {
            Ok((token, revoked)) => (
                Reply {
                    outcome: Outcome::Done,
                    reason: String::new(),
                    detail: Some(Box::new(Detail::Delegated(proto::Delegated { token, pane }))),
                },
                revoked,
            ),
            Err(why) => (Reply::refused(why), Vec::new()),
        }
    }

    /// Revokes a delegated attachment, either by self-presenting a valid token or through
    /// positive attribution to the pane's foreground agent. Returns any revoked grant IDs so
    /// pending waits can be cancelled outside the session lock.
    pub(crate) fn revoke_delegation(
        &mut self,
        request: &pane_request::RevokeDelegation,
        sender: Option<&crate::attribution::Sender>,
        peer_ancestors: &[u32],
    ) -> (Reply, Vec<u64>) {
        if self.replacing != Replacing::No {
            return (Reply::refused(HANDING_OVER), Vec::new());
        }
        if let Some(token) = request.token.as_deref() {
            let panes: HashSet<String> = self
                .panes
                .iter()
                .filter(|pane| pane.body.terminal().is_some())
                .map(|pane| pane.record.pane.clone())
                .collect();
            if let Some(actual_pane) = self.pane_of_ancestors(peer_ancestors).map(str::to_string) {
                match self.delegations.authenticate(
                    token,
                    |id| panes.contains(id),
                    pty::process_started,
                ) {
                    Ok(auth) if auth.pane != actual_pane => {
                        return (
                            Reply::refused(format!(
                                "this process is running inside pane {actual_pane}, so a \
                                 MUSTER_PANE_TOKEN for another pane is not accepted; process \
                                 ancestry identifies the pane"
                            )),
                            Vec::new(),
                        );
                    }
                    Err(why) => return (Reply::refused(why), Vec::new()),
                    Ok(_) => {}
                }
            }
            let (result, revoked) = self.delegations.revoke_by_token(
                token,
                |id| panes.contains(id),
                pty::process_started,
            );
            let reply = match result {
                Ok(_) => Reply::done(),
                Err(why) => Reply::refused(why),
            };
            return (reply, revoked);
        }
        let (pane, _, _, _) = match self.verify_foreground_agent(&request.pane, sender) {
            Ok(verified) => verified,
            Err(refused) => return (refused, Vec::new()),
        };
        match self.delegations.revoke_for_pane(
            &pane,
            &request.attachment,
            request.all,
            pty::process_started,
        ) {
            Ok((0, revoked)) => (Reply::already(), revoked),
            Ok((_, revoked)) => (Reply::done(), revoked),
            Err(why) => (Reply::refused(why), Vec::new()),
        }
    }
}
