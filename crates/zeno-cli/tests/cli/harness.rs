//! `zeno harness install`, against harnesses that are scripts recording what they were asked:
//! a test never runs a real harness's install, which would write into the config of whoever runs
//! the suite.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;

use zeno_harness::{link_or_copy_executable, script_body_path, write_local_script, write_script};

const EXTRAS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras");
/// What `codex plugin list --json` prints with Zeno's plugin installed and on.
const PLUGIN_ON: &str = r#"{"installed": [{"pluginId": "zeno-codex@zeno", "enabled": true}]}"#;

/// A home with Zeno's adapters linked into it, as an install on an SSH machine leaves one, and
/// a `PATH` holding only the harnesses a test gives it.
struct Home(PathBuf);

impl Home {
    fn new(test: &str) -> Home {
        let root = std::env::temp_dir().join(format!("zeno-harness-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.zeno")).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::os::unix::fs::symlink(EXTRAS, root.join("home/.zeno/extras")).unwrap();
        Home(root)
    }

    /// A harness that writes its arguments to `<name>.ran`, a line per run, and exits `status`.
    fn harness(&self, name: &str, status: i32) {
        let body = format!(
            "echo \"$*\" >> '{}'\necho \"{name} said $1\"\nexit {status}\n",
            self.ran(name).display()
        );
        write_script(&self.0.join("bin").join(name), &body);
    }

    /// A `codex` that writes its arguments down as [`Home::harness`]'s does, lists `listing` as
    /// its marketplaces when asked for them as JSON until a marketplace is added, and then that
    /// one, says the plugin is on, and runs `features` for `features disable`.
    fn codex(&self, listing: &str, features: &str) {
        let body = format!(
            "echo \"$*\" >> '{ran}'\ncase \"$*\" in\n\
             'plugin marketplace list --json') if [ -e '{added}' ]; then read -r root < '{added}'; \
             printf '{{\"marketplaces\": [{{\"name\": \"zeno\", \"root\": \"%s\"}}]}}\\n' \"$root\"; \
             else printf '%s\\n' '{listing}'; fi; exit 0 ;;\n\
             'plugin marketplace add '*) echo \"$4\" > '{added}' ;;\n\
             'plugin list --json') printf '%s\\n' '{PLUGIN_ON}'; exit 0 ;;\n\
             'features disable daemon_auto_start') {features} ;;\n\
             esac\necho \"codex said $1\"\n",
            ran = self.ran("codex").display(),
            added = self.0.join("codex.added").display(),
        );
        write_script(&self.0.join("bin/codex"), &body);
    }

    /// The fake `codex` answering `codex plugin list --json` with `answer` instead of saying
    /// the plugin is on.
    fn codex_lists_plugins(&self, answer: &str) {
        let codex = script_body_path(&self.0.join("bin/codex"));
        let script = std::fs::read_to_string(&codex).unwrap().replacen(
            &format!("printf '%s\\n' '{PLUGIN_ON}'; exit 0"),
            answer,
            1,
        );
        std::fs::write(codex, script).unwrap();
    }

    /// What `codex plugin marketplace list --json` prints with `zeno` registered at `root`.
    fn listing(root: &Path) -> String {
        format!(r#"{{"marketplaces": [{{"name": "zeno", "root": "{}"}}]}}"#, root.display())
    }

    fn ran(&self, name: &str) -> PathBuf {
        self.0.join(format!("{name}.ran"))
    }

    fn asked(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.ran(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn extras(&self) -> PathBuf {
        self.0.join("home/.zeno/extras")
    }

    /// Codex's harness directory as Zeno finds it in this home, which is also the marketplace
    /// it registers.
    fn codex_directory(&self) -> PathBuf {
        self.extras().join("harnesses/codex")
    }

    fn zeno(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("PATH", self.0.join("bin"))
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn claude_code_is_installed_through_its_own_plugin_commands() {
    let home = Home::new("claude");
    home.harness("claude", 0);
    let ran = home.zeno(&["harness", "install", "claude-code"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let extras = home.extras();
    assert_eq!(
        home.asked("claude"),
        [
            format!("plugin marketplace add {}", extras.join("harnesses/claude").display()),
            "plugin install zeno@zeno".to_string()
        ]
    );
    let said = text(&ran.stdout);
    assert!(said.contains("claude said plugin"), "the harness's own output is passed on: {said}");
    assert!(
        said.contains(&extras.join("harnesses/claude/plugin/statusline.sh").display().to_string()),
        "the statusline, which no command sets, is left to the person: {said}"
    );
}

#[test]
fn a_dry_run_prints_what_would_run_and_runs_nothing() {
    let home = Home::new("dry");
    home.python();
    home.harness("codex", 0);
    let ran = home.zeno(&["harness", "install", "codex", "--dry-run"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(
        home.asked("codex"),
        Vec::<String>::new(),
        "a dry run must not invoke the harness, even to query its registration"
    );
    let said = text(&ran.stdout);
    let commands: Vec<&str> = said.lines().filter(|line| !line.starts_with('#')).collect();
    assert_eq!(
        commands,
        [
            format!("codex plugin marketplace add {}", home.codex_directory().display()),
            "codex plugin add zeno-codex@zeno".to_string(),
            "codex features disable daemon_auto_start".to_string()
        ],
        "every line that is not a comment is a command, so the answer pastes into a shell: {said}"
    );
}

#[test]
fn a_command_that_fails_stops_the_install_and_says_what_is_left() {
    let home = Home::new("fails");
    home.python();
    home.harness("codex", 1);
    let ran = home.zeno(&["harness", "install", "codex"]);
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(
        home.asked("codex"),
        [
            "plugin marketplace list --json",
            &format!("plugin marketplace add {}", home.codex_directory().display())
        ],
        "nothing ran after the failure"
    );
    let said = text(&ran.stderr);
    assert!(said.contains("codex plugin marketplace remove zeno"), "{said}");
    assert!(said.contains("codex plugin add zeno-codex@zeno"), "what is left: {said}");
}

/// After an update, Codex holds `zeno` at the earlier version's resolved path, and refuses to add
/// the new one beside it, so an install replaces it: an earlier version still kept under
/// `~/.zeno/daemon/`, as on an SSH machine, one in an app bundle, and one that is gone.
#[test]
fn codex_is_installed_again_over_an_earlier_zenos_marketplace() {
    for (case, earlier, exists) in [
        ("stale-daemon", "home/.zeno/daemon/0.13.0/extras", true),
        ("stale-bundle", "Zeno.app/Contents/Resources/extras", true),
        ("stale-gone", "home/.zeno/daemon/0.12.0/extras", false),
    ] {
        let home = Home::new(case);
        home.python();
        let earlier = home.0.join(earlier);
        if exists {
            std::fs::create_dir_all(&earlier).unwrap();
        }
        home.codex(&Home::listing(&earlier), "exit 0");
        let ran = home.zeno(&["harness", "install", "codex"]);
        assert_eq!(ran.status.code(), Some(0), "{case}: {}", text(&ran.stderr));
        assert_eq!(
            home.asked("codex"),
            [
                "plugin marketplace list --json".to_string(),
                "plugin marketplace remove zeno".to_string(),
                format!("plugin marketplace add {}", home.codex_directory().display()),
                "plugin add zeno-codex@zeno".to_string(),
                "features disable daemon_auto_start".to_string(),
            ],
            "{case}"
        );
        assert!(text(&ran.stdout).contains("refresh_adapters_at_launch = true"), "{case}");
    }
}

/// The commands an install prints, for a dry run or as what is left after a failure, paste into a
/// shell as they are, whatever the directory's path holds.
#[test]
fn codexs_printed_commands_paste_into_a_shell_whatever_the_path() {
    let home = Home::new("codex-quoted");
    let directory = home.0.join("My Disk's \"extras\"/codex");
    let ran = Command::new(Path::new(EXTRAS).join("harnesses/codex/helpers/install"))
        .arg("--dry-run")
        .env("ZENO_HARNESS_DIR", &directory)
        .output()
        .unwrap();
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    let add = text(&ran.stdout)
        .lines()
        .find(|line| line.starts_with("codex plugin marketplace add "))
        .unwrap_or_else(|| panic!("no add line in {}", text(&ran.stdout)))
        .to_string();
    let pasted = Command::new("/bin/sh")
        .args(["-c", &format!("printf '%s\\n' {}", &add["codex ".len()..])])
        .output()
        .unwrap();
    assert_eq!(
        text(&pasted.stdout),
        format!("plugin\nmarketplace\nadd\n{}\n", directory.display()),
        "{add}"
    );
}

/// Before Codex's adapter was a harness directory, Zeno registered the `extras` it sits in, and
/// a checkout's own registration is replaced like an install's.
#[test]
fn the_extras_codex_was_registered_from_before_it_was_a_directory_is_replaced() {
    let home = Home::new("before-directories");
    home.python();
    home.codex(&Home::listing(&Path::new(EXTRAS).canonicalize().unwrap()), "exit 0");
    let ran = home.zeno(&["harness", "install", "codex"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex")[1], "plugin marketplace remove zeno");
}

/// User-initiated install replaces a `zeno` marketplace registered at another path.
#[test]
fn install_replaces_any_other_registered_zeno_marketplace() {
    let home = Home::new("checkout");
    home.python();
    let checkout = home.0.join("src/zeno/extras");
    std::fs::create_dir_all(&checkout).unwrap();
    home.codex(&Home::listing(&checkout.canonicalize().unwrap()), "exit 0");
    let ran = home.zeno(&["harness", "install", "codex"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex")[1], "plugin marketplace remove zeno");
}

/// A Codex that has no `daemon_auto_start` has no shared app-server, so refusing the flag is done.
#[test]
fn a_codex_without_the_app_server_setting_is_installed_all_the_same() {
    let home = Home::new("old-codex");
    home.python();
    let unknown = "echo 'Error: Unknown feature flag: daemon_auto_start' >&2; exit 1";
    home.codex(r#"{"marketplaces": []}"#, unknown);
    let ran = home.zeno(&["harness", "install", "codex"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex").last().unwrap(), "features disable daemon_auto_start");
    assert!(text(&ran.stdout).contains("no shared app-server"), "{}", text(&ran.stdout));
}

#[test]
fn a_harness_that_is_not_here_is_named_with_what_to_run() {
    let home = Home::new("missing");
    let ran = home.zeno(&["harness", "install", "claude"]);
    assert_eq!(ran.status.code(), Some(1));
    let said = text(&ran.stderr);
    assert!(said.contains("`claude` could not be run"), "{said}");
    assert!(said.contains("claude plugin install zeno@zeno"), "{said}");
}

#[test]
fn opencode_runs_nothing_and_says_what_to_link() {
    let home = Home::new("opencode");
    home.harness("opencode", 0);
    let ran = home.zeno(&["harness", "install", "opencode"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(home.asked("opencode").is_empty());
    let said = text(&ran.stdout);
    let plugin = home.extras().join("harnesses/opencode/plugin/zeno.js");
    assert!(said.contains(&format!("ln -sf {}", plugin.display())), "{said}");
}

/// OpenCode's directory, copied out of what Zeno ships into a person's harness directories,
/// installs as it did: the same lines, with only where the directory is changed.
#[test]
fn a_shipped_harness_directory_moved_into_the_home_installs_the_same_way() {
    let home = Home::new("moved");
    let shipped = home.extras().join("harnesses/opencode");
    let before = text(&home.zeno(&["harness", "install", "opencode", "--dry-run"]).stdout);
    let mine = home.0.join("home/.zeno/harnesses/opencode");
    copy_directory(&shipped, &mine);
    let ran = home.zeno(&["harness", "install", "opencode", "--dry-run"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let after = text(&ran.stdout);
    assert_ne!(before, after, "the person's directory is the one used");
    assert_eq!(
        after.replace(&mine.display().to_string(), "<dir>"),
        before.replace(&shipped.display().to_string(), "<dir>")
    );
    let answer = home.zeno(&["--json", "harness", "install", "opencode", "--dry-run"]);
    let answer: serde_json::Value = serde_json::from_slice(&answer.stdout).expect("JSON");
    assert_eq!(answer["harness"], "opencode");
    assert_eq!(answer["directory"], mine.display().to_string().as_str());
}

/// A harness's own id names it for an install even when another harness, in a higher layer,
/// claims that id as an alias.
#[test]
fn an_install_by_id_is_not_redirected_by_another_harness_s_alias() {
    let home = Home::new("alias");
    let decoy = home.0.join("home/.zeno/harnesses/decoy");
    std::fs::create_dir_all(&decoy).unwrap();
    std::fs::write(
        decoy.join("manifest.toml"),
        "id = \"decoy\"\naliases = [\"opencode\"]\nversion = \"1\"\nmin_engine_version = 1\n\n\
         [[rules]]\nid = \"t\"\nstate = \"working\"\ncontains = [\"decoy\"]\n",
    )
    .unwrap();
    let answer = home.zeno(&["--json", "harness", "install", "opencode", "--dry-run"]);
    assert_eq!(answer.status.code(), Some(0), "{}", text(&answer.stderr));
    let answer: serde_json::Value = serde_json::from_slice(&answer.stdout).expect("JSON");
    assert_eq!(answer["harness"], "opencode");
}

fn copy_directory(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_directory(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Writes a `sprocket` harness directory at `directory` whose adapter, called `name`, hands
/// `sprocket-setup` its own `plugin.js`; returns that file's path.
fn sprocket(directory: &Path, name: &str) -> String {
    std::fs::create_dir_all(directory).unwrap();
    std::fs::write(
        directory.join("manifest.toml"),
        "id = \"sprocket\"\nversion = \"1\"\nmin_engine_version = 1\n\n[[rules]]\nid = \"t\"\n\
         state = \"working\"\ncontains = [\"sprocket\"]\n",
    )
    .unwrap();
    std::fs::write(directory.join("plugin.js"), "").unwrap();
    std::fs::write(
        directory.join("adapter.toml"),
        format!(
            "contract = 1\nname = \"{name}\"\n[install]\n\
             run = [[\"sprocket-setup\", \"add\", \"{{dir}}/plugin.js\"]]\n\
             then = [\"Restart Sprocket.\"]\n"
        ),
    )
    .unwrap();
    directory.join("plugin.js").display().to_string()
}

/// Writes a `sprocket` harness directory at `directory` whose adapter installs, checks and
/// refreshes through helpers: shell scripts that write their arguments, harness, directory and
/// working directory to `<helper>.ran` beside the directory, then run `body`.
fn helped_sprocket(directory: &Path, bodies: &[(&str, &str)]) {
    sprocket(directory, "Sprocket");
    std::fs::write(
        directory.join("adapter.toml"),
        "contract = 1\nname = \"Sprocket\"\n[install]\nthen = [\"Restart Sprocket.\"]\n\
         on_failure = \"Sprocket's log says more: {dir}/plugin.js\"\n\
         [helpers]\ninstall = \"{dir}/bin/install\"\ndiffers = \"{dir}/bin/differs\"\n\
         refresh = \"{dir}/bin/refresh\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(directory.join("bin")).unwrap();
    for helper in ["install", "differs", "refresh"] {
        let body =
            bodies.iter().find(|(name, _)| *name == helper).map_or("exit 0", |(_, body)| body);
        let log = directory.with_file_name(format!("{helper}.ran"));
        let path = directory.join("bin").join(helper);
        write_local_script(
            &path,
            &format!(
                "echo \"$* | $ZENO_HARNESS | $ZENO_HARNESS_DIR | $(pwd -P)\" >> '{}'\n\
                 {body}\n",
                log.display()
            ),
        );
    }
}

fn helper_runs(directory: &Path, helper: &str) -> Vec<String> {
    std::fs::read_to_string(directory.with_file_name(format!("{helper}.ran")))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// An adapter with an install helper installs by running it, in its own directory with its
/// harness named, and a dry run asks the helper what it would run.
#[test]
fn an_install_helper_runs_in_its_directory_and_answers_a_dry_run() {
    let home = Home::new("install-helper");
    let directory = home.0.join("home/.zeno/harnesses/sprocket");
    let dry_run = "if [ \"$1\" = --dry-run ]; then echo 'sprocket add x'; \
                   echo '# Nothing was asked of Sprocket.'; exit 0; fi\necho installed";
    helped_sprocket(&directory, &[("install", dry_run)]);
    let real = directory.canonicalize().unwrap().display().to_string();

    let dry = home.zeno(&["harness", "install", "sprocket", "--dry-run"]);
    assert_eq!(dry.status.code(), Some(0), "{}", text(&dry.stderr));
    assert_eq!(
        text(&dry.stdout),
        "sprocket add x\n# Nothing was asked of Sprocket.\n# Restart Sprocket.\n"
    );
    let json = home.zeno(&["--json", "harness", "install", "sprocket", "--dry-run"]);
    let answer: serde_json::Value = serde_json::from_slice(&json.stdout).expect("JSON");
    assert_eq!(answer["commands"], serde_json::json!(["sprocket add x"]));
    assert_eq!(answer["then"][0], "Nothing was asked of Sprocket.");
    assert_eq!(answer["ran"], false);

    let ran = home.zeno(&["harness", "install", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let helper = directory.join("bin/install").display().to_string();
    assert_eq!(text(&ran.stdout), format!("$ {helper}\ninstalled\nRestart Sprocket.\n"));
    let runs = helper_runs(&directory, "install");
    let shown = directory.display().to_string();
    assert_eq!(runs[0], format!("--dry-run | sprocket | {shown} | {real}"));
    assert_eq!(runs[2], format!(" | sprocket | {shown} | {real}"));
}

/// A failed install helper stops the install, passes on what it said, and adds the adapter's
/// own line about failing.
#[test]
fn a_failed_install_helper_says_so_with_the_adapter_s_failure_line() {
    let home = Home::new("install-helper-fails");
    let directory = home.0.join("home/.zeno/harnesses/sprocket");
    helped_sprocket(&directory, &[("install", "echo 'no sprocket here' >&2; exit 5")]);
    let ran = home.zeno(&["harness", "install", "sprocket"]);
    assert_eq!(ran.status.code(), Some(1));
    let said = text(&ran.stderr);
    assert!(said.starts_with("no sprocket here\n"), "{said}");
    assert!(said.contains("failed (exit status: 5)"), "{said}");
    assert!(said.contains("Sprocket's log says more:"), "{said}");
    assert!(!text(&ran.stdout).contains("Restart Sprocket."), "{}", text(&ran.stdout));
}

/// A `differs` helper that exits with whatever `copy-state` beside the directory says, 3 (no
/// copy) without one, and a `refresh` helper that runs `refresh`.
fn refreshing_sprocket(home: &Home, refresh: &str) -> PathBuf {
    let directory = home.0.join("home/.zeno/harnesses/sprocket");
    helped_sprocket(
        &directory,
        &[
            (
                "differs",
                "exit \"$(/bin/cat \"$ZENO_HARNESS_DIR/../copy-state\" 2>/dev/null || echo 3)\"",
            ),
            ("refresh", refresh),
        ],
    );
    directory
}

fn copy_state(directory: &Path, state: &str) {
    std::fs::write(directory.with_file_name("copy-state"), state).unwrap();
}

fn last_check(home: &Home) -> serde_json::Value {
    check_of(home, "sprocket")
}

fn check_of(home: &Home, harness: &str) -> serde_json::Value {
    let path = home.0.join(format!("home/.zeno/state/adapter-copies/{harness}.json"));
    serde_json::from_slice(&std::fs::read(path).expect("the check was written down")).unwrap()
}

/// A refresh asks the `differs` helper first, runs `refresh` only for a copy that differs, and
/// checks the copy matches afterwards; each answer is written down for a window to read.
#[test]
fn a_directory_adapter_refreshes_only_a_copy_that_differs() {
    let home = Home::new("refresh-helper");
    let directory =
        refreshing_sprocket(&home, "echo 0 > ../copy-state; echo 'Sprocket refreshed.'");

    let absent = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(absent.status.code(), Some(0), "{}", text(&absent.stderr));
    assert_eq!(text(&absent.stdout), "Sprocket's adapter is not installed; nothing to refresh.\n");
    assert_eq!(last_check(&home)["copy"], "none");

    copy_state(&directory, "0");
    let matching = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(text(&matching.stdout), "Sprocket's copy of the adapter matches this Zeno's.\n");
    assert!(helper_runs(&directory, "refresh").is_empty(), "a matching copy is left alone");

    copy_state(&directory, "10");
    let ran = home.zeno(&["--json", "harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let answer: serde_json::Value = serde_json::from_slice(&ran.stdout).expect("JSON");
    assert_eq!(
        answer,
        serde_json::json!({"harness": "sprocket", "outcome": "Sprocket refreshed."})
    );
    assert_eq!(helper_runs(&directory, "refresh").len(), 1);
    let checked = last_check(&home);
    assert_eq!(checked["copy"], "matches");
    assert!(checked["refreshed_at_ms"].is_i64(), "{checked}");
}

/// A refresh that leaves the copy differing, or that fails, is a failure that says so.
#[test]
fn a_refresh_that_does_not_take_is_a_failure() {
    let home = Home::new("refresh-helper-fails");
    let directory = refreshing_sprocket(&home, "echo 'did nothing'");
    copy_state(&directory, "10");
    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(text(&ran.stderr).contains("its copy still differs"), "{}", text(&ran.stderr));
    assert_eq!(last_check(&home)["copy"], "differs");

    let home = Home::new("refresh-helper-errs");
    let directory = refreshing_sprocket(&home, "echo 'no sprocket' >&2; exit 9");
    copy_state(&directory, "10");
    let said = text(&home.zeno(&["harness", "refresh", "sprocket"]).stderr);
    assert!(said.contains("exit status: 9: no sprocket"), "{said}");
    assert!(said.contains("was not refreshed"), "{said}");

    copy_state(&directory, "7");
    let said = text(&home.zeno(&["harness", "refresh", "sprocket"]).stderr);
    assert!(said.contains("differs helper") && said.contains("failed"), "{said}");
}

/// A refresh helper may decline, and what it says is the answer.
#[test]
fn a_refresh_helper_may_leave_the_copy_alone() {
    let home = Home::new("refresh-helper-declines");
    let directory = refreshing_sprocket(&home, "echo 'Sprocket uses another source.'; exit 4");
    copy_state(&directory, "10");
    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(text(&ran.stdout), "Sprocket uses another source.\n");
}

/// `--all` refreshes every adapter that can be, and a harness that cannot be refreshed is refused
/// naming those that can.
#[test]
fn every_refreshable_adapter_is_refreshed_with_all() {
    let home = Home::new("refresh-all");
    home.python();
    let directory =
        refreshing_sprocket(&home, "echo 0 > ../copy-state; echo 'Sprocket refreshed.'");
    copy_state(&directory, "10");
    let ran = home.zeno(&["harness", "refresh", "--all"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let said = text(&ran.stdout);
    assert!(said.contains("Sprocket refreshed.\n"), "{said}");
    assert!(said.contains("Codex's adapter is not installed"), "{said}");

    let refused = home.zeno(&["harness", "refresh", "opencode"]);
    assert_eq!(refused.status.code(), Some(1));
    let said = text(&refused.stderr);
    assert!(said.contains("codex") && said.contains("sprocket"), "{said}");
    let neither = home.zeno(&["harness", "refresh"]);
    assert_eq!(neither.status.code(), Some(2), "{}", text(&neither.stderr));
}

/// Installing through a directory with a `differs` helper writes down what the copy is, and the
/// reminders for somebody replacing Zeno name its refresh.
#[test]
fn an_install_writes_down_the_copy_and_reminders_name_its_refresh() {
    let home = Home::new("install-checks");
    let directory = refreshing_sprocket(&home, "exit 0");
    copy_state(&directory, "0");
    let ran = home.zeno(&["harness", "install", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(last_check(&home)["copy"], "matches");
    let reminders = text(&home.zeno(&["harness", "copy-reminders"]).stdout);
    assert!(
        reminders.contains(
            "Sprocket keeps its own copy of Zeno's adapter: zeno harness refresh sprocket."
        ),
        "{reminders}"
    );
}

/// A harness directory a person wrote installs through the commands its adapter.toml names,
/// run in its own directory's terms.
#[test]
fn a_person_s_harness_directory_installs_through_its_own_commands() {
    let home = Home::new("own-commands");
    home.harness("sprocket-setup", 0);
    let plugin = sprocket(&home.0.join("home/.zeno/harnesses/sprocket"), "Sprocket");

    let dry = home.zeno(&["harness", "install", "sprocket", "--dry-run"]);
    assert_eq!(text(&dry.stdout), format!("sprocket-setup add {plugin}\n# Restart Sprocket.\n"));
    assert!(home.asked("sprocket-setup").is_empty(), "a dry run runs nothing");

    let ran = home.zeno(&["harness", "install", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("sprocket-setup"), [format!("add {plugin}")]);
    assert!(text(&ran.stdout).ends_with("Restart Sprocket.\n"), "{}", text(&ran.stdout));
}

/// On the machine a harness directory was synced to, it installs from the synced copy, until
/// the machine has a directory of its own under the same id, which is installed instead.
#[test]
fn a_synced_harness_directory_installs_until_the_machine_has_its_own() {
    let home = Home::new("synced-install");
    home.harness("sprocket-setup", 0);
    let synced = sprocket(&home.0.join("home/.zeno/synced/harnesses/sprocket"), "Sprocket");

    let dry = home.zeno(&["harness", "install", "sprocket", "--dry-run"]);
    assert_eq!(text(&dry.stdout), format!("sprocket-setup add {synced}\n# Restart Sprocket.\n"));
    let ran = home.zeno(&["harness", "install", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("sprocket-setup"), [format!("add {synced}")]);

    let own = sprocket(&home.0.join("home/.zeno/harnesses/sprocket"), "My Sprocket");
    let dry = home.zeno(&["harness", "install", "sprocket", "--dry-run"]);
    assert_eq!(text(&dry.stdout), format!("sprocket-setup add {own}\n# Restart Sprocket.\n"));
}

/// `check` reads a harness directory as the daemon would, and says why it would not load one.
#[test]
fn check_reads_a_harness_directory_as_the_daemon_would() {
    let home = Home::new("check-directory");
    let shipped = home.extras().join("harnesses/opencode");
    let ran = home.zeno(&["harness", "check", &shipped.display().to_string()]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let said = text(&ran.stdout);
    assert!(said.contains("the harness opencode") && said.contains("adapter OpenCode"), "{said}");
    assert!(!said.contains(", from "), "its own adapter: {said}");
    assert!(said.contains("would be used over Zeno's own opencode"), "{said}");

    let later = home.0.join("later");
    copy_directory(&shipped, &later.join("opencode"));
    let adapter = later.join("opencode/adapter.toml");
    let text_now = std::fs::read_to_string(&adapter).unwrap();
    std::fs::write(&adapter, text_now.replace("contract = 1", "contract = 2")).unwrap();
    let ran = home.zeno(&["harness", "check", &later.join("opencode").display().to_string()]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let warned = text(&ran.stdout);
    assert!(warned.contains("written for contract 2"), "{warned}");
    assert!(warned.contains("detection is kept without the adapter"), "{warned}");
}

/// A directory with no adapter of its own, put among a person's, leaves the daemon the adapter of
/// the layer below it, and `check` names that one and where it is.
#[test]
fn check_names_the_adapter_the_daemon_would_keep() {
    let home = Home::new("check-kept-adapter");
    let shipped = home.extras().join("harnesses/opencode");
    let mine = home.0.join("mine/opencode");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::copy(shipped.join("manifest.toml"), mine.join("manifest.toml")).unwrap();
    let checked = mine.display().to_string();

    let ran = home.zeno(&["harness", "check", &checked]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let said = text(&ran.stdout);
    assert!(said.contains("adapter OpenCode, from "), "the shipped adapter: {said}");
    assert!(said.contains("harnesses/opencode."), "{said}");

    let ran = home.zeno(&["--json", "harness", "check", &checked]);
    let answer: serde_json::Value = serde_json::from_slice(&ran.stdout).expect("JSON");
    assert_eq!(answer["adapter"], "OpenCode", "{answer}");
    let from = answer["adapter_directory"].as_str().expect("a directory");
    assert!(from.ends_with("harnesses/opencode") && from != checked, "{answer}");
}

#[test]
fn a_harness_without_an_adapter_or_a_zeno_without_adapters_is_refused() {
    let home = Home::new("refused");
    let ran = home.zeno(&["harness", "install", "gemini"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(text(&ran.stderr).contains("agy, claude, codex, opencode"), "{}", text(&ran.stderr));

    std::fs::remove_file(home.extras()).unwrap();
    let ran = home.zeno(&["harness", "install", "codex", "--dry-run"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(text(&ran.stderr).contains("has no adapters beside it"), "{}", text(&ran.stderr));
}

#[test]
fn the_json_answer_lists_the_commands_and_whether_they_ran() {
    let home = Home::new("json");
    let ran = home.zeno(&["--json", "harness", "install", "claude-code", "--dry-run"]);
    let answer: serde_json::Value = serde_json::from_slice(&ran.stdout).expect("JSON");
    assert_eq!(answer["ran"], false);
    assert_eq!(answer["commands"][1], "claude plugin install zeno@zeno");
    let directory = home.extras().join("harnesses/claude");
    assert_eq!(answer["directory"], directory.display().to_string());
}

#[test]
fn a_codex_json_dry_run_never_queries_the_harness() {
    let home = Home::new("codex-json-dry");
    home.python();
    home.harness("codex", 0);
    let ran = home.zeno(&["--json", "harness", "install", "codex", "--dry-run"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let answer: serde_json::Value = serde_json::from_slice(&ran.stdout).expect("JSON");
    assert_eq!(answer["ran"], false);
    assert!(home.asked("codex").is_empty(), "a JSON dry run must not run Codex");
    assert_eq!(answer["commands"][1], "codex plugin add zeno-codex@zeno");
}

#[test]
fn a_harness_with_no_adapter_is_refused_naming_every_harness_with_one() {
    let home = Home::new("help");
    let said = text(&home.zeno(&["harness", "install", "gemini"]).stderr);
    for shipped in std::fs::read_dir(Path::new(EXTRAS).join("harnesses")).unwrap() {
        let id = shipped.unwrap().file_name().into_string().unwrap();
        assert!(said.contains(&id), "the refusal leaves out {id}: {said}");
    }
}

impl Home {
    fn copy(&self) -> PathBuf {
        self.0.join("home/.codex/plugins/cache/zeno/zeno-codex/local")
    }

    /// Zeno's Codex plugin as Codex installs it, over any copy already there, and the
    /// `python3` Codex's helpers run under.
    fn copied_plugin(&self) {
        self.python();
        let _ = std::fs::remove_dir_all(self.copy());
        copy_directory(&Path::new(EXTRAS).join("harnesses/codex/plugin"), &self.copy());
    }

    fn refresh_codex(&self, listing: &str) {
        self.codex(listing, "exit 93");
        let path = script_body_path(&self.0.join("bin/codex"));
        let mut script = std::fs::read_to_string(&path).unwrap();
        write!(
            script,
            "\nif [ \"$*\" = 'plugin add zeno-codex@zeno' ]; then\n\
             /bin/cp -R '{EXTRAS}/harnesses/codex/plugin/.' '{}'\nfi\n",
            self.copy().display()
        )
        .unwrap();
        std::fs::write(path, script).unwrap();
    }

    fn refresh(&self) -> Output {
        self.zeno(&["harness", "refresh", "codex"])
    }
}

#[test]
fn refresh_leaves_a_codex_without_a_plugin_alone() {
    let home = Home::new("refresh-no-plugin");
    home.python();
    home.harness("codex", 0);
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(home.asked("codex").is_empty());
    assert!(text(&ran.stdout).contains("not installed"), "{}", text(&ran.stdout));
}

#[test]
fn refresh_preserves_hook_trust_when_the_content_matches() {
    let home = Home::new("refresh-matches");
    home.copied_plugin();
    home.harness("codex", 0);
    std::fs::write(home.copy().join("README.md"), "an older README").unwrap();
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    // `differs` only compares the plugin files and runs no Codex command when they match.
    let asked = home.asked("codex");
    assert_eq!(asked, Vec::<String>::new(), "unchanged hooks must not run codex");
    assert!(text(&ran.stdout).contains("matches"), "{}", text(&ran.stdout));
}

#[test]
fn refresh_updates_changed_hooks_without_changing_codex_features() {
    let home = Home::new("refresh-changed");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.refresh_codex(&Home::listing(&home.codex_directory()));
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(
        home.asked("codex"),
        [
            "plugin marketplace list --json".to_string(),
            format!("plugin marketplace add {}", home.codex_directory().display()),
            "plugin list --json".to_string(),
            "plugin add zeno-codex@zeno".to_string(),
        ]
    );
    assert_eq!(
        std::fs::read(home.copy().join("hooks/hooks.json")).unwrap(),
        std::fs::read(Path::new(EXTRAS).join("harnesses/codex/plugin/hooks/hooks.json")).unwrap()
    );
    assert!(text(&ran.stdout).contains("refreshed"), "{}", text(&ran.stdout));
}

#[test]
fn refresh_never_removes_a_marketplace_pointing_elsewhere() {
    let home = Home::new("refresh-other-version");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    let earlier = home.0.join("home/.zeno/daemon/0.13.0/extras");
    home.refresh_codex(&Home::listing(&earlier));
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex"), ["plugin marketplace list --json"]);
    assert!(text(&ran.stdout).contains("another source"), "{}", text(&ran.stdout));
    assert!(text(&ran.stdout).contains("zeno harness install codex"), "{}", text(&ran.stdout));
}

#[test]
fn refresh_never_adds_a_marketplace_that_is_not_registered() {
    let home = Home::new("refresh-no-marketplace");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.codex(r#"{"marketplaces": []}"#, "exit 93");
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex"), ["plugin marketplace list --json"]);
    assert!(text(&ran.stdout).contains("not registered"), "{}", text(&ran.stdout));
}

#[test]
fn refresh_does_not_replace_a_marketplace_from_a_checkout() {
    let home = Home::new("refresh-checkout");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    let checkout = home.0.join("src/zeno/extras");
    std::fs::create_dir_all(&checkout).unwrap();
    home.codex(&Home::listing(&checkout), "exit 93");
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex"), ["plugin marketplace list --json"]);
    assert!(text(&ran.stdout).contains("another source"), "{}", text(&ran.stdout));
}

#[test]
fn a_failed_refresh_reports_which_command_failed_and_preserves_the_copy() {
    let home = Home::new("refresh-failure");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.harness("codex", 1);
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(1));
    let said = text(&ran.stderr);
    assert!(said.contains("codex plugin marketplace list --json"), "{said}");
    assert!(said.contains("zeno harness refresh codex"), "{said}");
    assert_eq!(std::fs::read_to_string(home.copy().join("hooks/hooks.json")).unwrap(), "{}");
}

#[test]
fn concurrent_refreshes_do_not_run_codex_twice() {
    use std::os::fd::AsRawFd;
    let home = Home::new("refresh-locked");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.harness("codex", 0);
    let lock =
        std::fs::File::create(home.0.join("home/.codex/plugins/.zeno-refresh.lock")).unwrap();
    // SAFETY: lock owns the open file descriptor until this test ends.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(home.asked("codex").is_empty());
    assert!(text(&ran.stdout).contains("already refreshing"), "{}", text(&ran.stdout));
}

#[test]
fn an_invalid_marketplace_listing_is_a_refresh_failure() {
    let home = Home::new("refresh-invalid-listing");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.codex("not JSON", "exit 93");
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(1));
    assert!(text(&ran.stderr).contains("not JSON"), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex"), ["plugin marketplace list --json"]);
}

#[test]
fn codex_success_without_a_refreshed_copy_is_reported_as_a_failure() {
    let home = Home::new("refresh-still-stale");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.codex(&Home::listing(&home.codex_directory().canonicalize().unwrap()), "exit 93");
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(1));
    assert!(text(&ran.stderr).contains("still differs"), "{}", text(&ran.stderr));
    assert_eq!(home.asked("codex").last().unwrap(), "plugin add zeno-codex@zeno");
}

#[test]
fn automatic_refresh_uses_the_login_profiles_path_and_codex_home() {
    let home = Home::new("refresh-login");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.refresh_codex(&Home::listing(&home.codex_directory().canonicalize().unwrap()));
    let custom = home.0.join("custom-codex");
    std::fs::rename(home.0.join("home/.codex"), &custom).unwrap();
    let copy = custom.join("plugins/cache/zeno/zeno-codex/local");
    let codex = script_body_path(&home.0.join("bin/codex"));
    let script = std::fs::read_to_string(&codex)
        .unwrap()
        .replace(&home.copy().display().to_string(), &copy.display().to_string());
    std::fs::write(codex, script).unwrap();
    std::fs::write(
        home.0.join("home/.zprofile"),
        format!("export CODEX_HOME='{}'\n", custom.display()),
    )
    .unwrap();
    std::fs::write(
        home.0.join("home/.zshrc"),
        format!(
            "echo 'login profile output'\nexport PATH='{}:/usr/bin:/bin'\n",
            home.0.join("bin").display()
        ),
    )
    .unwrap();
    // Stand-in for a login interactive shell: sources the scratch home's profiles and runs the
    // `-c` command without invoking the machine's /etc/zprofile or /etc/zshrc.
    let fake_shell = home.0.join("bin/fake-login-shell");
    write_script(
        &fake_shell,
        "[ -f \"$HOME/.zprofile\" ] && . \"$HOME/.zprofile\"\n\
         [ -f \"$HOME/.zshrc\" ] && . \"$HOME/.zshrc\"\n\
         while [ \"$#\" -gt 0 ]; do\n\
           case \"$1\" in\n\
             -c) shift; eval \"$1\"; exit \"$?\" ;;\n\
             *) shift ;;\n\
           esac\n\
         done\n",
    );
    let ran = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["harness", "refresh", "codex", "--login"])
        .env_clear()
        .env("HOME", home.0.join("home"))
        .env("SHELL", &fake_shell)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(text(&ran.stdout).contains("refreshed"), "{}", text(&ran.stdout));
    assert!(!text(&ran.stdout).contains("login profile output"));
    assert_eq!(
        std::fs::read(copy.join("hooks/hooks.json")).unwrap(),
        std::fs::read(Path::new(EXTRAS).join("harnesses/codex/plugin/hooks/hooks.json")).unwrap()
    );
    assert_eq!(
        home.asked("codex"),
        [
            "plugin marketplace list --json".to_string(),
            format!("plugin marketplace add {}", home.codex_directory().display()),
            "plugin list --json".to_string(),
            "plugin add zeno-codex@zeno".to_string(),
        ]
    );
}

/// Adding the plugin again turns it on (Codex 0.173) and Codex has no command to turn it off, so a
/// refresh leaves a plugin Codex says is turned off as it is, and says why, rather than editing
/// Codex's config.
#[test]
fn a_refresh_leaves_a_turned_off_plugin_and_codexs_config_alone() {
    let home = Home::new("refresh-turned-off");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    home.refresh_codex(&Home::listing(&home.codex_directory().canonicalize().unwrap()));
    home.codex_lists_plugins(&format!(
        "printf '%s\\n' '{}'; exit 0",
        PLUGIN_ON.replace("true", "false")
    ));
    let config = home.0.join("home/.codex/config.toml");
    let turned_off = "model = \"x\"\n\n[plugins.\"zeno-codex@zeno\"]\nenabled = false\n";
    std::fs::write(&config, turned_off).unwrap();
    let ran = home.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(
        text(&ran.stdout).contains("is turned off, so its copy was left alone"),
        "{}",
        text(&ran.stdout)
    );
    assert_eq!(home.asked("codex"), home.registered_then_asked());
    assert_eq!(std::fs::read_to_string(home.copy().join("hooks/hooks.json")).unwrap(), "{}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), turned_off);
}

/// When Codex cannot say whether the plugin is on, the copy is left alone too: adding it would
/// turn on a plugin the person may have turned off.
#[test]
fn a_refresh_leaves_the_copy_alone_when_codex_cannot_say_whether_the_plugin_is_on() {
    for (case, answer) in [
        ("fails", "echo 'plugin list exploded' >&2; exit 1"),
        ("garbled", "echo 'not json'; exit 0"),
    ] {
        let home = Home::new(&format!("refresh-unsure-{case}"));
        home.copied_plugin();
        std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
        home.refresh_codex(&Home::listing(&home.codex_directory().canonicalize().unwrap()));
        home.codex_lists_plugins(answer);
        let ran = home.refresh();
        assert_eq!(ran.status.code(), Some(0), "{case}: {}", text(&ran.stderr));
        assert!(text(&ran.stdout).contains("may be turned off"), "{case}: {}", text(&ran.stdout));
        assert_eq!(home.asked("codex"), home.registered_then_asked(), "{case}");
    }
}

/// `codex plugin list` can hang on the network, and Codex's config says whether the plugin is on.
/// Unless it plainly says so, the refresh stops and says that Codex is what is waiting.
#[test]
fn a_refresh_goes_on_without_a_plugin_listing_only_when_codexs_config_turns_the_plugin_on() {
    for (case, enabled) in [("on", "true"), ("off", "false")] {
        let home = Home::new(&format!("refresh-listing-hangs-{case}"));
        home.copied_plugin();
        std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
        home.refresh_codex(&Home::listing(&home.codex_directory().canonicalize().unwrap()));
        home.codex_lists_plugins("exec /bin/sleep 60");
        let config = home.0.join("home/.codex/config.toml");
        let text = format!("[plugins.\"zeno-codex@zeno\"]\nenabled = {enabled}\n");
        std::fs::write(&config, &text).unwrap();
        let ran = home.refresh();
        assert_eq!(std::fs::read_to_string(&config).unwrap(), text, "{case}");
        let mut asked = home.registered_then_asked();
        if case == "on" {
            asked.push("plugin add zeno-codex@zeno".to_string());
            assert_eq!(ran.status.code(), Some(0), "{}", self::text(&ran.stderr));
            assert!(self::text(&ran.stdout).contains("refreshed"));
        } else {
            let said = self::text(&ran.stderr);
            assert_eq!(ran.status.code(), Some(1), "{said}");
            assert!(said.contains("Codex itself is waiting, probably on the network"), "{said}");
        }
        assert_eq!(home.asked("codex"), asked, "{case}");
    }
}

#[test]
fn codexs_config_turns_the_plugin_on_only_when_it_says_so_plainly() {
    const TABLE: &str = "[plugins.\"zeno-codex@zeno\"]\n";
    let home = Home::new("codex-config-enabled");
    let trusted = "[hooks.state.\"zeno-codex@zeno:hooks/hooks.json:stop:0:0\"]\nenabled = false\n";
    for (config, expected) in [
        (format!("model = \"x\"\n\n{TABLE}enabled = true # mine\n\n{trusted}"), "True"),
        (format!("{TABLE}enabled = false\n"), "False"),
        (format!("{TABLE}\n[other]\nenabled = true\n"), "False"),
        (format!("{TABLE}enabled = true\n[profiles.x.{}enabled = false\n", &TABLE[1..]), "False"),
        (format!("{TABLE}# enabled = true\n"), "False"),
        (format!("note = \"\"\"\n{TABLE}enabled = true\n\"\"\"\n"), "False"),
        ("plugins = { \"zeno-codex@zeno\" = { enabled = true } }\n".to_string(), "False"),
        (String::new(), "False"),
    ] {
        std::fs::write(home.0.join("config.toml"), &config).unwrap();
        let ran = Command::new("python3")
            .args(["-B", "-c"])
            .arg(
                "import sys, pathlib\nfrom codex_plugin import enabled_in_config\n\
                 print(enabled_in_config(pathlib.Path(sys.argv[1])))",
            )
            .arg(&home.0)
            .current_dir(Path::new(EXTRAS).join("harnesses/codex/helpers"))
            .output()
            .unwrap();
        let answered = text(&ran.stdout);
        assert_eq!(answered.trim(), expected, "{config}\n{}", text(&ran.stderr));
    }
}

/// When Codex cannot list its marketplaces, as after updating in place a Zeno that registered
/// its own `extras`, Zeno replaces nothing. A copy that matches is left as it is, since Codex
/// still runs it; one that differs fails the refresh with Codex's reason and names the install,
/// which registers this directory over the broken marketplace.
#[test]
fn a_registration_codex_cannot_list_is_left_for_an_install_to_replace() {
    let matching = Home::new("refresh-unlistable-matching");
    matching.broken_registration(&matching.extras());
    let ran = matching.refresh();
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(matching.asked("codex"), Vec::<String>::new());

    let differing = Home::new("refresh-unlistable-differing");
    differing.broken_registration(&differing.extras());
    std::fs::write(differing.copy().join("hooks/hooks.json"), "{}").unwrap();
    let ran = differing.refresh();
    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stdout));
    let said = text(&ran.stderr);
    assert!(said.contains("does not contain a supported manifest"), "{said}");
    assert!(said.contains("zeno harness install codex"), "{said}");
    assert_eq!(differing.asked("codex"), ["plugin marketplace list --json"]);

    let home = Home::new("install-over-unlistable");
    home.broken_registration(&home.extras());
    let codex = script_body_path(&home.0.join("bin/codex"));
    let script = std::fs::read_to_string(&codex).unwrap().replacen("exit 93", "exit 0", 1);
    std::fs::write(&codex, script).unwrap();
    let ran = home.zeno(&["harness", "install", "codex"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(!home.asked("codex").contains(&"plugin marketplace remove zeno".to_string()));
    assert_eq!(home.codex_differs(None), Some(0));
}

impl Home {
    /// Zeno's plugin installed from a `zeno` marketplace at `old`, which Codex 0.173 cannot
    /// list and says so, until a marketplace is added again.
    fn broken_registration(&self, old: &Path) {
        self.copied_plugin();
        self.refresh_codex(&Home::listing(&self.codex_directory()));
        let codex = script_body_path(&self.0.join("bin/codex"));
        let script = std::fs::read_to_string(&codex).unwrap().replacen(
            "else printf",
            &format!(
                "else echo 'Error: failed to load marketplace(s):' >&2; \
                 echo '- `zeno` at {}: marketplace root does not contain a supported manifest' \
                 >&2; exit 1; printf",
                old.display()
            ),
            1,
        );
        std::fs::write(&codex, script).unwrap();
    }
}

/// The files Codex reads to install the plugin, which no `adapter.toml` path names, ship with it:
/// the marketplace, the plugin it offers, and the plugin's hooks.
#[test]
fn codexs_marketplace_offers_the_plugin_it_ships() {
    let directory = Path::new(EXTRAS).join("harnesses/codex");
    let marketplace: serde_json::Value = serde_json::from_slice(
        &std::fs::read(directory.join(".agents/plugins/marketplace.json")).unwrap(),
    )
    .unwrap();
    let plugin = &marketplace["plugins"][0];
    assert_eq!(plugin["name"], "zeno-codex");
    let source = directory.join(plugin["source"].as_str().unwrap());
    for file in [".codex-plugin/plugin.json", "hooks/hooks.json"] {
        assert!(source.join(file).is_file(), "{} is missing", source.join(file).display());
    }
    assert!(directory.join("helpers/codex_plugin.py").is_file());
}

impl Home {
    /// What a refresh asks Codex before it adds a plugin that is not turned on: the marketplace
    /// listing, the marketplace added again, and whether the plugin is on.
    fn registered_then_asked(&self) -> Vec<String> {
        vec![
            "plugin marketplace list --json".to_string(),
            format!("plugin marketplace add {}", self.codex_directory().display()),
            "plugin list --json".to_string(),
        ]
    }

    /// What Codex's `differs` helper answers about the copy in this home, run as Zeno runs it.
    fn codex_differs(&self, codex_home: Option<&Path>) -> Option<i32> {
        let mut command = Command::new(Path::new(EXTRAS).join("harnesses/codex/helpers/differs"));
        command
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("PATH", self.0.join("bin"))
            .env("ZENO_HARNESS_DIR", Path::new(EXTRAS).join("harnesses/codex"))
            .env("ZENO_HOME", self.0.join("home/.zeno"));
        if let Some(codex_home) = codex_home {
            command.env("CODEX_HOME", codex_home);
        }
        command.output().unwrap().status.code()
    }
}

/// Codex's copy is compared file by file with the plugin this directory ships, documentation
/// aside, and the newest copy is the one Codex runs.
#[test]
fn codexs_copy_differs_when_a_shipped_file_is_missing_or_changed() {
    let home = Home::new("codex-differs");
    home.python();
    assert_eq!(home.codex_differs(None), Some(3), "no copy");
    home.copied_plugin();
    assert_eq!(home.codex_differs(None), Some(0), "the shipped plugin");
    std::fs::write(home.copy().join("README.md"), "# an older readme").unwrap();
    assert_eq!(home.codex_differs(None), Some(0), "documentation alone");
    std::fs::write(home.copy().join("skills/zeno/SKILL.md"), "an older skill").unwrap();
    assert_eq!(home.codex_differs(None), Some(10), "the skill the agent reads");
    home.copied_plugin();
    std::fs::remove_file(home.copy().join("skills/zeno/SKILL.md")).unwrap();
    assert_eq!(home.codex_differs(None), Some(10), "the skill missing");
    home.copied_plugin();
    std::fs::write(home.copy().join("hooks/hooks.json"), "{}").unwrap();
    assert_eq!(home.codex_differs(None), Some(10), "other hooks");
    home.copied_plugin();
    std::fs::remove_file(home.copy().join(".codex-plugin/plugin.json")).unwrap();
    assert_eq!(home.codex_differs(None), Some(10), "a file missing");

    std::thread::sleep(std::time::Duration::from_millis(30));
    let newer = home.copy().with_file_name("0.2");
    copy_directory(&Path::new(EXTRAS).join("harnesses/codex/plugin"), &newer);
    assert_eq!(home.codex_differs(None), Some(0), "the older copy is not what Codex runs");

    let elsewhere = home.0.join("custom-codex");
    assert_eq!(home.codex_differs(Some(&elsewhere)), Some(3), "CODEX_HOME is where it looks");
}

/// Runs `call`, Python run from inside a harness directory's `helpers/`, with `{step}` replaced by
/// a command that starts children and hangs; says what it printed and whether anything of the
/// step's process group is left.
fn a_hung_step_in(harness: &str, call: &str) -> (String, bool) {
    let home = Home::new(&format!("{harness}-step-limit"));
    let leader = home.0.join("leader");
    let step = format!(
        "['/bin/sh', '-c', 'echo $$ > {}; for i in 1 2 3 4 5 6 7 8; do sleep 30 & done; wait']",
        leader.display()
    );
    let script =
        format!("import sys\nsys.dont_write_bytecode = True\n{}", call.replace("{step}", &step));
    let ran = Command::new("/bin/sh")
        .args(["-c", "exec python3 -c \"$0\"", &script])
        .current_dir(Path::new(EXTRAS).join("harnesses").join(harness).join("helpers"))
        .output()
        .unwrap();
    let said = format!("{}{}", text(&ran.stdout), text(&ran.stderr));
    let group: i32 = std::fs::read_to_string(&leader)
        .unwrap_or_else(|error| panic!("the step never ran ({error}); the helper said: {said}"))
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only asks whether the group has a member.
    let left = unsafe { libc::kill(-group, 0) } == 0;
    (said, left)
}

/// A step of a harness's helpers that runs past its limit is stopped with everything it started,
/// in a group of its own so the helper itself goes on to say which command it was.
#[test]
fn a_helper_step_past_its_limit_is_stopped_with_what_it_started() {
    let (said, left) = a_hung_step_in(
        "codex",
        "from codex_plugin import Steps, StepFailed\n\
         try:\n    Steps(1, 60).run({step})\nexcept StepFailed as failed:\n    print(failed)\n",
    );
    assert!(
        said.contains("`/bin/sh -c 'echo") && said.contains("timed out after 1 seconds"),
        "{said}"
    );
    assert!(!left, "Codex's step left its group behind");

    let (said, left) = a_hung_step_in(
        "agy",
        "import antigravity_copy\nantigravity_copy.STEP_SECONDS = 1\n\
         try:\n    antigravity_copy.run({step})\nexcept antigravity_copy.Trouble as trouble:\n    \
         print(trouble)\n",
    );
    assert!(said.contains("timed out after 1 seconds and was stopped"), "{said}");
    assert!(!left, "Antigravity's step left its group behind");
}

impl Home {
    /// Zeno's Antigravity directory with fixture plugin files in place of the real ones, an
    /// `agy` that lists `listing` and copies what it is asked to install, and the `python3` the
    /// directory's helpers run under.
    fn agy_fixture(&self, listing: &str) {
        self.agy_fixture_installing_at(listing, &self.agy_copy());
    }

    /// A fake `agy` that lists `listing` and installs a plugin at `copy`.
    fn agy_fixture_installing_at(&self, listing: &str, copy: &Path) {
        let linked = self.extras();
        std::fs::rename(&linked, linked.with_file_name("original-extras")).unwrap();
        let directory = linked.join("harnesses/agy");
        let source = Path::new(EXTRAS).join("harnesses/agy");
        std::fs::create_dir_all(directory.join("helpers")).unwrap();
        for file in ["README.md", "adapter.toml", "manifest.toml"] {
            std::fs::copy(source.join(file), directory.join(file)).unwrap();
        }
        // Hard-link the read-only shipped helpers so they stay inside the harness directory
        // without creating fresh executable inodes for macOS syspolicyd to scan on every test.
        for helper in ["antigravity_copy.py", "differs", "refresh"] {
            link_or_copy_executable(
                &source.join("helpers").join(helper),
                &directory.join("helpers").join(helper),
            );
        }
        let plugin = directory.join("plugin");
        std::fs::create_dir_all(&plugin).unwrap();
        for (name, file) in [
            ("plugin.json", r#"{"name":"zeno"}"#),
            ("hooks.json", r#"{"zeno":{}}"#),
            ("report.py", "# fixture report"),
            ("statusline.sh", "# fixture status line"),
        ] {
            std::fs::write(plugin.join(name), file).unwrap();
        }
        self.python();
        let config = self.0.join("home/.gemini/config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("hooks.json"), br#"{"another-tool":{}}"#).unwrap();
        let settings = self.0.join("home/.gemini/antigravity-cli");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(settings.join("settings.json"), br#"{"statusLine":{"enabled":false}}"#)
            .unwrap();
        let body = format!(
            "printf '%s\\n' \"$*\" >> '{}'\n\
             case \"$1 $2\" in\n\
             'plugin list') printf '%s\\n' '{}';;\n\
             'plugin install') /bin/mkdir -p '{}' && /bin/cp -R \"$3/.\" '{}';;\n\
             *) exit 91;;\nesac\n",
            self.ran("agy").display(),
            listing,
            copy.display(),
            copy.display(),
        );
        write_script(&self.0.join("bin/agy"), &body);
    }

    /// The `python3` this suite runs beside, on the `PATH` a test gives Zeno, for the
    /// helpers Zeno's Antigravity directory ships.
    fn python(&self) {
        static PYTHON: OnceLock<PathBuf> = OnceLock::new();
        let python = PYTHON.get_or_init(|| {
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
                .map(|dir| dir.join("python3"))
                .find(|candidate| candidate.is_file())
                .expect("a python3 on PATH for harness helpers")
        });
        let linked = self.0.join("bin/python3");
        if !linked.exists() {
            std::os::unix::fs::symlink(python, linked).unwrap();
        }
    }

    fn agy_copy(&self) -> PathBuf {
        self.0.join("home/.gemini/config/plugins/zeno")
    }

    fn agy_listing(path: &Path, enabled: bool) -> String {
        serde_json::json!([{
            "name": "zeno", "enabled": enabled, "version": "0.1.0",
            "source": "antigravity", "path": path, "hooks": ["SessionStart"]
        }])
        .to_string()
    }

    fn assert_agy_settings_unchanged(&self) {
        let config = self.0.join("home/.gemini/config");
        assert_eq!(std::fs::read(config.join("hooks.json")).unwrap(), br#"{"another-tool":{}}"#);
        assert_eq!(
            std::fs::read(self.0.join("home/.gemini/antigravity-cli/settings.json")).unwrap(),
            br#"{"statusLine":{"enabled":false}}"#
        );
    }
}

impl Home {
    fn agy_plugin(&self) -> PathBuf {
        self.extras().join("harnesses/agy/plugin")
    }

    /// A copy in Antigravity's plugins directory that differs from the fixture's.
    fn stale_agy_copy(&self) {
        std::fs::create_dir_all(self.agy_copy()).unwrap();
        std::fs::write(self.agy_copy().join("hooks.json"), b"old").unwrap();
    }
}

#[test]
fn antigravity_install_uses_only_the_native_plugin_command() {
    let home = Home::new("agy-install");
    home.agy_fixture("[]");
    let dry = home.zeno(&["--json", "harness", "install", "agy", "--dry-run"]);
    assert_eq!(dry.status.code(), Some(0), "{}", text(&dry.stderr));
    assert!(home.asked("agy").is_empty());
    let printed: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
    let command = format!("agy plugin install {}", home.agy_plugin().display());
    assert_eq!(printed["commands"], serde_json::json!([command]));
    assert_eq!(printed["ran"], false);

    let install = home.zeno(&["harness", "install", "agy"]);
    assert_eq!(install.status.code(), Some(0), "{}", text(&install.stderr));
    // Then where its copy is, to write down whether it matches.
    assert_eq!(home.asked("agy"), [command.strip_prefix("agy ").unwrap(), "plugin list --json"]);
    assert!(text(&install.stdout).contains("plugin/statusline.sh"), "{}", text(&install.stdout));
    assert!(home.agy_copy().join("hooks.json").is_file());
    home.assert_agy_settings_unchanged();
}

#[test]
fn antigravity_refresh_preserves_a_disabled_plugin_and_skips_a_matching_copy() {
    let home = Home::new("agy-refresh");
    home.agy_fixture(&Home::agy_listing(&home.agy_copy(), false));
    home.stale_agy_copy();
    let first = home.zeno(&["--json", "harness", "refresh", "agy"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let outcome: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(outcome["harness"], "agy");
    let outcome = outcome["outcome"].as_str().unwrap();
    assert!(outcome.contains("refreshed") && outcome.contains("disabled"), "{outcome}");
    assert_eq!(
        std::fs::read(home.agy_copy().join("hooks.json")).unwrap(),
        std::fs::read(home.agy_plugin().join("hooks.json")).unwrap(),
    );

    std::fs::write(home.agy_copy().join("README.md"), b"a file the plugin does not ship").unwrap();
    let second = home.zeno(&["harness", "refresh", "agy"]);
    assert_eq!(second.status.code(), Some(0), "{}", text(&second.stderr));
    assert_eq!(text(&second.stdout), "Antigravity's copy of the adapter matches this Zeno's.\n");
    // Each check asks where Antigravity's copy is; the matching copy is not installed again.
    let list = "plugin list --json".to_string();
    let install = format!("plugin install {}", home.agy_plugin().display());
    assert_eq!(home.asked("agy"), [&list, &list, &install, &list, &list, &list].map(String::clone),);
    home.assert_agy_settings_unchanged();
}

#[test]
fn antigravity_refresh_has_no_first_install() {
    let home = Home::new("agy-absent");
    home.agy_fixture("[]");
    let refresh = home.zeno(&["harness", "refresh", "agy"]);
    assert_eq!(refresh.status.code(), Some(0), "{}", text(&refresh.stderr));
    assert!(text(&refresh.stdout).contains("not installed"));
    assert_eq!(home.asked("agy"), ["plugin list --json"], "only asked where its copy is");
    assert!(!home.agy_copy().exists());

    // A copy Antigravity does not list is not one to refresh either.
    home.stale_agy_copy();
    let refresh = home.zeno(&["harness", "refresh", "agy"]);
    assert_eq!(refresh.status.code(), Some(0), "{}", text(&refresh.stderr));
    assert!(text(&refresh.stdout).contains("not installed"), "{}", text(&refresh.stdout));
    assert_eq!(home.asked("agy"), ["plugin list --json", "plugin list --json"]);
    // Its differs helper said the copy differs; the window must not go on saying so.
    assert_eq!(check_of(&home, "agy")["copy"], "none");
}

/// Antigravity may list its copy somewhere in its plugins directory other than where it installs
/// one; that copy is the one checked and refreshed.
#[test]
fn antigravity_refresh_finds_a_copy_antigravity_lists_elsewhere() {
    let home = Home::new("agy-elsewhere");
    let elsewhere = home.agy_copy().with_file_name("zeno-0.1.0");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("hooks.json"), b"old").unwrap();
    home.agy_fixture_installing_at(&Home::agy_listing(&elsewhere, true), &elsewhere);
    let refresh = home.zeno(&["harness", "refresh", "agy"]);
    assert_eq!(refresh.status.code(), Some(0), "{}", text(&refresh.stderr));
    assert!(text(&refresh.stdout).contains("refreshed"), "{}", text(&refresh.stdout));
    assert_eq!(std::fs::read(elsewhere.join("hooks.json")).unwrap(), br#"{"zeno":{}}"#);
    assert!(!home.agy_copy().exists(), "the copy Antigravity lists is the one replaced");
}

#[test]
fn antigravity_refresh_refuses_malformed_or_outside_plugin_paths() {
    for name in ["broken", "object", "outside"] {
        let home = Home::new(name);
        let outside = home.0.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let listing = match name {
            "broken" => "not JSON".to_string(),
            "object" => "{}".to_string(),
            _ => Home::agy_listing(&outside, true),
        };
        home.agy_fixture(&listing);
        home.stale_agy_copy();
        let refresh = home.zeno(&["harness", "refresh", "agy"]);
        assert_eq!(refresh.status.code(), Some(1), "{}", text(&refresh.stderr));
        let said = text(&refresh.stderr);
        assert!(said.contains("plugin listing") || said.contains("outside"), "{said}");
        assert_eq!(home.asked("agy"), ["plugin list --json"]);
        home.assert_agy_settings_unchanged();
    }

    // A copy that is a link out of Antigravity's plugins directory is no copy of Zeno's.
    let home = Home::new("symlink");
    let outside = home.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    home.agy_fixture(&Home::agy_listing(&home.agy_copy(), true));
    std::fs::create_dir_all(home.agy_copy().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, home.agy_copy()).unwrap();
    let refresh = home.zeno(&["harness", "refresh", "agy"]);
    assert_eq!(refresh.status.code(), Some(1), "{}", text(&refresh.stdout));
    assert!(text(&refresh.stderr).contains("outside"), "{}", text(&refresh.stderr));
    assert_eq!(home.asked("agy"), ["plugin list --json"]);
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing was written there");
}

/// `zeno harness list` and `zeno harness check` against a real daemon whose home holds a
/// manifest with a parse error and one written exactly as the built-in claude's: the two verbs
/// give the same reason for the broken file, and the other is listed as the override it is.
#[test]
fn list_and_check_agree_on_a_broken_manifest_and_list_an_override_equal_to_the_built_in() {
    let claude = include_str!("../../../../extras/harnesses/claude/manifest.toml");
    let broken = "id = \"broken\"\n[[rules]\n";
    let daemon = zeno_harness::Daemon::start_with_overrides(&[
        ("broken.toml", broken),
        ("claude.toml", claude),
    ]);
    let home = daemon.root().join("home");
    let overrides = home.join(".zeno/agent-detection");
    // Claude Code's manifest is one of the harness directories Zeno ships beside its CLI.
    std::os::unix::fs::symlink(EXTRAS, home.join(".zeno/extras")).unwrap();
    let zeno = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", &home)
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .current_dir(&overrides)
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    };

    // The daemon loads its manifests just after it starts, and says so until then.
    let listed = zeno_harness::until_some("the daemon's manifests to load", || {
        let ran = zeno(&["--json", "harness", "list"]);
        ran.status.success().then(|| serde_json::from_slice::<serde_json::Value>(&ran.stdout))
    })
    .expect("the list is JSON");
    let broken_path = overrides.join("broken.toml").display().to_string();
    let ignored = &listed["ignored"];
    assert_eq!(ignored.as_array().map(Vec::len), Some(1), "{listed}");
    assert_eq!(ignored[0]["source"], "override");
    assert_eq!(ignored[0]["path"], broken_path.as_str());
    let problem = ignored[0]["problem"].as_str().expect("a problem");
    assert!(problem.contains("TOML parse error"), "{problem}");
    let claude_listed = listed["manifests"]
        .as_array()
        .and_then(|all| all.iter().find(|manifest| manifest["id"] == "claude"))
        .expect("claude is listed");
    assert_eq!(claude_listed["source"], "override", "{claude_listed}");
    assert_eq!(
        claude_listed["path"],
        overrides.join("claude.toml").display().to_string().as_str(),
        "an override with the built-in's very text is still the override"
    );

    let checked = zeno(&["--json", "harness", "check", "broken.toml"]);
    assert_eq!(checked.status.code(), Some(1), "{}", text(&checked.stderr));
    let said: serde_json::Value = serde_json::from_slice(&checked.stdout).expect("JSON");
    assert_eq!(said["valid"], false);
    let resolved = overrides.canonicalize().unwrap().join("broken.toml").display().to_string();
    assert_eq!(said["path"], resolved.as_str(), "a relative path is the directory's file");
    assert_eq!(said["problem"], problem, "check gives the daemon's own reason");

    let checked = zeno(&["harness", "check", "broken.toml"]);
    let complaint = text(&checked.stderr);
    assert!(complaint.contains(&format!("the daemon would ignore {resolved}:\n")), "{complaint}");
    assert!(complaint.contains(problem.lines().next().unwrap()), "{complaint}");

    let checked = zeno(&["harness", "check", "claude.toml"]);
    assert_eq!(checked.status.code(), Some(0), "{}", text(&checked.stderr));
    let said = text(&checked.stdout);
    assert!(said.contains("the manifest for claude"), "{said}");
    assert!(said.contains("would replace Zeno's own manifest for claude"), "{said}");

    let listed = text(&zeno(&["harness", "list"]).stdout);
    assert!(
        listed.contains(&format!("Ignored\n  {broken_path}\n    TOML parse error")),
        "{listed}"
    );
}

/// `zeno harness list` against a daemon whose home holds a copy of a harness directory Zeno
/// ships: the copy is in use, with its adapter, and the list says which directory it shadows.
#[test]
fn list_shows_a_person_s_harness_directory_shadowing_zeno_s() {
    let shipped = Path::new(EXTRAS).join("harnesses/opencode");
    let read = |file: &str| std::fs::read_to_string(shipped.join(file)).unwrap();
    let (manifest, adapter, readme, plugin) =
        (read("manifest.toml"), read("adapter.toml"), read("README.md"), read("plugin/zeno.js"));
    let daemon = zeno_harness::Daemon::start_with_files(&[
        ("harnesses/opencode/manifest.toml", &manifest),
        ("harnesses/opencode/adapter.toml", &adapter),
        ("harnesses/opencode/README.md", &readme),
        ("harnesses/opencode/plugin/zeno.js", &plugin),
    ]);
    let home = daemon.root().join("home");
    let listed = zeno_harness::until_some("the daemon's manifests to load", || {
        let ran = Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(["--json", "harness", "list"])
            .env_clear()
            .env("HOME", &home)
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs");
        ran.status.success().then(|| serde_json::from_slice::<serde_json::Value>(&ran.stdout))
    })
    .expect("the list is JSON");
    let opencode = listed["manifests"]
        .as_array()
        .and_then(|all| all.iter().find(|manifest| manifest["id"] == "opencode"))
        .expect("opencode is listed");
    let mine = home.join(".zeno/harnesses/opencode").display().to_string();
    assert_eq!(opencode["source"], "directory", "{opencode}");
    assert_eq!(opencode["path"], mine.as_str());
    assert_eq!(opencode["adapter"], "OpenCode");
    assert_eq!(opencode["adapter_directory"], mine.as_str());
    let shadowed = &opencode["shadowed"][0];
    assert_eq!(shadowed["source"], "shipped", "{opencode}");
    assert!(
        shadowed["path"].as_str().is_some_and(|path| path.ends_with("extras/harnesses/opencode")),
        "{opencode}"
    );
    assert!(listed["ignored"].as_array().is_some_and(Vec::is_empty), "{listed}");
}

/// `zeno harness list` against a daemon whose home has a package installed holding a copy of
/// a harness Zeno ships, which its `replaces` allows: the package's copy is in use and names
/// its package and commit, over the shipped one.
#[test]
fn list_shows_a_package_s_harness_directory_with_its_package() {
    let shipped = Path::new(EXTRAS).join("harnesses/opencode");
    let read = |file: &str| std::fs::read_to_string(shipped.join(file)).unwrap();
    let (manifest, adapter, readme, plugin) =
        (read("manifest.toml"), read("adapter.toml"), read("README.md"), read("plugin/zeno.js"));
    let record = "name = \"widgets\"\nsource = \"/src/widgets\"\n\
                  commit = \"0123456789abcdef0123456789abcdef01234567\"\n\
                  replaces = [\"opencode\"]\n";
    let daemon = zeno_harness::Daemon::start_with_files(&[
        ("packages/widgets/.zeno-package", record),
        ("packages/widgets/harnesses/opencode/manifest.toml", &manifest),
        ("packages/widgets/harnesses/opencode/adapter.toml", &adapter),
        ("packages/widgets/harnesses/opencode/README.md", &readme),
        ("packages/widgets/harnesses/opencode/plugin/zeno.js", &plugin),
    ]);
    let home = daemon.root().join("home");
    let listed = zeno_harness::until_some("the daemon's manifests to load", || {
        let ran = Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(["--json", "harness", "list"])
            .env_clear()
            .env("HOME", &home)
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs");
        ran.status.success().then(|| serde_json::from_slice::<serde_json::Value>(&ran.stdout))
    })
    .expect("the list is JSON");
    let opencode = listed["manifests"]
        .as_array()
        .and_then(|all| all.iter().find(|manifest| manifest["id"] == "opencode"))
        .expect("opencode is listed");
    let packaged = home.join(".zeno/packages/widgets/harnesses/opencode").display().to_string();
    assert_eq!(opencode["source"], "package", "{opencode}");
    assert_eq!(opencode["package"], "widgets@0123456789ab", "{opencode}");
    assert_eq!(opencode["path"], packaged.as_str());
    assert_eq!(opencode["adapter_directory"], packaged.as_str());
    assert_eq!(opencode["shadowed"][0]["source"], "shipped", "{opencode}");
    let harnesses = home.join(".zeno/packages/widgets/harnesses").display().to_string();
    assert_eq!(listed["packages"][0], harnesses.as_str(), "{listed}");
}

/// A file the daemon would never read, whatever it holds, is refused for that.
#[test]
fn check_refuses_a_file_the_daemon_would_never_read() {
    let home = Home::new("check-extension");
    let file = home.0.join("claude.txt");
    std::fs::write(&file, "id = \"claude\"\n").unwrap();
    let ran = home.zeno(&["harness", "check", &file.display().to_string()]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(
        text(&ran.stderr).contains("reads only files ending in .toml"),
        "{}",
        text(&ran.stderr)
    );
}

/// `zeno harness list` on a machine harness directories were synced to: a synced directory in
/// use says it was synced, one under an id the machine has a directory of its own for is shown
/// as shadowed by it, and one the daemon refuses is listed with why.
#[test]
fn list_shows_synced_directories_in_use_shadowed_and_refused() {
    let manifest = |id: &str, version: &str| {
        format!(
            "id = \"{id}\"\nversion = \"{version}\"\nmin_engine_version = 1\n\n[[rules]]\n\
             id = \"t\"\nstate = \"working\"\ncontains = [\"{id}\"]\n"
        )
    };
    let adapter = "contract = 1\nname = \"Gadget\"\n[install]\nthen = [\"Restart it.\"]\n";
    let daemon = zeno_harness::Daemon::start_with_files(&[
        ("synced/harnesses/gadget/manifest.toml", &manifest("gadget", "1")),
        ("synced/harnesses/gadget/adapter.toml", adapter),
        ("synced/harnesses/widget/manifest.toml", &manifest("widget", "1")),
        ("harnesses/widget/manifest.toml", &manifest("widget", "2")),
        ("synced/harnesses/broken/manifest.toml", &manifest("widget", "3")),
    ]);
    let home = daemon.root().join("home");
    let zeno = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", &home)
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs")
    };
    let listed = zeno_harness::until_some("the daemon's manifests to load", || {
        let ran = zeno(&["--json", "harness", "list"]);
        ran.status.success().then(|| serde_json::from_slice::<serde_json::Value>(&ran.stdout))
    })
    .expect("the list is JSON");
    let synced = |id: &str| home.join(".zeno/synced/harnesses").join(id).display().to_string();
    let find = |id: &str| {
        listed["manifests"]
            .as_array()
            .and_then(|all| all.iter().find(|manifest| manifest["id"] == id))
            .unwrap_or_else(|| panic!("{id} is listed: {listed}"))
            .clone()
    };
    assert_eq!(listed["synced"], home.join(".zeno/synced/harnesses").display().to_string());

    let gadget = find("gadget");
    assert_eq!(gadget["source"], "synced", "{gadget}");
    assert_eq!(gadget["path"], synced("gadget").as_str());
    assert_eq!(gadget["adapter"], "Gadget");

    let widget = find("widget");
    assert_eq!(widget["source"], "directory", "{widget}");
    assert_eq!(widget["path"], home.join(".zeno/harnesses/widget").display().to_string());
    let shadowed = widget["shadowed"].as_array().expect("a list");
    assert!(
        shadowed.iter().any(|shadowed| shadowed["source"] == "synced"
            && shadowed["path"] == synced("widget").as_str()),
        "{widget}"
    );

    let ignored = listed["ignored"].as_array().expect("a list");
    let [broken] = ignored.as_slice() else { panic!("{listed}") };
    assert_eq!(broken["source"], "synced");
    assert_eq!(broken["path"], synced("broken").as_str());
    let problem = broken["problem"].as_str().expect("a problem");
    assert!(problem.contains("named for a different agent"), "{problem}");

    let text = text(&zeno(&["harness", "list"]).stdout);
    assert!(text.contains(&format!("synced at {}", synced("gadget"))), "{text}");
    assert!(text.contains(&format!("shadows synced at {}", synced("widget"))), "{text}");
}

/// What `zeno harness refresh --auto`, the refresh launch runs, printed and exited with.
fn launch_refresh(home: &Home) -> String {
    let ran = home.zeno(&["harness", "refresh", "--auto"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    text(&ran.stdout)
}

/// Writes down a check of sprocket's copy as a Zeno before launch grants left it: a copy that
/// differs, and no grant.
fn ungranted_check(home: &Home, directory: &Path) {
    let folder = home.0.join("home/.zeno/state/adapter-copies");
    std::fs::create_dir_all(&folder).unwrap();
    let record = serde_json::json!({
        "harness": "sprocket",
        "name": "Sprocket",
        "directory": directory,
        "copy": "differs",
        "fingerprint": "",
        "checked_at_ms": 0,
    });
    std::fs::write(folder.join("sprocket.json"), record.to_string()).unwrap();
}

/// Launch refreshes an adapter only once a person's own install or refresh has run its helpers
/// from the directory in use: a copy an older Zeno checked is left alone and said, and one a
/// person refreshed is refreshed again at launch, which keeps the grant.
#[test]
fn launch_refreshes_only_an_adapter_a_person_refreshed_from_that_directory() {
    let home = Home::new("refresh-launch");
    let directory =
        refreshing_sprocket(&home, "echo 0 > ../copy-state; echo 'Sprocket refreshed.'");
    copy_state(&directory, "10");
    ungranted_check(&home, &directory);

    let said = launch_refresh(&home);
    assert!(helper_runs(&directory, "differs").is_empty(), "{said}");
    assert_eq!(
        said,
        format!(
            "Sprocket's adapter was not refreshed at launch: no install or refresh of yours has \
             run its helpers from {}. `zeno harness refresh sprocket` refreshes it.\n",
            directory.display()
        )
    );

    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(
        last_check(&home)["granted_directory"],
        directory.canonicalize().unwrap().display().to_string()
    );
    copy_state(&directory, "10");
    let checks = helper_runs(&directory, "differs").len();
    let ran = home.zeno(&["--json", "harness", "refresh", "--auto"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let answer: serde_json::Value = serde_json::from_slice(&ran.stdout).expect("JSON");
    assert_eq!(
        answer,
        serde_json::json!([{"harness": "sprocket", "outcome": "Sprocket refreshed."}])
    );
    assert_eq!(helper_runs(&directory, "differs").len(), checks + 2, "checked before and after");
    assert_eq!(helper_runs(&directory, "refresh").len(), 2);
    assert_eq!(
        last_check(&home)["granted_directory"],
        directory.canonicalize().unwrap().display().to_string()
    );

    for with in [
        &["harness", "refresh", "--auto", "sprocket"][..],
        &["harness", "refresh", "--auto", "--all"],
    ] {
        let refused = home.zeno(with);
        assert_eq!(refused.status.code(), Some(2), "{with:?}: {}", text(&refused.stderr));
    }
}

/// Helpers synced from another machine never run at launch, even after a person refreshed from
/// them, and that grant does not reach a directory of the person's own that comes to shadow them.
#[test]
fn launch_runs_no_synced_helper_and_no_shadowing_one_nobody_ran() {
    let home = Home::new("refresh-launch-synced");
    let synced = home.0.join("home/.zeno/synced/harnesses/sprocket");
    let refresh = "echo 0 > ../copy-state; echo 'Sprocket refreshed.'";
    helped_sprocket(
        &synced,
        &[
            (
                "differs",
                "exit \"$(/bin/cat \"$ZENO_HARNESS_DIR/../copy-state\" 2>/dev/null || echo 3)\"",
            ),
            ("refresh", refresh),
        ],
    );
    copy_state(&synced, "10");
    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    copy_state(&synced, "10");
    let runs = helper_runs(&synced, "differs").len();
    let said = launch_refresh(&home);
    assert_eq!(helper_runs(&synced, "differs").len(), runs, "{said}");
    assert!(
        said.contains("helpers synced from another machine run only when you run them"),
        "{said}"
    );

    let own = refreshing_sprocket(&home, refresh);
    copy_state(&own, "10");
    let said = launch_refresh(&home);
    assert!(helper_runs(&own, "differs").is_empty(), "{said}");
    assert_eq!(helper_runs(&synced, "differs").len(), runs, "{said}");
    assert!(said.contains(&format!("from {}", own.display())), "{said}");
}

/// A package's helpers never run at launch, whoever ran them before.
#[test]
fn launch_runs_no_package_s_helper() {
    let home = Home::new("refresh-launch-package");
    let packages = home.0.join("home/.zeno/packages");
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let version = packages.join(".versions/widgets").join(commit);
    let directory = version.join("harnesses/sprocket");
    helped_sprocket(
        &directory,
        &[
            (
                "differs",
                "exit \"$(/bin/cat \"$ZENO_HARNESS_DIR/../copy-state\" 2>/dev/null || echo 3)\"",
            ),
            ("refresh", "echo 0 > ../copy-state; echo 'Sprocket refreshed.'"),
        ],
    );
    std::fs::write(
        version.join(zeno_core::packages::RECORD),
        format!("name = \"widgets\"\nsource = \"src\"\ncommit = \"{commit}\"\n"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&version, packages.join("widgets")).unwrap();
    copy_state(&directory, "10");
    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(text(&ran.stdout).contains("Sprocket refreshed."), "{}", text(&ran.stdout));

    copy_state(&directory, "10");
    let runs = helper_runs(&directory, "differs").len();
    let said = launch_refresh(&home);
    assert_eq!(helper_runs(&directory, "differs").len(), runs, "{said}");
    assert!(said.contains("a package's helpers run only when you run them"), "{said}");
}

/// A grant is for the directory a link led to when the person ran the helpers: pointed elsewhere
/// later, the link is not granted, and a directory of the person's own that links into a package
/// runs nothing at launch even after they refreshed through it.
#[test]
fn launch_judges_a_linked_directory_by_where_it_leads() {
    let home = Home::new("refresh-launch-linked");
    let bodies = [
        (
            "differs",
            "exit \"$(/bin/cat \"$ZENO_HARNESS_DIR/../copy-state\" 2>/dev/null || echo 3)\"",
        ),
        ("refresh", "echo 0 > ../copy-state; echo 'Sprocket refreshed.'"),
    ];
    let link = home.0.join("home/.zeno/harnesses/sprocket");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    let point = |target: &Path| {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(target, &link).unwrap();
    };
    let first = home.0.join("first/sprocket");
    helped_sprocket(&first, &bodies);
    point(&first);
    copy_state(&first, "10");
    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    copy_state(&first, "10");
    let said = launch_refresh(&home);
    assert_eq!(said, "Sprocket refreshed.\n", "a granted link is refreshed through");

    let second = home.0.join("second/sprocket");
    helped_sprocket(&second, &bodies);
    point(&second);
    copy_state(&second, "10");
    let said = launch_refresh(&home);
    assert!(helper_runs(&second, "differs").is_empty(), "{said}");
    assert!(said.contains(&format!("from {}", link.display())), "{said}");

    let version = home.0.join("home/.zeno/packages/.versions/widgets/0123456789ab");
    let packaged = version.join("harnesses/sprocket");
    helped_sprocket(&packaged, &bodies);
    point(&packaged);
    copy_state(&packaged, "10");
    let ran = home.zeno(&["harness", "refresh", "sprocket"]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    copy_state(&packaged, "10");
    let runs = helper_runs(&packaged, "differs").len();
    let said = launch_refresh(&home);
    assert_eq!(helper_runs(&packaged, "differs").len(), runs, "{said}");
    assert!(said.contains("leads into a package or a synced directory"), "{said}");
}
