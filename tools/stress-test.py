#!/usr/bin/env python3
"""Run tools/stress.py against stand-in test binaries, at full speed.

Holds it to listing every test that failed in any round, to leaving the gate's own times alone, and
to leaving nothing running behind it.
"""

import fcntl
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
FIXTURE = TOOLS / "run-tests-fixture"
UNSTARVED = (
    'stress = __import__("stress")\n'
    "stress.starved_cores = lambda: 1\n"
    "stress.in_background = lambda command: command\n"
)
# Told to stop once its suite is running a test, and before it has been handed the suite.
STOPPED_WHILE_STARTING = """
import os, signal, subprocess, sys, time
from pathlib import Path

class Popen(subprocess.Popen):
    def __init__(self, command, *arguments, **options):
        super().__init__(command, *arguments, **options)
        if any(str(word).endswith("run-tests.py") for word in command):
            deadline = time.monotonic() + 30
            while not list(Path(".").glob("*.hanging")):
                if self.poll() is not None or time.monotonic() >= deadline:
                    self.terminate()
                    self.wait()
                    sys.exit("the suite never ran its test")
                time.sleep(0.05)
            os.kill(os.getpid(), signal.SIGTERM)

subprocess.Popen = Popen
"""


@contextmanager
def started(plan, *arguments, before=""):
    """tools/stress.py under way in a directory of its own, which is gone afterwards."""
    with tempfile.TemporaryDirectory(prefix="muster-stress-") as directory:
        root = Path(directory)
        (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n')
        (root / "plan.json").write_text(json.dumps(plan))
        for name in ("cargo", *plan):
            (root / name).symlink_to(FIXTURE)
        process = subprocess.Popen(
            [sys.executable, "-c", before + UNSTARVED + "stress.main()", *arguments],
            cwd=root,
            env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "PYTHONPATH": str(TOOLS),
                 "PYTHONDONTWRITEBYTECODE": "1", "FIXTURE_HANG_SECONDS": "120"},
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        with process:
            yield process, root


class Ran:
    def __init__(self, plan, *arguments):
        with started(plan, *arguments) as (process, root):
            self.output = process.communicate(timeout=120)[0]
            self.code = process.returncode
            self.kept_times = (root / "target/gate/test-times.json").exists()


def expect(holds, ran):
    assert holds, f"exit {ran.code}\n{ran.output}"


def every_test_that_failed_is_listed_with_its_rounds():
    ran = Ran({"suite": {"sometimes": ["fail", "pass"], "always": ["fail"], "never": ["pass"],
                         "nearly": ["slow pass"]}},
              "--rounds", "3")
    expect(ran.code == 0, ran)
    listed = ran.output.partition("failed in 3 rounds:")[2]
    expect("  3 of 3  fixture:suite  always\n  1 of 3  fixture:suite  sometimes\n" in listed, ran)
    expect("never" not in listed and "31.0 of 60 s  suite  nearly" in listed, ran)
    expect(not ran.kept_times, ran)


def a_round_that_could_not_run_fails():
    ran = Ran({"suite": {}})
    expect(ran.code == 1 and "Round 1 stopped" in ran.output, ran)


def a_round_with_no_failure_says_so():
    ran = Ran({"suite": {"a": ["pass"]}}, "--rounds", "1", "--", "--split", "fixture:suite")
    expect(ran.code == 0 and "no test failed in 1 rounds" in ran.output, ran)


def wait_until(what, ready):
    deadline = time.monotonic() + 60
    while not ready():
        assert time.monotonic() < deadline, what
        time.sleep(0.05)


def is_free(lock):
    """Whether no test holds the lock that one which hangs takes."""
    with lock.open("a") as held:
        try:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        return True


def a_run_told_to_stop_leaves_no_test_running():
    with started({"suite": {"a": ["hang"]}}) as (process, root):
        lock = root / "group.lock"
        wait_until("the test to hang", lambda: lock.exists() and not is_free(lock))
        process.terminate()
        process.wait(timeout=60)
        wait_until("a test outlived the run that started it", lambda: is_free(lock))


def a_run_told_to_stop_while_a_round_starts_leaves_no_test_running():
    with started({"suite": {"a": ["hang"]}}, before=STOPPED_WHILE_STARTING) as (process, root):
        process.wait(timeout=60)
        assert process.returncode == 128 + signal.SIGTERM, process.returncode
        lock = root / "group.lock"
        assert lock.exists(), "the test never ran"
        wait_until("a test outlived the run that started it", lambda: is_free(lock))


def a_run_killed_outright_leaves_no_burner():
    killed = subprocess.Popen(
        [sys.executable, "-c", UNSTARVED + "import time\n"
         "print(stress.Burners(1).processes[0].pid, flush=True)\n"
         "time.sleep(60)"],
        env={**os.environ, "PYTHONPATH": str(TOOLS), "PYTHONDONTWRITEBYTECODE": "1"},
        stdout=subprocess.PIPE, text=True)
    burner = int(killed.stdout.readline())
    os.kill(burner, 0)
    killed.send_signal(signal.SIGKILL)
    killed.wait()

    def is_gone():
        try:
            os.kill(burner, 0)
        except ProcessLookupError:
            return True
        return False

    wait_until(f"burner {burner} outlived the run that started it", is_gone)


CHECKS = [
    every_test_that_failed_is_listed_with_its_rounds,
    a_round_that_could_not_run_fails,
    a_round_with_no_failure_says_so,
    a_run_told_to_stop_leaves_no_test_running,
    a_run_told_to_stop_while_a_round_starts_leaves_no_test_running,
    a_run_killed_outright_leaves_no_burner,
]


if __name__ == "__main__":
    for check in CHECKS:
        check()
    print("stress: every test that failed in any round is listed")
