//! `muster plugin check` and `muster plugin test`, run as a person runs them: the binary, a
//! plugin on disk, and what it printed and exited with.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

fn toy() -> PathBuf {
    conformance::repo_root().join("crates/muster-lua/tests/plugins/toy")
}

/// A plugin written to a scratch directory, which goes when this does.
struct Scratch(PathBuf);

impl Scratch {
    fn plugin(files: &[(&str, &str)]) -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let directory = std::env::temp_dir().join(format!(
            "muster-plugin-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        for (file, text) in files {
            let path = directory.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Scratch(directory)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn muster(verb: &str, path: &Path, more: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(["plugin", verb])
        .arg(path)
        .args(more)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .expect("the muster binary runs");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const MANIFEST: &str = "name = \"scratch\"\nversion = \"0.1.0\"\napi = 1\n";

#[test]
fn check_lists_what_a_plugin_registers_and_exits_zero() {
    let (code, out, errors) = muster("check", &toy(), &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.starts_with("toy 0.1.0\n  listeners: 7\n"), "{out}");
    assert!(out.contains("    toy.greet at init.lua:"), "{out}");
    assert!(out.ends_with("\nok\n"), "{out}");

    let (code, out, _) = muster("check", &toy(), &["--json"]);
    let document: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, 0);
    assert_eq!((&document["plugin"], &document["ok"]), (&"toy".into(), &true.into()));
    assert_eq!(document["commands"][0]["handler"], "toy");
}

#[test]
fn check_names_each_problem_and_exits_one() {
    let broken = Scratch::plugin(&[
        ("plugin.toml", MANIFEST),
        ("init.lua", "muster.on('pane.exploded', print)"),
        ("lib/half.lua", "return {"),
    ]);
    let (code, out, _) = muster("check", &broken.0, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("error: lib/half.lua:1:"), "{out}");
    assert!(out.contains("error: init.lua:1: muster.on: `pane.exploded` is not a kind"), "{out}");
    assert!(out.ends_with("\nfailed\n"), "{out}");
}

#[test]
fn a_path_that_holds_no_plugin_is_refused_on_stderr() {
    let empty = Scratch::plugin(&[("notes.txt", "nothing here")]);
    for path in [empty.0.clone(), empty.0.join("missing")] {
        let (code, out, errors) = muster("check", &path, &[]);
        assert_eq!((code, out.as_str()), (1, ""), "{errors}");
        assert!(errors.starts_with("muster: "), "{errors}");
    }
    let unnamed =
        Scratch::plugin(&[("plugin.toml", "version = \"1\"\napi = 1\n"), ("init.lua", "")]);
    let (code, _, errors) = muster("test", &unnamed.0, &[]);
    assert_eq!(code, 1);
    assert!(errors.contains("plugin.toml: it has no `name`"), "{errors}");
}

#[test]
fn test_prints_a_line_per_case_and_exits_zero_when_all_pass() {
    let (code, out, errors) = muster("test", &toy(), &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains("ok    tests/compaction.lua: compacts once per crossing\n"), "{out}");
    assert!(out.ends_with("20 passed, 0 failed\n"), "{out}");
}

#[test]
fn a_failing_case_exits_one_and_says_where_it_failed() {
    let failing = Scratch::plugin(&[
        ("plugin.toml", MANIFEST),
        ("init.lua", "muster.on('pane.opened', function(ev) muster.pane(ev.pane):compact() end)"),
        (
            "tests/cases.lua",
            "local t = require('muster.test')\n\
             t.case('passes', function() t.pane{} t.expect_intent{ intent = 'compact' } end)\n\
             t.case('fails', function()\n  print('about to fail')\n  t.pane{}\n  t.expect_no_intent()\nend)\n",
        ),
    ]);
    let (code, out, _) = muster("test", &failing.0, &[]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(
        out,
        "ok    tests/cases.lua: passes\n\
         FAIL  tests/cases.lua: fails\n      \
         tests/cases.lua:6: expected no intent, and the plugin asked for \
         {\"intent\":\"compact\",\"op\":\"#1\",\"pane\":\"p1\"}\n      \
         printed: about to fail\n\
         1 passed, 1 failed\n"
    );

    let (code, out, _) = muster("test", &failing.0, &["--json"]);
    let document: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, 1);
    assert_eq!(
        (&document["ok"], &document["passed"], &document["failed"]),
        (&false.into(), &1.into(), &1.into())
    );
    assert_eq!(document["files"][0]["cases"][1]["output"][0], "about to fail");
}

#[test]
fn a_plugin_with_no_test_cases_has_not_passed() {
    let untested = Scratch::plugin(&[("plugin.toml", MANIFEST), ("init.lua", "")]);
    let (code, out, _) = muster("test", &untested.0, &[]);
    assert_eq!(code, 1);
    assert!(out.starts_with("No test ran:"), "{out}");

    let broken = Scratch::plugin(&[
        ("plugin.toml", MANIFEST),
        ("init.lua", ""),
        ("tests/cases.lua", "local t = require('muster.test')\nt.pane{}\n"),
    ]);
    let (code, out, _) = muster("test", &broken.0, &[]);
    assert_eq!(code, 1);
    assert!(
        out.contains(
            "FAIL  tests/cases.lua\n      tests/cases.lua:2: this is called inside a t.case"
        ),
        "{out}"
    );
}
