#!/usr/bin/env python3
"""Hold the stand-in agent to what a QA run needs of it: that a real daemon, in a real box, reads
each of its states and can wake it.
"""

import json
import os
import subprocess
import sys
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import charters  # noqa: E402
import install  # noqa: E402
from box import Box, wait_for, why_not  # noqa: E402

WITHIN_S = 120


class Zeno:
    def __init__(self, box):
        self.box = box

    def run(self, *command):
        ran = subprocess.run([self.box.dir / "zeno", *command], capture_output=True, text=True, timeout=WITHIN_S)
        assert ran.returncode == 0, f"zeno {' '.join(command)}: {ran.stdout}{ran.stderr}"
        return ran.stdout

    def panes(self):
        return {pane["callsign"]: pane for pane in json.loads(self.run("window", "--json"))["panes"]}

    def stand_in(self, *prompt):
        """The callsign of a new pane running one, with a first prompt."""
        made = f"t{time.monotonic_ns()}"
        words = " ".join(["stand-in", *prompt])
        # `zeno pane new` needs a window, and this daemon has none. The pane says who it is.
        self.run("lua", "-e", f"zeno.pane.new{{ operation = '{made}', run = 'cd ~/harbor; "
                              f"echo $ZENO_CALLSIGN > ~/{made}; {words}' }}")
        said = self.box.dir / "home" / made
        # The shell makes the file before it writes to it.
        callsign = wait_for(lambda: (said.exists() and said.read_text().strip()) or None, WITHIN_S)
        assert callsign, "the pane never ran"
        return callsign

    def known_stand_in(self):
        """A new pane whose stand-in Zeno has recognized and that waits for a prompt. Before that Zeno
        takes a message from it as the person's and refuses it, and a crash as a shell command's."""
        pane = self.stand_in()
        assert wait_for(lambda: self.panes()[pane]["can"], WITHIN_S), f"no agent found:\n{self.screen(pane)}"
        self.reaches(pane, "idle")
        return pane

    def says(self, pane, prompt):
        self.run("pane", "send", "--pane", pane, prompt, "--enter")

    def reaches(self, pane, *states):
        assert wait_for(lambda: self.panes()[pane]["state"] in states, WITHIN_S), (
            f"{states}, not {self.panes()[pane]['state']}:\n{self.screen(pane)}")

    def screen(self, pane):
        return self.run("pane", "read", "--pane", pane)

    def shows(self, pane, text):
        assert wait_for(lambda: text in self.screen(pane), WITHIN_S), f"{text!r} on:\n{self.screen(pane)}"


def test_a_turn_works_and_ends(zeno):
    pane = zeno.stand_in()
    zeno.reaches(pane, "idle")
    zeno.says(pane, "tidy the script")
    zeno.reaches(pane, "working")
    zeno.reaches(pane, "done", "idle")
    zeno.shows(pane, "Porthaven's next high tide")


def test_a_dialog_blocks_until_it_is_answered(zeno):
    pane = zeno.stand_in("quick ask")
    zeno.reaches(pane, "blocked")
    zeno.run("pane", "send", "--pane", pane, "--key", "3")
    zeno.reaches(pane, "done", "idle")
    zeno.shows(pane, "Not run")


def test_esc_interrupts_it(zeno):
    pane = zeno.stand_in("long")
    zeno.reaches(pane, "working")
    zeno.run("pane", "send", "--pane", pane, "--key", "esc")
    zeno.shows(pane, "Interrupted")


def test_a_message_wakes_it_and_is_answered_once(zeno):
    asks = zeno.known_stand_in()
    zeno.says(asks, "quick helper")
    zeno.shows(asks, "Done, answering your message")
    # Its answer to the answer would come within a turn, and then another, for ever.
    zeno.reaches(asks, "done", "idle")
    time.sleep(3)
    assert zeno.screen(asks).count("msg post") == 1, zeno.screen(asks)


def test_a_crash_and_a_failure_are_read_as_such(zeno):
    crashed, failed = zeno.known_stand_in(), zeno.known_stand_in()
    zeno.says(crashed, "quick crash")
    zeno.says(failed, "quick fail")
    for pane in (crashed, failed):
        zeno.reaches(pane, "crashed")


def test_every_charters_config_is_valid(zeno):
    for name in charters.names():
        config = zeno.box.dir / f"home/{name}.toml"
        config.write_text(charters.read(name).config)
        zeno.run("config", "check", "--no-window", "--file", str(config))


def main():
    why = why_not() or install.why_no_build(with_app=False)
    if why:
        print(f"qa stand-in: skipped, {why}")
        return
    tests = [test for name, test in globals().items() if name.startswith("test_")]
    box = Box.make(f"t{os.getpid()}-stand-in")
    failed = 0
    try:
        box.start(install.install(box, "", daemon_only=True), os.getpid(), 600)
        assert wait_for(lambda: list((box.dir / "zeno-home/daemon").glob("*.sock")) or None, WITHIN_S), "no daemon"
        with ThreadPoolExecutor(len(tests)) as pool:
            for test, running in [(test, pool.submit(test, Zeno(box))) for test in tests]:
                if running.exception():
                    failed += 1
                    print(f"{test.__name__} failed:")
                    traceback.print_exception(running.exception())
    finally:
        state = box.end()
    if failed:
        sys.exit(f"qa stand-in: {failed} of {len(tests)} tests failed. The box's files are in {box.dir}")
    assert state == "ended", state
    box.remove()
    print(f"qa stand-in: {len(tests)} tests passed")


if __name__ == "__main__":
    main()
