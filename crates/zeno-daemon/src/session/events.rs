use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use prost::Message;
use proto::event::Event as Payload;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::version::FLOATING_PANES;
use zeno_detect::Manifests;

use crate::api::{Api, Cause};
use crate::clock;
use crate::compaction::Pending;
use crate::messages::AGENT_TO_COME;
use crate::pane::{Pane, PaneIo, TerminalPane};
use crate::telemetry::Telemetry;

use super::Session;
use super::lifecycle;
use super::resume::forget_crash;

const API_PANE_CLOSES_KEPT: usize = 256;

/// Keeps `record` as the API describes it, and tells subscribers when it appears, or changes in
/// something they read.
fn api_pane(
    held: &mut BTreeMap<String, zeno_api::Pane>,
    plugins: &mut crate::plugins::PaneObserver,
    api: &Api,
    telemetry: &Telemetry,
    cause: Option<&Cause>,
    record: &proto::Pane,
    hidden: bool,
) {
    let now = crate::api::panes::pane(record, hidden, &api.source());
    let before = held.insert(record.pane.clone(), now.clone());
    let news = before.as_ref().is_none_or(|before| crate::api::panes::news(before, &now));
    let appeared = before.is_none();
    if let Some(before) = before.as_ref().filter(|_| news) {
        for (event, end) in lifecycle::between(before, &now) {
            if let Some(event) = lifecycle::record(&now, event, end) {
                telemetry.record(event);
            }
        }
    }
    if news {
        plugins.take(before, &now);
    }
    match (appeared, news) {
        (true, _) => api.publish(zeno_api::Topic::Panes, cause, || {
            zeno_api::event::Event::PaneAppeared(zeno_api::PaneAppeared {
                pane: Some(Box::new(now)),
            })
        }),
        (false, true) => {
            api.publish(zeno_api::Topic::Panes, cause, || {
                zeno_api::event::Event::PaneChanged(zeno_api::PaneChanged {
                    pane: Some(Box::new(now)),
                })
            });
        }
        (false, false) => {}
    }
}

/// Sets `field` to `value`, saying whether that changed it.
pub(super) fn replaced<T: PartialEq>(field: &mut T, value: T) -> bool {
    if *field == value {
        return false;
    }
    *field = value;
    true
}

/// Clones `pane.record` with `last_input_at_ms` refreshed from its terminal's atomic so snapshots,
/// handoffs, and state-change events always carry the latest accepted input timestamp.
pub(super) fn live_record(pane: &Pane) -> proto::Pane {
    let mut record = pane.record.clone();
    if let Some(terminal) = pane.body.terminal() {
        sync_last_input(&mut record, &terminal.io);
    }
    record
}

pub(super) fn sync_episodes(pane: &mut Pane, manifests: Option<&Manifests>, now_ms: u64) {
    let record = &mut pane.record;
    if !record.parent_closed {
        record.orphan = None;
    } else if let Some(orphan) = &mut record.orphan {
        orphan.kept = pane.kept_after_parent_closed;
    }
    let Some(terminal) = pane.body.terminal_mut() else { return };
    if let Some(crash) = &mut record.crash {
        // Somebody typing into the pane has seen what became of its agent and taken it over.
        if terminal.io.last_input_at_ms().is_some_and(|typed_ms| typed_ms > crash.since_ms) {
            forget_crash(record, terminal);
        } else {
            pane.episodes.crash(crash);
        }
    }
    let terminal = &*terminal;
    let state = record.shown_state();
    let has_agent = record.harness.is_some();
    let starting = terminal.io.discards().is_restarting()
        || (!has_agent && terminal.io.since_agent_started() < AGENT_TO_COME);
    if !starting && (!has_agent || state != proto::PaneState::Unknown) {
        pane.episodes.established(record, terminal.io.turn_serial());
    }
    let opening_at_ms = pane.episodes.opening_at(record, now_ms);
    let was_at_rest = record.rest.is_some();
    let at_rest = !starting
        && record.unread_input.is_none()
        && if has_agent {
            matches!(state, proto::PaneState::Idle | proto::PaneState::Done)
        } else {
            terminal.has_shell_in_foreground()
        };
    pane.episodes.rest(record, at_rest, opening_at_ms);
    if at_rest && !was_at_rest {
        record.compacting_itself = false;
    }
    pane.episodes.block(
        record,
        state == proto::PaneState::Blocked || terminal.answering,
        false,
        opening_at_ms,
    );
    let turn_changed = has_agent
        && pane.episodes.turn(
            record,
            terminal.io.turn_serial(),
            terminal.io.turn_typed_by(),
            now_ms,
        );
    if turn_changed && record.wait.as_ref().is_some_and(|wait| wait.ran_out) {
        record.wait = None;
    }
    sync_wait(terminal, &mut pane.episodes, record, manifests, now_ms);
    let agent = record.harness.as_deref().map(zeno_detect::Agent::new);
    record.in_reach = agent.as_ref().map(|_| {
        !matches!(
            state,
            proto::PaneState::Working | proto::PaneState::Blocked | proto::PaneState::Stuck
        ) || pane.episodes.hooks_live
    });
    record.can = agent.as_ref().map(|agent| proto::PaneCan {
        compact: record.agent_compacts,
        compact_focus: record.agent_compacts
            && manifests.is_some_and(|manifests| manifests.compaction_takes_focus(agent)),
        clear: record.agent_clears,
        r#type: manifests.is_some_and(|manifests| manifests.reads_prompt(agent)),
    });
    record.pending = pending_work(terminal);
    record.closes_after_turn = terminal.close_after_turn.is_some();
}

/// Looks once for the crash report of a pane whose record says one is still to come, and writes
/// down the search's end: the report's path, or that none was found in time. True while the
/// search goes on.
fn seek_crash_report(pane: &mut Pane, now_ms: u64) -> bool {
    let (Some(crash), Some(terminal)) = (&mut pane.record.crash, pane.body.terminal_mut()) else {
        return false;
    };
    let Some(search) = terminal.crash_report.as_ref() else {
        crash.report_pending = false;
        return false;
    };
    let found = match search.look(now_ms) {
        crate::crash::Looked::NotYet => return true,
        crate::crash::Looked::Found(path) => path.display().to_string(),
        crate::crash::Looked::GivenUp => String::new(),
    };
    terminal.crash_report = None;
    crash.report_pending = false;
    crash.report_path = found;
    false
}

pub(super) fn pending_work(terminal: &TerminalPane) -> Vec<i32> {
    let mut pending = Vec::new();
    match terminal.compaction.pending() {
        Pending::Compaction => pending.push(proto::PanePending::Compaction.into()),
        Pending::FollowUp => pending.push(proto::PanePending::FollowUp.into()),
        Pending::Nothing if terminal.compaction.taken_unheard() => {
            pending.push(proto::PanePending::Compaction.into());
        }
        Pending::Nothing => {}
    }
    if terminal.ready.holds() {
        pending.push(proto::PanePending::Line.into());
    }
    pending
}

fn sync_wait(
    terminal: &TerminalPane,
    episodes: &mut crate::episodes::Episodes,
    pane: &mut proto::Pane,
    manifests: Option<&Manifests>,
    now_ms: u64,
) {
    use proto::pane_wait::{EndsOn, Source};

    let Some(facts) = pane.facts.as_ref().filter(|facts| facts.waiting.is_some()) else {
        if pane.wait.as_ref().is_some_and(|wait| !wait.ran_out) {
            pane.wait = None;
        }
        return;
    };
    let reason = facts.waiting.as_deref().expect("checked");
    let source = if terminal.turns.wait_on_screen { Source::Screen } else { Source::Declared };
    let ends_on = if facts.waiting_until_exits.is_some() {
        Some(EndsOn::Exit.into())
    } else {
        (!facts.waiting_until_messages_from.is_empty()).then(|| EndsOn::Message.into())
    };
    let wakes_on_exit = manifests.zip(pane.harness.as_deref()).is_none_or(|(manifests, agent)| {
        manifests.wakes_when_jobs_end(&zeno_detect::Agent::new(agent))
    });
    let deadline_ms = facts.waiting_deadline_ms.filter(|_| source == Source::Declared);
    let limited = source == Source::Declared
        && ends_on != Some(EndsOn::Exit.into())
        && deadline_ms.is_none()
        && (terminal.turns.wait_carried || !wakes_on_exit);
    let limit = if source == Source::Screen {
        Some(zeno_detect::Detector::SCREEN_WAIT)
    } else {
        limited.then_some(crate::messages::WAIT_LIMIT)
    };
    let limit_ms = limit.map(|limit| u64::try_from(limit.as_millis()).unwrap_or(u64::MAX));
    if let Some(wait) = &mut pane.wait
        && !wait.ran_out
        && wait.source() == source
        && wait.reason == reason
        && wait.ends_on == ends_on
    {
        if wait.limit_ms.is_none() {
            wait.limit_ms = limit_ms;
        }
        if deadline_ms.is_some() {
            wait.limit_ms = None;
        }
        wait.deadline_ms = deadline_ms;
        return;
    }
    let since_ms = if source == Source::Declared {
        terminal.turns.wait_started_ms.unwrap_or(now_ms)
    } else {
        now_ms
    };
    pane.wait = Some(episodes.wait(proto::PaneWait {
        number: 0,
        since_ms,
        reason: reason.to_string(),
        source: source.into(),
        ends_on,
        limit_ms,
        ran_out: false,
        deadline_ms,
    }));
}

pub(super) fn sync_last_input(record: &mut proto::Pane, io: &PaneIo) {
    if let Some(live) = io.last_input_at_ms()
        && record.last_input_at_ms.is_none_or(|recorded| live > recorded)
    {
        record.last_input_at_ms = Some(live);
    }
}

impl Session {
    /// Sends what `event` builds to the API's subscriptions to `topic`, carrying the correlation
    /// id of the API request being carried out under this lock to the connection that sent it.
    pub(crate) fn publish(
        &self,
        topic: zeno_api::Topic,
        event: impl FnOnce() -> zeno_api::event::Event,
    ) {
        self.api.publish(topic, self.cause.as_ref(), event);
    }

    /// Tells whoever follows `pane` what happened in it by its type, and did not say yet.
    pub(super) fn tell_type_news(&self, pane: &Pane) {
        let Some(view) = &pane.view else { return };
        for happened in view.news() {
            let event = happened.told_of(&pane.record.pane);
            crate::api::type_events::tell(&self.api, &event, true);
            self.publish(zeno_api::Topic::Panes, || zeno_api::event::Event::PaneTypeEvent(event));
        }
    }

    /// Numbers an event and queues it for every subscriber. One that cannot take it has fallen
    /// too far behind to catch up from here, so it is dropped and resubscribes.
    pub(crate) fn emit(&mut self, payload: Payload) {
        self.emit_inner(payload, true);
    }

    pub(crate) fn emit_volatile(&mut self, payload: Payload) {
        self.emit_inner(payload, false);
    }

    fn emit_inner(&mut self, mut payload: Payload, persist: bool) {
        self.sync_emitted_last_input(&mut payload);
        self.sync_emitted_episodes(&mut payload);
        if let Payload::PaneClosed(closed) = &payload {
            zeno_core::diagnostics::poison::lock(&self.overlays, "daemon.overlays")
                .close_pane(&self.identity, &closed.pane);
            self.api.type_waits.closed(&closed.pane);
            if let Some(feed) = self.api.plugin_feed() {
                feed.overlays_changed();
            }
        }
        let closed_by = match &payload {
            Payload::PaneClosed(_) => self.closed_by.take(),
            _ => None,
        };
        if let Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
        | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) = &payload
            && (self.pushed_plugin_settings.is_scoped() || !record.plugin_settings.is_empty())
        {
            let harness = crate::plugins::settings_harness(record).map(str::to_string);
            let placement = (record.pane.clone(), harness, record.directory.clone());
            self.place_for_plugins(placement);
        }
        self.tell_api(&payload, closed_by.as_deref());
        self.tell_tab_peers(&payload);
        if persist
            && !matches!(
                payload,
                Payload::PaneEffect(_)
                    | Payload::PasteHeld(_)
                    | Payload::HumanNotice(_)
                    | Payload::Stopping(_)
                    | Payload::Asking(_)
                    | Payload::Presence(_)
                    | Payload::Shown(_)
                    | Payload::MessagingChanged(_)
            )
        {
            self.persister.changed();
        }
        let pane = match &payload {
            Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
            | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) => {
                Some(record.pane.clone())
            }
            Payload::PaneClosed(closed) => Some(closed.pane.clone()),
            _ => None,
        };
        let attention = crate::api::attention_event(&payload);
        if let Payload::TabOpened(proto::TabOpened { tab: Some(tab) })
        | Payload::TabChanged(proto::TabChanged { tab: Some(tab) }) = &payload
            && tab.floating.as_ref().is_some_and(|floats| !floats.panes.is_empty())
        {
            self.subscribers.retain(|subscriber| {
                if subscriber.protocol_minor >= FLOATING_PANES {
                    return true;
                }
                subscriber.disconnect();
                false
            });
        }
        if let Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) = &payload {
            self.hand_on_ended(&record.pane.clone());
        }
        self.seq += 1;
        if let Payload::PluginActionsChanged(actions) = payload {
            self.subscribers.retain(|subscriber| {
                let mut actions = actions.clone();
                crate::overlays::filter_rules(
                    &mut actions,
                    self.overlay_features.get(&subscriber.id).copied().unwrap_or_default(),
                );
                crate::plugins::actions::hide_unreadable(&mut actions, subscriber.protocol_minor);
                let event = proto::Event {
                    seq: self.seq,
                    event: Some(Payload::PluginActionsChanged(actions)),
                };
                let message = proto::ControlMessage {
                    message: Some(proto::control_message::Message::Event(event)),
                };
                subscriber.push(message.encode_to_vec().into())
            });
            return;
        }
        let message = proto::ControlMessage {
            message: Some(proto::control_message::Message::Event(proto::Event {
                seq: self.seq,
                event: Some(payload),
            })),
        };
        let frame: Arc<[u8]> = message.encode_to_vec().into();
        self.subscribers.retain(|subscriber| subscriber.push(Arc::clone(&frame)));
        if let Some(event) = attention {
            self.publish(zeno_api::Topic::Attention, || event);
        }
        if let Some(pane) = pane {
            self.reconsider_asking(&pane);
        }
    }

    /// Hands on what ended of the work queued for `pane` without a request: an agent leaving
    /// ends it, and that is told as the pane's record changing.
    pub(super) fn hand_on_ended(&mut self, pane: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let changed = &mut self.panes[index];
        let Some(terminal) = changed.body.terminal_mut() else { return };
        terminal.io.set_first_prompt_held(terminal.ready.holds_first_prompt());
        let events = terminal.compaction.take_events();
        let ready = terminal.ready.take_ended();
        self.verb_events(pane, events);
        self.ready_lines_ended(pane, ready);
    }

    /// Tells the API's subscribers what `payload` changed about a pane as they read it.
    fn tell_api(&mut self, payload: &Payload, closed_by: Option<&str>) {
        match payload {
            // A pane opens before it is placed, and whether it is hidden is its tab's to say, so
            // a client hears of it from the tab event that places it.
            Payload::PaneChanged(proto::PaneChanged { pane: Some(record) })
                if self.tab_of(&record.pane).is_some() =>
            {
                let hidden = self.hidden(&record.pane);
                api_pane(
                    &mut self.api_panes,
                    &mut self.plugins,
                    &self.api,
                    &self.telemetry,
                    self.cause.as_ref(),
                    record,
                    hidden,
                );
            }
            Payload::PaneClosed(closed) => {
                if let Some(last) = self.api_panes.remove(&closed.pane) {
                    let reason = match closed.reason() {
                        proto::CloseReason::Exited => "exited",
                        proto::CloseReason::Requested | proto::CloseReason::Unspecified => {
                            "requested"
                        }
                    };
                    // A plugin keeps what it knows of a pane through a restart, so it is not told
                    // of a close that the next run undoes.
                    if self.stopping {
                        self.back_next_run.push(zeno_lua::host::reopenable(
                            &last,
                            Some(clock::now_ms()),
                            None,
                        ));
                    } else {
                        self.plugins.closed(&last, reason, closed_by);
                    }
                    let event = zeno_api::PaneClosed {
                        pane: closed.pane.clone(),
                        reopenable: closed.at_ms.map(|_| closed.remembered.is_some()),
                        reason: Some(reason.to_string()),
                        by: closed_by.map(str::to_string),
                        reopenable_pane: closed
                            .remembered
                            .as_ref()
                            .and_then(|_| self.api_reopenable(&closed.pane)),
                    };
                    if closed.at_ms.is_some() {
                        if self.api_pane_closes.len() == API_PANE_CLOSES_KEPT {
                            self.api_pane_closes.pop_front();
                        }
                        self.api_pane_closes.push_back(event.clone());
                    }
                    self.publish(zeno_api::Topic::Panes, || {
                        zeno_api::event::Event::PaneClosed(event)
                    });
                }
            }
            Payload::TabOpened(proto::TabOpened { tab: Some(tab) })
            | Payload::TabChanged(proto::TabChanged { tab: Some(tab) }) => {
                let panes: Vec<String> = self
                    .tabs
                    .iter()
                    .find(|held| held.name == tab.tab)
                    .map(|held| {
                        held.layout.local_members().into_iter().map(str::to_string).collect()
                    })
                    .unwrap_or_default();
                self.api_panes_changed(&panes);
            }
            _ => {}
        }
    }

    /// Refreshes a pane change from the writer's clock so it can follow a fresh snapshot without
    /// rolling the input timestamp back.
    fn sync_emitted_last_input(&mut self, payload: &mut Payload) {
        let (Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
        | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) })) = payload
        else {
            return;
        };
        let Some(pane) = self.panes.iter_mut().find(|pane| pane.record.pane == record.pane) else {
            return;
        };
        if let Some(terminal) = pane.body.terminal() {
            sync_last_input(&mut pane.record, &terminal.io);
        }
        if let Some(live) = pane.record.last_input_at_ms
            && record.last_input_at_ms.is_none_or(|emitted| live > emitted)
        {
            record.last_input_at_ms = Some(live);
        }
    }

    fn sync_emitted_episodes(&mut self, payload: &mut Payload) {
        let (Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
        | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) })) = payload
        else {
            return;
        };
        let Some(index) = self.pane_index(&record.pane) else { return };
        let manifests = self.detecting.manifests();
        let held = &mut self.panes[index];
        sync_episodes(held, manifests.as_deref(), clock::now_ms());
        let live = &held.record;
        record.state_since_ms = live.state_since_ms;
        record.turn = live.turn;
        record.work = live.work;
        record.rest = live.rest;
        record.block = live.block;
        record.wait.clone_from(&live.wait);
        record.orphan.clone_from(&live.orphan);
        record.crash.clone_from(&live.crash);
        record.session.clone_from(&live.session);
        record.resume.clone_from(&live.resume);
        record.in_reach = live.in_reach;
        record.compacting_itself = live.compacting_itself;
        record.pending.clone_from(&live.pending);
        record.closes_after_turn = live.closes_after_turn;
        record.can = live.can;
    }

    pub(crate) fn refresh_pane_episodes(
        &mut self,
        now_ms: u64,
        hooks: &HashMap<String, u64>,
    ) -> std::time::Duration {
        let manifests = self.detecting.manifests();
        let mut changed = Vec::new();
        let mut delay = std::time::Duration::MAX;
        for pane in &mut self.panes {
            let live_until_ms =
                hooks.get(&pane.record.pane).copied().filter(|end_ms| *end_ms > now_ms);
            pane.episodes.hooks_live = live_until_ms.is_some();
            if let Some(end_ms) = live_until_ms {
                delay = delay.min(std::time::Duration::from_millis(end_ms - now_ms));
            }
            if let Some(terminal) = pane.body.terminal()
                && pane.record.harness.is_none()
                && let Some(remaining) =
                    AGENT_TO_COME.checked_sub(terminal.io.since_agent_started())
            {
                delay = delay.min(remaining);
            }
            let before = pane.record.episodes();
            let state_since_ms = pane.record.state_since_ms;
            if seek_crash_report(pane, now_ms) {
                delay = delay.min(crate::crash::REPORT_LOOK_EVERY);
            }
            if pane.record.crash.is_some() {
                // Nothing reports typing into a pane, which is what ends its crash.
                delay = delay.min(crate::crash::TYPING_LOOKED_FOR_EVERY);
            }
            sync_episodes(pane, manifests.as_deref(), now_ms);
            if pane.record.episodes() != before || pane.record.state_since_ms != state_since_ms {
                changed.push(pane.record.clone());
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        delay
    }

    /// Weighs each of `panes` that this daemon runs against what the API last said of it.
    pub(super) fn api_panes_changed(&mut self, panes: &[String]) {
        for name in panes {
            let hidden = self.hidden(name);
            if let Some(pane) = self.panes.iter_mut().find(|pane| pane.record.pane == *name) {
                if let Some(terminal) = pane.body.terminal() {
                    sync_last_input(&mut pane.record, &terminal.io);
                }
                api_pane(
                    &mut self.api_panes,
                    &mut self.plugins,
                    &self.api,
                    &self.telemetry,
                    self.cause.as_ref(),
                    &pane.record,
                    hidden,
                );
            }
        }
    }

    /// Every pane as the API describes it, for a subscription's snapshot.
    pub(crate) fn api_panes(&self) -> Vec<zeno_api::Pane> {
        self.api_panes
            .values()
            .cloned()
            .map(|mut pane| {
                if let Some(live) = self
                    .panes
                    .iter()
                    .find(|held| held.record.pane == pane.pane)
                    .and_then(|held| held.body.terminal())
                    .and_then(|terminal| terminal.io.last_input_at_ms())
                    && pane.last_input_at_ms.is_none_or(|recorded| live > recorded)
                {
                    pane.last_input_at_ms = Some(live);
                }
                pane
            })
            .collect()
    }

    pub(crate) fn api_pane_closes(&self) -> Vec<zeno_api::PaneClosed> {
        self.api_pane_closes
            .iter()
            .filter(|closed| !self.api_panes.contains_key(&closed.pane))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{adopt_test_pane, scratch, session};
    use super::*;
    use proto::AgentState::{Blocked, Idle, Working};

    /// A change is dated, and what it opens is worked out a moment later.
    #[test]
    fn what_a_change_of_state_opens_is_dated_with_the_change() {
        let dir = scratch("episodes-dated");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _slave = adopt_test_pane(&mut session, "p1", "t1");
        let pane = session.panes.last_mut().unwrap();
        let goes = |pane: &mut Pane, state, at_ms| {
            pane.record.set_agent_state(state);
            pane.record.state_since_ms = Some(at_ms);
            sync_episodes(pane, None, at_ms + 1);
        };
        goes(pane, Working, 10);
        assert_eq!(pane.record.rest, None);
        goes(pane, Idle, 20);
        assert_eq!(pane.record.rest.unwrap().since_ms, 20);
        goes(pane, Blocked, 30);
        assert_eq!(pane.record.block.unwrap().since_ms, 30);

        goes(pane, Idle, 40);
        pane.record.unread_input = Some(proto::UnreadInput::default());
        sync_episodes(pane, None, 50);
        assert_eq!(pane.record.rest, None);
        pane.record.unread_input = None;
        sync_episodes(pane, None, 60);
        assert_eq!(pane.record.rest.unwrap().since_ms, 60, "opened by input read, not the state");
    }
}
