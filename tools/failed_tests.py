"""What the gate does with a test that failed or hung: finds its name, runs it again alone,
records the verdict.

Shared by tools/run-tests.py, tools/run-swift-tests.py and tools/linux-run/ci, which start tests
differently. The last also runs on machines whose Python is older than the gate's.

A run here is an object for one test binary's run: `output`, what it printed; `timed_out`, whether it was
ended for hanging; and `group()` and `cargo()`, the binary's name and the command that runs it.
"""

import json
import os
import re
from datetime import datetime, timezone

# Past this many, what failed is the commit or the machine rather than a test, and running each
# again, one at a time, could take most of an hour.
MOST_RUN_AGAIN = 10
PASSES_ALONE = 2
# How long one test may take before it has hung.
TEST_HANGS_SECONDS = 180
LARGEST_OUTPUT_CHARS = 64 * 1024
LIBTEST_FAILED_STATUS = 101
LIBTEST_WARNING = re.compile(r"^test (.+) has been running for over \d+ seconds$")
LIBTEST_RESULT = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed;", re.MULTILINE)
LIBTEST_FAILURES = re.compile(
    r"^failures:\n((?:    .+\n)+)\ntest result: FAILED\. \d+ passed; (\d+) failed;", re.MULTILINE)


class Failure:
    """A test that failed, or a run that failed without naming one."""

    def __init__(self, run, test):
        self.run = run
        self.test = test
        self.flaky = False
        self.failed_at = datetime.now(timezone.utc).isoformat(timespec="seconds")
        self.load_1m = round(os.getloadavg()[0], 1)

    def name(self):
        return f"{self.run.group()}::{self.test}" if self.test else self.run.group()

    def can_run_alone(self):
        return self.test is not None and not self.run.timed_out

    def output(self):
        # A binary run whole prints every test's output, so only this one's is kept.
        printed = self.run.output.rpartition("\nfailures:\n")[0] or self.run.output
        section = re.search(
            rf"^---- {re.escape(self.test)} stdout ----\n.*?(?=^---- .+ stdout ----$|\Z)",
            printed, re.MULTILINE | re.DOTALL,
        ) if self.test else None
        return (section[0] if section else self.run.output)[-LARGEST_OUTPUT_CHARS:]

    def record(self):
        return {
            "verdict": "flaky" if self.flaky else "failed",
            "binary": self.run.group(),
            "test": self.test,
            "cargo": self.run.cargo(),
            "hung": self.run.timed_out,
            "failed_at": self.failed_at,
            "load_1m": self.load_1m,
            "output": self.output(),
        }


def tests_passed(output):
    return sum(int(passed) for passed, _ in LIBTEST_RESULT.findall(output))


def tests_run(output):
    return sum(int(passed) + int(failed) for passed, failed in LIBTEST_RESULT.findall(output))


def failures_listed(output):
    """The tests in libtest's closing list, if its result below counts as many. Something else a
    test printed can look like that list, and a test left out of it would go unreported."""
    closing = LIBTEST_FAILURES.findall(output)
    names, count = closing[-1] if closing else ("", 0)
    names = [line.strip() for line in names.splitlines()]
    return names if len(names) == int(count) else []


def tests_at_hang(output):
    """The tests a binary was running when it was ended for hanging, and the ones that had failed."""
    # In parallel libtest prints a running test's name only after its slow-test warning.
    # In serial it prints the name before starting and appends the result when it finishes.
    running = {}
    failed = []
    for line in output.splitlines():
        warning = LIBTEST_WARNING.fullmatch(line)
        if warning:
            running[warning[1]] = None
        elif line.startswith("test "):
            name, separator, result = line[5:].rpartition(" ... ")
            if separator and result:
                running.pop(name, None)
                if result == "FAILED":
                    failed.append(name)
            elif separator:
                running[name] = None
    return list(running), failed


def say_hung(key, seconds, running):
    names = f" ({', '.join(running)})" if running else ""
    print(f"  HUNG    {key} after {seconds:.1f}s{names}", flush=True)


def failures_of_binary(run, status):
    """The failures of a binary run whole, which ended with `status` or was ended for hanging."""
    if run.timed_out:
        running, failed = tests_at_hang(run.output)
        # Without the hung test's name, only running the whole binary would run it.
        return [Failure(run, test) for test in ([*failed, *running] if running else [None])]
    if status == 0:
        return []
    tests = failures_listed(run.output) if status == LIBTEST_FAILED_STATUS else []
    return [Failure(run, test) for test in tests or [None]]


def run_again_alone(failures, passes_alone):
    """Rules each failure flaky or not, where `passes_alone` runs one failure's test by itself."""
    again = [failure for failure in failures if failure.can_run_alone()]
    if not again:
        return
    if len(failures) > MOST_RUN_AGAIN:
        print(f"\n{len(failures)} tests failed. None is run again alone: more than "
              f"{MOST_RUN_AGAIN} at once is a broken commit or machine, not flaky tests.",
              flush=True)
        return
    print(f"\nrunning what failed again, one test at a time ({len(again)})", flush=True)
    for failure in again:
        failure.flaky = all(passes_alone(failure) for _ in range(PASSES_ALONE))
        print(f"  {'FLAKY ' if failure.flaky else 'FAILED'}  {failure.name()}", flush=True)


def record(failures, path):
    if not failures:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as file:
        file.writelines(json.dumps(failure.record()) + "\n" for failure in failures)
