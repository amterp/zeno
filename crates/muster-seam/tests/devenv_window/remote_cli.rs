use std::path::Path;

use super::{
    LAUNCH_PATIENCE, a_devenv_shell_with_config, assert_ok, devenv, dialed, over_ssh, read_pane,
    request, scratch_home, type_into, until_within,
};

use muster_daemon_proto as daemon;
use muster_daemon_proto::session_request::{ListPlugins, Request as SessionRequest};
use muster_harness::{Control, requests};

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn lua_from_a_devenv_pane_reaches_both_daemons_and_owns_its_watch() {
    let _turn = muster::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell_with_config(
        &home,
        &host,
        &options,
        "lua.jsonl",
        "reopen_closed_minutes = 0\n\n[[daemon]]\nid = \"local\"\n",
    );

    let lua = "local ctx = ...; return muster.machine.home .. '|' .. (ctx.pane or '-')";
    let workstation_home = std::env::var("HOME").expect("the workstation has a home");
    let remote_home = over_ssh(&host, &options, "printenv HOME");
    assert_ne!(workstation_home, remote_home.trim());
    for (label, flags, expected) in [
        ("LUA_DEFAULT", "", format!("{workstation_home}|-")),
        ("LUA_DAEMON", "--daemon devenv", format!("{}|{pane}", remote_home.trim())),
        ("LUA_HERE", "--here", format!("{}|{pane}", remote_home.trim())),
    ] {
        let command = format!("~/.muster/bin/muster lua {flags} -e {}", muster_ssh::quoted(lua));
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
        "~/.muster/bin/muster lua --watch --name ssh_watch -e 'muster.on(\"pane.opened\", function() end)'",
    );
    assert_eq!(status, 0, "{output}");
    let registered = plugins(&mut local);
    let report = registered.iter().find(|report| report.name == watch).expect("watch registered");
    assert_eq!(report.owner_pane, pane);
    assert_eq!(report.source(), daemon::PluginSourceKind::Ephemeral);

    assert_ok(&dialed(
        &socket,
        request::Payload::ClosePane(muster::proto::ClosePane {
            daemon_id: "devenv".into(),
            pane_id: pane,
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
