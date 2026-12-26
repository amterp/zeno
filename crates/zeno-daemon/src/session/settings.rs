use std::sync::Arc;

use proto::event::Event as Payload;
use zeno_core::callsigns::{self, CallsignSettings};
use zeno_daemon_proto as proto;
use zeno_detect::Manifests;

use crate::detect::{Detecting, Loaded};
use crate::screen::{self, Appearance, Settled};

use super::{Deferred, Handled, REOPEN_CLOSED_MINUTES, Reply, Session, Shared, silence};

/// A `send_manifests` whose manifests have yet to be compiled.
#[derive(Debug)]
pub(crate) struct Loading {
    detecting: Arc<Detecting>,
    app: Vec<(String, String)>,
    /// Which `send_manifests` this is, so one that finishes loading after a later one does not
    /// replace what the later one put in use.
    load: u64,
}

impl Loading {
    pub(crate) fn load(&self) -> Loaded {
        self.detecting.load(&self.app)
    }
}

/// Whether `agent` can be compacted from its prompt, by the manifests in use.
pub(super) fn agent_compacts(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests
        .zip(agent)
        .is_some_and(|(manifests, agent)| manifests.compacts(&zeno_detect::Agent::new(agent)))
}

pub(super) fn agent_clears(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests.zip(agent).is_some_and(|(manifests, agent)| {
        manifests.session_clear(&zeno_detect::Agent::new(agent)).is_some()
    })
}

pub(super) fn harness_has_resume(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests.zip(agent).is_some_and(|(manifests, agent)| {
        manifests.has_session_resume(&zeno_detect::Agent::new(agent))
    })
}

pub(super) fn agent_trusts_osc_7501(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests.zip(agent).is_some_and(|(manifests, agent)| {
        manifests.trusts_osc_7501(&zeno_detect::Agent::new(agent))
    })
}

impl Shared {
    /// Compiles the manifests again with the app's last ones, after a person's override directory
    /// changed: the same path the app's own send takes, so only the panes whose agent is detected
    /// differently now start over.
    pub(crate) fn reload_overrides(&self) {
        let manifests = self
            .lock()
            .app_manifests
            .iter()
            .map(|(agent, toml)| proto::Manifest { agent: agent.clone(), toml: toml.clone() })
            .collect();
        self.adopt_manifests(manifests);
    }

    /// Puts in use the manifests the app sent the daemon this one replaced.
    pub(crate) fn adopt_manifests(&self, manifests: Vec<proto::Manifest>) {
        let sent = proto::SendManifests { engine: 0, manifests };
        let Handled::Manifests(loading) = self.lock().send_manifests(sent) else { return };
        let loaded = loading.load();
        self.lock().manifests_loaded(*loading, loaded);
    }
}

impl Session {
    // -----------------------------------------------------------------------------------------
    // Settings

    pub(super) fn set_shell(&mut self, set: proto::SetShell) -> Reply {
        let Some(shell) = set.shell else {
            return Reply::refused("the request carries no shell");
        };
        if shell.command.as_deref() == Some("") {
            return Reply::refused("the shell is empty; leave it out for the account's own");
        }
        if self.settings.shell.as_ref() == Some(&shell) {
            return Reply::already();
        }
        let commands_before = crate::command_status::CommandSettings::of(&self.settings);
        if self.settings.shell.as_ref().and_then(|shell| shell.command.as_ref())
            != shell.command.as_ref()
        {
            self.warned_missing_shell = Arc::default();
        }
        self.settings.shell = Some(shell);
        if crate::command_status::CommandSettings::of(&self.settings) != commands_before {
            self.resettle();
        }
        self.settings_changed()
    }

    pub(super) fn set_scrollback(&mut self, set: proto::SetScrollback) -> Reply {
        if self.settings.scrollback_bytes == set.bytes {
            return Reply::already();
        }
        self.settings.scrollback_bytes = set.bytes;
        self.resettle();
        self.settings_changed()
    }

    /// Numbers what the settings now mean for a pane's terminal, and has every pane apply it
    /// once the lock is let go.
    fn resettle(&mut self) {
        self.settled = Arc::new(Settled {
            generation: self.settled.generation + 1,
            appearance: Appearance::of(&self.settings),
            scrollback: screen::scrollback_bytes(&self.settings),
            scroll_multiplier: self.settings.scroll_multiplier.unwrap_or(1.0),
            commands: crate::command_status::CommandSettings::of(&self.settings),
        });
        for terminal in self.panes.iter().filter_map(|pane| pane.body.terminal()) {
            self.deferred
                .push(Deferred::Settle(Arc::clone(&terminal.io), Arc::clone(&self.settled)));
        }
    }

    pub(super) fn set_palette(&mut self, set: proto::SetPalette) -> Reply {
        let Some(palette) = set.palette else {
            return Reply::refused("the request carries no palette");
        };
        if palette.entries.len() > 256 {
            return Reply::refused(format!(
                "a palette has at most 256 entries, and this one has {}",
                palette.entries.len()
            ));
        }
        if self.settings.palette.as_ref() == Some(&palette) {
            return Reply::already();
        }
        self.settings.palette = Some(palette);
        self.resettle();
        self.settings_changed()
    }

    pub(super) fn set_clipboard_write(&mut self, set: proto::SetClipboardWrite) -> Reply {
        if self.settings.clipboard_write.unwrap_or(true) == set.allowed {
            return Reply::already();
        }
        self.settings.clipboard_write = Some(set.allowed);
        self.resettle();
        self.settings_changed()
    }

    pub(super) fn set_resume_agents(&mut self, resume: bool) -> Reply {
        if self.resumes_agents() == resume {
            return Reply::already();
        }
        self.settings.resume_agents = Some(resume);
        self.settings_changed()
    }

    pub(super) fn set_reopen_closed(&mut self, minutes: u32) -> Reply {
        if self.settings.reopen_closed_minutes.unwrap_or(REOPEN_CLOSED_MINUTES) == minutes {
            return Reply::already();
        }
        self.settings.reopen_closed_minutes = Some(minutes);
        self.settings_changed()
    }

    pub(super) fn set_persist_scrollback(&mut self, persist: bool) -> Reply {
        if self.settings.persist_scrollback.unwrap_or(true) == persist {
            return Reply::already();
        }
        self.settings.persist_scrollback = Some(persist);
        self.scrollback.set_on(persist);
        self.settings_changed()
    }

    pub(super) fn set_open_urls(&mut self, allowed: bool) -> Reply {
        if self.open_urls_allowed() == allowed {
            return Reply::already();
        }
        self.settings.open_urls = Some(allowed);
        self.settings_changed()
    }

    pub(crate) fn open_urls_allowed(&self) -> bool {
        self.settings.open_urls.unwrap_or(true)
    }

    /// Takes the words new panes are drawn from. Panes already open keep their callsigns.
    pub(super) fn set_callsign_pool(&mut self, set: proto::SetCallsignPool) -> Reply {
        let checked = match CallsignSettings::new(set.add, set.exclude) {
            Ok(checked) => checked,
            Err(why) => return Reply::refused(format!("[callsigns]: {why}")),
        };
        let pool = (checked != CallsignSettings::default())
            .then_some(proto::SetCallsignPool { add: checked.add, exclude: checked.exclude });
        if self.settings.callsign_pool == pool {
            return Reply::already();
        }
        self.settings.callsign_pool = pool;
        self.settings_changed()
    }

    /// The words a new pane's callsign is drawn from.
    pub(super) fn callsign_pool(&self) -> Vec<String> {
        let Some(pool) = &self.settings.callsign_pool else {
            return callsigns::built_in_pool();
        };
        CallsignSettings::new(pool.add.clone(), pool.exclude.clone())
            .map_or_else(|_| callsigns::built_in_pool(), |settings| settings.pool())
    }

    pub(super) fn set_telemetry(&mut self, set: proto::SetTelemetry) -> Reply {
        if set.retain_days == 0 || set.max_disk_mb == 0 {
            return Reply::refused(
                "a limit of 0 would delete each record as it is made; turn recording off instead",
            );
        }
        if self.settings.telemetry.as_ref() == Some(&set) {
            return Reply::already();
        }
        self.settings.telemetry = Some(set);
        self.telemetry.configure(crate::telemetry::settings_of(&self.settings));
        self.settings_changed()
    }

    /// Whether a restart brings a pane back running its agent's session (`SetResumeAgents`).
    pub(crate) fn resumes_agents(&self) -> bool {
        self.settings.resume_agents.unwrap_or(true)
    }

    pub(super) fn set_name_sessions(&mut self, name: bool) -> Reply {
        if self.names_sessions() == name {
            return Reply::already();
        }
        self.settings.name_sessions = Some(name);
        self.settings_changed()
    }

    pub(super) fn set_callsigns_elsewhere(&mut self, callsigns: Vec<String>) -> Reply {
        self.callsigns_elsewhere = callsigns;
        Reply::done()
    }

    /// An empty name is none: the human is shown by the address alone.
    pub(super) fn set_human_name(&mut self, name: Option<String>) -> Reply {
        let name = name.filter(|name| !name.is_empty());
        if self.settings.human_name == name {
            return Reply::already();
        }
        self.settings.human_name = name;
        self.settings_changed()
    }

    /// What messages call the human (`SetHumanName`), if anything does.
    pub(crate) fn human_name(&self) -> Option<&str> {
        self.settings.human_name.as_deref()
    }

    /// Whether a pane's name is typed into its agent's session (`SetNameSessions`).
    pub(crate) fn names_sessions(&self) -> bool {
        self.settings.name_sessions.unwrap_or(true)
    }

    pub(super) fn set_scroll_multiplier(&mut self, multiplier: f64) -> Reply {
        if !multiplier.is_finite() || multiplier <= 0.0 {
            return Reply::refused(format!(
                "a scroll multiplier is finite and above zero, and this one is {multiplier}"
            ));
        }
        if self.settings.scroll_multiplier.unwrap_or(1.0).to_bits() == multiplier.to_bits() {
            return Reply::already();
        }
        self.settings.scroll_multiplier = Some(multiplier);
        self.resettle();
        self.settings_changed()
    }

    pub(super) fn set_cursor(&mut self, set: proto::SetCursor) -> Reply {
        let Some(cursor) = set.cursor else {
            return Reply::refused("the request carries no cursor");
        };
        if self.settings.cursor.as_ref() == Some(&cursor) {
            return Reply::already();
        }
        self.settings.cursor = Some(cursor);
        self.settings_changed()
    }

    fn settings_changed(&mut self) -> Reply {
        let settings = self.settings.clone();
        self.emit(Payload::SettingsChanged(proto::SettingsChanged { settings: Some(settings) }));
        Reply::done()
    }

    /// Has the manifests loaded again with the app's, with the session unlocked
    /// ([`Loading::load`]), then finished by [`Session::manifests_loaded`].
    pub(crate) fn send_manifests(&mut self, sent: proto::SendManifests) -> Handled {
        self.manifest_loads += 1;
        Handled::Manifests(Box::new(Loading {
            detecting: Arc::clone(&self.detecting),
            app: sent
                .manifests
                .into_iter()
                .map(|manifest| (manifest.agent, manifest.toml))
                .collect(),
            load: self.manifest_loads,
        }))
    }

    /// Puts loaded manifests in use, and starts detection over in the panes whose agent is
    /// detected differently now. A pane whose agent's manifest is unchanged keeps its state:
    /// the app sends its manifests on every connect, and starting every pane over would publish
    /// each working agent unknown through a startup grace, then working again.
    pub(crate) fn manifests_loaded(&mut self, loading: Loading, loaded: Loaded) -> Reply {
        if loading.load < self.manifests_adopted {
            // A later send already put its manifests in use, and they supersede these: nothing
            // this send asked for was put in use.
            return Reply::already();
        }
        self.manifests_adopted = loading.load;
        let changed = self.detecting.adopt(loaded);
        self.refresh_manifest_capabilities();
        self.say_whose_silence_has_an_adapter();
        self.mend_resumes();
        self.plugins.settings_changed();
        let unchanged = changed.is_empty() && loading.app == self.app_manifests;
        self.app_manifests = loading.app;
        if unchanged {
            return Reply::already();
        }
        for pane in &self.panes {
            // A pane with no agent may be running one that only a new manifest names, and its
            // foreground may never change to prompt another probe. Starting it over costs it
            // nothing, since it publishes only what differs.
            let reset = match &pane.record.harness {
                Some(agent) => changed.iter().any(|changed| changed.id() == agent),
                None => !changed.is_empty(),
            };
            if reset && let Some(terminal) = pane.body.terminal() {
                terminal.io.reset_detection();
            }
        }
        Reply::done()
    }

    /// A manifest can change a capability even when detection publishes the same agent state.
    fn refresh_manifest_capabilities(&mut self) {
        let manifests = self.detecting.manifests();
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            let agent = pane.record.harness.as_deref();
            if let Some(terminal) = pane.body.terminal() {
                terminal.io.harness_resume(harness_has_resume(manifests.as_deref(), agent));
            }
            let compacts = agent_compacts(manifests.as_deref(), agent);
            let clears = agent_clears(manifests.as_deref(), agent);
            let trusts = agent_trusts_osc_7501(manifests.as_deref(), agent);
            if (pane.record.agent_compacts, pane.record.agent_clears, pane.record.trust_osc_7501)
                != (compacts, clears, trusts)
            {
                pane.record.agent_compacts = compacts;
                pane.record.agent_clears = clears;
                pane.record.trust_osc_7501 = trusts;
                changed.push(pane.record.clone());
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        for index in 0..self.panes.len() {
            self.refresh_compaction(index);
        }
    }

    /// Says again of every pane whose agent ended a turn without reporting whether its harness
    /// has an adapter: a harness directory saved or removed can give it one or take it away, and
    /// a pane taken over from an older daemon arrives with that daemon's word for it. Nothing
    /// changes before the first manifests are in use, which would say no harness has one.
    pub(crate) fn say_whose_silence_has_an_adapter(&mut self) {
        let Some(manifests) = self.detecting.manifests() else { return };
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            let said = pane.record.adapter();
            if matches!(said, proto::Adapter::Silent | proto::Adapter::None) {
                let now = silence(pane.record.harness.as_deref(), Some(&*manifests));
                if now != said {
                    pane.record.set_adapter(now);
                    changed.push(pane.record.clone());
                }
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }
}
