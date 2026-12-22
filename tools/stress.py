#!/usr/bin/env python3
"""Run the Rust suite several times on a starved machine, and list the tests that failed.

A test that depends on timing fails where CPU is scarce: on a GitHub runner, with 3 cores and a load of
12 to 25, or beside a release. This makes such a machine out of a fast one. The suite runs at
background priority, which keeps it to a Mac's efficiency cores, beside busy loops, two to each of
those cores.

The list is work for whoever fixes tests, and no verdict on the commit: this exits 0 once every
round has run, whatever failed.

Usage: tools/stress.py [--rounds N] [-- ARGUMENTS FOR tools/run-tests.py]
"""

import argparse
import importlib
import os
import shutil
import signal
import subprocess
import sys
import time
import uuid
from contextlib import contextmanager
from pathlib import Path

sys.dont_write_bytecode = True
TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
gate_report = importlib.import_module("gate-report")

GATE = Path("target/gate")
BURNERS_PER_CORE = 2
MOST_WAITS = 20
# Ends when its parent does, so that a run killed outright leaves none behind.
BURNER = """
import os, sys
while os.getppid() == int(sys.argv[1]):
    for _ in range(1_000_000):
        pass
"""


def starved_cores():
    """The cores background work runs on: a Mac's efficiency cores, or all of them elsewhere."""
    try:
        said = subprocess.run(["sysctl", "-n", "hw.perflevel1.logicalcpu"],
                              capture_output=True, text=True, check=True).stdout
        return int(said)
    except (OSError, ValueError, subprocess.CalledProcessError):
        return os.cpu_count() or 4


def in_background(command):
    if shutil.which("taskpolicy"):
        return ["taskpolicy", "-b", *command]
    return ["nice", "-n", "19", *command]


class Burners:
    def __init__(self, count):
        command = in_background(["nice", "-n", "10", sys.executable, "-c", BURNER, str(os.getpid())])
        self.processes = [
            subprocess.Popen(command, stdin=subprocess.DEVNULL) for _ in range(count)
        ]

    def __enter__(self):
        return self

    def __exit__(self, *_):
        for process in self.processes:
            process.kill()
            process.wait()


class Stopping:
    """Leaves when told to stop, by an exception, so that what was started is ended on the way out."""

    def __init__(self):
        self.held = False
        self.told = None

    def listen(self):
        for stopping in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(stopping, self.stop)

    def stop(self, signum, _frame):
        if self.held:
            self.told = signum
        else:
            sys.exit(128 + signum)

    @contextmanager
    def after(self):
        """Keeps a stop waiting until the block is done. Blocking the signals instead would have
        whatever the block starts inherit that, and never hear its own."""
        self.held = True
        try:
            yield
        finally:
            self.held = False
        if self.told is not None:
            sys.exit(128 + self.told)


STOPPING = Stopping()


def run_round(number, rounds, run_id, jobs, arguments):
    """Runs the suite once, and returns the tests that failed and the waits that came close."""
    failed_tests, slow_waits, printed = (
        GATE / f"stress-{run_id}-{number}-{kind}"
        for kind in ("failed-tests.jsonl", "slow-waits.jsonl", "output.log")
    )
    command = [
        sys.executable, str(TOOLS / "run-tests.py"), "--starved", "--jobs", str(jobs),
        "--failed-tests", str(failed_tests), "--slow-waits", str(slow_waits), *arguments,
    ]
    began = time.monotonic()
    with open(printed, "w") as output:
        suite = None
        try:
            with STOPPING.after():
                # Python would otherwise close the jobserver, which the suite's cargo needs.
                suite = subprocess.Popen(in_background(command), stdout=output, stderr=subprocess.STDOUT,
                                         close_fds=False)
            status = suite.wait()
        except BaseException:
            # Not subprocess.run, which would kill the suite before it could end its tests.
            if suite is not None:
                suite.terminate()
                suite.wait()
            raise
    failed = gate_report.records(failed_tests)
    if status != 0 and not failed:
        sys.exit(f"Round {number} stopped without saying which test failed, so a list from it would "
                 f"be missing some. What it printed: {printed}")
    print(f"round {number} of {rounds}: {gate_report.counted(failed)} failed, in "
          f"{time.monotonic() - began:.0f} s  ({printed})", flush=True)
    return failed, gate_report.records(slow_waits)


def report(rounds):
    """Each test that failed and in how many rounds, most often first, then the closest waits."""
    rounds_failed = {}
    for failed, _ in rounds:
        for test in {(failure["binary"], failure["test"] or "(no test named)") for failure in failed}:
            rounds_failed[test] = rounds_failed.get(test, 0) + 1
    print(f"\nfailed in {len(rounds)} rounds:" if rounds_failed
          else f"\nno test failed in {len(rounds)} rounds")
    for (binary, test), count in sorted(rounds_failed.items(), key=lambda item: (-item[1], item[0])):
        print(f"  {count} of {len(rounds)}  {binary}  {test}")
    gate_report.report_slow_waits([wait for _, waits in rounds for wait in waits], MOST_WAITS)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--rounds", type=int, default=3, help="how many times the suite runs (default: 3)")
    parser.add_argument("arguments", nargs="*", metavar="ARGUMENT", help="passed to tools/run-tests.py")
    parsed = parser.parse_args()
    if parsed.rounds < 1:
        parser.error("--rounds takes a number from 1 up")
    STOPPING.listen()

    GATE.mkdir(parents=True, exist_ok=True)
    cores = starved_cores()
    burners = BURNERS_PER_CORE * cores
    jobs = cores * 3 // 2
    print(f"{parsed.rounds} rounds on {cores} cores at background priority, {jobs} jobs at a time, "
          f"beside {burners} busy loops", flush=True)
    run_id = uuid.uuid4()
    with Burners(burners):
        rounds = [run_round(number, parsed.rounds, run_id, jobs, parsed.arguments)
                  for number in range(1, parsed.rounds + 1)]
    report(rounds)


if __name__ == "__main__":
    main()
