use std::path::Path;
use std::sync::Mutex;

use super::{
    Finally, LAUNCH_PATIENCE, a_devenv_shell_with_config, a_tab_on_the_devenv, assert_ok, devenv,
    dialed, on_devenv, over_ssh, read_pane, request, response, scratch_home, type_into,
    until_shows, until_within,
};

use prost::Message;
use zeno::proto::{ClosePane, Event, ReloadConfig, ReopenPane, event};
use zeno_daemon_proto as daemon;
use zeno_daemon_proto::session_request::{ListPlugins, Request as SessionRequest};
use zeno_harness::{Control, requests};

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn lua_from_a_devenv_pane_reaches_both_daemons_and_owns_its_watch() {
    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell_with_config(
        &home,
        &host,
        &options,
        "lua.jsonl",
        "reopen_closed_minutes = 0\n\n[[daemon]]\nid = \"local\"\n",
    );

    let lua = "local ctx = ...; return zeno.machine.home .. '|' .. (ctx.pane or '-')";
    let workstation_home = std::env::var("HOME").expect("the workstation has a home");
    let remote_home = over_ssh(&host, &options, "printenv HOME");
    assert_ne!(workstation_home, remote_home.trim());
    for (label, flags, expected) in [
        ("LUA_DEFAULT", "", format!("{workstation_home}|-")),
        ("LUA_DAEMON", "--daemon devenv", format!("{}|{pane}", remote_home.trim())),
        ("LUA_HERE", "--here", format!("{}|{pane}", remote_home.trim())),
    ] {
        let command = format!("~/.zeno/bin/zeno lua {flags} -e {}", zeno_ssh::quoted(lua));
        let (output, status) = shell_result(&socket, &pane, label, &command);
        assert_eq!(status, 0, "{command}: {output}");
        assert_eq!(output, expected, "{command}");
    }

    let mut local = Control::connect(&daemon::install::socket_path(&home));
    let watch = "ssh_watch";
    let (output, status) = shell_result(
        &socket,
        &pane,
        "LUA_WATCH",
        "~/.zeno/bin/zeno lua --watch --name ssh_watch -e 'zeno.on(\"pane.opened\", function() end)'",
    );
    assert_eq!(status, 0, "{output}");
    let registered = plugins(&mut local);
    let report = registered.iter().find(|report| report.name == watch).expect("watch registered");
    assert_eq!(report.owner_pane, pane);
    assert_eq!(report.source(), daemon::PluginSourceKind::Ephemeral);

    assert_ok(&dialed(
        &socket,
        request::Payload::ClosePane(ClosePane {
            daemon_id: "devenv".into(),
            pane_id: pane,
            ..Default::default()
        }),
    ));
    until_within(
        "the workstation watcher to leave when the devenv pane closes for good",
        LAUNCH_PATIENCE,
        || plugins(&mut local).iter().all(|report| report.name != watch),
        || format!("The window's log is {}", home.join("lua.jsonl").display()),
    );
}

fn plugins(control: &mut Control) -> Vec<daemon::PluginReport> {
    let service = daemon::request::Service::Session(daemon::SessionRequest {
        request: Some(SessionRequest::ListPlugins(ListPlugins {})),
    });
    match requests::expect(control, service, daemon::Outcome::Done).answer.detail {
        Some(daemon::answer::Detail::Plugins(plugins)) => plugins.plugins,
        other => panic!("ListPlugins answered {other:?}"),
    }
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_reopened_devenv_shell_keeps_browser_routing_and_new_shells_get_the_config() {
    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let log = home.join("shell-effects.jsonl");
    let (socket, pane, _stopped) = a_devenv_shell_with_config(
        &home,
        &host,
        &options,
        "shell-effects.jsonl",
        "clipboard_write = \"allow\"",
    );
    EFFECTS.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(effect_seen));
    let _callback = Finally(Box::new(|| zeno::ffi::zeno_set_event_callback(None)));

    assert_ok(&dialed(
        &socket,
        request::Payload::ClosePane(ClosePane {
            daemon_id: "devenv".into(),
            pane_id: pane.clone(),
            ..Default::default()
        }),
    ));
    let reopened = dialed(
        &socket,
        request::Payload::ReopenPane(ReopenPane { pane: pane.clone(), take_focus: true }),
    );
    assert!(
        matches!(reopened.payload, Some(response::Payload::Reopened(ref reopened))
            if reopened.pane_id == pane && reopened.daemon_id == "devenv"),
        "{reopened:?}"
    );
    until_shows(&socket, &log, "the reopened remote pane", |window| {
        on_devenv(window).contains(&pane)
    });

    let url = "https://example.invalid/after-reopen";
    let checked_browser = format!("test \"$BROWSER\" = zeno-open && \"$BROWSER\" '{url}'");
    checked_shell(&socket, &pane, "REOPEN_BROWSER", &checked_browser);
    await_effect("the reopened shell's browser request", |effect| {
        matches!(effect, event::Payload::OpenUrlRequested(opened)
            if opened.daemon_id == "devenv" && opened.pane_id == pane && opened.url == url)
    });
    type_into(&socket, &pane, r"printf '\033]52;c;c3NoLWNsaXBib2FyZA==\007'");
    await_effect("the SSH clipboard write", |effect| {
        matches!(effect, event::Payload::ClipboardWrite(write)
            if write.daemon_id == "devenv" && write.pane_id == pane && write.text == "ssh-clipboard")
    });
    type_into(&socket, &pane, r"printf '\033]9;ssh body\007'");
    await_effect("the OSC 9 notification", |effect| {
        matches!(effect, event::Payload::AttentionChanged(note)
            if note.daemon_id == "devenv" && note.pane_id == pane && note.state == "notified"
                && note.note_title.is_empty() && note.note_body == "ssh body")
    });

    let config = home.join("config.toml");
    let old = std::fs::read_to_string(&config).unwrap();
    std::fs::write(config, format!("{old}\n[shell]\ncommand = \"/bin/dash\"\n")).unwrap();
    assert_ok(&dialed(&socket, request::Payload::ReloadConfig(ReloadConfig::default())));
    let (new, _) = a_tab_on_the_devenv(&socket, &log);
    assert_eq!(
        checked_shell(&socket, &new, "CONFIGURED_SHELL", "readlink /proc/$$/exe"),
        "/usr/bin/dash"
    );
    type_into(&socket, &new, r"printf '\033]777;notify;ssh title;titled body\007'");
    await_effect("the OSC 777 notification", |effect| {
        matches!(effect, event::Payload::AttentionChanged(note)
            if note.daemon_id == "devenv" && note.pane_id == new && note.state == "notified"
                && note.note_title == "ssh title" && note.note_body == "titled body")
    });
}

const ACTION: &str = r#"
zeno.action("where", { title = "Where did it run?", pane = "required" }, function(ctx)
  return zeno.machine.home .. "|" .. ctx.pane.pane
end)
"#;

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn cli_in_a_devenv_pane_reaches_plugins_actions_daemons_and_schedules() {
    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    std::fs::write(home.join("init.lua"), ACTION).unwrap();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell_with_config(
        &home,
        &host,
        &options,
        "remote-cli.jsonl",
        "[[daemon]]\nid = \"local\"",
    );
    let zeno = "~/.zeno/bin/zeno";
    let plugins =
        checked_shell(&socket, &pane, "SSH_PLUGINS", &format!("{zeno} plugin status user"));
    assert!(plugins.contains(&format!("{host}\nuser  running · init.lua")), "{plugins}");
    let remote_home = over_ssh(&host, &options, "printenv HOME");
    assert_eq!(
        checked_shell(
            &socket,
            &pane,
            "SSH_ACTION",
            &format!("{zeno} action run user.where --daemon devenv --pane \"$ZENO_PANE\""),
        ),
        format!("{}|{pane}", remote_home.trim()),
    );

    let daemons = checked_shell(&socket, &pane, "SSH_DAEMONS", &format!("{zeno} daemons"));
    let local_socket = daemon::install::socket_path(&home).display().to_string();
    assert!(daemons.lines().collect::<String>().contains(&local_socket), "{daemons}");

    let schedule = format!("ssh-fixture-{}", std::process::id());
    checked_shell(
        &socket,
        &pane,
        "SSH_SCHEDULE_ADD",
        &format!("{zeno} schedule add --in 1h --id {schedule} -- /usr/bin/true"),
    );
    let shown = checked_shell(
        &socket,
        &pane,
        "SSH_SCHEDULE_SHOW",
        &format!("{zeno} schedule show {schedule} --daemon devenv"),
    );
    checked_shell(
        &socket,
        &pane,
        "SSH_SCHEDULE_CANCEL",
        &format!("{zeno} schedule cancel {schedule} --daemon devenv"),
    );
    assert!(shown.lines().any(|line| line == format!("daemon: {host}")), "{shown}");

    // File copy needs the coordinator's local SSH master. Its refusal still tells a program
    // running on the devenv why it cannot copy.
    let (refused, status) = shell_result(
        &socket,
        &pane,
        "SSH_COPY",
        &format!("{zeno} cp devenv:/etc/hostname \"$HOME/{schedule}-copy\""),
    );
    assert_eq!(status, 1, "{refused}");
    assert!(refused.contains("no configured SSH link named devenv"), "{refused}");
    checked_shell(&socket, &pane, "SSH_NO_COPY", &format!("test ! -e \"$HOME/{schedule}-copy\""));
}

static EFFECTS: Mutex<Vec<event::Payload>> = Mutex::new(Vec::new());

extern "C" fn effect_seen(bytes: *const u8, len: usize) {
    // SAFETY: the callback's buffer holds len readable bytes until it returns.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("an event this build can decode");
    if let Some(
        payload @ (event::Payload::AttentionChanged(_)
        | event::Payload::ClipboardWrite(_)
        | event::Payload::OpenUrlRequested(_)),
    ) = event.payload
    {
        EFFECTS.lock().unwrap().push(payload);
    }
}

fn await_effect(label: &str, matches: impl Fn(&event::Payload) -> bool) {
    until_within(
        label,
        LAUNCH_PATIENCE,
        || EFFECTS.lock().unwrap().iter().any(&matches),
        || format!("The window heard {:?}", EFFECTS.lock().unwrap()),
    );
}

pub(super) fn checked_shell(socket: &Path, pane: &str, label: &str, command: &str) -> String {
    let (output, status) = shell_result(socket, pane, label, command);
    assert_eq!(status, 0, "{command}: {output}");
    output
}

pub(super) fn shell_result(socket: &Path, pane: &str, label: &str, command: &str) -> (String, i32) {
    let end = format!("{label}_EXIT=");
    type_into(
        socket,
        pane,
        &format!("printf '\\n%s\\n' '{label}'; {command}; printf '\\n%s%s\\n' '{end}' \"$?\""),
    );
    let mut result = None;
    until_within(
        &format!("{label} to finish in the devenv pane"),
        LAUNCH_PATIENCE,
        || {
            let screen = read_pane(socket, pane);
            let mut lines = screen.lines().map(str::trim);
            if !lines.any(|line| line == label) {
                return false;
            }
            let mut output = Vec::new();
            for line in lines {
                if let Some(status) = line.strip_prefix(&end) {
                    result = Some((output.join("\n").trim().to_owned(), status.parse().unwrap()));
                    break;
                }
                output.push(line);
            }
            result.is_some()
        },
        || read_pane(socket, pane),
    );
    result.expect("the pane printed a completion marker")
}
