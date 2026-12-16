//! End-to-end tests for `zeno open <url>` and the `BROWSER=zeno-open` shim.

use std::os::unix::fs::symlink;
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    Event, OpenUrlRequested, OpenWindow, ReadWindow, Request, Response, Startup, event, request,
};
use zeno_harness::requests::{create, in_new_tab, make};
use zeno_harness::{Daemon, until, until_some};

static OPENED: Mutex<Vec<OpenUrlRequested>> = Mutex::new(Vec::new());

extern "C" fn capture(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("valid Event");
    if let Some(event::Payload::OpenUrlRequested(asked)) = event.payload {
        OPENED.lock().expect("event log poisoned").push(asked);
    }
}

fn dispatch_local(payload: request::Payload) -> Response {
    let bytes =
        zeno::dispatch(&Request { payload: Some(payload), ..Request::default() }.encode_to_vec());
    Response::decode(bytes.as_slice()).expect("valid Response")
}

fn run_cli(bin: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("cli runs")
}

#[test]
fn zeno_open_and_zeno_open_shim_reach_the_attached_window_and_refuse_unsafe_urls() {
    let _turn = zeno::testing::fresh_session();
    OPENED.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(capture));

    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let socket = daemon.root().join("command.sock");
    let log = daemon.root().join("run.jsonl");

    dispatch_local(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        command_socket_path: socket.to_string_lossy().into_owned(),
        log_path: log.to_string_lossy().into_owned(),
        ..Startup::default()
    }));
    dispatch_local(request::Payload::OpenWindow(OpenWindow::default()));

    until(
        "p1 in window",
        || {
            let reply = dispatch_local(request::Payload::ReadWindow(ReadWindow::default()));
            matches!(
                reply.payload,
                Some(zeno::proto::response::Payload::Window(window))
                    if window.daemons.iter().any(|d| d.panes > 0)
            )
        },
        || "window mirror empty".to_string(),
    );

    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_zeno"));
    let sock_str = socket.to_string_lossy().into_owned();
    let home_str = daemon.root().join("home").to_string_lossy().into_owned();
    let base_env =
        [("HOME", home_str.as_str()), ("ZENO_SOCKET", sock_str.as_str()), ("ZENO_PANE", "p1")];

    // 1. Valid https URL via `zeno open`.
    let ok = run_cli(cli, &["open", "https://example.com/auth?token=secret123"], &base_env);
    assert!(ok.status.success(), "stderr: {}", String::from_utf8_lossy(&ok.stderr));
    assert!(ok.stdout.is_empty(), "plain `zeno open` should stay quiet for $BROWSER");

    // 2. Valid http URL via `--json`.
    let ok_json = run_cli(cli, &["open", "--json", "http://localhost:3000/cb"], &base_env);
    assert!(ok_json.status.success(), "stderr: {}", String::from_utf8_lossy(&ok_json.stderr));
    assert_eq!(String::from_utf8_lossy(&ok_json.stdout).trim(), r#"{"ok":true}"#);

    // 3. Symlinked `zeno-open` (argv[0] dispatch) works and blocks option injection.
    let bin_dir = daemon.root().join("home/.zeno/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let zeno_link = bin_dir.join("zeno");
    let open_link = bin_dir.join("zeno-open");
    symlink(cli, &zeno_link).unwrap();
    symlink(cli, &open_link).unwrap();

    let via_symlink = run_cli(&open_link, &["https://docs.rs/zeno"], &base_env);
    assert!(
        via_symlink.status.success(),
        "zeno-open symlink failed: {}",
        String::from_utf8_lossy(&via_symlink.stderr)
    );
    let injected = run_cli(&open_link, &["--socket", "/tmp/evil.sock"], &base_env);
    assert!(!injected.status.success(), "zeno-open must refuse flag-like args");

    // 4. Shell wrapper in packaging/zeno-daemon-data/bin/zeno-open calls ~/.zeno/bin/zeno.
    let wrapper = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/zeno-daemon-data/bin/zeno-open");
    let via_wrapper = run_cli(&wrapper, &["https://github.com/org/repo"], &base_env);
    assert!(
        via_wrapper.status.success(),
        "zeno-open shell wrapper failed: {}",
        String::from_utf8_lossy(&via_wrapper.stderr)
    );

    // 5. Unsafe schemes, remote/local file paths, and control characters are refused (exit 1).
    for bad in [
        "file:///etc/passwd",
        "/etc/passwd",
        "./local.html",
        "javascript:alert(1)",
        "ssh://user@host",
        "https://example.com/\nfoo",
        "https://good.com@evil.test/",
    ] {
        let refused = run_cli(cli, &["open", bad], &base_env);
        assert_eq!(refused.status.code(), Some(1), "expected exit 1 for {bad:?}");
    }

    // Verify all 4 valid opens arrived as OpenUrlRequested events with clean origins.
    let events = OPENED.lock().unwrap().clone();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].origin, "https://example.com");
    assert_eq!(events[1].origin, "http://localhost:3000");
    assert_eq!(events[2].origin, "https://docs.rs");
    assert_eq!(events[3].origin, "https://github.com");

    // Run log records the requests without leaking query secrets.
    let log_text = until_some("open_url.requested in run.jsonl", || {
        let text = std::fs::read_to_string(&log).ok()?;
        (text.contains("\"open_url.requested\"")
            && text.contains("\"origin\":\"https://github.com\""))
        .then_some(text)
    });
    assert!(!log_text.contains("secret123"), "run log leaked query secret: {log_text}");

    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn zeno_open_without_an_attached_window_exits_3_and_no_window_flag_exits_1() {
    let dir = std::env::temp_dir().join(format!("zeno-open-nowin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.to_string_lossy().into_owned();
    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_zeno"));

    let missing =
        run_cli(cli, &["open", "https://example.com"], &[("HOME", &home), ("ZENO_HOME", &home)]);
    assert_eq!(
        missing.status.code(),
        Some(3),
        "expected exit 3 with no attached window: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    let no_window = run_cli(
        cli,
        &["open", "--no-window", "https://example.com"],
        &[("HOME", &home), ("ZENO_HOME", &home)],
    );
    assert_eq!(
        no_window.status.code(),
        Some(1),
        "expected exit 1 with --no-window: {}",
        String::from_utf8_lossy(&no_window.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
