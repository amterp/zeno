#!/usr/bin/env python3
"""Say how a gate's tests went, at the end of the run, where it is read.

Prints the waits that came closest to timing out, then the command that runs what failed and
nothing else, then the flaky tests, last. Prints nothing for a run with none of them. In GitHub
Actions each flaky test is also a warning annotation, since the run itself is green.

Usage: tools/gate-report.py [--failed-tests PATH] [--slow-waits PATH]
"""

import argparse
import json
import os
import re
import shlex
import sys
from pathlib import Path

MOST_WAITS = 10


def records(path):
    """The file's JSON lines, or none of them: a run with nothing to record writes no file."""
    if path is None or not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines()]


def commands(failures):
    """A command per binary that runs only these tests, or all of it if one has no name."""
    by_binary = {}
    for failure in failures:
        by_binary.setdefault(failure["cargo"], []).append(failure["test"])
    for cargo, tests in by_binary.items():
        if None in tests:
            yield cargo
        elif cargo == "swift test":
            # Without the line each test is on, which fixing it can move.
            names = [re.sub(r"[^/]+\.swift:\d+:\d+$", "", test) for test in tests]
            yield cargo + "".join(f" --filter {shlex.quote(f'^{re.escape(name)}')}" for name in names)
        else:
            yield f"{cargo} -- --exact " + " ".join(shlex.quote(test) for test in tests)


def counted(failures):
    return "1 test" if len(failures) == 1 else f"{len(failures)} tests"


def emphasized(text, color):
    return f"\x1b[1;{color}m{text}\x1b[0m" if sys.stdout.isatty() else text


def share_used(wait):
    return wait["waited_ms"] / wait["allowance_ms"]


def report_slow_waits(waits, most=MOST_WAITS):
    slowest = {}
    # A wait allowed no time is one look, which cannot come close to timing out.
    waits = [wait for wait in waits if wait["allowance_ms"] > 0]
    for wait in sorted(waits, key=share_used):
        slowest[wait["binary"], wait["test"], wait["waited_for"]] = wait
    if not slowest:
        return
    worst = sorted(slowest.values(), key=share_used, reverse=True)
    print("\nSLOW: these waits passed, but used more than half the time they are allowed. A slower")
    print("machine would time out.")
    for wait in worst[:most]:
        waited, allowance = wait["waited_ms"] / 1000, wait["allowance_ms"] / 1000
        print(f"  {waited:.1f} of {allowance:g} s  {wait['binary']}  {wait['test']}")
        print(f"      waiting for {wait['waited_for']}")
    if len(worst) > most:
        print(f"  and {len(worst) - most} more")


def report_failed(failures):
    if not failures:
        return
    print(emphasized(f"\nFAILED: {counted(failures)}. To run only what failed:", 31))
    for command in commands(failures):
        print(f"  {command}")


def report_flaky(failures, path):
    if not failures:
        return
    print(emphasized(f"\nFLAKY: {counted(failures)} failed, then passed twice alone.", 33))
    for failure in failures:
        print(f"  {failure['binary']}  {failure['test']}")
    print("A flaky test is a bug, in the test or in Muster: file a card and fix it today. Running it")
    print("alone only says which kind of failure this is, so this run is not red for it. To run it:")
    for command in commands(failures):
        print(f"  {command}")
    print(f"How it failed, and the load at the time: {path}")
    if os.environ.get("GITHUB_ACTIONS") == "true":
        for failure in failures:
            print(f"::warning title=Flaky test::{failure['binary']} {failure['test']} failed, then "
                  "passed twice alone. A flaky test is a bug: file a card and fix it today.")


def report(failed_tests, slow_waits=None):
    report_slow_waits(records(slow_waits))
    failures = records(failed_tests)
    report_failed([failure for failure in failures if failure["verdict"] == "failed"])
    report_flaky([failure for failure in failures if failure["verdict"] == "flaky"], failed_tests)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--failed-tests", type=Path, metavar="PATH",
                        help="the record the test runner wrote of the tests that failed")
    parser.add_argument("--slow-waits", type=Path, metavar="PATH",
                        help="the record the tests wrote of waits that came close to timing out")
    arguments = parser.parse_args()
    report(arguments.failed_tests, arguments.slow_waits)


if __name__ == "__main__":
    main()
