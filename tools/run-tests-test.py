#!/usr/bin/env python3
"""Run the gate's test runner against stand-in test binaries, and the report it feeds.

Each stand-in prints what libtest prints and takes its results from `plan.json`: for every test,
how it ends the first time it runs, the second, and so on, the last one repeating.
"""

import fcntl
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TOOLS = Path(__file__).resolve().parent

# Linked to rather than copied: macOS checks every executable file the first time it runs, which
# can take seconds.
FIXTURE = TOOLS / "run-tests-fixture"


# A job reaches its deadline as soon as it says it is hanging, so that no slow start is called a hang.
RUNNER = """
import subprocess, time
from pathlib import Path

class Popen(subprocess.Popen):
    def wait(self, timeout=None):
        if timeout is None:
            return super().wait()
        deadline = time.monotonic() + timeout
        while self.poll() is None:
            if Path(f"{self.pid}.hanging").exists() or time.monotonic() > deadline:
                raise subprocess.TimeoutExpired(self.args, timeout)
            time.sleep(0.01)
        return self.returncode

subprocess.Popen = Popen
__import__("run-tests").main()
"""
# The runner's own way of noticing a hang, with deadlines a test can wait for.
RUNNER_ON_THE_CLOCK = """
runner = __import__("run-tests")
runner.BINARY_FLOOR_SECONDS = runner.SPLIT_FLOOR_SECONDS = 4
runner.main()
"""
# Stopped between a job's start and the runner's next step: the start goes on only once the runner
# has been told to stop, with the job hanging by then.
RUNNER_STOPPED_AS_A_JOB_STARTS = """
import subprocess, time
from pathlib import Path

class Popen(subprocess.Popen):
    def __init__(self, *arguments, **options):
        super().__init__(*arguments, **options)
        hanging = Path(f"{self.pid}.hanging")
        while self.poll() is None and not Path("stopping").exists():
            if hanging.exists():
                Path("starting").write_text(str(self.pid))
            time.sleep(0.05)

subprocess.Popen = Popen
runner = __import__("run-tests")
stop_everything = runner.stop_everything

def stopping(*arguments):
    Path("stopping").touch()
    stop_everything(*arguments)

runner.stop_everything = stopping
runner.main()
"""
# The first signal to a group reaches its leader alone, as it does on macOS when the leader is part
# way through forking the only other process.
RUNNER_WHOSE_KILL_MISSES_A_CHILD = """
import os

killpg = os.killpg
missed = set()

def missing_once(group, number):
    if group in missed:
        killpg(group, number)
    else:
        missed.add(group)
        os.kill(group, number)

os.killpg = missing_once
""" + RUNNER


class Ran:
    """One run of the runner, in a directory of its own that is gone once it is read."""

    def __init__(self, plan, *arguments, times=None, runner=RUNNER):
        with tempfile.TemporaryDirectory(prefix="muster-run-tests-") as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n')
            (root / "plan.json").write_text(json.dumps(plan))
            for name in ("cargo", *plan):
                (root / name).symlink_to(FIXTURE)
            kept_times = root / "target/gate/test-times.json"
            kept_times.parent.mkdir(parents=True)
            kept_times.write_text(json.dumps(times or {}))
            record = root / "failed-tests.jsonl"
            slow_waits = root / "slow-waits.jsonl"
            live_home = root / "live-home"
            live_home.mkdir()
            (live_home / "config.toml").write_text("# caller's config\n")

            result = subprocess.run(
                [
                    sys.executable,
                    "-c", runner,
                    "--jobs", "2", "--failed-tests", str(record), "--slow-waits", str(slow_waits),
                    *arguments,
                ],
                cwd=root,
                env={
                    **os.environ,
                    "PATH": f"{root}:{os.environ['PATH']}",
                    "PYTHONPATH": str(TOOLS),
                    "PYTHONDONTWRITEBYTECODE": "1",
                    "MUSTER_HOME": str(live_home),
                    "MUSTER_CONFIG": str(live_home / "config.toml"),
                    "MUSTER_DAEMON_SOCKET": str(live_home / "live.sock"),
                },
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                timeout=180,
            )
            self.code = result.returncode
            self.live_home_touched = (live_home / "written").exists()
            self.output = result.stdout
            self.times = json.loads(kept_times.read_text())
            self.failed = []
            if record.exists():
                self.failed = [json.loads(line) for line in record.read_text().splitlines()]
            self.report = report(record, slow_waits)
            self.annotations = report(record, slow_waits, GITHUB_ACTIONS="true")
            self.ran = {
                path.name.removesuffix(".ran"): len(path.read_text())
                for path in root.glob("*.ran")
            }
            # Free only if nothing the runner started is still holding it.
            with (root / "group.lock").open("w") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def verdicts(self):
        return {failure["test"]: failure["verdict"] for failure in self.failed}


def report(record, slow_waits, **environment):
    env = {name: value for name, value in os.environ.items() if name != "GITHUB_ACTIONS"}
    return subprocess.run(
        [sys.executable, str(TOOLS / "gate-report.py"), "--failed-tests", str(record),
         "--slow-waits", str(slow_waits)],
        env={**env, **environment}, check=True, text=True, stdout=subprocess.PIPE,
    ).stdout


def expect(holds, ran):
    assert holds, f"exit {ran.code}\n{ran.output}\n--- report\n{ran.report}\n{ran.failed}"


SPLIT = ("--split", "fixture:suite")


def a_green_run_leaves_no_record():
    ran = Ran({"suite": {"a": ["pass"]}, "healthy": {"b": ["pass"]}})
    expect(ran.code == 0 and ran.failed == [] and ran.report == "", ran)
    expect(ran.ran == {"suite.a": 1, "healthy.b": 1}, ran)


def a_job_cannot_reach_the_callers_muster_home():
    ran = Ran({"suite": {"home": ["probe home"]}}, *SPLIT)
    expect(ran.code == 0 and not ran.live_home_touched and ran.ran == {"suite.home": 1}, ran)


def a_test_that_passes_alone_twice_is_flaky():
    plan = {"suite": {"a": ["fail", "pass"], "b": ["pass"]}, "healthy": {"c": ["pass"]}}
    for arguments in ((), SPLIT):
        ran = Ran(plan, *arguments)
        expect(ran.code == 0, ran)
        expect(ran.verdicts() == {"a": "flaky"}, ran)
        expect(ran.ran["suite.a"] == 3 and ran.ran["suite.b"] == 1, ran)
        expect("a said why" in ran.failed[0]["output"], ran)
        expect("FLAKY" in ran.report and "fixture:suite" in ran.report, ran)
        expect("--exact a" in ran.report and "is a bug" in ran.report, ran)
        expect("FAILED" not in ran.report and "::warning" not in ran.report, ran)
        expect("::warning title=Flaky test::" in ran.annotations, ran)


def a_test_that_fails_again_is_a_failure():
    for outcomes, runs in ((["fail"], 2), (["fail", "pass", "fail"], 3)):
        for arguments in ((), SPLIT):
            ran = Ran({"suite": {"a": outcomes, "b": ["pass"]}}, *arguments)
            expect(ran.code == 101, ran)
            expect(ran.verdicts() == {"a": "failed"} and ran.ran["suite.a"] == runs, ran)
            expect("cargo test -p fixture --test suite -- --exact a" in ran.report, ran)
            expect("FLAKY" not in ran.report and "::warning" not in ran.annotations, ran)


def a_rerun_that_matches_no_test_is_a_failure():
    ran = Ran({"suite": {"a": ["fail misnamed", "pass"]}})
    expect(ran.code == 101 and ran.verdicts() == {"not a": "failed"}, ran)


def a_flaky_test_beside_a_failure_is_not_listed_as_one():
    ran = Ran({"suite": {"a": ["fail", "pass"], "b": ["fail"], "c": ["fail"]}})
    expect(ran.code == 101, ran)
    expect(ran.verdicts() == {"a": "flaky", "b": "failed", "c": "failed"}, ran)
    expect("cargo test -p fixture --test suite -- --exact b c\n" in ran.report, ran)
    expect(ran.report.index("FAILED") < ran.report.index("FLAKY"), ran)


def a_test_that_passes_after_a_hang_is_not_flaky():
    plan = {"suite": {"early": ["fail", "pass"], "stuck": ["hang", "pass"]},
            "healthy": {"c": ["pass"]}}
    ran = Ran(plan)
    expect(ran.code == 101 and "HUNG    fixture:suite" in ran.output, ran)
    expect("ok      fixture:healthy" in ran.output, ran)
    expect(ran.verdicts() == {"early": "failed", "stuck": "failed"}, ran)
    expect(ran.ran["suite.early"] == 1 and ran.ran["suite.stuck"] == 1, ran)
    expect("cargo test -p fixture --test suite -- --exact early stuck" in ran.report, ran)
    expect("fixture:suite" not in ran.times, ran)

    key = "fixture:suite::stuck"
    ran = Ran(plan, *SPLIT, times={key: 0.5})
    expect(ran.code == 101 and f"HUNG    {key}" in ran.output, ran)
    expect(ran.verdicts() == {"early": "flaky", "stuck": "failed"}, ran)
    expect(ran.times[key] == 0.5, ran)


def a_hang_libtest_never_named_reruns_the_whole_binary():
    ran = Ran({"suite": {"early": ["fail"], "stuck": ["silent hang"]}}, runner=RUNNER_ON_THE_CLOCK)
    expect(ran.code == 101, ran)
    expect("  cargo test -p fixture --test suite\n" in ran.report, ran)


def a_child_the_first_kill_missed_is_killed_too():
    # Ran finds nothing the runner started left behind.
    ran = Ran({"suite": {"a": ["hang"]}}, runner=RUNNER_WHOSE_KILL_MISSES_A_CHILD)
    expect(ran.code == 101 and ran.verdicts() == {"a": "failed"}, ran)


def a_job_starting_as_the_runner_is_stopped_is_stopped_with_it():
    with tempfile.TemporaryDirectory(prefix="muster-run-tests-") as directory:
        root = Path(directory)
        (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n')
        (root / "plan.json").write_text(json.dumps({"suite": {"a": ["hang"]}}))
        for name in ("cargo", "suite"):
            (root / name).symlink_to(FIXTURE)
        runner = subprocess.Popen(
            [sys.executable, "-c", RUNNER_STOPPED_AS_A_JOB_STARTS], cwd=root,
            env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "PYTHONPATH": str(TOOLS),
                 "PYTHONDONTWRITEBYTECODE": "1"},
            stdout=subprocess.DEVNULL)
        starting = root / "starting"
        job = None
        try:
            deadline = time.monotonic() + 60
            while not job:
                assert runner.poll() is None and time.monotonic() < deadline, "no job started"
                time.sleep(0.05)
                job = starting.exists() and starting.read_text()
            runner.terminate()
            assert runner.wait(timeout=60) == 128 + signal.SIGTERM
            with (root / "group.lock").open("w") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.killpg(int(job), signal.SIGKILL)
            raise AssertionError("a job outlived the runner that was starting it") from None
        finally:
            runner.kill()
            runner.wait()


def a_test_that_hangs_alone_is_a_failure():
    ran = Ran({"suite": {"a": ["fail", "hang"]}})
    expect(ran.code == 101 and ran.verdicts() == {"a": "failed"}, ran)


def a_binary_that_crashes_is_a_failure():
    ran = Ran({"suite": {"a": ["fail", "pass"], "b": ["crash", "pass"]}})
    expect(ran.code == 101 and ran.verdicts() == {None: "failed"}, ran)
    expect("  cargo test -p fixture --test suite\n" in ran.report, ran)
    ran = Ran({"suite": {"b": ["crash", "pass"]}}, *SPLIT)
    expect(ran.code == 0 and ran.verdicts() == {"b": "flaky"}, ran)


def a_list_libtest_did_not_print_is_not_believed():
    # A binary that stopped before its result, and one whose result counts more than was listed.
    ran = Ran({"suite": {"a": ["crash listing", "pass"]}})
    expect(ran.code == 101 and ran.verdicts() == {None: "failed"}, ran)
    ran = Ran({"suite": {"a": ["fail", "pass"], "b": ["fail unlisted", "pass"]}})
    expect(ran.code == 101 and ran.verdicts() == {None: "failed"}, ran)


def many_failures_are_not_run_again():
    names = [f"t{number}" for number in range(11)]
    ran = Ran({"suite": {name: ["fail", "pass"] for name in names}})
    expect(ran.code == 101 and set(ran.verdicts().values()) == {"failed"}, ran)
    expect(all(ran.ran[f"suite.{name}"] == 1 for name in names), ran)
    ran = Ran({"suite": {name: ["fail", "pass"] for name in names[:10]}})
    expect(ran.code == 0 and set(ran.verdicts().values()) == {"flaky"}, ran)


def a_run_of_no_tests_fails():
    ran = Ran({"suite": {}})
    expect(ran.code == 101 and "ran no tests" in ran.output, ran)
    ran = Ran({"suite": {}}, *SPLIT)
    expect(ran.code == 101 and "ran no tests" in ran.output, ran)


def a_slow_wait_is_reported_above_what_failed():
    ran = Ran({"suite": {"a": ["slow pass"], "b": ["fail", "pass"]}})
    expect(ran.code == 0 and "31.0 of 60 s  suite  a\n" in ran.report, ran)
    expect(ran.report.index("SLOW") < ran.report.index("FLAKY"), ran)


def the_waits_closest_to_timing_out_are_the_ones_reported():
    def wait(test, waited_ms, allowance_ms=60_000):
        return {"binary": "suite", "test": test, "waited_for": "it",
                "waited_ms": waited_ms, "allowance_ms": allowance_ms}

    waits = [wait(f"t{number}", 31_000 + number) for number in range(11)]
    # Less time than the others, and more of what it was allowed.
    waits += [wait("looked once", 1, 0), wait("short", 900, 1_000), wait("t5", 59_000), wait("t5", 32_000)]
    with tempfile.TemporaryDirectory(prefix="muster-run-tests-") as directory:
        record = Path(directory) / "slow-waits.jsonl"
        record.write_text("".join(json.dumps(wait) + "\n" for wait in waits))
        said = report(Path(directory) / "none.jsonl", record)
    named = [line.split()[-1] for line in said.splitlines() if " of " in line and " s  " in line]
    assert named == ["t5", "short", "t10", "t9", "t8", "t7", "t6", "t4", "t3", "t2"], said
    assert "59.0 of 60 s" in said and "and 2 more" in said, said


def only_a_package_asked_for_runs():
    plan = {"suite": {"a": ["pass"]}}
    ran = Ran(plan, "--package", "fixture", times={"other:suite": 5.0})
    expect(ran.code == 0 and ran.ran == {"suite.a": 1}, ran)
    expect(ran.times["other:suite"] == 5.0 and "fixture:suite" in ran.times, ran)
    ran = Ran(plan, "--package", "fixture", "--package", "misspelt")
    expect(ran.code != 0 and "misspelt" in ran.output and ran.ran == {}, ran)


def only_a_module_asked_for_runs_of_its_binary():
    plan = {"suite": {"a::x": ["pass"], "ab::x": ["pass"], "b::x": ["pass"]}, "healthy": {"c": ["pass"]}}
    ran = Ran(plan, *SPLIT, "--module", "fixture:suite::a", times={"fixture:suite::b::x": 5.0})
    expect(ran.code == 0 and ran.ran == {"suite.a::x": 1, "healthy.c": 1}, ran)
    expect(ran.times["fixture:suite::b::x"] == 5.0, ran)
    ran = Ran(plan, *SPLIT, "--module", "fixture:suite::a", "--module", "fixture:suite::gone")
    expect(ran.code != 0 and "fixture:suite::gone" in ran.output and ran.ran == {}, ran)


CHECKS = [
    a_green_run_leaves_no_record,
    a_job_cannot_reach_the_callers_muster_home,
    a_test_that_passes_alone_twice_is_flaky,
    a_test_that_fails_again_is_a_failure,
    a_rerun_that_matches_no_test_is_a_failure,
    a_flaky_test_beside_a_failure_is_not_listed_as_one,
    a_test_that_passes_after_a_hang_is_not_flaky,
    a_hang_libtest_never_named_reruns_the_whole_binary,
    a_child_the_first_kill_missed_is_killed_too,
    a_job_starting_as_the_runner_is_stopped_is_stopped_with_it,
    a_test_that_hangs_alone_is_a_failure,
    a_binary_that_crashes_is_a_failure,
    a_list_libtest_did_not_print_is_not_believed,
    many_failures_are_not_run_again,
    a_run_of_no_tests_fails,
    only_a_package_asked_for_runs,
    only_a_module_asked_for_runs_of_its_binary,
    a_slow_wait_is_reported_above_what_failed,
    the_waits_closest_to_timing_out_are_the_ones_reported,
]


if __name__ == "__main__":
    # Side by side, because most of a check's time is a hang waiting out its deadline.
    with ThreadPoolExecutor() as pool:
        for check in [pool.submit(check) for check in CHECKS]:
            check.result()
    print("Rust test runner: flaky, failed, hung, crashed and empty runs are told apart")
