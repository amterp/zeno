#!/usr/bin/env python3
"""Run dev's test phase with stand-ins for cargo, swift and the tools it calls.

Holds the phase to running both suites and every check whatever fails, and to saying all of what
failed at the end of a red run.
"""

import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

TOOLS = ("run-tests-test", "corpus-lint", "test-mods", "licenses", "run-tests", "gate-report")

# Says it ran, then fails if the run was told to fail it. `FAILING` names tools and commands as
# they appear in `ran.txt`.
PYTHON_STUB = """\
import os, sys
with open("ran.txt", "a") as ran:
    ran.write("{name}\\n")
sys.exit("{name}" in os.environ["FAILING"].split(","))
"""
COMMAND_STUB = """\
#!/bin/sh
echo "$(basename "$0") $*" >> ran.txt
case "$*" in
  *--ignored) ;;
  *list*) [ "$FAILING" = "no tests" ] || echo "a_test: test" ;;
esac
case ",$FAILING," in
  *",$(basename "$0") $*,"*) exit 1 ;;
esac
"""


class Ran:
    def __init__(self, *failing):
        source = (REPO / "dev").read_text()
        # Every constant and function, and then only the test phase itself.
        above = source[source.index('ZIG = "tools/zig"') : source.index("// The contract tier is opt-in")]
        phase = source[
            source.index('if test:\n    announce("test")\n') : source.index('if contract:\n    announce(')
        ]
        with tempfile.TemporaryDirectory(prefix="muster-dev-suites-") as directory:
            root = Path(directory)
            (root / "tools").mkdir()
            (root / "target/gate").mkdir(parents=True)
            for name in TOOLS:
                (root / "tools" / f"{name}.py").write_text(PYTHON_STUB.format(name=name))
            commands = root / "bin"
            commands.mkdir()
            for name in ("cargo", "swift"):
                (commands / name).write_text(COMMAND_STUB)
                (commands / name).chmod(0o755)
            script = root / "phase.rad"
            script.write_text(
                above
                + "\nSKIPPED_SUITES = []\ntest = true\nfast_cores = 8\nload1 = 1.0\n"
                + phase
                + '\nprint("REACHED THE NEXT STEP")\n'
            )
            result = subprocess.run(
                ["rad", str(script)],
                cwd=root,
                env={
                    **os.environ,
                    "PATH": f"{commands}:{os.environ['PATH']}",
                    "FAILING": ",".join(failing),
                },
                text=True,
                capture_output=True,
                timeout=60,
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
    expect("run-tests" in ran.ran and "swift test" in ran.ran, ran)


def a_red_rust_suite_still_runs_the_swift_suite():
    ran = Ran("run-tests")
    expect(ran.code == 1 and not ran.went_on, ran)
    expect("swift test" in ran.ran, ran)
    expect("failed: the Rust suite" in ran.verdict and "Swift" not in ran.verdict, ran)
    expect(ran.ran[-1] == "gate-report", ran)


def a_red_run_says_everything_that_failed():
    ran = Ran("licenses", "run-tests", "swift test")
    expect(ran.code == 1 and not ran.went_on, ran)
    expect("failed: the license check, the Rust suite, the Swift suite" in ran.verdict, ran)


def a_check_that_fails_stops_neither_suite():
    for check in ("run-tests-test", "corpus-lint", "test-mods", "licenses"):
        ran = Ran(check)
        expect(ran.code == 1 and not ran.went_on, ran)
        expect("run-tests" in ran.ran and "swift test" in ran.ran, ran)


def rust_that_does_not_compile_still_runs_the_swift_suite():
    ran = Ran("cargo test --workspace -- --list")
    expect(ran.code == 1 and "Rust test discovery" in ran.verdict, ran)
    expect("run-tests" not in ran.ran and "swift test" in ran.ran, ran)


def an_empty_suite_fails():
    ran = Ran("no tests")
    expect(ran.code == 1, ran)
    expect("the Rust suite, which is empty" in ran.verdict, ran)
    expect("the Swift suite, which is empty" in ran.verdict, ran)


CHECKS = [
    a_green_phase_goes_on,
    a_red_rust_suite_still_runs_the_swift_suite,
    a_red_run_says_everything_that_failed,
    a_check_that_fails_stops_neither_suite,
    rust_that_does_not_compile_still_runs_the_swift_suite,
    an_empty_suite_fails,
]


if __name__ == "__main__":
    with ThreadPoolExecutor() as pool:
        for check in [pool.submit(check) for check in CHECKS]:
            check.result()
    print("dev suites: both suites run whatever fails, and a red run says all of it")
