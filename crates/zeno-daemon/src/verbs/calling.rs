//! The verb `call`: a method of a pane's type, run by the code that runs in the pane. It ends when
//! that code says so, or is stopped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::Value as Json;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_lua::command::read_params;
use zeno_lua::declaration::{Method, check_message};
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::Verbs;
use super::carry::Carried;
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
pub(crate) fn latest(shared: &Shared, pane: &str, call: Call) -> Result<(), Reason> {
    let verbs = shared.plugins.verbs();
    verbs.latest.keep_or_run(pane, call, |call| latest_in(shared, pane, call))
}

/// What the daemon keeps of the calls that [`latest`] is asked for.
#[derive(Debug, Default)]
pub(super) struct LatestCalls {
    /// Panes that have an id and are not made yet, each with the newest call that waits for it.
    opening: Mutex<BTreeMap<String, Option<Call>>>,
    /// The panes, methods and reasons that a dropped call was logged for.
    logged: Mutex<BTreeSet<(String, String, Reason)>>,
}

/// How many dropped calls are remembered as logged. Past that they are forgotten, and may be logged
/// once more.
const LOGGED_AT_MOST: usize = 1000;

impl LatestCalls {
    fn opening(&self) -> MutexGuard<'_, BTreeMap<String, Option<Call>>> {
        poison::lock(&self.opening, "daemon.verbs.opening")
    }

    /// Keeps the newest call for `pane` until [`LatestCalls::opened`]. Said before anybody hears of
    /// the pane's id.
    #[cfg_attr(not(test), expect(dead_code, reason = "no type opens a pane yet"))]
    fn opens(&self, pane: &str) {
        self.opening().insert(pane.to_string(), None);
    }

    /// The pane is there, or could not be made, and `run` gets the call that waited for it.
    #[cfg_attr(not(test), expect(dead_code, reason = "no type opens a pane yet"))]
    fn opened(&self, pane: &str, mut run: impl FnMut(Call)) {
        // A call that comes while one runs is kept, so it never runs before an older one. No lock
        // is held while one runs.
        while let Some(call) = self.waiting_for(pane) {
            run(call);
        }
    }

    /// The call that waits for the pane. Once there is none, the pane is no longer opening.
    fn waiting_for(&self, pane: &str) -> Option<Call> {
        let mut opening = self.opening();
        let call = opening.get_mut(pane)?.take();
        if call.is_none() {
            opening.remove(pane);
        }
        call
    }

    fn keep_or_run(
        &self,
        pane: &str,
        call: Call,
        run: impl FnOnce(Call) -> Result<(), Reason>,
    ) -> Result<(), Reason> {
        if let Some(waiting) = self.opening().get_mut(pane) {
            *waiting = Some(call);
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

fn latest_in(shared: &Shared, pane: &str, call: Call) -> Result<(), Reason> {
    if shared.lock().runs(pane) {
        return latest_here(shared, pane, &call);
    }
    let reaching = shared.api.linked.holding(pane).ok_or(Reason::NoPane)?;
    super::far::send_latest(shared, &reaching.peer.name, pane, call)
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
    if shared.plugins.verbs().latest.is_news(pane, &call.method, reason) {
        log::warn(
            "verb.latest_call_dropped",
            fields! {
                "pane" => pane,
                "method" => &call.method,
                "reason" => reason.as_str(),
                "why" => why,
                "impact" => "the pane does not follow the one that called it. This is said once for \
                             the pane, the method and the reason",
                "check" => "the plugin that calls `zeno.pane.call_latest`",
            },
        );
    }
    Err(reason)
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
        if arg.required { word } else { format!("[{word}]") }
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
    use super::*;
    use crate::pane_view::JsonMap;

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
        calls.opens("viewer");
        for line in 1..=3 {
            let kept = calls.keep_or_run("viewer", shows(line), |_| panic!("it is not there yet"));
            assert_eq!(kept, Ok(()));
        }
        calls.opened("viewer", |call| {
            if ran.is_empty() {
                let newer = calls.keep_or_run("viewer", shows(4), |_| panic!("an older one runs"));
                assert_eq!(newer, Ok(()));
            }
            ran.push(call);
        });
        calls.opened("viewer", |call| ran.push(call));
        let run = calls.keep_or_run("viewer", shows(5), |call| {
            ran.push(call);
            Err(Reason::NoPane)
        });
        assert_eq!(run, Err(Reason::NoPane));
        assert_eq!(ran, [shows(3), shows(4), shows(5)]);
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
