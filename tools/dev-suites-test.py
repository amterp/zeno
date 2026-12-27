#!/usr/bin/env python3
"""Run dev's test phase with stand-ins for cargo, swift and the tools it calls.

Holds the phase to running both suites and every check whatever fails, and to saying all of what
failed at the end of a red run. And holds --changed to running what was chosen and no more.
"""

import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

TOOLS = (
    "launch-time", "gate-tests", "corpus-lint", "test-mods", "licenses", "run-tests", "run-swift-tests",
    "gate-report",
)

# Says it ran, then fails if the run was told to fail it. `FAILING` names tools and commands as
# they appear in `ran.txt`.
PYTHON_STUB = """\
import os, sys
told = [argument for argument in sys.argv if argument.startswith(("--package", "--module", "tools/a-"))]
with open("ran.txt", "a") as ran:
    ran.write(" ".join(["{name}", *told]) + "\\n")
if "{name}" == "launch-time":
    print("starting a program: measured")
    if os.environ["SLOW_LAUNCH"]:
        print("This machine is slow to start programs.")
sys.exit("{name}" in os.environ["FAILING"].split(","))
"""
COMMAND_STUB = """\
#!/bin/sh
echo "$(basename "$0") $*" >> ran.txt
case "$*" in
  *--ignored) [ "$FAILING" != "an ignored test" ] || echo "an_ignored_test: test" ;;
  *list*) [ "$FAILING" = "no tests" ] || echo "a_test: test" ;;
esac
case ",$FAILING," in
  *",$(basename "$0") $*,"*) exit 1 ;;
esac
"""

# One copy for every check: macOS scans a new executable before it first runs it, one at a time.
COMMANDS = tempfile.TemporaryDirectory(prefix="zeno-dev-suites-commands-")
# The runner starts what it is given only in the home that tools/test_environment.py makes.
RUNNER_STUB = """\
#!/bin/sh
echo "runner $*" >> ran.txt
case "$ZENO_HOME" in /tmp/zeno-test-home-*) ;; *) exit 1 ;; esac
shift
exec "$@"
"""
for name, body in (("cargo", COMMAND_STUB), ("swift", COMMAND_STUB), ("runner", RUNNER_STUB)):
    Path(COMMANDS.name, name).write_text(body)
    Path(COMMANDS.name, name).chmod(0o755)


class Ran:
    def __init__(self, *failing, slow_launch=False, skip_rust_suite=False, chosen=None, runner=""):
        source = (REPO / "dev").read_text()
        # Every constant and function, and then only the test phase itself.
        above = source[source.index("MINIMUM_MACOS = ") : source.index("// The contract tier is opt-in")]
        phase = source[
            source.index('if test:\n    announce("test")\n') : source.index('if contract:\n    announce(')
        ]
        with tempfile.TemporaryDirectory(prefix="zeno-dev-suites-") as directory:
            root = Path(directory)
            (root / "tools").mkdir()
            (root / "tools/test_environment.py").symlink_to(REPO / "tools/test_environment.py")
            (root / "target/gate").mkdir(parents=True)
            for name in TOOLS:
                (root / "tools" / f"{name}.py").write_text(PYTHON_STUB.format(name=name))
            (root / "chosen.json").write_text(json.dumps(chosen))
            script = root / "phase.rad"
            skip_val = "true" if skip_rust_suite else "false"
            script.write_text(
                above
                + f"\nSKIPPED_SUITES = []\ntest = true\nskip_rust_suite = {skip_val}\nfast_cores = 8\nload1 = 1.0\n"
                + 'chosen = parse_json(read_file("chosen.json").content)\n'
                + phase
                + '\nprint("REACHED THE NEXT STEP")\n'
            )
            result = subprocess.run(
                ["rad", str(script)],
                cwd=root,
                env={
                    **os.environ,
                    "PATH": f"{COMMANDS.name}:{os.environ['PATH']}",
                    "FAILING": ",".join(failing),
                    "SLOW_LAUNCH": "1" if slow_launch else "",
                    "GIT_CONFIG_COUNT": "1",
                    "GIT_CONFIG_KEY_0": "zeno.swift-runner",
                    "GIT_CONFIG_VALUE_0": runner,
                },
                text=True,
                capture_output=True,
                timeout=180,
            )
            self.code = result.returncode
            self.stdout = result.stdout
            self.stderr = result.stderr
            self.ran = (root / "ran.txt").read_text().splitlines()
        lines = [line for line in self.stderr.splitlines() if line.strip()]
        self.verdict = lines[-1] if lines else ""
        self.went_on = "REACHED THE NEXT STEP" in self.stdout


def expect(holds, ran):
    assert holds, f"exit {ran.code}\n{ran.ran}\n{ran.stdout}\n--- stderr\n{ran.stderr}"


def a_green_phase_goes_on():
    ran = Ran()
    expect(ran.code == 0 and ran.went_on, ran)
    expect("run-tests" in ran.ran and "run-swift-tests" in ran.ran and "gate-tests" in ran.ran, ran)


def a_red_rust_suite_still_runs_the_swift_suite():
    ran = Ran("run-tests")
    expect(ran.code == 1 and not ran.went_on, ran)
    expect("run-swift-tests" in ran.ran, ran)
    expect("failed: the Rust suite" in ran.verdict and "Swift" not in ran.verdict, ran)
    expect(ran.ran[-1] == "gate-report", ran)


def a_red_run_says_everything_that_failed():
    ran = Ran("licenses", "run-tests", "run-swift-tests")
    expect(ran.code == 1 and not ran.went_on, ran)
    expect("failed: the license check, the Rust suite, the Swift suite" in ran.verdict, ran)


def a_check_that_fails_stops_neither_suite():
    for check in ("gate-tests", "corpus-lint", "test-mods", "licenses"):
        ran = Ran(check)
        expect(ran.code == 1 and not ran.went_on, ran)
        expect("run-tests" in ran.ran and "run-swift-tests" in ran.ran, ran)


def rust_that_does_not_compile_still_runs_the_swift_suite():
    ran = Ran("cargo test --workspace -- --list")
    expect(ran.code == 1 and "Rust test discovery" in ran.verdict, ran)
    expect("run-tests" not in ran.ran and "run-swift-tests" in ran.ran, ran)


def an_empty_suite_fails():
    ran = Ran("no tests")
    expect(ran.code == 1, ran)
    expect("the Rust suite, which is empty" in ran.verdict, ran)
    expect("the Swift suite, which is empty" in ran.verdict, ran)


def a_slow_launch_is_said_first_and_again_in_a_red_run():
    slow = "slow to start programs"
    ran = Ran(slow_launch=True)
    expect(ran.code == 0 and ran.ran[0] == "launch-time", ran)
    expect(slow in ran.stdout and slow not in ran.stderr, ran)
    ran = Ran("run-tests", slow_launch=True)
    expect(ran.code == 1 and slow in ran.stdout and slow in ran.stderr, ran)
    ran = Ran("run-tests")
    expect(ran.code == 1 and slow not in ran.stdout + ran.stderr, ran)
    # The check itself failing fails nothing.
    ran = Ran("launch-time")
    expect(ran.code == 0 and ran.went_on, ran)


def skip_rust_suite_runs_doc_tests_and_swift_without_run_tests():
    ran = Ran(skip_rust_suite=True)
    expect(ran.code == 0 and ran.went_on, ran)
    expect("run-tests" not in ran.ran, ran)
    expect("cargo test --workspace --doc --no-fail-fast" in ran.ran, ran)
    expect("run-swift-tests" in ran.ran, ran)


def chosen(*rust, modules=(), swift=False, gate=(), count_skipped=False):
    return {"base": "0123456", "rust": list(rust), "modules": list(modules), "swift": swift, "gate": list(gate),
            "count_skipped": count_skipped}


# Neither a suite nor one of the gate's own tests, so every --changed runs them.
ALWAYS = ["launch-time", "corpus-lint", "test-mods", "licenses"]


def a_changed_run_runs_the_packages_chosen():
    ran = Ran(chosen=chosen("zeno-cli", "zeno-core"))
    expect(ran.code == 0 and ran.went_on, ran)
    expect(ran.ran == [*ALWAYS, "run-tests --package=zeno-cli --package=zeno-core"], ran)
    ran = Ran(chosen=chosen("zeno-daemon", modules=["zeno-daemon:daemon::waits"]))
    expect(ran.ran == [*ALWAYS, "run-tests --package=zeno-daemon --module=zeno-daemon:daemon::waits"], ran)
    ran = Ran("run-tests", chosen=chosen("zeno-cli"))
    expect(ran.code == 1 and "failed: the Rust suite" in ran.verdict, ran)


def a_changed_run_runs_swift_and_the_gates_own_tests_when_chosen():
    ran = Ran(chosen=chosen(swift=True))
    expect(ran.code == 0 and ran.ran == [*ALWAYS, "swift test list", "run-swift-tests"], ran)
    ran = Ran(chosen=chosen(gate=["tools/a-test.py", "tools/a-second-test.py"]))
    own = "gate-tests tools/a-test.py tools/a-second-test.py"
    expect(ran.code == 0 and sorted(ran.ran) == sorted([*ALWAYS, own]), ran)


def a_swift_runner_starts_the_swift_tests():
    ran = Ran(chosen=chosen(swift=True), runner="runner --")
    listed = ["runner -- swift test list", "swift test list"]
    expect(ran.code == 0 and ran.ran == [*ALWAYS, *listed, "run-swift-tests"], ran)


def a_changed_run_that_chose_no_suite_runs_none():
    ran = Ran(chosen=chosen())
    expect(ran.code == 0 and ran.ran == ALWAYS, ran)


def a_changed_run_counts_the_skipped_tests_when_they_may_differ():
    count = "cargo test --workspace -- --list --ignored"
    ran = Ran(chosen=chosen("zeno-cli", count_skipped=True))
    expect(ran.code == 0 and ran.ran == [*ALWAYS, count, "run-tests --package=zeno-cli"], ran)
    ran = Ran("an ignored test", chosen=chosen("zeno-cli", count_skipped=True))
    expect(ran.code == 1 and "failed: the check on skipped Rust tests" in ran.verdict, ran)
    expect("an_ignored_test" in ran.stderr and "run-tests --package=zeno-cli" in ran.ran, ran)
    ran = Ran(count, chosen=chosen(count_skipped=True))
    expect(ran.code == 1 and "failed: Rust test discovery" in ran.verdict, ran)


CHECKS = [
    a_green_phase_goes_on,
    a_red_rust_suite_still_runs_the_swift_suite,
    a_red_run_says_everything_that_failed,
    a_check_that_fails_stops_neither_suite,
    rust_that_does_not_compile_still_runs_the_swift_suite,
    an_empty_suite_fails,
    a_slow_launch_is_said_first_and_again_in_a_red_run,
    skip_rust_suite_runs_doc_tests_and_swift_without_run_tests,
    a_changed_run_runs_the_packages_chosen,
    a_changed_run_runs_swift_and_the_gates_own_tests_when_chosen,
    a_swift_runner_starts_the_swift_tests,
    a_changed_run_that_chose_no_suite_runs_none,
    a_changed_run_counts_the_skipped_tests_when_they_may_differ,
]


if __name__ == "__main__":
    with ThreadPoolExecutor() as pool:
        for check in [pool.submit(check) for check in CHECKS]:
            check.result()
    print("dev suites: both suites run whatever fails, and a red run says all of it")
