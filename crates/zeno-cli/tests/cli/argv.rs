//! What a command line means, pinned as data rather than as assertions.
//!
//! Cases live in `corpus/conformance/cli.json`. This is the one part of the CLI that is worth
//! defining language-neutrally: the vocabulary outlives this implementation the way the rest of the
//! corpus does, and a `zeno` rewritten in anything else has to turn the same words into the same
//! requests.
//!
//! Three shapes of answer, because a command line has three outcomes. It becomes a request; or it
//! parses and still cannot be carried out, which is a refusal this crate worded; or clap could not
//! read it at all, and then the case pins the *kind* rather than the wording - the text belongs to
//! clap and would change under a version bump, while "an unknown flag is refused rather than
//! swallowed" is the contract.

use std::collections::BTreeMap;
use std::path::Path;

use conformance::{CaseError, Conformance, fields};
use serde_json::{Value, json};
use zeno_cli::args::{self, Asking, TextSource};
use zeno_cli::harness::Refreshing;
use zeno_cli::pane_type::Task;
use zeno_proto::{Request, request};

#[test]
fn cli_conformance() {
    let corpus = Conformance::load("cli.json");

    let ran = corpus.run(|given| {
        let argv: Vec<String> = given
            .get("argv")
            .and_then(Value::as_array)
            .ok_or_else(|| CaseError::new("`argv` is missing: there is no command line to read"))?
            .iter()
            .map(|word| word.as_str().unwrap_or_default().to_string())
            .collect();
        let environment = environment(given);
        let here = given.get("cwd").and_then(Value::as_str).map(Path::new);

        Ok(match args::parse(&argv, &environment, here) {
            Err(args::Failure::Usage(error)) => json!({ "usage": format!("{:?}", error.kind()) }),
            Err(args::Failure::Refused(refusal)) => json!({ "refused": refusal }),
            Ok(invocation) => fields([
                (
                    "request",
                    match &invocation.asking {
                        Asking::Send(request)
                        | Asking::Reload { request, .. }
                        | Asking::CanvasFrom { request, .. }
                        | Asking::ReadCanvas { request, .. }
                        | Asking::ScreenshotCanvas { request, .. }
                        | Asking::ScreenshotWindow { request, .. }
                        | Asking::Capture { request, .. }
                        | Asking::Detect { request: Some(request), .. }
                        | Asking::Watch { request, .. }
                        | Asking::WatchLayout { watch: request, .. } => Some(described(request)),
                        Asking::SendFrom { request, from } => match filled(request, from, given) {
                            Ok(request) => Some(described(&request)),
                            Err(refusal) => return Ok(json!({ "refused": refusal })),
                        },
                        _ => None,
                    },
                ),
                (
                    "writes_to",
                    match &invocation.asking {
                        Asking::ReadCanvas { output, .. } | Asking::Capture { output, .. } => {
                            output.as_ref().map(|path| json!(path))
                        }
                        Asking::ScreenshotCanvas { out, .. }
                        | Asking::ScreenshotWindow { out, .. } => Some(json!(out)),
                        _ => None,
                    },
                ),
                // What a layout being drawn again reads each time its watch says the layout may
                // have moved.
                (
                    "rereads",
                    match &invocation.asking {
                        Asking::WatchLayout { read, .. } => Some(described(read)),
                        _ => None,
                    },
                ),
                // The window a request names, which is not in its payload: `--window`.
                (
                    "window",
                    match &invocation.asking {
                        Asking::Send(request)
                        | Asking::Reload { request, .. }
                        | Asking::CanvasFrom { request, .. }
                        | Asking::ReadCanvas { request, .. }
                        | Asking::ScreenshotCanvas { request, .. }
                        | Asking::ScreenshotWindow { request, .. }
                        | Asking::Capture { request, .. }
                        | Asking::Detect { request: Some(request), .. }
                        | Asking::Watch { request, .. }
                        | Asking::WatchLayout { watch: request, .. }
                        | Asking::SendFrom { request, .. } => {
                            (!request.window.is_empty()).then(|| json!(request.window))
                        }
                        _ => None,
                    },
                ),
                ("reads_from", reads_from(&invocation.asking)),
                ("answers_here", answers_here(&invocation.asking)),
                // How long a wait holds out, which is the caller's patience rather than anything
                // the window is told - so it is not in the request.
                (
                    "gives_up_after",
                    match &invocation.asking {
                        Asking::Watch { timeout: Some(timeout), .. } => {
                            Some(json!(timeout.as_secs()))
                        }
                        _ => None,
                    },
                ),
                ("json", invocation.json.then_some(json!(true))),
                ("socket", invocation.socket.map(|path| json!(path))),
            ]),
        })
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

/// A completion script comes out of the same definition `--help` does, so it cannot describe a
/// command that is not there.
///
/// Native rather than a corpus case: what a shell needs is that shell's business, and pinning a
/// generated zsh function would be pinning clap_complete rather than anything Zeno decides.
#[test]
fn a_shell_can_be_told_how_to_complete_this() {
    let invocation =
        args::parse(&["completions".to_string(), "zsh".to_string()], &BTreeMap::new(), None)
            .expect("zsh is a shell clap_complete knows");
    let Asking::Print(script) = invocation.asking else {
        panic!("a completion script is printed, not asked of a window - nothing about it needs one")
    };
    for expected in ["#compdef zeno", "--socket", "pane", "window"] {
        assert!(
            script.contains(expected),
            "the zsh completion says nothing about {expected:?}, so a shell loading it would \
             complete less than zeno takes. Script:\n{script}"
        );
    }
}

/// Bytes that are not UTF-8 are refused rather than typed.
///
/// Native rather than a corpus case, because a JSON string cannot hold them.
#[test]
fn text_that_is_not_text_is_refused() {
    let refused = args::text_of(vec![b'o', b'k', 0xff], &TextSource::Stdin)
        .expect_err("0xff cannot begin a UTF-8 character");
    assert!(
        refused.contains("stdin") && refused.contains("nothing was sent"),
        "the refusal should say where the bytes came from and that nothing went out: {refused}"
    );
}

/// An empty pane is refused naming the flag it was given to, and saying why.
///
/// Native rather than a corpus case, because the corpus pins only the kind of a usage error and
/// the flag is the part a script author needs to find the unset variable.
#[test]
fn an_empty_pane_is_refused_naming_its_flag() {
    let argv: Vec<String> = ["pane", "send", "--pane", "", "hello"].map(String::from).to_vec();
    let Err(args::Failure::Usage(error)) = args::parse(&argv, &BTreeMap::new(), None) else {
        panic!("an empty --pane was not refused by the command line");
    };
    let said = error.to_string();
    assert!(
        said.contains("--pane") && said.contains("never set"),
        "the refusal should name --pane and say an empty value is usually an unset variable: \
         {said}"
    );
}

/// A send's request with its text filled in from the case's `input`, the way `run` fills it.
///
/// A case with no `input` reads as an empty file, so a case about where the text comes from
/// does not also have to say what it was.
fn filled(request: &Request, from: &TextSource, given: &Value) -> Result<Request, String> {
    let input = given.get("input").and_then(Value::as_str).unwrap_or_default();
    let text = args::text_of(input.as_bytes().to_vec(), from)?;
    let mut request = request.clone();
    match request.payload.as_mut() {
        Some(request::Payload::SendToPane(send)) => send.text = text,
        Some(request::Payload::SplitPane(split)) => split.prompt = text,
        _ => {}
    }
    Ok(request)
}

/// The directory a case was typed in, for the one field whose meaning depends on it.
///
/// Beside `env` rather than in it: a working directory is a fact about the process rather than
/// something somebody exported, and a case that leaves it out is a command run somewhere its
/// own shell could not name.
fn environment(given: &Value) -> BTreeMap<String, String> {
    given
        .get("env")
        .and_then(Value::as_object)
        .map(|raw| {
            raw.iter()
                .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// The request a command line became, carrying only what it actually said.
///
/// Fields left at their protobuf default are dropped rather than written out as zero, so a case
/// reads as the intention it pins - a `pane new` that named no directory has no `cwd` line, and one
/// that did is a line somebody has to have meant. `side` and `name` are always here: the first
/// because every split has one and the default is the point, and the second because an empty name
/// is what takes a name away, which absence would hide.
fn described(request: &Request) -> Value {
    let Some(payload) = request.payload.as_ref() else {
        return json!("a request with no payload, which nothing here can build");
    };
    described_tab(payload)
        .or_else(|| described_conversation(payload))
        .or_else(|| described_canvas(payload))
        .unwrap_or_else(|| described_pane_or_window(payload))
}

/// The arms about a tab, which is the one subject with a vocabulary of its own.
///
/// Split out for length rather than for meaning, and split here because this is where a real
/// line falls: these requests all name a tab.
fn described_tab(payload: &request::Payload) -> Option<Value> {
    Some(match payload {
        request::Payload::FocusTab(focus) => json!({
            "focus_tab": fields([("tab_id", said(&focus.tab_id))])
        }),
        request::Payload::RenameTab(rename) => json!({
            "rename_tab": fields([
                ("tab_id", said(&rename.tab_id)),
                ("name", Some(json!(rename.name))),
            ])
        }),
        request::Payload::SetTabColor(set) => json!({
            "set_tab_color": fields([
                ("tab_id", said(&set.tab_id)),
                ("color", Some(json!(set.color))),
            ])
        }),
        request::Payload::CloseTab(close) => json!({
            "close_tab": fields([("tab_id", said(&close.tab_id))])
        }),
        request::Payload::HideTab(hide) => json!({
            "hide_tab": fields([("tab_id", said(&hide.tab_id))])
        }),
        request::Payload::MoveTab(moved) => json!({
            "move_tab": fields([("tab_id", said(&moved.tab_id)), ("window", said(&moved.window))])
        }),
        request::Payload::FocusTabRelative(step) => json!({
            "focus_tab_relative": json!({ "direction": step.direction })
        }),
        _ => return None,
    })
}

fn described_conversation(payload: &request::Payload) -> Option<Value> {
    let request::Payload::ShowConversation(open) = payload else { return None };
    Some(json!({
        "show_conversation": fields([
            ("daemon_id", said(&open.daemon_id)),
            ("group", said(&open.group)),
            ("placement", said(&open.placement)),
        ])
    }))
}

fn described_canvas(payload: &request::Payload) -> Option<Value> {
    use zeno_proto::open_canvas::Placement;
    // A file's bytes are read after the request is built, so only a URL's body is here.
    let document = |document: &zeno_proto::CanvasDocument| {
        fields([
            ("kind", Some(json!(document.kind().as_str_name()))),
            ("title", Some(json!(document.title))),
            ("body", said(&String::from_utf8_lossy(&document.body))),
        ])
    };
    Some(match payload {
        request::Payload::OpenCanvas(open) => {
            let placement = match open.placement.as_ref()? {
                Placement::Beside(at) => json!({
                    "beside": fields([
                        ("pane_id", said(&at.pane_id)),
                        ("daemon_id", said(&at.daemon_id)),
                        ("new_pane_daemon_id", said(&at.new_pane_daemon_id)),
                        ("side", Some(json!(at.side))),
                        ("ratio", Some(json!(at.ratio))),
                    ])
                }),
                Placement::NewTab(at) => json!({
                    "new_tab": fields([
                        ("pane_id", said(&at.pane_id)),
                        ("daemon_id", said(&at.daemon_id)),
                    ])
                }),
            };
            json!({
                "open_canvas": {
                    "placement": placement,
                    "document": open.document.as_ref().map(document),
                    "take_focus": open.take_focus,
                }
            })
        }
        request::Payload::WriteCanvas(write) => json!({
            "write_canvas": fields([
                ("pane_id", said(&write.pane_id)),
                ("document", write.document.as_ref().map(document)),
            ])
        }),
        request::Payload::CapturePane(capture) => json!({
            "capture_pane": fields([("pane_id", said(&capture.pane_id))])
        }),
        request::Payload::ReadCanvas(read) => json!({
            "read_canvas": fields([("pane_id", said(&read.pane_id))])
        }),
        request::Payload::ScreenshotCanvas(asked) => json!({
            "screenshot_canvas": fields([
                ("pane_id", said(&asked.pane_id)),
                ("full_page", asked.full_page.then_some(json!(true))),
            ])
        }),
        request::Payload::ScrollCanvas(asked) => json!({
            "scroll_canvas": fields([
                ("pane_id", said(&asked.pane_id)),
                ("to", said(&asked.to)),
                ("by_pages", asked.by_pages.map(|pages| json!(pages))),
            ])
        }),
        request::Payload::ScreenshotWindow(zeno_proto::ScreenshotWindow {}) => {
            json!({ "screenshot_window": {} })
        }
        request::Payload::SendInput(sent) => json!({ "send_input": input(sent) }),
        request::Payload::CanvasNavigate(navigate) => json!({
            "canvas_navigate": fields([
                ("pane_id", said(&navigate.pane_id)),
                ("daemon_id", said(&navigate.daemon_id)),
                ("step", Some(json!(navigate.step().as_str_name()))),
            ])
        }),
        _ => return None,
    })
}

fn described_split(split: &zeno_proto::SplitPane) -> Value {
    json!({
        "split_pane": fields([
            ("pane_id", said(&split.pane_id)),
            ("daemon_id", said(&split.daemon_id)),
            ("new_pane_daemon_id", said(&split.new_pane_daemon_id)),
            ("side", Some(json!(split.side))),
            ("cwd", said(&split.cwd)),
            ("relative_cwd", said(&split.relative_cwd)),
            ("run", said(&split.run)),
            ("name", said(&split.name)),
            ("take_focus", split.take_focus.then_some(json!(true))),
            ("quiet", split.quiet.then_some(json!(true))),
            ("hidden", split.hidden.then_some(json!(true))),
            ("parent", said(&split.parent)),
            ("prompt", said(&split.prompt)),
        ])
    })
}

#[allow(clippy::too_many_lines)]
fn described_pane_or_window(payload: &request::Payload) -> Value {
    match payload {
        request::Payload::ReadWindow(read) => json!({
            "read_window": fields([("layout", read.layout.then_some(json!(true)))])
        }),
        request::Payload::ReadDaemons(_) => json!({ "read_daemons": {} }),
        request::Payload::SplitPane(split) => described_split(split),
        request::Payload::RenamePane(rename) => json!({
            "rename_pane": fields([
                ("pane_id", said(&rename.pane_id)),
                ("name", Some(json!(rename.name))),
            ])
        }),
        request::Payload::SetPaneColor(set) => json!({
            "set_pane_color": fields([
                ("pane_id", said(&set.pane_id)),
                ("color", Some(json!(set.color))),
            ])
        }),
        request::Payload::CompactPane(compact) => json!({
            "compact_pane": fields([
                ("pane_id", said(&compact.pane_id)),
                ("focus", said(&compact.focus)),
                ("then", said(&compact.then)),
                ("guards", compact.guards.as_ref().map(guards)),
            ])
        }),
        request::Payload::ClearAgent(clear) => json!({
            "clear_agent": fields([
                ("pane_id", said(&clear.pane_id)),
                ("then", said(&clear.then)),
                ("guards", clear.guards.as_ref().map(guards)),
            ])
        }),
        request::Payload::PaneCompaction(set) => json!({
            "pane_compaction": fields([("pane_id", said(&set.pane_id))])
        }),
        request::Payload::SetPanePluginSettings(set) => json!({
            "set_pane_plugin_settings": fields([
                ("pane_id", said(&set.pane_id)),
                ("plugin", said(&set.plugin)),
                (
                    "set_json",
                    (!set.set_json.is_empty())
                        .then(|| json!(set.set_json.iter().collect::<BTreeMap<_, _>>())),
                ),
                ("unset", (!set.unset.is_empty()).then(|| json!(set.unset))),
            ])
        }),
        request::Payload::RestartAgent(restart) => json!({
            "restart_agent": fields([
                ("pane_id", said(&restart.pane_id)),
                ("env", (!restart.env.is_empty()).then(|| json!(restart.env))),
            ])
        }),
        request::Payload::SendToPane(send) => json!({
            "send_to_pane": fields([
                ("pane_id", said(&send.pane_id)),
                ("text", Some(json!(send.text))),
                ("keys", (!send.keys.is_empty()).then(|| json!(send.keys))),
                ("enter", send.enter.then_some(json!(true))),
                ("confirm", send.confirm.then_some(json!(true))),
                ("when_idle", send.when_idle.then_some(json!(true))),
            ])
        }),
        request::Payload::ReattachPane(reattach) => json!({
            "reattach_pane": fields([("pane_id", said(&reattach.pane_id))])
        }),
        request::Payload::ClosePane(close) => json!({
            "close_pane": fields([("pane_id", said(&close.pane_id))])
        }),
        request::Payload::CloseAfterTurn(close) => json!({
            "close_after_turn": fields([("pane_id", said(&close.pane_id))])
        }),
        request::Payload::FocusPane(focus) => json!({
            "focus_pane": fields([("pane_id", said(&focus.pane_id))])
        }),
        request::Payload::ZoomPane(zoom) => json!({
            "zoom_pane": fields([("pane_id", said(&zoom.pane_id))])
        }),
        request::Payload::RemoveFromTab(remove) => json!({
            "remove_from_tab": fields([("pane_id", said(&remove.pane_id))])
        }),
        request::Payload::HidePane(hide) => json!({
            "hide_pane": fields([("pane_id", said(&hide.pane_id))])
        }),
        request::Payload::ShowPane(show) => json!({
            "show_pane": fields([
                ("pane_id", said(&show.pane_id)),
                ("take_focus", show.take_focus.then_some(json!(true))),
            ])
        }),
        request::Payload::ShowHelpers(show) => json!({
            "show_helpers": fields([
                ("pane_id", said(&show.pane_id)),
                ("take_focus", show.take_focus.then_some(json!(true))),
            ])
        }),
        request::Payload::HideHelpers(hide) => json!({
            "hide_helpers": fields([("pane_id", said(&hide.pane_id))])
        }),
        request::Payload::AdoptHelpers(adopt) => json!({
            "adopt_helpers": fields([
                ("pane_id", said(&adopt.pane_id)),
                ("helpers_of", said(&adopt.helpers_of)),
                ("parent", said(&adopt.parent)),
            ])
        }),
        request::Payload::QuietPane(quiet) => json!({
            "quiet_pane": fields([
                ("pane_id", said(&quiet.pane_id)),
                ("quiet", quiet.quiet.map(|quiet| json!(quiet))),
            ])
        }),
        request::Payload::CreateTab(create) => json!({
            "create_tab": fields([
                ("pane_id", said(&create.pane_id)),
                ("daemon_id", said(&create.daemon_id)),
                ("cwd", said(&create.cwd)),
                ("run", said(&create.run)),
                ("name", said(&create.name)),
                ("take_focus", create.take_focus.then_some(json!(true))),
            ])
        }),
        request::Payload::ArrangePane(arrange) => json!({
            "arrange_pane": fields([
                ("pane_id", said(&arrange.pane_id)),
                ("onto_pane_id", said(&arrange.onto_pane_id)),
                ("new_tab", arrange.new_tab.then_some(json!(true))),
                ("tab_name", said(&arrange.tab_name)),
                ("side", said(&arrange.side)),
            ])
        }),
        // `direction` is always here for the reason `side` is: every resize has one, and the
        // amount is absent whenever the caller took the window's own step.
        request::Payload::ResizePane(resize) => json!({
            "resize_pane": fields([
                ("pane_id", said(&resize.pane_id)),
                ("direction", Some(json!(resize.direction))),
                ("amount", (resize.amount != 0.0).then_some(json!(resize.amount))),
            ])
        }),
        // `scope` is absent when nobody narrowed it, unlike `direction` above: an equalize that
        // named no scope reaches the whole tab, and the empty string is how that is spelled -
        // so a case reads as what somebody actually typed.
        request::Payload::EqualizePanes(even) => json!({
            "equalize_panes": fields([
                ("pane_id", said(&even.pane_id)),
                ("scope", said(&even.scope)),
            ])
        }),
        request::Payload::FocusRelative(step) => json!({
            "focus_relative": json!({ "direction": step.direction })
        }),
        request::Payload::FocusRosterRelative(step) => json!({
            "focus_roster_relative": json!({ "direction": step.direction })
        }),
        request::Payload::FocusPaneAt(at) => {
            json!({ "focus_pane_at": json!({ "place": at.place }) })
        }
        request::Payload::FocusAsking(_) => json!({ "focus_asking": {} }),
        request::Payload::FocusHistory(walk) => json!({
            "focus_history": fields([("forward", walk.forward.then_some(json!(true)))])
        }),
        request::Payload::ReadPane(read) => json!({
            "read_pane": fields([
                ("pane_id", said(&read.pane_id)),
                ("rows", (read.rows != 0).then_some(json!(read.rows))),
                ("turn", read.turn.then_some(json!(true))),
            ])
        }),
        request::Payload::WatchPanes(watch) => json!({
            "watch_panes": fields([
                ("pane_ids", (!watch.pane_ids.is_empty()).then(|| json!(watch.pane_ids))),
                ("until", (!watch.until.is_empty()).then(|| json!(watch.until))),
                ("layout", watch.layout.then_some(json!(true))),
                ("context_at_least", watch.context_at_least.map(|percent| json!(percent))),
            ])
        }),
        request::Payload::ReloadConfig(_) => json!({ "reload_config": {} }),
        request::Payload::ToggleSidebar(_) => json!({ "toggle_sidebar": {} }),
        request::Payload::UpgradeZeno(_) => json!({ "upgrade_zeno": {} }),
        request::Payload::CloseConversation(close) => json!({
            "close_conversation": fields([
                ("daemon_id", said(&close.daemon_id)),
                ("pane_id", said(&close.pane_id)),
                ("group", said(&close.group)),
            ])
        }),
        request::Payload::AdjustFontSize(adjust) => json!({
            "adjust_font_size": json!({ "change": adjust.change })
        }),
        other => json!(format!(
            "{other:?}, which this CLI has no way to build - so either the corpus or the parser \
             has grown a request the other has not"
        )),
    }
}

/// A string field, or nothing if the command line did not say.
fn guards(guards: &zeno_proto::CompactionGuards) -> Value {
    fields([
        ("expect_session", guards.expect_session.as_ref().map(|session| json!(session))),
        ("expect_no_session", guards.expect_no_session.then_some(json!(true))),
        ("expect_context", guards.expect_context.map(|context| json!(context))),
        ("unless_pending", guards.unless_pending.then_some(json!(true))),
        ("operation", guards.operation.as_ref().map(|operation| json!(operation))),
        ("cancel", guards.cancel.then_some(json!(true))),
    ])
}

fn input(sent: &zeno_proto::SendInput) -> Value {
    use zeno_proto::send_input::Input;

    let held = |keys: &[String]| (!keys.is_empty()).then(|| json!(keys));
    let point = |at: &Option<zeno_proto::InputPoint>| (*at).expect("a point");
    match sent.input.as_ref().expect("some input") {
        Input::Click(click) => json!({ "click": fields([
            ("x", Some(json!(point(&click.at).x))),
            ("y", Some(json!(point(&click.at).y))),
            ("button", Some(json!(click.button().as_str_name()))),
            ("count", Some(json!(click.count))),
            ("modifiers", held(&click.modifiers)),
        ]) }),
        Input::Scroll(scroll) => json!({ "scroll": fields([
            ("x", Some(json!(point(&scroll.at).x))),
            ("y", Some(json!(point(&scroll.at).y))),
            ("dx", Some(json!(scroll.dx))),
            ("dy", Some(json!(scroll.dy))),
            ("modifiers", held(&scroll.modifiers)),
        ]) }),
        Input::Key(key) => json!({ "key": fields([
            ("key", said(&key.key)),
            ("modifiers", held(&key.modifiers)),
        ]) }),
        Input::Text(text) => json!({ "text": text }),
        other => json!(format!("{other:?}, which no case describes yet")),
    }
}

fn said(value: &str) -> Option<Value> {
    (!value.is_empty()).then(|| json!(value))
}

/// Where a send's text is read from when it is not on the command line, and the files a detect
/// reads. Pinned beside the request rather than folded into it, because it is a decision this CLI
/// makes before anything is sent - and the one a relative path turns on.
fn reads_from(asking: &Asking) -> Option<Value> {
    match asking {
        Asking::SendFrom { from: TextSource::File(path), .. }
        | Asking::CanvasFrom { from: TextSource::File(path), .. } => Some(json!({ "file": path })),
        Asking::SendFrom { from: TextSource::Stdin, .. }
        | Asking::CanvasFrom { from: TextSource::Stdin, .. } => Some(json!("stdin")),
        Asking::Detect { manifest, screen, .. } if manifest.is_some() || screen.is_some() => {
            Some(fields([
                ("manifest", manifest.as_ref().map(|path| json!(path))),
                ("screen", screen.as_ref().map(|path| json!(path))),
            ]))
        }
        _ => None,
    }
}

/// What a command line means when it is not a request. Named rather than left blank, because
/// "this sends nothing" and "this was not understood" would otherwise be the same case, and the
/// commands that dial no window are exactly the ones worth being sure about.
fn answers_here(asking: &Asking) -> Option<Value> {
    match asking {
        Asking::Send(_)
        | Asking::Reload { .. }
        | Asking::SendFrom { .. }
        | Asking::CanvasFrom { .. }
        | Asking::ReadCanvas { .. }
        | Asking::ScreenshotCanvas { .. }
        | Asking::ScreenshotWindow { .. }
        | Asking::Capture { .. }
        | Asking::Detect { request: Some(_), .. }
        | Asking::Watch { .. }
        | Asking::WatchLayout { .. } => None,
        Asking::Detect { request: None, .. } => {
            Some(json!("reading a saved screen, with no window or daemon"))
        }
        Asking::PaneType(task) => Some(asks_by_type(task)),
        Asking::PluginCommand(_) => Some(json!("a plugin command")),
        Asking::Print(_) => Some(json!("printing something this binary holds")),
        Asking::Plugin(_) => Some(json!("reading a plugin's files on this machine")),
        Asking::Lua(_) => Some(json!("running Lua on a daemon")),
        Asking::ReorderTab(change) => Some(json!({
            "tab": change.tab, "window": change.window, "before": change.before, "after": change.after,
        })),
        Asking::Package(_) => Some(json!("fetching and installing packages on this machine")),
        Asking::ListThemes => Some(json!("reading the themes on this machine")),
        Asking::Action(_) => Some(json!("asking this machine's daemon about plugin actions")),
        Asking::Schedule(_) => Some(json!("asking a daemon about its schedules")),
        Asking::Telemetry(_) => Some(json!("reading the usage records on this machine")),
        Asking::Forward(_) => Some(json!("asking the SSH coordinator for a forward")),
        Asking::Ui(_) => Some(json!("publishing or responding to an overlay")),
        Asking::Links(_) => Some(json!("asking the SSH coordinator to reconnect a machine")),
        Asking::OpenForward(_) => Some(json!("opening a pane's port in the browser")),
        Asking::Copy { .. } => Some(json!("copying a file over the SSH coordinator's master")),
        Asking::Survey { closed: false } => {
            Some(json!("listing every open window under this home"))
        }
        Asking::Survey { closed: true } => {
            Some(json!("listing every closed window under this home"))
        }
        Asking::MakeWindow(onto) => Some(match (&onto.daemon, &onto.tab) {
            (Some(daemon), _) => {
                json!(format!("asking the running app for a window with its first tab on {daemon}"))
            }
            (_, Some(tab)) => {
                json!(format!("asking the running app for a window onto {tab}"))
            }
            _ => json!("asking the running app for a window"),
        }),
        Asking::ReopenWindow(None) => {
            Some(json!("asking the running app for the window closed last"))
        }
        Asking::ReopenWindow(Some(name)) => {
            Some(json!(format!("asking the running app for {name}")))
        }
        Asking::CloseWindow(None) => {
            Some(json!("asking the running app to close the window this is about"))
        }
        Asking::CloseWindow(Some(name)) => {
            Some(json!(format!("asking the running app to close {name}")))
        }
        Asking::ChangeWindow { name, window, .. } => {
            Some(json!({ "verb": name, "window": window }))
        }
        Asking::Message(_) => Some(json!("asking this machine's daemon")),
        Asking::Events => Some(json!("streaming pane events from this machine's daemon API")),
        Asking::Install { harness, dry_run: false } => {
            Some(json!(format!("installing {harness}'s adapter with its own commands")))
        }
        Asking::Install { harness, dry_run: true } => {
            Some(json!(format!("printing how to install {harness}'s adapter")))
        }
        Asking::RefreshAdapter { refreshing: Refreshing::One(harness), .. } => {
            Some(json!(format!("refreshing {harness}'s installed adapter")))
        }
        Asking::RefreshAdapter { refreshing: Refreshing::All, .. } => {
            Some(json!("refreshing every installed adapter that can be refreshed"))
        }
        Asking::RefreshAdapter { refreshing: Refreshing::Launch, .. } => {
            Some(json!("refreshing the adapters a person granted launch, as launch does"))
        }
        Asking::CopyReminders => Some(json!("printing what to tell somebody replacing Zeno")),
        Asking::ListHarnesses => Some(json!("asking this machine's daemon for its harnesses")),
        Asking::CheckManifest(path) => {
            Some(json!(format!("checking {} as the daemon would read it", path.display())))
        }
        Asking::CheckConfig(path) => Some(json!(match path {
            Some(path) => format!("checking {} as a window would read it", path.display()),
            None => "checking this install's config file as a window would read it".to_string(),
        })),
        Asking::WorkspaceVerb { name, .. } => Some(json!(format!("workspace verb {name}"))),
        Asking::WorkspaceNewPane { .. } => Some(json!("workspace new pane")),
        Asking::RestartPaneType { pane, start_over } => {
            Some(json!({ "restart_pane_type": pane, "start_over": start_over }))
        }
    }
}

fn asks_by_type(task: &Task) -> Value {
    match task {
        Task::Describe { pane } => json!({ "describe": pane }),
        Task::Call { pane, method, args, operation } => json!({
            "call": pane, "method": method, "args": args, "operation": operation,
        }),
        Task::Get { pane, field } => json!({ "get": pane, "field": field }),
        Task::Items { pane, list, from, limit } => json!({
            "items": pane, "list": list, "from": from, "limit": limit,
        }),
        Task::NextEvent { pane, name, after, timeout_ms } => json!({
            "next_event": pane, "name": name, "after": after, "timeout_ms": timeout_ms,
        }),
    }
}

#[test]
fn forwarding_open_names_the_pane_and_the_requested_port() {
    let argv = ["forward", "open", "--port", "3100"].map(str::to_string);
    let environment = BTreeMap::from([("ZENO_PANE".to_string(), "p0123".to_string())]);
    let invocation = args::parse(&argv, &environment, None).unwrap();
    let Asking::OpenForward(request) = invocation.asking else {
        panic!("expected a request to open the pane's port");
    };
    let Some(request::Payload::OpenPanePort(opening)) = request.payload else {
        panic!("expected a request to open a pane's port");
    };
    assert_eq!(opening.pane_id, "p0123");
    assert_eq!(opening.port, Some(3100));
}

/// A word after a pane verb that takes its pane only by `--pane` is refused saying so, rather
/// than with a usage line that leaves an agent a `--help` round trip from the answer
/// (kan a_2vDjgTHGc). A verb that takes a bare pane says nothing of the kind.
#[test]
fn a_word_a_pane_verb_cannot_take_is_refused_naming_pane() {
    let refusal = |argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
        match args::parse(&argv, &BTreeMap::new(), None) {
            Err(args::Failure::Usage(error)) => error.to_string(),
            other => panic!("{argv:?} was not refused by clap: {other:?}"),
        }
    };
    let new = refusal(&["pane", "new", "otter"]);
    assert!(new.contains("unexpected argument 'otter' found"), "{new}");
    assert!(new.contains("--pane <REF>") && new.contains("Usage: zeno pane new"), "{new}");
    for taken in [&["pane", "close", "otter", "llama"], &["pane", "describe", "otter", "llama"]] {
        let taken = refusal(taken);
        assert!(!taken.contains("name the pane with"), "{taken}");
    }
}

/// The verbs that use a pane by its type take it as their first word, since what follows is the
/// type's own. They take `--pane` too, as every other verb of `zeno pane` does.
#[test]
fn a_pane_used_by_its_type_is_named_as_a_word_or_by_pane() {
    let parsed = |words: &str| {
        let argv: Vec<String> = words.split(' ').map(String::from).collect();
        args::parse(&argv, &BTreeMap::new(), None)
    };
    let asked = |words: &str| match parsed(words).map(|invocation| invocation.asking) {
        Ok(Asking::PaneType(task)) => task,
        other => panic!("{words}: {other:?}"),
    };
    for (word, flag) in [
        ("pane describe otter", "pane describe --pane otter"),
        ("pane get otter count", "pane get count --pane=otter"),
        ("pane items otter files --from 5", "pane items --from 5 --pane otter files"),
        ("pane call otter sort by=size", "pane call --pane otter sort by=size"),
        ("pane call otter sort by=size", "pane call sort by=size --pane otter"),
        ("pane next-event otter done", "pane next-event done --pane otter"),
        ("pane get otter count", "--json pane get --pane otter count"),
        ("pane get otter count", "pane --json get --pane otter count"),
        ("pane get -- --book", "pane get --pane=--book"),
        ("pane get otter ", "pane get --pane otter "),
    ] {
        assert_eq!(asked(flag), asked(word), "{flag}");
    }
    for (refused, why) in [
        ("pane describe", "<REF|--pane <REF>>"),
        ("pane describe --pane otter llama", "unexpected argument 'llama' found"),
        ("pane get otter count --pane llama", "unexpected argument 'count' found"),
        ("pane call --pane otter", "<METHOD>"),
        ("pane call otter", "<METHOD>"),
        ("pane get ", "an empty name is no pane"),
        ("pane call --pane -- otter sort", "a value is required for '--pane <REF>'"),
    ] {
        match parsed(refused) {
            Err(args::Failure::Usage(error)) => {
                let error = error.to_string();
                assert!(error.contains(why), "{error}");
            }
            other => panic!("{refused}: {other:?}"),
        }
    }
}

#[test]
fn canvas_titles_are_validated_by_utf8_bytes_before_the_file_is_read() {
    for title in ["é".repeat(129), "a\nb".to_string()] {
        let argv =
            ["canvas".into(), "open".into(), "/no-such-file".into(), "--title".into(), title];
        let failure = args::parse(&argv, &BTreeMap::new(), None).unwrap_err();
        let args::Failure::Refused(reason) = failure else { panic!("{failure:?}") };
        assert!(reason.contains("256 bytes") && reason.contains("control characters"), "{reason}");
    }
}

#[test]
fn pane_float_and_tile_accept_bare_ref_and_folded_flags() {
    use zeno_proto::set_floating_pane::{Change, Tile};
    let parse_float = |argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
        let invocation = args::parse(&argv, &BTreeMap::new(), None).unwrap();
        let Asking::Send(request) = invocation.asking else { panic!("expected Send") };
        let Some(request::Payload::SetFloatingPane(set)) = request.payload else {
            panic!("expected SetFloatingPane");
        };
        (set.pane_id, set.change.unwrap())
    };

    assert_eq!(
        parse_float(&["pane", "float", "otter"]),
        ("otter".into(), Change::Float(zeno_proto::CenteredFloat {}))
    );
    assert_eq!(
        parse_float(&["pane", "float", "otter", "--minimize"]),
        ("otter".into(), Change::Minimized(true))
    );
    assert_eq!(
        parse_float(&["pane", "float", "otter", "--restore"]),
        ("otter".into(), Change::Minimized(false))
    );
    assert_eq!(
        parse_float(&["pane", "float", "otter", "--raise"]),
        ("otter".into(), Change::StackPosition(zeno_proto::StackPosition::Front.into()))
    );
    assert_eq!(
        parse_float(&["pane", "float", "otter", "--lower"]),
        ("otter".into(), Change::StackPosition(zeno_proto::StackPosition::Back.into()))
    );
    assert_eq!(
        parse_float(&["pane", "float", "otter", "--bounds", "0.1", "0.2", "0.5", "0.6"]),
        (
            "otter".into(),
            Change::Bounds(zeno_proto::FloatingBounds {
                x_fraction: 0.1,
                y_fraction: 0.2,
                width_fraction: 0.5,
                height_fraction: 0.6,
            })
        )
    );
    assert_eq!(parse_float(&["pane", "tile", "otter"]), ("otter".into(), Change::Tile(Tile {})));

    let conflict: Vec<String> =
        ["pane", "float", "otter", "--minimize", "--raise"].map(str::to_string).to_vec();
    assert!(matches!(args::parse(&conflict, &BTreeMap::new(), None), Err(args::Failure::Usage(_))));
}

#[test]
#[expect(clippy::too_many_lines, reason = "checks all five CLI float/placement flag combinations")]
fn pane_float_move_set_rect_and_new_parse_window_float_flags() {
    use zeno_api::workspace_request::change::Request as Verb;
    use zeno_api::workspace_snapshot::Bounds;

    let parse = |argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
        args::parse(&argv, &BTreeMap::new(), None).unwrap()
    };

    let made = parse(&[
        "--window",
        "window-2",
        "pane",
        "new",
        "--floating",
        "--scope",
        "window",
        "--rect",
        "0.1",
        "0.2",
        "0.6",
        "0.5",
        "--minimized",
        "--quiet",
    ]);
    let Asking::WorkspaceNewPane { request, focus, from_pane, explicit_pane } = made.asking else {
        panic!("expected WorkspaceNewPane");
    };
    assert!(!focus);
    assert!(from_pane.is_none() && !explicit_pane);
    assert_eq!(request.window.as_deref(), Some("window-2"));
    assert_eq!(request.floating, Some(true));
    assert_eq!(request.scope.as_deref(), Some("window"));
    assert_eq!(request.minimized, Some(true));
    assert_eq!(request.quiet, Some(true));
    assert_eq!(
        request.rect,
        Some(Bounds {
            x_fraction: 0.1,
            y_fraction: 0.2,
            width_fraction: 0.6,
            height_fraction: 0.5
        })
    );

    let moved = parse(&[
        "--window",
        "window-2",
        "pane",
        "move",
        "otter",
        "--floating",
        "--scope",
        "window",
        "--rect",
        "0.2",
        "0.25",
        "0.5",
        "0.5",
    ]);
    let Asking::WorkspaceVerb { name: "pane.move", verb, window } = moved.asking else {
        panic!("expected WorkspaceVerb pane.move");
    };
    assert_eq!(window, "window-2");
    let Verb::PaneMove(mv) = *verb else { panic!("expected PaneMove") };
    assert_eq!(mv.pane, "otter");
    assert_eq!(mv.window.as_deref(), Some("window-2"));
    assert_eq!(mv.floating, Some(true));
    assert_eq!(mv.scope.as_deref(), Some("window"));
    assert_eq!(
        mv.rect,
        Some(Bounds {
            x_fraction: 0.2,
            y_fraction: 0.25,
            width_fraction: 0.5,
            height_fraction: 0.5
        })
    );

    let tiled = parse(&["pane", "move", "otter", "--tiled", "--tab", "t1"]);
    let Asking::WorkspaceVerb { name: "pane.move", verb, .. } = tiled.asking else {
        panic!("expected WorkspaceVerb pane.move");
    };
    let Verb::PaneMove(mv) = *verb else { panic!("expected PaneMove") };
    assert_eq!(mv.floating, Some(false));
    assert_eq!(mv.tab.as_deref(), Some("t1"));

    let resized = parse(&[
        "pane", "set-rect", "otter", "--x", "0.1", "--y", "0.2", "--width", "0.5", "--height",
        "0.4",
    ]);
    let Asking::WorkspaceVerb { name: "pane.set_rect", verb, .. } = resized.asking else {
        panic!("expected WorkspaceVerb pane.set_rect");
    };
    let Verb::PaneSetRect(sr) = *verb else { panic!("expected PaneSetRect") };
    assert_eq!(sr.pane, "otter");
    assert_eq!(
        sr.rect,
        Some(Bounds {
            x_fraction: 0.1,
            y_fraction: 0.2,
            width_fraction: 0.5,
            height_fraction: 0.4
        })
    );

    let floated = parse(&[
        "pane", "float", "otter", "--scope", "window", "--bounds", "0.1", "0.1", "0.5", "0.5",
    ]);
    let Asking::WorkspaceVerb { name: "pane.move", verb, .. } = floated.asking else {
        panic!("expected WorkspaceVerb pane.move from pane float --scope");
    };
    let Verb::PaneMove(mv) = *verb else { panic!("expected PaneMove") };
    assert_eq!(mv.floating, Some(true));
    assert_eq!(mv.scope.as_deref(), Some("window"));
    assert!(mv.rect.is_some());

    // `--pane` is preserved on placed `pane new`, and `--window` is refused on in-place edits.
    let from_otter = parse(&[
        "pane",
        "new",
        "--floating",
        "--rect",
        "0.1",
        "0.1",
        "0.5",
        "0.5",
        "--pane",
        "otter",
    ]);
    let Asking::WorkspaceNewPane { from_pane, explicit_pane, .. } = from_otter.asking else {
        panic!("expected WorkspaceNewPane");
    };
    assert_eq!(from_pane.as_deref(), Some("otter"));
    assert!(explicit_pane);

    for bad in [
        &["--window", "window-1", "pane", "move", "otter", "--minimized"][..],
        &["--window", "window-1", "pane", "move", "otter", "--tiled"][..],
        &[
            "--window", "window-1", "pane", "set-rect", "otter", "--x", "0.1", "--y", "0.1",
            "--width", "0.5", "--height", "0.5",
        ][..],
    ] {
        let argv: Vec<String> = bad.iter().map(|word| (*word).to_string()).collect();
        assert!(
            matches!(args::parse(&argv, &BTreeMap::new(), None), Err(args::Failure::Refused(_))),
            "expected refusal for {bad:?}"
        );
    }
}
