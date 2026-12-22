#!/usr/bin/env python3
"""Hold real QA boxes to what they promise: what runs in one, what it cannot reach, and how it ends.

Every program started here ends by itself within minutes, whatever becomes of the box.
"""

import contextlib
import json
import os
import shutil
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
from box import ACCOUNT_TEMP, LIMITS, Box, BoxError, wait_for, why_not  # noqa: E402
from processes import Machine  # noqa: E402

# Long, for a Mac that is busy with other things. Nothing here waits this long on an idle one.
WITHIN_S = 60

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

# Every process starts more, 256 in all. Without an end it would leave none for the other boxes.
RUNAWAY = """
import os, time
for _ in range(8):
    os.fork()
    time.sleep(0.05)
time.sleep(60)
"""

# Tries each thing in `argv[1]` and writes down which went through.
TRIES = """
import ctypes, json, os, pty, socket, subprocess, sys
def arguments(pid):
    # What `ps -E` reads: a process's arguments and environment.
    room = ctypes.c_size_t(1 << 20)
    said = ctypes.create_string_buffer(room.value)
    asked = (ctypes.c_int * 3)(1, 49, pid)  # CTL_KERN, KERN_PROCARGS2
    if ctypes.CDLL(None).sysctl(asked, 3, said, ctypes.byref(room), None, 0) != 0:
        raise OSError("not permitted to read its arguments")
    if b"ZQA_MADE_UP=secret" not in said.raw:
        raise OSError("its environment was left out")
def shown_by_ps(pid):
    said = subprocess.run(["/bin/ps", "-Eww", "-o", "command=", "-p", str(pid)], capture_output=True, text=True)
    if "ZQA_MADE_UP=secret" not in said.stdout:
        raise OSError("ps left its environment out")
def own_arguments():
    with subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE, env={"ZQA_MADE_UP": "secret"}) as child:
        try:
            arguments(child.pid)
        finally:
            child.stdin.close()
def runs(*command):
    # Raises when the program may not be started, which is all that is asked.
    with subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as started:
        started.kill()
def finds(service):
    # Asks launchd for a service's port and sends it nothing.
    libc, port = ctypes.CDLL(None), ctypes.c_uint32()
    ours = ctypes.c_uint32.in_dll(libc, "bootstrap_port")
    if libc.bootstrap_look_up(ours, service.encode(), ctypes.byref(port)) != 0:
        raise OSError("no such service here")
def preferences(*command):
    if subprocess.run(["/usr/bin/defaults", *command], capture_output=True).returncode != 0:
        raise OSError("macOS refused, or says there are none")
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
    "see": lambda path: os.stat(path),
    "read": lambda path: open(path).read(),
    "write": lambda path: open(path, "a").close(),
    "replace": lambda path: (open(path + ".new", "w").close(), os.replace(path + ".new", path)),
    "run": lambda *command: runs(*command),
    "find": finds,
    "preferences": preferences,
    "signal": lambda pid: os.kill(pid, 0),
    "internet": lambda address: connects(socket.AF_INET, (address, 80)),
    "socket": lambda path: connects(socket.AF_UNIX, path),
    "arguments": arguments,
    "ps": shown_by_ps,
    "own arguments": own_arguments,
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
    bystander = subprocess.Popen(["/bin/sleep", "600"])
    keepers = [box.start(family(120), os.getpid(), 300) for box in boxes]
    listed = [settled(box) for box in boxes]
    assert not listed[0] & listed[1], listed
    ends(boxes[0], keepers[0], "asked to", ask=True)
    assert len(boxes[1].alive()) == 6 and keepers[1].poll() is None, "the other box lost something"
    ends(boxes[1], keepers[1], "asked to", ask=True)
    assert bystander.poll() is None, "a process outside was ended"
    bystander.kill()
    bystander.wait()


def test_a_box_ends_with_its_owner():
    box, owner = make("owner"), subprocess.Popen(["/bin/sleep", "600"])
    keeper = box.start(family(120), owner.pid, 300)
    settled(box)
    owner.kill()
    owner.wait()
    ends(box, keeper, "its owner has gone")


def test_a_box_ends_when_its_time_is_up():
    box = make("time")
    ends(box, box.start(family(120), os.getpid(), 3), "its time is up")


def test_a_box_that_runs_away_is_ended():
    box = make("runaway")
    keeper = box.start([[sys.executable, "-c", RUNAWAY]], os.getpid(), 300, {**LIMITS, "processes": 30})
    ends(box, keeper, "it passed its limit on processes")


def test_a_box_whose_program_does_not_start_ends_the_rest():
    box = make("half")
    try:
        box.start([["/bin/sleep", "120"], [str(box.dir / "missing")]], os.getpid(), 300)
        raise AssertionError("it started")
    except BoxError as error:
        assert "did not start" in str(error) and "missing" in str(error), error
    assert box.state() == "ended", box.report()
    assert wait_for(lambda: not box.alive(), WITHIN_S), box.alive()
    box.remove()


def test_a_box_whose_status_cannot_be_read_is_not_removed():
    box = make("unread")
    (box.told / "status.json").write_text('{"state": "ended", "proc')
    assert box.state() == "unknown", box.state()
    refuses("it is unknown", box.remove)
    (box.told / "status.json").unlink()
    box.remove()


def test_a_box_outlives_the_command_that_started_it():
    box = make("launcher")
    start = "import sys; from box import Box; Box(sys.argv[1]).start([['/bin/sleep', '120']], int(sys.argv[2]), 300)"
    subprocess.run([sys.executable, "-B", "-c", start, box.name, str(os.getpid())], cwd=HERE, check=True)
    assert wait_for(lambda: len(box.alive()) == 2, WITHIN_S) and box.state() == "holding", box.report()
    box.ask_to_end()
    assert wait_for(lambda: box.report()["state"] == "ended", WITHIN_S), box.report()
    assert wait_for(lambda: not box.alive(), WITHIN_S), box.alive()
    box.remove()


def test_what_a_killed_keeper_leaves_is_known_and_left_alone():
    box = make("orphans")
    keeper = box.start(family(120), os.getpid(), 300)
    started = settled(box)
    keeper.kill()
    keeper.wait()
    assert {process.pid for process in box.alive()} == started, box.alive()
    refuses("still runs", box.remove)
    refuses("still runs", box.remove, True)
    clear_away(box, started)


def test_a_keeper_that_loses_its_proof_ends_nothing():
    box, owner = make("unproven"), subprocess.Popen(["/bin/sleep", "600"])
    keeper = box.start(family(120), owner.pid, 300)
    started = settled(box)
    # The canaries and then the owner, all started by this test. While the owner alone is left to
    # refuse the keeper, that is one too few.
    for pid, *_ in reversed(box.plan()["witnesses"]):
        os.kill(pid, signal.SIGKILL)
    owner.wait()
    assert keeper.wait(WITHIN_S) == 1
    assert box.report()["state"] == "unproven", box.report()
    assert {process.pid for process in box.alive()} == started, "it ended something without proof"
    assert "ENDED NOTHING" in (box.told / "keeper.log").read_text()
    clear_away(box, started)


@contextlib.contextmanager
def made_up_preferences():
    """The preferences of an app that does not exist, kept in this account while the block runs."""
    domain = f"zqa.made-up.{os.getpid()}"
    try:
        subprocess.run(["/usr/bin/defaults", "write", domain, "token", "secret"], check=True)
        yield domain
    finally:
        subprocess.run(["/usr/bin/defaults", "delete", domain], capture_output=True)
        # `defaults` leaves an empty file.
        (Path.home() / f"Library/Preferences/{domain}.plist").unlink(missing_ok=True)


def test_a_box_keeps_its_programs_from_the_person_and_their_mac():
    """Each thing refused is first shown to work from here, so that no refusal is only a typo."""
    box = make("reach")
    home = Path.home()
    ours, theirs = os.openpty()
    # Not one of macOS's own programs, whose environment macOS shows to nobody.
    bystander = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE,
                                 env={"ZQA_MADE_UP": "secret"})
    with made_up_preferences() as preferences, tempfile.TemporaryDirectory(dir="/tmp", prefix="zqa-out-") as outside:
        outside = Path(outside)
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(str(outside / "socket"))
            server.listen()
            (outside / "secret").write_text("x")
            (box.told / "tried").write_text("x")
            (box.dir / "zeno").symlink_to(box.told / "tried")
            refused = [
                ["list the home directory", "list", str(home)],
                ["read a file outside", "read", str(outside / "secret")],
                ["list the account's temporary directory", "list", str(ACCOUNT_TEMP)],
                ["write a file outside", "write", str(outside / "secret")],
                ["write to the tools", "write", str(HERE / "box.sb")],
                ["read what its keeper is told", "read", str(box.told / "tried")],
                ["write what its keeper is told", "write", str(box.told / "tried")],
                ["replace the command that is run from outside", "replace", str(box.dir / "zeno")],
                ["write to a terminal outside", "write", os.ttyname(theirs)],
                ["connect to a socket outside", "socket", str(outside / "socket")],
                ["signal its owner", "signal", os.getpid()],
                ["read a process's environment", "arguments", bystander.pid],
                ["read a process's environment with ps", "ps", bystander.pid],
                ["run open", "run", "/usr/bin/open", "-h"],
                ["run osascript", "run", "/usr/bin/osascript", "-e", "1"],
                ["run say", "run", "/usr/bin/say", "-v", "?"],
                ["run launchctl", "run", "/bin/launchctl", "version"],
                ["run ssh", "run", "/usr/bin/ssh", "-V"],
                ["run mdfind", "run", "/usr/bin/mdfind", "-h"],
                ["run pmset", "run", "/usr/bin/pmset", "-g"],
                ["run diskutil", "run", "/usr/sbin/diskutil"],
                ["run networksetup", "run", "/usr/sbin/networksetup", "-help"],
                ["find the clipboard", "find", "com.apple.pasteboard.1"],
                ["find the speakers", "find", "com.apple.audio.audiohald"],
                ["find the system's sounds", "find", "com.apple.audio.SystemSoundServer-OSX"],
                ["find the index of the person's files", "find", "com.apple.metadata.mds"],
                ["find the keychain", "find", "com.apple.SecurityServer"],
                ["find what grants permissions", "find", "com.apple.tccd"],
                ["read an app's preferences", "preferences", "read", preferences],
                ["write an app's preferences", "preferences", "write", preferences, "written", "yes"],
            ]
            allowed = [
                ["write in the box", "write", str(box.dir / "home/file")],
                ["read the box", "read", str(box.dir / "programs.out")],
                ["see the account's temporary directory", "see", str(ACCOUNT_TEMP)],
                ["run a shell", "run", "/bin/zsh", "-c", "true"],
                ["use this Mac's own ports", "serve localhost"],
                ["open a terminal", "own terminal"],
                ["read its own processes' arguments", "own arguments"],
            ]
            # An address set aside for documentation: a connection to it only ever times out.
            unreachable = [["reach the internet", "internet", "192.0.2.1"]]
            control = subprocess.run(
                [sys.executable, "-c", TRIES, json.dumps(refused)], env={**os.environ, "TMPDIR": str(outside)})
            assert control.returncode == 0
            here = json.loads((outside / "found").read_text())
            assert set(here.values()) == {"went through"}, f"these prove nothing about a box: {here}"
            tries = json.dumps(refused + allowed + unreachable)
            keeper = box.start([[sys.executable, "-c", TRIES, tries]], os.getpid(), 300)
            told = box.dir / "tmp/found"
            found = wait_for(lambda: (told.exists() and told.read_text()) or None, WITHIN_S)
            assert found, (box.dir / "programs.out").read_text()
            found = json.loads(found)
    bystander.communicate()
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


def test_a_name_that_is_a_path_is_no_box():
    for name in ("/private/tmp/elsewhere", "../elsewhere", "a/b", ".state", "..", "", "a" * 25):
        refuses("is no name for a box", Box, name)
    unmade = Box(f"t{os.getpid()}-unmade")
    unmade.dir.mkdir()
    refuses("is not a box", unmade.remove)
    unmade.dir.rmdir()


def test_a_program_of_the_box_that_runs_outside_its_sandbox_is_seen():
    box = make("escaped")
    copied = shutil.copy("/bin/sleep", box.dir / "bin/tool")
    # macOS kills a copy of one of its own programs that still has Apple's signature.
    subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", copied], check=True, capture_output=True)
    keeper = box.start([["/bin/sleep", "120"], [copied, "120"]], os.getpid(), 300)
    assert wait_for(lambda: box.runs("bin/tool"), WITHIN_S), box.report()
    assert not box.escaped()
    outside = subprocess.Popen([copied, "120"])
    try:
        assert [process.pid for process in box.escaped()] == [outside.pid], box.escaped()
        box.ask_to_end()
        assert keeper.wait(WITHIN_S) == 0 and box.state() == "left running", box.report()
        refuses("still runs", box.remove)
    finally:
        outside.kill()
        outside.wait()
    box.remove()


def refuses(says, what, *args):
    try:
        what(*args)
    except BoxError as refused:
        assert says in str(refused), refused
        return
    raise AssertionError(f"did not refuse: {says}")


def family(lives_s):
    return [[sys.executable, "-c", FAMILY, str(lives_s)]]


def settled(box):
    """The pids of a box's family, once its keeper lists them and nothing else."""
    wait_for(lambda: len(box.report()["processes"]) == 5, WITHIN_S)
    report = box.report()
    listed = {process[0] for process in report["processes"]}
    started = {int(pid) for pid in (box.dir / "tmp/pids").read_text().split()}
    assert len(started) == 5 and listed == started, f"{box.name}: {report}, started {started}"
    # What it may signal and is unsure of would be a mistake in the profile or the keeper.
    assert not report["unsure"], report
    return listed


def clear_away(box, started):
    """End a box that has no keeper to do it: the family this test started, by pid and start time."""
    machine = Machine()
    for process in box.alive():
        assert process.pid in started, process
        if machine.process(process.pid) == process:
            os.kill(process.pid, signal.SIGKILL)
    assert wait_for(lambda: not box.alive(), WITHIN_S), box.alive()
    refuses("may still run something", box.remove)  # Its keeper went before it said that it was done.
    box.remove(anyway=True)


def ends(box, keeper, why, ask=False):
    if ask:
        box.ask_to_end()
    assert keeper.wait(WITHIN_S) == 0, box.report()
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


def main():
    if why := why_not():
        print(f"qa box: skipped, {why}")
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
