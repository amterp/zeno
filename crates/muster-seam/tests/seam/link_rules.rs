use std::fs;
use std::sync::Mutex;

use muster::proto::{
    Event, ExpandLinkPreview, ReadAppearance, ReloadConfig, Request, Response, Startup,
    TerminalLinkRules, event, request::Payload, response,
};
use muster::testing::{assert_ok, fresh_session};
use muster_harness::{Daemon, until};
use prost::Message;

fn answer(payload: Payload) -> Response {
    Response::decode(muster::dispatch(&Request::new(payload).encode_to_vec()).as_slice()).unwrap()
}

static LINK_RULES: Mutex<Option<TerminalLinkRules>> = Mutex::new(None);

extern "C" fn note_links(bytes: *const u8, len_bytes: usize) {
    // SAFETY: the core lends this buffer until the callback returns.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len_bytes) };
    if let Ok(Event { payload: Some(event::Payload::AppearanceChanged(change)), .. }) =
        Event::decode(bytes)
        && let Some(rules) = change.appearance.and_then(|appearance| appearance.link_rules)
    {
        *LINK_RULES.lock().unwrap() = Some(rules);
    }
}

struct LinkEvents;

impl Drop for LinkEvents {
    fn drop(&mut self) {
        muster::ffi::muster_set_event_callback(None);
    }
}

#[test]
fn workstation_rules_join_config_rules_and_a_refused_plugin_edit_is_reported() {
    let _turn = fresh_session();
    *LINK_RULES.lock().unwrap() = None;
    muster::ffi::muster_set_event_callback(Some(note_links));
    let _events = LinkEvents;
    let daemon = Daemon::start_built();
    let config =
        daemon.muster_config_with("[[links]]\npattern = 'TOML'\nurl = 'https://docs.example/$0'\n");
    let init = daemon.root().join("init.lua");
    let rule = |id, priority| {
        format!(
            "muster.link_rule {{ id = '{id}', pattern = '{id}', priority = {priority}, \
             url = 'https://docs.example/$0' }}\n"
        )
    };
    fs::write(&init, format!("{}{}", rule("later", 100), rule("earlier", 10))).unwrap();
    assert_ok(&answer(Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    let read = || match answer(Payload::ReadAppearance(ReadAppearance {})).payload {
        Some(response::Payload::Appearance(appearance)) => appearance.link_rules.unwrap(),
        other => panic!("expected appearance, got {other:?}"),
    };
    until(
        "the two workstation rules to reach the app after the config rule",
        || read().rules.iter().map(|rule| rule.pattern.as_str()).eq(["TOML", "earlier", "later"]),
        || format!("{} rules reached the app", read().rules.len()),
    );
    fs::write(&init, rule("earlier", 10).replace("docs.example", "$1")).unwrap();
    assert_ok(&answer(Payload::ReloadConfig(ReloadConfig {})));
    until(
        "the replacement's refusal to reach the shell",
        || {
            read().failures.iter().any(|failure| {
                failure.plugin == "user" && failure.detail.contains("link rule `earlier`")
            })
        },
        || "the app had no refusal for the user link rule".into(),
    );
    fs::write(&init, "-- no link rules").unwrap();
    assert_ok(&answer(Payload::ReloadConfig(ReloadConfig {})));
    until(
        "removing a declaration to clear its failure",
        || {
            LINK_RULES
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|current| current.failures.is_empty() && current.rules.len() == 1)
        },
        || "the app still had plugin rules or failures".into(),
    );
}

#[test]
fn hover_expansion_preserves_raw_bytes_without_a_daemon() {
    let _turn = fresh_session();
    let preview = answer(Payload::ExpandLinkPreview(ExpandLinkPreview {
        template: "https://docs.example/$1".into(),
        url: true,
        text: Vec::new(),
        captures: vec![muster::proto::expand_link_preview::Capture {
            value: Some(vec![0xff, b'/', b' ']),
        }],
    }));
    assert!(matches!(preview.payload, Some(response::Payload::TerminalLinkPreview(preview))
        if preview.text.as_deref() == Some("https://docs.example/%FF%2F%20")));
}
