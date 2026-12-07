//! Each carried verb (`compact`, `clear`, `type`, `close`, `post`, `ring`) acted on a devenv pane
//! from a plugin on the laptop, over the real SSH link a window holds between the two daemons.
//!
//! Out of the default gate, and marked `#[ignore]` to keep it there: it needs the devenv
//! container (`docs/testing.md`), which `./dev --ssh` brings up. Its own binary because it points
//! `MUSTER_HOME` at a scratch home before anything reads it; tests serialize on [`ONE_AT_A_TIME`]
//! so they never race on `MUSTER_HOME`, the seam's global session, or the container's `~/.muster`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use muster::proto::{
    OpenWindow, Quitting, ReadWindow, Request, Response, Startup, Window, request, response,
};
use muster_api as api;
use muster_daemon_client::launch::stop;
use muster_daemon_client::remote::Installed;
use muster_daemon_proto as proto;
use muster_daemon_proto::launch::LAUNCH_PATIENCE;
use muster_daemon_proto::msg_request::{self, Caller, Request as Asked};
use muster_daemon_proto::request::Service;
use muster_harness::requests::{expect, session};
use muster_harness::{
    Api, Control, Daemon, built_daemon, built_linux_daemons, daemon_data, fake_agent_manifest,
    new_pane, until_within,
};
use muster_ssh::remote_environment;
use prost::Message;

const FAKE_AGENT_SCRIPT: &str = include_str!("../../muster-harness/fake-agent/screen-agent");
const MANIFEST: &str = "name = \"carrier\"\nversion = \"1.0.0\"\napi = \"0.2\"\n";

const INIT: &str = r#"
muster.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  local verb = words[1]
  if verb == "ring" then
    for _, each in ipairs(muster.holding()) do
      muster.ring{ member = each.member, group = each.group, operation = words[2] }
    end
    return
  end
  local pane = muster.pane(words[2] or "")
  if not pane then return end
  local op = words[3]
  if verb == "compact" then
    pane:compact{ operation = op }
  elseif verb == "clear" then
    pane:clear{ operation = op }
  elseif verb == "type" then
    pane:type{ text = words[4], operation = op }
  elseif verb == "close" then
    pane:close{ operation = op }
  elseif verb == "post" then
    muster.post{ to = pane, operation = op, body = "posted over ssh" }
  end
end)
muster.on("msg.holding", function()
  muster.store:set("holdings", #muster.holding())
end)
muster.on("intent.ended", function(ev)
  local done = muster.store:get("done") or {}
  done[#done + 1] = ev.operation .. ":" .. ev.step .. ":" .. ev.outcome .. ":" .. (ev.reason or "")
  muster.store:set("done", done)
end)
"#;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
static SCRATCH_HOME: OnceLock<PathBuf> = OnceLock::new();

fn devenv() -> (String, Vec<String>) {
    let host = std::env::var("MUSTER_DEVENV_HOST").expect(
        "MUSTER_DEVENV_HOST is unset, so this test has no machine to talk to. Run it through \
         ./dev --ssh, which starts the container and sets it.",
    );
    let options = std::env::var("MUSTER_DEVENV_SSH_OPTIONS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    (host, options)
}

fn scratch_home() -> PathBuf {
    let path = SCRATCH_HOME
        .get_or_init(|| {
            let path =
                PathBuf::from(format!("/tmp/muster-test/devenv-verbs-{}", std::process::id()));
            // SAFETY: initialized once before any test in this binary starts a daemon or calls
            // into `muster::dispatch`.
            unsafe {
                std::env::set_var("MUSTER_HOME", &path);
            }
            path
        })
        .clone();
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("the harness root should be writable");
    path
}

struct Cleanup {
    host: String,
    options: Vec<String>,
    far_home: String,
    window_opened: bool,
    forwarded: Option<PathBuf>,
    laptop_socket: Option<PathBuf>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.window_opened {
            let _ = answer(request::Payload::Quitting(Quitting { close_sessions: false }));
        }
        if let Some(forwarded) = &self.forwarded {
            let _ = stop(forwarded, Duration::from_secs(10));
        }
        if let Some(laptop_socket) = &self.laptop_socket {
            let _ = stop(laptop_socket, Duration::from_secs(10));
        }
        let _ = over_ssh(
            &self.host,
            &self.options,
            &format!("rm -rf {} ~/bin/claude ~/fake-agent-*", muster_ssh::quoted(&self.far_home)),
        );
    }
}

struct Env {
    _cleanup: Cleanup,
    _turn: muster::testing::Turn,
    host: String,
    options: Vec<String>,
    laptop: Daemon,
    near_control: Control,
    client: Api,
    devenv_machine: String,
    pane: String,
    // Dropped last so cleanup finishes before the next test acquires the lock.
    _serial: MutexGuard<'static, ()>,
}

impl Env {
    fn start(agent_args: &[&str]) -> Env {
        let serial = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = scratch_home();
        let (host, options) = devenv();
        let far = remote_environment(&host, &options).unwrap();
        let installed = Installed::on(&far).expect("the container has a HOME");
        let far_home = installed
            .directory
            .parent()
            .and_then(Path::parent)
            .expect("under ~/.muster")
            .to_string_lossy()
            .into_owned();

        // Register cleanup before mutating the container or starting daemons so a panic during
        // setup still leaves the devenv clean for later tests in this tier.
        let mut cleanup = Cleanup {
            host: host.clone(),
            options: options.clone(),
            far_home,
            window_opened: false,
            forwarded: None,
            laptop_socket: None,
        };

        // Install the fake agent script and its detection override on the devenv before attaching.
        install_fake_agent_on_devenv(&host, &options);

        let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
        let laptop = Daemon::start_with_plugins(built_daemon(), &[("carrier", files)]);
        cleanup.laptop_socket = Some(laptop.socket_path().to_path_buf());
        let mut near_control = laptop.connect();
        for name in ["a", "b"] {
            let join = Asked::Join(msg_request::Join {
                name: Some(name.to_string()),
                group: Some("g".to_string()),
            });
            expect(&mut near_control, msg(&named(name), join), proto::Outcome::Done);
        }
        let mut near_log = following(&laptop);
        let mut client = Api::connect(laptop.socket_path());
        client.subscribe(&[api::Topic::Panes, api::Topic::Machines, api::Topic::Messages]);

        let turn = muster::testing::fresh_session();
        let socket = home.join("command.sock");
        let log = home.join("muster.jsonl");
        open_a_window(&home, &socket, &log, &laptop, &host, &options);
        cleanup.window_opened = true;
        let link = muster_harness::requests::machine_link(&mut laptop.connect(), "devenv");
        cleanup.forwarded = Some(PathBuf::from(link.local_socket));
        until_linked(&mut near_log, 1, &log);

        let machine = client.event_matching("the devenv's machine", |event| {
            matches!(&event.event, Some(api::event::Event::MachineChanged(_)))
        });
        let Some(api::event::Event::MachineChanged(changed)) = machine.event else {
            unreachable!()
        };
        let devenv_machine = changed.machine.unwrap().source.unwrap().daemon;
        until_machine(&mut client, &devenv_machine, api::SourceState::Current);

        let args_str =
            agent_args.iter().map(|arg| muster_ssh::quoted(arg)).collect::<Vec<_>>().join(" ");
        let run = format!("exec \"$HOME/bin/claude\" {args_str}");
        let created = client.ask(new_pane(api::NewPane {
            operation: "devenv-agent".to_string(),
            machine: devenv_machine.clone(),
            name: "devenv-agent".to_string(),
            run,
            ..api::NewPane::default()
        }));
        assert_eq!(created.outcome(), api::Outcome::Done, "{:?}", created.answer);
        let pane = match &created.answer.detail {
            Some(api::answer::Detail::Made(made)) => made.pane.clone(),
            other => panic!("expected MadePane, got {other:?}"),
        };

        // Wait until the laptop sees the devenv pane running its fake `claude` agent.
        until_within(
            "the devenv pane's fake claude agent to be detected",
            LAUNCH_PATIENCE,
            || {
                let snap = Api::connect(laptop.socket_path())
                    .subscribe(&[api::Topic::Panes])
                    .snapshot()
                    .clone();
                snap.panes.iter().any(|p| p.pane == pane && p.harness.as_deref() == Some("claude"))
            },
            || {
                let snap = Api::connect(laptop.socket_path())
                    .subscribe(&[api::Topic::Panes])
                    .snapshot()
                    .clone();
                format!("{:?}", snap.panes)
            },
        );

        Env {
            _cleanup: cleanup,
            _turn: turn,
            host,
            options,
            laptop,
            near_control,
            client,
            devenv_machine,
            pane,
            _serial: serial,
        }
    }

    fn tell(&mut self, body: &str) {
        let post = Asked::Post(msg_request::Post {
            body: body.to_string(),
            ..msg_request::Post::default()
        });
        expect(&mut self.near_control, msg(&named("a"), post), proto::Outcome::Done);
    }

    fn store_path(&self) -> PathBuf {
        self.laptop.socket_path().with_extension("plugins").join("state").join("carrier.json")
    }

    fn heard(&self, count: usize) -> Vec<String> {
        let path = self.store_path();
        let deadline = Instant::now() + LAUNCH_PATIENCE;
        loop {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(saved) = serde_json::from_str::<serde_json::Value>(&text)
                && let Some(list) = saved["global"]["done"].as_array()
                && list.len() >= count
            {
                return serde_json::from_value(saved["global"]["done"].clone()).unwrap_or_default();
            }
            assert!(
                Instant::now() < deadline,
                "expected {count} intent endings in {}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_for_holding(&self) {
        let path = self.store_path();
        let deadline = Instant::now() + LAUNCH_PATIENCE;
        loop {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(saved) = serde_json::from_str::<serde_json::Value>(&text)
                && saved["global"]["holdings"].as_u64().unwrap_or(0) >= 1
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected at least one holding in {}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn devenv_heard(&self) -> String {
        over_ssh(&self.host, &self.options, "cat ~/fake-agent-heard 2>/dev/null || true")
    }
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn compact_acts_on_a_devenv_pane_over_ssh() {
    let mut env = Env::start(&[]);
    let pane = env.pane.clone();
    env.tell(&format!("compact {pane} ssh-compact"));
    assert_eq!(env.heard(1), ["ssh-compact:line:done:"]);
    assert_eq!(
        env.devenv_heard().lines().filter(|line| line.trim() == "/compact").count(),
        1,
        "devenv agent heard: {}",
        env.devenv_heard()
    );
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn clear_acts_on_a_devenv_pane_over_ssh() {
    let mut env = Env::start(&[]);
    let pane = env.pane.clone();
    env.tell(&format!("clear {pane} ssh-clear"));
    assert_eq!(env.heard(1), ["ssh-clear:line:done:"]);
    assert_eq!(
        env.devenv_heard().lines().filter(|line| line.trim() == "/clear").count(),
        1,
        "devenv agent heard: {}",
        env.devenv_heard()
    );
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn type_acts_on_a_devenv_pane_over_ssh() {
    let mut env = Env::start(&[]);
    let pane = env.pane.clone();
    env.tell(&format!("type {pane} ssh-type hello-from-laptop"));
    assert_eq!(env.heard(1), ["ssh-type:line:done:"]);
    assert_eq!(
        env.devenv_heard().lines().filter(|line| line.trim() == "hello-from-laptop").count(),
        1,
        "devenv agent heard: {}",
        env.devenv_heard()
    );
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn close_acts_on_a_devenv_pane_over_ssh() {
    let mut env = Env::start(&[]);
    let pane = env.pane.clone();
    env.tell(&format!("close {pane} ssh-close"));
    assert_eq!(env.heard(1), ["ssh-close:line:done:"]);
    until_within(
        "the closed devenv pane to leave the laptop's snapshot",
        LAUNCH_PATIENCE,
        || {
            let snap = Api::connect(env.laptop.socket_path())
                .subscribe(&[api::Topic::Panes])
                .snapshot()
                .clone();
            !snap.panes.iter().any(|p| p.pane == pane)
        },
        || format!("pane {pane} still present"),
    );
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn post_acts_on_a_devenv_pane_over_ssh() {
    let mut env = Env::start(&[]);
    let pane = env.pane.clone();
    env.tell(&format!("post {pane} ssh-post"));
    assert_eq!(env.heard(1), ["ssh-post:line:done:"]);
    until_within(
        "the devenv agent to be woken by the post",
        LAUNCH_PATIENCE,
        || env.devenv_heard().contains("[muster]"),
        || format!("devenv agent heard: {}", env.devenv_heard()),
    );
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn ring_acts_on_a_devenv_pane_over_ssh() {
    let mut env = Env::start(&["dialog"]);
    let pane = env.pane.clone();
    // Join the devenv pane (via MUSTER_PANE) into the laptop's group `g` while blocked, then post
    // in `g` so the devenv reports the pane's holding to the laptop's `muster.holding()`.
    over_ssh_checked(
        &env.host,
        &env.options,
        &format!(
            "MUSTER_PANE={} ~/.muster/bin/muster msg join --group g",
            muster_ssh::quoted(&pane)
        ),
    );
    let post = Asked::Post(msg_request::Post {
        body: "a brief".to_string(),
        to: Vec::new(),
        ..msg_request::Post::default()
    });
    expect(&mut env.near_control, msg(&named("a"), post), proto::Outcome::Done);
    env.wait_for_holding();
    // The post already marked the member woken, so the devenv daemon judges the carried ring
    // `refused:woken` and returns that ending once across SSH.
    env.tell("ring ssh-ring");
    assert_eq!(env.heard(1), ["ssh-ring:line:refused:woken"]);
    let _ = (&env.client, &env.devenv_machine);
}

fn install_fake_agent_on_devenv(host: &str, options: &[String]) {
    let manifest = fake_agent_manifest("claude");
    let script = format!(
        "mkdir -p ~/bin ~/.muster/agent-detection && \
         rm -f ~/fake-agent-* && \
         cat > ~/bin/claude <<'MUSTER_FAKE_AGENT_EOF'\n{FAKE_AGENT_SCRIPT}\nMUSTER_FAKE_AGENT_EOF\n\
         chmod +x ~/bin/claude && \
         cat > ~/.muster/agent-detection/claude.toml <<'MUSTER_FAKE_MANIFEST_EOF'\n{manifest}\nMUSTER_FAKE_MANIFEST_EOF\n"
    );
    over_ssh_checked(host, options, &script);
}

fn named(name: &str) -> Caller {
    Caller { as_name: Some(name.to_string()), ..Caller::default() }
}

fn msg(caller: &Caller, request: Asked) -> Service {
    Service::Msg(proto::MsgRequest { caller: Some(caller.clone()), request: Some(request) })
}

fn following(daemon: &Daemon) -> Control {
    let mut logging = daemon.connect();
    let follow = proto::session_request::Request::FollowLog(proto::session_request::FollowLog {
        after: None,
    });
    expect(&mut logging, session(follow), proto::Outcome::Done);
    logging
}

fn until_linked(near_log: &mut Control, times: usize, log: &Path) {
    let lines = near_log.logged_times_until("msg.peer.linked", times, LAUNCH_PATIENCE * 2);
    let count = lines.iter().filter(|line| line.line.contains("msg.peer.linked")).count();
    assert_eq!(
        count,
        times,
        "the window linked the laptop's daemon to the devenv's; the window's log is {}",
        log.display()
    );
}

fn until_machine(client: &mut Api, machine: &str, state: api::SourceState) {
    client.event_matching(&format!("{machine} to read {state:?}"), |event| {
        matches!(
            &event.event,
            Some(api::event::Event::SourceChanged(api::SourceChanged { status: Some(status) }))
            if status.source.as_ref().is_some_and(|source| source.daemon == machine)
                && status.state() == state
        )
    });
}

fn open_a_window(
    home: &Path,
    socket: &Path,
    log: &Path,
    laptop: &Daemon,
    host: &str,
    options: &[String],
) {
    let config = home.join("config.toml");
    let quoted: Vec<String> = options.iter().map(|option| format!("{option:?}")).collect();
    std::fs::write(
        &config,
        format!(
            "[[daemon]]\nid = \"local\"\nsocket = {:?}\n\n\
             [[daemon]]\nid = \"devenv\"\nhost = {host:?}\nssh_options = [{}]\n",
            laptop.socket_path().to_string_lossy(),
            quoted.join(", ")
        ),
    )
    .expect("the config can be written");
    for payload in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            daemon_data_path: daemon_data().to_string(),
            remote_daemons_path: built_linux_daemons().to_string_lossy().into_owned(),
            log_path: log.to_string_lossy().into_owned(),
            command_socket_path: socket.to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        assert_ok(&answer(payload));
    }
    until_within(
        "the window to attach both daemons",
        LAUNCH_PATIENCE * 2,
        || {
            let window = read_window(socket);
            ["local", "devenv"].iter().all(|id| {
                window
                    .daemons
                    .iter()
                    .any(|machine| machine.daemon_id == *id && machine.state == "connected")
            })
        },
        || format!("It shows {:?}. The window's log is {}", read_window(socket), log.display()),
    );
}

fn read_window(socket: &Path) -> Window {
    use muster::proto::frame::{LARGEST_MESSAGE, read_frame, write_frame};
    let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("the window listens");
    let asking = Request::new(request::Payload::ReadWindow(ReadWindow::default()));
    write_frame(&mut stream, &asking.encode_to_vec()).expect("the window takes a request");
    let reply = read_frame(&mut stream, LARGEST_MESSAGE).expect("the window answers it");
    match Response::decode(reply.as_slice()).expect("an answer this build knows").payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("the window answered a ReadWindow with {other:?}"),
    }
}

fn over_ssh_checked(host: &str, options: &[String], script: &str) -> String {
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes"])
        .args(options)
        .arg(host)
        .arg("sh")
        .arg("-c")
        .arg(muster_ssh::quoted(script))
        .output()
        .expect("ssh runs");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "ssh command failed ({:?}): {script}\n{combined}",
        output.status.code()
    );
    combined
}

fn over_ssh(host: &str, options: &[String], script: &str) -> String {
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes"])
        .args(options)
        .arg(host)
        .arg("sh")
        .arg("-c")
        .arg(muster_ssh::quoted(script))
        .output()
        .expect("ssh runs");
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(muster::dispatch(&bytes).as_slice()).expect("a response this build knows")
}

fn assert_ok(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the window refused: {}", failure.reason);
    }
}
