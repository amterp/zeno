#!/usr/bin/env python3
"""Drive the real tools/install-bundle against scratch apps, with processes of their own running from them.

`pgrep` answers with those processes alone and `open` is a stand-in, so no test can reach the Mac's own Zeno.
"""

import json
import os
import plistlib
import shlex
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
CLI = "Contents/MacOS/zeno-cli"
APP = "Contents/MacOS/zeno"
DAEMON = "Contents/Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon"
PANES = 3

# Runs until its input closes. A copy of one of macOS's own programs would be killed at launch.
RUNNING_ZENO = r"""
#include <signal.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    char c;
    if (argc > 1 && strcmp(argv[1], "--deaf") == 0) signal(SIGTERM, SIG_IGN);
    while (read(0, &c, 1) > 0) {}
    return 0;
}
"""

# What the pane that runs an installer carries, none of which the opened app may get.
CALLER = {
    "ZENO_PANE": "another-pane", "ZENO_CALLSIGN": "another-agent", "ZENO_SOCKET": "a-gone-window.sock",
    "ZENO_DAEMON_SOCKET": "another-daemon.sock", "CLAUDECODE": "1", "CLAUDE_CODE_SESSION_ID": "another-session",
    "CLAUDE_CODE_MESSAGING_TOKEN": "a-token", "JOB_ID": "a-finished-job", "TERM_PROGRAM": "ghostty",
}


def executable(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/bash\nset -eu\n" + body + "\n")
    path.chmod(0o755)


def make_app(app, version, install="release"):
    """A Zeno that says which version it is, and that its daemon answers once $HOME/panes says how many it holds.

    The daemon is the app's own version unless $HOME/daemon-version says another. When $HOME/serves names
    a home, the daemon is that one's, and is found only by asking about it and naming no other window.
    """
    executable(app / CLI, f"""
if [[ $1 == --version ]]; then
    echo ran >> "$HOME/cli"
    echo "zeno {version}"
elif [[ $1 == daemons ]]; then
    printf '%s\\n' "$SHELL" "${{ZENO_HOME:-}}" > "$HOME/checked-env"
    serves=$(cat "$HOME/serves" 2>/dev/null || true)
    [[ -f $HOME/panes ]] && [[ -z $serves || "$serves " == "${{ZENO_HOME:-}} ${{ZENO_SOCKET:-}}" ]] || {{ echo '{{"daemons":[]}}'; exit; }}
    echo '{{"daemons":[{{"socket":"'"${{ZENO_HOME:-$HOME/.zeno}}"'/daemon/{install}.sock","state":"answering",'
    echo '"version":"'"$(cat "$HOME/daemon-version" 2>/dev/null || echo {version})"'","panes":'"$(cat "$HOME/panes")"'}}]}}'
else
    echo "reminders of {version}"
fi""")
    executable(app / DAEMON, f'echo "zeno-daemon {version} ({install})"')
    with (app / "Contents/Info.plist").open("wb") as plist:
        plistlib.dump({"CFBundleShortVersionString": version}, plist)


def damage(app):
    """What a daemon says when the app's second one does not run: which it is, and that it failed."""
    with (app / DAEMON).open("a") as daemon:
        daemon.write("echo 'zeno-daemon-main is not the daemon this one is to become' >&2\nexit 1\n")


def stand_ins(directory):
    """The commands that would reach outside the scratch directory, and the ones made to fail by $FAIL."""
    executable(directory / "pgrep", 'cat "$HOME/running" 2>/dev/null')
    executable(directory / "lsof", 'cat "$HOME/held" 2>/dev/null')
    executable(directory / "zeno", "exit 1")
    executable(directory / "ditto", """
if [[ ${FAIL:-} == copy && $1 != -x ]]; then
    mkdir -p "$2/Contents"
    echo 'ditto: No space left on device' >&2
    exit 1
fi
exec /usr/bin/ditto "$@" """)
    executable(directory / "mv", """
case "${FAIL:-}:$2" in
    aside:*/backups/*) exit 1 ;;
    into-place:*/Applications/Zeno.app) [[ $1 != */.zeno-install.* ]] || exit 1 ;;
    taken-before:*/backups/*) /bin/mv "$@" && mkdir "$1" && exec touch "$1/somebody-elses" ;;
    taken-during:*/Applications/Zeno.app) mkdir "$2" && touch "$2/somebody-elses" ;;
    pause:*/backups/*)
        touch "$HOME/moving"
        while [[ ! -e $HOME/go-on ]]; do sleep 0.05; done ;;
esac
exec /bin/mv "$@" """)


def redirected(script, app, opener):
    """A copy of an installer that can only touch the scratch app."""
    text = script.read_text().replace("/Applications/Zeno.app", shlex.quote(str(app)))
    return text.replace("/usr/bin/open ", f"{shlex.quote(str(opener))} ")


class Scratch(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="install zeno ")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.app = self.root / "Applications/Zeno.app"
        self.app.parent.mkdir()
        self.backups = self.root / "Library/Application Support/Zeno/backups"
        self.bin = self.root / "bin"
        stand_ins(self.bin)
        executable(self.root / "open", f"""
printf '%s\\n' "$@" > '{self.root}/opened'
env > '{self.root}/opened-env'""")
        self.installer = self.root / "install-bundle"
        self.installer.write_text(redirected(TOOLS / "install-bundle", self.app, self.root / "open"))
        self.installer.chmod(0o755)

    def environment(self, **more):
        return {"HOME": str(self.root), "TMPDIR": str(self.root), "SHELL": "/bin/zsh", "USER": "owner",
                "LOGNAME": "owner-login", "LANG": "en_US.UTF-8", "PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", **CALLER, **more}

    def version_of(self, app):
        with (app / "Contents/Info.plist").open("rb") as plist:
            return plistlib.load(plist)["CFBundleShortVersionString"]

    def start(self, *args):
        """A Zeno running from the installed app."""
        source = self.root / "zeno.c"
        source.write_text(RUNNING_ZENO)
        subprocess.run(["cc", "-o", self.app / APP, source], check=True)
        process = subprocess.Popen([self.app / APP, *args], stdin=subprocess.PIPE)
        # Unreaped, a process that has ended still looks alive to the installer.
        threading.Thread(target=process.wait, daemon=True).start()
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        self.addCleanup(process.stdin.close)
        (self.root / "running").write_text(f"{process.pid}\n")
        return process

    def only_the_app_is_left(self):
        self.assertEqual(list(self.app.parent.iterdir()), [self.app])


class Bundle(Scratch):
    def setUp(self):
        super().setUp()
        self.bundle = self.root / "Built/Zeno.app"
        make_app(self.bundle, "2.0.0")

    def install(self, *args, ok=True, **environment):
        run = subprocess.run([self.installer, "--bundle", self.bundle, *(args or ["--yes"])], cwd=self.root,
                             env=self.environment(**environment), text=True, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
        self.assertEqual(run.returncode == 0, ok, run.stdout)
        self.assertEqual(list(self.root.glob("zeno-swap.*")) == [], ok or "zeno-swap" not in run.stdout, run.stdout)
        return run.stdout

    def was_left_alone(self, process):
        self.assertIsNone(process.poll(), "Zeno was quit")
        self.assertFalse((self.root / "opened").exists())
        self.assertEqual(self.version_of(self.app), "1.9.9")
        self.only_the_app_is_left()

    def test_a_running_zeno_is_replaced_and_opened_and_its_panes_counted(self):
        make_app(self.app, "1.9.9")
        (self.root / "panes").write_text(str(PANES))
        process = self.start()
        output = self.install()
        self.assertEqual(process.wait(5), -signal.SIGTERM)
        self.assertEqual(self.version_of(self.app), "2.0.0")
        self.assertEqual(self.version_of(self.backups / "Zeno-1.9.9.app"), "1.9.9")
        self.assertEqual((self.root / "opened").read_text(), f"{self.app}\n")
        self.assertIn(f"The daemon is 2.0.0 and holds all {PANES} pane(s).", output)
        self.assertIn("reminders of 2.0.0", output)
        self.only_the_app_is_left()

    def test_the_opened_app_gets_a_login_environment_and_nothing_of_the_callers(self):
        make_app(self.app, "1.9.9")
        self.start()
        (self.root / "panes").write_text(str(PANES))
        self.install()
        opened = dict(line.split("=", 1) for line in (self.root / "opened-env").read_text().splitlines())
        self.assertEqual(set(opened) & set(CALLER), set())
        self.assertEqual({key: opened[key] for key in ("HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "PATH", "ZENO_HOME")}, {
            "HOME": str(self.root), "USER": "owner", "LOGNAME": "owner-login", "SHELL": "/bin/zsh", "TMPDIR": str(self.root),
            "LANG": "en_US.UTF-8", "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "ZENO_HOME": f"{self.root}/.zeno"})

    def test_the_new_app_opens_in_the_home_the_old_one_was_using(self):
        make_app(self.app, "1.9.9")
        process = self.start()
        (self.root / "panes").write_text(str(PANES))
        (self.root / "held").write_text(f"p{process.pid}\nn{self.root}/another home/state/command-{process.pid}.sock\n")
        self.install()
        self.assertIn(f"ZENO_HOME={self.root}/another home\n", (self.root / "opened-env").read_text())

    def in_another_home(self, process):
        """Has `process` and its daemon in a home that is not the caller's."""
        home = f"{self.root}/another home"
        (self.root / "panes").write_text(str(PANES))
        (self.root / "held").write_text(f"p{process.pid}\nn{home}/state/command-{process.pid}.sock\n")
        (self.root / "serves").write_text(home)
        return home

    def test_the_handover_is_seen_in_the_home_the_app_reopened_in(self):
        make_app(self.app, "1.9.9")
        self.in_another_home(self.start())
        self.assertIn(f"The daemon is 2.0.0 and holds all {PANES} pane(s).", self.install())

    def test_a_newer_daemon_in_the_home_of_the_app_to_replace_is_seen(self):
        make_app(self.app, "1.9.9")
        process = self.start()
        home = self.in_another_home(process)
        (self.root / "daemon-version").write_text("2.0.1")
        said = json.loads(subprocess.run([self.installer, "--status"], env=self.environment(), capture_output=True,
                                         check=True).stdout)
        self.assertEqual((said["running_version"], said["socket"]), ("2.0.1", f"{home}/daemon/release.sock"))
        self.assertIn("The running daemon is 2.0.1", self.install("--yes", ok=False))
        self.was_left_alone(process)

    def test_a_headless_zeno_is_quit_and_named_and_nothing_is_opened(self):
        make_app(self.app, "1.9.9")
        process = self.start("--headless")
        output = self.install()
        self.assertEqual(process.wait(5), -signal.SIGTERM)
        self.assertIn(f"process {process.pid}", output)
        self.assertIn("none was opened", output)
        self.assertFalse((self.root / "opened").exists())

    def test_a_failed_copy_quits_nothing(self):
        make_app(self.app, "1.9.9")
        process = self.start()
        self.assertIn("left as it was", self.install("--yes", ok=False, FAIL="copy"))
        self.was_left_alone(process)

    def test_a_folder_that_cannot_be_written_to_quits_nothing(self):
        make_app(self.app, "1.9.9")
        process = self.start()
        self.app.parent.chmod(0o555)
        self.addCleanup(self.app.parent.chmod, 0o755)
        self.assertIn("left as it was", self.install("--yes", ok=False))
        self.was_left_alone(process)

    def test_a_zeno_that_will_not_quit_is_not_replaced(self):
        make_app(self.app, "1.9.9")
        # The thirty seconds it is given, made short.
        executable(self.bin / "sleep", "exec /bin/sleep 0.01")
        process = self.start("--deaf")
        self.assertIn("did not quit", self.install("--yes", ok=False))
        self.was_left_alone(process)

    def test_a_swap_that_fails_part_way_puts_the_old_app_back_and_opens_it(self):
        for step in ("aside", "into-place"):
            with self.subTest(step=step):
                make_app(self.app, "1.9.9")
                self.start()
                (self.root / "opened").unlink(missing_ok=True)
                self.assertIn("failed: could not move", self.install("--yes", ok=False, FAIL=step))
                self.assertEqual(self.version_of(self.app), "1.9.9")
                self.assertEqual((self.root / "opened").read_text(), f"{self.app}\n")
                self.assertEqual(list(self.backups.iterdir()), [])
                self.only_the_app_is_left()

    def test_an_app_that_appears_during_the_swap_is_left_alone_and_the_old_one_kept(self):
        for moment in ("taken-before", "taken-during"):
            with self.subTest(moment=moment):
                make_app(self.app, "1.9.9")
                self.start()
                output = self.install("--yes", ok=False, FAIL=moment)
                kept = self.backups / "Zeno-1.9.9.app"
                self.assertEqual([path.name for path in self.app.iterdir()], ["somebody-elses"])
                self.assertEqual(self.version_of(kept), "1.9.9")
                self.assertIn(f"at {self.app}", output)
                self.assertIn(f"at {kept}", output)
                self.assertFalse((self.root / "opened").exists())
                self.only_the_app_is_left()
                shutil.rmtree(self.app)
                shutil.rmtree(kept)

    def test_going_forward_again_after_a_rollback_keeps_the_newer_daemon_and_its_panes(self):
        make_app(self.app, "1.9.9")
        (self.root / "panes").write_text(str(PANES))
        (self.root / "daemon-version").write_text("2.0.0")
        self.start()
        self.assertIn(f"The daemon is 2.0.0 and holds all {PANES} pane(s).", self.install())
        self.assertEqual(self.version_of(self.app), "2.0.0")

    def test_a_daemon_the_bundle_could_not_take_over_is_named_with_what_to_do(self):
        make_app(self.app, "1.9.9")
        (self.root / "panes").write_text(str(PANES))
        process = self.start()
        for running in ("2.0.0-dev", "2.0.1"):
            with self.subTest(running=running):
                (self.root / "daemon-version").write_text(running)
                output = self.install("--yes", ok=False)
                self.assertIn(f"The running daemon is {running}", output)
                self.assertIn("zeno daemons", output)
                self.was_left_alone(process)

    def test_a_first_install_that_fails_leaves_nothing_behind(self):
        for step in ("copy", "into-place"):
            with self.subTest(step=step):
                self.install("--yes", ok=False, FAIL=step)
                self.assertEqual(list(self.app.parent.iterdir()), [])

    def test_the_swap_finishes_after_the_installer_and_its_terminal_are_gone(self):
        make_app(self.app, "1.9.9")
        self.start()
        installer = subprocess.Popen(
            [self.installer, "--bundle", self.bundle, "--yes"], cwd=self.root, env=self.environment(FAIL="pause"),
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        self.until(lambda: (self.root / "moving").exists())
        for ending in (signal.SIGHUP, signal.SIGKILL):
            try:
                os.killpg(installer.pid, ending)
            except ProcessLookupError:
                pass
        installer.wait(10)
        self.assertEqual(self.version_of(self.app), "1.9.9")
        (self.root / "go-on").touch()
        self.until(lambda: (self.root / "opened-env").exists() and list(self.app.parent.iterdir()) == [self.app])
        self.assertEqual(self.version_of(self.app), "2.0.0")

    def until(self, true):
        deadline = time.monotonic() + 60
        while not true():
            self.assertLess(time.monotonic(), deadline, "it never happened")
            time.sleep(0.05)

    def test_a_bundle_that_would_not_take_over_the_daemon_is_refused(self):
        make_app(self.app, "2.0.0-dev")
        self.assertIn("not newer", self.install("--yes", ok=False))
        make_app(self.app, "1.9.9", install="dev-abc")
        self.assertIn("built for install release", self.install("--yes", ok=False))
        make_app(self.app, "1.9.9")
        damage(self.bundle)
        self.assertIn("disagrees with itself", self.install("--yes", ok=False))
        self.assertEqual(self.version_of(self.app), "1.9.9")

    def test_it_asks_first_and_a_dry_run_changes_nothing(self):
        make_app(self.app, "1.9.9")
        self.install("--dry-run")
        self.assertIn("no terminal to ask on", self.install("--app", str(self.app), ok=False))
        self.assertEqual(self.version_of(self.app), "1.9.9")
        self.assertFalse(self.backups.exists())

    def test_the_status_names_the_app_and_its_daemon(self):
        make_app(self.app, "1.9.9")
        (self.root / "panes").write_text(str(PANES))
        said = subprocess.run([self.installer, "--status"], env=self.environment(), capture_output=True, check=True).stdout
        self.assertEqual(json.loads(said), {
            "installed": True, "version": "1.9.9", "install": "release", "socket": f"{self.root}/.zeno/daemon/release.sock",
            "running": True, "running_version": "1.9.9", "panes": PANES})


if __name__ == "__main__":
    unittest.main()
