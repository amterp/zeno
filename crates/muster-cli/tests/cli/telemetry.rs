//! `muster telemetry` over the files of a Muster home: what it adds up, prints and deletes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

const FAR: &str = "d1w3r07bsd";
const PANE: &str = "p1w3r07bsd";

const JUNE_2020: u64 = 1_592_000_000_000;

struct Home(PathBuf);

impl Home {
    /// A home whose app, daemon and commands have recorded, and whose app has gathered records
    /// from another machine.
    fn new(name: &str) -> Home {
        let root = std::env::temp_dir()
            .join(format!("muster-telemetry-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = Home(root);
        let now = now();
        write(&home.own("daemon-2020-06.jsonl"), &[detected(JUNE_2020)]);
        write(&home.own(&format!("cli-{}.jsonl", month(now))), &[ran(now, "window", 0)]);
        write(
            &home.app().join(format!("app-{}.jsonl", month(now))),
            &[
                format!(
                    r#"{{"v":1,"ts_ms":{now},"event":{{"kind":"action","action":{{"core":"split_right"}},"source":"chord"}}}}"#
                ),
                r#"{"v":1,"ts_ms":"#.to_string(),
                format!(r#"{{"v":9,"ts_ms":{now},"event":{{"kind":"later"}}}}"#),
            ],
        );
        write(&home.far().join("cli-2020-06.jsonl"), &[ran(JUNE_2020 + 5, "docs", 1)]);
        home
    }

    fn own(&self, file: &str) -> PathBuf {
        self.0.join("daemon/here.telemetry").join(file)
    }

    fn app(&self) -> PathBuf {
        self.0.join("state/here/telemetry")
    }

    fn far(&self) -> PathBuf {
        self.app().join("remote").join(FAR)
    }

    /// What a command exits with, prints, and says on stderr. It is told of a telemetry directory
    /// marked as off, so that it adds no record of its own to what it reads.
    fn muster(&self, arguments: &[&str]) -> (i32, String, String) {
        fs::write(self.own("disabled"), "").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_muster"))
            .arg("telemetry")
            .args(arguments)
            .env_clear()
            .env("MUSTER_DAEMON_SOCKET", self.0.join("daemon/here.sock"))
            .stdin(Stdio::null())
            .output()
            .expect("the muster binary runs");
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (output.status.code().unwrap(), text(output.stdout), text(output.stderr))
    }

    fn summary(&self, arguments: &[&str]) -> Value {
        let (code, out, errors) = self.muster(&[&["summary", "--json"], arguments].concat());
        assert_eq!(code, 0, "{errors}");
        serde_json::from_str(&out).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, lines: &[String]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let role = path.file_name().unwrap().to_str().unwrap().split('-').next().unwrap();
    let header = format!(r#"{{"header":1,"file_id":"ab","role":"{role}","install":"here"}}"#);
    fs::write(path, format!("{header}\n{}\n", lines.join("\n"))).unwrap();
}

fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

fn month(ts_ms: u64) -> String {
    let date = muster_core::diagnostics::clock::format_date(i64::try_from(ts_ms).unwrap());
    date[..7].to_string()
}

fn detected(ts_ms: u64) -> String {
    format!(
        r#"{{"v":1,"ts_ms":{ts_ms},"event":{{"kind":"pane_lifecycle","event":"harness_detected","pane_id":"{PANE}","pane_kind":"terminal","harness":"claude"}}}}"#
    )
}

fn ran(ts_ms: u64, command: &str, exit: i32) -> String {
    format!(
        r#"{{"v":1,"ts_ms":{ts_ms},"event":{{"kind":"cli_command","command":{{"core":{{"path":["{command}"]}}}},"flag_names":[],"usage_error":false,"blocking":false,"in_pane":true,"pane_id":"{PANE}","caller":"unknown","exit_code":{exit},"duration_ms":4}}}}"#
    )
}

#[test]
fn a_summary_adds_up_every_machine_and_says_what_it_could_not_read() {
    let home = Home::new("summary");
    let all = home.summary(&[]);
    assert_eq!(all["machines"], serde_json::json!(["local", FAR]));
    assert_eq!(all["event_count"], 4);
    assert_eq!(all["callers"]["agent_count"], 2, "the pane's harness was seen before both");
    assert_eq!(all["skipped_lines"], 2);
    assert_eq!(all["actions"][0]["action"], "core.split_right");
    assert!(all["unused_actions"].as_array().unwrap().contains(&"core.split_down".into()));

    let far = home.summary(&["--machine", FAR]);
    assert_eq!((&far["event_count"], &far["skipped_lines"]), (&1.into(), &0.into()));
    assert_eq!(far["harnesses"][0]["harness"], "claude", "seen on the other machine");

    let recent = home.summary(&["--since", "30d"]);
    assert_eq!(recent["event_count"], 2);
    assert_eq!(recent["callers"]["agent_count"], 1, "its agent started before the period");
}

#[test]
fn a_summary_for_a_person_shows_each_part_and_only_the_one_asked_for() {
    let home = Home::new("text");
    let (code, all, _) = home.muster(&["summary"]);
    assert_eq!(code, 0);
    for part in ["Actions\n", "Actions with no record", "Commands: ", "Features", "Harnesses"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    assert!(all.contains("2 lines could not be read"), "{all}");

    let (_, cli, _) = home.muster(&["summary", "--by", "cli"]);
    assert!(cli.contains("Commands: 2 by agents") && cli.contains("100% failed"), "{cli}");
    assert!(!cli.contains("Harnesses") && !cli.contains("no record"), "{cli}");
}

#[test]
fn an_export_is_one_object_a_line_with_its_machine_and_nothing_unread() {
    let home = Home::new("export");
    let (code, out, errors) = home.muster(&["export"]);
    assert_eq!(code, 0, "{errors}");
    let lines: Vec<Value> = out.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let machines: Vec<&str> = lines.iter().map(|line| line["machine"].as_str().unwrap()).collect();
    assert_eq!(machines, ["local", "local", "local", FAR]);
    assert_eq!(lines[3]["event"]["command"]["core"]["path"][0], "docs");
    assert!(errors.contains("2 lines could not be read"), "{errors}");

    let (_, recent, _) = home.muster(&["export", "--since", "30d", "--machine", FAR]);
    assert_eq!(recent, "");
}

#[test]
fn clearing_needs_to_be_told_what_and_deletes_only_that() {
    let home = Home::new("clear");
    assert_eq!(home.muster(&["clear"]).0, 2);
    assert_eq!(home.summary(&[])["event_count"], 4);

    let (code, out, _) = home.muster(&["clear", "--before", "90d", "--machine", "local"]);
    assert_eq!((code, out.starts_with("local: deleted 1 file")), (0, true), "{out}");
    assert!(!out.contains("copies back"), "{out}");
    assert_eq!(home.summary(&[])["event_count"], 3);

    let (_, out, _) = home.muster(&["clear", "--all", "--json"]);
    let deleted = &serde_json::from_str::<Value>(&out).unwrap()["deleted"];
    assert_eq!((&deleted[0]["file_count"], &deleted[1]["machine"]), (&2.into(), &FAR.into()));
    assert_eq!(home.summary(&[])["event_count"], 0);
    assert!(home.own("disabled").exists(), "deleting records does not turn recording on");
    assert_eq!(home.muster(&["clear", "--all"]).1, "Nothing to delete.\n");
}

#[test]
fn deleting_a_copy_says_that_it_comes_back() {
    let home = Home::new("copy");
    let (_, out, _) = home.muster(&["clear", "--all", "--machine", FAR]);
    assert!(out.contains("Muster copies back"), "{out}");
}

#[test]
fn a_machine_nothing_is_held_for_is_refused_with_those_that_are() {
    let home = Home::new("machine");
    for verb in [&["summary"][..], &["export"], &["clear", "--all"]] {
        let (code, _, errors) = home.muster(&[verb, &["--machine", "devenv"]].concat());
        assert_eq!(code, 1);
        assert!(errors.contains(&format!("local, {FAR}")), "{errors}");
    }
}
