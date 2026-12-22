//! Exercise install-main's real detached swap with process and Launch Services edges replaced.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const INSTALL_MAIN: &str = include_str!("../../../../tools/install-main");
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const CALLER_VARIABLES: &[(&str, &str)] = &[
    ("ZENO_PANE", "another-pane"),
    ("ZENO_CALLSIGN", "another-agent"),
    ("ZENO_SOCKET", "a-gone-window.sock"),
    ("ZENO_DAEMON_SOCKET", "another-daemon.sock"),
    ("CLAUDECODE", "1"),
    ("CLAUDE_CODE_SESSION_ID", "another-session"),
    ("CLAUDE_CODE_MESSAGING_SOCKET", "another-wake-socket.sock"),
    ("CLAUDE_CODE_MESSAGING_TOKEN", "wake-socket-token-sentinel"),
    ("JOB_ID", "a-finished-job"),
    ("JOB_SERVER", "another-jobserver"),
    ("GHOSTTY_BIN_DIR", "/another/terminal"),
    ("TERM_PROGRAM", "ghostty"),
    ("UNRELATED_SENTINEL", "must-not-reach-the-app"),
];

const EDGES: &str = r#"
pgrep() {
  if [ "$FIXTURE_MODE" != stopped ]; then printf '%s\n' "$$"; fi
}
ps() {
  local flags=
  case "$*:$FIXTURE_MODE" in *args=*:headless) flags=' --headless' ;; esac
  printf '%s/Installed Zeno.app/Contents/MacOS/zeno%s\n' "$FIXTURE_ROOT" "$flags"
}
lsof() {
  if [ "$FIXTURE_MODE" = another-home ]; then
    printf 'p%s\nn%s/another home/state/command-%s.sock\n' "$$" "$FIXTURE_ROOT" "$$"
  fi
}
kill() { [ "$1" = -TERM ]; }
mv() {
  if [ "$FIXTURE_MODE" = move-failure ] && [ "$1" = "$FIXTURE_ROOT/Installed Zeno.app" ]; then
    return 1
  fi
  /bin/mv "$@"
}
ditto() {
  if [ "$FIXTURE_MODE" = copy-failure ]; then
    /bin/mkdir -p "$2"
    printf partial > "$2/version"
    return 1
  fi
  /usr/bin/ditto "$@"
}
rm() {
  [ "$#" = 2 ] && [ "$1" = -rf ] && [ "$2" = "$FIXTURE_ROOT/Installed Zeno.app" ] || return 1
  /bin/mv "$2" "$FIXTURE_ROOT/partial-copy"
}
open() { "$FIXTURE_ROOT/open" "$@"; }
env() {
  local forwarded=() arg
  for arg in "$@"; do
    case "$arg" in
      open|/usr/bin/open) forwarded+=("$FIXTURE_ROOT/open") ;;
      *) forwarded+=("$arg") ;;
    esac
  done
  /usr/bin/env "${forwarded[@]}"
}
"#;

struct Swap {
    root: PathBuf,
}

impl Swap {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zeno install {} {name}", std::process::id()));
        std::fs::create_dir(&root).expect("each swap has a fresh scratch directory");
        let fixture = Self { root };
        for (name, version) in [("Installed Zeno.app", "old"), ("Staged Zeno.app", "new")] {
            std::fs::create_dir(fixture.root.join(name)).unwrap();
            std::fs::write(fixture.root.join(name).join("version"), version).unwrap();
        }
        let (_, rest) = INSTALL_MAIN.split_once("SWAP = r\"\"\"\n").expect("the swap body exists");
        let (body, _) = rest.split_once("\n\"\"\"").expect("the swap body ends");
        std::fs::write(fixture.root.join("swap.sh"), body).unwrap();
        std::fs::write(fixture.root.join("edges.sh"), EDGES).unwrap();
        std::fs::write(
            fixture.root.join("run.sh"),
            "source \"$1\"\nsource \"$2\" \"$3\" \"$4\" \"$5\" \"$6\"\n",
        )
        .unwrap();
        let open = fixture.root.join("open");
        zeno_harness::write_script(
            &open,
            &format!(
                "printf '%s\\n' \"$@\" > '{0}/open.args'\n\
                 /bin/cat \"$1/version\" > '{0}/open.version'\n\
                 /usr/bin/env > '{0}/open.env'\n",
                fixture.root.display()
            ),
        );
        fixture
    }

    fn app(&self) -> PathBuf {
        self.root.join("Installed Zeno.app")
    }

    fn run(&self, mode: &str) -> Output {
        Command::new("/bin/bash")
            .arg(self.root.join("run.sh"))
            .arg(self.root.join("edges.sh"))
            .arg(self.root.join("swap.sh"))
            .arg(self.app())
            .arg(self.root.join("Staged Zeno.app"))
            .arg(self.root.join("Previous Zeno.app"))
            .arg(self.root.join("workspace home"))
            .env_clear()
            .env("HOME", self.root.join("login home"))
            .env("USER", "owner")
            .env("LOGNAME", "owner-login")
            .env("SHELL", "/bin/zsh")
            .env("TMPDIR", self.root.join("temporary files"))
            .env("LANG", "en_US.UTF-8")
            .env("PATH", "/caller-only:/usr/bin:/bin")
            .env("ZENO_HOME", "the-callers-home")
            .env("FIXTURE_ROOT", &self.root)
            .env("FIXTURE_MODE", mode)
            .envs(CALLER_VARIABLES.iter().copied())
            .stdin(Stdio::null())
            .output()
            .expect("the isolated swap runs")
    }

    fn opened(&self, version: &str) {
        self.opened_in("workspace home", version);
    }

    fn opened_in(&self, home: &str, version: &str) {
        assert_eq!(self.read("open.args"), format!("{}\n", self.app().display()));
        assert_eq!(self.read("open.version"), version);
        let recorded = self.read("open.env");
        let environment: BTreeMap<_, _> =
            recorded.lines().filter_map(|line| line.split_once('=')).collect();
        for (key, _) in CALLER_VARIABLES {
            assert!(!environment.contains_key(key), "{key} reached the app: {recorded}");
        }
        for (key, expected) in [
            ("HOME", self.root.join("login home").display().to_string()),
            ("USER", "owner".to_string()),
            ("LOGNAME", "owner-login".to_string()),
            ("SHELL", "/bin/zsh".to_string()),
            ("TMPDIR", self.root.join("temporary files").display().to_string()),
            ("LANG", "en_US.UTF-8".to_string()),
            ("PATH", SYSTEM_PATH.to_string()),
            ("ZENO_HOME", self.root.join(home).display().to_string()),
        ] {
            assert_eq!(environment.get(key).copied(), Some(expected.as_str()), "{key}: {recorded}");
        }
        assert!(!environment.contains_key("FIXTURE_ROOT"), "unlisted variables reached the app");
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap()
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_replacement_app_gets_the_login_environment_and_its_selected_home() {
    let swap = Swap::new("success");
    let ran = swap.run("success");
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    assert_eq!(swap.read("Installed Zeno.app/version"), "new");
    assert_eq!(swap.read("Previous Zeno.app/version"), "old");
    swap.opened("new");
}

/// Whoever runs the installer may be in a Zeno of another home, such as a headless one.
#[test]
fn a_replacement_app_opens_in_the_home_the_old_one_was_using() {
    let swap = Swap::new("another-home");
    let ran = swap.run("another-home");
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    swap.opened_in("another home", "new");
}

#[test]
fn an_app_reopened_after_a_move_failure_drops_the_callers_environment() {
    let swap = Swap::new("move-failure");
    let ran = swap.run("move-failure");
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(swap.read("Installed Zeno.app/version"), "old");
    assert!(!swap.root.join("Previous Zeno.app").exists());
    swap.opened("old");
}

#[test]
fn an_app_restored_after_a_copy_failure_drops_the_callers_environment() {
    let swap = Swap::new("copy-failure");
    let ran = swap.run("copy-failure");
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(swap.read("Installed Zeno.app/version"), "old");
    assert!(!swap.root.join("Previous Zeno.app").exists());
    assert_eq!(swap.read("partial-copy/version"), "partial");
    swap.opened("old");
}

/// Opening the app would show a window to somebody who had none.
#[test]
fn replacing_an_app_only_a_headless_zeno_runs_from_opens_nothing_and_names_it() {
    let swap = Swap::new("headless");
    let ran = swap.run("headless");
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    assert_eq!(swap.read("Installed Zeno.app/version"), "new");
    assert!(!swap.root.join("open.env").exists(), "an app was opened");
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(said.starts_with("headless: process "), "{said}");
    assert!(said.ends_with("swapped quit=0\n"), "{said}");
}

#[test]
fn replacing_an_app_that_was_not_running_opens_nothing() {
    let swap = Swap::new("stopped");
    let ran = swap.run("stopped");
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    assert_eq!(swap.read("Installed Zeno.app/version"), "new");
    assert!(!swap.root.join("open.env").exists());
}
