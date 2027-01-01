//! Carrying a verb out on this daemon, as the daemon that acts: its guards are checked against
//! the pane and the group as they are now, and its work is queued or done.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zeno_api as api;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto::{self as proto, making, pane_request};
use zeno_lua::group_change::GroupChange;
use zeno_lua::host::{Delivery, Intent, StillRuns, TurnBy};
use zeno_msg::Away;
use zeno_verbs::{
    Detail, Ending, Episode, EpisodeWant, GuardWord, Reason, Scalar, Unless, UseId, Want,
};

use super::reopen::{self, ClosedOn};
use super::{By, Job, Lost, Verbs, ending_for, far, pane_is};
use crate::clock;
use crate::compaction::{Rank, Ticket};
use crate::messages::{
    self, Also, Answered, Holds, PluginPost, PostEnded, Said, TellBetween, TellPerson,
};
use crate::pane_view::Call;
use crate::ready_line;
use crate::session::{Asking, Queueing, Shared};

/// What carrying a verb out came to at once.
pub(super) enum Carried {
    /// Its line is queued for this pane's prompt, and ends as the typist sees it.
    Queued {
        pane: String,
    },
    /// A post asked of the home of its group on another machine, which ends it when it answers.
    AtHome,
    /// Work that takes seconds, begun on a thread of its own so the verbs behind it are not
    /// held up. That thread ends it.
    Working,
    /// A method that the code of a pane's type runs, which ends it.
    Calling(super::calling::Running),
    Ended(Ending),
}

/// Which daemon carries `intent` out: this one, named by the empty string, or the machine a link
/// reaches. An error says why no daemon this one can ask is able to.
pub(super) fn acting_daemon(shared: &Shared, intent: &Intent) -> Result<String, &'static str> {
    let linked = |machine: &str| {
        shared
            .api
            .linked
            .named(machine)
            .map(|reaching| reaching.peer.name)
            // A daemon too old to be read is known only by its link, and is refused as too old.
            .or_else(|| far::reaches(shared, machine).then(|| machine.to_string()))
            .ok_or("no link to the machine it is about is known here")
    };
    // Statements of their own, so each lock is let go before the next is taken.
    let far = |pane: &str| {
        let here = shared.lock().runs(pane);
        if here { None } else { shared.api.linked.holding(pane).map(|reaching| reaching.peer.name) }
    };
    let here = || Ok(super::HERE.to_string());
    // No other machine may act as a participant of this one or change its forwards, and a group is
    // made where it is asked.
    if let Intent::Post { program: Some(_), .. }
    | Intent::Forward { .. }
    | Intent::Group { program: Some(_), .. }
    | Intent::Group { change: GroupChange::New { .. }, .. } = intent
    {
        return here();
    }
    let guards = intent.guards();
    let guarded = !guards.expect.is_empty() || !guards.unless.is_empty();
    let stale = matches!(&guards.expect.holding, Some(Want::Is(holding)) if holding.stale);
    match intent {
        Intent::Workspace { .. }
        | Intent::New { placement: Some(_), .. }
        | Intent::Reopen { focus: true, .. }
            if shared.lock().workspace().is_none() =>
        {
            let home = messages::human_home_elsewhere(shared)
                .ok_or("this daemon keeps no workspace and has no workstation link")?;
            if !far::reaches(shared, &home) {
                return Err("the workstation link is down");
            }
            Ok(home)
        }
        Intent::New { placement: Some(_), .. } => here(),
        // The workstation's daemon sees every machine's panes, so it finds the helpers and checks
        // who is whose. With no link to it, this daemon answers for what it can see.
        Intent::Adopt { .. } => {
            let keeps_workspace = shared.lock().workspace().is_some();
            let home = messages::human_home_elsewhere(shared).filter(|_| !keeps_workspace);
            home.filter(|home| far::reaches(shared, home)).map_or_else(here, Ok)
        }
        // A machine is named as a pane's `source.daemon` names it, or by its name here.
        Intent::New { machine: Some(machine), .. }
            if !machine.is_empty() && *machine != shared.api.source().daemon =>
        {
            match shared.api.linked.machine(machine) {
                Some(reaching) => Ok(reaching.peer.name),
                None => linked(machine),
            }
        }
        Intent::Workspace { .. } | Intent::New { .. } | Intent::Reopen { focus: true, .. } => {
            here()
        }
        Intent::Reopen { pane, machine, .. } => {
            match reopen::closed_on(shared, pane, machine.as_deref(), None) {
                ClosedOn::Here => here(),
                ClosedOn::Linked(name) => Ok(name),
                ClosedOn::UnknownMachine(name) => linked(&name),
            }
        }
        Intent::Post { .. } if intent.tells_person() && stale => {
            Err("a holding must be current to tell the person")
        }
        Intent::Group { group, .. } => {
            messages::kept_on(shared, group).map_or_else(here, |home| linked(&home))
        }
        Intent::Ring { member, .. } => match zeno_msg::split_machine(member) {
            Some((_, machine)) => linked(machine),
            None => here(),
        },
        Intent::Post { about: None, .. } if intent.tells_person() => {
            // A remembered home lets the verb wait for its link without needing the pane feed.
            messages::human_home_elsewhere(shared).map_or_else(here, Ok)
        }
        Intent::Post { .. } if intent.tells_person() => {
            intent.pane().and_then(far).map_or_else(here, Ok)
        }
        // The daemon that runs the pane a post is about checks the post's guards on it, and
        // finds or makes the conversation of a post that names no group. An unguarded post to
        // a group goes from here to the group's home, as messages do.
        Intent::Post { about: Some(about), group, .. } => match far(about) {
            Some(machine) if group.is_none() || guarded => Ok(machine),
            _ => here(),
        },
        _ => intent.pane().and_then(far).map_or_else(here, Ok),
    }
}

/// Carries out a try the record of its use said to take up.
pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    left_ms: u64,
) -> Carried {
    let guards = intent.guards();
    if zeno_verbs::admits(intent.verb(), &guards.expect, &guards.unless).is_err() {
        return Carried::Ended(Ending::refused(Reason::Invalid));
    }
    if let Intent::Post { program: Some(_), .. } = intent {
        return match verbs.begin(use_id) {
            Ok(()) => super::program::carry(verbs, shared, use_id, by, intent, false),
            Err(ending) => Carried::Ended(ending),
        };
    }
    if let Intent::Workspace { change, .. } = intent {
        return super::workspace::carry(verbs, shared, use_id, by, change, guards, left_ms);
    }
    if let Intent::Adopt { whom, parent, .. } = intent {
        return super::workspace::carry_adopt(verbs, shared, use_id, whom, parent, guards, left_ms);
    }
    if matches!(intent, Intent::New { placement: Some(_), .. }) {
        return super::workspace::carry_new(verbs, shared, use_id, by, intent, left_ms);
    }
    let typed =
        matches!(intent, Intent::Compact { .. } | Intent::Clear { .. } | Intent::Type { .. });
    let unless = |word: Unless| guards.unless.contains(&word);
    let wants_none_held = wants_none_held(intent);
    if wants_none_held && intent.pane().is_none() {
        return Carried::Ended(Ending::refused(Reason::Invalid));
    }
    if let Some(pane) = intent.pane() {
        if let Err(word) = pane_is(shared, pane, &guards.expect) {
            return Carried::Ended(Ending::guard(word));
        }
        // A line's own queue is checked as it is queued, under the lock that queues it.
        if !typed && unless(Unless::Pending) && shared.lock().has_pending(pane) {
            return Carried::Ended(Ending::guard(GuardWord::Pending));
        }
        let told_apart = intent.tells_person();
        let refuses_holding = unless(Unless::Holding) || wants_none_held;
        if !told_apart && refuses_holding && messages::holds_unread(shared, pane) {
            return Carried::Ended(Ending::guard(GuardWord::Holding));
        }
    }
    // A post to the person alone is checked as it claims its pane's notice.
    if let Intent::Post { to, about: Some(about), .. } = intent
        && !intent.tells_person()
        && to.iter().any(|name| zeno_msg::is_human(name))
        && keeps_from_person(shared, about)
    {
        return Carried::Ended(Ending::refused(Reason::Quiet));
    }
    let give_up_at = clock::now() + Duration::from_millis(left_ms);
    let ticket = || Ticket {
        use_id: use_id.clone(),
        rank: if by.plugin { Rank::Plugin } else { Rank::Person },
    };
    let queueing = || Queueing {
        ticket: Some(ticket()),
        expect: guards.expect.clone(),
        unless_pending: unless(Unless::Pending),
        give_up_at: Some(give_up_at),
    };
    let queued = |pane: &str, asked: Result<(), crate::session::Refused>| match asked {
        Ok(()) => Carried::Queued { pane: pane.to_string() },
        Err(refused) => Carried::Ended(refused.ending()),
    };
    match intent {
        Intent::Compact { pane, focus, then, .. } => {
            let compact = pane_request::Compact {
                pane: pane.clone(),
                focus: focus.clone(),
                then: then.clone(),
                guards: None,
            };
            let asked = shared.lock().ask_compaction(&Asking::Compact(&compact), queueing());
            queued(pane, asked)
        }
        Intent::Clear { pane, then, .. } => {
            let clear =
                pane_request::Clear { pane: pane.clone(), then: then.clone(), guards: None };
            let asked = shared.lock().ask_compaction(&Asking::Clear(&clear), queueing());
            queued(pane, asked)
        }
        Intent::Type { pane, text, turn_by, .. } => {
            let asked = ready_line::Asked {
                asker: ready_line::Asker::Verb,
                text: text.clone(),
                chore: *turn_by == TurnBy::Chore,
                use_id: use_id.clone(),
                expect: guards.expect.clone(),
                give_up_at,
            };
            queued(pane, shared.lock().ask_ready_line(pane, asked, unless(Unless::Pending)))
        }
        Intent::Close { with_parent: true, after_turn: true, .. } => {
            Carried::Ended(Ending::refused(Reason::Invalid).with(Detail::Explanation {
                message: "a close takes either with_parent or after_turn".into(),
            }))
        }
        Intent::Close { pane, with_parent: true, .. } => {
            close_with_parent(verbs, shared, use_id, pane, intent)
        }
        _ => act(verbs, shared, use_id, by, intent, give_up_at),
    }
}

/// Refuses what the code of a pane asked for its own pane once other code has followed it there.
/// Asked under the session's lock, which code is started and stopped with.
fn check_runs(by_own: Option<&StillRuns>) -> Result<(), Ending> {
    if by_own.is_none_or(StillRuns::is_current) {
        return Ok(());
    }
    let message = "the code of the pane's type that asked for this has ended".to_string();
    Err(Ending::refused(Reason::Cannot).with(Detail::Explanation { message }))
}

/// Carries out a verb that queues nothing on its pane: it acts now, or is refused.
fn act(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    give_up_at: clock::Moment,
) -> Carried {
    if let Err(ending) = verbs.begin(use_id) {
        return Carried::Ended(ending);
    }
    match intent {
        Intent::Close { pane, after_turn: true, by_own, .. } => {
            let mut session = shared.lock();
            if let Err(ending) = check_runs(by_own.as_ref()) {
                return Carried::Ended(ending);
            }
            let queued = session.queue_close_expecting(pane, &intent.guards().expect);
            drop(session);
            if queued.outcome == zeno_verbs::Outcome::Done {
                shared.doorbell.nudge();
            }
            Carried::Ended(queued)
        }
        Intent::Close { pane, by_own, .. } => {
            let mut session = shared.lock();
            let closed = check_runs(by_own.as_ref())
                .and_then(|()| session.close_expecting(pane, &intent.guards().expect));
            Carried::Ended(closed.map_or_else(|ending| ending, |()| Ending::done()))
        }
        Intent::Post { .. } | Intent::Ring { .. } => {
            said(&post(verbs, shared, use_id, by, intent, None))
        }
        Intent::Rename { .. }
        | Intent::Color { .. }
        | Intent::RestartType { .. }
        | Intent::Quiet { .. }
        | Intent::Seen { .. }
        | Intent::Hidden { .. } => {
            let ending = set(shared, intent);
            // The doorbell's thread types a new name into the agent's session, and sleeps a
            // minute when nothing wakes it.
            if matches!(intent, Intent::Rename { .. }) && ending == Ending::done() {
                shared.doorbell.nudge();
            }
            Carried::Ended(ending)
        }
        Intent::Call { pane, method, args, caller, through, .. } => {
            let call = Call {
                method: method.clone(),
                args: args.clone(),
                caller: caller.clone(),
                through: through.clone(),
            };
            super::calling::carry(verbs, shared, use_id, pane, &call)
        }
        Intent::Restart { pane, env, .. } => restart(verbs, shared, use_id, pane, env),
        Intent::New { .. } => make(verbs, shared, use_id, intent),
        Intent::Reopen { pane, machine, focus, .. } => {
            reopen::carry(verbs, shared, use_id, by, pane, machine.as_deref(), *focus)
        }
        Intent::CanvasOpen { name, document, beside, show_in_sidebar, .. } => super::canvas::open(
            verbs,
            shared,
            use_id,
            name.as_deref(),
            document,
            beside.as_ref(),
            *show_in_sidebar,
        ),
        Intent::Send { pane, text, keys, enter, append, confirm, force, guards } => {
            let asked = api::SendToPane {
                pane: pane.clone(),
                text: text.clone(),
                keys: keys.clone(),
                enter: *enter,
                append: *append,
                confirm: *confirm,
                force: *force,
            };
            super::send::carry(verbs, shared, use_id, &asked, &guards.expect, give_up_at)
        }
        Intent::Group { group, change, program, .. } => {
            super::group::carry(verbs, shared, use_id, group, change, program.as_deref())
        }
        Intent::Forward { change, .. } => super::forward::carry(verbs, shared, use_id, change),
        Intent::CanvasWrite { pane, document, .. } => {
            super::canvas::write(verbs, shared, use_id, pane, document)
        }
        // Each of these waits in its pane's queue, which `carry` asks.
        Intent::Compact { .. }
        | Intent::Clear { .. }
        | Intent::Type { .. }
        | Intent::Adopt { .. }
        | Intent::Workspace { .. } => Carried::Ended(Ending::refused(Reason::Invalid)),
    }
}

/// Sets one thing about a pane through the session method the request for it reaches, so a verb
/// and that request cannot come to differ.
fn set(shared: &Shared, intent: &Intent) -> Ending {
    let mut session = shared.lock();
    let (reply, refusal) = match intent {
        Intent::Rename { pane, name, .. } => {
            let rename = pane_request::Rename { pane: pane.clone(), name: name.clone() };
            (session.rename_pane(rename), Reason::Cannot)
        }
        Intent::Color { pane, color, .. } => {
            let set = pane_request::SetColor { pane: pane.clone(), color: color.clone() };
            (session.set_pane_color(&set), Reason::Invalid)
        }
        Intent::RestartType { pane, start_over, .. } => {
            (session.restart_type(pane, *start_over), Reason::Cannot)
        }
        Intent::Quiet { pane, quiet, .. } => {
            let quiet = pane_request::Quiet { pane: pane.clone(), quiet: *quiet };
            (session.quiet(&quiet), Reason::Cannot)
        }
        Intent::Seen { pane, seen: true, .. } => {
            (session.seen(std::slice::from_ref(pane)), Reason::Cannot)
        }
        Intent::Seen { pane, seen: false, .. } => {
            let reply = session.unseen(pane);
            // Only an idle agent has a finish to mark unread.
            let refusal = if session.runs_agent(pane) { Reason::Busy } else { Reason::NoAgent };
            (reply, refusal)
        }
        Intent::Hidden { pane, hidden: true, .. } => (session.hide_pane(pane), Reason::Cannot),
        Intent::Hidden { pane, hidden: false, .. } => (session.show_pane(pane), Reason::Cannot),
        _ => return Ending::refused(Reason::Invalid),
    };
    match reply.outcome {
        proto::Outcome::Done => Ending::done(),
        proto::Outcome::AlreadySo => Ending::done().again(),
        proto::Outcome::NotThere => Ending::refused(Reason::NoPane),
        _ => {
            log::info(
                "verb.refused",
                fields! {
                    "verb" => intent.name(),
                    "pane" => intent.pane().unwrap_or_default(),
                    "reason" => refusal.as_str(),
                    "why" => &reply.reason,
                },
            );
            let ending = Ending::refused(refusal);
            // `cannot` alone would not tell a plugin that is off from a type with no code.
            match intent {
                Intent::RestartType { .. } => {
                    ending.with(Detail::Explanation { message: reply.reason })
                }
                _ => ending,
            }
        }
    }
}

/// Makes a pane as `zeno pane new` does with no window placing it. Starting its process waits
/// for the shell to change directory and exec, so once the pane is checked and its names are
/// reserved that runs on a thread of its own.
fn make(verbs: &Arc<Verbs>, shared: &Arc<Shared>, use_id: &UseId, intent: &Intent) -> Carried {
    let Intent::New {
        pane,
        run,
        directory,
        env,
        name,
        helper_of,
        hidden,
        quiet,
        show_in_sidebar,
        typed,
        ..
    } = intent
    else {
        return Carried::Ended(Ending::refused(Reason::Invalid));
    };
    let refused = |reason: Reason, why: &str| {
        log::info(
            "verb.refused",
            fields! { "verb" => "new", "reason" => reason.as_str(), "why" => why },
        );
        Carried::Ended(Ending::refused(reason))
    };
    if directory.as_deref().is_some_and(|directory| !Path::new(directory).is_absolute()) {
        return refused(Reason::Invalid, "the directory is not an absolute path");
    }
    // A helper starts from its parent, hidden in the tab its helpers share, and is quiet unless
    // asked otherwise, as `--helper` makes one.
    let helper = helper_of.is_some();
    let new = making::NewPane {
        beside: helper_of.clone(),
        hidden: helper || *hidden,
        quiet: quiet.unwrap_or(helper),
        show_in_sidebar: *show_in_sidebar,
        cwd: directory.clone(),
        run: run.clone(),
        name: name.clone(),
        parent: helper_of.clone(),
        env: env.clone().into_iter().collect(),
        pane_type: typed.name.clone(),
        args_json: typed.args_json(),
        ..making::NewPane::default()
    };
    let mut drawn = Minter::new(Mint::Drawn);
    let pane = pane.clone().unwrap_or_else(|| drawn.pane().to_string());
    let minted = making::Minted { pane, tab: drawn.tab().to_string() };
    let mut session = shared.lock();
    let held = |pane: &str| Ok::<_, Infallible>(session.held(pane));
    let create = match making::create(new, held, minted) {
        Ok(create) => create,
        Err(making::Unmade::NotHeld(pane)) => {
            return refused(Reason::NoPane, &format!("this daemon holds no pane {pane}"));
        }
        Err(making::Unmade::Lookup(never)) => match never {},
    };
    let pane = create.pane.clone();
    let starting = match session.preparing(create) {
        Ok(starting) => starting,
        Err(reply) if reply.outcome == proto::Outcome::NotThere => {
            return refused(Reason::NoPane, &reply.reason);
        }
        Err(reply) => {
            return refused(reply.refused_as.unwrap_or(Reason::Cannot), &reply.reason);
        }
    };
    drop(session);
    // Shared with this thread so that a start no thread could be had for gives its pane's id,
    // tab and callsign back.
    let slot = Arc::new(Mutex::new(Some(starting)));
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        let slot = Arc::clone(&slot);
        move || {
            let Some(mut starting) = poison::lock(&slot, "verb new").take() else { return };
            let started = starting.start();
            let ran = matches!(started, Ok(Some(_)));
            let mut session = shared.lock();
            let reply = session.started(starting, started);
            session.state_changed();
            drop(session);
            verbs.ended(use_id, made(pane, &reply, ran));
        }
    };
    match std::thread::Builder::new().name("verb new".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            let sentence = format!("no thread to start the pane on: {error}");
            if let Some(starting) = poison::lock(&slot, "verb new").take() {
                shared.lock().started(starting, Err(error));
            }
            refused(Reason::Cannot, &sentence)
        }
    }
}

/// How making a pane ended. `ran` says its command started, after which a pane that was lost
/// may have done something, and a repeat must not run the command again.
fn made(pane: String, reply: &crate::session::Reply, ran: bool) -> Ending {
    if reply.outcome == proto::Outcome::Done {
        let callsign = match reply.detail.as_deref() {
            Some(proto::answer::Detail::Created(created)) => created.callsign.clone(),
            _ => String::new(),
        };
        return Ending::done().with(Detail::Made { pane, callsign });
    }
    log::info(
        "verb.refused",
        fields! { "verb" => "new", "pane" => pane, "ran" => ran, "why" => reply.reason.clone() },
    );
    if ran { Ending::unknown(Reason::Interrupted) } else { Ending::refused(Reason::Cannot) }
}

/// Restarts a pane's agent as `zeno pane restart` does. Ending the agent waits seconds, so
/// once the restart is checked it runs on a thread of its own.
fn restart(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    pane: &str,
    env: &BTreeMap<String, String>,
) -> Carried {
    let refused = |reason: Reason, why: &str| {
        log::info(
            "verb.refused",
            fields! { "verb" => "restart", "pane" => pane, "reason" => reason.as_str(), "why" => why },
        );
        Carried::Ended(Ending::refused(reason))
    };
    if let Some(fault) =
        env.iter().find_map(|(name, value)| crate::restart::variable_fault(name, value))
    {
        return refused(Reason::Invalid, &fault);
    }
    let asked = pane_request::Restart {
        pane: pane.to_string(),
        env: env.clone().into_iter().collect(),
        refuse_with_draft: false,
    };
    shared.await_manifests_to_resume();
    let restarting = match shared.lock().restarting(&asked) {
        Ok(restarting) => restarting,
        Err(reply) if reply.outcome == proto::Outcome::NotThere => {
            return refused(Reason::NoPane, &reply.reason);
        }
        Err(reply) => return refused(Reason::Cannot, &reply.reason),
    };
    let (restarted_pane, helper) = (restarting.pane.clone(), restarting.helper);
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        move || {
            let (reply, changed) = restarting.carried_out_for(&shared);
            verbs.ended(use_id, restarted(reply, changed));
        }
    };
    match std::thread::Builder::new().name("verb restart".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        // The restart was checked and not begun, and a crashed pane's resume is with it.
        Err(error) => {
            if let Some(group) = helper {
                shared.lock().helper_not_ended(&restarted_pane, group);
            }
            log::warn(
                "verb.restart.unstarted",
                fields! {
                    "pane" => pane,
                    "error" => error.to_string(),
                    "impact" => "the restart did not run, and a crashed agent's pane no longer reads crashed",
                    "solution" => "the daemon could not start a thread; check its thread and memory limits, then restart the agent from the pane",
                },
            );
            Carried::Ended(Ending::unknown(Reason::Interrupted))
        }
    }
}

/// How a restart that ran ended: `changed` says it ended or signalled the agent without
/// bringing it back, which is not something a repeat may do again.
fn restarted(reply: crate::session::Reply, changed: bool) -> Ending {
    match (reply.outcome, reply.detail.map(|detail| *detail)) {
        (proto::Outcome::Done, Some(proto::answer::Detail::Restarted(restarted))) => Ending::done()
            .with(Detail::Restarted {
                program: restarted.program,
                killed: restarted.killed,
                typed: restarted.typed,
            }),
        _ if changed => Ending::unknown(Reason::Interrupted),
        _ => Ending::refused(Reason::Cannot),
    }
}

/// Asks the home of a post again, after an answer that never came: the home answers a post it
/// already has from its log, by the use's id.
pub(super) fn post_again(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    lost: &Lost,
) -> Carried {
    match lost {
        Lost::Sent(first) => said(&post(verbs, shared, use_id, by, intent, Some(first))),
        Lost::ByProgram => super::program::carry(verbs, shared, use_id, by, intent, true),
    }
}

fn said(said: &Said) -> Carried {
    match *said {
        Said::Done => Carried::Ended(Ending::done()),
        Said::Asked { .. } => Carried::AtHome,
        Said::Refused(word) => Carried::Ended(ending_for(word, None)),
    }
}

/// Whether `intent` is a post that expects the pane it is about to hold nothing unread.
fn wants_none_held(intent: &Intent) -> bool {
    matches!(intent, Intent::Post { .. })
        && matches!(intent.guards().expect.holding, Some(Want::Absent))
}

/// Whether nothing about `pane`, here or on a linked machine, may interrupt the person.
pub(super) fn keeps_from_person(shared: &Shared, pane: &str) -> bool {
    // A statement of its own, so the session is let go before the links are read.
    let here = {
        let session = shared.lock();
        session.runs(pane).then(|| session.keeps_from_person(pane))
    };
    here.unwrap_or_else(|| {
        let linked = shared.api.linked.pane(pane);
        linked.is_some_and(|(pane, _)| pane.quiet && pane.parent.is_none())
    })
}

/// Checks guards on a pane this daemon runs.
pub(super) fn pane_allows(
    shared: &Shared,
    pane: &str,
    expect: &zeno_verbs::Expect,
    unless: &[Unless],
) -> Result<(), GuardWord> {
    pane_is(shared, pane, expect)?;
    if unless.contains(&Unless::Pending) && shared.lock().has_pending(pane) {
        return Err(GuardWord::Pending);
    }
    if unless.contains(&Unless::Holding) && messages::holds_unread(shared, pane) {
        return Err(GuardWord::Holding);
    }
    Ok(())
}

/// One whole-number field of the table a guard gives for an episode.
fn field(intent: &Intent, episode: Episode, name: &str) -> Option<u64> {
    let EpisodeWant::Fields(fields) = intent.guards().expect.episodes.get(&episode)? else {
        return None;
    };
    match fields.get(name)? {
        Scalar::Int(value) => u64::try_from(*value).ok(),
        Scalar::Bool(_) | Scalar::Text(_) => None,
    }
}

/// The number of the episode a guard names, given alone or in a table.
fn number(intent: &Intent, episode: Episode) -> Option<u64> {
    match intent.guards().expect.episodes.get(&episode)? {
        EpisodeWant::Number(number) => Some(*number),
        EpisodeWant::Fields(_) => field(intent, episode, "number"),
        EpisodeWant::Absent => None,
    }
}

/// Closes an orphan as part of its parent's closing. The session checks under its lock that the
/// pane is one nobody took over, at rest, with no agent starting in it, whatever the guard says.
fn close_with_parent(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    pane: &str,
    intent: &Intent,
) -> Carried {
    // A rest the guard names is held to under the session's lock as the pane closes, by the idle
    // time and turn the watch reads with a rest. Those are read before the guard is checked, so
    // a rest that ends on either side of the check fails one of the two.
    let expect = &intent.guards().expect;
    let rest = expect.episodes.get(&Episode::Rest);
    // An orphan closes at rest, so a close that expects none has nothing it could hold to.
    if rest == Some(&EpisodeWant::Absent) {
        return Carried::Ended(Ending::guard(GuardWord::Rest));
    }
    let expected = if rest.is_some() {
        let Some(witness) = shared.messages().helper_facts.rest_witness(pane) else {
            return Carried::Ended(Ending::guard(GuardWord::Rest));
        };
        if let Err(word) = pane_is(shared, pane, expect) {
            return Carried::Ended(Ending::guard(word));
        }
        Some(witness)
    } else {
        None
    };
    if let Err(ending) = verbs.begin(use_id) {
        return Carried::Ended(ending);
    }
    let mut session = shared.lock();
    if let Intent::Close { by_own, .. } = intent
        && let Err(ending) = check_runs(by_own.as_ref())
    {
        return Carried::Ended(ending);
    }
    match session.close_with_parent(pane, expect, expected) {
        Ok(()) => Carried::Ended(Ending::done()),
        Err(Ok(word)) => Carried::Ended(Ending::guard(word)),
        Err(Err(reason)) => Carried::Ended(ending_for(reason, None)),
    }
}

/// Ends the verb once the group's home on another machine has answered.
fn ends_when_home_answers(verbs: &Arc<Verbs>, use_id: &UseId) -> PostEnded {
    let (verbs, use_id) = (Arc::clone(verbs), use_id.clone());
    Box::new(move |answered| {
        let ending = match answered {
            Answered::Posted => Ok(Ending::done()),
            Answered::Refused(word) => Ok(ending_for(word, None)),
            Answered::Lost(sent) => Err(sent),
        };
        verbs.queue(Job::HomeAnswered { use_id, ending });
    })
}

/// Who raised a banner, which its entry keeps. The plugin runs on the machine the try came from.
fn raised_by(by: &By, intent: &Intent) -> Option<zeno_msg::Raised> {
    let Intent::Post { raised: Some(raise), about, .. } = intent else { return None };
    Some(zeno_msg::Raised {
        plugin: by.name.clone(),
        source: raise.source.clone(),
        machine: by.from.clone(),
        operation: raise.operation.clone(),
        pane: about.clone(),
        data_json: if raise.data.is_null() { String::new() } else { raise.data.to_string() },
    })
}

pub(super) fn delivery_of(delivery: Delivery) -> zeno_msg::Delivery {
    match delivery {
        Delivery::Now => zeno_msg::Delivery::Now,
        Delivery::WhenIdle => zeno_msg::Delivery::WhenIdle,
    }
}

/// Carries out a verb that has Zeno post a message or ring a member. A post is made under
/// the use's id, by which the home of its group answers a repeat from the post it has.
fn post(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    first: Option<&Away>,
) -> Said {
    let ended = || ends_when_home_answers(verbs, use_id);
    let guards = intent.guards();
    let unless = |word: Unless| guards.unless.contains(&word);
    let holding = match &guards.expect.holding {
        Some(Want::Is(holding)) => Some(holding),
        Some(Want::Absent) | None => None,
    };
    let carriers = shared.plugins.carriers();
    let key = Some(use_id.0.as_str());
    let raised = raised_by(by, intent);
    let also = match intent {
        Intent::Post { recommended, no_reply, .. } => Also {
            recommended: recommended.as_deref(),
            no_reply: *no_reply,
            raised: raised.as_ref(),
        },
        _ => Also::default(),
    };
    match intent {
        Intent::Post { body, about, delivery, options, .. } if intent.tells_person() => {
            let tell = TellPerson {
                plugin: &by.name,
                submission: 0,
                body,
                about: about.as_deref(),
                delivery: delivery.map(delivery_of),
                options,
                said: also,
                block: number(intent, Episode::Block),
                delivery_key: key,
                expect_holding: holding,
                unless_holding: unless(Unless::Holding) || wants_none_held(intent),
                unless_out_of_reach: unless(Unless::OutOfReach),
                first,
            };
            messages::tell_person(shared, carriers, &tell, ended())
        }
        // One of a pair told about the other, who may be on another machine.
        Intent::Post {
            to,
            between,
            body,
            about: Some(about),
            group: None,
            delivery: None,
            options,
            recommended: None,
            no_reply: false,
            raised: None,
            ..
        } if options.is_empty()
            && holding.is_none()
            && matches!((to.as_slice(), between.as_slice()), ([to], [one, other])
                    if (one == about && other == to) || (other == about && one == to)) =>
        {
            let tell = TellBetween {
                plugin: &by.name,
                submission: 0,
                about,
                to: &to[0],
                body,
                expect: &guards.expect,
                unless_busy: unless(Unless::OutOfReach),
                delivery_key: key,
                first,
            };
            messages::tell_between(shared, carriers, &tell, ended())
        }
        Intent::Post { to, group, between, body, delivery, options, .. } => {
            let post = PluginPost {
                plugin: &by.name,
                submission: 0,
                to,
                group: group.as_deref(),
                between,
                body,
                delivery: delivery.map(delivery_of),
                options,
                said: also,
                expect_holding: holding,
                delivery_key: key,
                unless_busy: unless(Unless::OutOfReach),
                first,
            };
            messages::plugin_post(shared, carriers, &post, ended())
        }
        Intent::Ring { member, group, .. } => {
            // A program's request names only the first post held; a plugin read the whole
            // holding.
            let whole = match &guards.expect.holding {
                Some(Want::Absent) => Some(Holds::Nothing),
                Some(Want::Is(held)) if by.plugin => Some(Holds::This(held, by.from.as_deref())),
                Some(Want::Is(_)) | None => None,
            };
            messages::wake_again(shared, member, group, holding.map(|held| held.first), whole)
        }
        // Not a post or a ring.
        _ => Said::Refused("invalid"),
    }
}
