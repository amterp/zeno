#!/usr/bin/env python3
"""Run the gate's test runner against a binary blocked on a FIFO."""

import fcntl
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

TOOLS = Path(__file__).resolve().parent

FIXTURE = """#!/usr/bin/env python3
import fcntl
import json
import os
from pathlib import Path
import signal
import sys

args = sys.argv[1:]
if "--no-run" in args:
    for name in ["blocked", "healthy"]:
        print(json.dumps({
            "reason": "compiler-artifact",
            "executable": str(Path(name).resolve()),
            "manifest_path": str(Path("Cargo.toml").resolve()),
            "profile": {"test": True},
            "target": {"name": name, "kind": ["test"]},
        }))
elif "--doc" in args or Path(sys.argv[0]).name == "healthy":
    pass
elif "--list" in args:
    if "--ignored" not in args:
        print("waiting_for_reader: test")
else:
    # Both processes retain the lock until the runner ends their group.
    # Alarms clean up even when testing the old runner with no deadline.
    signal.alarm(8)
    with open("group.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if os.fork() == 0:
            signal.alarm(8)
            while True:
                signal.pause()
        if "--exact" not in args:
            print("test failed_before_hang ... FAILED", flush=True)
            print("test finished_late has been running for over 60 seconds", flush=True)
            print("test finished_late ... ok", flush=True)
            if not os.environ.get("FIXTURE_UNNAMED_HANG"):
                print("test waiting_for_reader has been running for over 60 seconds", flush=True)
        with open("test.fifo", "w"):
            raise AssertionError("the fixture opened a FIFO with no reader")
"""


def check(split, name_hang=True):
    with tempfile.TemporaryDirectory(prefix="muster-run-tests-") as directory:
        root = Path(directory)
        (root / "Cargo.toml").write_text('[package]\nname = "fixture"\n')
        for name in ("cargo", "blocked", "healthy"):
            tool = root / name
            tool.write_text(FIXTURE)
            tool.chmod(0o755)
        os.mkfifo(root / "test.fifo")
        times = root / "target/gate/test-times.json"
        key = "fixture:blocked"
        args = []
        if split:
            args = ["--split", key]
            key += "::waiting_for_reader"
            times.parent.mkdir(parents=True)
            times.write_text(json.dumps({key: 0.5}))

        env = {**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "PYTHONPATH": str(TOOLS)}
        env["FIXTURE_UNNAMED_HANG"] = "" if name_hang else "1"
        result = subprocess.run(
            [
                sys.executable,
                "-c",
                'runner = __import__("run-tests")\n'
                "runner.BINARY_FLOOR_SECONDS = runner.SPLIT_FLOOR_SECONDS = 2\n"
                "runner.main()",
                "--jobs", "2", *args,
            ],
            cwd=root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=15,
        )

        assert result.returncode == 101, result.stdout
        assert f"HUNG    {key}" in result.stdout, result.stdout
        assert "ok      fixture:healthy" in result.stdout, result.stdout
        log = root / "gate.log"
        log.write_text(result.stdout)
        reruns = subprocess.check_output(
            [sys.executable, str(TOOLS / "failed-tests.py"), str(log)], text=True
        )
        expected = "cargo test -p fixture --test blocked"
        if split:
            expected += " -- --exact waiting_for_reader"
        elif name_hang:
            expected += " -- --exact failed_before_hang waiting_for_reader"
        assert reruns.strip() == expected, result.stdout
        known = json.loads(times.read_text())
        assert known.get(key) == (0.5 if split else None), known
        with (root / "group.lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)


if __name__ == "__main__":
    check(split=False)
    check(split=True)
    check(split=False, name_hang=False)
    print("Rust test runner: hung whole-binary and split jobs end with their process groups")
