//! Plugins beside one that is stuck (`docs/pane-types.md`, section 10): each runs its code in a Lua
//! state of its own, so the others hear events, run their timers and answer actions meanwhile.

use std::path::PathBuf;

use crate::plugins::{run_action, said_json, saved_when};
use crate::support::*;

const STUCK_MANIFEST: &str = "name = \"stuck\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";

/// Reads a file for the pane named `stick`, and writes down each pane it hears of once it can.
const STUCK_INIT: &str = r#"
zeno.on("pane.opened", function(ev)
  if ev.pane == "stick" then zeno.store:set("read", zeno.fs.read("~/disk").content) end
  zeno.store:set("opened:" .. ev.pane, true)
end)
"#;

const BYSTANDER_MANIFEST: &str = "name = \"bystander\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";

const BYSTANDER_INIT: &str = r#"
local ticks = 0
zeno.every("50ms", function() ticks = ticks + 1 end)
zeno.on("pane.opened", function(ev) zeno.store:set("opened:" .. ev.pane, ticks) end)
zeno.action("ticks", { title = "Ticks" }, function() return { json = ticks } end)
"#;

/// A file in the daemon's home whose reader waits, as on a disk that does not answer, until it is
/// released.
pub(crate) struct HeldFile(PathBuf);

impl HeldFile {
    pub(crate) fn new(daemon: &Daemon, name: &str) -> HeldFile {
        let file = daemon.root().join("home").join(name);
        let hold = file.with_added_extension("hold");
        std::fs::write(file, "contents").unwrap();
        std::fs::write(&hold, "").unwrap();
        HeldFile(hold)
    }

    pub(crate) fn until_read(&self) {
        until_some("the file to be read", || {
            (std::fs::read(&self.0).ok()? == b"held").then_some(())
        });
    }

    pub(crate) fn release(self) {
        std::fs::remove_file(self.0).unwrap();
    }
}

/// A daemon whose plugin `stuck` waits for the file returned.
fn beside_a_stuck_plugin() -> (Daemon, HeldFile) {
    let stuck: &[(&str, &str)] = &[("plugin.toml", STUCK_MANIFEST), ("init.lua", STUCK_INIT)];
    let bystander: &[(&str, &str)] =
        &[("plugin.toml", BYSTANDER_MANIFEST), ("init.lua", BYSTANDER_INIT)];
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("stuck", stuck), ("bystander", bystander)],
    );
    let disk = HeldFile::new(&daemon, "disk");
    make(&mut daemon.connect(), create("stick", in_new_tab("t1")));
    disk.until_read();
    (daemon, disk)
}

#[test]
fn a_plugin_stuck_in_a_file_read_holds_up_no_other_plugins_listeners() {
    let (daemon, disk) = beside_a_stuck_plugin();
    make(&mut daemon.connect(), create("work", in_new_tab("t2")));
    saved_when(&daemon, "bystander", "the other plugin to hear of the pane", |saved| {
        saved["global"]["opened:work"].is_number()
    });

    disk.release();
    let saved = saved_when(&daemon, "stuck", "the stuck plugin to catch up", |saved| {
        saved["global"]["opened:work"] == true
    });
    assert_eq!(saved["global"]["read"], "contents");
}

#[test]
fn a_plugin_stuck_in_a_file_read_holds_up_no_other_plugins_actions_or_timers() {
    let (daemon, _disk) = beside_a_stuck_plugin();
    let mut api = daemon.api();
    let mut ticks = || said_json(&api.ask(run_action("bystander.ticks", None, None))).as_u64();
    let first = ticks().expect("a count");
    until_some("the other plugin's timer to run again", || (ticks()? > first).then_some(()));
}
