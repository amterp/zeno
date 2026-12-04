use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Output;

use crate::install::{InstallContext, PATIENCE, Plan, REFRESH_PATIENCE, Run, Step, asset_word};

/// Where Codex has a `muster` marketplace registered, by the path it resolved when it was added.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Registered(pub PathBuf);

/// The root of the `muster` marketplace in what `codex plugin marketplace list --json` printed,
/// or None when there is none, or the listing is not one this knows how to read.
fn registered_in(listing: &str) -> Option<Registered> {
    let listing: serde_json::Value = serde_json::from_str(listing).ok()?;
    let muster =
        listing["marketplaces"].as_array()?.iter().find(|entry| entry["name"] == "muster")?;
    Some(Registered(PathBuf::from(muster["root"].as_str()?)))
}

/// Whether a `muster` marketplace Codex has registered is one an earlier Muster install left,
/// which installing from `extras` should replace: a different path from `extras` that has gone, or
/// that is where Muster keeps a version's adapters - under `<muster home>/daemon/`, or inside an
/// app bundle. Codex records a marketplace by its resolved path, so `~/.muster/extras` registers
/// as the version it pointed at, and once Muster is updated Codex refuses to add the new one
/// beside it. A marketplace added from anywhere else, such as a checkout of Muster's source, is
/// somebody's choice and is not this install's to replace.
fn stale_registration(registered: &Registered, extras: &Path, muster_home: Option<&Path>) -> bool {
    let root = &registered.0;
    let ours = extras.canonicalize().unwrap_or_else(|_| extras.to_path_buf());
    if *root == ours || root == extras {
        return false;
    }
    let versions = muster_home.map(|home| home.join("daemon"));
    let under_versions = versions.is_some_and(|versions| {
        root.starts_with(&versions)
            || versions.canonicalize().is_ok_and(|real| root.starts_with(real))
    });
    !root.exists() || under_versions || root.ends_with("Contents/Resources/extras")
}

/// Where Codex keeps what it installs: `$CODEX_HOME`, else `~/.codex`.
fn codex_home(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(explicit) = environment.get("CODEX_HOME").filter(|home| !home.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    let home = environment.get("HOME").filter(|home| !home.is_empty())?;
    Some(Path::new(home).join(".codex"))
}

/// Whether the copy of Muster's Codex plugin that Codex installed differs from the one in
/// `extras`. False when Codex has no copy: nothing is running an older adapter then, and there is
/// nothing to tell the person to refresh.
///
/// Codex copies the plugin into `<codex home>/plugins/cache/muster/muster-codex/<version>/` when
/// it is installed and never again, so the copy keeps whatever Muster it came from. Content is
/// compared rather than a version, because development builds share one. Markdown is left out:
/// it is documentation, and Codex asks for hooks to be trusted again only when they change, so
/// telling somebody to reinstall over a README would cost them a review for nothing.
fn codex_copy_differs(extras: &Path, codex_home: &Path) -> bool {
    let Some(copy) = newest_subdirectory(&codex_home.join("plugins/cache/muster/muster-codex"))
    else {
        return false;
    };
    let plugin = extras.join("codex");
    let mut files = Vec::new();
    collect_files(&plugin, Path::new(""), &mut files);
    files.iter().filter(|relative| relative.extension().is_none_or(|ext| ext != "md")).any(
        |relative| {
            std::fs::read(plugin.join(relative)).ok() != std::fs::read(copy.join(relative)).ok()
        },
    )
}

/// The directory in `directory` changed most recently: Codex names a local plugin's version
/// itself, so which one it is is not Muster's to say.
fn newest_subdirectory(directory: &Path) -> Option<PathBuf> {
    std::fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .max()
        .map(|(_, path)| path)
}

/// Every file under `root`, as paths relative to it.
fn collect_files(root: &Path, relative: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root.join(relative)) else { return };
    for entry in entries.filter_map(Result::ok) {
        let path = relative.join(entry.file_name());
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect_files(root, &path, found),
            Ok(_) => found.push(path),
            Err(_) => {}
        }
    }
}

pub(crate) fn copy_differs(context: &InstallContext<'_>) -> bool {
    codex_home(context.environment).is_some_and(|home| codex_copy_differs(context.extras, &home))
}

pub(crate) fn install(context: &InstallContext<'_>, dry_run: bool, run: &mut Run<'_>) -> Plan {
    let extras = context.extras;
    let replace = !dry_run
        && run(&listing_step().words, PATIENCE)
            .ok()
            .flatten()
            .and_then(|listed| registered_in(&String::from_utf8_lossy(&listed.stdout)))
            .is_some_and(|registered| stale_registration(&registered, extras, context.muster_home));
    let readme = asset_word(extras, "codex/README.md");
    let mut plan = Plan {
        commands: codex_plugin_commands(extras, replace)
            .into_iter()
            .chain([
                // Last, so that a Codex too old to know the flag has its plugin already.
                Step {
                    done_if_said: Some((
                        "Unknown feature flag",
                        "This Codex has no daemon_auto_start, and so no shared app-server to \
                     turn off.",
                    )),
                    ..Step::of(&["codex", "features", "disable", "daemon_auto_start"])
                },
            ])
            .collect(),
        then: vec![
            "Codex runs a hook only once you trust it: review them in /hooks in a session."
                .to_string(),
            "Sessions already running take the plugin up when they restart.".to_string(),
            "daemon_auto_start is now off, so each Codex session runs its own commands and \
         hooks. Left on, Codex runs every session's in one shared app-server that carries \
         the first session's pane, and Muster refuses the reports that come through it. \
         `codex agents` needs that server; `codex features enable daemon_auto_start` \
         turns it back on."
                .to_string(),
            "An app-server already running still takes new sessions until `codex app-server \
         daemon stop`, which ends the sessions running in it."
                .to_string(),
            "Codex keeps its own copy of the plugin: after updating Muster, `muster harness \
         refresh codex` brings it up to date, as launching Muster does with \
         refresh_adapters_at_launch = true in config.toml. Review changed hooks in /hooks \
         after restarting Codex."
                .to_string(),
            format!("{readme} has the messaging hooks and what its sandbox needs."),
        ],
    };
    if dry_run {
        plan.then.insert(
            0,
            "No Codex command was run to check its marketplace. An install removes an earlier \
             Muster's marketplace first when needed; if running this plan reports a different \
             source, run `codex plugin marketplace remove muster` before adding it again."
                .to_string(),
        );
    }
    plan
}

pub(crate) fn refresh(
    context: &InstallContext<'_>,
    out: &mut dyn Write,
    run: &mut Run<'_>,
) -> Result<(), String> {
    let Some(home) = codex_home(context.environment) else {
        let _ = writeln!(out, "Codex plugin not installed: no Codex home.");
        return Ok(());
    };
    refresh_with(context.extras, &home, context.muster_home, out, |words| {
        run(words, REFRESH_PATIENCE)
    })
}

fn listing_step() -> Step {
    Step::of(&["codex", "plugin", "marketplace", "list", "--json"])
}

fn refresh_with(
    extras: &Path,
    home: &Path,
    muster_home: Option<&Path>,
    out: &mut dyn Write,
    mut run: impl FnMut(&[String]) -> std::io::Result<Option<Output>>,
) -> Result<(), String> {
    if newest_subdirectory(&home.join("plugins/cache/muster/muster-codex")).is_none() {
        let _ = writeln!(out, "Codex plugin not installed; nothing to refresh.");
        return Ok(());
    }
    if !codex_copy_differs(extras, home) {
        let _ = writeln!(out, "Codex plugin matches this Muster; hooks were left alone.");
        return Ok(());
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("plugins/.muster-refresh.lock"))
        .map_err(|error| format!("could not lock Codex's adapter refresh: {error}"))?;
    // SAFETY: lock owns an open file descriptor for the lifetime of this refresh.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            let _ = writeln!(out, "Another Muster is already refreshing Codex's plugin.");
            return Ok(());
        }
        return Err(format!("could not lock Codex's adapter refresh: {error}"));
    }
    if !codex_copy_differs(extras, home) {
        let _ = writeln!(out, "Codex plugin matches this Muster; another launch refreshed it.");
        return Ok(());
    }
    let listing = listing_step();
    let listed = refresh_step(&listing, &mut run)?;
    let value: serde_json::Value = serde_json::from_slice(&listed.stdout)
        .map_err(|error| refresh_failed(&listing, &format!("its listing was not JSON: {error}")))?;
    if !value["marketplaces"].is_array() {
        return Err(refresh_failed(&listing, "its listing had no marketplaces array"));
    }
    let Some(registered) = registered_in(&String::from_utf8_lossy(&listed.stdout)) else {
        let _ =
            writeln!(out, "Codex's muster marketplace is not registered; nothing was installed.");
        return Ok(());
    };
    let replace = stale_registration(&registered, extras, muster_home);
    let ours = extras.canonicalize().unwrap_or_else(|_| extras.to_path_buf());
    let same_source = registered.0 == ours || registered.0 == extras;
    let Some(commands) = refresh_commands(replace, same_source, extras) else {
        let _ = writeln!(out, "Codex's muster marketplace uses another source; it was left alone.");
        return Ok(());
    };
    for command in commands {
        refresh_step(&command, &mut run)?;
    }
    if codex_copy_differs(extras, home) {
        return Err(
            "Codex reported success but its plugin copy still differs from this Muster. Run \
             `muster harness install codex` and review the hooks in `/hooks`."
                .to_string(),
        );
    }
    let _ =
        writeln!(out, "Codex plugin refreshed; restart Codex and review changed hooks in /hooks.");
    Ok(())
}

fn refresh_commands(replace: bool, same_source: bool, extras: &Path) -> Option<Vec<Step>> {
    if !replace && !same_source {
        return None;
    }
    Some(codex_plugin_commands(extras, replace))
}

fn codex_plugin_commands(extras: &Path, replace: bool) -> Vec<Step> {
    let mut commands = Vec::new();
    if replace {
        commands.push(Step::of(&["codex", "plugin", "marketplace", "remove", "muster"]));
    }
    commands.push(Step::of(&[
        "codex",
        "plugin",
        "marketplace",
        "add",
        &extras.display().to_string(),
    ]));
    commands.push(Step::of(&["codex", "plugin", "add", "muster-codex@muster"]));
    commands
}

fn refresh_step(
    step: &Step,
    run: &mut impl FnMut(&[String]) -> std::io::Result<Option<Output>>,
) -> Result<Output, String> {
    let ran = run(&step.words)
        .map_err(|error| refresh_failed(step, &error.to_string()))?
        .ok_or_else(|| refresh_failed(step, "it timed out after 10 seconds and was stopped"))?;
    if !ran.status.success() {
        return Err(refresh_failed(
            step,
            &format!("{}: {}", ran.status, String::from_utf8_lossy(&ran.stderr).trim()),
        ));
    }
    Ok(ran)
}

fn refresh_failed(step: &Step, reason: &str) -> String {
    format!(
        "`{}` failed ({reason}), so Codex's adapter was not refreshed. Its existing copy may \
         still be old; `muster window` says when it differs. Run `muster harness install codex` \
         and review changed hooks in `/hooks`.",
        step.line()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// What `codex plugin marketplace list --json` printed for Codex 0.160.0, a stale install's
    /// `muster` among its marketplaces (`corpus/codex-0.160.0/marketplace.txt`).
    #[test]
    fn the_muster_marketplace_is_read_out_of_codexs_listing() {
        let listing = r#"{"marketplaces": [
            {"name": "openai-api-curated", "root": "/home/me/.codex/.tmp/plugins"},
            {"name": "muster", "root": "/home/me/.muster/daemon/0.14.0/extras",
             "marketplaceSource": {"sourceType": "local",
                                   "source": "/home/me/.muster/daemon/0.14.0/extras"}}]}"#;
        assert_eq!(
            registered_in(listing),
            Some(Registered(PathBuf::from("/home/me/.muster/daemon/0.14.0/extras")))
        );
        assert_eq!(registered_in(r#"{"marketplaces": []}"#), None);
        assert_eq!(registered_in("MARKETPLACE  ROOT\nmuster  /somewhere"), None, "not JSON");
    }

    #[test]
    fn only_a_muster_installs_own_marketplace_is_replaced() {
        let root = std::env::temp_dir().join(format!("muster-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join(".muster");
        let (old, new) = (home.join("daemon/0.14.0/extras"), home.join("daemon/0.15.0/extras"));
        let checkout = root.join("src/muster/extras");
        for directory in [&old, &new, &checkout] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let linked = home.join("extras");
        std::os::unix::fs::symlink(&new, &linked).unwrap();
        let new = new.canonicalize().unwrap();
        let stale = |registered: &Path| {
            stale_registration(&Registered(registered.to_path_buf()), &linked, Some(&home))
        };

        assert!(stale(&old.canonicalize().unwrap()), "an earlier version's adapters");
        assert!(!stale(&new), "the version the link points at is what installing adds again");
        assert!(stale(&root.join("gone/extras")), "a path that has gone");
        assert!(stale(Path::new("/Volumes/Old/Muster.app/Contents/Resources/extras")));
        assert!(!stale(&checkout.canonicalize().unwrap()), "somebody's checkout");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Muster's adapters with a Codex plugin in them, and a Codex home holding a copy of it.
    struct Copies(PathBuf);

    impl Copies {
        const FILES: [(&'static str, &'static str); 4] = [
            (".codex-plugin/plugin.json", "{\"name\": \"muster-codex\"}"),
            ("hooks/hooks.json", "{\"hooks\": 1}"),
            ("messaging-hooks.json", "{}"),
            ("README.md", "# the plugin"),
        ];

        fn new(test: &str) -> Copies {
            let root =
                std::env::temp_dir().join(format!("muster-copy-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let copies = Copies(root);
            for (name, text) in Self::FILES {
                Copies::write(&copies.extras().join("codex"), name, text);
            }
            copies
        }

        fn extras(&self) -> PathBuf {
            self.0.join("extras")
        }

        fn codex_home(&self) -> PathBuf {
            self.0.join("codex-home")
        }

        fn version(&self, version: &str) -> PathBuf {
            self.codex_home().join("plugins/cache/muster/muster-codex").join(version)
        }

        fn write(directory: &Path, name: &str, text: &str) {
            let path = directory.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// What Codex copies in when the plugin is installed: every file, as shipped.
        fn install(&self, version: &str) {
            for (name, text) in Self::FILES {
                Self::write(&self.version(version), name, text);
            }
        }

        fn differs(&self) -> bool {
            codex_copy_differs(&self.extras(), &self.codex_home())
        }
    }

    impl Drop for Copies {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_codex_copy_that_matches_the_shipped_plugin_says_nothing() {
        let copies = Copies::new("matches");
        copies.install("local");
        assert!(!copies.differs());
    }

    #[test]
    fn a_codex_copy_with_other_hooks_differs() {
        let copies = Copies::new("hooks");
        copies.install("local");
        Copies::write(&copies.version("local"), "hooks/hooks.json", "{\"hooks\": 0}");
        assert!(copies.differs());
    }

    #[test]
    fn a_codex_copy_missing_a_file_the_plugin_ships_differs() {
        let copies = Copies::new("missing");
        copies.install("local");
        std::fs::remove_file(copies.version("local").join("messaging-hooks.json")).unwrap();
        assert!(copies.differs());
    }

    #[test]
    fn a_documentation_change_alone_is_not_a_reason_to_reinstall() {
        let copies = Copies::new("readme");
        copies.install("local");
        Copies::write(&copies.version("local"), "README.md", "# an older readme");
        assert!(!copies.differs());
    }

    #[test]
    fn without_a_codex_copy_there_is_nothing_to_refresh() {
        let copies = Copies::new("none");
        assert!(!copies.differs(), "no Codex home at all");
        std::fs::create_dir_all(copies.codex_home().join("plugins/cache/muster")).unwrap();
        assert!(!copies.differs(), "a marketplace Codex never installed the plugin from");
    }

    #[test]
    fn the_newest_codex_copy_is_the_one_compared() {
        let copies = Copies::new("newest");
        copies.install("0.1");
        Copies::write(&copies.version("0.1"), "hooks/hooks.json", "{\"hooks\": 0}");
        std::thread::sleep(Duration::from_millis(30));
        copies.install("0.2");
        assert!(!copies.differs(), "the older copy is not what Codex runs");
    }

    #[test]
    fn codex_keeps_its_plugins_where_it_was_told_to_or_in_the_home_directory() {
        let environment = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
        };
        assert_eq!(
            codex_home(&environment(&[("HOME", "/home/me"), ("CODEX_HOME", "/elsewhere")])),
            Some(PathBuf::from("/elsewhere"))
        );
        assert_eq!(
            codex_home(&environment(&[("HOME", "/home/me")])),
            Some(PathBuf::from("/home/me/.codex"))
        );
        assert_eq!(codex_home(&environment(&[])), None);
    }

    #[test]
    fn a_refresh_timeout_names_the_command_and_leaves_the_copy_unchanged() {
        let copies = Copies::new("refresh-timeout");
        copies.install("local");
        Copies::write(&copies.version("local"), "hooks/hooks.json", "{}");
        let error =
            refresh_with(&copies.extras(), &copies.codex_home(), None, &mut Vec::new(), |words| {
                assert_eq!(words, ["codex", "plugin", "marketplace", "list", "--json"]);
                Ok(None)
            });
        let reason = error.unwrap_err();
        assert!(reason.contains("codex plugin marketplace list --json"), "{reason}");
        assert!(reason.contains("timed out after 10 seconds"), "{reason}");
        assert!(copies.differs());
    }
}
