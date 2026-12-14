//! The real command writing down that it ran, beside the socket of the daemon it would ask.

use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use muster_core::telemetry::{Contents, Role, read};

struct Machine {
    root: PathBuf,
}

impl Machine {
    fn new(name: &str) -> Machine {
        let root = std::env::temp_dir().join(format!("muster-usage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Machine { root }
    }

    fn directory(&self) -> PathBuf {
        self.root.join("daemon.telemetry")
    }

    /// Runs a command that asks no daemon and no window.
    fn muster(&self, arguments: &[&str]) -> i32 {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(arguments)
            .env_clear()
            .env("HOME", &self.root)
            .env("MUSTER_DAEMON_SOCKET", self.root.join("daemon.sock"))
            .stdin(Stdio::null())
            .output()
            .expect("the muster binary runs")
            .status
            .code()
            .expect("it exits")
    }

    fn files(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(self.directory()).into_iter().flatten();
        entries.map(|entry| entry.unwrap().path()).collect()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn contents(path: &Path) -> Contents {
    read(BufReader::new(fs::File::open(path).unwrap())).unwrap()
}

#[test]
fn each_command_leaves_one_record_and_still_answers_as_it_did() {
    let machine = Machine::new("each");
    fs::create_dir(machine.directory()).unwrap();
    assert_eq!(machine.muster(&["docs"]), 0);
    assert_eq!(machine.muster(&["pane", "new", "--bogus"]), 2);

    let files = machine.files();
    let [file] = &files[..] else { panic!("{files:?}") };
    let contents = contents(file);
    assert_eq!(contents.header.unwrap().role, Role::Cli);
    let lines: Vec<String> =
        contents.events.iter().map(|held| serde_json::to_string(&held.event).unwrap()).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains(r#""path":["docs"]"#) && lines[0].contains(r#""exit_code":0"#));
    assert!(lines[1].contains(r#""path":["pane"]"#) && lines[1].contains(r#""usage_error":true"#));
}

#[test]
fn nothing_is_written_where_no_daemon_keeps_records_or_recording_is_off() {
    let machine = Machine::new("none");
    assert_eq!(machine.muster(&["docs"]), 0);
    assert!(!machine.directory().exists());

    fs::create_dir(machine.directory()).unwrap();
    fs::write(machine.directory().join("disabled"), "").unwrap();
    assert_eq!(machine.muster(&["docs"]), 0);
    assert_eq!(machine.files(), [machine.directory().join("disabled")]);
}
