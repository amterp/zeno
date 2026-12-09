use muster::proto::{Request, Response, Startup, request, response};
use muster_harness::{Daemon, until};
use prost::Message;

/// Launches with a config that turns refreshing at launch on, and a CLI that writes down what it
/// was asked and succeeds or fails; returns the log line the refresh left.
fn launch_refresh(fails: bool) -> serde_json::Value {
    let daemon = Daemon::start_built();
    let config = daemon.muster_config_with("refresh_adapters_at_launch = true");
    let scratch = config.with_file_name("adapter-refresh");
    std::fs::create_dir_all(&scratch).unwrap();
    let cli = scratch.join("muster");
    let invoked = scratch.join("invoked");
    let log = scratch.join("run.jsonl");
    let finish = if fails {
        "echo 'Codex marketplace query timed out' >&2; exit 1"
    } else {
        "echo 'Codex plugin matches this Muster'"
    };
    muster_harness::write_script(
        &cli,
        &format!("printf '%s' \"$*\" > '{}'\n{finish}\n", invoked.display()),
    );
    let request = Request {
        payload: Some(request::Payload::Startup(Startup {
            config_path: config.display().to_string(),
            commands_path: scratch.display().to_string(),
            log_path: log.display().to_string(),
            ..Startup::default()
        })),
        ..Request::default()
    };
    let answered = Response::decode(muster::dispatch(&request.encode_to_vec()).as_slice()).unwrap();
    assert!(matches!(answered.payload, Some(response::Payload::Ok(_))), "{answered:?}");
    let event = if fails { "adapter.refresh.failed" } else { "adapter.refresh.finished" };
    let mut recorded = None;
    until(
        "startup logs its adapter refresh outcome",
        || {
            recorded = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|line| line["event"] == event);
            recorded.is_some()
        },
        || std::fs::read_to_string(&log).unwrap_or_default(),
    );
    assert_eq!(std::fs::read_to_string(invoked).unwrap(), "harness refresh --auto --login");
    recorded.unwrap()
}

#[test]
fn startup_refreshes_adapters_and_logs_the_outcome() {
    let _turn = muster::testing::fresh_session();
    let record = launch_refresh(false);
    assert_eq!(record["level"], "info");
    assert_eq!(record["outcome"], "Codex plugin matches this Muster");
}

#[test]
fn a_failed_adapter_refresh_warns_with_its_impact_and_fix() {
    let _turn = muster::testing::fresh_session();
    let record = launch_refresh(true);
    assert_eq!(record["level"], "warn");
    assert!(record["reason"].as_str().unwrap().contains("Codex marketplace query timed out"));
    assert!(record["impact"].as_str().unwrap().contains("old"));
    assert!(record["fix"].as_str().unwrap().contains("muster harness refresh <harness>"));
}

/// Refreshing at launch runs programs a harness directory ships, so a config that does not ask
/// for it gets none.
#[test]
fn startup_refreshes_nothing_unless_the_config_asks() {
    let _turn = muster::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.muster_config_with(
        "[packages.sample]\nsource = \"/nowhere\"\n\
         commit = \"0123456789abcdef0123456789abcdef01234567\"\nauto_update = true\n",
    );
    let scratch = config.with_file_name("adapter-refresh");
    std::fs::create_dir_all(&scratch).unwrap();
    let invoked = scratch.join("invoked");
    let cli = scratch.join("muster");
    muster_harness::write_script(
        &cli,
        &format!("printf '%s\\n' \"$*\" >> '{}'\n", invoked.display()),
    );
    let log = scratch.join("run.jsonl");
    let request = Request {
        payload: Some(request::Payload::Startup(Startup {
            config_path: config.display().to_string(),
            commands_path: scratch.display().to_string(),
            log_path: log.display().to_string(),
            ..Startup::default()
        })),
        ..Request::default()
    };
    let answered = Response::decode(muster::dispatch(&request.encode_to_vec()).as_slice()).unwrap();
    assert!(matches!(answered.payload, Some(response::Payload::Ok(_))), "{answered:?}");
    until(
        "startup to update packages",
        || std::fs::read_to_string(&log).unwrap_or_default().contains("package.update.finished"),
        || std::fs::read_to_string(&log).unwrap_or_default(),
    );
    assert_eq!(
        std::fs::read_to_string(&invoked).unwrap(),
        "pkg update --auto\n",
        "the CLI was run with refreshing at launch off"
    );
    // The thread that says it is updating packages says first that it is refreshing adapters.
    assert!(!std::fs::read_to_string(&log).unwrap().contains("adapter.refresh"));
}

/// With both launch jobs asked for, the package update has finished before the adapter refresh
/// starts, so the refresh reads the harness directories the update left in use.
#[test]
fn startup_finishes_the_package_update_before_refreshing_adapters() {
    let _turn = muster::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.muster_config_with(
        "refresh_adapters_at_launch = true\n[packages.sample]\nsource = \"/nowhere\"\n\
         commit = \"0123456789abcdef0123456789abcdef01234567\"\nauto_update = true\n",
    );
    let scratch = config.with_file_name("adapter-refresh");
    std::fs::create_dir_all(&scratch).unwrap();
    let invoked = scratch.join("invoked");
    muster_harness::write_script(
        &scratch.join("muster"),
        &format!(
            "printf 'start %s\\n' \"$*\" >> '{log}'\n\
             case \"$1\" in pkg) sleep 0.3 ;; esac\n\
             printf 'end %s\\n' \"$*\" >> '{log}'\n",
            log = invoked.display()
        ),
    );
    let log = scratch.join("run.jsonl");
    let request = Request {
        payload: Some(request::Payload::Startup(Startup {
            config_path: config.display().to_string(),
            commands_path: scratch.display().to_string(),
            log_path: log.display().to_string(),
            ..Startup::default()
        })),
        ..Request::default()
    };
    let answered = Response::decode(muster::dispatch(&request.encode_to_vec()).as_slice()).unwrap();
    assert!(matches!(answered.payload, Some(response::Payload::Ok(_))), "{answered:?}");
    until(
        "startup to refresh adapters",
        || std::fs::read_to_string(&log).unwrap_or_default().contains("adapter.refresh.finished"),
        || std::fs::read_to_string(&log).unwrap_or_default(),
    );
    assert_eq!(
        std::fs::read_to_string(&invoked).unwrap(),
        "start pkg update --auto\nend pkg update --auto\n\
         start harness refresh --auto --login\nend harness refresh --auto --login\n"
    );
}
