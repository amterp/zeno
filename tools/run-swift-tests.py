#!/usr/bin/env python3
"""Run the Swift tests, and each one that fails again by itself to tell whether it is flaky.

One that passes alone twice is flaky, which is recorded and fails nothing, as for a Rust test in
tools/run-tests.py. The names come from Swift Testing's event stream, since the ones it prints are
not what `swift test --filter` goes by.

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
from pathlib import Path

from failed_tests import TEST_HANGS_SECONDS, Failure, record, run_again_alone


class SwiftFailure(Failure):
    def output(self):
        # Not what the run printed, which is every test's and too long to keep.
        said = [describe(event) for event in self.run.events if is_failure(event) and event.get("testID") == self.test]
        return "\n".join(said) if self.test and said else super().output()


class Ran:
    """One run of `swift test`."""

    def __init__(self, *arguments, alone=False):
        with tempfile.TemporaryDirectory(prefix="muster-swift-tests-") as directory:
            stream = Path(directory, "events.jsonl")
            printed = Path(directory, "printed")
            # A file rather than a pipe, which a program the tests left behind could hold open.
            with printed.open("wb") as output:
                process = subprocess.Popen(
                    ["swift", "test", *arguments, "--event-stream-output-path", stream, "--event-stream-version", "0"],
                    stdout=output, stderr=subprocess.DEVNULL if alone else None, start_new_session=alone)
                self.timed_out = False
                try:
                    self.status = process.wait(timeout=TEST_HANGS_SECONDS if alone else None)
                except subprocess.TimeoutExpired:
                    self.timed_out = True
                    os.killpg(process.pid, signal.SIGKILL)
                    self.status = process.wait()
            self.output = printed.read_text(errors="replace")
            self.events = list(events(stream.read_text().splitlines())) if stream.exists() else []

    def group(self):
        return "Swift"

    def cargo(self):
        return "swift test"

    def failures(self):
        if self.status == 0:
            return []
        tests = {}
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


def passes_alone(failure):
    alone = Ran("--skip-build", "--filter", f"^{re.escape(failure.test)}$", alone=True)
    # A filter that matches nothing passes, which would call a real failure flaky.
    return alone.status == 0 and alone.started() == [failure.test]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--failed-tests", type=Path, metavar="PATH", required=True,
                        help="where to add the tests that failed, one JSON object a line")
    arguments = parser.parse_args()
    ran = Ran()
    print(ran.output, flush=True)
    failures = ran.failures()
    run_again_alone(failures, passes_alone)
    record(failures, arguments.failed_tests)
    if any(not failure.flaky for failure in failures):
        sys.exit(1)


if __name__ == "__main__":
    main()
