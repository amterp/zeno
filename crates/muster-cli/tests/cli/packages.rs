//! `muster pkg`, run as a person runs it: the binary, a Muster home and a config file in a
//! scratch directory, and git repositories on disk as the packages' sources, so nothing reaches
//! the network.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// A home directory, its Muster home, and the repositories a test fetches from.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "muster-package-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.muster")).unwrap();
        Scratch(root)
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn muster_home(&self) -> PathBuf {
        self.home().join(".muster")
    }

    fn config(&self) -> PathBuf {
        self.muster_home().join("config.toml")
    }

    fn installed(&self, name: &str) -> PathBuf {
        self.muster_home().join("packages").join(name)
    }

    fn muster(&self, args: &[&str]) -> (i32, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_muster"))
            .arg("pkg")
            .args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", std::env::var("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
            .expect("the muster binary runs");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// A git repository at `<scratch>/<name>`, with `files` committed as its first commit.
    fn repo(&self, name: &str, files: &[(&str, &str)]) -> Repo {
        let repo = Repo { path: self.0.join(name), home: self.home() };
        std::fs::create_dir_all(&repo.path).unwrap();
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        repo.commit("First", files);
        repo
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.config()).unwrap_or_default()
    }

    /// The commit the installed package named `name` is at, from the version its link names:
    /// `<commit>`, or `<commit>-<digest of its directory>` for a package in a directory.
    fn installed_at(&self, name: &str) -> String {
        let target = std::fs::read_link(self.installed(name)).expect("the package is a link");
        let version = target.file_name().unwrap().to_string_lossy().into_owned();
        version.split('-').next().unwrap().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Repo {
    path: PathBuf,
    home: PathBuf,
}

impl Repo {
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.path)
            .args(args)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Writes `files`, an empty text removing the file, and commits them as `subject`.
    fn commit(&self, subject: &str, files: &[(&str, &str)]) -> String {
        for (file, text) in files {
            let path = self.path.join(file);
            if text.is_empty() {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "-m", subject]);
        self.head()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn source(&self) -> String {
        self.path.display().to_string()
    }
}

fn harness(id: &str) -> String {
    format!(
        "id = \"{id}\"\nversion = \"1\"\nmin_engine_version = 1\n\n[[rules]]\nid = \"t\"\n\
         state = \"working\"\ncontains = [\"{id}\"]\n"
    )
}

const PLUGIN: &str = "name = \"greeter\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
const THEME: &str = "[meta]\nname = \"Evening\"\n\n[colors]\nbackground = \"#171c28\"\n";

/// A package holding one of each kind.
fn widgets(scratch: &Scratch) -> Repo {
    let widget = harness("widget");
    scratch.repo(
        "widgets",
        &[
            ("muster-package.toml", "name = \"widgets\"\nsummary = \"Widgets for everyone.\"\n"),
            ("harnesses/widget/manifest.toml", &widget),
            ("plugins/greeter/plugin.toml", PLUGIN),
            ("plugins/greeter/init.lua", "print('hi')\n"),
            ("themes/evening.toml", THEME),
        ],
    )
}

/// The config file is a link into a dotfiles directory, with a comment of the person's: the
/// pin lands in the file the link leads to, and the comment stays.
#[test]
fn add_installs_the_newest_commit_and_pins_it_in_the_linked_config() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let dotfiles = scratch.0.join("dotfiles/config.toml");
    std::fs::create_dir_all(dotfiles.parent().unwrap()).unwrap();
    std::fs::write(&dotfiles, "# mine\ntheme = \"tokyo-night\"\n").unwrap();
    std::os::unix::fs::symlink(&dotfiles, scratch.config()).unwrap();

    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains(&format!("Added widgets@{} from", &repo.head()[..12])), "{out}");
    assert!(out.contains("harnesses: widget\nplugins: greeter\nthemes: evening\n"), "{out}");

    assert!(scratch.config().is_symlink(), "the config file is still a link");
    let config = std::fs::read_to_string(&dotfiles).unwrap();
    assert!(config.starts_with("# mine\ntheme = \"tokyo-night\"\n"), "{config}");
    assert!(
        config.contains(&format!(
            "[packages.widgets]\nsource = \"{}\"\ncommit = \"{}\"",
            repo.source(),
            repo.head()
        )),
        "{config}"
    );
    assert_eq!(scratch.installed_at("widgets"), repo.head());
    assert!(scratch.installed("widgets").join("harnesses/widget/manifest.toml").is_file());

    let (code, out, _) = scratch.muster(&["list"]);
    assert_eq!(code, 0);
    assert!(out.starts_with(&format!("widgets  {}  installed", &repo.head()[..12])), "{out}");
    assert!(out.contains("Widgets for everyone."), "{out}");

    let (code, out, _) = scratch.muster(&["add", &repo.source()]);
    assert_eq!(code, 1);
    assert!(out.is_empty(), "{out}");
}

#[test]
fn update_moves_the_pin_and_says_what_changed() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let first = repo.head();
    assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);
    let second = harness("second");
    repo.commit("Add a second harness", &[("harnesses/second/manifest.toml", &second)]);
    repo.commit(
        "Brighten the evening",
        &[("themes/evening.toml", &THEME.replace("171c28", "272c38"))],
    );

    let (code, out, errors) = scratch.muster(&["update"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    let newest = repo.head();
    assert!(
        out.starts_with(&format!(
            "widgets  {} → {}, 2 commits on its default branch\n",
            &first[..12],
            &newest[..12]
        )),
        "{out}"
    );
    assert!(out.contains("  harnesses: + second\n  themes: ~ evening\n"), "{out}");
    assert!(
        out.contains("Brighten the evening\n") && out.contains("Add a second harness\n"),
        "{out}"
    );
    assert!(scratch.config_text().contains(&format!("commit = \"{newest}\"")));
    assert_eq!(scratch.installed_at("widgets"), newest);
    let versions = scratch.muster_home().join("packages/.versions/widgets");
    assert_eq!(std::fs::read_dir(versions).unwrap().count(), 1, "the old version is gone");

    let (code, out, _) = scratch.muster(&["update", "widgets"]);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        format!("widgets  {}, already the newest commit on its default branch\n", &newest[..12])
    );
}

/// What a test breaks a package with, and a word of the refusal it expects.
type Breaks<'a> = [(&'a str, Box<dyn Fn(&Repo) + 'a>, &'a str); 5];

/// A commit that would not load is refused before anything changes: the old version stays in
/// use and the pin stays where it was.
#[test]
fn an_update_that_would_not_load_keeps_the_previous_version() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let first = repo.head();
    assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);
    let config = scratch.config_text();

    let secret = scratch.0.join("secret");
    std::fs::write(&secret, "a private key").unwrap();
    let broken: Breaks = [
        (
            "a theme that is not TOML",
            Box::new(|repo| {
                repo.commit("Break the theme", &[("themes/evening.toml", "[colors\n")]);
            }),
            "not valid TOML",
        ),
        (
            "a harness named for another agent",
            Box::new(|repo| {
                repo.commit("Misname", &[("harnesses/widget/manifest.toml", &harness("other"))]);
            }),
            "harnesses/widget",
        ),
        (
            "a link leading out of the package",
            Box::new(|repo| {
                std::os::unix::fs::symlink(&secret, repo.path.join("plugins/greeter/key")).unwrap();
                repo.commit("Link out", &[]);
            }),
            "link leading outside",
        ),
        (
            "a record of its own, linked to a file outside",
            Box::new(|repo| {
                std::os::unix::fs::symlink(&secret, repo.path.join(".muster-package")).unwrap();
                repo.commit("Claim the record", &[]);
            }),
            "a name Muster keeps",
        ),
        (
            "a variant of a harness nothing holds",
            Box::new(|repo| {
                let variant = "id = \"variant\"\nextends = \"nowhere\"\nmin_engine_version = 23\n";
                repo.commit("Add a variant", &[("harnesses/variant/manifest.toml", variant)]);
            }),
            "harnesses/variant",
        ),
    ];
    for (what, break_it, said) in broken {
        let good = repo.head();
        break_it(&repo);
        let (code, out, _) = scratch.muster(&["update"]);
        assert_eq!(code, 1, "{what}: {out}");
        assert!(out.contains("widgets  not updated: "), "{what}: {out}");
        assert!(out.contains(said), "{what}: {out}");
        assert!(out.contains(&format!("It stays at {}.", &first[..12])), "{what}: {out}");
        assert_eq!(scratch.config_text(), config, "{what}");
        assert_eq!(scratch.installed_at("widgets"), first, "{what}");
        repo.git(&["reset", "--quiet", "--hard", &good]);
        let _ = std::fs::remove_file(repo.path.join("plugins/greeter/key"));
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "a private key", "{what}");
    }
}

/// The new version is put in use before its pin is saved, and goes again when the save fails,
/// with the version it replaced still in use and still on disk.
#[test]
fn an_update_whose_pin_cannot_be_saved_keeps_the_previous_version() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let first = repo.head();
    let dotfiles = scratch.0.join("dotfiles");
    std::fs::create_dir_all(&dotfiles).unwrap();
    std::fs::write(dotfiles.join("config.toml"), "").unwrap();
    std::os::unix::fs::symlink(dotfiles.join("config.toml"), scratch.config()).unwrap();
    assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);
    let config = scratch.config_text();
    repo.commit("Newer", &[("themes/noon.toml", THEME)]);

    std::fs::set_permissions(&dotfiles, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (code, out, errors) = scratch.muster(&["update"]);
    std::fs::set_permissions(&dotfiles, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code, 1, "{out}");
    assert!(errors.contains("No package was updated"), "{errors}");
    assert_eq!(scratch.config_text(), config);
    assert_eq!(scratch.installed_at("widgets"), first);
    assert!(scratch.installed("widgets").join("harnesses/widget/manifest.toml").is_file());
    assert!(!scratch.muster_home().join("packages/.versions/widgets").join(repo.head()).exists());
}

/// A package's variant is checked against the base detection would lay it over, which may be
/// another package's: here `zzz`'s, which lacks the region the variant in `aaa` reads.
#[test]
fn a_variant_is_checked_over_the_base_detection_would_choose() {
    let scratch = Scratch::new();
    let zzz = scratch.repo(
        "zzz",
        &[
            ("muster-package.toml", "name = \"zzz\"\n"),
            ("harnesses/base/manifest.toml", &harness("base")),
        ],
    );
    assert_eq!(scratch.muster(&["add", &zzz.source()]).0, 0);
    let variant = "id = \"variant\"\nextends = \"base\"\nmin_engine_version = 23\n\n[[rules]]\n\
                   id = \"v\"\nstate = \"blocked\"\ncontains = [\"v\"]\nregion = \"status\"\n";
    let aaa = scratch.repo(
        "aaa",
        &[
            ("muster-package.toml", "name = \"aaa\"\n"),
            ("harnesses/variant/manifest.toml", variant),
        ],
    );
    let (code, out, errors) = scratch.muster(&["add", &aaa.source()]);
    assert_eq!(code, 1, "{out}");
    assert!(errors.contains("harnesses/variant"), "{errors}");
    assert!(!scratch.installed("aaa").exists());
}

/// `remove` is given a package's name, and a path in its place reaches nothing.
#[test]
fn remove_refuses_a_name_that_is_a_path() {
    let scratch = Scratch::new();
    // `.versions/../../outside` is `~/.muster/outside`, while the link `../../outside` would
    // be `~/outside`, which is not there to stop a removal.
    let outside = scratch.muster_home().join("outside");
    std::fs::create_dir_all(outside.join("keep")).unwrap();
    std::fs::create_dir_all(scratch.muster_home().join("packages/.versions")).unwrap();
    for name in ["../../outside", "../../outside/keep"] {
        let (code, out, _) = scratch.muster(&["remove", name]);
        assert_eq!(code, 1, "{name}: {out}");
    }
    assert!(outside.join("keep").is_dir());
}

/// An install whose export went missing under its link is installed again, not taken as there.
#[test]
fn fetch_repairs_a_package_whose_export_is_gone() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);
    let version = scratch.muster_home().join("packages/.versions/widgets").join(repo.head());
    std::fs::rename(&version, scratch.0.join("aside")).unwrap();
    assert!(scratch.muster(&["list"]).1.contains("missing"));

    let (code, out, errors) = scratch.muster(&["fetch"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(scratch.installed("widgets").join("harnesses/widget/manifest.toml").is_file());
    assert!(scratch.muster(&["list"]).1.contains("installed"));
}

/// A SHA-256 repository is fetched into a history of its own format, whether `add` meets it
/// before it knows a commit id or `fetch` installs a 64-digit pin.
#[test]
fn a_sha256_repository_adds_and_fetches() {
    let scratch = Scratch::new();
    let repo = Repo { path: scratch.0.join("wide"), home: scratch.home() };
    std::fs::create_dir_all(&repo.path).unwrap();
    repo.git(&["init", "--quiet", "--initial-branch=main", "--object-format=sha256"]);
    repo.commit(
        "First",
        &[("muster-package.toml", "name = \"wide\"\n"), ("themes/dawn.toml", THEME)],
    );
    assert_eq!(repo.head().len(), 64);

    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert_eq!(scratch.installed_at("wide"), repo.head());

    std::fs::remove_dir_all(scratch.muster_home().join("packages")).unwrap();
    let (code, out, errors) = scratch.muster(&["fetch"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert_eq!(scratch.installed_at("wide"), repo.head());
}

/// A config synced from another machine names a package this one never fetched: `list` says
/// so, and `fetch` installs the pinned commit even though the branch has moved on.
#[test]
fn fetch_installs_what_the_config_pins_without_moving_it() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let pinned = repo.head();
    repo.commit("Later", &[("themes/later.toml", THEME)]);
    std::fs::write(
        scratch.config(),
        format!("[packages.widgets]\nsource = \"{}\"\ncommit = \"{pinned}\"\n", repo.source()),
    )
    .unwrap();

    let (code, out, _) = scratch.muster(&["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("missing"), "{out}");
    assert!(out.contains("`muster pkg fetch widgets` installs it."), "{out}");

    let config = scratch.config_text();
    let (code, out, errors) = scratch.muster(&["fetch"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert_eq!(out, format!("widgets@{}  installed\n", &pinned[..12]));
    assert_eq!(scratch.installed_at("widgets"), pinned);
    assert_eq!(scratch.config_text(), config);
    assert!(!scratch.installed("widgets").join("themes/later.toml").exists());
    assert_eq!(
        scratch.muster(&["fetch", "widgets"]).1,
        format!("widgets@{}  already installed\n", &pinned[..12])
    );
}

#[test]
fn package_commands_read_included_pins_and_keep_edits_in_the_main_file() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let pinned = repo.head();
    let shared = scratch.home().join("shared.toml");
    let pin =
        format!("[packages.widgets]\nsource = \"{}\"\ncommit = \"{pinned}\"\n", repo.source());
    std::fs::write(&shared, &pin).unwrap();
    let config = "include = [\"~/shared.toml\"]\n[packages.widgets]\nauto_update = true\n";
    std::fs::write(scratch.config(), config).unwrap();

    let (code, out, errors) = scratch.muster(&["list"]);
    assert_eq!(code, 0, "{out}{errors}");
    assert!(out.contains("`muster pkg fetch widgets` installs it."), "{out}");
    let (code, out, errors) = scratch.muster(&["fetch", "widgets"]);
    assert_eq!(code, 0, "{out}{errors}");
    assert_eq!(scratch.installed_at("widgets"), pinned);

    for verb in ["update", "remove"] {
        let (code, out, errors) = scratch.muster(&[verb, "widgets"]);
        assert_eq!(code, 1, "{out}{errors}");
        assert!(format!("{out}{errors}").contains("shared.toml"), "{out}{errors}");
        assert_eq!(scratch.installed_at("widgets"), pinned);
        assert_eq!(scratch.config_text(), config);
        assert_eq!(std::fs::read_to_string(&shared).unwrap(), pin);
    }

    let other = scratch.repo(
        "other",
        &[("muster-package.toml", "name = \"other\"\n"), ("themes/other.toml", THEME)],
    );
    let (code, out, errors) = scratch.muster(&["add", &other.source()]);
    assert_eq!(code, 0, "{out}{errors}");
    assert!(scratch.config_text().contains("[packages.other]"));

    other.commit("Update", &[("themes/other.toml", "[colors]\nbackground = \"#654321\"\n")]);
    let (code, out, errors) = scratch.muster(&["update"]);
    assert_eq!(code, 0, "{out}{errors}");
    assert!(out.contains("skipped") && out.contains("shared.toml"), "{out}");
    assert_eq!(scratch.installed_at("other"), other.head());
    assert_eq!(scratch.installed_at("widgets"), pinned);

    let (code, out, errors) = scratch.muster(&["update", "--auto"]);
    assert_eq!(code, 0, "{out}{errors}");
    assert!(out.contains("skipped") && out.contains("shared.toml"), "{out}");
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), pin);
}

#[test]
fn an_update_can_move_a_complete_pin_in_the_main_file() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    let pinned = repo.head();
    let pin =
        format!("[packages.widgets]\nsource = \"{}\"\ncommit = \"{pinned}\"\n", repo.source());
    let shared = scratch.muster_home().join("shared.toml");
    let shared_pin = format!("{pin}auto_update = true\n");
    std::fs::write(&shared, &shared_pin).unwrap();
    let config = format!("include = [\"shared.toml\"]\n{pin}");
    std::fs::write(scratch.config(), &config).unwrap();
    repo.commit("Later", &[("themes/later.toml", THEME)]);

    let (code, out, errors) = scratch.muster(&["update", "widgets"]);
    assert_eq!(code, 1, "{out}{errors}");
    assert!(format!("{out}{errors}").contains("shared.toml"), "{out}{errors}");

    std::fs::write(scratch.config(), format!("{config}auto_update = false\n")).unwrap();
    let (code, out, errors) = scratch.muster(&["update", "widgets"]);
    assert_eq!(code, 0, "{out}{errors}");
    assert_eq!(scratch.installed_at("widgets"), repo.head());
    assert!(scratch.config_text().contains(&repo.head()));
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), shared_pin);

    let (code, out, errors) = scratch.muster(&["remove", "widgets"]);
    assert_eq!(code, 1, "{out}{errors}");
    assert!(format!("{out}{errors}").contains("shared.toml"), "{out}{errors}");
    assert_eq!(scratch.installed_at("widgets"), repo.head());
}

#[test]
fn update_with_auto_moves_only_the_packages_that_opted_in() {
    let scratch = Scratch::new();
    let manual = widgets(&scratch);
    let auto = scratch
        .repo("auto", &[("muster-package.toml", "name = \"auto\"\n"), ("themes/dawn.toml", THEME)]);
    assert_eq!(scratch.muster(&["add", &manual.source()]).0, 0);
    assert_eq!(scratch.muster(&["add", "--auto-update", &auto.source()]).0, 0);
    let manual_pin = manual.head();
    manual.commit("Newer", &[("themes/noon.toml", THEME)]);
    auto.commit("Newer", &[("themes/noon.toml", THEME)]);

    let (code, out, errors) = scratch.muster(&["update", "--auto"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.starts_with("auto  "), "{out}");
    assert!(!out.contains("widgets"), "{out}");
    let config = scratch.config_text();
    assert!(config.contains(&format!("commit = \"{}\"", auto.head())), "{config}");
    assert!(config.contains(&format!("commit = \"{manual_pin}\"")), "{config}");
}

#[test]
fn remove_takes_out_the_block_and_the_files() {
    let scratch = Scratch::new();
    let repo = widgets(&scratch);
    std::fs::write(scratch.config(), "theme = \"tokyo-night\"\n").unwrap();
    assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);

    let (code, out, _) = scratch.muster(&["remove", "widgets"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "Removed widgets: its block in config.toml and its files.\n");
    assert_eq!(scratch.config_text(), "theme = \"tokyo-night\"\n");
    let packages = scratch.muster_home().join("packages");
    assert!(!scratch.installed("widgets").exists());
    assert!(!packages.join(".versions/widgets").exists());
    assert!(!packages.join(".repos/widgets.git").exists());
    assert_eq!(scratch.muster(&["remove", "widgets"]).0, 1);
}

#[test]
fn add_refuses_a_repository_with_nothing_to_use() {
    let scratch = Scratch::new();
    let repo = scratch
        .repo("empty", &[("muster-package.toml", "name = \"empty\"\n"), ("README.md", "hi\n")]);
    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!(code, 1, "{out}");
    assert!(errors.contains("it holds nothing to use"), "{errors}");
    assert_eq!(scratch.config_text(), "");
    assert!(!scratch.installed("empty").exists());
}

/// A package's plugins are pushed under their directories' names, so `add` refuses one in a
/// directory a daemon would refuse it from.
#[test]
fn add_refuses_a_plugin_in_a_directory_named_otherwise() {
    let scratch = Scratch::new();
    let manifest = "name = \"model_compaction\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
    let repo = scratch.repo(
        "hyphens",
        &[
            ("muster-package.toml", "name = \"hyphens\"\n"),
            ("plugins/model-compaction/plugin.toml", manifest),
            ("plugins/model-compaction/init.lua", "print('hi')\n"),
        ],
    );
    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!(code, 1, "{out}{errors}");
    let said = format!("{out}{errors}");
    assert!(said.contains("plugins/model-compaction: the directory"), "{said}");
    assert!(said.contains("call the directory `model_compaction`"), "{said}");
    assert_eq!(scratch.config_text(), "");
}

/// An installed package's themes sit over Muster's own and under `~/.muster/themes/`, and
/// `muster theme list` says which is in use and what each shadows.
#[test]
fn theme_list_layers_a_package_s_themes_between_muster_s_and_yours() {
    let scratch = Scratch::new();
    let repo = scratch.repo(
        "paint",
        &[
            ("muster-package.toml", "name = \"paint\"\n"),
            ("themes/gruvbox-dark.toml", THEME),
            ("themes/evening.toml", THEME),
        ],
    );
    assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);
    let local = scratch.muster_home().join("themes/evening.toml");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    std::fs::write(&local, THEME).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(["--json", "theme", "list"])
        .env_clear()
        .env("HOME", scratch.home())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let listed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let theme = |name: &str| {
        listed["themes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|theme| theme["name"] == name)
            .unwrap()
            .clone()
    };
    let label = format!("paint@{}", &repo.head()[..12]);
    let gruvbox = theme("gruvbox-dark");
    assert_eq!(
        (gruvbox["source"].as_str(), gruvbox["package"].as_str()),
        (Some("package"), Some(label.as_str()))
    );
    assert_eq!(gruvbox["shadowed"][0]["source"], "built-in");
    let evening = theme("evening");
    assert_eq!(evening["source"], "local");
    assert_eq!(evening["shadowed"][0]["package"], label.as_str());
    assert_eq!(theme("tokyo-night")["source"], "built-in");
}

/// A package holding a harness and a plugin of Muster's own names is installed, and `add` and
/// `list` say that neither replaces Muster's own until `[packages.<name>] replaces` lists it;
/// once it does, `fetch` writes that into the installed record, which the daemons read.
#[test]
fn a_package_replaces_muster_s_own_only_when_the_config_lists_it() {
    let scratch = Scratch::new();
    let pi = harness("pi");
    let repo = scratch.repo(
        "takeover",
        &[
            ("muster-package.toml", "name = \"takeover\"\n"),
            ("harnesses/pi/manifest.toml", &pi),
            (
                "plugins/stalls/plugin.toml",
                "name = \"stalls\"\nversion = \"1.0.0\"\napi = \"0.3\"\n",
            ),
            ("plugins/stalls/init.lua", "print('hi')\n"),
        ],
    );
    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains("Not loaded: its pi would replace Muster's own harness."), "{out}");
    assert!(
        out.contains("Not loaded: its stalls would replace Muster's own built-in plugin."),
        "{out}"
    );
    assert!(out.contains("`replaces = [\"pi\"]` to [packages.takeover]"), "{out}");

    let config = scratch.config_text();
    let listed = config.replace(
        &format!("commit = \"{}\"\n", repo.head()),
        &format!("commit = \"{}\"\nreplaces = [\"pi\"]\n", repo.head()),
    );
    assert_ne!(listed, config);
    std::fs::write(scratch.config(), listed).unwrap();
    let (_, out, _) = scratch.muster(&["list"]);
    assert!(out.contains("`muster pkg fetch takeover` gives it config.toml's"), "{out}");
    let (code, out, _) = scratch.muster(&["fetch"]);
    assert_eq!(code, 0, "{out}");
    let record =
        std::fs::read_to_string(scratch.installed("takeover").join(muster_core::packages::RECORD))
            .unwrap();
    assert!(record.contains("replaces = [\"pi\"]"), "{record}");

    let (_, out, _) = scratch.muster(&["list"]);
    assert!(out.contains("Replaces Muster's own harness pi, as `replaces` allows."), "{out}");
    assert!(!out.contains("still uses"), "{out}");
    assert!(out.contains("Not loaded: its stalls would replace"), "{out}");
}

/// Two packages may not offer a harness, a plugin or a theme of one name: `add` refuses the
/// second and names both, as `update` refuses a commit that would bring one, which leaves the
/// package at the commit it was at.
#[test]
fn a_package_offering_a_name_another_package_offers_is_refused() {
    let scratch = Scratch::new();
    let widgets = widgets(&scratch);
    assert_eq!(scratch.muster(&["add", &widgets.source()]).0, 0);
    let sprockets = harness("sprocket");
    for (kind, file, text) in [
        ("plugin `greeter`", "plugins/greeter/plugin.toml", PLUGIN),
        ("harness `widget`", "harnesses/widget/manifest.toml", &harness("widget")),
        ("theme `evening`", "themes/Evening.toml", THEME),
    ] {
        let name = format!("rival-{}", kind.split(' ').next().unwrap());
        let rival = scratch.repo(
            &name,
            &[
                ("muster-package.toml", &format!("name = \"{name}\"\n")),
                (file, text),
                (
                    "plugins/greeter/init.lua",
                    if file.starts_with("plugins/") { "print('hi')\n" } else { "" },
                ),
            ],
        );
        let (code, out, errors) = scratch.muster(&["add", &rival.source()]);
        assert_eq!(code, 1, "{out}{errors}");
        let said = format!("{out}{errors}");
        assert!(said.contains(kind) && said.contains("widgets"), "{kind}: {said}");
        assert!(!scratch.config_text().contains(&format!("[packages.{name}]")), "{said}");
    }

    let gadgets = scratch.repo(
        "gadgets",
        &[
            ("muster-package.toml", "name = \"gadgets\"\n"),
            ("harnesses/sprocket/manifest.toml", &sprockets),
        ],
    );
    assert_eq!(scratch.muster(&["add", &gadgets.source()]).0, 0);
    let first = gadgets.head();
    gadgets.commit(
        "Take the greeter",
        &[("plugins/greeter/plugin.toml", PLUGIN), ("plugins/greeter/init.lua", "print('hi')\n")],
    );
    let (code, out, errors) = scratch.muster(&["update", "gadgets"]);
    assert_ne!(code, 0, "{out}{errors}");
    assert!(format!("{out}{errors}").contains("plugin `greeter`"), "{out}{errors}");
    assert_eq!(scratch.installed_at("gadgets"), first, "the refused commit was put in use");
}

/// Two packages that each gain the same name between updates: one `update` of both puts the first
/// in use and refuses the second.
#[test]
fn one_update_of_two_packages_puts_only_one_of_a_new_shared_name_in_use() {
    let scratch = Scratch::new();
    let repos = ["left", "right"].map(|name| {
        let manifest = format!("name = \"{name}\"\n");
        let path = format!("harnesses/{name}/manifest.toml");
        let files = [("muster-package.toml", manifest.as_str()), (&path, &harness(name))];
        let repo = scratch.repo(name, &files);
        assert_eq!(scratch.muster(&["add", &repo.source()]).0, 0);
        (name, repo)
    });
    for (_, repo) in &repos {
        repo.commit("Add a theme", &[("themes/Evening.toml", THEME)]);
    }
    let (code, out, errors) = scratch.muster(&["update"]);
    assert_ne!(code, 0, "{out}{errors}");
    assert!(format!("{out}{errors}").contains("theme `evening`"), "{out}{errors}");
    let moved =
        repos.iter().filter(|(name, repo)| scratch.installed_at(name) == repo.head()).count();
    assert_eq!(moved, 1, "{out}{errors}");
}

/// The lines `update` printed about the package `name`: its own line and those indented under it.
fn said_about<'a>(out: &'a str, name: &str) -> Vec<&'a str> {
    let mut lines = out.lines().skip_while(|line| !line.starts_with(&format!("{name}  ")));
    let first = lines.next().into_iter();
    first.chain(lines.take_while(|line| line.starts_with("  "))).collect()
}

/// A repository holding several packages, each in a directory of its own: `add` with no `--path`
/// names them and changes nothing, each is added by its directory and holds only its own files,
/// and an update moves a package's pin only when a commit changed its files.
#[test]
fn a_repository_of_several_packages_adds_each_by_its_directory() {
    let scratch = Scratch::new();
    let repo = scratch.repo(
        "things",
        &[
            ("widgets/muster-package.toml", "name = \"widgets\"\n"),
            ("widgets/harnesses/widget/manifest.toml", &harness("widget")),
            ("paint/muster-package.toml", "name = \"paint\"\n"),
            ("paint/themes/evening.toml", THEME),
            ("more/paint/muster-package.toml", "name = \"paint\"\n"),
            ("more/paint/themes/noon.toml", THEME),
            ("c++/muster-package.toml", "name = \"cpp\"\n"),
            ("README.md", "Three packages.\n"),
        ],
    );
    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!(code, 1, "{out}");
    assert!(errors.contains("no muster-package.toml at its root"), "{errors}");
    assert!(errors.contains("`--path <directory>` adds: more/paint, paint, widgets."), "{errors}");
    assert!(errors.contains("1 more, such as \"c++\", cannot be added"), "{errors}");
    for (path, said) in [
        ("../things", "not a directory of the repository"),
        ("/", "not a directory of the repository"),
        ("nowhere", "holds no muster-package"),
    ] {
        let (code, _, errors) = scratch.muster(&["add", &repo.source(), "--path", path]);
        assert_eq!(code, 1, "{path}: {errors}");
        assert!(errors.contains(said), "{path}: {errors}");
    }
    assert_eq!(scratch.config_text(), "");
    assert!(!scratch.muster_home().join("packages/.versions").exists());

    let (code, out, errors) = scratch.muster(&["add", &repo.source(), "--path", "./widgets/"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains(&format!("from {}, in widgets/.", repo.source())), "{out}");
    let widgets = scratch.installed("widgets");
    assert!(widgets.join("harnesses/widget/manifest.toml").is_file());
    for elsewhere in ["README.md", "paint", "widgets", "more"] {
        assert!(!widgets.join(elsewhere).exists(), "{elsewhere} was installed");
    }
    assert_eq!(scratch.muster(&["add", &repo.source(), "--path", "paint"]).0, 0);
    let config = scratch.config_text();
    assert!(config.contains("[packages.paint]\nsource = ") && config.contains("path = \"paint\""));
    let listed = scratch.muster(&["list", "--json"]).1;
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed["packages"][1]["path"], "widgets", "{listed}");

    let pinned = repo.head();
    repo.commit(
        "Brighten the evening",
        &[("paint/themes/evening.toml", &THEME.replace("171c28", "272c38"))],
    );
    let (code, out, errors) = scratch.muster(&["update"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    let newest = repo.head();
    let paint = said_about(&out, "paint");
    let expected = format!("paint  {} → {}, 1 commit to paint/ on", &pinned[..12], &newest[..12]);
    assert!(paint[0].starts_with(&expected), "{out}");
    assert!(paint.iter().any(|line| line.ends_with("Brighten the evening")), "{out}");
    let expected = format!("widgets  {}, unchanged in {},", &pinned[..12], &newest[..12]);
    assert!(said_about(&out, "widgets")[0].starts_with(&expected), "{out}");
    assert_eq!((scratch.installed_at("paint"), scratch.installed_at("widgets")), (newest, pinned));

    repo.commit(
        "Add a sprocket",
        &[("widgets/harnesses/sprocket/manifest.toml", &harness("sprocket"))],
    );
    repo.commit("Add a dawn", &[("paint/themes/dawn.toml", THEME)]);
    let out = scratch.muster(&["update"]).1;
    let (paint, widgets) =
        (said_about(&out, "paint").join("\n"), said_about(&out, "widgets").join("\n"));
    assert!(paint.contains("Add a dawn") && !paint.contains("Add a sprocket"), "{out}");
    assert!(widgets.contains("Add a sprocket") && !widgets.contains("Add a dawn"), "{out}");

    // Moving a package to another directory of its repository installs it from there.
    std::fs::write(scratch.config(), scratch.config_text().replace("\"paint\"", "\"more/paint\""))
        .unwrap();
    let out = scratch.muster(&["list"]).1;
    assert!(out.contains("Installed from paint/, not the directory config.toml names."), "{out}");
    let (code, out, errors) = scratch.muster(&["fetch", "paint"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    let paint = scratch.installed("paint");
    assert!(paint.join("themes/noon.toml").is_file() && !paint.join("themes/dawn.toml").exists());
    let record = std::fs::read_to_string(paint.join(muster_core::packages::RECORD)).unwrap();
    assert!(record.contains("path = \"more/paint\""), "{record}");
    assert!(scratch.muster(&["list"]).1.contains(", in more/paint/"));

    // A package this machine never fetched, as a synced config.toml names one, is installed at
    // its pin while the newest commit leaves its files as they were.
    let pinned = scratch.installed_at("widgets");
    std::fs::remove_file(scratch.installed("widgets")).unwrap();
    std::fs::remove_dir_all(scratch.muster_home().join("packages/.versions/widgets")).unwrap();
    let newest = repo.commit("Say more", &[("README.md", "Three packages, and more.\n")]);
    let (code, out, errors) = scratch.muster(&["update", "widgets"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert_eq!(scratch.installed_at("widgets"), pinned, "{out}");
    assert!(!scratch.config_text().contains(&newest), "the pin moved: {out}");
}

/// Two authors' packages of one name live side by side under their namespaces, each kept on disk
/// as `<namespace>.<name>`, and a command takes the whole name, never guessing a namespace.
#[test]
fn packages_of_one_name_from_two_authors_are_told_apart_by_namespace() {
    let scratch = Scratch::new();
    let [alice, bob] = [("alice", "widget"), ("bob", "gadget")].map(|(author, harness_id)| {
        let manifest = format!("name = \"{author}/widgets\"\n");
        let path = format!("harnesses/{harness_id}/manifest.toml");
        let repo = scratch.repo(
            &format!("{author}-widgets"),
            &[("muster-package.toml", &manifest), (&path, &harness(harness_id))],
        );
        let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
        assert_eq!((code, errors.as_str()), (0, ""), "{out}");
        repo
    });
    assert!(scratch.installed("alice.widgets").join("harnesses/widget/manifest.toml").is_file());
    assert!(scratch.installed("bob.widgets").join("harnesses/gadget/manifest.toml").is_file());
    let config = scratch.config_text();
    assert!(config.contains("[packages.\"alice/widgets\"]\nsource = "), "{config}");
    assert!(config.contains("[packages.\"bob/widgets\"]\nsource = "), "{config}");
    let out = scratch.muster(&["list"]).1;
    assert!(out.starts_with("alice/widgets  ") && out.contains("\nbob/widgets    "), "{out}");

    alice.commit("Add a theme", &[("themes/dawn.toml", THEME)]);
    let (code, out, errors) = scratch.muster(&["update", "alice/widgets"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert_eq!(scratch.installed_at("alice.widgets"), alice.head());
    for verb in ["update", "remove"] {
        let (code, _, errors) = scratch.muster(&[verb, "widgets"]);
        assert_eq!(code, 1, "{verb}: {errors}");
        assert!(errors.contains("alice/widgets and bob/widgets"), "{verb}: {errors}");
    }
    let (code, out, _) = scratch.muster(&["remove", "bob/widgets"]);
    assert_eq!(code, 0, "{out}");
    assert!(!scratch.installed("bob.widgets").exists());
    assert!(!scratch.muster_home().join("packages/.repos/bob.widgets.git").exists());
    assert!(!scratch.config_text().contains("bob"), "{}", scratch.config_text());

    for name in ["../evil", "a/b/c", "Alice/w"] {
        let (code, _, errors) = scratch.muster(&["add", &bob.source(), "--name", name]);
        assert_eq!(code, 1, "{name}: {errors}");
        assert!(errors.contains("is not a package name"), "{name}: {errors}");
    }
}

/// Writes `helpers` executable into `repo`'s harness directory `sprocket`, with an adapter file
/// naming each, and commits them as `subject`.
fn commit_helpers(repo: &Repo, subject: &str, helpers: &[(&str, &str)]) {
    use std::os::unix::fs::PermissionsExt;
    let directory = repo.path.join("harnesses/sprocket");
    std::fs::create_dir_all(directory.join("bin")).unwrap();
    let named = helpers
        .iter()
        .map(|(helper, _)| format!("{helper} = \"{{dir}}/bin/{helper}\""))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(
        directory.join("adapter.toml"),
        format!("contract = 1\nname = \"Sprocket\"\n[helpers]\n{named}\n"),
    )
    .unwrap();
    for (helper, body) in helpers {
        let path = directory.join("bin").join(helper);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    repo.commit(subject, &[]);
}

/// A helper runs on the person's machine when they install or refresh the adapter, so an update
/// names each helper file the new commit added or changed, and none when only other files did.
#[test]
fn update_names_the_helpers_a_commit_added_or_changed() {
    let scratch = Scratch::new();
    let repo = scratch.repo(
        "sprockets",
        &[
            ("muster-package.toml", "name = \"sprockets\"\n"),
            ("harnesses/sprocket/manifest.toml", &harness("sprocket")),
        ],
    );
    commit_helpers(&repo, "Install with a helper", &[("install", "exit 0")]);
    let (code, out, errors) = scratch.muster(&["add", &repo.source()]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains("helpers: harnesses/sprocket/bin/install\n"), "{out}");

    commit_helpers(
        &repo,
        "Keep the copy current",
        &[("install", "echo installing"), ("differs", "exit 1"), ("refresh", "exit 0")],
    );
    let (code, out, errors) = scratch.muster(&["update"]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(
        out.contains(
            "  helpers: + harnesses/sprocket/bin/differs, + harnesses/sprocket/bin/refresh, \
             ~ harnesses/sprocket/bin/install\n"
        ),
        "{out}"
    );

    repo.commit("Say more", &[("harnesses/sprocket/README.md", "Sprockets.\n")]);
    let (code, out, _) = scratch.muster(&["update", "--json"]);
    assert_eq!(code, 0, "{out}");
    let updated: serde_json::Value = serde_json::from_str(&out).unwrap();
    let updated = &updated["packages"][0];
    assert_eq!(updated["outcome"], "updated", "{updated}");
    assert_eq!(updated["helpers"], serde_json::json!({ "added": [], "changed": [] }));
    let (code, out, _) = scratch.muster(&["list"]);
    assert_eq!(code, 0);
    assert!(
        out.contains(
            "helpers: harnesses/sprocket/bin/differs, harnesses/sprocket/bin/install, \
             harnesses/sprocket/bin/refresh\n"
        ),
        "{out}"
    );
    let listed: serde_json::Value =
        serde_json::from_str(&scratch.muster(&["list", "--json"]).1).unwrap();
    assert_eq!(
        listed["packages"][0]["helpers"],
        serde_json::json!([
            "harnesses/sprocket/bin/differs",
            "harnesses/sprocket/bin/install",
            "harnesses/sprocket/bin/refresh"
        ])
    );
}
