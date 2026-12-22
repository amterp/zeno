"""The first process in a QA box: starts the box's programs, watches them, and ends them.

It runs inside the sandbox, because the kernel lets a process signal only what its own sandbox
launch started. `box.py` starts it, as `hold.py BOX STATUS CONTROL` with the box's plan on its input.
STATUS and CONTROL are descriptors of files that nothing in the box may open. If the sandbox cannot
be shown to hold, it starts nothing and ends nothing.
"""

import json
import os
import resource
import signal
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from keeper import Choice, NotProven, choose, send, why_unproven  # noqa: E402
from processes import Machine, Process, uptime_s  # noqa: E402

SWEEP_EVERY_S = 0.5
# The most of each sweep that goes on adding up the box's files.
MEASURE_DISK_FOR_S = 0.1
# How long programs have to end when asked, before they are killed, and how long that may take.
GRACE_S = 3
GIVE_UP_AFTER_S = 20
# A process started while a sweep reads the list of them can be missed by that one sweep.
EMPTY_SWEEPS_NEEDED = 3
BETWEEN_EMPTY_SWEEPS_S = 0.1
# Processes this user may always start outside the box, however many a program in it starts.
PROCESSES_KEPT_FREE = 700


class Keeper:
    def __init__(self, box, machine, plan, status, control, kill=os.kill):
        self.box, self.machine, self.plan = box, machine, plan
        self.status, self.control, self.kill = status, control, kill
        self.witnesses = [Process(*witness) for witness in plan["witnesses"]]
        self.owner = Process(*plan["owner"])
        self.me = machine.process(machine.me)
        self.disk = DiskUse(box)
        self.last_proven = Choice()

    def log(self, line):
        try:
            os.write(2, f"{time.strftime('%H:%M:%S')} {line}\n".encode())
        except OSError:
            pass  # A full disk is no reason to leave the box running.

    def report(self, state, why="", choice=None):
        """Write the status, which is all that anyone outside the box learns from the keeper. Whether
        it was written: no failure to write may stop the keeper from ending the box."""
        end, unsure, left = (choice.end, choice.unsure, choice.left) if choice else ([], [], [])
        report = {
            "keeper": self.me.fields(),
            "state": state,
            "why": why,
            "processes": [process.fields() for process in end],
            "unsure": [process.fields() for process in unsure],
            "left": [process.fields() for process in left],
            "memory_bytes": self.memory_bytes(choice) if choice else 0,
            "disk_bytes": self.disk.bytes,
            "at_s": time.time(),
        }
        # Readers take the first line, so what a longer report leaves after it does not matter.
        line = json.dumps(report).encode() + b"\n"
        try:
            return os.pwrite(self.status, line, 0) == len(line)
        except OSError as error:
            self.log(f"could not write the status: {error}")
            return False

    def run(self):
        unproven = why_unproven(self.machine, self.witnesses)
        if unproven:
            self.log(f"started nothing: {unproven}")
            self.report("not started", unproven)
            return 1
        if not self.report("starting"):
            return 1
        most, _ = resource.getrlimit(resource.RLIMIT_NPROC)
        resource.setrlimit(resource.RLIMIT_NPROC, (most - PROCESSES_KEPT_FREE,) * 2)
        try:
            with (self.box / "programs.out").open("ab") as out:
                for program in self.plan["programs"]:
                    subprocess.Popen(program, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True)
        except OSError as error:
            return self.end(f"a program did not start: {error}", 0)
        return self.hold()

    def hold(self):
        while True:
            reap()
            choice = self.choose()
            if choice.unproven:
                return self.left_alone(choice)
            self.disk.measure(MEASURE_DISK_FOR_S)
            self.report("holding", choice=choice)
            over = self.over(choice)
            why = over or self.why_end()
            if why:
                return self.end(why, 0 if over else GRACE_S)
            time.sleep(SWEEP_EVERY_S)

    def choose(self):
        choice = choose(self.machine, self.witnesses, self.me.started_us)
        if not choice.unproven:
            self.last_proven = choice
        return choice

    def memory_bytes(self, choice):
        return sum(self.machine.memory_bytes(process.pid) for process in choice.end)

    def why_end(self):
        if os.fstat(self.control).st_size:
            return "asked to"
        if self.machine.process(self.owner.pid) != self.owner:
            return "its owner has gone"
        if uptime_s() >= self.plan["ends_at_uptime_s"]:
            return "its time is up"
        return ""

    def over(self, choice):
        """Which of the box's limits it has passed, or ""."""
        limits = self.plan["limits"]
        for name, used in (("processes", len(choice.end) + len(choice.unsure)),
                           ("memory_bytes", self.memory_bytes(choice)), ("disk_bytes", self.disk.bytes)):
            if used > limits[name]:
                return f"it passed its limit on {name}: {used}, where {limits[name]} is the most"
        free = free_bytes(self.box)
        if free < limits["free_disk_bytes"]:
            return f"the disk has {free} bytes free, where a box needs {limits['free_disk_bytes']}"
        return ""

    def end(self, why, grace_s):
        """End everything in the box, asking first unless there is no time to."""
        self.log(f"ending, because {why}")
        began, asked, empty_sweeps = time.monotonic(), set(), 0
        while True:
            reap()
            choice = self.choose()
            if choice.unproven:
                return self.left_alone(choice)
            taken_s = time.monotonic() - began
            if choice.end or choice.unsure:
                empty_sweeps = 0
                if taken_s > GIVE_UP_AFTER_S:
                    self.log(f"gave up with {len(choice.end) + len(choice.unsure)} processes left")
                    self.report("stuck", why, choice)
                    return 1
            else:
                empty_sweeps += 1
                if empty_sweeps == EMPTY_SWEEPS_NEEDED:
                    self.log("ended everything")
                    self.report("ended", why, choice)
                    return 0
            self.report("ending", why, choice)
            try:
                if taken_s < grace_s:
                    unasked = [process for process in choice.end if process not in asked]
                    send(self.machine, choice.only(unasked), signal.SIGTERM, self.kill)
                    asked.update(unasked)
                else:
                    send(self.machine, choice, signal.SIGKILL, self.kill)
            except NotProven as refused:
                self.log(f"sent no signal: {refused}")
            if not choice.end or taken_s < grace_s:
                time.sleep(BETWEEN_EMPTY_SWEEPS_S)

    def left_alone(self, choice):
        self.log(f"ENDED NOTHING, and leaves the box as it is: {choice.unproven}")
        # What it last knew to be the box's, for whoever has to deal with it.
        self.report("unproven", choice.unproven, self.last_proven)
        return 1


class DiskUse:
    """What the files under a directory take, added up a little at a time, because a program in the
    box can make more files than one sweep has time to look at. Files deleted while open are missed."""

    def __init__(self, directory):
        self.directory = directory
        self.bytes = self.so_far = 0
        self.unread, self.entries = [directory], iter(())

    def measure(self, for_s):
        until = time.monotonic() + for_s
        while time.monotonic() < until:
            entry = next(self.entries, None)
            if entry:
                self.add(entry)
            elif self.unread:
                self.entries = entries_of(self.unread.pop())
            else:
                self.bytes, self.so_far, self.unread = self.so_far, 0, [self.directory]
                return
        self.bytes = max(self.bytes, self.so_far)

    def add(self, entry):
        try:
            self.so_far += entry.stat(follow_symlinks=False).st_blocks * 512
            if entry.is_dir(follow_symlinks=False):
                self.unread.append(entry.path)
        except OSError:
            pass  # Gone since it was listed.


def entries_of(directory):
    try:
        return os.scandir(directory)
    except OSError:
        return iter(())  # Gone since it was listed, or closed even to its owner.


def free_bytes(directory):
    volume = os.statvfs(directory)
    return volume.f_bavail * volume.f_frsize


def reap():
    """Forget the programs that have exited, so that they do not stay behind as zombies."""
    try:
        while os.waitpid(-1, os.WNOHANG)[0]:
            pass
    except ChildProcessError:
        pass


if __name__ == "__main__":
    box, status, control = sys.argv[1:]
    sys.exit(Keeper(Path(box), Machine(), json.load(sys.stdin), int(status), int(control)).run())
