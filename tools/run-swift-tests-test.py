#!/usr/bin/env python3
"""Run the Swift tests' runner against a stand-in `swift`, and the report it feeds.

The stand-in writes the event stream Swift Testing does. It takes its results from `plan.json`: for
every test, how it ends the first time it runs, the second, and so on, the last one repeating. Under
the name `sample` it stands in for macOS's tool, and says what `stacks.txt` holds.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
CORE_PANIC = "zeno: the core panicked answering a request, so this one went unanswered."
PANIC_REASON = "a run log detail has the reserved key truncated"

SWIFT = f"""\
#!{sys.executable}
import json, os, re, signal, sys, time
from pathlib import Path

arguments = sys.argv[1:]
if Path(sys.argv[0]).name == "sample":
    with open("sampled.txt", "a") as sampled:
        sampled.write(arguments[0] + "\\n")
    Path(arguments[arguments.index("-file") + 1]).write_text(Path("stacks.txt").read_text())
    sys.exit()
plan = json.loads(Path("plan.json").read_text())
pattern = arguments[arguments.index("--filter") + 1] if "--filter" in arguments else ""
stream = open(arguments[arguments.index("--event-stream-output-path") + 1], "w", buffering=1)
with open("ran.txt", "a") as ran:
    ran.write("\\t".join(arguments[:arguments.index("--event-stream-output-path")]) + "\\n")

def event(kind, test=None, **more):
    payload = {{"kind": kind, **more, **({{"testID": test}} if test else {{}})}}
    stream.write(json.dumps({{"kind": "event", "version": 0, "payload": payload}}) + "\\n")

event("runStarted")
event("testStarted", "Tests.Suite")
failed = False
for number, test in enumerate(plan):
    if not re.search(pattern, test):
        continue
    ran = Path(f"{{number}}.ran")
    times = len(ran.read_text()) if ran.exists() else 0
    ran.write_text("x" * (times + 1))
    ended = plan[test][min(times, len(plan[test]) - 1)]
    event("testStarted", test)
    if ended == "crash":
        stream.write('{{"kind": "eve')
        stream.flush()
        os.kill(os.getpid(), signal.SIGKILL)
    if ended == "unfinished":
        continue
    if ended == "slow":
        time.sleep(1.5)
    if ended == "hang":
        # As swift test runs the tests in a program of its own, in a process group of its own.
        if os.fork() == 0:
            os.setpgid(0, 0)
            Path("child.txt").write_text(str(os.getpid()))
            time.sleep(60)
            os._exit(0)
        time.sleep(60)
    if ended == "core panic":
        print("thread '<unnamed>' panicked at crates/zeno-seam/src/lib.rs:7:5:", file=sys.stderr)
        print({PANIC_REASON!r}, file=sys.stderr)
        print({CORE_PANIC!r}, file=sys.stderr)
    if ended == "probe home":
        home = Path(os.environ["ZENO_HOME"])
        saw_live_home = (home / "config.toml").exists()
        (home / "written").touch()
        if saw_live_home or "ZENO_CONFIG" in os.environ or "ZENO_DAEMON_SOCKET" in os.environ:
            ended = "fail"
    if ended == "probe sheet" and "ZENO_UI_SHEET" in os.environ:
        ended = "fail"
    if ended == "fail":
        failed = True
        print(f"{{test}} said why", flush=True)
        event("issueRecorded", test, messages=[{{"symbol": "fail", "text": f"{{test}} was wrong"}}], issue={{
            "isKnown": False, "_severity": "error", "sourceLocation": {{"fileID": "Tests/A.swift", "line": 4}}}})
    elif ended == "known":
        event("issueRecorded", test, issue={{"isKnown": True, "_severity": "error"}})
    elif ended == "warn":
        event("issueRecorded", test, issue={{"isKnown": False, "_severity": "warning"}})
    event("testEnded", test)
if plan.get("nameless") and not pattern:
    failed = True
    event("issueRecorded", issue={{"isKnown": False}})
event("runEnded")
sys.exit(failed)
"""

# `runner SECONDS -- COMMAND...`, which starts the command once that time has passed, or for any but
# the first, HELD_AGAIN_FOR_SECONDS where that is set.
RUNNER = """\
#!/bin/sh
seconds="$1"
[ -e held.txt ] && seconds="${HELD_AGAIN_FOR_SECONDS:-$seconds}"
echo "$3 $4" >> held.txt
sleep "$seconds"
shift 2
exec "$@"
"""

PLAIN = "Tests.plain()/A.swift:3:2"
LONGER = "Tests.plainer()/A.swift:5:2"
NESTED = "Tests.Suite/Nested/many(number:_:)/B+C.swift:14:6"
# A hang is noticed soon.
IMPATIENT = 'runner = __import__("run-swift-tests"); runner.TEST_HANGS_SECONDS = 3; runner.RUNNER_HOLDS_SECONDS = 9; runner.main()'


class Ran:
    def __init__(self, plan, *, swift, before=None, impatient=False, stacks="", held_for_seconds=None,
                 held_again_for_seconds=None):
        with tempfile.TemporaryDirectory(prefix="zeno-run-swift-tests-") as directory:
            root = Path(directory)
            live_home = root / "live-home"
            live_home.mkdir()
            (live_home / "config.toml").write_text("# caller's config\n")
            (root / "plan.json").write_text(json.dumps(plan))
            (root / "stacks.txt").write_text(stacks)
            record = root / "failed.jsonl"
            if before:
                record.write_text(json.dumps(before) + "\n")
            runner = [sys.executable, "-c", IMPATIENT] if impatient else [sys.executable, TOOLS / "run-swift-tests.py"]
            env = {**os.environ, "PATH": f"{swift}:{os.environ['PATH']}", "PYTHONPATH": str(TOOLS),
                   "PYTHONDONTWRITEBYTECODE": "1", "ZENO_HOME": str(live_home),
                   "ZENO_CONFIG": str(live_home / "config.toml"),
                   "ZENO_DAEMON_SOCKET": str(live_home / "live.sock"),
                   "ZENO_UI_SHEET": str(root / "contact-sheet.png")}
            env.pop("GITHUB_ACTIONS", None)
            runner_setting = "" if held_for_seconds is None else f"runner {held_for_seconds} --"
            env |= {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "zeno.swift-runner",
                    "GIT_CONFIG_VALUE_0": runner_setting}
            if held_again_for_seconds is not None:
                env["HELD_AGAIN_FOR_SECONDS"] = str(held_again_for_seconds)
            ran = subprocess.run([*runner, "--failed-tests", record], cwd=root, env=env, text=True,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=50)
            self.code, self.output = ran.returncode, ran.stdout
            self.live_home_touched = (live_home / "written").exists()
            self.failed = [json.loads(line) for line in record.read_text().splitlines()] if record.exists() else []
            self.report = subprocess.run(
                [sys.executable, TOOLS / "gate-report.py", "--failed-tests", record], env=env, text=True,
                check=True, stdout=subprocess.PIPE).stdout
            self.runs = [line.split("\t") for line in (root / "ran.txt").read_text().splitlines()]
            held = root / "held.txt"
            self.held = held.read_text().splitlines() if held.exists() else []
            child, sampled = root / "child.txt", root / "sampled.txt"
            self.child = int(child.read_text()) if child.exists() else None
            self.sampled = [int(pid) for pid in sampled.read_text().split()] if sampled.exists() else []

    def verdicts(self):
        return {failure["test"]: failure["verdict"] for failure in self.failed}


def expect(holds, ran):
    assert holds, f"exit {ran.code}, {ran.verdicts()}, {ran.runs}\n{ran.output}\n--- report\n{ran.report}"


def a_green_run_records_nothing(swift):
    ran = Ran({PLAIN: ["pass"], NESTED: ["known"], LONGER: ["warn"]}, swift=swift)
    expect(ran.code == 0 and ran.failed == [] and ran.runs == [["test"]] and ran.report == "", ran)


def a_swift_run_cannot_reach_the_callers_zeno_home(swift):
    ran = Ran({PLAIN: ["probe home"]}, swift=swift)
    expect(ran.code == 0 and ran.runs == [["test"]] and not ran.live_home_touched, ran)


def an_exported_contact_sheet_path_does_not_reach_the_tests(swift):
    ran = Ran({PLAIN: ["probe sheet"]}, swift=swift)
    expect(ran.code == 0 and ran.runs == [["test"]], ran)


def a_runner_starts_every_swift_test_and_may_hold_it_back(swift):
    ran = Ran({PLAIN: ["fail", "pass"]}, swift=swift, impatient=True, held_for_seconds=5)
    expect(ran.code == 0 and ran.verdicts() == {PLAIN: "flaky"}, ran)
    expect(len(ran.runs) == 3 and ran.held == ["swift test"] * 3, ran)


def a_retry_its_runner_never_starts_is_ended(swift):
    ran = Ran({PLAIN: ["fail", "pass"]}, swift=swift, impatient=True, held_for_seconds=2, held_again_for_seconds=60)
    expect(ran.code == 1 and ran.verdicts() == {PLAIN: "failed"} and len(ran.runs) == 1, ran)
    expect(f"{PLAIN} did not start within 9 seconds" in ran.output, ran)
    expect("still be waiting" in ran.output and "stalled" in ran.output, ran)


def a_core_panic_fails_an_otherwise_green_run(swift):
    ran = Ran({PLAIN: ["core panic"]}, swift=swift)
    expect(ran.code == 1 and ran.verdicts() == {None: "failed"} and ran.runs == [["test"]], ran)
    expect(CORE_PANIC in ran.output and PANIC_REASON in ran.output, ran)
    expect(CORE_PANIC in ran.failed[0]["output"] and PANIC_REASON in ran.failed[0]["output"], ran)


def a_core_panic_on_retry_is_a_failure(swift):
    ran = Ran({PLAIN: ["fail", "core panic", "pass"]}, swift=swift)
    expect(ran.code == 1 and ran.verdicts() == {PLAIN: "failed"} and len(ran.runs) == 2, ran)
    expect(CORE_PANIC in ran.output and PANIC_REASON in ran.failed[0]["output"], ran)


def a_test_that_passes_alone_twice_is_flaky(swift):
    ran = Ran({PLAIN: ["pass"], LONGER: ["pass"], NESTED: ["fail", "pass"]}, swift=swift)
    expect(ran.code == 0 and ran.verdicts() == {NESTED: "flaky"}, ran)
    expect(len(ran.runs) == 3 and all("--skip-build" in run for run in ran.runs[1:]), ran)
    expect(f"{NESTED} said why" in ran.output, ran)
    expect(ran.failed[0]["output"] == f"Tests/A.swift:4: {NESTED} was wrong", ran)
    expect("FLAKY: 1 test" in ran.report and f"  Swift  {NESTED}\n" in ran.report, ran)


def a_test_that_fails_again_has_failed(swift):
    for outcomes in (["fail"], ["fail", "pass", "fail"]):
        ran = Ran({PLAIN: outcomes, LONGER: ["pass"], NESTED: ["fail", "pass"]}, swift=swift)
        expect(ran.code == 1 and ran.verdicts() == {PLAIN: "failed", NESTED: "flaky"}, ran)
    # The report's command still finds a test whose line has moved.
    command = re.search(r"swift test --filter '(.+)'\n", ran.report)
    expect(command and re.search(command[1], PLAIN.replace(":3:", ":9:")), ran)
    expect(not re.search(command[1], LONGER), ran)
    ran = Ran({PLAIN: ["fail"], NESTED: ["fail"]}, swift=swift)
    expect(len(re.findall("--filter ", ran.report)) == 2, ran)


def a_failure_that_cannot_be_run_alone_has_failed(swift):
    ran = Ran({PLAIN: ["fail", "pass"], LONGER: ["crash", "pass"]}, swift=swift)
    expect(ran.code == 1 and ran.verdicts() == {None: "failed"} and "  swift test\n" in ran.report, ran)
    ran = Ran({PLAIN: ["pass"], "nameless": ["pass"]}, swift=swift)
    expect(ran.code == 1 and ran.verdicts() == {None: "failed"}, ran)
    # A suite's own failure: running its tests would not run it alone.
    ran = Ran({"Tests.Suite": ["fail", "pass"]}, swift=swift)
    expect(ran.code == 1 and ran.verdicts() == {"Tests.Suite": "failed"}, ran)
    many = {f"Tests.test{number}()/A.swift:{number}:2": ["fail", "pass"] for number in range(11)}
    ran = Ran(many, swift=swift)
    expect(ran.code == 1 and set(ran.verdicts().values()) == {"failed"} and len(ran.runs) == 1, ran)


def a_test_that_hangs_or_crashes_alone_has_failed(swift):
    ran = Ran({PLAIN: ["fail", "hang"]}, swift=swift, impatient=True)
    expect(ran.code == 1 and ran.verdicts() == {PLAIN: "failed"}, ran)
    ran = Ran({PLAIN: ["fail", "crash"]}, swift=swift)
    expect(ran.code == 1 and ran.verdicts() == {PLAIN: "failed"}, ran)


def a_run_that_hangs_is_ended(swift):
    ran = Ran({PLAIN: ["pass"], LONGER: ["fail", "pass"], NESTED: ["hang", "pass"]}, swift=swift, impatient=True)
    expect(ran.code == 1 and ran.verdicts() == {LONGER: "failed", NESTED: "failed"} and len(ran.runs) == 1, ran)
    expect(all(failure["hung"] for failure in ran.failed) and f"{LONGER} said why" in ran.output, ran)
    expect(re.search(rf"^  HUNG    Swift after [\d.]+s \({re.escape(NESTED)}\)$", ran.output, re.MULTILINE), ran)
    expect(ran.sampled == [ran.child] and is_gone(ran.child), ran)


def the_stacks_tell_which_of_many_hung(swift):
    many = {f"Tests.test{number}()/A.swift:{number}:2": ["unfinished"] for number in range(20)}
    stacks = "Call graph:\n  810 closure #1 in Nested.many(number:_:)  (in Tests)\n\nBinary Images:\n test3() \n"
    ran = Ran({**many, NESTED: ["hang"]}, swift=swift, impatient=True, stacks=stacks)
    expect(ran.code == 1 and ran.verdicts() == {NESTED: "failed"}, ran)
    expect("closure #1 in Nested.many" in ran.failed[0]["output"], ran)
    ran = Ran({**many, NESTED: ["hang"]}, swift=swift, impatient=True)
    expect(ran.code == 1 and ran.verdicts() == {None: "failed"} and "21 tests were in progress" in ran.output, ran)


def a_run_that_is_only_slow_is_not_ended(swift):
    slow = {f"Tests.test{number}()/A.swift:{number}:2": ["slow"] for number in range(4)}
    ran = Ran(slow, swift=swift, impatient=True)
    expect(ran.code == 0 and ran.failed == [] and "HUNG" not in ran.output, ran)


def is_gone(pid):
    # Killed, it is there until launchd takes it.
    for _ in range(100):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        time.sleep(0.05)
    return False


def what_the_rust_run_recorded_is_kept(swift):
    rust = {"verdict": "failed", "binary": "a:b", "test": "rust_test", "cargo": "cargo test -p a --test b"}
    ran = Ran({PLAIN: ["fail", "pass"]}, swift=swift, before=rust)
    expect(ran.verdicts() == {"rust_test": "failed", PLAIN: "flaky"}, ran)
    expect("cargo test -p a --test b -- --exact rust_test\n" in ran.report, ran)


CHECKS = [
    a_green_run_records_nothing,
    a_swift_run_cannot_reach_the_callers_zeno_home,
    an_exported_contact_sheet_path_does_not_reach_the_tests,
    a_runner_starts_every_swift_test_and_may_hold_it_back,
    a_retry_its_runner_never_starts_is_ended,
    a_core_panic_fails_an_otherwise_green_run,
    a_core_panic_on_retry_is_a_failure,
    a_test_that_passes_alone_twice_is_flaky,
    a_test_that_fails_again_has_failed,
    a_failure_that_cannot_be_run_alone_has_failed,
    a_test_that_hangs_or_crashes_alone_has_failed,
    a_run_that_hangs_is_ended,
    the_stacks_tell_which_of_many_hung,
    a_run_that_is_only_slow_is_not_ended,
    what_the_rust_run_recorded_is_kept,
]


def main():
    # One stand-in for every check, because macOS checks an executable file the first time it runs.
    with tempfile.TemporaryDirectory(prefix="zeno-swift-") as swift, ThreadPoolExecutor() as pool:
        for name, body in (("swift", SWIFT), ("runner", RUNNER)):
            Path(swift, name).write_text(body)
            Path(swift, name).chmod(0o755)
        Path(swift, "sample").symlink_to("swift")
        for check in [pool.submit(check, swift) for check in CHECKS]:
            check.result()
    print("Swift test runner: flaky, failed, hung and crashed tests are told apart")


if __name__ == "__main__":
    main()
