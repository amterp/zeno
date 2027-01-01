//! Exhaustive CLI-to-Lua and API-to-Lua parity guard.
//!
//! Every user- and agent-facing verb belongs on the daemon's shared-verb layer so the CLI,
//! `zeno_api.proto`, and Lua stay in parity by construction (`AGENTS.md`, AI-native surface).
//! These tests are exhaustive over built-in CLI subcommands, `zeno.api.Request` arms, and
//! `NavigateCanvas.Step` enum values, requiring live Lua counterparts verified in
//! `zeno_lua::reference::runtime_symbols()` or an explicit one-line justification below, and also
//! pin selected flag-driven CLI operations.

use std::collections::{BTreeMap, BTreeSet};

use prost_reflect::{DescriptorPool, Kind, MessageDescriptor};

/// CLI subcommands that map to live Lua symbol(s) in `crates/zeno-lua/src/reference.rs`.
///
/// Intentional placement differences: `zeno msg open --daemon`/`--pane` can create a conversation
/// on a named daemon or split a named pane, whereas Lua `zeno.msg.open` creates on the workstation
/// with standard `NewPlacement` options.
const CLI_TO_LUA: &[(&str, &[&str])] = &[
    ("canvas back", &["zeno.canvas.back"]),
    ("canvas emit", &["zeno.canvas.emit"]),
    ("canvas forward", &["zeno.canvas.forward"]),
    ("canvas open", &["zeno.canvas.open"]),
    ("canvas read", &["zeno.canvas.read"]),
    ("canvas reload", &["zeno.canvas.reload"]),
    ("canvas screenshot", &["zeno.canvas.screenshot"]),
    ("canvas scroll", &["zeno.canvas.scroll"]),
    ("canvas write", &["zeno.canvas.write"]),
    ("focus", &["zeno.pane.focus"]),
    ("font", &["zeno.pane.set_font_size"]),
    ("forward add", &["zeno.forward.add"]),
    ("forward list", &["zeno.forward.list"]),
    ("forward open", &["zeno.forward.open"]),
    ("forward remove", &["zeno.forward.remove"]),
    ("msg close", &["zeno.msg.close"]),
    ("msg group add", &["zeno.msg.group_add"]),
    ("msg group delete", &["zeno.msg.group_delete"]),
    ("msg group new", &["zeno.msg.group_new"]),
    ("msg group remove", &["zeno.msg.group_remove"]),
    ("msg group set", &["zeno.msg.group_set"]),
    ("msg groups", &["zeno.groups"]),
    ("msg log", &["zeno.msg.history"]),
    ("msg open", &["zeno.msg.open"]),
    ("msg pause", &["zeno.msg.pause"]),
    ("msg post", &["zeno.post"]),
    ("msg resume", &["zeno.msg.resume"]),
    ("msg who", &["zeno.group"]),
    ("open", &["zeno.open_url"]),
    ("pane adopt", &["zeno.pane.adopt"]),
    ("pane call", &["zeno.pane.call"]),
    ("pane clear", &["pane:clear"]),
    ("pane close", &["pane:close"]),
    ("pane color", &["zeno.pane.color"]),
    ("pane compact", &["pane:compact"]),
    ("pane describe", &["zeno.pane.describe"]),
    ("pane float", &["zeno.pane.move"]),
    ("pane get", &["zeno.pane.get"]),
    ("pane hide", &["zeno.pane.hide"]),
    ("pane items", &["zeno.pane.items"]),
    ("pane move", &["zeno.pane.move"]),
    ("pane new", &["zeno.pane.new"]),
    ("pane quiet", &["zeno.pane.quiet"]),
    ("pane read", &["zeno.pane.read"]),
    ("pane rename", &["zeno.pane.rename"]),
    ("pane reopen", &["zeno.pane.reopen", "zeno.pane.reopenable"]),
    ("pane resize", &["zeno.pane.resize"]),
    ("pane restart", &["zeno.pane.restart"]),
    ("pane restart-type", &["zeno.pane.restart_type"]),
    ("pane seen", &["zeno.pane.mark_seen"]),
    ("pane send", &["zeno.pane.send"]),
    ("pane set-rect", &["zeno.pane.set_rect"]),
    ("pane show", &["zeno.pane.show"]),
    ("pane tile", &["zeno.pane.move"]),
    ("pane unread", &["zeno.pane.mark_unread"]),
    ("sidebar", &["zeno.window.set_sidebar"]),
    ("tab close", &["zeno.tab.close"]),
    ("tab color", &["zeno.tab.color"]),
    ("tab focus", &["zeno.tab.focus"]),
    ("tab hide", &["zeno.tab.hide"]),
    ("tab move", &["zeno.tab.reorder"]),
    ("tab new", &["zeno.tab.new"]),
    ("tab rename", &["zeno.tab.rename"]),
    ("tab reorder", &["zeno.tab.reorder"]),
    ("ui overlay", &["ui.overlay"]),
    ("ui respond", &["ui.respond"]),
    ("window", &["zeno.windows", "zeno.panes", "zeno.tabs", "zeno.displays"]),
    ("window close", &["zeno.window.close"]),
    ("window forget", &["zeno.window.forget"]),
    ("window focus", &["zeno.window.focus"]),
    ("window list", &["zeno.windows"]),
    ("window new", &["zeno.window.new"]),
    ("window reopen", &["zeno.window.focus"]),
    ("window screenshot", &["zeno.window.screenshot"]),
    ("window set-frame", &["zeno.window.set_frame"]),
    ("zoom", &["zeno.tab.zoom", "zeno.tab.unzoom"]),
];

/// CLI subcommands that intentionally have no Lua counterpart, with a one-line justification.
const CLI_ONLY: &[(&str, &str)] = &[
    (
        "action list",
        "Host/CLI action discovery; plugins declare actions with zeno.action and coordinate via zeno.emit.",
    ),
    (
        "action run",
        "Host/CLI action invocation; plugins coordinate via zeno.emit and records rather than calling other plugins' actions.",
    ),
    ("completions", "Generates shell completion scripts for an interactive shell."),
    ("config check", "Offline validator for config.toml before saving or reloading."),
    (
        "cp",
        "Copies one file over an SSH link from the shell; Lua plugins use zeno.fs and zeno.exec on the daemon.",
    ),
    (
        "daemons",
        "Machine-level inventory of every local daemon socket (including unattached ones); Lua reads linked daemons via zeno.machines.",
    ),
    ("daemons reconnect", "Resets an SSH control master from the workstation CLI."),
    ("docs", "Prints documentation embedded in the zeno binary."),
    (
        "events",
        "Streams daemon API events to stdout for shell scripts; Lua plugins subscribe with zeno.on and zeno.watch.",
    ),
    ("harness check", "Offline validator for a harness detection manifest file."),
    (
        "harness copy-reminders",
        "Prints reminders for refreshing harness adapter copies after replacing Zeno.",
    ),
    ("harness install", "Installs a harness adapter through the harness's own CLI on the host."),
    ("harness list", "Diagnostic listing of loaded and ignored harness detection manifests."),
    ("harness refresh", "Refreshes installed harness adapter copies on the host."),
    (
        "input click",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    (
        "input drag",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    (
        "input key",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    (
        "input menu",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    (
        "input move",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    (
        "input scroll",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    (
        "input type",
        "Drives a headless Zeno under test as a mouse and keyboard would; plugins act through zeno.pane and zeno.window, never through the person's input.",
    ),
    ("lua", "CLI entrypoint that runs ad-hoc Lua code or ephemeral --watch plugins on a daemon."),
    (
        "msg ack",
        "Advances a participant's own (or @human's) read cursor; Lua plugins are not group participants.",
    ),
    (
        "msg join",
        "Joins a group as the calling participant (and can bind a pane name); Lua plugins manage membership as Zeno via zeno.msg.group_add.",
    ),
    (
        "msg leave",
        "Leaves a group as the calling participant; Lua plugins manage membership as Zeno via zeno.msg.group_remove.",
    ),
    (
        "msg read",
        "Consumes unread entries and advances the calling participant's read cursor; Lua plugins are not participants and read logs via zeno.msg.history and zeno.holding.",
    ),
    (
        "msg wait",
        "Blocks a shell command until a message arrives; Lua plugins react via zeno.on('msg.holding', ...).",
    ),
    (
        "pane capture",
        "Captures a pane screen to a fixture file for offline harness manifest replay.",
    ),
    (
        "pane compaction",
        "CLI shortcut for editing [plugins.compaction] pane settings; Lua plugins read settings via pane:config().",
    ),
    (
        "pane detect",
        "Explains harness detection rules step by step against a live pane or captured screen file.",
    ),
    (
        "pane reattach",
        "App-shell recovery that reattaches a dropped terminal bridge for a dark pane.",
    ),
    (
        "pane next-event",
        "Blocks a shell command until a pane's type tells of something; Lua plugins hear it with zeno.on(\"pane.type_event\", fn).",
    ),
    (
        "pane remove",
        "Host tab-layout repair that removes an unreachable machine's placeholder pane from a spanning tab.",
    ),
    (
        "pane wait",
        "Blocks a shell command until a pane reaches a state or context threshold; Lua plugins use zeno.on and zeno.watch_panes.",
    ),
    (
        "pkg add",
        "Package-manager command editing config.toml and fetching a pinned Git repository.",
    ),
    ("pkg fetch", "Package-manager command fetching pinned Git repositories onto the host."),
    ("pkg list", "Package-manager listing of configured and installed packages on the host."),
    ("pkg remove", "Package-manager command removing a package from config.toml and disk."),
    ("pkg update", "Package-manager command advancing pinned package commits in config.toml."),
    ("plugin check", "Offline plugin validator that runs without a daemon."),
    ("plugin disable", "Operator lifecycle control; a plugin may not disable plugins."),
    ("plugin enable", "Operator lifecycle control; a plugin may not enable plugins."),
    ("plugin forget", "Operator control clearing a plugin's durable store and state."),
    ("plugin list", "Operator inventory of loaded plugins on a daemon."),
    ("plugin logs", "Operator inspection of daemon plugin logs."),
    ("plugin reload", "Operator control reloading plugins from disk."),
    ("plugin set", "Operator control updating per-pane plugin settings from the CLI."),
    ("plugin show", "Operator inspection of one plugin's source, status, and config."),
    ("plugin status", "Operator health and budget view of loaded plugins."),
    ("plugin stop", "Operator control stopping an ephemeral `zeno lua --watch` plugin."),
    ("plugin test", "Offline Lua plugin test runner executed from the CLI."),
    ("reload", "Reloads config.toml, schedules, and plugins across the app and daemons."),
    (
        "schedule add",
        "Daemon-level persistent shell cron/one-shot job; Lua plugins use zeno.schedule durable timers.",
    ),
    ("schedule cancel", "Cancels a daemon-level shell schedule; Lua plugins use zeno.unschedule."),
    ("schedule list", "Lists daemon-level shell schedules; Lua plugins use zeno.scheduled."),
    ("schedule run", "Runs a daemon-level shell schedule immediately from the CLI."),
    ("schedule show", "Shows the last exit code and output of a daemon-level shell schedule."),
    ("telemetry clear", "Operator maintenance clearing local usage telemetry files."),
    ("telemetry export", "Operator export of local usage telemetry files."),
    ("telemetry summary", "Operator summary of local usage telemetry files."),
    ("telemetry sync", "Operator sync of local usage telemetry copies from SSH machines."),
    ("theme list", "Lists installed color themes and shadowing order for config.toml."),
    ("upgrade", "Upgrades the installed Zeno app bundle from a GitHub release."),
];

/// `zeno.api.Request` arms that map to live Lua symbol(s) in `crates/zeno-lua/src/reference.rs`.
const API_TO_LUA: &[(&str, &[&str])] = &[
    ("api.cancel", &["zeno.cancel"]),
    ("api.open_url", &["zeno.open_url"]),
    ("api.operation", &["zeno.intent"]),
    ("api.read_pane", &["zeno.pane.read"]),
    ("forward.add", &["zeno.forward.add"]),
    ("forward.list", &["zeno.forward.list"]),
    ("forward.open", &["zeno.forward.open"]),
    ("forward.remove", &["zeno.forward.remove"]),
    ("msg.group_add", &["zeno.msg.group_add"]),
    ("msg.group_delete", &["zeno.msg.group_delete"]),
    ("msg.group_new", &["zeno.msg.group_new"]),
    ("msg.group_remove", &["zeno.msg.group_remove"]),
    ("msg.group_set", &["zeno.msg.group_set"]),
    ("msg.history", &["zeno.msg.history"]),
    ("msg.pause", &["zeno.msg.pause"]),
    ("msg.post", &["zeno.post"]),
    ("msg.resume", &["zeno.msg.resume"]),
    ("msg.ring", &["zeno.ring"]),
    ("pane.adopt", &["zeno.pane.adopt"]),
    ("pane.call", &["zeno.pane.call"]),
    ("pane.clear", &["pane:clear"]),
    ("pane.close", &["pane:close"]),
    ("pane.color", &["zeno.pane.color"]),
    ("pane.compact", &["pane:compact"]),
    ("pane.describe", &["zeno.pane.describe"]),
    ("pane.get", &["zeno.pane.get"]),
    ("pane.items", &["zeno.pane.items"]),
    ("pane.navigate_canvas", &["zeno.canvas.reload", "zeno.canvas.back", "zeno.canvas.forward"]),
    ("pane.new", &["zeno.pane.new"]),
    ("pane.new_canvas", &["zeno.canvas.open"]),
    ("pane.read_canvas", &["zeno.canvas.read"]),
    ("pane.rename", &["zeno.pane.rename"]),
    ("pane.reopen", &["zeno.pane.reopen"]),
    ("pane.reopenable", &["zeno.pane.reopenable"]),
    ("pane.restart", &["zeno.pane.restart"]),
    ("pane.restart_type", &["zeno.pane.restart_type"]),
    ("pane.screenshot_canvas", &["zeno.canvas.screenshot"]),
    ("pane.scroll_canvas", &["zeno.canvas.scroll"]),
    ("pane.send", &["zeno.pane.send"]),
    ("pane.set_hidden", &["zeno.pane.hide", "zeno.pane.show"]),
    ("pane.set_quiet", &["zeno.pane.quiet"]),
    ("pane.set_seen", &["zeno.pane.mark_seen", "zeno.pane.mark_unread"]),
    ("pane.type", &["pane:type_line"]),
    ("pane.write_canvas", &["zeno.canvas.write"]),
    ("ui.put_overlay", &["ui.overlay"]),
    ("ui.remove_overlay", &["ui.remove_overlay"]),
    ("ui.respond", &["ui.respond"]),
    ("workspace.change.msg_close", &["zeno.msg.close"]),
    ("workspace.change.msg_open", &["zeno.msg.open"]),
    ("workspace.change.pane_focus", &["zeno.pane.focus"]),
    ("workspace.change.pane_move", &["zeno.pane.move"]),
    ("workspace.change.pane_resize", &["zeno.pane.resize"]),
    ("workspace.change.pane_set_font_size", &["zeno.pane.set_font_size"]),
    ("workspace.change.pane_set_rect", &["zeno.pane.set_rect"]),
    ("workspace.change.tab_close", &["zeno.tab.close"]),
    ("workspace.change.tab_color", &["zeno.tab.color"]),
    ("workspace.change.tab_focus", &["zeno.tab.focus"]),
    ("workspace.change.tab_hide", &["zeno.tab.hide"]),
    ("workspace.change.tab_new", &["zeno.tab.new"]),
    ("workspace.change.tab_rename", &["zeno.tab.rename"]),
    ("workspace.change.tab_reorder", &["zeno.tab.reorder"]),
    ("workspace.change.tab_unzoom", &["zeno.tab.unzoom"]),
    ("workspace.change.tab_zoom", &["zeno.tab.zoom"]),
    ("workspace.change.window_close", &["zeno.window.close"]),
    ("workspace.change.window_forget", &["zeno.window.forget"]),
    ("workspace.change.window_focus", &["zeno.window.focus"]),
    ("workspace.change.window_new", &["zeno.window.new"]),
    ("workspace.change.window_set_frame", &["zeno.window.set_frame"]),
    ("workspace.get", &["zeno.windows"]),
    ("workspace.screenshot_window", &["zeno.window.screenshot"]),
];

/// `zeno.api.Request` arms that intentionally have no Lua counterpart, with a one-line reason.
const API_ONLY: &[(&str, &str)] = &[
    (
        "api.subscribe",
        "Streaming connection primitive for external API clients; Lua plugins receive snapshots and events via zeno.on, zeno.watch, and snapshot readers.",
    ),
    (
        "msg.ack",
        "Lets external API clients (such as the phone client) acknowledge @human posts; Lua plugins observe msg.answered and msg.read instead.",
    ),
    (
        "pane.next_event",
        "Waits for what a pane's type tells of; Lua plugins hear it with zeno.on(\"pane.type_event\", fn).",
    ),
    (
        "plugin.list_actions",
        "Host/CLI action discovery for omni bar and `zeno action list`; plugins declare actions with zeno.action.",
    ),
    (
        "plugin.run_action",
        "Host/CLI action invocation; plugins coordinate via zeno.emit and records rather than invoking another plugin's action directly.",
    ),
    (
        "plugin.run_command",
        "Host/CLI dispatch for plugin-registered CLI commands declared with zeno.command.",
    ),
    (
        "ui.ack_submission",
        "External API overlay-publisher acknowledgment of a human submission; Lua plugins receive responses directly via ui.feedback events.",
    ),
];

/// Selected flag-driven CLI operations that share a parent subcommand, pinned to their Lua
/// counterpart(s).
const CLI_FLAG_OPERATIONS: &[(&[&str], &str, &[&str])] = &[
    (&["pane", "reopen"], "list", &["zeno.pane.reopenable"]),
    (&["pane", "hide"], "helpers-of", &["zeno.pane.hide", "zeno.panes"]),
    (&["pane", "show"], "helpers-of", &["zeno.pane.show", "zeno.panes"]),
    (&["zoom"], "add", &["zeno.tab.zoom"]),
    (&["zoom"], "remove", &["zeno.tab.zoom"]),
    (&["zoom"], "off", &["zeno.tab.unzoom"]),
];

/// `zeno.api.NavigateCanvas.Step` values mapped 1:1 to their Lua functions.
const NAVIGATE_CANVAS_STEPS: &[(&str, &str)] = &[
    ("STEP_RELOAD", "zeno.canvas.reload"),
    ("STEP_BACK", "zeno.canvas.back"),
    ("STEP_FORWARD", "zeno.canvas.forward"),
];

fn collect_cli_commands(
    command: &clap::Command,
    path: &mut Vec<String>,
    out: &mut BTreeSet<String>,
) {
    let subs: Vec<_> = command.get_subcommands().filter(|sub| sub.get_name() != "help").collect();
    if !path.is_empty() && (subs.is_empty() || !command.is_subcommand_required_set()) {
        out.insert(path.join(" "));
    }
    for sub in subs {
        path.push(sub.get_name().to_owned());
        collect_cli_commands(sub, path, out);
        path.pop();
    }
}

fn find_cli_command<'a>(root: &'a clap::Command, path: &[&str]) -> Option<&'a clap::Command> {
    let mut current = root;
    for &part in path {
        current = current.get_subcommands().find(|sub| sub.get_name() == part)?;
    }
    Some(current)
}

fn collect_api_requests(message: &MessageDescriptor, prefix: &str, out: &mut BTreeSet<String>) {
    let Some(oneof) = message.oneofs().find(|oneof| oneof.name() == "request") else {
        if !prefix.is_empty() {
            out.insert(prefix.to_owned());
        }
        return;
    };
    for field in oneof.fields() {
        let next = if prefix.is_empty() {
            field.name().to_owned()
        } else {
            format!("{prefix}.{}", field.name())
        };
        if let Kind::Message(child) = field.kind()
            && child.oneofs().any(|oneof| oneof.name() == "request")
        {
            collect_api_requests(&child, &next, out);
        } else {
            out.insert(next);
        }
    }
}

fn verify_surface(
    surface_name: &str,
    actual: &BTreeSet<String>,
    mapped: &[(&str, &[&str])],
    excluded: &[(&str, &str)],
) {
    let lua_symbols = zeno_lua::reference::runtime_symbols();
    let mut mapped_by_item = BTreeMap::new();
    for &(item, symbols) in mapped {
        assert!(!symbols.is_empty(), "{surface_name}: `{item}` must name at least one Lua symbol");
        assert!(
            mapped_by_item.insert(item, symbols).is_none(),
            "{surface_name}: duplicate mapped entry `{item}`"
        );
        for &lua in symbols {
            assert!(
                lua_symbols.contains(lua),
                "{surface_name}: `{item}` maps to `{lua}`, which is not in \
                 zeno_lua::reference::runtime_symbols()"
            );
        }
    }

    let mut excluded_by_item = BTreeMap::new();
    for &(item, why) in excluded {
        assert!(
            excluded_by_item.insert(item, why).is_none(),
            "{surface_name}: duplicate excluded entry `{item}`"
        );
        assert!(
            !mapped_by_item.contains_key(item),
            "{surface_name}: `{item}` is listed in both mapped and excluded tables"
        );
        assert!(
            !why.trim().is_empty(),
            "{surface_name}: excluded entry `{item}` needs a one-line justification"
        );
    }

    let missing: Vec<_> = actual
        .iter()
        .filter(|item| {
            !mapped_by_item.contains_key(item.as_str())
                && !excluded_by_item.contains_key(item.as_str())
        })
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "{surface_name}: uncovered items lack a Lua counterpart in crates/zeno-lua/src/reference.rs \
         (or an explicit justification in crates/zeno-cli/src/parity.rs): {missing:?}"
    );

    let stale: Vec<_> = mapped_by_item
        .keys()
        .chain(excluded_by_item.keys())
        .filter(|&&item| !actual.contains(item))
        .copied()
        .collect();
    assert!(
        stale.is_empty(),
        "{surface_name}: stale entries no longer exist in the live surface: {stale:?}"
    );
}

#[test]
fn every_cli_subcommand_has_a_lua_counterpart_or_reason() {
    let mut cli = BTreeSet::new();
    collect_cli_commands(&crate::args::grammar(), &mut Vec::new(), &mut cli);
    assert!(cli.len() > 100, "unexpectedly few CLI subcommands: {}", cli.len());
    verify_surface("CLI", &cli, CLI_TO_LUA, CLI_ONLY);
}

#[test]
fn every_api_request_has_a_lua_counterpart_or_reason() {
    let pool = DescriptorPool::decode(zeno_api::DESCRIPTOR_SET).expect("api descriptors");
    let request = pool.get_message_by_name("zeno.api.Request").expect("zeno.api.Request");
    let mut api = BTreeSet::new();
    collect_api_requests(&request, "", &mut api);
    assert!(api.len() > 50, "unexpectedly few API requests: {}", api.len());
    verify_surface("zeno.api.Request", &api, API_TO_LUA, API_ONLY);
}

#[test]
fn distinct_flag_and_enum_operations_stay_accounted_for() {
    let lua_symbols = zeno_lua::reference::runtime_symbols();
    let grammar = crate::args::grammar();
    for &(path, flag, symbols) in CLI_FLAG_OPERATIONS {
        let cmd = find_cli_command(&grammar, path)
            .unwrap_or_else(|| panic!("CLI command `{}` disappeared", path.join(" ")));
        let has_flag = cmd.get_arguments().any(|arg| arg.get_long() == Some(flag));
        assert!(has_flag, "CLI command `{}` no longer has `--{flag}`", path.join(" "));
        for &lua in symbols {
            assert!(
                lua_symbols.contains(lua),
                "CLI `{} --{flag}` maps to `{lua}`, which is not in runtime_symbols()",
                path.join(" ")
            );
        }
    }

    let pool = DescriptorPool::decode(zeno_api::DESCRIPTOR_SET).expect("api descriptors");
    let step_enum = pool
        .get_enum_by_name("zeno.api.NavigateCanvas.Step")
        .expect("zeno.api.NavigateCanvas.Step");
    let actual: BTreeSet<String> = step_enum
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| value.name().to_owned())
        .collect();
    let expected: BTreeSet<String> =
        NAVIGATE_CANVAS_STEPS.iter().map(|&(step, _)| step.to_owned()).collect();
    assert_eq!(actual, expected, "NavigateCanvas.Step values changed; update Lua parity mapping");
    for &(_, lua) in NAVIGATE_CANVAS_STEPS {
        assert!(lua_symbols.contains(lua), "missing Lua symbol `{lua}`");
    }
}
