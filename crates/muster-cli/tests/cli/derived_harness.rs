//! A harness that extends another's manifest, as a fork or wrapper of a harness is written: the
//! fake agent's harness as `sprocket`, and beside it `cog`, whose manifest says
//! `extends = "sprocket"` and replaces one screen rule. The fake runs as `cog`, and its hooks
//! report as `sprocket`'s do, under the base's name, as a fork's inherited hooks would.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use muster_daemon_proto as proto;
use muster_harness::requests::{create, in_new_tab, make, snapshot};
use muster_harness::{Control, Daemon, Layout, until, until_some};
use serde_json::Value;

const BASE: &str = "sprocket";
const ID: &str = "cog";

/// The variant running in `p1`, idle and identified, on a daemon of its own that looks at its
/// harness directories often.
struct Cog {
    daemon: Daemon,
    control: Control,
    /// `$MUSTER_HOME` for the CLI, with no window's socket in it.
    home: PathBuf,
}

impl Cog {
    fn running() -> Cog {
        let daemon = Daemon::start_detecting_laid_out(
            ID,
            Layout::Variant { of: BASE },
            &[("MUSTER_DAEMON_OVERRIDES_LOOK_MS", "100")],
        );
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        let home = daemon.root().join("cli-home");
        std::fs::create_dir_all(home.join("state")).unwrap();
        daemon.run_agent("p1");
        Cog { daemon, control, home }
    }

    fn muster(&self, arguments: &[&str]) -> Output {
        self.muster_in(&self.daemon.root().join("home/.muster"), arguments)
    }

    /// The CLI with `muster_home` as its own, which may hold other harnesses than the daemon's.
    fn muster_in(&self, muster_home: &std::path::Path, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(arguments)
            .env_clear()
            .env("HOME", &self.home)
            .env("MUSTER_HOME", muster_home)
            .env("MUSTER_SOCKET", self.daemon.root().join("no-window.sock"))
            .env("MUSTER_DAEMON_SOCKET", self.daemon.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the muster binary runs")
    }

    fn harnesses(&self) -> PathBuf {
        self.daemon.root().join("home/.muster/harnesses")
    }

    fn record(&mut self) -> proto::Pane {
        snapshot(&mut self.control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "p1")
            .expect("the daemon holds p1")
    }

    /// The fake runs `$MUSTER_DAEMON report` with `arguments` as its hook, and says how the
    /// report was answered: `hook 0` when it was taken.
    fn hook(&self, arguments: &str) -> String {
        let before = self.reported().len();
        self.daemon.type_into("p1", &format!("hook {arguments}"));
        until_some("the fake's hook to report", || self.reported().get(before).cloned())
    }

    #[track_caller]
    fn taken(&self, arguments: &str) {
        assert_eq!(self.hook(arguments), "hook 0", "`report {arguments}` was refused");
    }

    fn reported(&self) -> Vec<String> {
        std::fs::read_to_string(self.daemon.root().join("home/fake-agent-reported"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The rule `muster pane detect` says decided p1's state.
    fn deciding_rule(&self) -> Option<String> {
        let explained = ok(&self.muster(&["pane", "detect", "--pane", "p1", "--json"]));
        let explained: Value = serde_json::from_str(&explained).unwrap();
        explained["rule"].as_str().map(str::to_string)
    }
}

#[track_caller]
fn ok(output: &Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    String::from_utf8_lossy(&output.stdout).trim_end().to_string()
}

#[test]
fn the_variant_is_its_own_agent_with_its_base_s_adapter() {
    let mut cog = Cog::running();
    assert_eq!(cog.record().harness.as_deref(), Some(ID));
    let checked =
        ok(&cog.muster(&["harness", "check", &cog.harnesses().join(ID).display().to_string()]));
    assert!(checked.contains(&format!("extends {BASE}")), "{checked}");
    let base = cog.harnesses().join(BASE);
    let from = format!(", from {}", base.display());
    assert!(checked.contains(&from), "its base's adapter: {checked}");
    let orphan = cog.home.join("cog.toml");
    let text = std::fs::read_to_string(cog.harnesses().join(ID).join("manifest.toml")).unwrap();
    std::fs::write(&orphan, text.replace(&format!("\"{BASE}\""), "\"nowhere\"")).unwrap();
    let refused = cog.muster(&["harness", "check", &orphan.display().to_string()]);
    assert_ne!(refused.status.code(), Some(0), "a variant of a harness this machine lacks");
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("no manifest Muster has loaded is for nowhere"), "{said}");
    cog.daemon.set_agent_state("p1", proto::AgentState::Working);
    cog.daemon.set_agent_state("p1", proto::AgentState::Idle);
    until(
        "the daemon to call p1's inherited adapter silent",
        || cog.record().adapter() == proto::Adapter::Silent,
        (),
    );
}

#[test]
fn its_own_rule_replaces_its_base_s_and_the_rest_are_the_base_s() {
    let mut cog = Cog::running();
    cog.daemon.type_into("p1", "blocked");
    until(
        "p1's blocked screen to read working by the variant's own rule",
        || cog.record().agent_state() == proto::AgentState::Working,
        (),
    );
    assert_eq!(cog.deciding_rule().as_deref(), Some("probe_blocked"));
    cog.daemon.set_agent_state("p1", proto::AgentState::Idle);
    assert_eq!(cog.deciding_rule().as_deref(), Some("probe_prompt"), "the base's rule decides");
}

#[test]
fn a_change_to_its_base_reaches_it_without_a_restart() {
    let mut cog = Cog::running();
    let base = cog.harnesses().join(BASE).join("manifest.toml");
    let text = std::fs::read_to_string(&base).unwrap();
    // The prompt rule, which may only read idle, matches nothing, and the idle rule below it reads
    // blocked: the variant has neither of its own.
    let changed =
        text.replace("line_regex = ['^PROBE-PROMPT>']", "line_regex = ['^NEVER-SHOWN>']").replace(
            "id = \"probe_idle\"\nstate = \"idle\"",
            "id = \"probe_idle\"\nstate = \"blocked\"",
        );
    assert_eq!(
        changed.matches("NEVER-SHOWN").count() + changed.matches("state = \"blocked\"").count(),
        3,
        "the base's rules are where the test expects them"
    );
    std::fs::write(&base, changed).unwrap();
    until(
        "p1, idle at its prompt, to read blocked by its base's changed rule",
        || cog.record().agent_state() == proto::AgentState::Blocked,
        (),
    );
}

/// Every field a report carries, said by hooks under the base's name, is the variant's.
#[test]
fn its_base_s_hooks_report_every_field_for_it() {
    let mut cog = Cog::running();
    cog.taken(&format!("--agent {BASE} --state working"));
    until("the reported state", || cog.record().state_reported, ());
    assert_eq!(cog.record().adapter(), proto::Adapter::Reporting);

    for field in [
        "--context-used 40",
        "--context-tokens 9000",
        "--model Opus",
        "--effort high",
        "--cost-usd 1.5",
        "--fact branch=main",
        "--waiting gate",
    ] {
        cog.taken(&format!("--agent {BASE} {field}"));
    }
    cog.taken(&format!("--agent {BASE} --subagent-started"));
    let facts = cog.record().facts.unwrap_or_default();
    assert_eq!(facts.context_used, Some(40.0), "before any compaction");
    assert_eq!(facts.context_tokens, Some(9000));
    let transcript = cog.daemon.root().join("home/transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();
    cog.taken(&format!("--agent {BASE} --session-id s-1 --session-name builder"));
    let directory = cog.record().directory;
    cog.taken(&format!(
        "--agent {BASE} --session-id s-1 --session-transcript {} --session-directory {directory}",
        transcript.display()
    ));
    cog.taken(&format!("--agent {BASE} --context-compacted"));
    cog.taken(&format!("--agent {BASE} --compacting"));

    let record = cog.record();
    let facts = record.facts.clone().unwrap_or_default();
    assert_eq!(facts.context_used, None, "a compaction forgets how full it was: {record:?}");
    assert_eq!(facts.context_tokens, None, "a compaction forgets the tokens: {record:?}");
    assert_eq!(facts.model.as_deref(), Some("Opus"));
    assert_eq!(facts.effort.as_deref(), Some("high"));
    assert_eq!(facts.cost_usd, Some(1.5));
    assert_eq!(facts.other.get("branch").map(String::as_str), Some("main"));
    assert_eq!(facts.waiting.as_deref(), Some("gate"));
    assert_eq!(facts.subagents, 1);
    assert_eq!(record.session.as_deref(), Some("s-1"));
    assert_eq!(record.name.as_deref(), Some("builder"), "the session's name names the pane");
    let said = record.session_transcript.as_ref().map(|said| said.path.clone());
    assert_eq!(said, Some(transcript.display().to_string()), "{record:?}");
    assert_eq!(
        record.context_change.as_ref().map(proto::ContextChange::kind),
        Some(proto::ContextChangeKind::Compacted)
    );

    cog.taken(&format!("--agent {BASE} --clear"));
    assert_eq!(cog.record().facts.unwrap_or_default().model, None, "cleared");
}

#[test]
fn a_report_from_another_agent_is_refused_whole() {
    let mut cog = Cog::running();
    let answered = cog.hook("--agent widget --model Sonnet --waiting gate");
    assert_ne!(answered, "hook 0");
    let facts = cog.record().facts.unwrap_or_default();
    assert_eq!((facts.model, facts.waiting), (None, None), "none of it is taken");
    cog.taken(&format!("--agent {ID} --model Sonnet"));
    assert_eq!(cog.record().facts.unwrap_or_default().model.as_deref(), Some("Sonnet"));
}

/// A manifest being written that extends a harness is laid over the base the pane's machine has
/// in use, not over whatever this CLI's machine has, and says so; and whether its names find the
/// program is asked of the foreground alone, while the pane still publishes the agent it ran as.
#[test]
fn a_draft_is_judged_against_the_pane_s_machine_and_found_by_the_foreground_alone() {
    let mut cog = Cog::running();
    until("p1 to run as cog", || cog.record().harness.as_deref() == Some(ID), ());
    // The CLI's own machine has a base of the same id with no resume, which the draft's
    // resume_keeps cannot be laid over: the pane's machine's base is the one it is judged and
    // found by.
    let elsewhere = cog.home.join("elsewhere/.muster");
    let own_base = elsewhere.join(format!("harnesses/{BASE}/manifest.toml"));
    std::fs::create_dir_all(own_base.parent().unwrap()).unwrap();
    let own = format!(
        "id = \"{BASE}\"\nversion = \"1\"\n\n[[rules]]\nid = \"never\"\nstate = \"working\"\n\
         contains = [\"never on screen\"]\n"
    );
    muster_detect::Manifest::parse(&own).expect("the CLI's own base loads, so it could conflict");
    std::fs::write(&own_base, own).unwrap();
    let draft = cog.home.join("widget.toml");
    std::fs::write(
        &draft,
        format!(
            "id = \"widget\"\nextends = \"{BASE}\"\nmin_engine_version = 23\n\
             aliases = [\"{ID}\"]\n\n[session]\nresume_keeps = [\"--model\"]\n"
        ),
    )
    .unwrap();
    let draft = draft.display().to_string();
    let detect = ["pane", "detect", "--pane", "p1", "--manifest", draft.as_str()];

    let explained = ok(&cog.muster_in(&elsewhere, &[&detect[..], &["--json"]].concat()));
    let explained: Value = serde_json::from_str(&explained).unwrap();
    assert_eq!(explained["identifies"], true, "{explained}");
    assert_eq!(explained["published"]["agent"], ID, "{explained}");
    assert_eq!(explained["base"]["id"], BASE, "{explained}");
    assert_eq!(explained["base"]["machine"], "pane", "{explained}");
    let source = explained["base"]["source"].as_str().unwrap();
    assert!(source.contains(BASE), "the pane's machine's own base: {source}");
    let text = ok(&cog.muster_in(&elsewhere, &detect));
    assert!(text.contains(&format!("extends    {BASE}, as the pane's machine has it")), "{text}");

    std::fs::write(&draft, "id = \"widget\"\nextends = \"nowhere\"\nmin_engine_version = 23\n")
        .unwrap();
    let refused = cog.muster_in(&elsewhere, &detect);
    assert_ne!(refused.status.code(), Some(0));
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("the pane's machine has no manifest for nowhere"), "{said}");
}
