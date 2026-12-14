#!/usr/bin/env python3
"""Run the workspace's Rust tests with their binaries side by side: what `cargo test --workspace
--no-fail-fast` runs, in a fraction of the time.

cargo runs one test binary at a time, so a gate spent most of its Rust suite waiting on the
longest binaries in turn, with cores idle. And a second `cargo test` beside the first waits on
the build directory's lock, so the binaries are run here directly, the way cargo runs them: from
their package's directory, with the variables cargo gives them.

A binary named with --split runs each of its tests in a process of its own. That is for the
seam's tests, which share one session per process and so take turns behind a lock
(`muster::testing::fresh_session`); one test to a process, nothing waits for it. And for the
longest binary, whose tests then fill whatever the others leave rather than running last on
threads of their own.

Every job runs whatever else fails, and a failing binary's output comes out in one piece. Then
each test that failed runs again alone, with nothing beside it. One that passes alone twice is
flaky; one that fails again, or that hung, has failed. The exit status is 101, cargo's, when a
test failed or when no test ran at all, and 0 when every failure was flaky. Every test that failed
either way is a line of JSON in the --failed-tests file, which tools/gate-report.py reads.

The runner keeps successful job times in target/gate/test-times.json. It starts the longest
jobs first and ends a job that exceeds three times its last good time or the deadline floor,
whichever is longer.

Usage: tools/run-tests.py [--jobs N] [--split PACKAGE:TARGET]... [--package NAME]...
                          [--module PACKAGE:TARGET::NAME]... [--failed-tests PATH] [--slow-waits PATH] [--starved]
"""

import argparse
import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import uuid
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

from failed_tests import (
    TEST_HANGS_SECONDS, Failure, failures_of_binary, record, run_again_alone, say_hung, tests_at_hang,
    tests_run,
)
from test_environment import test_environment

TIMES = Path("target/gate/test-times.json")
SHARD_COUNT = TIMES.parent / "shard-count.json"
OWNED = str(Path(__file__).resolve().parent / "run-tests-owned")
BINARY_FLOOR_SECONDS = 240
SPLIT_FLOOR_SECONDS = TEST_HANGS_SECONDS
DEADLINE_MULTIPLIER = 3
STARVED_MULTIPLIER = 4


class Binary:
    """One test executable, as `cargo test --no-run` built it."""

    def __init__(self, artifact):
        self.executable = artifact["executable"]
        self.target = artifact["target"]["name"]
        self.kind = artifact["target"]["kind"]
        self.manifest = Path(artifact["manifest_path"])
        with open(self.manifest, "rb") as manifest:
            self.package = tomllib.load(manifest)["package"]["name"]

    def key(self):
        return f"{self.package}:{self.target}"

    def rerun(self):
        """The arguments that make cargo run this binary alone."""
        if "test" in self.kind:
            which = f"--test {self.target}"
        elif "bin" in self.kind:
            which = f"--bin {self.target}"
        else:
            which = "--lib"
        return f"-p {self.package} {which}"

    def environment(self):
        # What cargo sets for a test it runs, so a test reads the same either way.
        return {
            **os.environ,
            "CARGO_MANIFEST_DIR": str(self.manifest.parent),
            "CARGO_PKG_NAME": self.package,
            "CARGO_CRATE_NAME": self.target.replace("-", "_"),
        }

    def tests(self, ignored):
        flags = ["--list", "--format", "terse"] + (["--ignored"] if ignored else [])
        with test_environment(self.environment()) as environment:
            listed = subprocess.run(
                [self.executable, *flags],
                cwd=self.manifest.parent,
                env=environment,
                capture_output=True,
                text=True,
                check=True,
            )
        lines = listed.stdout.splitlines()
        return [line[: -len(": test")] for line in lines if line.endswith(": test")]


class Job:
    """A binary run whole, one of its tests, or the doc tests."""

    def __init__(self, key, argv, cwd, env, binary, test=None):
        self.key = key
        self.argv = argv
        self.cwd = cwd
        self.env = env
        self.binary = binary
        self.test = test
        self.output = ""
        self.status = None
        self.passed = False
        self.timed_out = False
        self.started = 0.0
        self.ended = 0.0

    def group(self):
        """The binary this job is part of, which is what a line of the report is about."""
        return self.binary.key() if self.binary else self.key

    def cargo(self):
        return f"cargo test {self.binary.rerun()}" if self.binary else "cargo test --workspace --doc"

    def tests_run(self):
        return tests_run(self.output)


def parse_shard(spec):
    parts = spec.split("/")
    if len(parts) != 2:
        raise ValueError(f"invalid --shard {spec!r}; expected INDEX/TOTAL (e.g. 1/4)")
    try:
        index, total = int(parts[0]), int(parts[1])
    except ValueError as error:
        raise ValueError(f"invalid --shard {spec!r}; expected integers INDEX/TOTAL") from error
    if total < 1 or index < 1 or index > total:
        raise ValueError(f"invalid --shard {spec!r}; need 1 <= INDEX <= TOTAL")
    return index, total


def built_binaries(manifest=None):
    if manifest is not None:
        data = json.loads(manifest.read_text())
        built_root = Path(data["root"])
        if built_root != Path.cwd():
            print(
                f"run-tests: manifest was built in {built_root}, not {Path.cwd()}; "
                "compiled-in paths would not resolve",
                file=sys.stderr,
            )
            sys.exit(1)
        return [Binary(message) for message in data["binaries"]]
    built = subprocess.run(
        ["cargo", "test", "--workspace", "--no-run", "--message-format=json"],
        stdout=subprocess.PIPE,
        check=True,
        text=True,
        # Python would otherwise close the jobserver that limits how many compilers cargo starts.
        close_fds=False,
    )
    binaries = []
    for line in built.stdout.splitlines():
        message = json.loads(line)
        if (
            message.get("reason") == "compiler-artifact"
            and message.get("executable")
            and message["profile"]["test"]
        ):
            binaries.append(Binary(message))
    return binaries


def jobs_for(binaries, split, include_doc=True, modules=()):
    jobs = []
    found = set()
    for binary in binaries:
        if binary.key() in split:
            ignored = set(binary.tests(ignored=True))
            wanted = {module for module in modules if module.startswith(f"{binary.key()}::")}
            for test in binary.tests(ignored=False):
                within = {module for module in wanted if f"{binary.key()}::{test}".startswith(f"{module}::")}
                found |= within
                if wanted and not within:
                    continue
                if test in ignored:
                    continue
                argv = [binary.executable, "--exact", test]
                jobs.append(Job(f"{binary.key()}::{test}", argv, binary.manifest.parent,
                                binary.environment(), binary, test=test))
        else:
            jobs.append(Job(binary.key(), [binary.executable], binary.manifest.parent,
                            binary.environment(), binary))
    missing = set(modules) - found
    if missing:
        sys.exit(f"No split binary has tests in {', '.join(sorted(missing))}, so they cannot run.")
    if include_doc:
        # Doc tests only cargo can run, and nothing else here takes its lock.
        jobs.append(Job("doc", ["cargo", "test", "--workspace", "--doc", "--no-fail-fast"],
                        Path.cwd(), dict(os.environ), None))
    return jobs


def select_shard(jobs, shard):
    index, total = shard
    ordered = sorted(jobs, key=lambda job: job.key)
    selected = [job for i, job in enumerate(ordered) if i % total == index - 1]
    if not selected:
        print(f"run-tests: shard {index}/{total} selected zero jobs from {len(ordered)}", file=sys.stderr)
        sys.exit(1)
    return selected


def write_shard_count(shard, passed, jobs_count):
    SHARD_COUNT.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "suite": "macos",
        "shard": shard[0],
        "total": shard[1],
        "passed": passed,
        "jobs": jobs_count,
    }
    SHARD_COUNT.write_text(json.dumps(payload, indent=1, sort_keys=True) + "\n")


def known_times():
    try:
        known = json.loads(TIMES.read_text())
    except (OSError, ValueError):
        return {}
    if not isinstance(known, dict):
        return {}
    return {
        key: seconds for key, seconds in known.items()
        if type(seconds) in (int, float) and 0 <= seconds <= sys.float_info.max / DEADLINE_MULTIPLIER
    }


def save_times(times):
    TIMES.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=TIMES.parent) as directory:
        temporary = Path(directory) / TIMES.name
        temporary.write_text(json.dumps(times, indent=1, sort_keys=True))
        temporary.replace(TIMES)


def by_longest_known(jobs, known):
    # A job never timed goes first among the whole binaries, since an unknown binary is the
    # likelier long one; one of many split tests is short either way.
    def expected(job):
        if job.key in known:
            return known[job.key]
        return 1.0 if job.test is not None else 1e9
    return sorted(jobs, key=expected, reverse=True)


def deadline_seconds(job, known):
    floor_seconds = SPLIT_FLOOR_SECONDS if job.test is not None else BINARY_FLOOR_SECONDS
    return max(floor_seconds, DEADLINE_MULTIPLIER * known.get(job.key, 0))


RUNNING = set()
# Held while a job starts, so that each is in RUNNING from the moment it exists, and by
# stop_everything until this process is gone, so that nothing starts after it has looked.
RUNNING_LOCK = threading.Lock()
GROUP_GONE_SECONDS = 5
STOPPED_BY = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


def kill_groups(processes):
    """Kills the group each of `processes` leads, again and again until nothing is left in any.

    Once is not enough on macOS: a child being forked as the signal goes out joins the group after
    it, and lives on."""
    deadline = time.monotonic() + GROUP_GONE_SECONDS
    left = set(processes)
    while left := {process for process in left if signalled(process)}:
        if time.monotonic() > deadline:
            say_left(left)
            return
        time.sleep(0.01)


def signalled(process):
    """Kills the group `process` leads, if there is still anything in it."""
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        return False
    except PermissionError:
        # macOS's answer for a group whose only processes have ended and not been waited for.
        pass
    process.poll()
    return True


def say_left(processes):
    groups = {str(process.pid) for process in processes}
    listed = subprocess.run(["ps", "-axo", "pgid=,pid=,stat=,command="], stdout=subprocess.PIPE, text=True)
    members = [line for line in listed.stdout.splitlines() if line.split(None, 1)[0] in groups]
    print(f"run-tests: still running {GROUP_GONE_SECONDS} s after being killed, by group, pid and state. "
          "They hold whatever files and ports their test opened; a state of U or D is waiting on the "
          "disk or a device.\n" + "\n".join(members), file=sys.stderr, flush=True)


def run(job, timeout_seconds):
    job.started = time.monotonic()
    # A file rather than a pipe, and the process waited for rather than the pipe's end: a test
    # that leaves a child behind leaves it holding whatever its output was, and a pipe would
    # keep this job open until that child ended. cargo waits for the binary alone, too.
    with tempfile.TemporaryFile() as output, test_environment(job.env) as environment:
        # A process group of its own, so a ^C at the terminal reaches only this runner, and
        # stopping it ends the job's whole group. A test killed part way never stops its daemons
        # itself; they stop because OWNED names the job's pid to every daemon its tests start,
        # and the harness keeps them out of this group so they live long enough to end their
        # panes.
        with RUNNING_LOCK:
            process = subprocess.Popen([OWNED, *job.argv], cwd=job.cwd, env=environment, stdout=output,
                                       stderr=subprocess.STDOUT, process_group=0,
                                       # The jobserver is for cargo, which the doc tests are. A test
                                       # binary's daemons would hold it.
                                       close_fds=job.binary is not None)
            RUNNING.add(process)
        try:
            process.wait(timeout=timeout_seconds)
        except subprocess.TimeoutExpired:
            job.timed_out = True
            kill_groups([process])
            process.wait()
        finally:
            with RUNNING_LOCK:
                RUNNING.discard(process)
        output.seek(0)
        job.output = output.read().decode(errors="replace")
    job.status = process.returncode
    job.passed = not job.timed_out and job.status == 0
    job.ended = time.monotonic()
    return job


def stop_everything(signum, _frame):
    """Ends what is running and leaves at once: an orderly exit would wait for the pool, which
    starts every job still queued."""
    # A second one would interrupt this on its own thread, and wait here for the lock for good.
    for stopping in STOPPED_BY:
        signal.signal(stopping, signal.SIG_IGN)
    with RUNNING_LOCK:
        kill_groups(RUNNING)
        os._exit(128 + signum)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    # Past the cores, because these tests mostly wait. On a ten-core Mac twenty-four at once took a
    # third less time than fifteen. Thirty-two took little less again, and needs a third more memory.
    parser.add_argument("--jobs", type=int, default=(os.cpu_count() or 4) * 12 // 5,
                        help="how many jobs run at once (default: 2.4 per core)")
    parser.add_argument("--split", action="append", default=[], metavar="PACKAGE:TARGET",
                        help="run each test of this binary in a process of its own")
    parser.add_argument("--package", action="append", default=[], metavar="NAME",
                        help="run only this package's tests (default: every package's)")
    parser.add_argument("--module", action="append", default=[], metavar="PACKAGE:TARGET::NAME",
                        help="of this split binary, run only this module's tests (default: every module's)")
    parser.add_argument("--failed-tests", type=Path, metavar="PATH",
                        default=TIMES.parent / f"failed-tests-{uuid.uuid4()}.jsonl",
                        help="where the tests that failed are recorded, one JSON object a line")
    parser.add_argument("--slow-waits", type=Path, metavar="PATH",
                        help="where tests record the waits that came close to timing out")
    parser.add_argument("--manifest", type=Path, metavar="PATH",
                        help="read prebuilt test binary metadata JSON instead of running cargo (skips doc tests)")
    parser.add_argument("--shard", metavar="INDEX/TOTAL",
                        help="run deterministic shard INDEX/TOTAL (1-based) and write target/gate/shard-count.json")
    parser.add_argument("--starved", action="store_true",
                        help="for tools/stress.py: allow each job four times as long, run nothing "
                             "again, and keep no times")
    arguments = parser.parse_args()
    shard = None
    if arguments.shard is not None:
        try:
            shard = parse_shard(arguments.shard)
        except ValueError as error:
            print(f"run-tests: {error}", file=sys.stderr)
            sys.exit(2)
    if arguments.slow_waits:
        arguments.slow_waits.parent.mkdir(parents=True, exist_ok=True)
        # Absolute, because each test runs in its package's directory.
        os.environ["MUSTER_SLOW_WAITS"] = str(arguments.slow_waits.absolute())
    # Each job's group is its own, so a ^C at the terminal reaches only this process.
    for stopping in STOPPED_BY:
        signal.signal(stopping, stop_everything)

    began = time.monotonic()
    binaries = built_binaries(arguments.manifest)
    unknown = set(arguments.package) - {binary.package for binary in binaries}
    if unknown:
        sys.exit(f"No package is called {', '.join(sorted(unknown))}, so its tests cannot run.")
    if arguments.package:
        binaries = [binary for binary in binaries if binary.package in arguments.package]
    known = known_times()
    jobs = jobs_for(binaries, set(arguments.split), include_doc=arguments.manifest is None,
                    modules=arguments.module)
    if shard is not None:
        jobs = select_shard(jobs, shard)
    jobs = by_longest_known(jobs, known)
    if shard is not None:
        print(f"{len(jobs)} jobs (shard {shard[0]}/{shard[1]}) from {len(binaries)} test binaries, "
              f"{arguments.jobs} at a time", flush=True)
    else:
        print(f"{len(jobs)} jobs from {len(binaries)} test binaries and the doc tests, "
              f"{arguments.jobs} at a time", flush=True)

    # Per binary: how many of its jobs are still to finish, and the ones that have.
    remaining = {}
    for job in jobs:
        remaining[job.group()] = remaining.get(job.group(), 0) + 1
    finished = {group: [] for group in remaining}
    failures = []
    ran = 0
    # A run of every package forgets the tests that are gone; a run of a few cannot tell.
    times = {job.key: known[job.key] for job in jobs if job.key in known}
    if arguments.package or arguments.module or shard is not None:
        times = known
    patience = STARVED_MULTIPLIER if arguments.starved else 1
    with ThreadPoolExecutor(max_workers=arguments.jobs) as pool:
        for future in as_completed([
            pool.submit(run, job, patience * deadline_seconds(job, known)) for job in jobs
        ]):
            job = future.result()
            ran += job.tests_run()
            failures += failures_of(job)
            if job.passed:
                times[job.key] = round(job.ended - job.started, 2)
            if job.timed_out:
                running = tests_at_hang(job.output)[0] if job.test is None else []
                say_hung(job.key, job.ended - job.started, running)
            finished[job.group()].append(job)
            remaining[job.group()] -= 1
            if remaining[job.group()] == 0:
                report(job.group(), finished[job.group()])

    if not arguments.starved:
        save_times(times)
        run_again_alone(failures, lambda failure: passes_alone(failure, known))
    record(failures, arguments.failed_tests)
    wall = time.monotonic() - began
    failed = [failure for failure in failures if not failure.flaky]
    flaky = len(failures) - len(failed)
    if failed:
        binaries = sorted({failure.run.group() for failure in failed})
        print(f"\n{len(failed)} failed and {flaky} flaky, in {wall:.1f}s: "
              + ", ".join(binaries), flush=True)
        sys.exit(101)
    # A split test that crashed before libtest printed its summary was still run if rerunning
    # it alone ruled it flaky; count it so shard accounting agrees with discovery.
    ran += sum(
        1 for failure in failures
        if failure.flaky and failure.run.test is not None and failure.run.tests_run() == 0
    )
    if ran == 0 and not failures:
        print(f"\nran no tests, in {wall:.1f}s. An empty run proves nothing, so it fails.", flush=True)
        sys.exit(101)
    if shard is not None:
        write_shard_count(shard, ran, len(jobs))
    if flaky:
        print(f"\nno test failed, and {flaky} flaky, in {wall:.1f}s", flush=True)
        return
    print(f"\nevery test binary passed, in {wall:.1f}s", flush=True)


def failures_of(job):
    if job.passed:
        return []
    if job.binary is not None and job.test is None:
        return failures_of_binary(job, job.status)
    return [Failure(job, job.test)]


def passes_alone(failure, known):
    job = failure.run
    alone = Job(job.key, [job.binary.executable, "--exact", failure.test], job.cwd, job.env,
                job.binary, test=failure.test)
    # On a thread of its own: a signal interrupts this one, and stop_everything would wait here for
    # the lock that `run` held.
    with ThreadPoolExecutor(max_workers=1) as pool:
        pool.submit(run, alone, deadline_seconds(job, known)).result()
    # libtest passes a run that matched no test, which would call a real failure flaky.
    return alone.passed and alone.tests_run() == 1


def report(key, jobs):
    """Says how a binary did once its last job ends: one line, and all of a failure's output."""
    # From its first job's start to its last one's end, which for a split binary is not the
    # sum of its tests.
    seconds = max(job.ended for job in jobs) - min(job.started for job in jobs)
    count = f"{len(jobs)} tests, " if len(jobs) > 1 else ""
    failures = [job for job in jobs if not job.passed]
    if not failures:
        print(f"  ok      {key}  ({count}{seconds:.1f}s)", flush=True)
        return
    print(f"  FAILED  {key}  ({count}{len(failures)} failed, {seconds:.1f}s)\n", flush=True)
    for job in failures:
        print(job.output, flush=True)


if __name__ == "__main__":
    main()
