//! Panes of rows that show what another program says: a plugin that stages the files of a real git
//! repository, and one that goes through the pull requests that a stand-in `gh` lists.

use std::path::{Path, PathBuf};
use std::process::Command;

use proto::{Outcome, pane_request::Create};
use serde_json::json;
use zeno_core::input::Key;
use zeno_harness::{Input, scratch_home, write_script};

use crate::lua_types::press_in_rows;
use crate::pane_calls::call;
use crate::support::*;
use crate::workspace::{configure, put};

const DIFF: &[(&str, &str)] = &[
    ("plugin.toml", include_str!("../../../zeno-lua/tests/plugins/diff/plugin.toml")),
    ("panes/files.lua", include_str!("../../../zeno-lua/tests/plugins/diff/panes/files.lua")),
];

const REVIEWS: &[(&str, &str)] = &[
    ("plugin.toml", include_str!("../../../zeno-lua/tests/plugins/reviews/plugin.toml")),
    ("panes/queue.lua", include_str!("../../../zeno-lua/tests/plugins/reviews/panes/queue.lua")),
];

/// A daemon with one plugin, which looks for programs in `programs` first.
fn running(name: &str, files: &[(&str, &str)], programs: &Path) -> Daemon {
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    let path = format!("{}:/usr/bin:/bin", programs.display());
    // A login shell that fails leaves the daemon's own PATH, where the profile of this machine could
    // put the real `gh` first.
    let environment = [("PATH", path.as_str()), ("SHELL", "/usr/bin/false")];
    let daemon = Daemon::start_with_plugins_and_environment(binary, &[(name, files)], &environment);
    configure(&mut daemon.connect());
    daemon
}

/// Opens a pane named `pane` on the repository at `repo`.
fn open(daemon: &Daemon, pane: &str, r#type: &str, repo: &Path) {
    let identity = crate::api_linked::identity(daemon);
    let args = json!({ "repo": { "daemon": identity, "machine": "", "path": repo } });
    let create = Create {
        r#type: Some(r#type.to_string()),
        args_json: args.to_string(),
        ..create(pane, in_new_tab("t1"))
    };
    let mut control = daemon.connect();
    expect(&mut control, create_request(create), Outcome::Done);
    put(&mut control, "window-1", &["t1"]);
}

fn git(repo: &Path, args: &[&str]) -> String {
    let ran = Command::new("git")
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(repo)
        .env("HOME", repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("these tests need git on PATH");
    assert!(ran.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ran.stderr));
    String::from_utf8(ran.stdout).unwrap()
}

#[test]
fn a_pane_shows_the_changes_of_a_git_repository_and_stages_them() {
    let repo = scratch_home("program-panes-diff");
    git(&repo, &["init", "-q"]);
    let names = ["one.txt", "two words.txt"];
    for name in names {
        std::fs::write(repo.join(name), format!("{name} before\n")).unwrap();
    }
    git(&repo, &["add", "."]);
    for name in names {
        std::fs::write(repo.join(name), format!("{name} after\n")).unwrap();
    }

    let daemon = running("diff", DIFF, &repo);
    open(&daemon, "p1", "diff.files", &repo);
    let mut control = daemon.connect();
    until_text(&mut control, "p1", "+one.txt after");
    let mut input = Input::connect(daemon.socket_path());
    press_in_rows(&mut input, "p1", Key::KeyJ, "j");
    until_text(&mut control, "p1", "+two words.txt after");

    press_in_rows(&mut input, "p1", Key::KeyS, "s");
    let unstaged = || git(&repo, &["diff", "--name-only"]);
    until("the second file to be staged", || unstaged() == "one.txt\n", unstaged);
    until_text(&mut control, "p1", "+one.txt after");
    press_in_rows(&mut input, "p1", Key::KeyS, "s");
    until_text(&mut control, "p1", "Nothing to stage");
    assert_eq!(unstaged(), "");
}

/// A repository whose `gh` lists the pull requests in `prs.json` and writes down each comment in
/// `comments`. It fails while there is a file `offline`.
fn with_pull_requests() -> PathBuf {
    let repo = scratch_home("program-panes-reviews");
    let prs = json!([
        { "number": 7, "title": "Read the config once", "author": { "login": "ada" } },
        { "number": 9, "title": "Name the parser's errors", "author": { "login": "lin" } },
    ]);
    std::fs::write(repo.join("prs.json"), prs.to_string()).unwrap();
    write_script(
        &repo.join("gh"),
        r#"
test ! -e offline || { echo "no connection" >&2; exit 1; }
case "$2" in
  list) cat prs.json ;;
  comment) printf '%s: %s\n' "$3" "$5" >> comments ;;
esac
"#,
    );
    repo
}

#[test]
fn a_pane_lists_pull_requests_and_comments_on_the_selected_one() {
    let repo = with_pull_requests();
    let daemon = running("reviews", REVIEWS, &repo);
    open(&daemon, "p1", "reviews.queue", &repo);
    let mut control = daemon.connect();
    until_text(&mut control, "p1", "Name the parser's errors");

    let mut input = Input::connect(daemon.socket_path());
    press_in_rows(&mut input, "p1", Key::KeyJ, "j");
    press_in_rows(&mut input, "p1", Key::KeyC, "c");
    until_text(&mut control, "p1", "Comment on #9:");
    for (key, text) in [(Key::KeyO, "o"), (Key::KeyK, "k")] {
        press_in_rows(&mut input, "p1", key, text);
    }
    press_in_rows(&mut input, "p1", Key::Enter, "");
    let comments = || std::fs::read_to_string(repo.join("comments")).unwrap_or_default();
    until("the comment", || comments() == "9: ok\n", comments);

    let comment = |operation| {
        let args = json!({ "pr": 7, "body": "Two words." });
        daemon.api().ask(on_pane(call("p1", "comment", &args, operation, 10_000)))
    };
    let said = comment("a");
    assert_eq!(said.outcome(), api::Outcome::Done, "{:?}", said.answer);
    assert_eq!(comments(), "9: ok\n7: Two words.\n");

    std::fs::write(repo.join("offline"), "").unwrap();
    let said = format!("{:?}", comment("b").answer);
    assert!(said.contains("gh: no connection"), "{said}");
    press_in_rows(&mut input, "p1", Key::KeyR, "r");
    until_text(&mut control, "p1", "gh: no connection");
    std::fs::remove_file(repo.join("offline")).unwrap();
    press_in_rows(&mut input, "p1", Key::KeyR, "r");
    until("the message to go", || !read_text(&mut control, "p1", 0, 0).text.contains("gh:"), ());
    until_text(&mut control, "p1", "Read the config once");
}
