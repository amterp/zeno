//! What a pane's programs are told about the terminal they run in (MIP-3 section 3).

use crate::support::*;

#[test]
fn ssh_browser_survives_pane_lifecycle_and_respects_the_remote_login_environment() {
    use zeno_daemon_client::environment::{BROWSER, BROWSER_VALUE, for_far_daemon};

    for browser in [None, Some("remote-browser")] {
        let env =
            browser.into_iter().map(|value| (BROWSER.to_string(), value.to_string())).collect();
        let launch = for_far_daemon(&env);
        let launch: Vec<_> =
            launch.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        let mut daemon = daemon_with(&launch);
        let mut control = daemon.connect();
        let expected = browser.unwrap_or(BROWSER_VALUE);
        let check = |daemon: &Daemon, pane: &str, stage: &str| {
            let out = daemon.root().join(stage);
            daemon.type_into(pane, &format!(r#"printf '%s\n' "$BROWSER" > "{}""#, out.display()));
            let browser = until_some(stage, || {
                std::fs::read_to_string(&out).ok().filter(|text| text.ends_with('\n'))
            });
            assert_eq!(browser.trim_end(), expected, "{stage}");
        };

        let mut window = create("window", in_new_tab("t1"));
        window.env.insert(BROWSER.to_string(), BROWSER_VALUE.to_string());
        make(&mut control, window);
        check(&daemon, "window", "window-create");

        make(&mut control, create("direct", in_new_tab("t2")));
        check(&daemon, "direct", "windowless-create");
        crate::reopen::close(&mut control, "direct");
        let reopened = crate::reopen::reopened(&mut control, "direct", "t3");
        check(&daemon, &reopened.pane, "reopen");

        let replaced = daemon.replace(None);
        assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
        let mut control = daemon.connect();
        make(&mut control, create("successor", in_new_tab("t4")));
        check(&daemon, "successor", "after-handoff");
        crate::persistence::stop(&mut daemon, &mut control);
        let mut control = daemon.restart_restoring();
        crate::persistence::until_restored(&mut control, 3);
        check(&daemon, &reopened.pane, "restore");
    }
}

#[test]
fn a_pane_runs_as_xterm_ghostty_from_the_daemons_own_terminfo() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = daemon.root().join("infocmp");
    let mut asked = create("p1", in_new_tab("t1"));
    asked.command = Some(format!(
        "{{ infocmp -x; echo \"$TERM_PROGRAM $TERM_PROGRAM_VERSION\"; echo end; }} > {} 2>&1",
        out.display()
    ));
    make(&mut control, asked);
    let written = until_some("the pane to describe its terminal", || {
        std::fs::read_to_string(&out).ok().filter(|text| text.ends_with("end\n"))
    });

    // The first line says which file the entry came from: the daemon's, and not a system copy
    // that happens to exist on this machine.
    let data = std::path::Path::new(daemon_data()).canonicalize().unwrap();
    let source = written.lines().next().unwrap_or_default();
    assert!(
        source.contains(&data.join("terminfo").display().to_string()),
        "infocmp read {source:?}\n{written}"
    );
    assert!(written.contains("\nxterm-ghostty|ghostty|Ghostty,\n"), "{written}");
    assert!(written.contains("\nghostty "), "TERM_PROGRAM: {written}");
}

/// Each pane's shell integration is told what the app's cursor setting was when the pane started.
#[test]
fn the_prompt_cursor_follows_the_cursor_the_app_sent() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let features = |control: &mut Control, pane: &str, tab: &str| {
        let out = daemon.root().join(pane);
        let mut asked = create(pane, in_new_tab(tab));
        asked.command = Some(format!("echo \"$GHOSTTY_SHELL_FEATURES\" > {}", out.display()));
        make(control, asked);
        until_some("the pane to write its features", || {
            std::fs::read_to_string(&out).ok().filter(|text| text.ends_with('\n'))
        })
    };
    assert_eq!(
        features(&mut control, "p1", "t1"),
        "cursor:blink,path,ssh-env,ssh-terminfo,title\n"
    );

    let steady =
        proto::Cursor { style: proto::CursorStyle::Unspecified.into(), blink: Some(false) };
    let set = proto::SetCursor { cursor: Some(steady) };
    expect(
        &mut control,
        session(proto::session_request::Request::SetCursor(set)),
        proto::Outcome::Done,
    );
    assert_eq!(
        features(&mut control, "p2", "t2"),
        "cursor:steady,path,ssh-env,ssh-terminfo,title\n"
    );

    let bar = proto::Cursor { style: proto::CursorStyle::Bar.into(), blink: None };
    let set = proto::SetCursor { cursor: Some(bar) };
    expect(
        &mut control,
        session(proto::session_request::Request::SetCursor(set)),
        proto::Outcome::Done,
    );
    assert_eq!(features(&mut control, "p3", "t3"), "path,ssh-env,ssh-terminfo,title\n");
}

#[test]
fn a_daemon_without_its_data_directory_refuses_to_start() {
    let scratch = std::env::temp_dir().join(format!("zeno-no-data-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_zeno-daemon"))
        .arg("--socket")
        .arg(scratch.join("daemon.sock"))
        .arg("--data")
        .arg(&scratch)
        .env_clear()
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "it started: {stderr}");
    assert!(stderr.contains(&format!("{} is not a complete", scratch.display())), "{stderr}");
    assert!(!scratch.join("daemon.sock").exists(), "it claimed the socket anyway");
    // The refusal is in the daemon's own log beside the socket, so the directory is not empty.
    std::fs::remove_dir_all(&scratch).unwrap();
}

/// Where `name` is on this machine's PATH, leaving out Apple's /bin/bash, which Ghostty does not
/// integrate with.
fn installed(name: &str) -> Option<String> {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|dir| format!("{dir}/{name}"))
        .filter(|path| !(cfg!(target_os = "macos") && path == "/bin/bash"))
        .find(|path| std::path::Path::new(path).is_file())
}

/// Starts `shell` in a pane, running `command` first if given, and waits for a prompt that
/// carries OSC 133's prompt-start mark, which only Ghostty's integration puts there.
fn prompts_are_marked(name: &str, required: bool, command: Option<&str>) {
    let Some(shell) = installed(name) else {
        assert!(!required, "{name} is not installed, and this machine is expected to have it");
        eprintln!("skipped: {name} is not installed here; ./dev --linux runs this with it");
        return;
    };
    shell_prompts_are_marked(&daemon(), &shell, command);
}

/// [`prompts_are_marked`] for the shell at `shell`, on `daemon`.
fn shell_prompts_are_marked(daemon: &Daemon, shell: &str, command: Option<&str>) {
    let shell = shell.to_string();
    // zsh with no startup file of its own offers to write one instead of prompting.
    std::fs::write(daemon.root().join("home/.zshrc"), "").unwrap();
    let mut control = daemon.connect();
    let set = proto::SetShell {
        shell: Some(proto::Shell {
            command: Some(shell.clone()),
            mode: proto::ShellMode::Login.into(),
            ..proto::Shell::default()
        }),
    };
    expect(
        &mut control,
        session(proto::session_request::Request::SetShell(set)),
        proto::Outcome::Done,
    );
    make(
        &mut control,
        proto::pane_request::Create {
            grid: Some(proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
            command: command.map(str::to_string),
            ..create("p1", in_new_tab("t1"))
        },
    );

    // The first prompt may be drawn before the stream attaches, and a replay carries the screen
    // rather than the marks, so the test asks for fresh prompts until one arrives as output.
    let mut stream = attached(daemon, "p1", false);
    let mut input = zeno_harness::Input::connect(daemon.socket_path());
    let enter = || {
        proto::input_event::Input::Send(proto::input_event::Send {
            text: String::new(),
            enter: true,
            ..Default::default()
        })
    };
    let mut output = Vec::new();
    let deadline = std::time::Instant::now() + zeno_harness::PATIENCE;
    let mut next_enter = std::time::Instant::now();
    while !output.windows(7).any(|window| window == b"\x1b]133;A") {
        let now = std::time::Instant::now();
        assert!(
            now < deadline,
            "{shell} drew no marked prompt; its output was {:?}",
            String::from_utf8_lossy(&output)
        );
        if now >= next_enter {
            input.send("p1", enter());
            next_enter = now + std::time::Duration::from_millis(500);
        }
        if let Some(Some(proto::stream_message::Message::Output(bytes))) =
            stream.next_within(std::time::Duration::from_millis(100))
        {
            stream.credit(bytes.len() as u64);
            output.extend_from_slice(&bytes);
        }
    }
}

#[test]
fn a_zsh_pane_marks_its_prompts() {
    prompts_are_marked("zsh", true, None);
}

#[test]
fn a_bash_pane_marks_its_prompts() {
    prompts_are_marked("bash", cfg!(target_os = "linux"), None);
}

#[test]
fn a_fish_pane_marks_its_prompts() {
    prompts_are_marked("fish", cfg!(target_os = "linux"), None);
}

/// The shell that ran the command hands the integration to the shell it becomes.
#[test]
fn the_shell_a_command_leaves_behind_marks_its_prompts() {
    for (name, required) in
        [("zsh", true), ("bash", cfg!(target_os = "linux")), ("fish", cfg!(target_os = "linux"))]
    {
        prompts_are_marked(name, required, Some("echo ran"));
    }
}

/// The exec line runs after the command, in whatever the command left behind.
#[test]
fn a_command_that_empties_path_still_leaves_a_marked_prompt() {
    for (name, required) in
        [("zsh", true), ("bash", cfg!(target_os = "linux")), ("fish", cfg!(target_os = "linux"))]
    {
        prompts_are_marked(name, required, Some("PATH=/nonexistent"));
    }
}

/// `env` would read a path containing `=` as a variable to set.
#[test]
fn a_shell_whose_path_has_an_equals_sign_runs_a_command_and_becomes_itself() {
    let zsh = installed("zsh").expect("zsh is expected on every machine this suite runs on");
    let daemon = daemon();
    let dir = daemon.root().join("a=b");
    std::fs::create_dir(&dir).unwrap();
    let linked = dir.join("zsh");
    std::os::unix::fs::symlink(zsh, &linked).unwrap();
    shell_prompts_are_marked(&daemon, &linked.display().to_string(), Some("echo ran"));
}

/// Starts `shell` with its integration and types `line` until the pane shows `wanted`: the
/// integration defines its functions only once the shell has drawn a prompt.
fn shell_says(shell: &str, sudo: Option<bool>, line: &str, wanted: &str) -> (Daemon, String) {
    let daemon = daemon();
    let text = shell_says_on(&daemon, shell, sudo, line, wanted);
    (daemon, text)
}

/// [`shell_says`] on `daemon`, whose home a test has already prepared.
fn shell_says_on(
    daemon: &Daemon,
    shell: &str,
    sudo: Option<bool>,
    line: &str,
    wanted: &str,
) -> String {
    std::fs::write(daemon.root().join("home/.zshrc"), "").unwrap();
    let mut control = daemon.connect();
    let set = proto::SetShell {
        shell: Some(proto::Shell {
            command: Some(shell.to_string()),
            mode: proto::ShellMode::Login.into(),
            sudo,
            ..proto::Shell::default()
        }),
    };
    expect(
        &mut control,
        session(proto::session_request::Request::SetShell(set)),
        proto::Outcome::Done,
    );
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut input = zeno_harness::Input::connect(daemon.socket_path());
    until_some(&format!("{shell} to say {wanted:?}"), || {
        let send =
            proto::input_event::Send { text: line.to_string(), enter: true, ..Default::default() };
        input.send("p1", proto::input_event::Input::Send(send));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let text = read_text(&mut control, "p1", 0, 0).text;
        text.contains(wanted).then_some(text)
    })
}

/// Ghostty's `ssh-*` features wrap ssh to give the host the entry (`tests/daemon/ssh_terminfo.rs`), and
/// are on unless the settings turn them off. Its `sudo` feature, which wraps sudo to keep
/// `$TERMINFO`, is off unless turned on: preserving `TERMINFO` needs a sudoers rule that allows
/// SETENV, and sudo refuses outright under one that does not. So by default sudo is the
/// system's, and nothing sets `$TERMINFO`.
#[test]
fn by_default_ssh_is_wrapped_and_sudo_is_left_alone() {
    for shell in ["zsh", "bash"] {
        let Some(path) = installed(shell) else {
            eprintln!("skipped: {shell} with integration is not installed here");
            continue;
        };
        let line = "type sudo ssh; echo \"terminfo=[$TERMINFO]\"";
        let (_daemon, text) = shell_says(&path, None, line, "\nterminfo=[]");
        assert!(!text.contains("sudo is a shell function"), "{shell}: sudo is wrapped: {text}");
        assert!(!text.contains("sudo is a function"), "{shell}: sudo is wrapped: {text}");
        assert!(text.contains("ssh is a"), "{shell}: ssh is not wrapped: {text}");
    }
}

/// With `sudo` on, sudo is wrapped and `$TERMINFO` is the pane's `~/.terminfo`, where the daemon
/// has put the entry: what root reads through the wrapper, and where tic writes, rather than the
/// daemon's data directory, which can be a signed bundle.
#[test]
fn with_sudo_on_sudo_carries_the_home_terminfo_that_holds_the_entry() {
    for shell in ["zsh", "bash"] {
        let Some(path) = installed(shell) else {
            eprintln!("skipped: {shell} with integration is not installed here");
            continue;
        };
        let line = "type sudo; echo \"terminfo=[$TERMINFO]\"";
        let (daemon, text) = shell_says(&path, Some(true), line, "/.terminfo]");
        assert!(text.contains("sudo is a"), "{shell}: sudo is not wrapped: {text}");
        let home = daemon.root().join("home/.terminfo");
        assert!(text.contains(&format!("terminfo=[{}]", home.display())), "{shell}: {text}");
        let entries = [home.join("78/xterm-ghostty"), home.join("x/xterm-ghostty")];
        assert!(entries.iter().any(|entry| entry.exists()), "{shell}: no entry in {home:?}");
    }
}

/// A home whose login profiles set PATH outright, as Debian's /etc/profile does for every login
/// shell, with a `zeno` in its `~/.zeno/bin` that says it was reached. Nothing else on the
/// PATH they set can answer to `zeno`.
fn home_that_resets_path(daemon: &Daemon) -> &'static str {
    let home = daemon.root().join("home");
    for profile in [".profile", ".zprofile"] {
        std::fs::write(home.join(profile), "PATH=/usr/bin:/bin\nexport PATH\n").unwrap();
    }
    let fish = home.join(".config/fish");
    std::fs::create_dir_all(&fish).unwrap();
    std::fs::write(fish.join("config.fish"), "set -gx PATH /usr/bin /bin\n").unwrap();
    let commands = home.join(".zeno/bin");
    std::fs::create_dir_all(&commands).unwrap();
    zeno_harness::write_script(&commands.join("zeno"), "echo \"zeno-reached-$1\"\n");
    "zeno-reached-"
}

/// A shell's login profile runs after the daemon hands it a PATH, and can drop anything the daemon
/// put there. Ghostty's integration adds the daemon's commands back once the profile has run.
#[test]
fn a_shell_whose_profile_resets_path_still_finds_zeno() {
    for shell in ["zsh", "bash", "fish"] {
        let Some(path) = installed(shell) else {
            eprintln!("skipped: {shell} with integration is not installed here");
            continue;
        };
        let daemon = daemon();
        let reached = home_that_resets_path(&daemon);
        let text = shell_says_on(&daemon, &path, None, "zeno typed", &format!("{reached}typed"));
        assert!(!text.contains("not found"), "{shell}: {text}");
    }
}

/// A command runs in a shell with no integration, after the same profile, and finds `zeno` too:
/// an agent a pane was made to run is the one most likely to call it.
#[test]
fn a_command_after_a_profile_that_resets_path_still_finds_zeno() {
    let daemon = daemon();
    let reached = home_that_resets_path(&daemon);
    let said = daemon.root().join("said");
    let mut control = daemon.connect();
    let mut asked = create("p1", in_new_tab("t1"));
    asked.command = Some(format!("zeno run > {}", said.display()));
    make(&mut control, asked);
    assert_eq!(written(&said), format!("{reached}run\n"));
}

/// A live tier can be given a copy of a harness to check, in a directory of its own. A person's
/// profile puts the directory of the copy they use first, and the tier must not run that one.
#[test]
fn a_pane_given_a_directory_of_programs_runs_the_one_there_whatever_the_profile_does() {
    let scratch = std::env::temp_dir().join(format!("zeno-own-programs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let program = |directory: &str| {
        let directory = scratch.join(directory);
        std::fs::create_dir_all(&directory).unwrap();
        zeno_harness::write_local_script(&directory.join("some-harness"), "");
        directory.display().to_string()
    };
    let (own, persons) = (program("own"), program("persons"));
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".profile"), format!("PATH={persons}:$PATH\n")).unwrap();

    let home = home.display().to_string();
    let mut daemon = daemon_running_programs_in(Some(&own), &[("HOME", &home)]);
    let found = |daemon: &Daemon, pane: &str| {
        let mut control = daemon.connect();
        let command = Some("echo \"runs $(command -v some-harness)\"".to_string());
        let grid = Some(proto::Grid { cols: 200, rows: 24, width_px: 2000, height_px: 480 });
        let made = proto::pane_request::Create {
            command,
            grid,
            ..create(pane, in_new_tab(&format!("t-{pane}")))
        };
        make(&mut control, made);
        until_text(&mut control, pane, &format!("runs {own}/some-harness"));
    };
    found(&daemon, "p1");
    let mut control = daemon.connect();
    crate::persistence::stop(&mut daemon, &mut control);
    daemon.restart();
    found(&daemon, "p2");
    std::fs::remove_dir_all(&scratch).unwrap();
}
