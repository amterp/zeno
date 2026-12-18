//! `[callsigns]` in the config file: saving it reaches the daemon without a restart, and a pane
//! already open keeps its callsign.

use zeno::proto::{ReloadConfig, request, response};
use zeno_core::callsigns::CALLSIGNS;
use zeno_daemon_proto as proto;
use zeno_harness::requests::snapshot;
use zeno_harness::{Daemon, until};

use crate::canvas::{answer, start};

fn reload(config: &std::path::Path, file: &str) {
    std::fs::write(config, file).unwrap();
    let reloaded = answer(request::Payload::ReloadConfig(ReloadConfig::default()), "");
    assert!(matches!(reloaded, response::Payload::Ok(_)), "{reloaded:?}");
}

#[test]
fn a_saved_callsign_pool_reaches_the_daemon_and_renames_no_pane() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    start(&config);
    let mut control = daemon.connect();
    let callsigns = |control: &mut zeno_harness::Control| {
        let held = snapshot(control);
        let pool = held.settings.and_then(|settings| settings.callsign_pool);
        let words: Vec<String> = held.panes.into_iter().filter_map(|pane| pane.callsign).collect();
        (pool, words)
    };
    let (_, open) = callsigns(&mut control);
    assert_eq!(open.len(), 1, "{open:?}");

    let excluded: Vec<String> = CALLSIGNS.iter().map(|word| format!("{word:?}")).collect();
    let pool = format!("[callsigns]\nadd = [\"milo\"]\nexclude = [{}]\n", excluded.join(", "));
    reload(&config, &format!("{base}\n{pool}"));
    let wanted = proto::SetCallsignPool {
        add: vec!["milo".to_string()],
        exclude: CALLSIGNS.iter().map(|word| (*word).to_string()).collect(),
    };
    until(
        "the pool to reach the daemon",
        || callsigns(&mut control).0.as_ref() == Some(&wanted),
        String::new,
    );
    assert_eq!(callsigns(&mut control).1, open, "an open pane was renamed");

    reload(&config, &base);
    until("the built-in words again", || callsigns(&mut control).0.is_none(), String::new);
}
