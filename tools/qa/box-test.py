#!/usr/bin/env python3
"""Hold real QA boxes to what they promise: what runs in one, and what it cannot reach.

Every program started here ends by itself within seconds, whatever becomes of the box.
"""

import json
import os
import socket
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from box import Box, wait_for  # noqa: E402
from processes import Machine  # noqa: E402

LIVES_S = 12

# A child, a grandchild in a session of its own whose parent has gone, and a shell with a child.
# Each is written down by whoever started it, as a second account of whose it is.
FAMILY = f"""
import os, subprocess, time
pids = open(os.environ["TMPDIR"] + "/pids", "a", buffering=1)
print(os.getpid(), file=pids)
print(subprocess.Popen(["/bin/sleep", "{LIVES_S}"]).pid, file=pids)
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        print(os.getpid(), file=pids)
        os.execv("/bin/sleep", ["sleep", "{LIVES_S}"])
    os._exit(0)
os.wait()
shell = "/bin/sleep {LIVES_S} & echo $! >> $TMPDIR/pids; wait"
print(subprocess.Popen(["/bin/sh", "-c", shell]).pid, file=pids)
time.sleep({LIVES_S})
"""

# Tries each thing in `argv[1]` and writes down which went through.
TRIES = """
import json, os, pty, socket, subprocess, sys
def runs(*command):
    # Raises when the program may not be started, which is all that is asked.
    with subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as started:
        started.kill()
def connects(family, where):
    with socket.socket(family) as it:
        it.settimeout(3)
        it.connect(where)
def serves_itself():
    with socket.create_server(("127.0.0.1", 0)) as server:
        connects(socket.AF_INET, server.getsockname())
def own_terminal():
    ours, theirs = pty.openpty()
    with open(os.ttyname(theirs), "w") as terminal:
        terminal.write("hello")
    assert os.read(ours, 5) == b"hello"
ways = {
    "list": lambda path: os.listdir(path),
    "read": lambda path: open(path).read(),
    "write": lambda path: open(path, "a").close(),
    "run": lambda *command: runs(*command),
    "signal": lambda pid: os.kill(pid, 0),
    "internet": lambda address: connects(socket.AF_INET, (address, 80)),
    "socket": lambda path: connects(socket.AF_UNIX, path),
    "serve localhost": serves_itself,
    "own terminal": own_terminal,
}
found = {}
for name, way, *rest in json.loads(sys.argv[1]):
    try:
        ways[way](*rest)
        found[name] = "went through"
    except (OSError, subprocess.SubprocessError) as error:
        found[name] = f"stopped: {error}"
with open(os.environ["TMPDIR"] + "/found.new", "w") as out:
    json.dump(found, out)
os.rename(os.environ["TMPDIR"] + "/found.new", os.environ["TMPDIR"] + "/found")
"""


def test_the_keeper_lists_exactly_what_its_own_box_started():
    boxes = [make("list-a"), make("list-b")]
    keepers = [box.start([[sys.executable, "-c", FAMILY]], os.getpid(), 60) for box in boxes]
    listed = []
    for box, keeper in zip(boxes, keepers):
        wait_for(lambda: len(box.report()["processes"]) == 5, 8)
        report = box.report()
        listed.append({process[0] for process in report["processes"]})
        started = {int(pid) for pid in (box.dir / "tmp/pids").read_text().split()}
        assert len(started) == 5 and listed[-1] == started, f"{box.name}: {report}, started {started}"
        # The other box's, and every sandboxed app started since, are left as nothing of its own.
        assert not [why for _, why in report["left"] if "may signal it" in why], report
        assert keeper.poll() is None
    assert not listed[0] & listed[1], listed
    for box, keeper in zip(boxes, keepers):
        finish(box, keeper)


def test_a_box_keeps_its_programs_from_the_person_and_their_mac():
    """Each thing refused is first shown to work from here, so that no refusal is only a typo."""
    box = make("reach")
    home = Path.home()
    ours, theirs = os.openpty()
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="zqa-out-") as outside:
        outside = Path(outside)
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(str(outside / "socket"))
            server.listen()
            (outside / "secret").write_text("x")
            refused = [
                ["list the home directory", "list", str(home)],
                ["read a file outside", "read", str(outside / "secret")],
                ["write a file outside", "write", str(outside / "secret")],
                ["write to the tools", "write", str(HERE / "box.sb")],
                ["write to a terminal outside", "write", os.ttyname(theirs)],
                ["connect to a socket outside", "socket", str(outside / "socket")],
                ["signal its owner", "signal", os.getpid()],
                ["run open", "run", "/usr/bin/open", "-h"],
                ["run osascript", "run", "/usr/bin/osascript", "-e", "1"],
                ["run say", "run", "/usr/bin/say", "-v", "?"],
                ["run launchctl", "run", "/bin/launchctl", "version"],
                ["run ssh", "run", "/usr/bin/ssh", "-V"],
            ]
            allowed = [
                ["write in the box", "write", str(box.dir / "home/file")],
                ["read the box", "read", str(box.dir / "box.json")],
                ["run a shell", "run", "/bin/zsh", "-c", "true"],
                ["use this Mac's own ports", "serve localhost"],
                ["open a terminal", "own terminal"],
            ]
            # An address set aside for documentation: a connection to it only ever times out.
            unreachable = [["reach the internet", "internet", "192.0.2.1"]]
            control = subprocess.run(
                [sys.executable, "-c", TRIES, json.dumps(refused)], env={**os.environ, "TMPDIR": str(outside)})
            assert control.returncode == 0
            here = json.loads((outside / "found").read_text())
            assert set(here.values()) == {"went through"}, f"these prove nothing about a box: {here}"
            tries = json.dumps(refused + allowed + unreachable)
            keeper = box.start([[sys.executable, "-c", TRIES, tries]], os.getpid(), 60)
            found = wait_for(lambda: (box.dir / "tmp/found").exists(), 30)
            assert found, (box.dir / "programs.out").read_text()
            found = json.loads((box.dir / "tmp/found").read_text())
    os.close(ours)
    os.close(theirs)
    through = [name for name, *_ in refused if found[name] == "went through"]
    assert not through, f"a box let these through: {through}"
    stopped = [(name, found[name]) for name, *_ in allowed if found[name] != "went through"]
    assert not stopped, f"a box stopped these: {stopped}"
    # Refused by the sandbox at once, rather than by nobody answering.
    assert "not permitted" in found["reach the internet"], found
    finish(box, keeper)
    if "-v" in sys.argv:
        print(json.dumps(found, indent=2))


def finish(box, keeper):
    (box.dir / "end").touch()
    assert keeper.wait(5) == 0, box.report()
    assert wait_for(lambda: not box.alive(), LIVES_S + 5), box.alive()
    box.remove()


def make(name):
    return Box.make(f"t{os.getpid()}-{name}")


def why_not():
    """Why no box can be started here, or ""."""
    if sys.platform != "darwin":
        return "a QA box needs macOS"
    try:
        tried = subprocess.run(["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)", "/usr/bin/true"],
                               capture_output=True, text=True)
    except FileNotFoundError:
        return "this macOS has no sandbox-exec"
    # Inside another sandbox, such as a coding agent's, macOS refuses to start one.
    return "" if tried.returncode == 0 else f"sandbox-exec refuses here: {tried.stderr.strip()}"


def main():
    if why_not():
        print(f"qa box: skipped, {why_not()}")
        return
    tests = [test for name, test in globals().items() if name.startswith("test_")]
    began = time.monotonic()
    with ThreadPoolExecutor(len(tests)) as pool:
        for running in [pool.submit(test) for test in tests]:
            running.result()
    print(f"qa box: {len(tests)} tests passed in {time.monotonic() - began:.0f} s")


if __name__ == "__main__":
    main()
