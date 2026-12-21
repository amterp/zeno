#!/usr/bin/env python3
"""Hold real QA boxes to what they promise: what runs in one, what it cannot reach, and how it ends.

Every program started here ends by itself within seconds, whatever becomes of the box.
"""

import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from box import LIMITS, Box, BoxError, wait_for  # noqa: E402
from processes import Machine  # noqa: E402

# A child, a grandchild in a session of its own whose parent has gone, and a shell with a child, all
# deaf to a polite request to end. Each is written down by whoever started it, as a second account
# of whose it is.
FAMILY = """
import os, signal, subprocess, sys, time
lives = sys.argv[1]
signal.signal(signal.SIGTERM, signal.SIG_IGN)
pids = open(os.environ["TMPDIR"] + "/pids", "a", buffering=1)
print(os.getpid(), file=pids)
print(subprocess.Popen(["/bin/sleep", lives]).pid, file=pids)
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        print(os.getpid(), file=pids)
        os.execv("/bin/sleep", ["sleep", lives])
    os._exit(0)
os.wait()
shell = f"/bin/sleep {lives} & echo $! >> $TMPDIR/pids; wait"
print(subprocess.Popen(["/bin/sh", "-c", shell]).pid, file=pids)
time.sleep(int(lives))
"""

# Every process keeps starting more, until ten seconds after the first began.
RUNAWAY = """
import os, time
until = time.monotonic() + 10
while time.monotonic() < until:
    os.fork()
    time.sleep(0.05)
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


def test_a_box_ends_exactly_what_it_started():
    boxes = [make("ends-a"), make("ends-b")]
    bystander = subprocess.Popen(["/bin/sleep", "60"])
    keepers = [box.start(family(40), os.getpid(), 60) for box in boxes]
    listed = [settled(box) for box in boxes]
    assert not listed[0] & listed[1], listed
    ends(boxes[0], keepers[0], "asked to", ask=True)
    assert len(boxes[1].alive()) == 6 and keepers[1].poll() is None, "the other box lost something"
    ends(boxes[1], keepers[1], "asked to", ask=True)
    assert bystander.poll() is None, "a process outside was ended"
    bystander.kill()
    bystander.wait()


def test_a_box_ends_with_its_owner():
    box, owner = make("owner"), subprocess.Popen(["/bin/sleep", "60"])
    keeper = box.start(family(40), owner.pid, 60)
    settled(box)
    owner.kill()
    owner.wait()
    ends(box, keeper, "its owner has gone")


def test_a_box_ends_when_its_time_is_up():
    box = make("time")
    ends(box, box.start(family(40), os.getpid(), 3), "its time is up")


def test_a_box_that_runs_away_is_ended():
    box = make("runaway")
    keeper = box.start([[sys.executable, "-c", RUNAWAY]], os.getpid(), 60, {**LIMITS, "processes": 30})
    ends(box, keeper, "it passed its limit on processes")


def test_a_box_outlives_the_command_that_started_it():
    box = make("launcher")
    start = "import sys; from box import Box; Box(sys.argv[1]).start([['/bin/sleep', '40']], int(sys.argv[2]), 60)"
    subprocess.run([sys.executable, "-B", "-c", start, box.name, str(os.getpid())], cwd=HERE, check=True)
    time.sleep(1)
    assert box.report()["state"] == "holding" and len(box.alive()) == 2, box.report()
    (box.dir / "end").touch()
    assert wait_for(lambda: box.report()["state"] == "ended", 15), box.report()
    assert wait_for(lambda: not box.alive(), 5), box.alive()
    box.remove()


def test_what_a_killed_keeper_leaves_is_known_and_left_alone():
    box = make("orphans")
    keeper = box.start(family(8), os.getpid(), 60)
    started = settled(box)
    keeper.kill()
    keeper.wait()
    assert {process.pid for process in box.alive()} == started, box.alive()
    try:
        box.remove()
        raise AssertionError("removed a box that still runs something")
    except BoxError:
        pass
    assert wait_for(lambda: not box.alive(), 15), box.alive()
    box.remove()


def test_a_keeper_that_loses_its_proof_ends_nothing():
    box, owner = make("unproven"), subprocess.Popen(["/bin/sleep", "60"])
    keeper = box.start(family(8), owner.pid, 60)
    started = settled(box)
    # The canaries and then the owner, all started by this test. While the owner alone is left to
    # refuse the keeper, that is one too few.
    for pid, *_ in reversed(json.loads((box.dir / "box.json").read_text())["witnesses"]):
        os.kill(pid, signal.SIGKILL)
    owner.wait()
    assert keeper.wait(10) == 1
    assert box.report()["state"] == "unproven", box.report()
    assert {process.pid for process in box.alive()} == started, "it ended something without proof"
    assert "ENDED NOTHING" in (box.dir / "keeper.log").read_text()
    assert wait_for(lambda: not box.alive(), 15), box.alive()
    box.remove()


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
    ends(box, keeper, "asked to", ask=True)
    if "-v" in sys.argv:
        print(json.dumps(found, indent=2))


def family(lives_s):
    return [[sys.executable, "-c", FAMILY, str(lives_s)]]


def settled(box):
    """The pids of a box's family, once its keeper lists them and nothing else."""
    wait_for(lambda: len(box.report()["processes"]) == 5, 8)
    report = box.report()
    listed = {process[0] for process in report["processes"]}
    started = {int(pid) for pid in (box.dir / "tmp/pids").read_text().split()}
    assert len(started) == 5 and listed == started, f"{box.name}: {report}, started {started}"
    # What it may signal and leaves out would be a mistake in the profile or the keeper.
    assert not [why for _, why in report["left"] if "may signal it" in why], report
    return listed


def ends(box, keeper, why, ask=False):
    if ask:
        (box.dir / "end").touch()
    assert keeper.wait(25) == 0, box.report()
    report = box.report()
    assert report["state"] == "ended" and why in report["why"], report
    assert not box.alive()
    if (box.dir / "tmp/pids").exists():
        machine = Machine()
        left = [pid for pid in (box.dir / "tmp/pids").read_text().split() if machine.process(int(pid))]
        assert not left, f"{box.name} left {left}"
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
    failed = 0
    with ThreadPoolExecutor(len(tests)) as pool:
        for test, running in [(test, pool.submit(test)) for test in tests]:
            if running.exception():
                failed += 1
                print(f"{test.__name__} failed:")
                traceback.print_exception(running.exception())
    if failed:
        sys.exit(f"qa box: {failed} of {len(tests)} tests failed")
    print(f"qa box: {len(tests)} tests passed in {time.monotonic() - began:.0f} s")


if __name__ == "__main__":
    main()
