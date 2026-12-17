use flexid::RandomError;

use super::*;
use crate::overlay::{
    Context, Draft, DraftAnchor, DraftBody, DraftButton, DraftCard, DraftChoice, DraftComposer,
    Features, Scope, validate,
};

/// Counts up, so each handle differs and every run mints the same ones.
#[derive(Default)]
struct Counter(u8);

impl RandomSource for Counter {
    fn fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), RandomError> {
        for byte in dest {
            self.0 = self.0.wrapping_add(1);
            *byte = self.0;
        }
        Ok(())
    }
}

fn spec(draft: &Draft) -> OverlaySpec {
    let limits = Limits::default();
    let context = Context { scope: Scope::Workstation, features: Features::all(), limits: &limits };
    validate("k", draft, &context).unwrap()
}

fn toast() -> OverlaySpec {
    spec(&Draft {
        window: Some("w1".into()),
        at: DraftAnchor {
            role: "window".into(),
            position: Some("top_right".into()),
            ..DraftAnchor::default()
        },
        card: Some(DraftCard {
            body: Some(DraftBody { text: Some("done".into()), markdown: None }),
            actions: vec![DraftButton { id: "open".into(), label: "Open".into() }],
            ..DraftCard::default()
        }),
        ttl_ms: Some(3000),
        ..Draft::default()
    })
}

fn ask() -> OverlaySpec {
    spec(&Draft {
        window: Some("w1".into()),
        at: DraftAnchor {
            role: "window".into(),
            position: Some("center".into()),
            ..DraftAnchor::default()
        },
        card: Some(DraftCard {
            title: Some("Cache".into()),
            choices: vec![
                DraftChoice { id: "keep".into(), label: "Keep".into(), recommended: true },
                DraftChoice { id: "clear".into(), label: "Clear".into(), recommended: false },
            ],
            composer: Some(DraftComposer::default()),
            ..DraftCard::default()
        }),
        ..Draft::default()
    })
}

fn plugin(epoch: u64) -> Owner {
    Owner { identity: Identity::Plugin { name: "tour".into(), source: "builtin".into() }, epoch }
}

struct Fixture {
    ledger: Ledger,
    limits: Limits,
    random: Counter,
    now_ms: u64,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture {
            ledger: Ledger::new(),
            limits: Limits::default(),
            random: Counter::default(),
            now_ms: 0,
        }
    }

    fn put(&mut self, owner: &Owner, key: &str, spec: OverlaySpec) -> Result<Accepted, Rejection> {
        self.now_ms += 100;
        self.ledger.put(owner, key, spec, self.now_ms, &self.limits, &mut self.random)
    }
}

#[test]
fn a_replacement_takes_a_new_generation_and_ends_the_old_one() {
    let mut f = Fixture::new();
    let first = f.put(&plugin(1), "build", toast()).unwrap();
    let second = f.put(&plugin(1), "build", toast()).unwrap();
    assert!(second.generation > first.generation);
    assert_ne!(first.handle, second.handle);
    assert_eq!(
        second.ended,
        [Ended {
            identity: plugin(1).identity,
            key: "build".into(),
            generation: first.generation,
            reason: EndReason::Replaced,
        }]
    );
    assert_eq!(f.ledger.generation(&plugin(1).identity, "build"), Some(second.generation));
    assert!(f.ledger.spec(first.generation).is_none());
}

#[test]
fn generations_are_never_reused_after_removal() {
    let mut f = Fixture::new();
    let first = f.put(&plugin(1), "a", toast()).unwrap().generation;
    f.ledger.remove(&plugin(1), "a").unwrap();
    let second = f.put(&plugin(1), "a", toast()).unwrap().generation;
    assert!(second > first);
}

#[test]
fn an_interactive_card_holds_its_key_until_it_ends_while_others_stay_replaceable() {
    let mut f = Fixture::new();
    let asked = f.put(&plugin(1), "cache", ask()).unwrap();
    let busy = f.put(&plugin(1), "cache", ask()).unwrap_err();
    assert_eq!(busy.code, RejectionCode::Busy);
    let busy = f.put(&plugin(1), "cache", toast()).unwrap_err();
    assert_eq!(busy.code, RejectionCode::Busy);
    f.put(&plugin(1), "build", toast()).unwrap();
    f.put(&plugin(1), "build", toast()).unwrap();
    assert_eq!(f.ledger.generation(&plugin(1).identity, "cache"), Some(asked.generation));

    let dismissed = f.ledger.dismiss(asked.generation).unwrap();
    assert_eq!(dismissed.signal, Signal::Dismissed);
    f.put(&plugin(1), "cache", ask()).unwrap();
}

#[test]
fn removal_always_wins_and_is_idempotent() {
    let mut f = Fixture::new();
    let asked = f.put(&plugin(1), "cache", ask()).unwrap();
    let ended = f.ledger.remove(&plugin(1), "cache").unwrap();
    assert_eq!((ended.generation, ended.reason), (asked.generation, EndReason::Removed));
    assert_eq!(ended.feedback().signal, Signal::Ended { reason: EndReason::Removed });
    assert!(f.ledger.remove(&plugin(1), "cache").is_none());
    assert!(f.ledger.remove(&plugin(1), "never").is_none());
    f.put(&plugin(1), "cache", toast()).unwrap();
}

#[test]
fn a_host_ending_a_generation_frees_its_key() {
    let mut f = Fixture::new();
    let asked = f.put(&plugin(1), "cache", ask()).unwrap();
    let ended = f.ledger.end(asked.generation, EndReason::NeedsWindow).unwrap();
    assert_eq!(ended.reason, EndReason::NeedsWindow);
    assert!(f.ledger.end(asked.generation, EndReason::TargetGone).is_none());
    f.put(&plugin(1), "cache", ask()).unwrap();
}

#[test]
fn keys_belong_to_their_publisher() {
    let mut f = Fixture::new();
    let other = Owner { identity: Identity::Connection { id: 4 }, epoch: 1 };
    let mine = f.put(&plugin(1), "build", toast()).unwrap();
    let theirs = f.put(&other, "build", toast()).unwrap();
    assert!(theirs.ended.is_empty());
    assert!(f.ledger.remove(&other, "build").is_some());
    assert_eq!(f.ledger.generation(&plugin(1).identity, "build"), Some(mine.generation));
}

#[test]
fn a_newer_epoch_retires_the_older_ones_overlays_and_the_older_cannot_publish() {
    let mut f = Fixture::new();
    let asked = f.put(&plugin(1), "cache", ask()).unwrap();
    let toast_1 = f.put(&plugin(1), "build", toast()).unwrap();
    let reloaded = f.put(&plugin(2), "cache", ask()).unwrap();
    let mut retired: Vec<_> = reloaded.ended.iter().map(|e| (e.generation, e.reason)).collect();
    retired.sort_unstable_by_key(|(generation, _)| *generation);
    assert_eq!(
        retired,
        [(asked.generation, EndReason::Removed), (toast_1.generation, EndReason::Removed)]
    );
    let stale = f.put(&plugin(1), "build", toast()).unwrap_err();
    assert_eq!(stale.code, RejectionCode::Stale);
    assert!(f.ledger.remove(&plugin(1), "cache").is_none());
    assert!(f.ledger.remove(&plugin(2), "cache").is_some());
}

#[test]
fn retiring_a_publisher_ends_everything_it_held() {
    let mut f = Fixture::new();
    f.put(&plugin(1), "a", toast()).unwrap();
    f.put(&plugin(1), "b", ask()).unwrap();
    let ended = f.ledger.retire(&plugin(1).identity);
    assert_eq!(ended.len(), 2);
    assert!(ended.iter().all(|e| e.reason == EndReason::Removed));
    assert!(f.ledger.retire(&plugin(1).identity).is_empty());
}

#[test]
fn a_publisher_holds_a_bounded_number_of_overlays_but_may_replace_at_the_limit() {
    let mut f = Fixture::new();
    f.limits.max_overlays_per_publisher = 2;
    f.put(&plugin(1), "a", toast()).unwrap();
    f.put(&plugin(1), "b", toast()).unwrap();
    assert_eq!(f.put(&plugin(1), "c", toast()).unwrap_err().code, RejectionCode::Limit);
    f.put(&plugin(1), "b", toast()).unwrap();
}

#[test]
fn publications_are_rate_limited_per_second_and_removal_is_not() {
    let mut f = Fixture::new();
    f.limits.max_updates_per_second = 3;
    let now = 10_000;
    let put = |f: &mut Fixture, at| {
        f.ledger.put(&plugin(1), "hud", toast(), at, &f.limits, &mut f.random)
    };
    for offset in 0..3 {
        put(&mut f, now + offset).unwrap();
    }
    assert_eq!(put(&mut f, now + 999).unwrap_err().code, RejectionCode::Limit);
    assert!(f.ledger.remove(&plugin(1), "hud").is_some());
    put(&mut f, now + 1000).unwrap();
}

#[test]
fn a_refusal_leaves_the_previous_version_in_place() {
    let mut f = Fixture::new();
    f.limits.max_updates_per_second = 1;
    let first = f.put(&plugin(1), "hud", toast()).unwrap();
    let refused = f.ledger.put(&plugin(1), "hud", ask(), f.now_ms, &f.limits, &mut f.random);
    assert!(refused.is_err());
    assert_eq!(f.ledger.generation(&plugin(1).identity, "hud"), Some(first.generation));
    assert_eq!(f.ledger.spec(first.generation), Some(&toast()));
}

#[test]
fn a_toast_expires_from_acceptance() {
    let mut f = Fixture::new();
    let accepted = f.put(&plugin(1), "build", toast()).unwrap();
    let accepted_at = f.now_ms;
    f.put(&plugin(1), "asked", ask()).unwrap();
    assert!(f.ledger.expire(accepted_at + 2999).is_empty());
    let expired = f.ledger.expire(accepted_at + 3000);
    assert_eq!(expired.len(), 1);
    assert_eq!(
        (expired[0].generation, expired[0].reason),
        (accepted.generation, EndReason::Expired)
    );
}

#[test]
fn a_person_presses_only_the_cards_own_buttons() {
    let mut f = Fixture::new();
    let accepted = f.put(&plugin(1), "build", toast()).unwrap();
    let pressed = f.ledger.press(accepted.generation, "open").unwrap();
    assert_eq!(pressed.signal, Signal::Button { button: "open".into(), origin: Origin::Window });
    f.ledger.press(accepted.generation, "open").unwrap();
    assert_eq!(
        f.ledger.press(accepted.generation, "nope").unwrap_err().code,
        RejectionCode::Invalid
    );
    assert_eq!(f.ledger.press(999, "open").unwrap_err().code, RejectionCode::Stale);
}

#[test]
fn a_script_responds_with_the_handle_once_per_response_id() {
    let mut f = Fixture::new();
    let accepted = f.put(&plugin(1), "build", toast()).unwrap();
    let handle = accepted.handle.as_str().to_string();
    let first = f.ledger.respond(&handle, accepted.generation, "open", "r1").unwrap();
    assert_eq!(
        first,
        Responded::Delivered(Feedback {
            key: "build".into(),
            generation: accepted.generation,
            signal: Signal::Button { button: "open".into(), origin: Origin::Script },
        })
    );
    assert_eq!(
        f.ledger.respond(&handle, accepted.generation, "open", "r1").unwrap(),
        Responded::AlreadySo
    );
    assert!(matches!(
        f.ledger.respond(&handle, accepted.generation, "open", "r2").unwrap(),
        Responded::Delivered(_)
    ));
    let missing = f.ledger.respond(&handle, accepted.generation, "close", "r3").unwrap_err();
    assert_eq!(missing.code, RejectionCode::Invalid);
}

#[test]
fn a_wrong_handle_and_a_dead_generation_are_refused_alike() {
    let mut f = Fixture::new();
    let accepted = f.put(&plugin(1), "build", toast()).unwrap();
    let wrong = f.ledger.respond("00", accepted.generation, "open", "r").unwrap_err();
    let handle = accepted.handle.as_str().to_string();
    f.ledger.remove(&plugin(1), "build");
    let dead = f.ledger.respond(&handle, accepted.generation, "open", "r").unwrap_err();
    assert_eq!(wrong, dead);
    assert_eq!(wrong.code, RejectionCode::Stale);
}

#[test]
fn a_handle_is_long_hex_and_never_printed() {
    let mut f = Fixture::new();
    let accepted = f.put(&plugin(1), "build", toast()).unwrap();
    assert_eq!(accepted.handle.as_str().len(), 32);
    assert!(accepted.handle.as_str().chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(format!("{:?}", accepted.handle), "Handle(..)");
}

fn submission(id: &str, choice: Option<&str>, text: Option<&str>) -> Submission {
    Submission { id: id.into(), choice: choice.map(Into::into), text: text.map(Into::into) }
}

#[test]
fn a_submission_carries_an_offered_choice_a_nonblank_note_or_both() {
    let mut f = Fixture::new();
    let generation = f.put(&plugin(1), "cache", ask()).unwrap().generation;
    let both =
        f.ledger.submit(generation, submission("s1", Some("keep"), Some("for now"))).unwrap();
    assert_eq!(
        both.signal,
        Signal::Submitted {
            submission: "s1".into(),
            choice: Some("keep".into()),
            text: Some("for now".into())
        }
    );
    f.ledger.submit(generation, submission("s2", Some("clear"), None)).unwrap();
    f.ledger.submit(generation, submission("s3", None, Some("just a note"))).unwrap();
    for (bad, says) in [
        (submission("s4", Some("maybe"), None), "no such choice"),
        (submission("s5", None, Some("   ")), "a choice, a nonblank note, or both"),
        (submission("", Some("keep"), None), "needs an id"),
    ] {
        let refused = f.ledger.submit(generation, bad).unwrap_err();
        assert!(refused.reason.contains(says), "{refused}");
    }
}

#[test]
fn a_retry_reuses_its_id_but_edited_content_needs_a_new_one() {
    let mut f = Fixture::new();
    let generation = f.put(&plugin(1), "cache", ask()).unwrap().generation;
    let sent = f.ledger.submit(generation, submission("s1", Some("keep"), None)).unwrap();
    let retried = f.ledger.submit(generation, submission("s1", Some("keep"), None)).unwrap();
    assert_eq!(sent, retried);
    let edited = f.ledger.submit(generation, submission("s1", Some("clear"), None)).unwrap_err();
    assert!(edited.reason.contains("takes a new id"), "{edited}");
}

#[test]
fn a_submission_reaches_only_a_live_interactive_generation() {
    let mut f = Fixture::new();
    let passive = f.put(&plugin(1), "build", toast()).unwrap().generation;
    let refused = f.ledger.submit(passive, submission("s1", None, Some("hi"))).unwrap_err();
    assert!(refused.reason.contains("takes no answer"), "{refused}");
    let asked = f.put(&plugin(1), "cache", ask()).unwrap().generation;
    f.ledger.remove(&plugin(1), "cache");
    let stale = f.ledger.submit(asked, submission("s1", Some("keep"), None)).unwrap_err();
    assert_eq!(stale.code, RejectionCode::Stale);
}

#[test]
fn a_note_needs_a_composer() {
    let mut f = Fixture::new();
    let mut choices_only = ask();
    choices_only.card.as_mut().unwrap().composer = None;
    let generation = f.put(&plugin(1), "pick", choices_only).unwrap().generation;
    let refused =
        f.ledger.submit(generation, submission("s1", Some("keep"), Some("x"))).unwrap_err();
    assert!(refused.reason.contains("no composer"), "{refused}");
    f.ledger.submit(generation, submission("s2", Some("keep"), None)).unwrap();
}
