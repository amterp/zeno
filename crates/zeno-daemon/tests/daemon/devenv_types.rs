//! Types of pane that show and change what is on a real Linux machine, from a pane on this one
//! (`docs/pane-types.md`, section 17).

use std::path::{Path, PathBuf};
use std::process::Command;

use proto::pane_request::{self, Create};
use serde_json::{Value, json};
use zeno_core::input::Key;
use zeno_harness::requests::{events_until, machine_link, subscribe_request};
use zeno_harness::{Input, built_daemon};

use crate::api_linked::{identity, made};
use crate::copies::{cancel, newest};
use crate::devenv_copies::{Fixture, noise};
use crate::lua_types::press_in_rows;
use crate::own_plugins::FILES;
use crate::pane_calls::{answer_to, call, called};
use crate::pane_programs::{COUNTER, DECLARES};
use crate::pushed_plugins::{file, init_lua, pushed};
use crate::reopen::close;
use crate::support::*;
use crate::workspace::put;

/// The example of `docs/pane-types.md`, section 9.
const DIFF: &[(&str, &str)] = &[
    ("plugin.toml", include_str!("../../../zeno-lua/tests/plugins/diff/plugin.toml")),
    ("panes/files.lua", include_str!("../../../zeno-lua/tests/plugins/diff/panes/files.lua")),
];

/// A pane that an agent has stage a file.
const REPO: &[(&str, &str)] = &[
    ("plugin.toml", "name = \"repo\"\nversion = \"1.0.0\"\napi = \"0.14\"\n"),
    (
        "panes/stage.lua",
        "return {
           content = 'shell',
           args = { repo = 'file' },
           fields = { repo = { type = 'file' } },
           open = function(view, args) view.fields.repo = view.fields.repo or args.repo end,
           methods = {
             stage = {
               args = { path = 'string' },
               run = function(view, args)
                 local ran = zeno.exec({ 'git', 'add', '--', args.path }, { cwd = view.fields.repo })
                 if not ran.ok then view:fail('git: ' .. ran.error) end
               end,
             },
           },
         }",
    ),
];

/// This machine and the devenv, with the same paths on both.
struct Machines {
    fixture: Fixture,
    /// Every pane is on this machine, and the one it is asked for beside is `home`.
    control: Control,
    there: String,
}

/// Removes this machine's half of the paths.
struct Removed(PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Machines {
    fn start(test: &str) -> (Machines, Removed) {
        let plugins = [("files", FILES), ("diff", DIFF), ("repo", REPO)];
        let near = Daemon::start_with_plugins(built_daemon(), &plugins);
        let fixture = Fixture::of(near, test, &["devenv"]);
        let mut control = fixture.near.connect();
        let far_socket = machine_link(&mut control, "devenv").local_socket;
        let there = machine_of(&far_socket);
        make(&mut control, create("home", in_new_tab("t-home")));
        put(&mut control, "window-1", &["t-home"]);
        let here = Removed(fixture.files_there());
        std::fs::create_dir_all(&here.0).unwrap();
        (Machines { fixture, control, there }, here)
    }

    /// The same directory on the devenv and on this machine.
    fn path(&self, name: &str) -> PathBuf {
        self.fixture.files_there().join(name)
    }

    fn file(&self, name: &str) -> Value {
        json!({ "daemon": self.there, "machine": "devenv", "path": self.path(name) })
    }

    /// Runs one script on both machines, in that directory. `$here` is which of them it is.
    fn on_both(&self, script: &str) {
        let script = format!("set -e; cd {}; {script}", self.path("").display());
        self.fixture.there(&format!("here=there; {script}"));
        let status = Command::new("/bin/sh")
            .args(["-c", &format!("here=here; {script}")])
            .env("PATH", "/usr/bin:/bin")
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// A repository on each machine whose `notes` was changed since its only commit.
    fn repositories(&self) {
        self.on_both(
            "export GIT_CONFIG_GLOBAL=/dev/null; git init -q repo; cd repo
             git config user.name T; git config user.email t@example.com
             echo before > notes; git add .; git commit -qm first; echo $here > notes",
        );
    }

    /// What is staged in each repository, the devenv's first.
    fn staged(&self) -> [String; 2] {
        let script = format!("git -C {} diff --cached --name-only", self.path("repo").display());
        let here = Command::new("/bin/sh").args(["-c", &script]).output().unwrap();
        [self.fixture.there(&script), String::from_utf8(here.stdout).unwrap()]
    }

    fn open(&mut self, pane: &str, r#type: &str, args: &Value) {
        let made = Create {
            r#type: Some(r#type.to_string()),
            args_json: args.to_string(),
            ..create(pane, in_new_tab(&format!("t-{pane}")))
        };
        let what = format!("a pane of the type {type}");
        let control = &mut self.control;
        let is_made =
            || control.ask(create_request(made.clone())).answer.outcome() == proto::Outcome::Done;
        until(&what, is_made, ());
    }

    /// Drops files of the daemon `from` on a pane, at a row and a column.
    fn drop_on(&mut self, pane: &str, from: &str, names: &[&str], cell: Option<(u32, u32)>) {
        let file = |name: &&str| proto::FileRef {
            daemon: from.to_string(),
            path: self.path(name).display().to_string(),
            ..proto::FileRef::default()
        };
        let dropped = pane_request::DropFiles {
            pane: pane.to_string(),
            files: names.iter().map(file).collect(),
            row: cell.map(|(row, _)| row),
            col: cell.map(|(_, col)| col),
        };
        let asked = crate::support::pane(pane_request::Request::DropFiles(dropped));
        expect(&mut self.control, asked, proto::Outcome::Done);
    }

    fn lose(&self) {
        self.fixture.link("devenv").refuse(true);
        self.fixture.link("devenv").cut();
    }
}

fn machine_of(socket: &str) -> String {
    let client = Api::connect(Path::new(socket));
    client.welcome().machine.as_ref().and_then(|machine| machine.source.clone()).unwrap().daemon
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_diff_shows_and_stages_in_the_repository_of_the_machine_it_names() {
    let (mut machines, _here) = Machines::start("diff");
    machines.repositories();
    machines.open("diff", "diff.files", &json!({ "repo": machines.file("repo") }));
    let shown = until_text(&mut machines.control, "diff", "+there");
    assert!(!shown.contains("+here"), "{shown}");

    let mut input = Input::connect(machines.fixture.near.socket_path());
    press_in_rows(&mut input, "diff", Key::KeyS, "s");
    until_text(&mut machines.control, "diff", "Nothing to stage");
    assert_eq!(machines.staged(), ["notes\n", ""]);
    machines.fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_call_that_ran_git_as_the_link_went_ends_unknown() {
    let (mut machines, _here) = Machines::start("git");
    machines.repositories();
    let repo = machines.path("repo").display().to_string();
    machines.fixture.there(&format!(
        "cd {repo}; held='while [ -e ../hold ]; do sleep 0.1; done'; echo 'slow filter=slow' > .gitattributes
         git config filter.slow.clean 'touch ../reading; '\"$held\"'; cat'
         printf '#!/bin/sh\\n[ ! -e ../hold ] || touch ../staged; %s\\n' \"$held\" \
           > .git/hooks/post-index-change
         chmod +x .git/hooks/post-index-change; echo slow > slow; echo other > other; echo > tried"
    ));
    machines.open("repo", "repo.stage", &json!({ "repo": machines.file("repo") }));
    let mut client = machines.fixture.near.api();
    let stage = |path: &str| on_pane(call("repo", "stage", &json!({ "path": path }), path, 60_000));
    let until_there = |machines: &Machines, marker: &str| {
        let script = format!("ls {}", machines.path("").display());
        let is_there = || machines.fixture.there(&script).lines().any(|name| name == marker);
        until(&format!("git to have made {marker}"), is_there, ());
    };
    // Git has staged the first when the link goes, and still reads the second.
    for (path, marker) in [("other", "staged"), ("slow", "reading")] {
        machines.fixture.there(&format!("touch {}", machines.path("hold").display()));
        let asked = client.send(stage(path));
        until_there(&machines, marker);
        machines.lose();
        let answer = answer_to(&mut client, &asked);
        assert_eq!(answer.outcome(), api::Outcome::Unknown, "{path}: {answer:?}");
        machines.fixture.there(&format!("rm -f {}", machines.path("hold").display()));
        machines.fixture.link("devenv").refuse(false);
        // The link may still be called up for a moment after it was cut.
        let mut tries = 0;
        let is_back = || {
            tries += 1;
            let args = json!({ "path": "tried" });
            let asked = call("repo", "stage", &args, &format!("{path}-{tries}"), 60_000);
            client.ask(on_pane(asked)).outcome() == api::Outcome::Done
        };
        until("the link to be back", is_back, ());
    }
    assert!(machines.staged()[0].contains("other\n"), "what ended unknown had been done");

    let lock = format!("ls {repo}/.git");
    let is_free = || !machines.fixture.there(&lock).lines().any(|name| name == "index.lock");
    until("the git that was cut off to end", is_free, ());
    let asked = client.ask(stage("notes"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let [there, here] = machines.staged();
    assert!(there.contains("notes\n") && here.is_empty(), "{there:?}, {here:?}");
    machines.fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_list_that_the_link_left_loading_is_read_once_it_is_back() {
    let (mut machines, _here) = Machines::start("loading");
    machines.fixture.there(&format!(
        "mkdir {0}; cd {0}; seq -f '%05g' 1 20000 | xargs touch",
        machines.path("many").display()
    ));
    machines.open("browser", "files.browser", &json!({ "root": machines.file("") }));
    until_text(&mut machines.control, "browser", "many");
    machines.fixture.link("devenv").hang(true);
    let mut input = Input::connect(machines.fixture.near.socket_path());
    press_in_rows(&mut input, "browser", Key::Enter, "");
    until_text(&mut machines.control, "browser", "Loading");
    machines.lose();
    machines.fixture.link("devenv").hang(false);
    until_text(&mut machines.control, "browser", "devenv is not connected");
    machines.fixture.link("devenv").refuse(false);
    until_text(&mut machines.control, "browser", "00001");
    machines.fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn files_dropped_on_a_browser_come_from_either_machine() {
    let (mut machines, _here) = Machines::start("drops");
    machines.on_both("mkdir -p into; echo from $here > $here.txt");
    let own = identity(&machines.fixture.near);
    let root = |daemon: &str| json!({ "root": { "daemon": daemon, "path": machines.path("") } });
    let (here, there) = (root(&own), root(&machines.there));
    machines.open("here", "files.browser", &here);
    machines.open("there", "files.browser", &there);
    for (pane, from, name) in
        [("there", &own, "here.txt"), ("here", &machines.there.clone(), "there.txt")]
    {
        // The directory is the first item, below the line that names the one it is in.
        until_text(&mut machines.control, pane, "into");
        machines.drop_on(pane, from, &[name], Some((1, 0)));
    }
    let arrived = machines.path("into/here.txt");
    let script = format!("cat {} 2>/dev/null || true", arrived.display());
    let went = || machines.fixture.there(&script) == "from here\n";
    until("the file from here to be there", went, ());
    let arrived = machines.path("into/there.txt");
    let came = || std::fs::read_to_string(&arrived).is_ok_and(|text| text == "from there\n");
    until("the file from there to be here", came, ());
    machines.fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_browser_opens_on_the_machine_of_its_directory() {
    let (mut machines, _here) = Machines::start("opens");
    machines.on_both("echo > on-$here");
    let root = json!({ "root": machines.file("") }).to_string();
    let mut client = machines.fixture.near.api();
    let mut tries = 0;
    // The machines may still be loading their plugins.
    let asked = until_some("a browser to open", || {
        tries += 1;
        let asked = client.ask(new_pane(api::NewPane {
            operation: format!("browse-{tries}"),
            r#type: Some("files.browser".into()),
            args_json: root.clone(),
            ..api::NewPane::default()
        }));
        (asked.outcome() == api::Outcome::Done).then_some(asked)
    });
    let socket = machine_link(&mut machines.control, "devenv").local_socket;
    let mut far = Control::connect(Path::new(&socket));
    let shown = until_text(&mut far, &made(&asked).pane, "on-there");
    assert!(!shown.contains("on-here"), "{shown}");
    machines.fixture.end();
}

/// Lines of `name`, which say the machine they are on.
fn lines_of(name: &str) -> String {
    format!("seq -f \"%g of {name} $here\" 1 3000 > {name}")
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_viewer_here_shows_the_files_of_the_machine_that_they_name() {
    let (mut machines, _here) = Machines::start("viewer");
    machines.on_both(&format!("{}; {}", lines_of("one"), lines_of("two")));
    machines.open("viewer", "files.viewer", &json!({ "file": machines.file("one") }));
    let shown = until_text(&mut machines.control, "viewer", "1 of one there");
    assert!(!shown.contains("one here"), "{shown}");
    let mut input = Input::connect(machines.fixture.near.socket_path());
    press_in_rows(&mut input, "viewer", Key::End, "");
    until_text(&mut machines.control, "viewer", "3000 of one there");

    let two = json!({ "file": machines.file("two"), "line": 1500 });
    let asked = call("viewer", "show", &two, "show two", 20_000);
    let answer = called(&mut machines.fixture.near.api(), asked);
    assert_eq!(answer.0, api::Outcome::Done, "{answer:?}");
    until_text(&mut machines.control, "viewer", "1500 of two there");
    machines.fixture.end();
}

/// The viewer that a browser opens is on the machine of its file, and the browser here still leads it.
#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_browser_here_leads_the_viewer_that_it_opened_there() {
    let (mut machines, _here) = Machines::start("leads");
    machines.on_both(&format!("{}; {}", lines_of("one"), lines_of("two")));
    machines.open("browser", "files.browser", &json!({ "root": machines.file("") }));
    put(&mut machines.control, "window-1", &["t-home", "t-browser"]);
    until_text(&mut machines.control, "browser", "two");
    let mut input = Input::connect(machines.fixture.near.socket_path());
    press_in_rows(&mut input, "browser", Key::Enter, "");

    let socket = machine_link(&mut machines.control, "devenv").local_socket;
    let mut far = Control::connect(Path::new(&socket));
    let viewer = until_some("the viewer to open there", || {
        let of_type = |pane: &proto::Pane| {
            pane.r#type.as_ref().is_some_and(|r#type| r#type.name == "files.viewer")
        };
        snapshot(&mut far).panes.into_iter().find(of_type).map(|pane| pane.pane)
    });
    until_text(&mut far, &viewer, "1 of one there");
    press_in_rows(&mut input, "browser", Key::KeyJ, "j");
    until_text(&mut far, &viewer, "1 of two there");
    machines.fixture.end();
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_program_runs_on_the_machine_of_its_pane() {
    let (mut machines, _here) = Machines::start("program");
    let (directory, counter) = (machines.path(""), machines.path("counter"));
    machines.fixture.there(&format!("cat > {} <<'END'\n{COUNTER}\nEND", counter.display()));
    let command = json!(["sh", counter, directory]);
    let mut plugin = init_lua("");
    plugin.files.push(file("panes/counter.toml", &format!("command = {command}\n{DECLARES}")));
    let socket = machine_link(&mut machines.control, "devenv").local_socket;
    let mut far = Control::connect(Path::new(&socket));
    pushed(&mut far, vec![plugin], &Value::Null);

    let mut client = machines.fixture.near.api();
    let mut tries = 0;
    let asked = until_some("a pane of the type to open", || {
        tries += 1;
        let asked = client.ask(new_pane(api::NewPane {
            operation: format!("count-{tries}"),
            machine: machines.there.clone(),
            r#type: Some("user.counter".into()),
            ..api::NewPane::default()
        }));
        (asked.outcome() == api::Outcome::Done).then_some(asked)
    });
    let pane = made(&asked).pane;
    until_text(&mut far, &pane, "pressed 0");
    let mut input = Input::connect(Path::new(&socket));
    press_in_rows(&mut input, &pane, Key::Enter, "");
    until_text(&mut far, &pane, "pressed 1");
    let answer = called(&mut client, call(&pane, "count", &json!({}), "counted", 20_000));
    assert_eq!((answer.0, answer.1), (api::Outcome::Done, json!(1)));

    let asks = json!({ "type": "exec", "id": 1, "argv": ["uname", "-s"] });
    let say = machines.path("say");
    machines.fixture.there(&format!("echo '{asks}' > {}", say.display()));
    press_in_rows(&mut input, &pane, Key::KeyA, "a");
    let heard = format!("grep '\"answer\"' {} || true", machines.path("heard").display());
    until(
        "the program to hear what it ran",
        || machines.fixture.there(&heard).contains("Linux"),
        (),
    );

    let child = machines.path("child");
    let runs = format!("kill -0 $(cat {}) 2>/dev/null && echo runs || true", child.display());
    assert_eq!(machines.fixture.there(&runs), "runs\n");
    close(&mut far, &pane);
    until("what it started to end", || machines.fixture.there(&runs).is_empty(), ());
    machines.fixture.end();
}

/// A list of a directory on another machine does not follow it, so the browser reads it again.
#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn files_that_arrived_before_a_copy_was_canceled_are_listed() {
    let (mut machines, _here) = Machines::start("partly");
    let own = identity(&machines.fixture.near);
    std::fs::write(machines.path("small"), "small").unwrap();
    std::fs::write(machines.path("large"), noise(24 << 20)).unwrap();
    machines.open("browser", "files.browser", &json!({ "root": machines.file("") }));
    until_text(&mut machines.control, "browser", "Nothing here");

    let mut window = machines.fixture.near.connect();
    window.ask(subscribe_request());
    machines.fixture.link("devenv").limit(4 << 20);
    machines.drop_on("browser", &own, &["small", "large"], None);
    let mut copy = String::new();
    events_until(&mut window, "the large file to be under way", |events| {
        let moving = |copy: &&proto::RunningCopy| copy.moved_bytes > 1 << 20;
        let found = newest(events).and_then(|copies| copies.iter().find(moving));
        copy = found.map(|copy| copy.id.clone()).unwrap_or_default();
        found.is_some()
    });
    assert_eq!(window.ask(cancel(&copy)).outcome(), proto::Outcome::Done);
    let shown = until_text(&mut machines.control, "browser", "small");
    assert!(!shown.contains("large"), "{shown}");
    until_text(&mut machines.control, "browser", "It was cancelled.");
    machines.fixture.end();
}
