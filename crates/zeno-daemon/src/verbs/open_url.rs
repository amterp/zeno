//! A URL a program asks to have opened in the person's browser, which only an attached app can do.

use zeno_daemon_proto as proto;
use zeno_verbs::Reason;

use crate::core_actions::{CORE_ACTION_WAIT, Handed, Heard};
use crate::session::Shared;

/// Has the attached app open `url` for `asker`, a plugin or an API client, and waits for it to
/// say it has. No refusal repeats the URL, which can carry a token.
pub(crate) fn open(shared: &Shared, url: &str, asker: &str) -> Result<(), (Reason, String)> {
    if !shared.lock().open_urls_allowed() {
        return Err((Reason::Policy, "open_urls is set to deny in config.toml".to_string()));
    }
    let valid = zeno_core::open_url::validate_for(zeno_core::open_url::Opener::Unnamed, url)
        .map_err(|why| (Reason::Invalid, why))?;
    let request = proto::OpenUrl { asked: 0, url: valid.url, asker: asker.to_string() };
    let handed = shared.lock().hand_open_url(request)?;
    answered(handed, "opening the URL")
}

/// What the app said came of an ask that changes something, so that silence leaves it unknown
/// whether it happened.
pub(super) fn answered(handed: Handed, doing: &str) -> Result<(), (Reason, String)> {
    use proto::window_answered::Refusal;

    match handed.wait() {
        Heard::Window(answered) if answered.done => Ok(()),
        Heard::Window(answered) => {
            let reason = match answered.refusal() {
                Refusal::Unspecified => Reason::Cannot,
                Refusal::Invalid => Reason::Invalid,
                Refusal::Policy => Reason::Policy,
                Refusal::NeedsWindow => Reason::NeedsWindow,
                Refusal::RateLimited => Reason::RateLimited,
            };
            Err((reason, answered.reason))
        }
        Heard::Ran(_)
        | Heard::Screenshot(_)
        | Heard::WindowScreenshot(_)
        | Heard::Scrolled(_)
        | Heard::RunnerLeft => Err((
            Reason::NoAnswer,
            format!(
                "the Zeno window {doing} closed its connection before saying what it did, so it \
                 may have happened"
            ),
        )),
        Heard::TimedOut => Err((
            Reason::NoAnswer,
            format!(
                "the Zeno window {doing} did not answer within {} ms, so it may have happened",
                CORE_ACTION_WAIT.as_millis()
            ),
        )),
    }
}
