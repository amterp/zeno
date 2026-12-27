#!/usr/bin/env python3
"""Run the Swift tests, and each one that fails again by itself to tell whether it is flaky.

One that passes alone twice is flaky, which is recorded and fails nothing, as for a Rust test in
tools/run-tests.py. The names come from Swift Testing's event stream, since the ones it prints are
not what `swift test --filter` goes by.

A run is ended once no test has started or ended for 180 seconds. The tests that hung fail, and are not
run again.

An unanswered request due to a caught core panic also fails the run. A test that deliberately
panics the core should capture the diagnostic in its own child process and assert it there.

Usage: tools/run-swift-tests.py --failed-tests PATH
"""

import argparse
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from failed_tests import LARGEST_OUTPUT_CHARS, TEST_HANGS_SECONDS, Failure, record, run_again_alone, say_hung
from test_environment import test_environment

# Past this many tests in progress, their names do not tell which one hung.
MOST_NAMED_HUNG = 10
# How long a runner may hold a built test back: it can queue behind another checkout's whole gate.
RUNNER_HOLDS_SECONDS = 60 * 60
CORE_PANIC = "zeno: the core panicked answering a request, so this one went unanswered."
PANIC_HEADER = re.compile(r"^thread .* panicked at ", re.MULTILINE)


class SwiftFailure(Failure):
    def __init__(self, run, test, panic=""):
        super().__init__(run, test)
        self.panic = panic

    def output(self):
        # Not what the run printed, which is every test's and too long to keep.
        said = [describe(event) for event in self.run.events if is_failure(event) and event.get("testID") == self.test]
        if self.test and said:
            if self.panic:
                said.append(self.panic)
            return "\n".join(said)
        return self.panic or self.run.stacks[:LARGEST_OUTPUT_CHARS] or super().output()


def swift_runner():
    """The words put before `swift`, from `git config zeno.swift-runner`, or none."""
    asked = subprocess.run(["git", "config", "--get", "zeno.swift-runner"], stdout=subprocess.PIPE, text=True)
    # 1 is for a setting that is not there. Any other failure is of one that is, which git explains.
    if asked.returncode > 1:
        sys.exit("git cannot read zeno.swift-runner")
    return asked.stdout.split()


class Ran:
    """One run of `swift test`."""

    def __init__(self, *arguments, alone=False):
        with tempfile.TemporaryDirectory(prefix="zeno-swift-tests-") as directory:
            stream = Path(directory, "events.jsonl")
            printed = Path(directory, "printed")
            # A file rather than a pipe, which a program the tests left behind could hold open.
            # Without the variable that turns on the UI contact sheet, which is `./dev --ui-sheet`'s
            # alone: one exported in a shell would otherwise have every gate run draw it.
            inherited = {name: value for name, value in os.environ.items() if name != "ZENO_UI_SHEET"}
            runner = swift_runner()
            with printed.open("wb") as output, test_environment(inherited) as environment:
                process = subprocess.Popen(
                    [*runner, "swift", "test", *arguments, "--event-stream-output-path", stream,
                     "--event-stream-version", "0"],
                    env=environment, stdout=output, stderr=subprocess.STDOUT)
                # A first run may be building, or waiting for another build, for as long as it takes.
                self.starts_within_seconds = (
                    None if not alone else RUNNER_HOLDS_SECONDS if runner else TEST_HANGS_SECONDS)
                self.timed_out = not ends_itself(process, stream, self.starts_within_seconds)
                self.stacks = ""
                if self.timed_out:
                    tests, pids = processes_under(process.pid, str(stream))
                    self.stacks = stacks_of(tests, Path(directory, "stacks"))
                    for pid in [process.pid, *pids]:
                        try:
                            os.kill(pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                self.status = process.wait()
            self.output = printed.read_text(errors="replace")
            self.panic = core_panic(self.output)
            self.events = list(events(stream.read_text(errors="replace").splitlines())) if stream.exists() else []

    def group(self):
        return "Swift"

    def cargo(self):
        return "swift test"

    def in_progress(self):
        ended = {event["testID"] for event in self.events if event["kind"] == "testEnded"}
        return [test for test in self.started() if test not in ended]

    def hung(self):
        """The tests that hung, as far as can be told."""
        # A test that blocks the main thread keeps hundreds of others in progress, but only its own
        # function is on a stack.
        running = self.in_progress()
        blocked = [test for test in running if re.search(rf"\b{re.escape(function(test))}\(", self.stacks)]
        return blocked or (running if len(running) <= MOST_NAMED_HUNG else [])

    def failures(self):
        failures = self.test_failures()
        if self.panic:
            for failure in failures:
                if failure.test is None:
                    failure.panic = self.panic
                    break
            else:
                failures.append(SwiftFailure(self, None, self.panic))
        return failures

    def test_failures(self):
        if self.status == 0:
            return []
        tests = {}
        if self.timed_out:
            failed = [event.get("testID") for event in self.events if is_failure(event)]
            # Without a name for the test that hung, only running them all would run it.
            return [SwiftFailure(self, test) for test in dict.fromkeys([*failed, *(self.hung() or [None])])]
        # Without its end the run crashed, and no test's failure says why.
        if any(event["kind"] == "runEnded" for event in self.events):
            tests = dict.fromkeys(event.get("testID") for event in self.events if is_failure(event))
        return [SwiftFailure(self, test) for test in tests or [None]]

    def started(self):
        """The test functions it ran. A suite, whose name has no place in a file, starts too."""
        return [
            event["testID"] for event in self.events
            if event["kind"] == "testStarted" and place(event["testID"])
        ]


def ends_itself(process, stream, starts_within_seconds):
    """Waits for the run to end. False once its event stream has not grown for as long as one test may take,
    or has not begun within `starts_within_seconds`, if that is given."""
    size_bytes = 0
    grew_at = time.monotonic()
    limit_seconds = starts_within_seconds
    while True:
        try:
            process.wait(timeout=1)
            return True
        except subprocess.TimeoutExpired:
            pass
        now_bytes = stream.stat().st_size if stream.exists() else 0
        if now_bytes != size_bytes:
            size_bytes, grew_at, limit_seconds = now_bytes, time.monotonic(), TEST_HANGS_SECONDS
        elif limit_seconds is not None and time.monotonic() - grew_at > limit_seconds:
            return False


def processes_under(root, stream):
    """The processes `root` started: the ones running the tests, which are given the stream, and all of
    them. Not the process group, because `swift test` runs the tests in one of their own."""
    listed = subprocess.run(["ps", "-axwwo", "pid=,ppid=,command="], stdout=subprocess.PIPE, text=True,
                            errors="replace", check=True).stdout
    rows = [line.split(None, 2) for line in listed.splitlines()]
    under = {root}
    tests = []
    grew = True
    while grew:
        grew = False
        for pid, parent, *command in rows:
            if int(parent) in under and int(pid) not in under:
                under.add(int(pid))
                grew = True
                if command and stream in command[0]:
                    tests.append(int(pid))
    return tests, under - {root}


def stacks_of(pids, path):
    """What every thread of those processes is doing, as macOS's `sample` tells it."""
    said = ""
    for pid in pids:
        try:
            subprocess.run(["sample", str(pid), "1", "-file", path], stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=60)
        except subprocess.TimeoutExpired:
            continue
        if path.exists():
            said += path.read_text(errors="replace").partition("\nBinary Images:")[0] + "\n"
            path.unlink()
    return said


def events(lines):
    for line in lines:
        try:
            record = json.loads(line)
        except ValueError:
            # Where a crash cut it short.
            return
        if record["kind"] == "event":
            yield record["payload"]


def is_failure(event):
    if event["kind"] != "issueRecorded":
        return False
    issue = event["issue"]
    return not issue["isKnown"] and issue.get("severity", issue.get("_severity")) != "warning"


def describe(event):
    at = event["issue"].get("sourceLocation")
    said = "\n".join(message["text"] for message in event.get("messages", []))
    return f"{at['fileID']}:{at['line']}: {said}" if at else said


def place(test):
    return re.search(r"/[^/]+\.swift:\d+:\d+$", test)


def function(test):
    return test.split("/")[-2].partition("(")[0].rpartition(".")[2]


def core_panic(output):
    before, marker, _ = output.partition(CORE_PANIC)
    if not marker:
        return ""
    nearby = before[-(LARGEST_OUTPUT_CHARS - len(marker)):]
    start = None
    for header in PANIC_HEADER.finditer(nearby):
        start = header.start()
    return marker if start is None else nearby[start:] + marker


def passes_alone(failure):
    alone = Ran("--skip-build", "--filter", f"^{re.escape(failure.test)}$", alone=True)
    if alone.timed_out and not alone.events and alone.starts_within_seconds == RUNNER_HOLDS_SECONDS:
        print(f"  {failure.test} did not start within {alone.starts_within_seconds} seconds of being run again, so it "
              "counts as failed. The command zeno.swift-runner names may still be waiting for room on this machine, "
              "or `swift test` may have stalled before its first test.", flush=True)
    if alone.panic:
        failure.panic = alone.panic
        print(alone.panic, flush=True)
        return False
    # A filter that matches nothing passes, which would call a real failure flaky.
    return alone.status == 0 and alone.started() == [failure.test]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--failed-tests", type=Path, metavar="PATH", required=True,
                        help="where to add the tests that failed, one JSON object a line")
    arguments = parser.parse_args()
    began = time.monotonic()
    ran = Ran()
    print(ran.output, flush=True)
    if ran.timed_out:
        say_hung(ran.group(), time.monotonic() - began, ran.hung())
        if not ran.hung():
            print(f"          {len(ran.in_progress())} tests were in progress", flush=True)
    failures = ran.failures()
    run_again_alone(failures, passes_alone)
    record(failures, arguments.failed_tests)
    if any(not failure.flaky for failure in failures):
        sys.exit(1)


if __name__ == "__main__":
    main()
