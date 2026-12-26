#!/usr/bin/env python3
"""Hold every tool that has cargo compile to passing on the jobserver it was given.

Whoever runs the gate may limit how many compilers it starts, through a jobserver: two open
descriptors, named in MAKEFLAGS. Python closes such descriptors in what it starts unless told not to,
and cargo then starts as many compilers as it likes. So each tool is given a jobserver here, and a
stand-in cargo that says whether it got one.
"""

import ast
import os
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TOOLS = Path(__file__).resolve().parent

STANDIN = """\
#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
root = Path(os.environ["FIXTURE"])
name = Path(sys.argv[0]).name
try:
    given = [os.fstat(int(fd)).st_ino for fd in os.environ["JOBSERVER"].split(",")]
except OSError:
    given = []
with open(root / "ran.txt", "a") as ran:
    ran.write(f"{name} {'has' if given == json.loads(os.environ['INODES']) else 'lacks'} it\\n")
if "--no-run" in sys.argv:
    print(json.dumps({
        "reason": "compiler-artifact", "executable": str(root / "a-test"),
        "manifest_path": str(root / "Cargo.toml"), "profile": {"test": True},
        "target": {"name": "a-test", "kind": ["test"]},
    }))
elif name == "ssh":
    print("Linux x86_64\\n/bin/docker\\n/bin/python3")
else:
    print("test result: ok. 1 passed; 0 failed;")
"""

# One file for every check: macOS scans a new executable before it first runs it, one at a time.
STANDINS = tempfile.TemporaryDirectory(prefix="zeno-jobserver-standin-")
SHARED_STANDIN = Path(STANDINS.name, "standin")
SHARED_STANDIN.write_text(STANDIN)
SHARED_STANDIN.chmod(0o755)


def run_tests(root):
    return [sys.executable, TOOLS / "run-tests.py"]


def stress(root):
    unstarved = 's = __import__("stress"); s.starved_cores = lambda: 1; s.in_background = lambda c: c; s.main()'
    return [sys.executable, "-c", unstarved, "--rounds", "1"]


def pack(root):
    return [sys.executable, "-c", f'__import__("pack-macos-tests").discover_test_artifacts({str(root)!r})']


def linux_run(name, *arguments):
    def command(root):
        # These build the checkout they are in.
        shutil.copytree(TOOLS / "linux-run", root / "tools/linux-run")
        return [root / "tools/linux-run" / name, *arguments]
    return command


def ui_map(root):
    shutil.copytree(TOOLS / "ui-map", root / "tools/ui-map")
    (root / "Sources/ZenoMac/Generated").mkdir(parents=True)
    return [root / "tools/ui-map/ui-map", "render", "--only", "none"]


def live_checks(root):
    # It checks the checkout it is in, and stops at the harness its stand-in npm does not install.
    (root / "tools").mkdir()
    shutil.copy2(TOOLS / "live-checks", root / "tools")
    for name in ("dev", "git", "kan", "npm", "rad"):
        (root / name).symlink_to(SHARED_STANDIN)
    return ["/usr/bin/env", f"ZENO_LIVE_CHECKS_HOME={root / 'home'}", root / "tools/live-checks", "claude"]


TARGET = "x86_64-unknown-linux-musl"
# Each tool that starts cargo, or that starts one of these, with how to run it as far as that. None is for
# one whose cargo compiles nothing.
STARTS_CARGO = {
    "run-tests.py": run_tests,
    "stress.py": stress,
    "pack-macos-tests.py": pack,
    "linux-run/build-tests": linux_run("build-tests", TARGET, "tests.tar.gz"),
    "linux-run/on": linux_run("on", "elsewhere"),
    "ui-map/ui-map": ui_map,
    "live-checks": live_checks,
    "changed-suites.py": None,
    "failed_tests.py": None,
    "gate-report.py": None,
    "licenses.py": None,
    "prepare-checkout.py": None,
}


def passes_it_on(tool):
    with tempfile.TemporaryDirectory(prefix="zeno-jobserver-") as directory:
        root = Path(directory).resolve()
        (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n')
        for name in ("cargo", "ssh", "a-test"):
            (root / name).symlink_to(SHARED_STANDIN)
        jobserver = os.pipe()
        try:
            # Some stop once cargo has run, for want of what a real one leaves.
            ran = subprocess.run(
                STARTS_CARGO[tool](root), cwd=root, pass_fds=jobserver, text=True, timeout=120,
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                env={
                    **os.environ, "PATH": f"{root}:{os.environ['PATH']}", "FIXTURE": str(root),
                    "JOBSERVER": ",".join(str(fd) for fd in jobserver),
                    "INODES": str([os.fstat(fd).st_ino for fd in jobserver]),
                    "PYTHONPATH": str(TOOLS), "PYTHONDONTWRITEBYTECODE": "1",
                },
            )
        finally:
            for fd in jobserver:
                os.close(fd)
        log = root / "ran.txt"
        lines = set(log.read_text().splitlines()) if log.exists() else set()
        said = f"{tool}: {sorted(lines)}\n{ran.stdout}"
        assert "cargo has it" in lines and "cargo lacks it" not in lines, said
        # A daemon that a test starts would keep it open.
        assert "a-test has it" not in lines, said


def every_tool_that_starts_cargo_is_known():
    starts = {"cargo", *(Path(tool).name for tool in STARTS_CARGO)}
    found = set()
    for path in sorted(TOOLS.rglob("*")):
        if not path.is_file() or "test" in path.stem.split("-") or path.stem == "run-tests-fixture":
            continue
        if path.suffix != ".py" and b"python3" not in path.read_bytes().partition(b"\n")[0]:
            continue
        words = {node.value for node in ast.walk(ast.parse(path.read_text()))
                 if isinstance(node, ast.Constant) and isinstance(node.value, str)}
        if words & starts:
            found.add(str(path.relative_to(TOOLS)))
    unknown = found - set(STARTS_CARGO)
    assert not unknown, f"add these to STARTS_CARGO in tools/jobserver-test.py: {sorted(unknown)}"


if __name__ == "__main__":
    every_tool_that_starts_cargo_is_known()
    with ThreadPoolExecutor() as pool:
        list(pool.map(passes_it_on, [tool for tool, command in STARTS_CARGO.items() if command]))
    print("jobserver: every cargo that compiles is given it, and no test is")
