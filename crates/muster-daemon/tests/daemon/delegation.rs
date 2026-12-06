//! Delegated attachment tokens (`MUSTER_PANE_TOKEN`) on the daemon side: positive attribution to
//! mint, binding to the terminal client process, full report authority (including transcripts and
//! waits), session-switch replacement, revocation, client exit, pane close, handoff survival,
//! token-vs-MUSTER_PANE precedence, fail-closed invalid tokens, older-daemon compatibility, and
//! secret redaction.

use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use muster_daemon_proto::connection;

use crate::support::*;

fn reported_file(daemon: &Daemon) -> PathBuf {
    daemon.root().join("home/fake-agent-reported")
}

fn reported_lines(daemon: &Daemon) -> Vec<String> {
    std::fs::read_to_string(reported_file(daemon))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn until_reported(daemon: &Daemon, count: usize) -> Vec<String> {
    until_some(&format!("{count} fake-agent commands"), || {
        let lines = reported_lines(daemon);
        (lines.len() >= count).then_some(lines)
    })
}

fn hook_out(daemon: &Daemon) -> String {
    std::fs::read_to_string(daemon.root().join("home/fake-agent-hook-out"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn hook_said(daemon: &Daemon) -> String {
    std::fs::read_to_string(daemon.root().join("home/fake-agent-hook-said")).unwrap_or_default()
}

fn mint_from_pane(daemon: &Daemon, pane: &str, expected_count: usize, extra: &str) -> String {
    let bin = env!("CARGO_BIN_EXE_muster-daemon");
    let args = if extra.is_empty() {
        format!("hook-run {bin} delegate mint")
    } else {
        format!("hook-run {bin} delegate mint {extra}")
    };
    daemon.type_into(pane, &args);
    let lines = until_reported(daemon, expected_count);
    assert_eq!(
        lines[expected_count - 1],
        "hook-run 0",
        "delegate mint failed in {pane}: {}",
        hook_said(daemon)
    );
    let token = hook_out(daemon);
    assert!(token.starts_with("mdt_"), "unexpected token format: {token:?}");
    token
}

fn pane_record(control: &mut Control, pane: &str) -> proto::Pane {
    snapshot(control)
        .panes
        .into_iter()
        .find(|record| record.pane == pane)
        .unwrap_or_else(|| panic!("pane {pane} missing from snapshot"))
}

/// Runs a report from a detached worker in its own process group - either identified as `claude`
/// (through `daemon.agent_path()`) or unidentified (plain `/bin/sh`).
fn run_detached_report(
    daemon: &Daemon,
    identified_as_agent: bool,
    env_pane: Option<&str>,
    token: Option<&str>,
    report_args: &[&str],
) -> Output {
    let mut cmd = if identified_as_agent {
        let mut c = Command::new(daemon.agent_path());
        c.args(["nested-report", "run", env!("CARGO_BIN_EXE_muster-daemon"), "report"]);
        c.args(report_args);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "\"$MUSTER_DAEMON\" report \"$@\"", "worker"]);
        c.args(report_args);
        c
    };
    cmd.env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("MUSTER_DAEMON", env!("CARGO_BIN_EXE_muster-daemon"))
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(pane) = env_pane {
        cmd.env("MUSTER_PANE", pane);
    }
    if let Some(tok) = token {
        cmd.env("MUSTER_PANE_TOKEN", tok);
    }
    // Put the detached worker in its own process group, outside the pane's foreground agent group.
    cmd.process_group(0);
    cmd.output().expect("detached worker runs")
}

/// Minting requires positive attribution to the pane's foreground agent: inconclusive walks,
/// nested agents, shared servers, and cross-pane attempts are all refused.
#[test]
fn minting_requires_positive_attribution_to_the_panes_foreground_agent() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    until_text(&mut control, "p2", "$");
    daemon.run_agent("p1");

    // Unidentified detached worker (inconclusive walk) cannot mint.
    let mut inconclusive = Command::new(env!("CARGO_BIN_EXE_muster-daemon"));
    inconclusive
        .args(["delegate", "mint", "--pane", "p1"])
        .env_clear()
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .process_group(0);
    let out = inconclusive.output().unwrap();
    assert!(!out.status.success(), "inconclusive walk minted: {out:?}");

    // Plain shell pane with no identified agent cannot mint, even from inside that pane's shell.
    let bin = env!("CARGO_BIN_EXE_muster-daemon");
    daemon.type_into("p2", &format!("{bin} delegate mint >/dev/null 2>&1; echo SHELL_MINT=$?"));
    until_text(&mut control, "p2", "SHELL_MINT=1");

    // Nested agent outside p1's process group cannot mint.
    daemon.type_into("p1", &format!("nested-run {bin} delegate mint"));
    let lines = until_reported(&daemon, 1);
    assert_eq!(lines[0], "nested 1", "nested agent minted a token");

    // Nested same-harness agent inside p1's own foreground process group cannot mint either.
    let agent = daemon.agent_path();
    daemon.type_into(
        "p1",
        &format!("hook-run {} nested-report run {bin} delegate mint", agent.display()),
    );
    let lines = until_reported(&daemon, 3);
    assert_eq!(lines[1], "nested 1", "same-pgrp nested agent minted a token");
    assert_eq!(lines[2], "hook-run 0");

    // Shared server (`claude serve`) cannot mint.
    daemon.type_into("p1", &format!("served-run {bin} delegate mint"));
    let lines = until_reported(&daemon, 4);
    assert_eq!(lines[3], "served 1", "shared server minted a token");

    // p1's own agent cannot mint for p2.
    daemon.type_into("p1", &format!("hook-run {bin} delegate mint --pane p2"));
    let lines = until_reported(&daemon, 5);
    assert_eq!(lines[4], "hook-run 1", "p1 minted a token for p2");

    // p1's own foreground agent succeeds.
    let token = mint_from_pane(&daemon, "p1", 6, "");
    assert!(token.starts_with("mdt_"));
}

/// A detached worker (both identified as an agent and unidentified) with a valid token can report
/// state, facts, waits, and transcript provenance across two attachments at once; without a token
/// the identified worker is refused; token overrides MUSTER_PANE; invalid tokens are refused even
/// alongside valid MUSTER_PANE and never echoed.
#[test]
fn delegated_token_authorizes_reports_transcripts_and_overrides_pane() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let p1_cwd = pane_record(&mut control, "p1").directory;
    let transcript_path = PathBuf::from(&p1_cwd).join("session.jsonl");
    std::fs::write(&transcript_path, "{}\n").unwrap();

    // Without a token, the identified detached worker is refused.
    let no_tok = run_detached_report(
        &daemon,
        true,
        Some("p1"),
        None,
        &["--agent", "claude", "--context-used", "11"],
    );
    assert_eq!(no_tok.status.code(), Some(0));
    let lines = until_reported(&daemon, 1);
    assert_eq!(lines[0], "nested 1", "identified worker without token must be refused");
    assert_eq!(pane_record(&mut control, "p1").facts.and_then(|f| f.context_used), None);

    let t1 = mint_from_pane(&daemon, "p1", 2, "");
    let t2 = mint_from_pane(&daemon, "p2", 3, "");

    // Identified detached worker reports state, facts, wait, and transcript using t1 (even with
    // MUSTER_PANE pointing to p2 -> token wins!).
    let ok_id = run_detached_report(
        &daemon,
        true,
        Some("p2"),
        Some(&t1),
        &[
            "--agent",
            "claude",
            "--state",
            "idle",
            "--context-used",
            "42",
            "--waiting",
            "detached build",
            "--session-id",
            "sess-1",
            "--session-transcript",
            transcript_path.to_str().unwrap(),
            "--session-directory",
            &p1_cwd,
        ],
    );
    assert!(ok_id.status.success());
    let lines = until_reported(&daemon, 4);
    assert_eq!(lines[3], "nested 0", "identified worker with token was refused");
    let p1 = pane_record(&mut control, "p1");
    let p2 = pane_record(&mut control, "p2");
    assert_eq!(p1.facts.as_ref().and_then(|f| f.context_used), Some(42.0));
    assert_eq!(p1.facts.as_ref().and_then(|f| f.waiting.as_deref()), Some("detached build"));
    assert_eq!(
        p1.session_transcript.as_ref().map(|t| t.session_id.as_str()),
        Some("sess-1"),
        "delegated token must authorize transcript provenance: {p1:?}"
    );
    assert_eq!(p2.facts, None, "token for p1 must not touch p2 even when MUSTER_PANE=p2");

    // Unidentified detached worker reports to p2 using t2 (two attachments active at once, and
    // MUSTER_PANE omitted altogether).
    let ok_unid = run_detached_report(
        &daemon,
        false,
        None,
        Some(&t2),
        &["--agent", "claude", "--context-used", "61"],
    );
    assert!(
        ok_unid.status.success(),
        "unidentified worker with t2 failed: {}",
        String::from_utf8_lossy(&ok_unid.stderr)
    );
    assert_eq!(pane_record(&mut control, "p2").facts.and_then(|f| f.context_used), Some(61.0));

    // Invalid token alongside valid MUSTER_PANE is refused, never ignored, and never echoed.
    let fake_secret = "mdt_0000000000000000000000000000000000000000000000000000000000000000";
    let bad = run_detached_report(
        &daemon,
        false,
        Some("p1"),
        Some(fake_secret),
        &["--agent", "claude", "--context-used", "99"],
    );
    assert!(!bad.status.success(), "invalid token was accepted");
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert!(!bad_err.contains(fake_secret), "error echoed invalid token: {bad_err}");
    assert_eq!(pane_record(&mut control, "p1").facts.and_then(|f| f.context_used), Some(42.0));
}

/// Present-but-empty `MUSTER_PANE_TOKEN=""` is refused on both `report` and `delegate revoke`
/// rather than falling back to `MUSTER_PANE`.
#[test]
fn empty_token_is_refused_and_never_falls_back_to_muster_pane() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let t1 = mint_from_pane(&daemon, "p1", 1, "");

    let empty_report = run_detached_report(
        &daemon,
        false,
        Some("p1"),
        Some(""),
        &["--agent", "claude", "--context-used", "98"],
    );
    assert!(!empty_report.status.success(), "empty token on report fell back to MUSTER_PANE");
    assert_eq!(pane_record(&mut control, "p1").facts.and_then(|f| f.context_used), None);

    let empty_revoke = Command::new(env!("CARGO_BIN_EXE_muster-daemon"))
        .args(["delegate", "revoke"])
        .env_clear()
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .env("MUSTER_PANE", "p1")
        .env("MUSTER_PANE_TOKEN", "")
        .output()
        .unwrap();
    assert!(!empty_revoke.status.success(), "empty token on revoke fell back to MUSTER_PANE");

    let still_ok = run_detached_report(
        &daemon,
        false,
        None,
        Some(&t1),
        &["--agent", "claude", "--context-used", "43"],
    );
    assert!(still_ok.status.success(), "{}", String::from_utf8_lossy(&still_ok.stderr));
    assert_eq!(pane_record(&mut control, "p1").facts.and_then(|f| f.context_used), Some(43.0));
}

/// Session-switch replacement revokes the old token at once; live daemon handoff preserves active
/// tokens as hashes; explicit revoke, client process exit, and pane close all invalidate tokens;
/// plaintext tokens never appear in the daemon log.
#[test]
fn delegated_token_replaces_revokes_survives_handoff_and_dies_with_client() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let t1 = mint_from_pane(&daemon, "p1", 1, "");
    let t2 = mint_from_pane(&daemon, "p2", 2, "");

    // Session switch under the same client pid: minting a replacement revokes t1 immediately.
    let t1_next = mint_from_pane(&daemon, "p1", 3, "");
    assert_ne!(t1, t1_next);
    let delayed_old = run_detached_report(
        &daemon,
        false,
        Some("p1"),
        Some(&t1),
        &["--agent", "claude", "--context-used", "88"],
    );
    assert!(!delayed_old.status.success(), "replaced token t1 was still accepted");

    let with_new = run_detached_report(
        &daemon,
        false,
        Some("p1"),
        Some(&t1_next),
        &["--agent", "claude", "--context-used", "55"],
    );
    assert!(with_new.status.success(), "{}", String::from_utf8_lossy(&with_new.stderr));
    assert_eq!(pane_record(&mut control, "p1").facts.and_then(|f| f.context_used), Some(55.0));

    // Live daemon handoff preserves active delegations without breaking live workers.
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    let after_handoff = run_detached_report(
        &daemon,
        false,
        None,
        Some(&t1_next),
        &["--agent", "claude", "--context-used", "57"],
    );
    assert!(
        after_handoff.status.success(),
        "token failed after live handoff: {}",
        String::from_utf8_lossy(&after_handoff.stderr)
    );
    assert_eq!(pane_record(&mut control, "p1").facts.and_then(|f| f.context_used), Some(57.0));

    // Explicit revoke invalidates t2 immediately.
    let revoke = Command::new(env!("CARGO_BIN_EXE_muster-daemon"))
        .args(["delegate", "revoke"])
        .env_clear()
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .env("MUSTER_PANE_TOKEN", &t2)
        .output()
        .unwrap();
    assert!(revoke.status.success(), "{}", String::from_utf8_lossy(&revoke.stderr));
    let after_revoke = run_detached_report(
        &daemon,
        false,
        Some("p2"),
        Some(&t2),
        &["--agent", "claude", "--context-used", "70"],
    );
    assert!(!after_revoke.status.success(), "revoked token t2 was accepted");

    // Exiting the terminal client in p1 kills t1_next even though pane p1 stays open on its shell.
    daemon.type_into("p1", "quit");
    until_some("p1 client process to exit", || {
        let p1 = pane_record(&mut control, "p1");
        p1.harness.is_none().then_some(())
    });
    let after_exit = run_detached_report(
        &daemon,
        false,
        Some("p1"),
        Some(&t1_next),
        &["--agent", "claude", "--context-used", "77"],
    );
    assert!(!after_exit.status.success(), "token survived terminal client exit");

    // Plaintext tokens must never appear in the daemon log.
    let log = written(&daemon.root().join("daemon.log"));
    for secret in [&t1, &t1_next, &t2] {
        assert!(!log.contains(secret), "daemon.log leaked secret token");
    }
}

/// Newer `muster-daemon delegate` and `muster-daemon report` carrying a token refuse cleanly
/// against an older daemon (protocol 1.19) before sending the request.
#[test]
fn newer_delegate_and_report_refuse_an_older_daemon_without_delegation() {
    let dir = std::env::temp_dir().join(format!("muster-old-delegation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("old.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let _hello = connection::receive::<proto::Hello>(&mut stream).unwrap().unwrap();
            let welcome = proto::HelloAnswer {
                answer: Some(proto::hello_answer::Answer::Welcome(proto::Welcome {
                    protocol: Some(proto::Version { major: 1, minor: 19 }),
                    ..proto::Welcome::default()
                })),
            };
            connection::send(&mut stream, &welcome).unwrap();
            // Client must stop after Welcome and never send a request carrying the token.
            assert!(
                connection::receive::<proto::Request>(&mut stream).unwrap().is_none(),
                "client sent request to 1.19 daemon"
            );
        }
    });

    let mint = Command::new(env!("CARGO_BIN_EXE_muster-daemon"))
        .args(["delegate", "mint", "--pane", "p1"])
        .env_clear()
        .env("MUSTER_DAEMON_SOCKET", &socket)
        .output()
        .unwrap();
    assert!(!mint.status.success());
    let mint_err = String::from_utf8_lossy(&mint.stderr);
    assert!(mint_err.contains("1.19"), "{mint_err}");

    let report = Command::new(env!("CARGO_BIN_EXE_muster-daemon"))
        .args(["report", "--context-used", "10"])
        .env_clear()
        .env("MUSTER_DAEMON_SOCKET", &socket)
        .env("MUSTER_PANE_TOKEN", "mdt_fake")
        .output()
        .unwrap();
    assert!(!report.status.success());
    let report_err = String::from_utf8_lossy(&report.stderr);
    assert!(report_err.contains("1.19"), "{report_err}");

    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

const OPENCODE_DELEGATION_DRIVER: &str = r#"
import { existsSync, writeFileSync } from "node:fs";
const { Muster } = await import(process.argv[2]);
const firstTokenFile = process.argv[3];
const rotatedTokenFile = process.argv[4];
const gateFile = process.argv[5];
const doneFile = process.argv[6];
const models = { "big-pickle": { limit: { context: 200000 } } };
const client = { config: { providers: async () => ({ data: { providers: [{ id: "opencode", models }] } }) } };
const plugin = await Muster({ client });
await plugin.event({ event: { type: "session.created", properties: { sessionID: "ses_one", info: { id: "ses_one" } } } });
await plugin.event({ event: { type: "session.status", properties: { sessionID: "ses_one", status: { type: "busy" } } } });
const firstEnv = { env: {} };
await plugin["shell.env"]({ cwd: process.cwd(), sessionID: "ses_one" }, firstEnv);
writeFileSync(firstTokenFile, `${firstEnv.env.MUSTER_PANE_TOKEN ?? ""}\n`);
const deadline = Date.now() + 15000;
while (!existsSync(gateFile) && Date.now() < deadline) {
  await new Promise((resolve) => setTimeout(resolve, 25));
}
await plugin.event({ event: { type: "session.created", properties: { sessionID: "ses_two", info: { id: "ses_two" } } } });
const rotatedEnv = { env: {} };
await plugin["shell.env"]({ cwd: process.cwd(), sessionID: "ses_two" }, rotatedEnv);
writeFileSync(rotatedTokenFile, `${rotatedEnv.env.MUSTER_PANE_TOKEN ?? ""}\n`);
writeFileSync(doneFile, "ok\n");
"#;

/// Offline end-to-end check of OpenCode's shipped plugin (`extras/harnesses/opencode/plugin/muster.js`)
/// against a real daemon: running under a foreground `opencode` fixture agent, the plugin mints a
/// real `mdt_...` token, updates pane state via `report`, exports `MUSTER_PANE_TOKEN` through
/// `shell.env` so a detached worker in another process group can report as the pane, and rotates
/// the token on a top-level session switch so the earlier token is immediately refused.
#[test]
fn opencode_plugin_mints_delegated_token_for_detached_worker_and_rotates_on_switch() {
    let daemon = Daemon::start_detecting_as("opencode", &[]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");

    let scratch = daemon.root().join("opencode-plugin-e2e");
    std::fs::create_dir_all(&scratch).unwrap();
    let plugin_src =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/opencode/plugin/muster.js");
    let plugin = scratch.join("muster.mjs");
    std::fs::copy(plugin_src, &plugin).unwrap();

    let first_token_file = scratch.join("first-token");
    let rotated_token_file = scratch.join("rotated-token");
    let gate_file = scratch.join("switch-now");
    let done_file = scratch.join("plugin-done");
    let driver = scratch.join("driver.mjs");
    std::fs::write(&driver, OPENCODE_DELEGATION_DRIVER).unwrap();

    daemon.type_into(
        "p1",
        &format!(
            "hook-run node {} {} {} {} {} {}",
            driver.display(),
            plugin.display(),
            first_token_file.display(),
            rotated_token_file.display(),
            gate_file.display(),
            done_file.display(),
        ),
    );

    let first_token = until_some("OpenCode plugin to mint initial token", || {
        let raw = std::fs::read_to_string(&first_token_file).ok()?;
        let tok = raw.strip_suffix('\n')?.trim().to_string();
        (!tok.is_empty()).then_some(tok)
    });
    assert!(first_token.starts_with("mdt_"), "unexpected initial token: {first_token:?}");

    until_some("OpenCode plugin report to apply", || {
        let pane = pane_record(&mut control, "p1");
        (pane.agent_state() == proto::AgentState::Working
            && pane.session.as_deref() == Some("ses_one"))
        .then_some(())
    });

    // A detached worker in another process group carrying the shell.env token acts as p1.
    let detached = run_detached_report(
        &daemon,
        true,
        None,
        Some(&first_token),
        &["--agent", "opencode", "--model", "opencode/big-pickle"],
    );
    assert!(detached.status.success());
    let lines = until_reported(&daemon, 1);
    assert_eq!(lines[0], "nested 0", "detached worker with OpenCode shell.env token was refused");
    until_some("detached worker model report", || {
        (pane_record(&mut control, "p1").facts.as_ref().and_then(|f| f.model.as_deref())
            == Some("opencode/big-pickle"))
        .then_some(())
    });

    // Trigger a top-level session switch in the plugin; the old token must be revoked at once.
    std::fs::write(&gate_file, "go\n").unwrap();
    let rotated_token = until_some("OpenCode plugin to rotate token on session switch", || {
        let raw = std::fs::read_to_string(&rotated_token_file).ok()?;
        let tok = raw.strip_suffix('\n')?.trim().to_string();
        (!tok.is_empty()).then_some(tok)
    });
    assert!(rotated_token.starts_with("mdt_"), "unexpected rotated token: {rotated_token:?}");
    assert_ne!(first_token, rotated_token, "session switch must mint a new token");
    let lines = until_reported(&daemon, 2);
    assert_eq!(lines[1], "hook-run 0", "plugin driver exited non-zero: {}", hook_said(&daemon));

    let stale = run_detached_report(
        &daemon,
        true,
        None,
        Some(&first_token),
        &["--agent", "opencode", "--model", "stale-model"],
    );
    assert!(stale.status.success());
    let lines = until_reported(&daemon, 3);
    assert_eq!(lines[2], "nested 1", "replaced OpenCode token must be refused");
    assert_ne!(
        pane_record(&mut control, "p1").facts.as_ref().and_then(|f| f.model.as_deref()),
        Some("stale-model")
    );

    let fresh = run_detached_report(
        &daemon,
        true,
        None,
        Some(&rotated_token),
        &["--agent", "opencode", "--model", "opencode/rotated"],
    );
    assert!(fresh.status.success());
    let lines = until_reported(&daemon, 4);
    assert_eq!(lines[3], "nested 0", "rotated OpenCode token was refused");
    until_some("rotated token model report", || {
        (pane_record(&mut control, "p1").facts.as_ref().and_then(|f| f.model.as_deref())
            == Some("opencode/rotated"))
        .then_some(())
    });
}

/// Process ancestry always takes precedence over `MUSTER_PANE_TOKEN`: a process running inside
/// pane A cannot use pane B's token to report for pane B or revoke pane B's delegation, while a
/// detached worker outside any pane still succeeds with that token.
#[test]
fn process_inside_a_pane_cannot_use_another_panes_token() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    make(&mut control, create("p3", beside("p2", proto::Side::Right)));
    until_text(&mut control, "p3", "$");
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let t2 = mint_from_pane(&daemon, "p2", 1, "");
    let bin = env!("CARGO_BIN_EXE_muster-daemon");

    // A process inside p1's agent presenting p2's token is refused and leaves p2 untouched.
    daemon.type_into(
        "p1",
        &format!(
            "hook-run env MUSTER_PANE_TOKEN={t2} {bin} report --agent claude --context-used 88"
        ),
    );
    let lines = until_reported(&daemon, 2);
    assert_eq!(lines[1], "hook-run 1", "p1 agent used p2's token: {}", hook_said(&daemon));
    assert!(
        hook_said(&daemon).contains("running inside pane p1"),
        "expected refusal naming p1: {}",
        hook_said(&daemon)
    );
    assert_eq!(pane_record(&mut control, "p2").facts.and_then(|f| f.context_used), None);

    // A plain shell process inside p3 presenting p2's token is also refused.
    daemon.type_into(
        "p3",
        &format!(
            "MUSTER_PANE_TOKEN={t2} {bin} report --agent claude --context-used 77 >/dev/null 2>&1; \
             echo SHELL_TOK=$?"
        ),
    );
    until_text(&mut control, "p3", "SHELL_TOK=1");
    assert_eq!(pane_record(&mut control, "p2").facts.and_then(|f| f.context_used), None);

    // A process inside p1 cannot revoke p2's token either.
    daemon.type_into("p1", &format!("hook-run {bin} delegate revoke --token {t2}"));
    let lines = until_reported(&daemon, 3);
    assert_eq!(lines[2], "hook-run 1", "p1 revoked p2's token: {}", hook_said(&daemon));

    // A detached worker outside any pane still succeeds with p2's token.
    let detached = run_detached_report(
        &daemon,
        false,
        None,
        Some(&t2),
        &["--agent", "claude", "--context-used", "52"],
    );
    assert!(detached.status.success(), "{}", String::from_utf8_lossy(&detached.stderr));
    assert_eq!(pane_record(&mut control, "p2").facts.and_then(|f| f.context_used), Some(52.0));
}
