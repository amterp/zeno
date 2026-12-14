use std::path::Path;
use std::sync::Arc;

use muster_core::composition::{DaemonId, PaneKey};
use muster_core::config::QuickTerminal as Settings;
use muster_core::diagnostics::poison;
use muster_core::mirror::Health;
use muster_core::mirror::backend::Pane;
use muster_core::problems::Severity;

use crate::{command, ffi, proto};

use super::{AttachedPane, SESSION, Session, machine_links, problems, publish::publish};

#[derive(Debug, Default)]
pub(super) struct QuickTerminal {
    pub(super) settings: Settings,
    owner: Option<DaemonId>,
    pane: Option<PaneKey>,
    wanted: bool,
    opening: bool,
    presentation: u64,
    sent: Option<proto::QuickTerminalChanged>,
}

impl QuickTerminal {
    pub(super) fn owns_bridge(&self, pane: &PaneKey) -> bool {
        self.pane.as_ref() == Some(pane)
    }

    pub(super) fn showing(&self) -> Option<&PaneKey> {
        self.sent.as_ref().filter(|sent| sent.visible).and(self.pane.as_ref())
    }
}

pub(crate) fn configure(settings: Settings) {
    poison::lock(&SESSION, "session").quick_terminal.settings = settings;
    ffi::emit(&proto::Event::new(proto::event::Payload::QuickTerminalSettings(
        proto::QuickTerminalSettings {
            global_hotkey: settings.global_hotkey.map(|chord| proto::Binding {
                key: chord.key.as_str().to_string(),
                modifiers: chord.modifiers.names().into_iter().map(str::to_string).collect(),
                ..proto::Binding::default()
            }),
            height_fraction: settings.height_fraction,
            hide_on_focus_loss: settings.hide_on_focus_loss,
        },
    )));
}

pub(crate) fn hotkey_problem(problem: &str) {
    const KEY: &str = "config.quick_terminal.global_hotkey";
    if problem.is_empty() {
        problems::clear_problem(KEY, "the quick terminal hotkey is ready");
    } else {
        problems::raise_problem(KEY, Severity::Warning, problem);
    }
}

pub(crate) fn input_pane(presentation: u64) -> Option<Arc<AttachedPane>> {
    let session = poison::lock(&SESSION, "session");
    let quick = &session.quick_terminal;
    if presentation != quick.presentation || !quick.wanted {
        return None;
    }
    let key = quick.showing()?;
    session.panes.get(&key.daemon)?.get(&key.pane).map(Arc::clone)
}

pub(crate) fn set(asked: &proto::SetQuickTerminal) -> Result<(), String> {
    let ensure = {
        let mut session = poison::lock(&SESSION, "session");
        let quick = &session.quick_terminal;
        if asked.presentation.is_some_and(|revision| quick.presentation != revision) {
            return Ok(());
        }
        let wanted = asked.visible.unwrap_or(!quick.wanted);
        if wanted == quick.wanted {
            return Ok(());
        }
        if !wanted || quick.opening {
            session.quick_terminal.wanted = wanted;
            None
        } else {
            let daemon = session.quick_terminal_daemon().ok_or_else(|| {
                "The workstation daemon is not attached. The quick terminal needs a local daemon."
                    .to_string()
            })?;
            let channel = session
                .channel_of(&daemon)
                .ok_or_else(|| "The workstation daemon is not attached.".to_string())?;
            session.quick_terminal.wanted = true;
            session.quick_terminal.opening = true;
            session.quick_terminal.owner = Some(daemon.clone());
            Some((daemon, channel))
        }
    };

    let result = if let Some((daemon, channel)) = ensure {
        let opened = channel.ensure_quick_terminal().map_err(|why| why.detail().to_string());
        let opened = opened.and_then(|pane| {
            if command::wait_until_held(&pane) {
                Ok(PaneKey::new(&daemon, &pane))
            } else {
                Err("The daemon opened the quick terminal, but its pane did not arrive.".into())
            }
        });
        let mut session = poison::lock(&SESSION, "session");
        session.quick_terminal.opening = false;
        let opened = opened.and_then(|pane| {
            if session.quick_terminal.wanted {
                session.open_channel(&pane.daemon, &pane.pane)?;
                session.quick_terminal.pane = Some(pane);
            }
            Ok(())
        });
        if opened.is_err() {
            session.quick_terminal.wanted = false;
        }
        opened
    } else {
        Ok(())
    };
    publish("quick_terminal");
    result
}

impl Session {
    fn quick_terminal_daemon(&self) -> Option<DaemonId> {
        if let Some(owner) = &self.quick_terminal.owner {
            return Some(owner.clone());
        }
        let coordinator = machine_links::coordinator().ok();
        self.backends
            .iter()
            .find(|(_, backend)| {
                backend.remote_host.is_none()
                    && coordinator
                        .as_deref()
                        .is_none_or(|socket| socket == Path::new(&backend.socket_path))
            })
            .map(|(id, _)| id.clone())
    }

    pub(super) fn quick_terminal_record<'a>(
        &self,
        mirror: impl FnOnce(&DaemonId) -> Option<&'a muster_core::mirror::Mirror>,
    ) -> Option<(DaemonId, &'a Pane)> {
        let daemon = self.quick_terminal_daemon()?;
        let pane = mirror(&daemon)?.panes().find(|pane| pane.quick_terminal)?;
        Some((daemon, pane))
    }

    pub(super) fn quick_terminal_status<'a>(
        &self,
        mirror: impl FnOnce(&DaemonId) -> Option<&'a muster_core::mirror::Mirror>,
    ) -> Option<proto::QuickTerminalStatus> {
        let (daemon, pane) = self.quick_terminal_record(mirror)?;
        Some(proto::QuickTerminalStatus {
            daemon_id: daemon.to_string(),
            pane_id: pane.id.to_string(),
            callsign: pane.callsign.clone().unwrap_or_default(),
            visible: self.quick_terminal.showing().is_some(),
        })
    }

    pub(super) fn quick_terminal_changed(&mut self) -> Option<proto::QuickTerminalChanged> {
        let quick = &mut self.quick_terminal;
        let mut changed = proto::QuickTerminalChanged::default();
        if let Some(key) = &quick.pane {
            let holding = self.backends.get(&key.daemon).and_then(|backend| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let reachable = mirror.health() == Health::Connected && !mirror.restoring();
                if reachable && mirror.pane(&key.pane).is_none() {
                    return None;
                }
                Some((backend.socket_path.clone(), reachable))
            });
            if let Some((socket, reachable)) = holding {
                changed.visible = reachable && quick.wanted;
                changed.machine = Some(proto::ViewMachine {
                    daemon_id: key.daemon.to_string(),
                    daemon_socket: socket,
                    remote: false,
                });
                changed.pane = Some(proto::ViewPane {
                    pane_id: key.pane.to_string(),
                    link_socket_path: self
                        .panes
                        .get(&key.daemon)
                        .and_then(|panes| panes.get(&key.pane))
                        .map_or_else(String::new, |pane| pane.link_path().to_string()),
                    bridge_restarts: self.respawns.restarts(key),
                    font_size_offset: self.font_sizes.offset(key),
                    ..proto::ViewPane::default()
                });
            } else {
                quick.pane = None;
                quick.wanted = false;
            }
        }
        if quick.sent.is_none() && changed.pane.is_none() {
            return None;
        }
        if quick.sent.as_ref().is_none_or(|sent| {
            sent.visible != changed.visible
                || sent.pane.as_ref().map(|pane| &pane.pane_id)
                    != changed.pane.as_ref().map(|pane| &pane.pane_id)
        }) {
            quick.presentation += 1;
        }
        changed.presentation = quick.presentation;
        if quick.sent.as_ref() == Some(&changed) {
            return None;
        }
        quick.sent = Some(changed.clone());
        Some(changed)
    }
}
