//! A pane as the API describes it (`TOPIC_PANES`), from the daemon's record of it.

use zeno_api as api;
use zeno_core::pane_type::Content;
use zeno_daemon_proto as proto;

/// `record` as a client reads it, `hidden` being whether its tab is.
#[expect(clippy::too_many_lines, reason = "the fields of one pane record")]
pub(crate) fn pane(record: &proto::Pane, hidden: bool, source: &api::Source) -> api::Pane {
    let facts = record.facts.clone().unwrap_or_default();
    let state = state(record.shown_state());
    let display = record.display_program_status();
    let state_source = state_source(record.state_source());
    let made_with = record.r#type.clone().unwrap_or_default();
    api::Pane {
        pane: record.pane.clone(),
        source: Some(source.clone()),
        callsign: present(record.callsign.as_deref()),
        name: present(record.name.as_deref().map(str::trim)),
        title: record.title.clone(),
        directory: record.directory.clone(),
        harness: present(record.harness.as_deref()),
        state: state.into(),
        state_source: state_source.into(),
        display_state: display
            .map_or_else(
                || display_state(self::state(record.told_state())),
                |report| program_display_state(report.state()),
            )
            .into(),
        display_state_source: display
            .map_or(state_source, |report| self::state_source(report.reported_by()))
            .into(),
        display_program_status_id: display.map(|report| report.id.clone()),
        program_status: record
            .program_status
            .iter()
            .map(|report| program(record, report))
            .collect(),
        state_since_ms: record.state_since_ms,
        last_input_at_ms: record.last_input_at_ms,
        facts: Some(api::Facts {
            context_used: facts.context_used,
            context_tokens: facts.context_tokens,
            context_window_tokens: facts.context_window_tokens,
            subagents: facts.subagents,
            model: facts.model.unwrap_or_default(),
            effort: facts.effort.unwrap_or_default(),
            cost_usd: facts.cost_usd,
            other: facts.other.into_iter().collect(),
        }),
        unread_input: record.unread_input.as_ref().map(|unread| api::UnreadInput {
            bytes: unread.bytes,
            since_ms: unread.since_ms,
            program: unread.program.clone(),
            pid: unread.pid,
            number: unread.number,
        }),
        session: present(record.session.as_deref()),
        parent: present(record.parent.as_deref()),
        hidden,
        quiet: record.quiet,
        show_in_sidebar: record.show_in_sidebar,
        adapter: adapter(record).into(),
        context_change: record.context_change.as_ref().map(context_change),
        context_generation: record.context_generation,
        name_from_session: record.name_from_session,
        last_state: api::PaneState::Unspecified.into(),
        r#type: made_with.name,
        type_source: made_with.source,
        type_title: record.type_title.clone(),
        content: record.content().map(content).unwrap_or_default().into(),
        body: body(record),
        tags: record
            .tags
            .iter()
            .map(|tag| api::PaneTag { plugin: tag.plugin.clone(), name: tag.name.clone() })
            .collect(),
        decorations: record
            .decorations
            .iter()
            .map(|decoration| api::PaneDecoration {
                plugin: decoration.plugin.clone(),
                key: decoration.key.clone(),
                kind: decoration.kind,
                text: decoration.text.clone(),
                tone: decoration.tone,
                progress_percent: decoration.progress_percent,
                color: decoration.color.clone(),
            })
            .collect(),
        session_transcript: record.session_transcript.as_ref().map(|said| api::SessionTranscript {
            session_id: said.session_id.clone(),
            path: said.path.clone(),
            directory: said.directory.clone(),
        }),
        turn: record.turn.as_ref().map(|turn| api::PaneTurn {
            number: turn.number,
            since_ms: turn.since_ms,
            by: turn.by,
        }),
        work: record.work.as_ref().map(|work| api::PaneWork {
            number: work.number,
            since_ms: work.since_ms,
            reported: work.reported,
        }),
        rest: record.rest.as_ref().map(episode),
        block: record.block.as_ref().map(episode),
        wait: record.wait.as_ref().map(|wait| api::PaneWait {
            number: wait.number,
            since_ms: wait.since_ms,
            reason: wait.reason.clone(),
            source: wait.source,
            ends_on: wait.ends_on,
            limit_ms: wait.limit_ms,
            ran_out: wait.ran_out,
            deadline_ms: wait.deadline_ms,
        }),
        orphan: record.orphan.as_ref().map(|orphan| api::PaneOrphan {
            number: orphan.number,
            since_ms: orphan.since_ms,
            parent: orphan.parent.clone(),
            parent_label: orphan.parent_label.clone(),
            parent_closing: orphan.parent_closing,
            kept: orphan.kept,
        }),
        crash: record.crash.as_ref().map(|crash| api::PaneCrash {
            number: crash.number,
            since_ms: crash.since_ms,
            exit_status: crash.exit_status,
            signal: crash.signal.clone(),
            report_path: crash.report_path.clone(),
            report_pending: crash.report_pending,
            harness: crash.harness.clone(),
            resumes: crash.resumes,
        }),
        in_reach: record.in_reach,
        compacting_itself: record.compacting_itself,
        pending: record.pending.clone(),
        reopened_after: record.reopened_after,
        can: record.can.as_ref().map(|can| api::PaneCan {
            compact: can.compact,
            compact_focus: can.compact_focus,
            clear: can.clear,
            r#type: can.r#type,
        }),
        asks: record.asks.as_ref().map(|asks| api::PaneAsks {
            r#type: asks.r#type.clone(),
            title: asks.title.clone(),
            since_ms: asks.since_ms,
        }),
    }
}

fn present(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.is_empty()).map(str::to_string)
}

fn episode(episode: &proto::PaneEpisode) -> api::PaneEpisode {
    api::PaneEpisode { number: episode.number, since_ms: episode.since_ms }
}

pub(crate) fn content(content: Content) -> api::PaneContent {
    match content {
        Content::Shell => api::PaneContent::Shell,
        Content::Rows => api::PaneContent::Rows,
        Content::Web => api::PaneContent::Web,
        Content::Conversation => api::PaneContent::Conversation,
    }
}

fn body(record: &proto::Pane) -> Option<api::pane::Body> {
    use api::pane::Body;
    Some(match record.kind.as_ref()? {
        proto::pane::Kind::Terminal(_) => Body::Terminal(api::Terminal {}),
        proto::pane::Kind::Rows(_) => Body::Rows(api::Rows {}),
        proto::pane::Kind::Canvas(canvas) => Body::Canvas(api::Canvas {
            revision: canvas.revision,
            kind: super::pane::canvas::public_kind(canvas.kind()).into(),
            title: canvas.title.clone(),
            bytes: canvas.bytes,
            opened_by: canvas.opened_by.clone(),
            daemon: canvas.daemon.clone(),
        }),
        proto::pane::Kind::Conversation(conversation) => {
            Body::Conversation(api::ConversationTarget {
                daemon: conversation.daemon.clone(),
                group: conversation.group.clone(),
            })
        }
    })
}

fn program(pane: &proto::Pane, status: &proto::ProgramStatus) -> api::ProgramStatus {
    let kind = match status.kind() {
        proto::program_status::Kind::Unspecified => api::program_status::Kind::Unspecified,
        proto::program_status::Kind::Permission => api::program_status::Kind::Permission,
        proto::program_status::Kind::Question => api::program_status::Kind::Question,
        proto::program_status::Kind::Auth => api::program_status::Kind::Auth,
    };
    api::ProgramStatus {
        id: status.id.clone(),
        state: program_state(status.state()).into(),
        kind: kind.into(),
        progress_percent: status.progress_percent,
        app: pane.program_status_app(status).to_string(),
        title: status.title.clone(),
        message: status.message.clone(),
        since_ms: status.since_ms,
        source: state_source(status.reported_by()).into(),
    }
}

fn program_state(state: proto::program_status::State) -> api::program_status::State {
    use proto::program_status::State;
    match state {
        State::Unspecified => api::program_status::State::Unspecified,
        State::Idle => api::program_status::State::Idle,
        State::Working => api::program_status::State::Working,
        State::Done => api::program_status::State::Done,
        State::Blocked => api::program_status::State::Blocked,
        State::Error => api::program_status::State::Error,
    }
}

fn program_display_state(state: proto::program_status::State) -> api::DisplayState {
    use proto::program_status::State;
    match state {
        State::Unspecified => api::DisplayState::Unspecified,
        State::Idle => api::DisplayState::Idle,
        State::Working => api::DisplayState::Working,
        State::Done => api::DisplayState::Done,
        State::Blocked => api::DisplayState::Blocked,
        State::Error => api::DisplayState::Error,
    }
}

pub(super) fn display_state(state: api::PaneState) -> api::DisplayState {
    match state {
        api::PaneState::Unspecified => api::DisplayState::Unspecified,
        api::PaneState::Unknown => api::DisplayState::Unknown,
        api::PaneState::Working => api::DisplayState::Working,
        api::PaneState::Blocked => api::DisplayState::Blocked,
        api::PaneState::Idle => api::DisplayState::Idle,
        api::PaneState::Waiting => api::DisplayState::Waiting,
        api::PaneState::Stuck => api::DisplayState::Stuck,
        api::PaneState::Done => api::DisplayState::Done,
        api::PaneState::Unreachable => api::DisplayState::Unreachable,
        api::PaneState::Crashed => api::DisplayState::Crashed,
    }
}

fn state_source(source: proto::StateSource) -> api::StateSource {
    match source {
        proto::StateSource::Unspecified => api::StateSource::Unspecified,
        proto::StateSource::Hook => api::StateSource::Hook,
        proto::StateSource::Screen => api::StateSource::Screen,
        proto::StateSource::Process => api::StateSource::Process,
        proto::StateSource::Osc7501 => api::StateSource::Osc7501,
        proto::StateSource::Osc133 => api::StateSource::Osc133,
    }
}

fn context_change(change: &proto::ContextChange) -> api::ContextChange {
    let kind = match change.kind() {
        proto::ContextChangeKind::Cleared => api::ContextChangeKind::Cleared,
        proto::ContextChangeKind::Compacted => api::ContextChangeKind::Compacted,
        proto::ContextChangeKind::None | proto::ContextChangeKind::SessionStarted => {
            api::ContextChangeKind::Unspecified
        }
    };
    api::ContextChange { kind: kind.into(), at_ms: change.at_ms }
}

/// Whether `now` changes anything worth telling a subscriber. A harness can redraw its title, and a
/// pane accept input, continuously. They travel with the next change or snapshot.
pub(crate) fn news(before: &api::Pane, now: &api::Pane) -> bool {
    api::Pane {
        title: before.title.clone(),
        last_input_at_ms: before.last_input_at_ms,
        ..now.clone()
    } != *before
}

fn state(state: proto::PaneState) -> api::PaneState {
    match state {
        proto::PaneState::Unknown => api::PaneState::Unknown,
        proto::PaneState::Working => api::PaneState::Working,
        proto::PaneState::Blocked => api::PaneState::Blocked,
        proto::PaneState::Idle => api::PaneState::Idle,
        proto::PaneState::Waiting => api::PaneState::Waiting,
        proto::PaneState::Stuck => api::PaneState::Stuck,
        proto::PaneState::Done => api::PaneState::Done,
        proto::PaneState::Crashed => api::PaneState::Crashed,
    }
}

/// As `zeno window --json` says it: as the daemon judged it.
fn adapter(record: &proto::Pane) -> api::Adapter {
    match record.adapter() {
        proto::Adapter::Unsaid => api::Adapter::Unsaid,
        proto::Adapter::Reporting => api::Adapter::Reporting,
        proto::Adapter::Silent => api::Adapter::Silent,
        proto::Adapter::None => api::Adapter::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> api::Source {
        api::Source { daemon: "d1".to_string(), instance: 7 }
    }

    fn record() -> proto::Pane {
        let mut record = proto::Pane {
            pane: "p1".to_string(),
            callsign: Some("otter".to_string()),
            name: Some(" build ".to_string()),
            directory: "/src/zeno".to_string(),
            harness: Some("claude".to_string()),
            title: "✳ building".to_string(),
            state_since_ms: Some(1_700_000_000_000),
            idle_since_ms: None,
            last_input_at_ms: Some(1_700_000_000_500),
            parent: Some("p0".to_string()),
            quiet: true,
            facts: Some(proto::AgentFacts {
                waiting: Some("a build".to_string()),
                context_used: Some(42.0),
                context_tokens: Some(120_000),
                ..proto::AgentFacts::default()
            }),
            ..proto::Pane::default()
        };
        record.set_agent_state(proto::AgentState::Idle);
        record
    }

    #[test]
    fn a_record_reads_as_its_fields_with_the_state_a_view_shows() {
        let pane = pane(&record(), true, &source());
        assert_eq!(
            (pane.callsign.as_deref(), pane.name.as_deref()),
            (Some("otter"), Some("build"))
        );
        assert_eq!(pane.state(), api::PaneState::Waiting, "waiting over the idle it said");
        assert_eq!(pane.state_since_ms, Some(1_700_000_000_000), "dated from the idle under it");
        assert_eq!(pane.rest, None, "waiting is not shown idle");
        assert_eq!(pane.last_input_at_ms, Some(1_700_000_000_500));
        assert_eq!((pane.hidden, pane.quiet, pane.parent.as_deref()), (true, true, Some("p0")));
        assert_eq!(
            pane.facts.as_ref().map(|facts| (facts.context_used, facts.context_tokens)),
            Some((Some(42.0), Some(120_000)))
        );
        assert_eq!(pane.source, Some(source()));

        let undated = proto::Pane { state_since_ms: None, name: None, ..record() };
        let undated = super::pane(&undated, false, &source());
        assert_eq!((undated.state_since_ms, undated.name.as_deref()), (None, None));
    }

    #[test]
    fn a_question_of_the_type_is_shown_blocked_and_leaves_the_agents_state() {
        let asks = Some(proto::PaneAsks {
            r#type: "files.browser".to_string(),
            title: "Delete it?".to_string(),
            since_ms: 5,
        });
        let pane = pane(&proto::Pane { asks, ..record() }, false, &source());
        assert_eq!(pane.state(), api::PaneState::Waiting);
        assert_eq!(pane.display_state(), api::DisplayState::Blocked);
        assert_eq!(
            pane.asks.map(|asks| (asks.title, asks.since_ms)),
            Some(("Delete it?".into(), 5))
        );
    }

    #[test]
    fn an_adapter_reads_as_the_daemon_judged_it() {
        let said = |adapter: proto::Adapter| {
            let mut record = proto::Pane { harness: Some("claude".to_string()), ..record() };
            record.set_adapter(adapter);
            pane(&record, false, &source()).adapter()
        };
        assert_eq!(said(proto::Adapter::Silent), api::Adapter::Silent);
        assert_eq!(said(proto::Adapter::None), api::Adapter::None);
        assert_eq!(pane(&record(), false, &source()).adapter(), api::Adapter::Unsaid);
    }

    #[test]
    fn a_programs_title_alone_is_not_news_and_its_types_is() {
        let before = pane(&record(), false, &source());
        let titled = proto::Pane { title: "✶ building".to_string(), ..record() };
        assert!(!news(&before, &pane(&titled, false, &source())), "a spinner is not news");
        let titled = proto::Pane { type_title: "3 failed".to_string(), ..record() };
        assert!(news(&before, &pane(&titled, false, &source())), "a type's title is its own word");
        let mut working = proto::Pane { title: "✶ building".to_string(), ..record() };
        working.set_agent_state(proto::AgentState::Working);
        assert!(news(&before, &pane(&working, false, &source())));
        assert!(news(&before, &pane(&record(), true, &source())), "hidden is news");
    }
}
