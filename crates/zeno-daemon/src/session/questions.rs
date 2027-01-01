//! What the code of the panes' types asks the person (`docs/pane-types.md`, section 4.3).
//!
//! Only an app knows which window shows a pane, so a question is offered to one attached app at a
//! time until one says it will show it. That app alone may answer. The daemon ends a question
//! itself when the pane closes, its type stops or restarts, or its panes are handed over, so that
//! code which forgets a question leaves none on the screen.

use prost::Message as _;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::plugin_prompt::PluginReply;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::control_message::Message;
use zeno_daemon_proto::session_request;
use zeno_lua::host::{PaneAnswer, PaneAnswered};
use zeno_lua::prompt::Prompt;

use super::events::live_record;
use super::{Payload, Reply, Service, Session};
use crate::control::Outbox;
use crate::{clock, plugins, settle};

/// Every question that waits for an app or for the person, the oldest first.
#[derive(Debug, Default)]
pub(super) struct PaneQuestions {
    open: Vec<Question>,
}

struct Question {
    pane: String,
    prompt: proto::PluginPrompt,
    /// The app that was sent it last.
    app: Outbox,
    /// When that app said that it shows the pane.
    shown_since_ms: Option<u64>,
    /// The connections of the apps that do not.
    tried: Vec<u64>,
    answered: PaneAnswered,
}

impl std::fmt::Debug for Question {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Question")
            .field("pane", &self.pane)
            .field("id", &self.prompt.id)
            .field("app", &self.app.id)
            .field("shown_since_ms", &self.shown_since_ms)
            .field("tried", &self.tried)
            .finish_non_exhaustive()
    }
}

impl PaneQuestions {
    /// Offers a question to the first of `apps` that takes it, and ends it when none does.
    fn ask(
        &mut self,
        pane: &str,
        prompt: proto::PluginPrompt,
        apps: &[Outbox],
        answered: PaneAnswered,
    ) {
        self.offer(pane.to_string(), prompt, Vec::new(), apps, answered);
    }

    fn offer(
        &mut self,
        pane: String,
        prompt: proto::PluginPrompt,
        mut tried: Vec<u64>,
        apps: &[Outbox],
        answered: PaneAnswered,
    ) {
        let question = proto::PaneQuestion { pane: pane.clone(), prompt: Some(prompt.clone()) };
        let question = Message::PaneQuestion(question);
        for app in apps {
            if tried.contains(&app.id) {
                continue;
            }
            if send(app, question.clone()) {
                let app = app.clone();
                let shown_since_ms = None;
                self.open.push(Question { pane, prompt, app, shown_since_ms, tried, answered });
                return;
            }
            tried.push(app.id);
        }
        tell(answered, PaneAnswer::NoWindow);
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.open.iter().position(|question| question.prompt.id == id)
    }

    /// Takes what `connection` says of question `id`: the next of `apps` is asked when it does
    /// not show the pane.
    fn taken(
        &mut self,
        connection: u64,
        id: u64,
        is_shown: bool,
        apps: &[Outbox],
    ) -> Result<(), String> {
        let Some(index) = self.position(id) else { return Ok(()) };
        if self.open[index].app.id != connection {
            return Err(format!("question {id} was not sent to this connection"));
        }
        if is_shown {
            self.open[index].shown_since_ms.get_or_insert_with(clock::now_ms);
            return Ok(());
        }
        self.offer_to_the_next(index, apps);
        Ok(())
    }

    fn offer_to_the_next(&mut self, index: usize, apps: &[Outbox]) {
        let Question { pane, prompt, app, mut tried, answered, .. } = self.open.remove(index);
        tried.push(app.id);
        self.offer(pane, prompt, tried, apps, answered);
    }

    /// Ends question `id` with what the person said, if it is one of these.
    fn answer(
        &mut self,
        connection: u64,
        id: u64,
        said: Option<PluginReply>,
    ) -> Option<Result<(), String>> {
        let index = self.position(id)?;
        if self.open[index].app.id != connection {
            return Some(Err(format!("question {id} was not sent to this connection")));
        }
        let question = self.open.remove(index);
        tell(question.answered, said.map_or(PaneAnswer::Nothing, PaneAnswer::Given));
        Some(Ok(()))
    }

    /// Ends what `connection`, which has closed, was showing, and offers the rest to `apps`.
    fn app_left(&mut self, connection: u64, apps: &[Outbox]) {
        while let Some(index) = self.open.iter().position(|open| open.app.id == connection) {
            if self.open[index].shown_since_ms.is_some() {
                tell(self.open.remove(index).answered, PaneAnswer::Nothing);
            } else {
                self.offer_to_the_next(index, apps);
            }
        }
    }

    /// Takes back the questions `gone` picks, whose code no longer waits for an answer.
    fn withdraw(&mut self, gone: impl Fn(&Question) -> bool) {
        for question in self.open.extract_if(.., |question| gone(question)) {
            let id = question.prompt.id;
            send(
                &question.app,
                Message::PaneQuestionWithdrawn(proto::PaneQuestionWithdrawn { id }),
            );
        }
    }

    /// The title of the oldest question of `pane` that a window has, and since when.
    fn asked_of(&self, pane: &str) -> Option<(&str, u64)> {
        self.open
            .iter()
            .filter(|question| question.pane == pane)
            .find_map(|question| Some((question.prompt.title.as_str(), question.shown_since_ms?)))
    }
}

fn send(app: &Outbox, message: Message) -> bool {
    app.push(proto::ControlMessage { message: Some(message) }.encode_to_vec().into())
}

/// Gives the code its answer on a thread of its own, since whoever ends a question holds the
/// session's lock.
fn tell(answered: PaneAnswered, answer: PaneAnswer) {
    let task = settle::task();
    let spawned = std::thread::Builder::new().name("pane question".to_string()).spawn(move || {
        task.here();
        answered(answer);
    });
    if let Err(error) = spawned {
        log::error(
            "daemon.pane_question.answer_lost",
            fields! {
                "error" => error.to_string(),
                "impact" => "the code of the pane's type goes on waiting for the person's answer",
                "check" => "whether this machine is out of threads or memory, then restart the \
                            pane's type",
            },
        );
    }
}

impl Session {
    /// Asks the person at the window that shows `pane`. `answered` is told how it ended, unless
    /// it is withdrawn. False when nobody is asked, since the code that asks is not the pane's any
    /// more: `is_current` says so, under the lock that code is started and stopped with.
    pub(crate) fn ask_in_pane(
        &mut self,
        pane: &str,
        prompt: Prompt,
        answered: PaneAnswered,
        is_current: impl FnOnce() -> bool,
    ) -> bool {
        if self.pane_index(pane).is_none() || self.views_stopped || !is_current() {
            return false;
        }
        let prompt = plugins::actions::prompt(prompt);
        let apps = self.question_apps();
        self.questions.ask(pane, prompt, &apps, answered);
        true
    }

    fn question_apps(&self) -> Vec<Outbox> {
        self.core_action_runners(proto::version::PANE_QUESTIONS).cloned().collect()
    }

    pub(crate) fn withdraw_question(&mut self, id: u64) {
        self.withdraw_questions(|question| question.prompt.id == id);
    }

    /// Takes back what the code of `pane` asked, which has stopped.
    pub(super) fn withdraw_questions_of(&mut self, pane: &str) {
        self.withdraw_questions(|question| question.pane == pane);
    }

    pub(super) fn withdraw_every_question(&mut self) {
        self.withdraw_questions(|_| true);
    }

    fn withdraw_questions(&mut self, gone: impl Fn(&Question) -> bool) {
        self.questions.withdraw(gone);
        self.show_what_panes_ask();
    }

    pub(super) fn question_taken(
        &mut self,
        connection: u64,
        taken: &proto::PaneQuestionTaken,
    ) -> Reply {
        let apps = self.question_apps();
        let told = self.questions.taken(connection, taken.id, taken.shown, &apps);
        self.show_what_panes_ask();
        Reply::ended(told)
    }

    /// Takes the person's answer when `asked` is one to a pane's question.
    pub(super) fn question_answered(&mut self, connection: u64, asked: &Service) -> Option<Reply> {
        let Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::AnswerPluginPrompt(answer)),
        }) = asked
        else {
            return None;
        };
        let said = plugins::actions::reply(answer);
        let told = self.questions.answer(connection, answer.id, said)?;
        self.show_what_panes_ask();
        Some(match told {
            Ok(()) => Reply {
                detail: Some(Box::new(proto::answer::Detail::PluginActionOutcome(
                    proto::PluginActionOutcome::default(),
                ))),
                ..Reply::done()
            },
            Err(why) => Reply::refused(why),
        })
    }

    pub(super) fn question_app_left(&mut self, connection: u64) {
        let apps = self.question_apps();
        self.questions.app_left(connection, &apps);
        self.show_what_panes_ask();
    }

    /// Says in each pane's record what its type asks the person now.
    fn show_what_panes_ask(&mut self) {
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            let asked = self.questions.asked_of(&pane.record.pane);
            let asks = asked.map(|(title, since_ms)| proto::PaneAsks {
                r#type: pane.record.r#type.as_ref().map_or_else(String::new, |of| of.name.clone()),
                title: title.to_string(),
                since_ms,
            });
            if pane.record.asks != asks {
                pane.record.asks = asks;
                changed.push(live_record(pane));
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }
}
