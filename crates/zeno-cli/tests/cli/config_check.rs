//! `zeno config check`, run as a person runs it: the binary, a home with a config file in a
//! scratch directory, and a daemon data directory of its own for the built-in plugins.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "zeno-config-check-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.zeno")).unwrap();
        // A built-in plugin as a daemon's data directory carries one, found beside the daemon
        // `ZENO_DAEMON_BINARY` names.
        let compaction = root.join("daemon/zeno-daemon-data/plugins/compaction");
        std::fs::create_dir_all(&compaction).unwrap();
        std::fs::write(
            compaction.join("plugin.toml"),
            "name = \"compaction\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\n[settings]\n\
             compact_at = { type = \"percent\", optional = true }\n",
        )
        .unwrap();
        Scratch(root)
    }

    fn write(&self, text: &str) {
        std::fs::write(self.0.join("home/.zeno/config.toml"), text).unwrap();
    }

    fn check(&self, args: &[&str]) -> (i32, String) {
        self.check_beside(&self.0.join("daemon/zeno-daemon"), args)
    }

    fn check_beside(&self, daemon: &std::path::Path, args: &[&str]) -> (i32, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(args)
            .args(["config", "check"])
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("PATH", std::env::var("PATH").unwrap())
            .env("ZENO_DAEMON_BINARY", daemon)
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs");
        let said = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        (output.status.code().unwrap_or(-1), said)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The installer asks this for the track to install from.
#[test]
fn the_json_names_the_release_track() {
    let scratch = Scratch::new();
    let track = || {
        let (_, said) = scratch.check(&["--json"]);
        let answer: Value = serde_json::from_str(&said).expect("one JSON answer");
        answer["release_track"].clone()
    };
    assert_eq!(track(), "stable", "with no file");
    scratch.write("release_track = \"nightly\"\n");
    assert_eq!(track(), "nightly");
    scratch.write("release_track = \"beta\"\n");
    assert_eq!(track(), Value::Null, "a refused file names no track");
}

#[test]
fn a_file_that_applies_whole_exits_zero() {
    let scratch = Scratch::new();
    scratch.write(
        "[[daemon]]\nid = \"devenv\"\nhost = \"devenv\"\n\n[plugins.compaction]\ncompact_at = 85\n",
    );
    let (code, said) = scratch.check(&[]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("every setting applies"), "{said}");
}

#[test]
fn a_refused_keymap_is_named_while_the_daemons_still_apply() {
    let scratch = Scratch::new();
    scratch.write(
        "[[daemon]]\nid = \"devenv\"\nhost = \"devenv\"\n\n[keymap]\nsplit_left = \"cmd+l\"\n",
    );
    let (code, said) = scratch.check(&[]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("applies except [keymap]") && said.contains("core.split_left"), "{said}");

    let (code, said) = scratch.check(&["--json"]);
    assert_eq!(code, 1, "{said}");
    let answer: Value = serde_json::from_str(&said).expect(&said);
    assert_eq!(answer["applies"], false);
    assert!(answer["refused"].is_null());
    assert_eq!(answer["sections"][0]["section"], "keymap");
    assert_eq!(answer["plugin_settings_checked"], true);
}

#[test]
fn a_file_that_is_not_toml_is_refused_whole() {
    let scratch = Scratch::new();
    scratch.write("[[daemon]]\nid = \"local");
    let (code, said) = scratch.check(&["--json"]);
    assert_eq!(code, 1, "{said}");
    let answer: Value = serde_json::from_str(&said).expect(&said);
    assert!(answer["refused"].as_str().unwrap().contains("not valid TOML"), "{said}");
    assert!(answer["plugin_settings_checked"].is_null(), "not read that far: {said}");
}

#[test]
fn config_check_reads_and_validates_includes() {
    let scratch = Scratch::new();
    scratch.write("include = [\"~/shared.toml\"]\n");
    let included = scratch.0.join("home/shared.toml");
    std::fs::write(&included, "[font]\nsize = 16\n").unwrap();
    let (code, said) = scratch.check(&[]);
    assert_eq!(code, 0, "{said}");

    std::fs::write(&included, "[font]\nsize = \"large\"\n").unwrap();
    let (code, said) = scratch.check(&["--json"]);
    assert_eq!(code, 1, "{said}");
    let answer: Value = serde_json::from_str(&said).expect(&said);
    let refusal = answer["refused"].as_str().unwrap();
    assert!(refusal.contains("shared.toml") && refusal.contains("size"), "{said}");
}

#[test]
fn a_file_named_outright_that_is_missing_is_refused() {
    let scratch = Scratch::new();
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["config", "check", "--file", "missing.toml"])
        .env_clear()
        .env("HOME", scratch.0.join("home"))
        .env("PATH", std::env::var("PATH").unwrap())
        .current_dir(&scratch.0)
        .output()
        .expect("the zeno binary runs");
    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(said.contains("no config file at"), "{said}");
}

#[test]
fn no_file_is_zeno_on_its_defaults() {
    let scratch = Scratch::new();
    let (code, said) = scratch.check(&[]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("runs on its defaults"), "{said}");
}

#[test]
fn a_plugin_setting_is_checked_against_the_built_in_plugins() {
    let scratch = Scratch::new();
    scratch.write("[plugins.compaction]\ncompact_after = 85\n");
    let (code, said) = scratch.check(&[]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("compact_after") && said.contains("does not declare"), "{said}");

    // With no daemon to find the built-in plugins beside, the same file is not refused for
    // them, and the answer says what it could not check.
    let (code, said) = scratch.check_beside(&scratch.0.join("nowhere/zeno-daemon"), &[]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("Plugin settings were not checked"), "{said}");
}

#[test]
fn another_file_is_named_with_file() {
    let scratch = Scratch::new();
    let other = scratch.0.join("other.toml");
    std::fs::write(&other, "[text]\n\"cmd+wat\" = \"x\"\n").unwrap();
    let (code, said) = scratch.check(&["--json"]);
    assert_eq!(code, 0, "{said}");
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["config", "check", "--file", "other.toml"])
        .env_clear()
        .env("HOME", scratch.0.join("home"))
        .current_dir(&scratch.0)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(said.contains("applies except [text]"), "{said}");
}
