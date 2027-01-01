//! Which daemons a client may talk to.
//!
//! The rule is in the schema's header: the major must match, and the minor says which requests
//! and events a daemon knows. This is that rule in code, so the daemon refusing a handshake and a
//! client deciding whether to adopt a daemon cannot disagree about it.

use crate::Version;
use crate::msg_request::{self, Request as Asked};

/// The protocol this build speaks.
///
/// Bump `minor` with any change to the schema once a release has shipped the daemon, and `major`
/// when a message stops meaning what it meant. `proto/zeno_daemon.proto`'s header says how the
/// baseline follows, and the `compatible` test holds the two together.
pub const PROTOCOL: Version = Version { major: 1, minor: 32 };

/// The first minor whose panes have a type and may hold rows. A daemon before it reads a pane of
/// rows as one with nothing in it.
pub const PANE_TYPES: u32 = 32;

/// The first minor whose app shows a question from the code of a pane's type
/// (`ControlMessage.PaneQuestion`). An older one would never answer, so it is not asked.
pub const PANE_QUESTIONS: u32 = 32;

/// The first minor that is told which panes the app shows (`PanesOnScreen`).
pub const PANES_ON_SCREEN: u32 = 32;

/// The first minor that works on files and runs programs for a linked daemon (`WorkFrame`).
pub const FAR_WORK: u32 = 32;

/// The first minor whose window shows a `ui.confirm` (`PluginPrompt.confirm`). An older one would
/// tell the person that the action failed and leave its handler waiting.
pub const PLUGIN_CONFIRMS: u32 = 30;

/// The first minor whose window shows a `ui.pick` that takes several options, or that says more of
/// one than its name (`PluginPick.choices`).
pub const PLUGIN_PICK_CHOICES: u32 = 30;

/// The first minor whose window knows the fields of `PluginActionWhen` up to `selection`. An older
/// one passes over those it does not know, and so would offer the action where its plugin said not
/// to.
pub const PANE_FILTERS: u32 = 30;

/// An app subscribed as running `core.` actions scrolls canvases (`ControlMessage.ScrollCanvas`)
/// and pictures a whole page (`TakeCanvasScreenshot.full_page`). An older one would never answer
/// the first and would picture only the part in view for the second, so it is asked neither.
pub const CANVAS_SCROLLS: u32 = 30;

/// The first minor whose daemon loads a link rule's preview card (`LoadLinkPreview`).
pub const LINK_PREVIEW_LOADS: u32 = 29;

/// An app subscribed as running `core.` actions takes pictures of its windows
/// (`ControlMessage.TakeWindowScreenshot`). An older one would never answer, so it is not asked.
pub const WINDOW_SCREENSHOTS: u32 = 29;

/// The first minor whose daemon takes a verb's canvas document as a URL or an image.
pub const CANVAS_VERB_KINDS: u32 = 28;

/// An app subscribed as running `core.` actions moves URL canvases and opens URLs for programs
/// (`ControlMessage.NavigateCanvas`, `OpenUrl`), and a linked daemon moves its own canvases
/// (`PeerCall.navigate_canvas`). An older one would never answer, so it is not asked.
pub const PROGRAM_NAVIGATION: u32 = 28;

/// The first minor that takes the words to draw callsigns from (`SetCallsignPool`).
pub const CALLSIGN_POOL: u32 = 27;

/// The first minor that confirms input written to the PTY.
pub const INPUT_WRITTEN: u32 = 25;

/// The first minor that answers sends on the input connection.
pub const INPUT_SEND_ANSWERS: u32 = 25;

/// The first minor whose daemon enforces `open_urls` on its public API.
pub const OPEN_URLS_POLICY: u32 = 25;

/// The first minor that preserves the workstation generation on a disk reload.
pub const KEEP_LINK_RULES_GENERATION: u32 = 24;

/// The first minor that can describe a loaded plugin's source and registrations.
pub const SHOW_PLUGIN: u32 = 24;

/// The first minor that can exclude a pane from the sidebar.
pub const PANE_SIDEBAR: u32 = 24;

/// The first minor that checks a pane's canonical input limit on an answered send.
pub const GUARDED_SENDS: u32 = 23;

/// The first minor whose daemon runs a chunk of Lua once (`RunLua`), loads an ephemeral plugin
/// (`WatchLua`) and stops one (`StopPlugin`). An older one refuses each as unknown.
pub const LUA_SCRIPTS: u32 = 23;

/// The first minor to pass the clicked tab to an action's Lua handler.
pub const PLUGIN_ACTION_TABS: u32 = 23;

/// The first minor to run an action on the workstation with a window's focus context.
pub const WORKSTATION_ACTIONS: u32 = 23;

/// The first minor that reads the global `max_spawns` in pushed plugin settings.
pub const PLUGIN_SPAWN: u32 = 23;

/// The first minor that reads the global `threads` in pushed plugin settings.
pub const PLUGIN_THREADS: u32 = 32;

/// The first minor that keeps the machine a canvas's address is on (`CanvasDocument.daemon`). An
/// older one would show the address on the canvas's own machine.
pub const CANVAS_MACHINES: u32 = 32;

/// The first minor that reads the limits of typed panes in pushed plugin settings.
pub const PANE_LIMITS: u32 = 32;

/// The first minor whose workstation daemon publishes custom terminal link rules.
pub const PLUGIN_LINK_RULES: u32 = 23;

/// The first minor whose daemon keeps a workstation's workspace and takes `WorkspaceRequest`.
pub const WORKSPACES: u32 = 23;

/// The first minor that can receive a live OSC 7577 credential and a pending launch descriptor.
pub const PROGRAM_RESUME: u32 = 20;

/// The first minor whose daemon holds conversation panes.
pub const CONVERSATION_PANES: u32 = 20;

/// The first minor whose pane records identify terminals explicitly.
pub const PANE_KINDS: u32 = 20;

/// The first protocol to carry floating panes as part of a tab's layout.
pub const FLOATING_PANES: u32 = 20;

/// The first daemon protocol that can keep a zoom on more than one tile.
pub const MULTI_PANE_ZOOM: u32 = 23;

/// The first minor whose daemon says which detection manifests it has in use and which it ignored
/// (`SessionRequest.ReadHarnesses`). An older one refuses the request as unknown.
pub const HARNESS_LIST: u32 = 20;

/// The first minor whose daemon captures a pane's screen as detection reads it
/// (`PaneRequest.Capture`). An older one refuses the request as unknown.
pub const CAPTURES: u32 = 20;

/// The first minor whose daemon runs Lua plugins and answers for them (`ListPlugins`,
/// `PluginStatus`, `DisablePlugin`, `EnablePlugin`, `ForgetPlugin`), and whose handoff carries
/// each plugin's state. An older one refuses the requests as unknown.
pub const PLUGINS: u32 = 20;

/// The first minor with the group's home daemon responsible for judging stalls.
pub const GROUP_HOME_STALLS: u32 = 20;

/// The first minor whose daemon keeps the pane on a post an agent made as the human.
pub const PANE_POST_ATTRIBUTION: u32 = 20;

/// The first minor that holds SSH links on its own and declares the human's home to peers.
pub const MACHINE_LINKS: u32 = 20;

/// The first minor whose daemon keeps what a workstation's windows hold (`WorkspaceSnapshot`),
/// and hands it to the daemon replacing it. An older one refuses the request as unknown.
pub const WORKSPACE: u32 = 23;

/// The first minor whose daemon lists its SSH links and reopens one when asked
/// (`ListMachineLinks`, `ReconnectMachineLink`).
pub const LINK_HEALTH: u32 = 23;

/// The first minor with daemon-owned SSH forwards.
pub const SSH_FORWARDS: u32 = 20;

/// The first minor whose daemon carries out a verb another machine's daemon sends it as a try
/// (`PeerFrame.verb_try`), keeps a record of the use and answers with `VerbEnded`. An older one
/// drops such frames unread, so none is sent to it.
pub const VERBS: u32 = 20;

/// The first minor that accepts a close to carry out when an agent's turn ends.
pub const CLOSE_AFTER_TURN: u32 = 30;

/// The first minor whose daemon checks the exact member set of an implicit addressed post.
pub const EXACT_POST_MEMBERS: u32 = 30;

/// The first minor whose daemon answers `PeerCall.read_canvas` for a plugin reading a canvas on
/// another machine. An older one drops the unknown oneof unread, so none is sent to it.
pub const PEER_CANVAS_READ: u32 = 23;

/// The first minor whose daemon answers `PeerCall.read_pane` for a plugin reading a pane on
/// another machine. An older one drops the unknown oneof unread, so none is sent to it.
pub const PEER_PANE_READ: u32 = 28;

/// The first minor whose daemon answers `PeerCall.history` for a plugin reading the log of a
/// group kept on another machine.
pub const PEER_HISTORY: u32 = 28;

/// The first minor whose daemon answers `PeerCall.pane_ports` with the ports a pane listens on.
pub const PEER_PANE_PORTS: u32 = 28;

/// The first minor whose daemon answers `PeerCall.read_type` about a pane's type.
pub const PEER_PANE_TYPES: u32 = 32;

/// The first minor whose daemon changes the fields of a group's policy that a request names and
/// makes a group with its members. An older one would take the policy whole, resetting every field
/// left out, and drop the members.
pub const GROUP_FIELDS: u32 = 28;

/// The first minor whose daemon tells the machine a plugin runs on how the person answered that
/// plugin's banner in a group this daemon keeps (`PeerFrame.banner_answered`), and answers
/// `PeerCall.banner_answers`. An older one drops both unread, so neither is sent to it.
pub const BANNER_ANSWERS: u32 = 20;

/// The first minor that preserves a tracked post's plugin source in a carried verb, at the
/// conversation's home, and in the answer returned to the publisher.
pub const BANNER_ANSWER_SOURCE: u32 = 21;

/// The first minor whose daemon says whether a window attends it, in `Introduce.home_attended` and
/// then in `PeerFrame.home_attended`. An older one says neither and drops the frame unread.
pub const HOME_ATTENDED: u32 = 20;

/// The oldest minor a linked daemon may speak to share its panes and groups with this one, over
/// the API each serves the other (`PeerFrame.api`). An older one is shown as too old: it cannot say
/// a pane's type, so this daemon would take a pane of rows or of a plugin's type for a terminal.
pub const OLDEST_LINKED: u32 = PANE_TYPES;

/// The first minor whose daemon mints, revokes, and authenticates delegated attachment tokens
/// (`ZENO_PANE_TOKEN`). An older daemon drops the token field unread and would act on
/// `ZENO_PANE` instead, so clients refuse before sending a request carrying a token.
pub const DELEGATED_ATTACHMENTS: u32 = 20;

/// The first minor whose handoff hands the retiring daemon's post-commit log lines to the
/// successor over the handoff link (`Handoff.TrailingLogs`).
pub const TRAILING_LOGS: u32 = 20;

/// The first minor whose daemon reads for a harness hook (`Read.hook`), and keeps no Stop hook's
/// `wait --due` or `join --pull`.
pub const HOOK_READS: u32 = 20;

/// Delivery on a group's policy and on a post (MIP-4, section 8; Fencil: message-delivery-names).
pub const DELIVERY: u32 = 20;

/// The first minor that reads the starting policy from a group's creation entry.
pub const GROUP_INITIAL_POLICY: u32 = 20;

/// The first minor whose reports can attach live transcript provenance.
pub const SESSION_TRANSCRIPTS: u32 = 19;

/// The first minor whose daemon stores colors for tabs and panes.
pub const PERSON_COLORS: u32 = 18;

/// The first minor whose daemon holds canvases: panes with a document and no terminal
/// (`PaneRequest.CreateCanvas`, `WriteCanvas`, `ReadCanvas`). An older one refuses each as
/// unknown, so a client asks first and can name the machine that is too old.
pub const CANVASES: u32 = 17;

/// An app can subscribe to transient HTML canvas events.
pub const CANVAS_EVENTS: u32 = 26;

/// A terminal's history can be searched by literal text.
pub const PANE_SEARCH: u32 = 26;

/// An app subscribed as running `core.` actions takes pictures of canvases
/// (`ControlMessage.TakeCanvasScreenshot`). An older one would never answer, so the daemon does
/// not ask it.
pub const CANVAS_SCREENSHOTS: u32 = 26;
/// A linked daemon can end declared message waits when a sender's pane closes.
pub const PEER_SENDER_CLOSES: u32 = 26;

/// The first minor whose daemon clears an agent's context (`PaneRequest.Clear`). An older one
/// refuses the request as unknown, so a client asks first.
pub const CLEARS: u32 = 16;

/// The first minor whose daemon marks a pane unread (`PaneRequest.Unseen`). An older one refuses
/// the request as unknown, so a client asks first.
pub const MARKS_UNREAD: u32 = 16;

/// The first minor whose daemon answers a send on the control connection, refusing one it could
/// not queue. An older one takes sends only on an input connection, which answers nothing.
pub const SENDS_ANSWERED: u32 = 16;

/// The first minor whose daemon keeps the callsigns a window says its other machines hold
/// (`SetCallsignsElsewhere`). An older one refuses the request, so a client does not send it.
pub const KEEPS_CALLSIGNS_ELSEWHERE: u32 = 16;

/// The first minor whose daemon does a delete, pause or resume carried from another machine as the
/// agent there that asked, named by the carried request's caller. An older one ignores the caller
/// and does every carried request as the human, so an agent's is not carried to it.
pub const AGENTS_CARRIED: u32 = 15;

pub const MESSAGING_CHANGED: u32 = 13;

/// The first minor whose daemon ends a declared wait on a message from its named sender.
pub const WAIT_UNTIL_MESSAGE: u32 = 11;

/// The first minor whose daemon ends a declared wait on a message from any of several senders.
pub const WAIT_UNTIL_MESSAGES: u32 = 21;

/// The first minor whose daemon ends a declared wait at a deadline.
pub const WAIT_UNTIL_TIME: u32 = 22;

/// The first minor whose daemon reads a plugin's records from its own log file
/// (`ReadPluginLog`).
pub const PLUGIN_LOGS: u32 = 21;

/// The first minor whose daemon keeps schedules and runs their commands
/// (`SessionRequest.schedule`). An older one refuses the request as unknown.
pub const SCHEDULES: u32 = 22;

/// The first minor whose daemon reconciles schedules declared in config.toml.
pub const CONFIG_SCHEDULES: u32 = 23;

/// The first minor whose daemon spells the guard on a helper's parent `parent` in a verb carried
/// between daemons (`Expect.absent`, `VerbEnded.guard`). An older one knows it only as `maker`.
pub const PARENT_WORDS: u32 = 21;

/// The first minor whose daemon hands a helper to another parent (`PaneRequest.Adopt`).
pub const ADOPTION: u32 = 21;

/// The first minor whose daemon says which revision of each harness's adapter it loaded
/// (`LoadedManifest.adapter_revision`), which a check of the harness's copy is compared with.
pub const ADAPTER_REVISIONS: u32 = 21;

/// The first minor whose daemon holds a send until the pane's agent is idle (`Send.when_idle`).
/// An older one drops the field and types the text at once, into whatever the agent is doing, so
/// a client asks first.
pub const SENDS_WHEN_IDLE: u32 = 22;

/// The first minor whose daemon holds a new pane's first prompt for its agent (`Create.prompt`).
/// An older one drops the field and the prompt is never typed, so a client asks first.
pub const FIRST_PROMPTS: u32 = 22;

pub const IMAGE_PASTE: u32 = 11;

/// The first minor whose daemon presses the keys a `pane send` names. An older one ignores the
/// field and would write the send's Return without them, so a client asks before sending any.
pub const KEYS_IN_A_SEND: u32 = 4;

/// The first minor whose daemon keeps a tab hidden and a pane quiet. An older one drops both
/// fields, making a hidden pane visible and a quiet one ask, so a client asks before sending any.
pub const HIDDEN_AND_QUIET: u32 = 5;

/// The first minor whose daemon types the prompt a compaction is asked to be followed by. An older
/// one drops the field, compacting the agent and leaving it waiting, so a client asks first.
pub const COMPACT_THEN: u32 = 6;

/// The first minor whose daemon restarts a pane's agent. An older one does not know the request
/// and refuses it in its own words, which do not say why.
pub const RESTARTS: u32 = 6;

/// The first minor whose daemon records which pane made a pane its helper, and holds a parent's
/// hidden helpers in one tab. An older one drops the parent without a word, so a client asks first.
pub const HELPERS: u32 = 6;

/// The first minor whose daemon keeps a tree spanning machines: panes on other machines held as
/// foreign leaves, and the tree written whole by `SetTree` (MIP-8, Fencil:
/// spanning-tab-replicated-tree-with-foreign-leaves). An older one knows neither
/// the request nor the placement, so a client asks before sending either.
pub const SPANNING: u32 = 7;

/// The first minor whose daemon keeps the answers a question offers and the one a reply picks.
/// An older one drops both and keeps the message as an ordinary one, so a client asks first.
pub const ANSWERS: u32 = 8;

/// The first minor whose daemon answers a log a page at a time. An older one drops `newest` and
/// `before` and answers with the whole log, so a client asks first.
pub const PAGED_LOG: u32 = 8;

/// The first minor whose daemon keeps what waits on the human and their presence, and hears what
/// the app showed them (MIP-10, section 4; Fencil: public-api-subscription-events-and-budgets). An
/// older one refuses both requests in its own words,
/// which do not say why, so a client asks before sending either.
pub const ATTENTION: u32 = 9;

/// The first minor whose daemon keeps a program's operation id and name on a post, and answers a
/// repeat of the id with the first post (MIP-10, section 5; Fencil:
/// public-api-outcomes-idempotency-and-ack). An older one drops both and posts the
/// repeat again, so a post carrying an id is refused rather than sent to one.
pub const OPERATIONS: u32 = 9;

/// The first minor whose daemon takes a reply that answers a question in its own words, picking
/// none of its answers. An older one refuses it as not offering the empty answer, which says
/// nothing of why, so a client asks first.
pub const ANSWERS_IN_WORDS: u32 = 10;

/// The first minor whose daemon keeps the answer a question recommends. An older one drops it
/// without a word, so a post recommending one is refused rather than sent to one.
pub const RECOMMENDS_ANSWERS: u32 = 10;

/// The first minor whose daemon remembers a closed pane and reopens it. An older one remembers
/// none and does not know the request, so a client asks first.
pub const REOPENS_PANES: u32 = 10;

/// The first minor whose daemon saves panes' scrollback, and so can be told not to. An older one
/// saves none and does not know the request.
pub const PERSISTS_SCROLLBACK: u32 = 22;

/// The first minor whose daemon records how Zeno is used, and so can be told not to
/// (`SetTelemetry`). An older one records nothing and does not know the request.
pub const TELEMETRY: u32 = 23;

/// The first minor whose daemon hands out its usage records (`PullTelemetry`). An older one does
/// not know the request.
pub const PULL_TELEMETRY: u32 = 23;

/// The first minor whose daemon serves a canvas page's `window.zeno`: it takes a canvas's post
/// (`PostFromCanvas`) and runs a plugin action for a canvas (`PLUGIN_CALLER_CANVAS`). An older
/// one does not know the request, and reads the caller as a command's.
pub const CANVAS_BRIDGE: u32 = 23;

pub const REOPEN_IN_TREE: u32 = 23;

/// The first minor whose daemon keeps what a window reports of an HTML canvas page's script
/// errors (`ReportCanvasScriptErrors`) and returns it in `CanvasRead`. An older one does not
/// know the request.
pub const CANVAS_SCRIPT_ERRORS: u32 = 23;

/// The first minor whose daemon holds a URL canvas (`CANVAS_KIND_URL`). An older one reads the
/// kind as unspecified and refuses the document for having none, so a client asks first and can
/// name the machine that is too old.
pub const URL_CANVASES: u32 = 23;

/// A workstation daemon can find or start its dedicated hidden terminal.
pub const QUICK_TERMINAL: u32 = 23;

/// The first minor whose daemon has a pane float over a workstation's window
/// (`WindowFloatRequest`) and keeps a place for one (`WorkspaceRequest.put_float`). An older one
/// answers either as unsupported.
pub const WINDOW_FLOATS: u32 = 23;

/// The refusal for asking `daemon` to do `what` when it greeted with `speaks`, which is older
/// than `since`, the first minor that does it; nothing when it is not. A greeting that named no
/// protocol is read as the oldest there is. `done` says what was therefore not done.
///
/// An older daemon drops a field it does not know without a word, so a client asks this before
/// sending anything that needs one, rather than finding out from what went wrong.
pub fn too_old(
    daemon: &str,
    speaks: Option<&Version>,
    since: u32,
    what: &str,
    done: &str,
) -> Option<String> {
    let speaks = speaks.copied().unwrap_or_default();
    (speaks.minor < since).then(|| {
        format!(
            "{daemon} speaks protocol {speaks}, which cannot {what}, so nothing was {done}. \
             Update Zeno; a new daemon takes over from an old one when the app starts."
        )
    })
}

/// What sending keys to press, beside or instead of text, asks of a daemon, for [`too_old`]: an
/// older daemon ignores the keys and presses the Return alone, which can take a dialog's other
/// answer.
pub fn send_needs(presses_keys: bool) -> Option<(&'static str, u32)> {
    presses_keys.then_some(("press keys", KEYS_IN_A_SEND))
}

/// What a request asks that a daemon of an older minor does not know, and the first minor that
/// does. An older one ignores a field it does not know and answers as if it were not set: a
/// follow answered at once asks again as fast as it can, and a hook's read at work answered as a
/// plain read hands a model at work every message, and makes a participant of every session.
/// And it refuses a request it does not know as though messaging were missing altogether.
pub fn msg_needs(request: &crate::MsgRequest) -> Option<(&'static str, u32)> {
    let token = request
        .caller
        .as_ref()
        .is_some_and(|caller| caller.token.is_some())
        .then_some(("accept a delegated attachment token", DELEGATED_ATTACHMENTS));
    let verb = match &request.request {
        Some(Asked::Post(post)) if implicit_addressed_post(post) => Some((
            "choose a conversation containing only the sender and recipients",
            EXACT_POST_MEMBERS,
        )),
        Some(Asked::Log(log)) if log.newest.is_some() || log.before.is_some() => {
            Some(("send a log a page at a time", PAGED_LOG))
        }
        Some(Asked::Log(log)) if log.follow => Some(("follow a log", 1)),
        Some(Asked::Read(read)) if read.hook != 0 => {
            Some(("read for a harness hook without joining", HOOK_READS))
        }
        Some(
            Asked::GroupNew(msg_request::GroupNew { policy: Some(policy), .. })
            | Asked::GroupSet(msg_request::GroupSet { policy: Some(policy), .. }),
        ) if policy.delivery.is_some() || policy.may_override.is_some() => {
            Some(("keep a group's delivery", DELIVERY))
        }
        Some(Asked::GroupNew(new)) if new.paused => Some(("make a paused group", DELIVERY)),
        Some(Asked::Post(post)) if post.delivery() != crate::Delivery::Unspecified => {
            Some(("choose when to deliver a post", DELIVERY))
        }
        Some(
            Asked::Groups(_)
            | Asked::GroupNew(_)
            | Asked::GroupSet(_)
            | Asked::GroupMembers(_)
            | Asked::Pause(_)
            | Asked::Resume(_),
        ) => Some(("keep groups with a policy", 1)),
        Some(Asked::Post(post))
            if post.answering.as_ref().is_some_and(|answering| answering.answer.is_empty()) =>
        {
            Some((
                "keep an answer in words, with none of a question's answers picked",
                ANSWERS_IN_WORDS,
            ))
        }
        Some(Asked::Post(post)) if post.recommended.is_some() => {
            Some(("keep the answer a question recommends", RECOMMENDS_ANSWERS))
        }
        Some(Asked::Post(post)) if !post.options.is_empty() || post.answering.is_some() => {
            Some(("keep the answers a question offers or a reply picks", ANSWERS))
        }
        Some(Asked::GroupDelete(_)) => Some(("delete a group", 3)),
        _ => None,
    };
    match (token, verb) {
        (Some(t), Some(v)) => Some(if v.1 > t.1 { v } else { t }),
        (Some(t), None) => Some(t),
        (None, v) => v,
    }
}

pub fn implicit_addressed_post(post: &msg_request::Post) -> bool {
    post.group.is_none() && !post.to.is_empty() && post.between.is_empty()
}

/// Whether two ends speaking these versions can talk.
pub fn compatible(ours: &Version, theirs: &Version) -> bool {
    ours.major == theirs.major
}

impl std::fmt::Display for Version {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_different_minor_is_compatible_and_a_different_major_is_not() {
        let newer_minor = Version { major: PROTOCOL.major, minor: PROTOCOL.minor + 1 };
        let next_major = Version { major: PROTOCOL.major + 1, minor: 0 };
        assert!(compatible(&PROTOCOL, &newer_minor));
        assert!(compatible(&newer_minor, &PROTOCOL));
        assert!(!compatible(&PROTOCOL, &next_major));
    }

    #[test]
    fn a_daemon_older_than_a_feature_is_refused_it_and_one_naming_no_protocol_is_oldest() {
        let older = Version { major: 1, minor: HIDDEN_AND_QUIET - 1 };
        let said = too_old("the daemon", Some(&older), HIDDEN_AND_QUIET, "hide a pane", "changed");
        assert_eq!(
            said.as_deref(),
            Some(
                "the daemon speaks protocol 1.4, which cannot hide a pane, so nothing was \
                 changed. Update Zeno; a new daemon takes over from an old one when the app \
                 starts."
            )
        );
        assert!(too_old("d", Some(&PROTOCOL), HIDDEN_AND_QUIET, "hide", "changed").is_none());
        assert!(too_old("d", None, KEYS_IN_A_SEND, "press keys", "sent").is_some());
    }

    #[test]
    fn a_msg_request_carrying_a_delegated_token_needs_delegation_protocol() {
        let request = crate::MsgRequest {
            caller: Some(msg_request::Caller {
                token: Some("mdt_tok".to_string()),
                ..Default::default()
            }),
            request: Some(Asked::Read(msg_request::Read::default())),
        };
        assert_eq!(msg_needs(&request).map(|(_, minor)| minor), Some(DELEGATED_ATTACHMENTS));
    }

    #[test]
    fn an_explicit_policy_delivery_needs_a_daemon_that_keeps_it() {
        let set = |mode: crate::Delivery| crate::MsgRequest {
            caller: None,
            request: Some(Asked::GroupSet(msg_request::GroupSet {
                group: "council".to_string(),
                policy: Some(msg_request::Policy {
                    delivery: Some(mode.into()),
                    ..msg_request::Policy::default()
                }),
                ..Default::default()
            })),
        };
        for mode in [crate::Delivery::WhenIdle, crate::Delivery::Now] {
            assert_eq!(msg_needs(&set(mode)).map(|(_, minor)| minor), Some(DELIVERY));
        }
    }
}
