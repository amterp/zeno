//! The verb `call`: a method of a pane's type, run by the code that runs in the pane. It ends when
//! that code says so, or is stopped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use serde_json::Value as Json;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_lua::command::read_params;
use zeno_lua::declaration::{Method, check_message};
use zeno_verbs::asked::Caller;
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::Verbs;
use super::carry::Carried;
use crate::clock::{self, Moment};
use crate::pane_view::{Answered, Call, CallEnd, View};
use crate::plugins::PluginClock;
use crate::session::Shared;

/// A method that has begun, for a cancel to reach.
#[derive(Debug, Clone)]
pub(super) struct Running {
    view: Weak<View>,
    id: u64,
}

impl Running {
    /// Asks the method to end early. It says itself how it ended.
    pub(super) fn cancel(&self) {
        if let Some(view) = self.view.upgrade() {
            view.cancel_call(self.id);
        }
    }
}

pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Shared,
    use_id: &UseId,
    pane: &str,
    call: &Call,
) -> Carried {
    let answered = {
        let (verbs, use_id) = (Arc::clone(verbs), use_id.clone());
        move |end, revision| verbs.ended(use_id, ending_of(end, revision))
    };
    match begin(shared, pane, call, Box::new(answered)) {
        Ok(running) => Carried::Calling(running),
        Err((reason, why)) => {
            log::info(
                "verb.refused",
                fields! {
                    "verb" => "call",
                    "pane" => pane,
                    "method" => &call.method,
                    "reason" => reason.as_str(),
                    "why" => &why,
                },
            );
            Carried::Ended(Ending::refused(reason).with(Detail::Explanation { message: why }))
        }
    }
}

/// Runs a method in a pane that follows another, on whichever machine runs it, and tells nobody how
/// it ended. A newer call replaces one that has not begun (`docs/pane-types.md`, section 4.4).
///
/// Nothing runs once `is_current` says that the code that calls has ended.
pub(crate) fn latest(
    shared: &Shared,
    pane: &str,
    call: Call,
    is_current: &dyn Fn() -> bool,
) -> Result<(), Reason> {
    let calls = &shared.plugins.verbs().latest;
    // Held until the call is kept or sent. Otherwise the code could be replaced just after it was
    // looked at, and its call then take the place of a newer one from the code that followed.
    let _turn = poison::lock(&calls.turn, "daemon.verbs.latest_turn");
    if !is_current() {
        return Err(Reason::Cannot);
    }
    calls.keep_or_run(pane, call, |call| latest_in(shared, pane, call))
}

/// What the daemon keeps of the calls that [`latest`] is asked for.
#[derive(Debug, Default)]
pub(super) struct LatestCalls {
    /// Held by the one call that is being taken in. It is taken before any other lock.
    turn: Mutex<()>,
    /// By the id that the caller drew for the pane.
    opening: Mutex<BTreeMap<String, Opening>>,
    /// The panes, methods and reasons that a dropped call was logged for.
    logged: Mutex<BTreeSet<(String, String, Reason)>>,
}

/// A pane that a call makes.
#[derive(Debug)]
struct Opening {
    /// Who makes the pane, and under which operation. The call that makes it can be forgotten
    /// before it has ended.
    by: (Caller, String),
    /// The other machine the pane is made on.
    machine: Option<String>,
    /// The call that makes the pane has ended, and those that waited for the pane have run.
    is_over: bool,
    /// When the link to `machine` has surely told of the pane, which it can do after the call that
    /// made the pane has ended. From then on a pane it does not know has closed.
    known_by: Option<Moment>,
    /// The newest call that waits for the pane.
    waiting: Option<Call>,
}

/// Far longer than a link that has just answered takes to tell of a new pane.
const LINK_TELLS_WITHIN: Duration = Duration::from_secs(10);

/// How many dropped calls are remembered as logged. Past that they are forgotten, and may be logged
/// once more.
const LOGGED_AT_MOST: usize = 1000;

impl LatestCalls {
    /// The panes that are opening, or that only the machine they were made on has told of.
    fn opening(&self) -> MutexGuard<'_, BTreeMap<String, Opening>> {
        let mut opening = poison::lock(&self.opening, "daemon.verbs.opening");
        let now = clock::now();
        opening.retain(|_, pane| {
            !pane.is_over || pane.known_by.is_some_and(|known_by| now < known_by)
        });
        opening
    }

    /// Keeps the newest call for `pane` until [`LatestCalls::opened`]. Said before the call that
    /// makes the pane goes out, which may be a repeat of one that is on its way. `machine` is the
    /// one it is made on, unless that is this one.
    pub(super) fn opens(&self, pane: &str, by: (Caller, String), machine: Option<String>) {
        let mut opening = self.opening();
        let waiting = opening.remove(pane).and_then(|before| before.waiting);
        let pane_opens = Opening { by, machine, is_over: false, known_by: None, waiting };
        opening.insert(pane.to_string(), pane_opens);
    }

    /// The pane that a caller makes under an operation.
    pub(super) fn made_by(&self, caller: &Caller, operation: &str) -> Option<String> {
        let opening = self.opening();
        let mut made = opening.iter().filter(|(_, pane)| !pane.is_over);
        let by = |pane: &Opening| pane.by.0 == *caller && pane.by.1 == operation;
        made.find(|(_, pane)| by(pane)).map(|(id, _)| id.clone())
    }

    pub(super) fn is_opening(&self, pane: &str) -> bool {
        self.opening().contains_key(pane)
    }

    /// The machine `pane` was just made on.
    fn made_on(&self, pane: &str) -> Option<String> {
        self.opening().get(pane).filter(|pane| pane.known_by.is_some())?.machine.clone()
    }

    /// The call that makes the pane has ended, and `run` gets the call that waited for the pane.
    /// `may_be_there` is false when it surely made none.
    fn opened(&self, pane: &str, may_be_there: bool, mut run: impl FnMut(Call)) {
        if let Some(opening) = self.opening().get_mut(pane)
            && may_be_there
            && opening.machine.is_some()
        {
            opening.known_by = Some(clock::now() + LINK_TELLS_WITHIN);
        }
        // A call that comes while one runs is kept, so it never runs before an older one. No lock
        // is held while one runs.
        while let Some(call) = self.waiting_for(pane) {
            run(call);
        }
    }

    /// The call that waits for the pane. Once there is none, later ones no longer wait.
    fn waiting_for(&self, pane: &str) -> Option<Call> {
        let mut opening = self.opening();
        let pane = opening.get_mut(pane)?;
        let call = pane.waiting.take();
        pane.is_over = call.is_none();
        call
    }

    fn keep_or_run(
        &self,
        pane: &str,
        call: Call,
        run: impl FnOnce(Call) -> Result<(), Reason>,
    ) -> Result<(), Reason> {
        if let Some(opening) = self.opening().get_mut(pane).filter(|pane| !pane.is_over) {
            opening.waiting = Some(call);
            return Ok(());
        }
        run(call)
    }

    /// Whether this is the first call to be dropped for the pane, the method and the reason. A pane
    /// that follows another calls at the pace of a held key, and each would log the same.
    fn is_news(&self, pane: &str, method: &str, reason: Reason) -> bool {
        let mut logged = poison::lock(&self.logged, "daemon.verbs.latest_logged");
        if logged.len() >= LOGGED_AT_MOST {
            logged.clear();
        }
        logged.insert((pane.to_string(), method.to_string(), reason))
    }
}

/// The call that makes `pane` has ended as `ending` says, so the call that waited for the pane
/// runs, or is dropped when there is no such pane.
pub(super) fn opened(shared: &Shared, pane: &str, ending: &Ending) {
    let verbs = shared.plugins.verbs();
    verbs.latest.opened(pane, !ending.did_nothing(), |call| {
        // Nobody waits to hear that it was dropped, and `latest_in` has logged it.
        let _ = latest_in(shared, pane, call);
    });
}

fn latest_in(shared: &Shared, pane: &str, call: Call) -> Result<(), Reason> {
    if shared.lock().runs(pane) {
        return latest_here(shared, pane, &call);
    }
    let linked = &shared.api.linked;
    let made_on = || {
        let machine = shared.plugins.verbs().latest.made_on(pane)?;
        Some(linked.machine(&machine).map_or(machine, |reaching| reaching.peer.name))
    };
    let holding = linked.holding(pane).map(|reaching| reaching.peer.name).or_else(made_on);
    let method = call.method.clone();
    let sent = match holding {
        Some(machine) => super::far::send_latest(shared, &machine, pane, call),
        None => Err(Reason::NoPane),
    };
    sent.inspect_err(|reason| {
        let why = match reason {
            Reason::NoPane => "no such pane is open on this machine or a linked one",
            _ => "the machine the pane is on could not be sent the call",
        };
        log_dropped(shared, pane, &method, *reason, why);
    })
}

/// [`latest`] for a pane this daemon runs.
pub(super) fn latest_here(shared: &Shared, pane: &str, call: &Call) -> Result<(), Reason> {
    let (reason, why) = match checked(shared, pane, call) {
        Ok((view, call)) => {
            view.call_latest(call);
            return Ok(());
        }
        Err(refused) => refused,
    };
    log_dropped(shared, pane, &call.method, reason, &why);
    Err(reason)
}

fn log_dropped(shared: &Shared, pane: &str, method: &str, reason: Reason, why: &str) {
    if shared.plugins.verbs().latest.is_news(pane, method, reason) {
        log::warn(
            "verb.latest_call_dropped",
            fields! {
                "pane" => pane,
                "method" => method,
                "reason" => reason.as_str(),
                "why" => why,
                "impact" => "the pane does not follow the one that called it. This is said once for \
                             the pane, the method and the reason",
                "check" => "the plugin that calls `zeno.pane.call_latest`",
            },
        );
    }
}

fn begin(
    shared: &Shared,
    pane: &str,
    call: &Call,
    answered: Answered,
) -> Result<Running, (Reason, String)> {
    let (view, call) = checked(shared, pane, call)?;
    let id = view.call(call, answered).map_err(|why| (Reason::Cannot, why))?;
    Ok(Running { view: Arc::downgrade(&view), id })
}

/// The view to run `call` in and the call as the method takes it, or why it cannot run.
fn checked(
    shared: &Shared,
    pane: &str,
    call: &Call,
) -> Result<(Arc<View>, Call), (Reason, String)> {
    no_loop(pane, &call.through)?;
    let Some(typed) = shared.lock().typed(pane) else {
        return Err((Reason::NoPane, format!("no pane {pane} is open")));
    };
    let Some(view) = &typed.view else {
        return Err(typed.has_none(Reason::NoMethod, "method", &call.method, &BTreeSet::new()));
    };
    let Some(declared) = &typed.declaration else {
        let why = typed.problem.unwrap_or_else(|| format!("nothing provides {}", typed.name));
        return Err((Reason::Cannot, why));
    };
    let Some(method) = declared.methods.iter().find(|method| method.name == call.method) else {
        let known = declared.methods.iter().map(|method| method.name.as_str()).collect();
        return Err(typed.has_none(Reason::NoMethod, "method", &call.method, &known));
    };
    let args = read_params(&method.name, &method.args, &call.args, &PluginClock::new())
        .and_then(|args| {
            check_message("What the method is given", &Json::Object(args.clone())).map(|()| args)
        })
        .map_err(|why| (Reason::Invalid, format!("{why}. {}", takes(method))))?;
    Ok((Arc::clone(view), Call { args, ..call.clone() }))
}

/// Refuses a call to a pane that waits, itself or through others, for this call to end.
fn no_loop(pane: &str, through: &[String]) -> Result<(), (Reason, String)> {
    if through.iter().any(|waiting| waiting == pane) {
        let why = format!("a method of pane {pane} led to this call, which would never end");
        return Err((Reason::CallLoop, why));
    }
    Ok(())
}

/// What a method takes, as a call gives it.
fn takes(method: &Method) -> String {
    let words = method.args.iter().map(|arg| {
        let kind =
            if arg.values.is_empty() { arg.kind.as_str().into() } else { arg.values.join("|") };
        let word = format!("{}={kind}", arg.name);
        if arg.has_to_be_given() { word } else { format!("[{word}]") }
    });
    let words: Vec<String> = words.collect();
    if words.is_empty() {
        format!("`{}` takes no arguments", method.name)
    } else {
        format!("`{}` takes {}", method.name, words.join(" "))
    }
}

fn ending_of(end: CallEnd, revision: String) -> Ending {
    match end {
        CallEnd::Done(result) => Ending::done().with(Detail::Returned { result, revision }),
        CallEnd::Refused(message) => {
            Ending::refused(Reason::Failed).with(Detail::Explanation { message })
        }
        CallEnd::Unknown(message) => {
            Ending::unknown(Reason::Interrupted).with(Detail::Explanation { message })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{RecvTimeoutError, Sender, channel};

    use super::*;
    use crate::pane_view::JsonMap;
    use crate::session::tests::{scratch, session};

    #[test]
    fn a_call_back_to_a_pane_that_waits_for_it_is_refused_however_many_are_between() {
        let refused = |pane: &str, through: &[&str]| {
            let through: Vec<String> = through.iter().map(ToString::to_string).collect();
            no_loop(pane, &through).err().map(|(reason, _)| reason)
        };
        assert_eq!(refused("list", &[]), None);
        assert_eq!(refused("viewer", &["list"]), None);
        assert_eq!(refused("list", &["list", "viewer"]), Some(Reason::CallLoop));
        assert_eq!(refused("list", &["list", "viewer", "notes"]), Some(Reason::CallLoop));
    }

    #[test]
    fn a_pane_that_is_opening_gets_the_newest_call_once_it_is_there() {
        let calls = LatestCalls::default();
        let shows = |line: u64| Call {
            method: "show".into(),
            args: JsonMap::from_iter([("line".to_string(), line.into())]),
            caller: None,
            through: Vec::new(),
        };
        let mut ran = Vec::new();
        let opens = || calls.opens("viewer", made_by("open"), None);
        opens();
        assert!(calls.is_opening("viewer"));
        for line in 1..=3 {
            let kept = calls.keep_or_run("viewer", shows(line), |_| panic!("it is not there yet"));
            assert_eq!(kept, Ok(()));
        }
        // The call that makes it is made again, as after a reload.
        opens();
        calls.opened("viewer", true, |call| {
            if ran.is_empty() {
                let newer = calls.keep_or_run("viewer", shows(4), |_| panic!("an older one runs"));
                assert_eq!(newer, Ok(()));
            }
            ran.push(call);
        });
        assert!(!calls.is_opening("viewer"));
        calls.opened("viewer", true, |call| ran.push(call));
        let run = calls.keep_or_run("viewer", shows(5), |call| {
            ran.push(call);
            Err(Reason::NoPane)
        });
        assert_eq!(run, Err(Reason::NoPane));
        assert_eq!(ran, [shows(3), shows(4), shows(5)]);
    }

    #[test]
    fn a_call_of_code_that_is_replaced_never_follows_one_of_the_next_code() {
        let dir = scratch("replaced-caller");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let calls = &shared.plugins.verbs().latest;
        calls.opens("viewer", made_by("open"), None);
        let shows = |shown: &str| Call {
            method: "show".into(),
            args: JsonMap::from_iter([("shown".to_string(), shown.into())]),
            caller: None,
            through: Vec::new(),
        };
        let call = |shown: &str, looked_at: &Sender<()>| {
            let is_current = || looked_at.send(()).is_ok();
            latest(&shared, "viewer", shows(shown), &is_current)
        };
        let (old_looked_at, old) = channel();
        let (new_looked_at, new) = channel();
        std::thread::scope(|threads| {
            // Nothing can be kept for the pane while this is held.
            let held = calls.opening();
            let first = threads.spawn(|| call("old", &old_looked_at));
            old.recv_timeout(Duration::from_secs(5)).unwrap();
            let second = threads.spawn(|| call("new", &new_looked_at));
            let overtakes = new.recv_timeout(Duration::from_millis(200));
            drop(held);
            assert_eq!(first.join().unwrap(), Ok(()));
            assert_eq!(second.join().unwrap(), Ok(()));
            assert_eq!(overtakes, Err(RecvTimeoutError::Timeout), "the old call is not kept yet");
        });
        assert_eq!(calls.waiting_for("viewer"), Some(shows("new")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn made_by(operation: &str) -> (Caller, String) {
        let caller = Caller::Plugin { name: "files".into(), source: "user".into() };
        (caller, operation.to_string())
    }

    #[test]
    fn a_pane_made_on_another_machine_is_found_there_before_its_link_tells_of_it() {
        let calls = LatestCalls::default();
        let made = |pane, machine: Option<&str>, may_be_there| {
            calls.opens(pane, made_by(pane), machine.map(String::from));
            assert_eq!(calls.made_by(&made_by(pane).0, pane).as_deref(), Some(pane));
            calls.opened(pane, may_be_there, |_| {});
            assert_eq!(calls.made_by(&made_by(pane).0, pane), None);
            (calls.is_opening(pane), calls.made_on(pane))
        };
        assert_eq!(made("here", None, true), (false, None));
        assert_eq!(made("refused", Some("devenv"), false), (false, None));
        assert_eq!(made("new", Some("devenv"), true), (true, Some("devenv".into())));
        let call =
            Call { method: "show".into(), args: JsonMap::new(), caller: None, through: Vec::new() };
        assert_eq!(calls.keep_or_run("new", call, |_| Err(Reason::Invalid)), Err(Reason::Invalid));
    }

    #[test]
    fn a_dropped_call_is_logged_once_for_its_pane_method_and_reason() {
        let calls = LatestCalls::default();
        assert!(calls.is_news("viewer", "show", Reason::CallLoop));
        assert!(!calls.is_news("viewer", "show", Reason::CallLoop));
        assert!(calls.is_news("viewer", "show", Reason::Invalid));
        assert!(calls.is_news("list", "show", Reason::CallLoop));
    }

    #[test]
    fn only_a_method_that_says_it_did_nothing_may_run_again_under_its_operation() {
        let end = |end| ending_of(end, "a.1".into());
        assert!(end(CallEnd::Refused("no such row".into())).did_nothing());
        assert!(end(CallEnd::Unknown("stopped".into())).is_last());
        assert!(end(CallEnd::Done(Json::Null)).is_last());
    }
}
